//! Error types for the Palex WebSocket sync client and blob HTTP client.

use palex_protocol::ProtocolError;
use serde::Deserialize;
use thiserror::Error;

const MAX_ERROR_MESSAGE_LEN: usize = 256;

/// Errors returned by `palex-sync` configuration, blob HTTP operations, and sync handle calls.
#[derive(Debug, Error)]
pub enum SyncError {
    #[error("invalid sync configuration: {0}")]
    InvalidConfig(String),
    #[error("invalid sha256 digest: {0}")]
    InvalidDigest(String),
    #[error("blob sha256 mismatch (expected {expected}, got {actual})")]
    DigestMismatch { expected: String, actual: String },
    #[error("blob exceeds size limit ({actual} > {limit} bytes)")]
    BlobTooLarge { actual: u64, limit: u64 },
    #[error("blob not found: {sha256}")]
    BlobNotFound { sha256: String },
    #[error("relay authentication failed: {0}")]
    Unauthorized(String),
    #[error("protocol validation failed: {0}")]
    Protocol(#[from] ProtocolError),
    #[error("relay HTTP error ({status}): {message}")]
    HttpStatus { status: u16, message: String },
    #[error("HTTP transport error: {0}")]
    Http(String),
    #[error("WebSocket error: {0}")]
    WebSocket(String),
    #[error("serialization error: {0}")]
    Serialization(String),
    #[error("I/O error: {0}")]
    Io(String),
    #[error("failed to apply remote sync event: {0}")]
    Apply(String),
    #[error("sync client is shut down")]
    Shutdown,
}

#[derive(Debug, Deserialize)]
struct RelayErrorBody {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

/// Extracts a concise, sanitized error description from an optional HTTP error body.
pub(crate) fn extract_error_message(body: Option<&[u8]>, fallback: &str) -> String {
    let Some(bytes) = body else {
        return fallback.to_string();
    };
    if bytes.is_empty() {
        return fallback.to_string();
    }
    if let Ok(parsed) = serde_json::from_slice::<RelayErrorBody>(bytes) {
        let combined = match (parsed.code, parsed.message) {
            (Some(code), Some(msg)) if !code.trim().is_empty() && !msg.trim().is_empty() => {
                format!("{}: {}", code.trim(), msg.trim())
            }
            (_, Some(msg)) if !msg.trim().is_empty() => msg.trim().to_string(),
            (Some(code), _) if !code.trim().is_empty() => code.trim().to_string(),
            _ => fallback.to_string(),
        };
        return sanitize_error_text(&combined);
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            return sanitize_error_text(trimmed);
        }
    }
    fallback.to_string()
}

/// Sanitizes error strings so newlines and overly long bodies do not pollute logs or UI.
pub(crate) fn sanitize_error_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len().min(MAX_ERROR_MESSAGE_LEN));
    for ch in input.chars() {
        if out.len() >= MAX_ERROR_MESSAGE_LEN {
            break;
        }
        if ch == '\r' || ch == '\n' || ch == '\t' {
            out.push(' ');
        } else if !ch.is_control() {
            out.push(ch);
        }
    }
    let trimmed = out.trim();
    if trimmed.is_empty() {
        "unknown relay error".to_string()
    } else {
        trimmed.to_string()
    }
}
