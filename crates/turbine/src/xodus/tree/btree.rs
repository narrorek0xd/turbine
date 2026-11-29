//! Immutable BTree reading (Java: `jetbrains.exodus.tree.btree`).
//!
//! | Type | Record |
//! |---|---|
//! | 2 / 3 | root, bottom / internal: varint tree size, page data |
//! | 4 / 5 | page, bottom / internal: page data |
//! | 6 | leaf: varint key length, key, value (rest of the record) |
//! | 7 / 8 | leaf with a duplicates sub-tree, bottom / internal root: varint key length, key, varint `(size << 1) \| has_back_ref`, optional varint back-ref offset, page data |
//! | 9 / 10 | duplicates sub-tree page, bottom / internal |
//! | 11 | duplicate leaf: varint length + the *value* stored as key |
//!
//! Page data: varint `(count << 1) | flag`; if `count > 0` one byte key
//! address width + `count` leaf addresses; internal pages then one byte child
//! address width + `count` child page addresses. Pages hold no keys: key `i`
//! of an internal page is the leaf address of the smallest key of child `i`.

use super::RawCursor;
use crate::xodus::codec::read_varint;
use crate::xodus::error::{Error, Result};
use crate::xodus::logfile::LogReader;
use bytes::Bytes;
use std::cmp::Ordering;

/// Root of a tree whose root page is a bottom page.
pub(crate) const BOTTOM_ROOT: u8 = 2;
/// Root of a tree whose root page is an internal page.
pub(crate) const INTERNAL_ROOT: u8 = 3;
/// Non-root bottom page.
pub(crate) const BOTTOM: u8 = 4;
/// Non-root internal page.
pub(crate) const INTERNAL: u8 = 5;
/// Leaf (key + value).
pub(crate) const LEAF: u8 = 6;
/// Leaf carrying a duplicates sub-tree with a bottom root page.
pub(crate) const LEAF_DUP_BOTTOM_ROOT: u8 = 7;
/// Leaf carrying a duplicates sub-tree with an internal root page.
pub(crate) const LEAF_DUP_INTERNAL_ROOT: u8 = 8;
/// Bottom page of a duplicates sub-tree.
pub(crate) const DUP_BOTTOM: u8 = 9;
/// Internal page of a duplicates sub-tree.
pub(crate) const DUP_INTERNAL: u8 = 10;
/// Leaf of a duplicates sub-tree.
pub(crate) const DUP_LEAF: u8 = 11;

/// A parsed page: offsets into its record data, nothing copied.
#[derive(Debug, Clone)]
pub(crate) struct Page {
    pub internal: bool,
    pub count: usize,
    data: Bytes,
    key_width: usize,
    keys_off: usize,
    child_width: usize,
    children_off: usize,
}

impl Page {
    /// Parses page data (after the tree size of a root record).
    pub fn parse(data: Bytes, internal: bool) -> Result<Self> {
        let (v, mut off) = read_varint(&data)?;
        let count = usize::try_from(v >> 1).map_err(|_| Error::Corrupted("page count".into()))?;
        let mut page = Self {
            internal,
            count,
            data,
            key_width: 1,
            keys_off: off,
            child_width: 1,
            children_off: off,
        };
        if count == 0 {
            return Ok(page);
        }
        let width = |b: Option<&u8>| -> Result<usize> {
            match b.copied() {
                Some(w @ 1..=8) => Ok(usize::from(w)),
                other => Err(Error::Corrupted(format!(
                    "invalid page address width {other:?}"
                ))),
            }
        };
        page.key_width = width(page.data.get(off))?;
        off += 1;
        page.keys_off = off;
        off += count * page.key_width;
        if internal {
            page.child_width = width(page.data.get(off))?;
            off += 1;
            page.children_off = off;
            off += count * page.child_width;
        }
        if off > page.data.len() {
            return Err(Error::Corrupted("truncated BTree page".into()));
        }
        Ok(page)
    }

    fn be(&self, off: usize, width: usize) -> u64 {
        self.data[off..off + width]
            .iter()
            .fold(0, |a, &b| (a << 8) | u64::from(b))
    }

    /// Leaf address of entry `i`.
    pub fn key_address(&self, i: usize) -> u64 {
        self.be(self.keys_off + i * self.key_width, self.key_width)
    }

    /// Child page address of entry `i` (internal pages only).
    pub fn child_address(&self, i: usize) -> u64 {
        debug_assert!(self.internal);
        self.be(self.children_off + i * self.child_width, self.child_width)
    }
}

/// A parsed leaf (types 6, 7, 8 and 11).
#[derive(Debug, Clone)]
pub(crate) struct Leaf {
    pub kind: u8,
    pub address: u64,
    pub key: Bytes,
    /// Value for type 6; raw duplicates sub-tree header + page for 7/8; empty for 11.
    pub rest: Bytes,
}

impl Leaf {
    pub fn is_dup_root(&self) -> bool {
        matches!(self.kind, LEAF_DUP_BOTTOM_ROOT | LEAF_DUP_INTERNAL_ROOT)
    }

    /// Size and root page of the duplicates sub-tree of a type 7/8 leaf.
    pub fn dup_tree(&self) -> Result<(u64, Page)> {
        let (l, mut off) = read_varint(&self.rest)?;
        if l & 1 == 1 {
            off += read_varint(&self.rest[off..])?.1; // back-reference offset
        }
        let page = Page::parse(self.rest.slice(off..), self.kind == LEAF_DUP_INTERNAL_ROOT)?;
        Ok((l >> 1, page))
    }
}

/// Loads the leaf at `address`.
pub(crate) fn load_leaf(log: &LogReader, address: u64) -> Result<Leaf> {
    let l = log.read(address)?;
    if !matches!(
        l.kind,
        LEAF | LEAF_DUP_BOTTOM_ROOT | LEAF_DUP_INTERNAL_ROOT | DUP_LEAF
    ) {
        return Err(Error::Corrupted(format!(
            "expected a BTree leaf at {address}, found type {}",
            l.kind
        )));
    }
    let (key_len, n) = read_varint(&l.data)?;
    let key_end = usize::try_from(key_len)
        .ok()
        .and_then(|k| n.checked_add(k))
        .filter(|&e| e <= l.data.len())
        .ok_or_else(|| Error::Corrupted(format!("leaf at {address}: bad key length")))?;
    Ok(Leaf {
        kind: l.kind,
        address,
        key: l.data.slice(n..key_end),
        rest: l.data.slice(key_end..),
    })
}

/// Loads a non-root page; `dup` selects the duplicates sub-tree page types.
fn load_page(log: &LogReader, address: u64, dup: bool) -> Result<Page> {
    let l = log.read(address)?;
    let internal = match (l.kind, dup) {
        (BOTTOM, false) | (DUP_BOTTOM, true) => false,
        (INTERNAL, false) | (DUP_INTERNAL, true) => true,
        (k, _) => {
            return Err(Error::Corrupted(format!(
                "expected a BTree page at {address}, found type {k}"
            )));
        }
    };
    Page::parse(l.data, internal)
}

/// Reads a tree root record: `(tree size, root page)`.
pub(crate) fn load_root(log: &LogReader, address: u64) -> Result<(u64, Page)> {
    let l = log.read(address)?;
    let internal = match l.kind {
        BOTTOM_ROOT => false,
        INTERNAL_ROOT => true,
        k => {
            return Err(Error::Corrupted(format!(
                "expected a BTree root at {address}, found type {k}"
            )));
        }
    };
    let (size, n) = read_varint(&l.data)?;
    Ok((size, Page::parse(l.data.slice(n..), internal)?))
}

/// A root-to-bottom path through one (main or duplicates) tree.
#[derive(Debug, Clone)]
struct PagePath {
    root: Page,
    dup: bool,
    /// `(page, index)` from the root down to a bottom page.
    stack: Vec<(Page, usize)>,
}

impl PagePath {
    fn new(root: Page, dup: bool) -> Self {
        Self {
            root,
            dup,
            stack: Vec::new(),
        }
    }

    fn current(&self) -> Option<u64> {
        self.stack.last().map(|(p, i)| p.key_address(*i))
    }

    /// Descends from `page` always taking the first (or last) entry.
    fn descend(&mut self, log: &LogReader, mut page: Page, last: bool) -> Result<bool> {
        loop {
            if page.count == 0 {
                return Ok(false);
            }
            let i = if last { page.count - 1 } else { 0 };
            if !page.internal {
                self.stack.push((page, i));
                return Ok(true);
            }
            let child = load_page(log, page.child_address(i), self.dup)?;
            self.stack.push((page, i));
            page = child;
        }
    }

    fn first(&mut self, log: &LogReader) -> Result<bool> {
        self.stack.clear();
        self.descend(log, self.root.clone(), false)
    }

    fn last(&mut self, log: &LogReader) -> Result<bool> {
        self.stack.clear();
        self.descend(log, self.root.clone(), true)
    }

    /// Moves to the next (or previous) bottom entry. On `false` the path is unchanged.
    fn step(&mut self, log: &LogReader, forward: bool) -> Result<bool> {
        let saved = self.stack.clone();
        while let Some((page, i)) = self.stack.pop() {
            let next = if forward {
                (i + 1 < page.count).then_some(i + 1)
            } else {
                i.checked_sub(1)
            };
            if let Some(j) = next {
                if page.internal {
                    let child = load_page(log, page.child_address(j), self.dup)?;
                    self.stack.push((page, j));
                    return self.descend(log, child, !forward);
                }
                self.stack.push((page, j));
                return Ok(true);
            }
        }
        self.stack = saved;
        Ok(false)
    }

    /// Positions at the first entry whose leaf key is `>= key`.
    fn seek(&mut self, log: &LogReader, key: &[u8]) -> Result<bool> {
        self.stack.clear();
        let mut page = self.root.clone();
        loop {
            if page.count == 0 {
                return Ok(false);
            }
            // Binary search over the leaf keys of this page.
            let (mut lo, mut hi) = (0usize, page.count);
            let mut exact = None;
            while lo < hi {
                let mid = (lo + hi) / 2;
                let leaf = load_leaf(log, page.key_address(mid))?;
                match leaf.key.as_ref().cmp(key) {
                    Ordering::Less => lo = mid + 1,
                    Ordering::Greater => hi = mid,
                    Ordering::Equal => {
                        exact = Some(mid);
                        break;
                    }
                }
            }
            if page.internal {
                // Child whose minimum key is the greatest one <= key.
                let i = exact.unwrap_or(lo.saturating_sub(1));
                let child = load_page(log, page.child_address(i), self.dup)?;
                self.stack.push((page, i));
                page = child;
                continue;
            }
            let i = exact.unwrap_or(lo);
            if i < page.count {
                self.stack.push((page, i));
                return Ok(true);
            }
            // Every key on this bottom page is smaller: continue with the next page.
            let last = page.count - 1;
            self.stack.push((page, last));
            if self.step(log, true)? {
                return Ok(true);
            }
            self.stack.clear();
            return Ok(false);
        }
    }
}

/// Cursor over an immutable BTree, optionally with duplicates.
#[derive(Debug, Clone)]
pub(crate) struct BTreeCursor<'a> {
    log: &'a LogReader,
    main: PagePath,
    /// Path inside the duplicates sub-tree of the current leaf, if it has one.
    dup: Option<PagePath>,
    key: Bytes,
    value: Bytes,
}

impl<'a> BTreeCursor<'a> {
    /// Cursor over the tree with root page `root`.
    pub fn new(log: &'a LogReader, root: Page) -> Self {
        Self {
            log,
            main: PagePath::new(root, false),
            dup: None,
            key: Bytes::new(),
            value: Bytes::new(),
        }
    }

    /// Loads the main leaf under the path; enters its duplicates sub-tree at
    /// the first or last value.
    fn enter_leaf(&mut self, last: bool) -> Result<bool> {
        let Some(addr) = self.main.current() else {
            return Ok(false);
        };
        let leaf = load_leaf(self.log, addr)?;
        self.key = leaf.key.clone();
        self.dup = None;
        match leaf.kind {
            LEAF => {
                self.value = leaf.rest;
                Ok(true)
            }
            LEAF_DUP_BOTTOM_ROOT | LEAF_DUP_INTERNAL_ROOT => {
                let (_, root) = leaf.dup_tree()?;
                let mut path = PagePath::new(root, true);
                let ok = if last {
                    path.last(self.log)?
                } else {
                    path.first(self.log)?
                };
                if !ok {
                    return Err(Error::Corrupted(format!(
                        "empty duplicates sub-tree at {addr}"
                    )));
                }
                self.dup = Some(path);
                self.load_dup_value()?;
                Ok(true)
            }
            k => Err(Error::Corrupted(format!(
                "unexpected leaf type {k} in the main tree at {addr}"
            ))),
        }
    }

    fn load_dup_value(&mut self) -> Result<()> {
        let addr = self
            .dup
            .as_ref()
            .and_then(PagePath::current)
            .expect("positioned in a duplicates sub-tree");
        let leaf = load_leaf(self.log, addr)?;
        if leaf.kind != DUP_LEAF {
            return Err(Error::Corrupted(format!(
                "expected a duplicate leaf at {addr}, found type {}",
                leaf.kind
            )));
        }
        self.value = leaf.key;
        Ok(())
    }

    /// Next/previous key, skipping the remaining duplicates of the current one.
    fn step_main(&mut self, forward: bool) -> Result<bool> {
        if self.main.step(self.log, forward)? {
            return self.enter_leaf(!forward);
        }
        Ok(false)
    }
}

impl RawCursor for BTreeCursor<'_> {
    fn first(&mut self) -> Result<bool> {
        Ok(self.main.first(self.log)? && self.enter_leaf(false)?)
    }

    fn last(&mut self) -> Result<bool> {
        Ok(self.main.last(self.log)? && self.enter_leaf(true)?)
    }

    fn step(&mut self, forward: bool) -> Result<bool> {
        if let Some(dup) = &mut self.dup
            && dup.step(self.log, forward)?
        {
            self.load_dup_value()?;
            return Ok(true);
        }
        let saved = self.clone();
        if self.step_main(forward)? {
            return Ok(true);
        }
        *self = saved;
        Ok(false)
    }

    fn step_no_dup(&mut self, forward: bool) -> Result<bool> {
        let saved = self.clone();
        if self.step_main(forward)? {
            return Ok(true);
        }
        *self = saved;
        Ok(false)
    }

    fn seek_range(&mut self, key: &[u8]) -> Result<bool> {
        Ok(self.main.seek(self.log, key)? && self.enter_leaf(false)?)
    }

    fn seek_both_range(&mut self, key: &[u8], value: &[u8]) -> Result<bool> {
        if !self.seek_range(key)? {
            return Ok(false);
        }
        if self.key.as_ref() != key {
            return Ok(true); // already past `key`: first pair >= (key, value)
        }
        if let Some(dup) = &mut self.dup {
            if dup.seek(self.log, value)? {
                self.load_dup_value()?;
                return Ok(true);
            }
        } else if self.value.as_ref() >= value {
            return Ok(true);
        }
        self.step_main(true)
    }

    fn key(&self) -> &[u8] {
        &self.key
    }

    fn value(&self) -> &[u8] {
        &self.value
    }
}
