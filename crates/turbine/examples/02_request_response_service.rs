//! Example 02: Request/Response Services in Turbine.
//!
//! Demonstrates:
//! - ServiceServer and ServiceClient setup
//! - Correlated request/response handling
//! - Bounded timeouts on client calls

use log::info;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use turbine::prelude::*;

#[derive(Debug, Default, Clone, Copy, PlacementDefault, ZeroCopySend)]
#[repr(C)]
pub struct MotorSpeedReq {
    pub target_rpm: i32,
}

#[derive(Debug, Default, Clone, Copy, PlacementDefault, ZeroCopySend)]
#[repr(C)]
pub struct MotorSpeedRes {
    pub success: bool,
    pub current_rpm: i32,
}

fn main() -> Result<(), TurbineError> {
    simple_logger::SimpleLogger::new().init().ok();
    info!("=== Turbine Example: 02_request_response_service ===");

    let ready_flag = Arc::new(AtomicBool::new(false));
    let ready_flag_clone = ready_flag.clone();
    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_flag_clone = stop_flag.clone();

    // Spawn server thread
    let server_handle = std::thread::spawn(move || {
        let server_ctx = TurbineContext::builder("motor_controller_server")
            .build()
            .unwrap();
        let service_server = server_ctx
            .create_service_server::<MotorSpeedReq, MotorSpeedRes>(
                "set_motor_speed",
                Qos::services_default(),
            )
            .unwrap();

        let mut actual_rpm = 0;
        ready_flag_clone.store(true, Ordering::SeqCst);

        while !stop_flag_clone.load(Ordering::Relaxed) {
            let _ = service_server.handle_requests(|req| {
                info!("[Server] Setting target RPM to {}", req.target_rpm);
                actual_rpm = req.target_rpm;
                MotorSpeedRes {
                    success: true,
                    current_rpm: actual_rpm,
                }
            });
            std::thread::sleep(Duration::from_millis(5));
        }
    });

    while !ready_flag.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(5));
    }

    // Client
    let client_ctx = TurbineContext::builder("navigation_client").build()?;
    let service_client = client_ctx.create_service_client::<MotorSpeedReq, MotorSpeedRes>(
        "set_motor_speed",
        Qos::services_default(),
    )?;

    // Send request with bounded timeout
    let response = service_client.send_request_timeout(
        MotorSpeedReq { target_rpm: 1500 },
        Duration::from_millis(500),
    )?;

    info!(
        "[Client] Service Response: success={}, current_rpm={}",
        response.success, response.current_rpm
    );

    stop_flag.store(true, Ordering::Relaxed);
    server_handle.join().unwrap();

    Ok(())
}
