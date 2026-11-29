//! Transactions (Java: `Transaction`, `TransactionBase`).

use super::meta::{MetaTree, StoreMeta};
use super::{Environment, Snapshot};
use crate::xodus::error::Result;
use std::cell::OnceCell;
use std::marker::PhantomData;
use std::sync::Arc;

/// A transaction over a fixed snapshot of an [`Environment`].
///
/// Everything read through one transaction comes from the same committed
/// state, regardless of concurrent commits (MVCC). Read-only transactions
/// never block and never block others.
///
/// A transaction is tied to the thread that started it, like in Java, and
/// is therefore not `Send`:
///
/// ```compile_fail
/// fn assert_send<T: Send>() {}
/// assert_send::<turbine::xodus::Transaction<'static>>();
/// ```
///
/// Dropping a transaction aborts it.
pub struct Transaction<'env> {
    env: &'env Environment,
    snapshot: Arc<Snapshot>,
    read_only: bool,
    meta: OnceCell<Option<MetaTree<'env>>>,
    _not_send: PhantomData<*const ()>,
}

impl std::fmt::Debug for Transaction<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Transaction")
            .field("read_only", &self.read_only)
            .field("root", &self.snapshot.root.map(|r| r.address))
            .finish_non_exhaustive()
    }
}

impl<'env> Transaction<'env> {
    pub(crate) fn new(env: &'env Environment, snapshot: Arc<Snapshot>, read_only: bool) -> Self {
        Self {
            env,
            snapshot,
            read_only,
            meta: OnceCell::new(),
            _not_send: PhantomData,
        }
    }

    /// `true` for a read-only transaction.
    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// The environment this transaction belongs to.
    pub fn environment(&self) -> &'env Environment {
        self.env
    }

    /// Ends the transaction without applying anything (Java: `abort`).
    pub fn abort(self) {}

    pub(crate) fn env_id(&self) -> u64 {
        self.env.id()
    }

    /// MetaTree of the pinned snapshot, opened once per transaction.
    pub(crate) fn meta_tree(&self) -> Result<Option<&MetaTree<'env>>> {
        if self.meta.get().is_none() {
            let meta = match &self.snapshot.root {
                None => None,
                Some(root) => Some(MetaTree::open(self.env.log(), root)?),
            };
            let _ = self.meta.set(meta);
        }
        Ok(self.meta.get().and_then(Option::as_ref))
    }

    /// Meta information of store `name` in this snapshot.
    pub(crate) fn store_meta(&self, name: &str) -> Result<Option<StoreMeta>> {
        match self.meta_tree()? {
            None => Ok(None),
            Some(meta) => meta.store(name),
        }
    }
}
