//! # Turbine Robotics Middleware Framework
//!
//! Turbine is a ROS 2-inspired robotics and middleware framework designed for embedded Linux
//! systems, powered exclusively by **Eclipse iceoryx** for inter-process communication (IPC)
//! and zero-copy data transport.
//!
//! ## Key Features
//! - **Predictable & Deterministic Runtime**: No mandatory background threads, async runtimes, or hidden global singletons.
//! - **Eclipse iceoryx Transport**: True zero-copy data transfer and lock-free shared memory communication.
//! - **ROS 2-inspired Lifecycle & Node Architecture**: `TurbineNode` trait with `new` and `loop_item` lifecycle steps.
//! - **Typed Publish/Subscribe**: Bounded queues with explicit QoS settings.
//! - **Slice Publish/Subscribe**: Variable-length `[T]` payloads with a typed header for large data (camera frames, point clouds).
//! - **Request/Response Services**: Client/Server communication with correlation IDs and timeouts.
//! - **Typed Node Parameters**: Runtime declaration, retrieval, validation, and read-only flags.
//! - **Event Notification**: Lightweight, non-blocking and timeout-aware event signaling.
//! - **Safe Concurrency & Resource Ownership**: Explicit ownership semantics and clean shutdown.

pub mod clock;
pub mod context;
#[cfg(feature = "entitystore")]
pub mod entitystore;
pub mod error;
pub mod event;
pub mod node;
pub mod parameter;
pub mod pubsub;
pub mod qos;
pub mod runtime;
pub mod service;
pub mod slice;

pub use clock::{Clock, Time};
pub use context::{NodeMetadata, TurbineContext, TurbineContextBuilder};
pub use error::{
    ContextError, EventError, ParameterError, PubSubError, RuntimeError, ServiceError, TurbineError,
};
pub use event::{EventId, EventListener, EventNotifier};
pub use node::TurbineNode;
pub use parameter::{ParameterDescriptor, ParameterStore, ParameterValue};
pub use pubsub::{Publisher, Sample, SampleMut, Subscriber, Topic};
pub use qos::{HistoryPolicy, Qos};
pub use runtime::{TurbineExecutor, TurbineRuntime};
pub use service::{RequestHandle, ServiceClient, ServiceMessage, ServiceServer};
pub use slice::{
    SliceAllocation, SlicePublisher, SliceQos, SliceSample, SliceSampleMut, SliceSubscriber,
};

// Re-export iceoryx2 derives for convenience
pub use iceoryx2::prelude::{PlacementDefault, ZeroCopySend};

/// Commonly used Turbine traits, structs, and macros.
pub mod prelude {
    pub use crate::clock::{Clock, Time};
    pub use crate::context::{NodeMetadata, TurbineContext, TurbineContextBuilder};
    pub use crate::error::{
        ContextError, EventError, ParameterError, PubSubError, RuntimeError, ServiceError,
        TurbineError,
    };
    pub use crate::event::{EventId, EventListener, EventNotifier};
    pub use crate::node::TurbineNode;
    pub use crate::parameter::{ParameterDescriptor, ParameterStore, ParameterValue};
    pub use crate::pubsub::{Publisher, Sample, SampleMut, Subscriber, Topic};
    pub use crate::qos::{HistoryPolicy, Qos};
    pub use crate::runtime::{TurbineExecutor, TurbineRuntime};
    pub use crate::service::{RequestHandle, ServiceClient, ServiceMessage, ServiceServer};
    pub use crate::slice::{
        SliceAllocation, SlicePublisher, SliceQos, SliceSample, SliceSampleMut, SliceSubscriber,
    };
    pub use iceoryx2::prelude::{PlacementDefault, ZeroCopySend};
}

#[cfg(test)]
mod tests {
    use super::prelude::*;
    use std::time::Duration;

    #[derive(Debug, Default, Clone, Copy, PartialEq, PlacementDefault, ZeroCopySend)]
    #[repr(C)]
    struct SensorReading {
        timestamp_ns: u64,
        value: f64,
    }

    struct SensorPublisherNode {
        context: TurbineContext,
        publisher: Publisher<SensorReading>,
        counter: u64,
    }

    impl TurbineNode for SensorPublisherNode {
        type Error = TurbineError;

        fn new(context: TurbineContext) -> Result<Self, Self::Error> {
            let publisher =
                context.create_publisher::<SensorReading>("sensor_topic", Qos::default())?;
            Ok(Self {
                context,
                publisher,
                counter: 0,
            })
        }

        fn loop_item(&mut self) -> Result<(), Self::Error> {
            self.counter += 1;
            let reading = SensorReading {
                timestamp_ns: self.context.clock().now().as_nanos() as u64,
                value: (self.counter as f64) * 1.5,
            };
            self.publisher.publish_val(reading)?;
            Ok(())
        }
    }

    struct SensorSubscriberNode {
        _context: TurbineContext,
        subscriber: Subscriber<SensorReading>,
        received_readings: Vec<SensorReading>,
    }

    impl TurbineNode for SensorSubscriberNode {
        type Error = TurbineError;

        fn new(context: TurbineContext) -> Result<Self, Self::Error> {
            let subscriber =
                context.create_subscriber::<SensorReading>("sensor_topic", Qos::default())?;
            Ok(Self {
                _context: context,
                subscriber,
                received_readings: Vec::new(),
            })
        }

        fn loop_item(&mut self) -> Result<(), Self::Error> {
            while let Some(sample) = self.subscriber.receive()? {
                self.received_readings.push(*sample);
            }
            Ok(())
        }
    }

    #[test]
    fn test_node_lifecycle_and_pubsub() {
        let pub_ctx = TurbineContext::builder("pub_node")
            .namespace("test")
            .build()
            .unwrap();
        let sub_ctx = TurbineContext::builder("sub_node")
            .namespace("test")
            .build()
            .unwrap();

        let mut pub_node = SensorPublisherNode::new(pub_ctx).unwrap();
        let mut sub_node = SensorSubscriberNode::new(sub_ctx).unwrap();

        // Run publisher for 3 steps
        TurbineRuntime::spin_steps(&mut pub_node, 3, None).unwrap();

        // Run subscriber for 1 step
        TurbineRuntime::spin_once(&mut sub_node).unwrap();

        assert!(!sub_node.received_readings.is_empty());
        assert_eq!(sub_node.received_readings[0].value, 1.5);
    }

    #[test]
    fn test_parameter_management() {
        let ctx = TurbineContext::new("param_node").unwrap();

        // Declare parameters
        ctx.declare_parameter(
            ParameterDescriptor::new("wheel_radius", 0.05)
                .description("Robot wheel radius in meters")
                .validator(|val| {
                    if val.as_f64().map_err(|e| format!("{e}"))? > 0.0 {
                        Ok(())
                    } else {
                        Err("Wheel radius must be positive".to_string())
                    }
                }),
        )
        .unwrap();

        ctx.declare_parameter(ParameterDescriptor::new("device_id", 42).read_only(true))
            .unwrap();

        // Query parameter
        let radius = ctx.get_parameter("wheel_radius").unwrap().as_f64().unwrap();
        assert_eq!(radius, 0.05);

        // Update parameter
        ctx.set_parameter("wheel_radius", 0.08).unwrap();
        assert_eq!(
            ctx.get_parameter("wheel_radius").unwrap().as_f64().unwrap(),
            0.08
        );

        // Invalid update: validation failure
        assert!(ctx.set_parameter("wheel_radius", -0.01).is_err());

        // Invalid update: read only
        assert!(ctx.set_parameter("device_id", 100).is_err());
    }

    #[test]
    fn test_event_notification() {
        let ctx = TurbineContext::new("event_node").unwrap();
        let notifier = ctx.create_event_notifier("robot_estop").unwrap();
        let listener = ctx.create_event_listener("robot_estop").unwrap();

        // No event initially
        assert_eq!(listener.try_wait().unwrap(), None);

        // Send event
        notifier.notify_id(EventId::new(99)).unwrap();

        // Receive event with timeout
        let received = listener.timed_wait(Duration::from_millis(50)).unwrap();
        assert_eq!(received, Some(EventId::new(99)));
    }
}
