//! Error types and error-handling utilities for the Turbine framework.

use thiserror::Error;

/// Top-level error type for the Turbine middleware framework.
#[derive(Debug, Error)]
pub enum TurbineError {
    /// Context-related error.
    #[error("Context error: {0}")]
    Context(#[from] ContextError),

    /// Publish/subscribe transport error.
    #[error("Publish/subscribe error: {0}")]
    PubSub(#[from] PubSubError),

    /// Request/response service error.
    #[error("Service error: {0}")]
    Service(#[from] ServiceError),

    /// Configuration parameter error.
    #[error("Parameter error: {0}")]
    Parameter(#[from] ParameterError),

    /// Event notification or listening error.
    #[error("Event error: {0}")]
    Event(#[from] EventError),

    /// Database or ORM error.
    #[error("Database error: {0}")]
    Database(#[from] DatabaseError),

    /// Runtime and execution error.
    #[error("Runtime error: {0}")]
    Runtime(#[from] RuntimeError),

    /// Xodus-compatible storage engine error (feature `xodus`).
    #[cfg(feature = "xodus")]
    #[error("Xodus error: {0}")]
    Xodus(#[from] crate::xodus::Error),

    /// Underlying iceoryx transport error.
    #[error("Iceoryx transport error: {0}")]
    Iceoryx(String),

    /// Custom user-defined error.
    #[error("Custom error: {0}")]
    Custom(String),
}

/// Errors related to context initialization and metadata.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ContextError {
    /// The node name is invalid.
    #[error("Invalid node name '{0}': must be non-empty and alphanumeric")]
    InvalidNodeName(String),

    /// The namespace is invalid.
    #[error("Invalid namespace '{0}'")]
    InvalidNamespace(String),

    /// The context has already been shut down.
    #[error("Context has been shut down")]
    AlreadyShutdown,

    /// Node initialization failed in iceoryx backend.
    #[error("Iceoryx node initialization failed: {0}")]
    NodeInitFailed(String),
}

/// Errors related to Publish/Subscribe operations.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum PubSubError {
    /// The topic name is invalid.
    #[error("Invalid topic name '{0}'")]
    InvalidTopicName(String),

    /// Creation of an iceoryx service failed.
    #[error("Failed to create or open iceoryx pub/sub service for topic '{topic}': {details}")]
    ServiceCreationFailed {
        /// The topic name.
        topic: String,
        /// Underlying error description.
        details: String,
    },

    /// Creation of an iceoryx publisher failed.
    #[error("Failed to create iceoryx publisher for topic '{topic}': {details}")]
    PublisherCreationFailed {
        /// The topic name.
        topic: String,
        /// Underlying error description.
        details: String,
    },

    /// Creation of an iceoryx subscriber failed.
    #[error("Failed to create iceoryx subscriber for topic '{topic}': {details}")]
    SubscriberCreationFailed {
        /// The topic name.
        topic: String,
        /// Underlying error description.
        details: String,
    },

    /// Loaning memory for a zero-copy sample failed (e.g. out of sample memory).
    #[error("Failed to loan zero-copy sample for topic '{topic}': {details}")]
    LoanFailed {
        /// The topic name.
        topic: String,
        /// Underlying error description.
        details: String,
    },

    /// Sending a message failed.
    #[error("Failed to send sample on topic '{topic}': {details}")]
    PublishFailed {
        /// The topic name.
        topic: String,
        /// Underlying error description.
        details: String,
    },

    /// Receiving a message failed.
    #[error("Failed to receive sample on topic '{topic}': {details}")]
    ReceiveFailed {
        /// The topic name.
        topic: String,
        /// Underlying error description.
        details: String,
    },

    /// The subscriber queue is empty.
    #[error("Subscriber queue is empty for topic '{0}'")]
    QueueEmpty(String),

    /// The subscriber queue is full and cannot accept more messages without dropping.
    #[error("Subscriber queue is full for topic '{0}'")]
    QueueFull(String),

    /// Publisher or subscriber is disconnected from the transport.
    #[error("PubSub endpoint disconnected for topic '{0}'")]
    Disconnected(String),
}

/// Errors related to request/response service operations.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ServiceError {
    /// The service name is invalid.
    #[error("Invalid service name '{0}'")]
    InvalidServiceName(String),

    /// The requested service server is unavailable or not responding.
    #[error("Service '{0}' is unavailable")]
    ServiceUnavailable(String),

    /// Creation of a service server failed.
    #[error("Failed to create service server for '{service}': {details}")]
    ServerCreationFailed {
        /// The service name.
        service: String,
        /// Underlying error description.
        details: String,
    },

    /// Creation of a service client failed.
    #[error("Failed to create service client for '{service}': {details}")]
    ClientCreationFailed {
        /// The service name.
        service: String,
        /// Underlying error description.
        details: String,
    },

    /// Service request timed out.
    #[error("Service request to '{0}' timed out")]
    Timeout(String),

    /// Sending the request failed.
    #[error("Failed to send request to service '{service}': {details}")]
    RequestFailed {
        /// The service name.
        service: String,
        /// Underlying error description.
        details: String,
    },

    /// Sending the response failed.
    #[error("Failed to send response from service '{service}': {details}")]
    ResponseFailed {
        /// The service name.
        service: String,
        /// Underlying error description.
        details: String,
    },

    /// Receiving the request failed.
    #[error("Failed to receive request on service '{service}': {details}")]
    ReceiveRequestFailed {
        /// The service name.
        service: String,
        /// Underlying error description.
        details: String,
    },

    /// Service queue is full.
    #[error("Service queue full for '{0}'")]
    QueueFull(String),

    /// Service client or server was shut down.
    #[error("Service '{0}' shut down")]
    Shutdown(String),
}

/// Errors related to node configuration parameters.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ParameterError {
    /// Parameter name is invalid.
    #[error("Invalid parameter name '{0}'")]
    InvalidName(String),

    /// Parameter has not been declared.
    #[error("Parameter '{0}' has not been declared")]
    NotFound(String),

    /// Parameter has already been declared.
    #[error("Parameter '{0}' is already declared")]
    AlreadyDeclared(String),

    /// Type mismatch when retrieving or setting parameter.
    #[error("Type mismatch for parameter '{name}': expected {expected}, got {actual}")]
    TypeMismatch {
        /// Name of the parameter.
        name: String,
        /// Expected type name.
        expected: &'static str,
        /// Actual type name.
        actual: &'static str,
    },

    /// Attempt to modify a read-only parameter.
    #[error("Parameter '{0}' is read-only")]
    ReadOnly(String),

    /// Parameter value validation failed.
    #[error("Validation failed for parameter '{name}': {reason}")]
    ValidationFailed {
        /// Name of the parameter.
        name: String,
        /// Reason for validation failure.
        reason: String,
    },
}

/// Errors related to event notifications and listening.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum EventError {
    /// Event name is invalid.
    #[error("Invalid event name '{0}'")]
    InvalidEventName(String),

    /// Notifier creation failed.
    #[error("Failed to create event notifier for '{event}': {details}")]
    NotifierCreationFailed {
        /// The event name.
        event: String,
        /// Underlying error description.
        details: String,
    },

    /// Listener creation failed.
    #[error("Failed to create event listener for '{event}': {details}")]
    ListenerCreationFailed {
        /// The event name.
        event: String,
        /// Underlying error description.
        details: String,
    },

    /// Event notification failed.
    #[error("Failed to notify event '{event}': {details}")]
    NotifyFailed {
        /// The event name.
        event: String,
        /// Underlying error description.
        details: String,
    },

    /// Waiting for event failed.
    #[error("Failed to wait for event '{event}': {details}")]
    WaitFailed {
        /// The event name.
        event: String,
        /// Underlying error description.
        details: String,
    },

    /// Timed wait expired without receiving event.
    #[error("Waiting for event '{0}' timed out")]
    Timeout(String),

    /// Event subsystem shut down.
    #[error("Event subsystem shut down for '{0}'")]
    Shutdown(String),
}

/// Errors related to database operations and ORM management.
#[derive(Debug, Error)]
pub enum DatabaseError {
    /// Invalid database name.
    #[error("Invalid database name '{0}'")]
    InvalidDatabaseName(String),

    /// Invalid database path or URL.
    #[error("Invalid database path or URL '{0}'")]
    InvalidDatabasePath(String),

    /// Creation of database connection pool failed.
    #[error("Failed to initialize database connection pool for '{database}': {details}")]
    PoolInitializationFailed {
        /// Database name.
        database: String,
        /// Underlying error description.
        details: String,
    },

    /// Acquisition of connection from pool failed.
    #[error("Failed to acquire connection from pool for database '{database}': {details}")]
    ConnectionAcquisitionFailed {
        /// Database name.
        database: String,
        /// Underlying error description.
        details: String,
    },

    /// Database query or ORM operation failed.
    #[error("Database query failed for '{database}': {details}")]
    QueryFailed {
        /// Database name.
        database: String,
        /// Underlying error description.
        details: String,
    },

    /// Database transaction failed or was aborted.
    #[error("Database transaction failed for '{database}': {details}")]
    TransactionFailed {
        /// Database name.
        database: String,
        /// Underlying error description.
        details: String,
    },

    /// Migration execution failed.
    #[error("Database migration failed for '{database}': {details}")]
    MigrationFailed {
        /// Database name.
        database: String,
        /// Underlying error description.
        details: String,
    },

    /// Database resource has been shut down.
    #[error("Database '{0}' has been shut down")]
    Shutdown(String),
}

/// Errors related to deterministic runtime execution.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum RuntimeError {
    /// The runtime received a shutdown signal.
    #[error("Runtime shutdown requested")]
    Shutdown,

    /// Execution loop encountered an error.
    #[error("Execution step failed: {0}")]
    ExecutionFailed(String),

    /// Execution step timed out.
    #[error("Execution step timed out after {0:?}")]
    Timeout(std::time::Duration),

    /// A node with the same name is already registered in the executor.
    #[error("Node '{0}' already exists")]
    NodeAlreadyExists(String),

    /// The executor has no nodes to run.
    #[error("No nodes registered")]
    NodesEmpty,
}
