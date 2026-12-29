//! End-to-end tests of `RcloneSource` against the real `rclone` binary,
//! over local directories (no network). Every test uses a temporary rclone
//! config file, never the user's. rclone must be on PATH: `nix develop` and
//! the flake checks provide it.

use anyhow::Result;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use tokio::io::AsyncReadExt;
use wupdedup::db::DB;
use wupdedup::storage::local::LocalSource;
use wupdedup::storage::rclone::{Rclone, RcloneSource};
use wupdedup::storage::{HashKind, Source, scan_source};

/// A temp tree of files plus a temp rclone config with an `alias` remote
/// `pics:` pointing at it.
struct Remote {
    _dir: TempDir,
    root: PathBuf,
    config: PathBuf,
}

impl Remote {
    fn new(files: &[(&str, &[u8])]) -> Self {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("library");
        for (rel, content) in files {
            let path = root.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        fs::create_dir_all(&root).unwrap();
        let config = dir.path().join("rclone.conf");
        fs::write(
            &config,
            format!(
                "[pics]\ntype = alias\nremote = {}\n",
                root.to_str().unwrap()
            ),
        )
        .unwrap();
        Self {
            _dir: dir,
            root,
            config,
        }
    }

    fn rclone(&self) -> Rclone {
        Rclone::new(Some(self.config.clone()))
            .expect("rclone >= 1.72 must be on PATH for these tests (run them in `nix develop`)")
    }

    fn source(&self, remote: &str, hashes: Vec<HashKind>) -> RcloneSource {
        RcloneSource::new("pics", remote, hashes, self.rclone()).unwrap()
    }
}

fn md5_of(bytes: &[u8]) -> String {
    wupdedup::storage::hash::hash_all(bytes).unwrap()[&HashKind::Md5].clone()
}

fn rows(db: &DB, bucket: &str) -> Vec<(String, u64, Option<String>)> {
    db.bucket(bucket)
        .unwrap()
        .all()
        .unwrap()
        .iter()
        .map(|r| (r.key(), r.size, r.hash("md5").map(str::to_string)))
        .collect()
}

/// DoD: scanning an rclone remote over a temp dir fills the index with the
/// provider's hashes, and they group with a local scan of the same files.
#[tokio::test]
async fn test_scan_alias_remote_indexes_provider_hashes() -> Result<()> {
    let remote = Remote::new(&[("a.jpg", b"hello"), ("2024/b.jpg", b"same bytes")]);
    let db = DB::open_in_memory()?;

    // No hash types configured: the local backend offers many, MD5 is
    // picked.
    let src = remote.source("pics:", vec![]);
    assert_eq!(src.hashes(), [HashKind::Md5]);
    assert_eq!(src.kind(), "rclone");
    let report = scan_source(&src, &db).await?;
    assert_eq!(report.entries, 2);
    assert_eq!(
        rows(&db, "pics"),
        vec![
            ("pics:2024/b.jpg".into(), 10, Some(md5_of(b"same bytes"))),
            ("pics:a.jpg".into(), 5, Some(md5_of(b"hello"))),
        ]
    );
    let row = &db.bucket("pics")?.all()?[1];
    assert!(row.mtime_ns.is_some());
    assert_eq!(row.mime.as_deref(), Some("image/jpeg"));

    // A local scan of the same tree: every file is a cross-source match.
    scan_source(&LocalSource::new("local", &remote.root)?, &db).await?;
    let groups = db.cross_source_groups()?;
    assert_eq!(groups.len(), 2, "{groups:?}");
    for g in &groups {
        let sources: Vec<&str> = g.files.iter().map(|f| f.source.as_str()).collect();
        assert_eq!(sources, ["local", "pics"]);
    }
    Ok(())
}

#[tokio::test]
async fn test_explicit_hash_types_are_listed() -> Result<()> {
    let remote = Remote::new(&[("a.jpg", b"hello")]);
    let db = DB::open_in_memory()?;
    let src = remote.source("pics:", vec![HashKind::Md5, HashKind::Sha1]);
    scan_source(&src, &db).await?;
    let row = &db.bucket("pics")?.all()?[0];
    assert_eq!(row.hash("md5"), Some(md5_of(b"hello").as_str()));
    assert_eq!(
        row.hash("sha1"),
        Some("aaf4c61ddcc5e8a2dabede0f3b482cd9aea9434d")
    );
    Ok(())
}

/// A subdirectory root prunes only under itself; a vanished file goes on
/// the next complete scan.
#[tokio::test]
async fn test_rescan_of_subdirectory_prunes_vanished_files() -> Result<()> {
    let remote = Remote::new(&[("2024/a.jpg", b"a"), ("2024/b.jpg", b"b")]);
    let db = DB::open_in_memory()?;
    let src = remote.source("pics:2024/", vec![HashKind::Md5]);
    assert_eq!(src.scan_root(), Some(Path::new("pics:2024")));
    scan_source(&src, &db).await?;
    fs::remove_file(remote.root.join("2024/b.jpg"))?;
    let report = scan_source(&src, &db).await?;
    assert_eq!((report.entries, report.pruned), (1, 1));
    assert_eq!(
        rows(&db, "pics"),
        vec![("pics:2024/a.jpg".into(), 1, Some(md5_of(b"a")))]
    );
    Ok(())
}

/// rclone exits non-zero when it cannot list: the scan is incomplete and
/// keeps what the index had.
#[tokio::test]
async fn test_failed_listing_is_incomplete_and_prunes_nothing() -> Result<()> {
    let remote = Remote::new(&[("2024/a.jpg", b"a")]);
    let db = DB::open_in_memory()?;
    let src = remote.source("pics:2024", vec![HashKind::Md5]);
    scan_source(&src, &db).await?;

    fs::remove_dir_all(remote.root.join("2024"))?;
    let err = scan_source(&src, &db).await.unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("incomplete"), "{msg}");
    assert!(msg.contains("rclone lsjson"), "{msg}");
    assert_eq!(rows(&db, "pics").len(), 1);
    Ok(())
}

#[tokio::test]
async fn test_open_reads_content_and_fails_on_missing_file() -> Result<()> {
    let remote = Remote::new(&[("a.jpg", b"hello")]);
    let src = remote.source("pics:", vec![HashKind::Md5]);

    let mut content = Vec::new();
    src.open(b"pics:a.jpg")
        .await?
        .read_to_end(&mut content)
        .await?;
    assert_eq!(content, b"hello");

    // rclone exits non-zero: the read fails instead of returning nothing.
    let mut missing = Vec::new();
    let result = src
        .open(b"pics:gone.jpg")
        .await?
        .read_to_end(&mut missing)
        .await;
    assert!(result.is_err(), "{result:?}");

    assert!(src.open(b"other:a.jpg").await.is_err());
    Ok(())
}

#[test]
fn test_missing_rclone_binary_fails_clearly() {
    let err = Rclone::with_bin("/nonexistent/rclone", None).unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("rclone not found"), "{msg}");
    assert!(msg.contains("WUPDEDUP_RCLONE"), "{msg}");
}
