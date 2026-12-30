//! Similarity stage 1 (plan 002 P13): images that look alike by their
//! perceptual hash ([`super::phash`]).
//!
//! Two parts:
//! - [`hash_source_images`], run by the scan after a complete listing of a
//!   source that opts in ([`crate::storage::Source::phash_images`]): reads
//!   every image whose content has no hash yet through `Source::open`,
//!   decodes and hashes it, and stores the result per BLAKE3 digest
//!   (`phashes`). Identical copies are hashed once; rescans reuse the rows.
//!   Files of other types are never opened, so scans of non-image trees do
//!   no extra work.
//! - [`similar_image_review`], run by `plan`: groups the hashes within a
//!   Hamming threshold ([`super::group`], czkawka's parent assignment over a
//!   BK-tree) and emits one `similar-image` review item per group with at
//!   least two different contents. Byte-identical copies are one content:
//!   they are exact duplicates (the plan's groups), listed in a review item
//!   only next to a different content that looks alike.

use anyhow::{Result, bail};
use futures_util::StreamExt;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use tokio::io::AsyncReadExt;
use tracing::{debug, info, warn};

use super::group::group_hashes;
use super::phash::{self, MAX_IMAGE_BYTES, PROFILE};
use crate::db::{DB, PhashOutcome, PhashRecord, PhashedFile};
use crate::plan::{FileEvidence, ReviewFile, ReviewItem};
use crate::storage::Source;

/// `kind` of a similar-image review item.
pub const KIND_SIMILAR_IMAGE: &str = "similar-image";

/// Default Hamming threshold (bits of 64): see `docs/similarity-options-2026.md`
/// §5 (start at 8, to be tuned by the P14 evaluation). The generated
/// fixtures (resized, recompressed, 4% cropped) land at 0-4 bits, unrelated
/// scenes at 20 or more.
pub const DEFAULT_PHASH_THRESHOLD: u32 = 8;

/// Largest threshold accepted: beyond a quarter of the bits, unrelated
/// images match routinely.
pub const MAX_PHASH_THRESHOLD: u32 = 16;

/// Records written per transaction.
const BATCH: usize = 256;

/// What the image pass of one scan did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PhashReport {
    /// Files of the source with an image extension.
    pub images: usize,
    /// Contents decoded and hashed now (each content once, whatever the
    /// number of its copies), failures included.
    pub computed: usize,
    /// Of `computed`, contents that could not be decoded.
    pub failed: usize,
    /// Image files whose content already had a hash (reused).
    pub reused: usize,
    /// Image files that could not be read (open or read error), or whose
    /// content changed since the listing; tried again on the next scan.
    pub unreadable: usize,
    /// Image files without a digest that could identify their content, or
    /// remote files too large to decode (never downloaded).
    pub skipped: usize,
}

/// One content to read: a file holding it, and what is known about it.
struct Job {
    path: Vec<u8>,
    size: u64,
    /// The listed BLAKE3 (local files, archive members).
    blake3: Option<String>,
    /// The listed other digest (remote files without BLAKE3).
    digest: Option<(String, String)>,
}

/// How a job ended.
enum Done {
    Record(PhashRecord),
    Unreadable,
}

async fn read_all(source: &dyn Source, path: &[u8]) -> Result<Vec<u8>> {
    let reader = source.open(path).await?;
    let mut bytes = Vec::new();
    reader
        .take(MAX_IMAGE_BYTES + 1)
        .read_to_end(&mut bytes)
        .await?;
    Ok(bytes)
}

async fn run(source: &dyn Source, job: Job) -> Done {
    let shown = String::from_utf8_lossy(&job.path).into_owned();
    let failed = |blake3: String, why: String| {
        Done::Record(PhashRecord {
            blake3,
            outcome: PhashOutcome::Failed(why),
            alias: None,
        })
    };
    if job.size > MAX_IMAGE_BYTES
        && let Some(b3) = &job.blake3
    {
        return failed(b3.clone(), format!("larger than {MAX_IMAGE_BYTES} bytes"));
    }
    let bytes = match read_all(source, &job.path).await {
        Ok(b) => b,
        Err(e) => {
            warn!("Cannot read {shown} for its perceptual hash: {e:#}");
            return Done::Unreadable;
        }
    };
    let actual = blake3::hash(&bytes).to_hex().to_string();
    if bytes.len() as u64 != job.size || job.blake3.as_ref().is_some_and(|b| *b != actual) {
        warn!("{shown} changed since it was listed: perceptual hash left for the next scan");
        return Done::Unreadable;
    }
    let alias = job.digest.map(|(algo, value)| (algo, value, job.size));
    let outcome = match tokio::task::spawn_blocking(move || phash::hash_bytes(&bytes)).await {
        Ok(Ok(h)) => PhashOutcome::Hashed {
            phash: phash::to_hex(h.phash),
            width: h.width,
            height: h.height,
        },
        Ok(Err(e)) => {
            debug!("No perceptual hash for {shown}: {e:#}");
            PhashOutcome::Failed(format!("{e:#}"))
        }
        Err(e) => PhashOutcome::Failed(format!("decoder panicked: {e}")),
    };
    Done::Record(PhashRecord {
        blake3: actual,
        outcome,
        alias,
    })
}

/// Hash the images of `source` whose content has no hash yet (see the
/// module docs). Read errors are counted and logged, never fatal; index
/// errors are returned.
pub async fn hash_source_images(source: &dyn Source, db: &DB) -> Result<PhashReport> {
    let mut report = PhashReport::default();
    let mut jobs = Vec::new();
    let mut queued: BTreeSet<String> = BTreeSet::new();
    let mut queued_digests: BTreeSet<(String, String, u64)> = BTreeSet::new();
    for c in db.phash_candidates(source.name(), PROFILE)? {
        if !phash::is_phash_key(&c.path) {
            continue;
        }
        report.images += 1;
        match (c.blake3, c.digest) {
            (Some(_), _) if c.hashed => report.reused += 1,
            (Some(b3), _) => {
                if queued.insert(b3.clone()) {
                    jobs.push(Job {
                        path: c.path,
                        size: c.size,
                        blake3: Some(b3),
                        digest: None,
                    });
                }
            }
            // Not downloaded again and again only to be refused.
            (None, Some(_)) if c.size > MAX_IMAGE_BYTES => report.skipped += 1,
            (None, Some((algo, value))) => {
                if queued_digests.insert((algo.clone(), value.clone(), c.size)) {
                    jobs.push(Job {
                        path: c.path,
                        size: c.size,
                        blake3: None,
                        digest: Some((algo, value)),
                    });
                }
            }
            (None, None) => report.skipped += 1,
        }
    }
    if jobs.is_empty() {
        debug!(
            "Perceptual hashes of '{}': nothing new ({} images, {} reused)",
            source.name(),
            report.images,
            report.reused
        );
        return Ok(report);
    }

    let workers = std::thread::available_parallelism().map_or(4, |n| n.get());
    let mut results = futures_util::stream::iter(jobs)
        .map(|job| run(source, job))
        .buffer_unordered(workers);
    let mut batch = Vec::with_capacity(BATCH);
    while let Some(done) = results.next().await {
        match done {
            Done::Unreadable => report.unreadable += 1,
            Done::Record(r) => {
                report.computed += 1;
                if matches!(r.outcome, PhashOutcome::Failed(_)) {
                    report.failed += 1;
                }
                batch.push(r);
                if batch.len() >= BATCH {
                    db.store_phashes(PROFILE, &batch)?;
                    batch.clear();
                }
            }
        }
    }
    db.store_phashes(PROFILE, &batch)?;
    info!(
        "Perceptual hashes of '{}': {} computed ({} not decodable), {} reused, {} unreadable",
        source.name(),
        report.computed,
        report.failed,
        report.reused,
        report.unreadable
    );
    Ok(report)
}

/// Stable id of a group of contents: the first 32 hex digits of the BLAKE3
/// hash of the kind and the sorted content digests. The same contents keep
/// their id across scans and plans, whichever files hold them.
pub fn group_id(contents: &BTreeSet<&str>) -> String {
    let text = json!([KIND_SIMILAR_IMAGE, contents]).to_string();
    blake3::hash(text.as_bytes()).to_hex()[..32].to_string()
}

/// Similar-image review items over every source of the index (archives
/// and remotes included: review items are never acted on). Deterministic:
/// items by their first file (source, path), files by source and path.
pub fn similar_image_review(db: &DB, threshold: u32) -> Result<Vec<ReviewItem>> {
    if threshold > MAX_PHASH_THRESHOLD {
        bail!(
            "phash_threshold {threshold} is too large (at most {MAX_PHASH_THRESHOLD} of 64 bits; \
             default {DEFAULT_PHASH_THRESHOLD})"
        );
    }
    let files = db.phashed_files(PROFILE)?;
    // Content -> its hash row; hash -> contents.
    let mut contents: BTreeMap<&str, &PhashedFile> = BTreeMap::new();
    for f in &files {
        contents.entry(f.blake3.as_str()).or_insert(f);
    }
    let mut by_hash: BTreeMap<u64, BTreeSet<&str>> = BTreeMap::new();
    for (b3, f) in &contents {
        match phash::from_hex(&f.phash) {
            Some(h) => {
                by_hash.entry(h).or_default().insert(b3);
            }
            None => warn!(
                "Ignoring malformed perceptual hash {:?} in the index",
                f.phash
            ),
        }
    }
    let counts: BTreeMap<u64, usize> = by_hash.iter().map(|(h, c)| (*h, c.len())).collect();

    let mut items = Vec::new();
    for group in group_hashes(&counts, threshold) {
        let mut members = Vec::new();
        let mut ids: BTreeSet<&str> = BTreeSet::new();
        let mut max_distance = 0;
        for (hash, distance) in group.members() {
            max_distance = max_distance.max(distance);
            for &b3 in &by_hash[&hash] {
                ids.insert(b3);
                let f = contents[b3];
                let mut m = serde_json::Map::new();
                m.insert("blake3".into(), json!(b3));
                m.insert("phash".into(), json!(phash::to_hex(hash)));
                m.insert("distance".into(), json!(distance));
                if let (Some(w), Some(h)) = (f.width, f.height) {
                    m.insert("width".into(), json!(w));
                    m.insert("height".into(), json!(h));
                }
                members.push((distance, hash, b3.to_string(), m));
            }
        }
        members.sort_by(|a, b| (a.0, a.1, &a.2).cmp(&(b.0, b.1, &b.2)));
        let file_ids: Vec<i64> = files
            .iter()
            .filter(|f| ids.contains(f.blake3.as_str()))
            .map(|f| f.file_id)
            .collect();
        let rows = db.rows_by_id(&file_ids)?;
        let mut evidence = BTreeMap::new();
        evidence.insert("phash".to_string(), json!(phash::to_hex(group.parent)));
        evidence.insert("threshold".to_string(), json!(threshold));
        evidence.insert("max_distance".to_string(), json!(max_distance));
        evidence.insert("profile".to_string(), json!(PROFILE));
        evidence.insert(
            "contents".to_string(),
            json!(members.into_iter().map(|m| m.3).collect::<Vec<_>>()),
        );
        items.push(ReviewItem {
            id: group_id(&ids),
            kind: KIND_SIMILAR_IMAGE.to_string(),
            reason: format!(
                "{} files with {} different contents look alike (perceptual hash within {} of \
                 64 bits, threshold {})",
                rows.len(),
                ids.len(),
                max_distance,
                threshold
            ),
            files: rows
                .iter()
                .map(|r| ReviewFile {
                    source: r.source.clone(),
                    file: FileEvidence::from_row(&r.row),
                })
                .collect(),
            evidence,
        });
    }
    items.sort_by(|a, b| {
        let first = |i: &ReviewItem| {
            i.files
                .first()
                .map(|f| (f.source.clone(), f.file.path.clone()))
        };
        first(a).cmp(&first(b)).then_with(|| a.id.cmp(&b.id))
    });
    Ok(items)
}
