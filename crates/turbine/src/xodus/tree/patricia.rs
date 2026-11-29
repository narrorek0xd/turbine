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
use crate::xodus::codec::read_varint;
use crate::xodus::error::{Error, Result};
use crate::xodus::logfile::LogReader;
use bytes::Bytes;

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

/// Children table of a node, decoded lazily from the record bytes.
#[derive(Debug, Clone)]
enum Children {
    None,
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
    fn len(&self) -> usize {
        match self {
            Self::None => 0,
            Self::V1 { count, .. } | Self::Sparse { count, .. } | Self::Bitset { count, .. } => {
                *count
            }
            Self::Complete { .. } => 256,
        }
    }

    /// `(first byte, address)` of child `i` in ascending byte order.
    fn get(&self, i: usize) -> (u8, u64) {
        match self {
            Self::None => unreachable!("node has no children"),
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
    fn lower_bound(&self, b: u8) -> usize {
        match self {
            Self::None => 0,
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
                    if self.get(mid).0 < b {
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

/// A parsed node.
#[derive(Debug, Clone)]
struct Node {
    key: Bytes,
    value: Option<Bytes>,
    children: Children,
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

/// Immutable Patricia tree root.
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
}

#[derive(Debug, Clone)]
struct Frame {
    node: Node,
    /// Index of the child we descended into (meaningful for non-top frames).
    child: usize,
    /// Length of the key buffer up to and including this node's key suffix.
    key_len: usize,
}

/// Cursor over an immutable Patricia tree (no duplicates decoding).
#[derive(Debug, Clone)]
pub(crate) struct PatriciaCursor<'a> {
    log: &'a LogReader,
    root: Node,
    stack: Vec<Frame>,
    key: Vec<u8>,
}

impl<'a> PatriciaCursor<'a> {
    pub fn new(log: &'a LogReader, root: &PatriciaRoot) -> Self {
        Self {
            log,
            root: root.node.clone(),
            stack: Vec::new(),
            key: Vec::new(),
        }
    }

    fn push(&mut self, node: Node, first_byte: Option<u8>) {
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
        let (b, addr) = top.node.children.get(index);
        let child = load_node(self.log, addr)?;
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
            Children::None => continue,
            Children::V1 { .. } => "v1",
            Children::Sparse { .. } => "sparse",
            Children::Bitset { .. } => "bitset",
            Children::Complete { .. } => "complete",
        };
        *stats.entry(name).or_insert(0) += 1;
        for i in 0..node.children.len() {
            todo.push(load_node(log, node.children.get(i).1)?);
        }
    }
    Ok(stats)
}
