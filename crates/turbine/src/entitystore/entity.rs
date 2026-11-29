//! `PersistentEntityStore` in the Xodus "v1" format (Java's default
//! `useVersion1Format = true`): entity types, properties with value indexes,
//! links, inline and file blobs, sequences and name dictionaries.
//!
//! Every table is an ordinary environment store with Java's name, tree type
//! and key encoding (see `docs/entitystore/FORMAT.md`), so a store written here
//! opens in Java's `PersistentEntityStore` and vice versa.

mod blob;
mod handle;
mod store;
mod txn;
mod value;

pub use blob::Blob;
pub use handle::{Entity, EntityIter, EntityIterable};
pub use store::{EntityId, PersistentEntityStore};
pub use txn::StoreTransaction;
pub use value::{FromValue, PropertyValue, Value};
