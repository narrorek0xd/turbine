//! Quality of Service (QoS) policies and queue configuration.
//!
//! Turbine provides bounded, deterministic QoS profiles tailored for embedded Linux
//! environments. Unbounded queues are intentionally disallowed to prevent memory exhaustion
//! and unpredictable latency.

/// History policy for subscriber queues.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HistoryPolicy {
    /// Keep only the last `N` samples in the queue.
    KeepLast(usize),
    /// Keep all samples up to the buffer capacity.
    KeepAll,
}

impl Default for HistoryPolicy {
    fn default() -> Self {
        HistoryPolicy::KeepLast(10)
    }
}

/// Quality of Service configuration for Turbine topics and services.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Qos {
    /// Queue capacity (maximum number of samples buffered by a subscriber).
    pub queue_capacity: usize,
    /// History policy determining how many samples are stored upon subscription.
    pub history: HistoryPolicy,
    /// Maximum number of concurrent publishers allowed on the topic.
    pub max_publishers: usize,
    /// Maximum number of concurrent subscribers allowed on the topic.
    pub max_subscribers: usize,
    /// Maximum number of simultaneously loaned/borrowed samples per subscriber.
    pub max_borrowed_samples: usize,
}

impl Default for Qos {
    fn default() -> Self {
        Self {
            queue_capacity: 10,
            history: HistoryPolicy::KeepLast(10),
            max_publishers: 4,
            max_subscribers: 16,
            max_borrowed_samples: 4,
        }
    }
}

impl Qos {
    /// Create a new QoS configuration with the specified queue capacity.
    pub fn new(queue_capacity: usize) -> Self {
        let capacity = queue_capacity.max(1);
        Self {
            queue_capacity: capacity,
            history: HistoryPolicy::KeepLast(capacity),
            max_publishers: 4,
            max_subscribers: 16,
            max_borrowed_samples: 4,
        }
    }

    /// QoS profile optimized for high-frequency sensor streams (small buffer, low latency).
    pub fn sensor_data() -> Self {
        Self {
            queue_capacity: 2,
            history: HistoryPolicy::KeepLast(1),
            max_publishers: 2,
            max_subscribers: 8,
            max_borrowed_samples: 2,
        }
    }

    /// QoS profile for large payloads (camera frames, point clouds, maps).
    ///
    /// The consumer wants the newest sample, so the queue and the number of
    /// borrowed samples are kept minimal to limit shared memory. A single
    /// publisher owns the topic; a second publisher fails at creation.
    /// This is the default `base` of [`SliceQos::new`](crate::slice::SliceQos::new).
    pub fn large_payload() -> Self {
        Self {
            queue_capacity: 2,
            history: HistoryPolicy::KeepLast(1),
            max_publishers: 1,
            max_subscribers: 4,
            max_borrowed_samples: 2,
        }
    }

    /// QoS profile suitable for reliable request/response services.
    pub fn services_default() -> Self {
        Self {
            queue_capacity: 16,
            history: HistoryPolicy::KeepLast(16),
            max_publishers: 8,
            max_subscribers: 8,
            max_borrowed_samples: 8,
        }
    }

    /// QoS profile with reliable queue behavior and specific capacity.
    pub fn reliable(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            queue_capacity: cap,
            history: HistoryPolicy::KeepAll,
            max_publishers: 4,
            max_subscribers: 16,
            max_borrowed_samples: 4,
        }
    }

    /// Set queue capacity.
    pub fn queue_capacity(mut self, capacity: usize) -> Self {
        self.queue_capacity = capacity.max(1);
        self
    }

    /// Set history policy.
    pub fn history(mut self, history: HistoryPolicy) -> Self {
        self.history = history;
        self
    }

    /// Set maximum allowed publishers.
    pub fn max_publishers(mut self, max: usize) -> Self {
        self.max_publishers = max.max(1);
        self
    }

    /// Set maximum allowed subscribers.
    pub fn max_subscribers(mut self, max: usize) -> Self {
        self.max_subscribers = max.max(1);
        self
    }

    /// Set maximum number of borrowed samples per subscriber.
    pub fn max_borrowed_samples(mut self, max: usize) -> Self {
        self.max_borrowed_samples = max.max(1);
        self
    }
}
