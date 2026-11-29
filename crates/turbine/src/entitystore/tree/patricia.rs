//! Immutable Patricia tree reading (Java: `jetbrains.exodus.tree.patricia`).
//!
//! Node record type = `12 + bits`: `1` has key, `2` has value, `4` has
//! children, `8` root, `16` root with back-reference. Root records start
//! with varint tree size and, with bit `16`, a varint back-reference offset.
//! Then: `[varint length + key suffix] [varint length + value] [children]`.
//!
//! Children, v1: varint `(count << 3) | (width − 1)`, then per child its
//! first byte and its address (`width` bytes, big-endian).
//! Children, v2 (read only): the stored count is `count + 257`, followed by a
//! varint base address; addresses are relative to it. `count == 256`: just
//! the addresses; `count ≤ 32`: `count` first bytes, then addresses;
//! otherwise a 256-bit bitset (4 big-endian longs, bit `b % 64` of long
//! `b / 64`), then addresses.
//!
//! The key of a node is `parent key + first byte + node key suffix`. In key
//! order a node's own value comes before its children.

use super::RawCursor;
use crate::entitystore::codec::{long_array_width, read_varint, write_unsigned_be, write_varint};
use crate::entitystore::error::{Error, Result};
use crate::entitystore::logfile::{LogReader, LogWriter};
use bytes::Bytes;
use std::sync::Arc;

/// Smallest node type (no key, no value, no children, not root).
pub(crate) const NODE_BASE_TYPE: u8 = 12;
/// Largest valid node type.
pub(crate) const MAX_NODE_TYPE: u8 = 43;
const HAS_KEY: u8 = 1;
const HAS_VALUE: u8 = 2;
const HAS_CHILDREN: u8 = 4;
const ROOT: u8 = 8;
const ROOT_WITH_BACK_REF: u8 = 16;
/// Stored children counts at or above this mark the v2 layout.
const V2_CHILDREN_COUNT_BOUND: u64 = 257;
const BITSET_BYTES: usize = 32;

/// Reference to a child node: still in the log, or modified in memory.
#[derive(Debug, Clone)]
pub(crate) enum PChild {
    Saved(u64),
    Mem(Arc<Node>),
}

fn resolve(log: &LogReader, child: &PChild) -> Result<Node> {
    match child {
        PChild::Saved(a) => load_node(log, *a),
        PChild::Mem(n) => Ok(Node::clone(n)),
    }
}

/// Like [`resolve`], sharing in-memory nodes instead of copying them (a
/// copy duplicates the node's children list).
fn resolve_shared(log: &LogReader, child: &PChild) -> Result<Arc<Node>> {
    match child {
        PChild::Saved(a) => Ok(Arc::new(load_node(log, *a)?)),
        PChild::Mem(n) => Ok(n.clone()),
    }
}

/// Children table of a node: decoded lazily from the record bytes, or an
/// in-memory list sorted by first byte.
#[derive(Debug, Clone)]
pub(crate) enum Children {
    None,
    Mem(Vec<(u8, PChild)>),
    V1 {
        count: usize,
        width: usize,
        data: Bytes,
    },
    Sparse {
        count: usize,
        width: usize,
        base: u64,
        data: Bytes,
    },
    Bitset {
        count: usize,
        width: usize,
        base: u64,
        bits: [u64; 4],
        data: Bytes,
    },
    Complete {
        width: usize,
        base: u64,
        data: Bytes,
    },
}

fn be(data: &[u8], off: usize, width: usize) -> u64 {
    data[off..off + width]
        .iter()
        .fold(0, |a, &b| (a << 8) | u64::from(b))
}

impl Children {
    pub fn len(&self) -> usize {
        match self {
            Self::None => 0,
            Self::Mem(v) => v.len(),
            Self::V1 { count, .. } | Self::Sparse { count, .. } | Self::Bitset { count, .. } => {
                *count
            }
            Self::Complete { .. } => 256,
        }
    }

    /// `(first byte, child)` of child `i` in ascending byte order.
    pub fn get(&self, i: usize) -> (u8, PChild) {
        match self {
            Self::Mem(v) => v[i].clone(),
            _ => {
                let (b, a) = self.get_saved(i);
                (b, PChild::Saved(a))
            }
        }
    }

    /// `(first byte, address)` of child `i` of a parsed node.
    fn get_saved(&self, i: usize) -> (u8, u64) {
        match self {
            Self::None | Self::Mem(_) => unreachable!("not a parsed children table"),
            Self::V1 { width, data, .. } => {
                let off = i * (width + 1);
                (data[off], be(data, off + 1, *width))
            }
            Self::Sparse {
                count,
                width,
                base,
                data,
            } => (data[i], base + be(data, count + i * width, *width)),
            Self::Complete { width, base, data } => (i as u8, base + be(data, i * width, *width)),
            Self::Bitset {
                width,
                base,
                bits,
                data,
                ..
            } => {
                let mut remaining = i;
                let mut byte = 0usize;
                for (w, &word) in bits.iter().enumerate() {
                    let ones = word.count_ones() as usize;
                    if remaining < ones {
                        let mut x = word;
                        for _ in 0..remaining {
                            x &= x - 1; // clear lowest set bit
                        }
                        byte = w * 64 + x.trailing_zeros() as usize;
                        break;
                    }
                    remaining -= ones;
                }
                (
                    byte as u8,
                    base + be(data, BITSET_BYTES + i * width, *width),
                )
            }
        }
    }

    /// Index of the first child whose first byte is `>= b` (`len()` if none).
    pub fn lower_bound(&self, b: u8) -> usize {
        match self {
            Self::None => 0,
            Self::Mem(v) => v.partition_point(|(x, _)| *x < b),
            Self::Complete { .. } => usize::from(b),
            Self::Bitset { bits, .. } => {
                let (w, bit) = (usize::from(b) / 64, u32::from(b) % 64);
                let below: u32 = bits[..w].iter().map(|x| x.count_ones()).sum::<u32>()
                    + (bits[w] & ((1u64 << bit) - 1)).count_ones();
                below as usize
            }
            _ => {
                let (mut lo, mut hi) = (0, self.len());
                while lo < hi {
                    let mid = (lo + hi) / 2;
                    if self.get_saved(mid).0 < b {
                        lo = mid + 1;
                    } else {
                        hi = mid;
                    }
                }
                lo
            }
        }
    }
}

/// A node: parsed from the log, or built in memory.
#[derive(Debug, Clone)]
pub(crate) struct Node {
    /// Key suffix after the first byte (the first byte is in the parent).
    pub key: Bytes,
    pub value: Option<Bytes>,
    pub children: Children,
}

fn read_len_prefixed(data: &Bytes, off: &mut usize) -> Result<Bytes> {
    let (len, n) = read_varint(&data[*off..])?;
    *off += n;
    let end = usize::try_from(len)
        .ok()
        .and_then(|l| off.checked_add(l))
        .filter(|&e| e <= data.len())
        .ok_or_else(|| Error::Corrupted("Patricia node: bad length".into()))?;
    let out = data.slice(*off..end);
    *off = end;
    Ok(out)
}

/// Parses a node record; for roots also returns the tree size.
fn parse_node(kind: u8, data: Bytes, address: u64) -> Result<(Node, Option<u64>)> {
    if !(NODE_BASE_TYPE..=MAX_NODE_TYPE).contains(&kind) {
        return Err(Error::Corrupted(format!(
            "expected a Patricia node at {address}, found type {kind}"
        )));
    }
    let bits = kind - NODE_BASE_TYPE;
    let mut off = 0;
    let mut size = None;
    if bits & ROOT != 0 {
        let (s, n) = read_varint(&data)?;
        size = Some(s);
        off += n;
        if bits & ROOT_WITH_BACK_REF != 0 {
            off += read_varint(&data[off..])?.1;
        }
    }
    let key = if bits & HAS_KEY != 0 {
        read_len_prefixed(&data, &mut off)?
    } else {
        Bytes::new()
    };
    let value = if bits & HAS_VALUE != 0 {
        Some(read_len_prefixed(&data, &mut off)?)
    } else {
        None
    };
    let children = if bits & HAS_CHILDREN != 0 {
        let (i, n) = read_varint(&data[off..])?;
        off += n;
        let width = (i & 7) as usize + 1;
        let stored = i >> 3;
        let corrupted = || Error::Corrupted(format!("Patricia node at {address}: bad children"));
        if stored < V2_CHILDREN_COUNT_BOUND {
            let count = stored as usize;
            if data.len() < off + count * (width + 1) {
                return Err(corrupted());
            }
            Children::V1 {
                count,
                width,
                data: data.slice(off..),
            }
        } else {
            let count = (stored - V2_CHILDREN_COUNT_BOUND) as usize;
            let (base, n) = read_varint(&data[off..])?;
            off += n;
            let rest = data.slice(off..);
            match count {
                0 => return Err(corrupted()),
                256 => {
                    if rest.len() < 256 * width {
                        return Err(corrupted());
                    }
                    Children::Complete {
                        width,
                        base,
                        data: rest,
                    }
                }
                1..=32 => {
                    if rest.len() < count * (width + 1) {
                        return Err(corrupted());
                    }
                    Children::Sparse {
                        count,
                        width,
                        base,
                        data: rest,
                    }
                }
                33..=255 => {
                    if rest.len() < BITSET_BYTES + count * width {
                        return Err(corrupted());
                    }
                    let mut bits = [0u64; 4];
                    for (w, b) in bits.iter_mut().enumerate() {
                        *b = be(&rest, w * 8, 8);
                    }
                    if bits.iter().map(|x| x.count_ones()).sum::<u32>() as usize != count {
                        return Err(corrupted());
                    }
                    Children::Bitset {
                        count,
                        width,
                        base,
                        bits,
                        data: rest,
                    }
                }
                _ => return Err(corrupted()),
            }
        }
    } else {
        Children::None
    };
    Ok((
        Node {
            key,
            value,
            children,
        },
        size,
    ))
}

fn load_node(log: &LogReader, address: u64) -> Result<Node> {
    let l = log.read(address)?;
    let (node, size) = parse_node(l.kind, l.data, address)?;
    if size.is_some() {
        return Err(Error::Corrupted(format!(
            "unexpected Patricia root record at {address}"
        )));
    }
    Ok(node)
}

/// Reads a Patricia root record: `(tree size, root node)`.
fn load_root(log: &LogReader, address: u64) -> Result<(u64, Node)> {
    let l = log.read(address)?;
    let (node, size) = parse_node(l.kind, l.data, address)?;
    let size = size.ok_or_else(|| {
        Error::Corrupted(format!(
            "expected a Patricia root at {address}, found a child node"
        ))
    })?;
    Ok((size, node))
}

/// Patricia tree root (committed or being modified).
#[derive(Debug, Clone)]
pub(crate) struct PatriciaRoot {
    pub size: u64,
    node: Node,
}

impl PatriciaRoot {
    /// Loads the root record at `address`.
    pub fn load(log: &LogReader, address: u64) -> Result<Self> {
        let (size, node) = load_root(log, address)?;
        Ok(Self { size, node })
    }

    /// Read view of a tree being modified (an O(1) snapshot).
    pub fn of(tree: &PatriciaMut) -> Self {
        Self {
            size: tree.size,
            node: Node::clone(&tree.root),
        }
    }
}

#[derive(Debug, Clone)]
struct Frame {
    node: Arc<Node>,
    /// Index of the child we descended into (meaningful for non-top frames).
    child: usize,
    /// Length of the key buffer up to and including this node's key suffix.
    key_len: usize,
}

/// Cursor over an immutable Patricia tree (no duplicates decoding).
#[derive(Debug, Clone)]
pub(crate) struct PatriciaCursor<'a> {
    log: &'a LogReader,
    root: Arc<Node>,
    stack: Vec<Frame>,
    key: Vec<u8>,
}

impl<'a> PatriciaCursor<'a> {
    pub fn new(log: &'a LogReader, root: &PatriciaRoot) -> Self {
        Self {
            log,
            root: Arc::new(root.node.clone()),
            stack: Vec::new(),
            key: Vec::new(),
        }
    }

    fn push(&mut self, node: Arc<Node>, first_byte: Option<u8>) {
        if let Some(b) = first_byte {
            self.key.push(b);
        }
        self.key.extend_from_slice(&node.key);
        self.stack.push(Frame {
            node,
            child: 0,
            key_len: self.key.len(),
        });
    }

    fn push_child(&mut self, index: usize) -> Result<u8> {
        let top = self.stack.last_mut().expect("non-empty stack");
        top.child = index;
        let (b, child) = top.node.children.get(index);
        let child = resolve_shared(self.log, &child)?;
        self.push(child, Some(b));
        Ok(b)
    }

    fn pop(&mut self) {
        self.stack.pop();
        let len = self.stack.last().map_or(0, |f| f.key_len);
        self.key.truncate(len);
    }

    fn reset(&mut self) {
        self.stack.clear();
        self.key.clear();
        let root = self.root.clone();
        self.push(root, None);
    }

    /// From the top frame, descend to the first node with a value.
    fn descend_first(&mut self) -> Result<bool> {
        loop {
            let top = self.stack.last().expect("non-empty stack");
            if top.node.value.is_some() {
                return Ok(true);
            }
            if top.node.children.len() == 0 {
                return Ok(false); // only an empty root has neither
            }
            self.push_child(0)?;
        }
    }

    /// From the top frame, descend to the last node (it has a value).
    fn descend_last(&mut self) -> Result<bool> {
        loop {
            let top = self.stack.last().expect("non-empty stack");
            let n = top.node.children.len();
            if n == 0 {
                return Ok(top.node.value.is_some());
            }
            self.push_child(n - 1)?;
        }
    }

    /// Leaves the subtree of the top frame and moves to the next entry after it.
    fn after_subtree(&mut self) -> Result<bool> {
        loop {
            self.pop();
            let Some(top) = self.stack.last() else {
                return Ok(false);
            };
            let next = top.child + 1;
            if next < top.node.children.len() {
                self.push_child(next)?;
                return self.descend_first();
            }
        }
    }

    fn valid(&self) -> bool {
        self.stack.last().is_some_and(|f| f.node.value.is_some())
    }
}

impl RawCursor for PatriciaCursor<'_> {
    fn first(&mut self) -> Result<bool> {
        self.reset();
        self.descend_first()
    }

    fn last(&mut self) -> Result<bool> {
        self.reset();
        self.descend_last()
    }

    fn step(&mut self, forward: bool) -> Result<bool> {
        if !self.valid() {
            return Ok(false);
        }
        let saved = self.clone();
        let ok = if forward {
            if self.stack.last().unwrap().node.children.len() > 0 {
                self.push_child(0)?;
                self.descend_first()?
            } else {
                self.after_subtree()?
            }
        } else {
            loop {
                self.pop();
                let Some(top) = self.stack.last() else {
                    break false;
                };
                if top.child > 0 {
                    let i = top.child - 1;
                    self.push_child(i)?;
                    break self.descend_last()?;
                }
                if top.node.value.is_some() {
                    break true;
                }
            }
        };
        if !ok {
            *self = saved;
        }
        Ok(ok)
    }

    fn seek_range(&mut self, target: &[u8]) -> Result<bool> {
        let saved = self.clone();
        self.reset();
        let mut consumed = 0usize;
        let ok = loop {
            let top = self.stack.last().unwrap();
            let node_key = top.node.key.clone();
            let rest = &target[consumed..];
            let m = node_key
                .iter()
                .zip(rest)
                .take_while(|(a, b)| a == b)
                .count();
            if m < node_key.len() {
                // The node key diverges from (or extends past) the target.
                if m == rest.len() || node_key[m] > rest[m] {
                    break self.descend_first()?;
                }
                break self.after_subtree()?;
            }
            consumed += node_key.len();
            if consumed == target.len() {
                break self.descend_first()?;
            }
            let b = target[consumed];
            let idx = top.node.children.lower_bound(b);
            if idx == top.node.children.len() {
                break self.after_subtree()?;
            }
            let first = self.push_child(idx)?;
            if first > b {
                break self.descend_first()?;
            }
            consumed += 1;
        };
        if !ok {
            *self = saved;
        }
        Ok(ok)
    }

    fn seek_both_range(&mut self, key: &[u8], value: &[u8]) -> Result<bool> {
        // No duplicates: the pair (key, value) is found iff key matches and value >= value.
        if !self.seek_range(key)? {
            return Ok(false);
        }
        if self.key() == key && self.value() < value {
            return self.step(true);
        }
        Ok(true)
    }

    fn key(&self) -> &[u8] {
        &self.key
    }

    fn value(&self) -> &[u8] {
        self.stack
            .last()
            .and_then(|f| f.node.value.as_deref())
            .unwrap_or_default()
    }
}

/// Escapes a key or value for the duplicates encoding: `00 → 01 01`, `01 → 01 02`.
pub(crate) fn escape(src: &[u8], out: &mut Vec<u8>) {
    for &b in src {
        if b <= 1 {
            out.push(1);
            out.push(b + 1);
        } else {
            out.push(b);
        }
    }
}

/// Inverse of [`escape`].
pub(crate) fn unescape(src: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(src.len());
    let mut it = src.iter();
    while let Some(&b) = it.next() {
        if b == 1 {
            match it.next() {
                Some(&e @ (1 | 2)) => out.push(e - 1),
                _ => {
                    return Err(Error::Corrupted(
                        "bad escape in Patricia duplicate key".into(),
                    ));
                }
            }
        } else {
            out.push(b);
        }
    }
    Ok(out)
}

/// Patricia tree with duplicates (Java: `PatriciaTreeWithDuplicates`): each
/// pair is stored as the key `escape(key) 00 escape(value)` with the value
/// `varint(key.len())`.
#[derive(Debug, Clone)]
pub(crate) struct PatriciaDupCursor<'a> {
    inner: PatriciaCursor<'a>,
    key: Vec<u8>,
    value: Vec<u8>,
}

impl<'a> PatriciaDupCursor<'a> {
    pub fn new(log: &'a LogReader, root: &PatriciaRoot) -> Self {
        Self {
            inner: PatriciaCursor::new(log, root),
            key: Vec::new(),
            value: Vec::new(),
        }
    }

    fn decode(&mut self, ok: bool) -> Result<bool> {
        if !ok {
            return Ok(false);
        }
        let mut raw = unescape(self.inner.key())?;
        let (key_len, _) = read_varint(self.inner.value())?;
        let key_len = usize::try_from(key_len)
            .ok()
            .filter(|&k| k < raw.len() && raw[k] == 0)
            .ok_or_else(|| Error::Corrupted("bad Patricia duplicate entry".into()))?;
        self.value = raw.split_off(key_len + 1);
        raw.truncate(key_len);
        self.key = raw;
        Ok(true)
    }
}

impl RawCursor for PatriciaDupCursor<'_> {
    fn first(&mut self) -> Result<bool> {
        let ok = self.inner.first()?;
        self.decode(ok)
    }

    fn last(&mut self) -> Result<bool> {
        let ok = self.inner.last()?;
        self.decode(ok)
    }

    fn step(&mut self, forward: bool) -> Result<bool> {
        let ok = self.inner.step(forward)?;
        self.decode(ok)
    }

    fn seek_range(&mut self, key: &[u8]) -> Result<bool> {
        let mut k = Vec::with_capacity(key.len() + 4);
        escape(key, &mut k);
        let ok = self.inner.seek_range(&k)?;
        self.decode(ok)
    }

    fn seek_both_range(&mut self, key: &[u8], value: &[u8]) -> Result<bool> {
        let mut k = Vec::with_capacity(key.len() + value.len() + 5);
        escape(key, &mut k);
        k.push(0);
        escape(value, &mut k);
        let ok = self.inner.seek_range(&k)?;
        self.decode(ok)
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

/// Converts the children of `node` into an in-memory list.
fn mem_children(node: &mut Node) -> &mut Vec<(u8, PChild)> {
    if !matches!(node.children, Children::Mem(_)) {
        let list = (0..node.children.len())
            .map(|i| node.children.get(i))
            .collect();
        node.children = Children::Mem(list);
    }
    match &mut node.children {
        Children::Mem(v) => v,
        _ => unreachable!(),
    }
}

/// Turns a child reference into an in-memory node and returns it.
fn child_mut<'c>(
    log: &LogReader,
    slot: &'c mut PChild,
    expired: &mut Vec<u64>,
) -> Result<&'c mut Node> {
    if let PChild::Saved(a) = slot {
        let node = load_node(log, *a)?;
        expired.push(*a);
        *slot = PChild::Mem(Arc::new(node));
    }
    match slot {
        PChild::Mem(n) => Ok(Arc::make_mut(n)),
        PChild::Saved(_) => unreachable!(),
    }
}

fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    a.iter().zip(b).take_while(|(x, y)| x == y).count()
}

fn put_node(
    log: &LogReader,
    node: &mut Node,
    rest: &[u8],
    value: &[u8],
    expired: &mut Vec<u64>,
) -> Result<bool> {
    let m = common_prefix(&node.key, rest);
    if m < node.key.len() {
        // Split: a new node with the common prefix gets the old one as child.
        let old_key = node.key.clone();
        let mut lower = std::mem::replace(
            node,
            Node {
                key: old_key.slice(..m),
                value: None,
                children: Children::None,
            },
        );
        lower.key = old_key.slice(m + 1..);
        node.children = Children::Mem(vec![(old_key[m], PChild::Mem(Arc::new(lower)))]);
    }
    let rest = &rest[m..];
    if rest.is_empty() {
        let added = node.value.is_none();
        node.value = Some(Bytes::copy_from_slice(value));
        return Ok(added);
    }
    if node.key.is_empty() && node.value.is_none() && node.children.len() == 0 {
        // An empty node (the empty root) takes the whole key, like Java.
        node.key = Bytes::copy_from_slice(rest);
        node.value = Some(Bytes::copy_from_slice(value));
        node.children = Children::None;
        return Ok(true);
    }
    let b = rest[0];
    let list = mem_children(node);
    match list.binary_search_by_key(&b, |(x, _)| *x) {
        Ok(i) => {
            let child = child_mut(log, &mut list[i].1, expired)?;
            put_node(log, child, &rest[1..], value, expired)
        }
        Err(i) => {
            let leaf = Node {
                key: Bytes::copy_from_slice(&rest[1..]),
                value: Some(Bytes::copy_from_slice(value)),
                children: Children::None,
            };
            list.insert(i, (b, PChild::Mem(Arc::new(leaf))));
            Ok(true)
        }
    }
}

/// Outcome of a deletion below a node.
enum Deleted {
    NotFound,
    Done,
    /// The node lost its value and has no children: its parent removes it.
    RemoveMe,
}

/// Merges a node with its only child (Java: `mergeWithSingleChild`).
fn merge_with_single_child(log: &LogReader, node: &mut Node, expired: &mut Vec<u64>) -> Result<()> {
    let (b, child) = node.children.get(0);
    if let PChild::Saved(a) = child {
        expired.push(a);
    }
    let g = resolve(log, &child)?;
    let mut key = Vec::with_capacity(node.key.len() + 1 + g.key.len());
    key.extend_from_slice(&node.key);
    key.push(b);
    key.extend_from_slice(&g.key);
    *node = Node {
        key: key.into(),
        value: g.value,
        children: g.children,
    };
    Ok(())
}

/// Deletion with the rules of Java's `PatriciaTreeMutable.deleteImpl`.
fn delete_node(
    log: &LogReader,
    node: &mut Node,
    rest: &[u8],
    expired: &mut Vec<u64>,
) -> Result<Deleted> {
    let Some(rest) = rest.strip_prefix(node.key.as_ref()) else {
        return Ok(Deleted::NotFound);
    };
    if rest.is_empty() {
        if node.value.is_none() {
            return Ok(Deleted::NotFound);
        }
        if node.children.len() == 0 {
            return Ok(Deleted::RemoveMe);
        }
        node.value = None;
        if node.children.len() == 1 {
            merge_with_single_child(log, node, expired)?;
        }
        return Ok(Deleted::Done);
    }
    let b = rest[0];
    let list = mem_children(node);
    let Ok(i) = list.binary_search_by_key(&b, |(x, _)| *x) else {
        return Ok(Deleted::NotFound);
    };
    let child = child_mut(log, &mut list[i].1, expired)?;
    match delete_node(log, child, &rest[1..], expired)? {
        Deleted::RemoveMe => {
            list.remove(i);
            if node.value.is_none() && node.children.len() == 1 {
                merge_with_single_child(log, node, expired)?;
            }
            Ok(Deleted::Done)
        }
        other => Ok(other),
    }
}

/// `true` if a saved node below `child` lies in `[lo, hi)`; nodes are written
/// after their children, so subtrees whose top node lies below `lo` are skipped.
fn node_has(log: &LogReader, child: &PChild, lo: u64, hi: u64) -> Result<bool> {
    if let PChild::Saved(a) = child {
        if *a < lo {
            return Ok(false);
        }
        if *a < hi {
            return Ok(true);
        }
    }
    let n = resolve(log, child)?;
    for i in 0..n.children.len() {
        if node_has(log, &n.children.get(i).1, lo, hi)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Rewrites the children of `node` that are (or lead to) nodes in `[lo, hi)`.
fn reclaim_node(
    log: &LogReader,
    node: &mut Node,
    lo: u64,
    hi: u64,
    expired: &mut Vec<u64>,
) -> Result<()> {
    let n = node.children.len();
    let hits: Vec<usize> = (0..n)
        .map(|i| node_has(log, &node.children.get(i).1, lo, hi).map(|h| (i, h)))
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .filter_map(|(i, h)| h.then_some(i))
        .collect();
    if hits.is_empty() {
        return Ok(());
    }
    let list = mem_children(node);
    for i in hits {
        let child = child_mut(log, &mut list[i].1, expired)?;
        reclaim_node(log, child, lo, hi, expired)?;
    }
    Ok(())
}

/// A Patricia tree being modified in a write transaction.
#[derive(Debug, Clone)]
pub(crate) struct PatriciaMut {
    pub root: Arc<Node>,
    pub size: u64,
    /// Root record of the committed tree this one started from.
    pub origin: Option<u64>,
    modified: bool,
    /// Records made unreachable by the modifications.
    pub expired: Vec<u64>,
}

impl PatriciaMut {
    /// Empty tree.
    pub fn empty() -> Self {
        Self {
            root: Arc::new(Node {
                key: Bytes::new(),
                value: None,
                children: Children::None,
            }),
            size: 0,
            origin: None,
            modified: true,
            expired: Vec::new(),
        }
    }

    /// Copy-on-write view of the committed tree with root record `address`.
    pub fn from_root(log: &LogReader, address: u64) -> Result<Self> {
        let (size, node) = load_root(log, address)?;
        Ok(Self {
            root: Arc::new(node),
            size,
            origin: Some(address),
            modified: false,
            expired: Vec::new(),
        })
    }

    fn get(&self, log: &LogReader, key: &[u8]) -> Result<Option<Vec<u8>>> {
        let mut c = PatriciaCursor::new(log, &PatriciaRoot::of(self));
        if c.seek_range(key)? && c.key() == key {
            return Ok(Some(c.value().to_vec()));
        }
        Ok(None)
    }

    /// Puts `key` → `value`, replacing a previous value. Returns `true` if
    /// the tree changed.
    pub fn put(&mut self, log: &LogReader, key: &[u8], value: &[u8]) -> Result<bool> {
        if self.get(log, key)?.as_deref() == Some(value) {
            return Ok(false);
        }
        let root = Arc::make_mut(&mut self.root);
        if put_node(log, root, key, value, &mut self.expired)? {
            self.size += 1;
        }
        self.modified = true;
        Ok(true)
    }

    /// Deletes `key`. Returns `true` if it existed.
    pub fn delete(&mut self, log: &LogReader, key: &[u8]) -> Result<bool> {
        if self.get(log, key)?.is_none() {
            return Ok(false);
        }
        let root = Arc::make_mut(&mut self.root);
        match delete_node(log, root, key, &mut self.expired)? {
            Deleted::NotFound => {
                return Err(Error::Corrupted(
                    "key found by lookup but not by delete".into(),
                ));
            }
            Deleted::Done => {}
            Deleted::RemoveMe => {
                // The root has no parent: it keeps existing, empty.
                root.value = None;
                root.key = Bytes::new();
            }
        }
        self.size -= 1;
        self.modified = true;
        Ok(true)
    }

    /// Duplicates: adds the pair as `escape(key) 00 escape(value)` →
    /// `varint(key.len())`. Returns `true` if it was new.
    pub fn put_dup(&mut self, log: &LogReader, key: &[u8], value: &[u8]) -> Result<bool> {
        let mut composite = Vec::with_capacity(key.len() + value.len() + 4);
        escape(key, &mut composite);
        composite.push(0);
        escape(value, &mut composite);
        let mut len = Vec::with_capacity(5);
        write_varint(&mut len, key.len() as u64);
        if self.get(log, &composite)?.is_some() {
            return Ok(false);
        }
        self.put(log, &composite, &len)
    }

    /// Duplicates: deletes one pair, or all pairs of `key`. Returns the
    /// number of pairs removed.
    pub fn delete_dup(&mut self, log: &LogReader, key: &[u8], value: Option<&[u8]>) -> Result<u64> {
        let mut prefix = Vec::with_capacity(key.len() + 4);
        escape(key, &mut prefix);
        prefix.push(0);
        if let Some(v) = value {
            escape(v, &mut prefix);
            return Ok(u64::from(self.delete(log, &prefix)?));
        }
        let mut victims = Vec::new();
        let mut c = PatriciaCursor::new(log, &PatriciaRoot::of(self));
        let mut ok = c.seek_range(&prefix)?;
        while ok && c.key().starts_with(&prefix) {
            victims.push(c.key().to_vec());
            ok = c.step(true)?;
        }
        for k in &victims {
            self.delete(log, k)?;
        }
        Ok(victims.len() as u64)
    }

    /// `true` if nothing was modified since [`from_root`](Self::from_root).
    pub fn is_unmodified(&self) -> bool {
        !self.modified && self.origin.is_some()
    }

    /// Calls `f` with the address of every record of the committed part of
    /// the tree (root record and saved nodes).
    pub fn walk_addresses(&self, log: &LogReader, f: &mut dyn FnMut(u64)) -> Result<()> {
        if let (false, Some(a)) = (self.modified, self.origin) {
            f(a);
        }
        let mut todo: Vec<PChild> = (0..self.root.children.len())
            .map(|i| self.root.children.get(i).1)
            .collect();
        while let Some(c) = todo.pop() {
            if let PChild::Saved(a) = c {
                f(a);
            }
            let n = resolve(log, &c)?;
            todo.extend((0..n.children.len()).map(|i| n.children.get(i).1));
        }
        Ok(())
    }

    /// Marks every node with an address in `[lo, hi)` for rewriting (Java:
    /// `reclaimByTreeIteration`). Returns `true` if the tree changed.
    pub fn reclaim(&mut self, log: &LogReader, lo: u64, hi: u64) -> Result<bool> {
        let origin_in = self.origin.is_some_and(|a| a >= lo && a < hi);
        let inner = (0..self.root.children.len())
            .map(|i| node_has(log, &self.root.children.get(i).1, lo, hi))
            .collect::<Result<Vec<bool>>>()?
            .into_iter()
            .any(|b| b);
        if !origin_in && !inner {
            return Ok(false);
        }
        let root = Arc::make_mut(&mut self.root);
        reclaim_node(log, root, lo, hi, &mut self.expired)?;
        self.modified = true;
        Ok(true)
    }

    /// Writes all modified nodes (children before parents, v1 children) and
    /// the root; returns the root address (Java: `PatriciaTreeMutable.save`).
    pub fn save(&mut self, log: &LogReader, w: &mut LogWriter, structure_id: u32) -> Result<u64> {
        if let (true, Some(a)) = (self.is_unmodified(), self.origin) {
            return Ok(a);
        }
        if let Some(a) = self.origin {
            self.expired.push(a);
        }
        let mut s = PatriciaSaver {
            log,
            w,
            structure_id,
            start: None,
        };
        let (body, bits) = s.body(&self.root)?;
        let kind = NODE_BASE_TYPE + bits + ROOT;
        let mut prelim = Vec::with_capacity(9);
        write_varint(&mut prelim, self.size);
        let concat = |parts: &[&[u8]]| parts.concat();
        let Some(start) = s.start else {
            // Root only: no back-reference.
            return s
                .w
                .write(log, kind, structure_id, &concat(&[&prelim, &body]));
        };
        let single_file = s.w.is_last_file_address(start);
        if single_file
            && let Some(a) =
                s.w.try_write(log, kind, structure_id, &concat(&[&prelim, &body]))?
        {
            return Ok(a);
        }
        let kind = kind + ROOT_WITH_BACK_REF;
        let with_offset = |w: &LogWriter| {
            let mut off = Vec::with_capacity(9);
            write_varint(&mut off, w.high() - start);
            concat(&[&prelim, &off, &body])
        };
        let data = with_offset(s.w);
        let first = if single_file {
            s.w.write_continuously(log, kind, structure_id, &data)?
        } else {
            s.w.try_write(log, kind, structure_id, &data)?
        };
        if let Some(a) = first {
            return Ok(a);
        }
        let too_large = || Error::InvalidArgument("Patricia root record too large".into());
        if single_file {
            return Err(too_large());
        }
        let data = with_offset(s.w);
        s.w.write_continuously(log, kind, structure_id, &data)?
            .ok_or_else(too_large)
    }
}

struct PatriciaSaver<'a, 'w> {
    log: &'a LogReader,
    w: &'w mut LogWriter,
    structure_id: u32,
    /// Address of the first non-root node written.
    start: Option<u64>,
}

impl PatriciaSaver<'_, '_> {
    fn node(&mut self, child: &PChild) -> Result<u64> {
        let PChild::Mem(n) = child else {
            let PChild::Saved(a) = child else {
                unreachable!()
            };
            return Ok(*a);
        };
        let (body, bits) = self.body(n)?;
        let a = self
            .w
            .write(self.log, NODE_BASE_TYPE + bits, self.structure_id, &body)?;
        self.start.get_or_insert(a);
        Ok(a)
    }

    /// Saves the children of `node` and encodes it: `(body, type bits)`.
    fn body(&mut self, node: &Node) -> Result<(Vec<u8>, u8)> {
        // Java pushes the unsaved children on a stack and saves the top
        // first: children are written from the largest first byte down.
        let n = node.children.len();
        let mut children = vec![(0u8, 0u64); n];
        for i in (0..n).rev() {
            let (b, c) = node.children.get(i);
            children[i] = (b, self.node(&c)?);
        }
        let mut bits = 0;
        let mut out = Vec::new();
        if !node.key.is_empty() {
            bits |= HAS_KEY;
            write_varint(&mut out, node.key.len() as u64);
            out.extend_from_slice(&node.key);
        }
        if let Some(v) = &node.value {
            bits |= HAS_VALUE;
            write_varint(&mut out, v.len() as u64);
            out.extend_from_slice(v);
        }
        if !children.is_empty() {
            bits |= HAS_CHILDREN;
            let addrs: Vec<u64> = children.iter().map(|c| c.1).collect();
            let width = long_array_width(&addrs);
            write_varint(&mut out, ((children.len() as u64) << 3) + width as u64 - 1);
            for (b, a) in children {
                out.push(b);
                write_unsigned_be(&mut out, a, width);
            }
        }
        Ok((out, bits))
    }
}

/// Checks Patricia invariants below the root (tests only): every non-root
/// node without a value has at least two children.
#[cfg(test)]
pub(crate) fn check_invariants(log: &LogReader, tree: &PatriciaMut) -> Result<()> {
    let mut todo: Vec<Node> = (0..tree.root.children.len())
        .map(|i| resolve(log, &tree.root.children.get(i).1))
        .collect::<Result<_>>()?;
    while let Some(n) = todo.pop() {
        if n.value.is_none() && n.children.len() < 2 {
            return Err(Error::Corrupted(format!(
                "node {:?} without value has {} children",
                n.key,
                n.children.len()
            )));
        }
        for i in 0..n.children.len() {
            todo.push(resolve(log, &n.children.get(i).1)?);
        }
    }
    Ok(())
}

/// Counts nodes per children layout in the tree rooted at `root` (tests only).
#[cfg(test)]
pub(crate) fn layout_stats(
    log: &LogReader,
    root: u64,
) -> Result<std::collections::BTreeMap<&'static str, usize>> {
    let mut stats = std::collections::BTreeMap::new();
    let mut todo = vec![load_root(log, root)?.1];
    while let Some(node) = todo.pop() {
        let name = match &node.children {
            Children::None | Children::Mem(_) => continue,
            Children::V1 { .. } => "v1",
            Children::Sparse { .. } => "sparse",
            Children::Bitset { .. } => "bitset",
            Children::Complete { .. } => "complete",
        };
        *stats.entry(name).or_insert(0) += 1;
        for i in 0..node.children.len() {
            todo.push(resolve(log, &node.children.get(i).1)?);
        }
    }
    Ok(stats)
}
