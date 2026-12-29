//! Property tests for wupdedup's own logic: the index (put/get/delete/count
//! across buckets and threads), MIME detection, and scan reproducibility.
//! Properties of `std` or `blake3` themselves are deliberately not tested.

use proptest::prelude::*;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tempfile::tempdir;
use wupdedup::config::LocalConfig;
use wupdedup::db::{DB, FileRow};
use wupdedup::storage::StorageStrategyContext;
use wupdedup::storage::local::LocalStrategy;

/// Cases per index property. Each case is cheap (in-memory SQLite), but the
/// default 256 adds seconds for little extra coverage.
const DB_CASES: u32 = 32;

/// Index row whose size and digest are derived from `value`.
fn row_for(key: &str, value: &[u8]) -> FileRow {
    let hex: String = value.iter().map(|b| format!("{b:02x}")).collect();
    FileRow::new(key, value.len() as u64).with_hash("blake3", &hex)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(DB_CASES))]

    /// A later put of the same key replaces the row; get and count agree
    /// with a HashMap model.
    #[test]
    fn prop_db_consistency(
        operations in prop::collection::vec(
            (
                "[a-z]{1,20}",  // key
                prop::collection::vec(any::<u8>(), 0..100)  // value
            ),
            1..50
        )
    ) {
        let db = DB::open_in_memory().unwrap();
        let bucket = db.bucket("test").unwrap();

        let mut expected = HashMap::new();
        for (key, value) in &operations {
            let row = row_for(key, value);
            bucket.put(&row).unwrap();
            expected.insert(key.clone(), row);
        }

        for (key, expected_row) in &expected {
            let actual = bucket.get(key).unwrap();
            prop_assert_eq!(actual.as_ref(), Some(expected_row));
        }
        prop_assert_eq!(bucket.count().unwrap(), expected.len());
    }

    /// Writers on separate buckets from separate threads do not interfere.
    #[test]
    fn prop_concurrent_consistency(
        num_threads in 2..10usize,
        operations_per_thread in 5..20usize
    ) {
        use std::thread;

        let db = Arc::new(DB::open_in_memory().unwrap());

        let handles: Vec<_> = (0..num_threads)
            .map(|thread_id| {
                let db = Arc::clone(&db);
                thread::spawn(move || {
                    let bucket = db.bucket(&format!("bucket_{}", thread_id)).unwrap();
                    for op_id in 0..operations_per_thread {
                        let key = format!("key_{}", op_id);
                        let value = format!("thread_{}_op_{}", thread_id, op_id);
                        bucket.put(&row_for(&key, value.as_bytes())).unwrap();
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }

        for thread_id in 0..num_threads {
            let bucket = db.bucket(&format!("bucket_{}", thread_id)).unwrap();
            prop_assert_eq!(bucket.count().unwrap(), operations_per_thread);

            for op_id in 0..operations_per_thread {
                let key = format!("key_{}", op_id);
                let expected = format!("thread_{}_op_{}", thread_id, op_id);
                let actual = bucket.get(&key).unwrap().unwrap();
                prop_assert_eq!(actual, row_for(&key, expected.as_bytes()));
            }
        }
    }

    /// Interleaved puts and deletes: after every step, every live key is
    /// present, and the final count matches the model.
    #[test]
    fn prop_db_atomicity(
        operations in prop::collection::vec(
            (
                prop::bool::ANY,
                "[a-z]{1,20}",
                prop::collection::vec(any::<u8>(), 0..100)
            ),
            1..30
        )
    ) {
        let db = DB::open_in_memory().unwrap();
        let bucket = db.bucket("test").unwrap();

        let mut expected_keys = HashSet::new();
        for (is_put, key, value) in operations {
            if is_put {
                bucket.put(&row_for(&key, &value)).unwrap();
                expected_keys.insert(key.clone());
            } else {
                bucket.delete(&key).unwrap();
                expected_keys.remove(&key);
            }

            for expected_key in &expected_keys {
                prop_assert!(bucket.get(expected_key).unwrap().is_some());
            }
        }

        prop_assert_eq!(bucket.count().unwrap(), expected_keys.len());
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// MIME detection never fails or panics on arbitrary content and
    /// extensions, and always yields a `type/subtype` string.
    #[test]
    fn prop_mime_type_safety(
        content in prop::collection::vec(any::<u8>(), 0..1000),
        extension in "[a-z]{0,5}"
    ) {
        let temp_dir = tempdir().unwrap();
        let filename = if extension.is_empty() {
            "test".to_string()
        } else {
            format!("test.{}", extension)
        };
        let file_path = temp_dir.path().join(filename);
        std::fs::write(&file_path, &content).unwrap();

        let mime_type = wupdedup::content::get_type(&file_path).unwrap();

        prop_assert!(!mime_type.is_empty());
        prop_assert!(mime_type.contains('/'), "MIME type should contain '/'");
    }
}

/// Scan the same unchanged tree into two separate indexes and return the
/// stored rows of each.
async fn scan_rows(root: &std::path::Path) -> Vec<FileRow> {
    let db = DB::open_in_memory().unwrap();
    let strategy = Arc::new(LocalStrategy::new(LocalConfig {
        root_path: root.to_path_buf(),
    }));
    let mut context = StorageStrategyContext::new(strategy, "test".to_string());
    context.set_bucket(db.bucket("test").unwrap());
    context.scan_tree().await.unwrap();

    let mut rows = db.bucket("test").unwrap().all().unwrap();
    rows.sort_by(|a, b| a.path.cmp(&b.path));
    rows
}

/// Scanning an unchanged tree twice stores identical rows (paths, sizes,
/// digests, mtimes). The indexes live outside the scanned tree.
#[tokio::test]
async fn scan_is_reproducible() {
    let temp_dir = tempdir().unwrap();
    for i in 0..10 {
        let file_path = temp_dir.path().join(format!("file_{}.dat", i));
        std::fs::write(&file_path, format!("content {}", i)).unwrap();
    }

    let first = scan_rows(temp_dir.path()).await;
    let second = scan_rows(temp_dir.path()).await;

    assert_eq!(first.len(), 10);
    assert!(first.iter().all(|row| row.hash("blake3").is_some()));
    assert_eq!(first, second);
}
