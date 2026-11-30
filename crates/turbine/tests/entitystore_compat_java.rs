//! M5-M8: Rust -> Java compatibility, checked by the real Xodus through
//! `tools/xodus-fixtures` (needs a JDK; feature `entitystore-java-compat`).
//!
//! Run with `cargo test -p turbine --features entitystore-java-compat --test entitystore_compat_java`.
#![cfg(feature = "entitystore-java-compat")]

use pretty_assertions::assert_eq;
use std::fmt::Write as _;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::OnceLock;
use turbine::entitystore::codec::{encode_i32, write_string};
use turbine::entitystore::{EnvConfig, Environment, Error, StoreConfig};

#[path = "common/entitystore_entity.rs"]
mod common;
#[path = "common/entitystore_query.rs"]
mod query;

fn tools_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/xodus-fixtures")
}

/// `(launcher, JAVA_HOME)` of the fixtures tool, built once per test run.
fn java_tool() -> &'static (PathBuf, String) {
    static TOOL: OnceLock<(PathBuf, String)> = OnceLock::new();
    TOOL.get_or_init(|| {
        let dir = tools_dir();
        let gradlew = dir.join("gradlew");
        let st = Command::new(&gradlew)
            .args(["-q", "installDist"])
            .current_dir(&dir)
            .status()
            .expect("run gradlew installDist");
        assert!(st.success(), "gradlew installDist failed");
        let out = Command::new(&gradlew)
            .args(["-q", "printJavaHome"])
            .current_dir(&dir)
            .output()
            .unwrap();
        let home = String::from_utf8(out.stdout).unwrap().trim().to_owned();
        (
            dir.join("build/install/xodus-fixtures/bin/xodus-fixtures"),
            home,
        )
    })
}

fn java(args: &[&str]) -> Command {
    let (bin, home) = java_tool();
    let mut c = Command::new(bin);
    c.args(args).env("JAVA_HOME", home);
    c
}

fn java_ok(args: &[&str]) -> String {
    let Output {
        status,
        stdout,
        stderr,
    } = java(args).output().unwrap();
    assert!(
        status.success(),
        "java {args:?} failed:\n{}",
        String::from_utf8_lossy(&stderr)
    );
    String::from_utf8(stdout).unwrap()
}

fn hex(b: &[u8]) -> String {
    if b.len() > 64 {
        return format!("#{}:{:016x}", b.len(), xxhash_rust::xxh64::xxh64(b, 0));
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The `dump` text format of the fixtures tool.
fn rust_dump(dir: &Path) -> String {
    let mut cfg = EnvConfig::default();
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

fn str_val(s: &str) -> Vec<u8> {
    let mut v = Vec::new();
    write_string(&mut v, Some(s));
    v
}

/// An environment with every tree shape, deletions, big values and
/// several files, written by Rust in several transactions.
fn write_rich_env(dir: &Path) {
    let mut cfg = EnvConfig::default();
    cfg.log_file_size = 256 * 1024;
    let env = Environment::open(dir, cfg).unwrap();
    for round in 0..4i32 {
        env.execute_in_transaction(|txn| {
            let bt = env.open_store("btree", StoreConfig::WithoutDuplicates, txn)?;
            let dups = env.open_store("dups", StoreConfig::WithDuplicates, txn)?;
            let pat =
                env.open_store("patricia", StoreConfig::WithoutDuplicatesWithPrefixing, txn)?;
            let pdups = env.open_store("pdups", StoreConfig::WithDuplicatesWithPrefixing, txn)?;
            for i in 0..3000 {
                let k = encode_i32(i * 7 % 5000 + round);
                bt.put(txn, &k, &str_val(&format!("v{round}-{i}")))?;
                if i % 3 == 0 {
                    dups.put(txn, &encode_i32(i % 40), &encode_i32(i + round))?;
                }
                if i % 5 == 0 {
                    let key = format!("drone/{}/{}", i % 17, i);
                    pat.put(txn, &str_val(&key), &encode_i32(i))?;
                    pdups.put(
                        txn,
                        &str_val(&format!("m{}", i % 9)),
                        &[0, 1, (i % 7) as u8],
                    )?;
                }
            }
            for i in (0..5000).step_by(11) {
                bt.delete(txn, &encode_i32(i))?;
            }
            dups.delete_pair(txn, &encode_i32(3), &encode_i32(3 + round))?;
            pat.delete(txn, &str_val(&format!("drone/{}/{}", 5, 5 * 17 + 5)))?;
            let big = env.open_store("big", StoreConfig::WithoutDuplicates, txn)?;
            big.put(
                txn,
                &encode_i32(round),
                &vec![round as u8; 70_000 + round as usize],
            )?;
            Ok(())
        })
        .unwrap();
    }
    env.execute_in_transaction(|txn| {
        env.open_store("gone", StoreConfig::WithoutDuplicates, txn)?
            .put(txn, b"k", b"v")?;
        Ok(())
    })
    .unwrap();
    env.execute_in_transaction(|txn| env.remove_store("gone", txn))
        .unwrap();
    env.close().unwrap();
}

#[test]
fn java_reads_rust_environment() {
    let tmp = tempfile::tempdir().unwrap();
    write_rich_env(tmp.path());
    let ours = rust_dump(tmp.path());
    assert!(ours.lines().count() > 3000, "suspiciously small dump");
    let java = java_ok(&["verify", tmp.path().to_str().unwrap()]);
    assert_eq!(java, ours);
}

#[test]
fn java_appends_to_rust_environment_and_rust_reads_it() {
    let tmp = tempfile::tempdir().unwrap();
    write_rich_env(tmp.path());
    let before = rust_dump(tmp.path());
    assert_eq!(
        java_ok(&["append", tmp.path().to_str().unwrap()]).trim(),
        "appended"
    );
    // Rust (writable: metadata protocol after a Java close) sees both.
    let env = Environment::open(tmp.path(), EnvConfig::default()).unwrap();
    env.compute_in_read_only_transaction(|txn| {
        let s = env.open_store("java", StoreConfig::UseExisting, txn)?;
        assert_eq!(s.get(txn, &str_val("written-by"))?, Some(str_val("java")));
        assert_eq!(s.count(txn)?, 101);
        Ok(())
    })
    .unwrap();
    env.close().unwrap();
    let after = rust_dump(tmp.path());
    assert!(after.starts_with(&before[..before.find("store java").unwrap_or(0)]));
    // And Java still reads everything after Rust reopened and closed it.
    assert_eq!(java_ok(&["verify", tmp.path().to_str().unwrap()]), after);
}

/// Dump of an open environment (same format as [`rust_dump`]).
fn dump_open(env: &Environment) -> String {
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

/// Java recovers a Rust environment that was never closed: it validates
/// the hash-code records and page footers written by Rust. Because of
/// Java's off-by-one in `findValidPagePart` (errata 13) it may keep one
/// durable commit less than Rust would.
#[test]
fn java_recovers_crashed_rust_environment() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = EnvConfig::default();
    cfg.durable_write = true;
    let env = Environment::open(tmp.path(), cfg).unwrap();
    let mut dumps = Vec::new();
    for round in 0..6i32 {
        env.execute_in_transaction(|txn| {
            let s = env.open_store("s", StoreConfig::WithDuplicates, txn)?;
            for i in 0..(50 + round * 37) {
                s.put(txn, &encode_i32(i % 23), &encode_i32(round * 1000 + i))?;
            }
            Ok(())
        })
        .unwrap();
        dumps.push(dump_open(&env));
    }
    // "Crash": the environment is never closed (its lock stays held by this
    // process; Java works on a copy without xd.lck).
    std::mem::forget(env);
    let java = java_ok(&["verify", tmp.path().to_str().unwrap()]);
    let last = dumps.len() - 1;
    if java == dumps[last] {
        eprintln!("Java recovered all {} commits", last + 1);
    } else {
        assert_eq!(
            java,
            dumps[last - 1],
            "Java recovered neither the last nor the previous commit"
        );
        eprintln!("Java dropped the last durable commit (errata 13)");
    }
}

/// M6: Java opens an environment collected by the Rust GC, reuses the
/// utilization profile (no recomputation from scratch) and reads the same data.
#[test]
fn java_reuses_profile_after_rust_gc() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = EnvConfig::default();
    cfg.log_file_size = 128 * 1024;
    cfg.gc_background_thread = false;
    cfg.gc_files_deletion_delay_ms = 0;
    let env = Environment::open(tmp.path(), cfg).unwrap();
    for round in 0..60u32 {
        env.execute_in_transaction(|txn| {
            let s = env.open_store("s", StoreConfig::WithoutDuplicates, txn)?;
            let p = env.open_store("p", StoreConfig::WithDuplicatesWithPrefixing, txn)?;
            for k in 0..200u32 {
                let mut v = round.to_be_bytes().to_vec();
                v.resize(300, k as u8);
                s.put(txn, &k.to_be_bytes(), &v)?;
            }
            p.put(
                txn,
                &str_val(&format!("k{}", round % 7)),
                &round.to_be_bytes(),
            )?;
            Ok(())
        })
        .unwrap();
    }
    for _ in 0..20 {
        env.gc().unwrap();
    }
    let ours = dump_open(&env);
    env.close().unwrap();
    assert!(
        !tmp.path().join("00000000000.xd").exists(),
        "the Rust GC did not delete the first file"
    );
    let out = java(&["verify-gc", tmp.path().to_str().unwrap()])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(
        !stderr.contains("ComputeUtilizationFromScratch"),
        "Java recomputed the utilization profile:\n{stderr}"
    );
    assert_eq!(String::from_utf8(out.stdout).unwrap(), ours);
}

/// Control for the test above: without a saved profile Java does log the
/// recomputation, so the absence of that line there is meaningful.
#[test]
fn java_recomputes_missing_profile() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = EnvConfig::default();
    cfg.log_file_size = 128 * 1024;
    cfg.gc_enabled = false;
    let env = Environment::open(tmp.path(), cfg).unwrap();
    env.execute_in_transaction(|txn| {
        let s = env.open_store("s", StoreConfig::WithoutDuplicates, txn)?;
        for k in 0..1000u32 {
            s.put(txn, &k.to_be_bytes(), &[7u8; 300])?;
        }
        Ok(())
    })
    .unwrap();
    env.close().unwrap();
    let out = java(&["verify-gc", tmp.path().to_str().unwrap()])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(stderr.contains("ComputeUtilizationFromScratch"), "{stderr}");
}

#[test]
fn rust_lock_excludes_java() {
    let tmp = tempfile::tempdir().unwrap();
    let env = Environment::open(tmp.path(), EnvConfig::default()).unwrap();
    let out = java(&["try-open", tmp.path().to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    env.close().unwrap();
    assert_eq!(
        java_ok(&["try-open", tmp.path().to_str().unwrap()]).trim(),
        "opened"
    );
}

#[test]
fn java_lock_excludes_rust() {
    let tmp = tempfile::tempdir().unwrap();
    let mut child = java(&["lock-hold", tmp.path().to_str().unwrap()])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    while lines.next().unwrap().unwrap() != "locked" {}
    let err = Environment::open(tmp.path(), EnvConfig::default()).unwrap_err();
    assert!(matches!(err, Error::Locked(_)), "{err}");
    child.kill().unwrap();
    child.wait().unwrap();
    // Java was killed without closing: Rust recovers and opens.
    Environment::open(tmp.path(), EnvConfig::default())
        .unwrap()
        .close()
        .unwrap();
}

/// M7: Java's `PersistentEntityStore` reads a store written by Rust (the
/// replay of the Java `entity` scenario) with the same result as the Java
/// original, opening it read-write (Java's init and refactoring checks run).
#[test]
fn java_reads_rust_entity_store() {
    let tmp = tempfile::tempdir().unwrap();
    common::replay_entity_scenario(tmp.path());
    let out = java(&["verify-entity", tmp.path().to_str().unwrap()])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    let expected = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/entitystore/entity.entities.txt"),
    )
    .unwrap();
    assert_eq!(String::from_utf8(out.stdout).unwrap(), expected);
}

/// File blobs with handles ≥ 256 live in sub-directories; Java finds them.
#[test]
fn java_reads_rust_blob_vault_layout() {
    use turbine::entitystore::PersistentEntityStore;
    let tmp = tempfile::tempdir().unwrap();
    let store =
        PersistentEntityStore::open(tmp.path(), common::STORE_NAME, common::config(false)).unwrap();
    store
        .write(|tx| {
            for i in 0..300usize {
                let e = tx.new_entity("Chunk")?;
                e.set_blob("data", &common::blob_bytes(10_001 + i, i))?;
            }
            Ok(())
        })
        .unwrap();
    let ours = store.read(common::dump_txn).unwrap();
    store.close().unwrap();
    assert!(tmp.path().join("blobs/1/2b.blob").exists()); // handle 0x12b = 299
    assert_eq!(
        java_ok(&["dump-entities", tmp.path().to_str().unwrap()]),
        ours
    );
}

/// M8: Java runs the query set on the Rust replay of the `query` scenario
/// with the same results as Rust (and as on the Java original).
#[test]
fn java_runs_queries_on_rust_store() {
    let tmp = tempfile::tempdir().unwrap();
    query::replay_query_scenario(tmp.path());
    let queries =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/entitystore/queries.txt");
    let java_results = java_ok(&[
        "run-queries",
        tmp.path().to_str().unwrap(),
        queries.to_str().unwrap(),
    ]);
    assert_eq!(java_results, query::run_queries(tmp.path()));
    let expected = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/entitystore/query.results.txt"),
    )
    .unwrap();
    assert_eq!(java_results, expected);
}

/// M8: Java opening a store written by Rust runs no refactoring: its open
/// and close leave every store unchanged (each refactoring Java applies
/// writes at least its "applied" marker into the internal settings).
#[test]
fn java_runs_no_refactoring_on_rust_stores() {
    use turbine::entitystore::PersistentEntityStore;
    // A store that Rust only created.
    let fresh = tempfile::tempdir().unwrap();
    PersistentEntityStore::open(fresh.path(), common::STORE_NAME, common::config(false))
        .unwrap()
        .close()
        .unwrap();
    // Stores with data: the M7 and M8 scenarios.
    let entity = tempfile::tempdir().unwrap();
    common::replay_entity_scenario(entity.path());
    let queries = tempfile::tempdir().unwrap();
    query::replay_query_scenario(queries.path());
    for dir in [fresh.path(), entity.path(), queries.path()] {
        assert_eq!(
            java_ok(&["verify-no-refactoring", dir.to_str().unwrap()]),
            "unchanged\n",
            "{}",
            dir.display()
        );
    }
}

/// Control for the test above: without one of the settings Java writes into
/// a new store, Java runs that refactoring and the check notices it.
#[test]
fn java_refactoring_check_detects_a_missing_marker() {
    use turbine::entitystore::PersistentEntityStore;
    let tmp = tempfile::tempdir().unwrap();
    common::replay_entity_scenario(tmp.path());
    let env = Environment::open(tmp.path(), common::config(false).env).unwrap();
    env.execute_in_transaction(|txn| {
        let settings = env.open_store(
            &format!("{}.----internal.settings----", common::STORE_NAME),
            StoreConfig::UseExisting,
            txn,
        )?;
        let mut key = Vec::new();
        write_string(&mut key, Some("refactorMakeLinkTablesConsistent() applied"));
        assert!(settings.delete(txn, &key)?);
        Ok(())
    })
    .unwrap();
    env.close().unwrap();
    let out = java(&["verify-no-refactoring", tmp.path().to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    // The marker is written back (keys are printed in hex) and the
    // refactoring removes the links to entities deleted by the scenario.
    assert!(stderr.contains("changed it"), "{stderr}");
    assert!(
        stderr.contains("+ store persistentEntityStore.----internal.settings----"),
        "{stderr}"
    );
    assert!(
        stderr.contains("Refactoring making links' tables consistent"),
        "{stderr}"
    );
    // Rust still opens the store.
    PersistentEntityStore::open(tmp.path(), common::STORE_NAME, common::config(true))
        .unwrap()
        .close()
        .unwrap();
}
