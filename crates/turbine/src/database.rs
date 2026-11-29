//! SQLite database and ORM integration for Turbine nodes.
//!
//! Provides connection pooling, schema migrations, typed ORM operations,
//! and raw query execution using Diesel as the synchronous ORM for SQLite.

use crate::error::DatabaseError;
use diesel::connection::SimpleConnection;
use diesel::migration::MigrationSource;
use diesel::r2d2::{self, ConnectionManager, CustomizeConnection, Pool, PooledConnection};
use diesel_migrations::MigrationHarness;
use std::fmt::Debug;
use std::sync::Arc;
use std::time::Duration;

// Re-export common diesel macros and traits for convenience.
pub use diesel::RunQueryDsl;
pub use diesel::prelude::*;
pub use diesel::result::{Error as DieselError, QueryResult};
pub use diesel::sql_query;
pub use diesel::sqlite::{Sqlite, SqliteConnection};

/// Type alias for the pooled SQLite connection.
pub type SqlitePooledConnection = PooledConnection<ConnectionManager<SqliteConnection>>;

/// Configuration options for creating or connecting to a SQLite database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatabaseConfig {
    /// Connection string or path (e.g., `":memory:"`, `"file:memdb1?mode=memory&cache=shared"`, or `"app.db"`).
    pub url: String,
    /// Maximum number of connections in the pool.
    pub max_connections: u32,
    /// Minimum idle connections to maintain.
    pub min_idle_connections: Option<u32>,
    /// Connection acquisition timeout.
    pub connection_timeout: Duration,
    /// Whether to enable foreign keys pragma.
    pub enable_foreign_keys: bool,
    /// Whether to enable Write-Ahead Logging (WAL) journal mode.
    pub enable_wal: bool,
    /// Busy timeout in milliseconds for busy/locked database.
    pub busy_timeout: Option<Duration>,
}

impl Default for DatabaseConfig {
    fn default() -> Self {
        Self {
            url: ":memory:".to_string(),
            max_connections: 5,
            min_idle_connections: Some(1),
            connection_timeout: Duration::from_secs(10),
            enable_foreign_keys: true,
            enable_wal: true,
            busy_timeout: Some(Duration::from_secs(5)),
        }
    }
}

impl DatabaseConfig {
    /// Create a configuration with the given database URL / path.
    pub fn new<U: Into<String>>(url: U) -> Self {
        Self {
            url: url.into(),
            ..Default::default()
        }
    }

    /// Create an in-memory SQLite database configuration.
    pub fn in_memory() -> Self {
        Self::new(":memory:")
    }

    /// Create a shared in-memory SQLite database configuration.
    ///
    /// Useful when multiple pooled connections or threads need to access the same in-memory DB.
    pub fn in_memory_shared<N: AsRef<str>>(name: N) -> Self {
        Self::new(format!("file:{}?mode=memory&cache=shared", name.as_ref()))
    }

    /// Create a file-backed SQLite database configuration.
    pub fn file<P: AsRef<str>>(path: P) -> Self {
        Self::new(path.as_ref())
    }

    /// Set maximum connections in the pool.
    pub fn max_connections(mut self, max: u32) -> Self {
        self.max_connections = max.max(1);
        self
    }

    /// Set minimum idle connections in the pool.
    pub fn min_idle(mut self, min: Option<u32>) -> Self {
        self.min_idle_connections = min;
        self
    }

    /// Set connection timeout.
    pub fn connection_timeout(mut self, timeout: Duration) -> Self {
        self.connection_timeout = timeout;
        self
    }

    /// Enable or disable foreign keys enforcement.
    pub fn foreign_keys(mut self, enable: bool) -> Self {
        self.enable_foreign_keys = enable;
        self
    }

    /// Enable or disable WAL journal mode.
    pub fn wal(mut self, enable: bool) -> Self {
        self.enable_wal = enable;
        self
    }

    /// Set busy timeout.
    pub fn busy_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.busy_timeout = timeout;
        self
    }
}

#[derive(Debug)]
struct SqliteCustomizer {
    enable_foreign_keys: bool,
    enable_wal: bool,
    busy_timeout: Option<Duration>,
    is_memory: bool,
}

impl CustomizeConnection<SqliteConnection, r2d2::Error> for SqliteCustomizer {
    fn on_acquire(&self, conn: &mut SqliteConnection) -> Result<(), r2d2::Error> {
        if self.enable_foreign_keys {
            conn.batch_execute("PRAGMA foreign_keys = ON;")
                .map_err(r2d2::Error::QueryError)?;
        }

        if let Some(timeout) = self.busy_timeout {
            let millis = timeout.as_millis();
            let pragma = format!("PRAGMA busy_timeout = {millis};");
            conn.batch_execute(&pragma)
                .map_err(r2d2::Error::QueryError)?;
        }

        // WAL mode is only applicable for disk-based databases
        if self.enable_wal && !self.is_memory {
            let _ = conn.batch_execute("PRAGMA journal_mode = WAL;");
        }

        Ok(())
    }
}

/// A handle to a pooled SQLite database managed by the Turbine framework.
#[derive(Clone)]
pub struct Database {
    name: String,
    pool: Arc<Pool<ConnectionManager<SqliteConnection>>>,
    config: DatabaseConfig,
}

impl Database {
    /// Initialize a new Database instance from configuration.
    pub(crate) fn new(name: String, config: DatabaseConfig) -> Result<Self, DatabaseError> {
        let is_memory = config.url == ":memory:" || config.url.contains("mode=memory");

        let manager = ConnectionManager::<SqliteConnection>::new(&config.url);
        let customizer = SqliteCustomizer {
            enable_foreign_keys: config.enable_foreign_keys,
            enable_wal: config.enable_wal,
            busy_timeout: config.busy_timeout,
            is_memory,
        };

        let mut builder = Pool::builder()
            .max_size(config.max_connections)
            .connection_timeout(config.connection_timeout)
            .connection_customizer(Box::new(customizer));

        if let Some(min_idle) = config.min_idle_connections {
            builder = builder.min_idle(Some(min_idle));
        }

        let pool =
            builder
                .build(manager)
                .map_err(|err| DatabaseError::PoolInitializationFailed {
                    database: name.clone(),
                    details: format!("{err:?}"),
                })?;

        Ok(Self {
            name,
            pool: Arc::new(pool),
            config,
        })
    }

    /// Return the logical name of this database.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Return the configuration for this database.
    pub fn config(&self) -> &DatabaseConfig {
        &self.config
    }

    /// Get a pooled connection to the database.
    pub fn get_connection(&self) -> Result<SqlitePooledConnection, DatabaseError> {
        self.pool
            .get()
            .map_err(|err| DatabaseError::ConnectionAcquisitionFailed {
                database: self.name.clone(),
                details: format!("{err:?}"),
            })
    }

    /// Execute a closure with a borrowed pooled database connection.
    pub fn with_connection<F, R>(&self, f: F) -> Result<R, DatabaseError>
    where
        F: FnOnce(&mut SqliteConnection) -> Result<R, diesel::result::Error>,
    {
        let mut conn = self.get_connection()?;
        f(&mut conn).map_err(|err| DatabaseError::QueryFailed {
            database: self.name.clone(),
            details: format!("{err:?}"),
        })
    }

    /// Execute operations within an atomic SQLite database transaction.
    pub fn transaction<F, R>(&self, f: F) -> Result<R, DatabaseError>
    where
        F: FnOnce(&mut SqliteConnection) -> Result<R, diesel::result::Error>,
    {
        let mut conn = self.get_connection()?;
        let conn_ref: &mut SqliteConnection = &mut conn;
        conn_ref
            .transaction(f)
            .map_err(|err| DatabaseError::TransactionFailed {
                database: self.name.clone(),
                details: format!("{err:?}"),
            })
    }

    /// Execute raw SQL statement(s) (such as table creations or batch inserts).
    pub fn batch_execute(&self, sql: &str) -> Result<(), DatabaseError> {
        let mut conn = self.get_connection()?;
        conn.batch_execute(sql)
            .map_err(|err| DatabaseError::QueryFailed {
                database: self.name.clone(),
                details: format!("{err:?}"),
            })
    }

    /// Execute a raw SQL statement returning number of affected rows.
    pub fn execute_raw(&self, sql: &str) -> Result<usize, DatabaseError> {
        let mut conn = self.get_connection()?;
        diesel::sql_query(sql)
            .execute(&mut *conn)
            .map_err(|err| DatabaseError::QueryFailed {
                database: self.name.clone(),
                details: format!("{err:?}"),
            })
    }

    /// Run Diesel schema migrations.
    pub fn run_migrations<M>(&self, migrations: M) -> Result<(), DatabaseError>
    where
        M: MigrationSource<Sqlite>,
    {
        let mut conn = self.get_connection()?;
        let conn_ref: &mut SqliteConnection = &mut conn;
        conn_ref.run_pending_migrations(migrations).map_err(|err| {
            DatabaseError::MigrationFailed {
                database: self.name.clone(),
                details: format!("{err:?}"),
            }
        })?;
        Ok(())
    }

    /// Access the underlying connection pool directly.
    pub fn pool(&self) -> &Pool<ConnectionManager<SqliteConnection>> {
        &self.pool
    }
}

impl Debug for Database {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Database")
            .field("name", &self.name)
            .field("config", &self.config)
            .finish()
    }
}
