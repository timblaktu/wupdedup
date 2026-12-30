//! Batched writes for one scan of one source.

use anyhow::Result;
use rusqlite::params;
use std::time::{Duration, Instant};
use tracing::{debug, warn};

use super::{FileRow, Shared, lock, now_text, upsert_file};

/// Rows buffered before a commit.
const BATCH_ROWS: usize = 10_000;
/// Longest time rows stay buffered before a commit.
const BATCH_AGE: Duration = Duration::from_secs(1);

/// What a finished scan did to the index.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScanSummary {
    pub written: usize,
    /// Rows under the scan root that the scan did not see, now removed.
    pub pruned: usize,
}

/// A limit on how many rows one scan may prune: more than `max_ratio` of
/// the rows under the root (the rows the scan saw plus the ones it would
/// prune) and at least `min_rows` of them. A listing that came back short
/// without an error (rclone issue #10791) would otherwise remove the rows
/// of files that still exist.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PruneLimit {
    pub max_ratio: f64,
    pub min_rows: usize,
}

impl Default for PruneLimit {
    /// More than 10% and at least 100 rows.
    fn default() -> Self {
        Self {
            max_ratio: 0.10,
            min_rows: 100,
        }
    }
}

impl PruneLimit {
    fn exceeded(&self, stale: usize, seen: usize) -> bool {
        stale >= self.min_rows && stale as f64 > self.max_ratio * (stale + seen) as f64
    }
}

/// A scan [`ScanWriter::finish_limited`] held back: its rows are written,
/// nothing was pruned, and the scan is marked aborted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PruneHeld {
    /// Rows the scan wrote.
    pub written: usize,
    /// Rows under the root it did not see.
    pub stale: usize,
}

impl std::fmt::Display for PruneHeld {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the listing has {} files but {} indexed files under the root were not in it; \
             a listing can come back short without an error (rclone issue #10791), so nothing \
             was removed. If those files really are gone (deleted by `apply`, moved, or newly \
             excluded), rescan with `wupdedup scan --accept-removals`",
            self.written, self.stale
        )
    }
}

impl std::error::Error for PruneHeld {}

/// Writer for one scan. Rows are buffered and committed in one transaction
/// per batch, not one fsync per file. Dropping the writer without `finish`
/// marks the scan aborted and prunes nothing.
pub struct ScanWriter {
    conn: Shared,
    source_id: i64,
    scan_id: i64,
    root: Option<Vec<u8>>,
    pending: Vec<FileRow>,
    last_commit: Instant,
    written: usize,
    finished: bool,
}

impl ScanWriter {
    pub(super) fn begin(conn: Shared, source_id: i64, root: Option<Vec<u8>>) -> Result<Self> {
        let scan_id = {
            let c = lock(&conn)?;
            c.execute(
                "INSERT INTO scans (source_id, root, started_at, status) \
                 VALUES (?1, ?2, ?3, 'running')",
                params![source_id, root, now_text()],
            )?;
            c.last_insert_rowid()
        };
        debug!("Scan {} started for source {}", scan_id, source_id);
        Ok(Self {
            conn,
            source_id,
            scan_id,
            root,
            pending: Vec::new(),
            last_commit: Instant::now(),
            written: 0,
            finished: false,
        })
    }

    pub fn scan_id(&self) -> i64 {
        self.scan_id
    }

    /// Queue one row; commits when the batch is full or old enough.
    pub fn put(&mut self, row: FileRow) -> Result<()> {
        self.pending.push(row);
        if self.pending.len() >= BATCH_ROWS || self.last_commit.elapsed() >= BATCH_AGE {
            self.flush()?;
        }
        Ok(())
    }

    /// Commit all queued rows in one transaction.
    pub fn flush(&mut self) -> Result<()> {
        if !self.pending.is_empty() {
            let mut conn = lock(&self.conn)?;
            let tx = conn.transaction()?;
            for row in &self.pending {
                upsert_file(&tx, self.source_id, self.scan_id, row)?;
            }
            tx.commit()?;
            self.written += self.pending.len();
            self.pending.clear();
        }
        self.last_commit = Instant::now();
        Ok(())
    }

    /// End a scan that did not see the whole source (the listing failed):
    /// commit the rows it did see, prune nothing, and mark it aborted. Rows
    /// missing from a partial listing may still exist.
    pub fn abort(mut self) -> Result<ScanSummary> {
        self.flush()?;
        // Drop marks the scan aborted.
        Ok(ScanSummary {
            written: self.written,
            pruned: 0,
        })
    }

    /// Commit the rest, remove rows under the root that this scan did not
    /// see, and mark the scan complete, all in one transaction.
    pub fn finish(self) -> Result<ScanSummary> {
        self.finish_limited(None)
    }

    /// [`ScanWriter::finish`], unless the prune would exceed `limit`: then
    /// the rows are committed, nothing is pruned, the scan is marked
    /// aborted, and the error is a [`PruneHeld`].
    pub fn finish_limited(mut self, limit: Option<PruneLimit>) -> Result<ScanSummary> {
        let mut conn = lock(&self.conn)?;
        let tx = conn.transaction()?;
        for row in &self.pending {
            upsert_file(&tx, self.source_id, self.scan_id, row)?;
        }
        let written = self.written + self.pending.len();

        // The rows under the root this scan did not see: all of the source's
        // without a root; with one, the root itself and [root/, root0), the
        // byte range of paths starting with "root/" ('0' follows '/').
        let (stale_where, bounds) = match &self.root {
            None => ("source_id = ?1 AND seen_scan < ?2", None),
            Some(root) => {
                let mut lower = root.clone();
                if lower.last() != Some(&b'/') {
                    lower.push(b'/');
                }
                let mut upper = lower.clone();
                *upper.last_mut().expect("non-empty") = b'/' + 1;
                (
                    "source_id = ?1 AND seen_scan < ?2 \
                     AND (path = ?3 OR (path >= ?4 AND path < ?5))",
                    Some((root.clone(), lower, upper)),
                )
            }
        };
        let run = |sql: &str| -> rusqlite::Result<usize> {
            match &bounds {
                None => tx.query_row(sql, params![self.source_id, self.scan_id], |r| {
                    r.get::<_, i64>(0).map(|n| n as usize)
                }),
                Some((root, lower, upper)) => tx.query_row(
                    sql,
                    params![self.source_id, self.scan_id, root, lower, upper],
                    |r| r.get::<_, i64>(0).map(|n| n as usize),
                ),
            }
        };
        if let Some(limit) = limit {
            let stale = run(&format!("SELECT count(*) FROM files WHERE {stale_where}"))?;
            if limit.exceeded(stale, written) {
                tx.commit()?;
                drop(conn);
                self.written = written;
                self.pending.clear();
                // Drop marks the scan aborted.
                return Err(PruneHeld { written, stale }.into());
            }
        }
        let delete = format!("DELETE FROM files WHERE {stale_where}");
        let pruned = match &bounds {
            None => tx.execute(&delete, params![self.source_id, self.scan_id])?,
            Some((root, lower, upper)) => tx.execute(
                &delete,
                params![self.source_id, self.scan_id, root, lower, upper],
            )?,
        };

        tx.execute(
            "UPDATE scans SET status = 'complete', finished_at = ?2 WHERE id = ?1",
            params![self.scan_id, now_text()],
        )?;
        tx.execute(
            "UPDATE sources SET last_scan = ?2 WHERE id = ?1",
            params![self.source_id, self.scan_id],
        )?;
        tx.commit()?;
        drop(conn);

        self.pending.clear();
        self.finished = true;
        debug!(
            "Scan {} complete: {} rows written, {} pruned",
            self.scan_id, written, pruned
        );
        Ok(ScanSummary { written, pruned })
    }
}

impl Drop for ScanWriter {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let result = lock(&self.conn).and_then(|c| {
            c.execute(
                "UPDATE scans SET status = 'aborted', finished_at = ?2 WHERE id = ?1",
                params![self.scan_id, now_text()],
            )
            .map_err(Into::into)
        });
        if let Err(e) = result {
            warn!("Could not mark scan {} aborted: {:#}", self.scan_id, e);
        }
    }
}
