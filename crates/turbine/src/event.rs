//! Event notifications and listeners over iceoryx event ports.
//!
//! Provides lightweight, non-blocking and timeout-aware event signaling inspired by ROS 2
//! events and backed entirely by Eclipse iceoryx event mechanisms.

use crate::error::EventError;
use iceoryx2::port::listener::Listener;
use iceoryx2::port::notifier::Notifier;
use iceoryx2::service::ipc;
use iceoryx2::service::port_factory::event::PortFactory;
use std::sync::Arc;
use std::time::Duration;

/// An event identifier used in event notifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EventId(pub usize);

impl EventId {
    /// Create a new event ID.
    pub const fn new(id: usize) -> Self {
        Self(id)
    }

    /// Default event ID when no custom identifier is specified.
    pub const DEFAULT: Self = Self(0);

    /// Get the numeric value of the event ID.
    pub const fn as_value(&self) -> usize {
        self.0
    }
}

impl From<usize> for EventId {
    fn from(v: usize) -> Self {
        Self(v)
    }
}

impl From<EventId> for usize {
    fn from(id: EventId) -> Self {
        id.0
    }
}

/// An event notifier that triggers event signals over iceoryx.
pub struct EventNotifier {
    name: String,
    notifier: Notifier<ipc::Service>,
    _factory: Arc<PortFactory<ipc::Service>>,
}

impl EventNotifier {
    pub(crate) fn new(
        name: String,
        notifier: Notifier<ipc::Service>,
        factory: Arc<PortFactory<ipc::Service>>,
    ) -> Self {
        Self {
            name,
            notifier,
            _factory: factory,
        }
    }

    /// Return the name of the event.
    pub fn event_name(&self) -> &str {
        &self.name
    }

    /// Emit a default event signal.
    pub fn notify(&self) -> Result<(), EventError> {
        self.notify_id(EventId::DEFAULT)
    }

    /// Emit an event signal with a specific event ID.
    pub fn notify_id(&self, id: EventId) -> Result<(), EventError> {
        let iox_id = iceoryx2::prelude::EventId::new(id.as_value());
        self.notifier
            .notify_with_custom_event_id(iox_id)
            .map_err(|err| EventError::NotifyFailed {
                event: self.name.clone(),
                details: format!("{err:?}"),
            })?;
        Ok(())
    }
}

/// An event listener that waits for event signals over iceoryx.
pub struct EventListener {
    name: String,
    listener: Listener<ipc::Service>,
    _factory: Arc<PortFactory<ipc::Service>>,
}

impl EventListener {
    pub(crate) fn new(
        name: String,
        listener: Listener<ipc::Service>,
        factory: Arc<PortFactory<ipc::Service>>,
    ) -> Self {
        Self {
            name,
            listener,
            _factory: factory,
        }
    }

    /// Return the name of the event.
    pub fn event_name(&self) -> &str {
        &self.name
    }

    /// Non-blocking check for any pending event signal.
    pub fn try_wait(&self) -> Result<Option<EventId>, EventError> {
        match self.listener.try_wait_one() {
            Ok(Some(iox_id)) => Ok(Some(EventId::new(iox_id.as_value()))),
            Ok(None) => Ok(None),
            Err(err) => Err(EventError::WaitFailed {
                event: self.name.clone(),
                details: format!("{err:?}"),
            }),
        }
    }

    /// Wait for an event signal with a bounded timeout.
    pub fn timed_wait(&self, timeout: Duration) -> Result<Option<EventId>, EventError> {
        match self.listener.timed_wait_one(timeout) {
            Ok(Some(iox_id)) => Ok(Some(EventId::new(iox_id.as_value()))),
            Ok(None) => Ok(None),
            Err(err) => Err(EventError::WaitFailed {
                event: self.name.clone(),
                details: format!("{err:?}"),
            }),
        }
    }
}
