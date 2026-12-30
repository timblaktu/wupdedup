//! Perceptual hashes and content aliases (tables `phashes`,
//! `content_aliases`): what the scan's image pass reads and writes, and
//! what similar-image grouping reads.

use anyhow::{Result, bail};
use rusqlite::{OptionalExtension, params};

use super::{DB, Mode, PREFERRED_ALGOS, lock};

/// SQL expression: the BLAKE3 digest of file `f`, from its own hashes or,
/// for files listed without one, from `content_aliases` by its other
/// digests and size. NULL when unknown.
const CONTENT_SQL: &str = "coalesce(\
     (SELECT h.value FROM hashes h WHERE h.file_id = f.id AND h.algo = 'blake3'), \
     (SELECT a.blake3 FROM hashes h JOIN content_aliases a \
        ON a.algo = h.algo AND a.value = h.value AND a.size = f.size \
      WHERE h.file_id = f.id ORDER BY a.algo LIMIT 1))";

fn text(value: Option<Vec<u8>>) -> Option<String> {
    value.map(|v| String::from_utf8_lossy(&v).into_owned())
}

/// A file of one source, as the image pass sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhashCandidate {
    pub path: Vec<u8>,
    pub size: u64,
    /// Its BLAKE3 digest (own or via an alias), when known.
    pub blake3: Option<String>,
    /// A hash row of `PHASH profile` exists for `blake3` (computed or
    /// failed): nothing to do.
    pub hashed: bool,
    /// The file's preferred non-BLAKE3 digest `(algo, hex)`, for files
    /// without a known BLAKE3: the alias key learned on download.
    pub digest: Option<(String, String)>,
}

/// The outcome of hashing one content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PhashOutcome {
    Hashed {
        phash: String,
        width: u32,
        height: u32,
    },
    Failed(String),
}

/// One row for `phashes`, plus the alias that led to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhashRecord {
    pub blake3: String,
    pub outcome: PhashOutcome,
    /// `(algo, hex, size)`: the file's other digest, stored in
    /// `content_aliases` -> `blake3`.
    pub alias: Option<(String, String, u64)>,
}

/// A file whose content has a perceptual hash: the input of similar-image
/// grouping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhashedFile {
    pub file_id: i64,
    pub source: String,
    pub blake3: String,
    pub phash: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

impl DB {
    /// Every file of source `source`, sorted by path, with its content
    /// digest and whether a `profile` hash exists for it. Callers filter
    /// by name (image extensions).
    pub fn phash_candidates(&self, source: &str, profile: &str) -> Result<Vec<PhashCandidate>> {
        let conn = lock(&self.conn)?;
        let digest_algos = PREFERRED_ALGOS
            .iter()
            .filter(|a| **a != "blake3")
            .map(|a| format!("'{a}'"))
            .collect::<Vec<_>>()
            .join(", ");
        let rank = {
            let mut sql = String::from("CASE h.algo");
            for (i, a) in PREFERRED_ALGOS.iter().enumerate() {
                sql.push_str(&format!(" WHEN '{a}' THEN {i}"));
            }
            sql.push_str(" END");
            sql
        };
        let sql = format!(
            "SELECT c.path, c.size, c.content, \
               EXISTS (SELECT 1 FROM phashes p WHERE p.blake3 = c.content AND p.profile = ?2), \
               (SELECT h.algo FROM hashes h WHERE h.file_id = c.id AND h.algo IN ({digest_algos}) \
                ORDER BY {rank} LIMIT 1), \
               (SELECT h.value FROM hashes h WHERE h.file_id = c.id AND h.algo IN ({digest_algos}) \
                ORDER BY {rank} LIMIT 1) \
             FROM (SELECT f.id AS id, f.path AS path, f.size AS size, {CONTENT_SQL} AS content \
                   FROM files f JOIN sources s ON s.id = f.source_id WHERE s.name = ?1) c \
             ORDER BY c.path"
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        let rows = stmt
            .query_map(params![source, profile], |r| {
                let algo: Option<String> = r.get(4)?;
                let value = text(r.get(5)?);
                Ok(PhashCandidate {
                    path: r.get(0)?,
                    size: r.get::<_, i64>(1)? as u64,
                    blake3: text(r.get(2)?),
                    hashed: r.get(3)?,
                    digest: algo.zip(value),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Store perceptual hash outcomes (and the aliases that led to them)
    /// in one transaction. An existing row for the same content and
    /// profile is kept.
    pub fn store_phashes(&self, profile: &str, records: &[PhashRecord]) -> Result<()> {
        if self.mode != Mode::ReadWrite {
            bail!("index is open read-only");
        }
        let mut conn = lock(&self.conn)?;
        let tx = conn.transaction()?;
        {
            let mut ins = tx.prepare_cached(
                "INSERT INTO phashes (blake3, profile, phash, width, height, error) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT (blake3, profile) DO NOTHING",
            )?;
            let mut alias = tx.prepare_cached(
                "INSERT INTO content_aliases (algo, value, size, blake3) VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT (algo, value, size) DO UPDATE SET blake3 = excluded.blake3",
            )?;
            for r in records {
                let (phash, width, height, error) = match &r.outcome {
                    PhashOutcome::Hashed {
                        phash,
                        width,
                        height,
                    } => (Some(phash.as_str()), Some(*width), Some(*height), None),
                    PhashOutcome::Failed(e) => (None, None, None, Some(e.as_str())),
                };
                ins.execute(params![
                    r.blake3.as_bytes(),
                    profile,
                    phash,
                    width,
                    height,
                    error
                ])?;
                if let Some((algo, value, size)) = &r.alias {
                    alias.execute(params![
                        algo,
                        value.as_bytes(),
                        *size as i64,
                        r.blake3.as_bytes()
                    ])?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// The stored outcome for `blake3` under `profile`.
    pub fn phash_of(&self, blake3: &str, profile: &str) -> Result<Option<PhashOutcome>> {
        let conn = lock(&self.conn)?;
        let row = conn
            .prepare_cached(
                "SELECT phash, width, height, error FROM phashes \
                 WHERE blake3 = ?1 AND profile = ?2",
            )?
            .query_row(params![blake3.as_bytes(), profile], |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, Option<u32>>(1)?,
                    r.get::<_, Option<u32>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                ))
            })
            .optional()?;
        Ok(row.map(|(phash, w, h, error)| match phash {
            Some(phash) => PhashOutcome::Hashed {
                phash,
                width: w.unwrap_or(0),
                height: h.unwrap_or(0),
            },
            None => PhashOutcome::Failed(error.unwrap_or_default()),
        }))
    }

    /// Number of `phashes` rows of `profile` (computed or failed).
    pub fn phash_count(&self, profile: &str) -> Result<usize> {
        let conn = lock(&self.conn)?;
        let n: i64 = conn
            .prepare_cached("SELECT count(*) FROM phashes WHERE profile = ?1")?
            .query_row([profile], |r| r.get(0))?;
        Ok(n as usize)
    }

    /// Every file of every source whose content has a `profile` hash,
    /// sorted by source and path.
    pub fn phashed_files(&self, profile: &str) -> Result<Vec<PhashedFile>> {
        let conn = lock(&self.conn)?;
        let sql = format!(
            "SELECT c.id, c.source, c.content, p.phash, p.width, p.height \
             FROM (SELECT f.id AS id, s.name AS source, f.path AS path, {CONTENT_SQL} AS content \
                   FROM files f JOIN sources s ON s.id = f.source_id) c \
             JOIN phashes p ON p.blake3 = c.content AND p.profile = ?1 \
             WHERE p.phash IS NOT NULL \
             ORDER BY c.source, c.path"
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        let rows = stmt
            .query_map([profile], |r| {
                Ok(PhashedFile {
                    file_id: r.get(0)?,
                    source: r.get(1)?,
                    blake3: String::from_utf8_lossy(&r.get::<_, Vec<u8>>(2)?).into_owned(),
                    phash: r.get(3)?,
                    width: r.get(4)?,
                    height: r.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }
}
