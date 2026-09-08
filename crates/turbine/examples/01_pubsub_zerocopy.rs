//! Example 01: Zero-Copy Publish/Subscribe in Turbine.
//!
//! Demonstrates:
//! - Context creation
//! - Type definition with PlacementDefault & ZeroCopySend
//! - Loaning samples directly in shared memory
//! - Zero-copy receiving via Subscriber

use log::info;
use turbine::prelude::*;

#[derive(Debug, Default, Clone, Copy, PlacementDefault, ZeroCopySend)]
#[repr(C)]
pub struct LidarScan {
    pub timestamp_ns: u64,
    pub point_count: u32,
    pub min_distance: f32,
    pub max_distance: f32,
}

fn main() -> Result<(), TurbineError> {
    simple_logger::SimpleLogger::new().init().ok();
    info!("=== Turbine Example: 01_pubsub_zerocopy ===");

    // 1. Create TurbineContext for publisher & subscriber nodes
    let pub_ctx = TurbineContext::builder("lidar_publisher_node").build()?;
    let sub_ctx = TurbineContext::builder("lidar_processor_node").build()?;

    // 2. Create typed endpoints over iceoryx shared memory
    let publisher = pub_ctx.create_publisher::<LidarScan>("sensor/lidar", Qos::sensor_data())?;
    let subscriber = sub_ctx.create_subscriber::<LidarScan>("sensor/lidar", Qos::sensor_data())?;

    // 3. Publish zero-copy sample
    {
        let mut sample = publisher.loan()?;
        sample.timestamp_ns = pub_ctx.clock().now().as_nanos() as u64;
        sample.point_count = 1024;
        sample.min_distance = 0.15;
        sample.max_distance = 25.0;
        sample.send()?;
        info!("Published zero-copy LidarScan sample!");
    }

    // 4. Receive sample with zero memory copy
    if let Some(sample) = subscriber.receive()? {
        info!(
            "Received LidarScan: points={}, min_dist={:.2}m, max_dist={:.2}m, timestamp={}",
            sample.point_count, sample.min_distance, sample.max_distance, sample.timestamp_ns
        );
    } else {
        info!("No samples available in queue.");
    }

    Ok(())
}
