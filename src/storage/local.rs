//! Local filesystem trees: [`LocalSource`], the [`LocalFs`] mutator, and
//! [`FileInfo`], the scan record the dedupe safety gate checks against.

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use futures_util::StreamExt;
use rayon::prelude::*;
use std::fs;
use std::path::{Path, PathBuf};
use tracing::{debug, error, info, warn};
use walkdir::WalkDir;

use crate::content;
use crate::db::{FileRow, path_bytes};
use crate::media;
use crate::storage::hash::{LOCAL_HASHES, hash_all_file};
use crate::storage::{Caps, Entry, EntryStream, Mutator, Provenance, Reader, Source};

/// Entries buffered between the hashing threads and the scan loop.
const CHANNEL_DEPTH: usize = 1024;

/// A local directory tree. Lists regular files only (symlinks, sockets,
/// FIFOs and device nodes are skipped), keyed by canonical absolute path,
/// with BLAKE3, MD5 and SHA-1 computed in one read per file, and the
/// capture time and camera of photos and videos ([`crate::media`]).
pub struct LocalSource {
    name: String,
    root: PathBuf,
    provenance: Provenance,
    fs: LocalFs,
}

impl LocalSource {
    /// Source `name` over the tree at `root`. The root is canonicalized
    /// here, so every key is an absolute path without symlinked components
    /// and the same file reached through a relative and an absolute root
    /// maps to one key.
    pub fn new(name: impl Into<String>, root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref();
        let canonical = fs::canonicalize(root)
            .with_context(|| format!("Failed to resolve scan root {}", root.display()))?;
        Ok(Self {
            name: name.into(),
            root: canonical,
            provenance: Provenance::Live,
            fs: LocalFs,
        })
    }

    /// Builder: tag every entry with `provenance` (exporter folders).
    pub fn with_provenance(mut self, provenance: Provenance) -> Self {
        self.provenance = provenance;
        self
    }

    /// The canonical root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Walk the tree and send one entry per regular file. Runs on its own
    /// thread; files are hashed in parallel on the rayon pool.
    fn produce(
        name: String,
        root: PathBuf,
        provenance: Provenance,
        tx: tokio::sync::mpsc::Sender<Result<Entry>>,
    ) {
        info!("Scanning local tree at: {:?}", root);
        // With follow_links(false) the entry's file type comes from lstat,
        // so symlinks and special files are skipped instead of being
        // indexed with their target's hash.
        let mut skipped_non_regular = 0usize;
        let mut paths = Vec::new();
        for item in WalkDir::new(&root).follow_links(false) {
            match item {
                Ok(e) if e.file_type().is_file() => paths.push(e.into_path()),
                Ok(e) if e.file_type().is_dir() => {}
                Ok(e) => {
                    debug!("Skipping non-regular file: {:?}", e.path());
                    skipped_non_regular += 1;
                }
                Err(e) => warn!("Cannot read part of the tree: {}", e),
            }
        }
        info!(
            "Found {} regular files to process ({} non-regular entries skipped)",
            paths.len(),
            skipped_non_regular
        );

        // A send fails only when the scan loop dropped the stream; stop then.
        let _ = paths
            .par_iter()
            .try_for_each(|path| match local_entry(&name, path, &provenance) {
                Ok(entry) => tx.blocking_send(Ok(entry)).map_err(|_| ()),
                Err(e) => {
                    error!("Failed to process {:?}: {:#}", path, e);
                    Ok(())
                }
            });
    }
}

/// The entry for the regular file at `path`. Size, mtime and `(dev, inode)`
/// come from lstat, so a symlink would be described as itself.
fn local_entry(source: &str, path: &Path, provenance: &Provenance) -> Result<Entry> {
    let metadata = fs::symlink_metadata(path)?;
    let mut entry = Entry::new(source, path_bytes(path), metadata.len());
    entry.mtime = Some(jiff::Timestamp::try_from(metadata.modified()?)?);
    entry.hashes = hash_all_file(path)?;
    entry.mime = Some(content::get_type(path)?);
    entry.provenance = provenance.clone();
    // Photos and videos only: other files cost nothing extra. Reads just the
    // metadata, right after hashing put the file in the page cache.
    if media::is_capture_name(path) {
        entry.capture = media::read_file(path);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        entry.dev_inode = Some((metadata.dev(), metadata.ino()));
    }
    Ok(entry)
}

#[async_trait]
impl Source for LocalSource {
    fn name(&self) -> &str {
        &self.name
    }

    fn kind(&self) -> &'static str {
        "local"
    }

    fn caps(&self) -> Caps {
        Caps {
            hashes: LOCAL_HASHES.to_vec(),
            can_open: true,
            can_mutate: true,
            local_paths: true,
        }
    }

    fn scan_root(&self) -> Option<&Path> {
        Some(&self.root)
    }

    fn list(&self) -> EntryStream<'_> {
        let (tx, rx) = tokio::sync::mpsc::channel(CHANNEL_DEPTH);
        let (name, root, provenance) = (
            self.name.clone(),
            self.root.clone(),
            self.provenance.clone(),
        );
        // A plain thread, not spawn_blocking: walking and hashing need no
        // runtime, and list() may be called outside one.
        let spawned = std::thread::Builder::new()
            .name("local-scan".into())
            .spawn(move || Self::produce(name, root, provenance, tx));
        if let Err(e) = spawned {
            let err = anyhow::Error::new(e).context("Failed to start the scan thread");
            return futures_util::stream::iter([Err(err)]).boxed();
        }
        futures_util::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        })
        .boxed()
    }

    async fn open(&self, path: &[u8]) -> Result<Reader> {
        let path = FileRow::new(path, 0).path_buf();
        let file = tokio::fs::File::open(&path)
            .await
            .with_context(|| format!("Failed to open {}", path.display()))?;
        Ok(Box::pin(file))
    }

    fn phash_images(&self) -> bool {
        true
    }

    fn mutator(&self) -> Option<&dyn Mutator> {
        Some(&self.fs)
    }
}

/// Mutations on local paths (raw path bytes, as in `Entry::path`).
#[derive(Debug, Clone, Copy, Default)]
pub struct LocalFs;

impl Mutator for LocalFs {
    fn delete(&self, path: &[u8]) -> Result<()> {
        let path = FileRow::new(path, 0).path_buf();
        fs::remove_file(&path).with_context(|| format!("Failed to delete {}", path.display()))
    }

    fn move_to(&self, from: &[u8], to: &[u8]) -> Result<()> {
        let from = FileRow::new(from, 0).path_buf();
        let to = FileRow::new(to, 0).path_buf();
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("Failed to create {}", parent.display()))?;
        }
        // Best effort against overwriting: rename() would replace `to`.
        if fs::symlink_metadata(&to).is_ok() {
            bail!(
                "Refusing to move {} to {}: the target exists",
                from.display(),
                to.display()
            );
        }
        fs::rename(&from, &to)
            .with_context(|| format!("Failed to move {} to {}", from.display(), to.display()))
    }
}

/// BLAKE3 hash of a file's content, as lowercase hex.
pub fn hash_file(path: &Path) -> Result<String> {
    crate::storage::hash::blake3_file(path)
}

/// The scan record of a local file that the dedupe safety gate compares
/// against the disk before acting.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FileInfo {
    pub path: PathBuf,
    pub size: u64,
    pub file_type: String,
    /// BLAKE3, lowercase hex.
    pub hash: String,
    pub modified: jiff::Timestamp,
}

/// Digest algorithm name used for `FileInfo::hash` in the index.
pub const HASH_ALGO: &str = "blake3";

impl FileInfo {
    /// Record from an index row written by a local scan (BLAKE3 + mtime).
    pub fn from_row(row: &FileRow) -> Result<Self> {
        let hash = row
            .hash(HASH_ALGO)
            .with_context(|| format!("no {HASH_ALGO} digest for {}", row.key()))?;
        let mtime_ns = row
            .mtime_ns
            .with_context(|| format!("no mtime for {}", row.key()))?;
        Ok(FileInfo {
            path: row.path_buf(),
            size: row.size,
            file_type: row.mime.clone().unwrap_or_default(),
            hash: hash.to_string(),
            modified: jiff::Timestamp::from_nanosecond(i128::from(mtime_ns))?,
        })
    }

    /// Record for the file at `path` as it is on disk right now.
    /// Size and mtime come from lstat, so a symlink is described as itself.
    pub fn from_path(path: &Path) -> Result<Self> {
        let metadata = fs::symlink_metadata(path)?;
        Ok(FileInfo {
            path: path.to_path_buf(),
            size: metadata.len(),
            file_type: content::get_type(path)?,
            hash: hash_file(path)?,
            modified: jiff::Timestamp::try_from(metadata.modified()?)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::DB;
    use crate::storage::{HashKind, scan_source};
    use jiff::Timestamp;
    use tokio::io::AsyncReadExt;

    #[test]
    fn test_file_info_serialization() {
        let file_info = FileInfo {
            path: PathBuf::from("/test/path/file.txt"),
            size: 1024,
            file_type: "text/plain".to_string(),
            hash: "abc123def456".to_string(),
            modified: Timestamp::now(),
        };

        let serialized = serde_json::to_vec(&file_info).unwrap();
        let deserialized: FileInfo = serde_json::from_slice(&serialized).unwrap();

        assert_eq!(deserialized.path, file_info.path);
        assert_eq!(deserialized.size, file_info.size);
        assert_eq!(deserialized.file_type, file_info.file_type);
        assert_eq!(deserialized.hash, file_info.hash);
    }

    #[test]
    fn test_file_info_deserialization_from_json() {
        let json_str = r#"{
            "path": "/home/user/document.pdf",
            "size": 2048,
            "file_type": "application/pdf",
            "hash": "xyz789abc456",
            "modified": "2024-01-01T12:00:00Z"
        }"#;

        let file_info: FileInfo = serde_json::from_str(json_str).unwrap();

        assert_eq!(file_info.path, PathBuf::from("/home/user/document.pdf"));
        assert_eq!(file_info.size, 2048);
        assert_eq!(file_info.file_type, "application/pdf");
        assert_eq!(file_info.hash, "xyz789abc456");
        assert_eq!(file_info.modified.to_string(), "2024-01-01T12:00:00Z");
    }

    #[test]
    fn test_file_info_reads_chrono_era_timestamps() {
        // Index entries written before the chrono -> jiff switch carry
        // chrono's RFC 3339 output with nanoseconds; they must still load.
        let json_str = r#"{"path": "/a", "size": 1, "file_type": "t", "hash": "h",
            "modified": "2025-09-30T08:15:42.123456789Z"}"#;
        let file_info: FileInfo = serde_json::from_str(json_str).unwrap();
        assert_eq!(file_info.modified.as_second(), 1_759_220_142);
        assert_eq!(file_info.modified.subsec_nanosecond(), 123_456_789);
    }

    #[tokio::test]
    async fn test_list_yields_all_local_hashes_and_identity() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("abc.txt"), "abc").unwrap();
        let source = LocalSource::new("local", temp.path()).unwrap();

        let entries: Vec<Entry> = source.list().map(|e| e.unwrap()).collect::<Vec<_>>().await;
        assert_eq!(entries.len(), 1);
        let e = &entries[0];
        let canon = fs::canonicalize(temp.path().join("abc.txt")).unwrap();
        assert_eq!(e.path, path_bytes(&canon));
        assert_eq!(e.source, "local");
        assert_eq!(e.size, 3);
        assert_eq!(e.hashes[&HashKind::Md5], "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            e.hashes[&HashKind::Sha1],
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(e.hashes[&HashKind::Blake3], hash_file(&canon).unwrap());
        assert_eq!(e.provenance, Provenance::Live);
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let m = fs::metadata(&canon).unwrap();
            assert_eq!(e.dev_inode, Some((m.dev(), m.ino())));
        }
    }

    #[tokio::test]
    async fn test_open_reads_content() {
        let temp = tempfile::tempdir().unwrap();
        let p = temp.path().join("f.txt");
        fs::write(&p, "hello").unwrap();
        let source = LocalSource::new("local", temp.path()).unwrap();
        let mut reader = source.open(&path_bytes(&p)).await.unwrap();
        let mut s = String::new();
        reader.read_to_string(&mut s).await.unwrap();
        assert_eq!(s, "hello");
    }

    #[test]
    fn test_local_fs_delete_and_move() {
        let temp = tempfile::tempdir().unwrap();
        let a = temp.path().join("a");
        let b = temp.path().join("sub/dir/b");
        fs::write(&a, "x").unwrap();
        LocalFs.move_to(&path_bytes(&a), &path_bytes(&b)).unwrap();
        assert!(!a.exists());
        assert_eq!(fs::read_to_string(&b).unwrap(), "x");

        // Never overwrites.
        fs::write(&a, "y").unwrap();
        let err = LocalFs
            .move_to(&path_bytes(&a), &path_bytes(&b))
            .unwrap_err();
        assert!(err.to_string().contains("target exists"), "{err}");
        assert_eq!(fs::read_to_string(&b).unwrap(), "x");

        LocalFs.delete(&path_bytes(&b)).unwrap();
        assert!(!b.exists());
    }

    #[tokio::test]
    async fn test_rescan_removes_deleted_files_and_round_trips_records() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("tree");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("a.txt"), "same").unwrap();
        fs::write(root.join("b.txt"), "same").unwrap();
        let db = DB::open_in_memory().unwrap();
        let source = LocalSource::new("local", &root).unwrap();

        scan_source(&source, &db).await.unwrap();
        let bucket = db.bucket("local").unwrap();
        let groups = bucket.duplicate_groups().unwrap();
        // One group, by BLAKE3, even though each file has three digests.
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].algo, HASH_ALGO);
        // The record rebuilt from the index matches the file on disk.
        let canon = fs::canonicalize(root.join("a.txt")).unwrap();
        let row = &groups[0].files[0];
        assert!(row.dev.is_some() && row.inode.is_some());
        let rebuilt = FileInfo::from_row(row).unwrap();
        let fresh = FileInfo::from_path(&canon).unwrap();
        assert_eq!(rebuilt.path, fresh.path);
        assert_eq!(rebuilt.hash, fresh.hash);
        assert_eq!(rebuilt.size, fresh.size);
        assert_eq!(rebuilt.modified, fresh.modified);

        // b.txt is deleted: the rescan drops its stale index row.
        fs::remove_file(root.join("b.txt")).unwrap();
        let report = scan_source(&source, &db).await.unwrap();
        assert_eq!((report.entries, report.pruned), (1, 1));
        assert_eq!(bucket.count().unwrap(), 1);
        assert!(bucket.duplicate_groups().unwrap().is_empty());
    }
}
