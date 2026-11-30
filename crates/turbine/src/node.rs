//! `TurbineNode` trait and node lifecycle definitions.
//!
//! Defines the core contract for robotics nodes running within the Turbine middleware framework.

use crate::context::TurbineContext;

/// The primary trait implemented by all Turbine robotics and middleware nodes.
///
/// Designed for deterministic lifecycle execution in embedded Linux systems.
pub trait TurbineNode: Sized {
    /// The associated error type returned by lifecycle operations.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Initialize a new node instance using the provided `TurbineContext`.
    ///
    /// Publishers, subscribers, services, parameters, and events should be set up here.
    fn new(context: TurbineContext) -> Result<Self, Self::Error>;

    /// Optional lifecycle callback executed once after `new`, before the first `loop_item`.
    fn on_startup(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    /// Process a single iteration of the node's main loop.
    ///
    /// This method is called repeatedly by the runtime/executor in a deterministic cycle.
    fn loop_item(&mut self) -> Result<(), Self::Error>;

    /// Optional lifecycle callback executed when node shutdown is triggered.
    fn on_shutdown(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}
