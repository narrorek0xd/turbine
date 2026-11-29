//! `Environment`, stores, MVCC transactions, MetaTree, GC.
//!
//! M3 provides the read side of the `DatabaseRoot` record and the MetaTree,
//! which the public `Environment` (M4) is built on.
// The public API arrives in M4; until then only tests use these helpers.
#![allow(dead_code)]

pub(crate) mod meta;
#[cfg(test)]
mod tree_compat_tests;
