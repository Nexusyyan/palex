//! Error types for Palex search providers, KV cache, and external plugin RPC.

use thiserror::Error;

/// Convenience result alias for plugin API operations.
pub type PluginResult<T> = Result<T, PluginError>;

/// Unified error type returned by providers, host context services, and RPC calls.
#[derive(Debug, Error)]
pub enum PluginError {
    /// Underlying filesystem or process I/O error.
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    /// JSON serialization or deserialization failure.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    /// SQLite KV cache database error.
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// HTTP transport or request failure.
    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),
    /// Search or execution cancelled before completion.
    #[error("operation cancelled")]
    Cancelled,
    /// Provider request exceeded its allowed timeout budget.
    #[error("operation timed out after {0}ms")]
    Timeout(u64),
    /// Invalid configuration, manifest, or user input.
    #[error("invalid input: {0}")]
    InvalidInput(String),
    /// Secret store access or validation error (never echoes secret material).
    #[error("secret error: {0}")]
    Secret(String),
    /// Clipboard interaction error.
    #[error("clipboard error: {0}")]
    Clipboard(String),
    /// External plugin NDJSON JSON-RPC protocol or process error.
    #[error("rpc error: {0}")]
    Rpc(String),
    /// Provider or backing service is currently unavailable.
    #[error("provider unavailable: {0}")]
    Unavailable(String),
    /// Provider action execution failure.
    #[error("execution failed: {0}")]
    Execution(String),
}
