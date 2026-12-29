//! End-to-end scan timing: walk + hash + index through `LocalStrategy`
//! into an in-memory index. These replace the wall-clock assertions that
//! used to live in the integration tests.

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use wupdedup::config::LocalConfig;
use wupdedup::db::DB;
use wupdedup::storage::StorageStrategyContext;
use wupdedup::storage::local::LocalStrategy;

fn scan(rt: &tokio::runtime::Runtime, root: &Path) -> usize {
    rt.block_on(async {
        let db = DB::open_in_memory().unwrap();
        let strategy = Arc::new(LocalStrategy::new(LocalConfig {
            root_path: root.to_path_buf(),
        }));
        let mut context = StorageStrategyContext::new(strategy, "bench".to_string());
        context.set_bucket(db.bucket("bench").unwrap());
        context.scan_tree().await.unwrap();
        context.file_count
    })
}

fn bench_scan(c: &mut Criterion) {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut group = c.benchmark_group("scan");
    group.sample_size(10);
    group.measurement_time(Duration::from_secs(10));

    // 1000 small files spread over 10 directories
    let many = TempDir::new().unwrap();
    for i in 0..1000 {
        let dir = many.path().join(format!("dir_{}", i % 10));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("file_{i:04}.txt")), format!("content {i}")).unwrap();
    }
    group.throughput(Throughput::Elements(1000));
    group.bench_function("1000_small_files", |b| {
        b.iter(|| assert_eq!(scan(&rt, many.path()), 1000))
    });

    // One 100 MB file: dominated by hashing
    let large = TempDir::new().unwrap();
    let size = 100 * 1024 * 1024;
    std::fs::write(large.path().join("large.bin"), vec![0xA5u8; size]).unwrap();
    group.throughput(Throughput::Bytes(size as u64));
    group.bench_function("one_100mb_file", |b| {
        b.iter(|| assert_eq!(scan(&rt, large.path()), 1))
    });

    group.finish();
}

criterion_group!(benches, bench_scan);
criterion_main!(benches);
