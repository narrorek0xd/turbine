//! Example 06: Multi-node executor with publish/subscribe.
//!
//! Demonstrates:
//! - Configuring the logger through `TurbineExecutor::with_logger`
//! - Running two nodes in separate threads via `TurbineExecutor`
//! - Zero-copy pub/sub between a talker and a listener node
//! - Stopping all nodes with the executor shutdown handle

use log::info;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;
use turbine::prelude::*;

const TOPIC: &str = "chatter";

#[derive(Debug, Default, Clone, Copy, PlacementDefault, ZeroCopySend)]
#[repr(C)]
pub struct ChatterMsg {
    pub seq: u64,
    pub timestamp_ns: u64,
}

pub struct TalkerNode {
    context: TurbineContext,
    publisher: Publisher<ChatterMsg>,
    seq: u64,
}

impl TurbineNode for TalkerNode {
    type Error = TurbineError;

    fn new(context: TurbineContext) -> Result<Self, Self::Error> {
        let publisher = context.create_publisher::<ChatterMsg>(TOPIC, Qos::default())?;
        Ok(Self {
            context,
            publisher,
            seq: 0,
        })
    }

    fn loop_item(&mut self) -> Result<(), Self::Error> {
        self.seq += 1;
        self.publisher.publish_val(ChatterMsg {
            seq: self.seq,
            timestamp_ns: self.context.clock().now().as_nanos() as u64,
        })?;
        info!("Published #{}", self.seq);
        Ok(())
    }
}

pub struct ListenerNode {
    subscriber: Subscriber<ChatterMsg>,
    received: u64,
}

impl TurbineNode for ListenerNode {
    type Error = TurbineError;

    fn new(context: TurbineContext) -> Result<Self, Self::Error> {
        let subscriber = context.create_subscriber::<ChatterMsg>(TOPIC, Qos::default())?;
        Ok(Self {
            subscriber,
            received: 0,
        })
    }

    fn loop_item(&mut self) -> Result<(), Self::Error> {
        while let Some(msg) = self.subscriber.receive()? {
            self.received += 1;
            info!("Received #{} (t={} ns)", msg.seq, msg.timestamp_ns);
        }
        Ok(())
    }

    fn on_shutdown(&mut self) -> Result<(), Self::Error> {
        info!("Listener received {} messages in total", self.received);
        Ok(())
    }
}

fn main() -> Result<(), TurbineError> {
    let mut executor = TurbineExecutor::new().with_logger(log::LevelFilter::Info);
    info!("=== Turbine Example: 06_executor_pubsub ===");

    executor.add_node::<TalkerNode>("talker", Some(Duration::from_millis(500)))?;
    executor.add_node::<ListenerNode>("listener", Some(Duration::from_millis(100)))?;

    // Stop all nodes after 5 seconds.
    let shutdown = executor.shutdown_handle();
    thread::spawn(move || {
        thread::sleep(Duration::from_secs(5));
        shutdown.store(true, Ordering::SeqCst);
    });

    executor.spin()
}
