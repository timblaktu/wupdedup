mod common;

use anyhow::Result;
use common::assertions::*;
use common::*;
use std::fs;
use wupdedup::db::DB;
use wupdedup::storage::local::LocalSource;
use wupdedup::storage::{ScanReport, scan_source};

/// Scan the fixture's root into its bucket "test".
async fn scan_fixture(fixture: &TestFixture) -> Result<ScanReport> {
    scan_into(fixture.db.as_ref().unwrap(), "test", &fixture.root_path).await
}

async fn scan_into(db: &DB, bucket: &str, root: &std::path::Path) -> Result<ScanReport> {
    scan_source(&LocalSource::new(bucket, root)?, db).await
}

#[tokio::test]
async fn test_scan_empty_directory() -> Result<()> {
    let fixture = TestFixture::new()?.with_db()?;

    let report = scan_fixture(&fixture).await?;

    assert_eq!(report.entries, 0);
    assert_eq!(fixture.count_db_files()?, 0);

    Ok(())
}

#[tokio::test]
async fn test_scan_standard_layout() -> Result<()> {
    let fixture = TestFixture::new()?.with_db()?;
    fixture.create_standard_layout()?;

    let report = scan_fixture(&fixture).await?;

    assert_eq!(report.entries, 7); // 7 files in standard layout
    assert_eq!(fixture.count_db_files()?, 7);

    // Verify specific files are in database
    assert!(fixture.verify_in_db("photos/vacation/beach.jpg")?);
    assert!(fixture.verify_in_db("documents/report.pdf")?);

    Ok(())
}

#[tokio::test]
async fn test_scan_with_duplicates() -> Result<()> {
    let fixture = TestFixture::new()?.with_db()?;
    fixture.create_duplicates()?;

    let report = scan_fixture(&fixture).await?;

    assert_eq!(report.entries, 4); // 3 duplicates + 1 unique

    // Verify duplicate files have same hash
    assert_files_have_same_hash(&fixture, "originals/file1.txt", "copies/file1_copy.txt")?;
    assert_files_have_same_hash(&fixture, "originals/file1.txt", "backups/file1_backup.txt")?;

    Ok(())
}

#[tokio::test]
async fn test_scan_many_files() -> Result<()> {
    let fixture = TestScenarioBuilder::new()?
        .with_files(1000)
        .build()?
        .with_db()?;

    let report = scan_fixture(&fixture).await?;

    assert_eq!(report.entries, 1000);

    Ok(())
}

#[tokio::test]
async fn test_scan_large_file() -> Result<()> {
    let fixture = TestFixture::new()?.with_db()?;
    fixture.create_large_file("large.bin", 100)?; // 100MB file

    let report = scan_fixture(&fixture).await?;

    assert_eq!(report.entries, 1);
    assert!(fixture.verify_in_db("large.bin")?);

    Ok(())
}

#[tokio::test]
async fn test_scan_deeply_nested() -> Result<()> {
    let fixture = TestFixture::new()?.with_db()?;

    // Create deeply nested structure
    let deep_path = "level1/level2/level3/level4/level5/level6/level7/level8/deep.txt";
    fixture.create_file(deep_path, b"deep content")?;

    let report = scan_fixture(&fixture).await?;

    assert_eq!(report.entries, 1);
    assert!(fixture.verify_in_db(deep_path)?);

    Ok(())
}

#[tokio::test]
async fn test_scan_special_characters_in_names() -> Result<()> {
    let fixture = TestFixture::new()?.with_db()?;

    let special_files = vec![
        "file with spaces.txt",
        "file-with-dashes.txt",
        "file_with_underscores.txt",
        "file.multiple.dots.txt",
        "UPPERCASE.TXT",
        "unicode-文件.txt",
        "emoji-🎉.txt",
    ];

    for filename in &special_files {
        fixture.create_file(filename, b"content")?;
    }

    let report = scan_fixture(&fixture).await?;

    assert_eq!(report.entries, special_files.len());

    for filename in special_files {
        assert!(fixture.verify_in_db(filename)?);
    }

    Ok(())
}

#[tokio::test]
async fn test_scan_persistence_across_sessions() -> Result<()> {
    use tempfile::tempdir;

    // Create persistent temp directory that won't be auto-cleaned
    let temp_dir = tempdir()?;
    let db_path = temp_dir.path().join("test.db");
    let root_path = temp_dir.path().join("test_files");
    fs::create_dir_all(&root_path)?;

    // Create test files
    let files: Vec<(&str, &[u8])> = vec![
        ("photos/vacation/beach.jpg", b"fake jpeg content 1"),
        ("photos/vacation/sunset.jpg", b"fake jpeg content 2"),
        ("photos/family/portrait.jpg", b"fake jpeg content 3"),
        ("documents/report.pdf", b"fake pdf content"),
        ("documents/notes.txt", b"some text notes"),
        ("downloads/installer.exe", b"fake exe content"),
        ("downloads/archive.zip", b"fake zip content"),
    ];

    for (path, content) in &files {
        let file_path = root_path.join(path);
        if let Some(parent) = file_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&file_path, content)?;
    }

    // First scan
    {
        let db = wupdedup::db::DB::init(db_path.to_str().unwrap())?;
        let report = scan_into(&db, "test", &root_path).await?;
        assert_eq!(report.entries, 7);

        // Explicitly close database
        db.close()?;
    }

    // Reopen database and verify data persisted
    {
        let db = wupdedup::db::DB::init(db_path.to_str().unwrap())?;
        let bucket = db.bucket("test")?;
        assert_eq!(bucket.count()?, 7);

        // Verify specific file
        let key = root_path
            .join("photos/vacation/beach.jpg")
            .to_string_lossy()
            .to_string();
        assert!(bucket.get(&key)?.is_some());

        db.close()?;
    }

    Ok(())
}

#[tokio::test]
async fn test_concurrent_scans_different_buckets() -> Result<()> {
    let fixture = TestFixture::new()?.with_db()?;
    fixture.create_standard_layout()?;

    let db = fixture.db.as_ref().unwrap();

    // Two sources over the same tree, in different buckets, concurrently
    let (result1, result2) = tokio::join!(
        scan_into(db, "bucket1", &fixture.root_path),
        scan_into(db, "bucket2", &fixture.root_path)
    );

    // Both should have scanned the same files
    assert_eq!(result1?.entries, 7);
    assert_eq!(result2?.entries, 7);

    // Verify both buckets have the data
    assert_eq!(db.bucket("bucket1")?.count()?, 7);
    assert_eq!(db.bucket("bucket2")?.count()?, 7);

    Ok(())
}

#[tokio::test]
async fn test_scan_handles_io_errors_gracefully() -> Result<()> {
    let fixture = TestFixture::new()?.with_db()?;

    // Create a file that we'll remove during scanning
    fixture.create_file("disappearing.txt", b"will be deleted")?;

    // Create some normal files
    fixture.create_files(&[("normal1.txt", b"content1"), ("normal2.txt", b"content2")])?;

    // Note: In a real scenario, we'd simulate IO errors better
    // For now, we just verify the scan continues despite potential issues

    let report = scan_fixture(&fixture).await?;

    // Should have processed files successfully
    assert!(report.entries > 0);

    Ok(())
}

#[tokio::test]
async fn test_scan_with_permission_denied_files() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let fixture = TestFixture::new()?.with_db()?;

    // Create a file with restricted permissions
    let restricted_file = fixture.create_file("restricted.txt", b"secret")?;
    let mut perms = fs::metadata(&restricted_file)?.permissions();
    perms.set_mode(0o000); // No permissions
    fs::set_permissions(&restricted_file, perms)?;

    // Create normal files
    fixture.create_files(&[("normal1.txt", b"content1"), ("normal2.txt", b"content2")])?;

    // Should complete even with permission denied files
    let report = scan_fixture(&fixture).await?;

    // Should have processed the accessible files
    assert!(report.entries >= 2);

    // Restore permissions for cleanup
    let mut perms = fs::metadata(&restricted_file)?.permissions();
    perms.set_mode(0o644);
    fs::set_permissions(&restricted_file, perms)?;

    Ok(())
}

#[tokio::test]
async fn test_scan_with_symlinks() -> Result<()> {
    use std::os::unix::fs;

    let fixture = TestFixture::new()?.with_db()?;

    // Create regular files
    fixture.create_file("original.txt", b"original content")?;
    fixture.create_file("dir/nested.txt", b"nested content")?;

    // Create symlinks
    let original_path = fixture.root_path.join("original.txt");
    let link_path = fixture.root_path.join("link_to_original.txt");
    fs::symlink(&original_path, &link_path)?;

    // Create directory symlink
    let dir_path = fixture.root_path.join("dir");
    let dir_link_path = fixture.root_path.join("link_to_dir");
    fs::symlink(&dir_path, &dir_link_path)?;

    let report = scan_fixture(&fixture).await?;

    // Only the two regular files are indexed; the file symlink and the
    // directory symlink are skipped (lstat type), and the walk does not
    // descend into the linked directory.
    assert_eq!(report.entries, 2);
    assert!(fixture.verify_in_db("original.txt")?);
    assert!(fixture.verify_in_db("dir/nested.txt")?);
    assert!(!fixture.verify_in_db("link_to_original.txt")?);
    assert!(!fixture.verify_in_db("link_to_dir")?);
    assert!(!fixture.verify_in_db("link_to_dir/nested.txt")?);
    assert_eq!(fixture.count_db_files()?, 2);

    Ok(())
}

#[tokio::test]
async fn test_scan_refuses_overlapping_roots_in_same_bucket() -> Result<()> {
    let fixture = TestFixture::new()?.with_db()?;
    fixture.create_file("a.txt", b"a")?;
    fixture.create_file("sub/b.txt", b"b")?;

    let scan = |root: std::path::PathBuf| {
        let db = fixture.db.as_ref().unwrap();
        async move { scan_into(db, "test", &root).await }
    };

    scan(fixture.root_path.clone()).await?;
    // Rescanning the same root is fine.
    scan(fixture.root_path.clone()).await?;

    // A nested root in the same bucket is refused.
    let err = scan(fixture.root_path.join("sub")).await.unwrap_err();
    assert!(err.to_string().contains("overlaps"), "{err}");

    // So is a parent root.
    let err = scan(fixture.root_path.parent().unwrap().to_path_buf())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("overlaps"), "{err}");

    assert_eq!(fixture.count_db_files()?, 2);

    Ok(())
}

#[tokio::test]
async fn test_scan_with_zero_byte_files() -> Result<()> {
    let fixture = TestFixture::new()?.with_db()?;

    // Create zero-byte files
    fixture.create_file("empty1.txt", b"")?;
    fixture.create_file("empty2.txt", b"")?;
    fixture.create_file("dir/empty3.txt", b"")?;

    // Create normal files
    fixture.create_file("normal.txt", b"content")?;

    let report = scan_fixture(&fixture).await?;

    assert_eq!(report.entries, 4);

    // All files should be in the database, including empty ones
    assert!(fixture.verify_in_db("empty1.txt")?);
    assert!(fixture.verify_in_db("empty2.txt")?);
    assert!(fixture.verify_in_db("dir/empty3.txt")?);
    assert!(fixture.verify_in_db("normal.txt")?);

    Ok(())
}

#[tokio::test]
async fn test_rescan_idempotency() -> Result<()> {
    let fixture = TestFixture::new()?.with_db()?;
    fixture.create_standard_layout()?;

    // First scan
    let first_count = scan_fixture(&fixture).await?.entries;

    // Second scan - should be idempotent
    let second_count = scan_fixture(&fixture).await?.entries;

    assert_eq!(first_count, second_count);
    assert_eq!(fixture.db.as_ref().unwrap().bucket("test")?.count()?, 7); // Should not duplicate entries

    Ok(())
}
