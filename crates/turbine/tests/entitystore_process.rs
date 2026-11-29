//! M5: multi-process tests. The child processes are this test binary run
//! again with an environment variable selecting their role.
//!
//! * kill-in-commit: a child commits in a loop and is killed with SIGKILL at
//!   a random moment; after reopening (recovery) the environment holds
//!   exactly a prefix of the commits.
//! * lock: a child holds an environment open; the parent gets `Locked`.
#![cfg(all(feature = "entitystore", unix))]

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use turbine::entitystore::{EnvConfig, Environment, Error, StoreConfig};

const SLOTS: u64 = 300;
const ROLE: &str = "XODUS_TEST_ROLE";
const DIR: &str = "XODUS_TEST_DIR";
const DURABLE: &str = "XODUS_TEST_DURABLE";

fn config(durable: bool) -> EnvConfig {
    let mut c = EnvConfig::default();
    c.log_file_size = 256 * 1024;
    c.durable_write = durable;
    c.gc_enabled = false;
    c
}

fn slot_key(s: u64) -> Vec<u8> {
    format!("slot-{s:03}").into_bytes()
}

/// Value of commit `i`: large enough to fill pages quickly.
fn value(i: u64) -> Vec<u8> {
    let mut v = i.to_be_bytes().to_vec();
    v.resize(200 + (i % 700) as usize, (i % 251) as u8);
    v
}

fn last_committed(env: &Environment) -> Option<u64> {
    env.compute_in_read_only_transaction(|txn| {
        if !env.store_exists("s", txn)? {
            return Ok(None);
        }
        let s = env.open_store("s", StoreConfig::UseExisting, txn)?;
        Ok(s.get(txn, b"last")?
            .map(|v| u64::from_be_bytes(v.try_into().unwrap())))
    })
    .unwrap()
}

/// Child role: commit forever, reporting each commit on stdout.
fn writer_child(dir: &Path, durable: bool) -> ! {
    let env = Environment::open(dir, config(durable)).unwrap();
    let mut i = last_committed(&env).map_or(0, |l| l + 1);
    loop {
        env.execute_in_transaction(|txn| {
            let s = env.open_store("s", StoreConfig::WithoutDuplicates, txn)?;
            s.put(txn, &slot_key(i % SLOTS), &value(i))?;
            s.put(txn, b"last", &i.to_be_bytes())?;
            Ok(())
        })
        .unwrap();
        println!("committed {i}");
        i += 1;
    }
}

/// Child role: hold the environment open until killed.
fn lock_child(dir: &Path) -> ! {
    let _env = Environment::open(dir, config(false)).unwrap();
    println!("locked");
    loop {
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// Entry point of the child roles; a no-op in a normal test run.
#[test]
fn child_entry() {
    let (Ok(role), Ok(dir)) = (std::env::var(ROLE), std::env::var(DIR)) else {
        return;
    };
    match role.as_str() {
        "writer" => writer_child(Path::new(&dir), std::env::var(DURABLE).is_ok()),
        "lock" => lock_child(Path::new(&dir)),
        other => panic!("unknown role {other}"),
    }
}

/// Commit number reported by a writer child; the harness may print
/// "test child_entry ... " in front of the first line.
fn committed(line: &str) -> Option<u64> {
    line.rsplit_once("committed ")
        .and_then(|(_, n)| n.parse().ok())
}

fn spawn_child(
    role: &str,
    dir: &Path,
    durable: bool,
) -> (std::process::Child, mpsc::Receiver<String>) {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", "child_entry", "--nocapture", "--test-threads=1"])
        .env(ROLE, role)
        .env(DIR, dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if durable {
        cmd.env(DURABLE, "1");
    }
    let mut child = cmd.spawn().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    (child, rx)
}

/// Checks that the store is exactly the state after commit `last`.
fn check_prefix(env: &Environment, last: Option<u64>) {
    env.compute_in_read_only_transaction(|txn| {
        let Some(l) = last else {
            if env.store_exists("s", txn)? {
                let s = env.open_store("s", StoreConfig::UseExisting, txn)?;
                assert_eq!(s.count(txn)?, 0);
            }
            return Ok(());
        };
        let s = env.open_store("s", StoreConfig::UseExisting, txn)?;
        let mut expected = 1; // "last"
        for slot in 0..SLOTS {
            // Latest commit <= l that wrote this slot.
            let latest = (slot <= l).then(|| l - (l - slot) % SLOTS);
            let got = s.get(txn, &slot_key(slot))?;
            match latest {
                Some(i) => {
                    expected += 1;
                    assert_eq!(got, Some(value(i)), "slot {slot} after commit {l}");
                }
                None => assert_eq!(got, None, "slot {slot} after commit {l}"),
            }
        }
        assert_eq!(s.count(txn)?, expected);
        Ok(())
    })
    .unwrap();
}

fn kill_in_commit(iterations: usize, durable: bool) {
    let tmp = tempfile::tempdir().unwrap();
    let mut seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64
        | 1;
    let mut acknowledged: Option<u64> = None;
    for round in 0..iterations {
        let (mut child, rx) = spawn_child("writer", tmp.path(), durable);
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let delay = Duration::from_millis(20 + seed % 180);
        let deadline = std::time::Instant::now() + delay;
        while let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) {
            match rx.recv_timeout(left) {
                Ok(line) => {
                    if let Some(i) = committed(&line) {
                        acknowledged = Some(i);
                    }
                }
                Err(_) => break,
            }
        }
        child.kill().unwrap(); // SIGKILL
        child.wait().unwrap();
        while let Ok(line) = rx.try_recv() {
            if let Some(i) = committed(&line) {
                acknowledged = Some(i);
            }
        }
        // Reopening recovers; the state must be a commit prefix.
        let env = Environment::open(tmp.path(), config(durable)).unwrap();
        let last = last_committed(&env);
        if durable {
            assert!(
                last >= acknowledged,
                "round {round}: durable commit {acknowledged:?} lost (have {last:?})"
            );
        }
        check_prefix(&env, last);
        env.close().unwrap();
        acknowledged = last;
    }
}

#[test]
fn kill_in_commit_quick() {
    kill_in_commit(5, false);
    kill_in_commit(5, true);
}

/// The full test of the spec (≥ 200 kills); run in the nightly job with
/// `cargo test --features entitystore --test entitystore_process -- --ignored`.
#[test]
#[ignore = "long-running; nightly"]
fn kill_in_commit_200() {
    kill_in_commit(100, false);
    kill_in_commit(100, true);
}

#[test]
fn lock_is_exclusive_between_processes() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut child, rx) = spawn_child("lock", tmp.path(), false);
    // Skip the test harness' own output.
    while !rx
        .recv_timeout(Duration::from_secs(30))
        .unwrap()
        .ends_with("locked")
    {}
    let err = Environment::open(tmp.path(), config(false)).unwrap_err();
    assert!(matches!(err, Error::Locked(_)), "{err}");
    child.kill().unwrap();
    child.wait().unwrap();
    // The kernel released the lock with the process.
    Environment::open(tmp.path(), config(false))
        .unwrap()
        .close()
        .unwrap();
}
