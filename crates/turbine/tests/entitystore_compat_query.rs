//! M8: queries, sorting and the result cache against Java (`xodus-fixtures
//! gen-query` / `run-queries`).
#![cfg(feature = "entitystore")]

#[path = "common/entitystore_entity.rs"]
mod common;
#[path = "common/entitystore_query.rs"]
mod query;

use common::{STORE_NAME, config, dump_entities, raw_dump};
use pretty_assertions::assert_eq;
use query::{query_set, replay_query_scenario, run_queries, run_queries_txn};
use std::path::{Path, PathBuf};
use turbine::entitystore::{EntityId, Error, PersistentEntityStore, Sort, Value};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/entitystore")
        .join(name)
}

fn read_fixture_text(name: &str) -> String {
    std::fs::read_to_string(fixture(name)).unwrap()
}

fn query_count() -> usize {
    query_set()
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
        .count()
}

#[test]
fn query_set_is_large_enough() {
    assert!(query_count() >= 30, "{}", query_count());
}

#[test]
fn rust_queries_match_java_on_java_store() {
    assert_eq!(
        run_queries(&fixture("query")),
        read_fixture_text("query.results.txt")
    );
}

#[test]
fn rust_replay_matches_java_and_gives_the_same_results() {
    let tmp = tempfile::tempdir().unwrap();
    replay_query_scenario(tmp.path());
    assert_eq!(
        dump_entities(tmp.path()),
        read_fixture_text("query.entities.txt")
    );
    assert_eq!(raw_dump(tmp.path()), read_fixture_text("query.dump.txt"));
    assert_eq!(
        run_queries(tmp.path()),
        read_fixture_text("query.results.txt")
    );
}

/// Copy of the Java fixture that can be opened read-write.
fn writable_copy(dir: &Path) {
    let src = fixture("query");
    for entry in walk(&src) {
        let rel = entry.strip_prefix(&src).unwrap();
        let to = dir.join(rel);
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::copy(&entry, to).unwrap();
    }
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}

fn uncached(read_only: bool) -> turbine::entitystore::EntityStoreConfig {
    let mut c = config(read_only);
    c.caching_enabled = false;
    c
}

/// Changes touching every kind of query input.
fn modify(store: &PersistentEntityStore) {
    store
        .write(|txn| {
            let drone = |l| txn.get(EntityId::new(txn.entity_type_id("Drone")?.unwrap(), l));
            let mission = |l| txn.get(EntityId::new(txn.entity_type_id("Mission")?.unwrap(), l));
            drone(1)?.set("battery_pct", 99.0f64)?;
            drone(2)?.delete_property("model")?;
            drone(4)?.set_blob("log", &[1, 2, 3])?;
            drone(5)?.delete()?;
            mission(0)?.add_link("assigned", &drone(6)?)?;
            mission(2)?.delete_links("waypoints")?;
            mission(3)?.set("priority", 3i32)?;
            mission(4)?.set("slots", Value::Set(vec![Value::Int(-3), Value::Int(9)]))?;
            let m = txn.new_entity("Mission")?;
            m.set("name", "Alpha 3")?;
            m.set("priority", 1i32)?;
            Ok(())
        })
        .unwrap();
}

#[test]
fn cached_results_follow_changes() {
    let tmp = tempfile::tempdir().unwrap();
    writable_copy(tmp.path());
    let queries = query_set();
    let store = PersistentEntityStore::open(tmp.path(), STORE_NAME, config(false)).unwrap();
    let before = store.read(|t| run_queries_txn(t, &queries)).unwrap();
    assert_eq!(before, read_fixture_text("query.results.txt"));
    // Second run: from the cache, same results.
    assert_eq!(
        store.read(|t| run_queries_txn(t, &queries)).unwrap(),
        before
    );

    // A reader that started before the change keeps seeing the old data.
    let old_reader = store.begin_read().unwrap();
    modify(&store);
    let after = store.read(|t| run_queries_txn(t, &queries)).unwrap();
    assert_ne!(after, before);
    assert_eq!(run_queries_txn(&old_reader, &queries).unwrap(), before);
    drop(old_reader);
    assert_eq!(store.read(|t| run_queries_txn(t, &queries)).unwrap(), after);
    store.close().unwrap();

    // The same data without the cache.
    let store = PersistentEntityStore::open(tmp.path(), STORE_NAME, uncached(true)).unwrap();
    assert_eq!(store.read(|t| run_queries_txn(t, &queries)).unwrap(), after);
    store.close().unwrap();
}

#[test]
fn write_transaction_sees_its_own_changes() {
    let tmp = tempfile::tempdir().unwrap();
    writable_copy(tmp.path());
    let store = PersistentEntityStore::open(tmp.path(), STORE_NAME, config(false)).unwrap();
    store
        .write(|txn| {
            let high = txn.find_range("Drone", "battery_pct", 90.0f64..)?;
            let n = high.count()?;
            // Cached now; a change in this transaction must not hit the cache.
            let d = txn.new_entity("Drone")?;
            d.set("battery_pct", 95.0f64)?;
            assert_eq!(
                txn.find_range("Drone", "battery_pct", 90.0f64..)?.count()?,
                n + 1
            );
            // The iterable built before the change keeps its result.
            assert_eq!(high.count()?, n);
            txn.flush()?;
            assert_eq!(
                txn.find_range("Drone", "battery_pct", 90.0f64..)?.count()?,
                n + 1
            );
            d.delete()?;
            assert_eq!(
                txn.find_range("Drone", "battery_pct", 90.0f64..)?.count()?,
                n
            );
            Err::<(), _>(Error::InvalidArgument("abort after flush".into()))
        })
        .unwrap_err();
    store
        .read(|txn| {
            // The flushed drone stays, the deletion after the flush is gone.
            let n = txn.find("Drone", "battery_pct", 95.0f64)?.count()?;
            assert_eq!(n, 1);
            Ok(())
        })
        .unwrap();
    store.close().unwrap();
}

#[test]
fn api_semantics() {
    let store = PersistentEntityStore::open(fixture("query"), STORE_NAME, config(true)).unwrap();
    store
        .read(|txn| {
            // Ranges of the spec example.
            let ready = txn
                .find_range("Drone", "battery_pct", 50.0f64..)?
                .sorted_by("battery_pct", Sort::Desc)?;
            let battery: Vec<f64> = ready
                .clone()
                .into_iter()
                .map(|d| d.and_then(|d| Ok(d.get::<f64>("battery_pct")?.unwrap())))
                .collect::<turbine::entitystore::Result<_>>()?;
            assert!(!battery.is_empty());
            assert!(battery.iter().all(|&b| b >= 50.0));
            assert!(battery.windows(2).all(|w| w[0] >= w[1]), "{battery:?}");
            let candidates = txn
                .find_range("Mission", "priority", 2i32..)?
                .intersect(&txn.find_links("Mission", "assigned", &ready)?)?;
            assert!(candidates.count()? > 0);
            for m in candidates.clone() {
                assert!(m?.get::<i32>("priority")?.unwrap() >= 2);
            }
            // Case-insensitive equality on strings.
            assert_eq!(txn.find("Drone", "callsign", "HaWk-0")?.count()?, 1);
            // `links` has no static type: `sorted_by` takes it from the targets.
            let m2 = txn.get(EntityId::new(txn.entity_type_id("Mission")?.unwrap(), 2))?;
            let wps = m2.links("waypoints")?.sorted_by("seq", Sort::Asc)?;
            let seqs: Vec<i32> = wps
                .into_iter()
                .map(|w| w.and_then(|w| Ok(w.get::<i32>("seq")?.unwrap())))
                .collect::<turbine::entitystore::Result<_>>()?;
            assert!(seqs.windows(2).all(|w| w[0] <= w[1]), "{seqs:?}");
            // Combining iterables of different transactions is refused.
            let other = store.begin_read()?;
            assert!(matches!(
                txn.all("Drone")?.union(&other.all("Drone")?),
                Err(Error::InvalidArgument(_))
            ));
            // Mixed range bounds are refused.
            assert!(matches!(
                txn.find_range("Drone", "battery_pct", Value::Double(1.0)..=Value::Int(2)),
                Err(Error::InvalidArgument(_))
            ));
            let all = txn.all("Drone")?;
            assert_eq!(
                all.index_of(all.last()?.unwrap().id())?,
                Some(all.count()? as usize - 1)
            );
            assert!(all.contains(EntityId::new(0, 0))?);
            assert!(!all.contains(EntityId::new(0, 3))?);
            Ok(())
        })
        .unwrap();
    store.close().unwrap();
}

/// Prints the Rust results of the query set on the Java fixture (debugging aid).
#[test]
#[ignore]
fn print_rust_results() {
    print!("{}", run_queries(&fixture("query")));
}
