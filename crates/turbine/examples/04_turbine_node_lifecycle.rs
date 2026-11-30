//! Example 04: TurbineNode Lifecycle & Deterministic Execution Model.
//!
//! Demonstrates:
//! - Implementing `TurbineNode` trait (`new`, `on_startup`, `loop_item`, `on_shutdown`)
//! - Deterministic execution via `TurbineRuntime::spin_steps` or `spin_until_shutdown`
//! - Safe state handling without hidden global singletons or mandatory async runtimes

use log::info;
use turbine::prelude::*;

#[derive(Debug, Default, Clone, Copy, PlacementDefault, ZeroCopySend)]
#[repr(C)]
pub struct HeartbeatMsg {
    pub tick: u64,
    pub timestamp_ns: u64,
}

pub struct HeartbeatNode {
    context: TurbineContext,
    publisher: Publisher<HeartbeatMsg>,
    current_tick: u64,
}

impl TurbineNode for HeartbeatNode {
    type Error = TurbineError;

    fn new(context: TurbineContext) -> Result<Self, Self::Error> {
        let publisher = context.create_publisher::<HeartbeatMsg>("heartbeat", Qos::default())?;
        Ok(Self {
            context,
            publisher,
            current_tick: 0,
        })
    }

    fn loop_item(&mut self) -> Result<(), Self::Error> {
        self.current_tick += 1;
        let mut sample = self.publisher.loan()?;
        sample.tick = self.current_tick;
        sample.timestamp_ns = self.context.clock().now().as_nanos() as u64;
        sample.send()?;

        info!(
            "[{}] Sent heartbeat tick #{}",
            self.context.node_name(),
            self.current_tick
        );
        Ok(())
    }

    fn on_startup(&mut self) -> Result<(), Self::Error> {
        info!("[{}] Node starting up.", self.context.node_name());
        Ok(())
    }

    fn on_shutdown(&mut self) -> Result<(), Self::Error> {
        info!(
            "[{}] Node shutting down gracefully after {} ticks.",
            self.context.node_name(),
            self.current_tick
        );
        Ok(())
    }
}

fn main() -> Result<(), TurbineError> {
    simple_logger::SimpleLogger::new().init().ok();
    info!("=== Turbine Example: 04_turbine_node_lifecycle ===");

    let ctx = TurbineContext::builder("heartbeat_node").build()?;
    let mut node = HeartbeatNode::new(ctx)?;
    node.on_startup()?;

    // Execute 5 deterministic iterations with 10ms pacing
    TurbineRuntime::spin_steps(&mut node, 5, Some(std::time::Duration::from_millis(10)))?;

    // Gracefully shutdown
    node.on_shutdown()?;

    Ok(())
}
