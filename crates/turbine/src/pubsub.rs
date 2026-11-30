//! Publish/Subscribe messaging over Eclipse iceoryx.
//!
//! Provides zero-copy, strongly typed, bounded publish/subscribe communication.

use crate::error::PubSubError;
use crate::qos::Qos;
use iceoryx2::port::publisher::Publisher as IoxPublisher;
use iceoryx2::port::subscriber::Subscriber as IoxSubscriber;
use iceoryx2::prelude::{PlacementDefault, ZeroCopySend};
use iceoryx2::sample::Sample as IoxSample;
use iceoryx2::sample_mut::SampleMut as IoxSampleMut;
use iceoryx2::service::ipc;
use iceoryx2::service::port_factory::publish_subscribe::PortFactory;
use std::fmt::Debug;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

/// Represents a topic configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Topic {
    name: String,
    qos: Qos,
}

impl Topic {
    /// Create a new topic with default QoS.
    pub fn new<N: Into<String>>(name: N) -> Self {
        Self {
            name: name.into(),
            qos: Qos::default(),
        }
    }

    /// Set QoS policy for the topic.
    pub fn with_qos(mut self, qos: Qos) -> Self {
        self.qos = qos;
        self
    }

    /// Topic name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Topic QoS.
    pub fn qos(&self) -> &Qos {
        &self.qos
    }
}

/// A zero-copy mutable sample loaned directly from shared memory.
pub struct SampleMut<T: Debug + ZeroCopySend + ?Sized> {
    topic: String,
    inner: IoxSampleMut<ipc::Service, T, ()>,
}

impl<T: Debug + ZeroCopySend> Deref for SampleMut<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        self.inner.deref()
    }
}

impl<T: Debug + ZeroCopySend> DerefMut for SampleMut<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.inner.deref_mut()
    }
}

impl<T: Debug + ZeroCopySend> SampleMut<T> {
    /// Send the loaned sample to all active subscribers.
    pub fn send(self) -> Result<(), PubSubError> {
        self.inner
            .send()
            .map_err(|err| PubSubError::PublishFailed {
                topic: self.topic,
                details: format!("{err:?}"),
            })?;
        Ok(())
    }
}

/// A zero-copy received sample pointing to shared memory.
pub struct Sample<T: Debug + ZeroCopySend + ?Sized> {
    _topic: String,
    inner: IoxSample<ipc::Service, T, ()>,
}

impl<T: Debug + ZeroCopySend> Deref for Sample<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        self.inner.deref()
    }
}

impl<T: Debug + ZeroCopySend> Debug for SampleMut<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SampleMut")
            .field("topic", &self.topic)
            .field("payload", &self.deref())
            .finish()
    }
}

impl<T: Debug + ZeroCopySend> Debug for Sample<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sample")
            .field("topic", &self._topic)
            .field("payload", &self.deref())
            .finish()
    }
}

impl<T: Debug + ZeroCopySend> Sample<T> {
    /// Read the payload value by cloning/copying if desired.
    pub fn value(&self) -> &T {
        self.inner.deref()
    }
}

/// A strongly typed publisher sending messages over iceoryx.
pub struct Publisher<T: Debug + ZeroCopySend + 'static> {
    topic: String,
    publisher: IoxPublisher<ipc::Service, T, ()>,
    _factory: Arc<PortFactory<ipc::Service, T, ()>>,
}

impl<T: Debug + ZeroCopySend + 'static> Publisher<T> {
    pub(crate) fn new(
        topic: String,
        publisher: IoxPublisher<ipc::Service, T, ()>,
        factory: Arc<PortFactory<ipc::Service, T, ()>>,
    ) -> Self {
        Self {
            topic,
            publisher,
            _factory: factory,
        }
    }

    /// Return topic name.
    pub fn topic_name(&self) -> &str {
        &self.topic
    }

    /// Loan a zero-copy mutable sample directly from iceoryx shared memory.
    ///
    /// The payload is initialized in place through [`PlacementDefault`], so no
    /// temporary `T` is built on the stack. This keeps `loan()` safe for
    /// payloads of several megabytes, even on threads with small stacks.
    /// The `Default` bound is kept for API compatibility; `loan()` does not call it.
    pub fn loan(&self) -> Result<SampleMut<T>, PubSubError>
    where
        T: Default + PlacementDefault,
    {
        let mut uninit = self
            .publisher
            .loan_uninit()
            .map_err(|err| PubSubError::LoanFailed {
                topic: self.topic.clone(),
                details: format!("{err:?}"),
            })?;
        // SAFETY: `placement_default` initializes the whole `T` at the given address.
        // The pointer comes from a sample loaned exclusively to us, points to memory
        // sized and aligned for `T`, and that memory has not been initialized yet.
        let inner = unsafe {
            T::placement_default(uninit.payload_mut().as_mut_ptr());
            uninit.assume_init()
        };
        Ok(SampleMut {
            topic: self.topic.clone(),
            inner,
        })
    }

    /// Publish a message by copying into a newly loaned zero-copy sample.
    pub fn publish(&self, value: &T) -> Result<(), PubSubError>
    where
        T: Clone + Default + PlacementDefault,
    {
        let mut sample = self.loan()?;
        *sample = value.clone();
        sample.send()
    }

    /// Publish a message by moving value into loaned memory.
    pub fn publish_val(&self, value: T) -> Result<(), PubSubError>
    where
        T: Default + PlacementDefault,
    {
        let mut sample = self.loan()?;
        *sample = value;
        sample.send()
    }
}

/// A strongly typed subscriber receiving messages from iceoryx.
pub struct Subscriber<T: Debug + ZeroCopySend + 'static> {
    topic: String,
    subscriber: IoxSubscriber<ipc::Service, T, ()>,
    _factory: Arc<PortFactory<ipc::Service, T, ()>>,
}

impl<T: Debug + ZeroCopySend + 'static> Subscriber<T> {
    pub(crate) fn new(
        topic: String,
        subscriber: IoxSubscriber<ipc::Service, T, ()>,
        factory: Arc<PortFactory<ipc::Service, T, ()>>,
    ) -> Self {
        Self {
            topic,
            subscriber,
            _factory: factory,
        }
    }

    /// Return topic name.
    pub fn topic_name(&self) -> &str {
        &self.topic
    }

    /// Non-blocking check for received samples.
    ///
    /// Returns `Ok(Some(Sample<T>))` if a message is available, or `Ok(None)` if queue is empty.
    pub fn receive(&self) -> Result<Option<Sample<T>>, PubSubError> {
        match self.subscriber.receive() {
            Ok(Some(sample)) => Ok(Some(Sample {
                _topic: self.topic.clone(),
                inner: sample,
            })),
            Ok(None) => Ok(None),
            Err(err) => Err(PubSubError::ReceiveFailed {
                topic: self.topic.clone(),
                details: format!("{err:?}"),
            }),
        }
    }

    /// Non-blocking check whether any sample is waiting in the subscriber queue.
    pub fn has_samples(&self) -> Result<bool, PubSubError> {
        match self.subscriber.has_samples() {
            Ok(has) => Ok(has),
            Err(err) => Err(PubSubError::ReceiveFailed {
                topic: self.topic.clone(),
                details: format!("{err:?}"),
            }),
        }
    }
}
