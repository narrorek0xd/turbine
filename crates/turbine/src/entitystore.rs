//! Embedded transactional entity store, binary compatible with
//! [JetBrains Xodus] 3.1 (`Environment` + `PersistentEntityStore`).
//!
//! Enabled with the `entitystore` Cargo feature. A database directory written by the
//! Java implementation can be opened here and vice versa: a store written on a
//! drone opens unchanged in a JVM service using Xodus, and the other way round.
//! Compatibility covers the *file format*, not the Java API — the Rust API is
//! idiomatic and fully synchronous (no async runtime; the optional GC thread
//! is a plain `std::thread`).
//!
//! # Quick start
//!
//! ```
//! use turbine::entitystore::{EntityStoreConfig, PersistentEntityStore, Sort};
//!
//! # fn main() -> turbine::entitystore::Result<()> {
//! # let tmp = tempfile::tempdir()?;
//! # let path = tmp.path();
//! let store = PersistentEntityStore::open(path, "persistentEntityStore", EntityStoreConfig::default())?;
//!
//! // Write transaction: commits when the closure returns `Ok`, aborts on `Err`.
//! let mission_id = store.write(|tx| {
//!     let mission = tx.new_entity("Mission")?;
//!     mission.set("name", "Patrol north field")?;
//!     mission.set("priority", 3i32)?;
//!     for (callsign, battery) in [("HAWK-1", 87.5f64), ("OWL-2", 42.0)] {
//!         let drone = tx.new_entity("Drone")?;
//!         drone.set("callsign", callsign)?;
//!         drone.set("battery_pct", battery)?;
//!         mission.add_link("assigned", &drone)?;
//!     }
//!     mission.set_blob("flight_plan", &[1, 2, 3])?;
//!     Ok(mission.id())
//! })?;
//!
//! // Read transaction: a consistent snapshot, never blocked by the writer.
//! store.read(|tx| {
//!     let ready = tx
//!         .find_range("Drone", "battery_pct", 50.0f64..)?
//!         .sorted_by("battery_pct", Sort::Desc)?;
//!     assert_eq!(ready.count()?, 1);
//!     let missions = tx.find_links("Mission", "assigned", &ready)?;
//!     assert_eq!(missions.first()?.unwrap().id(), mission_id);
//!     // String equality ignores case, as in Xodus.
//!     assert_eq!(tx.find("Drone", "callsign", "hawk-1")?.count()?, 1);
//!     Ok(())
//! })?;
//! store.close()?;
//! # Ok(())
//! # }
//! ```
//!
//! A complete program is `examples/entitystore.rs`
//! (`cargo run -p turbine --example entitystore --features entitystore`).
//!
//! # Two levels of API
//!
//! * [`PersistentEntityStore`] — entities with typed properties ([`Value`]),
//!   links and blobs; queries ([`StoreTransaction::find`] and friends) return
//!   lazy [`EntityIterable`]s that combine with `union` / `intersect` /
//!   `minus` / `sorted_by` … and are evaluated, in Java's order, on first use.
//!   Results are cached store-wide until the data they read changes.
//! * [`Environment`] — the key/value layer underneath: named [`Store`]s
//!   (BTree or Patricia, with or without duplicates), MVCC snapshots, one
//!   writer at a time, [`Cursor`]s.
//!
//! # Architecture
//!
//! Submodules only depend downwards:
//!
//! ```text
//! entity  ->  env  ->  tree  ->  logfile  ->  codec
//! ```
//!
//! * [`codec`] — byte encodings shared by every layer (varints, order-preserving
//!   bindings, Java modified UTF-8).
//! * `logfile` — append-only `.xd` log files of 64 KiB pages with xxHash64
//!   footers, loggables, `startup-metadata`, the `xd.lck` lock (`fcntl`, the
//!   lock Java's `FileChannel.tryLock` takes). Closed files are read through
//!   `mmap`, the only `unsafe` code of the module.
//! * `tree` — immutable and copy-on-write BTree / Patricia trees and cursors.
//!   A commit writes the changed nodes, then the MetaTree (store name → tree
//!   root), then a `DatabaseRoot` record; readers see the last root.
//! * `env` — `Environment`, stores, transactions (snapshots published with
//!   `ArcSwap`, the writer serialized by a mutex), recovery after a crash
//!   (the log is cut after the last valid `DatabaseRoot`), and the GC, which
//!   rewrites live records of sparse files and deletes them once no snapshot
//!   needs them, keeping Java's utilization profile `exodus.gc.up`.
//! * `entity` — the entity store in Xodus' default "v1" format: tables per
//!   entity type for properties, value indexes, links and blobs, sequences,
//!   name dictionaries, the blob vault, the query engine and its cache.
//! * [`node`] — sharing a store between turbine nodes, and [`node::GcNode`].
//!
//! The on-disk format is described in `docs/entitystore/FORMAT.md`; where
//! the original specification was wrong, `SPEC-ERRATA.md` records what Xodus
//! actually does, and `DECISIONS.md` the choices made here.
//!
//! # Out of scope
//!
//! Encrypted environments, the bitmap entity store format
//! (`useVersion1Format = false`), custom Java property types, replication and
//! in-memory environments are rejected with [`Error::Unsupported`].
//!
//! [JetBrains Xodus]: https://github.com/JetBrains/xodus
#![deny(unsafe_code)]

pub mod codec;
pub mod config;
pub(crate) mod entity;
pub(crate) mod env;
pub mod error;
pub(crate) mod logfile;
pub mod node;
pub(crate) mod tree;

pub use config::{EntityStoreConfig, EnvConfig};
pub use entity::{
    Blob, Entity, EntityId, EntityIter, EntityIterable, FromValue, PersistentEntityStore,
    PropertyRange, PropertyValue, Sort, StoreTransaction, Value,
};
pub use env::{Cursor, Environment, Store, StoreConfig, Transaction};
pub use error::{Error, Result};
