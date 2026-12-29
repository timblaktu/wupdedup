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
    pub fn finish(mut self) -> Result<ScanSummary> {
        let mut conn = lock(&self.conn)?;
        let tx = conn.transaction()?;
        for row in &self.pending {
            upsert_file(&tx, self.source_id, self.scan_id, row)?;
        }
        let written = self.written + self.pending.len();

        let pruned = match &self.root {
            None => tx.execute(
                "DELETE FROM files WHERE source_id = ?1 AND seen_scan < ?2",
                params![self.source_id, self.scan_id],
            )?,
            Some(root) => {
                // Rows at the root itself or below it: [root/, root0) is the
                // byte range of paths starting with "root/" ('0' follows '/').
                let mut lower = root.clone();
                if lower.last() != Some(&b'/') {
                    lower.push(b'/');
                }
                let mut upper = lower.clone();
                *upper.last_mut().expect("non-empty") = b'/' + 1;
                tx.execute(
                    "DELETE FROM files WHERE source_id = ?1 AND seen_scan < ?2 \
                     AND (path = ?3 OR (path >= ?4 AND path < ?5))",
                    params![self.source_id, self.scan_id, root, lower, upper],
                )?
            }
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
