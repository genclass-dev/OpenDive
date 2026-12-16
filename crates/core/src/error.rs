// The one error type shared by the core, the backends and the model providers.

use crate::types::PermissionKind;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("permission not granted: {0:?}")]
    Permission(PermissionKind),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("timed out: {0}")]
    Timeout(String),
    #[error("not supported here: {0}")]
    Unsupported(&'static str),
    #[error("os error: {0}")]
    Os(String),
    #[error("model error: {0}")]
    Model(String),
    #[error("blocked for safety: {0}")]
    Blocked(String),
    #[error("cancelled")]
    Cancelled,
}

pub type Result<T> = std::result::Result<T, Error>;
