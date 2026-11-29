//! BTree and Patricia trees and their cursors (Java: `jetbrains.exodus.tree`).
//!
//! A store's flags pick the tree: without `KEY_PREFIXING` a [`btree`],
//! with it a [`patricia`] tree; duplicates are a sub-tree per key in the
//! BTree and an escaped composite key in Patricia. [`TreeCursor`] hides the
//! difference and exposes Java's cursor semantics.
//!
//! Reading is implemented here (M3); copy-on-write mutation follows in M5.
// Parts of the API are only used by the environment from M4 on.
#![allow(dead_code)]

pub(crate) mod btree;
#[cfg(test)]
mod btree_mut_tests;
pub(crate) mod patricia;
#[cfg(test)]
mod patricia_mut_tests;

use super::error::Result;
use super::logfile::LogReader;

/// Positioning primitives every tree cursor implements. Moves that return
/// `Ok(false)` leave the cursor where it was.
pub(crate) trait RawCursor: Clone {
    /// Smallest pair.
    fn first(&mut self) -> Result<bool>;
    /// Largest pair.
    fn last(&mut self) -> Result<bool>;
    /// Next (`forward`) or previous pair, duplicates included.
    fn step(&mut self, forward: bool) -> Result<bool>;
    /// Like [`step`](Self::step) but skips the other values of the current key;
    /// backwards it lands on the *last* value of the previous key.
    fn step_no_dup(&mut self, forward: bool) -> Result<bool> {
        let saved = self.clone();
        let key = self.key().to_vec();
        while self.step(forward)? {
            if self.key() != key.as_slice() {
                return Ok(true);
            }
        }
        *self = saved;
        Ok(false)
    }
    /// First pair whose key is `>= key`.
    fn seek_range(&mut self, key: &[u8]) -> Result<bool>;
    /// First pair `>= (key, value)` in (key, value) order.
    fn seek_both_range(&mut self, key: &[u8], value: &[u8]) -> Result<bool>;
    /// Key at the current position.
    fn key(&self) -> &[u8];
    /// Value at the current position.
    fn value(&self) -> &[u8];
}

/// Shape of a store's tree, from its flags in the MetaTree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct TreeKind {
    /// Several values per key.
    pub duplicates: bool,
    /// Patricia (key prefixing) instead of BTree.
    pub prefixing: bool,
}

/// Immutable view of one tree in the log.
#[derive(Debug, Clone)]
pub(crate) struct Tree<'a> {
    log: &'a LogReader,
    kind: TreeKind,
    root: Root,
}

#[derive(Debug, Clone)]
enum Root {
    Empty,
    BTree { size: u64, root: btree::Child },
    Patricia(patricia::PatriciaRoot),
}

impl<'a> Tree<'a> {
    /// Read view of a Patricia tree being modified (an O(1) snapshot).
    pub fn from_patricia(log: &'a LogReader, kind: TreeKind, tree: &patricia::PatriciaMut) -> Self {
        Self {
            log,
            kind,
            root: Root::Patricia(patricia::PatriciaRoot::of(tree)),
        }
    }

    /// Read view of a BTree being modified (an O(1) snapshot of its state).
    pub fn from_btree(log: &'a LogReader, kind: TreeKind, tree: &btree::BTreeMut) -> Self {
        Self {
            log,
            kind,
            root: Root::BTree {
                size: tree.size,
                root: tree.root.clone(),
            },
        }
    }

    /// Opens the tree whose root record is at `root_address` (`None` = empty tree).
    pub fn open(log: &'a LogReader, kind: TreeKind, root_address: Option<u64>) -> Result<Self> {
        let root = match root_address {
            None => Root::Empty,
            Some(addr) if kind.prefixing => {
                Root::Patricia(patricia::PatriciaRoot::load(log, addr)?)
            }
            Some(addr) => {
                let (size, page) = btree::load_root(log, addr)?;
                Root::BTree {
                    size,
                    root: btree::Child::Imm(page),
                }
            }
        };
        Ok(Self { log, kind, root })
    }

    /// Tree shape.
    pub fn kind(&self) -> TreeKind {
        self.kind
    }

    /// Number of (key, value) pairs, as stored in the root record.
    pub fn size(&self) -> u64 {
        match &self.root {
            Root::Empty => 0,
            Root::BTree { size, .. } => *size,
            Root::Patricia(r) => r.size,
        }
    }

    /// New unpositioned cursor.
    pub fn cursor(&self) -> TreeCursor<'a> {
        let inner = match &self.root {
            Root::Empty => Inner::Empty,
            Root::BTree { root, .. } => Inner::BTree(btree::BTreeCursor::new(self.log, root)),
            Root::Patricia(r) if self.kind.duplicates => {
                Inner::PatriciaDup(patricia::PatriciaDupCursor::new(self.log, r))
            }
            Root::Patricia(r) => Inner::Patricia(patricia::PatriciaCursor::new(self.log, r)),
        };
        TreeCursor {
            inner,
            duplicates: self.kind.duplicates,
            positioned: false,
        }
    }

    /// First value of `key`.
    pub fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        let mut c = self.cursor();
        Ok(c.seek_key(key)?.then(|| c.value().to_vec()))
    }
}

#[derive(Debug, Clone)]
enum Inner<'a> {
    Empty,
    BTree(btree::BTreeCursor<'a>),
    Patricia(patricia::PatriciaCursor<'a>),
    PatriciaDup(patricia::PatriciaDupCursor<'a>),
}

macro_rules! dispatch {
    ($self:expr, $c:ident => $e:expr, empty => $empty:expr) => {
        match &mut $self.inner {
            Inner::Empty => $empty,
            Inner::BTree($c) => $e,
            Inner::Patricia($c) => $e,
            Inner::PatriciaDup($c) => $e,
        }
    };
}

/// Cursor with the semantics of Java's `Cursor`/`ITreeCursor`. Moves that
/// return `false` do not change the position.
#[derive(Debug, Clone)]
pub(crate) struct TreeCursor<'a> {
    inner: Inner<'a>,
    duplicates: bool,
    positioned: bool,
}

impl TreeCursor<'_> {
    fn apply(&mut self, ok: bool) -> bool {
        self.positioned |= ok;
        ok
    }

    /// `true` once the cursor points at a pair.
    pub fn is_positioned(&self) -> bool {
        self.positioned
    }

    /// Key at the current position (empty if unpositioned).
    pub fn key(&self) -> &[u8] {
        match &self.inner {
            Inner::Empty => &[],
            Inner::BTree(c) => c.key(),
            Inner::Patricia(c) => c.key(),
            Inner::PatriciaDup(c) => c.key(),
        }
    }

    /// Value at the current position (empty if unpositioned).
    pub fn value(&self) -> &[u8] {
        match &self.inner {
            Inner::Empty => &[],
            Inner::BTree(c) => c.value(),
            Inner::Patricia(c) => c.value(),
            Inner::PatriciaDup(c) => c.value(),
        }
    }

    /// Moves to the next pair; the first call positions at the smallest pair
    /// (Java `getNext`).
    pub fn next(&mut self) -> Result<bool> {
        let ok = if self.positioned {
            dispatch!(self, c => c.step(true)?, empty => false)
        } else {
            dispatch!(self, c => c.first()?, empty => false)
        };
        Ok(self.apply(ok))
    }

    /// Moves to the previous pair; the first call positions at the largest
    /// pair (Java `getPrev`).
    pub fn prev(&mut self) -> Result<bool> {
        let ok = if self.positioned {
            dispatch!(self, c => c.step(false)?, empty => false)
        } else {
            dispatch!(self, c => c.last()?, empty => false)
        };
        Ok(self.apply(ok))
    }

    /// Largest pair (Java `getLast`).
    pub fn last(&mut self) -> Result<bool> {
        let ok = dispatch!(self, c => c.last()?, empty => false);
        Ok(self.apply(ok))
    }

    /// Next value of the current key (Java `getNextDup`).
    pub fn next_dup(&mut self) -> Result<bool> {
        self.step_dup(true)
    }

    /// Previous value of the current key (Java `getPrevDup`).
    pub fn prev_dup(&mut self) -> Result<bool> {
        self.step_dup(false)
    }

    fn step_dup(&mut self, forward: bool) -> Result<bool> {
        if !self.duplicates || !self.positioned {
            return Ok(false);
        }
        let saved = self.clone();
        let key = self.key().to_vec();
        if dispatch!(self, c => c.step(forward)?, empty => false) && self.key() == key.as_slice() {
            return Ok(true);
        }
        *self = saved;
        Ok(false)
    }

    /// First value of the next key (Java `getNextNoDup`).
    pub fn next_no_dup(&mut self) -> Result<bool> {
        if !self.positioned {
            return self.next();
        }
        Ok(dispatch!(self, c => c.step_no_dup(true)?, empty => false))
    }

    /// Last value of the previous key (Java `getPrevNoDup`).
    pub fn prev_no_dup(&mut self) -> Result<bool> {
        if !self.positioned {
            return self.prev();
        }
        Ok(dispatch!(self, c => c.step_no_dup(false)?, empty => false))
    }

    /// Exact key, first of its values (Java `getSearchKey`).
    pub fn seek_key(&mut self, key: &[u8]) -> Result<bool> {
        let saved = self.clone();
        if self.seek_range(key)? && self.key() == key {
            return Ok(true);
        }
        *self = saved;
        Ok(false)
    }

    /// First pair with key `>= key` (Java `getSearchKeyRange`).
    pub fn seek_range(&mut self, key: &[u8]) -> Result<bool> {
        let ok = dispatch!(self, c => c.seek_range(key)?, empty => false);
        Ok(self.apply(ok))
    }

    /// Exact pair (Java `getSearchBoth`).
    pub fn seek_both(&mut self, key: &[u8], value: &[u8]) -> Result<bool> {
        let saved = self.clone();
        if self.seek_both_range(key, value)? && self.value() == value {
            return Ok(true);
        }
        *self = saved;
        Ok(false)
    }

    /// Exact key and the first of its values `>= value`
    /// (Java `getSearchBothRange`).
    pub fn seek_both_range(&mut self, key: &[u8], value: &[u8]) -> Result<bool> {
        let saved = self.clone();
        let ok = dispatch!(self, c => c.seek_both_range(key, value)?, empty => false);
        if ok && self.key() == key {
            return Ok(self.apply(true));
        }
        *self = saved;
        Ok(false)
    }
}
