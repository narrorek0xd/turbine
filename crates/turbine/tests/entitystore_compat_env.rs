//! M4: the public `Environment` API reads every Java fixture exactly like
//! Java's `dump` does, and follows Java's `openStore` rules.
#![cfg(feature = "entitystore")]

use pretty_assertions::assert_eq;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use turbine::entitystore::{EnvConfig, Environment, Error, StoreConfig};

fn fixture(scenario: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/entitystore/env")
        .join(scenario)
}

fn read_only() -> EnvConfig {
    let mut c = EnvConfig::default();
    c.read_only = true;
    c
}

fn open(scenario: &str) -> Environment {
    Environment::open(fixture(scenario), read_only()).unwrap()
}

/// Same rendering as `tools/xodus-fixtures dump`.
fn hex(b: &[u8]) -> String {
    if b.len() > 64 {
        return format!("#{}:{:016x}", b.len(), xxhash_rust::xxh64::xxh64(b, 0));
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn dump(env: &Environment) -> String {
    env.compute_in_read_only_transaction(|txn| {
        let mut names = env.all_store_names(txn)?;
        names.sort();
        let mut out = String::new();
        for name in names {
            let store = env.open_store(&name, StoreConfig::UseExisting, txn)?;
            let cfg = store.config();
            writeln!(
                out,
                "store {name} duplicates={} prefixing={} count={}",
                cfg.duplicates(),
                cfg.prefixing(),
                store.count(txn)?
            )
            .unwrap();
            let mut c = store.open_cursor(txn)?;
            while c.next()? {
                writeln!(out, "  {} {}", hex(c.key()), hex(c.value())).unwrap();
            }
        }
        Ok(out)
    })
    .unwrap()
}

macro_rules! env_matches_java {
    ($($name:ident => $scenario:literal),* $(,)?) => {$(
        #[test]
        fn $name() {
            let java = std::fs::read_to_string(fixture($scenario).with_extension("dump.txt")).unwrap();
            let env = open($scenario);
            assert_eq!(dump(&env), java);
            env.close().unwrap();
        }
    )*};
}

env_matches_java! {
    env_empty => "empty",
    env_btree_1 => "btree-1",
    env_btree_127 => "btree-127",
    env_btree_128 => "btree-128",
    env_btree_129 => "btree-129",
    env_btree_10000 => "btree-10000",
    env_btree_dups => "btree-dups",
    env_patricia => "patricia",
    env_patricia_v2 => "patricia-v2",
    env_patricia_sparse => "patricia-sparse",
    env_patricia_dups => "patricia-dups",
    env_big_records => "big-records",
    env_multi_file => "multi-file",
}

fn int_key(i: i32) -> [u8; 4] {
    turbine::entitystore::codec::encode_i32(i)
}

#[test]
fn point_lookups_through_the_public_api() {
    let env = open("btree-10000");
    env.compute_in_read_only_transaction(|txn| {
        let store = env.open_store("btree", StoreConfig::WithoutDuplicates, txn)?;
        let mut expected = Vec::new();
        turbine::entitystore::codec::write_string(&mut expected, Some("value-4242"));
        assert_eq!(store.get(txn, &int_key(4242))?, Some(expected.clone()));
        assert!(store.exists(txn, &int_key(4242), &expected)?);
        assert!(!store.exists(txn, &int_key(4242), b"other")?);
        assert_eq!(store.get(txn, &int_key(10_000))?, None);
        assert_eq!(store.count(txn)?, 10_000);

        let mut c = store.open_cursor(txn)?;
        assert!(c.seek_range(&int_key(9_998))?);
        assert_eq!(c.key(), int_key(9_998));
        assert!(c.next()? && c.key() == int_key(9_999));
        assert!(!c.next()?);
        assert_eq!(c.key(), int_key(9_999), "failed move keeps the position");
        assert!(c.last()? && c.key() == int_key(9_999));
        Ok(())
    })
    .unwrap();
}

#[test]
fn duplicates_through_the_public_api() {
    let env = open("btree-dups");
    env.compute_in_read_only_transaction(|txn| {
        let store = env.open_store("dups", StoreConfig::WithDuplicates, txn)?;
        let mut c = store.open_cursor(txn)?;
        assert!(c.seek_key(&int_key(4))?);
        let mut n = 1;
        while c.next_dup()? {
            n += 1;
        }
        assert_eq!(n, 1000);
        assert!(c.seek_both_range(&int_key(3), &int_key(5))?);
        assert_eq!(c.value(), int_key(5));
        assert!(!c.seek_both(&int_key(3), &int_key(9))?);
        Ok(())
    })
    .unwrap();
}

#[test]
fn open_store_follows_java_rules() {
    let env = open("btree-dups");
    let txn = env.begin_read_only_transaction().unwrap();
    assert!(txn.is_read_only());
    assert!(env.store_exists("dups", &txn).unwrap());
    assert!(!env.store_exists("missing", &txn).unwrap());

    let err = env
        .open_store("missing", StoreConfig::UseExisting, &txn)
        .unwrap_err();
    assert!(matches!(err, Error::NotFound(_)), "{err}");
    let err = env
        .open_store("missing", StoreConfig::WithoutDuplicates, &txn)
        .unwrap_err();
    assert!(matches!(err, Error::ReadOnly(_)), "{err}");
    let err = env
        .open_store("dups", StoreConfig::WithoutDuplicates, &txn)
        .unwrap_err();
    assert!(matches!(err, Error::InvalidArgument(_)), "{err}");
    // Asking for prefixing on a BTree store opens it as stored (like Java).
    let s = env
        .open_store("dups", StoreConfig::WithDuplicatesWithPrefixing, &txn)
        .unwrap();
    assert_eq!(s.config(), StoreConfig::WithDuplicates);
    txn.abort();

    let env = open("patricia");
    env.compute_in_read_only_transaction(|txn| {
        let err = env
            .open_store("patricia", StoreConfig::WithoutDuplicates, txn)
            .unwrap_err();
        assert!(matches!(err, Error::InvalidArgument(_)), "{err}");
        Ok(())
    })
    .unwrap();
}

#[test]
fn stores_and_transactions_are_bound_to_their_environment() {
    let a = open("btree-1");
    let b = open("btree-127");
    let store = a
        .compute_in_read_only_transaction(|t| a.open_store("btree", StoreConfig::UseExisting, t))
        .unwrap();
    // A store handle is reusable across transactions of its environment...
    for _ in 0..2 {
        let t = a.begin_read_only_transaction().unwrap();
        assert_eq!(store.count(&t).unwrap(), 1);
    }
    // ...but not with another environment.
    let t = b.begin_read_only_transaction().unwrap();
    assert!(matches!(store.count(&t), Err(Error::InvalidArgument(_))));
    assert!(matches!(
        a.all_store_names(&t),
        Err(Error::InvalidArgument(_))
    ));
}

/// After a crash the root is found by scanning. Rust keeps the fifth
/// durable commit that Java's recovery drops (errata 13): 50 keys, not 40.
#[test]
fn crashed_environment_opens_at_last_valid_root() {
    let env = open("crash");
    env.compute_in_read_only_transaction(|txn| {
        let store = env.open_store("crash", StoreConfig::UseExisting, txn)?;
        assert_eq!(store.count(txn)?, 50);
        Ok(())
    })
    .unwrap();
    let java = std::fs::read_to_string(fixture("crash").with_extension("dump.txt")).unwrap();
    assert!(java.contains("count=40"), "{java}");
}

#[test]
fn concurrent_readers() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Environment>();
    assert_send_sync::<turbine::entitystore::Store>();

    let env = open("btree-10000");
    let store = env
        .compute_in_read_only_transaction(|t| env.open_store("btree", StoreConfig::UseExisting, t))
        .unwrap();
    std::thread::scope(|s| {
        for t in 0..8 {
            let (env, store) = (&env, &store);
            s.spawn(move || {
                for i in (t..10_000).step_by(97) {
                    let txn = env.begin_read_only_transaction().unwrap();
                    assert!(store.get(&txn, &int_key(i)).unwrap().is_some());
                }
            });
        }
    });
}

#[test]
fn missing_directory_is_not_found() {
    let err = Environment::open(fixture("does-not-exist"), read_only()).unwrap_err();
    assert!(matches!(err, Error::NotFound(_)), "{err}");
}
