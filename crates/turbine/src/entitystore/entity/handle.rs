//! `Entity` and `EntityIterable` handles bound to a transaction.

use std::io::Read;

use super::blob::{self, Blob};
use super::store::EntityId;
use super::txn::StoreTransaction;
use super::value::{FromValue, PropertyValue, Value};
use crate::entitystore::error::{Error, Result};

/// An entity seen through a transaction (Java: `PersistentEntity` within a
/// `StoreTransaction`). Cheap to copy; all operations go to the transaction.
#[derive(Clone, Copy)]
pub struct Entity<'t, 's> {
    txn: &'t StoreTransaction<'s>,
    id: EntityId,
}

impl std::fmt::Debug for Entity<'_, '_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Entity({})", self.id)
    }
}

impl PartialEq for Entity<'_, '_> {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for Entity<'_, '_> {}

impl<'t, 's> Entity<'t, 's> {
    pub(crate) fn new(txn: &'t StoreTransaction<'s>, id: EntityId) -> Self {
        Self { txn, id }
    }

    /// The entity's id.
    pub fn id(&self) -> EntityId {
        self.id
    }

    /// Name of the entity's type.
    pub fn entity_type(&self) -> Result<String> {
        self.txn
            .entity_type_name(self.id.type_id)?
            .ok_or_else(|| Error::Corrupted(format!("unknown entity type id {}", self.id.type_id)))
    }

    // Properties --------------------------------------------------------

    /// Sets a property. Like Java, `false` and an empty set delete it.
    /// Returns `true` if the stored value changed.
    pub fn set(&self, name: &str, value: impl PropertyValue) -> Result<bool> {
        self.txn.set_property(self.id, name, value.into_value())
    }

    /// Reads a property; [`Error::TypeMismatch`] if it holds another type.
    pub fn get<T: FromValue>(&self, name: &str) -> Result<Option<T>> {
        match self.txn.get_property(self.id, name)? {
            None => Ok(None),
            Some(v) => {
                let found = v.type_name();
                T::from_value(v).map(Some).ok_or(Error::TypeMismatch {
                    expected: T::TYPE_NAME,
                    found,
                })
            }
        }
    }

    /// Reads a property of any type.
    pub fn get_value(&self, name: &str) -> Result<Option<Value>> {
        self.txn.get_property(self.id, name)
    }

    /// Deletes a property; `true` if it existed.
    pub fn delete_property(&self, name: &str) -> Result<bool> {
        self.txn.delete_property(self.id, name)
    }

    /// Names of the entity's properties.
    pub fn property_names(&self) -> Result<Vec<String>> {
        Ok(self.properties()?.into_iter().map(|(n, _)| n).collect())
    }

    /// All properties with their values, by property id.
    pub fn properties(&self) -> Result<Vec<(String, Value)>> {
        self.txn.properties(self.id)
    }

    // Links -------------------------------------------------------------

    /// Adds a link (several targets per link name are allowed); `false` if
    /// it already existed.
    pub fn add_link(&self, name: &str, target: &Entity<'_, '_>) -> Result<bool> {
        self.txn.add_link(self.id, name, target.id)
    }

    /// Replaces all targets of a single-valued link (Java: `setLink`).
    pub fn set_link(&self, name: &str, target: &Entity<'_, '_>) -> Result<bool> {
        self.txn.set_link(self.id, name, Some(target.id))
    }

    /// Removes one link; `true` if it existed.
    pub fn delete_link(&self, name: &str, target: &Entity<'_, '_>) -> Result<bool> {
        self.txn.delete_link(self.id, name, target.id)
    }

    /// Removes every target of a link name.
    pub fn delete_links(&self, name: &str) -> Result<bool> {
        self.txn.delete_links(self.id, name)
    }

    /// The first target of a link. Targets may have been deleted (Java keeps
    /// links to deleted entities); [`StoreTransaction::exists`] tells.
    pub fn link(&self, name: &str) -> Result<Option<Entity<'t, 's>>> {
        Ok(self
            .txn
            .link(self.id, name)?
            .map(|id| Entity::new(self.txn, id)))
    }

    /// All targets of a link, ordered by target id.
    pub fn links(&self, name: &str) -> Result<EntityIterable<'t, 's>> {
        Ok(EntityIterable::new(
            self.txn,
            self.txn.links(self.id, name)?,
        ))
    }

    /// Names of the entity's links.
    pub fn link_names(&self) -> Result<Vec<String>> {
        self.txn.link_names(self.id)
    }

    // Blobs -------------------------------------------------------------

    /// Stores a blob: up to `max_in_place_blob_size` bytes inline in the
    /// log, larger ones as a file in the blob vault (moved there at commit).
    pub fn set_blob(&self, name: &str, data: &[u8]) -> Result<()> {
        self.txn.set_blob(self.id, name, data)
    }

    /// Stores a blob read from `reader`.
    pub fn set_blob_from(&self, name: &str, mut reader: impl Read) -> Result<()> {
        let mut data = Vec::new();
        reader.read_to_end(&mut data)?;
        self.set_blob(name, &data)
    }

    /// Stores a string blob (Java: `setBlobString`, `UTFUtil.writeUTF` format).
    pub fn set_blob_string(&self, name: &str, value: &str) -> Result<()> {
        self.set_blob(name, &blob::encode_blob_string(value))
    }

    /// Opens a blob for reading.
    pub fn blob(&self, name: &str) -> Result<Option<Blob>> {
        self.txn.blob(self.id, name)
    }

    /// Reads a string blob written by [`set_blob_string`](Self::set_blob_string)
    /// or Java's `setBlobString`.
    pub fn blob_string(&self, name: &str) -> Result<Option<String>> {
        match self.blob(name)? {
            None => Ok(None),
            Some(b) => Ok(Some(blob::decode_blob_string(&b.into_bytes()?)?)),
        }
    }

    /// Size of a blob in bytes.
    pub fn blob_size(&self, name: &str) -> Result<Option<u64>> {
        self.txn.blob_size(self.id, name)
    }

    /// Deletes a blob; `true` if it existed.
    pub fn delete_blob(&self, name: &str) -> Result<bool> {
        self.txn.delete_blob(self.id, name)
    }

    /// Names of the entity's blobs.
    pub fn blob_names(&self) -> Result<Vec<String>> {
        self.txn.blob_names(self.id)
    }

    // Lifecycle ---------------------------------------------------------

    /// Deletes the entity with its properties, blobs and outgoing links
    /// (incoming links are left, as in Java). `false` if it did not exist.
    pub fn delete(&self) -> Result<bool> {
        self.txn.delete_entity(self.id)
    }
}

/// A sequence of entities of a transaction (Java: `EntityIterable`).
#[derive(Clone)]
pub struct EntityIterable<'t, 's> {
    txn: &'t StoreTransaction<'s>,
    ids: Vec<EntityId>,
}

impl std::fmt::Debug for EntityIterable<'_, '_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(&self.ids).finish()
    }
}

impl<'t, 's> EntityIterable<'t, 's> {
    pub(crate) fn new(txn: &'t StoreTransaction<'s>, ids: Vec<EntityId>) -> Self {
        Self { txn, ids }
    }

    /// Number of entities.
    pub fn count(&self) -> Result<u64> {
        Ok(self.ids.len() as u64)
    }

    /// `true` if there are no entities.
    pub fn is_empty(&self) -> Result<bool> {
        Ok(self.ids.is_empty())
    }

    /// The first entity.
    pub fn first(&self) -> Result<Option<Entity<'t, 's>>> {
        Ok(self.ids.first().map(|&id| Entity::new(self.txn, id)))
    }

    /// Ids of the entities.
    pub fn ids(&self) -> Result<Vec<EntityId>> {
        Ok(self.ids.clone())
    }
}

impl<'t, 's> IntoIterator for EntityIterable<'t, 's> {
    type Item = Result<Entity<'t, 's>>;
    type IntoIter = EntityIter<'t, 's>;

    fn into_iter(self) -> Self::IntoIter {
        EntityIter {
            txn: self.txn,
            ids: self.ids.into_iter(),
        }
    }
}

/// Iterator over an [`EntityIterable`].
pub struct EntityIter<'t, 's> {
    txn: &'t StoreTransaction<'s>,
    ids: std::vec::IntoIter<EntityId>,
}

impl std::fmt::Debug for EntityIter<'_, '_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EntityIter").finish_non_exhaustive()
    }
}

impl<'t, 's> Iterator for EntityIter<'t, 's> {
    type Item = Result<Entity<'t, 's>>;

    fn next(&mut self) -> Option<Self::Item> {
        self.ids.next().map(|id| Ok(Entity::new(self.txn, id)))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.ids.size_hint()
    }
}
