//! `ArchiveSource`: Google Takeout and exporter zips (plan 002 P7). Every
//! zip is built by the test; nothing is read from the repository.

mod common;

use anyhow::Result;
use common::write_zip;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use tokio::io::AsyncReadExt;
use wupdedup::config::{ArchiveConfig, Config};
use wupdedup::db::{DB, FileRow};
use wupdedup::dedupe::DedupeStrategy;
use wupdedup::journal::Journal;
use wupdedup::plan::apply::{Applier, Remotes};
use wupdedup::plan::{KIND_LOCAL, build_plan, plan_id};
use wupdedup::storage::archive::{ArchiveSource, is_member_key, takeout_taken_time};
use wupdedup::storage::local::{LocalFs, LocalSource};
use wupdedup::storage::{HashKind, Provenance, Source, load_sources, scan_source};

/// JPEG magic, so the type is detected from content.
const PHOTO: &[u8] = b"\xff\xd8\xff\xe0\x00\x10JFIF\x00photo one";
const OTHER: &[u8] = b"\xff\xd8\xff\xe0\x00\x10JFIF\x00photo two";

const SIDECAR_NEW: &str = r#"{"title":"IMG_1.jpg","photoTakenTime":{"timestamp":"1700000000","formatted":"Nov 14, 2023"},"creationTime":{"timestamp":"1700000100"},"geoData":{"latitude":47.6,"longitude":-122.3}}"#;
const SIDECAR_OLD: &str = r#"{"title":"IMG_1.jpg","photoTakenTime":{"timestamp":"1600000000"}}"#;

const TRIP: &str = "Takeout/Google Photos/Trip";
const YEAR: &str = "Takeout/Google Photos/Photos from 2023";

/// A Takeout part: the same photo in an album and a year folder (each with
/// a sidecar, new and old naming), another photo without a sidecar, an
/// album `metadata.json` (not a photo sidecar) and the archive browser.
fn takeout_members() -> Vec<(String, Vec<u8>)> {
    vec![
        (format!("{TRIP}/IMG_1.jpg"), PHOTO.to_vec()),
        (
            format!("{TRIP}/IMG_1.jpg.supplemental-metadata.json"),
            SIDECAR_NEW.into(),
        ),
        (
            format!("{TRIP}/metadata.json"),
            br#"{"title":"Trip"}"#.to_vec(),
        ),
        (format!("{YEAR}/IMG_1.jpg"), PHOTO.to_vec()),
        (format!("{YEAR}/IMG_1.jpg.json"), SIDECAR_OLD.into()),
        (format!("{YEAR}/IMG_2.jpg"), OTHER.to_vec()),
        (
            "Takeout/archive_browser.html".into(),
            b"<html></html>".to_vec(),
        ),
    ]
}

fn build(path: &Path, members: &[(String, Vec<u8>)]) -> Result<()> {
    let refs: Vec<(&str, &[u8])> = members
        .iter()
        .map(|(n, c)| (n.as_str(), c.as_slice()))
        .collect();
    write_zip(path, &refs)
}

/// A temp dir holding a Takeout zip named like Google names them.
struct Takeout {
    dir: TempDir,
    zip: PathBuf,
}

impl Takeout {
    fn new() -> Result<Self> {
        let dir = TempDir::new()?;
        let zip = dir.path().join("takeout-20240115T101010Z-001.zip");
        build(&zip, &takeout_members())?;
        let zip = fs::canonicalize(zip)?;
        Ok(Self { dir, zip })
    }

    fn key(&self, member: &str) -> String {
        format!("{}!/{member}", self.zip.display())
    }

    fn source(&self) -> ArchiveSource {
        ArchiveSource::new("takeout", &self.zip).unwrap()
    }
}

fn keys(db: &DB, bucket: &str) -> Vec<String> {
    db.bucket(bucket)
        .unwrap()
        .all()
        .unwrap()
        .iter()
        .map(FileRow::key)
        .collect()
}

/// DoD: a Takeout zip indexes with provenance; every member is hashed
/// (BLAKE3, MD5, SHA-1 and the zip's CRC-32) without extracting it.
#[tokio::test]
async fn test_takeout_zip_indexes_with_provenance() -> Result<()> {
    let t = Takeout::new()?;
    let db = DB::open_in_memory()?;
    let src = t.source();
    assert_eq!(src.kind(), "archive");
    assert!(src.mutator().is_none());
    let caps = src.caps();
    assert!(!caps.can_mutate && !caps.local_paths && caps.can_open);
    assert_eq!(
        src.provenance(),
        &Provenance::Takeout(Some("2024-01-15".into()))
    );

    let report = scan_source(&src, &db).await?;
    assert_eq!(report.entries, 5);
    let mut want = vec![
        t.key("Takeout/archive_browser.html"),
        t.key(&format!("{YEAR}/IMG_1.jpg")),
        t.key(&format!("{YEAR}/IMG_2.jpg")),
        t.key(&format!("{TRIP}/IMG_1.jpg")),
        t.key(&format!("{TRIP}/metadata.json")),
    ];
    want.sort();
    assert_eq!(keys(&db, "takeout"), want);

    let bucket = db.bucket("takeout")?;
    assert_eq!(bucket.kind()?.as_deref(), Some("archive"));
    let row = bucket.get(&t.key(&format!("{TRIP}/IMG_1.jpg")))?.unwrap();
    assert_eq!(row.provenance.as_deref(), Some("takeout:2024-01-15"));
    assert_eq!(row.size, PHOTO.len() as u64);
    assert_eq!(row.mime.as_deref(), Some("image/jpeg"));
    assert!(row.mtime_ns.is_some());
    assert_eq!((row.dev, row.inode), (None, None));
    let expected = wupdedup::storage::hash::hash_all(PHOTO)?;
    for kind in [HashKind::Blake3, HashKind::Md5, HashKind::Sha1] {
        assert_eq!(row.hash(kind.as_str()), Some(expected[&kind].as_str()));
    }
    assert_eq!(row.hash("crc32").map(str::len), Some(8));

    // The two copies inside the zip are a duplicate group of the archive
    // bucket (reported; never planned, see below).
    let groups = bucket.duplicate_groups()?;
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].files.len(), 2);

    // A rescan of the unchanged zip changes nothing; a member that is gone
    // from a rebuilt zip is pruned.
    assert_eq!(scan_source(&src, &db).await?.pruned, 0);
    let fewer: Vec<_> = takeout_members()
        .into_iter()
        .filter(|(n, _)| !n.ends_with("archive_browser.html"))
        .collect();
    build(&t.zip, &fewer)?;
    let report = scan_source(&src, &db).await?;
    assert_eq!((report.entries, report.pruned), (4, 1));
    Ok(())
}

/// Takeout sidecars are attached to their photo as `meta` and are not
/// indexed themselves; JSON that is not a photo sidecar is an ordinary file.
#[tokio::test]
async fn test_sidecar_metadata_attached_and_sidecar_not_indexed() -> Result<()> {
    let t = Takeout::new()?;
    let db = DB::open_in_memory()?;
    scan_source(&t.source(), &db).await?;
    let bucket = db.bucket("takeout")?;

    assert!(
        keys(&db, "takeout")
            .iter()
            .all(|k| !k.contains("IMG_1.jpg."))
    );

    let trip = bucket.get(&t.key(&format!("{TRIP}/IMG_1.jpg")))?.unwrap();
    let meta: serde_json::Value = serde_json::from_str(trip.meta.as_deref().unwrap())?;
    assert_eq!(
        meta["sidecar"],
        format!("{TRIP}/IMG_1.jpg.supplemental-metadata.json")
    );
    assert_eq!(meta["takeout"]["geoData"]["latitude"], 47.6);
    assert_eq!(
        takeout_taken_time(trip.meta.as_deref().unwrap()),
        Some(jiff::Timestamp::from_second(1_700_000_000)?)
    );

    // Same photo, other folder, old-style sidecar name: its own metadata.
    let year = bucket.get(&t.key(&format!("{YEAR}/IMG_1.jpg")))?.unwrap();
    assert_eq!(
        takeout_taken_time(year.meta.as_deref().unwrap()),
        Some(jiff::Timestamp::from_second(1_600_000_000)?)
    );

    // No sidecar: no meta. Album metadata.json: indexed, as a plain file.
    let other = bucket.get(&t.key(&format!("{YEAR}/IMG_2.jpg")))?.unwrap();
    assert_eq!(other.meta, None);
    let album = bucket
        .get(&t.key(&format!("{TRIP}/metadata.json")))?
        .unwrap();
    assert_eq!(
        (album.meta, album.mime.as_deref()),
        (None, Some("application/json"))
    );
    Ok(())
}

/// `open` streams a member's content out of the zip.
#[tokio::test]
async fn test_open_streams_member_content() -> Result<()> {
    let t = Takeout::new()?;
    let src = t.source();
    let mut reader = src
        .open(t.key(&format!("{TRIP}/IMG_1.jpg")).as_bytes())
        .await?;
    let mut content = Vec::new();
    reader.read_to_end(&mut content).await?;
    assert_eq!(content, PHOTO);

    assert!(
        src.open(t.key("Takeout/missing.jpg").as_bytes())
            .await
            .is_err()
    );
    // A key of another zip is not this source's.
    assert!(src.open(b"/elsewhere/t.zip!/a.jpg").await.is_err());
    Ok(())
}

/// The parts of one Takeout share a bucket; rescanning one part never
/// prunes the other part's members.
#[tokio::test]
async fn test_takeout_parts_share_a_bucket() -> Result<()> {
    let t = Takeout::new()?;
    let part2 = t.dir.path().join("takeout-20240115T101010Z-002.zip");
    write_zip(&part2, &[("Takeout/Google Photos/Trip/IMG_9.jpg", b"nine")])?;
    let db = DB::open_in_memory()?;
    scan_source(&t.source(), &db).await?;
    scan_source(&ArchiveSource::new("takeout", &part2)?, &db).await?;
    assert_eq!(db.bucket("takeout")?.count()?, 6);
    assert_eq!(scan_source(&t.source(), &db).await?.pruned, 0);
    assert_eq!(db.bucket("takeout")?.count()?, 6);
    Ok(())
}

/// A zip that cannot be read fails the scan as incomplete: rows of an
/// earlier scan stay.
#[tokio::test]
async fn test_unreadable_zip_prunes_nothing() -> Result<()> {
    let t = Takeout::new()?;
    let db = DB::open_in_memory()?;
    scan_source(&t.source(), &db).await?;
    let src = t.source();
    fs::write(&t.zip, b"not a zip any more")?;
    let err = scan_source(&src, &db).await.unwrap_err();
    assert!(format!("{err:#}").contains("incomplete"), "{err:#}");
    assert_eq!(db.bucket("takeout")?.count()?, 5);
    Ok(())
}

/// DoD: a local file and an archive member with the same content are one
/// cross-source group (report only). `plan` gives no action for it: the
/// local copy is the only one in its source, and nothing inside the archive
/// is ever acted on or used as the kept copy. Local duplicates are still
/// planned and applied as before, without touching the zip.
#[tokio::test]
async fn test_local_and_archive_duplicate_is_report_only() -> Result<()> {
    let t = Takeout::new()?;
    let tree = t.dir.path().join("tree");
    fs::create_dir_all(&tree)?;
    fs::write(tree.join("photo.jpg"), PHOTO)?;
    fs::write(tree.join("a.txt"), "local dup")?;
    fs::write(tree.join("b.txt"), "local dup")?;
    let db = DB::open_in_memory()?;
    scan_source(&LocalSource::new("local", &tree)?, &db).await?;
    scan_source(&t.source(), &db).await?;

    let cross = db.cross_source_groups()?;
    assert_eq!(cross.len(), 1, "{cross:?}");
    let members: Vec<(&str, String)> = cross[0]
        .files
        .iter()
        .map(|f| (f.source.as_str(), f.row.key()))
        .collect();
    let local_photo = fs::canonicalize(tree.join("photo.jpg"))?;
    assert_eq!(
        members,
        vec![
            ("local", local_photo.to_string_lossy().into_owned()),
            ("takeout", t.key(&format!("{YEAR}/IMG_1.jpg"))),
            ("takeout", t.key(&format!("{TRIP}/IMG_1.jpg"))),
        ]
    );
    assert_eq!(
        cross[0].files[1].row.provenance.as_deref(),
        Some("takeout:2024-01-15")
    );

    // Archive members never get actions: the plan holds the local group
    // only, and names no archive member anywhere.
    let zip_before = fs::read(&t.zip)?;
    for strategy in [
        DedupeStrategy::Delete,
        DedupeStrategy::Symlink,
        DedupeStrategy::Move(t.dir.path().join("dups")),
    ] {
        let plan = build_plan(&db, &strategy)?;
        assert_eq!(plan.groups.len(), 1, "{strategy:?}");
        let g = &plan.groups[0];
        assert_eq!((g.source.as_str(), g.kind.as_str()), ("local", KIND_LOCAL));
        let named = std::iter::once(&g.keep.path).chain(g.actions.iter().map(|a| &a.file.path));
        for key in named {
            assert!(!is_member_key(key.as_bytes()), "{}", key.display());
            assert_ne!(key.path_buf(), local_photo);
        }
    }

    let plan = build_plan(&db, &DedupeStrategy::Delete)?;
    let id = plan_id(&plan.to_bytes()?);
    let mut applier = Applier::new(
        true,
        Some(Journal::open_in_memory()?),
        &LocalFs,
        Remotes::none(),
    );
    let report = applier.apply(&plan, &id, None)?;
    assert_eq!((report.deleted, report.failed), (1, 0));
    assert!(local_photo.exists());
    assert_eq!(fs::read(&t.zip)?, zip_before);
    Ok(())
}

fn config_with(archive: Vec<ArchiveConfig>) -> Config {
    Config {
        archive,
        ..Config::default()
    }
}

fn archive_config(name: &str) -> ArchiveConfig {
    ArchiveConfig {
        name: name.into(),
        path: None,
        remote: None,
        provenance: None,
        hash_types: vec![],
        config_file: None,
    }
}

#[test]
fn test_load_sources_reads_archive_config() -> Result<()> {
    let t = Takeout::new()?;
    let sources = load_sources(&config_with(vec![ArchiveConfig {
        path: Some(t.zip.clone()),
        provenance: Some("exporter:osxphotos".into()),
        ..archive_config("export")
    }]))?;
    assert_eq!(sources.len(), 1);
    assert_eq!(
        (sources[0].name(), sources[0].kind()),
        ("export", "archive")
    );
    assert!(sources[0].mutator().is_none());

    // Neither or both of path and remote; a missing zip; a bad label.
    for bad in [
        archive_config("x"),
        ArchiveConfig {
            path: Some(t.zip.clone()),
            remote: Some("r:t.zip".into()),
            ..archive_config("x")
        },
        ArchiveConfig {
            path: Some(t.dir.path().join("missing.zip")),
            ..archive_config("x")
        },
        ArchiveConfig {
            path: Some(t.zip.clone()),
            provenance: Some("live".into()),
            ..archive_config("x")
        },
    ] {
        let err = load_sources(&config_with(vec![bad])).err().unwrap();
        assert!(
            format!("{err:#}").contains("Cannot use archive 'x'"),
            "{err:#}"
        );
    }
    Ok(())
}
