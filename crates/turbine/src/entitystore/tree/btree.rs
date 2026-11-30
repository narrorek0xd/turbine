//! BTree (Java: `jetbrains.exodus.tree.btree`): reading, copy-on-write
//! mutation and saving.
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
//! Page data: varint `(count << 1) | reclaim_flag`; if `count > 0` one byte
//! key address width + `count` leaf addresses; internal pages then one byte
//! child address width + `count` child page addresses. Pages hold no keys:
//! key `i` of an internal page is the leaf address of the smallest key of
//! child `i`.
//!
//! # Hybrid tree
//!
//! A tree is a graph of [`Child`] references that are either still in the
//! log ([`Child::Saved`] address, [`Child::Imm`] already parsed page) or
//! modified in memory ([`Child::Mem`], shared with `Arc` and copied on
//! write). Cursors walk [`PageView`]s, so committed and uncommitted trees
//! are read by the same code, and a cursor over a tree that is being
//! modified works on an O(1) snapshot (a clone of the root `Arc`).

use super::RawCursor;
use crate::entitystore::codec::{read_varint, write_long_array, write_varint};
use crate::entitystore::error::{Error, Result};
use crate::entitystore::logfile::{LogReader, LogWriter};
use bytes::Bytes;
use std::cmp::Ordering;
use std::sync::Arc;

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

/// Reclaim flag: the page was saved together with new children.
const PRESERVE: u64 = 0;
/// Reclaim flag: no child was (re)saved with this page.
const RECLAIM: u64 = 1;

// ---------------------------------------------------------------------------
// Records
// ---------------------------------------------------------------------------

/// A parsed page record: offsets into its data, nothing copied.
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
    /// End of the record; the GC (M6) needs the lengths of expired leaves.
    #[allow(dead_code)]
    pub end: u64,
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
        end: l.end,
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

// ---------------------------------------------------------------------------
// Hybrid tree nodes
// ---------------------------------------------------------------------------

/// Reference to a page of the hybrid tree.
#[derive(Debug, Clone)]
pub(crate) enum Child {
    /// Page record in the log, not loaded yet.
    Saved(u64),
    /// Page parsed from the log (also roots embedded in other records).
    Imm(Page),
    /// Page modified in memory.
    Mem(Arc<MemPage>),
}

/// An in-memory page.
#[derive(Debug, Clone)]
pub(crate) struct MemPage {
    pub bottom: bool,
    pub entries: Vec<Entry>,
}

/// One entry of an in-memory page; `key` is the leaf key (bottom) or the
/// smallest key below the child (internal).
#[derive(Debug, Clone)]
pub(crate) struct Entry {
    pub key: Bytes,
    pub slot: Slot,
}

#[derive(Debug, Clone)]
pub(crate) enum Slot {
    /// Bottom: unchanged leaf in the log (any leaf type).
    Leaf(u64),
    /// Bottom: new leaf; the value (empty in a duplicates sub-tree).
    Value(Bytes),
    /// Bottom: key whose duplicates sub-tree was modified in memory.
    Dup(Arc<DupTree>),
    /// Internal: child page and, if known, the address of its first leaf.
    Child {
        first_leaf: Option<u64>,
        child: Child,
    },
}

/// A modified duplicates sub-tree: its values are the keys of its pages.
#[derive(Debug, Clone)]
pub(crate) struct DupTree {
    pub size: u64,
    pub root: Child,
}

/// Read view of a page.
#[derive(Debug, Clone)]
enum PageView {
    Imm(Page),
    Mem(Arc<MemPage>),
}

fn resolve(log: &LogReader, child: &Child, dup: bool) -> Result<PageView> {
    Ok(match child {
        Child::Saved(a) => PageView::Imm(load_page(log, *a, dup)?),
        Child::Imm(p) => PageView::Imm(p.clone()),
        Child::Mem(m) => PageView::Mem(m.clone()),
    })
}

/// What a bottom entry holds, as seen by a reader.
enum EntryView {
    Leaf(Leaf),
    Value { key: Bytes, value: Bytes },
    Dup { key: Bytes, tree: Arc<DupTree> },
}

impl PageView {
    fn count(&self) -> usize {
        match self {
            Self::Imm(p) => p.count,
            Self::Mem(m) => m.entries.len(),
        }
    }

    fn is_bottom(&self) -> bool {
        match self {
            Self::Imm(p) => !p.internal,
            Self::Mem(m) => m.bottom,
        }
    }

    /// Key of entry `i` (leaf key / smallest key of the child).
    fn key(&self, log: &LogReader, i: usize) -> Result<Bytes> {
        match self {
            Self::Imm(p) => Ok(load_leaf(log, p.key_address(i))?.key),
            Self::Mem(m) => Ok(m.entries[i].key.clone()),
        }
    }

    fn child(&self, log: &LogReader, i: usize, dup: bool) -> Result<PageView> {
        match self {
            Self::Imm(p) => Ok(PageView::Imm(load_page(log, p.child_address(i), dup)?)),
            Self::Mem(m) => match &m.entries[i].slot {
                Slot::Child { child, .. } => resolve(log, child, dup),
                _ => Err(Error::Corrupted("leaf entry in an internal page".into())),
            },
        }
    }

    fn entry(&self, log: &LogReader, i: usize) -> Result<EntryView> {
        match self {
            Self::Imm(p) => Ok(EntryView::Leaf(load_leaf(log, p.key_address(i))?)),
            Self::Mem(m) => {
                let e = &m.entries[i];
                Ok(match &e.slot {
                    Slot::Leaf(a) => EntryView::Leaf(load_leaf(log, *a)?),
                    Slot::Value(v) => EntryView::Value {
                        key: e.key.clone(),
                        value: v.clone(),
                    },
                    Slot::Dup(t) => EntryView::Dup {
                        key: e.key.clone(),
                        tree: t.clone(),
                    },
                    Slot::Child { .. } => {
                        return Err(Error::Corrupted("child entry in a bottom page".into()));
                    }
                })
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Cursor
// ---------------------------------------------------------------------------

/// A root-to-bottom path through one (main or duplicates) tree.
#[derive(Debug, Clone)]
struct PagePath {
    root: Child,
    dup: bool,
    stack: Vec<(PageView, usize)>,
}

impl PagePath {
    fn new(root: Child, dup: bool) -> Self {
        Self {
            root,
            dup,
            stack: Vec::new(),
        }
    }

    fn bottom(&self) -> Option<(&PageView, usize)> {
        self.stack.last().map(|(p, i)| (p, *i))
    }

    fn descend(&mut self, log: &LogReader, mut page: PageView, last: bool) -> Result<bool> {
        loop {
            let n = page.count();
            if n == 0 {
                return Ok(false);
            }
            let i = if last { n - 1 } else { 0 };
            if page.is_bottom() {
                self.stack.push((page, i));
                return Ok(true);
            }
            let child = page.child(log, i, self.dup)?;
            self.stack.push((page, i));
            page = child;
        }
    }

    fn first(&mut self, log: &LogReader) -> Result<bool> {
        self.stack.clear();
        self.descend(log, resolve(log, &self.root, self.dup)?, false)
    }

    fn last(&mut self, log: &LogReader) -> Result<bool> {
        self.stack.clear();
        self.descend(log, resolve(log, &self.root, self.dup)?, true)
    }

    /// Moves to the next (or previous) bottom entry. On `false` the path is unchanged.
    fn step(&mut self, log: &LogReader, forward: bool) -> Result<bool> {
        // The deepest level that can move; nothing changes if there is none.
        let Some(level) = self.stack.iter().rposition(|(page, i)| {
            if forward {
                i + 1 < page.count()
            } else {
                *i > 0
            }
        }) else {
            return Ok(false);
        };
        self.stack.truncate(level + 1);
        let (page, i) = self.stack.last_mut().expect("level exists");
        *i = if forward { *i + 1 } else { *i - 1 };
        if page.is_bottom() {
            return Ok(true);
        }
        let child = page.child(log, *i, self.dup)?;
        self.descend(log, child, !forward)
    }

    /// Positions at the first entry whose key is `>= key`.
    fn seek(&mut self, log: &LogReader, key: &[u8]) -> Result<bool> {
        self.stack.clear();
        let mut page = resolve(log, &self.root, self.dup)?;
        loop {
            let n = page.count();
            if n == 0 {
                return Ok(false);
            }
            let (exact, lo) = search(log, &page, key)?;
            if !page.is_bottom() {
                let i = exact.unwrap_or(lo.saturating_sub(1));
                let child = page.child(log, i, self.dup)?;
                self.stack.push((page, i));
                page = child;
                continue;
            }
            let i = exact.unwrap_or(lo);
            if i < n {
                self.stack.push((page, i));
                return Ok(true);
            }
            self.stack.push((page, n - 1));
            if self.step(log, true)? {
                return Ok(true);
            }
            self.stack.clear();
            return Ok(false);
        }
    }
}

/// Binary search over the keys of a page: `(exact index, insertion point)`.
fn search(log: &LogReader, page: &PageView, key: &[u8]) -> Result<(Option<usize>, usize)> {
    let (mut lo, mut hi) = (0usize, page.count());
    while lo < hi {
        let mid = (lo + hi) / 2;
        match page.key(log, mid)?.as_ref().cmp(key) {
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
            Ordering::Equal => return Ok((Some(mid), mid)),
        }
    }
    Ok((None, lo))
}

/// Cursor over a BTree, optionally with duplicates.
#[derive(Debug, Clone)]
pub(crate) struct BTreeCursor<'a> {
    log: &'a LogReader,
    main: PagePath,
    /// Path inside the duplicates sub-tree of the current key, if it has one.
    dup: Option<PagePath>,
    key: Bytes,
    value: Bytes,
}

impl<'a> BTreeCursor<'a> {
    /// Cursor over the tree with root `root`.
    pub fn new(log: &'a LogReader, root: &Child) -> Self {
        Self {
            log,
            main: PagePath::new(root.clone(), false),
            dup: None,
            key: Bytes::new(),
            value: Bytes::new(),
        }
    }

    /// Loads the entry under the main path; enters its duplicates at the
    /// first or last value.
    fn enter_entry(&mut self, last: bool) -> Result<bool> {
        let Some((page, i)) = self.main.bottom() else {
            return Ok(false);
        };
        let dup_root = match page.entry(self.log, i)? {
            EntryView::Leaf(leaf) => {
                self.key = leaf.key.clone();
                match leaf.kind {
                    LEAF => {
                        self.dup = None;
                        self.value = leaf.rest;
                        return Ok(true);
                    }
                    LEAF_DUP_BOTTOM_ROOT | LEAF_DUP_INTERNAL_ROOT => Child::Imm(leaf.dup_tree()?.1),
                    k => {
                        return Err(Error::Corrupted(format!(
                            "unexpected leaf type {k} in the main tree at {}",
                            leaf.address
                        )));
                    }
                }
            }
            EntryView::Value { key, value } => {
                self.key = key;
                self.value = value;
                self.dup = None;
                return Ok(true);
            }
            EntryView::Dup { key, tree } => {
                self.key = key;
                tree.root.clone()
            }
        };
        let mut path = PagePath::new(dup_root, true);
        let ok = if last {
            path.last(self.log)?
        } else {
            path.first(self.log)?
        };
        if !ok {
            return Err(Error::Corrupted("empty duplicates sub-tree".into()));
        }
        self.dup = Some(path);
        self.load_dup_value()?;
        Ok(true)
    }

    fn load_dup_value(&mut self) -> Result<()> {
        let (page, i) = self
            .dup
            .as_ref()
            .and_then(PagePath::bottom)
            .expect("positioned in a duplicates sub-tree");
        self.value = page.key(self.log, i)?;
        Ok(())
    }

    /// Next / previous value of the current key: a step inside its
    /// duplicates sub-tree (a key without one has a single value).
    pub fn step_dup(&mut self, forward: bool) -> Result<bool> {
        if let Some(dup) = &mut self.dup
            && dup.step(self.log, forward)?
        {
            self.load_dup_value()?;
            return Ok(true);
        }
        Ok(false)
    }

    fn step_main(&mut self, forward: bool) -> Result<bool> {
        if self.main.step(self.log, forward)? {
            return self.enter_entry(!forward);
        }
        Ok(false)
    }
}

impl RawCursor for BTreeCursor<'_> {
    fn first(&mut self) -> Result<bool> {
        Ok(self.main.first(self.log)? && self.enter_entry(false)?)
    }

    fn last(&mut self) -> Result<bool> {
        Ok(self.main.last(self.log)? && self.enter_entry(true)?)
    }

    fn step(&mut self, forward: bool) -> Result<bool> {
        if let Some(dup) = &mut self.dup
            && dup.step(self.log, forward)?
        {
            self.load_dup_value()?;
            return Ok(true);
        }
        // `PagePath::step` leaves the path unchanged when it cannot move, and
        // after a move the entry always loads (or the tree is corrupted).
        self.step_main(forward)
    }

    fn step_no_dup(&mut self, forward: bool) -> Result<bool> {
        self.step_main(forward)
    }

    fn seek_range(&mut self, key: &[u8]) -> Result<bool> {
        Ok(self.main.seek(self.log, key)? && self.enter_entry(false)?)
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

// ---------------------------------------------------------------------------
// Mutation
// ---------------------------------------------------------------------------

/// Page size limits (Java: `BTreeBalancePolicy`).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Policy {
    pub max: usize,
    pub dup_max: usize,
}

struct Ctx<'a> {
    log: &'a LogReader,
    policy: Policy,
    /// Addresses of records that are no longer reachable after the commit.
    expired: &'a mut Vec<u64>,
}

impl Ctx<'_> {
    fn max(&self, dup: bool) -> usize {
        if dup {
            self.policy.dup_max
        } else {
            self.policy.max
        }
    }
}

/// Turns `child` into an in-memory page and returns it for modification.
fn make_mut<'c>(ctx: &mut Ctx<'_>, child: &'c mut Child, dup: bool) -> Result<&'c mut MemPage> {
    let page = match child {
        Child::Mem(_) => None,
        Child::Saved(a) => {
            ctx.expired.push(*a);
            Some(load_page(ctx.log, *a, dup)?)
        }
        Child::Imm(p) => Some(p.clone()),
    };
    if let Some(p) = page {
        let mut entries = Vec::with_capacity(p.count + 1);
        for i in 0..p.count {
            let leaf_addr = p.key_address(i);
            let key = load_leaf(ctx.log, leaf_addr)?.key;
            let slot = if p.internal {
                Slot::Child {
                    first_leaf: Some(leaf_addr),
                    child: Child::Saved(p.child_address(i)),
                }
            } else {
                Slot::Leaf(leaf_addr)
            };
            entries.push(Entry { key, slot });
        }
        *child = Child::Mem(Arc::new(MemPage {
            bottom: !p.internal,
            entries,
        }));
    }
    match child {
        Child::Mem(m) => Ok(Arc::make_mut(m)),
        _ => unreachable!(),
    }
}

/// Inserts `entry` at `pos`, splitting a full page like Java does. Returns
/// the new right sibling, if any.
fn insert_at(page: &mut MemPage, pos: usize, entry: Entry, max: usize) -> Option<MemPage> {
    let len = page.entries.len();
    if len < max {
        page.entries.insert(pos, entry);
        return None;
    }
    let split = if pos < len { len >> 1 } else { (len * 7) >> 3 };
    let mut sibling = MemPage {
        bottom: page.bottom,
        entries: page.entries.split_off(split),
    };
    if pos >= split {
        sibling.entries.insert(pos - split, entry);
    } else {
        page.entries.insert(pos, entry);
    }
    Some(sibling)
}

/// Index of the child to descend into for `key` in an internal page.
fn child_index(page: &MemPage, key: &[u8]) -> usize {
    match page.entries.binary_search_by(|e| e.key.as_ref().cmp(key)) {
        Ok(i) => i,
        Err(i) => i.saturating_sub(1),
    }
}

/// What to do at the bottom of a tree.
#[derive(Clone, Copy)]
enum Op<'v> {
    /// Main tree: put `value` (replace it, or add it if `dups`).
    Put { value: &'v [u8], dups: bool },
    /// Duplicates sub-tree: add `key` as a value.
    AddDup,
}

/// Result of an insertion below a page.
struct Inserted {
    /// Number of pairs added.
    added: u64,
    /// Something changed (also a replaced value).
    changed: bool,
    split: Option<MemPage>,
}

fn insert(
    ctx: &mut Ctx<'_>,
    node: &mut Child,
    key: &[u8],
    op: Op<'_>,
    dup: bool,
) -> Result<Inserted> {
    let max = ctx.max(dup);
    let page = make_mut(ctx, node, dup)?;
    if !page.bottom {
        let i = child_index(page, key);
        let Slot::Child { first_leaf, child } = &mut page.entries[i].slot else {
            return Err(Error::Corrupted("leaf entry in an internal page".into()));
        };
        let r = insert(ctx, child, key, op, dup)?;
        if r.changed {
            *first_leaf = None;
            if i == 0 && key < page.entries[0].key.as_ref() {
                page.entries[0].key = Bytes::copy_from_slice(key);
            }
        }
        let mut split = None;
        if let Some(sibling) = r.split {
            let entry = Entry {
                key: sibling.entries[0].key.clone(),
                slot: Slot::Child {
                    first_leaf: None,
                    child: Child::Mem(Arc::new(sibling)),
                },
            };
            split = insert_at(page, i + 1, entry, max);
        }
        return Ok(Inserted {
            added: r.added,
            changed: r.changed,
            split,
        });
    }
    match page.entries.binary_search_by(|e| e.key.as_ref().cmp(key)) {
        Ok(i) => {
            let (added, changed) = match op {
                Op::AddDup => (0, false),
                Op::Put { value, dups: false } => {
                    if let Slot::Leaf(a) = page.entries[i].slot {
                        ctx.expired.push(a);
                    }
                    page.entries[i].slot = Slot::Value(Bytes::copy_from_slice(value));
                    (0, true)
                }
                Op::Put { value, dups: true } => {
                    let added = put_dup(ctx, &mut page.entries[i], value)?;
                    (u64::from(added), added)
                }
            };
            Ok(Inserted {
                added,
                changed,
                split: None,
            })
        }
        Err(pos) => {
            let slot = match op {
                Op::Put { value, .. } => Slot::Value(Bytes::copy_from_slice(value)),
                Op::AddDup => Slot::Value(Bytes::new()),
            };
            let entry = Entry {
                key: Bytes::copy_from_slice(key),
                slot,
            };
            Ok(Inserted {
                added: 1,
                changed: true,
                split: insert_at(page, pos, entry, max),
            })
        }
    }
}

/// Adds `value` to the values of an existing key (duplicates tree).
fn put_dup(ctx: &mut Ctx<'_>, entry: &mut Entry, value: &[u8]) -> Result<bool> {
    let mut tree = match &entry.slot {
        Slot::Dup(t) => DupTree::clone(t),
        Slot::Value(v) => {
            if v.as_ref() == value {
                return Ok(false);
            }
            single_dup_tree(v.clone())
        }
        Slot::Leaf(a) => {
            let leaf = load_leaf(ctx.log, *a)?;
            if leaf.is_dup_root() {
                let (size, page) = leaf.dup_tree()?;
                DupTree {
                    size,
                    root: Child::Imm(page),
                }
            } else {
                if leaf.rest.as_ref() == value {
                    return Ok(false);
                }
                single_dup_tree(leaf.rest)
            }
        }
        Slot::Child { .. } => return Err(Error::Corrupted("child entry in a bottom page".into())),
    };
    let r = insert(ctx, &mut tree.root, value, Op::AddDup, true)?;
    if r.added == 0 {
        return Ok(false);
    }
    grow_root(&mut tree.root, r.split);
    tree.size += 1;
    if let Slot::Leaf(a) = entry.slot {
        ctx.expired.push(a);
    }
    entry.slot = Slot::Dup(Arc::new(tree));
    Ok(true)
}

fn single_dup_tree(value: Bytes) -> DupTree {
    DupTree {
        size: 1,
        root: Child::Mem(Arc::new(MemPage {
            bottom: true,
            entries: vec![Entry {
                key: value,
                slot: Slot::Value(Bytes::new()),
            }],
        })),
    }
}

/// Adds a new root above a split root.
fn grow_root(root: &mut Child, split: Option<MemPage>) {
    let Some(sibling) = split else { return };
    let old = std::mem::replace(root, Child::Saved(0));
    let old_key = match &old {
        Child::Mem(m) => m.entries[0].key.clone(),
        _ => unreachable!("a split root is in memory"),
    };
    *root = Child::Mem(Arc::new(MemPage {
        bottom: false,
        entries: vec![
            Entry {
                key: old_key,
                slot: Slot::Child {
                    first_leaf: None,
                    child: old,
                },
            },
            Entry {
                key: sibling.entries[0].key.clone(),
                slot: Slot::Child {
                    first_leaf: None,
                    child: Child::Mem(Arc::new(sibling)),
                },
            },
        ],
    }));
}

/// Number of entries of a page without converting it.
fn count(log: &LogReader, child: &Child, dup: bool) -> Result<usize> {
    Ok(resolve(log, child, dup)?.count())
}

/// Result of a deletion below a page: pairs removed.
fn delete(
    ctx: &mut Ctx<'_>,
    node: &mut Child,
    key: &[u8],
    value: Option<&[u8]>,
    dup: bool,
) -> Result<u64> {
    // Look before converting: a miss must not copy pages.
    if !contains_key(ctx.log, node, key, dup)? {
        return Ok(0);
    }
    let max = ctx.max(dup);
    let page = make_mut(ctx, node, dup)?;
    if page.bottom {
        let Ok(i) = page.entries.binary_search_by(|e| e.key.as_ref().cmp(key)) else {
            return Ok(0);
        };
        let removed = delete_in_entry(ctx, &mut page.entries[i], value)?;
        if let Some((n, remove_entry)) = removed {
            if remove_entry {
                page.entries.remove(i);
            }
            return Ok(n);
        }
        return Ok(0);
    }
    let i = child_index(page, key);
    let removed = {
        let Slot::Child { first_leaf, child } = &mut page.entries[i].slot else {
            return Err(Error::Corrupted("leaf entry in an internal page".into()));
        };
        let n = delete(ctx, child, key, value, dup)?;
        if n > 0 {
            *first_leaf = None;
        }
        n
    };
    if removed == 0 {
        return Ok(0);
    }
    let child_len = match &page.entries[i].slot {
        Slot::Child { child, .. } => count(ctx.log, child, dup)?,
        _ => unreachable!(),
    };
    if child_len > 0 {
        page.entries[i].key = first_key(ctx.log, &page.entries[i], dup)?;
    }
    // Merge like Java's InternalPageMutable.delete.
    let merge_limit = (max * 7) >> 3;
    let len_of = |ctx: &Ctx<'_>, e: &Entry| -> Result<usize> {
        match &e.slot {
            Slot::Child { child, .. } => count(ctx.log, child, dup),
            _ => unreachable!(),
        }
    };
    if i > 0 {
        let left_len = len_of(ctx, &page.entries[i - 1])?;
        if left_len == 0 || child_len == 0 || left_len + child_len <= merge_limit {
            let right = page.entries.remove(i);
            merge_into(ctx, &mut page.entries[i - 1], right, false, dup)?;
        }
    } else if i + 1 < page.entries.len() {
        let right_len = len_of(ctx, &page.entries[i + 1])?;
        if right_len == 0 || child_len == 0 || child_len + right_len <= merge_limit {
            let left = page.entries.remove(i);
            merge_into(ctx, &mut page.entries[i], left, true, dup)?;
            page.entries[i].key = first_key(ctx.log, &page.entries[i], dup)?;
        }
    } else if child_len == 0 {
        page.entries.remove(i);
    }
    Ok(removed)
}

/// Appends (or prepends, if `prepend`) the entries of `other`'s page to the
/// page of `target`.
fn merge_into(
    ctx: &mut Ctx<'_>,
    target: &mut Entry,
    other: Entry,
    prepend: bool,
    dup: bool,
) -> Result<()> {
    let Slot::Child {
        child: mut other_child,
        ..
    } = other.slot
    else {
        unreachable!()
    };
    let other_entries = make_mut(ctx, &mut other_child, dup)?.entries.clone();
    let Slot::Child { first_leaf, child } = &mut target.slot else {
        unreachable!()
    };
    *first_leaf = None;
    let page = make_mut(ctx, child, dup)?;
    if prepend {
        let mut all = other_entries;
        all.append(&mut page.entries);
        page.entries = all;
    } else {
        page.entries.extend(other_entries);
    }
    Ok(())
}

/// Smallest key below an internal entry.
fn first_key(log: &LogReader, e: &Entry, dup: bool) -> Result<Bytes> {
    let Slot::Child { child, .. } = &e.slot else {
        unreachable!()
    };
    resolve(log, child, dup)?.key(log, 0)
}

fn contains_key(log: &LogReader, node: &Child, key: &[u8], dup: bool) -> Result<bool> {
    let mut path = PagePath::new(node.clone(), dup);
    if !path.seek(log, key)? {
        return Ok(false);
    }
    let (page, i) = path.bottom().unwrap();
    Ok(page.key(log, i)?.as_ref() == key)
}

/// Deletes from one bottom entry. `Some((removed, remove_entry))`.
fn delete_in_entry(
    ctx: &mut Ctx<'_>,
    entry: &mut Entry,
    value: Option<&[u8]>,
) -> Result<Option<(u64, bool)>> {
    // Current values: single value or a duplicates sub-tree.
    let (single, mut tree) = match &entry.slot {
        Slot::Value(v) => (Some(v.clone()), None),
        Slot::Dup(t) => (None, Some(DupTree::clone(t))),
        Slot::Leaf(a) => {
            let leaf = load_leaf(ctx.log, *a)?;
            if leaf.is_dup_root() {
                let (size, page) = leaf.dup_tree()?;
                (
                    None,
                    Some(DupTree {
                        size,
                        root: Child::Imm(page),
                    }),
                )
            } else {
                (Some(leaf.rest), None)
            }
        }
        Slot::Child { .. } => return Err(Error::Corrupted("child entry in a bottom page".into())),
    };
    let expire_leaf = |ctx: &mut Ctx<'_>, entry: &Entry| {
        if let Slot::Leaf(a) = entry.slot {
            ctx.expired.push(a);
        }
    };
    match (value, single, tree.as_mut()) {
        (None, Some(_), _) => {
            expire_leaf(ctx, entry);
            Ok(Some((1, true)))
        }
        (None, None, Some(t)) => {
            expire_leaf(ctx, entry);
            Ok(Some((t.size, true)))
        }
        (Some(v), Some(s), _) => {
            if s.as_ref() != v {
                return Ok(None);
            }
            expire_leaf(ctx, entry);
            Ok(Some((1, true)))
        }
        (Some(v), None, Some(t)) => {
            let n = delete(ctx, &mut t.root, v, None, true)?;
            if n == 0 {
                return Ok(None);
            }
            collapse_root(ctx, &mut t.root, true)?;
            t.size -= 1;
            expire_leaf(ctx, entry);
            if t.size == 1 {
                // Back to a plain leaf, like Java.
                let remaining = resolve(ctx.log, &t.root, true)?.key(ctx.log, 0)?;
                entry.slot = Slot::Value(remaining);
            } else {
                entry.slot = Slot::Dup(Arc::new(t.clone()));
            }
            Ok(Some((1, false)))
        }
        _ => unreachable!(),
    }
}

/// Replaces an internal root with a single child by that child (Java:
/// `mergeWithChildren`).
fn collapse_root(ctx: &mut Ctx<'_>, root: &mut Child, dup: bool) -> Result<()> {
    loop {
        let view = resolve(ctx.log, root, dup)?;
        if view.is_bottom() || view.count() != 1 {
            return Ok(());
        }
        let page = make_mut(ctx, root, dup)?;
        let Slot::Child { child, .. } = page.entries.remove(0).slot else {
            unreachable!()
        };
        *root = child;
    }
}

/// A BTree being modified in a write transaction.
#[derive(Debug, Clone)]
pub(crate) struct BTreeMut {
    pub root: Child,
    pub size: u64,
    pub duplicates: bool,
    pub policy: Policy,
    /// Root record of the committed tree this one started from.
    pub origin: Option<u64>,
    /// Records made unreachable by the modifications.
    pub expired: Vec<u64>,
}

impl BTreeMut {
    /// Empty tree.
    pub fn empty(duplicates: bool, policy: Policy) -> Self {
        Self {
            root: Child::Mem(Arc::new(MemPage {
                bottom: true,
                entries: Vec::new(),
            })),
            size: 0,
            duplicates,
            policy,
            origin: None,
            expired: Vec::new(),
        }
    }

    /// Copy-on-write view of the committed tree with root record `address`.
    pub fn from_root(
        log: &LogReader,
        address: u64,
        duplicates: bool,
        policy: Policy,
    ) -> Result<Self> {
        let (size, page) = load_root(log, address)?;
        Ok(Self {
            root: Child::Imm(page),
            size,
            duplicates,
            policy,
            origin: Some(address),
            expired: Vec::new(),
        })
    }

    fn ctx<'a>(&'a mut self, log: &'a LogReader) -> (Ctx<'a>, &'a mut Child) {
        (
            Ctx {
                log,
                policy: self.policy,
                expired: &mut self.expired,
            },
            &mut self.root,
        )
    }

    /// Puts a pair. Without duplicates an existing value is replaced; with
    /// duplicates the value is added. Returns `true` if the tree changed.
    pub fn put(&mut self, log: &LogReader, key: &[u8], value: &[u8]) -> Result<bool> {
        let dups = self.duplicates;
        let (mut ctx, root) = self.ctx(log);
        let r = insert(&mut ctx, root, key, Op::Put { value, dups }, false)?;
        grow_root(root, r.split);
        self.size += r.added;
        Ok(r.changed)
    }

    /// Deletes `key` (all its values) or, with `value`, one pair. Returns the
    /// number of pairs removed.
    pub fn delete(&mut self, log: &LogReader, key: &[u8], value: Option<&[u8]>) -> Result<u64> {
        let (mut ctx, root) = self.ctx(log);
        let n = delete(&mut ctx, root, key, value, false)?;
        if n > 0 {
            collapse_root(&mut ctx, root, false)?;
        }
        self.size -= n;
        Ok(n)
    }

    /// `true` if nothing was modified since [`from_root`](Self::from_root).
    pub fn is_unmodified(&self) -> bool {
        matches!(self.root, Child::Imm(_)) && self.origin.is_some()
    }

    /// Writes all modified records and the root; returns the root address
    /// (Java: `BTreeMutable.save`).
    pub fn save(&mut self, log: &LogReader, w: &mut LogWriter, structure_id: u32) -> Result<u64> {
        if let (true, Some(a)) = (self.is_unmodified(), self.origin) {
            return Ok(a);
        }
        if let Some(a) = self.origin {
            self.expired.push(a);
        }
        let mut s = Saver {
            log,
            w,
            structure_id,
        };
        let (body, _first) = s.page_body(&self.root, false)?;
        let internal = !resolve(log, &self.root, false)?.is_bottom();
        let mut data = Vec::with_capacity(body.len() + 9);
        write_varint(&mut data, self.size);
        data.extend_from_slice(&body);
        let kind = if internal { INTERNAL_ROOT } else { BOTTOM_ROOT };
        // The written records become readable after the writer's flush; the
        // committed tree is reopened from the returned root address.
        s.w.write(log, kind, structure_id, &data)
    }

    /// Calls `f` with the address of every record of the committed part of
    /// the tree (root record, pages, leaves, duplicates sub-trees).
    pub fn walk_addresses(&self, log: &LogReader, f: &mut dyn FnMut(u64)) -> Result<()> {
        if let (Child::Imm(_), Some(a)) = (&self.root, self.origin) {
            f(a);
        }
        walk(log, &self.root, false, f)
    }

    /// Marks every record with an address in `[lo, hi)` for rewriting, so the
    /// next save moves it to the end of the log (Java:
    /// `reclaimByTreeIteration`). Returns `true` if the tree changed.
    pub fn reclaim(&mut self, log: &LogReader, lo: u64, hi: u64) -> Result<bool> {
        let origin_in = self.origin.is_some_and(|a| a >= lo && a < hi);
        let (mut ctx, root) = self.ctx(log);
        if !origin_in && !subtree_has(log, root, false, lo, hi)? {
            return Ok(false);
        }
        make_mut(&mut ctx, root, false)?; // the root page is rewritten in any case
        reclaim(&mut ctx, root, false, lo, hi)?;
        Ok(true)
    }
}

/// Visits the addresses of all saved records below `child`.
fn walk(log: &LogReader, child: &Child, dup: bool, f: &mut dyn FnMut(u64)) -> Result<()> {
    if let Child::Saved(a) = child {
        f(*a);
    }
    let view = resolve(log, child, dup)?;
    for i in 0..view.count() {
        match &view {
            PageView::Imm(p) if p.internal => walk(log, &Child::Saved(p.child_address(i)), dup, f)?,
            PageView::Imm(p) => walk_leaf(log, p.key_address(i), f)?,
            PageView::Mem(m) => match &m.entries[i].slot {
                Slot::Child { child, .. } => walk(log, child, dup, f)?,
                Slot::Leaf(a) => walk_leaf(log, *a, f)?,
                Slot::Dup(t) => walk(log, &t.root, true, f)?,
                Slot::Value(_) => {}
            },
        }
    }
    Ok(())
}

fn walk_leaf(log: &LogReader, address: u64, f: &mut dyn FnMut(u64)) -> Result<()> {
    f(address);
    let leaf = load_leaf(log, address)?;
    if leaf.is_dup_root() {
        walk(log, &Child::Imm(leaf.dup_tree()?.1), true, f)?;
    }
    Ok(())
}

/// `true` if some saved record below `child` lies in `[lo, hi)`. Records are
/// always written after their children, so a subtree whose top record lies
/// below `lo` holds nothing in the range.
fn subtree_has(log: &LogReader, child: &Child, dup: bool, lo: u64, hi: u64) -> Result<bool> {
    if let Child::Saved(a) = child {
        if *a < lo {
            return Ok(false);
        }
        if *a < hi {
            return Ok(true);
        }
    }
    let view = resolve(log, child, dup)?;
    for i in 0..view.count() {
        let hit = match &view {
            PageView::Imm(p) if p.internal => {
                subtree_has(log, &Child::Saved(p.child_address(i)), dup, lo, hi)?
            }
            PageView::Imm(p) => leaf_has(log, p.key_address(i), lo, hi)?,
            PageView::Mem(m) => match &m.entries[i].slot {
                Slot::Child { child, .. } => subtree_has(log, child, dup, lo, hi)?,
                Slot::Leaf(a) => leaf_has(log, *a, lo, hi)?,
                Slot::Dup(t) => subtree_has(log, &t.root, true, lo, hi)?,
                Slot::Value(_) => false,
            },
        };
        if hit {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `true` if the leaf or (for a 7/8 leaf) its duplicates sub-tree has a
/// record in `[lo, hi)`.
fn leaf_has(log: &LogReader, address: u64, lo: u64, hi: u64) -> Result<bool> {
    if address < lo {
        return Ok(false);
    }
    if address < hi {
        return Ok(true);
    }
    let leaf = load_leaf(log, address)?;
    if !leaf.is_dup_root() {
        return Ok(false);
    }
    subtree_has(log, &Child::Imm(leaf.dup_tree()?.1), true, lo, hi)
}

/// Rewrites every page and leaf below `child` that lies in `[lo, hi)`,
/// together with the pages on the path to it.
fn reclaim(ctx: &mut Ctx<'_>, child: &mut Child, dup: bool, lo: u64, hi: u64) -> Result<bool> {
    if !subtree_has(ctx.log, child, dup, lo, hi)? {
        return Ok(false);
    }
    let log = ctx.log;
    let page = make_mut(ctx, child, dup)?;
    for e in &mut page.entries {
        match &mut e.slot {
            Slot::Child { first_leaf, child } => {
                if reclaim(ctx, child, dup, lo, hi)? {
                    *first_leaf = None;
                }
            }
            Slot::Leaf(a) => {
                let a = *a;
                if !leaf_has(log, a, lo, hi)? {
                    continue;
                }
                ctx.expired.push(a);
                let leaf = load_leaf(log, a)?;
                e.slot = if leaf.is_dup_root() {
                    let (size, root) = leaf.dup_tree()?;
                    let mut tree = DupTree {
                        size,
                        root: Child::Imm(root),
                    };
                    reclaim(ctx, &mut tree.root, true, lo, hi)?;
                    Slot::Dup(Arc::new(tree))
                } else {
                    Slot::Value(leaf.rest)
                };
            }
            Slot::Dup(t) => {
                if subtree_has(log, &t.root, true, lo, hi)? {
                    let mut tree = DupTree::clone(t);
                    reclaim(ctx, &mut tree.root, true, lo, hi)?;
                    *t = Arc::new(tree);
                }
            }
            Slot::Value(_) => {}
        }
    }
    Ok(true)
}

/// Post-order writer of modified records.
struct Saver<'a, 'w> {
    log: &'a LogReader,
    w: &'w mut LogWriter,
    structure_id: u32,
}

impl Saver<'_, '_> {
    fn write_leaf(&mut self, kind: u8, key: &[u8], value: &[u8]) -> Result<u64> {
        let mut data = Vec::with_capacity(key.len() + value.len() + 5);
        write_varint(&mut data, key.len() as u64);
        data.extend_from_slice(key);
        data.extend_from_slice(value);
        self.w.write(self.log, kind, self.structure_id, &data)
    }

    /// Saves the children of a page and returns `(page data, address of its
    /// first leaf)`. For unmodified pages the data is re-encoded from the
    /// parsed record (only roots are ever re-encoded that way).
    fn page_body(&mut self, node: &Child, dup: bool) -> Result<(Vec<u8>, u64)> {
        let m = match node {
            Child::Mem(m) => m.clone(),
            Child::Imm(p) => {
                let mut data = Vec::new();
                write_varint(&mut data, ((p.count as u64) << 1) | RECLAIM);
                let keys: Vec<u64> = (0..p.count).map(|i| p.key_address(i)).collect();
                write_long_array(&mut data, &keys);
                if p.internal {
                    let children: Vec<u64> = (0..p.count).map(|i| p.child_address(i)).collect();
                    write_long_array(&mut data, &children);
                }
                return Ok((data, keys.first().copied().unwrap_or(0)));
            }
            Child::Saved(_) => unreachable!("saved pages are not re-encoded"),
        };
        let mut flag = RECLAIM;
        let mut keys = Vec::with_capacity(m.entries.len());
        let mut children = Vec::new();
        for e in &m.entries {
            match &e.slot {
                Slot::Leaf(a) => keys.push(*a),
                Slot::Value(v) => {
                    let kind = if dup { DUP_LEAF } else { LEAF };
                    keys.push(self.write_leaf(kind, &e.key, v)?);
                    flag = PRESERVE;
                }
                Slot::Dup(t) => {
                    keys.push(self.save_dup_tree(&e.key, t)?);
                    flag = PRESERVE;
                }
                Slot::Child { first_leaf, child } => match child {
                    Child::Saved(a) => {
                        keys.push(first_leaf.expect("first leaf of an unchanged child"));
                        children.push(*a);
                    }
                    _ => {
                        let (addr, first) = self.save_page(child, dup)?;
                        keys.push(first_leaf.unwrap_or(first));
                        children.push(addr);
                        flag = PRESERVE;
                    }
                },
            }
        }
        let mut data = Vec::new();
        write_varint(&mut data, ((keys.len() as u64) << 1) | flag);
        write_long_array(&mut data, &keys);
        if !m.bottom {
            write_long_array(&mut data, &children);
        }
        Ok((data, keys.first().copied().unwrap_or(0)))
    }

    /// Saves a non-root page (Java: `BasePageMutable.save`).
    fn save_page(&mut self, node: &Child, dup: bool) -> Result<(u64, u64)> {
        let (mut data, first) = self.page_body(node, dup)?;
        let bottom = resolve(self.log, node, dup)?.is_bottom();
        let kind = match (bottom, dup) {
            (true, false) => BOTTOM,
            (false, false) => INTERNAL,
            (true, true) => DUP_BOTTOM,
            (false, true) => DUP_INTERNAL,
        };
        let (header, n) = read_varint(&data)?;
        if header & 1 == PRESERVE {
            let file_size = self.log.geometry().file_size;
            if !self.w.high().is_multiple_of(file_size)
                && let Some(a) = self.w.try_write(self.log, kind, self.structure_id, &data)?
            {
                return Ok((a, first));
            }
            // The page lands in another file than its children: mark it.
            let mut redo = Vec::with_capacity(data.len());
            write_varint(&mut redo, header | RECLAIM);
            redo.extend_from_slice(&data[n..]);
            data = redo;
        }
        Ok((
            self.w.write(self.log, kind, self.structure_id, &data)?,
            first,
        ))
    }

    /// Saves a duplicates sub-tree as a type 7/8 leaf (Java:
    /// `BTreeDupMutable.save`), with a back-reference when its records do not
    /// all lie in the file of the leaf.
    fn save_dup_tree(&mut self, key: &[u8], t: &DupTree) -> Result<u64> {
        let mut start = self.w.high();
        let (body, _) = self.page_body(&t.root, true)?;
        let bottom = resolve(self.log, &t.root, true)?.is_bottom();
        let kind = if bottom {
            LEAF_DUP_BOTTOM_ROOT
        } else {
            LEAF_DUP_INTERNAL_ROOT
        };
        let encode = |backref: Option<u64>| {
            let mut d = Vec::with_capacity(key.len() + body.len() + 12);
            write_varint(&mut d, key.len() as u64);
            d.extend_from_slice(key);
            match backref {
                None => write_varint(&mut d, t.size << 1),
                Some(off) => {
                    write_varint(&mut d, (t.size << 1) | 1);
                    write_varint(&mut d, off);
                }
            }
            d.extend_from_slice(&body);
            d
        };
        let too_large = || Error::InvalidArgument("duplicates sub-tree record too large".into());
        let can_retry = if self.w.is_last_file_address(start) {
            if let Some(a) = self
                .w
                .try_write(self.log, kind, self.structure_id, &encode(None))?
            {
                return Ok(a);
            }
            false // try_write padded the file; the leaf goes into a new one
        } else {
            true
        };
        if !self.w.is_last_file_address(start) {
            // If the file of `start` holds only padding from `start` on, the
            // sub-tree really starts in the next file.
            let file_size = self.log.geometry().file_size;
            if self.log.read(start).is_ok_and(|l| l.is_null()) {
                start += file_size - start % file_size;
                if self.w.high() < start {
                    return Err(Error::Corrupted("address alignment underflow".into()));
                }
            }
        }
        let data = encode(Some(self.w.high() - start));
        let first = if can_retry {
            self.w.try_write(self.log, kind, self.structure_id, &data)?
        } else {
            self.w
                .write_continuously(self.log, kind, self.structure_id, &data)?
        };
        if let Some(a) = first {
            return Ok(a);
        }
        if !can_retry {
            return Err(too_large());
        }
        let data = encode(Some(self.w.high() - start));
        self.w
            .write_continuously(self.log, kind, self.structure_id, &data)?
            .ok_or_else(too_large)
    }
}
