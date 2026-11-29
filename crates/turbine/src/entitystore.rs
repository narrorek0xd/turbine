//! Native, on-disk compatible implementation of [JetBrains Xodus] 2.x.
//!
//! Enabled with the `entitystore` Cargo feature. A database directory written by the
//! Java implementation can be opened here and vice versa; compatibility covers
//! the *file format*, not the Java API — the Rust API is idiomatic and fully
//! synchronous (no async runtime, the optional GC uses a plain `std::thread`).
//!
//! # Layering
//!
//! Submodules only depend downwards:
//!
//! ```text
//! entity  ->  env  ->  tree  ->  logfile  ->  codec
//! ```
//!
//! * [`codec`] — byte encodings shared by every layer (varints, order-preserving
//!   bindings, Java modified UTF-8).
//! * `logfile` — `.xd` log files, 64 KiB pages with xxHash64 footers,
//!   loggables, `startup-metadata`, the `xd.lck` lock.
//! * `tree` — immutable and copy-on-write BTree / Patricia trees, cursors,
//!   duplicates.
//! * `env` — `Environment`, stores, MVCC transactions, MetaTree, GC.
//! * `entity` — `PersistentEntityStore` (Xodus "v1" format), queries, blobs.
//!
//! Only the public API (environment, entity store, configuration and error
//! types) is exported from this module; everything else is `pub(crate)`.
//!
//! [JetBrains Xodus]: https://github.com/JetBrains/xodus
#![deny(unsafe_code)]

pub mod codec;
pub mod config;
pub(crate) mod entity;
pub(crate) mod env;
pub mod error;
pub(crate) mod logfile;
pub(crate) mod tree;

pub use config::{EntityStoreConfig, EnvConfig};
pub use entity::{
    Blob, Entity, EntityId, EntityIter, EntityIterable, FromValue, PersistentEntityStore,
    PropertyRange, PropertyValue, Sort, StoreTransaction, Value,
};
pub use env::{Cursor, Environment, Store, StoreConfig, Transaction};
pub use error::{Error, Result};
