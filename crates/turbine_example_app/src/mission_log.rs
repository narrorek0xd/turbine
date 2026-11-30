//! Mission log (feature `entitystore`): records IMU alerts as `Alert`
//! entities in the shared entity store. The store directory is
//! Xodus-compatible, so ground tools on the JVM can read the log as is.

use log::info;
use std::sync::Arc;
use turbine::entitystore::PersistentEntityStore;
use turbine::prelude::*;

/// Listens to `imu_alert` events and stores each one.
pub struct MissionLogNode {
    context: TurbineContext,
    store: Arc<PersistentEntityStore>,
    alert_listener: EventListener,
    logged: u64,
}

impl TurbineNode for MissionLogNode {
    type Error = TurbineError;

    fn new(context: TurbineContext) -> Result<Self, Self::Error> {
        let store = context.entity_store()?;
        let alert_listener = context.create_event_listener("imu_alert")?;
        Ok(Self {
            context,
            store,
            alert_listener,
            logged: 0,
        })
    }

    fn loop_item(&mut self) -> Result<(), Self::Error> {
        let mut events = Vec::new();
        while let Some(event_id) = self.alert_listener.try_wait()? {
            events.push(event_id.as_value() as i64);
        }
        if events.is_empty() {
            return Ok(());
        }
        // One short write transaction per loop.
        let at_ns = self.context.clock().now().as_nanos() as i64;
        self.store.write(|tx| {
            for id in &events {
                let alert = tx.new_entity("Alert")?;
                alert.set("event_id", *id)?;
                alert.set("at_ns", at_ns)?;
            }
            Ok(())
        })?;
        self.logged += events.len() as u64;
        Ok(())
    }

    fn on_shutdown(&mut self) -> Result<(), Self::Error> {
        let stored = self.store.read(|tx| tx.all("Alert")?.count())?;
        info!(
            "[MissionLogNode] Logged {} alerts in this run, {} in the store.",
            self.logged, stored
        );
        Ok(())
    }
}
