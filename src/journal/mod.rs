//! The action journal: what `apply` did, in its own SQLite file.
//!
//! The journal is separate from the index on purpose (plan 002 D1): the
//! index is a rebuildable cache that may be deleted at any time, while the
//! journal is the record of changes made to the user's files. One row per
//! `(plan id, action id)` holds the action (operation, source, path, move
//! target), its status and timestamps. Re-running `apply` on the same plan
//! skips actions whose status is `done`; moves can be undone from `path` and
//! `dest`. Default location: `<db_file>.journal.db`.

use anyhow::{Context, Result, anyhow, bail};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::collections::HashSet;
use std::fmt;
use std::path::Path;
use std::time::Duration;

/// `PRAGMA application_id` of a journal: ASCII "wupj".
pub const APPLICATION_ID: i32 = 0x7775_706a;
/// `PRAGMA user_version` of the journal schema. Unlike the index, the
/// journal is never thrown away: a future change must migrate it.
pub const SCHEMA_VERSION: i32 = 1;

const SCHEMA: &str = "
-- One row per plan file ever applied (id = BLAKE3 of the plan file bytes).
CREATE TABLE plans (
  id         TEXT PRIMARY KEY,
  file       TEXT,                      -- the plan file as given to apply
  first_seen TEXT NOT NULL,
  last_run   TEXT NOT NULL
) STRICT;

-- One row per action of a plan; updated on every attempt.
CREATE TABLE actions (
  plan_id     TEXT NOT NULL REFERENCES plans(id),
  action_id   TEXT NOT NULL,
  source      TEXT NOT NULL,            -- bucket name
  op          TEXT NOT NULL,            -- delete | move | archive | symlink
  path        BLOB NOT NULL,            -- the file acted on (local path bytes or rclone key)
  dest        BLOB,                     -- move/archive target (undo: move it back)
  status      TEXT NOT NULL,            -- pending | done | failed | refused
  detail      TEXT,                     -- error or refusal reason
  attempts    INTEGER NOT NULL,
  started_at  TEXT NOT NULL,
  finished_at TEXT,
  PRIMARY KEY (plan_id, action_id)
) STRICT;
";

/// Where an action stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Started; the outcome was never recorded (the run was interrupted).
    Pending,
    Done,
    /// The change was attempted and returned an error.
    Failed,
    /// The safety gate (or the remote's read-only setting) refused it.
    Refused,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Pending => "pending",
            Status::Done => "done",
            Status::Failed => "failed",
            Status::Refused => "refused",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "pending" => Status::Pending,
            "done" => Status::Done,
            "failed" => Status::Failed,
            "refused" => Status::Refused,
            _ => return None,
        })
    }
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The action a journal row describes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub action_id: String,
    pub source: String,
    pub op: String,
    pub path: Vec<u8>,
    pub dest: Option<Vec<u8>>,
}

/// One journal row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub entry: Entry,
    pub status: Status,
    pub detail: Option<String>,
    pub attempts: u32,
    pub started_at: String,
    pub finished_at: Option<String>,
}

fn now_text() -> String {
    jiff::Timestamp::now().to_string()
}

pub struct Journal {
    conn: Connection,
}

impl Journal {
    /// Open (or create) the journal at `path` for writing.
    pub fn open(path: &Path) -> Result<Self> {
        let shown = path.display();
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("Failed to create {}", parent.display()))?;
        }
        let conn =
            Connection::open(path).with_context(|| format!("Failed to open journal {shown}"))?;
        Self::setup(conn, &shown.to_string(), true)
    }

    /// Open an existing journal read-only; None when there is none.
    pub fn open_read_only(path: &Path) -> Result<Option<Self>> {
        if !path.exists() {
            return Ok(None);
        }
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .with_context(|| format!("Failed to open journal {} read-only", path.display()))?;
        Self::setup(conn, &path.display().to_string(), false).map(Some)
    }

    /// A private in-memory journal (tests).
    pub fn open_in_memory() -> Result<Self> {
        Self::setup(Connection::open_in_memory()?, ":memory:", true)
    }

    fn setup(conn: Connection, shown: &str, write: bool) -> Result<Self> {
        conn.busy_timeout(Duration::from_secs(5))?;
        let header: (i32, i32, i64) = conn
            .query_row(
                "SELECT application_id, user_version, \
                 (SELECT count(*) FROM sqlite_schema) \
                 FROM pragma_application_id, pragma_user_version",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .with_context(|| format!("Failed to read journal {shown}"))?;
        match header {
            (0, 0, 0) if write => {
                conn.pragma_update(None, "journal_mode", "WAL")?;
                conn.execute_batch(&format!(
                    "BEGIN;\n{SCHEMA}\nPRAGMA application_id = {APPLICATION_ID};\n\
                     PRAGMA user_version = {SCHEMA_VERSION};\nCOMMIT;"
                ))
                .with_context(|| format!("Failed to create journal schema in {shown}"))?;
            }
            (0, 0, 0) => bail!("Journal {shown} is empty"),
            (APPLICATION_ID, SCHEMA_VERSION, _) => {}
            (APPLICATION_ID, v, _) => bail!(
                "Journal {shown} has schema version {v}, this wupdedup reads {SCHEMA_VERSION}"
            ),
            (id, _, _) => bail!("{shown} is not a wupdedup journal (application_id {id:#x})"),
        }
        if write {
            conn.pragma_update(None, "journal_mode", "WAL")?;
            // Every status change must survive a crash or power loss.
            conn.pragma_update(None, "synchronous", "FULL")?;
        }
        conn.pragma_update(None, "foreign_keys", "ON")?;
        Ok(Self { conn })
    }

    /// Note that plan `plan_id` (from `file`) is being applied.
    pub fn start_plan(&self, plan_id: &str, file: Option<&str>) -> Result<()> {
        let now = now_text();
        self.conn.execute(
            "INSERT INTO plans (id, file, first_seen, last_run) VALUES (?1, ?2, ?3, ?3) \
             ON CONFLICT (id) DO UPDATE SET last_run = excluded.last_run, \
               file = coalesce(excluded.file, file)",
            params![plan_id, file, now],
        )?;
        Ok(())
    }

    /// Ids of the actions of `plan_id` that are done.
    pub fn done(&self, plan_id: &str) -> Result<HashSet<String>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT action_id FROM actions WHERE plan_id = ?1 AND status = 'done'",
        )?;
        let ids = stmt
            .query_map([plan_id], |r| r.get(0))?
            .collect::<rusqlite::Result<HashSet<String>>>()?;
        Ok(ids)
    }

    /// Record that `entries` are about to be attempted (status pending,
    /// one more attempt), in one transaction, before any of them runs.
    pub fn begin(&mut self, plan_id: &str, entries: &[&Entry]) -> Result<()> {
        let now = now_text();
        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO actions (plan_id, action_id, source, op, path, dest, status, \
                   detail, attempts, started_at, finished_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', NULL, 1, ?7, NULL) \
                 ON CONFLICT (plan_id, action_id) DO UPDATE SET \
                   source = excluded.source, op = excluded.op, path = excluded.path, \
                   dest = excluded.dest, status = 'pending', detail = NULL, \
                   attempts = attempts + 1, started_at = excluded.started_at, \
                   finished_at = NULL",
            )?;
            for e in entries {
                stmt.execute(params![
                    plan_id,
                    e.action_id,
                    e.source,
                    e.op,
                    e.path,
                    e.dest,
                    now
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Record the outcome of actions started with [`Journal::begin`], in
    /// one transaction.
    pub fn finish(
        &mut self,
        plan_id: &str,
        outcomes: &[(&str, Status, Option<&str>)],
    ) -> Result<()> {
        let now = now_text();
        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached(
                "UPDATE actions SET status = ?3, detail = ?4, finished_at = ?5 \
                 WHERE plan_id = ?1 AND action_id = ?2",
            )?;
            for (action_id, status, detail) in outcomes {
                let n = stmt.execute(params![plan_id, action_id, status.as_str(), detail, now])?;
                if n != 1 {
                    return Err(anyhow!("journal has no started action {action_id}"));
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Record actions that were refused without being attempted.
    pub fn refuse(&mut self, plan_id: &str, refusals: &[(&Entry, &str)]) -> Result<()> {
        if refusals.is_empty() {
            return Ok(());
        }
        let entries: Vec<&Entry> = refusals.iter().map(|(e, _)| *e).collect();
        self.begin(plan_id, &entries)?;
        let outcomes: Vec<(&str, Status, Option<&str>)> = refusals
            .iter()
            .map(|(e, why)| (e.action_id.as_str(), Status::Refused, Some(*why)))
            .collect();
        self.finish(plan_id, &outcomes)
    }

    /// The status of one action, if it was ever recorded.
    pub fn status(&self, plan_id: &str, action_id: &str) -> Result<Option<Status>> {
        let text: Option<String> = self
            .conn
            .query_row(
                "SELECT status FROM actions WHERE plan_id = ?1 AND action_id = ?2",
                [plan_id, action_id],
                |r| r.get(0),
            )
            .optional()?;
        text.map(|t| Status::parse(&t).ok_or_else(|| anyhow!("unknown journal status {t:?}")))
            .transpose()
    }

    /// Every row of `plan_id`, by action id.
    pub fn rows(&self, plan_id: &str) -> Result<Vec<Row>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT action_id, source, op, path, dest, status, detail, attempts, started_at, \
               finished_at FROM actions WHERE plan_id = ?1 ORDER BY action_id",
        )?;
        let rows = stmt
            .query_map([plan_id], |r| {
                Ok((
                    Entry {
                        action_id: r.get(0)?,
                        source: r.get(1)?,
                        op: r.get(2)?,
                        path: r.get(3)?,
                        dest: r.get(4)?,
                    },
                    r.get::<_, String>(5)?,
                    r.get(6)?,
                    r.get::<_, i64>(7)?,
                    r.get(8)?,
                    r.get(9)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.into_iter()
            .map(
                |(entry, status, detail, attempts, started_at, finished_at)| {
                    Ok(Row {
                        entry,
                        status: Status::parse(&status)
                            .ok_or_else(|| anyhow!("unknown journal status {status:?}"))?,
                        detail,
                        attempts: u32::try_from(attempts).unwrap_or(u32::MAX),
                        started_at,
                        finished_at,
                    })
                },
            )
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str) -> Entry {
        Entry {
            action_id: id.into(),
            source: "local".into(),
            op: "move".into(),
            path: b"/a".to_vec(),
            dest: Some(b"/dups/a".to_vec()),
        }
    }

    #[test]
    fn test_statuses_and_resume_set() -> Result<()> {
        let mut j = Journal::open_in_memory()?;
        j.start_plan("p1", Some("plan.json"))?;
        let (a, b, c) = (entry("a"), entry("b"), entry("c"));
        j.begin("p1", &[&a, &b])?;
        assert_eq!(j.status("p1", "a")?, Some(Status::Pending));
        j.finish(
            "p1",
            &[
                ("a", Status::Done, None),
                ("b", Status::Failed, Some("boom")),
            ],
        )?;
        j.refuse("p1", &[(&c, "stale")])?;
        assert_eq!(j.done("p1")?, HashSet::from(["a".to_string()]));
        assert!(j.done("p2")?.is_empty());

        // A retry counts the attempt and clears the old outcome.
        j.begin("p1", &[&b])?;
        let rows = j.rows("p1")?;
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].entry, a);
        assert_eq!(rows[0].status, Status::Done);
        assert!(rows[0].finished_at.is_some());
        assert_eq!((rows[1].status, rows[1].attempts), (Status::Pending, 2));
        assert_eq!(rows[1].detail, None);
        assert_eq!(
            (rows[2].status, rows[2].detail.as_deref()),
            (Status::Refused, Some("stale"))
        );
        assert!(j.finish("p1", &[("zzz", Status::Done, None)]).is_err());
        Ok(())
    }

    #[test]
    fn test_journal_file_is_versioned_and_reopens() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("sub/j.db");
        assert!(Journal::open_read_only(&path)?.is_none());
        {
            let mut j = Journal::open(&path)?;
            j.start_plan("p", None)?;
            j.begin("p", &[&entry("a")])?;
            j.finish("p", &[("a", Status::Done, None)])?;
        }
        let j = Journal::open_read_only(&path)?.unwrap();
        assert_eq!(j.status("p", "a")?, Some(Status::Done));

        let other = dir.path().join("index.db");
        crate::db::DB::init(other.to_str().unwrap())?;
        let err = Journal::open(&other).err().unwrap();
        assert!(err.to_string().contains("not a wupdedup journal"), "{err}");
        Ok(())
    }
}
