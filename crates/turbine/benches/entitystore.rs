//! Entity store benchmarks (`docs/entitystore/BENCH.md`); the same workloads
//! run in Java with `tools/xodus-fixtures bench`.
//!
//! Run with `cargo bench -p turbine --features entitystore --bench entitystore`.

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use std::hint::black_box;
use std::io::Read;
use std::path::Path;
use turbine::entitystore::{EntityStoreConfig, PersistentEntityStore, Sort};

const ENTITIES: i64 = 100_000;
const BATCH: i64 = 10_000;
const BLOB: usize = 1 << 20;
const STORE: &str = "persistentEntityStore";

/// GC off and the query cache off, so every query is evaluated (the Java
/// side runs with `cachingDisabled` too).
fn config() -> EntityStoreConfig {
    let mut c = EntityStoreConfig::default();
    c.env.gc_enabled = false;
    c.caching_enabled = false;
    c
}

/// 100 000 `Item`s with 5 properties, in transactions of 10 000.
fn insert(dir: &Path) -> PersistentEntityStore {
    let store = PersistentEntityStore::open(dir, STORE, config()).unwrap();
    for b in 0..ENTITIES / BATCH {
        store
            .write(|tx| {
                for i in b * BATCH..(b + 1) * BATCH {
                    let e = tx.new_entity("Item")?;
                    e.set("name", format!("item-{i}"))?;
                    e.set("seq", (i % 1000) as i32)?;
                    e.set("value", (i * 7919 % 100_000) as f64 / 100.0)?;
                    e.set("ts", 1_760_000_000_000 + i)?;
                    e.set("group", (i % 7) as i32)?;
                }
                Ok(())
            })
            .unwrap();
    }
    store
}

fn benches(c: &mut Criterion) {
    let mut g = c.benchmark_group("entitystore");
    g.sample_size(10);

    g.bench_function("insert 100k entities x 5 properties", |b| {
        b.iter_batched(
            || tempfile::tempdir().unwrap(),
            |dir| insert(dir.path()).close().unwrap(),
            BatchSize::PerIteration,
        )
    });

    let dir = tempfile::tempdir().unwrap();
    let store = insert(dir.path());
    let plan: Vec<u8> = (0..BLOB).map(|i| (i % 251) as u8).collect();
    let blob_owner = store
        .write(|tx| {
            let e = tx.new_entity("Plan")?;
            e.set_blob("data", &plan)?;
            Ok(e.id())
        })
        .unwrap();

    g.bench_function("find by index x 1000 (100 hits each)", |b| {
        b.iter(|| {
            store
                .read(|tx| {
                    let mut n = 0;
                    for k in 0..1000i32 {
                        n += tx.find("Item", "seq", k)?.count()?;
                    }
                    Ok(black_box(n))
                })
                .unwrap()
        })
    });

    g.bench_function("find_range + sort x 100 (1000 hits each)", |b| {
        b.iter(|| {
            store
                .read(|tx| {
                    let mut n = 0;
                    for q in 0..100 {
                        let lo = f64::from(q) * 10.0;
                        let it = tx
                            .find_range("Item", "value", lo..=lo + 10.0)?
                            .sorted_by("seq", Sort::Asc)?;
                        n += it.ids()?.len();
                    }
                    Ok(black_box(n))
                })
                .unwrap()
        })
    });

    g.bench_function("read 1 MiB blob", |b| {
        b.iter(|| {
            store
                .read(|tx| {
                    let mut blob = tx.get(blob_owner)?.blob("data")?.unwrap();
                    let mut buf = Vec::with_capacity(BLOB);
                    blob.read_to_end(&mut buf)?;
                    Ok(black_box(buf.len()))
                })
                .unwrap()
        })
    });

    g.finish();
    store.close().unwrap();
}

criterion_group!(entitystore, benches);
criterion_main!(entitystore);
