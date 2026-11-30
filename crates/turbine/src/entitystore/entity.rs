//! `PersistentEntityStore` in the Xodus "v1" format (Java's default
//! `useVersion1Format = true`): entity types, properties with value indexes,
//! links, inline and file blobs, sequences and name dictionaries, and the
//! query engine (lazy [`EntityIterable`] plans with Java's result order and
//! a result cache).
//!
//! Every table is an ordinary environment store with Java's name, tree type
//! and key encoding (see `docs/entitystore/FORMAT.md`), so a store written here
//! opens in Java's `PersistentEntityStore` and vice versa.

mod blob;
mod cache;
mod handle;
mod query;
mod store;
mod txn;
mod value;

pub use blob::Blob;
pub use handle::{Entity, EntityIter, EntityIterable};
pub use query::{PropertyRange, Sort};
pub use store::{EntityId, PersistentEntityStore};
pub use txn::StoreTransaction;
pub use value::{FromValue, PropertyValue, Value};
