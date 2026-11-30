//! Publish/Subscribe for variable-length payloads (`[T]`) with a typed user header.
//!
//! Use this for large data whose size changes from sample to sample: camera
//! frames, point clouds, maps, audio. Each sample carries a small typed header
//! `H` (e.g. frame metadata) next to a slice `[T]` whose length is chosen per
//! sample, so a 360p frame does not occupy the space of a 1080p one.
//!
//! The sending paths never build the payload on the stack:
//!
//! * [`SlicePublisher::publish_slice`] and [`SlicePublisher::publish_slice_parts`]
//!   copy the data straight into shared memory (one copy, no memset).
//! * [`SlicePublisher::loan_slice`] hands out a zero-initialized slice to fill in place.
//!
//! See the crate README ("Large payloads / slices") for how to size the shared
//! memory segment.

use crate::error::PubSubError;
use crate::qos::Qos;
use iceoryx2::port::publisher::Publisher as IoxPublisher;
use iceoryx2::port::subscriber::Subscriber as IoxSubscriber;
use iceoryx2::prelude::{AllocationStrategy, ZeroCopySend};
use iceoryx2::sample::Sample as IoxSample;
use iceoryx2::sample_mut::SampleMut as IoxSampleMut;
use iceoryx2::sample_mut_uninit::SampleMutUninit as IoxSampleMutUninit;
use iceoryx2::service::ipc;
use iceoryx2::service::port_factory::publish_subscribe::PortFactory;
use std::cell::Cell;
use std::fmt::Debug;
use std::mem::MaybeUninit;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

/// Growth strategy of the shared memory segment that holds the slices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SliceAllocation {
    /// The segment has a fixed size given by `initial_max_len`. A larger slice
    /// fails with [`PubSubError::SliceTooLarge`]. Deterministic; the default for embedded use.
    #[default]
    Static,
    /// The segment grows to exactly the size needed (reallocates on growth).
    BestFit,
    /// The segment grows to the next power of two (fewer reallocations, more memory).
    PowerOfTwo,
}

impl SliceAllocation {
    pub(crate) fn to_iceoryx(self) -> AllocationStrategy {
        match self {
            SliceAllocation::Static => AllocationStrategy::Static,
            SliceAllocation::BestFit => AllocationStrategy::BestFit,
            SliceAllocation::PowerOfTwo => AllocationStrategy::PowerOfTwo,
        }
    }
}

/// QoS for topics that carry slices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SliceQos {
    /// Queue, publisher/subscriber limits and borrowed samples, as for typed topics.
    pub base: Qos,
    /// Maximum number of `T` elements in one slice. With
    /// [`SliceAllocation::Static`] this is a hard limit.
    pub initial_max_len: usize,
    /// How the segment grows past `initial_max_len`.
    pub allocation: SliceAllocation,
    /// How many samples the publisher may have loaned at the same time.
    pub max_loaned_samples: usize,
}

impl SliceQos {
    /// QoS for slices of up to `initial_max_len` elements, with
    /// [`Qos::large_payload`] as base, [`SliceAllocation::Static`] and
    /// `max_loaned_samples = 2`.
    pub fn new(initial_max_len: usize) -> Self {
        Self {
            base: Qos::large_payload(),
            initial_max_len: initial_max_len.max(1),
            allocation: SliceAllocation::Static,
            max_loaned_samples: 2,
        }
    }

    /// Replace the base QoS.
    pub fn base(mut self, qos: Qos) -> Self {
        self.base = qos;
        self
    }

    /// Set the segment growth strategy.
    pub fn allocation(mut self, allocation: SliceAllocation) -> Self {
        self.allocation = allocation;
        self
    }

    /// Set how many samples the publisher may have loaned at once.
    pub fn max_loaned_samples(mut self, n: usize) -> Self {
        self.max_loaned_samples = n.max(1);
        self
    }
}

/// A slice publisher: sends a typed header `H` plus a variable-length `[T]`.
///
/// `T` and `H` must be `Copy`, which rules out types with `Drop` or owning
/// pointers. `ZeroCopySend` enforces the same; the extra bound gives a clearer
/// compile error.
pub struct SlicePublisher<T, H>
where
    T: Debug + Copy + Default + ZeroCopySend + 'static,
    H: Debug + Copy + Default + ZeroCopySend + 'static,
{
    topic: String,
    publisher: IoxPublisher<ipc::Service, [T], H>,
    allocation: SliceAllocation,
    /// Largest slice length the segment is known to hold. Starts at
    /// `initial_max_len`; grows with dynamic allocation strategies.
    max_len: Cell<usize>,
    _factory: Arc<PortFactory<ipc::Service, [T], H>>,
}

impl<T, H> SlicePublisher<T, H>
where
    T: Debug + Copy + Default + ZeroCopySend + 'static,
    H: Debug + Copy + Default + ZeroCopySend + 'static,
{
    pub(crate) fn new(
        topic: String,
        publisher: IoxPublisher<ipc::Service, [T], H>,
        allocation: SliceAllocation,
        factory: Arc<PortFactory<ipc::Service, [T], H>>,
    ) -> Self {
        let max_len = Cell::new(publisher.initial_max_slice_len());
        Self {
            topic,
            publisher,
            allocation,
            max_len,
            _factory: factory,
        }
    }

    /// Return topic name.
    pub fn topic_name(&self) -> &str {
        &self.topic
    }

    /// Current slice length limit in elements.
    ///
    /// With [`SliceAllocation::Static`] this is `initial_max_len` and never
    /// changes. With a dynamic strategy it grows to the largest slice loaned so far.
    pub fn max_len(&self) -> usize {
        self.max_len.get()
    }

    /// Publish `header` and a copy of `data` (one copy into shared memory).
    pub fn publish_slice(&self, header: &H, data: &[T]) -> Result<(), PubSubError> {
        let mut sample = self.loan_uninit(data.len())?;
        *sample.user_header_mut() = *header;
        let sample = sample.write_from_slice(data);
        self.send(sample)
    }

    /// Publish `header` and the concatenation of `parts`, in order (one copy).
    ///
    /// For example the Y and UV planes of an NV12 frame. The slice length is
    /// the sum of the part lengths; empty parts are allowed.
    pub fn publish_slice_parts(&self, header: &H, parts: &[&[T]]) -> Result<(), PubSubError> {
        let len: usize = parts.iter().map(|p| p.len()).sum();
        let mut sample = self.loan_uninit(len)?;
        *sample.user_header_mut() = *header;

        let dst = sample.payload_mut();
        debug_assert_eq!(dst.len(), len);
        let mut off = 0;
        for part in parts {
            let end = off + part.len();
            dst[off..end].write_copy_of_slice(part);
            off = end;
        }
        debug_assert_eq!(off, len);

        // SAFETY: all `len` elements are initialized: the slice was loaned with
        // exactly `len` elements, the parts' lengths sum to `len`, and each part
        // was written in full at disjoint, consecutive offsets covering `0..len`.
        let sample = unsafe { sample.assume_init() };
        self.send(sample)
    }

    /// Loan a slice of `len` elements set to `T::default()`, to fill in place.
    ///
    /// Costs an extra memset compared to [`publish_slice`](Self::publish_slice);
    /// use it when the data cannot be given as `&[T]`. The header starts as `H::default()`.
    pub fn loan_slice(&self, len: usize) -> Result<SliceSampleMut<T, H>, PubSubError> {
        self.check_len(len)?;
        let inner = self
            .publisher
            .loan_slice(len)
            .map_err(|err| self.loan_error(err))?;
        self.note_len(len);
        Ok(SliceSampleMut {
            topic: self.topic.clone(),
            inner,
        })
    }

    fn check_len(&self, requested: usize) -> Result<(), PubSubError> {
        let max = self.max_len();
        if self.allocation == SliceAllocation::Static && requested > max {
            return Err(PubSubError::SliceTooLarge {
                topic: self.topic.clone(),
                requested,
                max,
            });
        }
        Ok(())
    }

    fn note_len(&self, len: usize) {
        if len > self.max_len.get() {
            self.max_len.set(len);
        }
    }

    fn loan_error(&self, err: impl Debug) -> PubSubError {
        PubSubError::LoanFailed {
            topic: self.topic.clone(),
            details: format!("{err:?}"),
        }
    }

    fn loan_uninit(
        &self,
        len: usize,
    ) -> Result<IoxSampleMutUninit<ipc::Service, [MaybeUninit<T>], H>, PubSubError> {
        self.check_len(len)?;
        let sample = self
            .publisher
            .loan_slice_uninit(len)
            .map_err(|err| self.loan_error(err))?;
        self.note_len(len);
        Ok(sample)
    }

    fn send(&self, sample: IoxSampleMut<ipc::Service, [T], H>) -> Result<(), PubSubError> {
        sample.send().map_err(|err| PubSubError::PublishFailed {
            topic: self.topic.clone(),
            details: format!("{err:?}"),
        })?;
        Ok(())
    }
}

/// A loaned, initialized slice sample to fill in place and [`send`](Self::send).
pub struct SliceSampleMut<T, H>
where
    T: Debug + Copy + Default + ZeroCopySend + 'static,
    H: Debug + Copy + Default + ZeroCopySend + 'static,
{
    topic: String,
    inner: IoxSampleMut<ipc::Service, [T], H>,
}

impl<T, H> SliceSampleMut<T, H>
where
    T: Debug + Copy + Default + ZeroCopySend + 'static,
    H: Debug + Copy + Default + ZeroCopySend + 'static,
{
    /// The user header.
    pub fn header(&self) -> &H {
        self.inner.user_header()
    }

    /// The user header, mutable.
    pub fn header_mut(&mut self) -> &mut H {
        self.inner.user_header_mut()
    }

    /// The payload slice.
    pub fn payload(&self) -> &[T] {
        self.inner.payload()
    }

    /// The payload slice, mutable.
    pub fn payload_mut(&mut self) -> &mut [T] {
        self.inner.payload_mut()
    }

    /// Send the sample to all subscribers.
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

impl<T, H> Deref for SliceSampleMut<T, H>
where
    T: Debug + Copy + Default + ZeroCopySend + 'static,
    H: Debug + Copy + Default + ZeroCopySend + 'static,
{
    type Target = [T];

    fn deref(&self) -> &[T] {
        self.payload()
    }
}

impl<T, H> DerefMut for SliceSampleMut<T, H>
where
    T: Debug + Copy + Default + ZeroCopySend + 'static,
    H: Debug + Copy + Default + ZeroCopySend + 'static,
{
    fn deref_mut(&mut self) -> &mut [T] {
        self.payload_mut()
    }
}

impl<T, H> Debug for SliceSampleMut<T, H>
where
    T: Debug + Copy + Default + ZeroCopySend + 'static,
    H: Debug + Copy + Default + ZeroCopySend + 'static,
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SliceSampleMut")
            .field("topic", &self.topic)
            .field("header", self.header())
            .field("len", &self.payload().len())
            .finish()
    }
}

/// A slice subscriber: receives a typed header `H` plus a variable-length `[T]`.
pub struct SliceSubscriber<T, H>
where
    T: Debug + Copy + Default + ZeroCopySend + 'static,
    H: Debug + Copy + Default + ZeroCopySend + 'static,
{
    topic: String,
    subscriber: IoxSubscriber<ipc::Service, [T], H>,
    _factory: Arc<PortFactory<ipc::Service, [T], H>>,
}

impl<T, H> SliceSubscriber<T, H>
where
    T: Debug + Copy + Default + ZeroCopySend + 'static,
    H: Debug + Copy + Default + ZeroCopySend + 'static,
{
    pub(crate) fn new(
        topic: String,
        subscriber: IoxSubscriber<ipc::Service, [T], H>,
        factory: Arc<PortFactory<ipc::Service, [T], H>>,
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

    /// Non-blocking receive. `Ok(None)` when the queue is empty.
    pub fn receive(&self) -> Result<Option<SliceSample<T, H>>, PubSubError> {
        self.subscriber
            .receive()
            .map(|sample| sample.map(|inner| SliceSample { inner }))
            .map_err(|err| PubSubError::ReceiveFailed {
                topic: self.topic.clone(),
                details: format!("{err:?}"),
            })
    }

    /// Non-blocking check whether a sample is waiting in the queue.
    pub fn has_samples(&self) -> Result<bool, PubSubError> {
        self.subscriber
            .has_samples()
            .map_err(|err| PubSubError::ReceiveFailed {
                topic: self.topic.clone(),
                details: format!("{err:?}"),
            })
    }
}

/// A received slice sample. Zero-copy, read-only; the shared memory is
/// released back to the publisher when it is dropped.
pub struct SliceSample<T, H>
where
    T: Debug + Copy + Default + ZeroCopySend + 'static,
    H: Debug + Copy + Default + ZeroCopySend + 'static,
{
    inner: IoxSample<ipc::Service, [T], H>,
}

impl<T, H> SliceSample<T, H>
where
    T: Debug + Copy + Default + ZeroCopySend + 'static,
    H: Debug + Copy + Default + ZeroCopySend + 'static,
{
    /// The user header.
    pub fn header(&self) -> &H {
        self.inner.user_header()
    }

    /// The payload slice.
    pub fn payload(&self) -> &[T] {
        self.inner.payload()
    }
}

impl<T, H> Deref for SliceSample<T, H>
where
    T: Debug + Copy + Default + ZeroCopySend + 'static,
    H: Debug + Copy + Default + ZeroCopySend + 'static,
{
    type Target = [T];

    fn deref(&self) -> &[T] {
        self.payload()
    }
}

impl<T, H> Debug for SliceSample<T, H>
where
    T: Debug + Copy + Default + ZeroCopySend + 'static,
    H: Debug + Copy + Default + ZeroCopySend + 'static,
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SliceSample")
            .field("header", self.header())
            .field("len", &self.payload().len())
            .finish()
    }
}
