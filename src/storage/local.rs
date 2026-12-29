use anyhow::{Context, Result};
use async_trait::async_trait;
use blake3::Hasher;
use rayon::prelude::*;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use tracing::{debug, error, info};
use walkdir::{DirEntry, WalkDir};

use crate::config::LocalConfig;
use crate::content;
use crate::db::FileMetadata;
use crate::storage::{StorageStrategy, StorageStrategyContext};

pub struct LocalStrategy {
    config: LocalConfig,
}

impl LocalStrategy {
    pub fn new(config: LocalConfig) -> Self {
        Self { config }
    }

    fn process_file(&self, entry: &DirEntry) -> Result<FileInfo> {
        FileInfo::from_path(entry.path())
    }

    /// Refuse a root that is an ancestor or a descendant of a different root
    /// already indexed in the same bucket. Keys are canonical absolute paths,
    /// so rescanning the same root is fine; a nested root would mix two
    /// scans of the same files under different roots.
    fn check_overlap(root: &Path, bucket: &crate::db::Bucket) -> Result<()> {
        for existing in bucket.scan_roots()? {
            if existing != root && (root.starts_with(&existing) || existing.starts_with(root)) {
                anyhow::bail!(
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
}

/// BLAKE3 hash of a file's content, as lowercase hex.
pub fn hash_file(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Hasher::new();

    // Read file in chunks for better performance
    let mut buffer = vec![0u8; 65536]; // 64KB chunks
    loop {
        let bytes_read = file.read(&mut buffer)?;
        if bytes_read == 0 {
            break;
        }
        hasher.update(&buffer[..bytes_read]);
    }

    Ok(hasher.finalize().to_hex().to_string())
}

#[async_trait]
impl StorageStrategy for LocalStrategy {
    async fn scan_tree(&self, context: &mut StorageStrategyContext) -> Result<()> {
        // Canonicalize the root so every key is an absolute path without
        // symlinked components: the same file reached through a relative and
        // an absolute root then maps to one key.
        let root = fs::canonicalize(&self.config.root_path).with_context(|| {
            format!(
                "Failed to resolve scan root {}",
                self.config.root_path.display()
            )
        })?;
        info!("Scanning local tree at: {:?}", root);

        if let Some(bucket) = &context.bucket {
            Self::check_overlap(&root, bucket)?;
        }

        // Collect regular files only. With follow_links(false) the entry's
        // file type comes from lstat, so symlinks, sockets, FIFOs and device
        // nodes are skipped instead of being indexed with their target's hash.
        let mut skipped_non_regular = 0usize;
        let entries: Vec<DirEntry> = WalkDir::new(&root)
            .follow_links(false)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| !e.file_type().is_dir())
            .filter(|e| {
                let regular = e.file_type().is_file();
                if !regular {
                    debug!("Skipping non-regular file: {:?}", e.path());
                    skipped_non_regular += 1;
                }
                regular
            })
            .collect();

        let total_files = entries.len();
        info!(
            "Found {} regular files to process ({} non-regular entries skipped)",
            total_files, skipped_non_regular
        );

        // Process files in parallel using rayon
        let file_infos: Vec<FileInfo> = entries
            .par_iter()
            .filter_map(|entry| match self.process_file(entry) {
                Ok(info) => {
                    debug!("Processed: {:?}", info.path);
                    Some(info)
                }
                Err(e) => {
                    error!("Failed to process {:?}: {}", entry.path(), e);
                    None
                }
            })
            .collect();

        // Store results in database if bucket is available
        if let Some(bucket) = &context.bucket {
            bucket.add_scan_root(&root)?;
            for info in &file_infos {
                let key = info.path.to_string_lossy();
                let value = serde_json::to_vec(&info)?;

                // Create metadata for indexing
                let metadata = FileMetadata {
                    hash: Some(info.hash.clone()),
                    size: Some(info.size),
                    file_type: Some(info.file_type.clone()),
                };

                // Use indexed put operation
                bucket.put_with_indexes(&key, &value, Some(metadata))?;
            }
        }

        context.file_count = file_infos.len();
        context.node_count = total_files;

        info!(
            "Scan complete: {} files processed successfully",
            context.file_count
        );

        Ok(())
    }

    fn name(&self) -> &str {
        "local"
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FileInfo {
    pub path: PathBuf,
    pub size: u64,
    pub file_type: String,
    pub hash: String,
    pub modified: jiff::Timestamp,
}

impl FileInfo {
    /// Index record for the file at `path` as it is on disk right now.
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
    use jiff::Timestamp;

    #[test]
    fn test_file_info_serialization() {
        let file_info = FileInfo {
            path: PathBuf::from("/test/path/file.txt"),
            size: 1024,
            file_type: "text/plain".to_string(),
            hash: "abc123def456".to_string(),
            modified: Timestamp::now(),
        };

        // Serialize
        let serialized = serde_json::to_vec(&file_info).unwrap();

        // Deserialize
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
}
