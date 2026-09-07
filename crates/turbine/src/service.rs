//! Request/Response services (server and client) over Eclipse iceoryx.
//!
//! Implements strongly typed, correlation-aware, bounded request/response communication
//! similar to ROS 2 services, using deterministic iceoryx transport underneath.

use crate::error::ServiceError;
use crate::pubsub::{Publisher, Subscriber};
use iceoryx2::prelude::{PlacementDefault, ZeroCopySend};
use std::fmt::Debug;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// Internal message envelope carrying request/response payloads and routing metadata.
#[derive(Debug, Default, Clone, Copy, PartialEq, PlacementDefault, ZeroCopySend)]
#[repr(C)]
pub struct ServiceMessage<T: ZeroCopySend + PlacementDefault> {
    /// Unique identifier of the originating client.
    pub client_id: u64,
    /// Monotonic sequence number per client request.
    pub sequence_id: u64,
    /// Timestamp in nanoseconds when message was dispatched.
    pub timestamp_ns: u64,
    /// Request or response payload.
    pub payload: T,
}

/// Handle to an incoming request received by a service server.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RequestHandle<Req> {
    /// Client identifier.
    pub client_id: u64,
    /// Request sequence identifier.
    pub sequence_id: u64,
    /// Timestamp in nanoseconds.
    pub timestamp_ns: u64,
    /// Unpacked request payload.
    pub request: Req,
}

/// A request/response service server that receives requests and returns responses.
pub struct ServiceServer<Req, Res>
where
    Req: Debug + Copy + Default + PlacementDefault + ZeroCopySend + 'static,
    Res: Debug + Copy + Default + PlacementDefault + ZeroCopySend + 'static,
{
    service_name: String,
    request_sub: Subscriber<ServiceMessage<Req>>,
    response_pub: Publisher<ServiceMessage<Res>>,
}

impl<Req, Res> ServiceServer<Req, Res>
where
    Req: Debug + Copy + Default + PlacementDefault + ZeroCopySend + 'static,
    Res: Debug + Copy + Default + PlacementDefault + ZeroCopySend + 'static,
{
    pub(crate) fn new(
        service_name: String,
        request_sub: Subscriber<ServiceMessage<Req>>,
        response_pub: Publisher<ServiceMessage<Res>>,
    ) -> Self {
        Self {
            service_name,
            request_sub,
            response_pub,
        }
    }

    /// Return the service name.
    pub fn service_name(&self) -> &str {
        &self.service_name
    }

    /// Non-blocking check for an incoming request.
    pub fn receive_request(&self) -> Result<Option<RequestHandle<Req>>, ServiceError> {
        match self.request_sub.receive() {
            Ok(Some(sample)) => {
                let msg = *sample;
                Ok(Some(RequestHandle {
                    client_id: msg.client_id,
                    sequence_id: msg.sequence_id,
                    timestamp_ns: msg.timestamp_ns,
                    request: msg.payload,
                }))
            }
            Ok(None) => Ok(None),
            Err(err) => Err(ServiceError::ReceiveRequestFailed {
                service: self.service_name.clone(),
                details: format!("{err:?}"),
            }),
        }
    }

    /// Send a response back to the client that issued the request.
    pub fn send_response(
        &self,
        handle: &RequestHandle<Req>,
        response: Res,
    ) -> Result<(), ServiceError> {
        let msg = ServiceMessage {
            client_id: handle.client_id,
            sequence_id: handle.sequence_id,
            timestamp_ns: handle.timestamp_ns,
            payload: response,
        };

        self.response_pub
            .publish_val(msg)
            .map_err(|err| ServiceError::ResponseFailed {
                service: self.service_name.clone(),
                details: format!("{err:?}"),
            })
    }

    /// Process all pending requests using the provided handler closure.
    ///
    /// Returns the number of requests processed.
    pub fn handle_requests<F>(&self, mut handler: F) -> Result<usize, ServiceError>
    where
        F: FnMut(Req) -> Res,
    {
        let mut count = 0;
        while let Some(handle) = self.receive_request()? {
            let res = handler(handle.request);
            self.send_response(&handle, res)?;
            count += 1;
        }
        Ok(count)
    }
}

/// A request/response service client that sends requests and receives responses.
pub struct ServiceClient<Req, Res>
where
    Req: Debug + Copy + Default + PlacementDefault + ZeroCopySend + 'static,
    Res: Debug + Copy + Default + PlacementDefault + ZeroCopySend + 'static,
{
    service_name: String,
    client_id: u64,
    sequence_counter: AtomicU64,
    request_pub: Publisher<ServiceMessage<Req>>,
    response_sub: Subscriber<ServiceMessage<Res>>,
}

impl<Req, Res> ServiceClient<Req, Res>
where
    Req: Debug + Copy + Default + PlacementDefault + ZeroCopySend + 'static,
    Res: Debug + Copy + Default + PlacementDefault + ZeroCopySend + 'static,
{
    pub(crate) fn new(
        service_name: String,
        client_id: u64,
        request_pub: Publisher<ServiceMessage<Req>>,
        response_sub: Subscriber<ServiceMessage<Res>>,
    ) -> Self {
        Self {
            service_name,
            client_id,
            sequence_counter: AtomicU64::new(1),
            request_pub,
            response_sub,
        }
    }

    /// Return the service name.
    pub fn service_name(&self) -> &str {
        &self.service_name
    }

    /// Return the unique client identifier.
    pub fn client_id(&self) -> u64 {
        self.client_id
    }

    /// Send a request asynchronously/non-blocking and return the assigned sequence ID.
    pub fn send_request(&self, request: Req) -> Result<u64, ServiceError> {
        let seq = self.sequence_counter.fetch_add(1, Ordering::Relaxed);
        let msg = ServiceMessage {
            client_id: self.client_id,
            sequence_id: seq,
            timestamp_ns: 0,
            payload: request,
        };

        self.request_pub
            .publish_val(msg)
            .map_err(|err| ServiceError::RequestFailed {
                service: self.service_name.clone(),
                details: format!("{err:?}"),
            })?;

        Ok(seq)
    }

    /// Try to receive a response matching the given sequence ID without blocking.
    pub fn try_receive_response(&self, sequence_id: u64) -> Result<Option<Res>, ServiceError> {
        while let Some(sample) =
            self.response_sub
                .receive()
                .map_err(|err| ServiceError::ResponseFailed {
                    service: self.service_name.clone(),
                    details: format!("{err:?}"),
                })?
        {
            if sample.client_id == self.client_id && sample.sequence_id == sequence_id {
                return Ok(Some(sample.payload));
            }
        }
        Ok(None)
    }

    /// Send a request and wait synchronously for the response up to `timeout`.
    pub fn send_request_timeout(
        &self,
        request: Req,
        timeout: Duration,
    ) -> Result<Res, ServiceError> {
        let seq = self.send_request(request)?;
        let start = Instant::now();

        while start.elapsed() < timeout {
            if let Some(res) = self.try_receive_response(seq)? {
                return Ok(res);
            }
            thread::yield_now();
        }

        Err(ServiceError::Timeout(self.service_name.clone()))
    }
}
