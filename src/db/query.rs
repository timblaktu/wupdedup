//! Read queries over one source.

use anyhow::Result;
use rusqlite::params;
use std::collections::HashMap;

use super::{Bucket, FileRow, load_rows, lock};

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
    /// `(algo, digest, size)`. Rows of other buckets never join a group, so
    /// a SmugMug key is never acted on as a local path.
    pub fn duplicate_groups(&self) -> Result<Vec<DuplicateGroup>> {
        let conn = lock(&self.conn)?;
        let mut stmt = conn.prepare_cached(
            "SELECT h.algo, h.value, f.size \
             FROM files f JOIN hashes h ON h.file_id = f.id \
             WHERE f.source_id = ?1 \
             GROUP BY h.algo, h.value, f.size \
             HAVING count(*) > 1 \
             ORDER BY h.algo, h.value, f.size",
        )?;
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
                "f.source_id = ?1 AND f.size = ?4 AND EXISTS (SELECT 1 FROM hashes h \
                 WHERE h.file_id = f.id AND h.algo = ?2 AND h.value = ?3)",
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
    #[allow(dead_code)] // library API; main.rs uses duplicate_groups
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
    #[allow(dead_code)] // library API; unused by main.rs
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
    #[allow(dead_code)] // library API; unused by main.rs
    pub fn find_by_size(&self, size: u64) -> Result<Vec<FileRow>> {
        let conn = lock(&self.conn)?;
        load_rows(
            &conn,
            "f.source_id = ?1 AND f.size = ?2",
            params![self.source_id, size as i64],
        )
    }
}
