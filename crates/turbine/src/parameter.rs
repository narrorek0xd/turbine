//! Configuration parameters for Turbine nodes.
//!
//! Provides typed parameter storage, validation, read-only protection, and query capabilities.

use crate::error::ParameterError;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

/// Supported types for node configuration parameters.
#[derive(Debug, Clone, PartialEq)]
pub enum ParameterValue {
    /// Boolean flag.
    Bool(bool),
    /// 64-bit signed integer.
    I64(i64),
    /// 64-bit floating point number.
    F64(f64),
    /// UTF-8 string.
    String(String),
    /// Raw byte buffer.
    Bytes(Vec<u8>),
    /// Array of 64-bit integers.
    I64Array(Vec<i64>),
    /// Array of 64-bit floating point numbers.
    F64Array(Vec<f64>),
    /// Array of UTF-8 strings.
    StringArray(Vec<String>),
}

impl ParameterValue {
    /// Returns the static name of the parameter type.
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Bool(_) => "bool",
            Self::I64(_) => "i64",
            Self::F64(_) => "f64",
            Self::String(_) => "string",
            Self::Bytes(_) => "bytes",
            Self::I64Array(_) => "i64_array",
            Self::F64Array(_) => "f64_array",
            Self::StringArray(_) => "string_array",
        }
    }

    /// Try to get value as `bool`.
    pub fn as_bool(&self) -> Result<bool, ParameterError> {
        match self {
            Self::Bool(val) => Ok(*val),
            other => Err(ParameterError::TypeMismatch {
                name: "value".to_string(),
                expected: "bool",
                actual: other.type_name(),
            }),
        }
    }

    /// Try to get value as `i64`.
    pub fn as_i64(&self) -> Result<i64, ParameterError> {
        match self {
            Self::I64(val) => Ok(*val),
            other => Err(ParameterError::TypeMismatch {
                name: "value".to_string(),
                expected: "i64",
                actual: other.type_name(),
            }),
        }
    }

    /// Try to get value as `f64`.
    pub fn as_f64(&self) -> Result<f64, ParameterError> {
        match self {
            Self::F64(val) => Ok(*val),
            other => Err(ParameterError::TypeMismatch {
                name: "value".to_string(),
                expected: "f64",
                actual: other.type_name(),
            }),
        }
    }

    /// Try to get value as string slice `&str`.
    pub fn as_str(&self) -> Result<&str, ParameterError> {
        match self {
            Self::String(val) => Ok(val.as_str()),
            other => Err(ParameterError::TypeMismatch {
                name: "value".to_string(),
                expected: "string",
                actual: other.type_name(),
            }),
        }
    }

    /// Try to get value as byte slice `&[u8]`.
    pub fn as_bytes(&self) -> Result<&[u8], ParameterError> {
        match self {
            Self::Bytes(val) => Ok(val.as_slice()),
            other => Err(ParameterError::TypeMismatch {
                name: "value".to_string(),
                expected: "bytes",
                actual: other.type_name(),
            }),
        }
    }

    /// Try to get value as integer slice `&[i64]`.
    pub fn as_i64_array(&self) -> Result<&[i64], ParameterError> {
        match self {
            Self::I64Array(val) => Ok(val.as_slice()),
            other => Err(ParameterError::TypeMismatch {
                name: "value".to_string(),
                expected: "i64_array",
                actual: other.type_name(),
            }),
        }
    }

    /// Try to get value as float slice `&[f64]`.
    pub fn as_f64_array(&self) -> Result<&[f64], ParameterError> {
        match self {
            Self::F64Array(val) => Ok(val.as_slice()),
            other => Err(ParameterError::TypeMismatch {
                name: "value".to_string(),
                expected: "f64_array",
                actual: other.type_name(),
            }),
        }
    }

    /// Try to get value as string array slice `&[String]`.
    pub fn as_string_array(&self) -> Result<&[String], ParameterError> {
        match self {
            Self::StringArray(val) => Ok(val.as_slice()),
            other => Err(ParameterError::TypeMismatch {
                name: "value".to_string(),
                expected: "string_array",
                actual: other.type_name(),
            }),
        }
    }
}

impl From<bool> for ParameterValue {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}

impl From<i64> for ParameterValue {
    fn from(v: i64) -> Self {
        Self::I64(v)
    }
}

impl From<i32> for ParameterValue {
    fn from(v: i32) -> Self {
        Self::I64(v as i64)
    }
}

impl From<u32> for ParameterValue {
    fn from(v: u32) -> Self {
        Self::I64(v as i64)
    }
}

impl From<f64> for ParameterValue {
    fn from(v: f64) -> Self {
        Self::F64(v)
    }
}

impl From<f32> for ParameterValue {
    fn from(v: f32) -> Self {
        Self::F64(v as f64)
    }
}

impl From<String> for ParameterValue {
    fn from(v: String) -> Self {
        Self::String(v)
    }
}

impl From<&str> for ParameterValue {
    fn from(v: &str) -> Self {
        Self::String(v.to_string())
    }
}

impl From<Vec<u8>> for ParameterValue {
    fn from(v: Vec<u8>) -> Self {
        Self::Bytes(v)
    }
}

impl From<Vec<i64>> for ParameterValue {
    fn from(v: Vec<i64>) -> Self {
        Self::I64Array(v)
    }
}

impl From<Vec<f64>> for ParameterValue {
    fn from(v: Vec<f64>) -> Self {
        Self::F64Array(v)
    }
}

impl From<Vec<String>> for ParameterValue {
    fn from(v: Vec<String>) -> Self {
        Self::StringArray(v)
    }
}

/// Type alias for parameter validation functions.
pub type ParameterValidator = Arc<dyn Fn(&ParameterValue) -> Result<(), String> + Send + Sync>;

/// Description and constraints of a configuration parameter.
#[derive(Clone)]
pub struct ParameterDescriptor {
    /// Name of the parameter.
    pub name: String,
    /// Description of the parameter.
    pub description: String,
    /// Whether the parameter is read-only after declaration.
    pub read_only: bool,
    /// Default parameter value.
    pub default_value: ParameterValue,
    /// Optional validator closure.
    pub validator: Option<ParameterValidator>,
}

impl std::fmt::Debug for ParameterDescriptor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ParameterDescriptor")
            .field("name", &self.name)
            .field("description", &self.description)
            .field("read_only", &self.read_only)
            .field("default_value", &self.default_value)
            .field("has_validator", &self.validator.is_some())
            .finish()
    }
}

impl ParameterDescriptor {
    /// Create a new parameter descriptor with a name and default value.
    pub fn new<N: Into<String>, V: Into<ParameterValue>>(name: N, default_value: V) -> Self {
        Self {
            name: name.into(),
            description: String::new(),
            read_only: false,
            default_value: default_value.into(),
            validator: None,
        }
    }

    /// Set parameter description.
    pub fn description<D: Into<String>>(mut self, description: D) -> Self {
        self.description = description.into();
        self
    }

    /// Mark parameter as read-only.
    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    /// Set a validator closure.
    pub fn validator<F>(mut self, validator: F) -> Self
    where
        F: Fn(&ParameterValue) -> Result<(), String> + Send + Sync + 'static,
    {
        self.validator = Some(Arc::new(validator));
        self
    }
}

/// Internal representation of a stored parameter.
#[derive(Debug)]
struct StoredParameter {
    descriptor: ParameterDescriptor,
    current_value: ParameterValue,
}

/// Thread-safe parameter store for a node.
#[derive(Debug, Default)]
pub struct ParameterStore {
    params: RwLock<HashMap<String, StoredParameter>>,
}

impl ParameterStore {
    /// Create an empty parameter store.
    pub fn new() -> Self {
        Self {
            params: RwLock::new(HashMap::new()),
        }
    }

    /// Declare a parameter with descriptor.
    pub fn declare(&self, descriptor: ParameterDescriptor) -> Result<(), ParameterError> {
        let name = descriptor.name.trim();
        if name.is_empty() {
            return Err(ParameterError::InvalidName(
                "Parameter name cannot be empty".to_string(),
            ));
        }

        if let Some(ref val_fn) = descriptor.validator
            && let Err(reason) = val_fn(&descriptor.default_value)
        {
            return Err(ParameterError::ValidationFailed {
                name: name.to_string(),
                reason,
            });
        }

        let mut lock = self.params.write().unwrap();
        if lock.contains_key(name) {
            return Err(ParameterError::AlreadyDeclared(name.to_string()));
        }

        let default_val = descriptor.default_value.clone();
        lock.insert(
            name.to_string(),
            StoredParameter {
                descriptor,
                current_value: default_val,
            },
        );
        Ok(())
    }

    /// Get current parameter value by name.
    pub fn get(&self, name: &str) -> Result<ParameterValue, ParameterError> {
        let lock = self.params.read().unwrap();
        match lock.get(name) {
            Some(stored) => Ok(stored.current_value.clone()),
            None => Err(ParameterError::NotFound(name.to_string())),
        }
    }

    /// Set parameter value by name, validating type, read-only status, and custom constraints.
    pub fn set<V: Into<ParameterValue>>(&self, name: &str, value: V) -> Result<(), ParameterError> {
        let val = value.into();
        let mut lock = self.params.write().unwrap();
        let stored = lock
            .get_mut(name)
            .ok_or_else(|| ParameterError::NotFound(name.to_string()))?;

        if stored.descriptor.read_only {
            return Err(ParameterError::ReadOnly(name.to_string()));
        }

        if stored.current_value.type_name() != val.type_name() {
            return Err(ParameterError::TypeMismatch {
                name: name.to_string(),
                expected: stored.current_value.type_name(),
                actual: val.type_name(),
            });
        }

        if let Some(ref validator) = stored.descriptor.validator
            && let Err(reason) = validator(&val)
        {
            return Err(ParameterError::ValidationFailed {
                name: name.to_string(),
                reason,
            });
        }

        stored.current_value = val;
        Ok(())
    }

    /// Check if a parameter has been declared.
    pub fn has(&self, name: &str) -> bool {
        let lock = self.params.read().unwrap();
        lock.contains_key(name)
    }

    /// List all declared parameter names.
    pub fn list(&self) -> Vec<String> {
        let lock = self.params.read().unwrap();
        lock.keys().cloned().collect()
    }
}
