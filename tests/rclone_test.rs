//! End-to-end tests of `RcloneSource` against the real `rclone` binary,
//! over local directories (no network). Every test uses a temporary rclone
//! config file, never the user's. rclone must be on PATH: `nix develop` and
//! the flake checks provide it.

use anyhow::Result;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use tokio::io::AsyncReadExt;
use wupdedup::config::RcloneConfig;
use wupdedup::db::DB;
use wupdedup::dedupe::DedupeStrategy;
use wupdedup::journal::{Journal, Status};
use wupdedup::plan::apply::{Applier, Remotes};
use wupdedup::plan::{KIND_RCLONE, Op, Plan, build_plan, plan_id};
use wupdedup::storage::local::{LocalFs, LocalSource};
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

    /// The `[[rclone]]` table for `pics:`.
    fn config(&self, read_write: bool) -> RcloneConfig {
        RcloneConfig {
            name: "pics".into(),
            remote: "pics:".into(),
            hash_types: vec!["md5".into()],
            config_file: Some(self.config.clone()),
            read_write,
        }
    }

    fn exists(&self, rel: &str) -> bool {
        self.root.join(rel).exists()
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

// ---- mutations and plan/apply on remotes (plan 002 P5) ----

/// Scan `pics:` and plan deletes: one group, keep `pics:a.jpg`.
async fn scanned_plan(remote: &Remote) -> Result<(Plan, String)> {
    let db = DB::open_in_memory()?;
    scan_source(&remote.source("pics:", vec![HashKind::Md5]), &db).await?;
    let plan = build_plan(&db, &DedupeStrategy::Delete)?;
    let id = plan_id(&plan.to_bytes()?);
    Ok((plan, id))
}

const SAME: &[u8] = b"same photo bytes";

fn library() -> Remote {
    Remote::new(&[
        ("a.jpg", SAME),
        ("b.jpg", SAME),
        ("c.jpg", SAME),
        ("sub/d.jpg", SAME),
        ("u.jpg", b"unique"),
    ])
}

/// DoD: a plan's remote deletes run as one rclone batch on a read-write
/// remote; only the planned files go.
#[tokio::test]
async fn test_apply_batch_deletes_on_read_write_remote() -> Result<()> {
    let remote = library();
    let (plan, id) = scanned_plan(&remote).await?;
    assert_eq!(plan.groups.len(), 1);
    let group = &plan.groups[0];
    assert_eq!(
        (group.kind.as_str(), group.algo.as_str()),
        (KIND_RCLONE, "md5")
    );
    assert_eq!(group.keep.path.display(), "pics:a.jpg");
    assert_eq!(group.actions.len(), 3);
    assert!(group.actions.iter().all(|a| a.op == Op::Delete));

    let remotes = Remotes::new(&[remote.config(true)]);
    let mut applier = Applier::new(true, Some(Journal::open_in_memory()?), &LocalFs, remotes);
    let report = applier.apply(&plan, &id, None)?;
    assert_eq!((report.deleted, report.failed), (3, 0), "{report:?}");
    assert!(report.refused.is_empty(), "{:?}", report.refused);
    assert!(remote.exists("a.jpg") && remote.exists("u.jpg"));
    assert!(!remote.exists("b.jpg") && !remote.exists("c.jpg") && !remote.exists("sub/d.jpg"));
    assert!(
        remote.root.join("sub").is_dir(),
        "directories are left alone"
    );

    // Same plan again: all done, nothing re-run.
    let again = applier.apply(&plan, &id, None)?;
    assert_eq!((again.already_done, again.deleted), (3, 0));
    let journal = applier.into_journal().unwrap();
    assert!(journal.rows(&id)?.iter().all(|r| r.status == Status::Done));
    Ok(())
}

/// DoD: without `read_write = true` every remote action is refused.
#[tokio::test]
async fn test_apply_refuses_remote_not_marked_read_write() -> Result<()> {
    let remote = library();
    let (plan, id) = scanned_plan(&remote).await?;
    let mut journal = Some(Journal::open_in_memory()?);
    for remotes in [Remotes::new(&[remote.config(false)]), Remotes::none()] {
        let mut applier = Applier::new(true, journal.take(), &LocalFs, remotes);
        let report = applier.apply(&plan, &id, None)?;
        assert_eq!((report.deleted, report.refused.len()), (0, 3));
        journal = applier.into_journal();
    }
    assert!(remote.exists("b.jpg") && remote.exists("c.jpg") && remote.exists("sub/d.jpg"));
    let rows = journal.unwrap().rows(&id)?;
    assert!(rows.iter().all(|r| r.status == Status::Refused), "{rows:?}");
    assert!(
        rows[0]
            .detail
            .as_deref()
            .unwrap()
            .contains("no [[rclone]] remote")
    );
    Ok(())
}

/// A remote file changed or deleted after the plan is refused; the rest of
/// the batch still runs. Report-only changes nothing.
#[tokio::test]
async fn test_apply_refuses_stale_remote_entries() -> Result<()> {
    let remote = library();
    let (plan, id) = scanned_plan(&remote).await?;
    fs::write(remote.root.join("b.jpg"), b"same photo BYTES")?;
    fs::remove_file(remote.root.join("c.jpg"))?;

    let remotes = Remotes::new(&[remote.config(true)]);
    let preview = Applier::new(false, None, &LocalFs, remotes).apply(&plan, &id, None)?;
    assert_eq!((preview.deleted, preview.refused.len()), (1, 2));
    assert!(remote.exists("sub/d.jpg"));

    let remotes = Remotes::new(&[remote.config(true)]);
    let report = Applier::new(true, None, &LocalFs, remotes).apply(&plan, &id, None)?;
    assert_eq!((report.deleted, report.refused.len()), (1, 2), "{report:?}");
    let refused = report.refused.join("\n");
    assert!(refused.contains("hash mismatch"), "{refused}");
    assert!(refused.contains("no longer exists"), "{refused}");
    assert!(remote.exists("b.jpg") && !remote.exists("sub/d.jpg"));
    Ok(())
}

/// The batch delete removes exactly the listed files: names with glob
/// characters are literal, a listed directory and a missing file fail
/// without touching anything else.
#[test]
fn test_delete_batch_deletes_only_listed_files() {
    let remote = Remote::new(&[
        ("a*.jpg", b"1"),
        ("ab.jpg", b"2"),
        ("dir/x.jpg", b"3"),
        ("keep.jpg", b"4"),
    ]);
    let src = remote
        .source("pics:", vec![HashKind::Md5])
        .with_read_write(true);
    let m = src.mutator().unwrap();
    let results = m.delete_batch(&[b"pics:a*.jpg", b"pics:dir", b"pics:gone.jpg", b"other:x"]);
    assert!(results[0].is_ok(), "{:?}", results[0]);
    assert!(results[1].is_err(), "a directory is not deleted");
    // Not found: already gone, which is what a delete wants.
    assert!(results[2].is_ok(), "{:?}", results[2]);
    assert!(results[3].is_err(), "outside the root");
    assert!(!remote.exists("a*.jpg"));
    assert!(remote.exists("ab.jpg") && remote.exists("dir/x.jpg") && remote.exists("keep.jpg"));
    assert!(m.delete_batch(&[]).is_empty());
}

#[test]
fn test_remote_move_never_overwrites_and_delete_one() {
    let remote = Remote::new(&[("a.jpg", b"a"), ("b.jpg", b"b"), ("c.jpg", b"c")]);
    let src = remote
        .source("pics:", vec![HashKind::Md5])
        .with_read_write(true);
    let m = src.mutator().unwrap();
    let err = m.move_to(b"pics:a.jpg", b"pics:b.jpg").unwrap_err();
    assert!(err.to_string().contains("target exists"), "{err}");
    assert_eq!(fs::read(remote.root.join("b.jpg")).unwrap(), b"b");
    assert!(m.move_to(b"pics:a.jpg", b"elsewhere:a.jpg").is_err());

    m.move_to(b"pics:a.jpg", b"pics:dups/a.jpg").unwrap();
    assert!(!remote.exists("a.jpg"));
    assert_eq!(fs::read(remote.root.join("dups/a.jpg")).unwrap(), b"a");

    m.delete(b"pics:c.jpg").unwrap();
    assert!(!remote.exists("c.jpg"));
    assert!(
        m.delete(b"pics:c.jpg").is_err(),
        "deletefile of a missing file fails"
    );
}
