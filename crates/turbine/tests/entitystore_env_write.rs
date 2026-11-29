//! M5: writing through the public API.
//!
//! The strongest check without a JVM: the Java fixture scenarios are
//! replayed through the Rust API and the resulting files are compared with
//! Java's byte for byte.
#![cfg(feature = "entitystore")]

use std::path::{Path, PathBuf};
use turbine::entitystore::codec::{encode_i32, write_string};
use turbine::entitystore::{EnvConfig, Environment, Error, StoreConfig};

fn fixture(scenario: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/entitystore/env")
        .join(scenario)
}

fn fixture_config() -> EnvConfig {
    let mut c = EnvConfig::default();
    c.gc_enabled = false;
    c
}

fn str_val(s: &str) -> Vec<u8> {
    let mut v = Vec::new();
    write_string(&mut v, Some(s));
    v
}

fn file_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n != "xd.lck")
        .collect();
    names.sort();
    names
}

/// Compares every file of `ours` with the Java fixture.
fn assert_same_files(ours: &Path, scenario: &str) {
    let java = fixture(scenario);
    let names = file_names(&java);
    assert_eq!(file_names(ours), names, "{scenario}: file names");
    for n in names {
        let a = std::fs::read(ours.join(&n)).unwrap();
        let b = std::fs::read(java.join(&n)).unwrap();
        let first_diff = a.iter().zip(&b).position(|(x, y)| x != y);
        assert!(
            a == b,
            "{scenario}/{n}: lengths {} vs {}, first difference at {first_diff:?}",
            a.len(),
            b.len()
        );
    }
}

fn replay(scenario: &str, f: impl FnOnce(&Environment)) {
    let tmp = tempfile::tempdir().unwrap();
    let env = Environment::open(tmp.path(), fixture_config()).unwrap();
    f(&env);
    env.close().unwrap();
    if let Ok(keep) = std::env::var("XODUS_KEEP_REPLAY") {
        let dst = Path::new(&keep).join(scenario);
        std::fs::create_dir_all(&dst).unwrap();
        for n in file_names(tmp.path()) {
            std::fs::copy(tmp.path().join(&n), dst.join(&n)).unwrap();
        }
    }
    assert_same_files(tmp.path(), scenario);
}

fn fill_store(env: &Environment, name: &str, config: StoreConfig, count: i32) {
    env.execute_in_transaction(|txn| {
        let store = env.open_store(name, config, txn)?;
        for i in 0..count {
            store.put(txn, &encode_i32(i), &str_val(&format!("value-{i}")))?;
        }
        Ok(())
    })
    .unwrap();
}

#[test]
fn byte_identical_empty() {
    replay("empty", |_| {});
}

#[test]
fn byte_identical_btree_1() {
    replay("btree-1", |env| {
        fill_store(env, "btree", StoreConfig::WithoutDuplicates, 1)
    });
}

#[test]
fn byte_identical_btree_127() {
    replay("btree-127", |env| {
        fill_store(env, "btree", StoreConfig::WithoutDuplicates, 127)
    });
}

#[test]
fn byte_identical_btree_128() {
    replay("btree-128", |env| {
        fill_store(env, "btree", StoreConfig::WithoutDuplicates, 128)
    });
}

#[test]
fn byte_identical_btree_129() {
    replay("btree-129", |env| {
        fill_store(env, "btree", StoreConfig::WithoutDuplicates, 129)
    });
}

#[test]
fn byte_identical_btree_10000() {
    replay("btree-10000", |env| {
        fill_store(env, "btree", StoreConfig::WithoutDuplicates, 10_000)
    });
}

#[test]
fn byte_identical_btree_dups() {
    replay("btree-dups", |env| {
        env.execute_in_transaction(|txn| {
            let store = env.open_store("dups", StoreConfig::WithDuplicates, txn)?;
            for (k, n) in [1, 2, 8, 9, 1000].into_iter().enumerate() {
                for v in 0..n {
                    store.put(txn, &encode_i32(k as i32), &encode_i32(v))?;
                }
            }
            Ok(())
        })
        .unwrap();
    });
}

#[test]
fn byte_identical_patricia() {
    replay("patricia", |env| {
        env.execute_in_transaction(|txn| {
            let store =
                env.open_store("patricia", StoreConfig::WithoutDuplicatesWithPrefixing, txn)?;
            for w in [
                "drone", "drones", "dronebay", "dr", "mission", "missions", "m", "",
            ] {
                store.put(txn, &str_val(w), &str_val(&format!("v:{w}")))?;
            }
            for b in 0..40u8 {
                store.put(txn, &[0x41, b, 1], &encode_i32(i32::from(b)))?;
            }
            for b in 0..=255u8 {
                store.put(txn, &[0x42, b], &encode_i32(i32::from(b)))?;
            }
            Ok(())
        })
        .unwrap();
    });
}

#[test]
fn byte_identical_patricia_dups() {
    replay("patricia-dups", |env| {
        env.execute_in_transaction(|txn| {
            let store = env.open_store("pdups", StoreConfig::WithDuplicatesWithPrefixing, txn)?;
            for k in 0..20 {
                for v in 0..(k % 5 + 1) {
                    store.put(txn, &str_val(&format!("key-{k}")), &[0, 1, v as u8, 2])?;
                }
            }
            Ok(())
        })
        .unwrap();
    });
}

// --- semantics ---------------------------------------------------------------

#[test]
fn write_read_reopen() {
    let tmp = tempfile::tempdir().unwrap();
    {
        let env = Environment::open(tmp.path(), EnvConfig::default()).unwrap();
        env.execute_in_transaction(|txn| {
            let s = env.open_store("s", StoreConfig::WithoutDuplicates, txn)?;
            assert!(s.put(txn, b"k1", b"v1")?);
            assert!(s.put(txn, b"k2", b"v2")?);
            // A write transaction sees its own changes.
            assert_eq!(s.get(txn, b"k1")?.as_deref(), Some(&b"v1"[..]));
            assert_eq!(s.count(txn)?, 2);
            assert!(!s.add(txn, b"k1", b"other")?);
            assert!(s.delete(txn, b"k2")?);
            Ok(())
        })
        .unwrap();
        // An aborted transaction leaves nothing behind.
        let txn = env.begin_transaction().unwrap();
        let s = env.open_store("s", StoreConfig::UseExisting, &txn).unwrap();
        s.put(&txn, b"lost", b"x").unwrap();
        txn.abort();
        env.close().unwrap();
    }
    let env = Environment::open(tmp.path(), EnvConfig::default()).unwrap();
    env.compute_in_read_only_transaction(|txn| {
        let s = env.open_store("s", StoreConfig::UseExisting, txn)?;
        assert_eq!(s.get(txn, b"k1")?.as_deref(), Some(&b"v1"[..]));
        assert_eq!(s.get(txn, b"k2")?, None);
        assert_eq!(s.get(txn, b"lost")?, None);
        assert_eq!(s.count(txn)?, 1);
        Ok(())
    })
    .unwrap();
}

#[test]
fn snapshot_isolation() {
    let tmp = tempfile::tempdir().unwrap();
    let env = Environment::open(tmp.path(), EnvConfig::default()).unwrap();
    env.execute_in_transaction(|txn| {
        env.open_store("s", StoreConfig::WithoutDuplicates, txn)?
            .put(txn, b"k", b"old")?;
        Ok(())
    })
    .unwrap();
    let reader = env.begin_read_only_transaction().unwrap();
    let s = env
        .open_store("s", StoreConfig::UseExisting, &reader)
        .unwrap();
    env.execute_in_transaction(|txn| {
        s.put(txn, b"k", b"new")?;
        s.put(txn, b"k2", b"x")?;
        Ok(())
    })
    .unwrap();
    assert_eq!(s.get(&reader, b"k").unwrap().as_deref(), Some(&b"old"[..]));
    assert_eq!(s.count(&reader).unwrap(), 1);
    let fresh = env.begin_read_only_transaction().unwrap();
    assert_eq!(s.get(&fresh, b"k").unwrap().as_deref(), Some(&b"new"[..]));
}

#[test]
fn flush_keeps_the_transaction_open() {
    let tmp = tempfile::tempdir().unwrap();
    let env = Environment::open(tmp.path(), EnvConfig::default()).unwrap();
    let txn = env.begin_transaction().unwrap();
    let s = env
        .open_store("s", StoreConfig::WithoutDuplicates, &txn)
        .unwrap();
    s.put(&txn, b"a", b"1").unwrap();
    txn.flush().unwrap();
    // Visible to others after flush.
    let other = env.begin_read_only_transaction().unwrap();
    assert_eq!(s.get(&other, b"a").unwrap().as_deref(), Some(&b"1"[..]));
    s.put(&txn, b"b", b"2").unwrap();
    txn.abort();
    let after = env.begin_read_only_transaction().unwrap();
    assert_eq!(s.count(&after).unwrap(), 1);
}

#[test]
fn remove_and_truncate_store() {
    let tmp = tempfile::tempdir().unwrap();
    let env = Environment::open(tmp.path(), EnvConfig::default()).unwrap();
    env.execute_in_transaction(|txn| {
        for name in ["a", "b"] {
            env.open_store(name, StoreConfig::WithDuplicates, txn)?
                .put(txn, b"k", name.as_bytes())?;
        }
        Ok(())
    })
    .unwrap();
    env.execute_in_transaction(|txn| {
        env.remove_store("a", txn)?;
        env.truncate_store("b", txn)?;
        assert!(!env.store_exists("a", txn)?);
        let b = env.open_store("b", StoreConfig::UseExisting, txn)?;
        assert_eq!(b.count(txn)?, 0);
        Ok(())
    })
    .unwrap();
    env.compute_in_read_only_transaction(|txn| {
        assert_eq!(env.all_store_names(txn)?, ["b"]);
        let b = env.open_store("b", StoreConfig::UseExisting, txn)?;
        assert_eq!(b.config(), StoreConfig::WithDuplicates);
        assert_eq!(b.count(txn)?, 0);
        Ok(())
    })
    .unwrap();
}

#[test]
fn second_open_in_process_is_locked() {
    let tmp = tempfile::tempdir().unwrap();
    let env = Environment::open(tmp.path(), EnvConfig::default()).unwrap();
    let err = Environment::open(tmp.path(), EnvConfig::default()).unwrap_err();
    assert!(matches!(err, Error::Locked(_)), "{err}");
    drop(env);
    Environment::open(tmp.path(), EnvConfig::default())
        .unwrap()
        .close()
        .unwrap();
}

#[test]
fn read_only_environment_rejects_writes() {
    let tmp = tempfile::tempdir().unwrap();
    Environment::open(tmp.path(), EnvConfig::default())
        .unwrap()
        .close()
        .unwrap();
    let mut ro = EnvConfig::default();
    ro.read_only = true;
    let env = Environment::open(tmp.path(), ro).unwrap();
    assert!(matches!(env.begin_transaction(), Err(Error::ReadOnly(_))));
}

/// Appending to an environment written by Java keeps all Java data.
#[test]
fn append_to_java_environment() {
    let tmp = tempfile::tempdir().unwrap();
    for e in std::fs::read_dir(fixture("btree-dups")).unwrap() {
        let e = e.unwrap();
        let dst = tmp.path().join(e.file_name());
        std::fs::copy(e.path(), &dst).unwrap();
        let mut p = std::fs::metadata(&dst).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        p.set_readonly(false);
        std::fs::set_permissions(&dst, p).unwrap();
    }
    let env = Environment::open(tmp.path(), EnvConfig::default()).unwrap();
    env.execute_in_transaction(|txn| {
        let s = env.open_store("dups", StoreConfig::WithDuplicates, txn)?;
        s.put(txn, &encode_i32(0), &encode_i32(99))?;
        env.open_store("new", StoreConfig::WithoutDuplicatesWithPrefixing, txn)?
            .put(txn, b"rust", b"was here")?;
        Ok(())
    })
    .unwrap();
    env.close().unwrap();
    let env = Environment::open(tmp.path(), EnvConfig::default()).unwrap();
    env.compute_in_read_only_transaction(|txn| {
        let s = env.open_store("dups", StoreConfig::UseExisting, txn)?;
        assert_eq!(s.count(txn)?, 1 + 2 + 8 + 9 + 1000 + 1);
        let n = env.open_store("new", StoreConfig::UseExisting, txn)?;
        assert_eq!(n.get(txn, b"rust")?.as_deref(), Some(&b"was here"[..]));
        Ok(())
    })
    .unwrap();
}
