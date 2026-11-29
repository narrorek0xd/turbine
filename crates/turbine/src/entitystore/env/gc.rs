//! Garbage collector (Java: `jetbrains.exodus.gc`).
//!
//! * The utilization profile counts free bytes per `.xd` file: every commit
//!   adds the lengths of the records it made unreachable (and its padding).
//!   It is persisted in the internal store `exodus.gc.up` (file address as
//!   `LongBinding` compressed → varint free bytes) exactly as Java does, so
//!   Java can keep using it.
//! * A cycle picks the files with the most free space (Java's
//!   `getFilesSortedByUtilization`), rewrites every record of those files
//!   that is still reachable (tree scan, Java's `reclaimByTreeIteration`) in
//!   one write transaction, and schedules the files for deletion.
//! * A file is deleted once no snapshot older than that commit is alive
//!   (tracked without locks through snapshot tokens) and the deletion delay
//!   has passed.

use super::meta::UTILIZATION_PROFILE_STORE;
use super::store::StoreConfig;
use super::txn::{MutTree, Transaction};
use super::{EnvInner, Token};
use crate::entitystore::codec::{
    read_compressed_u64, read_varint, write_compressed_u64, write_varint,
};
use crate::entitystore::error::Result;
use crate::entitystore::logfile::{Geometry, log_file_name};
use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

/// Free bytes per file.
#[derive(Debug, Default, Clone)]
pub(crate) struct Profile {
    pub free: BTreeMap<u64, u64>,
    /// Loaded or computed (otherwise it is recomputed before the next cycle).
    pub valid: bool,
}

struct Pending {
    file: u64,
    /// Token of the last snapshot taken before the cleaning commit.
    guard: Weak<Token>,
    since: Instant,
}

/// GC state shared by commits, cycles and close.
#[derive(Default)]
pub(crate) struct GcState {
    pub profile: Profile,
    pending: Vec<Pending>,
}

impl std::fmt::Debug for GcState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GcState")
            .field("files", &self.profile.free.len())
            .field("pending", &self.pending.len())
            .finish()
    }
}

/// Bytes of a file that can hold records (Java: `usefulFileSize`).
fn useful_file_size(g: Geometry) -> u64 {
    (g.file_size / g.page_size) * g.chunk()
}

impl GcState {
    /// Accounts the records expired by a commit (Java:
    /// `UtilizationProfile.fetchExpiredLoggables`); new files start at 0.
    pub fn fetch_expired(&mut self, g: Geometry, expired: &[(u64, u64)], files: &[(u64, u64)]) {
        if !self.profile.valid {
            return;
        }
        for (f, _) in files {
            self.profile.free.entry(*f).or_insert(0);
        }
        let mut seen = HashSet::new();
        for &(a, len) in expired {
            if seen.insert(a) {
                *self.profile.free.entry(g.file_of(a)).or_insert(0) += len;
            }
        }
    }

    fn is_pending(&self, file: u64) -> bool {
        self.pending.iter().any(|p| p.file == file)
    }
}

/// Loads the profile from `exodus.gc.up` with Java's consistency check: the
/// files with non-zero free bytes must be exactly the files of the log.
pub(crate) fn load_profile(env: &EnvInner) -> Result<Profile> {
    let txn = env.begin_read_only_transaction();
    let files: Vec<u64> = env.log().files().iter().map(|(a, _)| *a).collect();
    if !env.store_exists(UTILIZATION_PROFILE_STORE, &txn)? {
        let empty = txn.store_names()?.is_empty() && files.len() <= 1;
        return Ok(Profile {
            free: files.iter().map(|f| (*f, 0)).collect(),
            valid: empty,
        });
    }
    let store = env.open_store(
        UTILIZATION_PROFILE_STORE,
        StoreConfig::WithoutDuplicates,
        &txn,
    )?;
    let mut free = BTreeMap::new();
    let mut c = store.open_cursor(&txn)?;
    while c.next()? {
        let (file, _) = read_compressed_u64(c.key())?;
        let (bytes, _) = read_varint(c.value())?;
        if bytes != 0 {
            free.insert(file, bytes);
        }
    }
    let consistent = free.keys().copied().collect::<Vec<_>>() == files;
    if !consistent {
        log::info!(
            "entitystore: utilization profile of {} is inconsistent, it will be recomputed",
            env.dir().display()
        );
    }
    Ok(Profile {
        free,
        valid: consistent,
    })
}

/// Computes the profile from the reachable records of every store
/// (Java: `ComputeUtilizationFromScratchJob`; the MetaTree is not counted).
pub(crate) fn recompute(env: &EnvInner) -> Result<Profile> {
    let g = env.log().geometry();
    let txn = env.begin_read_only_transaction();
    let mut names = txn.store_names()?;
    if env.store_exists(UTILIZATION_PROFILE_STORE, &txn)? {
        names.push(UTILIZATION_PROFILE_STORE.to_owned());
    }
    let Some(meta) = txn.meta_tree()? else {
        return Ok(Profile {
            free: BTreeMap::new(),
            valid: true,
        });
    };
    let log = env.log();
    let mut used: BTreeMap<u64, u64> = BTreeMap::new();
    for name in names {
        let Some(s) = meta.store(&name)? else {
            continue;
        };
        let tree = MutTree::load(
            log,
            s.kind,
            meta.root_address(s.structure_id)?,
            env.policy(),
        )?;
        let mut err = None;
        tree.walk_addresses(log, &mut |a| match log.read(a) {
            Ok(l) => *used.entry(g.file_of(a)).or_insert(0) += l.length(),
            Err(e) => err = Some(e),
        })?;
        if let Some(e) = err {
            return Err(e);
        }
    }
    let useful = useful_file_size(g);
    Ok(Profile {
        free: used
            .into_iter()
            .map(|(f, u)| (f, useful.saturating_sub(u)))
            .collect(),
        valid: true,
    })
}

/// Files to clean, most fragmented first (Java:
/// `UtilizationProfile.getFilesSortedByUtilization`).
fn select_files(env: &EnvInner, state: &GcState) -> Vec<u64> {
    let g = env.log().geometry();
    let cfg = env.config();
    let files: Vec<u64> = env.log().files().iter().map(|(a, _)| *a).collect();
    // Never the file being written, whatever the configured minimum age.
    let min_age = (cfg.gc_file_min_age as usize).max(1);
    let candidates = &files[..files.len().saturating_sub(min_age)];
    let useful = useful_file_size(g);
    let max_free_percent = u64::from(100 - cfg.gc_min_utilization.min(100));
    let max_free = useful * max_free_percent / 100;
    let mut total_cleanable = 0u64;
    let mut total_free = 0u64;
    let mut fragmented = Vec::new();
    for &f in candidates {
        if state.is_pending(f) {
            continue;
        }
        total_cleanable += useful;
        match state.profile.free.get(&f) {
            None => {
                fragmented.push((f, useful));
                total_free += useful;
            }
            Some(&free) => {
                if free > max_free {
                    fragmented.push((f, free));
                }
                total_free += free;
            }
        }
    }
    fragmented.sort_by_key(|f| std::cmp::Reverse(f.1));
    let mut out = Vec::new();
    for (f, free) in fragmented {
        if total_free <= total_cleanable * max_free_percent / 100 {
            break;
        }
        out.push(f);
        total_free -= free;
    }
    out
}

/// Writes the profile into `exodus.gc.up` (Java: `UtilizationProfile.save`).
pub(crate) fn save_profile(env: &EnvInner, txn: &Transaction<'_>, profile: &Profile) -> Result<()> {
    let store = env.open_store(
        UTILIZATION_PROFILE_STORE,
        StoreConfig::WithoutDuplicates,
        txn,
    )?;
    let mut stale = Vec::new();
    let mut c = store.open_cursor(txn)?;
    while c.next()? {
        let (file, _) = read_compressed_u64(c.key())?;
        if !profile.free.contains_key(&file) {
            stale.push(c.key().to_vec());
        }
    }
    drop(c);
    for k in stale {
        store.delete(txn, &k)?;
    }
    for (&file, &free) in &profile.free {
        let mut k = Vec::with_capacity(9);
        write_compressed_u64(&mut k, file);
        let mut v = Vec::with_capacity(9);
        write_varint(&mut v, free);
        if store.get(txn, &k)?.as_deref() != Some(&v[..]) {
            store.put(txn, &k, &v)?;
        }
    }
    Ok(())
}

/// What a GC cycle did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CycleStats {
    pub cleaned: usize,
    pub deleted: usize,
}

/// One GC cycle: delete files that became free, clean the most fragmented
/// files, delete again.
pub(crate) fn run_cycle(env: &EnvInner) -> Result<CycleStats> {
    let _running = env.gc_run_lock();
    let mut stats = CycleStats {
        deleted: delete_pending(env)?,
        ..CycleStats::default()
    };
    if env.gc_suspended() || env.is_read_only() {
        return Ok(stats);
    }
    if !env.gc().lock().profile.valid {
        let p = recompute(env)?;
        env.gc().lock().profile = p;
    }
    let files = {
        let state = env.gc().lock();
        select_files(env, &state)
    };
    if files.is_empty() {
        return Ok(stats);
    }
    clean_files(env, &files)?;
    stats.cleaned = files.len();
    stats.deleted += delete_pending(env)?;
    Ok(stats)
}

/// Rewrites everything reachable in `files` in one write transaction.
fn clean_files(env: &EnvInner, files: &[u64]) -> Result<()> {
    let g = env.log().geometry();
    let txn = env.begin_transaction()?;
    let guard = Arc::downgrade(&txn.snapshot_token());
    for &f in files {
        log::info!(
            "entitystore: GC cleans {} in {}",
            log_file_name(f),
            env.dir().display()
        );
        txn.reclaim_range(f, f + g.file_size)?;
    }
    let profile = {
        let mut state = env.gc().lock();
        for &f in files {
            state.profile.free.insert(f, 0); // Java: resetFile
        }
        state.profile.clone()
    };
    save_profile(env, &txn, &profile)?;
    txn.commit()?;
    let now = Instant::now();
    let mut state = env.gc().lock();
    for &f in files {
        state.pending.push(Pending {
            file: f,
            guard: guard.clone(),
            since: now,
        });
    }
    Ok(())
}

/// Deletes cleaned files that no live snapshot can read any more.
fn delete_pending(env: &EnvInner) -> Result<usize> {
    let delay = Duration::from_millis(env.config().gc_files_deletion_delay_ms);
    let ready: Vec<u64> = {
        let mut state = env.gc().lock();
        let (ready, keep): (Vec<Pending>, Vec<Pending>) = std::mem::take(&mut state.pending)
            .into_iter()
            .partition(|p| p.guard.upgrade().is_none() && p.since.elapsed() >= delay);
        state.pending = keep;
        ready.into_iter().map(|p| p.file).collect()
    };
    for &f in &ready {
        env.log().remove_file(f);
        let path = env.dir().join(log_file_name(f));
        let mut perms = std::fs::metadata(&path)?.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        std::fs::set_permissions(&path, perms)?;
        std::fs::remove_file(&path)?;
        env.gc().lock().profile.free.remove(&f);
        log::info!("entitystore: GC deleted {}", log_file_name(f));
    }
    Ok(ready.len())
}

/// Handle of the background GC thread.
pub(crate) struct GcThread {
    stop: crossbeam_channel::Sender<()>,
    handle: std::thread::JoinHandle<()>,
}

impl GcThread {
    /// Starts the thread; it holds only a weak reference to the environment.
    pub fn spawn(env: Weak<EnvInner>, period: Duration) -> std::io::Result<Self> {
        let (stop, rx) = crossbeam_channel::bounded::<()>(1);
        let handle = std::thread::Builder::new()
            .name("entitystore-gc".into())
            .spawn(move || {
                while let Err(crossbeam_channel::RecvTimeoutError::Timeout) =
                    rx.recv_timeout(period)
                {
                    let Some(env) = env.upgrade() else { break };
                    if let Err(e) = run_cycle(&env) {
                        log::warn!("entitystore: GC cycle failed: {e}");
                    }
                }
            })?;
        Ok(Self { stop, handle })
    }

    /// Stops the thread and waits for it.
    pub fn stop(self) {
        let _ = self.stop.send(());
        let _ = self.handle.join();
    }
}
