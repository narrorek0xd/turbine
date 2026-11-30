//! M3 compatibility tests: every store of every closed Java fixture is
//! dumped through the Rust trees and compared with the Java `dump` output
//! (`tests/fixtures/entitystore/env/<scenario>.dump.txt`). Cursor semantics
//! (backwards iteration, seeks, duplicates navigation) are checked on the
//! same stores. Lives in `env` because locating trees needs the MetaTree.

use super::meta::{DatabaseRoot, MetaTree, StoreMeta};
use crate::entitystore::config::EnvConfig;
use crate::entitystore::logfile::LogReader;
use crate::entitystore::tree::Tree;
use pretty_assertions::assert_eq;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn fixture(scenario: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/entitystore/env")
        .join(scenario)
}

/// Same rendering as `tools/xodus-fixtures dump`.
fn hex(b: &[u8]) -> String {
    if b.len() > 64 {
        return format!("#{}:{:016x}", b.len(), xxhash_rust::xxh64::xxh64(b, 0));
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn open(scenario: &str) -> LogReader {
    LogReader::open(&fixture(scenario), &EnvConfig::default()).unwrap()
}

fn with_meta<T>(log: &LogReader, f: impl FnOnce(&MetaTree<'_>) -> T) -> T {
    let root = log.metadata().unwrap().root_address;
    let root = DatabaseRoot::read(log, u64::try_from(root).unwrap()).unwrap();
    f(&MetaTree::open(log, &root).unwrap())
}

fn rust_dump(scenario: &str) -> String {
    let log = open(scenario);
    with_meta(&log, |meta| {
        let mut names = meta.user_store_names().unwrap();
        names.sort();
        let stores = meta.stores().unwrap();
        let mut out = String::new();
        for name in names {
            let s = stores.iter().find(|s| s.name == name).unwrap();
            let tree =
                Tree::open(&log, s.kind, meta.root_address(s.structure_id).unwrap()).unwrap();
            writeln!(
                out,
                "store {name} duplicates={} prefixing={} count={}",
                s.kind.duplicates,
                s.kind.prefixing,
                tree.size()
            )
            .unwrap();
            let mut c = tree.cursor();
            while c.next().unwrap() {
                writeln!(out, "  {} {}", hex(c.key()), hex(c.value())).unwrap();
            }
        }
        out
    })
}

macro_rules! stores_match_java {
    ($($name:ident => $scenario:literal),* $(,)?) => {$(
        #[test]
        fn $name() {
            let java = std::fs::read_to_string(
                fixture($scenario).with_extension("dump.txt"),
            )
            .unwrap();
            assert_eq!(rust_dump($scenario), java);
        }
    )*};
}

stores_match_java! {
    dump_empty => "empty",
    dump_btree_1 => "btree-1",
    dump_btree_127 => "btree-127",
    dump_btree_128 => "btree-128",
    dump_btree_129 => "btree-129",
    dump_btree_10000 => "btree-10000",
    dump_btree_dups => "btree-dups",
    dump_patricia => "patricia",
    dump_patricia_v2 => "patricia-v2",
    dump_patricia_sparse => "patricia-sparse",
    dump_patricia_dups => "patricia-dups",
    dump_big_records => "big-records",
    dump_multi_file => "multi-file",
}

type Pair = (Vec<u8>, Vec<u8>);

fn all_pairs(tree: &Tree<'_>) -> Vec<Pair> {
    let mut c = tree.cursor();
    let mut v = Vec::new();
    while c.next().unwrap() {
        v.push((c.key().to_vec(), c.value().to_vec()));
    }
    v
}

/// Cursor semantics on one store, checked against the forward listing.
fn check_cursor_semantics(tree: &Tree<'_>, store: &StoreMeta) {
    let pairs = all_pairs(tree);
    let ctx = &store.name;
    assert!(pairs.windows(2).all(|w| w[0] < w[1]), "{ctx}: not sorted");
    assert_eq!(pairs.len() as u64, tree.size(), "{ctx}: size");

    // Backwards iteration is the exact reverse.
    let mut c = tree.cursor();
    let mut back = Vec::new();
    while c.prev().unwrap() {
        back.push((c.key().to_vec(), c.value().to_vec()));
    }
    back.reverse();
    assert_eq!(back, pairs, "{ctx}: prev");

    let mut keys: Vec<&Vec<u8>> = pairs.iter().map(|p| &p.0).collect();
    keys.dedup();

    for (i, (k, v)) in pairs.iter().enumerate() {
        // Exact pair.
        let mut c = tree.cursor();
        assert!(c.seek_both(k, v).unwrap(), "{ctx}: seek_both #{i}");
        assert_eq!((c.key(), c.value()), (k.as_slice(), v.as_slice()));
        // Continuing from a seek yields the rest of the listing.
        if let Some(next) = pairs.get(i + 1) {
            assert!(c.next().unwrap());
            assert_eq!((c.key(), c.value()), (next.0.as_slice(), next.1.as_slice()));
        } else {
            assert!(!c.next().unwrap());
            assert_eq!((c.key(), c.value()), (k.as_slice(), v.as_slice()));
        }
        // A value just above `v` finds the next value of the same key, if any.
        let mut bigger = v.clone();
        bigger.push(0);
        let mut c = tree.cursor();
        let expect = pairs.get(i + 1).filter(|p| &p.0 == k);
        assert_eq!(
            c.seek_both_range(k, &bigger).unwrap(),
            expect.is_some(),
            "{ctx}: seek_both_range #{i}"
        );
        if let Some(p) = expect {
            assert_eq!(c.value(), p.1.as_slice());
        }
    }

    for (i, k) in keys.iter().enumerate() {
        let first = pairs.iter().find(|p| &p.0 == *k).unwrap();
        let mut c = tree.cursor();
        assert!(c.seek_key(k).unwrap(), "{ctx}: seek_key");
        assert_eq!(c.value(), first.1.as_slice(), "{ctx}: seek_key first dup");
        assert_eq!(tree.get(k).unwrap().as_deref(), Some(first.1.as_slice()));
        // Key just above k: next key or nothing; exact lookup fails.
        let mut above = (*k).clone();
        above.push(0);
        let mut c = tree.cursor();
        let found = c.seek_range(&above).unwrap();
        match keys.get(i + 1) {
            Some(next) if next.as_slice() == above.as_slice() => assert!(found),
            Some(next) if next.as_slice() > above.as_slice() => {
                assert!(found);
                assert_eq!(c.key(), next.as_slice(), "{ctx}: seek_range above");
            }
            Some(_) => unreachable!(),
            None => assert!(!found, "{ctx}: seek_range past the end"),
        }
        if keys.binary_search(&&above).is_err() {
            assert!(!tree.cursor().seek_key(&above).unwrap());
            assert_eq!(tree.get(&above).unwrap(), None);
        }
    }

    // next_no_dup visits every key once; next_dup counts the values.
    let mut c = tree.cursor();
    let mut seen = Vec::new();
    while c.next_no_dup().unwrap() {
        seen.push(c.key().to_vec());
        let mut n = 1;
        while c.next_dup().unwrap() {
            n += 1;
        }
        let expected = pairs.iter().filter(|p| p.0 == c.key()).count();
        assert_eq!(n, expected, "{ctx}: next_dup count");
    }
    assert_eq!(seen.iter().collect::<Vec<_>>(), keys, "{ctx}: next_no_dup");

    // prev_no_dup from the end lands on the last value of each previous key.
    let mut c = tree.cursor();
    let mut seen_back = Vec::new();
    if c.last().unwrap() {
        seen_back.push((c.key().to_vec(), c.value().to_vec()));
        while c.prev_no_dup().unwrap() {
            seen_back.push((c.key().to_vec(), c.value().to_vec()));
            let last_of_key = pairs.iter().rev().find(|p| p.0 == c.key()).unwrap();
            assert_eq!(c.value(), last_of_key.1.as_slice(), "{ctx}: prev_no_dup");
            let mut probe = c.clone();
            assert!(!probe.next_dup().unwrap(), "{ctx}: at last dup");
            if pairs.iter().filter(|p| p.0 == c.key()).count() > 1 {
                assert!(probe.prev_dup().unwrap(), "{ctx}: prev_dup");
            }
        }
    }
    assert_eq!(seen_back.len(), keys.len(), "{ctx}: prev_no_dup count");
}

macro_rules! cursor_semantics {
    ($($name:ident => $scenario:literal),* $(,)?) => {$(
        #[test]
        fn $name() {
            let log = open($scenario);
            with_meta(&log, |meta| {
                for s in meta.stores().unwrap() {
                    let tree = Tree::open(&log, s.kind, meta.root_address(s.structure_id).unwrap()).unwrap();
                    check_cursor_semantics(&tree, &s);
                }
            });
        }
    )*};
}

cursor_semantics! {
    cursor_btree_129 => "btree-129",
    cursor_btree_10000 => "btree-10000",
    cursor_btree_dups => "btree-dups",
    cursor_patricia => "patricia",
    cursor_patricia_v2 => "patricia-v2",
    cursor_patricia_sparse => "patricia-sparse",
    cursor_patricia_dups => "patricia-dups",
    cursor_big_records => "big-records",
}

#[test]
fn meta_tree_store_listing() {
    for (scenario, expected) in [("empty", vec![]), ("btree-1", vec!["btree"])] {
        let log = open(scenario);
        with_meta(&log, |meta| {
            assert_eq!(meta.user_store_names().unwrap(), expected, "{scenario}");
        });
    }
}

fn patricia_layouts(scenario: &str) -> std::collections::BTreeMap<&'static str, usize> {
    let log = open(scenario);
    with_meta(&log, |meta| {
        let s = meta
            .stores()
            .unwrap()
            .into_iter()
            .find(|s| s.name == "patricia")
            .unwrap();
        let root = meta.root_address(s.structure_id).unwrap().unwrap();
        crate::entitystore::tree::patricia::layout_stats(&log, root).unwrap()
    })
}

/// The fixtures must exercise every children layout, otherwise the dump
/// comparisons prove nothing about it. Java writes v2 children only with
/// `useVersion1Format = false`, never for a single child, and for at most 32
/// children only if v2 is smaller than v1.
#[test]
fn patricia_fixtures_cover_children_layouts() {
    let v1 = patricia_layouts("patricia");
    assert_eq!(v1.keys().copied().collect::<Vec<_>>(), ["v1"], "{v1:?}");
    let v2 = patricia_layouts("patricia-v2");
    for layout in ["bitset", "complete"] {
        assert!(v2.contains_key(layout), "no {layout} node in {v2:?}");
    }
    // Sparse v2 is only chosen when it is smaller than v1 (wide addresses).
    let sparse = patricia_layouts("patricia-sparse");
    assert!(
        sparse.contains_key("sparse"),
        "no sparse node in {sparse:?}"
    );
}

#[test]
fn structure_id_keys_are_not_store_names() {
    use super::meta::parse_tree_meta;
    // Structure id 256 as LongBinding compressed ends with 00 like a string key;
    // its value is a minimal varint root address, never a TreeMetaInfo.
    for addr in [0u64, 3, 127, 128, 70_000, 1 << 40] {
        let mut v = Vec::new();
        crate::entitystore::codec::write_varint(&mut v, addr);
        assert_eq!(parse_tree_meta(&v), None, "{addr}");
    }
    assert!(parse_tree_meta(&[3, 0x80, 0x85]).is_some());
}
