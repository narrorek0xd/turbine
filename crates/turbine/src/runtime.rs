//! Deterministic execution model and runtime runner for Turbine nodes.
//!
//! Provides loop execution, step-based spinning, rate limiting, and graceful shutdown
//! handling without requiring heavy background threads or asynchronous runtimes.

use crate::context::TurbineContext;
use crate::error::{RuntimeError, TurbineError};
use crate::node::TurbineNode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// Deterministic runtime executor for spinning Turbine nodes.
pub struct TurbineRuntime;

impl TurbineRuntime {
    /// Execute exactly one iteration of the node's main loop.
    pub fn spin_once<N: TurbineNode>(node: &mut N) -> Result<(), N::Error> {
        node.loop_item()
    }

    /// Execute a fixed number of main loop iterations with an optional rate limit.
    pub fn spin_steps<N: TurbineNode>(
        node: &mut N,
        steps: usize,
        loop_rate: Option<Duration>,
    ) -> Result<(), N::Error> {
        for _ in 0..steps {
            let start = Instant::now();
            node.loop_item()?;

            if let Some(rate) = loop_rate {
                let elapsed = start.elapsed();
                if elapsed < rate {
                    thread::sleep(rate - elapsed);
                }
            }
        }
        Ok(())
    }

    /// Call `on_startup`, then execute the node's main loop until the context
    /// receives a shutdown signal, then call `on_shutdown`.
    pub fn spin_until_shutdown<N: TurbineNode>(
        node: &mut N,
        context: &TurbineContext,
        loop_rate: Option<Duration>,
    ) -> Result<(), N::Error> {
        node.on_startup()?;
        while !context.is_shutdown() {
            let start = Instant::now();
            node.loop_item()?;

            if let Some(rate) = loop_rate {
                let elapsed = start.elapsed();
                if elapsed < rate {
                    thread::sleep(rate - elapsed);
                }
            }
        }

        node.on_shutdown()
    }

    /// Run two nodes deterministically step-by-step for a given number of steps.
    pub fn spin_dual_steps<N1, N2>(
        node1: &mut N1,
        node2: &mut N2,
        steps: usize,
        loop_rate: Option<Duration>,
    ) -> Result<(), TurbineError>
    where
        N1: TurbineNode,
        N2: TurbineNode,
        TurbineError: From<N1::Error> + From<N2::Error>,
    {
        for _ in 0..steps {
            let start = Instant::now();
            node1.loop_item().map_err(TurbineError::from)?;
            node2.loop_item().map_err(TurbineError::from)?;

            if let Some(rate) = loop_rate {
                let elapsed = start.elapsed();
                if elapsed < rate {
                    thread::sleep(rate - elapsed);
                }
            }
        }
        Ok(())
    }
}

/// Lifecycle state of a node managed by [`TurbineExecutor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NodeState {
    Created,
    SettingUp,
    Running,
    Faulted,
}

fn transition(node_name: &str, state: &mut NodeState, next: NodeState) {
    if *state != next {
        log::info!("Node {node_name} state transition: {state:?} -> {next:?}");
        *state = next;
    }
}

type NodeRunner = Box<dyn FnOnce(&AtomicBool, &NodeEnv) + Send>;

/// Resources the executor hands to the context of every node it builds.
#[derive(Clone, Default)]
struct NodeEnv {
    #[cfg(feature = "entitystore")]
    entity_store: Option<Arc<crate::entitystore::PersistentEntityStore>>,
}

impl NodeEnv {
    fn context(&self, name: &str) -> Result<TurbineContext, TurbineError> {
        let builder = TurbineContext::builder(name);
        #[cfg(feature = "entitystore")]
        let builder = match &self.entity_store {
            Some(store) => builder.entity_store(store.clone()),
            None => builder,
        };
        builder.build()
    }
}

/// Multi-node executor running every registered node in its own named thread.
///
/// Each node goes through `Created -> SettingUp -> Running`, and lands in `Faulted`
/// when `new`, `on_startup` or `loop_item` fails. A faulted node stays idle until shutdown.
/// A node thread ends when its context requests shutdown or the executor's
/// shutdown handle is set.
pub struct TurbineExecutor {
    nodes: Vec<(String, NodeRunner)>,
    shutdown: Arc<AtomicBool>,
    env: NodeEnv,
}

impl Default for TurbineExecutor {
    fn default() -> Self {
        Self::new()
    }
}

impl TurbineExecutor {
    /// Create an empty executor.
    pub fn new() -> Self {
        Self {
            nodes: Vec::new(),
            shutdown: Arc::new(AtomicBool::new(false)),
            env: NodeEnv::default(),
        }
    }

    /// Share an entity store with every node of this executor (feature
    /// `entitystore`); nodes get it with
    /// [`TurbineContext::entity_store`](crate::TurbineContext::entity_store).
    /// Open it with `gc_background_thread = false` and add a
    /// [`GcNode`](crate::entitystore::node::GcNode) to collect garbage on the
    /// executor's schedule.
    #[cfg(feature = "entitystore")]
    pub fn with_entity_store(
        mut self,
        store: Arc<crate::entitystore::PersistentEntityStore>,
    ) -> Self {
        self.env.entity_store = Some(store);
        self
    }

    /// Install a global logger with node thread names in every line.
    ///
    /// `RUST_LOG` overrides `level`. Does nothing if a logger is already installed.
    pub fn with_logger(self, level: log::LevelFilter) -> Self {
        if let Err(err) = simple_logger::SimpleLogger::new()
            .with_level(level)
            .with_threads(true)
            .env()
            .init()
        {
            log::warn!("Logger already initialized: {err}");
        }
        self
    }

    /// Flag that stops all node threads when set to `true`.
    pub fn shutdown_handle(&self) -> Arc<AtomicBool> {
        self.shutdown.clone()
    }

    /// Register node type `N` under `name`; it is constructed inside its own thread.
    pub fn add_node<N: TurbineNode + 'static>(
        &mut self,
        name: impl Into<String>,
        loop_rate: Option<Duration>,
    ) -> Result<(), TurbineError> {
        let name = name.into();
        if self.nodes.iter().any(|(existing, _)| *existing == name) {
            return Err(RuntimeError::NodeAlreadyExists(name).into());
        }

        log::info!("Adding node {name} ...");
        let node_name = name.clone();
        self.nodes.push((
            name,
            Box::new(move |stop, env| run_node::<N>(&node_name, loop_rate, stop, env)),
        ));
        Ok(())
    }

    /// Run all registered nodes and block until every node thread has finished.
    ///
    /// The nodes are consumed, and the executor drops its handle to the shared
    /// entity store (feature `entitystore`).
    pub fn spin(&mut self) -> Result<(), TurbineError> {
        if self.nodes.is_empty() {
            return Err(RuntimeError::NodesEmpty.into());
        }

        log::info!("Starting turbine loop ...");
        let stop = &*self.shutdown;
        // The executor gives up its shared resources with its nodes, so the
        // caller can close the entity store after `spin` returns.
        let env = &std::mem::take(&mut self.env);
        thread::scope(|scope| {
            for (name, run) in self.nodes.drain(..) {
                let spawned = thread::Builder::new()
                    .name(name.clone())
                    .spawn_scoped(scope, move || run(stop, env));
                if let Err(err) = spawned {
                    stop.store(true, Ordering::SeqCst);
                    return Err(RuntimeError::ExecutionFailed(format!(
                        "Failed to spawn node {name}: {err}"
                    ))
                    .into());
                }
            }
            Ok(())
        })
    }
}

fn run_node<N: TurbineNode>(
    name: &str,
    loop_rate: Option<Duration>,
    stop: &AtomicBool,
    env: &NodeEnv,
) {
    const REPORT_INTERVAL: Duration = Duration::from_secs(60);

    let mut state = NodeState::Created;
    let mut node: Option<(N, TurbineContext)> = None;
    let mut iterations: u64 = 0;
    let mut last_report = Instant::now();

    while !stop.load(Ordering::Relaxed) && !node.as_ref().is_some_and(|(_, ctx)| ctx.is_shutdown())
    {
        match state {
            NodeState::Created => transition(name, &mut state, NodeState::SettingUp),
            NodeState::SettingUp => {
                let setup = env
                    .context(name)
                    .map_err(|err| err.to_string())
                    .and_then(|ctx| {
                        N::new(ctx.clone())
                            .and_then(|mut n| n.on_startup().map(|()| n))
                            .map(|n| (n, ctx))
                            .map_err(|err| err.to_string())
                    });
                match setup {
                    Ok(created) => {
                        log::info!("Node {name} setup finished");
                        node = Some(created);
                        last_report = Instant::now();
                        transition(name, &mut state, NodeState::Running);
                    }
                    Err(err) => {
                        log::error!("Node {name} setup failed: {err}");
                        transition(name, &mut state, NodeState::Faulted);
                    }
                }
            }
            NodeState::Running => {
                let Some((n, _)) = node.as_mut() else {
                    unreachable!("Running state without a node");
                };
                let start = Instant::now();
                if let Err(err) = n.loop_item() {
                    log::error!("Node {name} loop failed: {err}");
                    transition(name, &mut state, NodeState::Faulted);
                    continue;
                }

                iterations += 1;
                if last_report.elapsed() >= REPORT_INTERVAL {
                    let per_sec = iterations as f64 / last_report.elapsed().as_secs_f64();
                    log::debug!("Node {name} frequency: {per_sec:.1} Hz");
                    iterations = 0;
                    last_report = Instant::now();
                }

                if let Some(rate) = loop_rate {
                    let elapsed = start.elapsed();
                    if elapsed < rate {
                        thread::sleep(rate - elapsed);
                    }
                }
            }
            NodeState::Faulted => thread::sleep(Duration::from_millis(200)),
        }
    }

    if let Some((mut n, _)) = node
        && let Err(err) = n.on_shutdown()
    {
        log::error!("Node {name} shutdown failed: {err}");
    }
    log::info!("Node {name} stopped");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ContextError;
    use std::sync::atomic::AtomicU64;

    static COUNTER_LOOPS: AtomicU64 = AtomicU64::new(0);

    struct CounterNode {
        context: TurbineContext,
    }

    impl TurbineNode for CounterNode {
        type Error = TurbineError;

        fn new(context: TurbineContext) -> Result<Self, Self::Error> {
            Ok(Self { context })
        }

        fn loop_item(&mut self) -> Result<(), Self::Error> {
            if COUNTER_LOOPS.fetch_add(1, Ordering::SeqCst) + 1 == 5 {
                self.context.request_shutdown();
            }
            Ok(())
        }
    }

    struct FailingNode;

    impl TurbineNode for FailingNode {
        type Error = TurbineError;

        fn new(_context: TurbineContext) -> Result<Self, Self::Error> {
            Err(ContextError::NodeInitFailed("boom".into()).into())
        }

        fn loop_item(&mut self) -> Result<(), Self::Error> {
            Ok(())
        }
    }

    static STARTUP_LOOPS: AtomicU64 = AtomicU64::new(0);

    struct StartupNode {
        context: TurbineContext,
        started: bool,
    }

    impl TurbineNode for StartupNode {
        type Error = TurbineError;

        fn new(context: TurbineContext) -> Result<Self, Self::Error> {
            Ok(Self {
                context,
                started: false,
            })
        }

        fn on_startup(&mut self) -> Result<(), Self::Error> {
            self.started = true;
            Ok(())
        }

        fn loop_item(&mut self) -> Result<(), Self::Error> {
            assert!(self.started, "loop_item before on_startup");
            STARTUP_LOOPS.fetch_add(1, Ordering::SeqCst);
            self.context.request_shutdown();
            Ok(())
        }
    }

    static FAILED_STARTUP_LOOPS: AtomicU64 = AtomicU64::new(0);

    struct FailingStartupNode;

    impl TurbineNode for FailingStartupNode {
        type Error = TurbineError;

        fn new(_context: TurbineContext) -> Result<Self, Self::Error> {
            Ok(Self)
        }

        fn on_startup(&mut self) -> Result<(), Self::Error> {
            Err(ContextError::NodeInitFailed("startup boom".into()).into())
        }

        fn loop_item(&mut self) -> Result<(), Self::Error> {
            FAILED_STARTUP_LOOPS.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    #[test]
    fn test_spin_until_shutdown_calls_on_startup() {
        let ctx = TurbineContext::builder("startup_spin").build().unwrap();
        let mut node = StartupNode::new(ctx.clone()).unwrap();
        TurbineRuntime::spin_until_shutdown(&mut node, &ctx, None).unwrap();
        assert!(node.started);
    }

    #[test]
    fn test_executor_on_startup() {
        let mut executor = TurbineExecutor::new();
        executor
            .add_node::<StartupNode>("exec_startup", None)
            .unwrap();
        executor
            .add_node::<FailingStartupNode>("exec_failing_startup", None)
            .unwrap();

        let stop = executor.shutdown_handle();
        let stopper = thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            stop.store(true, Ordering::SeqCst);
        });

        executor.spin().unwrap();
        stopper.join().unwrap();
        // Shared with `test_spin_until_shutdown_calls_on_startup`, which may run concurrently.
        assert!(STARTUP_LOOPS.load(Ordering::SeqCst) >= 1);
        assert_eq!(FAILED_STARTUP_LOOPS.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn test_executor_lifecycle() {
        let mut executor = TurbineExecutor::new();
        assert!(matches!(
            executor.spin(),
            Err(TurbineError::Runtime(RuntimeError::NodesEmpty))
        ));

        executor
            .add_node::<CounterNode>("exec_counter", None)
            .unwrap();
        executor
            .add_node::<FailingNode>("exec_failing", None)
            .unwrap();
        assert!(
            executor
                .add_node::<CounterNode>("exec_counter", None)
                .is_err()
        );

        // Faulted node idles until the executor-wide shutdown.
        let stop = executor.shutdown_handle();
        let stopper = thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            stop.store(true, Ordering::SeqCst);
        });

        executor.spin().unwrap();
        stopper.join().unwrap();
        assert_eq!(COUNTER_LOOPS.load(Ordering::SeqCst), 5);
    }
}
