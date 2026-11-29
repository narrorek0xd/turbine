//! `PersistentEntityStore`: opening, naming rules, transactions.

use std::fmt;
use std::path::Path;
use std::str::FromStr;

use super::blob::BlobVault;
use super::cache::QueryCache;
use super::txn::StoreTransaction;
use crate::entitystore::codec;
use crate::entitystore::config::EntityStoreConfig;
use crate::entitystore::env::{Environment, StoreConfig};
use crate::entitystore::error::{Error, Result};

/// Identity of an entity: entity type id and local id (Java:
/// `PersistentEntityId`). Displayed and parsed as `"<type>-<local>"`, e.g. `"3-1024"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EntityId {
    /// Id of the entity type (from the entity types dictionary).
    pub type_id: i32,
    /// Id of the entity within its type (from the type's sequence).
    pub local_id: i64,
}

impl EntityId {
    /// Creates an id.
    pub fn new(type_id: i32, local_id: i64) -> Self {
        Self { type_id, local_id }
    }

    /// `LinkValue` / `EntityIdBinding` form: compressed int type id,
    /// compressed long local id.
    pub(crate) fn write(&self, out: &mut Vec<u8>) {
        codec::write_compressed_u32(out, self.type_id as u32);
        codec::write_compressed_u64(out, self.local_id as u64);
    }

    pub(crate) fn read(buf: &[u8]) -> Result<(Self, usize)> {
        let (t, a) = codec::read_compressed_u32(buf)?;
        let (l, b) = codec::read_compressed_u64(&buf[a..])?;
        Ok((Self::new(t as i32, l as i64), a + b))
    }
}

impl fmt::Display for EntityId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}-{}", self.type_id, self.local_id)
    }
}

impl FromStr for EntityId {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        let bad = || Error::InvalidArgument(format!("not an entity id: '{s}'"));
        let (t, l) = s.split_once('-').ok_or_else(bad)?;
        let type_id: i32 = t.parse().map_err(|_| bad())?;
        let local_id: i64 = l.parse().map_err(|_| bad())?;
        if type_id < 0 || local_id < 0 {
            return Err(bad());
        }
        Ok(Self::new(type_id, local_id))
    }
}

/// Store names (Java: `StoreNamingRules`).
#[derive(Debug, Clone)]
pub(crate) struct Names {
    prefix: String,
}

/// Global store of all sequences (not prefixed).
pub(crate) const SEQUENCES: &str = "sequences";
/// Sequence of file blob handles (not prefixed).
pub(crate) const BLOB_HANDLES_SEQUENCE: &str = "blob.handles.sequence";

impl Names {
    fn new(store_name: &str) -> Self {
        Self {
            prefix: format!("{store_name}."),
        }
    }

    fn fq(&self, local: &str) -> String {
        format!("{}{local}", self.prefix)
    }

    pub(crate) fn entity_types(&self) -> String {
        self.fq("entity.types")
    }
    pub(crate) fn property_ids(&self) -> String {
        self.fq("property.types")
    }
    pub(crate) fn link_ids(&self) -> String {
        self.fq("link.types")
    }
    pub(crate) fn property_custom_types(&self) -> String {
        self.fq("property.custom.types")
    }
    pub(crate) fn entity_types_sequence(&self) -> String {
        self.fq("entity.types.sequence")
    }
    pub(crate) fn property_ids_sequence(&self) -> String {
        self.fq("property.types.sequence")
    }
    pub(crate) fn link_ids_sequence(&self) -> String {
        self.fq("link.types.sequence")
    }
    pub(crate) fn entities_sequence(&self, type_id: i32) -> String {
        self.fq(&format!("entities.sequences#{type_id}"))
    }
    pub(crate) fn entities(&self, type_id: i32) -> String {
        self.fq(&format!("entities#{type_id}"))
    }
    pub(crate) fn properties(&self, type_id: i32) -> String {
        self.fq(&format!("properties#{type_id}"))
    }
    pub(crate) fn links(&self, type_id: i32) -> String {
        self.fq(&format!("links#{type_id}"))
    }
    /// The v1 blobs table (`getBlobsObsoleteTableName`).
    pub(crate) fn blobs(&self, type_id: i32) -> String {
        self.fq(&format!("blobs#{type_id}"))
    }
    pub(crate) fn blob_file_lengths(&self) -> String {
        self.fq("blobFileLengths")
    }
    pub(crate) fn internal_settings(&self) -> String {
        self.fq("----internal.settings----")
    }
}

/// Second column of a two-column table (`TwoColumnTable.secondColumnDatabaseName`).
pub(crate) fn reverse(name: &str) -> String {
    format!("{name}#reverse")
}

/// Field index of a table (`Table.ALL_IDX`).
pub(crate) fn all_idx(name: &str) -> String {
    format!("{name}#all_idx")
}

/// Value index of a property (`PropertiesTable.valueIndexName`).
pub(crate) fn value_idx(properties: &str, property_id: i32) -> String {
    format!("{properties}#value_idx{property_id}")
}

/// Settings Java writes into a new store (`applyRefactorings(fromScratch =
/// true)` with the v1 format and a disk blob vault); with them present Java
/// runs no refactoring when it opens the store.
const FROM_SCRATCH_SETTINGS: [(&str, &str); 8] = [
    ("Null-indices refactored", "yes"),
    ("Blobs' null-indices present", "yes"),
    ("refactorDropEmptyPrimaryLinkTables() applied", "y"),
    ("refactorMakeLinkTablesConsistent() applied", "y"),
    ("refactorMakePropTablesConsistent() applied", "y"),
    ("refactorFixNegativeFloatAndDoubleProps() applied", "y"),
    ("Link null-indices present", "y"),
    ("refactorBlobFileLengths() applied", "y"),
];

/// Encodes a string like `StringBinding.stringToEntry`.
pub(crate) fn string_entry(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() + 1);
    codec::write_string(&mut out, Some(s));
    out
}

/// A transactional entity store binary compatible with Xodus'
/// `PersistentEntityStore` ("v1" format, Java's default).
///
/// `Send + Sync`; share it with `Arc`. Reads never block; one write
/// transaction runs at a time.
#[derive(Debug)]
pub struct PersistentEntityStore {
    env: Environment,
    name: String,
    pub(crate) names: Names,
    pub(crate) config: EntityStoreConfig,
    pub(crate) vault: BlobVault,
    cache: QueryCache,
}

impl PersistentEntityStore {
    /// Opens (or creates) the entity store `name` in the environment at
    /// `path` (Java's default name is `"persistentEntityStore"`).
    pub fn open(path: impl AsRef<Path>, name: &str, config: EntityStoreConfig) -> Result<Self> {
        let env = Environment::open(path, config.env.clone())?;
        Self::with_environment(env, name, config)
    }

    /// Opens the entity store `name` in an already opened environment; the
    /// store owns it from now on. `config.env` is ignored.
    pub fn with_environment(
        env: Environment,
        name: &str,
        config: EntityStoreConfig,
    ) -> Result<Self> {
        if name.is_empty() {
            return Err(Error::InvalidArgument("empty entity store name".into()));
        }
        let vault = BlobVault::open(env.location(), env.is_read_only())?;
        let store = Self {
            cache: QueryCache::new(config.caching_enabled, config.query_cache_capacity),
            names: Names::new(name),
            name: name.to_owned(),
            config,
            vault,
            env,
        };
        if !store.env.is_read_only() {
            store.init()?;
        }
        Ok(store)
    }

    /// Creates the basic stores and, for a new store, the settings Java
    /// expects (`PersistentEntityStoreImpl.init`).
    fn init(&self) -> Result<()> {
        let env = &self.env;
        let txn = env.begin_transaction()?;
        let n = &self.names;
        env.open_store(SEQUENCES, StoreConfig::WithoutDuplicates, &txn)?;
        env.open_store(
            &n.blob_file_lengths(),
            StoreConfig::WithoutDuplicatesWithPrefixing,
            &txn,
        )?;
        for (table, cfg) in [
            (n.entity_types(), StoreConfig::WithoutDuplicates),
            (n.property_ids(), StoreConfig::WithoutDuplicates),
            (n.link_ids(), StoreConfig::WithoutDuplicates),
            (
                n.property_custom_types(),
                StoreConfig::WithoutDuplicatesWithPrefixing,
            ),
        ] {
            env.open_store(&table, cfg, &txn)?;
            env.open_store(&reverse(&table), cfg, &txn)?;
        }
        let settings_name = n.internal_settings();
        if !env.store_exists(&settings_name, &txn)? {
            let settings = env.open_store(&settings_name, StoreConfig::WithoutDuplicates, &txn)?;
            for (k, v) in FROM_SCRATCH_SETTINGS {
                settings.put(&txn, &string_entry(k), &string_entry(v))?;
            }
        }
        txn.commit()
    }

    pub(crate) fn query_cache(&self) -> &QueryCache {
        &self.cache
    }

    /// Name of the entity store.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Configuration the store was opened with.
    pub fn config(&self) -> &EntityStoreConfig {
        &self.config
    }

    /// The underlying environment.
    pub fn environment(&self) -> &Environment {
        &self.env
    }

    /// Starts a read-only transaction on the current snapshot.
    pub fn begin_read(&self) -> Result<StoreTransaction<'_>> {
        Ok(StoreTransaction::new(
            self,
            self.env.begin_read_only_transaction()?,
        ))
    }

    /// Starts a write transaction (waits while another one is open).
    pub fn begin_write(&self) -> Result<StoreTransaction<'_>> {
        Ok(StoreTransaction::new(self, self.env.begin_transaction()?))
    }

    /// Runs `f` in a read-only transaction.
    pub fn read<T>(&self, f: impl FnOnce(&StoreTransaction<'_>) -> Result<T>) -> Result<T> {
        let txn = self.begin_read()?;
        f(&txn)
    }

    /// Runs `f` in a write transaction: commits if it returns `Ok`, aborts
    /// on `Err`.
    pub fn write<T>(&self, f: impl FnOnce(&StoreTransaction<'_>) -> Result<T>) -> Result<T> {
        let txn = self.begin_write()?;
        let result = f(&txn)?;
        txn.commit()?;
        Ok(result)
    }

    /// Closes the store and its environment.
    pub fn close(self) -> Result<()> {
        self.env.close()
    }

    pub(crate) fn env(&self) -> &Environment {
        &self.env
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entity_id_text_form() {
        let id: EntityId = "3-1024".parse().unwrap();
        assert_eq!(id, EntityId::new(3, 1024));
        assert_eq!(id.to_string(), "3-1024");
        assert!("3".parse::<EntityId>().is_err());
        assert!("-1-2".parse::<EntityId>().is_err());
    }
}
