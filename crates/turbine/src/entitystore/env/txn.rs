//! Transactions (Java: `Transaction`, `ReadonlyTransaction`,
//! `ReadWriteTransaction`).

use super::meta::{
    DatabaseRoot, META_TREE_ID, MetaTree, StoreMeta, encode_database_root, encode_tree_meta,
    store_name_key, structure_id_key,
};
use super::store::Store;
use super::{EnvInner, Snapshot, Token, WriterState};
use crate::entitystore::codec::write_varint;
use crate::entitystore::error::{Error, Result};
use crate::entitystore::logfile::{DATABASE_ROOT_TYPE, LogReader, LogWriter};
use crate::entitystore::tree::btree::{BTreeMut, Policy};
use crate::entitystore::tree::patricia::PatriciaMut;
use crate::entitystore::tree::{Tree, TreeKind};
use parking_lot::MutexGuard;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::marker::PhantomData;
use std::sync::Arc;

/// A tree modified in a write transaction.
#[derive(Debug, Clone)]
pub(crate) enum MutTree {
    B(BTreeMut),
    P(PatriciaMut),
}

impl MutTree {
    fn empty(kind: TreeKind, policy: Policy) -> Self {
        if kind.prefixing {
            Self::P(PatriciaMut::empty())
        } else {
            Self::B(BTreeMut::empty(kind.duplicates, policy))
        }
    }

    pub(crate) fn load(
        log: &LogReader,
        kind: TreeKind,
        root: Option<u64>,
        policy: Policy,
    ) -> Result<Self> {
        Ok(match (root, kind.prefixing) {
            (None, _) => Self::empty(kind, policy),
            (Some(a), true) => Self::P(PatriciaMut::from_root(log, a)?),
            (Some(a), false) => Self::B(BTreeMut::from_root(log, a, kind.duplicates, policy)?),
        })
    }

    fn is_unmodified(&self) -> bool {
        match self {
            Self::B(t) => t.is_unmodified(),
            Self::P(t) => t.is_unmodified(),
        }
    }

    fn view<'a>(&self, log: &'a LogReader, kind: TreeKind) -> Tree<'a> {
        match self {
            Self::B(t) => Tree::from_btree(log, kind, t),
            Self::P(t) => Tree::from_patricia(log, kind, t),
        }
    }

    fn save(&mut self, log: &LogReader, w: &mut LogWriter, structure_id: u32) -> Result<u64> {
        match self {
            Self::B(t) => t.save(log, w, structure_id),
            Self::P(t) => t.save(log, w, structure_id),
        }
    }

    /// Records made unreachable by the modifications so far.
    fn expired(&self) -> &[u64] {
        match self {
            Self::B(t) => &t.expired,
            Self::P(t) => &t.expired,
        }
    }

    /// Visits every record of the committed tree.
    pub(crate) fn walk_addresses(&self, log: &LogReader, f: &mut dyn FnMut(u64)) -> Result<()> {
        match self {
            Self::B(t) => t.walk_addresses(log, f),
            Self::P(t) => t.walk_addresses(log, f),
        }
    }

    /// GC: marks records in `[lo, hi)` for rewriting.
    pub(crate) fn reclaim(&mut self, log: &LogReader, lo: u64, hi: u64) -> Result<bool> {
        match self {
            Self::B(t) => t.reclaim(log, lo, hi),
            Self::P(t) => t.reclaim(log, lo, hi),
        }
    }

    pub(crate) fn put(
        &mut self,
        log: &LogReader,
        kind: TreeKind,
        key: &[u8],
        value: &[u8],
    ) -> Result<bool> {
        match self {
            Self::B(t) => t.put(log, key, value),
            Self::P(t) if kind.duplicates => t.put_dup(log, key, value),
            Self::P(t) => t.put(log, key, value),
        }
    }

    pub(crate) fn delete(
        &mut self,
        log: &LogReader,
        kind: TreeKind,
        key: &[u8],
        value: Option<&[u8]>,
    ) -> Result<u64> {
        match self {
            Self::B(t) => t.delete(log, key, value),
            Self::P(t) if kind.duplicates => t.delete_dup(log, key, value),
            Self::P(t) => match value {
                None => Ok(u64::from(t.delete(log, key)?)),
                Some(v) => {
                    let matches = Tree::from_patricia(log, kind, t).get(key)?.as_deref() == Some(v);
                    Ok(if matches {
                        u64::from(t.delete(log, key)?)
                    } else {
                        0
                    })
                }
            },
        }
    }
}

/// Changes of a write transaction.
pub(crate) struct WriteState<'env> {
    guard: MutexGuard<'env, WriterState>,
    trees: BTreeMap<u32, (TreeKind, MutTree)>,
    created: Vec<StoreMeta>,
    removed: Vec<StoreMeta>,
    last_structure_id: u32,
    /// GC: address ranges whose MetaTree records must be rewritten.
    meta_reclaim: Vec<(u64, u64)>,
}

/// A transaction over a fixed snapshot of an [`Environment`](super::Environment).
///
/// Everything read through one transaction comes from the same committed
/// state, regardless of concurrent commits (MVCC). Read-only transactions
/// never block and never block others. Write transactions are serialized:
/// [`Environment::begin_transaction`](super::Environment::begin_transaction) waits while another one is open, and
/// a write transaction sees its own uncommitted changes.
///
/// A transaction is tied to the thread that started it, like in Java, and
/// is therefore not `Send`:
///
/// ```compile_fail
/// fn assert_send<T: Send>() {}
/// assert_send::<turbine::entitystore::Transaction<'static>>();
/// ```
///
/// Dropping a transaction aborts it.
pub struct Transaction<'env> {
    env: &'env EnvInner,
    snapshot: RefCell<Arc<Snapshot>>,
    meta: RefCell<Option<Option<MetaTree<'env>>>>,
    write: Option<RefCell<WriteState<'env>>>,
    _not_send: PhantomData<*const ()>,
}

impl std::fmt::Debug for Transaction<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Transaction")
            .field("read_only", &self.is_read_only())
            .field("root", &self.snapshot.borrow().root.map(|r| r.address))
            .finish_non_exhaustive()
    }
}

impl<'env> Transaction<'env> {
    pub(crate) fn read_only(env: &'env EnvInner, snapshot: Arc<Snapshot>) -> Self {
        Self {
            env,
            snapshot: RefCell::new(snapshot),
            meta: RefCell::new(None),
            write: None,
            _not_send: PhantomData,
        }
    }

    pub(crate) fn writable(
        env: &'env EnvInner,
        snapshot: Arc<Snapshot>,
        guard: MutexGuard<'env, WriterState>,
    ) -> Self {
        let last_structure_id = guard.last_structure_id;
        Self {
            env,
            snapshot: RefCell::new(snapshot),
            meta: RefCell::new(None),
            write: Some(RefCell::new(WriteState {
                guard,
                trees: BTreeMap::new(),
                created: Vec::new(),
                removed: Vec::new(),
                last_structure_id,
                meta_reclaim: Vec::new(),
            })),
            _not_send: PhantomData,
        }
    }

    /// `true` for a read-only transaction.
    pub fn is_read_only(&self) -> bool {
        self.write.is_none()
    }

    /// Address of the snapshot's `DatabaseRoot`; 0 for an environment
    /// without data.
    pub(crate) fn snapshot_root(&self) -> u64 {
        self.snapshot.borrow().root.map_or(0, |r| r.address)
    }

    /// Liveness token of the pinned snapshot (GC file deletion).
    pub(crate) fn snapshot_token(&self) -> Arc<Token> {
        self.snapshot.borrow().token.clone()
    }

    /// GC: marks every record in `[lo, hi)` that is reachable from this
    /// transaction's snapshot for rewriting at commit.
    pub(crate) fn reclaim_range(&self, lo: u64, hi: u64) -> Result<()> {
        let log = self.env.log();
        let Some(meta) = self.meta_tree()? else {
            return Ok(());
        };
        for s in meta.stores()? {
            let store = Store::new(self.env.id(), &s.name, s.structure_id, s.kind);
            let loaded = self.write_state()?.trees.contains_key(&s.structure_id);
            let changed = self.with_tree_mut(&store, |log, _, t| t.reclaim(log, lo, hi))?;
            if !changed && !loaded {
                self.write_state()?.trees.remove(&s.structure_id);
            }
        }
        let _ = log;
        self.write_state()?.meta_reclaim.push((lo, hi));
        Ok(())
    }

    /// Ends the transaction without applying anything (Java: `abort`).
    pub fn abort(self) {}

    /// Applies the changes and ends the transaction (Java: `commit`). A
    /// transaction without changes writes nothing. Committing a read-only
    /// transaction just ends it.
    pub fn commit(self) -> Result<()> {
        self.flush()
    }

    /// Applies the changes made so far and keeps the transaction open on the
    /// new snapshot (Java: `flush`).
    pub fn flush(&self) -> Result<()> {
        if self.write.is_some() {
            self.commit_changes()?;
        }
        Ok(())
    }

    pub(crate) fn env_id(&self) -> u64 {
        self.env.id()
    }

    fn write_state(&self) -> Result<std::cell::RefMut<'_, WriteState<'env>>> {
        self.write
            .as_ref()
            .map(RefCell::borrow_mut)
            .ok_or_else(|| Error::ReadOnly("modification in a read-only transaction".into()))
    }

    /// MetaTree of the snapshot (committed state), opened once.
    pub(crate) fn meta_tree(&self) -> Result<Option<MetaTree<'env>>> {
        if let Some(m) = &*self.meta.borrow() {
            return Ok(m.clone());
        }
        let meta = match &self.snapshot.borrow().root {
            None => None,
            Some(root) => Some(MetaTree::open(self.env.log(), root)?),
        };
        *self.meta.borrow_mut() = Some(meta.clone());
        Ok(meta)
    }

    /// Meta information of store `name`, including this transaction's
    /// creations and removals.
    pub(crate) fn store_meta(&self, name: &str) -> Result<Option<StoreMeta>> {
        if let Some(w) = &self.write {
            let w = w.borrow();
            if let Some(s) = w.created.iter().rev().find(|s| s.name == name) {
                return Ok(Some(s.clone()));
            }
            if w.removed.iter().any(|s| s.name == name) {
                return Ok(None);
            }
        }
        match self.meta_tree()? {
            None => Ok(None),
            Some(meta) => meta.store(name),
        }
    }

    /// Store names visible to this transaction (Java: `getAllStoreNames`).
    pub(crate) fn store_names(&self) -> Result<Vec<String>> {
        let mut names = match self.meta_tree()? {
            None => Vec::new(),
            Some(meta) => meta.user_store_names()?,
        };
        if let Some(w) = &self.write {
            let w = w.borrow();
            names.retain(|n| !w.removed.iter().any(|s| &s.name == n));
            for s in &w.created {
                if !names.contains(&s.name) {
                    names.push(s.name.clone());
                }
            }
        }
        Ok(names)
    }

    /// Creates store `name` in this write transaction.
    pub(crate) fn create_store(&self, name: &str, kind: TreeKind) -> Result<Store> {
        let mut w = self.write_state()?;
        w.last_structure_id += 1;
        let sid = w.last_structure_id;
        w.created.push(StoreMeta {
            name: name.to_owned(),
            structure_id: sid,
            kind,
        });
        w.trees
            .insert(sid, (kind, MutTree::empty(kind, self.env.policy())));
        Ok(Store::new(self.env.id(), name, sid, kind))
    }

    /// Removes store `name` (Java: `removeStore`).
    pub(crate) fn remove_store(&self, meta: StoreMeta) -> Result<()> {
        let committed = match self.meta_tree()? {
            None => None,
            Some(m) => m.store(&meta.name)?,
        };
        let mut w = self.write_state()?;
        w.created.retain(|s| s.structure_id != meta.structure_id);
        w.trees.remove(&meta.structure_id);
        if committed.is_some_and(|c| c.structure_id == meta.structure_id) {
            w.removed.push(meta);
        }
        Ok(())
    }

    /// Removes and re-creates store `name` with a new structure id and no
    /// tree (Java: `truncateStore`).
    pub(crate) fn truncate_store(&self, meta: StoreMeta) -> Result<()> {
        let (name, kind) = (meta.name.clone(), meta.kind);
        self.remove_store(meta)?;
        let mut w = self.write_state()?;
        w.last_structure_id += 1;
        let sid = w.last_structure_id;
        w.created.push(StoreMeta {
            name,
            structure_id: sid,
            kind,
        });
        Ok(())
    }

    /// Read view of a store's tree: this transaction's modified tree, or the
    /// committed one.
    pub(crate) fn tree_view(&self, store: &Store) -> Result<Tree<'env>> {
        let log = self.env.log();
        if let Some(w) = &self.write
            && let Some((kind, t)) = w.borrow().trees.get(&store.structure_id())
        {
            return Ok(t.view(log, *kind));
        }
        let root = match self.meta_tree()? {
            None => None,
            Some(meta) => meta.root_address(store.structure_id())?,
        };
        Tree::open(log, store.kind(), root)
    }

    /// Runs `f` on the store's tree, copying it for modification first.
    pub(crate) fn with_tree_mut<T>(
        &self,
        store: &Store,
        f: impl FnOnce(&LogReader, TreeKind, &mut MutTree) -> Result<T>,
    ) -> Result<T> {
        let log = self.env.log();
        let sid = store.structure_id();
        let exists = self.write_state()?.trees.contains_key(&sid);
        if !exists {
            let root = match self.meta_tree()? {
                None => None,
                Some(meta) => meta.root_address(sid)?,
            };
            let tree = MutTree::load(log, store.kind(), root, self.env.policy())?;
            self.write_state()?.trees.insert(sid, (store.kind(), tree));
        }
        let mut w = self.write_state()?;
        let (kind, tree) = w.trees.get_mut(&sid).expect("tree loaded above");
        f(log, *kind, tree)
    }

    fn commit_changes(&self) -> Result<()> {
        let mut w = self.write_state()?;
        let changed = !w.created.is_empty()
            || !w.removed.is_empty()
            || !w.meta_reclaim.is_empty()
            || w.trees.values().any(|(_, t)| !t.is_unmodified());
        if !changed {
            return Ok(());
        }
        if w.guard.broken {
            return Err(Error::Corrupted(
                "an earlier commit failed; reopen the environment to recover".into(),
            ));
        }
        let root = self
            .snapshot
            .borrow()
            .root
            .ok_or_else(|| Error::Corrupted("writable environment without a root".into()))?;
        let result = self.write_commit(&mut w, &root);
        match result {
            Ok((new_root, expired)) => {
                let snapshot = self.env.publish(new_root);
                w.guard.last_structure_id = w.last_structure_id;
                w.trees.clear();
                w.created.clear();
                w.removed.clear();
                w.meta_reclaim.clear();
                drop(w);
                self.env.fetch_expired(&expired);
                *self.snapshot.borrow_mut() = snapshot;
                *self.meta.borrow_mut() = None;
                Ok(())
            }
            Err(e) => {
                // Like Java: the writer is unusable until the environment is
                // reopened, which recovers to the last complete commit.
                w.guard.broken = true;
                Err(e)
            }
        }
    }

    /// Writes the commit (Java: `ReadWriteTransaction.doCommit` +
    /// `MetaTreeImpl.saveMetaTree`): removed stores, created stores, every
    /// modified tree, the MetaTree and the `DatabaseRoot`.
    /// Also returns the `(address, length)` of every record the commit made
    /// unreachable, for the GC utilization profile.
    #[allow(clippy::type_complexity)]
    fn write_commit(
        &self,
        w: &mut WriteState<'env>,
        root: &DatabaseRoot,
    ) -> Result<(DatabaseRoot, Vec<(u64, u64)>)> {
        let log = self.env.log();
        let policy = self.env.policy();
        let gc = self.env.config().gc_enabled;
        let mut expired_addrs: Vec<u64> = Vec::new();
        let mut meta = BTreeMut::from_root(log, root.meta_root, false, policy)?;
        for &(lo, hi) in &w.meta_reclaim {
            meta.reclaim(log, lo, hi)?;
        }
        if gc {
            // All records of removed stores expire (Java: getTreeLoggables).
            let committed = self.meta_tree()?;
            for s in &w.removed {
                if let Some(m) = &committed {
                    let tree = MutTree::load(log, s.kind, m.root_address(s.structure_id)?, policy)?;
                    tree.walk_addresses(log, &mut |a| expired_addrs.push(a))?;
                }
            }
        }
        for s in &w.removed {
            meta.delete(log, &store_name_key(&s.name), None)?;
            meta.delete(log, &structure_id_key(s.structure_id), None)?;
        }
        for s in &w.created {
            meta.put(
                log,
                &store_name_key(&s.name),
                &encode_tree_meta(s.kind, s.structure_id),
            )?;
        }
        let writer = &mut w.guard.log;
        for (sid, (_, tree)) in &mut w.trees {
            if tree.is_unmodified() {
                continue;
            }
            let tree_root = tree.save(log, writer, *sid)?;
            let mut value = Vec::with_capacity(9);
            write_varint(&mut value, tree_root);
            meta.put(log, &structure_id_key(*sid), &value)?;
        }
        if gc {
            for (_, t) in w.trees.values() {
                expired_addrs.extend_from_slice(t.expired());
            }
        }
        let meta_root = meta.save(log, writer, META_TREE_ID)?;
        let data = encode_database_root(meta_root, w.last_structure_id);
        let address = writer.write(log, DATABASE_ROOT_TYPE, 0, &data)?;
        // Java counts the new root as expired right away (saveMetaTree).
        let root_len = writer.high() - address;
        writer.end_commit(log)?;
        let mut expired = Vec::new();
        if gc {
            expired_addrs.extend_from_slice(&meta.expired);
            expired_addrs.sort_unstable();
            expired_addrs.dedup();
            for a in expired_addrs {
                expired.push((a, log.read(a)?.length()));
            }
            expired.push((address, root_len));
        }
        expired.append(&mut writer.padding);
        Ok((
            DatabaseRoot {
                address,
                meta_root,
                last_structure_id: w.last_structure_id,
            },
            expired,
        ))
    }
}
