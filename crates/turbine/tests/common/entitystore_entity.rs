//! Shared by `entitystore_compat_entity.rs` and `entitystore_compat_java.rs`: the
//! canonical entity dump (same text as `xodus-fixtures dump-entities`) and
//! the Rust replay of the Java `entity` scenario (`Entities.kt`).
#![allow(dead_code)]

use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::Path;
use turbine::entitystore::{
    Entity, EntityId, EntityStoreConfig, EnvConfig, Environment, PersistentEntityStore, Result,
    StoreConfig, StoreTransaction, Value,
};

pub const STORE_NAME: &str = "persistentEntityStore";

/// `Entities.kt::blobBytes`.
pub fn blob_bytes(size: usize, seed: usize) -> Vec<u8> {
    (0..size).map(|i| ((i * 31 + seed) % 251) as u8).collect()
}

pub fn config(read_only: bool) -> EntityStoreConfig {
    let mut env = EnvConfig::default();
    env.gc_enabled = false;
    env.read_only = read_only;
    let mut c = EntityStoreConfig::default();
    c.env = env;
    c
}

fn escape(s: &str) -> String {
    let mut out = String::from("\"");
    for u in s.encode_utf16() {
        if (0x20..=0x7e).contains(&u) && u != u16::from(b'\\') && u != u16::from(b'"') {
            out.push(u as u8 as char);
        } else {
            write!(out, "\\u{u:04x}").unwrap();
        }
    }
    out.push('"');
    out
}

fn repr(v: &Value) -> String {
    match v {
        Value::Int(x) => format!("int:{x}"),
        Value::Long(x) => format!("long:{x}"),
        Value::String(s) => format!("string:{}", escape(s)),
        Value::Double(x) => format!("double:{:016x}", x.to_bits()),
        Value::Float(x) => format!("float:{:08x}", x.to_bits()),
        Value::Byte(x) => format!("byte:{x}"),
        Value::Bool(x) => format!("bool:{x}"),
        Value::Short(x) => format!("short:{x}"),
        Value::Set(items) => format!(
            "set[{}]",
            items.iter().map(repr).collect::<Vec<_>>().join(",")
        ),
        other => panic!("unexpected value {other:?}"),
    }
}

fn hex(b: &[u8]) -> String {
    if b.len() > 64 {
        return format!("#{}:{:016x}", b.len(), xxhash_rust::xxh64::xxh64(b, 0));
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The raw `dump` format of the fixtures tool (every store, every entry).
pub fn raw_dump(dir: &Path) -> String {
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

pub fn dump_txn(txn: &StoreTransaction<'_>) -> Result<String> {
    let mut out = String::new();
    let mut types = txn.entity_types()?;
    types.sort();
    for t in types {
        let mut all: Vec<_> = txn.all(&t)?.into_iter().collect::<Result<_>>()?;
        all.sort_by_key(|e| e.id().local_id);
        let id = txn.entity_type_id(&t)?.unwrap();
        writeln!(out, "type {t} id={id} count={}", all.len()).unwrap();
        for e in all {
            writeln!(out, "entity {}", e.id()).unwrap();
            let mut props = e.properties()?;
            props.sort_by(|a, b| a.0.cmp(&b.0));
            for (name, v) in props {
                writeln!(out, "  prop {name} {}", repr(&v)).unwrap();
            }
            let mut links = e.link_names()?;
            links.sort();
            for name in links {
                let mut ids: Vec<String> = e
                    .links(&name)?
                    .ids()?
                    .iter()
                    .map(ToString::to_string)
                    .collect();
                ids.sort();
                for id in ids {
                    writeln!(out, "  link {name} {id}").unwrap();
                }
            }
            let mut blobs = e.blob_names()?;
            blobs.sort();
            for name in blobs {
                let bytes = e.blob(&name)?.unwrap().into_bytes()?;
                writeln!(
                    out,
                    "  blob {name} size={} sha256={:x}",
                    e.blob_size(&name)?.unwrap(),
                    Sha256::digest(&bytes)
                )
                .unwrap();
            }
        }
    }
    Ok(out)
}

/// Entity dump of the store in `dir`, opened read-only.
pub fn dump_entities(dir: &Path) -> String {
    let store = PersistentEntityStore::open(dir, STORE_NAME, config(true)).unwrap();
    let out = store.read(dump_txn).unwrap();
    store.close().unwrap();
    out
}

fn by_local<'t, 's>(txn: &'t StoreTransaction<'s>, t: &str, local: i64) -> Result<Entity<'t, 's>> {
    let type_id = txn.entity_type_id(t)?.unwrap();
    txn.get(EntityId::new(type_id, local))
}

/// The `entity` scenario of `Entities.kt`, step by step.
pub fn replay_entity_scenario(dir: &Path) {
    let store = PersistentEntityStore::open(dir, STORE_NAME, config(false)).unwrap();
    store
        .write(|txn| {
            let m0 = txn.new_entity("Mission")?;
            m0.set("name", "Patrol north field")?;
            m0.set("created_at", 1_760_000_000_000i64)?;
            m0.set("priority", 3i32)?;
            m0.set("ratio", -2.5f64)?;
            m0.set("zero", -0.0f64)?;
            m0.set("nan", f64::NAN)?;
            m0.set("inf", f64::NEG_INFINITY)?;
            m0.set("level", 7i8)?;
            m0.set("armed", true)?;
            m0.set("code", -12i16)?;
            m0.set("weight", 1.25f32)?;
            m0.set("note", "Zażółć \u{1F681} a\0b MiXeD")?;
            m0.set(
                "tags",
                BTreeSet::from(["b", "Alpha", "c", "beta"].map(String::from)),
            )?;
            m0.set("slots", BTreeSet::from([5i32, -1, 3]))?;
            m0.set_blob("empty", &[])?;
            m0.set_blob("small", &blob_bytes(100, 1))?;
            m0.set_blob("edge", &blob_bytes(10_000, 2))?;
            m0.set_blob("file", &blob_bytes(10_001, 3))?;
            m0.set_blob_string("text", "Plan \u{1F681} ąę")?;

            let m1 = txn.new_entity("Mission")?;
            m1.set("name", "Survey")?;
            m1.set("priority", 1i32)?;
            let m2 = txn.new_entity("Mission")?;
            m2.set("name", "patrol NORTH field")?;
            m2.set("priority", 3i32)?;

            let d0 = txn.new_entity("Drone")?;
            d0.set("callsign", "HAWK-1")?;
            d0.set("battery_pct", 87.5f64)?;
            let d1 = txn.new_entity("Drone")?;
            d1.set("callsign", "Owl-2")?;
            d1.set("battery_pct", 42.0f64)?;
            d1.set_blob("log", &blob_bytes(70_000, 4))?;

            for i in 0..5i32 {
                let wp = txn.new_entity("Waypoint")?;
                wp.set("seq", i)?;
                wp.set("lat", 52.23 + f64::from(i) / 100.0)?;
                wp.set("lon", 21.01 + f64::from(i) / 100.0)?;
                (if i < 3 { &m0 } else { &m1 }).add_link("waypoints", &wp)?;
            }
            m0.add_link("assigned", &d0)?;
            m0.add_link("assigned", &d1)?;
            m2.add_link("assigned", &d0)?;
            d0.add_link("missions", &m0)?;
            d0.add_link("missions", &m2)?;
            d1.set_link("current", &m0)?;
            d0.set_link("current", &m2)?;
            Ok(())
        })
        .unwrap();
    store
        .write(|txn| {
            let m0 = by_local(txn, "Mission", 0)?;
            let m1 = by_local(txn, "Mission", 1)?;
            let d0 = by_local(txn, "Drone", 0)?;
            let d1 = by_local(txn, "Drone", 1)?;
            m0.set("priority", 5i32)?;
            m0.delete_property("ratio")?;
            m0.set("armed", false)?;
            m0.set("tags", BTreeSet::from(["b", "z"].map(String::from)))?;
            m0.set_blob("file", &blob_bytes(20_000, 5))?;
            m0.delete_blob("small")?;
            m1.set("name", "Survey east")?;
            d1.set_link("current", &m1)?;
            m0.delete_link("assigned", &d1)?;
            by_local(txn, "Waypoint", 4)?.delete()?;
            d0.delete()?;
            let wp = txn.new_entity("Waypoint")?;
            wp.set("seq", 9i32)?;
            m1.add_link("waypoints", &wp)?;
            Ok(())
        })
        .unwrap();
    store.close().unwrap();
}
