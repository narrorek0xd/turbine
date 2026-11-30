//! Example robotics application demonstrating Turbine middleware features:
//! - Deterministic `TurbineNode` execution
//! - Zero-copy publish/subscribe message exchange
//! - Request/response service calls
//! - Parameter declaration, retrieval, and validation
//! - Event notification and listeners
//! - Graceful shutdown
//! - With the `entitystore` feature: alerts recorded in an embedded,
//!   Xodus-compatible entity store by a mission log node

use log::{info, warn};
use turbine::prelude::*;

#[cfg(feature = "entitystore")]
mod mission_log;

/// Strongly typed IMU sensor reading transferred via zero-copy shared memory.
#[derive(Debug, Default, Clone, Copy, PartialEq, PlacementDefault, ZeroCopySend)]
#[repr(C)]
pub struct ImuReading {
    pub timestamp_ns: u64,
    pub accel_x: f64,
    pub accel_y: f64,
    pub accel_z: f64,
    pub gyro_z: f64,
}

/// Request for sensor calibration service.
#[derive(Debug, Default, Clone, Copy, PartialEq, PlacementDefault, ZeroCopySend)]
#[repr(C)]
pub struct CalibrateReq {
    pub target_offset: f64,
}

/// Response for sensor calibration service.
#[derive(Debug, Default, Clone, Copy, PartialEq, PlacementDefault, ZeroCopySend)]
#[repr(C)]
pub struct CalibrateRes {
    pub success: bool,
    pub applied_offset: f64,
}

/// IMU Sensor Node publishing readings and providing a calibration service.
pub struct ImuSensorNode {
    context: TurbineContext,
    publisher: Publisher<ImuReading>,
    service_server: ServiceServer<CalibrateReq, CalibrateRes>,
    alert_notifier: EventNotifier,
    step_count: u64,
    calibration_offset: f64,
}

impl TurbineNode for ImuSensorNode {
    type Error = TurbineError;

    fn new(context: TurbineContext) -> Result<Self, Self::Error> {
        // 1. Declare configuration parameters
        context.declare_parameter(
            ParameterDescriptor::new("sensor_name", "mpu9250_imu")
                .description("Hardware sensor name")
                .read_only(true),
        )?;

        context.declare_parameter(
            ParameterDescriptor::new("accel_threshold", 9.81)
                .description("Threshold acceleration for alert trigger")
                .validator(|val| {
                    if val.as_f64().map_err(|e| format!("{e}"))? > 0.0 {
                        Ok(())
                    } else {
                        Err("Acceleration threshold must be positive".to_string())
                    }
                }),
        )?;

        // 2. Create pub/sub, service, and event endpoints
        let publisher = context.create_publisher::<ImuReading>("imu_data", Qos::sensor_data())?;
        let service_server = context.create_service_server::<CalibrateReq, CalibrateRes>(
            "calibrate_imu",
            Qos::services_default(),
        )?;
        let alert_notifier = context.create_event_notifier("imu_alert")?;

        Ok(Self {
            context,
            publisher,
            service_server,
            alert_notifier,
            step_count: 0,
            calibration_offset: 0.0,
        })
    }

    fn loop_item(&mut self) -> Result<(), Self::Error> {
        self.step_count += 1;

        // Process any pending calibration service requests
        let offset = &mut self.calibration_offset;
        self.service_server.handle_requests(|req| {
            info!(
                "[ImuSensorNode] Received calibration request with target_offset: {}",
                req.target_offset
            );
            *offset = req.target_offset;
            CalibrateRes {
                success: true,
                applied_offset: *offset,
            }
        })?;

        // Loan zero-copy sample and publish
        let mut sample = self.publisher.loan()?;
        sample.timestamp_ns = self.context.clock().now().as_nanos() as u64;
        sample.accel_x = 0.05 + self.calibration_offset;
        sample.accel_y = -0.02 + self.calibration_offset;
        sample.accel_z = 9.80 + (self.step_count as f64) * 0.05;
        sample.gyro_z = 0.01;

        // Trigger alert event if acceleration exceeds threshold
        let threshold = self.context.get_parameter("accel_threshold")?.as_f64()?;
        if sample.accel_z > threshold {
            self.alert_notifier.notify_id(EventId::new(42))?;
        }

        sample.send()?;
        Ok(())
    }

    fn on_shutdown(&mut self) -> Result<(), Self::Error> {
        info!(
            "[ImuSensorNode] Shutting down cleanly after {} steps.",
            self.step_count
        );
        Ok(())
    }
}

/// Robot Controller Node consuming sensor data and reacting to alerts.
pub struct RobotControllerNode {
    _context: TurbineContext,
    subscriber: Subscriber<ImuReading>,
    alert_listener: EventListener,
    received_count: usize,
    alerts_count: usize,
}

impl TurbineNode for RobotControllerNode {
    type Error = TurbineError;

    fn new(context: TurbineContext) -> Result<Self, Self::Error> {
        let subscriber = context.create_subscriber::<ImuReading>("imu_data", Qos::sensor_data())?;
        let alert_listener = context.create_event_listener("imu_alert")?;

        Ok(Self {
            _context: context,
            subscriber,
            alert_listener,
            received_count: 0,
            alerts_count: 0,
        })
    }

    fn loop_item(&mut self) -> Result<(), Self::Error> {
        // Read incoming sensor samples
        while let Some(sample) = self.subscriber.receive()? {
            self.received_count += 1;
            info!(
                "[RobotControllerNode] Sample #{}: accel_z = {:.3} m/s^2, gyro_z = {:.3} rad/s",
                self.received_count, sample.accel_z, sample.gyro_z
            );
        }

        // Check for alerts
        while let Some(event_id) = self.alert_listener.try_wait()? {
            self.alerts_count += 1;
            warn!(
                "[RobotControllerNode] *** ALERT #{} RECEIVED (Event ID: {}) ***",
                self.alerts_count,
                event_id.as_value()
            );
        }

        Ok(())
    }

    fn on_shutdown(&mut self) -> Result<(), Self::Error> {
        info!(
            "[RobotControllerNode] Shutting down. Processed {} samples, {} alerts.",
            self.received_count, self.alerts_count
        );
        Ok(())
    }
}

fn main() -> Result<(), TurbineError> {
    simple_logger::SimpleLogger::new().init().ok();
    info!("=== Turbine Robotics Middleware Example Application ===");

    // 1. Initialize node contexts
    let imu_ctx = TurbineContext::builder("imu_sensor_node")
        .namespace("robot1")
        .build()?;
    let controller_ctx = TurbineContext::builder("controller_node")
        .namespace("robot1")
        .build()?;

    // 2. Instantiate nodes
    let mut imu_node = ImuSensorNode::new(imu_ctx.clone())?;
    let mut controller_node = RobotControllerNode::new(controller_ctx.clone())?;
    imu_node.on_startup()?;
    controller_node.on_startup()?;

    // Optional mission log sharing an entity store (feature `entitystore`).
    #[cfg(feature = "entitystore")]
    let (store, log_ctx, mut log_node) = {
        use std::sync::Arc;
        use turbine::entitystore::{EntityStoreConfig, PersistentEntityStore};
        let dir = std::env::temp_dir().join("turbine-example-app-store");
        info!("[Main] Mission log store: {}", dir.display());
        let mut config = EntityStoreConfig::default();
        config.env.gc_background_thread = false;
        let store = Arc::new(PersistentEntityStore::open(
            &dir,
            "persistentEntityStore",
            config,
        )?);
        let log_ctx = TurbineContext::builder("mission_log_node")
            .namespace("robot1")
            .entity_store(store.clone())
            .build()?;
        let mut log_node = mission_log::MissionLogNode::new(log_ctx.clone())?;
        log_node.on_startup()?;
        (store, log_ctx, log_node)
    };

    // 3. Create a service client to calibrate sensor
    let client = controller_ctx.create_service_client::<CalibrateReq, CalibrateRes>(
        "calibrate_imu",
        Qos::services_default(),
    )?;

    info!("[Main] Running initial deterministic spin cycle (3 steps)...");
    for _ in 0..3 {
        TurbineRuntime::spin_once(&mut imu_node)?;
        TurbineRuntime::spin_once(&mut controller_node)?;
        #[cfg(feature = "entitystore")]
        TurbineRuntime::spin_once(&mut log_node)?;
    }

    // 4. Perform service call
    info!("[Main] Calling calibration service...");
    // Let imu_node process the request in the next step
    let seq = client.send_request(CalibrateReq {
        target_offset: 0.15,
    })?;
    TurbineRuntime::spin_once(&mut imu_node)?;

    if let Some(res) = client.try_receive_response(seq)? {
        info!(
            "[Main] Service response received: success = {}, applied_offset = {}",
            res.success, res.applied_offset
        );
    }

    // 5. Run more steps to see calibrated readings and alert events
    info!("[Main] Running subsequent steps to observe events and calibrated values...");
    for _ in 0..3 {
        TurbineRuntime::spin_once(&mut imu_node)?;
        TurbineRuntime::spin_once(&mut controller_node)?;
        #[cfg(feature = "entitystore")]
        TurbineRuntime::spin_once(&mut log_node)?;
    }

    // 6. Graceful shutdown
    info!("[Main] Requesting graceful shutdown...");
    imu_ctx.request_shutdown();
    controller_ctx.request_shutdown();

    imu_node.on_shutdown()?;
    controller_node.on_shutdown()?;

    #[cfg(feature = "entitystore")]
    {
        log_ctx.request_shutdown();
        log_node.on_shutdown()?;
        drop(log_node);
        drop(log_ctx);
        if let Ok(store) = std::sync::Arc::try_unwrap(store) {
            store.close()?;
        }
    }

    info!("=== Example Application Finished Successfully ===");
    Ok(())
}
