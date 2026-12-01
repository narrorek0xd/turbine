//! M10: an entity store shared by turbine nodes through the executor.
#![cfg(feature = "entitystore")]

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use turbine::entitystore::node::GcNode;
use turbine::entitystore::{EntityStoreConfig, PersistentEntityStore, Sort};
use turbine::prelude::*;

const SAMPLES: i64 = 50;

/// Executor-wide stop flag, set by the reader when it has seen everything.
static STOP: OnceLock<Arc<AtomicBool>> = OnceLock::new();
/// Counts the reader observed, in order (the test checks them afterwards).
static SEEN: Mutex<Vec<u64>> = Mutex::new(Vec::new());
static READER_DONE: AtomicBool = AtomicBool::new(false);
static GC_LOOPS: AtomicU64 = AtomicU64::new(0);

/// Writes one `Sample` per loop.
struct WriterNode {
    store: Arc<PersistentEntityStore>,
    next: i64,
}

impl TurbineNode for WriterNode {
    type Error = TurbineError;

    fn new(context: TurbineContext) -> Result<Self, Self::Error> {
        Ok(Self {
            store: context.entity_store()?,
            next: 0,
        })
    }

    fn loop_item(&mut self) -> Result<(), Self::Error> {
        if self.next < SAMPLES {
            let seq = self.next;
            self.store.write(|tx| {
                let s = tx.new_entity("Sample")?;
                s.set("seq", seq)?;
                s.set("payload", format!("sample {seq}"))?;
                Ok(())
            })?;
            self.next += 1;
        }
        Ok(())
    }
}

/// Reads all samples per loop; checks they form a prefix of the writes.
struct ReaderNode {
    store: Arc<PersistentEntityStore>,
}

impl TurbineNode for ReaderNode {
    type Error = TurbineError;

    fn new(context: TurbineContext) -> Result<Self, Self::Error> {
        Ok(Self {
            store: context.entity_store()?,
        })
    }

    fn loop_item(&mut self) -> Result<(), Self::Error> {
        let n = self.store.read(|tx| {
            let samples = tx.sort_all("Sample", "seq", Sort::Asc)?;
            for (i, s) in samples.clone().into_iter().enumerate() {
                let s = s?;
                assert_eq!(s.get::<i64>("seq")?, Some(i as i64));
                assert_eq!(s.get::<String>("payload")?, Some(format!("sample {i}")));
            }
            samples.count()
        })?;
        SEEN.lock().unwrap().push(n);
        if n == SAMPLES as u64 {
            READER_DONE.store(true, Ordering::SeqCst);
            STOP.get().unwrap().store(true, Ordering::SeqCst);
        }
        Ok(())
    }
}

/// Counts the loops of the GC node (wraps `GcNode`).
struct CountingGcNode(GcNode);

impl TurbineNode for CountingGcNode {
    type Error = TurbineError;

    fn new(context: TurbineContext) -> Result<Self, Self::Error> {
        GcNode::new(context).map(Self)
    }

    fn loop_item(&mut self) -> Result<(), Self::Error> {
        self.0.loop_item()?;
        GC_LOOPS.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[test]
fn nodes_share_a_store() {
    let tmp = tempfile::tempdir().unwrap();
    let mut config = EntityStoreConfig::default();
    config.env.gc_background_thread = false;
    config.env.log_file_size = 64 * 1024; // several files, so the GC has work
    config.env.gc_file_min_age = 1;
    let store =
        Arc::new(PersistentEntityStore::open(tmp.path(), "persistentEntityStore", config).unwrap());

    let mut executor = TurbineExecutor::new().with_entity_store(store.clone());
    STOP.set(executor.shutdown_handle()).unwrap();
    executor
        .add_node::<WriterNode>("store_writer", Some(Duration::from_millis(2)))
        .unwrap();
    executor
        .add_node::<ReaderNode>("store_reader", Some(Duration::from_millis(1)))
        .unwrap();
    executor
        .add_node::<CountingGcNode>("store_gc", Some(Duration::from_millis(5)))
        .unwrap();

    // Watchdog: never hang the test suite.
    let stop = executor.shutdown_handle();
    let watchdog = std::thread::spawn(move || {
        let start = Instant::now();
        while !stop.load(Ordering::SeqCst) && start.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(Duration::from_millis(10));
        }
        stop.store(true, Ordering::SeqCst);
    });
    executor.spin().unwrap();
    watchdog.join().unwrap();

    assert!(
        READER_DONE.load(Ordering::SeqCst),
        "reader did not see every sample"
    );
    let seen = SEEN.lock().unwrap().clone();
    assert!(
        seen.windows(2).all(|w| w[0] <= w[1]),
        "counts went backwards: {seen:?}"
    );
    assert!(GC_LOOPS.load(Ordering::SeqCst) > 0);

    // Every node released its `Arc`: the store can be closed and reopened.
    let store = Arc::try_unwrap(store).expect("nodes dropped the store");
    store.close().unwrap();
    let store = PersistentEntityStore::open(
        tmp.path(),
        "persistentEntityStore",
        EntityStoreConfig::default(),
    )
    .unwrap();
    assert_eq!(
        store.read(|tx| tx.all("Sample")?.count()).unwrap(),
        SAMPLES as u64
    );
    store.close().unwrap();
}

#[test]
fn context_without_store() {
    let ctx = TurbineContext::new("no_store_node").unwrap();
    assert!(matches!(
        ctx.entity_store(),
        Err(TurbineError::Context(ContextError::NoEntityStore))
    ));
    assert!(matches!(
        GcNode::new(ctx),
        Err(TurbineError::Context(ContextError::NoEntityStore))
    ));
}

#[test]
fn context_builder_with_store() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(
        PersistentEntityStore::open(
            tmp.path(),
            "persistentEntityStore",
            EntityStoreConfig::default(),
        )
        .unwrap(),
    );
    let ctx = TurbineContext::builder("store_node")
        .entity_store(store.clone())
        .build()
        .unwrap();
    let mut node = WriterNode::new(ctx).unwrap();
    TurbineRuntime::spin_steps(&mut node, 3, None).unwrap();
    drop(node);
    assert_eq!(store.read(|tx| tx.all("Sample")?.count()).unwrap(), 3);
    Arc::try_unwrap(store).unwrap().close().unwrap();
}

#[test]
fn context_creates_store() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = TurbineContext::new("store_factory").unwrap();
    let store = ctx
        .create_entity_store(
            tmp.path(),
            "persistentEntityStore",
            EntityStoreConfig::default(),
        )
        .unwrap();
    store
        .write(|tx| {
            tx.new_entity("Sample")?.set("seq", 1i64)?;
            Ok(())
        })
        .unwrap();
    assert_eq!(store.read(|tx| tx.all("Sample")?.count()).unwrap(), 1);

    // The directory is locked while the store is open.
    assert!(matches!(
        ctx.create_entity_store(
            tmp.path(),
            "persistentEntityStore",
            EntityStoreConfig::default()
        ),
        Err(TurbineError::EntityStore(
            turbine::entitystore::Error::Locked(_)
        ))
    ));

    // Closing it releases the lock.
    Arc::try_unwrap(store).unwrap().close().unwrap();
    let reopened = ctx
        .create_entity_store(
            tmp.path(),
            "persistentEntityStore",
            EntityStoreConfig::default(),
        )
        .unwrap();
    assert_eq!(reopened.read(|tx| tx.all("Sample")?.count()).unwrap(), 1);
    Arc::try_unwrap(reopened).unwrap().close().unwrap();

    ctx.request_shutdown();
    assert!(matches!(
        ctx.create_entity_store(
            tmp.path(),
            "persistentEntityStore",
            EntityStoreConfig::default()
        ),
        Err(TurbineError::Context(ContextError::AlreadyShutdown))
    ));
}
