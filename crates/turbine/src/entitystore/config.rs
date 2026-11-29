//! Configuration of environments and entity stores.
//!
//! Defaults mirror Xodus' `EnvironmentConfig` / `PersistentEntityStoreConfig`
//! default values so that files written here look like files written by Java
//! with default settings.

/// Configuration of an [`Environment`](crate::entitystore) (Java: `EnvironmentConfig`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct EnvConfig {
    /// Size of a single `.xd` file in bytes (Java: `log.fileSize`, KiB there).
    pub log_file_size: u64,
    /// Log page size in bytes (Java: `log.cachePageSize`).
    pub page_size: u32,
    /// Open the environment read-only.
    pub read_only: bool,
    /// Memory budget of the log page cache in bytes. Java sizes its cache as
    /// a share of the heap (`log.cache.memoryPercentage`); a fixed budget
    /// suits drones better.
    pub log_cache_bytes: u64,
    /// `fsync` at every commit (Java: `log.durableWrite`, default `false`).
    /// Without it a commit reaches the OS on return and the disk at the
    /// next periodic sync; after a crash the environment reopens at a
    /// consistent earlier commit.
    pub durable_write: bool,
    /// Longest interval between syncs in milliseconds when `durable_write`
    /// is off (Java: `log.syncPeriod`).
    pub sync_period_ms: u64,
    /// Make completed `.xd` files read-only on disk (Java:
    /// `log.fullFileReadonly`).
    pub full_file_readonly: bool,
    /// Max entries in a BTree page (Java: `tree.maxPageSize`).
    pub tree_max_page_size: u32,
    /// Max entries in a duplicates sub-tree page (Java: `tree.dupMaxPageSize`).
    pub tree_dup_max_page_size: u32,
    /// Enable the GC: keep the utilization profile `exodus.gc.up` and clean
    /// fragmented files (Java: `gc.enabled`). With `gc_background_thread`
    /// a `std::thread` does it periodically; otherwise only
    /// [`Environment::gc`](crate::entitystore::Environment::gc) runs it.
    pub gc_enabled: bool,
    /// Run the GC in a background thread (Java always does).
    pub gc_background_thread: bool,
    /// Target minimum utilization in percent of the log (Java:
    /// `gc.minUtilization`).
    pub gc_min_utilization: u32,
    /// Number of the most recent files the GC never cleans (Java:
    /// `gc.fileMinAge`).
    pub gc_file_min_age: u32,
    /// Delay before a cleaned file is deleted, in milliseconds (Java:
    /// `gc.filesDeletionDelay`).
    pub gc_files_deletion_delay_ms: u64,
    /// Period of the background GC thread in milliseconds (Java:
    /// `gc.runPeriod`).
    pub gc_run_period_ms: u64,
}

impl Default for EnvConfig {
    fn default() -> Self {
        Self {
            log_file_size: 8 * 1024 * 1024,
            page_size: 64 * 1024,
            read_only: false,
            log_cache_bytes: 16 * 1024 * 1024,
            durable_write: false,
            sync_period_ms: 10_000,
            full_file_readonly: true,
            tree_max_page_size: 128,
            tree_dup_max_page_size: 8,
            gc_enabled: true,
            gc_background_thread: true,
            gc_min_utilization: 50,
            gc_file_min_age: 2,
            gc_files_deletion_delay_ms: 5_000,
            gc_run_period_ms: 5_000,
        }
    }
}

/// Configuration of a `PersistentEntityStore` (Java: `PersistentEntityStoreConfig`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct EntityStoreConfig {
    /// Environment configuration used when the store opens its own environment.
    pub env: EnvConfig,
    /// Blobs up to this size are stored inline in the log
    /// (Java: `maxInPlaceBlobSize`).
    pub max_in_place_blob_size: u32,
    /// Enable the query result cache.
    pub caching_enabled: bool,
    /// Capacity of the query result cache in entity ids over all cached
    /// results (16 bytes each).
    pub query_cache_capacity: u64,
}

impl Default for EntityStoreConfig {
    fn default() -> Self {
        Self {
            env: EnvConfig::default(),
            max_in_place_blob_size: 10_000,
            caching_enabled: true,
            query_cache_capacity: 1 << 20,
        }
    }
}
