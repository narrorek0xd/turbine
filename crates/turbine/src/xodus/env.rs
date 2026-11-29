//! `Environment`, stores, transactions and the MetaTree (Java:
//! `jetbrains.exodus.env`).
//!
//! Readers never lock: an [`Environment`] publishes its latest committed
//! state as an immutable snapshot in an `ArcSwap`, and every transaction
//! pins the snapshot it started with (MVCC). Writes, commit and recovery
//! arrive with M5, GC with M6.

pub(crate) mod meta;
mod store;
#[cfg(test)]
mod tree_compat_tests;
mod txn;

pub use store::{Cursor, Store, StoreConfig};
pub use txn::Transaction;

use self::meta::{DatabaseRoot, MetaTree};
use super::config::EnvConfig;
use super::error::{Error, Result};
use super::logfile::{DATABASE_ROOT_TYPE, LogReader};
use arc_swap::ArcSwap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Source of process-unique environment ids (to reject stores and
/// transactions used with the wrong environment).
static NEXT_ENV_ID: AtomicU64 = AtomicU64::new(1);

/// Immutable committed state a transaction reads from.
#[derive(Debug, Clone)]
pub(crate) struct Snapshot {
    /// Latest valid `DatabaseRoot`; `None` for an environment without data.
    pub root: Option<DatabaseRoot>,
}

/// A Xodus environment: a directory of `.xd` log files holding named
/// key/value stores (Java: `Environment`).
///
/// `Environment` is `Send + Sync`; share it between threads with `Arc`.
/// Every read happens in a [`Transaction`], which sees a consistent
/// snapshot no matter what other transactions do.
///
/// ```no_run
/// use turbine::xodus::{EnvConfig, Environment, StoreConfig};
///
/// # fn main() -> turbine::xodus::Result<()> {
/// let mut config = EnvConfig::default();
/// config.read_only = true;
/// let env = Environment::open("./data/gcs", config)?;
/// let count = env.compute_in_read_only_transaction(|txn| {
///     let store = env.open_store("missions", StoreConfig::UseExisting, txn)?;
///     store.count(txn)
/// })?;
/// println!("{count} entries");
/// env.close()
/// # }
/// ```
pub struct Environment {
    id: u64,
    dir: PathBuf,
    config: EnvConfig,
    log: LogReader,
    snapshot: ArcSwap<Snapshot>,
}

impl std::fmt::Debug for Environment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Environment")
            .field("dir", &self.dir)
            .field("high_address", &self.log.high_address())
            .finish_non_exhaustive()
    }
}

impl Environment {
    /// Opens the environment in `path`.
    ///
    /// Opening currently never writes (M4): the environment is readable but
    /// [`begin_read_only_transaction`](Self::begin_read_only_transaction) is
    /// the only kind of transaction. An environment that was not closed
    /// correctly is opened at its last valid `DatabaseRoot`.
    pub fn open(path: impl AsRef<Path>, config: EnvConfig) -> Result<Self> {
        let dir = path.as_ref().to_path_buf();
        if !dir.is_dir() {
            return Err(Error::NotFound(format!(
                "environment directory {}",
                dir.display()
            )));
        }
        let log = LogReader::open(&dir, &config)?;
        let root = find_root(&log)?;
        log::debug!(
            "xodus: opened {} (root {:?}, high address {})",
            dir.display(),
            root.map(|r| r.address),
            log.high_address()
        );
        Ok(Self {
            id: NEXT_ENV_ID.fetch_add(1, Ordering::Relaxed),
            dir,
            config,
            log,
            snapshot: ArcSwap::from_pointee(Snapshot { root }),
        })
    }

    /// Directory of the environment.
    pub fn location(&self) -> &Path {
        &self.dir
    }

    /// Configuration the environment was opened with.
    pub fn config(&self) -> &EnvConfig {
        &self.config
    }

    /// Starts a read-only transaction on the latest committed snapshot
    /// (Java: `beginReadonlyTransaction`). Never blocks.
    pub fn begin_read_only_transaction(&self) -> Result<Transaction<'_>> {
        Ok(Transaction::new(self, self.snapshot.load_full(), true))
    }

    /// Runs `f` in a read-only transaction and returns its result
    /// (Java: `computeInReadonlyTransaction`). The transaction ends when `f`
    /// returns, whether it succeeded or not.
    pub fn compute_in_read_only_transaction<T>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        let txn = self.begin_read_only_transaction()?;
        let result = f(&txn);
        txn.abort();
        result
    }

    /// Opens the store `name` (Java: `openStore`).
    ///
    /// * [`StoreConfig::UseExisting`] opens the store with its stored flags
    ///   and fails with [`Error::NotFound`] if it does not exist.
    /// * Otherwise the flags must match the stored ones: a duplicates
    ///   mismatch, or asking for no prefixing on a prefixed store, is an
    ///   [`Error::InvalidArgument`]. Asking for prefixing on a store created
    ///   without it opens the store as it is (like Java).
    /// * A missing store cannot be created in a read-only transaction
    ///   ([`Error::ReadOnly`]).
    pub fn open_store(
        &self,
        name: &str,
        config: StoreConfig,
        txn: &Transaction<'_>,
    ) -> Result<Store> {
        self.check_txn(txn)?;
        let existing = txn.store_meta(name)?;
        let Some(meta) = existing else {
            if config == StoreConfig::UseExisting {
                return Err(Error::NotFound(format!("store '{name}'")));
            }
            return Err(Error::ReadOnly(format!(
                "can't create store '{name}' in a read-only transaction"
            )));
        };
        let kind = meta.kind;
        if let Some(wanted) = config.kind() {
            if wanted.duplicates != kind.duplicates {
                return Err(Error::InvalidArgument(format!(
                    "store '{name}' was created with duplicates = {}, opened with {}",
                    kind.duplicates, wanted.duplicates
                )));
            }
            if kind.prefixing && !wanted.prefixing {
                return Err(Error::InvalidArgument(format!(
                    "store '{name}' was created with key prefixing, opened without"
                )));
            }
            // wanted.prefixing && !kind.prefixing: open as stored (Java does the same).
        }
        Ok(Store::new(self.id, name, meta.structure_id, kind))
    }

    /// `true` if a store called `name` exists (Java: `storeExists`).
    pub fn store_exists(&self, name: &str, txn: &Transaction<'_>) -> Result<bool> {
        self.check_txn(txn)?;
        Ok(txn.store_meta(name)?.is_some())
    }

    /// Names of all stores in byte order of their encoded names, without
    /// internal ones (Java: `getAllStoreNames`).
    pub fn all_store_names(&self, txn: &Transaction<'_>) -> Result<Vec<String>> {
        self.check_txn(txn)?;
        match txn.meta_tree()? {
            None => Ok(Vec::new()),
            Some(meta) => meta.user_store_names(),
        }
    }

    /// Closes the environment. Dropping it has the same effect; `close`
    /// only makes the point explicit and reports errors.
    pub fn close(self) -> Result<()> {
        Ok(())
    }

    pub(crate) fn log(&self) -> &LogReader {
        &self.log
    }

    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    fn check_txn(&self, txn: &Transaction<'_>) -> Result<()> {
        if txn.env_id() != self.id {
            return Err(Error::InvalidArgument(
                "transaction belongs to another environment".into(),
            ));
        }
        Ok(())
    }
}

/// Latest valid `DatabaseRoot`: from `startup-metadata` when the environment
/// was closed correctly, otherwise by scanning the log (Java's data check
/// does the same, see errata 11/13).
fn find_root(log: &LogReader) -> Result<Option<DatabaseRoot>> {
    if let Some(m) = log.metadata()
        && m.correctly_closed
        && let Ok(addr) = u64::try_from(m.root_address)
    {
        return DatabaseRoot::read(log, addr).map(Some);
    }
    if log.high_address() == log.low_address() {
        return Ok(None);
    }
    log::warn!(
        "xodus: {} was not closed correctly, scanning the log for the last DatabaseRoot",
        log.dir().display()
    );
    let mut last = None;
    for rec in log.iter_from(log.low_address()) {
        let rec = match rec {
            Ok(r) => r,
            Err(e) => {
                log::warn!("xodus: log scan stopped: {e}");
                break;
            }
        };
        if rec.kind == DATABASE_ROOT_TYPE
            && let Ok(Some(root)) = DatabaseRoot::parse(&rec)
            && MetaTree::open(log, &root).is_ok()
        {
            last = Some(root);
        }
    }
    if last.is_none() {
        return Err(Error::Corrupted("no valid DatabaseRoot in the log".into()));
    }
    Ok(last)
}
