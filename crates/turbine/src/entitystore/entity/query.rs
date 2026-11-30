//! Query plans (Java: the `EntityIterable` implementations in
//! `jetbrains.exodus.entitystore.iterate`).
//!
//! A [`Plan`] is an immutable tree built without touching data; it is
//! evaluated when its result is first needed, into the list of entity ids in
//! Java's iteration order, and the result is cached (see `cache.rs`).
//!
//! The order and multiplicity of results follow Java's non-cached iterators:
//! every node is either *sorted by id* (`isSortedById`) or not, and binary
//! operators pick Java's algorithm from those flags (merge of sorted streams,
//! or filtering one side by the id set of the other). Commutative operators
//! swap their operands by depth like `BinaryOperatorEntityIterable`.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use super::cache::Dep;
use super::handle::{Entity, EntityIterable};
use super::store::{EntityId, all_idx, reverse, value_idx};
use super::txn::{Dict, StoreTransaction, int_entry, link_value};
use super::value::PropertyValue;
use super::value::Value;
use crate::entitystore::codec;
use crate::entitystore::env::StoreConfig;
use crate::entitystore::error::{Error, Result};

/// Sort direction of [`EntityIterable::sorted_by`](super::EntityIterable::sorted_by).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Sort {
    /// Ascending (smallest value first).
    Asc,
    /// Descending.
    Desc,
}

#[derive(Debug, Clone)]
pub(crate) enum Node {
    /// Java's `EntityIterableBase.EMPTY`: unknown type, property or link.
    Empty,
    All(i32),
    PropEq {
        type_id: i32,
        prop_id: i32,
        value: Value,
    },
    PropRange {
        type_id: i32,
        prop_id: i32,
        min: Value,
        max: Value,
    },
    WithProp(i32, i32),
    WithBlob(i32, i32),
    WithLinks(i32, i32),
    /// Targets of one entity's link (`EntityFromLinksIterable`).
    LinksFrom(EntityId, i32),
    /// Entities of `type_id` linking to any of `targets` (`findLinks`).
    LinksTo {
        type_id: i32,
        link_id: i32,
        targets: Arc<[EntityId]>,
    },
    Union(PlanRef, PlanRef),
    Intersect(PlanRef, PlanRef),
    Minus(PlanRef, PlanRef),
    Concat(PlanRef, PlanRef),
    Sort {
        type_id: i32,
        prop_id: i32,
        asc: bool,
        source: PlanRef,
    },
    Skip(u64, PlanRef),
    Take(u64, PlanRef),
    Reverse(PlanRef),
    Distinct(PlanRef),
}

/// A node with Java's static properties.
#[derive(Debug)]
pub(crate) struct Plan {
    pub(crate) node: Node,
    depth: u32,
    sorted: bool,
    /// Entity type of all results, if known (`EntityIterableHandle.getEntityTypeId`).
    pub(crate) type_id: Option<i32>,
}

pub(crate) type PlanRef = Arc<Plan>;

fn leaf(node: Node, sorted: bool, type_id: Option<i32>) -> PlanRef {
    Arc::new(Plan {
        node,
        depth: 1,
        sorted,
        type_id,
    })
}

fn same_type(a: &Plan, b: &Plan) -> Option<i32> {
    match (a.type_id, b.type_id) {
        (Some(x), Some(y)) if x == y => Some(x),
        _ => None,
    }
}

impl Plan {
    pub(crate) fn empty() -> PlanRef {
        leaf(Node::Empty, true, None)
    }

    pub(crate) fn is_empty_constant(&self) -> bool {
        matches!(self.node, Node::Empty)
    }

    pub(crate) fn all(type_id: i32) -> PlanRef {
        leaf(Node::All(type_id), true, Some(type_id))
    }

    pub(crate) fn prop_eq(type_id: i32, prop_id: i32, value: Value) -> PlanRef {
        let value = value.lower_cased();
        leaf(
            Node::PropEq {
                type_id,
                prop_id,
                value,
            },
            true,
            Some(type_id),
        )
    }

    pub(crate) fn prop_range(type_id: i32, prop_id: i32, min: Value, max: Value) -> PlanRef {
        leaf(
            Node::PropRange {
                type_id,
                prop_id,
                min: min.lower_cased(),
                max: max.lower_cased(),
            },
            false,
            Some(type_id),
        )
    }

    pub(crate) fn with_prop(type_id: i32, prop_id: i32) -> PlanRef {
        leaf(Node::WithProp(type_id, prop_id), true, Some(type_id))
    }

    pub(crate) fn with_blob(type_id: i32, blob_id: i32) -> PlanRef {
        leaf(Node::WithBlob(type_id, blob_id), true, Some(type_id))
    }

    pub(crate) fn with_links(type_id: i32, link_id: i32) -> PlanRef {
        leaf(Node::WithLinks(type_id, link_id), true, Some(type_id))
    }

    pub(crate) fn links_from(source: EntityId, link_id: i32) -> PlanRef {
        leaf(Node::LinksFrom(source, link_id), true, None)
    }

    /// `findLinks` over several targets: Java builds a balanced tree of
    /// unions of single-target iterables; its depth is kept.
    pub(crate) fn links_to(type_id: i32, link_id: i32, targets: Vec<EntityId>) -> PlanRef {
        if targets.is_empty() {
            return Self::empty();
        }
        let n = targets.len();
        let depth = if n == 1 {
            1
        } else {
            1 + (usize::BITS - (n - 1).leading_zeros())
        };
        Arc::new(Plan {
            node: Node::LinksTo {
                type_id,
                link_id,
                targets: targets.into(),
            },
            depth,
            sorted: true,
            type_id: Some(type_id),
        })
    }

    fn binary(node: Node, a: &Plan, b: &Plan, sorted: bool) -> PlanRef {
        Arc::new(Plan {
            depth: a.depth.max(b.depth) + 1,
            sorted,
            type_id: same_type(a, b),
            node,
        })
    }

    /// Operands of a commutative operator: the deeper one goes right.
    fn commutative(a: &PlanRef, b: &PlanRef) -> (PlanRef, PlanRef) {
        if a.depth > b.depth {
            (b.clone(), a.clone())
        } else {
            (a.clone(), b.clone())
        }
    }

    pub(crate) fn union(a: &PlanRef, b: &PlanRef) -> PlanRef {
        if a.is_empty_constant() {
            return b.clone();
        }
        if b.is_empty_constant() {
            return a.clone();
        }
        let (x, y) = Self::commutative(a, b);
        Self::binary(Node::Union(x.clone(), y.clone()), &x, &y, true)
    }

    pub(crate) fn intersect(a: &PlanRef, b: &PlanRef) -> PlanRef {
        if a.is_empty_constant() || b.is_empty_constant() {
            return Self::empty();
        }
        let (x, y) = Self::commutative(a, b);
        let sorted = x.sorted || y.sorted;
        Self::binary(Node::Intersect(x.clone(), y.clone()), &x, &y, sorted)
    }

    pub(crate) fn minus(a: &PlanRef, b: &PlanRef) -> PlanRef {
        if a.is_empty_constant() {
            return Self::empty();
        }
        if b.is_empty_constant() {
            return a.clone();
        }
        Self::binary(Node::Minus(a.clone(), b.clone()), a, b, a.sorted)
    }

    pub(crate) fn concat(a: &PlanRef, b: &PlanRef) -> PlanRef {
        if a.is_empty_constant() {
            return b.clone();
        }
        if b.is_empty_constant() {
            return a.clone();
        }
        // Java builds right-oriented trees.
        if let Node::Concat(l, r) = &a.node {
            let right = Self::binary(Node::Concat(r.clone(), b.clone()), r, b, false);
            return Self::binary(Node::Concat(l.clone(), right.clone()), l, &right, false);
        }
        Self::binary(Node::Concat(a.clone(), b.clone()), a, b, false)
    }

    fn decorator(node: Node, source: &Plan, sorted: bool, type_id: Option<i32>) -> PlanRef {
        Arc::new(Plan {
            node,
            depth: source.depth + 1,
            sorted,
            type_id,
        })
    }

    pub(crate) fn skip(a: &PlanRef, n: u64) -> PlanRef {
        if n == 0 || a.is_empty_constant() {
            return a.clone();
        }
        Self::decorator(Node::Skip(n, a.clone()), a, a.sorted, a.type_id)
    }

    pub(crate) fn take(a: &PlanRef, n: u64) -> PlanRef {
        if n == 0 || a.is_empty_constant() {
            return Self::empty();
        }
        Self::decorator(Node::Take(n, a.clone()), a, a.sorted, a.type_id)
    }

    pub(crate) fn reverse(a: &PlanRef) -> PlanRef {
        if a.is_empty_constant() {
            return a.clone();
        }
        Self::decorator(Node::Reverse(a.clone()), a, false, a.type_id)
    }

    pub(crate) fn distinct(a: &PlanRef) -> PlanRef {
        if a.is_empty_constant() {
            return a.clone();
        }
        Self::decorator(Node::Distinct(a.clone()), a, a.sorted, a.type_id)
    }

    /// `PersistentStoreTransaction.sort`: an unknown type gives EMPTY, an
    /// unknown property returns the source unchanged.
    pub(crate) fn sort(
        type_id: Option<i32>,
        prop_id: Option<i32>,
        source: &PlanRef,
        sort: Sort,
    ) -> PlanRef {
        let Some(type_id) = type_id else {
            return Self::empty();
        };
        let Some(prop_id) = prop_id else {
            return source.clone();
        };
        if source.is_empty_constant() {
            return source.clone();
        }
        Self::decorator(
            Node::Sort {
                type_id,
                prop_id,
                asc: sort == Sort::Asc,
                source: source.clone(),
            },
            source,
            false,
            Some(type_id),
        )
    }

    /// Plans whose results are worth caching (Java does not cache `skip`
    /// and `take`).
    fn cacheable(&self) -> bool {
        !matches!(self.node, Node::Empty | Node::Skip(..) | Node::Take(..))
    }

    /// Canonical byte encoding, the cache key.
    fn key(&self, out: &mut Vec<u8>) {
        fn id(out: &mut Vec<u8>, v: i64) {
            out.extend_from_slice(&v.to_be_bytes());
        }
        fn value(out: &mut Vec<u8>, v: &Value) {
            let mut data = Vec::new();
            // Only scalars reach a plan; a failure leaves a distinct marker.
            if v.write_data(&mut data).is_err() {
                data.clear();
            }
            out.push(v.type_id());
            id(out, data.len() as i64);
            out.extend_from_slice(&data);
        }
        match &self.node {
            Node::Empty => out.push(0),
            Node::All(t) => {
                out.push(1);
                id(out, i64::from(*t));
            }
            Node::PropEq {
                type_id,
                prop_id,
                value: v,
            } => {
                out.push(2);
                id(out, i64::from(*type_id));
                id(out, i64::from(*prop_id));
                value(out, v);
            }
            Node::PropRange {
                type_id,
                prop_id,
                min,
                max,
            } => {
                out.push(3);
                id(out, i64::from(*type_id));
                id(out, i64::from(*prop_id));
                value(out, min);
                value(out, max);
            }
            Node::WithProp(t, f) | Node::WithBlob(t, f) | Node::WithLinks(t, f) => {
                out.push(match self.node {
                    Node::WithProp(..) => 4,
                    Node::WithBlob(..) => 5,
                    _ => 6,
                });
                id(out, i64::from(*t));
                id(out, i64::from(*f));
            }
            Node::LinksFrom(e, l) => {
                out.push(7);
                id(out, i64::from(e.type_id));
                id(out, e.local_id);
                id(out, i64::from(*l));
            }
            Node::LinksTo {
                type_id,
                link_id,
                targets,
            } => {
                out.push(8);
                id(out, i64::from(*type_id));
                id(out, i64::from(*link_id));
                id(out, targets.len() as i64);
                for t in targets.iter() {
                    id(out, i64::from(t.type_id));
                    id(out, t.local_id);
                }
            }
            Node::Union(a, b) | Node::Intersect(a, b) | Node::Minus(a, b) | Node::Concat(a, b) => {
                out.push(match self.node {
                    Node::Union(..) => 9,
                    Node::Intersect(..) => 10,
                    Node::Minus(..) => 11,
                    _ => 12,
                });
                a.key(out);
                b.key(out);
            }
            Node::Sort {
                type_id,
                prop_id,
                asc,
                source,
            } => {
                out.push(13);
                id(out, i64::from(*type_id));
                id(out, i64::from(*prop_id));
                out.push(u8::from(*asc));
                source.key(out);
            }
            Node::Skip(n, a) | Node::Take(n, a) => {
                out.push(if matches!(self.node, Node::Skip(..)) {
                    14
                } else {
                    15
                });
                id(out, *n as i64);
                a.key(out);
            }
            Node::Reverse(a) => {
                out.push(16);
                a.key(out);
            }
            Node::Distinct(a) => {
                out.push(17);
                a.key(out);
            }
        }
    }

    /// Data the plan reads.
    fn deps(&self, out: &mut BTreeSet<Dep>) {
        match &self.node {
            Node::Empty => {}
            Node::All(t) => {
                out.insert(Dep::Entities(*t));
            }
            Node::PropEq {
                type_id, prop_id, ..
            }
            | Node::PropRange {
                type_id, prop_id, ..
            } => {
                out.insert(Dep::Prop(*type_id, *prop_id));
            }
            Node::WithProp(t, p) => {
                out.insert(Dep::Prop(*t, *p));
            }
            Node::WithBlob(t, b) => {
                out.insert(Dep::Blob(*t, *b));
            }
            Node::WithLinks(t, _) => {
                out.insert(Dep::Links(*t));
            }
            Node::LinksFrom(e, _) => {
                out.insert(Dep::Links(e.type_id));
            }
            Node::LinksTo { type_id, .. } => {
                out.insert(Dep::Links(*type_id));
            }
            Node::Union(a, b) | Node::Intersect(a, b) | Node::Minus(a, b) | Node::Concat(a, b) => {
                a.deps(out);
                b.deps(out);
            }
            Node::Sort {
                type_id,
                prop_id,
                source,
                ..
            } => {
                out.insert(Dep::Prop(*type_id, *prop_id));
                source.deps(out);
            }
            Node::Skip(_, a) | Node::Take(_, a) | Node::Reverse(a) | Node::Distinct(a) => {
                a.deps(out);
            }
        }
    }
}

/// `PersistentEntityId.compareTo`: by type id, then local id.
fn cmp_id(a: &EntityId, b: &EntityId) -> Ordering {
    a.type_id.cmp(&b.type_id).then(a.local_id.cmp(&b.local_id))
}

fn sorted_copy(v: &[EntityId]) -> Vec<EntityId> {
    let mut out = v.to_vec();
    out.sort_by(cmp_id);
    out
}

/// `UnionIterable.SortedIterator`.
fn merge_union(a: &[EntityId], b: &[EntityId]) -> Vec<EntityId> {
    let mut out = Vec::with_capacity(a.len().max(b.len()));
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        if i == a.len() {
            out.push(b[j]);
            j += 1;
        } else if j == b.len() {
            out.push(a[i]);
            i += 1;
        } else {
            match cmp_id(&a[i], &b[j]) {
                Ordering::Less => {
                    out.push(a[i]);
                    i += 1;
                }
                Ordering::Greater => {
                    out.push(b[j]);
                    j += 1;
                }
                Ordering::Equal => {
                    out.push(a[i]);
                    i += 1;
                    j += 1;
                }
            }
        }
    }
    out
}

/// `IntersectionIterable.SortedIterator`.
fn merge_intersect(a: &[EntityId], b: &[EntityId]) -> Vec<EntityId> {
    let mut out = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        match cmp_id(&a[i], &b[j]) {
            Ordering::Less => i += 1,
            Ordering::Greater => j += 1,
            Ordering::Equal => {
                out.push(a[i]);
                i += 1;
                j += 1;
            }
        }
    }
    out
}

/// `MinusIterable.SortedIterator`.
fn merge_minus(a: &[EntityId], b: &[EntityId]) -> Vec<EntityId> {
    let mut out = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < a.len() {
        if j == b.len() {
            out.push(a[i]);
            i += 1;
            continue;
        }
        match cmp_id(&a[i], &b[j]) {
            Ordering::Less => {
                out.push(a[i]);
                i += 1;
            }
            Ordering::Greater => j += 1,
            Ordering::Equal => {
                i += 1;
                j += 1;
            }
        }
    }
    out
}

fn filter(iterated: &[EntityId], set: &[EntityId], keep_members: bool) -> Vec<EntityId> {
    let set: HashSet<EntityId> = set.iter().copied().collect();
    iterated
        .iter()
        .copied()
        .filter(|id| set.contains(id) == keep_members)
        .collect()
}

fn read_local(buf: &[u8]) -> Result<i64> {
    Ok(codec::read_compressed_u64(buf)?.0 as i64)
}

impl StoreTransaction<'_> {
    /// Result of a plan, from the cache if possible.
    pub(crate) fn evaluate(&self, plan: &Plan) -> Result<Arc<[EntityId]>> {
        if !plan.cacheable() {
            return Ok(self.compute(plan)?.into());
        }
        let mut deps = BTreeSet::new();
        plan.deps(&mut deps);
        let deps: Vec<Dep> = deps.into_iter().collect();
        let versions = self.cache_versions(&deps);
        let cache = self.store().query_cache();
        let mut key = Vec::new();
        if let Some(v) = &versions {
            plan.key(&mut key);
            if let Some(ids) = cache.get(&key, v) {
                return Ok(ids);
            }
        }
        let ids: Arc<[EntityId]> = self.compute(plan)?.into();
        if let Some(v) = &versions {
            cache.put(key, &deps, v, ids.clone());
        }
        Ok(ids)
    }

    fn compute(&self, plan: &Plan) -> Result<Vec<EntityId>> {
        let names = &self.store().names;
        Ok(match &plan.node {
            Node::Empty => Vec::new(),
            Node::All(t) => {
                let mut out = Vec::new();
                if let Some(s) = self.table(
                    &names.entities(*t),
                    StoreConfig::WithoutDuplicatesWithPrefixing,
                    false,
                )? {
                    let mut c = s.open_cursor(self.env_txn())?;
                    while c.next()? {
                        out.push(EntityId::new(*t, read_local(c.key())?));
                    }
                }
                out
            }
            Node::PropEq {
                type_id,
                prop_id,
                value,
            } => {
                let mut out = Vec::new();
                let idx = value_idx(&names.properties(*type_id), *prop_id);
                if let Some(s) = self.table(&idx, StoreConfig::WithDuplicates, false)? {
                    let mut c = s.open_cursor(self.env_txn())?;
                    if c.seek_key(&value.index_key()?)? {
                        loop {
                            out.push(EntityId::new(*type_id, read_local(c.value())?));
                            if !c.next_dup()? {
                                break;
                            }
                        }
                    }
                }
                out
            }
            Node::PropRange {
                type_id,
                prop_id,
                min,
                max,
            } => {
                let mut out = Vec::new();
                let idx = value_idx(&names.properties(*type_id), *prop_id);
                if let Some(s) = self.table(&idx, StoreConfig::WithDuplicates, false)? {
                    let t = min.type_id();
                    let mut c = s.open_cursor(self.env_txn())?;
                    let mut found = c.seek_range(&min.index_key()?)?;
                    while found {
                        let Ok(v) = Value::from_index_key(t, c.key()) else {
                            break;
                        };
                        // Java: `max.compareTo(key) >= 0`.
                        if matches!(max.java_compare_to(&v), None | Some(Ordering::Less)) {
                            break;
                        }
                        out.push(EntityId::new(*type_id, read_local(c.value())?));
                        found = c.next()?;
                    }
                }
                out
            }
            Node::WithProp(t, f) => self.field_index(*t, &all_idx(&names.properties(*t)), *f)?,
            Node::WithBlob(t, f) => self.field_index(*t, &all_idx(&names.blobs(*t)), *f)?,
            Node::WithLinks(t, f) => self.field_index(*t, &all_idx(&names.links(*t)), *f)?,
            Node::LinksFrom(source, link_id) => self.link_targets(*source, *link_id)?,
            Node::LinksTo {
                type_id,
                link_id,
                targets,
            } => {
                let mut all = BTreeSet::new();
                let rev = reverse(&names.links(*type_id));
                if let Some(s) =
                    self.table(&rev, StoreConfig::WithDuplicatesWithPrefixing, false)?
                {
                    let mut c = s.open_cursor(self.env_txn())?;
                    for target in targets.iter() {
                        if c.seek_key(&link_value(*link_id, *target))? {
                            loop {
                                all.insert(read_local(c.value())?);
                                if !c.next_dup()? {
                                    break;
                                }
                            }
                        }
                    }
                }
                all.into_iter()
                    .map(|l| EntityId::new(*type_id, l))
                    .collect()
            }
            Node::Union(a, b) => {
                let (x, y) = (self.evaluate(a)?, self.evaluate(b)?);
                let x = if a.sorted {
                    x.to_vec()
                } else {
                    sorted_copy(&x)
                };
                let y = if b.sorted {
                    y.to_vec()
                } else {
                    sorted_copy(&y)
                };
                merge_union(&x, &y)
            }
            Node::Intersect(a, b) => {
                let (x, y) = (self.evaluate(a)?, self.evaluate(b)?);
                match (a.sorted, b.sorted) {
                    (true, true) => merge_intersect(&x, &y),
                    // Iterate the sorted side, test membership in the other.
                    (true, false) => filter(&x, &y, true),
                    _ => filter(&y, &x, true),
                }
            }
            Node::Minus(a, b) => {
                let (x, y) = (self.evaluate(a)?, self.evaluate(b)?);
                if a.sorted && b.sorted {
                    merge_minus(&x, &y)
                } else {
                    filter(&x, &y, false)
                }
            }
            Node::Concat(a, b) => {
                let mut out = self.evaluate(a)?.to_vec();
                out.extend_from_slice(&self.evaluate(b)?);
                out
            }
            Node::Sort {
                type_id,
                prop_id,
                asc,
                source,
            } => self.sort_by_index(*type_id, *prop_id, *asc, &self.evaluate(source)?)?,
            Node::Skip(n, a) => {
                let x = self.evaluate(a)?;
                x.get(usize::try_from(*n).unwrap_or(usize::MAX)..)
                    .unwrap_or_default()
                    .to_vec()
            }
            Node::Take(n, a) => {
                let x = self.evaluate(a)?;
                x[..x.len().min(usize::try_from(*n).unwrap_or(usize::MAX))].to_vec()
            }
            Node::Reverse(a) => match &a.node {
                // `EntityReverseIterable` uses the source's own reverse
                // iterator where one exists; only the range one differs from
                // a plain reversal (SPEC-ERRATA 51).
                Node::PropRange {
                    type_id,
                    prop_id,
                    min,
                    max,
                } => self.range_reverse(*type_id, *prop_id, min, max)?,
                // The reverse of a reverse iterates the source forwards.
                Node::Reverse(inner) => self.evaluate(inner)?.to_vec(),
                _ => {
                    let mut out = self.evaluate(a)?.to_vec();
                    out.reverse();
                    out
                }
            },
            Node::Distinct(a) => {
                let x = self.evaluate(a)?;
                if a.sorted {
                    let mut out = x.to_vec();
                    out.dedup();
                    out
                } else {
                    let mut seen = HashSet::new();
                    x.iter().copied().filter(|id| seen.insert(*id)).collect()
                }
            }
        })
    }

    /// `PropertyRangeIterable.PropertyRangeReverseIterator`: it starts at
    /// the first entry whose key is not below `max`, steps back to the
    /// previous key if that key is above `max`, and walks backwards while the
    /// key is not below `min`. When `max` itself is stored, only the first of
    /// its duplicates is returned.
    fn range_reverse(
        &self,
        type_id: i32,
        prop_id: i32,
        min: &Value,
        max: &Value,
    ) -> Result<Vec<EntityId>> {
        let mut out = Vec::new();
        let idx = value_idx(&self.store().names.properties(type_id), prop_id);
        let Some(s) = self.table(&idx, StoreConfig::WithDuplicates, false)? else {
            return Ok(out);
        };
        let t = max.type_id();
        let mut c = s.open_cursor(self.env_txn())?;
        let not_below_min = |key: &[u8]| -> bool {
            Value::from_index_key(t, key)
                .ok()
                .and_then(|v| v.java_compare_to(min))
                .is_some_and(|o| o != Ordering::Less)
        };
        let mut found = if !c.seek_range(&max.index_key()?)? {
            c.last()? && not_below_min(c.key())
        } else {
            let above_max = Value::from_index_key(t, c.key())
                .ok()
                .and_then(|v| v.java_compare_to(max))
                .is_none_or(|o| o == Ordering::Greater);
            if above_max {
                c.prev_no_dup()? && not_below_min(c.key())
            } else {
                true
            }
        };
        while found {
            out.push(EntityId::new(type_id, read_local(c.value())?));
            found = c.prev()? && not_below_min(c.key());
        }
        Ok(out)
    }

    /// Local ids under key `field` of a field index (`FieldIndexIterator`).
    fn field_index(&self, type_id: i32, table: &str, field: i32) -> Result<Vec<EntityId>> {
        let mut out = Vec::new();
        if let Some(s) = self.table(table, StoreConfig::WithDuplicatesWithPrefixing, false)? {
            let mut c = s.open_cursor(self.env_txn())?;
            if c.seek_key(&int_entry(field))? {
                loop {
                    out.push(EntityId::new(type_id, read_local(c.value())?));
                    if !c.next_dup()? {
                        break;
                    }
                }
            }
        }
        Ok(out)
    }

    /// `SortIterable` with its non-stable iterator: entities of `type_id`
    /// from `source` in value index order (each at its first entry), then
    /// those without the property. Java emits the latter in hash set order;
    /// here they come by ascending id (see `SPEC-ERRATA.md`). Without a value
    /// index Java returns the source filtered by type.
    fn sort_by_index(
        &self,
        type_id: i32,
        prop_id: i32,
        asc: bool,
        source: &[EntityId],
    ) -> Result<Vec<EntityId>> {
        let idx = value_idx(&self.store().names.properties(type_id), prop_id);
        let Some(s) = self.table(&idx, StoreConfig::WithDuplicates, false)? else {
            return Ok(source
                .iter()
                .copied()
                .filter(|e| e.type_id == type_id)
                .collect());
        };
        let mut remaining: HashSet<i64> = source
            .iter()
            .filter(|e| e.type_id == type_id)
            .map(|e| e.local_id)
            .collect();
        let mut out = Vec::with_capacity(remaining.len());
        let mut c = s.open_cursor(self.env_txn())?;
        let mut found = if asc { c.next()? } else { c.last()? };
        while found && !remaining.is_empty() {
            let local = read_local(c.value())?;
            if remaining.remove(&local) {
                out.push(EntityId::new(type_id, local));
            }
            found = if asc { c.next()? } else { c.prev()? };
        }
        let mut tail: Vec<i64> = remaining.into_iter().collect();
        tail.sort_unstable();
        out.extend(tail.into_iter().map(|l| EntityId::new(type_id, l)));
        Ok(out)
    }

    /// Ids of a type, property and link for a query; `None` if unknown.
    pub(crate) fn query_ids(
        &self,
        entity_type: &str,
        field: Option<(Dict, &str)>,
    ) -> Result<Option<(i32, i32)>> {
        let Some(type_id) = self.entity_type_id(entity_type)? else {
            return Ok(None);
        };
        let field_id = match field {
            None => 0,
            Some((dict, name)) => match self.dict_id(dict, name, false)? {
                Some(id) => id,
                None => return Ok(None),
            },
        };
        Ok(Some((type_id, field_id)))
    }

    /// Fails unless `value` can be compared in a value index.
    pub(crate) fn check_scalar(value: &Value) -> Result<()> {
        if matches!(value, Value::Set(_)) {
            Err(Error::InvalidArgument(
                "a set cannot be used as a query value".into(),
            ))
        } else {
            Ok(())
        }
    }
}

/// Bounds of a [`StoreTransaction::find_range`] query: both ends inclusive,
/// like Java's `find(type, property, min, max)`.
///
/// Implemented for `RangeInclusive` of every property type and, for numeric
/// types, `RangeFrom` and `RangeToInclusive` (the open end is the type's
/// minimum / maximum; for floats `±∞`, so NaN is never in a half-open range).
pub trait PropertyRange {
    /// The inclusive `(min, max)` bounds.
    fn bounds(self) -> (Value, Value);
}

impl<T: PropertyValue> PropertyRange for std::ops::RangeInclusive<T> {
    fn bounds(self) -> (Value, Value) {
        let (a, b) = self.into_inner();
        (a.into_value(), b.into_value())
    }
}

macro_rules! open_ranges {
    ($($t:ty: $min:expr, $max:expr;)*) => {$(
        impl PropertyRange for std::ops::RangeFrom<$t> {
            fn bounds(self) -> (Value, Value) {
                (self.start.into_value(), $max.into_value())
            }
        }
        impl PropertyRange for std::ops::RangeToInclusive<$t> {
            fn bounds(self) -> (Value, Value) {
                ($min.into_value(), self.end.into_value())
            }
        }
    )*};
}

open_ranges! {
    i8: i8::MIN, i8::MAX;
    i16: i16::MIN, i16::MAX;
    i32: i32::MIN, i32::MAX;
    i64: i64::MIN, i64::MAX;
    f32: f32::NEG_INFINITY, f32::INFINITY;
    f64: f64::NEG_INFINITY, f64::INFINITY;
}

/// Queries (Java: `StoreTransaction.find*`, `sort`). Unknown types,
/// properties and links give an empty result, as in Java. String values are
/// matched ignoring case (the value index holds lower-cased strings).
impl<'s> StoreTransaction<'s> {
    fn iterable(&self, plan: PlanRef) -> EntityIterable<'_, 's> {
        EntityIterable::new(self, plan)
    }

    /// Entities whose property equals `value` (Java: `find`), by id. For a
    /// set property, entities with `value` among the items. `true` finds the
    /// entities having the property, `false` those without it.
    pub fn find(
        &self,
        entity_type: &str,
        property: &str,
        value: impl PropertyValue,
    ) -> Result<EntityIterable<'_, 's>> {
        let value = value.into_value();
        Self::check_scalar(&value)?;
        if let Value::Bool(b) = value {
            let with = self.find_with_prop(entity_type, property)?;
            return if b {
                Ok(with)
            } else {
                self.all(entity_type)?.minus(&with)
            };
        }
        let plan = match self.query_ids(entity_type, Some((Dict::Properties, property)))? {
            Some((t, p)) => Plan::prop_eq(t, p, value),
            None => Plan::empty(),
        };
        Ok(self.iterable(plan))
    }

    /// Entities whose property is within `range`, both ends inclusive (Java:
    /// `find(type, property, min, max)`), ordered by value, then id. Both
    /// bounds must have the property's type.
    pub fn find_range(
        &self,
        entity_type: &str,
        property: &str,
        range: impl PropertyRange,
    ) -> Result<EntityIterable<'_, 's>> {
        let (min, max) = range.bounds();
        self.find_between(entity_type, property, min, max)
    }

    fn find_between(
        &self,
        entity_type: &str,
        property: &str,
        min: Value,
        max: Value,
    ) -> Result<EntityIterable<'_, 's>> {
        Self::check_scalar(&min)?;
        if min.type_id() != max.type_id() {
            return Err(Error::InvalidArgument(format!(
                "range bounds of different types: {} and {}",
                min.type_name(),
                max.type_name()
            )));
        }
        if let (Value::Bool(lo), Value::Bool(hi)) = (&min, &max) {
            return match (lo, hi) {
                (true, true) => self.find_with_prop(entity_type, property),
                (false, true) => self.all(entity_type),
                _ => Ok(self.iterable(Plan::empty())),
            };
        }
        let plan = match self.query_ids(entity_type, Some((Dict::Properties, property)))? {
            Some((t, p)) => Plan::prop_range(t, p, min, max),
            None => Plan::empty(),
        };
        Ok(self.iterable(plan))
    }

    /// Entities whose string property starts with `prefix`, ignoring case
    /// (Java: `findStartingWith`), ordered by value. An empty prefix gives
    /// all entities of the type.
    pub fn find_starting_with(
        &self,
        entity_type: &str,
        property: &str,
        prefix: &str,
    ) -> Result<EntityIterable<'_, 's>> {
        if prefix.is_empty() {
            return self.all(entity_type);
        }
        let max = format!("{prefix}\u{ffff}");
        self.find_between(
            entity_type,
            property,
            Value::String(prefix.to_owned()),
            Value::String(max),
        )
    }

    /// Entities having the property (Java: `findWithProp`), by id.
    pub fn find_with_prop(
        &self,
        entity_type: &str,
        property: &str,
    ) -> Result<EntityIterable<'_, 's>> {
        let plan = match self.query_ids(entity_type, Some((Dict::Properties, property)))? {
            Some((t, p)) => Plan::with_prop(t, p),
            None => Plan::empty(),
        };
        Ok(self.iterable(plan))
    }

    /// Entities having the blob (Java: `findWithBlob`), by id.
    pub fn find_with_blob(&self, entity_type: &str, blob: &str) -> Result<EntityIterable<'_, 's>> {
        let plan = match self.query_ids(entity_type, Some((Dict::Properties, blob)))? {
            Some((t, b)) => Plan::with_blob(t, b),
            None => Plan::empty(),
        };
        Ok(self.iterable(plan))
    }

    /// Entities having at least one target of the link (Java:
    /// `findWithLinks`), by id.
    pub fn find_with_links(&self, entity_type: &str, link: &str) -> Result<EntityIterable<'_, 's>> {
        let plan = match self.query_ids(entity_type, Some((Dict::Links, link)))? {
            Some((t, l)) => Plan::with_links(t, l),
            None => Plan::empty(),
        };
        Ok(self.iterable(plan))
    }

    /// Entities of `entity_type` linking with `link` to `target` (Java:
    /// `findLinks(type, entity, link)`), by id.
    pub fn find_links_to(
        &self,
        entity_type: &str,
        link: &str,
        target: &Entity<'_, '_>,
    ) -> Result<EntityIterable<'_, 's>> {
        let plan = match self.query_ids(entity_type, Some((Dict::Links, link)))? {
            Some((t, l)) => Plan::links_to(t, l, vec![target.id()]),
            None => Plan::empty(),
        };
        Ok(self.iterable(plan))
    }

    /// Entities of `entity_type` linking with `link` to any entity of
    /// `targets` (Java: `findLinks(type, entities, link)`), by id.
    /// `targets` is evaluated now, as in Java.
    pub fn find_links(
        &self,
        entity_type: &str,
        link: &str,
        targets: &EntityIterable<'_, '_>,
    ) -> Result<EntityIterable<'_, 's>> {
        let ids = targets.ids()?;
        let plan = match self.query_ids(entity_type, Some((Dict::Links, link)))? {
            Some((t, l)) => Plan::links_to(t, l, ids),
            None => Plan::empty(),
        };
        Ok(self.iterable(plan))
    }

    /// Entities of `entity_type` from `source`, sorted by a property (Java:
    /// `sort(type, property, rightOrder, ascending)`): by the property's
    /// value index (case-insensitive for strings), ties by id; entities
    /// without the property follow, by id. Entities of other types are
    /// dropped. An unknown property returns `source` unchanged.
    pub fn sort(
        &self,
        entity_type: &str,
        property: &str,
        source: &EntityIterable<'_, '_>,
        sort: Sort,
    ) -> Result<EntityIterable<'_, 's>> {
        source.check_txn(self)?;
        let type_id = self.entity_type_id(entity_type)?;
        let prop_id = self.dict_id(Dict::Properties, property, false)?;
        Ok(self.iterable(Plan::sort(type_id, prop_id, source.plan(), sort)))
    }

    /// All entities of a type sorted by a property (Java: `sort(type,
    /// property, ascending)`).
    pub fn sort_all(
        &self,
        entity_type: &str,
        property: &str,
        sort: Sort,
    ) -> Result<EntityIterable<'_, 's>> {
        let all = self.all(entity_type)?;
        self.sort(entity_type, property, &all, sort)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(v: &[i64]) -> Vec<EntityId> {
        v.iter().map(|&l| EntityId::new(0, l)).collect()
    }

    #[test]
    fn merges_follow_java_multiplicity() {
        assert_eq!(
            merge_union(&ids(&[1, 1, 3]), &ids(&[1, 2])),
            ids(&[1, 1, 2, 3])
        );
        assert_eq!(
            merge_intersect(&ids(&[1, 1, 3]), &ids(&[1, 3])),
            ids(&[1, 3])
        );
        assert_eq!(merge_minus(&ids(&[1, 1, 3]), &ids(&[1])), ids(&[1, 3]));
        assert_eq!(filter(&ids(&[1, 1, 3]), &ids(&[1]), false), ids(&[3]));
    }

    fn store(dir: &std::path::Path, caching: bool) -> super::super::PersistentEntityStore {
        let mut c = crate::entitystore::EntityStoreConfig::default();
        c.env.gc_enabled = false;
        c.caching_enabled = caching;
        super::super::PersistentEntityStore::open(dir, "s", c).unwrap()
    }

    #[test]
    fn cache_hits_until_the_data_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let s = store(tmp.path(), true);
        s.write(|t| {
            for i in 0..10i32 {
                t.new_entity("A")?.set("n", i)?;
            }
            t.new_entity("B")?.set("n", 1i32)?;
            Ok(())
        })
        .unwrap();
        let count = |s: &super::super::PersistentEntityStore| {
            s.read(|t| t.find_range("A", "n", 3i32..=6)?.count())
                .unwrap()
        };
        let stats = |s: &super::super::PersistentEntityStore| s.query_cache().stats();
        assert_eq!(count(&s), 4);
        let (h0, _) = stats(&s);
        assert_eq!(count(&s), 4);
        assert_eq!(
            stats(&s).0,
            h0 + 1,
            "second evaluation comes from the cache"
        );
        // A change of another type keeps the entry valid.
        s.write(|t| t.new_entity("B")?.set("n", 5i32).map(|_| ()))
            .unwrap();
        assert_eq!(count(&s), 4);
        assert_eq!(stats(&s).0, h0 + 2);
        // A change of the property invalidates it.
        s.write(|t| t.new_entity("A")?.set("n", 4i32).map(|_| ()))
            .unwrap();
        let (h1, m1) = stats(&s);
        assert_eq!(count(&s), 5);
        assert_eq!(stats(&s), (h1, m1 + 1));
        s.close().unwrap();

        // Disabled cache: never consulted.
        let s = store(tmp.path(), false);
        assert_eq!(count(&s), 5);
        assert_eq!(count(&s), 5);
        assert_eq!(stats(&s), (0, 0));
        s.close().unwrap();
    }

    #[test]
    fn depth_of_balanced_unions() {
        let t = |n: i64| Plan::links_to(0, 0, ids(&(0..n).collect::<Vec<_>>())).depth;
        assert_eq!(
            [t(1), t(2), t(3), t(4), t(5), t(8), t(9)],
            [1, 2, 3, 3, 4, 4, 5]
        );
    }
}
