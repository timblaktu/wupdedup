//! SQLite index of scanned files.
//!
//! The index is a rebuildable cache: a file written by a different schema
//! version is refused with a "delete and rescan" message instead of being
//! migrated. Layout and rationale: `docs/index-store-options-2026.md` §3.
//!
//! One `DB` owns one connection behind a mutex, so there is exactly one
//! writer per process. Scans write through a [`ScanWriter`], which commits
//! rows in batches and prunes rows the scan did not see when it finishes.
//! `stats` and `dedupe` open the file with [`Mode::ReadOnly`], which never
//! creates or modifies it.

use anyhow::{Context, Result, anyhow, bail};
use rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension, params};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tracing::{debug, info};

use crate::media::{Capture, CaptureKind};

mod phash;
mod query;
mod writer;

#[cfg(test)]
mod tests;

pub use phash::{PhashCandidate, PhashOutcome, PhashRecord, PhashedFile};
pub use query::{CapturedFile, CrossSourceGroup, DuplicateGroup, PREFERRED_ALGOS, SourcedRow};
pub use writer::{PruneHeld, PruneLimit, ScanSummary, ScanWriter};

/// `PRAGMA application_id` of a wupdedup index: ASCII "wupd".
pub const APPLICATION_ID: i32 = 0x7775_7064;
/// `PRAGMA user_version`; bump on any change to `schema.sql`.
pub const SCHEMA_VERSION: i32 = 5;

const SCHEMA: &str = include_str!("schema.sql");

/// How to open the index file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Create the file and schema if missing; the only mode that writes.
    ReadWrite,
    /// Open an existing index without creating or modifying it.
    ReadOnly,
}

/// One indexed file (or remote object) of a source.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileRow {
    /// Raw path bytes (`OsStr` bytes on Unix) or a remote object key.
    pub path: Vec<u8>,
    pub size: u64,
    /// Modification time in nanoseconds since the Unix epoch.
    pub mtime_ns: Option<i64>,
    pub dev: Option<u64>,
    pub inode: Option<u64>,
    pub mime: Option<String>,
    /// Provider object id (remote sources that have one).
    pub object_id: Option<String>,
    /// Where the copy came from: `live`, `takeout:<date>`, `exporter:<tool>`.
    pub provenance: Option<String>,
    /// Extra metadata as a JSON object (e.g. the Google Takeout sidecar of
    /// an archive member: `{"sidecar": <member>, "takeout": {...}}`).
    pub meta: Option<String>,
    /// Capture time and camera (the `captures` table), for photos and
    /// videos whose metadata the scan read.
    pub capture: Option<Capture>,
    /// `(algo, lowercase hex digest)` pairs, at most one per algo.
    pub hashes: Vec<(String, String)>,
}

impl FileRow {
    pub fn new(path: impl Into<Vec<u8>>, size: u64) -> Self {
        Self {
            path: path.into(),
            size,
            ..Self::default()
        }
    }

    /// Builder: add a digest for `algo`.
    pub fn with_hash(mut self, algo: &str, value: &str) -> Self {
        self.hashes.push((algo.to_string(), value.to_string()));
        self
    }

    /// The digest recorded for `algo`, if any.
    pub fn hash(&self, algo: &str) -> Option<&str> {
        self.hashes
            .iter()
            .find(|(a, _)| a == algo)
            .map(|(_, v)| v.as_str())
    }

    /// The path as text (lossy for non-UTF-8 paths), for display and lookups.
    pub fn key(&self) -> String {
        String::from_utf8_lossy(&self.path).into_owned()
    }

    /// The path as a local filesystem path.
    pub fn path_buf(&self) -> PathBuf {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            PathBuf::from(std::ffi::OsStr::from_bytes(&self.path))
        }
        #[cfg(not(unix))]
        {
            PathBuf::from(self.key())
        }
    }
}

/// Raw bytes of a local path, as stored in `files.path` and `scans.root`.
pub fn path_bytes(path: &Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        path.to_string_lossy().into_owned().into_bytes()
    }
}

type Shared = Arc<Mutex<Connection>>;

fn lock(conn: &Shared) -> Result<MutexGuard<'_, Connection>> {
    conn.lock()
        .map_err(|_| anyhow!("index connection mutex poisoned"))
}

fn format_changed(path: &str, detail: &str) -> anyhow::Error {
    anyhow!(
        "Index format changed: {path} {detail}. The index is a cache: delete {path} and rescan."
    )
}

fn now_text() -> String {
    jiff::Timestamp::now().to_string()
}

pub struct DB {
    conn: Shared,
    mode: Mode,
}

impl DB {
    /// Open (or create) the index read-write.
    pub fn init(dbfile: &str) -> Result<Self> {
        Self::open(dbfile, Mode::ReadWrite)
    }

    pub fn open<P: AsRef<Path>>(path: P, mode: Mode) -> Result<Self> {
        let path = path.as_ref();
        let shown = path.display().to_string();
        debug!("Opening SQLite index at {:?} ({:?})", path, mode);

        let conn = match mode {
            Mode::ReadWrite => Connection::open(path)
                .with_context(|| format!("Failed to open index at {shown}"))?,
            Mode::ReadOnly => {
                if !path.exists() {
                    bail!("No index at {shown}: run `wupdedup scan` first");
                }
                Connection::open_with_flags(
                    path,
                    OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
                )
                .with_context(|| format!("Failed to open index at {shown} read-only"))?
            }
        };
        Self::setup(conn, &shown, mode)
    }

    /// A private in-memory index (tests and benchmarks).
    pub fn open_in_memory() -> Result<Self> {
        Self::setup(Connection::open_in_memory()?, ":memory:", Mode::ReadWrite)
    }

    fn setup(conn: Connection, shown: &str, mode: Mode) -> Result<Self> {
        conn.busy_timeout(Duration::from_secs(5))?;

        let header = conn
            .query_row(
                "SELECT application_id, user_version, \
                 (SELECT count(*) FROM sqlite_schema) \
                 FROM pragma_application_id, pragma_user_version",
                [],
                |r| {
                    Ok((
                        r.get::<_, i32>(0)?,
                        r.get::<_, i32>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                },
            )
            .map_err(|e| match e.sqlite_error_code() {
                Some(ErrorCode::NotADatabase) => format_changed(
                    shown,
                    "is not a SQLite index (older wupdedup versions used redb)",
                ),
                _ => anyhow::Error::new(e).context(format!("Failed to read index {shown}")),
            })?;

        match header {
            (0, 0, 0) => match mode {
                Mode::ReadOnly => bail!("Index {shown} is empty: run `wupdedup scan` first"),
                Mode::ReadWrite => {
                    // WAL must be chosen outside a transaction.
                    conn.pragma_update(None, "journal_mode", "WAL")?;
                    conn.execute_batch(&format!(
                        "BEGIN;\n{SCHEMA}\nPRAGMA application_id = {APPLICATION_ID};\n\
                         PRAGMA user_version = {SCHEMA_VERSION};\nCOMMIT;"
                    ))
                    .with_context(|| format!("Failed to create schema in {shown}"))?;
                    info!("Created index schema v{} at {}", SCHEMA_VERSION, shown);
                }
            },
            (APPLICATION_ID, SCHEMA_VERSION, _) => {}
            (APPLICATION_ID, version, _) => {
                return Err(format_changed(
                    shown,
                    &format!("has schema version {version}, this wupdedup needs {SCHEMA_VERSION}"),
                ));
            }
            (app_id, _, _) => {
                return Err(format_changed(
                    shown,
                    &format!("is not a wupdedup index (application_id {app_id:#x})"),
                ));
            }
        }

        if mode == Mode::ReadWrite {
            conn.pragma_update(None, "journal_mode", "WAL")?;
            conn.pragma_update(None, "synchronous", "NORMAL")?;
        }
        conn.pragma_update(None, "foreign_keys", "ON")?;

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            mode,
        })
    }

    /// Handle for the source called `name`, which a [`Source`] of `kind`
    /// scans: created with that kind if missing; an existing source of
    /// another kind is refused, so a remote listing never lands in a bucket
    /// whose rows are acted on as local paths.
    ///
    /// [`Source`]: crate::storage::Source
    pub fn source_bucket(&self, name: &str, kind: &str) -> Result<Bucket> {
        if self.mode != Mode::ReadWrite {
            bail!("index is open read-only");
        }
        {
            let conn = lock(&self.conn)?;
            conn.execute(
                "INSERT INTO sources (name, kind) VALUES (?1, ?2) \
                 ON CONFLICT (name) DO UPDATE SET kind = coalesce(kind, excluded.kind)",
                [name, kind],
            )?;
            let stored: Option<String> =
                conn.query_row("SELECT kind FROM sources WHERE name = ?1", [name], |r| {
                    r.get(0)
                })?;
            if stored.as_deref() != Some(kind) {
                bail!(
                    "Source '{name}' in the index is of kind '{}', not '{kind}': \
                     use another source name or a separate --db-file",
                    stored.unwrap_or_default()
                );
            }
        }
        self.bucket(name)
    }

    /// Handle for the source called `name`. Read-write: created if missing.
    /// Read-only: a missing source yields an empty bucket.
    pub fn bucket(&self, name: &str) -> Result<Bucket> {
        let conn = lock(&self.conn)?;
        if self.mode == Mode::ReadWrite {
            conn.execute(
                "INSERT INTO sources (name) VALUES (?1) ON CONFLICT (name) DO NOTHING",
                [name],
            )?;
        }
        let source_id = conn
            .query_row("SELECT id FROM sources WHERE name = ?1", [name], |r| {
                r.get(0)
            })
            .optional()?;
        drop(conn);
        Ok(Bucket {
            conn: self.conn.clone(),
            name: name.to_string(),
            source_id,
        })
    }

    /// Names of all sources in the index, sorted.
    pub fn source_names(&self) -> Result<Vec<String>> {
        let conn = lock(&self.conn)?;
        let mut stmt = conn.prepare("SELECT name FROM sources ORDER BY name")?;
        let names = stmt
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        Ok(names)
    }

    pub fn close(self) -> Result<()> {
        // The connection closes (and checkpoints the WAL) when dropped.
        debug!("Database closed");
        Ok(())
    }
}

/// One source ("bucket") of the index.
pub struct Bucket {
    conn: Shared,
    name: String,
    /// None only for a source missing from a read-only index.
    source_id: Option<i64>,
}

const FILE_COLUMNS: &str =
    "f.id, f.path, f.size, f.mtime_ns, f.dev, f.inode, f.mime, f.object_id, f.provenance, f.meta";

/// A `FileRow` (without hashes) and its id from a row selected with
/// [`FILE_COLUMNS`] starting at column `at`.
fn file_row_at(r: &rusqlite::Row<'_>, at: usize) -> rusqlite::Result<(i64, FileRow)> {
    Ok((
        r.get::<_, i64>(at)?,
        FileRow {
            path: r.get(at + 1)?,
            size: r.get::<_, i64>(at + 2)? as u64,
            mtime_ns: r.get(at + 3)?,
            dev: r.get::<_, Option<i64>>(at + 4)?.map(|v| v as u64),
            inode: r.get::<_, Option<i64>>(at + 5)?.map(|v| v as u64),
            mime: r.get(at + 6)?,
            object_id: r.get(at + 7)?,
            provenance: r.get(at + 8)?,
            meta: r.get(at + 9)?,
            capture: None,
            hashes: Vec::new(),
        },
    ))
}

/// A capture from `captures` columns `kind, time, subsec, utc_offset, make,
/// model, serial` starting at column `at`.
fn capture_at(r: &rusqlite::Row<'_>, at: usize) -> rusqlite::Result<Capture> {
    let kind: String = r.get(at)?;
    let kind = CaptureKind::parse(&kind).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            at,
            rusqlite::types::Type::Text,
            format!("unknown capture kind {kind:?}").into(),
        )
    })?;
    Ok(Capture {
        kind,
        time: r.get(at + 1)?,
        subsec: r.get(at + 2)?,
        offset: r.get(at + 3)?,
        make: r.get(at + 4)?,
        model: r.get(at + 5)?,
        serial: r.get(at + 6)?,
    })
}

const CAPTURE_COLUMNS: &str = "kind, time, subsec, utc_offset, make, model, serial";

/// Fill in the hashes and the capture of rows loaded by id.
fn attach_details(conn: &Connection, row: &mut FileRow, id: i64) -> Result<()> {
    let mut hstmt =
        conn.prepare_cached("SELECT algo, value FROM hashes WHERE file_id = ?1 ORDER BY algo")?;
    let hashes = hstmt
        .query_map([id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (algo, value) in hashes {
        let value =
            String::from_utf8(value).map_err(|_| anyhow!("non-text digest for {algo} in index"))?;
        row.hashes.push((algo, value));
    }
    row.capture = conn
        .prepare_cached(&format!(
            "SELECT {CAPTURE_COLUMNS} FROM captures WHERE file_id = ?1"
        ))?
        .query_row([id], |r| capture_at(r, 0))
        .optional()?;
    Ok(())
}

/// Rows of `files f` matching `filter` (SQL after WHERE), with their hashes.
fn load_rows(conn: &Connection, filter: &str, args: impl rusqlite::Params) -> Result<Vec<FileRow>> {
    let sql = format!("SELECT {FILE_COLUMNS} FROM files f WHERE {filter} ORDER BY f.path");
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt
        .query_map(args, |r| file_row_at(r, 0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = Vec::with_capacity(rows.len());
    for (id, mut row) in rows {
        attach_details(conn, &mut row, id)?;
        out.push(row);
    }
    Ok(out)
}

/// Insert or update one file row and replace its hashes and capture. Old
/// digests are dropped, so a file whose content changed never stays in an
/// old group.
fn upsert_file(conn: &Connection, source_id: i64, seen_scan: i64, row: &FileRow) -> Result<()> {
    let size = i64::try_from(row.size).context("file size exceeds the index range")?;
    let file_id: i64 = conn
        .prepare_cached(
            "INSERT INTO files (source_id, path, size, mtime_ns, dev, inode, mime, \
               object_id, provenance, meta, seen_scan) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) \
             ON CONFLICT (source_id, path) DO UPDATE SET \
               size = excluded.size, mtime_ns = excluded.mtime_ns, dev = excluded.dev, \
               inode = excluded.inode, mime = excluded.mime, object_id = excluded.object_id, \
               provenance = excluded.provenance, meta = excluded.meta, \
               seen_scan = excluded.seen_scan \
             RETURNING id",
        )?
        .query_row(
            params![
                source_id,
                row.path,
                size,
                row.mtime_ns,
                row.dev.map(|v| v as i64),
                row.inode.map(|v| v as i64),
                row.mime,
                row.object_id,
                row.provenance,
                row.meta,
                seen_scan
            ],
            |r| r.get(0),
        )?;
    conn.prepare_cached("DELETE FROM hashes WHERE file_id = ?1")?
        .execute([file_id])?;
    let mut ins = conn.prepare_cached(
        "INSERT INTO hashes (file_id, algo, value) VALUES (?1, ?2, ?3) \
         ON CONFLICT (file_id, algo) DO UPDATE SET value = excluded.value",
    )?;
    for (algo, value) in &row.hashes {
        ins.execute(params![file_id, algo, value.as_bytes()])?;
    }
    conn.prepare_cached("DELETE FROM captures WHERE file_id = ?1")?
        .execute([file_id])?;
    if let Some(c) = &row.capture {
        conn.prepare_cached(&format!(
            "INSERT INTO captures (file_id, {CAPTURE_COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)"
        ))?
        .execute(params![
            file_id,
            c.kind.as_str(),
            c.time,
            c.subsec,
            c.offset,
            c.make,
            c.model,
            c.serial
        ])?;
    }
    Ok(())
}

impl Bucket {
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The source kind recorded by the last scan (None: never scanned, or
    /// missing from a read-only index).
    pub fn kind(&self) -> Result<Option<String>> {
        let conn = lock(&self.conn)?;
        Ok(conn
            .query_row(
                "SELECT kind FROM sources WHERE id = ?1",
                [self.source_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten())
    }

    fn require_source(&self) -> Result<i64> {
        self.source_id
            .ok_or_else(|| anyhow!("source '{}' is not in the read-only index", self.name))
    }

    /// Distinct scan roots recorded for this bucket.
    pub fn scan_roots(&self) -> Result<Vec<PathBuf>> {
        let conn = lock(&self.conn)?;
        let mut stmt = conn.prepare_cached(
            "SELECT DISTINCT root FROM scans WHERE source_id = ?1 AND root IS NOT NULL \
             ORDER BY root",
        )?;
        let roots = stmt
            .query_map([self.source_id], |r| r.get::<_, Vec<u8>>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(roots
            .into_iter()
            .map(|p| FileRow::new(p, 0).path_buf())
            .collect())
    }

    /// Start a scan of `root` (None: the whole source). Rows written through
    /// the returned writer are committed in batches; `finish` removes this
    /// source's rows under `root` that the scan did not see.
    pub fn begin_scan(&self, root: Option<&Path>) -> Result<ScanWriter> {
        ScanWriter::begin(
            self.conn.clone(),
            self.require_source()?,
            root.map(path_bytes),
        )
    }

    /// Write one row in its own transaction, outside any scan. The row counts
    /// as seen by the source's last complete scan, so the next complete scan
    /// covering it removes it unless it sees the file again.
    pub fn put(&self, row: &FileRow) -> Result<()> {
        let source_id = self.require_source()?;
        let mut conn = lock(&self.conn)?;
        let tx = conn.transaction()?;
        let last: Option<i64> = tx.query_row(
            "SELECT last_scan FROM sources WHERE id = ?1",
            [source_id],
            |r| r.get(0),
        )?;
        upsert_file(&tx, source_id, last.unwrap_or(0), row)?;
        tx.commit()?;
        Ok(())
    }

    /// The row stored under `key` (a path as text).
    pub fn get(&self, key: &str) -> Result<Option<FileRow>> {
        self.get_path(key.as_bytes())
    }

    /// The row stored under the raw path bytes `path`.
    pub fn get_path(&self, path: &[u8]) -> Result<Option<FileRow>> {
        let conn = lock(&self.conn)?;
        Ok(load_rows(
            &conn,
            "f.source_id = ?1 AND f.path = ?2",
            params![self.source_id, path],
        )?
        .pop())
    }

    pub fn delete(&self, key: &str) -> Result<()> {
        let conn = lock(&self.conn)?;
        conn.execute(
            "DELETE FROM files WHERE source_id = ?1 AND path = ?2",
            params![self.source_id, key.as_bytes()],
        )?;
        Ok(())
    }

    pub fn count(&self) -> Result<usize> {
        let conn = lock(&self.conn)?;
        let n: i64 = conn
            .prepare_cached("SELECT count(*) FROM files WHERE source_id = ?1")?
            .query_row([self.source_id], |r| r.get(0))?;
        Ok(n as usize)
    }

    /// All rows of this bucket, sorted by path.
    pub fn all(&self) -> Result<Vec<FileRow>> {
        let conn = lock(&self.conn)?;
        load_rows(&conn, "f.source_id = ?1", [self.source_id])
    }
}
