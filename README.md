# Turbine Robotics Middleware

Turbine is a ROS 2-inspired robotics and middleware framework designed for embedded Linux systems with limited resources and predictable, deterministic runtime requirements. It uses **Eclipse iceoryx** as its sole inter-process communication (IPC) and zero-copy data transport mechanism.

---

## 1. Architecture & Design Principles

Turbine models key ROS 2 concepts with idiomatic Rust ownership, type safety, and zero-copy shared memory:

```
+-------------------------------------------------------------------------+
|                              Turbine Node                               |
|   - Owns `TurbineContext`                                               |
|   - Implements `TurbineNode` trait (`new`, `on_startup`, `loop_item`, `on_shutdown`)  |
+-------------------------------------------------------------------------+
         |                      |                     |              |
         v                      v                     v              v
+------------------+   +------------------+   +---------------+  +--------+
|    Publisher /   |   | Service Client / |   |   Parameter   |  | Event  |
|    Subscriber    |   |     Server       |   |     Store     |  | Port   |
+------------------+   +------------------+   +---------------+  +--------+
         |                      |                                    |
         +----------------------+------------------------------------+
                                |
                                v
               +---------------------------------+
               |  Eclipse iceoryx Shared Memory  |
               |  (Lock-free, Zero-Copy IPC)     |
               +---------------------------------+
```

### Core Tenets
- **Sole IPC Transport**: All inter-node communications (Pub/Sub, Services, Events) operate over Eclipse iceoryx zero-copy shared memory channels. No alternate transports (DDS, MQTT, TCP, UDP, ZeroMQ) are introduced.
- **Deterministic & Predictable Runtime**: No mandatory async runtime (e.g. Tokio), hidden background threads, or global singletons. Node lifecycle is explicitly managed via single-threaded or deterministic multi-threaded runners.
- **Embedded-First Resource Bounds**: Bounded queue depths, fixed-capacity parameter allocations, and non-blocking / timeout-aware operations to prevent unbounded memory growth and deadlocks.
- **Strict Rust Ownership & Type Safety**: Compile-time enforcement of message contracts (`PlacementDefault`, `ZeroCopySend`, `repr(C)`).

---

## 2. Relationship between Turbine and Eclipse iceoryx

Turbine wraps the high-performance Eclipse iceoryx (`iceoryx2`) shared memory framework:
- **Publish/Subscribe**: Built upon `iceoryx2::port::publisher` and `subscriber`. `Publisher::loan()` directly allocates message payloads inside the shared memory segment, allowing publishers to populate data and transfer ownership to subscribers without intermediate memory copies or serialization overhead.
- **Request/Response Services**: Built using correlated iceoryx publish/subscribe service pairs (`<service_name>/req` and `<service_name>/res`) tagged with unique 64-bit sequence IDs and monotonic timestamps.
- **Event Notifications**: Built on top of iceoryx event channels (`iceoryx2::port::notifier` and `listener`), enabling low-latency interrupt-like event signaling across processes.

---

## 3. Thread-Safety, Concurrency & Ownership Rules

- **Sample Loaning & Ownership**:
  - `Publisher::loan()` returns a `SampleMut<T>`, representing an exclusive mutable loan into shared memory. Calling `sample.send()` releases the loan and publishes the message atomically.
  - `Subscriber::receive()` returns `Option<Sample<T>>`, providing a read-only zero-copy reference to memory managed by iceoryx. The memory is automatically reclaimed when `Sample<T>` drops.
- **Send & Sync Guarantees**:
  - `Publisher<T>` and `Subscriber<T>` are `Send` and `Sync`, allowing safe sharing across thread boundaries when wrapped or moved.
  - `TurbineContext` is thread-safe (`Send + Sync`) and can be cloned or shared across node components.
- **No Background Thread Spawning**: Turbine never silently spawns background threads. All polling and dispatching occurs in the execution thread calling `loop_item()` or `receive()`.

---

## 4. Supported Communication Patterns

### A. Zero-Copy Publish / Subscribe
Publish and subscribe strongly typed, fixed-layout messages across processes.

```rust
use turbine::prelude::*;

#[derive(Debug, Default, Clone, Copy, PlacementDefault, ZeroCopySend)]
#[repr(C)]
pub struct ImuData {
    pub timestamp_ns: u64,
    pub accel_x: f64,
    pub accel_y: f64,
    pub accel_z: f64,
}

// Publisher
let publisher = context.create_publisher::<ImuData>("sensors/imu", Qos::sensor_data())?;
let mut sample = publisher.loan()?;
sample.accel_z = 9.81;
sample.send()?;

// Subscriber
let subscriber = context.create_subscriber::<ImuData>("sensors/imu", Qos::sensor_data())?;
if let Some(sample) = subscriber.receive()? {
    log::info!("Received Z accel: {}", sample.accel_z);
}
```

### B. Request / Response Services
Client-server remote procedure calls with timeouts and correlation tracking.

```rust
#[derive(Debug, Default, Clone, Copy, PlacementDefault, ZeroCopySend)]
#[repr(C)]
pub struct CalibrateReq { pub target_offset: f64 }

#[derive(Debug, Default, Clone, Copy, PlacementDefault, ZeroCopySend)]
#[repr(C)]
pub struct CalibrateRes { pub success: bool }

// Server
let server = context.create_service_server::<CalibrateReq, CalibrateRes>("calibrate", Qos::services_default())?;
server.handle_requests(|req| CalibrateRes { success: true })?;

// Client
let client = context.create_service_client::<CalibrateReq, CalibrateRes>("calibrate", Qos::services_default())?;
let res = client.send_request_timeout(CalibrateReq { target_offset: 0.1 }, Duration::from_millis(500))?;
```

### C. Node Parameters
Strongly typed runtime configuration parameters with default values, validation functions, and read-only flags.

```rust
context.declare_parameter(
    ParameterDescriptor::new("max_speed", 2.5f64)
        .description("Maximum linear speed in m/s")
        .validator(|val| {
            if val.as_f64().unwrap_or(0.0) > 0.0 { Ok(()) } else { Err("Must be positive".into()) }
        })
)?;

let speed = context.get_parameter("max_speed")?.as_f64()?;
```

### D. Event Signaling
Low-latency event notification and synchronization using iceoryx event ports.

```rust
let notifier = context.create_event_notifier("e_stop")?;
let listener = context.create_event_listener("e_stop")?;

// Trigger event
notifier.notify_id(EventId::new(42))?;

// Listen for event
if let Some(event_id) = listener.timed_wait(Duration::from_millis(100))? {
    log::info!("Caught event: {:?}", event_id);
}
```

### E. Embedded Entity Store (feature `entitystore`)
An optional, synchronous entity store whose on-disk format is compatible with JetBrains Xodus (Environment + `PersistentEntityStore`). Enable it with `--features entitystore`; see `docs/entitystore/`.

```rust
use turbine::entitystore::{EntityStoreConfig, PersistentEntityStore};

let store = PersistentEntityStore::open("state_db", "persistentEntityStore", EntityStoreConfig::default())?;
store.write(|tx| {
    let mission = tx.new_entity("Mission")?;
    mission.set("name", "Patrol north field")?;
    mission.set("priority", 3i32)?;
    Ok(())
})?;
```

Nodes of one process share one store: `TurbineExecutor::new().with_entity_store(Arc::new(store))`, then `context.entity_store()?` in `TurbineNode::new`; `entitystore::node::GcNode` runs the garbage collector on the executor's schedule. `turbine_example_app` shows it with `--features entitystore`.

### F. Large Payloads / Slices
For camera frames, point clouds, maps or audio, use a slice topic: a payload `[T]` whose length is chosen per sample, plus a small typed header `H`. A 360p frame then takes 360p worth of memory, even on a topic sized for 1080p.

```rust
#[derive(Debug, Default, Clone, Copy, ZeroCopySend)]
#[repr(C)]
struct FrameHeader { seq: u64, width: u32, height: u32, format: u32 }

const NV12_1080P: usize = 1920 * 1080 * 3 / 2;
let qos = SliceQos::new(NV12_1080P); // Qos::large_payload(), SliceAllocation::Static
let publisher = context.create_slice_publisher::<u8, FrameHeader>("camera/frame/output", qos)?;

// One copy, straight into shared memory. Several buffers are concatenated in order.
publisher.publish_slice(&header, &frame)?;
publisher.publish_slice_parts(&header, &[y_plane, uv_plane])?;

// Or fill in place (costs an extra memset: the slice starts as T::default()).
let mut sample = publisher.loan_slice(len)?;
sample.header_mut().seq = 7;
sample.payload_mut().copy_from_slice(&pixels);
sample.send()?;

let subscriber = context.create_slice_subscriber::<u8, FrameHeader>("camera/frame/output", qos)?;
while let Some(frame) = subscriber.receive()? {
    let (h, pixels) = (frame.header(), frame.payload()); // zero-copy, released on drop
}
```

- `T` and `H` must be `Debug + Copy + Default + ZeroCopySend` (e.g. `u8`, `f32`, `[f32; 4]`, a `#[repr(C)]` header).
- Publisher and subscribers must agree on `T` and `H`; a mismatch, or opening a typed topic as a slice topic, fails with `PubSubError::ServiceCreationFailed`. `initial_max_len` may differ: the publisher's value sets the limit.
- `SliceAllocation::Static` (default) gives a fixed segment; a longer slice fails with `PubSubError::SliceTooLarge`. `BestFit` and `PowerOfTwo` grow the segment instead (reallocations, less predictable); `max_len()` then reports the largest slice loaned so far.
- `Qos::large_payload()` allows a single publisher per topic: a second one fails at creation.

**Shared memory per publisher.** With `SliceAllocation::Static` the publisher's segment is about:

```
initial_max_len × size_of::<T>() × (max_loaned_samples + max_subscribers × (queue_capacity + max_borrowed_samples))
```

plus a small per-sample header and the iceoryx2 history size (0 unless configured). For a 1080p NV12 frame (3 110 400 B) with `Qos::large_payload()` (queue 2, borrowed 2, 4 subscribers) and 2 loaned samples: 3.1 MB × (2 + 4 × (2 + 2)) ≈ 56 MB. To keep it small:

- keep `queue_capacity` small for frames: a consumer wants the newest frame, not a backlog;
- set `max_subscribers` explicitly to the number of real consumers instead of relying on the default 16 of `Qos::default()`;
- publish a separate low-resolution topic (e.g. `camera/frame/preview`) rather than subscribing to full frames where a preview is enough. Each topic's segment is sized by its own `initial_max_len`.

See `examples/07_slice_pubsub.rs`.

---

## 5. Queue and Timeout Semantics

- **Bounded Buffers**: All communication endpoints enforce explicit capacity limits through `Qos` configurations.
  - `Qos::default()`: Capacity of 10 messages with `KeepLast` history.
  - `Qos::sensor_data()`: Capacity of 2 messages with `KeepLast` (optimized for latest sensor readings).
  - `Qos::services_default()`: Capacity of 16 messages for service requests and replies.
  - `Qos::large_payload()`: Capacity of 2, 2 borrowed samples, 1 publisher, 4 subscribers (frames, point clouds; the default base of `SliceQos`).
  - `Qos::reliable(N)`: Explicit depth of `N`.
- **Non-Blocking & Timeout Operations**:
  - `receive()`: Non-blocking poll for incoming samples.
  - `send_request_timeout()`: Bounded wait for service response, returning `ServiceError::Timeout` if the server does not reply in time.
  - `EventListener::timed_wait()`: Bounded wait for iceoryx event notifications.

---

## 6. Deterministic Execution Model

Turbine provides the `TurbineNode` trait and `TurbineRuntime` runner:

```rust
pub trait TurbineNode: Sized {
    type Error;

    fn new(context: TurbineContext) -> Result<Self, Self::Error>;
    fn on_startup(&mut self) -> Result<(), Self::Error> { Ok(()) }
    fn loop_item(&mut self) -> Result<(), Self::Error>;
    fn on_shutdown(&mut self) -> Result<(), Self::Error> { Ok(()) }
}
```

### Execution Functions
- `TurbineRuntime::spin_once(&mut node)`: Executes a single iteration of `loop_item()`.
- `TurbineRuntime::spin_steps(&mut node, steps, pacing)`: Executes `steps` iterations with optional inter-step pacing.
- `TurbineRuntime::spin_until_shutdown(&mut node, context, pacing)`: Calls `on_startup()`, then runs until `context.is_shutdown()` is asserted or a termination signal is received.

---

## 7. Embedded Linux Deployment Requirements

1. **Shared Memory (`/dev/shm`)**:
   - Ensure `/dev/shm` is mounted with read/write permissions for the user running Turbine applications.
   - Size requirement: Standard configurations typically require a minimum of 16MB–64MB of shared memory depending on sample sizes and queue depths.
2. **POSIX Real-Time & Monotonic Clock**:
   - Turbine uses `CLOCK_MONOTONIC` (`std::time::Instant` / `turbine::Clock`) for deterministic timing.
3. **Deterministic Memory Footprint**:
   - All sample types must have fixed size and layout (`repr(C)` and `ZeroCopySend`). No dynamic heap allocations occur during sample transmission.
   - Variable-length data goes through slice topics (section 4.F); with `SliceAllocation::Static` their segments are sized once, at publisher creation.

---

## 8. Eclipse iceoryx Runtime Setup

Turbine utilizes `iceoryx2` (Eclipse iceoryx v2 architecture), which features decentralized lock-free shared memory management.
- **Decentralized Mode (Default)**: Does not require a separate daemon process (`RouDi`). Applications directly communicate through shared memory segments created in `/dev/shm` or `/tmp`.
- **Configuration File**: Optional configuration can be placed at `/etc/iceoryx2/iceoryx2.toml` or `~/.config/iceoryx2/iceoryx2.toml` for configuring custom shared memory directories, permissions, and log levels.

---

## 9. Known Limitations of iceoryx Rust Bindings

- **Type Representation Constraints**: Payloads must implement `PlacementDefault`, `ZeroCopySend`, `Copy`/`Clone`, and typically `#[repr(C)]`. Types containing dynamically allocated heap memory (such as `std::string::String` or `Vec<T>`) cannot be sent directly as zero-copy samples; fixed-size arrays (`[u8; N]`) or slice topics (section 4.F) must be used instead. `Publisher::loan()` initializes the payload in place via `PlacementDefault`, so large fixed-size types do not need stack space.
- **Topic Naming**: Topic, service and event names may contain several segments (`camera/frame/output`). Turbine builds the iceoryx service name as `<namespace>_<name>` and replaces every character other than ASCII letters, digits, `_` and `-` with `_`, so `camera/frame/output` becomes `camera_frame_output`. Names that differ only in those characters (`camera/frame` and `camera_frame`, or namespace `a` + `b_c` and namespace `a_b` + `c`) map to the same service; keep them distinct. Empty names are rejected.

---

## 10. Workspace Layout & Examples

```
.
├── Cargo.toml                      # Workspace definition
├── README.md                       # Comprehensive documentation
├── CHANGELOG.md                    # Release notes
└── crates/
    ├── turbine/                    # Core middleware library
    │   ├── Cargo.toml
    │   ├── examples/               # Standalone runnable examples
    │   │   ├── 01_pubsub_zerocopy.rs
    │   │   ├── 02_request_response_service.rs
    │   │   ├── 03_parameters_and_events.rs
    │   │   ├── 04_turbine_node_lifecycle.rs
    │   │   ├── 06_executor_pubsub.rs
    │   │   └── 07_slice_pubsub.rs
    │   ├── src/                    # Library implementation
    │   └── tests/                  # Integration test suite
    └── turbine_example_app/        # Cooperating multi-node robotics application
        ├── Cargo.toml
        └── src/
            └── main.rs
```

### Running Examples

Run any of the standalone examples using `cargo run --example`:

```bash
# Example 01: Zero-copy publish/subscribe
cargo run --example 01_pubsub_zerocopy --package turbine

# Example 02: Request/response services
cargo run --example 02_request_response_service --package turbine

# Example 03: Parameter management and events
cargo run --example 03_parameters_and_events --package turbine

# Example 04: TurbineNode lifecycle & execution
cargo run --example 04_turbine_node_lifecycle --package turbine

# Example 07: Variable-length slices with a typed header (camera frames)
cargo run --example 07_slice_pubsub --package turbine
```

### Running the Example Application

```bash
cargo run --package turbine_example_app
```

### Running the Full Test Suite

```bash
cargo test --workspace
```
