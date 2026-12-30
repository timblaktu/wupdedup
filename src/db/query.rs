//! Read queries over one source.

use anyhow::Result;
use rusqlite::{OptionalExtension, params};
use std::collections::HashMap;

use super::{
    Bucket, DB, FILE_COLUMNS, FileRow, attach_details, capture_at, file_row_at, load_rows, lock,
};
use crate::media::Capture;

/// Digest algorithms in order of preference for grouping within one source.
/// Each file is grouped by the first of these it has (any other algorithm
/// sorts after them, by name), so a file with several digests appears in one
/// group, not once per algorithm. BLAKE3 first: local-vs-local groups, which
/// may be acted on, never rest on MD5 or SHA-1 alone.
pub const PREFERRED_ALGOS: [&str; 4] = ["blake3", "sha256", "sha1", "md5"];

/// SQL rank of the algorithm column `col` in [`PREFERRED_ALGOS`].
fn algo_rank(col: &str) -> String {
    let mut sql = format!("CASE {col}");
    for (i, algo) in PREFERRED_ALGOS.iter().enumerate() {
        sql.push_str(&format!(" WHEN '{algo}' THEN {i}"));
    }
    sql.push_str(&format!(" ELSE {} END", PREFERRED_ALGOS.len()));
    sql
}

/// Files of one source that share size and digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateGroup {
    pub algo: String,
    pub hash: String,
    pub size: u64,
    /// At least two rows, sorted by path.
    pub files: Vec<FileRow>,
}

impl Bucket {
    /// Duplicate groups within this bucket only: rows with the same
    /// `(algo, digest, size)`, where each row takes part under its preferred
    /// algorithm only ([`PREFERRED_ALGOS`]). Rows of other buckets never join
    /// a group, so a SmugMug key is never acted on as a local path.
    pub fn duplicate_groups(&self) -> Result<Vec<DuplicateGroup>> {
        let conn = lock(&self.conn)?;
        // Correlated subquery instead of a window function: keeps the query
        // inside the SQL subset Turso supports.
        let sql = format!(
            "SELECT h.algo, h.value, f.size \
             FROM files f JOIN hashes h ON h.file_id = f.id \
             WHERE f.source_id = ?1 AND h.algo = ( \
               SELECT p.algo FROM hashes p WHERE p.file_id = f.id \
               ORDER BY {}, p.algo LIMIT 1) \
             GROUP BY h.algo, h.value, f.size \
             HAVING count(*) > 1 \
             ORDER BY h.algo, h.value, f.size",
            algo_rank("p.algo")
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        let keys = stmt
            .query_map([self.source_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Vec<u8>>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut groups = Vec::with_capacity(keys.len());
        for (algo, value, size) in keys {
            let files = load_rows(
                &conn,
                &format!(
                    "f.source_id = ?1 AND f.size = ?4 AND EXISTS (SELECT 1 FROM hashes h \
                     WHERE h.file_id = f.id AND h.algo = ?2 AND h.value = ?3) \
                     AND ?2 = (SELECT p.algo FROM hashes p WHERE p.file_id = f.id \
                     ORDER BY {}, p.algo LIMIT 1)",
                    algo_rank("p.algo")
                ),
                params![self.source_id, algo, value, size],
            )?;
            groups.push(DuplicateGroup {
                hash: String::from_utf8_lossy(&value).into_owned(),
                algo,
                size: size as u64,
                files,
            });
        }
        Ok(groups)
    }

    /// Duplicate groups keyed by digest, with the paths (as text) of each.
    pub fn find_duplicates(&self) -> Result<HashMap<String, Vec<String>>> {
        let mut out: HashMap<String, Vec<String>> = HashMap::new();
        for group in self.duplicate_groups()? {
            out.entry(group.hash)
                .or_default()
                .extend(group.files.iter().map(FileRow::key));
        }
        Ok(out)
    }

    /// Rows of this bucket with `hash` under any algorithm.
    pub fn find_by_hash(&self, hash: &str) -> Result<Vec<FileRow>> {
        let conn = lock(&self.conn)?;
        load_rows(
            &conn,
            "f.source_id = ?1 AND EXISTS (SELECT 1 FROM hashes h \
             WHERE h.file_id = f.id AND h.value = ?2)",
            params![self.source_id, hash.as_bytes()],
        )
    }

    /// Rows of this bucket with exactly `size` bytes.
    pub fn find_by_size(&self, size: u64) -> Result<Vec<FileRow>> {
        let conn = lock(&self.conn)?;
        load_rows(
            &conn,
            "f.source_id = ?1 AND f.size = ?2",
            params![self.source_id, size as i64],
        )
    }
}

/// A file row with the name of the source it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourcedRow {
    pub source: String,
    pub row: FileRow,
}

/// Files in at least two different sources with the same size and MD5, the
/// digest cloud providers list most often (SmugMug's `ArchivedMD5`, Drive,
/// S3). Evidence for a report: nothing acts on these groups.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrossSourceGroup {
    pub md5: String,
    pub size: u64,
    /// At least two rows from at least two sources, sorted by source, path.
    pub files: Vec<SourcedRow>,
}

impl DB {
    /// Groups of files that share `(size, md5)` across sources. Groups whose
    /// files all sit in one source are left out: `Bucket::duplicate_groups`
    /// reports those, by the source's preferred digest.
    pub fn cross_source_groups(&self) -> Result<Vec<CrossSourceGroup>> {
        let conn = lock(&self.conn)?;
        let mut stmt = conn.prepare_cached(
            "SELECT h.value, f.size FROM files f JOIN hashes h ON h.file_id = f.id \
             WHERE h.algo = 'md5' \
             GROUP BY h.value, f.size \
             HAVING count(DISTINCT f.source_id) > 1 \
             ORDER BY h.value, f.size",
        )?;
        let keys = stmt
            .query_map([], |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, i64>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut members = conn.prepare_cached(&format!(
            "SELECT s.name, {FILE_COLUMNS} FROM files f \
             JOIN sources s ON s.id = f.source_id \
             JOIN hashes h ON h.file_id = f.id \
             WHERE h.algo = 'md5' AND h.value = ?1 AND f.size = ?2 \
             ORDER BY s.name, f.path"
        ))?;
        let mut groups = Vec::with_capacity(keys.len());
        for (value, size) in keys {
            let rows = members
                .query_map(params![value, size], |r| {
                    Ok((r.get::<_, String>(0)?, file_row_at(r, 1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut files = Vec::with_capacity(rows.len());
            for (source, (id, mut row)) in rows {
                attach_details(&conn, &mut row, id)?;
                files.push(SourcedRow { source, row });
            }
            groups.push(CrossSourceGroup {
                md5: String::from_utf8_lossy(&value).into_owned(),
                size: size as u64,
                files,
            });
        }
        Ok(groups)
    }
}

/// A file with capture metadata, without its other columns: the input of
/// same-moment grouping ([`crate::similarity`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedFile {
    pub file_id: i64,
    pub source: String,
    pub capture: Capture,
    /// BLAKE3 digest (content identity); None for rows without one.
    pub blake3: Option<String>,
}

impl DB {
    /// Files whose capture `time` (to the second) is shared by at least one
    /// other file, in any source; sorted by time, source, path. Everything
    /// else cannot be part of a same-moment group, so it is not loaded.
    pub fn shared_time_captures(&self) -> Result<Vec<CapturedFile>> {
        let conn = lock(&self.conn)?;
        // Column order as in CAPTURE_COLUMNS, for capture_at.
        let mut stmt = conn.prepare_cached(
            "SELECT f.id, s.name, \
               c.kind, c.time, c.subsec, c.utc_offset, c.make, c.model, c.serial, h.value \
             FROM captures c JOIN files f ON f.id = c.file_id \
             JOIN sources s ON s.id = f.source_id \
             LEFT JOIN hashes h ON h.file_id = f.id AND h.algo = 'blake3' \
             WHERE c.time IN (SELECT time FROM captures GROUP BY time HAVING count(*) > 1) \
             ORDER BY c.time, s.name, f.path",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(CapturedFile {
                    file_id: r.get(0)?,
                    source: r.get(1)?,
                    capture: capture_at(r, 2)?,
                    blake3: r
                        .get::<_, Option<Vec<u8>>>(9)?
                        .map(|v| String::from_utf8_lossy(&v).into_owned()),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// The rows with the given ids (with hashes and capture) and their
    /// source names, in the order of `ids`. Unknown ids are skipped.
    pub fn rows_by_id(&self, ids: &[i64]) -> Result<Vec<SourcedRow>> {
        let conn = lock(&self.conn)?;
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT s.name, {FILE_COLUMNS} FROM files f \
             JOIN sources s ON s.id = f.source_id WHERE f.id = ?1"
        ))?;
        let mut out = Vec::with_capacity(ids.len());
        for &id in ids {
            let found = stmt
                .query_row([id], |r| Ok((r.get::<_, String>(0)?, file_row_at(r, 1)?)))
                .optional()?;
            if let Some((source, (id, mut row))) = found {
                attach_details(&conn, &mut row, id)?;
                out.push(SourcedRow { source, row });
            }
        }
        Ok(out)
    }
}
