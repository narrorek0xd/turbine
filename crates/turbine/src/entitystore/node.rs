//! Integration with turbine nodes.
//!
//! The nodes of one process share one [`PersistentEntityStore`] (a store
//! directory can be opened by a single process): open it once, hand an
//! `Arc` to the executor with
//! [`TurbineExecutor::with_entity_store`](crate::TurbineExecutor::with_entity_store)
//! (or to a context with
//! [`TurbineContextBuilder::entity_store`](crate::TurbineContextBuilder::entity_store)),
//! and take it in [`TurbineNode::new`] with
//! [`TurbineContext::entity_store`].
//!
//! Keep each transaction within one `loop_item`: a write transaction holds
//! back the writes of every other node until it ends (reads never wait).
//! Query results are cached for all nodes.
//!
//! The framework runs no hidden threads, so open the store with
//! `gc_background_thread = false` and add a [`GcNode`]: it runs the garbage
//! collector on the executor's schedule.
//!
//! ```no_run
//! use std::sync::Arc;
//! use std::time::Duration;
//! use turbine::entitystore::node::GcNode;
//! use turbine::entitystore::{EntityStoreConfig, PersistentEntityStore};
//! use turbine::prelude::*;
//!
//! struct MissionLog {
//!     store: Arc<PersistentEntityStore>,
//! }
//!
//! impl TurbineNode for MissionLog {
//!     type Error = TurbineError;
//!
//!     fn new(context: TurbineContext) -> Result<Self, Self::Error> {
//!         Ok(Self { store: context.entity_store()? })
//!     }
//!
//!     fn loop_item(&mut self) -> Result<(), Self::Error> {
//!         self.store.write(|tx| {
//!             tx.new_entity("Heartbeat")?.set("at", 1_760_000_000_000i64)?;
//!             Ok(())
//!         })?;
//!         Ok(())
//!     }
//! }
//!
//! # fn main() -> Result<(), TurbineError> {
//! let mut config = EntityStoreConfig::default();
//! config.env.gc_background_thread = false;
//! let store = Arc::new(PersistentEntityStore::open("./data", "persistentEntityStore", config)?);
//!
//! let mut executor = TurbineExecutor::new().with_entity_store(store.clone());
//! executor.add_node::<MissionLog>("mission_log", Some(Duration::from_secs(1)))?;
//! executor.add_node::<GcNode>("entitystore_gc", Some(Duration::from_secs(5)))?;
//! executor.spin()?;
//!
//! if let Ok(store) = Arc::try_unwrap(store) {
//!     store.close()?;
//! }
//! # Ok(())
//! # }
//! ```

use std::sync::Arc;

use super::PersistentEntityStore;
use crate::context::TurbineContext;
use crate::error::TurbineError;
use crate::node::TurbineNode;

/// A node that runs one garbage collection cycle of the shared store's
/// environment per `loop_item` ([`Environment::gc`](super::Environment::gc));
/// schedule it with a loop rate, e.g. every 5 seconds. It does nothing when
/// the GC is disabled or the store is read-only.
pub struct GcNode {
    store: Arc<PersistentEntityStore>,
}

impl std::fmt::Debug for GcNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GcNode")
            .field("store", &self.store.name())
            .finish()
    }
}

impl TurbineNode for GcNode {
    type Error = TurbineError;

    fn new(context: TurbineContext) -> Result<Self, Self::Error> {
        Ok(Self {
            store: context.entity_store()?,
        })
    }

    fn loop_item(&mut self) -> Result<(), Self::Error> {
        self.store.environment().gc()?;
        Ok(())
    }
}
