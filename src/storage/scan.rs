//! The scan loop: list a [`Source`] and write its entries to the index.

use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use std::path::Path;
use tracing::{info, warn};

use super::Source;
use crate::db::{Bucket, DB, PruneLimit};
use crate::similarity::{PhashReport, hash_source_images};

/// What one scan of one source did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScanReport {
    /// Entries the source listed (and the index now holds).
    pub entries: usize,
    /// Rows under the scan root that the listing no longer contained.
    pub pruned: usize,
    /// The perceptual-hash pass over the source's images (all zero when the
    /// source does not opt in, [`Source::phash_images`]).
    pub images: PhashReport,
}

/// How a scan treats a large prune.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ScanOptions {
    /// Prune however many rows a complete listing no longer contains, also
    /// on sources that guard prunes ([`Source::guard_prune`]). Default
    /// false: such a source keeps the rows when the prune exceeds
    /// [`PruneLimit::default`].
    pub accept_removals: bool,
}

/// Refuse a root that is an ancestor or a descendant of a different root
/// already indexed in the same bucket. Rescanning the same root is fine; a
/// nested root would mix two scans of the same files under different roots.
fn check_overlap(root: &Path, bucket: &Bucket) -> Result<()> {
    for existing in bucket.scan_roots()? {
        if existing != root && (root.starts_with(&existing) || existing.starts_with(root)) {
            bail!(
                "Scan root {} overlaps {}, which is already indexed in bucket '{}'. \
                 Rescan {} itself, or use a separate --db-file.",
                root.display(),
                existing.display(),
                bucket.name(),
                existing.display()
            );
        }
    }
    Ok(())
}

/// Scan `source` into its bucket of `db`. Entries are written in batches as
/// they arrive. When the listing ends, index rows under the source's scan
/// root that it did not contain are removed. When the listing fails, the
/// entries already seen stay, nothing is pruned, the scan is recorded as
/// aborted and the error is returned.
///
/// After a complete listing, a source that opts in
/// ([`Source::phash_images`]) gets its images without a perceptual hash
/// read and hashed ([`hash_source_images`]); a failed listing skips that.
pub async fn scan_source(source: &dyn Source, db: &DB) -> Result<ScanReport> {
    scan_source_with(source, db, ScanOptions::default()).await
}

/// [`scan_source`] with options. A source that guards prunes
/// ([`Source::guard_prune`]) keeps its rows when a complete listing would
/// prune more than [`PruneLimit::default`] of them, unless
/// `options.accept_removals`: the scan is then recorded as aborted and the
/// error (a [`crate::db::PruneHeld`]) says how to accept the removals.
pub async fn scan_source_with(
    source: &dyn Source,
    db: &DB,
    options: ScanOptions,
) -> Result<ScanReport> {
    let bucket = db.source_bucket(source.name(), source.kind())?;
    let root = source.scan_root();
    if let Some(root) = root {
        check_overlap(root, &bucket)?;
    }
    info!(
        "Scanning source '{}' ({}){}",
        source.name(),
        source.kind(),
        root.map(|r| format!(" at {}", r.display()))
            .unwrap_or_default()
    );

    let mut writer = bucket.begin_scan(root)?;
    let mut stream = source.list();
    let mut entries = 0usize;
    while let Some(item) = stream.next().await {
        match item {
            Ok(entry) => {
                if entry.source != source.name() {
                    bail!(
                        "source '{}' listed an entry of source '{}'",
                        source.name(),
                        entry.source
                    );
                }
                writer.put(entry.to_row())?;
                entries += 1;
            }
            Err(e) => {
                drop(stream);
                let kept = writer.abort()?;
                warn!(
                    "Listing of '{}' failed after {} entries; kept them, pruned nothing",
                    source.name(),
                    kept.written
                );
                return Err(e).with_context(|| {
                    format!(
                        "Scan of '{}' is incomplete ({} entries indexed, nothing removed)",
                        source.name(),
                        kept.written
                    )
                });
            }
        }
    }
    drop(stream);

    let limit = (source.guard_prune() && !options.accept_removals).then(PruneLimit::default);
    let summary = writer.finish_limited(limit).with_context(|| {
        format!(
            "Scan of '{}' kept its old entries ({} listed, nothing removed)",
            source.name(),
            entries
        )
    })?;
    if summary.pruned > 0 {
        info!(
            "Removed {} index entries of '{}' that are gone",
            summary.pruned,
            source.name()
        );
    }
    info!("Scan of '{}' complete: {} entries", source.name(), entries);
    let images = if source.phash_images() {
        hash_source_images(source, db).await?
    } else {
        PhashReport::default()
    };
    Ok(ScanReport {
        entries,
        pruned: summary.pruned,
        images,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::local::LocalSource;
    use crate::storage::{Caps, Entry, EntryStream, HashKind, Reader};
    use async_trait::async_trait;
    use futures_util::stream;
    use std::fs;

    /// In-test remote source: lists fixed entries, optionally failing after
    /// them.
    struct FakeSource {
        name: String,
        entries: Vec<Entry>,
        fail: bool,
        guard: bool,
    }

    #[async_trait]
    impl Source for FakeSource {
        fn name(&self) -> &str {
            &self.name
        }
        fn kind(&self) -> &'static str {
            "fake"
        }
        fn caps(&self) -> Caps {
            Caps {
                hashes: vec![HashKind::Md5],
                ..Caps::default()
            }
        }
        fn list(&self) -> EntryStream<'_> {
            let mut items: Vec<Result<Entry>> = self.entries.iter().cloned().map(Ok).collect();
            if self.fail {
                items.push(Err(anyhow::anyhow!("listing failed: rate limited")));
            }
            stream::iter(items).boxed()
        }
        async fn open(&self, _path: &[u8]) -> Result<Reader> {
            bail!("fake source has no content")
        }
        fn guard_prune(&self) -> bool {
            self.guard
        }
    }

    fn fake(name: &str, entries: Vec<Entry>, fail: bool) -> FakeSource {
        FakeSource {
            name: name.to_string(),
            entries,
            fail,
            guard: false,
        }
    }

    /// A guarded fake source listing `n` entries named `f0000`...
    fn guarded(n: usize) -> FakeSource {
        let entries = (0..n)
            .map(|i| {
                let key = format!("f{i:04}");
                Entry::new("cloud", key.as_str(), 1).with_hash(HashKind::Md5, &key)
            })
            .collect();
        FakeSource {
            guard: true,
            ..fake("cloud", entries, false)
        }
    }

    fn count(db: &DB) -> usize {
        db.bucket("cloud").unwrap().count().unwrap()
    }

    /// DoD (P21): a guarded source whose complete listing lost many rows
    /// keeps them; accepting the removals prunes them.
    #[tokio::test]
    async fn test_guarded_source_holds_back_a_large_prune() {
        let db = DB::open_in_memory().unwrap();
        assert_eq!(
            scan_source(&guarded(1000), &db).await.unwrap().entries,
            1000
        );

        // 150 of 1000 gone (15% > 10%, >= 100 rows): held back.
        let err = scan_source(&guarded(850), &db).await.unwrap_err();
        let held = err
            .downcast_ref::<crate::db::PruneHeld>()
            .unwrap_or_else(|| panic!("{err:#}"));
        assert_eq!((held.written, held.stale), (850, 150));
        assert!(format!("{err:#}").contains("--accept-removals"), "{err:#}");
        assert_eq!(count(&db), 1000);

        // A small drop (5%) prunes as usual.
        assert_eq!(scan_source(&guarded(950), &db).await.unwrap().pruned, 50);
        assert_eq!(count(&db), 950);

        // Accepting the removals prunes a large drop too.
        let accept = ScanOptions {
            accept_removals: true,
        };
        let report = scan_source_with(&guarded(500), &db, accept).await.unwrap();
        assert_eq!(report.pruned, 450);
        assert_eq!(count(&db), 500);
    }

    /// Below the row minimum a large ratio still prunes, and unguarded
    /// sources (local trees) are never held back.
    #[tokio::test]
    async fn test_small_or_unguarded_prunes_are_not_held() {
        let db = DB::open_in_memory().unwrap();
        scan_source(&guarded(150), &db).await.unwrap();
        // 99 of 150 gone: 66%, but under 100 rows.
        assert_eq!(scan_source(&guarded(51), &db).await.unwrap().pruned, 99);

        let db = DB::open_in_memory().unwrap();
        let unguarded = |n| FakeSource {
            guard: false,
            ..guarded(n)
        };
        scan_source(&unguarded(1000), &db).await.unwrap();
        assert_eq!(scan_source(&unguarded(10), &db).await.unwrap().pruned, 990);
    }

    /// DoD: a local file and an entry of another source with the same size
    /// and MD5 form one cross-source group.
    #[tokio::test]
    async fn test_local_file_and_remote_entry_group_by_size_and_md5() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("photo.jpg"), b"same bytes").unwrap();
        fs::write(temp.path().join("other.jpg"), b"different").unwrap();
        let db = DB::open_in_memory().unwrap();

        let local = LocalSource::new("local", temp.path()).unwrap();
        assert_eq!(scan_source(&local, &db).await.unwrap().entries, 2);

        // MD5 of "same bytes", as a provider (e.g. SmugMug ArchivedMD5)
        // would list it, under a remote key.
        let md5 =
            crate::storage::hash::hash_all(&b"same bytes"[..]).unwrap()[&HashKind::Md5].clone();
        let remote = fake(
            "cloud",
            vec![
                Entry::new("cloud", "Albums/2024/photo.jpg", 10).with_hash(HashKind::Md5, &md5),
                // Same MD5, wrong size: not a match.
                Entry::new("cloud", "Albums/2024/bad.jpg", 11).with_hash(HashKind::Md5, &md5),
            ],
            false,
        );
        scan_source(&remote, &db).await.unwrap();

        let groups = db.cross_source_groups().unwrap();
        assert_eq!(groups.len(), 1, "{groups:?}");
        assert_eq!((groups[0].md5.as_str(), groups[0].size), (md5.as_str(), 10));
        let members: Vec<(String, String)> = groups[0]
            .files
            .iter()
            .map(|f| (f.source.clone(), f.row.key()))
            .collect();
        let local_key = fs::canonicalize(temp.path().join("photo.jpg"))
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert_eq!(
            members,
            vec![
                ("cloud".to_string(), "Albums/2024/photo.jpg".to_string()),
                ("local".to_string(), local_key)
            ]
        );
        // Neither bucket has a within-source duplicate.
        assert!(
            db.bucket("local")
                .unwrap()
                .duplicate_groups()
                .unwrap()
                .is_empty()
        );
        assert!(
            db.bucket("cloud")
                .unwrap()
                .duplicate_groups()
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn test_failed_listing_keeps_rows_and_prunes_nothing() {
        let db = DB::open_in_memory().unwrap();
        let first = fake(
            "cloud",
            vec![
                Entry::new("cloud", "a", 1).with_hash(HashKind::Md5, "a"),
                Entry::new("cloud", "b", 1).with_hash(HashKind::Md5, "b"),
            ],
            false,
        );
        scan_source(&first, &db).await.unwrap();

        // The next listing sees only "c" before failing: "a" and "b" may
        // still exist, so they must stay.
        let partial = fake(
            "cloud",
            vec![Entry::new("cloud", "c", 1).with_hash(HashKind::Md5, "c")],
            true,
        );
        let err = scan_source(&partial, &db).await.unwrap_err();
        assert!(format!("{err:#}").contains("rate limited"), "{err:#}");
        assert!(format!("{err:#}").contains("incomplete"), "{err:#}");
        let keys: Vec<String> = db
            .bucket("cloud")
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .map(|r| r.key())
            .collect();
        assert_eq!(keys, vec!["a", "b", "c"]);

        // A complete listing prunes again.
        let full = fake(
            "cloud",
            vec![Entry::new("cloud", "c", 1).with_hash(HashKind::Md5, "c")],
            false,
        );
        assert_eq!(scan_source(&full, &db).await.unwrap().pruned, 2);
    }

    #[tokio::test]
    async fn test_scan_refuses_source_of_another_kind_in_bucket() {
        let temp = tempfile::tempdir().unwrap();
        let db = DB::open_in_memory().unwrap();
        scan_source(&LocalSource::new("photos", temp.path()).unwrap(), &db)
            .await
            .unwrap();
        let err = scan_source(&fake("photos", vec![], false), &db)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("kind 'local'"), "{err}");
    }

    #[tokio::test]
    async fn test_scan_refuses_entries_of_another_source() {
        let db = DB::open_in_memory().unwrap();
        let src = fake("cloud", vec![Entry::new("elsewhere", "x", 1)], false);
        assert!(scan_source(&src, &db).await.is_err());
    }
}
