//! Query result cache (Java: `EntityIterableCache`): results of query plans
//! keyed by the plan, validated by change versions of the data they read.
//!
//! Every commit that changes entity store data bumps the version of each
//! [`Dep`] it touched. A cached result records the versions of its
//! dependencies and is reused only while they are unchanged in the reader's
//! snapshot. The version map is published together with the snapshot it
//! belongs to: the writer marks it pending before the environment commit and
//! publishes the new map, valid from the new `DatabaseRoot`, right after.
//! Transactions that cannot match a map to their snapshot bypass the cache.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use arc_swap::ArcSwap;

use super::store::EntityId;

/// A piece of data a query reads, the unit of invalidation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Dep {
    /// Entities of a type (created or deleted).
    Entities(i32),
    /// A property of a type.
    Prop(i32, i32),
    /// A blob of a type.
    Blob(i32, i32),
    /// Any link of a source type.
    Links(i32),
}

/// Change versions valid for the snapshots from `valid_from` on.
#[derive(Debug, Clone, Default)]
pub(crate) struct Versions {
    /// Address of the first `DatabaseRoot` the map is valid for.
    valid_from: u64,
    /// A commit is in progress: the next snapshot may not match.
    pending: bool,
    counter: u64,
    map: HashMap<Dep, u64>,
}

impl Versions {
    fn get(&self, dep: Dep) -> u64 {
        self.map.get(&dep).copied().unwrap_or(0)
    }
}

#[derive(Debug)]
struct CachedResult {
    deps: Vec<(Dep, u64)>,
    ids: Arc<[EntityId]>,
}

/// The store-wide cache.
pub(crate) struct QueryCache {
    results: Option<moka::sync::Cache<Vec<u8>, Arc<CachedResult>>>,
    versions: ArcSwap<Versions>,
    hits: AtomicU64,
    misses: AtomicU64,
}

impl std::fmt::Debug for QueryCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QueryCache")
            .field("enabled", &self.results.is_some())
            .field("hits", &self.hits.load(Ordering::Relaxed))
            .field("misses", &self.misses.load(Ordering::Relaxed))
            .finish()
    }
}

impl QueryCache {
    /// A cache holding up to `capacity` entity ids in all results; disabled
    /// when `enabled` is false or `capacity` is 0.
    pub(crate) fn new(enabled: bool, capacity: u64) -> Self {
        let results = (enabled && capacity > 0).then(|| {
            moka::sync::Cache::builder()
                .max_capacity(capacity)
                .weigher(|_: &Vec<u8>, v: &Arc<CachedResult>| {
                    u32::try_from(v.ids.len() + 1).unwrap_or(u32::MAX)
                })
                .build()
        });
        Self {
            results,
            versions: ArcSwap::from_pointee(Versions::default()),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        }
    }

    /// The version map for a transaction on the snapshot whose
    /// `DatabaseRoot` is at `root` (0 for an empty environment), or `None`
    /// if the cache cannot be used by it.
    pub(crate) fn versions_for(&self, root: u64) -> Option<Arc<Versions>> {
        self.results.as_ref()?;
        let v = self.versions.load_full();
        (!v.pending && root >= v.valid_from).then_some(v)
    }

    /// Marks a commit in progress; returns the map to restore on failure.
    pub(crate) fn begin_commit(&self) -> Arc<Versions> {
        let old = self.versions.load_full();
        let mut pending = (*old).clone();
        pending.pending = true;
        self.versions.store(Arc::new(pending));
        old
    }

    /// Publishes the versions after a commit that touched `dirty`; with
    /// `root == None` (failed commit) the previous map is restored.
    pub(crate) fn end_commit(&self, old: &Versions, dirty: &HashSet<Dep>, root: Option<u64>) {
        let mut next = old.clone();
        if let Some(root) = root {
            next.counter += 1;
            for &d in dirty {
                next.map.insert(d, next.counter);
            }
            next.valid_from = root;
        }
        next.pending = false;
        self.versions.store(Arc::new(next));
    }

    /// A cached result of plan `key` that is valid under `versions`.
    pub(crate) fn get(&self, key: &[u8], versions: &Versions) -> Option<Arc<[EntityId]>> {
        let cache = self.results.as_ref()?;
        let hit = cache
            .get(key)
            .filter(|r| r.deps.iter().all(|&(d, v)| versions.get(d) == v));
        match hit {
            Some(r) => {
                self.hits.fetch_add(1, Ordering::Relaxed);
                Some(r.ids.clone())
            }
            None => {
                self.misses.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }

    /// Stores the result of plan `key` computed under `versions`.
    pub(crate) fn put(
        &self,
        key: Vec<u8>,
        deps: &[Dep],
        versions: &Versions,
        ids: Arc<[EntityId]>,
    ) {
        if let Some(cache) = &self.results {
            let deps = deps.iter().map(|&d| (d, versions.get(d))).collect();
            cache.insert(key, Arc::new(CachedResult { deps, ids }));
        }
    }

    /// `(hits, misses)` so far.
    #[cfg(test)]
    pub(crate) fn stats(&self) -> (u64, u64) {
        (
            self.hits.load(Ordering::Relaxed),
            self.misses.load(Ordering::Relaxed),
        )
    }
}
