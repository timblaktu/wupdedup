use super::*;
use std::path::Path;
use tempfile::TempDir;

fn mem() -> DB {
    DB::open_in_memory().unwrap()
}

fn row(path: &str, size: u64, hash: &str) -> FileRow {
    FileRow::new(path, size).with_hash("blake3", hash)
}

fn keys(rows: &[FileRow]) -> Vec<String> {
    rows.iter().map(FileRow::key).collect()
}

#[test]
fn test_db_init_creates_versioned_file() {
    let temp_dir = TempDir::new().unwrap();
    let db_path = temp_dir.path().join("test.db");
    DB::init(db_path.to_str().unwrap())
        .unwrap()
        .close()
        .unwrap();

    let conn = Connection::open(&db_path).unwrap();
    let app: i32 = conn
        .pragma_query_value(None, "application_id", |r| r.get(0))
        .unwrap();
    let ver: i32 = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!((app, ver), (APPLICATION_ID, SCHEMA_VERSION));

    // Reopening an existing index works in both modes.
    DB::open(&db_path, Mode::ReadWrite).unwrap();
    DB::open(&db_path, Mode::ReadOnly).unwrap();
}

#[test]
fn test_read_only_never_creates_a_file() {
    let temp_dir = TempDir::new().unwrap();
    let db_path = temp_dir.path().join("missing.db");
    let err = DB::open(&db_path, Mode::ReadOnly).err().unwrap();
    assert!(
        format!("{err:#}").contains("run `wupdedup scan` first"),
        "{err:#}"
    );
    assert!(!db_path.exists());
}

#[test]
fn test_read_only_refuses_writes() {
    let temp_dir = TempDir::new().unwrap();
    let db_path = temp_dir.path().join("test.db");
    {
        let db = DB::init(db_path.to_str().unwrap()).unwrap();
        db.bucket("local")
            .unwrap()
            .put(&row("/a", 1, "aa"))
            .unwrap();
    }
    let db = DB::open(&db_path, Mode::ReadOnly).unwrap();
    let local = db.bucket("local").unwrap();
    assert_eq!(local.count().unwrap(), 1);
    assert!(local.put(&row("/b", 1, "bb")).is_err());
    // A source missing from a read-only index is empty, not created.
    let other = db.bucket("smugmug").unwrap();
    assert_eq!(other.count().unwrap(), 0);
    assert!(other.duplicate_groups().unwrap().is_empty());
    assert_eq!(db.source_names().unwrap(), vec!["local"]);
}

#[test]
fn test_schema_version_mismatch_says_delete_and_rescan() {
    let temp_dir = TempDir::new().unwrap();
    let db_path = temp_dir.path().join("test.db");
    DB::init(db_path.to_str().unwrap()).unwrap();
    Connection::open(&db_path)
        .unwrap()
        .pragma_update(None, "user_version", SCHEMA_VERSION + 1)
        .unwrap();

    for mode in [Mode::ReadWrite, Mode::ReadOnly] {
        let err = format!("{:#}", DB::open(&db_path, mode).err().unwrap());
        assert!(err.contains("Index format changed"), "{err}");
        assert!(err.contains("delete") && err.contains("rescan"), "{err}");
    }
}

#[test]
fn test_foreign_sqlite_file_is_refused() {
    let temp_dir = TempDir::new().unwrap();
    let db_path = temp_dir.path().join("other.db");
    Connection::open(&db_path)
        .unwrap()
        .execute_batch("CREATE TABLE t (x INTEGER)")
        .unwrap();
    let err = format!("{:#}", DB::init(db_path.to_str().unwrap()).err().unwrap());
    assert!(err.contains("Index format changed"), "{err}");
}

#[test]
fn test_non_sqlite_file_is_refused() {
    // For example an index written by the redb-based versions.
    let temp_dir = TempDir::new().unwrap();
    let db_path = temp_dir.path().join("old.db");
    std::fs::write(&db_path, vec![0xAB; 8192]).unwrap();
    for mode in [Mode::ReadWrite, Mode::ReadOnly] {
        let err = format!("{:#}", DB::open(&db_path, mode).err().unwrap());
        assert!(err.contains("Index format changed"), "{err}");
        assert!(err.contains("rescan"), "{err}");
    }
}

#[test]
fn test_bucket_creation() {
    let db = mem();
    let bucket = db.bucket("test_bucket").unwrap();
    assert_eq!(bucket.name(), "test_bucket");
    // Idempotent.
    db.bucket("test_bucket").unwrap();
    assert_eq!(db.source_names().unwrap(), vec!["test_bucket"]);
}

#[test]
fn test_put_get_delete() {
    let db = mem();
    let bucket = db.bucket("test_bucket").unwrap();

    let r = FileRow {
        mtime_ns: Some(1_700_000_000_123_456_789),
        dev: Some(u64::MAX),
        inode: Some(42),
        mime: Some("image/jpeg".into()),
        meta: Some(r#"{"sidecar":"a.jpg.json"}"#.into()),
        ..row("/photos/a.jpg", 1024, "ab12")
    }
    .with_hash("md5", "cd34");
    bucket.put(&r).unwrap();

    let mut got = bucket.get("/photos/a.jpg").unwrap().unwrap();
    got.hashes.sort();
    let mut want = r.clone();
    want.hashes.sort();
    assert_eq!(got, want);
    assert_eq!(got.hash("md5"), Some("cd34"));

    assert_eq!(bucket.get("nonexistent").unwrap(), None);

    bucket.delete("/photos/a.jpg").unwrap();
    assert_eq!(bucket.get("/photos/a.jpg").unwrap(), None);
}

#[cfg(unix)]
#[test]
fn test_non_utf8_path_round_trips() {
    use std::os::unix::ffi::OsStrExt;
    let db = mem();
    let bucket = db.bucket("local").unwrap();
    let raw = b"/data/caf\xe9.jpg".to_vec();
    let path = Path::new(std::ffi::OsStr::from_bytes(&raw));
    bucket
        .put(&FileRow::new(path_bytes(path), 3).with_hash("blake3", "aa"))
        .unwrap();
    let got = bucket.get_path(&raw).unwrap().unwrap();
    assert_eq!(got.path_buf(), path);
}

#[test]
fn test_update_replaces_stale_hash() {
    let db = mem();
    let bucket = db.bucket("local").unwrap();
    bucket.put(&row("/a", 5, "same")).unwrap();
    bucket.put(&row("/b", 5, "same")).unwrap();
    assert_eq!(bucket.duplicate_groups().unwrap().len(), 1);

    // b's content changed: its old digest must not keep it in the group.
    bucket.put(&row("/b", 5, "other")).unwrap();
    assert!(bucket.duplicate_groups().unwrap().is_empty());
    assert!(bucket.find_by_hash("same").unwrap().len() == 1);
    assert_eq!(bucket.count().unwrap(), 2);
}

#[test]
fn test_find_duplicates_is_bucket_scoped() {
    let db = mem();
    let local = db.bucket("local").unwrap();
    let smugmug = db.bucket("smugmug").unwrap();

    // One local file and one SmugMug image share a hash: no group in
    // either bucket.
    local.put(&row("/data/a.jpg", 1, "aaaa")).unwrap();
    smugmug.put(&row("smugmug:album:1", 1, "aaaa")).unwrap();
    assert!(local.find_duplicates().unwrap().is_empty());
    assert!(smugmug.find_duplicates().unwrap().is_empty());

    // Two local files and one SmugMug image: the local group holds only
    // the local keys.
    local.put(&row("/data/b.jpg", 1, "aaaa")).unwrap();
    let dups = local.find_duplicates().unwrap();
    assert_eq!(dups.len(), 1);
    let mut keys = dups["aaaa"].clone();
    keys.sort();
    assert_eq!(keys, vec!["/data/a.jpg", "/data/b.jpg"]);
    assert!(smugmug.find_duplicates().unwrap().is_empty());
}

#[test]
fn test_duplicate_groups_require_same_size() {
    let db = mem();
    let b = db.bucket("local").unwrap();
    b.put(&row("/a", 1, "h")).unwrap();
    b.put(&row("/b", 2, "h")).unwrap();
    assert!(b.duplicate_groups().unwrap().is_empty());
    b.put(&row("/c", 2, "h")).unwrap();
    let groups = b.duplicate_groups().unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].size, 2);
    assert_eq!(groups[0].algo, "blake3");
    assert_eq!(keys(&groups[0].files), vec!["/b", "/c"]);
}

#[test]
fn test_count() {
    let db = mem();
    let bucket = db.bucket("test_bucket").unwrap();
    assert_eq!(bucket.count().unwrap(), 0);

    bucket.put(&row("key1", 1, "a")).unwrap();
    bucket.put(&row("key2", 1, "b")).unwrap();
    assert_eq!(bucket.count().unwrap(), 2);
    // Upsert, not a second row.
    bucket.put(&row("key2", 1, "c")).unwrap();
    assert_eq!(bucket.count().unwrap(), 2);

    bucket.delete("key1").unwrap();
    assert_eq!(bucket.count().unwrap(), 1);
}

#[test]
fn test_all_is_sorted_by_path() {
    let db = mem();
    let bucket = db.bucket("b").unwrap();
    for k in ["c", "a", "b"] {
        bucket.put(&row(k, 1, k)).unwrap();
    }
    assert_eq!(keys(&bucket.all().unwrap()), vec!["a", "b", "c"]);
}

#[test]
fn test_scan_prunes_unseen_rows_under_its_root_only() {
    let db = mem();
    let b = db.bucket("local").unwrap();

    let mut w = b.begin_scan(Some(Path::new("/r1"))).unwrap();
    for p in ["/r1/a", "/r1/sub/b", "/r1/gone"] {
        w.put(row(p, 1, p)).unwrap();
    }
    w.finish().unwrap();
    let mut w = b.begin_scan(Some(Path::new("/r2"))).unwrap();
    w.put(row("/r2/x", 1, "x")).unwrap();
    w.finish().unwrap();
    // A sibling whose name starts with the root's name is not under it.
    b.put(&row("/r1x/y", 1, "y")).unwrap();

    let mut w = b.begin_scan(Some(Path::new("/r1"))).unwrap();
    w.put(row("/r1/a", 1, "/r1/a")).unwrap();
    w.put(row("/r1/sub/b", 1, "/r1/sub/b")).unwrap();
    let summary = w.finish().unwrap();
    assert_eq!(
        summary,
        ScanSummary {
            written: 2,
            pruned: 1
        }
    );

    assert_eq!(
        keys(&b.all().unwrap()),
        vec!["/r1/a", "/r1/sub/b", "/r1x/y", "/r2/x"]
    );
    assert_eq!(
        b.scan_roots().unwrap(),
        vec![PathBuf::from("/r1"), PathBuf::from("/r2")]
    );
}

#[test]
fn test_whole_source_scan_prunes_everything_unseen() {
    let db = mem();
    let b = db.bucket("smugmug").unwrap();
    let other = db.bucket("local").unwrap();
    other.put(&row("/keep", 1, "k")).unwrap();

    let mut w = b.begin_scan(None).unwrap();
    w.put(row("smugmug:1:1", 1, "a")).unwrap();
    w.put(row("smugmug:1:2", 1, "b")).unwrap();
    w.finish().unwrap();

    let mut w = b.begin_scan(None).unwrap();
    w.put(row("smugmug:1:2", 1, "b")).unwrap();
    assert_eq!(w.finish().unwrap().pruned, 1);
    assert_eq!(keys(&b.all().unwrap()), vec!["smugmug:1:2"]);
    // Other sources are untouched.
    assert_eq!(other.count().unwrap(), 1);
    assert!(b.scan_roots().unwrap().is_empty());
}

#[test]
fn test_aborted_scan_prunes_nothing() {
    let db = mem();
    let b = db.bucket("local").unwrap();
    let mut w = b.begin_scan(Some(Path::new("/r"))).unwrap();
    w.put(row("/r/a", 1, "a")).unwrap();
    w.put(row("/r/b", 1, "b")).unwrap();
    w.finish().unwrap();

    let mut w = b.begin_scan(Some(Path::new("/r"))).unwrap();
    w.put(row("/r/a", 1, "a")).unwrap();
    w.flush().unwrap();
    let scan_id = w.scan_id();
    drop(w);

    assert_eq!(b.count().unwrap(), 2);
    let conn = lock(&db.conn).unwrap();
    let status: String = conn
        .query_row("SELECT status FROM scans WHERE id = ?1", [scan_id], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(status, "aborted");
}

#[test]
fn test_scan_commits_in_batches() {
    let db = mem();
    let b = db.bucket("local").unwrap();
    let mut w = b.begin_scan(Some(Path::new("/r"))).unwrap();
    let n = 25_000;
    for i in 0..n {
        w.put(row(
            &format!("/r/{i:06}"),
            (i % 7) as u64,
            &format!("h{}", i % 5000),
        ))
        .unwrap();
    }
    // Two full batches are already committed before finish.
    assert!(b.count().unwrap() >= 20_000);
    assert_eq!(w.finish().unwrap().written, n);
    assert_eq!(b.count().unwrap(), n);
}

#[test]
fn test_cascade_deletes() {
    let db = mem();
    let b = db.bucket("local").unwrap();
    b.put(&row("/a", 1, "a").with_hash("md5", "m")).unwrap();
    let conn = lock(&db.conn).unwrap();
    let count = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap() };
    assert_eq!(count("SELECT count(*) FROM hashes"), 2);
    conn.execute("DELETE FROM files", []).unwrap();
    assert_eq!(count("SELECT count(*) FROM hashes"), 0);
    drop(conn);

    b.put(&row("/a", 1, "a")).unwrap();
    let mut w = b.begin_scan(None).unwrap();
    w.put(row("/b", 1, "b")).unwrap();
    w.finish().unwrap();
    let conn = lock(&db.conn).unwrap();
    conn.execute("DELETE FROM sources", []).unwrap();
    for table in ["files", "hashes", "scans"] {
        let n: i64 = conn
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0, "{table}");
    }
}

#[test]
fn test_concurrent_access() {
    use std::thread;

    let temp_dir = TempDir::new().unwrap();
    let db_path = temp_dir.path().join("test.db");
    let db = Arc::new(DB::init(db_path.to_str().unwrap()).unwrap());

    let handles: Vec<_> = (0..5)
        .map(|i| {
            let db = Arc::clone(&db);
            thread::spawn(move || {
                let bucket = db.bucket(&format!("bucket_{i}")).unwrap();
                let mut w = bucket.begin_scan(None).unwrap();
                for j in 0..10 {
                    w.put(row(&format!("key_{j}"), i, &format!("v_{i}_{j}")))
                        .unwrap();
                }
                w.finish().unwrap();
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }

    for i in 0..5u64 {
        let bucket = db.bucket(&format!("bucket_{i}")).unwrap();
        assert_eq!(bucket.count().unwrap(), 10);
        for j in 0..10 {
            let r = bucket.get(&format!("key_{j}")).unwrap().unwrap();
            assert_eq!(r.hash("blake3"), Some(format!("v_{i}_{j}").as_str()));
        }
    }
}

#[test]
fn test_indexed_operations() {
    let db = mem();
    let bucket = db.bucket("test_bucket").unwrap();
    bucket.put(&row("file1.jpg", 1024, "hash123")).unwrap();
    bucket.put(&row("file2.png", 2048, "hash456")).unwrap();
    bucket.put(&row("file3.jpg", 1024, "hash123")).unwrap();

    assert_eq!(bucket.find_by_hash("hash123").unwrap().len(), 2);
    assert_eq!(bucket.find_by_size(1024).unwrap().len(), 2);

    let duplicates = bucket.find_duplicates().unwrap();
    assert_eq!(duplicates.len(), 1);
    assert_eq!(duplicates["hash123"].len(), 2);
}

/// Index lookups over 1000 rows return the right rows. Timing lives in
/// benches/db_benchmark.rs, not here.
#[test]
fn test_index_queries_on_1000_rows() {
    let db = mem();
    let bucket = db.bucket("perf_bucket").unwrap();
    let mut w = bucket.begin_scan(None).unwrap();
    for i in 0..1000u64 {
        w.put(row(
            &format!("file_{i}.jpg"),
            (i % 10) * 1024,
            &format!("hash_{}", i % 100),
        ))
        .unwrap();
    }
    w.finish().unwrap();

    let results = bucket.find_by_hash("hash_50").unwrap();
    assert_eq!(results.len(), 10);

    let duplicates = bucket.find_duplicates().unwrap();
    assert_eq!(duplicates.len(), 100);
}

#[test]
fn test_multi_hash_files_form_one_group_by_preferred_algo() {
    let db = mem();
    let b = db.bucket("local").unwrap();
    for p in ["/a", "/b"] {
        b.put(
            &FileRow::new(p, 3)
                .with_hash("blake3", "b3")
                .with_hash("md5", "m5")
                .with_hash("sha1", "s1"),
        )
        .unwrap();
    }
    let groups = b.duplicate_groups().unwrap();
    assert_eq!(groups.len(), 1, "{groups:?}");
    assert_eq!(groups[0].algo, "blake3");
    assert_eq!(keys(&groups[0].files), vec!["/a", "/b"]);
}

#[test]
fn test_files_without_blake3_group_by_next_preferred_algo() {
    let db = mem();
    let b = db.bucket("remote").unwrap();
    b.put(&FileRow::new("x/1", 5).with_hash("md5", "m"))
        .unwrap();
    b.put(&FileRow::new("x/2", 5).with_hash("md5", "m"))
        .unwrap();
    // Same MD5, but this file is grouped by its BLAKE3 only: MD5 alone never
    // joins it to the others.
    b.put(
        &FileRow::new("x/3", 5)
            .with_hash("blake3", "b")
            .with_hash("md5", "m"),
    )
    .unwrap();
    let groups = b.duplicate_groups().unwrap();
    assert_eq!(groups.len(), 1, "{groups:?}");
    assert_eq!(groups[0].algo, "md5");
    assert_eq!(keys(&groups[0].files), vec!["x/1", "x/2"]);
}

#[test]
fn test_cross_source_groups_match_size_and_md5() {
    let db = mem();
    let local = db.bucket("local").unwrap();
    let cloud = db.bucket("cloud").unwrap();
    local
        .put(
            &FileRow::new("/p/a.jpg", 10)
                .with_hash("blake3", "b")
                .with_hash("md5", "m"),
        )
        .unwrap();
    cloud
        .put(&FileRow::new("album/a.jpg", 10).with_hash("md5", "m"))
        .unwrap();
    // Same MD5, other size: not a match.
    cloud
        .put(&FileRow::new("album/b.jpg", 11).with_hash("md5", "m"))
        .unwrap();
    // Two copies within one source only: not a cross-source group.
    local
        .put(&FileRow::new("/p/c", 1).with_hash("md5", "c"))
        .unwrap();
    local
        .put(&FileRow::new("/p/d", 1).with_hash("md5", "c"))
        .unwrap();

    let groups = db.cross_source_groups().unwrap();
    assert_eq!(groups.len(), 1, "{groups:?}");
    assert_eq!((groups[0].md5.as_str(), groups[0].size), ("m", 10));
    let members: Vec<(&str, String)> = groups[0]
        .files
        .iter()
        .map(|f| (f.source.as_str(), f.row.key()))
        .collect();
    assert_eq!(
        members,
        vec![
            ("cloud", "album/a.jpg".to_string()),
            ("local", "/p/a.jpg".to_string())
        ]
    );
    // Per-bucket groups never mix sources.
    assert!(cloud.duplicate_groups().unwrap().is_empty());
}

#[test]
fn test_source_bucket_records_and_enforces_kind() {
    let db = mem();
    let b = db.source_bucket("photos", "local").unwrap();
    assert_eq!(b.kind().unwrap().as_deref(), Some("local"));
    // Same kind again is fine.
    db.source_bucket("photos", "local").unwrap();
    let err = db.source_bucket("photos", "rclone").err().unwrap();
    assert!(err.to_string().contains("kind 'local'"), "{err}");
    // A source created by a plain bucket() call adopts the first scan's kind.
    db.bucket("legacy").unwrap();
    assert_eq!(db.bucket("legacy").unwrap().kind().unwrap(), None);
    db.source_bucket("legacy", "smugmug").unwrap();
    assert_eq!(
        db.bucket("legacy").unwrap().kind().unwrap().as_deref(),
        Some("smugmug")
    );
}

#[test]
fn test_object_id_and_provenance_round_trip() {
    let db = mem();
    let b = db.bucket("cloud").unwrap();
    let mut r = FileRow::new("k", 1).with_hash("md5", "m");
    r.object_id = Some("obj-1".into());
    r.provenance = Some("takeout:2024-05-01".into());
    b.put(&r).unwrap();
    assert_eq!(b.get("k").unwrap().unwrap(), r);
}

#[test]
fn test_aborted_scan_keeps_seen_rows_and_prunes_nothing() {
    let db = mem();
    let b = db.bucket("cloud").unwrap();
    let mut w = b.begin_scan(None).unwrap();
    w.put(row("old", 1, "o")).unwrap();
    w.finish().unwrap();

    let mut w = b.begin_scan(None).unwrap();
    w.put(row("new", 1, "n")).unwrap();
    let summary = w.abort().unwrap();
    assert_eq!(
        summary,
        ScanSummary {
            written: 1,
            pruned: 0
        }
    );
    assert_eq!(keys(&b.all().unwrap()), vec!["new", "old"]);
}
