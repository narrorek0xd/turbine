//! `StoreTransaction`: the entity store's tables on top of one environment
//! transaction (Java: `PersistentStoreTransaction` with the table logic of
//! `PersistentEntityStoreImpl`, `PropertiesTable`, `LinksTable`, `BlobsTable`,
//! `FieldIndex`, `PersistentSequence`, `PersistentSequentialDictionary`).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use super::blob::{self, Blob};
use super::cache::{Dep, Versions};
use super::handle::{Entity, EntityIterable};
use super::query::Plan;
use super::store::{
    BLOB_HANDLES_SEQUENCE, EntityId, PersistentEntityStore, SEQUENCES, all_idx, reverse,
    string_entry, value_idx,
};
use super::value::Value;
use crate::entitystore::codec;
use crate::entitystore::env::{Store, StoreConfig, Transaction};
use crate::entitystore::error::{Error, Result};

/// The three name dictionaries (`PersistentSequentialDictionary`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Dict {
    EntityTypes,
    Properties,
    Links,
}

/// A transaction of a [`PersistentEntityStore`].
///
/// Read-only or read-write; `!Send` like the environment transaction it
/// wraps. Dropping it without [`commit`](Self::commit) aborts it.
pub struct StoreTransaction<'s> {
    store: &'s PersistentEntityStore,
    txn: Transaction<'s>,
    state: RefCell<TxState>,
}

impl std::fmt::Debug for StoreTransaction<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoreTransaction")
            .field("store", &self.store.name())
            .field("read_only", &self.txn.is_read_only())
            .finish()
    }
}

#[derive(Debug, Default)]
struct TxState {
    /// Stores opened by this transaction.
    stores: HashMap<String, Store>,
    names: HashMap<(Dict, String), i32>,
    ids: HashMap<(Dict, i32), String>,
    blobs: PendingBlobs,
    /// Data changed by this transaction since its snapshot (cache bypass
    /// and invalidation at commit).
    dirty: HashSet<Dep>,
    /// Version map of the snapshot; `None` disables the cache.
    versions: Option<Arc<Versions>>,
}

/// Blob files written or released by the transaction; applied after the
/// commit, discarded on abort.
#[derive(Debug, Default)]
struct PendingBlobs {
    /// New blob files: handle → temporary file.
    new: Vec<(u64, PathBuf)>,
    /// Handles whose files are deleted after the commit.
    deleted: Vec<u64>,
}

impl Drop for PendingBlobs {
    fn drop(&mut self) {
        for (_, tmp) in self.new.drain(..) {
            let _ = std::fs::remove_file(tmp);
        }
    }
}

/// `PropertyKey`: compressed local id, compressed property / link / blob id.
pub(crate) fn property_key(local_id: i64, field_id: i32) -> Vec<u8> {
    let mut out = Vec::with_capacity(6);
    codec::write_compressed_u64(&mut out, local_id as u64);
    codec::write_compressed_u32(&mut out, field_id as u32);
    out
}

fn read_property_key(buf: &[u8]) -> Result<(i64, i32)> {
    let (l, n) = codec::read_compressed_u64(buf)?;
    let (f, _) = codec::read_compressed_u32(&buf[n..])?;
    Ok((l as i64, f as i32))
}

fn long_entry(v: i64) -> Vec<u8> {
    let mut out = Vec::with_capacity(4);
    codec::write_compressed_u64(&mut out, v as u64);
    out
}

pub(crate) fn int_entry(v: i32) -> Vec<u8> {
    let mut out = Vec::with_capacity(3);
    codec::write_compressed_u32(&mut out, v as u32);
    out
}

/// `LinkValue`: compressed link id, then the target id.
pub(crate) fn link_value(link_id: i32, target: EntityId) -> Vec<u8> {
    let mut out = int_entry(link_id);
    target.write(&mut out);
    out
}

fn read_link_value(buf: &[u8]) -> Result<EntityId> {
    let (_, n) = codec::read_compressed_u32(buf)?;
    Ok(EntityId::read(&buf[n..])?.0)
}

/// Decoded blob reference from the blobs table.
enum BlobRef {
    Empty,
    Inline(Vec<u8>),
    File(u64),
}

fn parse_blob_entry(entry: &[u8]) -> Result<BlobRef> {
    let (handle, n) = codec::read_compressed_u64(entry)?;
    Ok(match handle {
        blob::EMPTY_HANDLE => BlobRef::Empty,
        blob::IN_PLACE_HANDLE => {
            let (size, m) = codec::read_varint(&entry[n..])?;
            let data = entry
                .get(n + m..n + m + size as usize)
                .ok_or_else(|| Error::Corrupted("truncated inline blob".into()))?;
            BlobRef::Inline(data.to_vec())
        }
        blob::IN_PLACE_REFERENCE_HANDLE => {
            return Err(Error::Unsupported(
                "deduplicated inline blobs (bitmap entity store format)".into(),
            ));
        }
        h => BlobRef::File(h),
    })
}

impl<'s> StoreTransaction<'s> {
    pub(crate) fn new(store: &'s PersistentEntityStore, txn: Transaction<'s>) -> Self {
        let versions = store.query_cache().versions_for(txn.snapshot_root());
        Self {
            store,
            txn,
            state: RefCell::new(TxState {
                versions,
                ..TxState::default()
            }),
        }
    }

    pub(crate) fn env_txn(&self) -> &Transaction<'s> {
        &self.txn
    }

    /// Version map for a query reading `deps`, unless the cache cannot be
    /// used (disabled, snapshot without a map, or data changed here).
    pub(crate) fn cache_versions(&self, deps: &[Dep]) -> Option<Arc<Versions>> {
        let st = self.state.borrow();
        if deps.iter().any(|d| st.dirty.contains(d)) {
            return None;
        }
        st.versions.clone()
    }

    fn touch(&self, dep: Dep) {
        self.state.borrow_mut().dirty.insert(dep);
    }

    /// Environment commit (or flush) with the cache's version handshake.
    fn commit_env(&self, end: bool) -> Result<()> {
        let dirty = std::mem::take(&mut self.state.borrow_mut().dirty);
        if dirty.is_empty() {
            return if end { Ok(()) } else { self.txn.flush() };
        }
        let cache = self.store.query_cache();
        let old = cache.begin_commit();
        let result = self.txn.flush();
        let root = result.as_ref().ok().map(|()| self.txn.snapshot_root());
        cache.end_commit(&old, &dirty, root);
        if result.is_ok() {
            self.state.borrow_mut().versions = cache.versions_for(self.txn.snapshot_root());
        }
        result
    }

    /// `true` for a read-only transaction.
    pub fn is_read_only(&self) -> bool {
        self.txn.is_read_only()
    }

    /// The store this transaction belongs to.
    pub fn store(&self) -> &'s PersistentEntityStore {
        self.store
    }

    /// Commits and ends the transaction. Blob files are moved into the vault
    /// after the log commit (as in Java).
    pub fn commit(self) -> Result<()> {
        self.commit_env(true)?;
        let StoreTransaction { store, txn, state } = self;
        txn.commit()?;
        Self::apply_blobs(store, &mut state.borrow_mut().blobs);
        Ok(())
    }

    /// Aborts the transaction (same as dropping it).
    pub fn abort(self) {}

    /// Commits the changes made so far and keeps the transaction open
    /// (Java: `StoreTransaction.flush`).
    pub fn flush(&self) -> Result<()> {
        self.commit_env(false)?;
        Self::apply_blobs(self.store, &mut self.state.borrow_mut().blobs);
        Ok(())
    }

    fn apply_blobs(store: &PersistentEntityStore, pending: &mut PendingBlobs) {
        for (handle, tmp) in std::mem::take(&mut pending.new) {
            if let Err(e) = store.vault.install(handle, &tmp) {
                log::error!("entitystore: cannot store blob file {handle}: {e}");
            }
        }
        for handle in std::mem::take(&mut pending.deleted) {
            store.vault.delete(handle);
        }
    }

    // ------------------------------------------------------------------
    // Stores, sequences, dictionaries
    // ------------------------------------------------------------------

    /// Opens a table; with `create` it is created if missing, otherwise a
    /// missing table is `None` (Java's temporary empty store).
    pub(crate) fn table(
        &self,
        name: &str,
        cfg: StoreConfig,
        create: bool,
    ) -> Result<Option<Store>> {
        if let Some(s) = self.state.borrow().stores.get(name) {
            return Ok(Some(s.clone()));
        }
        let env = self.store.env();
        let store = if create {
            env.open_store(name, cfg, &self.txn)?
        } else if env.store_exists(name, &self.txn)? {
            env.open_store(name, StoreConfig::UseExisting, &self.txn)?
        } else {
            return Ok(None);
        };
        self.state
            .borrow_mut()
            .stores
            .insert(name.to_owned(), store.clone());
        Ok(Some(store))
    }

    fn table_req(&self, name: &str, cfg: StoreConfig) -> Result<Store> {
        Ok(self.table(name, cfg, true)?.expect("created"))
    }

    /// Increments a sequence and returns the new value (`PersistentSequence`;
    /// a missing sequence starts at 0).
    fn next_in_sequence(&self, name: &str) -> Result<i64> {
        let seq = self.table_req(SEQUENCES, StoreConfig::WithoutDuplicates)?;
        let key = name.as_bytes();
        let current = match seq.get(&self.txn, key)? {
            Some(v) => codec::read_compressed_u64(&v)?.0 as i64,
            None => -1,
        };
        let next = current + 1;
        seq.put(&self.txn, key, &long_entry(next))?;
        Ok(next)
    }

    fn dict_tables(&self, dict: Dict) -> (String, String) {
        let n = &self.store.names;
        match dict {
            Dict::EntityTypes => (n.entity_types(), n.entity_types_sequence()),
            Dict::Properties => (n.property_ids(), n.property_ids_sequence()),
            Dict::Links => (n.link_ids(), n.link_ids_sequence()),
        }
    }

    /// Id of `name` in a dictionary; with `create` a missing name gets the
    /// next id of the dictionary's sequence. `None` if missing.
    pub(crate) fn dict_id(&self, dict: Dict, name: &str, create: bool) -> Result<Option<i32>> {
        let cache_key = (dict, name.to_owned());
        if let Some(&id) = self.state.borrow().names.get(&cache_key) {
            return Ok(Some(id));
        }
        let (table, sequence) = self.dict_tables(dict);
        let key = string_entry(name);
        let existing = match self.table(&table, StoreConfig::WithoutDuplicates, create)? {
            Some(t) => t.get(&self.txn, &key)?,
            None => None,
        };
        let id = match existing {
            Some(v) => codec::read_compressed_u32(&v)?.0 as i32,
            None if create => {
                let id = i32::try_from(self.next_in_sequence(&sequence)?)
                    .map_err(|_| Error::InvalidArgument(format!("too many names in {table}")))?;
                let value = int_entry(id);
                self.table_req(&table, StoreConfig::WithoutDuplicates)?
                    .put(&self.txn, &key, &value)?;
                self.table_req(&reverse(&table), StoreConfig::WithoutDuplicates)?
                    .put(&self.txn, &value, &key)?;
                if dict == Dict::EntityTypes {
                    self.preload_tables(id)?;
                }
                id
            }
            None => return Ok(None),
        };
        let mut st = self.state.borrow_mut();
        st.names.insert(cache_key, id);
        st.ids.insert((dict, id), name.to_owned());
        Ok(Some(id))
    }

    /// Name of a dictionary id.
    pub(crate) fn dict_name(&self, dict: Dict, id: i32) -> Result<Option<String>> {
        if let Some(name) = self.state.borrow().ids.get(&(dict, id)) {
            return Ok(Some(name.clone()));
        }
        let (table, _) = self.dict_tables(dict);
        let Some(t) = self.table(&reverse(&table), StoreConfig::WithoutDuplicates, false)? else {
            return Ok(None);
        };
        let Some(v) = t.get(&self.txn, &int_entry(id))? else {
            return Ok(None);
        };
        let name = codec::read_string(&v)?.0.unwrap_or_default();
        self.state.borrow_mut().ids.insert((dict, id), name.clone());
        Ok(Some(name))
    }

    /// Tables of a new entity type (`preloadTables`).
    fn preload_tables(&self, type_id: i32) -> Result<()> {
        let n = &self.store.names;
        self.table_req(
            &n.entities(type_id),
            StoreConfig::WithoutDuplicatesWithPrefixing,
        )?;
        let props = n.properties(type_id);
        self.table_req(&props, StoreConfig::WithoutDuplicates)?;
        self.table_req(&all_idx(&props), StoreConfig::WithDuplicatesWithPrefixing)?;
        let links = n.links(type_id);
        self.table_req(&links, StoreConfig::WithDuplicatesWithPrefixing)?;
        self.table_req(&reverse(&links), StoreConfig::WithDuplicatesWithPrefixing)?;
        self.table_req(&all_idx(&links), StoreConfig::WithDuplicatesWithPrefixing)?;
        let blobs = n.blobs(type_id);
        self.table_req(&blobs, StoreConfig::WithoutDuplicates)?;
        self.table_req(&all_idx(&blobs), StoreConfig::WithDuplicatesWithPrefixing)?;
        Ok(())
    }

    // ------------------------------------------------------------------
    // Entities
    // ------------------------------------------------------------------

    /// Creates an entity of type `entity_type` (the type is registered on
    /// first use).
    pub fn new_entity(&self, entity_type: &str) -> Result<Entity<'_, 's>> {
        let type_id = self
            .dict_id(Dict::EntityTypes, entity_type, true)?
            .expect("created");
        let local_id = self.next_in_sequence(&self.store.names.entities_sequence(type_id))?;
        self.table_req(
            &self.store.names.entities(type_id),
            StoreConfig::WithoutDuplicatesWithPrefixing,
        )?
        .put(&self.txn, &long_entry(local_id), &int_entry(0))?;
        self.touch(Dep::Entities(type_id));
        Ok(Entity::new(self, EntityId::new(type_id, local_id)))
    }

    /// The entity with id `id`; [`Error::NotFound`] if it does not exist.
    pub fn get(&self, id: EntityId) -> Result<Entity<'_, 's>> {
        if self.exists(id)? {
            Ok(Entity::new(self, id))
        } else {
            Err(Error::NotFound(format!("entity {id}")))
        }
    }

    /// `true` if an entity with id `id` exists.
    pub fn exists(&self, id: EntityId) -> Result<bool> {
        if id.type_id < 0 || id.local_id < 0 {
            return Ok(false);
        }
        let table = self.store.names.entities(id.type_id);
        match self.table(&table, StoreConfig::WithoutDuplicatesWithPrefixing, false)? {
            Some(t) => Ok(t.get(&self.txn, &long_entry(id.local_id))?.is_some()),
            None => Ok(false),
        }
    }

    /// Names of all entity types (Java: `getEntityTypes`).
    pub fn entity_types(&self) -> Result<Vec<String>> {
        let mut out = Vec::new();
        let table = self.store.names.entity_types();
        if let Some(t) = self.table(&table, StoreConfig::WithoutDuplicates, false)? {
            let mut c = t.open_cursor(&self.txn)?;
            while c.next()? {
                if let Some(name) = codec::read_string(c.key())?.0 {
                    out.push(name);
                }
            }
        }
        Ok(out)
    }

    /// Id of an entity type, `None` if it was never used.
    pub fn entity_type_id(&self, entity_type: &str) -> Result<Option<i32>> {
        self.dict_id(Dict::EntityTypes, entity_type, false)
    }

    /// Name of an entity type id.
    pub fn entity_type_name(&self, type_id: i32) -> Result<Option<String>> {
        self.dict_name(Dict::EntityTypes, type_id)
    }

    /// All entities of a type, by local id (Java: `getAll`).
    pub fn all(&self, entity_type: &str) -> Result<EntityIterable<'_, 's>> {
        let plan = match self.entity_type_id(entity_type)? {
            Some(t) => Plan::all(t),
            None => Plan::empty(),
        };
        Ok(EntityIterable::new(self, plan))
    }

    /// Deletes an entity: its properties, blobs and outgoing links. Incoming
    /// links stay, as in Java. Returns `false` if it did not exist.
    pub(crate) fn delete_entity(&self, id: EntityId) -> Result<bool> {
        self.touch(Dep::Entities(id.type_id));
        self.clear_properties(id)?;
        self.clear_blobs(id)?;
        self.delete_outgoing_links(id)?;
        let table = self.store.names.entities(id.type_id);
        match self.table(&table, StoreConfig::WithoutDuplicatesWithPrefixing, true)? {
            Some(t) => t.delete(&self.txn, &long_entry(id.local_id)),
            None => Ok(false),
        }
    }

    // ------------------------------------------------------------------
    // Properties
    // ------------------------------------------------------------------

    fn properties_table(&self, type_id: i32, create: bool) -> Result<Option<Store>> {
        self.table(
            &self.store.names.properties(type_id),
            StoreConfig::WithoutDuplicates,
            create,
        )
    }

    fn raw_property(&self, id: EntityId, prop_id: i32) -> Result<Option<Vec<u8>>> {
        match self.properties_table(id.type_id, false)? {
            Some(t) => t.get(&self.txn, &property_key(id.local_id, prop_id)),
            None => Ok(None),
        }
    }

    pub(crate) fn get_property(&self, id: EntityId, name: &str) -> Result<Option<Value>> {
        let Some(prop_id) = self.dict_id(Dict::Properties, name, false)? else {
            return Ok(None);
        };
        self.raw_property(id, prop_id)?
            .map(|e| Value::from_entry(&e))
            .transpose()
    }

    /// `setProperty`: `false` and empty sets delete the property; an equal
    /// value is not written. Returns `true` if something changed.
    pub(crate) fn set_property(&self, id: EntityId, name: &str, value: Value) -> Result<bool> {
        match &value {
            Value::Bool(false) => return self.delete_property(id, name),
            Value::Set(items) if items.is_empty() => return self.delete_property(id, name),
            _ => {}
        }
        let entry = value.to_entry()?;
        let prop_id = self
            .dict_id(Dict::Properties, name, true)?
            .expect("created");
        let props_name = self.store.names.properties(id.type_id);
        let props = self.table_req(&props_name, StoreConfig::WithoutDuplicates)?;
        let key = property_key(id.local_id, prop_id);
        let old = props
            .get(&self.txn, &key)?
            .map(|e| Value::from_entry(&e))
            .transpose()?;
        if old.as_ref().is_some_and(|o| o.java_equals(&value)) {
            return Ok(false);
        }
        let idx = self.table_req(
            &value_idx(&props_name, prop_id),
            StoreConfig::WithDuplicates,
        )?;
        self.touch(Dep::Prop(id.type_id, prop_id));
        props.put(&self.txn, &key, &entry)?;
        let local = long_entry(id.local_id);
        match &old {
            None => {
                self.table_req(
                    &all_idx(&props_name),
                    StoreConfig::WithDuplicatesWithPrefixing,
                )?
                .put(&self.txn, &int_entry(prop_id), &local)?;
            }
            Some(old) => {
                for k in old.index_keys()? {
                    idx.delete_pair(&self.txn, &k, &local)?;
                }
            }
        }
        for k in value.index_keys()? {
            idx.put(&self.txn, &k, &local)?;
        }
        Ok(true)
    }

    pub(crate) fn delete_property(&self, id: EntityId, name: &str) -> Result<bool> {
        let Some(prop_id) = self.dict_id(Dict::Properties, name, false)? else {
            return Ok(false);
        };
        let Some(old) = self.raw_property(id, prop_id)? else {
            return Ok(false);
        };
        self.delete_property_value(id, prop_id, &Value::from_entry(&old)?)?;
        Ok(true)
    }

    fn delete_property_value(&self, id: EntityId, prop_id: i32, old: &Value) -> Result<()> {
        self.touch(Dep::Prop(id.type_id, prop_id));
        let props_name = self.store.names.properties(id.type_id);
        let props = self.table_req(&props_name, StoreConfig::WithoutDuplicates)?;
        props.delete(&self.txn, &property_key(id.local_id, prop_id))?;
        let local = long_entry(id.local_id);
        let idx = self.table_req(
            &value_idx(&props_name, prop_id),
            StoreConfig::WithDuplicates,
        )?;
        for k in old.index_keys()? {
            idx.delete_pair(&self.txn, &k, &local)?;
        }
        self.table_req(
            &all_idx(&props_name),
            StoreConfig::WithDuplicatesWithPrefixing,
        )?
        .delete_pair(&self.txn, &int_entry(prop_id), &local)?;
        Ok(())
    }

    /// `(field id, raw value)` of every entry of an entity in a table keyed
    /// by `PropertyKey`, in field id order.
    fn fields(&self, table: Option<Store>, local_id: i64) -> Result<Vec<(i32, Vec<u8>)>> {
        let mut out = Vec::new();
        let Some(t) = table else { return Ok(out) };
        let mut c = t.open_cursor(&self.txn)?;
        let mut found = c.seek_range(&property_key(local_id, 0))?;
        while found {
            let (local, field) = read_property_key(c.key())?;
            if local != local_id {
                break;
            }
            out.push((field, c.value().to_vec()));
            found = c.next()?;
        }
        Ok(out)
    }

    pub(crate) fn properties(&self, id: EntityId) -> Result<Vec<(String, Value)>> {
        let mut out = Vec::new();
        for (prop_id, raw) in self.fields(self.properties_table(id.type_id, false)?, id.local_id)? {
            if let Some(name) = self.dict_name(Dict::Properties, prop_id)? {
                out.push((name, Value::from_entry(&raw)?));
            }
        }
        Ok(out)
    }

    fn clear_properties(&self, id: EntityId) -> Result<()> {
        for (prop_id, raw) in self.fields(self.properties_table(id.type_id, false)?, id.local_id)? {
            self.delete_property_value(id, prop_id, &Value::from_entry(&raw)?)?;
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // Links
    // ------------------------------------------------------------------

    fn links_table(&self, type_id: i32, create: bool) -> Result<Option<Store>> {
        self.table(
            &self.store.names.links(type_id),
            StoreConfig::WithDuplicatesWithPrefixing,
            create,
        )
    }

    fn links_tables(&self, type_id: i32) -> Result<(Store, Store, Store)> {
        // Every link change goes through here; the link id is not known yet.
        self.touch_links(type_id);
        let name = self.store.names.links(type_id);
        let cfg = StoreConfig::WithDuplicatesWithPrefixing;
        Ok((
            self.table_req(&name, cfg)?,
            self.table_req(&reverse(&name), cfg)?,
            self.table_req(&all_idx(&name), cfg)?,
        ))
    }

    /// Marks all links of `type_id` as changed: queries on any link of the
    /// type are recomputed after the commit.
    fn touch_links(&self, type_id: i32) {
        self.touch(Dep::Links(type_id));
    }

    /// `LinksTable.put` without the field index.
    fn put_link_pair(
        &self,
        first: &Store,
        second: &Store,
        key: &[u8],
        value: &[u8],
    ) -> Result<bool> {
        let added = first.put(&self.txn, key, value)?;
        second.put(&self.txn, value, key)?;
        Ok(added)
    }

    /// `TwoColumnTable.delete`.
    fn delete_link_pair(
        &self,
        first: &Store,
        second: &Store,
        key: &[u8],
        value: &[u8],
    ) -> Result<bool> {
        if !first.delete_pair(&self.txn, key, value)? {
            return Ok(false);
        }
        second.delete_pair(&self.txn, value, key)?;
        Ok(true)
    }

    pub(crate) fn add_link(&self, from: EntityId, name: &str, to: EntityId) -> Result<bool> {
        let link_id = self.dict_id(Dict::Links, name, true)?.expect("created");
        let (first, second, idx) = self.links_tables(from.type_id)?;
        let key = property_key(from.local_id, link_id);
        let had_any = first.get(&self.txn, &key)?.is_some();
        if !self.put_link_pair(&first, &second, &key, &link_value(link_id, to))? {
            return Ok(false);
        }
        if !had_any {
            idx.put(&self.txn, &int_entry(link_id), &long_entry(from.local_id))?;
        }
        Ok(true)
    }

    pub(crate) fn set_link(
        &self,
        from: EntityId,
        name: &str,
        to: Option<EntityId>,
    ) -> Result<bool> {
        let link_id = match to {
            Some(_) => self.dict_id(Dict::Links, name, true)?.expect("created"),
            None => match self.dict_id(Dict::Links, name, false)? {
                Some(id) => id,
                None => return Ok(false),
            },
        };
        let (first, second, idx) = self.links_tables(from.type_id)?;
        let key = property_key(from.local_id, link_id);
        let local = long_entry(from.local_id);
        let old = first.get(&self.txn, &key)?;
        if let Some(old) = &old {
            if Some(read_link_value(old)?) == to {
                return Ok(false);
            }
            self.delete_link_pair(&first, &second, &key, old)?;
            if to.is_none() {
                idx.delete_pair(&self.txn, &int_entry(link_id), &local)?;
            }
        }
        let Some(to) = to else {
            return Ok(old.is_some());
        };
        self.put_link_pair(&first, &second, &key, &link_value(link_id, to))?;
        if old.is_none() {
            idx.put(&self.txn, &int_entry(link_id), &local)?;
        }
        Ok(true)
    }

    pub(crate) fn delete_link(&self, from: EntityId, name: &str, to: EntityId) -> Result<bool> {
        let Some(link_id) = self.dict_id(Dict::Links, name, false)? else {
            return Ok(false);
        };
        let (first, second, idx) = self.links_tables(from.type_id)?;
        let key = property_key(from.local_id, link_id);
        if !self.delete_link_pair(&first, &second, &key, &link_value(link_id, to))? {
            return Ok(false);
        }
        if first.get(&self.txn, &key)?.is_none() {
            idx.delete_pair(&self.txn, &int_entry(link_id), &long_entry(from.local_id))?;
        }
        Ok(true)
    }

    pub(crate) fn delete_links(&self, from: EntityId, name: &str) -> Result<bool> {
        let Some(link_id) = self.dict_id(Dict::Links, name, false)? else {
            return Ok(false);
        };
        let targets = self.link_targets(from, link_id)?;
        if targets.is_empty() {
            return Ok(false);
        }
        let (first, second, idx) = self.links_tables(from.type_id)?;
        let key = property_key(from.local_id, link_id);
        for to in targets {
            self.delete_link_pair(&first, &second, &key, &link_value(link_id, to))?;
        }
        idx.delete_pair(&self.txn, &int_entry(link_id), &long_entry(from.local_id))?;
        Ok(true)
    }

    pub(crate) fn link_targets(&self, from: EntityId, link_id: i32) -> Result<Vec<EntityId>> {
        let mut out = Vec::new();
        let Some(t) = self.links_table(from.type_id, false)? else {
            return Ok(out);
        };
        let mut c = t.open_cursor(&self.txn)?;
        if c.seek_key(&property_key(from.local_id, link_id))? {
            loop {
                out.push(read_link_value(c.value())?);
                if !c.next_dup()? {
                    break;
                }
            }
        }
        Ok(out)
    }

    pub(crate) fn link(&self, from: EntityId, name: &str) -> Result<Option<EntityId>> {
        let Some(link_id) = self.dict_id(Dict::Links, name, false)? else {
            return Ok(None);
        };
        let Some(t) = self.links_table(from.type_id, false)? else {
            return Ok(None);
        };
        t.get(&self.txn, &property_key(from.local_id, link_id))?
            .map(|v| read_link_value(&v))
            .transpose()
    }

    pub(crate) fn link_names(&self, id: EntityId) -> Result<Vec<String>> {
        let mut out: Vec<String> = Vec::new();
        let mut last = None;
        for (link_id, _) in self.fields(self.links_table(id.type_id, false)?, id.local_id)? {
            if last == Some(link_id) {
                continue;
            }
            last = Some(link_id);
            if let Some(name) = self.dict_name(Dict::Links, link_id)? {
                out.push(name);
            }
        }
        Ok(out)
    }

    fn delete_outgoing_links(&self, id: EntityId) -> Result<()> {
        let pairs = self.fields(self.links_table(id.type_id, false)?, id.local_id)?;
        if pairs.is_empty() {
            return Ok(());
        }
        let (first, second, idx) = self.links_tables(id.type_id)?;
        let mut deleted = Vec::new();
        for (link_id, value) in pairs {
            let key = property_key(id.local_id, link_id);
            if self.delete_link_pair(&first, &second, &key, &value)?
                && self.dict_name(Dict::Links, link_id)?.is_some()
                && !deleted.contains(&link_id)
            {
                deleted.push(link_id);
            }
        }
        let local = long_entry(id.local_id);
        for link_id in deleted {
            idx.delete_pair(&self.txn, &int_entry(link_id), &local)?;
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // Blobs
    // ------------------------------------------------------------------

    fn blobs_table(&self, type_id: i32, create: bool) -> Result<Option<Store>> {
        self.table(
            &self.store.names.blobs(type_id),
            StoreConfig::WithoutDuplicates,
            create,
        )
    }

    fn blob_file_lengths(&self, create: bool) -> Result<Option<Store>> {
        self.table(
            &self.store.names.blob_file_lengths(),
            StoreConfig::WithoutDuplicatesWithPrefixing,
            create,
        )
    }

    fn blob_ref(&self, id: EntityId, name: &str) -> Result<Option<BlobRef>> {
        let Some(blob_id) = self.dict_id(Dict::Properties, name, false)? else {
            return Ok(None);
        };
        let Some(t) = self.blobs_table(id.type_id, false)? else {
            return Ok(None);
        };
        t.get(&self.txn, &property_key(id.local_id, blob_id))?
            .map(|e| parse_blob_entry(&e))
            .transpose()
    }

    /// `createBlobHandle` + `doSetBlob`.
    pub(crate) fn set_blob(&self, id: EntityId, name: &str, data: &[u8]) -> Result<()> {
        let blob_id = self
            .dict_id(Dict::Properties, name, true)?
            .expect("created");
        let blobs_name = self.store.names.blobs(id.type_id);
        let blobs = self.table_req(&blobs_name, StoreConfig::WithoutDuplicates)?;
        let key = property_key(id.local_id, blob_id);
        if let Some(old) = blobs.get(&self.txn, &key)? {
            self.release_blob(parse_blob_entry(&old)?)?;
        }
        let mut entry = Vec::new();
        if data.is_empty() {
            codec::write_compressed_u64(&mut entry, blob::EMPTY_HANDLE);
        } else if data.len() <= self.store.config.max_in_place_blob_size as usize {
            codec::write_compressed_u64(&mut entry, blob::IN_PLACE_HANDLE);
            codec::write_varint(&mut entry, data.len() as u64);
            entry.extend_from_slice(data);
        } else {
            let handle = self.next_in_sequence(BLOB_HANDLES_SEQUENCE)? as u64;
            codec::write_compressed_u64(&mut entry, handle);
            let tmp = self.store.vault.tmp_path();
            std::fs::write(&tmp, data)?;
            self.state.borrow_mut().blobs.new.push((handle, tmp));
            self.blob_file_lengths(true)?.expect("created").put(
                &self.txn,
                &long_entry(handle as i64),
                &long_entry(data.len() as i64),
            )?;
        }
        blobs.put(&self.txn, &key, &entry)?;
        self.touch(Dep::Blob(id.type_id, blob_id));
        self.table_req(
            &all_idx(&blobs_name),
            StoreConfig::WithDuplicatesWithPrefixing,
        )?
        .put(&self.txn, &int_entry(blob_id), &long_entry(id.local_id))?;
        Ok(())
    }

    /// `deleteObsoleteBlobHandle`.
    fn release_blob(&self, old: BlobRef) -> Result<()> {
        if let BlobRef::File(handle) = old {
            self.blob_file_lengths(true)?
                .expect("created")
                .delete(&self.txn, &long_entry(handle as i64))?;
            let mut st = self.state.borrow_mut();
            if let Some(pos) = st.blobs.new.iter().position(|(h, _)| *h == handle) {
                let (_, tmp) = st.blobs.new.remove(pos);
                let _ = std::fs::remove_file(tmp);
            } else {
                st.blobs.deleted.push(handle);
            }
        }
        Ok(())
    }

    pub(crate) fn blob(&self, id: EntityId, name: &str) -> Result<Option<Blob>> {
        Ok(match self.blob_ref(id, name)? {
            None => None,
            Some(BlobRef::Empty) => Some(Blob::memory(Vec::new())),
            Some(BlobRef::Inline(data)) => Some(Blob::memory(data)),
            Some(BlobRef::File(handle)) => {
                let len = self.file_blob_len(handle)?;
                let pending = self
                    .state
                    .borrow()
                    .blobs
                    .new
                    .iter()
                    .find(|(h, _)| *h == handle)
                    .map(|(_, p)| p.clone());
                let path = pending.unwrap_or_else(|| self.store.vault.path(handle));
                Some(Blob::file(&path, len)?)
            }
        })
    }

    fn file_blob_len(&self, handle: u64) -> Result<u64> {
        if let Some(t) = self.blob_file_lengths(false)?
            && let Some(v) = t.get(&self.txn, &long_entry(handle as i64))?
        {
            return Ok(codec::read_compressed_u64(&v)?.0);
        }
        Ok(std::fs::metadata(self.store.vault.path(handle))?.len())
    }

    pub(crate) fn blob_size(&self, id: EntityId, name: &str) -> Result<Option<u64>> {
        Ok(match self.blob_ref(id, name)? {
            None => None,
            Some(BlobRef::Empty) => Some(0),
            Some(BlobRef::Inline(data)) => Some(data.len() as u64),
            Some(BlobRef::File(handle)) => Some(self.file_blob_len(handle)?),
        })
    }

    pub(crate) fn delete_blob(&self, id: EntityId, name: &str) -> Result<bool> {
        let Some(blob_id) = self.dict_id(Dict::Properties, name, false)? else {
            return Ok(false);
        };
        self.delete_blob_id(id, blob_id)
    }

    fn delete_blob_id(&self, id: EntityId, blob_id: i32) -> Result<bool> {
        let blobs_name = self.store.names.blobs(id.type_id);
        let Some(blobs) = self.table(&blobs_name, StoreConfig::WithoutDuplicates, false)? else {
            return Ok(false);
        };
        let key = property_key(id.local_id, blob_id);
        let Some(old) = blobs.get(&self.txn, &key)? else {
            return Ok(false);
        };
        blobs.delete(&self.txn, &key)?;
        self.touch(Dep::Blob(id.type_id, blob_id));
        self.table_req(
            &all_idx(&blobs_name),
            StoreConfig::WithDuplicatesWithPrefixing,
        )?
        .delete_pair(&self.txn, &int_entry(blob_id), &long_entry(id.local_id))?;
        self.release_blob(parse_blob_entry(&old)?)?;
        Ok(true)
    }

    pub(crate) fn blob_names(&self, id: EntityId) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for (blob_id, _) in self.fields(self.blobs_table(id.type_id, false)?, id.local_id)? {
            if let Some(name) = self.dict_name(Dict::Properties, blob_id)? {
                out.push(name);
            }
        }
        Ok(out)
    }

    fn clear_blobs(&self, id: EntityId) -> Result<()> {
        for (blob_id, _) in self.fields(self.blobs_table(id.type_id, false)?, id.local_id)? {
            self.delete_blob_id(id, blob_id)?;
        }
        Ok(())
    }
}
