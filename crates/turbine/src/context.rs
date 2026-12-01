//! Context and resource manager for Turbine nodes.
//!
//! The `TurbineContext` manages publishers, subscribers, services, clients,
//! configuration parameters, events, clock, and lifecycle state.

use crate::clock::Clock;
use crate::error::{ContextError, EventError, PubSubError, TurbineError};
use crate::event::{EventListener, EventNotifier};
use crate::parameter::{ParameterDescriptor, ParameterStore, ParameterValue};
use crate::pubsub::{Publisher, Subscriber};
use crate::qos::Qos;
use crate::service::{ServiceClient, ServiceMessage, ServiceServer};
use crate::slice::{SlicePublisher, SliceQos, SliceSubscriber};
use iceoryx2::node::{Node, NodeBuilder};
use iceoryx2::prelude::{NodeName, PlacementDefault, ServiceName, ZeroCopySend};
use iceoryx2::service::ipc;
use iceoryx2::service::port_factory::publish_subscribe::PortFactory;
use std::fmt::Debug;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

static INSTANCE_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Metadata identifying a Turbine node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeMetadata {
    /// Name of the node.
    pub name: String,
    /// Namespace prefix.
    pub namespace: String,
    /// Unique instance identifier within current process runtime.
    pub instance_id: u64,
}

struct TurbineContextInner {
    metadata: NodeMetadata,
    iox_node: Node<ipc::Service>,
    clock: Clock,
    parameters: ParameterStore,
    shutdown: AtomicBool,
    #[cfg(feature = "entitystore")]
    entity_store: Option<Arc<crate::entitystore::PersistentEntityStore>>,
}

/// The central context owning and managing node communication resources.
#[derive(Clone)]
pub struct TurbineContext {
    inner: Arc<TurbineContextInner>,
}

impl TurbineContext {
    /// Create a context with the given node name.
    pub fn new<N: Into<String>>(node_name: N) -> Result<Self, TurbineError> {
        TurbineContextBuilder::new(node_name).build()
    }

    /// Builder for custom context configuration.
    pub fn builder<N: Into<String>>(node_name: N) -> TurbineContextBuilder {
        TurbineContextBuilder::new(node_name)
    }

    /// Get metadata of this node.
    pub fn node_metadata(&self) -> &NodeMetadata {
        &self.inner.metadata
    }

    /// Get the node name.
    pub fn node_name(&self) -> &str {
        &self.inner.metadata.name
    }

    /// Get the node namespace.
    pub fn namespace(&self) -> &str {
        &self.inner.metadata.namespace
    }

    /// Access the monotonic clock.
    pub fn clock(&self) -> &Clock {
        &self.inner.clock
    }

    /// The entity store shared by the nodes of this process (feature
    /// `entitystore`): given with [`TurbineContextBuilder::entity_store`] or
    /// [`TurbineExecutor::with_entity_store`](crate::TurbineExecutor::with_entity_store).
    /// Returns [`ContextError::NoEntityStore`] if none was given.
    #[cfg(feature = "entitystore")]
    pub fn entity_store(
        &self,
    ) -> Result<Arc<crate::entitystore::PersistentEntityStore>, TurbineError> {
        self.inner
            .entity_store
            .clone()
            .ok_or_else(|| ContextError::NoEntityStore.into())
    }

    /// Check if context shutdown has been requested.
    pub fn is_shutdown(&self) -> bool {
        self.inner.shutdown.load(Ordering::Relaxed)
    }

    /// Request context shutdown.
    pub fn request_shutdown(&self) {
        self.inner.shutdown.store(true, Ordering::SeqCst);
    }

    /// Helper to construct a sanitized iceoryx service name.
    fn make_service_name(&self, resource_name: &str) -> Result<ServiceName, TurbineError> {
        let trimmed = resource_name.trim();
        if trimmed.is_empty() {
            return Err(TurbineError::Context(ContextError::InvalidNodeName(
                "Resource name cannot be empty".to_string(),
            )));
        }

        // Sanitize name for iceoryx service name (alphanumeric and underscores)
        let mut full_name = if self.inner.metadata.namespace.is_empty() {
            trimmed.to_string()
        } else {
            format!("{}_{}", self.inner.metadata.namespace, trimmed)
        };

        full_name = full_name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();

        // Strip consecutive underscores and leading/trailing underscores
        let sanitized = full_name.trim_matches('_');
        let valid_name = if sanitized.is_empty() {
            "default"
        } else {
            sanitized
        };

        ServiceName::new(valid_name)
            .map_err(|err| TurbineError::Context(ContextError::NodeInitFailed(format!("{err:?}"))))
    }

    /// Create a strongly typed Publisher over iceoryx with specified QoS.
    ///
    /// The `Default` bound is kept for compatibility only:
    /// [`Publisher::loan`] initializes samples in place through
    /// [`PlacementDefault`] and never calls `T::default()`. It may be dropped
    /// in a future minor version. For variable-length data see
    /// [`create_slice_publisher`](Self::create_slice_publisher).
    pub fn create_publisher<T>(
        &self,
        topic_name: &str,
        qos: Qos,
    ) -> Result<Publisher<T>, TurbineError>
    where
        T: Debug + Default + ZeroCopySend + PlacementDefault + 'static,
    {
        if self.is_shutdown() {
            return Err(ContextError::AlreadyShutdown.into());
        }

        let srv_name = self.make_service_name(topic_name)?;
        let service = self
            .inner
            .iox_node
            .service_builder(&srv_name)
            .publish_subscribe::<T>()
            .max_publishers(qos.max_publishers)
            .max_subscribers(qos.max_subscribers)
            .subscriber_max_buffer_size(qos.queue_capacity)
            .subscriber_max_borrowed_samples(qos.max_borrowed_samples)
            .open_or_create()
            .map_err(|err| PubSubError::ServiceCreationFailed {
                topic: topic_name.to_string(),
                details: format!("{err:?}"),
            })?;

        let factory = Arc::new(service);
        let publisher = factory.publisher_builder().create().map_err(|err| {
            PubSubError::PublisherCreationFailed {
                topic: topic_name.to_string(),
                details: format!("{err:?}"),
            }
        })?;

        Ok(Publisher::new(topic_name.to_string(), publisher, factory))
    }

    /// Create a strongly typed Subscriber over iceoryx with specified QoS.
    pub fn create_subscriber<T>(
        &self,
        topic_name: &str,
        qos: Qos,
    ) -> Result<Subscriber<T>, TurbineError>
    where
        T: Debug + Default + ZeroCopySend + PlacementDefault + 'static,
    {
        if self.is_shutdown() {
            return Err(ContextError::AlreadyShutdown.into());
        }

        let srv_name = self.make_service_name(topic_name)?;
        let service = self
            .inner
            .iox_node
            .service_builder(&srv_name)
            .publish_subscribe::<T>()
            .max_publishers(qos.max_publishers)
            .max_subscribers(qos.max_subscribers)
            .subscriber_max_buffer_size(qos.queue_capacity)
            .subscriber_max_borrowed_samples(qos.max_borrowed_samples)
            .open_or_create()
            .map_err(|err| PubSubError::ServiceCreationFailed {
                topic: topic_name.to_string(),
                details: format!("{err:?}"),
            })?;

        let factory = Arc::new(service);
        let subscriber = factory
            .subscriber_builder()
            .buffer_size(qos.queue_capacity)
            .create()
            .map_err(|err| PubSubError::SubscriberCreationFailed {
                topic: topic_name.to_string(),
                details: format!("{err:?}"),
            })?;

        Ok(Subscriber::new(topic_name.to_string(), subscriber, factory))
    }

    /// Open or create the iceoryx service for a slice topic `[T]` with header `H`.
    fn open_slice_service<T, H>(
        &self,
        topic_name: &str,
        qos: &SliceQos,
    ) -> Result<Arc<PortFactory<ipc::Service, [T], H>>, TurbineError>
    where
        T: Debug + Copy + Default + ZeroCopySend + 'static,
        H: Debug + Copy + Default + ZeroCopySend + 'static,
    {
        if self.is_shutdown() {
            return Err(ContextError::AlreadyShutdown.into());
        }

        let srv_name = self.make_service_name(topic_name)?;
        let service = self
            .inner
            .iox_node
            .service_builder(&srv_name)
            .publish_subscribe::<[T]>()
            .user_header::<H>()
            .max_publishers(qos.base.max_publishers)
            .max_subscribers(qos.base.max_subscribers)
            .subscriber_max_buffer_size(qos.base.queue_capacity)
            .subscriber_max_borrowed_samples(qos.base.max_borrowed_samples)
            .open_or_create()
            .map_err(|err| PubSubError::ServiceCreationFailed {
                topic: topic_name.to_string(),
                details: format!("{err:?}"),
            })?;
        Ok(Arc::new(service))
    }

    /// Create a publisher of variable-length slices `[T]` with a typed header `H`.
    ///
    /// Publisher and subscribers must agree on `T` and `H`; opening a topic
    /// with different types (or as a typed topic) fails with
    /// [`PubSubError::ServiceCreationFailed`]. `qos.initial_max_len` may differ
    /// between them: the publisher's value sets the limit.
    pub fn create_slice_publisher<T, H>(
        &self,
        topic_name: &str,
        qos: SliceQos,
    ) -> Result<SlicePublisher<T, H>, TurbineError>
    where
        T: Debug + Copy + Default + ZeroCopySend + 'static,
        H: Debug + Copy + Default + ZeroCopySend + 'static,
    {
        let factory = self.open_slice_service::<T, H>(topic_name, &qos)?;
        let publisher = factory
            .publisher_builder()
            .initial_max_slice_len(qos.initial_max_len)
            .allocation_strategy(qos.allocation.to_iceoryx())
            .max_loaned_samples(qos.max_loaned_samples)
            .create()
            .map_err(|err| PubSubError::PublisherCreationFailed {
                topic: topic_name.to_string(),
                details: format!("{err:?}"),
            })?;

        Ok(SlicePublisher::new(
            topic_name.to_string(),
            publisher,
            qos.allocation,
            factory,
        ))
    }

    /// Create a subscriber of variable-length slices `[T]` with a typed header `H`.
    pub fn create_slice_subscriber<T, H>(
        &self,
        topic_name: &str,
        qos: SliceQos,
    ) -> Result<SliceSubscriber<T, H>, TurbineError>
    where
        T: Debug + Copy + Default + ZeroCopySend + 'static,
        H: Debug + Copy + Default + ZeroCopySend + 'static,
    {
        let factory = self.open_slice_service::<T, H>(topic_name, &qos)?;
        let subscriber = factory
            .subscriber_builder()
            .buffer_size(qos.base.queue_capacity)
            .create()
            .map_err(|err| PubSubError::SubscriberCreationFailed {
                topic: topic_name.to_string(),
                details: format!("{err:?}"),
            })?;

        Ok(SliceSubscriber::new(
            topic_name.to_string(),
            subscriber,
            factory,
        ))
    }

    /// Create a Request/Response Service Server over iceoryx.
    pub fn create_service_server<Req, Res>(
        &self,
        service_name: &str,
        qos: Qos,
    ) -> Result<ServiceServer<Req, Res>, TurbineError>
    where
        Req: Debug + Copy + Default + PlacementDefault + ZeroCopySend + 'static,
        Res: Debug + Copy + Default + PlacementDefault + ZeroCopySend + 'static,
    {
        if self.is_shutdown() {
            return Err(ContextError::AlreadyShutdown.into());
        }

        let req_topic = format!("{}_req", service_name);
        let res_topic = format!("{}_res", service_name);

        let request_sub = self.create_subscriber::<ServiceMessage<Req>>(&req_topic, qos)?;
        let response_pub = self.create_publisher::<ServiceMessage<Res>>(&res_topic, qos)?;

        Ok(ServiceServer::new(
            service_name.to_string(),
            request_sub,
            response_pub,
        ))
    }

    /// Create a Request/Response Service Client over iceoryx.
    pub fn create_service_client<Req, Res>(
        &self,
        service_name: &str,
        qos: Qos,
    ) -> Result<ServiceClient<Req, Res>, TurbineError>
    where
        Req: Debug + Copy + Default + PlacementDefault + ZeroCopySend + 'static,
        Res: Debug + Copy + Default + PlacementDefault + ZeroCopySend + 'static,
    {
        if self.is_shutdown() {
            return Err(ContextError::AlreadyShutdown.into());
        }

        let req_topic = format!("{}_req", service_name);
        let res_topic = format!("{}_res", service_name);

        let request_pub = self.create_publisher::<ServiceMessage<Req>>(&req_topic, qos)?;
        let response_sub = self.create_subscriber::<ServiceMessage<Res>>(&res_topic, qos)?;
        let client_id = INSTANCE_COUNTER.fetch_add(1, Ordering::Relaxed);

        Ok(ServiceClient::new(
            service_name.to_string(),
            client_id,
            request_pub,
            response_sub,
        ))
    }

    /// Create an Event Notifier over iceoryx.
    pub fn create_event_notifier(&self, event_name: &str) -> Result<EventNotifier, TurbineError> {
        if self.is_shutdown() {
            return Err(ContextError::AlreadyShutdown.into());
        }

        let srv_name = self.make_service_name(event_name)?;
        let service = self
            .inner
            .iox_node
            .service_builder(&srv_name)
            .event()
            .open_or_create()
            .map_err(|err| EventError::NotifierCreationFailed {
                event: event_name.to_string(),
                details: format!("{err:?}"),
            })?;

        let factory = Arc::new(service);
        let notifier = factory.notifier_builder().create().map_err(|err| {
            EventError::NotifierCreationFailed {
                event: event_name.to_string(),
                details: format!("{err:?}"),
            }
        })?;

        Ok(EventNotifier::new(
            event_name.to_string(),
            notifier,
            factory,
        ))
    }

    /// Create an Event Listener over iceoryx.
    pub fn create_event_listener(&self, event_name: &str) -> Result<EventListener, TurbineError> {
        if self.is_shutdown() {
            return Err(ContextError::AlreadyShutdown.into());
        }

        let srv_name = self.make_service_name(event_name)?;
        let service = self
            .inner
            .iox_node
            .service_builder(&srv_name)
            .event()
            .open_or_create()
            .map_err(|err| EventError::ListenerCreationFailed {
                event: event_name.to_string(),
                details: format!("{err:?}"),
            })?;

        let factory = Arc::new(service);
        let listener = factory.listener_builder().create().map_err(|err| {
            EventError::ListenerCreationFailed {
                event: event_name.to_string(),
                details: format!("{err:?}"),
            }
        })?;

        Ok(EventListener::new(
            event_name.to_string(),
            listener,
            factory,
        ))
    }

    /// Open (or create) a [`PersistentEntityStore`](crate::entitystore::PersistentEntityStore)
    /// named `store_name` in the environment directory `path` (feature
    /// `entitystore`; Xodus' default name is `"persistentEntityStore"`).
    ///
    /// A directory can be opened only once per process: opening it again
    /// while the returned store is alive fails with
    /// [`Error::Locked`](crate::entitystore::Error::Locked). To share one
    /// store between nodes, open it once and pass the `Arc` to
    /// [`TurbineContextBuilder::entity_store`] or
    /// [`TurbineExecutor::with_entity_store`](crate::TurbineExecutor::with_entity_store).
    #[cfg(feature = "entitystore")]
    pub fn create_entity_store<P: AsRef<std::path::Path>>(
        &self,
        path: P,
        store_name: &str,
        config: crate::entitystore::EntityStoreConfig,
    ) -> Result<Arc<crate::entitystore::PersistentEntityStore>, TurbineError> {
        if self.is_shutdown() {
            return Err(ContextError::AlreadyShutdown.into());
        }

        let store = crate::entitystore::PersistentEntityStore::open(path, store_name, config)?;
        Ok(Arc::new(store))
    }

    /// Declare a configuration parameter.
    pub fn declare_parameter(&self, descriptor: ParameterDescriptor) -> Result<(), TurbineError> {
        self.inner
            .parameters
            .declare(descriptor)
            .map_err(TurbineError::Parameter)
    }

    /// Declare a parameter with a custom validator function.
    pub fn declare_parameter_with_validator<N, V, F>(
        &self,
        name: N,
        default: V,
        validator: F,
    ) -> Result<(), TurbineError>
    where
        N: Into<String>,
        V: Into<ParameterValue>,
        F: Fn(&ParameterValue) -> Result<(), String> + Send + Sync + 'static,
    {
        let descriptor = ParameterDescriptor::new(name, default).validator(validator);
        self.declare_parameter(descriptor)
    }

    /// Get current value of a parameter.
    pub fn get_parameter(&self, name: &str) -> Result<ParameterValue, TurbineError> {
        self.inner
            .parameters
            .get(name)
            .map_err(TurbineError::Parameter)
    }

    /// Set value of a declared parameter.
    pub fn set_parameter<V: Into<ParameterValue>>(
        &self,
        name: &str,
        value: V,
    ) -> Result<(), TurbineError> {
        self.inner
            .parameters
            .set(name, value)
            .map_err(TurbineError::Parameter)
    }

    /// Check if a parameter has been declared.
    pub fn has_parameter(&self, name: &str) -> bool {
        self.inner.parameters.has(name)
    }

    /// List all declared parameters.
    pub fn list_parameters(&self) -> Vec<String> {
        self.inner.parameters.list()
    }
}

/// Builder for creating and configuring a `TurbineContext`.
pub struct TurbineContextBuilder {
    node_name: String,
    namespace: String,
    #[cfg(feature = "entitystore")]
    entity_store: Option<Arc<crate::entitystore::PersistentEntityStore>>,
}

impl TurbineContextBuilder {
    /// Create a new builder with the given node name.
    pub fn new<N: Into<String>>(node_name: N) -> Self {
        Self {
            node_name: node_name.into(),
            namespace: String::new(),
            #[cfg(feature = "entitystore")]
            entity_store: None,
        }
    }

    /// Set the namespace prefix for the node.
    pub fn namespace<NS: Into<String>>(mut self, namespace: NS) -> Self {
        self.namespace = namespace.into();
        self
    }

    /// Give the node access to a shared entity store (feature `entitystore`).
    #[cfg(feature = "entitystore")]
    pub fn entity_store(mut self, store: Arc<crate::entitystore::PersistentEntityStore>) -> Self {
        self.entity_store = Some(store);
        self
    }

    /// Build and initialize the `TurbineContext`.
    pub fn build(self) -> Result<TurbineContext, TurbineError> {
        let trimmed_name = self.node_name.trim();
        if trimmed_name.is_empty() {
            return Err(TurbineError::Context(ContextError::InvalidNodeName(
                "Node name cannot be empty".to_string(),
            )));
        }

        let instance_id = INSTANCE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let iox_node_name = format!("{}_{}", trimmed_name, instance_id);
        let iox_name = NodeName::new(&iox_node_name).map_err(|err| {
            TurbineError::Context(ContextError::NodeInitFailed(format!("{err:?}")))
        })?;

        let iox_node = NodeBuilder::new()
            .name(&iox_name)
            .create::<ipc::Service>()
            .map_err(|err| {
                TurbineError::Context(ContextError::NodeInitFailed(format!("{err:?}")))
            })?;

        let metadata = NodeMetadata {
            name: trimmed_name.to_string(),
            namespace: self.namespace.trim().to_string(),
            instance_id,
        };

        let inner = TurbineContextInner {
            metadata,
            iox_node,
            clock: Clock::new(),
            parameters: ParameterStore::new(),
            shutdown: AtomicBool::new(false),
            #[cfg(feature = "entitystore")]
            entity_store: self.entity_store,
        };

        Ok(TurbineContext {
            inner: Arc::new(inner),
        })
    }
}
