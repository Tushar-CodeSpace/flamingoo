//! Typed error definitions for `flamingoo-core`.
//!
//! Secret values must never be embedded into error strings or `Display` output.

use thiserror::Error;

/// Canonical error enum returned by `flamingoo-core` services and repositories.
#[derive(Debug, Error)]
pub enum CoreError {
    #[error("validation error: {message}")]
    Validation {
        message: String,
        field: Option<String>,
    },

    #[error("cycle detected in job DAG: {}", cycle.join(" -> "))]
    CycleDetected { cycle: Vec<String> },

    #[error("invalid state transition from '{from}' to '{to}' for {entity}")]
    InvalidTransition {
        entity: &'static str,
        from: String,
        to: String,
    },

    #[error("not found: {0}")]
    NotFound(String),

    #[error("conflict: {0}")]
    Conflict(String),

    #[error("unauthorized: {0}")]
    Unauthorized(String),

    #[error("storage error: {0}")]
    Storage(String),

    #[error("crypto error: {0}")]
    Crypto(String),

    #[error("executor error: {0}")]
    Executor(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

impl CoreError {
    /// Constructs a validation error without a specific field path.
    pub fn validation(message: impl Into<String>) -> Self {
        Self::Validation {
            message: message.into(),
            field: None,
        }
    }

    /// Constructs a validation error tied to a YAML/API field path.
    pub fn validation_field(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Validation {
            message: message.into(),
            field: Some(field.into()),
        }
    }
}

impl From<sqlx::Error> for CoreError {
    fn from(err: sqlx::Error) -> Self {
        Self::Storage(err.to_string())
    }
}

impl From<serde_json::Error> for CoreError {
    fn from(err: serde_json::Error) -> Self {
        Self::Validation {
            message: format!("json serialization error: {err}"),
            field: None,
        }
    }
}
