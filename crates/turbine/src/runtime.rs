//! Deterministic execution model and runtime runner for Turbine nodes.
//!
//! Provides loop execution, step-based spinning, rate limiting, and graceful shutdown
//! handling without requiring heavy background threads or asynchronous runtimes.

use crate::context::TurbineContext;
use crate::error::TurbineError;
use crate::node::TurbineNode;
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

    /// Continuously execute the node's main loop until the context receives a shutdown signal.
    pub fn spin_until_shutdown<N: TurbineNode>(
        node: &mut N,
        context: &TurbineContext,
        loop_rate: Option<Duration>,
    ) -> Result<(), N::Error> {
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
