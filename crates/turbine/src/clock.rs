//! Clock and time abstraction for predictable, deterministic execution.

use std::time::{Duration, Instant};

/// Representation of a timestamp with nanosecond resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Time {
    /// Seconds component.
    pub sec: u64,
    /// Subsecond nanoseconds component (0..999_999_999).
    pub nanosec: u32,
}

impl Time {
    /// Zero timestamp.
    pub const ZERO: Self = Self { sec: 0, nanosec: 0 };

    /// Create a timestamp from seconds and nanoseconds.
    pub fn new(sec: u64, nanosec: u32) -> Self {
        let extra_sec = (nanosec / 1_000_000_000) as u64;
        let rem_nano = nanosec % 1_000_000_000;
        Self {
            sec: sec + extra_sec,
            nanosec: rem_nano,
        }
    }

    /// Create a timestamp from nanoseconds.
    pub fn from_nanos(nanos: u128) -> Self {
        let sec = (nanos / 1_000_000_000) as u64;
        let nanosec = (nanos % 1_000_000_000) as u32;
        Self { sec, nanosec }
    }

    /// Convert timestamp to total nanoseconds as `u128`.
    pub fn as_nanos(&self) -> u128 {
        (self.sec as u128) * 1_000_000_000 + (self.nanosec as u128)
    }

    /// Convert to standard `Duration` since epoch/start.
    pub fn as_duration(&self) -> Duration {
        Duration::new(self.sec, self.nanosec)
    }

    /// Create from a standard `Duration`.
    pub fn from_duration(duration: Duration) -> Self {
        Self {
            sec: duration.as_secs(),
            nanosec: duration.subsec_nanos(),
        }
    }
}

/// Monotonic clock for nodes and execution loops.
#[derive(Debug, Clone)]
pub struct Clock {
    start_instant: Instant,
}

impl Default for Clock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock {
    /// Create a new monotonic clock initialized to current instant.
    pub fn new() -> Self {
        Self {
            start_instant: Instant::now(),
        }
    }

    /// Get current time relative to clock start.
    pub fn now(&self) -> Time {
        Time::from_duration(self.start_instant.elapsed())
    }

    /// Get elapsed duration since clock creation.
    pub fn elapsed(&self) -> Duration {
        self.start_instant.elapsed()
    }
}
