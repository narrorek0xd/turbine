//! M6: garbage collection through the public API.
#![cfg(feature = "entitystore")]

use std::collections::BTreeSet;
use std::path::Path;
use std::time::{Duration, Instant};
use turbine::entitystore::{EnvConfig, Environment, StoreConfig};

fn gc_config() -> EnvConfig {
    let mut c = EnvConfig::default();
    c.log_file_size = 128 * 1024;
    c.gc_background_thread = false;
    c.gc_files_deletion_delay_ms = 0;
    c
}

fn xd_files(dir: &Path) -> BTreeSet<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".xd"))
        .collect()
}

fn value(round: u32, k: u32) -> Vec<u8> {
    let mut v = format!("r{round}-k{k}-").into_bytes();
    v.resize(400, (round + k) as u8);
    v
}

/// 200 keys rewritten many times: almost everything in old files is garbage.
fn churn(env: &Environment, rounds: std::ops::Range<u32>) {
    for round in rounds {
        env.execute_in_transaction(|txn| {
            let s = env.open_store("s", StoreConfig::WithoutDuplicates, txn)?;
            let d = env.open_store("d", StoreConfig::WithDuplicatesWithPrefixing, txn)?;
            for k in 0..200u32 {
                s.put(txn, &k.to_be_bytes(), &value(round, k))?;
            }
            d.put(txn, b"key", &round.to_be_bytes())?;
            if round >= 3 {
                d.delete_pair(txn, b"key", &(round - 3).to_be_bytes())?;
            }
            Ok(())
        })
        .unwrap();
    }
}

fn check(env: &Environment, last_round: u32) {
    env.compute_in_read_only_transaction(|txn| {
        let s = env.open_store("s", StoreConfig::UseExisting, txn)?;
        assert_eq!(s.count(txn)?, 200);
        for k in 0..200u32 {
            assert_eq!(s.get(txn, &k.to_be_bytes())?, Some(value(last_round, k)));
        }
        let d = env.open_store("d", StoreConfig::UseExisting, txn)?;
        assert_eq!(d.count(txn)?, 3);
        Ok(())
    })
    .unwrap();
}

fn gc_until_stable(env: &Environment) {
    for _ in 0..20 {
        env.gc().unwrap();
    }
}

#[test]
fn gc_reduces_files_and_keeps_data() {
    let tmp = tempfile::tempdir().unwrap();
    let env = Environment::open(tmp.path(), gc_config()).unwrap();
    churn(&env, 0..60);
    let before = xd_files(tmp.path()).len();
    assert!(before > 20, "only {before} files");
    gc_until_stable(&env);
    let after = xd_files(tmp.path()).len();
    assert!(after * 3 < before, "files {before} -> {after}");
    check(&env, 59);
    // More writes and GC on top of a collected log.
    churn(&env, 60..90);
    gc_until_stable(&env);
    check(&env, 89);
    env.close().unwrap();
    // Reopen: data intact.
    let env = Environment::open(tmp.path(), gc_config()).unwrap();
    check(&env, 89);
    env.close().unwrap();
}

#[test]
fn old_snapshot_delays_file_deletion() {
    let tmp = tempfile::tempdir().unwrap();
    let env = Environment::open(tmp.path(), gc_config()).unwrap();
    churn(&env, 0..40);
    let reader = env.begin_read_only_transaction().unwrap();
    let s = env
        .open_store("s", StoreConfig::UseExisting, &reader)
        .unwrap();
    let old_files = xd_files(tmp.path());
    churn(&env, 40..80);
    let before = xd_files(tmp.path()).len();
    gc_until_stable(&env);
    // Files were cleaned, but none the old reader can see was deleted.
    assert!(old_files.is_subset(&xd_files(tmp.path())));
    for k in 0..200u32 {
        assert_eq!(
            s.get(&reader, &k.to_be_bytes()).unwrap(),
            Some(value(39, k))
        );
    }
    drop(reader);
    gc_until_stable(&env);
    assert!(xd_files(tmp.path()).len() * 3 < before);
    check(&env, 79);
}

#[test]
fn suspended_gc_does_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let env = Environment::open(tmp.path(), gc_config()).unwrap();
    churn(&env, 0..40);
    let before = xd_files(tmp.path());
    env.suspend_gc();
    gc_until_stable(&env);
    assert_eq!(xd_files(tmp.path()), before);
    env.resume_gc();
    gc_until_stable(&env);
    assert!(xd_files(tmp.path()).len() < before.len());
}

#[test]
fn background_thread_collects() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = gc_config();
    cfg.gc_background_thread = true;
    cfg.gc_run_period_ms = 20;
    let env = Environment::open(tmp.path(), cfg).unwrap();
    churn(&env, 0..60);
    // The thread collects while the writes happen; without GC this scenario
    // leaves more than 20 files (see gc_reduces_files_and_keeps_data).
    let collected = |dir: &Path| {
        let f = xd_files(dir);
        !f.contains("00000000000.xd") && f.len() < 12
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    while !collected(tmp.path()) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        collected(tmp.path()),
        "background GC did not run: {:?}",
        xd_files(tmp.path())
    );
    check(&env, 59);
    env.close().unwrap();
}
