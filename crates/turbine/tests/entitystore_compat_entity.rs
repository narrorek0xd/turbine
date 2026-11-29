//! M7: the entity store against Java fixtures (`tools/xodus-fixtures
//! gen-entity`), plus semantics of the Rust API.
#![cfg(feature = "entitystore")]

#[path = "common/entitystore_entity.rs"]
mod common;

use common::{STORE_NAME, blob_bytes, config, dump_entities, replay_entity_scenario};
use pretty_assertions::assert_eq;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use turbine::entitystore::{EntityId, Environment, Error, PersistentEntityStore, StoreConfig};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/entitystore")
        .join(name)
}

fn read_fixture_text(name: &str) -> String {
    std::fs::read_to_string(fixture(name)).unwrap()
}

fn hex(b: &[u8]) -> String {
    if b.len() > 64 {
        return format!("#{}:{:016x}", b.len(), xxhash_rust::xxh64::xxh64(b, 0));
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The raw `dump` format of the fixtures tool (every store, every entry).
fn raw_dump(dir: &Path) -> String {
    let mut cfg = turbine::entitystore::EnvConfig::default();
    cfg.read_only = true;
    let env = Environment::open(dir, cfg).unwrap();
    env.compute_in_read_only_transaction(|txn| {
        let mut names = env.all_store_names(txn)?;
        names.sort();
        let mut out = String::new();
        for name in names {
            let s = env.open_store(&name, StoreConfig::UseExisting, txn)?;
            let c = s.config();
            writeln!(
                out,
                "store {name} duplicates={} prefixing={} count={}",
                c.duplicates(),
                c.prefixing(),
                s.count(txn)?
            )
            .unwrap();
            let mut cur = s.open_cursor(txn)?;
            while cur.next()? {
                writeln!(out, "  {} {}", hex(cur.key()), hex(cur.value())).unwrap();
            }
        }
        Ok(out)
    })
    .unwrap()
}

#[test]
fn rust_reads_java_entity_store() {
    assert_eq!(
        dump_entities(&fixture("entity")),
        read_fixture_text("entity.entities.txt")
    );
}

#[test]
fn rust_replay_matches_java() {
    let tmp = tempfile::tempdir().unwrap();
    replay_entity_scenario(tmp.path());
    // Same entities, and the same content in every store.
    assert_eq!(
        dump_entities(tmp.path()),
        read_fixture_text("entity.entities.txt")
    );
    assert_eq!(raw_dump(tmp.path()), read_fixture_text("entity.dump.txt"));
    // Same blob files (Java defers deleting the replaced handle 0 to a
    // background job that did not run before close; Rust deletes it).
    let java = fixture("entity/blobs");
    let ours = tmp.path().join("blobs");
    for f in ["version", "1.blob", "2.blob"] {
        assert_eq!(
            std::fs::read(ours.join(f)).unwrap(),
            std::fs::read(java.join(f)).unwrap(),
            "{f}"
        );
    }
    assert!(!ours.join("0.blob").exists());
    assert_eq!(
        std::fs::read_dir(ours.join("blob-tmp-dir"))
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn aborted_transaction_leaves_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let store = PersistentEntityStore::open(tmp.path(), STORE_NAME, config(false)).unwrap();
    let id = store
        .write(|tx| {
            let e = tx.new_entity("Plan")?;
            e.set_blob("data", &blob_bytes(50_000, 1))?;
            Ok(e.id())
        })
        .unwrap();
    let r: turbine::entitystore::Result<()> = store.write(|tx| {
        let e = tx.get(id)?;
        e.set_blob("data", &blob_bytes(60_000, 2))?;
        e.set("x", 1i32)?;
        tx.new_entity("Plan")?;
        Err(Error::InvalidArgument("rollback".into()))
    });
    assert!(r.is_err());
    store
        .read(|tx| {
            assert_eq!(tx.all("Plan")?.count()?, 1);
            let e = tx.get(id)?;
            assert_eq!(e.get::<i32>("x")?, None);
            assert_eq!(
                e.blob("data")?.unwrap().into_bytes()?,
                blob_bytes(50_000, 1)
            );
            Ok(())
        })
        .unwrap();
    let blobs = tmp.path().join("blobs");
    assert_eq!(
        std::fs::read_dir(blobs.join("blob-tmp-dir"))
            .unwrap()
            .count(),
        0
    );
    assert!(blobs.join("0.blob").exists());
    assert!(!blobs.join("1.blob").exists());
    store.close().unwrap();
}

#[test]
fn values_types_and_reopen() {
    let tmp = tempfile::tempdir().unwrap();
    let store = PersistentEntityStore::open(tmp.path(), STORE_NAME, config(false)).unwrap();
    let id = store
        .write(|tx| {
            let e = tx.new_entity("Drone")?;
            assert!(e.set("callsign", "HAWK-1")?);
            assert!(
                !e.set("callsign", "HAWK-1")?,
                "equal value is not rewritten"
            );
            e.set("battery", 87.5f64)?;
            e.set("armed", true)?;
            e.set("modes", BTreeSet::from([3i64, 1, 2]))?;
            // A blob written in this transaction is readable before commit.
            e.set_blob("plan", &blob_bytes(20_000, 9))?;
            assert_eq!(e.blob_size("plan")?, Some(20_000));
            assert_eq!(
                e.blob("plan")?.unwrap().into_bytes()?,
                blob_bytes(20_000, 9)
            );
            Ok(e.id())
        })
        .unwrap();
    store.close().unwrap();

    let store = PersistentEntityStore::open(tmp.path(), STORE_NAME, config(false)).unwrap();
    store
        .read(|tx| {
            let e = tx.get(id)?;
            assert_eq!(e.entity_type()?, "Drone");
            assert_eq!(e.get::<String>("callsign")?.as_deref(), Some("HAWK-1"));
            assert_eq!(e.get::<f64>("battery")?, Some(87.5));
            assert_eq!(e.get::<bool>("armed")?, Some(true));
            assert_eq!(
                e.get::<BTreeSet<i64>>("modes")?,
                Some(BTreeSet::from([1, 2, 3]))
            );
            assert!(matches!(
                e.get::<i32>("callsign"),
                Err(Error::TypeMismatch {
                    expected: "i32",
                    found: "String"
                })
            ));
            assert_eq!(e.get::<i32>("missing")?, None);
            assert!(matches!(e.set("x", 1i32), Err(Error::ReadOnly(_))));
            assert!(matches!(
                tx.get(EntityId::new(id.type_id, 99)),
                Err(Error::NotFound(_))
            ));
            Ok(())
        })
        .unwrap();
    store
        .write(|tx| {
            let e = tx.get(id)?;
            e.set("armed", false)?; // deletes
            assert_eq!(e.get::<bool>("armed")?, None);
            assert!(e.delete()?);
            assert!(!tx.exists(id)?);
            Ok(())
        })
        .unwrap();
    store.close().unwrap();
    assert!(!tmp.path().join("blobs/0.blob").exists());
}

#[test]
fn flush_keeps_transaction_open() {
    let tmp = tempfile::tempdir().unwrap();
    let store = PersistentEntityStore::open(tmp.path(), STORE_NAME, config(false)).unwrap();
    let tx = store.begin_write().unwrap();
    let e = tx.new_entity("Log").unwrap();
    e.set_blob("data", &blob_bytes(30_000, 3)).unwrap();
    tx.flush().unwrap();
    assert!(tmp.path().join("blobs/0.blob").exists());
    // Readers see the flushed state while the writer goes on.
    store
        .read(|r| {
            assert_eq!(r.all("Log")?.count()?, 1);
            Ok(())
        })
        .unwrap();
    e.set("n", 1i32).unwrap();
    tx.commit().unwrap();
    store
        .read(|r| {
            assert_eq!(r.all("Log")?.first()?.unwrap().get::<i32>("n")?, Some(1));
            Ok(())
        })
        .unwrap();
    store.close().unwrap();
}
