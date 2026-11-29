//! `Environment`, stores, transactions, the MetaTree and the GC (Java:
//! `jetbrains.exodus.env`, `jetbrains.exodus.gc`).
//!
//! Readers never lock: an [`Environment`] publishes its latest committed
//! state as an immutable snapshot in an `ArcSwap`, and every transaction
//! pins the snapshot it started with (MVCC). Write transactions are
//! serialized by one writer mutex.

mod gc;
mod lock;
pub(crate) mod meta;
mod store;
#[cfg(test)]
mod tree_compat_tests;
mod txn;

pub use store::{Cursor, Store, StoreConfig};
pub use txn::Transaction;

use self::gc::{GcState, GcThread};
use self::lock::EnvLock;
use self::meta::{DatabaseRoot, META_TREE_ID, MetaTree, encode_database_root};
use super::config::EnvConfig;
use super::error::{Error, Result};
use super::logfile::metadata::{ENVIRONMENT_FORMAT_VERSION, FIRST_FILE_NAME, ZERO_FILE_NAME};
use super::logfile::{DATABASE_ROOT_TYPE, LogReader, LogWriter, StartupMetadata, log_file_name};
use super::tree::btree::{BTreeMut, Policy};
use arc_swap::ArcSwap;
use parking_lot::{Mutex, MutexGuard};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// Source of process-unique environment ids (to reject stores and
/// transactions used with the wrong environment).
static NEXT_ENV_ID: AtomicU64 = AtomicU64::new(1);

/// Liveness token of a snapshot. Each token keeps the token of the *next*
/// snapshot alive, so a weak reference to the token of snapshot `n` is alive
/// exactly while some snapshot `<= n` is still in use — without any lock on
/// the read path.
#[derive(Debug, Default)]
pub(crate) struct Token {
    next: OnceLock<Arc<Token>>,
}

/// Immutable committed state a transaction reads from.
#[derive(Debug)]
pub(crate) struct Snapshot {
    /// Latest valid `DatabaseRoot`; `None` for an environment without data.
    pub root: Option<DatabaseRoot>,
    pub token: Arc<Token>,
}

/// State of the single writer of a writable environment.
pub(crate) struct WriterState {
    pub log: LogWriter,
    pub last_structure_id: u32,
    /// A commit failed half-way: no more writes until reopened.
    pub broken: bool,
    /// Metadata to store on close: version and target file.
    close_version: u64,
    close_zero_file: bool,
    closed: bool,
}

/// Shared part of an environment (also reached by the GC thread).
pub(crate) struct EnvInner {
    id: u64,
    dir: PathBuf,
    config: EnvConfig,
    log: LogReader,
    snapshot: ArcSwap<Snapshot>,
    writer: Option<Mutex<WriterState>>,
    gc: Mutex<GcState>,
    gc_run: Mutex<()>,
    gc_suspended: AtomicUsize,
    _lock: Option<EnvLock>,
}

/// A Xodus environment: a directory of `.xd` log files holding named
/// key/value stores (Java: `Environment`).
///
/// `Environment` is `Send + Sync`; share it between threads with `Arc`.
/// Every read and write happens in a [`Transaction`].
///
/// ```no_run
/// use turbine::entitystore::{EnvConfig, Environment, StoreConfig};
///
/// # fn main() -> turbine::entitystore::Result<()> {
/// let env = Environment::open("./data/gcs", EnvConfig::default())?;
/// env.execute_in_transaction(|txn| {
///     let missions = env.open_store("missions", StoreConfig::WithoutDuplicates, txn)?;
///     missions.put(txn, b"m-1", b"Patrol north field")?;
///     Ok(())
/// })?;
/// let count = env.compute_in_read_only_transaction(|txn| {
///     env.open_store("missions", StoreConfig::UseExisting, txn)?.count(txn)
/// })?;
/// assert_eq!(count, 1);
/// env.close()
/// # }
/// ```
pub struct Environment {
    inner: Arc<EnvInner>,
    gc_thread: Mutex<Option<GcThread>>,
}

impl std::fmt::Debug for Environment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Environment")
            .field("dir", &self.inner.dir)
            .field("read_only", &self.inner.writer.is_none())
            .field("high_address", &self.inner.log.high_address())
            .finish_non_exhaustive()
    }
}

impl Environment {
    /// Opens (or, unless `config.read_only`, creates) the environment in
    /// `path`.
    ///
    /// A writable environment takes the `xd.lck` lock (another Java or Rust
    /// process holding it gives [`Error::Locked`]), recovers from an unclean
    /// shutdown by cutting the log after the last complete commit, and marks
    /// itself as open in `startup-metadata`. With `gc_enabled` it loads the
    /// utilization profile and, with `gc_background_thread`, starts the GC
    /// thread. A read-only environment writes nothing and takes no lock.
    pub fn open(path: impl AsRef<Path>, config: EnvConfig) -> Result<Self> {
        let dir = path.as_ref().to_path_buf();
        if !dir.is_dir() {
            if config.read_only {
                return Err(Error::NotFound(format!(
                    "environment directory {}",
                    dir.display()
                )));
            }
            std::fs::create_dir_all(&dir)?;
        }
        let lock = if config.read_only {
            None
        } else {
            Some(EnvLock::acquire(&dir)?)
        };
        let log = LogReader::open(&dir, &config)?;
        let mut root = find_root(&log)?;
        let writer = if config.read_only {
            None
        } else {
            let (w, r) = open_writer(&dir, &log, &config, root)?;
            root = Some(r);
            Some(Mutex::new(w))
        };
        log::debug!(
            "entitystore: opened {} (root {:?}, high address {}, read-only {})",
            dir.display(),
            root.map(|r| r.address),
            log.high_address(),
            config.read_only
        );
        let gc_on = config.gc_enabled && !config.read_only;
        let thread = gc_on && config.gc_background_thread;
        let period = Duration::from_millis(config.gc_run_period_ms.max(1));
        let inner = Arc::new(EnvInner {
            id: NEXT_ENV_ID.fetch_add(1, Ordering::Relaxed),
            dir,
            config,
            log,
            snapshot: ArcSwap::from_pointee(Snapshot {
                root,
                token: Arc::new(Token::default()),
            }),
            writer,
            gc: Mutex::new(GcState::default()),
            gc_run: Mutex::new(()),
            gc_suspended: AtomicUsize::new(0),
            _lock: lock,
        });
        if gc_on {
            let profile = gc::load_profile(&inner)?;
            inner.gc.lock().profile = profile;
        }
        let gc_thread = if thread {
            Some(GcThread::spawn(Arc::downgrade(&inner), period)?)
        } else {
            None
        };
        Ok(Self {
            inner,
            gc_thread: Mutex::new(gc_thread),
        })
    }

    /// Directory of the environment.
    pub fn location(&self) -> &Path {
        &self.inner.dir
    }

    /// Configuration the environment was opened with.
    pub fn config(&self) -> &EnvConfig {
        &self.inner.config
    }

    /// `true` if the environment was opened read-only.
    pub fn is_read_only(&self) -> bool {
        self.inner.is_read_only()
    }

    /// Starts a read-only transaction on the latest committed snapshot
    /// (Java: `beginReadonlyTransaction`). Never blocks.
    pub fn begin_read_only_transaction(&self) -> Result<Transaction<'_>> {
        Ok(self.inner.begin_read_only_transaction())
    }

    /// Starts a write transaction (Java: `beginTransaction`). Waits while
    /// another write transaction of this environment is open.
    pub fn begin_transaction(&self) -> Result<Transaction<'_>> {
        self.inner.begin_transaction()
    }

    /// Alias of [`begin_transaction`](Self::begin_transaction) (Java:
    /// `beginExclusiveTransaction`; write transactions are always exclusive
    /// here).
    pub fn begin_exclusive_transaction(&self) -> Result<Transaction<'_>> {
        self.begin_transaction()
    }

    /// Runs `f` in a read-only transaction and returns its result
    /// (Java: `computeInReadonlyTransaction`).
    pub fn compute_in_read_only_transaction<T>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        let txn = self.begin_read_only_transaction()?;
        let result = f(&txn);
        txn.abort();
        result
    }

    /// Runs `f` in a write transaction: commits if `f` returns `Ok`, aborts
    /// otherwise (Java: `computeInTransaction`).
    pub fn compute_in_transaction<T>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        self.inner.compute_in_transaction(f)
    }

    /// Like [`compute_in_transaction`](Self::compute_in_transaction) without
    /// a result (Java: `executeInTransaction`).
    pub fn execute_in_transaction(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> Result<()>,
    ) -> Result<()> {
        self.compute_in_transaction(f)
    }

    /// Opens the store `name` (Java: `openStore`), creating it in a write
    /// transaction if it does not exist.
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
        self.inner.open_store(name, config, txn)
    }

    /// `true` if a store called `name` exists (Java: `storeExists`).
    pub fn store_exists(&self, name: &str, txn: &Transaction<'_>) -> Result<bool> {
        self.inner.store_exists(name, txn)
    }

    /// Names of all stores, without internal ones (Java:
    /// `getAllStoreNames`).
    pub fn all_store_names(&self, txn: &Transaction<'_>) -> Result<Vec<String>> {
        self.inner.check_txn(txn)?;
        txn.store_names()
    }

    /// Removes the store `name` and its data (Java: `removeStore`).
    pub fn remove_store(&self, name: &str, txn: &Transaction<'_>) -> Result<()> {
        self.inner.check_txn(txn)?;
        let meta = txn
            .store_meta(name)?
            .ok_or_else(|| Error::NotFound(format!("store '{name}'")))?;
        txn.remove_store(meta)
    }

    /// Removes all data of the store `name` (Java: `truncateStore`). Like
    /// in Java the store gets a new identity: reopen it with
    /// [`open_store`](Self::open_store) after truncating.
    pub fn truncate_store(&self, name: &str, txn: &Transaction<'_>) -> Result<()> {
        self.inner.check_txn(txn)?;
        let meta = txn
            .store_meta(name)?
            .ok_or_else(|| Error::NotFound(format!("store '{name}'")))?;
        txn.truncate_store(meta)
    }

    /// Runs one GC cycle now in the calling thread: deletes cleaned files
    /// that no transaction can read any more, and cleans the most fragmented
    /// files if the log's utilization is below `gc_min_utilization` (Java:
    /// `gc()` wakes the GC thread instead). Does nothing while suspended or
    /// when the GC is disabled.
    pub fn gc(&self) -> Result<()> {
        if !self.inner.config.gc_enabled || self.inner.is_read_only() {
            return Ok(());
        }
        gc::run_cycle(&self.inner).map(|_| ())
    }

    /// Suspends the GC (Java: `suspendGC`); calls nest.
    pub fn suspend_gc(&self) {
        self.inner.gc_suspended.fetch_add(1, Ordering::SeqCst);
        // Wait for a running cycle to finish.
        drop(self.inner.gc_run.lock());
    }

    /// Resumes the GC after [`suspend_gc`](Self::suspend_gc) (Java:
    /// `resumeGC`).
    pub fn resume_gc(&self) {
        let _ = self
            .inner
            .gc_suspended
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
    }

    /// Closes the environment: stops the GC, stores the utilization profile,
    /// completes the last log page, syncs, and marks the environment as
    /// correctly closed in `startup-metadata`. Dropping the environment does
    /// the same but can only log errors.
    pub fn close(self) -> Result<()> {
        self.close_inner()
    }

    fn close_inner(&self) -> Result<()> {
        if let Some(t) = self.gc_thread.lock().take() {
            t.stop();
        }
        self.inner.close()
    }
}

impl Drop for Environment {
    fn drop(&mut self) {
        if let Err(e) = self.close_inner() {
            log::error!(
                "entitystore: closing {} failed: {e}",
                self.inner.dir.display()
            );
        }
    }
}

impl EnvInner {
    pub(crate) fn log(&self) -> &LogReader {
        &self.log
    }

    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    pub(crate) fn config(&self) -> &EnvConfig {
        &self.config
    }

    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    pub(crate) fn is_read_only(&self) -> bool {
        self.writer.is_none()
    }

    pub(crate) fn gc(&self) -> &Mutex<GcState> {
        &self.gc
    }

    pub(crate) fn gc_run_lock(&self) -> MutexGuard<'_, ()> {
        self.gc_run.lock()
    }

    pub(crate) fn gc_suspended(&self) -> bool {
        self.gc_suspended.load(Ordering::SeqCst) > 0
    }

    pub(crate) fn policy(&self) -> Policy {
        Policy {
            max: self.config.tree_max_page_size as usize,
            dup_max: self.config.tree_dup_max_page_size as usize,
        }
    }

    /// Publishes a new committed root; returns its snapshot.
    pub(crate) fn publish(&self, root: DatabaseRoot) -> Arc<Snapshot> {
        let token = Arc::new(Token::default());
        let _ = self.snapshot.load().token.next.set(token.clone());
        let snapshot = Arc::new(Snapshot {
            root: Some(root),
            token,
        });
        self.snapshot.store(snapshot.clone());
        snapshot
    }

    pub(crate) fn begin_read_only_transaction(&self) -> Transaction<'_> {
        Transaction::read_only(self, self.snapshot.load_full())
    }

    pub(crate) fn begin_transaction(&self) -> Result<Transaction<'_>> {
        let writer = self
            .writer
            .as_ref()
            .ok_or_else(|| Error::ReadOnly("environment is opened read-only".into()))?;
        let guard = writer.lock();
        if guard.closed {
            return Err(Error::InvalidArgument("environment is closed".into()));
        }
        // Loaded under the writer lock: nobody can commit in between.
        Ok(Transaction::writable(
            self,
            self.snapshot.load_full(),
            guard,
        ))
    }

    pub(crate) fn compute_in_transaction<T>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        let txn = self.begin_transaction()?;
        match f(&txn) {
            Ok(v) => {
                txn.commit()?;
                Ok(v)
            }
            Err(e) => {
                txn.abort();
                Err(e)
            }
        }
    }

    pub(crate) fn open_store(
        &self,
        name: &str,
        config: StoreConfig,
        txn: &Transaction<'_>,
    ) -> Result<Store> {
        self.check_txn(txn)?;
        let Some(meta) = txn.store_meta(name)? else {
            let Some(kind) = config.kind() else {
                return Err(Error::NotFound(format!("store '{name}'")));
            };
            if txn.is_read_only() {
                return Err(Error::ReadOnly(format!(
                    "can't create store '{name}' in a read-only transaction"
                )));
            }
            return txn.create_store(name, kind);
        };
        if let Some(wanted) = config.kind() {
            if wanted.duplicates != meta.kind.duplicates {
                return Err(Error::InvalidArgument(format!(
                    "store '{name}' was created with duplicates = {}, opened with {}",
                    meta.kind.duplicates, wanted.duplicates
                )));
            }
            if meta.kind.prefixing && !wanted.prefixing {
                return Err(Error::InvalidArgument(format!(
                    "store '{name}' was created with key prefixing, opened without"
                )));
            }
            // wanted.prefixing && !stored: open as stored (Java does the same).
        }
        Ok(Store::new(self.id, name, meta.structure_id, meta.kind))
    }

    pub(crate) fn store_exists(&self, name: &str, txn: &Transaction<'_>) -> Result<bool> {
        self.check_txn(txn)?;
        Ok(txn.store_meta(name)?.is_some())
    }

    pub(crate) fn check_txn(&self, txn: &Transaction<'_>) -> Result<()> {
        if txn.env_id() != self.id {
            return Err(Error::InvalidArgument(
                "transaction belongs to another environment".into(),
            ));
        }
        Ok(())
    }

    /// Accounts the records a commit made unreachable.
    pub(crate) fn fetch_expired(&self, expired: &[(u64, u64)]) {
        if self.config.gc_enabled {
            let files = self.log.files();
            self.gc
                .lock()
                .fetch_expired(self.log.geometry(), expired, &files);
        }
    }

    fn close(&self) -> Result<()> {
        let Some(writer) = &self.writer else {
            return Ok(());
        };
        if self.config.gc_enabled {
            let (closed, broken) = {
                let w = writer.lock();
                (w.closed, w.broken)
            };
            if !closed && !broken {
                // Like Java's close: force-save the utilization profile.
                let profile = self.gc.lock().profile.clone();
                if profile.valid {
                    self.compute_in_transaction(|txn| gc::save_profile(self, txn, &profile))?;
                }
            }
        }
        let mut w = writer.lock();
        if w.closed {
            return Ok(());
        }
        w.closed = true;
        if w.broken {
            log::warn!(
                "entitystore: {} closed after a failed commit; it will be recovered on open",
                self.dir.display()
            );
            return Ok(());
        }
        w.log.close(&self.log)?;
        let root = self.snapshot.load().root.map_or(-1, |r| r.address as i64);
        let g = self.log.geometry();
        let meta = StartupMetadata {
            version: w.close_version,
            environment_format_version: ENVIRONMENT_FORMAT_VERSION,
            root_address: root,
            page_size: g.page_size as u32,
            file_length_boundary: g.file_size,
            correctly_closed: true,
            from_zero_file: w.close_zero_file,
        };
        write_metadata(&self.dir, &meta)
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
        "entitystore: {} was not closed correctly, scanning the log for the last DatabaseRoot",
        log.dir().display()
    );
    let mut last = None;
    for rec in log.iter_from(log.low_address()) {
        let rec = match rec {
            Ok(r) => r,
            Err(e) => {
                log::warn!("entitystore: log scan stopped: {e}");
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

/// Prepares writing: recovery, padding of a partial page, initial records of
/// a new environment and the "open" startup metadata. Returns the writer and
/// the root to start from.
fn open_writer(
    dir: &Path,
    log: &LogReader,
    config: &EnvConfig,
    root: Option<DatabaseRoot>,
) -> Result<(WriterState, DatabaseRoot)> {
    let metadata = log.metadata().cloned();
    let closed = metadata.as_ref().is_some_and(|m| m.correctly_closed);
    if let Some(r) = root
        && !closed
    {
        // Everything after the last complete commit is discarded, including
        // bytes on disk that are not covered by a hash (they are beyond the
        // reader's high address but still in the file).
        let end = log.read(r.address)?.end;
        let disk_end = log.files().last().map_or(0, |(a, len)| a + len);
        if disk_end > end {
            log::warn!(
                "entitystore: recovering {}: discarding log after the last commit ({disk_end} -> {end})",
                dir.display()
            );
            truncate_log(dir, log, end)?;
        }
    }
    let mut writer = LogWriter::open(log, config)?;
    if writer.high() % log.geometry().page_size != 0 {
        // Like Java: complete the partially written page.
        writer.pad_page(log)?;
        writer.sync(log)?;
    }
    let root = match root {
        Some(r) => r,
        None => {
            // New environment: an empty MetaTree and the first DatabaseRoot.
            let policy = Policy {
                max: config.tree_max_page_size as usize,
                dup_max: config.tree_dup_max_page_size as usize,
            };
            let mut meta = BTreeMut::empty(false, policy);
            let meta_root = meta.save(log, &mut writer, META_TREE_ID)?;
            let data = encode_database_root(meta_root, META_TREE_ID);
            let address = writer.write(log, DATABASE_ROOT_TYPE, 0, &data)?;
            writer.flush(log)?;
            DatabaseRoot {
                address,
                meta_root,
                last_structure_id: META_TREE_ID,
            }
        }
    };
    // Startup metadata protocol of Java's StartupMetadata.open/closeAndUpdate.
    let g = log.geometry();
    let (stub_version, stub_zero, close_version, close_zero) = match &metadata {
        Some(m) => (
            m.version + 1,
            !m.from_zero_file,
            m.version + 2,
            m.from_zero_file,
        ),
        None => (2, true, 1, false),
    };
    write_metadata(
        dir,
        &StartupMetadata {
            version: stub_version,
            environment_format_version: ENVIRONMENT_FORMAT_VERSION,
            root_address: -1,
            page_size: g.page_size as u32,
            file_length_boundary: g.file_size,
            correctly_closed: false,
            from_zero_file: stub_zero,
        },
    )?;
    Ok((
        WriterState {
            log: writer,
            last_structure_id: root.last_structure_id,
            broken: false,
            close_version,
            close_zero_file: close_zero,
            closed: false,
        },
        root,
    ))
}

/// Cuts the log at `end` (recovery): later files are deleted, the file
/// containing `end` is truncated, and the valid prefix of its last page
/// becomes the reader's tail page for the writer to complete.
fn truncate_log(dir: &Path, log: &LogReader, end: u64) -> Result<()> {
    let g = log.geometry();
    let page = g.page_of(end);
    let prefix_len = (end - page) as usize;
    let prefix = if prefix_len > 0 {
        log.page(page)?[..prefix_len].to_vec()
    } else {
        Vec::new()
    };
    for (addr, len) in log.files() {
        let path = dir.join(log_file_name(addr));
        if addr >= end {
            make_writable(&path)?;
            std::fs::remove_file(&path)?;
        } else if addr + len > end {
            make_writable(&path)?;
            // Drop the memory map before shrinking the file.
            log.publish_file(addr, false)?;
            OpenOptions::new()
                .write(true)
                .open(&path)?
                .set_len(end - addr)?;
            log.publish_file_len(addr, end - addr);
        }
    }
    log.forget_from(end);
    if !prefix.is_empty() {
        log.publish_tail(Some((page, prefix.into())), end);
    }
    Ok(())
}

fn make_writable(path: &Path) -> Result<()> {
    let mut perms = std::fs::metadata(path)?.permissions();
    if perms.readonly() {
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        std::fs::set_permissions(path, perms)?;
    }
    Ok(())
}

/// Stores `m` into its metadata file and deletes the other one, like Java's
/// `StartupMetadata.store` (create-new + force, then delete).
fn write_metadata(dir: &Path, m: &StartupMetadata) -> Result<()> {
    let (name, other) = if m.from_zero_file {
        (ZERO_FILE_NAME, FIRST_FILE_NAME)
    } else {
        (FIRST_FILE_NAME, ZERO_FILE_NAME)
    };
    let path = dir.join(name);
    if path.exists() {
        std::fs::remove_file(&path)?;
    }
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    f.write_all(&m.serialize())?;
    f.sync_all()?;
    let other = dir.join(other);
    if other.exists() {
        std::fs::remove_file(other)?;
    }
    #[cfg(unix)]
    std::fs::File::open(dir)?.sync_all()?;
    Ok(())
}
