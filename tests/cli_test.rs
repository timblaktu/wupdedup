mod common;

use anyhow::Result;
use assert_cmd::Command;
use predicates::prelude::*;
use std::fs;
use std::path::Path;
use tempfile::TempDir;

/// The binary under test, isolated from the developer's environment: no
/// inherited env vars (`WUPDEDUP_*`, `RUST_LOG`, ...) and a working
/// directory inside the test's temp dir, so no `config.toml`,
/// `config.local.toml` or `.env` from the repo is loaded and nothing is
/// written into the repo.
fn wupdedup(cwd: &Path) -> Result<Command> {
    let mut cmd = Command::cargo_bin("wupdedup")?;
    cmd.env_clear().current_dir(cwd);
    Ok(cmd)
}

#[test]
fn test_cli_help() -> Result<()> {
    let temp_dir = TempDir::new()?;
    let mut cmd = wupdedup(temp_dir.path())?;
    cmd.arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "A modular multicloud storage management",
        ))
        .stdout(predicate::str::contains("Commands:"))
        .stdout(predicate::str::contains("scan"))
        .stdout(predicate::str::contains("dedupe"))
        .stdout(predicate::str::contains("stats"));

    Ok(())
}

#[test]
fn test_cli_version() -> Result<()> {
    let temp_dir = TempDir::new()?;
    let mut cmd = wupdedup(temp_dir.path())?;
    cmd.arg("--version")
        .assert()
        .success()
        .stdout(predicate::str::contains("wupdedup"));

    Ok(())
}

#[test]
fn test_scan_command() -> Result<()> {
    let temp_dir = TempDir::new()?;
    let test_dir = temp_dir.path().join("test_files");
    fs::create_dir_all(&test_dir)?;

    // Create test files
    fs::write(test_dir.join("file1.txt"), "content1")?;
    fs::write(test_dir.join("file2.txt"), "content2")?;

    // Create a test database
    let db_file = temp_dir.path().join("test.db");

    let mut cmd = wupdedup(temp_dir.path())?;
    cmd.arg("--db-file")
        .arg(db_file.to_str().unwrap())
        .arg("scan")
        .arg("--local")
        .arg(test_dir.to_str().unwrap())
        .assert()
        .success();

    Ok(())
}

#[test]
fn test_scan_empty_directory() -> Result<()> {
    let temp_dir = TempDir::new()?;

    // Create a test database
    let db_file = temp_dir.path().join("test.db");

    let mut cmd = wupdedup(temp_dir.path())?;
    cmd.arg("--db-file")
        .arg(db_file.to_str().unwrap())
        .arg("scan")
        .arg("--local")
        .arg(temp_dir.path().to_str().unwrap())
        .assert()
        .success();

    Ok(())
}

#[test]
fn test_dedupe_command() -> Result<()> {
    let temp_dir = TempDir::new()?;
    let test_dir = temp_dir.path().join("test_files");
    fs::create_dir_all(&test_dir)?;

    // Create duplicate files
    fs::write(test_dir.join("dup1.txt"), "duplicate content")?;
    fs::write(test_dir.join("dup2.txt"), "duplicate content")?;
    fs::write(test_dir.join("unique.txt"), "unique content")?;

    // Create a test database
    let db_file = temp_dir.path().join("test.db");

    // First scan the files
    let mut scan_cmd = wupdedup(temp_dir.path())?;
    scan_cmd
        .arg("--db-file")
        .arg(db_file.to_str().unwrap())
        .arg("scan")
        .arg("--local")
        .arg(test_dir.to_str().unwrap())
        .assert()
        .success();

    // Then run dedupe
    let mut dedupe_cmd = wupdedup(temp_dir.path())?;
    dedupe_cmd
        .arg("--db-file")
        .arg(db_file.to_str().unwrap())
        .arg("dedupe")
        .arg("--show-only")
        .assert()
        .success()
        .stdout(predicate::str::contains("Duplicate Files Report"))
        .stdout(predicate::str::contains("Files (2)"));

    Ok(())
}

#[test]
fn test_stats_command() -> Result<()> {
    let temp_dir = TempDir::new()?;
    let test_dir = temp_dir.path().join("test_files");
    fs::create_dir_all(&test_dir)?;

    // Create test files
    fs::write(test_dir.join("file1.txt"), "content1")?;
    fs::write(test_dir.join("file2.txt"), "content2")?;
    fs::write(test_dir.join("file3.txt"), "content3")?;

    let db_file = temp_dir.path().join("test.db");

    // First scan the files
    let mut scan_cmd = wupdedup(temp_dir.path())?;
    scan_cmd
        .arg("--db-file")
        .arg(db_file.to_str().unwrap())
        .arg("scan")
        .arg("--local")
        .arg(test_dir.to_str().unwrap())
        .assert()
        .success();

    // Then check stats
    let mut stats_cmd = wupdedup(temp_dir.path())?;
    stats_cmd
        .arg("--db-file")
        .arg(db_file.to_str().unwrap())
        .arg("stats")
        .assert()
        .success()
        .stdout(predicate::str::contains("local storage: 3 files indexed"));

    Ok(())
}

#[test]
fn test_scan_with_subdirectories() -> Result<()> {
    let temp_dir = TempDir::new()?;
    let test_dir = temp_dir.path().join("test_files");
    let sub_dir = test_dir.join("subdir");
    fs::create_dir_all(&sub_dir)?;

    // Create files in root and subdirectory
    fs::write(test_dir.join("root.txt"), "root content")?;
    fs::write(sub_dir.join("sub.txt"), "sub content")?;

    // Create a test database
    let db_file = temp_dir.path().join("test.db");

    let mut cmd = wupdedup(temp_dir.path())?;
    cmd.arg("--db-file")
        .arg(db_file.to_str().unwrap())
        .arg("scan")
        .arg("--local")
        .arg(test_dir.to_str().unwrap())
        .assert()
        .success();

    Ok(())
}

#[test]
fn test_multiple_scans_are_idempotent() -> Result<()> {
    let temp_dir = TempDir::new()?;
    let test_dir = temp_dir.path().join("test_files");
    fs::create_dir_all(&test_dir)?;

    fs::write(test_dir.join("file1.txt"), "content1")?;
    fs::write(test_dir.join("file2.txt"), "content2")?;

    let db_file = temp_dir.path().join("test.db");

    // First scan
    let mut scan1 = wupdedup(temp_dir.path())?;
    scan1
        .arg("--db-file")
        .arg(db_file.to_str().unwrap())
        .arg("scan")
        .arg("--local")
        .arg(test_dir.to_str().unwrap())
        .assert()
        .success();

    // Second scan (should update, not duplicate)
    let mut scan2 = wupdedup(temp_dir.path())?;
    scan2
        .arg("--db-file")
        .arg(db_file.to_str().unwrap())
        .arg("scan")
        .arg("--local")
        .arg(test_dir.to_str().unwrap())
        .assert()
        .success();

    // Check stats - should still be 2 files
    let mut stats = wupdedup(temp_dir.path())?;
    stats
        .arg("--db-file")
        .arg(db_file.to_str().unwrap())
        .arg("stats")
        .assert()
        .success()
        .stdout(predicate::str::contains("local storage: 2 files indexed"));

    Ok(())
}

#[test]
fn test_log_level_argument() -> Result<()> {
    let temp_dir = TempDir::new()?;

    // Create a test database
    let db_file = temp_dir.path().join("test.db");

    let mut cmd = wupdedup(temp_dir.path())?;
    cmd.arg("--db-file")
        .arg(db_file.to_str().unwrap())
        .arg("--log-level")
        .arg("debug")
        .arg("scan")
        .arg("--local")
        .arg(temp_dir.path().to_str().unwrap())
        .assert()
        .success();

    Ok(())
}

#[test]
fn test_invalid_directory_error() -> Result<()> {
    let temp_dir = TempDir::new()?;
    let mut cmd = wupdedup(temp_dir.path())?;
    cmd.arg("scan")
        .arg("--local")
        .arg("/nonexistent/directory/path")
        .assert()
        .failure()
        .stderr(predicate::str::contains("does not exist"));

    Ok(())
}

#[test]
fn test_dedupe_finds_identical_files() -> Result<()> {
    let temp_dir = TempDir::new()?;
    let test_dir = temp_dir.path().join("test_files");
    fs::create_dir_all(&test_dir)?;

    // Create three identical files
    let content = "identical content for testing";
    fs::write(test_dir.join("copy1.txt"), content)?;
    fs::write(test_dir.join("copy2.txt"), content)?;
    fs::write(test_dir.join("copy3.txt"), content)?;

    let db_file = temp_dir.path().join("test.db");

    // Scan
    let mut scan = wupdedup(temp_dir.path())?;
    scan.arg("--db-file")
        .arg(db_file.to_str().unwrap())
        .arg("scan")
        .arg("--local")
        .arg(test_dir.to_str().unwrap())
        .assert()
        .success();

    // Check dedupe finds all three
    let mut dedupe = wupdedup(temp_dir.path())?;
    dedupe
        .arg("--db-file")
        .arg(db_file.to_str().unwrap())
        .arg("dedupe")
        .arg("--show-only")
        .assert()
        .success()
        .stdout(predicate::str::contains("Files (3)"))
        // Each file has BLAKE3, MD5 and SHA-1: still one group, not three.
        .stdout(predicate::str::contains("Total duplicate groups: 1"))
        .stdout(predicate::str::contains("copy1.txt"))
        .stdout(predicate::str::contains("copy2.txt"))
        .stdout(predicate::str::contains("copy3.txt"));

    Ok(())
}

#[test]
fn test_dedupe_delete_strategy() -> Result<()> {
    let temp_dir = TempDir::new()?;
    let test_dir = temp_dir.path().join("test_files");
    fs::create_dir_all(&test_dir)?;

    // Create duplicate files (file1 will be kept as it sorts first alphabetically)
    let content = "duplicate content for deletion test";
    let file1 = test_dir.join("file1.txt");
    let file2 = test_dir.join("file2.txt");
    let file3 = test_dir.join("file3.txt");

    fs::write(&file1, content)?;
    fs::write(&file2, content)?;
    fs::write(&file3, content)?;

    let db_file = temp_dir.path().join("test.db");

    // Scan
    let mut scan = wupdedup(temp_dir.path())?;
    scan.arg("--db-file")
        .arg(db_file.to_str().unwrap())
        .arg("scan")
        .arg("--local")
        .arg(test_dir.to_str().unwrap())
        .assert()
        .success();

    // Dedupe with delete strategy (dry run first)
    let mut dedupe_dry = wupdedup(temp_dir.path())?;
    dedupe_dry
        .arg("--db-file")
        .arg(db_file.to_str().unwrap())
        .arg("dedupe")
        .arg("--strategy")
        .arg("delete")
        .arg("--dry-run")
        .arg("--yes")
        .assert()
        .success()
        .stdout(predicate::str::contains("DRY RUN MODE"));

    // Verify all files still exist after dry run
    assert!(file1.exists());
    assert!(file2.exists());
    assert!(file3.exists());

    // Dedupe with delete strategy (actual)
    let mut dedupe = wupdedup(temp_dir.path())?;
    dedupe
        .arg("--db-file")
        .arg(db_file.to_str().unwrap())
        .arg("dedupe")
        .arg("--strategy")
        .arg("delete")
        .arg("--yes")
        .assert()
        .success()
        .stdout(predicate::str::contains("Deduplication Complete"));

    // Verify first file remains, others deleted
    assert!(file1.exists(), "Original file should remain");
    assert!(!file2.exists(), "Duplicate 1 should be deleted");
    assert!(!file3.exists(), "Duplicate 2 should be deleted");

    Ok(())
}

#[test]
fn test_dedupe_move_strategy() -> Result<()> {
    let temp_dir = TempDir::new()?;
    let test_dir = temp_dir.path().join("test_files");
    let target_dir = temp_dir.path().join("duplicates");
    fs::create_dir_all(&test_dir)?;

    // Create duplicate files (file1 will be kept as it sorts first alphabetically)
    let content = "duplicate content for move test";
    let file1 = test_dir.join("file1.txt");
    let file2 = test_dir.join("file2.txt");

    fs::write(&file1, content)?;
    fs::write(&file2, content)?;

    let db_file = temp_dir.path().join("test.db");

    // Scan
    let mut scan = wupdedup(temp_dir.path())?;
    scan.arg("--db-file")
        .arg(db_file.to_str().unwrap())
        .arg("scan")
        .arg("--local")
        .arg(test_dir.to_str().unwrap())
        .assert()
        .success();

    // Dedupe with move strategy
    let mut dedupe = wupdedup(temp_dir.path())?;
    dedupe
        .arg("--db-file")
        .arg(db_file.to_str().unwrap())
        .arg("dedupe")
        .arg("--strategy")
        .arg("move")
        .arg("--target-dir")
        .arg(target_dir.to_str().unwrap())
        .arg("--yes")
        .assert()
        .success();

    // Verify first file remains, second is moved
    assert!(file1.exists(), "Original file should remain");
    assert!(
        !file2.exists(),
        "Duplicate should be moved from original location"
    );
    assert!(
        target_dir.join("file2.txt").exists(),
        "Duplicate should be in target directory"
    );

    Ok(())
}

#[test]
fn test_dedupe_archive_strategy() -> Result<()> {
    let temp_dir = TempDir::new()?;
    let test_dir = temp_dir.path().join("test_files");
    let archive_dir = temp_dir.path().join("archive");
    fs::create_dir_all(&test_dir)?;

    // Create duplicate files in subdirectory (file1 will be kept as it sorts first)
    let subdir = test_dir.join("subdir");
    fs::create_dir_all(&subdir)?;

    let content = "duplicate content for archive test";
    let file1 = subdir.join("file1.dat");
    let file2 = subdir.join("file2.dat");

    fs::write(&file1, content)?;
    fs::write(&file2, content)?;

    let db_file = temp_dir.path().join("test.db");

    // Scan
    let mut scan = wupdedup(temp_dir.path())?;
    scan.arg("--db-file")
        .arg(db_file.to_str().unwrap())
        .arg("scan")
        .arg("--local")
        .arg(test_dir.to_str().unwrap())
        .assert()
        .success();

    // Dedupe with archive strategy
    let mut dedupe = wupdedup(temp_dir.path())?;
    dedupe
        .arg("--db-file")
        .arg(db_file.to_str().unwrap())
        .arg("dedupe")
        .arg("--strategy")
        .arg("archive")
        .arg("--target-dir")
        .arg(archive_dir.to_str().unwrap())
        .arg("--yes")
        .assert()
        .success();

    // Verify first file remains, second is archived with preserved path structure
    assert!(file1.exists(), "Original file should remain");
    assert!(
        !file2.exists(),
        "Duplicate should be archived from original location"
    );
    // Keys are canonical absolute paths; the archive mirrors them under
    // the archive dir without the leading '/'.
    let canonical_file2 = fs::canonicalize(&subdir)?.join("file2.dat");
    let archived = archive_dir.join(canonical_file2.strip_prefix("/")?);
    assert_eq!(
        fs::read_to_string(&archived)?,
        content,
        "Archived file should exist at {}",
        archived.display()
    );

    Ok(())
}

#[test]
fn test_dedupe_no_duplicates() -> Result<()> {
    let temp_dir = TempDir::new()?;
    let test_dir = temp_dir.path().join("test_files");
    fs::create_dir_all(&test_dir)?;

    // Create unique files
    fs::write(test_dir.join("unique1.txt"), "unique content 1")?;
    fs::write(test_dir.join("unique2.txt"), "unique content 2")?;
    fs::write(test_dir.join("unique3.txt"), "unique content 3")?;

    let db_file = temp_dir.path().join("test.db");

    // Scan
    let mut scan = wupdedup(temp_dir.path())?;
    scan.arg("--db-file")
        .arg(db_file.to_str().unwrap())
        .arg("scan")
        .arg("--local")
        .arg(test_dir.to_str().unwrap())
        .assert()
        .success();

    // Check dedupe finds no duplicates
    let mut dedupe = wupdedup(temp_dir.path())?;
    dedupe
        .arg("--db-file")
        .arg(db_file.to_str().unwrap())
        .arg("dedupe")
        .arg("--show-only")
        .assert()
        .success()
        .stdout(predicate::str::contains("No duplicate files found"));

    Ok(())
}

#[test]
fn test_dedupe_strategy_without_yes_is_report_only() -> Result<()> {
    let temp_dir = TempDir::new()?;
    let test_dir = temp_dir.path().join("test_files");
    fs::create_dir_all(&test_dir)?;

    let file1 = test_dir.join("file1.txt");
    let file2 = test_dir.join("file2.txt");
    fs::write(&file1, "same content")?;
    fs::write(&file2, "same content")?;

    let db_file = temp_dir.path().join("test.db");

    wupdedup(temp_dir.path())?
        .arg("--db-file")
        .arg(&db_file)
        .arg("scan")
        .arg("--local")
        .arg(&test_dir)
        .assert()
        .success();

    // A destructive strategy without --yes must only report.
    wupdedup(temp_dir.path())?
        .arg("--db-file")
        .arg(&db_file)
        .arg("dedupe")
        .arg("--strategy")
        .arg("delete")
        .assert()
        .success()
        .stdout(predicate::str::contains("REPORT ONLY"));

    assert!(file1.exists());
    assert!(file2.exists(), "report-only run must not delete anything");

    Ok(())
}

#[test]
fn test_dedupe_auto_flag_is_gone() -> Result<()> {
    let temp_dir = TempDir::new()?;
    wupdedup(temp_dir.path())?
        .arg("dedupe")
        .arg("--strategy")
        .arg("delete")
        .arg("--auto")
        .assert()
        .failure()
        .stderr(predicate::str::contains("--auto"));

    Ok(())
}

#[cfg(unix)]
#[test]
fn test_dedupe_failed_action_exits_non_zero() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let temp_dir = TempDir::new()?;
    let test_dir = temp_dir.path().join("test_files");
    let locked = test_dir.join("locked");
    fs::create_dir_all(&locked)?;

    // file1 sorts first and is kept; the duplicate sits in a directory that
    // will be read-only, so deleting it fails.
    let file1 = test_dir.join("a_file1.txt");
    let file2 = locked.join("file2.txt");
    fs::write(&file1, "same content")?;
    fs::write(&file2, "same content")?;

    let db_file = temp_dir.path().join("test.db");

    wupdedup(temp_dir.path())?
        .arg("--db-file")
        .arg(&db_file)
        .arg("scan")
        .arg("--local")
        .arg(&test_dir)
        .assert()
        .success();

    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555))?;
    let assert = wupdedup(temp_dir.path())?
        .arg("--db-file")
        .arg(&db_file)
        .arg("dedupe")
        .arg("--strategy")
        .arg("delete")
        .arg("--yes")
        .assert();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755))?;

    assert
        .failure()
        .stderr(predicate::str::contains("dedupe action(s) failed"));
    assert!(file2.exists());

    Ok(())
}

#[test]
fn test_same_tree_scanned_via_relative_and_absolute_root() -> Result<()> {
    let temp_dir = TempDir::new()?;
    let test_dir = temp_dir.path().join("test_files");
    fs::create_dir_all(&test_dir)?;
    fs::write(test_dir.join("one.txt"), "first file")?;
    fs::write(test_dir.join("two.txt"), "second file")?;

    let db_file = temp_dir.path().join("test.db");

    // Relative root, resolved against the working directory.
    wupdedup(temp_dir.path())?
        .arg("--db-file")
        .arg(&db_file)
        .arg("scan")
        .arg("--local")
        .arg("test_files")
        .assert()
        .success();

    // Absolute root for the same tree.
    wupdedup(temp_dir.path())?
        .arg("--db-file")
        .arg(&db_file)
        .arg("scan")
        .arg("--local")
        .arg(&test_dir)
        .assert()
        .success();

    // Both scans map to the same canonical keys: no file is its own duplicate.
    wupdedup(temp_dir.path())?
        .arg("--db-file")
        .arg(&db_file)
        .arg("dedupe")
        .arg("--strategy")
        .arg("delete")
        .arg("--yes")
        .assert()
        .success()
        .stdout(predicate::str::contains("No duplicate files found"));

    assert!(test_dir.join("one.txt").exists());
    assert!(test_dir.join("two.txt").exists());

    Ok(())
}

fn scan_dir(db_file: &std::path::Path, dir: &std::path::Path) -> Result<()> {
    wupdedup(db_file.parent().unwrap())?
        .arg("--db-file")
        .arg(db_file)
        .arg("scan")
        .arg("--local")
        .arg(dir)
        .assert()
        .success();
    Ok(())
}

fn dedupe_delete_yes(db_file: &std::path::Path) -> Result<assert_cmd::assert::Assert> {
    Ok(wupdedup(db_file.parent().unwrap())?
        .arg("--db-file")
        .arg(db_file)
        .arg("dedupe")
        .arg("--strategy")
        .arg("delete")
        .arg("--yes")
        .assert())
}

#[test]
fn test_dedupe_refuses_file_changed_after_scan() -> Result<()> {
    let temp_dir = TempDir::new()?;
    let test_dir = temp_dir.path().join("test_files");
    fs::create_dir_all(&test_dir)?;
    let keep = test_dir.join("a.txt");
    let dup = test_dir.join("b.txt");
    fs::write(&keep, "shared content")?;
    fs::write(&dup, "shared content")?;
    let db_file = temp_dir.path().join("test.db");

    scan_dir(&db_file, &test_dir)?;

    // The user edits b.txt after the scan; the index is now stale.
    fs::write(&dup, "edited after the scan, now unique")?;

    dedupe_delete_yes(&db_file)?
        .success()
        .stdout(predicate::str::contains("Refused by safety check"));

    assert!(keep.exists());
    assert_eq!(
        fs::read_to_string(&dup)?,
        "edited after the scan, now unique"
    );

    Ok(())
}

#[test]
fn test_dedupe_after_rescan_ignores_stale_index_entry() -> Result<()> {
    let temp_dir = TempDir::new()?;
    let test_dir = temp_dir.path().join("test_files");
    fs::create_dir_all(&test_dir)?;
    let keep = test_dir.join("a.txt");
    let dup = test_dir.join("b.txt");
    fs::write(&keep, "shared content")?;
    fs::write(&dup, "shared content")?;
    let db_file = temp_dir.path().join("test.db");

    scan_dir(&db_file, &test_dir)?;
    fs::write(&dup, "edited, then rescanned")?;
    // The rescan updates b.txt's record but leaves its old hash index entry.
    scan_dir(&db_file, &test_dir)?;

    dedupe_delete_yes(&db_file)?.success();

    assert!(keep.exists());
    assert_eq!(fs::read_to_string(&dup)?, "edited, then rescanned");

    Ok(())
}

#[cfg(unix)]
#[test]
fn test_dedupe_symlink_in_scanned_tree_keeps_target() -> Result<()> {
    let temp_dir = TempDir::new()?;
    let test_dir = temp_dir.path().join("test_files");
    fs::create_dir_all(&test_dir)?;
    // The link sorts first. If it were indexed with its target's hash it
    // would be kept and the target, the only real copy, deleted.
    let target = test_dir.join("b_real.txt");
    let link = test_dir.join("a_link.txt");
    fs::write(&target, "the only real copy")?;
    std::os::unix::fs::symlink(&target, &link)?;
    let db_file = temp_dir.path().join("test.db");

    scan_dir(&db_file, &test_dir)?;

    dedupe_delete_yes(&db_file)?
        .success()
        .stdout(predicate::str::contains("No duplicate files found"));

    assert_eq!(fs::read_to_string(&target)?, "the only real copy");
    assert!(fs::symlink_metadata(&link)?.file_type().is_symlink());

    Ok(())
}

#[cfg(unix)]
#[test]
fn test_dedupe_symlink_strategy() -> Result<()> {
    let temp_dir = TempDir::new()?;
    let test_dir = temp_dir.path().join("test_files");
    fs::create_dir_all(&test_dir)?;
    let keep = test_dir.join("a.txt");
    let dup = test_dir.join("sub").join("b.txt");
    fs::create_dir_all(dup.parent().unwrap())?;
    fs::write(&keep, "symlink me")?;
    fs::write(&dup, "symlink me")?;
    let db_file = temp_dir.path().join("test.db");

    // Relative root: the link target must still be absolute.
    wupdedup(temp_dir.path())?
        .arg("--db-file")
        .arg(&db_file)
        .arg("scan")
        .arg("--local")
        .arg("test_files")
        .assert()
        .success();

    wupdedup(temp_dir.path())?
        .arg("--db-file")
        .arg(&db_file)
        .arg("dedupe")
        .arg("--strategy")
        .arg("symlink")
        .arg("--yes")
        .assert()
        .success();

    assert!(fs::symlink_metadata(&keep)?.is_file());
    assert!(fs::symlink_metadata(&dup)?.file_type().is_symlink());
    assert_eq!(fs::read_link(&dup)?, fs::canonicalize(&keep)?);
    assert_eq!(fs::read_to_string(&dup)?, "symlink me");

    Ok(())
}

#[test]
fn test_stats_and_dedupe_never_create_an_index() -> Result<()> {
    let temp_dir = TempDir::new()?;
    let db_file = temp_dir.path().join("missing.db");
    for cmd in ["stats", "dedupe"] {
        wupdedup(temp_dir.path())?
            .arg("--db-file")
            .arg(&db_file)
            .arg(cmd)
            .assert()
            .failure()
            .stderr(predicate::str::contains("run `wupdedup scan` first"));
        assert!(!db_file.exists(), "{cmd} created {}", db_file.display());
    }
    Ok(())
}

#[test]
fn test_old_index_format_says_delete_and_rescan() -> Result<()> {
    let temp_dir = TempDir::new()?;
    let test_dir = temp_dir.path().join("test_files");
    fs::create_dir_all(&test_dir)?;
    fs::write(test_dir.join("a.txt"), "a")?;
    // Not a SQLite file, like an index written by the redb-based versions.
    let db_file = temp_dir.path().join("old.db");
    fs::write(&db_file, vec![0xABu8; 8192])?;

    for args in [
        vec!["stats"],
        vec!["scan", "--local", test_dir.to_str().unwrap()],
    ] {
        wupdedup(temp_dir.path())?
            .arg("--db-file")
            .arg(&db_file)
            .args(&args)
            .assert()
            .failure()
            .stderr(predicate::str::contains("Index format changed"))
            .stderr(predicate::str::contains("rescan"));
    }
    Ok(())
}

/// db_file from config.toml is used when neither --db-file nor the
/// environment set it (the old CLI default always won).
#[test]
fn test_config_file_db_file_is_used_without_cli_flag() -> Result<()> {
    let temp_dir = TempDir::new()?;
    let test_dir = temp_dir.path().join("test_files");
    fs::create_dir_all(&test_dir)?;
    fs::write(test_dir.join("a.txt"), "a")?;
    fs::write(
        temp_dir.path().join("config.toml"),
        "db_file = \"from-config.db\"\n",
    )?;

    wupdedup(temp_dir.path())?
        .arg("scan")
        .arg("--local")
        .arg(&test_dir)
        .assert()
        .success();

    assert!(temp_dir.path().join("from-config.db").exists());
    assert!(!temp_dir.path().join("wupdedup.db").exists());
    Ok(())
}

/// Precedence: --db-file > WUPDEDUP_DB_FILE > config.toml.
#[test]
fn test_cli_flag_beats_env_beats_config_file() -> Result<()> {
    let temp_dir = TempDir::new()?;
    let test_dir = temp_dir.path().join("test_files");
    fs::create_dir_all(&test_dir)?;
    fs::write(test_dir.join("a.txt"), "a")?;
    fs::write(
        temp_dir.path().join("config.toml"),
        "db_file = \"from-config.db\"\n",
    )?;

    wupdedup(temp_dir.path())?
        .env("WUPDEDUP_DB_FILE", "from-env.db")
        .arg("scan")
        .arg("--local")
        .arg(&test_dir)
        .assert()
        .success();
    assert!(temp_dir.path().join("from-env.db").exists());
    assert!(!temp_dir.path().join("from-config.db").exists());

    wupdedup(temp_dir.path())?
        .env("WUPDEDUP_DB_FILE", "from-env.db")
        .arg("--db-file")
        .arg("from-cli.db")
        .arg("scan")
        .arg("--local")
        .arg(&test_dir)
        .assert()
        .success();
    assert!(temp_dir.path().join("from-cli.db").exists());
    assert!(!temp_dir.path().join("from-config.db").exists());
    Ok(())
}

/// Nested keys are reachable from the environment with the `__`
/// separator: WUPDEDUP_LOCAL__ROOT_PATH sets local.root_path.
#[test]
fn test_env_nested_key_sets_local_root() -> Result<()> {
    let temp_dir = TempDir::new()?;
    let test_dir = temp_dir.path().join("test_files");
    fs::create_dir_all(&test_dir)?;
    fs::write(test_dir.join("a.txt"), "a")?;
    fs::write(test_dir.join("b.txt"), "b")?;
    let db_file = temp_dir.path().join("test.db");

    wupdedup(temp_dir.path())?
        .env("WUPDEDUP_LOCAL__ROOT_PATH", &test_dir)
        .arg("--db-file")
        .arg(&db_file)
        .arg("scan")
        .assert()
        .success();

    wupdedup(temp_dir.path())?
        .arg("--db-file")
        .arg(&db_file)
        .arg("--log-level")
        .arg("info")
        .arg("stats")
        .assert()
        .success()
        .stdout(predicate::str::contains("2 files indexed"));
    Ok(())
}

/// Rows of a non-local source are never acted on as local paths, even when
/// they carry a BLAKE3 digest and an mtime and the paths exist on disk.
#[test]
fn test_dedupe_never_acts_on_non_local_sources() -> Result<()> {
    use wupdedup::db::{DB, FileRow, path_bytes};
    use wupdedup::storage::local::FileInfo;

    let temp_dir = TempDir::new()?;
    let a = temp_dir.path().join("a.txt");
    let b = temp_dir.path().join("b.txt");
    fs::write(&a, "same")?;
    fs::write(&b, "same")?;
    let db_file = temp_dir.path().join("test.db");
    {
        let db = DB::init(db_file.to_str().unwrap())?;
        let bucket = db.source_bucket("remote", "rclone")?;
        for p in [&a, &b] {
            let info = FileInfo::from_path(p)?;
            let mut row = FileRow::new(path_bytes(p), info.size).with_hash("blake3", &info.hash);
            row.mtime_ns = i64::try_from(info.modified.as_nanosecond()).ok();
            bucket.put(&row)?;
        }
    }

    wupdedup(temp_dir.path())?
        .arg("--db-file")
        .arg(db_file.to_str().unwrap())
        .arg("dedupe")
        .arg("--strategy")
        .arg("delete")
        .arg("--yes")
        .assert()
        .success()
        .stdout(predicate::str::contains("Total duplicate groups: 1"))
        .stdout(predicate::str::contains("deleted: 0"));
    assert!(a.exists() && b.exists());
    Ok(())
}

/// A local file and a SmugMug entry with the same size and MD5 are reported
/// as one file in two sources.
#[test]
fn test_dedupe_reports_cross_source_matches() -> Result<()> {
    use wupdedup::db::{DB, FileRow};

    let temp_dir = TempDir::new()?;
    let test_dir = temp_dir.path().join("photos");
    fs::create_dir_all(&test_dir)?;
    fs::write(test_dir.join("img.jpg"), "abc")?;
    let db_file = temp_dir.path().join("test.db");

    wupdedup(temp_dir.path())?
        .arg("--db-file")
        .arg(db_file.to_str().unwrap())
        .arg("scan")
        .arg("--local")
        .arg(test_dir.to_str().unwrap())
        .assert()
        .success();
    {
        let db = DB::init(db_file.to_str().unwrap())?;
        db.source_bucket("smugmug", "smugmug")?.put(
            &FileRow::new("smugmug:album:img", 3)
                .with_hash("md5", "900150983cd24fb0d6963f7d28e17f72"),
        )?;
    }

    wupdedup(temp_dir.path())?
        .arg("--db-file")
        .arg(db_file.to_str().unwrap())
        .arg("dedupe")
        .arg("--show-only")
        .assert()
        .success()
        .stdout(predicate::str::contains("Same file in several sources"))
        .stdout(predicate::str::contains("[smugmug] smugmug:album:img"))
        .stdout(predicate::str::contains("img.jpg"));
    Ok(())
}

// ---- plan / apply (plan 002 P5) ----

fn run(dir: &Path, args: &[&std::ffi::OsStr]) -> Result<assert_cmd::assert::Assert> {
    Ok(wupdedup(dir)?.args(args).assert())
}

/// `wupdedup --db-file DB <args...>` in `dir`.
fn cmd(dir: &Path, db: &Path, args: &[&str]) -> Result<assert_cmd::assert::Assert> {
    let mut all: Vec<&std::ffi::OsStr> = vec!["--db-file".as_ref(), db.as_os_str()];
    all.extend(args.iter().map(std::ffi::OsStr::new));
    run(dir, &all)
}

/// A temp dir with a tree of files, scanned into `test.db`.
struct Library {
    dir: TempDir,
    root: std::path::PathBuf,
    db: std::path::PathBuf,
}

impl Library {
    fn new(files: &[(&str, &str)]) -> Result<Self> {
        let dir = TempDir::new()?;
        let root = dir.path().join("lib");
        for (rel, content) in files {
            let p = root.join(rel);
            fs::create_dir_all(p.parent().unwrap())?;
            fs::write(p, content)?;
        }
        let root = fs::canonicalize(&root)?;
        let db = dir.path().join("test.db");
        let lib = Self { dir, root, db };
        lib.scan()?;
        Ok(lib)
    }

    fn scan(&self) -> Result<()> {
        cmd(
            self.dir.path(),
            &self.db,
            &["scan", "--local", self.root.to_str().unwrap()],
        )?
        .success();
        Ok(())
    }

    fn path(&self, rel: &str) -> std::path::PathBuf {
        self.root.join(rel)
    }

    fn plan_file(&self, name: &str, extra: &[&str]) -> Result<std::path::PathBuf> {
        let out = self.dir.path().join(name);
        let mut args = vec!["plan", "--out", out.to_str().unwrap()];
        args.extend_from_slice(extra);
        cmd(self.dir.path(), &self.db, &args)?.success();
        Ok(out)
    }

    fn apply(&self, plan: &Path, yes: bool) -> Result<assert_cmd::assert::Assert> {
        let mut args = vec!["apply", plan.to_str().unwrap()];
        if yes {
            args.push("--yes");
        }
        cmd(self.dir.path(), &self.db, &args)
    }

    fn journal(&self) -> std::path::PathBuf {
        self.dir.path().join("test.db.journal.db")
    }
}

fn read_json(path: &Path) -> Result<serde_json::Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn write_json(path: &Path, value: &serde_json::Value) -> Result<()> {
    Ok(fs::write(path, serde_json::to_vec_pretty(value)?)?)
}

/// The group whose kept file ends with `name`.
fn group_kept<'a>(plan: &'a mut serde_json::Value, name: &str) -> &'a mut serde_json::Value {
    plan["groups"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|g| g["keep"]["path"].as_str().unwrap().ends_with(name))
        .unwrap_or_else(|| panic!("no group keeps {name}"))
}

/// DoD: scan -> plan -> edit the plan (drop one action, keep another file)
/// -> apply --yes: the disk ends up as the edited plan says.
#[test]
fn test_plan_edit_apply_round_trip() -> Result<()> {
    let lib = Library::new(&[
        ("a/1.txt", "alpha"),
        ("a/2.txt", "alpha"),
        ("a/3.txt", "alpha"),
        ("b/1.txt", "beta!"),
        ("b/2.txt", "beta!"),
        ("u.txt", "unique"),
    ])?;
    let plan_path = lib.plan_file("plan.json", &[])?;
    let mut plan = read_json(&plan_path)?;
    assert_eq!(plan["format"], "wupdedup-plan");
    assert_eq!(plan["version"], 1);
    assert_eq!(plan["groups"].as_array().unwrap().len(), 2);

    // Group a: keep a/1, but do not touch a/3.
    let a = group_kept(&mut plan, "a/1.txt");
    let actions = a["actions"].as_array_mut().unwrap();
    assert_eq!(actions.len(), 2);
    actions.retain(|x| !x["file"]["path"].as_str().unwrap().ends_with("a/3.txt"));
    // Group b: keep b/2 instead of b/1.
    let b = group_kept(&mut plan, "b/1.txt");
    let old_keep = b["keep"].take();
    b["keep"] = b["actions"][0]["file"].take();
    b["actions"][0]["file"] = old_keep;
    write_json(&plan_path, &plan)?;

    lib.apply(&plan_path, true)?
        .success()
        .stdout(predicate::str::contains("deleted: 2"))
        .stdout(predicate::str::contains("Apply Complete"));

    assert!(lib.path("a/1.txt").exists());
    assert!(!lib.path("a/2.txt").exists());
    assert!(
        lib.path("a/3.txt").exists(),
        "its action was removed from the plan"
    );
    assert!(!lib.path("b/1.txt").exists(), "no longer the kept file");
    assert!(lib.path("b/2.txt").exists(), "the plan now keeps it");
    assert!(lib.path("u.txt").exists());
    assert!(lib.journal().exists());
    Ok(())
}

/// apply without --yes reports and changes nothing, not even the journal.
#[test]
fn test_apply_without_yes_is_report_only() -> Result<()> {
    let lib = Library::new(&[("1.txt", "same"), ("2.txt", "same")])?;
    let plan_path = lib.plan_file("plan.json", &[])?;
    lib.apply(&plan_path, false)?
        .success()
        .stdout(predicate::str::contains("REPORT ONLY"))
        .stdout(predicate::str::contains("deleted: 1"));
    assert!(lib.path("2.txt").exists());
    assert!(!lib.journal().exists());
    Ok(())
}

/// DoD: a file changed or deleted after `plan` is refused; the other
/// actions still run.
#[test]
fn test_apply_refuses_stale_plan_entries() -> Result<()> {
    let lib = Library::new(&[
        ("1.txt", "same content"),
        ("2.txt", "same content"),
        ("3.txt", "same content"),
        ("4.txt", "same content"),
    ])?;
    let plan_path = lib.plan_file("plan.json", &[])?;
    fs::write(lib.path("2.txt"), "edited after the plan")?;
    fs::remove_file(lib.path("3.txt"))?;

    lib.apply(&plan_path, true)?
        .success()
        .stdout(predicate::str::contains("Refused by safety check"))
        .stdout(predicate::str::contains("size changed since scan"))
        .stdout(predicate::str::contains("no longer exists"))
        .stdout(predicate::str::contains("deleted: 1"));
    assert!(lib.path("1.txt").exists());
    assert_eq!(
        fs::read_to_string(lib.path("2.txt"))?,
        "edited after the plan"
    );
    assert!(!lib.path("4.txt").exists());
    Ok(())
}

/// A changed kept file refuses its whole group: deleting the duplicates
/// could lose the content.
#[test]
fn test_apply_refuses_group_whose_kept_file_changed() -> Result<()> {
    let lib = Library::new(&[("1.txt", "same"), ("2.txt", "same")])?;
    let plan_path = lib.plan_file("plan.json", &[])?;
    fs::write(lib.path("1.txt"), "kept file edited")?;
    lib.apply(&plan_path, true)?
        .success()
        .stdout(predicate::str::contains("Kept file"))
        .stdout(predicate::str::contains("deleted: 0"));
    assert!(lib.path("2.txt").exists());
    Ok(())
}

/// DoD: the journal is a separate file: deleting and rebuilding the index
/// does not lose it, and re-applying the same plan skips the done actions.
#[test]
fn test_journal_survives_index_rebuild() -> Result<()> {
    let lib = Library::new(&[("1.txt", "same"), ("2.txt", "same"), ("3.txt", "same")])?;
    let plan_path = lib.plan_file("plan.json", &[])?;
    lib.apply(&plan_path, true)?
        .success()
        .stdout(predicate::str::contains("deleted: 2"));

    for suffix in ["", "-wal", "-shm"] {
        let _ = fs::remove_file(format!("{}{suffix}", lib.db.display()));
    }
    assert!(!lib.db.exists());
    lib.scan()?;
    assert!(lib.journal().exists());

    lib.apply(&plan_path, true)?
        .success()
        .stdout(predicate::str::contains("already done: 2"))
        .stdout(predicate::str::contains("deleted: 0"))
        .stdout(predicate::str::contains("Refused").not());
    assert!(lib.path("1.txt").exists());
    Ok(())
}

/// --journal-file puts the journal elsewhere.
#[test]
fn test_journal_file_option() -> Result<()> {
    let lib = Library::new(&[("1.txt", "same"), ("2.txt", "same")])?;
    let plan_path = lib.plan_file("plan.json", &[])?;
    let journal = lib.dir.path().join("j/actions.db");
    cmd(
        lib.dir.path(),
        &lib.db,
        &[
            "--journal-file",
            journal.to_str().unwrap(),
            "apply",
            plan_path.to_str().unwrap(),
            "--yes",
        ],
    )?
    .success();
    assert!(journal.exists());
    assert!(!lib.journal().exists());
    Ok(())
}

/// DoD: `review` entries are never applied, whatever they list.
#[test]
fn test_review_entries_are_never_applied() -> Result<()> {
    let lib = Library::new(&[("1.txt", "same"), ("2.txt", "same"), ("x.txt", "other")])?;
    let plan_path = lib.plan_file("plan.json", &[])?;
    let mut plan = read_json(&plan_path)?;
    assert_eq!(plan["review"], serde_json::json!([]));
    // Move the only action into review, and list another file there too.
    let action = plan["groups"][0]["actions"]
        .as_array_mut()
        .unwrap()
        .remove(0);
    let x = lib.path("x.txt");
    plan["review"] = serde_json::json!([{
        "kind": "similar-image",
        "reason": "looks alike",
        "files": [
            {"source": "local", "file": action["file"]},
            {"source": "local", "file": {"path": x, "size": 5, "hashes": {}}}
        ],
        "evidence": {"op": "delete", "distance": 3}
    }]);
    write_json(&plan_path, &plan)?;

    lib.apply(&plan_path, true)?
        .success()
        .stdout(predicate::str::contains("deleted: 0"));
    assert!(lib.path("1.txt").exists());
    assert!(lib.path("2.txt").exists());
    assert!(x.exists());
    Ok(())
}

/// DoD: the same index gives byte-identical plans (also on stdout).
#[test]
fn test_plans_from_the_same_index_are_byte_identical() -> Result<()> {
    let lib = Library::new(&[
        ("z/1.jpg", "one"),
        ("y/1.jpg", "one"),
        ("x/1.jpg", "one"),
        ("2.jpg", "two"),
        ("w/2.jpg", "two"),
    ])?;
    let first = fs::read(lib.plan_file("p1.json", &[])?)?;
    let second = fs::read(lib.plan_file("p2.json", &[])?)?;
    assert_eq!(first, second);
    let stdout = cmd(lib.dir.path(), &lib.db, &["plan"])?
        .success()
        .get_output()
        .stdout
        .clone();
    assert_eq!(stdout, first, "stdout carries only the plan");

    let target = lib.dir.path().join("dups");
    let target = target.to_str().unwrap();
    let m1 = fs::read(lib.plan_file("m1.json", &["--strategy", "move", "--target-dir", target])?)?;
    let m2 = fs::read(lib.plan_file("m2.json", &["--strategy", "move", "--target-dir", target])?)?;
    assert_eq!(m1, m2);
    // The 1.jpg duplicates got distinct move targets.
    let plan: serde_json::Value = serde_json::from_slice(&m1)?;
    let mut targets: Vec<&str> = plan["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|g| g["actions"].as_array().unwrap())
        .map(|a| a["to"].as_str().unwrap())
        .collect();
    let n = targets.len();
    targets.sort();
    targets.dedup();
    assert_eq!((n, targets.len()), (3, 3));
    Ok(())
}

/// A moved duplicate lands at the plan's target; the journal keeps the
/// source and target (enough to undo).
#[test]
fn test_apply_move_plan_records_targets() -> Result<()> {
    let lib = Library::new(&[("a.txt", "same"), ("b.txt", "same")])?;
    let target = lib.dir.path().join("dups");
    let plan_path = lib.plan_file(
        "plan.json",
        &[
            "--strategy",
            "move",
            "--target-dir",
            target.to_str().unwrap(),
        ],
    )?;
    lib.apply(&plan_path, true)?
        .success()
        .stdout(predicate::str::contains("moved: 1"));
    assert!(!lib.path("b.txt").exists());
    assert_eq!(fs::read_to_string(target.join("b.txt"))?, "same");

    let plan_id = blake3::hash(&fs::read(&plan_path)?).to_hex().to_string();
    let journal = wupdedup::journal::Journal::open_read_only(&lib.journal())?.unwrap();
    let rows = journal.rows(&plan_id)?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, wupdedup::journal::Status::Done);
    assert_eq!(rows[0].entry.op, "move");
    assert_eq!(
        rows[0].entry.path,
        lib.path("b.txt").to_str().unwrap().as_bytes()
    );
    assert_eq!(
        rows[0].entry.dest.as_deref(),
        Some(target.join("b.txt").to_str().unwrap().as_bytes())
    );
    Ok(())
}

#[test]
fn test_apply_rejects_a_file_that_is_not_a_plan() -> Result<()> {
    let lib = Library::new(&[("a.txt", "a")])?;
    let bogus = lib.dir.path().join("bogus.json");
    fs::write(
        &bogus,
        "{\"format\": \"something\", \"version\": 1, \"strategy\": \"x\", \"groups\": []}",
    )?;
    lib.apply(&bogus, true)?
        .failure()
        .stderr(predicate::str::contains("Not a wupdedup plan"));
    Ok(())
}

// ---- archives (plan 002 P7) ----

/// `[[archive]]` in config.toml: `scan` indexes the zip next to the local
/// tree, `dedupe` reports the local file and its archive copy (with the
/// archive's provenance) as one file in two sources, and `plan` has no
/// action for it.
#[test]
fn test_archive_from_config_is_scanned_reported_and_never_planned() -> Result<()> {
    let temp_dir = TempDir::new()?;
    let tree = temp_dir.path().join("photos");
    fs::create_dir_all(&tree)?;
    fs::write(tree.join("img.jpg"), "same photo")?;
    let zip = temp_dir.path().join("takeout-20240115T101010Z-001.zip");
    common::write_zip(
        &zip,
        &[
            ("Takeout/Google Photos/Trip/img.jpg", b"same photo"),
            (
                "Takeout/Google Photos/Trip/img.jpg.json",
                br#"{"title":"img.jpg","photoTakenTime":{"timestamp":"1700000000"}}"#,
            ),
        ],
    )?;
    fs::write(
        temp_dir.path().join("config.toml"),
        format!(
            "[[archive]]\nname = \"takeout\"\npath = \"{}\"\n",
            zip.to_str().unwrap()
        ),
    )?;
    let db = temp_dir.path().join("test.db");

    cmd(
        temp_dir.path(),
        &db,
        &["scan", "--local", tree.to_str().unwrap()],
    )?
    .success();
    cmd(temp_dir.path(), &db, &["dedupe", "--show-only"])?
        .success()
        .stdout(predicate::str::contains("Same file in several sources"))
        .stdout(predicate::str::contains(
            "!/Takeout/Google Photos/Trip/img.jpg (takeout:2024-01-15)",
        ))
        .stdout(predicate::str::contains("img.jpg.json").not());

    let out = temp_dir.path().join("plan.json");
    cmd(
        temp_dir.path(),
        &db,
        &["plan", "--out", out.to_str().unwrap()],
    )?
    .success()
    .stdout(predicate::str::contains("0 groups, 0 actions"));
    Ok(())
}
