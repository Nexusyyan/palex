//! Error types for the local clipboard engine.

use thiserror::Error;

/// Unified error type returned by `palex-clipboard` operations.
#[derive(Debug, Error)]
pub enum ClipboardError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("protocol validation error: {0}")]
    Protocol(#[from] palex_protocol::ProtocolError),

    #[error("image processing error: {0}")]
    Image(String),

    #[error("blob size {actual} bytes exceeds maximum allowed {limit} bytes")]
    BlobTooLarge { actual: u64, limit: u64 },

    #[error("invalid blob hash or path: {0}")]
    InvalidBlobReference(String),

    #[error("clipboard item not found: {0}")]
    NotFound(String),

    #[error("OS clipboard backend error: {0}")]
    Backend(String),

    #[error("unsupported clipboard item operation: {0}")]
    UnsupportedItem(String),

    #[error("internal synchronization lock poisoned")]
    LockPoisoned,
}

/// Result alias for `palex-clipboard`.
pub type ClipboardResult<T> = Result<T, ClipboardError>;
