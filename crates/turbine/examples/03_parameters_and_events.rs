//! Example 03: Node Parameters and Events in Turbine.
//!
//! Demonstrates:
//! - Parameter declaration with types and default values
//! - Parameter validation and read-only protections
//! - iceoryx-backed Event notification and listener polling

use log::info;
use std::time::Duration;
use turbine::prelude::*;

fn main() -> Result<(), TurbineError> {
    simple_logger::SimpleLogger::new().init().ok();
    info!("=== Turbine Example: 03_parameters_and_events ===");

    let ctx = TurbineContext::builder("robot_arm_node").build()?;

    // 1. Parameter declaration
    ctx.declare_parameter(
        ParameterDescriptor::new("robot_name", "TurbineArm-v1")
            .description("Identifies arm hardware")
            .read_only(true),
    )?;

    ctx.declare_parameter(
        ParameterDescriptor::new("max_velocity_rad_s", std::f64::consts::PI)
            .description("Joint velocity limit")
            .validator(|val| {
                let v = val.as_f64().map_err(|e| format!("{e}"))?;
                if (0.0..=10.0).contains(&v) {
                    Ok(())
                } else {
                    Err("Velocity limit out of range [0.0, 10.0]".to_string())
                }
            }),
    )?;

    info!(
        "Robot Name (read-only): {}",
        ctx.get_parameter("robot_name")?.as_str()?
    );
    info!(
        "Max Velocity: {:.4} rad/s",
        ctx.get_parameter("max_velocity_rad_s")?.as_f64()?
    );

    // Dynamic parameter update
    ctx.set_parameter("max_velocity_rad_s", 2.0f64)?;
    info!(
        "Updated Max Velocity: {:.4} rad/s",
        ctx.get_parameter("max_velocity_rad_s")?.as_f64()?
    );

    // 2. Events & Signals
    let notifier = ctx.create_event_notifier("e_stop_channel")?;
    let listener = ctx.create_event_listener("e_stop_channel")?;

    // Fire an emergency stop event with an ID
    info!("Emitting emergency stop event ID 42...");
    notifier.notify_id(EventId::new(42))?;

    // Wait for event with timeout
    if let Some(event_id) = listener.timed_wait(Duration::from_millis(100))? {
        info!("Received Emergency Event notification: ID={:?}", event_id);
    }

    Ok(())
}
