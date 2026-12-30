//! Similarity stage 0 (plan 002 P12): files captured at the same moment by
//! the same camera, with different content, land in the plan's `review`
//! section and are never acted on. Every photo is built by the test
//! (`wupdedup::media::fixture`): a JPEG with a hand-built EXIF segment.

mod common;

use anyhow::Result;
use assert_cmd::Command;
use common::write_zip;
use std::fs;
use std::path::PathBuf;
use tempfile::TempDir;
use wupdedup::db::DB;
use wupdedup::dedupe::DedupeStrategy;
use wupdedup::journal::Journal;
use wupdedup::media::fixture::{ExifFields, jpeg};
use wupdedup::media::{Capture, CaptureKind};
use wupdedup::plan::apply::{Applier, Remotes};
use wupdedup::plan::{Plan, build_plan, plan_id};
use wupdedup::similarity::KIND_SAME_MOMENT;
use wupdedup::storage::archive::ArchiveSource;
use wupdedup::storage::local::{LocalFs, LocalSource};
use wupdedup::storage::scan_source;

/// The original shot's EXIF.
fn shot() -> ExifFields<'static> {
    ExifFields {
        make: Some("Canon"),
        model: Some("Canon EOS R6"),
        serial: Some("012345678901"),
        datetime: Some("2024:05:01 12:34:56"),
        subsec: Some("12"),
        offset: Some("+02:00"),
    }
}

/// The original and a re-encoded copy that kept the EXIF (except the
/// offset, which converters often drop): different bytes, same moment.
fn original() -> Vec<u8> {
    jpeg(&shot(), b"original pixels, full quality")
}

fn reencoded() -> Vec<u8> {
    let fields = ExifFields {
        offset: None,
        ..shot()
    };
    jpeg(&fields, b"recompressed")
}

/// A temp library of `files`, scanned into an index file.
struct Library {
    dir: TempDir,
    root: PathBuf,
    db: PathBuf,
}

impl Library {
    async fn new(files: &[(&str, Vec<u8>)]) -> Result<Self> {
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
        scan_source(&LocalSource::new("local", &lib.root)?, &lib.open()?).await?;
        Ok(lib)
    }

    fn open(&self) -> Result<DB> {
        DB::init(self.db.to_str().unwrap())
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn key(&self, rel: &str) -> String {
        self.path(rel).to_string_lossy().into_owned()
    }
}

fn review_paths(plan: &Plan, item: usize) -> Vec<String> {
    plan.review[item]
        .files
        .iter()
        .map(|f| f.file.path.display())
        .collect()
}

/// DoD: the same photo re-encoded with its EXIF kept lands in `review[]`,
/// with the evidence; the exact copy of the original is listed with it but
/// handled as a duplicate group, and the review id is stable.
#[tokio::test]
async fn test_reencoded_copy_lands_in_review() -> Result<()> {
    let lib = Library::new(&[
        ("2024/IMG_1.jpg", original()),
        ("backup/IMG_1.jpg", original()),
        ("export/IMG_1_small.jpg", reencoded()),
        ("notes.txt", b"not a photo".to_vec()),
    ])
    .await?;
    let db = lib.open()?;

    // The capture is in the index.
    let row = db
        .bucket("local")?
        .get(&lib.key("2024/IMG_1.jpg"))?
        .unwrap();
    assert_eq!(
        row.capture,
        Some(Capture {
            kind: CaptureKind::Image,
            time: "2024-05-01T12:34:56".into(),
            subsec: Some("12".into()),
            offset: Some("+02:00".into()),
            make: Some("Canon".into()),
            model: Some("Canon EOS R6".into()),
            serial: Some("012345678901".into()),
        })
    );
    let txt = db.bucket("local")?.get(&lib.key("notes.txt"))?.unwrap();
    assert_eq!(txt.capture, None);

    let plan = build_plan(&db, &DedupeStrategy::Delete)?;
    // The exact copies are a duplicate group.
    assert_eq!(plan.groups.len(), 1);
    assert_eq!(plan.groups[0].actions.len(), 1);

    assert_eq!(plan.review.len(), 1, "{:#?}", plan.review);
    let item = &plan.review[0];
    assert_eq!(item.kind, KIND_SAME_MOMENT);
    assert_eq!(item.id.len(), 32);
    assert_eq!(
        review_paths(&plan, 0),
        vec![
            lib.key("2024/IMG_1.jpg"),
            lib.key("backup/IMG_1.jpg"),
            lib.key("export/IMG_1_small.jpg"),
        ]
    );
    assert!(item.files.iter().all(|f| f.source == "local"));
    let small = &item.files[2].file;
    assert_eq!(small.size, reencoded().len() as u64);
    assert_eq!(
        small.hashes["blake3"],
        blake3::hash(&reencoded()).to_hex().as_str()
    );
    assert!(small.hashes.contains_key("md5") && small.hashes.contains_key("sha1"));
    let ev = &item.evidence;
    assert_eq!(ev["media"], "image");
    assert_eq!(ev["capture_time"], "2024-05-01T12:34:56.12");
    assert_eq!(ev["make"], "Canon");
    assert_eq!(ev["model"], "Canon EOS R6");
    assert_eq!(ev["serial"], "012345678901");
    assert_eq!(ev["utc_offsets"], serde_json::json!(["+02:00"]));
    assert_eq!(ev["contents"], 2);

    // Deterministic: the same index gives the same bytes; a rescan keeps
    // the review id.
    let bytes = plan.to_bytes()?;
    assert_eq!(build_plan(&db, &DedupeStrategy::Delete)?.to_bytes()?, bytes);
    scan_source(&LocalSource::new("local", &lib.root)?, &db).await?;
    assert_eq!(
        build_plan(&db, &DedupeStrategy::Delete)?.review[0].id,
        item.id
    );
    // And the file round-trips through parse with its review intact.
    assert_eq!(Plan::parse(&bytes)?.review, plan.review);
    Ok(())
}

/// Different moments, burst frames without sub-seconds, other cameras and
/// files without EXIF never group; identical content alone is a duplicate
/// group, not a review item.
#[tokio::test]
async fn test_what_does_not_group() -> Result<()> {
    let at = |datetime, subsec| ExifFields {
        datetime: Some(datetime),
        subsec,
        ..shot()
    };
    let burst = ExifFields {
        subsec: None,
        ..shot()
    };
    let anonymous = ExifFields {
        make: None,
        model: None,
        serial: None,
        ..shot()
    };
    let lib = Library::new(&[
        // Different moments: another second, another sub-second.
        ("a.jpg", jpeg(&at("2024:05:01 12:34:56", Some("12")), b"a")),
        ("b.jpg", jpeg(&at("2024:05:01 12:34:57", Some("12")), b"b")),
        ("c.jpg", jpeg(&at("2024:05:01 12:34:56", Some("45")), b"c")),
        // Burst frames in one second, no sub-seconds.
        ("burst1.jpg", jpeg(&burst, b"frame 1")),
        ("burst2.jpg", jpeg(&burst, b"frame 2")),
        // No camera identity.
        ("anon1.jpg", jpeg(&anonymous, b"anon 1")),
        ("anon2.jpg", jpeg(&anonymous, b"anon 2")),
        // Another camera at the same moment as a.jpg.
        (
            "other.jpg",
            jpeg(
                &ExifFields {
                    serial: Some("999"),
                    ..shot()
                },
                b"other body",
            ),
        ),
        // Identical content with the same moment: duplicates only.
        (
            "dup1.jpg",
            jpeg(&at("2023:01:01 00:00:00", Some("5")), b"d"),
        ),
        (
            "dup2.jpg",
            jpeg(&at("2023:01:01 00:00:00", Some("5")), b"d"),
        ),
        // No EXIF at all.
        (
            "plain1.jpg",
            b"\xff\xd8\xff\xe0\x00\x10JFIF\x00one".to_vec(),
        ),
        (
            "plain2.jpg",
            b"\xff\xd8\xff\xe0\x00\x10JFIF\x00two".to_vec(),
        ),
    ])
    .await?;
    let db = lib.open()?;
    let plain = db.bucket("local")?.get(&lib.key("plain1.jpg"))?.unwrap();
    assert_eq!(plain.capture, None);

    let plan = build_plan(&db, &DedupeStrategy::Delete)?;
    assert!(plan.review.is_empty(), "{:#?}", plan.review);
    assert_eq!(plan.groups.len(), 1);
    assert_eq!(plan.groups[0].keep.path.display(), lib.key("dup1.jpg"));
    Ok(())
}

/// DoD: nothing in `review[]` is ever acted on by `apply`, also with
/// `--yes` (library API and the binary).
#[tokio::test]
async fn test_review_is_never_applied() -> Result<()> {
    let lib = Library::new(&[("IMG_1.jpg", original()), ("IMG_1_small.jpg", reencoded())]).await?;
    let db = lib.open()?;
    let plan = build_plan(&db, &DedupeStrategy::Delete)?;
    assert!(plan.groups.is_empty());
    assert_eq!(plan.review.len(), 1);
    let id = plan_id(&plan.to_bytes()?);
    let mut applier = Applier::new(
        true,
        Some(Journal::open_in_memory()?),
        &LocalFs,
        Remotes::none(),
    );
    let report = applier.apply(&plan, &id, None)?;
    assert_eq!((report.deleted, report.failed), (0, 0));
    assert!(report.refused.is_empty());
    drop(db);

    // The binary: plan to a file, apply --yes.
    let plan_file = lib.dir.path().join("plan.json");
    let run = |args: &[&str]| -> Result<assert_cmd::assert::Assert> {
        let mut cmd = Command::cargo_bin("wupdedup")?;
        cmd.env_clear()
            .current_dir(lib.dir.path())
            .arg("--db-file")
            .arg(&lib.db)
            .args(args);
        Ok(cmd.assert())
    };
    run(&["plan", "--out", plan_file.to_str().unwrap()])?
        .success()
        .stdout(predicates::str::contains("1 for review"));
    let json: serde_json::Value = serde_json::from_slice(&fs::read(&plan_file)?)?;
    assert_eq!(json["review"][0]["kind"], KIND_SAME_MOMENT);
    run(&["apply", plan_file.to_str().unwrap(), "--yes"])?
        .success()
        .stdout(predicates::str::contains("deleted: 0"));
    assert_eq!(fs::read(lib.path("IMG_1.jpg"))?, original());
    assert_eq!(fs::read(lib.path("IMG_1_small.jpg"))?, reencoded());
    Ok(())
}

/// A re-encoded copy inside a Takeout zip groups with the local original:
/// zip members are parsed from the bytes streamed for hashing.
#[tokio::test]
async fn test_archive_member_groups_with_local_original() -> Result<()> {
    let lib = Library::new(&[("IMG_1.jpg", original())]).await?;
    let zip = lib.dir.path().join("takeout-20240115T000000Z-001.zip");
    let small = reencoded();
    write_zip(
        &zip,
        &[("Takeout/Google Photos/2024/IMG_1.jpg", small.as_slice())],
    )?;
    let db = lib.open()?;
    scan_source(&ArchiveSource::new("takeout", &zip)?, &db).await?;

    let plan = build_plan(&db, &DedupeStrategy::Delete)?;
    assert!(plan.groups.is_empty());
    assert_eq!(plan.review.len(), 1, "{:#?}", plan.review);
    let sources: Vec<&str> = plan.review[0]
        .files
        .iter()
        .map(|f| f.source.as_str())
        .collect();
    assert_eq!(sources, vec!["local", "takeout"]);
    let member = &plan.review[0].files[1].file.path.display();
    assert!(
        member.ends_with(".zip!/Takeout/Google Photos/2024/IMG_1.jpg"),
        "{member}"
    );
    Ok(())
}

/// A capture that disappears from a file (EXIF stripped, then rescanned)
/// leaves the index.
#[tokio::test]
async fn test_rescan_replaces_capture() -> Result<()> {
    let lib = Library::new(&[("IMG_1.jpg", original())]).await?;
    let db = lib.open()?;
    let key = lib.key("IMG_1.jpg");
    assert!(db.bucket("local")?.get(&key)?.unwrap().capture.is_some());
    fs::write(
        lib.path("IMG_1.jpg"),
        b"\xff\xd8\xff\xe0\x00\x10JFIF\x00stripped",
    )?;
    scan_source(&LocalSource::new("local", &lib.root)?, &db).await?;
    assert_eq!(db.bucket("local")?.get(&key)?.unwrap().capture, None);
    Ok(())
}
