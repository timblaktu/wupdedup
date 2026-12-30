use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use std::hint::black_box;
use std::path::Path;
use wupdedup::db::{DB, FileRow};

fn row(key: &str, size: u64, hash: &str) -> FileRow {
    FileRow::new(key, size).with_hash("blake3", hash)
}

fn bench_db_operations(c: &mut Criterion) {
    let mut group = c.benchmark_group("database_operations");

    let db = DB::open_in_memory().unwrap();
    let bucket = db.bucket("bench").unwrap();

    // Benchmark single write (one transaction per row)
    group.bench_function("single_write", |b| {
        let mut counter = 0;
        b.iter(|| {
            let key = format!("key_{}", counter);
            bucket
                .put(black_box(&row(&key, counter, &format!("h{counter}"))))
                .unwrap();
            counter += 1;
        });
    });

    // Setup data for read benchmarks
    for i in 0..1000 {
        bucket
            .put(&row(&format!("read_key_{}", i), i, &format!("r{i}")))
            .unwrap();
    }

    // Benchmark single read
    group.bench_function("single_read", |b| {
        let mut counter = 0;
        b.iter(|| {
            let key = format!("read_key_{}", counter % 1000);
            let _ = bucket.get(black_box(&key)).unwrap();
            counter += 1;
        });
    });

    // Benchmark batched scan writes (one transaction per batch)
    for batch_size in [10u64, 100, 1000].iter() {
        group.bench_with_input(
            BenchmarkId::new("batch_write", batch_size),
            batch_size,
            |b, &size| {
                let mut base = 0;
                b.iter(|| {
                    let root = format!("/batch_{base}");
                    let mut writer = bucket.begin_scan(Some(Path::new(&root))).unwrap();
                    for i in 0..size {
                        let key = format!("{root}/{i}");
                        writer.put(row(&key, i, &format!("b{base}_{i}"))).unwrap();
                    }
                    writer.finish().unwrap();
                    base += 1;
                });
            },
        );
    }

    group.finish();
}

fn bench_db_queries(c: &mut Criterion) {
    let mut group = c.benchmark_group("database_queries");

    for count in [100u64, 1000, 10000].iter() {
        let db = DB::open_in_memory().unwrap();
        let bucket = db.bucket("bench_scan").unwrap();
        let mut writer = bucket.begin_scan(None).unwrap();
        // One duplicate pair per 10 rows
        for i in 0..*count {
            let key = format!("/scan/{:06}", i);
            writer
                .put(row(
                    &key,
                    i % (count / 10),
                    &format!("h{}", i % (count / 10)),
                ))
                .unwrap();
        }
        writer.finish().unwrap();

        group.bench_with_input(BenchmarkId::new("full_scan", count), count, |b, _| {
            b.iter(|| black_box(bucket.all().unwrap().len()));
        });
        group.bench_with_input(
            BenchmarkId::new("duplicate_groups", count),
            count,
            |b, _| {
                b.iter(|| black_box(bucket.duplicate_groups().unwrap().len()));
            },
        );
        group.bench_with_input(BenchmarkId::new("find_by_hash", count), count, |b, _| {
            b.iter(|| black_box(bucket.find_by_hash("h5").unwrap().len()));
        });
    }

    group.finish();
}

fn bench_db_concurrent(c: &mut Criterion) {
    use std::sync::Arc;
    use std::thread;

    let mut group = c.benchmark_group("concurrent_operations");

    let db = Arc::new(DB::open_in_memory().unwrap());

    for thread_count in [2, 4, 8].iter() {
        group.bench_with_input(
            BenchmarkId::new("concurrent_writes", thread_count),
            thread_count,
            |b, &threads| {
                b.iter(|| {
                    let handles: Vec<_> = (0..threads)
                        .map(|thread_id| {
                            let db = Arc::clone(&db);
                            thread::spawn(move || {
                                let bucket = db.bucket(&format!("thread_{}", thread_id)).unwrap();
                                let mut writer = bucket.begin_scan(None).unwrap();
                                for i in 0..100 {
                                    let key = format!("key_{}", i);
                                    writer
                                        .put(row(&key, i, &format!("v{thread_id}_{i}")))
                                        .unwrap();
                                }
                                writer.finish().unwrap();
                            })
                        })
                        .collect();
                    for handle in handles {
                        handle.join().unwrap();
                    }
                });
            },
        );
    }

    group.finish();
}

criterion_group!(
    benches,
    bench_db_operations,
    bench_db_queries,
    bench_db_concurrent
);
criterion_main!(benches);
