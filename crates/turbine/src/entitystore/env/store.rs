//! Stores and cursors (Java: `Store`, `StoreConfig`, `Cursor`).

use super::Transaction;
use crate::entitystore::error::{Error, Result};
use crate::entitystore::tree::{Tree, TreeCursor, TreeKind};
use std::sync::Arc;

/// How to open a store (Java: `StoreConfig`). Fixed when the store is created.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum StoreConfig {
    /// One value per key, BTree.
    WithoutDuplicates,
    /// Several values per key, BTree with a sub-tree per key.
    WithDuplicates,
    /// One value per key, Patricia tree (good for keys sharing prefixes).
    WithoutDuplicatesWithPrefixing,
    /// Several values per key, Patricia tree.
    WithDuplicatesWithPrefixing,
    /// Whatever the existing store was created with; the store must exist.
    UseExisting,
}

impl StoreConfig {
    pub(crate) fn kind(self) -> Option<TreeKind> {
        let (duplicates, prefixing) = match self {
            Self::WithoutDuplicates => (false, false),
            Self::WithDuplicates => (true, false),
            Self::WithoutDuplicatesWithPrefixing => (false, true),
            Self::WithDuplicatesWithPrefixing => (true, true),
            Self::UseExisting => return None,
        };
        Some(TreeKind {
            duplicates,
            prefixing,
        })
    }

    pub(crate) fn from_kind(kind: TreeKind) -> Self {
        match (kind.duplicates, kind.prefixing) {
            (false, false) => Self::WithoutDuplicates,
            (true, false) => Self::WithDuplicates,
            (false, true) => Self::WithoutDuplicatesWithPrefixing,
            (true, true) => Self::WithDuplicatesWithPrefixing,
        }
    }

    /// `true` if the store keeps several values per key.
    pub fn duplicates(self) -> bool {
        self.kind().is_some_and(|k| k.duplicates)
    }

    /// `true` if the store is a Patricia (key prefixing) tree.
    pub fn prefixing(self) -> bool {
        self.kind().is_some_and(|k| k.prefixing)
    }
}

/// A named key/value store of an environment (Java: `Store`).
///
/// A `Store` is a cheap, cloneable handle that is independent of any
/// transaction: open it once and use it with every transaction of the same
/// environment. Keys and values are byte strings; keys are ordered as
/// unsigned bytes (see [`codec`](crate::entitystore::codec) for order-preserving
/// encodings).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Store {
    env_id: u64,
    name: Arc<str>,
    structure_id: u32,
    kind: TreeKind,
}

impl Store {
    pub(crate) fn new(env_id: u64, name: &str, structure_id: u32, kind: TreeKind) -> Self {
        Self {
            env_id,
            name: name.into(),
            structure_id,
            kind,
        }
    }

    /// Store name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Effective configuration (never [`StoreConfig::UseExisting`]).
    pub fn config(&self) -> StoreConfig {
        StoreConfig::from_kind(self.kind)
    }

    pub(crate) fn structure_id(&self) -> u32 {
        self.structure_id
    }

    pub(crate) fn kind(&self) -> TreeKind {
        self.kind
    }

    fn check(&self, txn: &Transaction<'_>) -> Result<()> {
        if txn.env_id() != self.env_id {
            return Err(Error::InvalidArgument(format!(
                "store '{}' belongs to another environment",
                self.name
            )));
        }
        Ok(())
    }

    /// The store's tree as `txn` sees it (including its own changes).
    fn tree<'t>(&self, txn: &'t Transaction<'_>) -> Result<Tree<'t>> {
        self.check(txn)?;
        txn.tree_view(self)
    }

    /// Puts a pair (Java: `put`). Without duplicates an existing value is
    /// replaced; with duplicates the value is added to the key's values.
    /// Returns `true` if the store changed.
    pub fn put(&self, txn: &Transaction<'_>, key: &[u8], value: &[u8]) -> Result<bool> {
        self.check(txn)?;
        txn.with_tree_mut(self, |log, kind, t| t.put(log, kind, key, value))
    }

    /// Puts the pair only if `key` has no value yet (Java: `add`). Returns
    /// `true` if it was added.
    pub fn add(&self, txn: &Transaction<'_>, key: &[u8], value: &[u8]) -> Result<bool> {
        if self.get(txn, key)?.is_some() {
            return Ok(false);
        }
        self.put(txn, key, value)
    }

    /// Deletes `key` with all its values (Java: `delete`). Returns `true` if
    /// it existed.
    pub fn delete(&self, txn: &Transaction<'_>, key: &[u8]) -> Result<bool> {
        self.check(txn)?;
        txn.with_tree_mut(self, |log, kind, t| Ok(t.delete(log, kind, key, None)? > 0))
    }

    /// Deletes one (`key`, `value`) pair (Java: `Cursor.deleteCurrent` on that
    /// pair). Returns `true` if it existed.
    pub fn delete_pair(&self, txn: &Transaction<'_>, key: &[u8], value: &[u8]) -> Result<bool> {
        self.check(txn)?;
        txn.with_tree_mut(self, |log, kind, t| {
            Ok(t.delete(log, kind, key, Some(value))? > 0)
        })
    }

    /// First value of `key` (Java: `get`).
    pub fn get(&self, txn: &Transaction<'_>, key: &[u8]) -> Result<Option<Vec<u8>>> {
        self.tree(txn)?.get(key)
    }

    /// `true` if the pair (`key`, `value`) exists (Java: `exists`).
    pub fn exists(&self, txn: &Transaction<'_>, key: &[u8], value: &[u8]) -> Result<bool> {
        self.tree(txn)?.cursor().seek_both(key, value)
    }

    /// Number of (key, value) pairs (Java: `count`).
    pub fn count(&self, txn: &Transaction<'_>) -> Result<u64> {
        Ok(self.tree(txn)?.size())
    }

    /// Opens a cursor over the store as of `txn` (Java: `openCursor`).
    pub fn open_cursor<'t>(&self, txn: &'t Transaction<'_>) -> Result<Cursor<'t>> {
        Ok(Cursor {
            inner: self.tree(txn)?.cursor(),
        })
    }
}

/// Cursor over a store (Java: `Cursor`).
///
/// A fresh cursor is not positioned: the first [`next`](Self::next) moves to
/// the smallest pair, the first [`prev`](Self::prev) to the largest. Every
/// move returns `Ok(true)` if the cursor now points at a pair; a move that
/// returns `Ok(false)` leaves the cursor where it was.
///
/// ```no_run
/// # fn demo(env: &turbine::entitystore::Environment, store: &turbine::entitystore::Store) -> turbine::entitystore::Result<()> {
/// env.compute_in_read_only_transaction(|txn| {
///     let mut c = store.open_cursor(txn)?;
///     while c.next()? {
///         println!("{:?} => {:?}", c.key(), c.value());
///     }
///     Ok(())
/// })
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct Cursor<'txn> {
    inner: TreeCursor<'txn>,
}

impl Cursor<'_> {
    /// Key at the current position (empty before the first move).
    pub fn key(&self) -> &[u8] {
        self.inner.key()
    }

    /// Value at the current position (empty before the first move).
    pub fn value(&self) -> &[u8] {
        self.inner.value()
    }

    /// Next pair, duplicates included (Java: `getNext`).
    // Not `Iterator::next`: key and value are borrowed from the cursor, so the
    // cursor is positional rather than an iterator.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Result<bool> {
        self.inner.next()
    }

    /// Previous pair, duplicates included (Java: `getPrev`).
    pub fn prev(&mut self) -> Result<bool> {
        self.inner.prev()
    }

    /// Largest pair (Java: `getLast`).
    pub fn last(&mut self) -> Result<bool> {
        self.inner.last()
    }

    /// Next value of the current key (Java: `getNextDup`).
    pub fn next_dup(&mut self) -> Result<bool> {
        self.inner.next_dup()
    }

    /// Previous value of the current key (Java: `getPrevDup`).
    pub fn prev_dup(&mut self) -> Result<bool> {
        self.inner.prev_dup()
    }

    /// First value of the next key (Java: `getNextNoDup`).
    pub fn next_no_dup(&mut self) -> Result<bool> {
        self.inner.next_no_dup()
    }

    /// Last value of the previous key (Java: `getPrevNoDup`).
    pub fn prev_no_dup(&mut self) -> Result<bool> {
        self.inner.prev_no_dup()
    }

    /// Exactly `key`, at its first value (Java: `getSearchKey`).
    pub fn seek_key(&mut self, key: &[u8]) -> Result<bool> {
        self.inner.seek_key(key)
    }

    /// First pair whose key is `>= key` (Java: `getSearchKeyRange`).
    pub fn seek_range(&mut self, key: &[u8]) -> Result<bool> {
        self.inner.seek_range(key)
    }

    /// Exactly the pair (`key`, `value`) (Java: `getSearchBoth`).
    pub fn seek_both(&mut self, key: &[u8], value: &[u8]) -> Result<bool> {
        self.inner.seek_both(key, value)
    }

    /// Exactly `key`, at its first value `>= value` (Java: `getSearchBothRange`).
    pub fn seek_both_range(&mut self, key: &[u8], value: &[u8]) -> Result<bool> {
        self.inner.seek_both_range(key, value)
    }
}
