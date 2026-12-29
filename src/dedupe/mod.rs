use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};
use tracing::{error, info, warn};

use crate::db::path_bytes;
use crate::storage::Mutator;
use crate::storage::local::{FileInfo, LocalFs, hash_file};

#[derive(Debug, Clone)]
pub enum DedupeStrategy {
    Delete,           // Delete duplicate files (keep first)
    Move(PathBuf),    // Move duplicates to specified directory
    Symlink,          // Replace duplicates with symlinks to first
    Archive(PathBuf), // Move duplicates to archive directory with metadata
}

/// Applies a strategy to groups of local duplicates. Every delete and move
/// goes through a [`Mutator`] (local filesystem by default), and only after
/// the safety gate passed for that duplicate.
pub struct DedupeEngine {
    strategy: DedupeStrategy,
    dry_run: bool,
    mutator: Box<dyn Mutator>,
}

impl DedupeEngine {
    pub fn new(strategy: DedupeStrategy, dry_run: bool) -> Self {
        Self::with_mutator(strategy, dry_run, Box::new(LocalFs))
    }

    /// Engine whose deletes and moves go through `mutator`. The paths it is
    /// given are local paths: the gate checks them on the local disk.
    pub fn with_mutator(
        strategy: DedupeStrategy,
        dry_run: bool,
        mutator: Box<dyn Mutator>,
    ) -> Self {
        Self {
            strategy,
            dry_run,
            mutator,
        }
    }

    /// Process a group of duplicate files.
    ///
    /// `files[0]` is kept; every other entry is a duplicate. Each entry is the
    /// index record from the scan. Before any action (in dry runs too, so the
    /// preview is honest) the kept file and each duplicate must pass the
    /// safety gate (`verify_unchanged`), the two must be distinct files, and
    /// their scanned hashes must agree; otherwise the duplicate is refused,
    /// counted as skipped and reported in `DedupeResult::refused`.
    pub fn process_duplicates(&self, files: &[FileInfo]) -> Result<DedupeResult> {
        let mut result = DedupeResult::default();
        if files.len() < 2 {
            return Ok(result);
        }

        // Keep the first file as the original
        let original = &files[0];
        let duplicates = &files[1..];

        if is_missing(&original.path) {
            warn!(
                "Original file not found: {}, skipping group",
                original.path.display()
            );
            result.skipped = files.len();
            return Ok(result);
        }

        // Full check of the kept file, including a re-hash, once per group.
        if let Err(reason) = verify_unchanged(original, true) {
            let msg = format!(
                "Kept file {} failed the safety check ({}); skipping its group",
                original.path.display(),
                reason
            );
            warn!("{}", msg);
            result.refused.push(msg);
            result.skipped = duplicates.len();
            return Ok(result);
        }

        info!(
            "Processing {} duplicates of {}",
            duplicates.len(),
            original.path.display()
        );

        for dup_info in duplicates {
            if is_missing(&dup_info.path) {
                warn!("File not found: {}", dup_info.path.display());
                result.skipped += 1;
                continue;
            }

            if let Err(reason) = check_pair(original, dup_info) {
                let msg = format!(
                    "Refusing {} (kept: {}): {}",
                    dup_info.path.display(),
                    original.path.display(),
                    reason
                );
                warn!("{}", msg);
                result.refused.push(msg);
                result.skipped += 1;
                continue;
            }

            let file_size = dup_info.size;
            let duplicate = dup_info.path.as_path();

            match self.apply_strategy(&original.path, duplicate) {
                Ok(action) => {
                    match action {
                        DedupeAction::Deleted => {
                            result.deleted += 1;
                            result.space_freed += file_size;
                        }
                        DedupeAction::Moved => {
                            result.moved += 1;
                            // Moving doesn't free space, just relocates it
                        }
                        DedupeAction::Symlinked => {
                            result.symlinked += 1;
                            result.space_freed += file_size;
                        }
                        DedupeAction::Archived => {
                            result.archived += 1;
                            // Archiving doesn't free space, just relocates it
                        }
                        DedupeAction::Skipped => result.skipped += 1,
                    }
                }
                Err(e) => {
                    error!(
                        "Failed to process duplicate {}: {:#}",
                        duplicate.display(),
                        e
                    );
                    result.failed += 1;
                }
            }
        }

        Ok(result)
    }

    fn apply_strategy(&self, original: &Path, duplicate: &Path) -> Result<DedupeAction> {
        if self.dry_run {
            info!(
                "[DRY RUN] Would apply {:?} to {}",
                self.strategy,
                duplicate.display()
            );
            return Ok(match self.strategy {
                DedupeStrategy::Delete => DedupeAction::Deleted,
                DedupeStrategy::Move(_) => DedupeAction::Moved,
                DedupeStrategy::Symlink => DedupeAction::Symlinked,
                DedupeStrategy::Archive(_) => DedupeAction::Archived,
            });
        }

        match &self.strategy {
            DedupeStrategy::Delete => {
                self.mutator.delete(&path_bytes(duplicate))?;
                info!("Deleted: {}", duplicate.display());
                Ok(DedupeAction::Deleted)
            }

            DedupeStrategy::Move(target_dir) => {
                let file_name = duplicate
                    .file_name()
                    .ok_or_else(|| anyhow::anyhow!("Invalid file name"))?;
                let target_path = target_dir.join(file_name);

                // Add timestamp if file already exists at target
                let final_target = if target_path.exists() {
                    let timestamp = jiff::Timestamp::now().as_second();
                    let stem = target_path.file_stem().unwrap_or_default();
                    let ext = target_path.extension();
                    let new_name = if let Some(ext) = ext {
                        format!(
                            "{}_{}.{}",
                            stem.to_string_lossy(),
                            timestamp,
                            ext.to_string_lossy()
                        )
                    } else {
                        format!("{}_{}", stem.to_string_lossy(), timestamp)
                    };
                    target_dir.join(new_name)
                } else {
                    target_path
                };

                // Creates the target directory; never overwrites.
                self.mutator
                    .move_to(&path_bytes(duplicate), &path_bytes(&final_target))?;
                info!(
                    "Moved: {} -> {}",
                    duplicate.display(),
                    final_target.display()
                );
                Ok(DedupeAction::Moved)
            }

            DedupeStrategy::Symlink => {
                #[cfg(unix)]
                {
                    // Absolute target, so the link does not resolve relative
                    // to the duplicate's directory.
                    let target = fs::canonicalize(original).with_context(|| {
                        format!("Failed to resolve kept file {}", original.display())
                    })?;
                    // Create the link next to the duplicate, then rename it
                    // over the duplicate: rename is atomic, so on any failure
                    // the duplicate is still there.
                    let file_name = duplicate
                        .file_name()
                        .ok_or_else(|| anyhow::anyhow!("Invalid file name"))?;
                    let tmp = duplicate.with_file_name(format!(
                        ".{}.wupdedup-tmp-{}",
                        file_name.to_string_lossy(),
                        std::process::id()
                    ));
                    std::os::unix::fs::symlink(&target, &tmp).with_context(|| {
                        format!(
                            "Failed to create temporary symlink {} to {}",
                            tmp.display(),
                            target.display()
                        )
                    })?;
                    if let Err(e) = fs::rename(&tmp, duplicate) {
                        let _ = fs::remove_file(&tmp);
                        return Err(e).with_context(|| {
                            format!(
                                "Failed to replace {} with a symlink to {}",
                                duplicate.display(),
                                target.display()
                            )
                        });
                    }
                    info!("Symlinked: {} -> {}", duplicate.display(), target.display());
                    Ok(DedupeAction::Symlinked)
                }
                #[cfg(not(unix))]
                {
                    warn!("Symlinks not supported on this platform");
                    Ok(DedupeAction::Skipped)
                }
            }

            DedupeStrategy::Archive(archive_dir) => {
                // Similar to Move but preserves directory structure. An
                // existing file at the target is never replaced: the move
                // fails and the duplicate stays.
                let relative_path = duplicate.strip_prefix("/").unwrap_or(duplicate);
                let target_path = archive_dir.join(relative_path);
                self.mutator
                    .move_to(&path_bytes(duplicate), &path_bytes(&target_path))?;
                info!(
                    "Archived: {} -> {}",
                    duplicate.display(),
                    target_path.display()
                );
                Ok(DedupeAction::Archived)
            }
        }
    }
}

/// True only if nothing exists at `path` (not even a dangling symlink).
fn is_missing(path: &Path) -> bool {
    matches!(fs::symlink_metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

/// Safety gate for one file: it must still be a regular file (lstat, so a
/// symlink fails), with the size and mtime recorded at scan time, and, when
/// `rehash` is set, the same content hash. Returns the lstat metadata.
fn verify_unchanged(file: &FileInfo, rehash: bool) -> std::result::Result<fs::Metadata, String> {
    let meta = fs::symlink_metadata(&file.path).map_err(|e| format!("cannot stat: {e}"))?;
    if !meta.is_file() {
        return Err("not a regular file (symlink or special file)".to_string());
    }
    if meta.len() != file.size {
        return Err(format!(
            "size changed since scan ({} -> {} bytes)",
            file.size,
            meta.len()
        ));
    }
    let mtime = meta
        .modified()
        .map_err(|e| format!("cannot read mtime: {e}"))
        .and_then(|t| jiff::Timestamp::try_from(t).map_err(|e| format!("bad mtime: {e}")))?;
    if mtime != file.modified {
        return Err(format!(
            "modified since scan ({} -> {})",
            file.modified, mtime
        ));
    }
    if rehash {
        let hash = hash_file(&file.path).map_err(|e| format!("cannot re-hash: {e:#}"))?;
        if hash != file.hash {
            return Err("content changed since scan (hash mismatch)".to_string());
        }
    }
    Ok(meta)
}

/// Identity of the file behind `meta`, to detect two paths that are the same
/// file (hard link, bind mount, or one file reached under two roots).
#[cfg(unix)]
fn file_id(meta: &fs::Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn file_id(_meta: &fs::Metadata) -> Option<(u64, u64)> {
    None
}

/// Gate for one (kept, duplicate) pair. The kept file was fully verified
/// (including a re-hash) at the start of the group; here its metadata is
/// checked again cheaply, the duplicate is fully verified, and the two must
/// be different files with the same scanned hash.
fn check_pair(original: &FileInfo, duplicate: &FileInfo) -> std::result::Result<(), String> {
    if original.hash != duplicate.hash {
        return Err(format!(
            "index records disagree on the hash (kept {}, duplicate {}); the index is stale, rescan",
            original.hash, duplicate.hash
        ));
    }
    let kept_meta = verify_unchanged(original, false).map_err(|r| format!("kept file: {r}"))?;
    let dup_meta = verify_unchanged(duplicate, true)?;
    match (file_id(&kept_meta), file_id(&dup_meta)) {
        (Some(a), Some(b)) if a == b => {
            Err("same file as the kept copy (same device and inode)".to_string())
        }
        (Some(_), Some(_)) => Ok(()),
        _ => {
            // No inode numbers on this platform: compare resolved paths.
            let a = fs::canonicalize(&original.path).map_err(|e| e.to_string())?;
            let b = fs::canonicalize(&duplicate.path).map_err(|e| e.to_string())?;
            if a == b {
                Err("same file as the kept copy".to_string())
            } else {
                Ok(())
            }
        }
    }
}

#[derive(Debug, Default)]
pub struct DedupeResult {
    pub deleted: usize,
    pub moved: usize,
    pub symlinked: usize,
    pub archived: usize,
    pub skipped: usize,
    /// Actions that were attempted and returned an error.
    pub failed: usize,
    pub space_freed: u64,
    /// Why the safety gate refused files (each is also counted in `skipped`).
    pub refused: Vec<String>,
}

impl DedupeResult {
    pub fn merge(&mut self, other: DedupeResult) {
        self.deleted += other.deleted;
        self.moved += other.moved;
        self.symlinked += other.symlinked;
        self.archived += other.archived;
        self.skipped += other.skipped;
        self.failed += other.failed;
        self.space_freed += other.space_freed;
        self.refused.extend(other.refused);
    }

    pub fn total_processed(&self) -> usize {
        self.deleted + self.moved + self.symlinked + self.archived
    }

    pub fn summary(&self) -> String {
        format!(
            "Processed: {} files (deleted: {}, moved: {}, symlinked: {}, archived: {}, skipped: {}, failed: {}), Space freed: {} MB",
            self.total_processed(),
            self.deleted,
            self.moved,
            self.symlinked,
            self.archived,
            self.skipped,
            self.failed,
            self.space_freed / (1024 * 1024)
        )
    }
}

#[derive(Debug)]
enum DedupeAction {
    Deleted,
    Moved,
    Symlinked,
    Archived,
    // Only constructed where symlinks are unsupported (non-Unix).
    #[cfg_attr(unix, allow(dead_code))]
    Skipped,
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// Index record for a path as the scan would store it; a placeholder
    /// record for a path that does not exist.
    fn record(path: &Path) -> FileInfo {
        FileInfo::from_path(path).unwrap_or_else(|_| FileInfo {
            path: path.to_path_buf(),
            size: 0,
            file_type: String::new(),
            hash: String::new(),
            modified: jiff::Timestamp::UNIX_EPOCH,
        })
    }

    fn records(paths: &[PathBuf]) -> Vec<FileInfo> {
        paths.iter().map(|p| record(p)).collect()
    }

    /// Overwrite a file with same-size content and restore its mtime, so only
    /// the re-hash can notice the change.
    fn rewrite_keep_mtime(path: &Path, content: &str) {
        let mtime = fs::metadata(path).unwrap().modified().unwrap();
        fs::write(path, content).unwrap();
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
    }

    #[test]
    fn test_dedupe_strategy_creation() {
        let delete = DedupeStrategy::Delete;
        let move_strat = DedupeStrategy::Move(PathBuf::from("/tmp/duplicates"));
        let symlink = DedupeStrategy::Symlink;
        let archive = DedupeStrategy::Archive(PathBuf::from("/tmp/archive"));

        assert!(matches!(delete, DedupeStrategy::Delete));
        assert!(matches!(move_strat, DedupeStrategy::Move(_)));
        assert!(matches!(symlink, DedupeStrategy::Symlink));
        assert!(matches!(archive, DedupeStrategy::Archive(_)));
    }

    #[test]
    fn test_dedupe_engine_dry_run() {
        let engine = DedupeEngine::new(DedupeStrategy::Delete, true);

        let temp_dir = TempDir::new().unwrap();
        let file1 = temp_dir.path().join("file1.txt");
        let file2 = temp_dir.path().join("file2.txt");

        fs::write(&file1, "content").unwrap();
        fs::write(&file2, "content").unwrap();

        let files = vec![file1.clone(), file2.clone()];
        let result = engine.process_duplicates(&records(&files)).unwrap();

        // In dry run, files should not be deleted
        assert!(file1.exists());
        assert!(file2.exists());
        assert_eq!(result.deleted, 1); // But counted as would be deleted
    }

    #[test]
    fn test_dedupe_engine_delete() {
        let engine = DedupeEngine::new(DedupeStrategy::Delete, false);

        let temp_dir = TempDir::new().unwrap();
        let file1 = temp_dir.path().join("file1.txt");
        let file2 = temp_dir.path().join("file2.txt");
        let file3 = temp_dir.path().join("file3.txt");

        fs::write(&file1, "duplicate content").unwrap();
        fs::write(&file2, "duplicate content").unwrap();
        fs::write(&file3, "duplicate content").unwrap();

        let files = vec![file1.clone(), file2.clone(), file3.clone()];
        let result = engine.process_duplicates(&records(&files)).unwrap();

        // First file should remain, others deleted
        assert!(file1.exists());
        assert!(!file2.exists());
        assert!(!file3.exists());
        assert_eq!(result.deleted, 2);
        assert_eq!(result.total_processed(), 2);
        assert_eq!(result.space_freed, 34); // 2 * 17 bytes
    }

    #[test]
    fn test_dedupe_engine_move() {
        let engine_dir = TempDir::new().unwrap();
        let target_dir = engine_dir.path().join("duplicates");
        let engine = DedupeEngine::new(DedupeStrategy::Move(target_dir.clone()), false);

        let temp_dir = TempDir::new().unwrap();
        let file1 = temp_dir.path().join("file1.txt");
        let file2 = temp_dir.path().join("file2.txt");

        fs::write(&file1, "content to move").unwrap();
        fs::write(&file2, "content to move").unwrap();

        let files = vec![file1.clone(), file2.clone()];
        let result = engine.process_duplicates(&records(&files)).unwrap();

        // First file should remain, second moved
        assert!(file1.exists());
        assert!(!file2.exists());
        assert!(target_dir.join("file2.txt").exists());
        assert_eq!(result.moved, 1);
        assert_eq!(result.space_freed, 0); // Moving doesn't free space
    }

    #[test]
    fn test_dedupe_engine_missing_files() {
        let engine = DedupeEngine::new(DedupeStrategy::Delete, false);

        let temp_dir = TempDir::new().unwrap();
        let file1 = temp_dir.path().join("exists.txt");
        let file2 = temp_dir.path().join("missing.txt");

        fs::write(&file1, "content").unwrap();
        // file2 doesn't exist

        let files = vec![file1.clone(), file2.clone()];
        let result = engine.process_duplicates(&records(&files)).unwrap();

        assert!(file1.exists());
        assert_eq!(result.deleted, 0);
        assert_eq!(result.skipped, 1);
    }

    #[test]
    fn test_dedupe_engine_original_missing() {
        let engine = DedupeEngine::new(DedupeStrategy::Delete, false);

        let temp_dir = TempDir::new().unwrap();
        let file1 = temp_dir.path().join("missing.txt");
        let file2 = temp_dir.path().join("exists.txt");

        fs::write(&file2, "content").unwrap();
        // file1 (original) doesn't exist

        let files = vec![file1, file2.clone()];
        let result = engine.process_duplicates(&records(&files)).unwrap();

        assert!(file2.exists()); // Should not be deleted
        assert_eq!(result.deleted, 0);
        assert_eq!(result.skipped, 2); // Both files skipped
    }

    #[cfg(unix)]
    #[test]
    fn test_dedupe_engine_counts_failed_actions() {
        use std::os::unix::fs::PermissionsExt;

        let engine = DedupeEngine::new(DedupeStrategy::Delete, false);

        let temp_dir = TempDir::new().unwrap();
        let locked = temp_dir.path().join("locked");
        fs::create_dir(&locked).unwrap();
        let file1 = temp_dir.path().join("file1.txt");
        let file2 = locked.join("file2.txt");
        fs::write(&file1, "content").unwrap();
        fs::write(&file2, "content").unwrap();

        // A read-only directory makes the unlink fail.
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
        let files = vec![file1.clone(), file2.clone()];
        let result = engine.process_duplicates(&records(&files)).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();

        assert!(file2.exists());
        assert_eq!(result.deleted, 0);
        assert_eq!(result.failed, 1);
    }

    #[test]
    fn test_gate_refuses_duplicate_changed_after_scan() {
        let engine = DedupeEngine::new(DedupeStrategy::Delete, false);
        let temp_dir = TempDir::new().unwrap();
        let keep = temp_dir.path().join("a.txt");
        let dup = temp_dir.path().join("b.txt");
        fs::write(&keep, "original").unwrap();
        fs::write(&dup, "original").unwrap();
        let recs = records(&[keep.clone(), dup.clone()]);

        // Same size, same mtime, different content: only the re-hash sees it.
        rewrite_keep_mtime(&dup, "modified");

        let result = engine.process_duplicates(&recs).unwrap();
        assert_eq!(fs::read_to_string(&dup).unwrap(), "modified");
        assert_eq!(result.deleted, 0);
        assert_eq!(result.skipped, 1);
        assert_eq!(result.refused.len(), 1);
        assert!(
            result.refused[0].contains("hash mismatch"),
            "{:?}",
            result.refused
        );
    }

    #[test]
    fn test_gate_refuses_group_when_kept_file_changed() {
        let engine = DedupeEngine::new(DedupeStrategy::Delete, false);
        let temp_dir = TempDir::new().unwrap();
        let keep = temp_dir.path().join("a.txt");
        let dup = temp_dir.path().join("b.txt");
        fs::write(&keep, "original").unwrap();
        fs::write(&dup, "original").unwrap();
        let recs = records(&[keep.clone(), dup.clone()]);

        // The kept copy no longer holds the content: deleting the duplicate
        // would lose it.
        fs::write(&keep, "something else entirely").unwrap();

        let result = engine.process_duplicates(&recs).unwrap();
        assert!(dup.exists());
        assert_eq!(result.deleted, 0);
        assert_eq!(result.refused.len(), 1);
        assert!(result.refused[0].contains("Kept file"));
    }

    #[test]
    fn test_gate_runs_in_dry_run() {
        let engine = DedupeEngine::new(DedupeStrategy::Delete, true);
        let temp_dir = TempDir::new().unwrap();
        let keep = temp_dir.path().join("a.txt");
        let dup = temp_dir.path().join("b.txt");
        fs::write(&keep, "original").unwrap();
        fs::write(&dup, "original").unwrap();
        let recs = records(&[keep.clone(), dup.clone()]);
        fs::write(&dup, "grown since the scan").unwrap();

        let result = engine.process_duplicates(&recs).unwrap();
        assert_eq!(
            result.deleted, 0,
            "dry run must not promise a refused delete"
        );
        assert_eq!(result.refused.len(), 1);
        assert!(result.refused[0].contains("size changed"));
    }

    #[test]
    fn test_gate_refuses_stale_index_hash_disagreement() {
        let engine = DedupeEngine::new(DedupeStrategy::Delete, false);
        let temp_dir = TempDir::new().unwrap();
        let keep = temp_dir.path().join("a.txt");
        let dup = temp_dir.path().join("b.txt");
        fs::write(&keep, "one").unwrap();
        fs::write(&dup, "two").unwrap();

        // A stale hash index can group files whose current records differ.
        let result = engine
            .process_duplicates(&records(&[keep.clone(), dup.clone()]))
            .unwrap();
        assert!(dup.exists());
        assert_eq!(result.refused.len(), 1);
        assert!(result.refused[0].contains("stale"));
    }

    #[cfg(unix)]
    #[test]
    fn test_gate_refuses_symlink_duplicate() {
        let engine = DedupeEngine::new(DedupeStrategy::Delete, false);
        let temp_dir = TempDir::new().unwrap();
        let keep = temp_dir.path().join("a.txt");
        let target = temp_dir.path().join("target.txt");
        let link = temp_dir.path().join("b_link.txt");
        fs::write(&keep, "content").unwrap();
        fs::write(&target, "content").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();

        // Record the link as an old scan did: target's hash, link path.
        let mut link_rec = record(&link);
        link_rec.hash = record(&target).hash;
        let result = engine
            .process_duplicates(&[record(&keep), link_rec])
            .unwrap();

        assert!(fs::symlink_metadata(&link).is_ok());
        assert!(target.exists());
        assert_eq!(result.deleted, 0);
        assert!(result.refused[0].contains("not a regular file"));
    }

    #[cfg(unix)]
    #[test]
    fn test_gate_refuses_symlink_as_kept_file() {
        // R2: a link sorting first must not be kept while its target, the
        // only real copy, is deleted.
        let engine = DedupeEngine::new(DedupeStrategy::Delete, false);
        let temp_dir = TempDir::new().unwrap();
        let link = temp_dir.path().join("a_link.txt");
        let target = temp_dir.path().join("b.txt");
        fs::write(&target, "only copy").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let result = engine
            .process_duplicates(&[record(&link), record(&target)])
            .unwrap();

        assert_eq!(fs::read_to_string(&target).unwrap(), "only copy");
        assert_eq!(result.deleted, 0);
        assert!(result.refused[0].contains("Kept file"));
    }

    #[cfg(unix)]
    #[test]
    fn test_gate_refuses_hard_link_to_kept_file() {
        let engine = DedupeEngine::new(DedupeStrategy::Delete, false);
        let temp_dir = TempDir::new().unwrap();
        let keep = temp_dir.path().join("a.txt");
        let hard = temp_dir.path().join("b.txt");
        fs::write(&keep, "content").unwrap();
        fs::hard_link(&keep, &hard).unwrap();

        let result = engine
            .process_duplicates(&records(&[keep.clone(), hard.clone()]))
            .unwrap();

        assert!(hard.exists());
        assert_eq!(result.deleted, 0);
        assert_eq!(result.space_freed, 0);
        assert!(result.refused[0].contains("same device and inode"));
    }

    #[cfg(unix)]
    #[test]
    fn test_dedupe_engine_symlink() {
        let engine = DedupeEngine::new(DedupeStrategy::Symlink, false);
        let temp_dir = TempDir::new().unwrap();
        let root = fs::canonicalize(temp_dir.path()).unwrap();
        let keep = root.join("keep").join("a.txt");
        let dup = root.join("other").join("b.txt");
        fs::create_dir_all(keep.parent().unwrap()).unwrap();
        fs::create_dir_all(dup.parent().unwrap()).unwrap();
        fs::write(&keep, "linked content").unwrap();
        fs::write(&dup, "linked content").unwrap();

        let result = engine
            .process_duplicates(&records(&[keep.clone(), dup.clone()]))
            .unwrap();

        assert_eq!(result.symlinked, 1);
        assert_eq!(result.failed, 0);
        assert!(fs::symlink_metadata(&dup).unwrap().file_type().is_symlink());
        let link_target = fs::read_link(&dup).unwrap();
        assert!(link_target.is_absolute(), "{link_target:?}");
        assert_eq!(link_target, keep);
        assert_eq!(fs::read_to_string(&dup).unwrap(), "linked content");
        assert!(fs::symlink_metadata(&keep).unwrap().is_file());
        // No temporary link left behind.
        let leftovers: Vec<_> = fs::read_dir(dup.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(leftovers, vec![std::ffi::OsString::from("b.txt")]);
    }

    #[cfg(unix)]
    #[test]
    fn test_dedupe_engine_symlink_failure_keeps_duplicate() {
        use std::os::unix::fs::PermissionsExt;

        let engine = DedupeEngine::new(DedupeStrategy::Symlink, false);
        let temp_dir = TempDir::new().unwrap();
        let keep = temp_dir.path().join("a.txt");
        let locked = temp_dir.path().join("locked");
        fs::create_dir(&locked).unwrap();
        let dup = locked.join("b.txt");
        fs::write(&keep, "content").unwrap();
        fs::write(&dup, "content").unwrap();
        let recs = records(&[keep.clone(), dup.clone()]);

        // The temp link cannot be created in a read-only directory; the
        // duplicate must survive untouched.
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
        let result = engine.process_duplicates(&recs).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(result.failed, 1);
        assert!(fs::symlink_metadata(&dup).unwrap().is_file());
        assert_eq!(fs::read_to_string(&dup).unwrap(), "content");
    }

    /// Mutator that records calls and changes nothing.
    #[derive(Default, Clone)]
    struct Recorder(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

    impl Mutator for Recorder {
        fn delete(&self, path: &[u8]) -> Result<()> {
            self.0
                .lock()
                .unwrap()
                .push(format!("delete {}", String::from_utf8_lossy(path)));
            Ok(())
        }
        fn move_to(&self, from: &[u8], to: &[u8]) -> Result<()> {
            self.0.lock().unwrap().push(format!(
                "move {} {}",
                String::from_utf8_lossy(from),
                String::from_utf8_lossy(to)
            ));
            Ok(())
        }
    }

    #[test]
    fn test_actions_go_through_the_mutator_only_after_the_gate() {
        let recorder = Recorder::default();
        let engine =
            DedupeEngine::with_mutator(DedupeStrategy::Delete, false, Box::new(recorder.clone()));
        let temp_dir = TempDir::new().unwrap();
        let keep = temp_dir.path().join("a.txt");
        let ok = temp_dir.path().join("b.txt");
        let changed = temp_dir.path().join("c.txt");
        for p in [&keep, &ok, &changed] {
            fs::write(p, "same").unwrap();
        }
        let recs = records(&[keep.clone(), ok.clone(), changed.clone()]);
        rewrite_keep_mtime(&changed, "diff");

        let result = engine.process_duplicates(&recs).unwrap();
        assert_eq!(result.deleted, 1);
        assert_eq!(result.refused.len(), 1);
        // Only the duplicate that passed the gate reached the mutator.
        assert_eq!(
            *recorder.0.lock().unwrap(),
            vec![format!("delete {}", ok.display())]
        );
        assert!(ok.exists(), "the recorder changes nothing");
    }

    #[test]
    fn test_archive_never_overwrites_an_existing_target() {
        let temp_dir = TempDir::new().unwrap();
        let archive = temp_dir.path().join("archive");
        let engine = DedupeEngine::new(DedupeStrategy::Archive(archive.clone()), false);
        let keep = temp_dir.path().join("a.txt");
        let dup = temp_dir.path().join("b.txt");
        fs::write(&keep, "same").unwrap();
        fs::write(&dup, "same").unwrap();
        let recs = records(&[keep.clone(), dup.clone()]);
        let target = archive.join(dup.strip_prefix("/").unwrap());
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, "older archived file").unwrap();

        let result = engine.process_duplicates(&recs).unwrap();
        assert_eq!(result.failed, 1);
        assert!(dup.exists());
        assert_eq!(fs::read_to_string(&target).unwrap(), "older archived file");
    }

    #[test]
    fn test_dedupe_result_summary() {
        let result = DedupeResult {
            deleted: 5,
            moved: 3,
            symlinked: 2,
            archived: 1,
            skipped: 1,
            failed: 0,
            space_freed: 10 * 1024 * 1024, // 10 MB
            refused: Vec::new(),
        };

        assert_eq!(result.total_processed(), 11);
        assert!(result.summary().contains("11 files"));
        assert!(result.summary().contains("10 MB"));
    }
}
