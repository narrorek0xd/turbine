//! Model-based tests of BTree mutation: random puts and deletes are applied
//! to a `BTreeMut` and to a `BTreeMap` model, compared through the read view
//! (in memory), then saved to a real log, re-read and mutated further. Also
//! starts from Java-written fixtures.

use super::btree::{BTreeMut, Policy};
use super::{Tree, TreeKind};
use crate::entitystore::config::EnvConfig;
use crate::entitystore::logfile::{LogReader, LogWriter};
use pretty_assertions::assert_eq;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

type Model = BTreeMap<Vec<u8>, BTreeSet<Vec<u8>>>;

fn pairs(model: &Model) -> Vec<(Vec<u8>, Vec<u8>)> {
    model
        .iter()
        .flat_map(|(k, vs)| vs.iter().map(move |v| (k.clone(), v.clone())))
        .collect()
}

fn tree_pairs(log: &LogReader, t: &BTreeMut) -> Vec<(Vec<u8>, Vec<u8>)> {
    let kind = TreeKind {
        duplicates: t.duplicates,
        prefixing: false,
    };
    let view = Tree::from_btree(log, kind, t);
    let mut c = view.cursor();
    let mut out = Vec::new();
    while c.next().unwrap() {
        out.push((c.key().to_vec(), c.value().to_vec()));
    }
    // Backwards must agree.
    let mut back = Vec::new();
    let mut c = view.cursor();
    while c.prev().unwrap() {
        back.push((c.key().to_vec(), c.value().to_vec()));
    }
    back.reverse();
    assert_eq!(back, out, "prev disagrees with next");
    out
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn key(n: u64) -> Vec<u8> {
    // Variable-length keys with shared prefixes.
    let mut k = (n as u32).to_be_bytes().to_vec();
    k.truncate(1 + (n % 4) as usize);
    k.extend(std::iter::repeat_n(b'x', (n % 3) as usize));
    k
}

/// Applies `ops` random operations to the tree and the model.
fn churn(
    log: &LogReader,
    t: &mut BTreeMut,
    model: &mut Model,
    rng: &mut Rng,
    ops: usize,
    key_space: u64,
) {
    for _ in 0..ops {
        let k = key(rng.below(key_space));
        match rng.below(10) {
            0..=5 => {
                let v = rng
                    .below(if t.duplicates { 12 } else { 1000 })
                    .to_be_bytes()
                    .to_vec();
                t.put(log, &k, &v).unwrap();
                let set = model.entry(k).or_default();
                if !t.duplicates {
                    set.clear();
                }
                set.insert(v);
            }
            6..=7 => {
                let n = t.delete(log, &k, None).unwrap();
                let expected = model.remove(&k).map_or(0, |s| s.len() as u64);
                assert_eq!(n, expected);
            }
            _ => {
                let v = rng.below(12).to_be_bytes().to_vec();
                let n = t.delete(log, &k, Some(&v)).unwrap();
                let removed = model.get_mut(&k).is_some_and(|s| s.remove(&v));
                if model.get(&k).is_some_and(BTreeSet::is_empty) {
                    model.remove(&k);
                }
                assert_eq!(n, u64::from(removed));
            }
        }
    }
}

fn check(log: &LogReader, t: &BTreeMut, model: &Model) {
    assert_eq!(tree_pairs(log, t), pairs(model));
    assert_eq!(t.size, pairs(model).len() as u64);
}

fn run_model(duplicates: bool, policy: Policy, file_size: u64, seed: u64) {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = EnvConfig {
        log_file_size: file_size,
        ..EnvConfig::default()
    };
    let log = LogReader::open(tmp.path(), &cfg).unwrap();
    let mut w = LogWriter::open(&log, &cfg).unwrap();
    let mut t = BTreeMut::empty(duplicates, policy);
    let mut model = Model::new();
    let mut rng = Rng(seed);
    for _round in 0..6 {
        churn(&log, &mut t, &mut model, &mut rng, 1500, 600);
        check(&log, &t, &model);
        // Save, then continue from the saved (immutable) tree.
        let root = t.save(&log, &mut w, 5).unwrap();
        w.flush(&log).unwrap();
        let mut reloaded = BTreeMut::from_root(&log, root, duplicates, policy).unwrap();
        check(&log, &reloaded, &model);
        assert!(reloaded.is_unmodified());
        churn(&log, &mut reloaded, &mut model, &mut rng, 300, 600);
        check(&log, &reloaded, &model);
        t = reloaded;
    }
}

#[test]
fn btree_without_duplicates_matches_model() {
    run_model(
        false,
        Policy {
            max: 128,
            dup_max: 8,
        },
        8 << 20,
        1,
    );
}

#[test]
fn btree_without_duplicates_small_pages_many_files() {
    // Tiny pages force deep trees, splits and merges; small files force
    // records and PRESERVE pages across file boundaries.
    run_model(false, Policy { max: 4, dup_max: 3 }, 128 * 1024, 2);
}

#[test]
fn btree_with_duplicates_matches_model() {
    run_model(
        true,
        Policy {
            max: 128,
            dup_max: 8,
        },
        8 << 20,
        3,
    );
}

#[test]
fn btree_with_duplicates_small_pages_many_files() {
    run_model(true, Policy { max: 5, dup_max: 3 }, 128 * 1024, 4);
}

fn fixture(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/entitystore/env")
        .join(name)
}

/// Copies a Java fixture into a temp dir (so it can be appended to).
fn copy_fixture(name: &str) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    for e in std::fs::read_dir(fixture(name)).unwrap() {
        let e = e.unwrap();
        let dst = tmp.path().join(e.file_name());
        std::fs::copy(e.path(), &dst).unwrap();
        let mut p = std::fs::metadata(&dst).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        p.set_readonly(false);
        std::fs::set_permissions(&dst, p).unwrap();
    }
    tmp
}

/// Mutating trees written by Java, then reading the saved result back.
fn mutate_java_tree(scenario: &str, store: &str, duplicates: bool, seed: u64) {
    use crate::entitystore::env::meta::{DatabaseRoot, MetaTree};
    let tmp = copy_fixture(scenario);
    let cfg = EnvConfig::default();
    let log = LogReader::open(tmp.path(), &cfg).unwrap();
    let root = DatabaseRoot::read(&log, log.metadata().unwrap().root_address as u64).unwrap();
    let meta = MetaTree::open(&log, &root).unwrap();
    let s = meta.store(store).unwrap().unwrap();
    let addr = meta.root_address(s.structure_id).unwrap().unwrap();
    let policy = Policy {
        max: 128,
        dup_max: 8,
    };
    let mut t = BTreeMut::from_root(&log, addr, duplicates, policy).unwrap();
    let mut model = Model::new();
    for (k, v) in tree_pairs(&log, &t) {
        model.entry(k).or_default().insert(v);
    }
    let mut w = LogWriter::open(&log, &cfg).unwrap();
    let mut rng = Rng(seed);
    // Keys of the Java fixtures are 4-byte ints; overlap them.
    for _ in 0..2000u64 {
        let k = (rng.below(12_000) as i32 ^ i32::MIN).to_be_bytes().to_vec();
        if rng.below(3) == 0 {
            let n = t.delete(&log, &k, None).unwrap();
            assert_eq!(n, model.remove(&k).map_or(0, |s| s.len() as u64));
        } else {
            let v = rng.below(5).to_be_bytes().to_vec();
            t.put(&log, &k, &v).unwrap();
            let set = model.entry(k).or_default();
            if !duplicates {
                set.clear();
            }
            set.insert(v);
        }
    }
    check(&log, &t, &model);
    let root = t.save(&log, &mut w, s.structure_id).unwrap();
    w.close(&log).unwrap();
    let reread = BTreeMut::from_root(&log, root, duplicates, policy).unwrap();
    check(&log, &reread, &model);
}

#[test]
fn mutate_java_btree() {
    mutate_java_tree("btree-10000", "btree", false, 11);
}

#[test]
fn mutate_java_btree_with_duplicates() {
    mutate_java_tree("btree-dups", "dups", true, 12);
}
