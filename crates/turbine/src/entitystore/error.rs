//! Error type of the [`entitystore`](crate::entitystore) module.

use thiserror::Error;

/// Result alias used throughout [`turbine::entitystore`](crate::entitystore).
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Errors produced by the Xodus-compatible storage engine.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum Error {
    /// Underlying I/O failure.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// The on-disk data does not match the Xodus format (bad hash, truncated
    /// record, invalid encoding, ...).
    #[error("corrupted data: {0}")]
    Corrupted(String),

    /// The database uses a Xodus feature this implementation deliberately does
    /// not support (cipher, bitmap entity format, custom property types, ...).
    #[error("unsupported: {0}")]
    Unsupported(String),

    /// The environment directory is locked by another process (Java or Rust).
    #[error("environment is locked by another process: {0}")]
    Locked(String),

    /// A stored value has a different type than the one requested.
    #[error("type mismatch: expected {expected}, found {found}")]
    TypeMismatch {
        /// Requested type.
        expected: &'static str,
        /// Type found on disk.
        found: &'static str,
    },

    /// A requested store, entity or key does not exist.
    #[error("not found: {0}")]
    NotFound(String),

    /// Invalid argument or API misuse (e.g. opening a store with a
    /// configuration that contradicts the stored one).
    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    /// A modification was attempted in a read-only transaction or on a
    /// read-only environment (Java: `ReadonlyTransactionException`).
    #[error("read-only: {0}")]
    ReadOnly(String),
}
