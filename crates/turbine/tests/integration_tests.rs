//! Comprehensive integration tests for Turbine middleware.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;
use turbine::prelude::*;

#[derive(Debug, Default, Clone, Copy, PartialEq, PlacementDefault, ZeroCopySend)]
#[repr(C)]
struct TelemetryData {
    pub seq: u64,
    pub voltage: f64,
    pub current: f64,
    pub status_code: u32,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, PlacementDefault, ZeroCopySend)]
#[repr(C)]
struct AddTwoIntsReq {
    pub a: i64,
    pub b: i64,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, PlacementDefault, ZeroCopySend)]
#[repr(C)]
struct AddTwoIntsRes {
    pub sum: i64,
}

struct TelemetryPublisherNode {
    _context: TurbineContext,
    pub publisher: Publisher<TelemetryData>,
    pub count: u64,
}

impl TurbineNode for TelemetryPublisherNode {
    type Error = TurbineError;

    fn new(context: TurbineContext) -> Result<Self, Self::Error> {
        let publisher = context.create_publisher::<TelemetryData>("telemetry", Qos::default())?;
        Ok(Self {
            _context: context,
            publisher,
            count: 0,
        })
    }

    fn loop_item(&mut self) -> Result<(), Self::Error> {
        self.count += 1;
        let mut sample = self.publisher.loan()?;
        sample.seq = self.count;
        sample.voltage = 24.0 + (self.count as f64) * 0.1;
        sample.current = 2.5;
        sample.status_code = 1;
        sample.send()?;
        Ok(())
    }
}

struct TelemetrySubscriberNode {
    _context: TurbineContext,
    pub subscriber: Subscriber<TelemetryData>,
    pub received: Vec<TelemetryData>,
}

impl TurbineNode for TelemetrySubscriberNode {
    type Error = TurbineError;

    fn new(context: TurbineContext) -> Result<Self, Self::Error> {
        let subscriber = context.create_subscriber::<TelemetryData>("telemetry", Qos::default())?;
        Ok(Self {
            _context: context,
            subscriber,
            received: Vec::new(),
        })
    }

    fn loop_item(&mut self) -> Result<(), Self::Error> {
        while let Some(sample) = self.subscriber.receive()? {
            self.received.push(*sample);
        }
        Ok(())
    }
}

#[test]
fn test_zero_copy_telemetry_exchange() {
    let ctx_pub = TurbineContext::builder("telemetry_pub").build().unwrap();
    let ctx_sub = TurbineContext::builder("telemetry_sub").build().unwrap();

    let mut pub_node = TelemetryPublisherNode::new(ctx_pub).unwrap();
    let mut sub_node = TelemetrySubscriberNode::new(ctx_sub).unwrap();

    // Publish 5 samples
    TurbineRuntime::spin_steps(&mut pub_node, 5, None).unwrap();

    // Receive all samples
    TurbineRuntime::spin_once(&mut sub_node).unwrap();

    assert_eq!(sub_node.received.len(), 5);
    for (idx, sample) in sub_node.received.iter().enumerate() {
        assert_eq!(sample.seq, (idx + 1) as u64);
        assert_eq!(sample.status_code, 1);
    }
}

#[test]
fn test_request_response_service_flow() {
    let ready_flag = Arc::new(AtomicUsize::new(0));
    let ready_flag_clone = ready_flag.clone();
    let stop_flag = Arc::new(AtomicUsize::new(0));
    let stop_flag_clone = stop_flag.clone();

    let server_thread = thread::spawn(move || {
        let server_ctx = TurbineContext::builder("calc_server").build().unwrap();
        let server = server_ctx
            .create_service_server::<AddTwoIntsReq, AddTwoIntsRes>(
                "add_ints",
                Qos::services_default(),
            )
            .unwrap();

        ready_flag_clone.store(1, Ordering::SeqCst);

        while stop_flag_clone.load(Ordering::Relaxed) == 0 {
            let processed = server
                .handle_requests(|req| AddTwoIntsRes { sum: req.a + req.b })
                .unwrap();
            if processed == 0 {
                thread::sleep(Duration::from_millis(2));
            }
        }
    });

    while ready_flag.load(Ordering::SeqCst) == 0 {
        thread::sleep(Duration::from_millis(2));
    }

    // Client in main thread
    let client_ctx = TurbineContext::builder("calc_client").build().unwrap();
    let client = client_ctx
        .create_service_client::<AddTwoIntsReq, AddTwoIntsRes>("add_ints", Qos::services_default())
        .unwrap();

    // Send requests from client
    let res1 = client
        .send_request_timeout(AddTwoIntsReq { a: 10, b: 20 }, Duration::from_millis(1000))
        .unwrap();
    assert_eq!(res1.sum, 30);

    let res2 = client
        .send_request_timeout(AddTwoIntsReq { a: -5, b: 15 }, Duration::from_millis(1000))
        .unwrap();
    assert_eq!(res2.sum, 10);

    stop_flag.store(1, Ordering::Relaxed);
    server_thread.join().unwrap();
}

#[test]
fn test_service_timeout_when_no_server() {
    let client_ctx = TurbineContext::builder("orphan_client").build().unwrap();
    let client = client_ctx
        .create_service_client::<AddTwoIntsReq, AddTwoIntsRes>(
            "dead_service",
            Qos::services_default(),
        )
        .unwrap();

    let result =
        client.send_request_timeout(AddTwoIntsReq { a: 1, b: 2 }, Duration::from_millis(50));

    assert!(result.is_err());
    match result {
        Err(ServiceError::Timeout(_)) => {}
        other => panic!("Expected timeout error, got {:?}", other),
    }
}

#[test]
fn test_queue_empty_and_bounded_capacity() {
    let ctx = TurbineContext::builder("queue_test_node").build().unwrap();
    let topic_name = "bounded_queue_topic";

    let pub_node = ctx
        .create_publisher::<TelemetryData>(topic_name, Qos::new(2))
        .unwrap();
    let sub_node = ctx
        .create_subscriber::<TelemetryData>(topic_name, Qos::new(2))
        .unwrap();

    // Initial receive on empty queue
    let empty_sample = sub_node.receive().unwrap();
    assert!(empty_sample.is_none());
    assert!(!sub_node.has_samples().unwrap());

    // Publish 1 sample
    pub_node
        .publish_val(TelemetryData {
            seq: 1,
            voltage: 12.0,
            current: 1.0,
            status_code: 0,
        })
        .unwrap();

    assert!(sub_node.has_samples().unwrap());
    let recv = sub_node.receive().unwrap();
    assert!(recv.is_some());
    assert_eq!(recv.unwrap().seq, 1);

    // Queue is empty again
    assert!(sub_node.receive().unwrap().is_none());
}

#[test]
fn test_parameter_store_advanced() {
    let ctx = TurbineContext::builder("advanced_param_node")
        .build()
        .unwrap();

    // 1. Declare diverse parameter types
    ctx.declare_parameter(ParameterDescriptor::new("enable_lidar", true))
        .unwrap();
    ctx.declare_parameter(ParameterDescriptor::new("baud_rate", 115200i64))
        .unwrap();
    ctx.declare_parameter(ParameterDescriptor::new("max_speed", 2.5f64))
        .unwrap();
    ctx.declare_parameter(ParameterDescriptor::new("frame_id", "base_link"))
        .unwrap();

    // 2. Validate retrieval
    assert!(
        ctx.get_parameter("enable_lidar")
            .unwrap()
            .as_bool()
            .unwrap()
    );
    assert_eq!(
        ctx.get_parameter("baud_rate").unwrap().as_i64().unwrap(),
        115200
    );
    assert_eq!(
        ctx.get_parameter("max_speed").unwrap().as_f64().unwrap(),
        2.5
    );
    assert_eq!(
        ctx.get_parameter("frame_id").unwrap().as_str().unwrap(),
        "base_link"
    );

    // 3. Type mismatch check
    assert!(ctx.get_parameter("enable_lidar").unwrap().as_i64().is_err());
    assert!(ctx.set_parameter("enable_lidar", 100i64).is_err());

    // 4. Already declared error
    assert!(
        ctx.declare_parameter(ParameterDescriptor::new("baud_rate", 9600i64))
            .is_err()
    );

    // 5. Undeclared query
    assert!(ctx.get_parameter("unknown_param").is_err());

    // 6. Has parameter
    assert!(ctx.has_parameter("max_speed"));
    assert!(!ctx.has_parameter("non_existent"));

    // 7. List parameters
    let params = ctx.list_parameters();
    assert!(params.contains(&"enable_lidar".to_string()));
    assert!(params.contains(&"max_speed".to_string()));
}

#[test]
fn test_event_multiple_notifications() {
    let ctx = TurbineContext::builder("event_tester").build().unwrap();
    let notifier = ctx.create_event_notifier("state_change").unwrap();
    let listener = ctx.create_event_listener("state_change").unwrap();

    // Emit multiple distinct event IDs
    notifier.notify_id(EventId::new(101)).unwrap();
    notifier.notify_id(EventId::new(102)).unwrap();

    let mut received_ids = Vec::new();
    while let Some(event_id) = listener.try_wait().unwrap() {
        received_ids.push(event_id.as_value());
    }

    assert!(!received_ids.is_empty());
    assert!(received_ids.contains(&101) || received_ids.contains(&102));
}

#[test]
fn test_graceful_shutdown() {
    let ctx = TurbineContext::builder("shutdown_node").build().unwrap();
    assert!(!ctx.is_shutdown());

    ctx.request_shutdown();
    assert!(ctx.is_shutdown());

    // Attempting to create resources after shutdown returns error
    let pub_res = ctx.create_publisher::<TelemetryData>("shutdown_topic", Qos::default());
    assert!(pub_res.is_err());
}

#[test]
fn test_clock_and_time_utilities() {
    let clock = Clock::new();
    let t1 = clock.now();
    thread::sleep(Duration::from_millis(5));
    let t2 = clock.now();

    assert!(t2 >= t1);
    assert!(t2.as_nanos() >= t1.as_nanos());

    let time_from_nanos = Time::from_nanos(1_500_000_000);
    assert_eq!(time_from_nanos.sec, 1);
    assert_eq!(time_from_nanos.nanosec, 500_000_000);
    assert_eq!(time_from_nanos.as_duration(), Duration::new(1, 500_000_000));
}

#[test]
fn test_qos_configuration_builders() {
    let qos_default = Qos::default();
    assert_eq!(qos_default.queue_capacity, 10);

    let qos_sensor = Qos::sensor_data();
    assert_eq!(qos_sensor.queue_capacity, 2);

    let qos_services = Qos::services_default();
    assert_eq!(qos_services.queue_capacity, 16);

    let custom = Qos::new(5)
        .max_publishers(10)
        .max_subscribers(20)
        .max_borrowed_samples(8)
        .history(HistoryPolicy::KeepAll);

    assert_eq!(custom.queue_capacity, 5);
    assert_eq!(custom.max_publishers, 10);
    assert_eq!(custom.max_subscribers, 20);
    assert_eq!(custom.max_borrowed_samples, 8);
    assert_eq!(custom.history, HistoryPolicy::KeepAll);
}

#[test]
fn test_parameter_array_types() {
    let ctx = TurbineContext::builder("array_param_node").build().unwrap();

    let byte_data = vec![0xDE, 0xAD, 0xBE, 0xEF];
    let i64_arr = vec![1, -2, 3, -4, 5];
    let f64_arr = vec![1.1, 2.2, 3.3];
    let str_arr = vec!["alpha".to_string(), "beta".to_string()];

    ctx.declare_parameter(ParameterDescriptor::new("raw_bytes", byte_data.clone()))
        .unwrap();
    ctx.declare_parameter(ParameterDescriptor::new("int_list", i64_arr.clone()))
        .unwrap();
    ctx.declare_parameter(ParameterDescriptor::new("float_list", f64_arr.clone()))
        .unwrap();
    ctx.declare_parameter(ParameterDescriptor::new("str_list", str_arr.clone()))
        .unwrap();

    let retrieved_bytes = ctx.get_parameter("raw_bytes").unwrap();
    assert_eq!(retrieved_bytes.as_bytes().unwrap(), byte_data.as_slice());

    let retrieved_ints = ctx.get_parameter("int_list").unwrap();
    assert_eq!(retrieved_ints.as_i64_array().unwrap(), i64_arr.as_slice());

    let retrieved_floats = ctx.get_parameter("float_list").unwrap();
    assert_eq!(retrieved_floats.as_f64_array().unwrap(), f64_arr.as_slice());

    let retrieved_strings = ctx.get_parameter("str_list").unwrap();
    assert_eq!(
        retrieved_strings.as_string_array().unwrap(),
        str_arr.as_slice()
    );
}

struct ShutdownTrackingNode {
    shutdown_called: bool,
    loop_count: usize,
}

impl TurbineNode for ShutdownTrackingNode {
    type Error = TurbineError;

    fn new(_context: TurbineContext) -> Result<Self, Self::Error> {
        Ok(Self {
            shutdown_called: false,
            loop_count: 0,
        })
    }

    fn loop_item(&mut self) -> Result<(), Self::Error> {
        self.loop_count += 1;
        Ok(())
    }

    fn on_shutdown(&mut self) -> Result<(), Self::Error> {
        self.shutdown_called = true;
        Ok(())
    }
}

#[test]
fn test_runtime_spin_until_shutdown() {
    let ctx = TurbineContext::builder("spin_shutdown_node")
        .build()
        .unwrap();
    let mut node = ShutdownTrackingNode::new(ctx.clone()).unwrap();

    let ctx_clone = ctx.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(15));
        ctx_clone.request_shutdown();
    });

    TurbineRuntime::spin_until_shutdown(&mut node, &ctx, Some(Duration::from_millis(2))).unwrap();

    assert!(node.loop_count > 0);
    assert!(node.shutdown_called);
}

#[test]
fn test_database_crud_transactions_and_pool() {
    use diesel::prelude::*;

    let ctx = TurbineContext::builder("database_node")
        .namespace("robotics")
        .build()
        .unwrap();

    let db = ctx.create_in_memory_database("telemetry_log").unwrap();
    assert_eq!(db.name(), "robotics_telemetry_log");

    // Initialize tables
    db.batch_execute(
        "CREATE TABLE robot_states (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            robot_id TEXT NOT NULL,
            battery_pct DOUBLE NOT NULL,
            state TEXT NOT NULL
        );
        CREATE TABLE sensor_logs (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            state_id INTEGER NOT NULL REFERENCES robot_states(id) ON DELETE CASCADE,
            sensor_name TEXT NOT NULL,
            reading DOUBLE NOT NULL
        );",
    )
    .unwrap();

    diesel::table! {
        robot_states (id) {
            id -> Integer,
            robot_id -> Text,
            battery_pct -> Double,
            state -> Text,
        }
    }

    diesel::table! {
        sensor_logs (id) {
            id -> Integer,
            state_id -> Integer,
            sensor_name -> Text,
            reading -> Double,
        }
    }

    #[derive(Queryable, Selectable, Insertable, Debug, PartialEq)]
    #[diesel(table_name = robot_states)]
    struct RobotState {
        id: i32,
        robot_id: String,
        battery_pct: f64,
        state: String,
    }

    #[derive(Insertable, Debug)]
    #[diesel(table_name = robot_states)]
    struct NewRobotState {
        robot_id: String,
        battery_pct: f64,
        state: String,
    }

    // Insert records
    db.with_connection(|conn| {
        let new_state = NewRobotState {
            robot_id: "TURBINE_01".to_string(),
            battery_pct: 95.5,
            state: "IDLE".to_string(),
        };

        diesel::insert_into(robot_states::table)
            .values(&new_state)
            .execute(conn)
    })
    .unwrap();

    // Verify successful transaction commit
    let inserted_id = db
        .transaction(|conn| {
            let s = NewRobotState {
                robot_id: "TURBINE_02".to_string(),
                battery_pct: 80.0,
                state: "NAVIGATING".to_string(),
            };

            diesel::insert_into(robot_states::table)
                .values(&s)
                .execute(conn)?;

            robot_states::table
                .order(robot_states::id.desc())
                .select(robot_states::id)
                .first::<i32>(conn)
        })
        .unwrap();

    assert_eq!(inserted_id, 2);

    // Verify transaction rollback on error
    let rollback_result: Result<(), _> = db.transaction(|conn| {
        let s = NewRobotState {
            robot_id: "TURBINE_FAILED".to_string(),
            battery_pct: 10.0,
            state: "ERROR".to_string(),
        };

        diesel::insert_into(robot_states::table)
            .values(&s)
            .execute(conn)?;

        // Return error to trigger transaction rollback
        Err(diesel::result::Error::RollbackTransaction)
    });

    assert!(rollback_result.is_err());

    // Verify record was rolled back
    let states: Vec<RobotState> = db
        .with_connection(|conn| {
            robot_states::table
                .order(robot_states::id.asc())
                .load::<RobotState>(conn)
        })
        .unwrap();

    assert_eq!(states.len(), 2);
    assert_eq!(states[0].robot_id, "TURBINE_01");
    assert_eq!(states[1].robot_id, "TURBINE_02");

    // Test updates and deletions
    db.with_connection(|conn| {
        diesel::update(robot_states::table.filter(robot_states::robot_id.eq("TURBINE_01")))
            .set(robot_states::state.eq("ACTIVE"))
            .execute(conn)?;

        diesel::delete(robot_states::table.filter(robot_states::robot_id.eq("TURBINE_02")))
            .execute(conn)
    })
    .unwrap();

    let count: i64 = db
        .with_connection(|conn| robot_states::table.count().get_result(conn))
        .unwrap();
    assert_eq!(count, 1);
}

#[test]
fn test_database_multithreaded_pool_access() {
    use diesel::prelude::*;

    let ctx = TurbineContext::new("concurrent_db_node").unwrap();
    let config = DatabaseConfig::in_memory_shared("shared_concurrent_db")
        .max_connections(8)
        .min_idle(Some(2));

    let db = ctx
        .create_database_with_config("shared_db", config)
        .unwrap();

    db.batch_execute(
        "CREATE TABLE counters (
            id INTEGER PRIMARY KEY,
            val INTEGER NOT NULL
        );
        INSERT INTO counters (id, val) VALUES (1, 0);",
    )
    .unwrap();

    diesel::table! {
        counters (id) {
            id -> Integer,
            val -> Integer,
        }
    }

    let mut handles = Vec::new();
    for _ in 0..10 {
        let db_clone = db.clone();
        let handle = thread::spawn(move || {
            for _ in 0..20 {
                db_clone
                    .with_connection(|conn| {
                        diesel::update(counters::table.filter(counters::id.eq(1)))
                            .set(counters::val.eq(counters::val + 1))
                            .execute(conn)
                    })
                    .unwrap();
            }
        });
        handles.push(handle);
    }

    for h in handles {
        h.join().unwrap();
    }

    let val: i32 = db
        .with_connection(|conn| {
            counters::table
                .filter(counters::id.eq(1))
                .select(counters::val)
                .first::<i32>(conn)
        })
        .unwrap();

    assert_eq!(val, 200);
}
