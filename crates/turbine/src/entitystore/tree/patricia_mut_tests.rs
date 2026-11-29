//! Model-based tests of Patricia mutation (with and without duplicates),
//! including save/reload cycles and mutation of Java-written trees.

use super::patricia::PatriciaMut;
use super::{Tree, TreeKind};
use crate::entitystore::config::EnvConfig;
use crate::entitystore::logfile::{LogReader, LogWriter};
use pretty_assertions::assert_eq;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

type Model = BTreeMap<Vec<u8>, BTreeSet<Vec<u8>>>;

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

/// Keys with shared prefixes, `00`/`01` bytes (escaping) and the empty key.
fn key(rng: &mut Rng) -> Vec<u8> {
    let alphabet = [0u8, 1, 2, b'a', b'b', b'd', b'r', 0xff];
    let len = rng.below(7) as usize;
    (0..len)
        .map(|_| alphabet[rng.below(alphabet.len() as u64) as usize])
        .collect()
}

fn pairs(model: &Model) -> Vec<(Vec<u8>, Vec<u8>)> {
    model
        .iter()
        .flat_map(|(k, vs)| vs.iter().map(move |v| (k.clone(), v.clone())))
        .collect()
}

fn tree_pairs(log: &LogReader, t: &PatriciaMut, duplicates: bool) -> Vec<(Vec<u8>, Vec<u8>)> {
    let kind = TreeKind {
        duplicates,
        prefixing: true,
    };
    let view = Tree::from_patricia(log, kind, t);
    let mut out = Vec::new();
    let mut c = view.cursor();
    while c.next().unwrap() {
        out.push((c.key().to_vec(), c.value().to_vec()));
    }
    let mut back = Vec::new();
    let mut c = view.cursor();
    while c.prev().unwrap() {
        back.push((c.key().to_vec(), c.value().to_vec()));
    }
    back.reverse();
    assert_eq!(back, out, "prev disagrees with next");
    // Every pair is found by an exact seek.
    for (k, v) in &out {
        let mut c = view.cursor();
        assert!(c.seek_both(k, v).unwrap(), "seek_both {k:?} {v:?}");
    }
    out
}

fn check(log: &LogReader, t: &PatriciaMut, model: &Model, duplicates: bool) {
    super::patricia::check_invariants(log, t).unwrap();
    assert_eq!(tree_pairs(log, t, duplicates), pairs(model));
    assert_eq!(t.size, pairs(model).len() as u64);
}

fn churn(
    log: &LogReader,
    t: &mut PatriciaMut,
    model: &mut Model,
    rng: &mut Rng,
    duplicates: bool,
    ops: usize,
) {
    for _ in 0..ops {
        let k = key(rng);
        let v = vec![rng.below(4) as u8, 1, 0];
        match rng.below(10) {
            0..=5 => {
                if duplicates {
                    t.put_dup(log, &k, &v).unwrap();
                    model.entry(k).or_default().insert(v);
                } else {
                    t.put(log, &k, &v).unwrap();
                    model.insert(k, BTreeSet::from([v]));
                }
            }
            6..=7 => {
                let n = if duplicates {
                    t.delete_dup(log, &k, None).unwrap()
                } else {
                    u64::from(t.delete(log, &k).unwrap())
                };
                assert_eq!(n, model.remove(&k).map_or(0, |s| s.len() as u64));
            }
            _ if duplicates => {
                let n = t.delete_dup(log, &k, Some(&v)).unwrap();
                let removed = model.get_mut(&k).is_some_and(|s| s.remove(&v));
                if model.get(&k).is_some_and(BTreeSet::is_empty) {
                    model.remove(&k);
                }
                assert_eq!(n, u64::from(removed));
            }
            _ => {}
        }
    }
}

fn run_model(duplicates: bool, seed: u64) {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = EnvConfig {
        log_file_size: 128 * 1024,
        ..EnvConfig::default()
    };
    let log = LogReader::open(tmp.path(), &cfg).unwrap();
    let mut w = LogWriter::open(&log, &cfg).unwrap();
    let mut t = PatriciaMut::empty();
    let mut model = Model::new();
    let mut rng = Rng(seed);
    for _ in 0..8 {
        churn(&log, &mut t, &mut model, &mut rng, duplicates, 800);
        check(&log, &t, &model, duplicates);
        let root = t.save(&log, &mut w, 9).unwrap();
        w.flush(&log).unwrap();
        let reloaded = PatriciaMut::from_root(&log, root).unwrap();
        assert!(reloaded.is_unmodified());
        check(&log, &reloaded, &model, duplicates);
        t = reloaded;
    }
}

#[test]
fn patricia_matches_model() {
    run_model(false, 21);
}

#[test]
fn patricia_with_duplicates_matches_model() {
    run_model(true, 22);
}

fn copy_fixture(name: &str) -> tempfile::TempDir {
    let src = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/entitystore/env")
        .join(name);
    let tmp = tempfile::tempdir().unwrap();
    for e in std::fs::read_dir(src).unwrap() {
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

fn mutate_java(scenario: &str, store: &str, duplicates: bool, seed: u64) {
    use crate::entitystore::env::meta::{DatabaseRoot, MetaTree};
    let tmp = copy_fixture(scenario);
    let cfg = EnvConfig::default();
    let log = LogReader::open(tmp.path(), &cfg).unwrap();
    let root = DatabaseRoot::read(&log, log.metadata().unwrap().root_address as u64).unwrap();
    let meta = MetaTree::open(&log, &root).unwrap();
    let s = meta.store(store).unwrap().unwrap();
    let addr = meta.root_address(s.structure_id).unwrap().unwrap();
    let mut t = PatriciaMut::from_root(&log, addr).unwrap();
    let mut model = Model::new();
    for (k, v) in tree_pairs(&log, &t, duplicates) {
        model.entry(k).or_default().insert(v);
    }
    let mut rng = Rng(seed);
    // Also delete existing Java keys so that v2 nodes get rewritten.
    let existing: Vec<Vec<u8>> = model.keys().cloned().collect();
    for k in existing.iter().step_by(3) {
        let n = if duplicates {
            t.delete_dup(&log, k, None).unwrap()
        } else {
            u64::from(t.delete(&log, k).unwrap())
        };
        assert_eq!(n, model.remove(k).map_or(0, |s| s.len() as u64));
    }
    churn(&log, &mut t, &mut model, &mut rng, duplicates, 1500);
    check(&log, &t, &model, duplicates);
    let mut w = LogWriter::open(&log, &cfg).unwrap();
    let root = t.save(&log, &mut w, s.structure_id).unwrap();
    w.close(&log).unwrap();
    let reread = PatriciaMut::from_root(&log, root).unwrap();
    check(&log, &reread, &model, duplicates);
}

#[test]
fn mutate_java_patricia_v1() {
    mutate_java("patricia", "patricia", false, 31);
}

#[test]
fn mutate_java_patricia_v2() {
    mutate_java("patricia-v2", "patricia", false, 32);
}

#[test]
fn mutate_java_patricia_sparse() {
    mutate_java("patricia-sparse", "patricia", false, 33);
}

#[test]
fn mutate_java_patricia_with_duplicates() {
    mutate_java("patricia-dups", "pdups", true, 34);
}
