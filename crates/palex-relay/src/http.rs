//! HTTP router, Bearer auth middleware, health endpoint, and lazy blob store handlers.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Path, Request, State};
use axum::http::header::{CONTENT_LENGTH, CONTENT_TYPE, ETAG};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, put};
use axum::{Json, Router};
use futures_util::StreamExt;
use palex_protocol::{MAX_BLOB_BYTES, MAX_RELAY_FILE_BYTES};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio_util::io::ReaderStream;

use crate::RelayState;
use crate::error::ApiError;
use crate::storage::{encode_hex_lower, is_valid_sha256_hex, now_unix_ms};
use crate::ws::ws_handler;

/// JSON response returned by unauthenticated `GET /health`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: String,
    pub version: String,
    pub latest_seq: u64,
    pub connected_devices: usize,
}

/// JSON response returned by `PUT /v1/blobs/{sha256}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobUploadResponse {
    pub sha256: String,
    pub byte_size: u64,
}

/// Builds the complete Axum router for the relay server.
pub(crate) fn build_router_from_state(state: Arc<RelayState>) -> Router {
    let blob_routes = Router::new()
        .route(
            "/blobs/{*sha256}",
            put(put_blob)
                .head(head_blob)
                .get(get_blob)
                .layer(DefaultBodyLimit::disable()),
        )
        .route(
            "/files/{*sha256}",
            put(put_file)
                .head(head_blob)
                .get(get_blob)
                .layer(DefaultBodyLimit::disable()),
        )
        .route("/ws", get(ws_handler))
        .fallback(v1_not_found)
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            require_bearer_auth,
        ));

    Router::new()
        .route("/health", get(health_handler))
        .nest("/v1", blob_routes)
        .with_state(state)
}

async fn require_bearer_auth(
    State(state): State<Arc<RelayState>>,
    request: Request,
    next: Next,
) -> Response {
    if !state.verifier.verify_headers(request.headers()) {
        return ApiError::unauthorized("missing or invalid bearer token").into_response();
    }
    next.run(request).await
}

async fn v1_not_found() -> ApiError {
    ApiError::not_found("endpoint not found")
}

async fn health_handler(
    State(state): State<Arc<RelayState>>,
) -> Result<Json<HealthResponse>, ApiError> {
    let store = Arc::clone(&state.store);
    let latest_seq = tokio::task::spawn_blocking(move || store.latest_seq())
        .await
        .map_err(|_| ApiError::internal("storage worker failed"))?
        .map_err(|err| {
            tracing::error!(error = %err, "health latest_seq query failed");
            ApiError::internal("failed to read relay status")
        })?;

    Ok(Json(HealthResponse {
        status: "ok".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        latest_seq,
        connected_devices: state.hub.connected_devices(),
    }))
}

async fn put_blob(
    State(state): State<Arc<RelayState>>,
    Path(sha256): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<BlobUploadResponse>, ApiError> {
    put_content_with_limit(state, sha256, headers, body, MAX_BLOB_BYTES).await
}

async fn put_file(
    State(state): State<Arc<RelayState>>,
    Path(sha256): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<BlobUploadResponse>, ApiError> {
    put_content_with_limit(state, sha256, headers, body, MAX_RELAY_FILE_BYTES).await
}

async fn put_content_with_limit(
    state: Arc<RelayState>,
    sha256: String,
    headers: HeaderMap,
    body: Body,
    protocol_cap_bytes: u64,
) -> Result<Json<BlobUploadResponse>, ApiError> {
    validate_digest_param(&sha256)?;

    let max_upload_bytes = protocol_cap_bytes.min(state.config.max_blob_bytes);

    if let Some(raw_len) = headers.get(CONTENT_LENGTH)
        && let Ok(len_str) = raw_len.to_str()
        && let Ok(declared_len) = len_str.trim().parse::<u64>()
        && declared_len > max_upload_bytes
    {
        return Err(ApiError::payload_too_large(format!(
            "blob exceeds maximum allowed size of {max_upload_bytes} bytes"
        )));
    }

    let mime = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "application/octet-stream".to_string());

    let tmp_path = state
        .store
        .next_temp_blob_path(&sha256)
        .map_err(|_| ApiError::bad_request("invalid_digest", "invalid blob digest"))?;
    let mut temp_guard = TempFileGuard::new(tmp_path.clone());

    let mut tmp_file = tokio::fs::File::create(&tmp_path).await.map_err(|err| {
        tracing::error!(error = %err, "failed to create temp blob file");
        ApiError::internal("failed to stage blob upload")
    })?;

    let mut hasher = Sha256::new();
    let mut total_bytes: u64 = 0;
    let mut stream = body.into_data_stream();
    let idle_timeout = state.config.upload_idle_timeout;
    let total_deadline = tokio::time::Instant::now() + state.config.upload_total_timeout;

    loop {
        let now = tokio::time::Instant::now();
        let remaining_total = total_deadline.saturating_duration_since(now);
        if remaining_total.is_zero() {
            return Err(ApiError::request_timeout(
                "upload exceeded maximum total duration",
            ));
        }
        let step_budget: Duration = idle_timeout.min(remaining_total);
        let next_chunk = match tokio::time::timeout(step_budget, stream.next()).await {
            Ok(Some(chunk_res)) => chunk_res,
            Ok(None) => break,
            Err(_) => {
                let msg = if remaining_total <= idle_timeout {
                    "upload exceeded maximum total duration"
                } else {
                    "upload stream timed out waiting for data"
                };
                return Err(ApiError::request_timeout(msg));
            }
        };

        let chunk = next_chunk.map_err(|_| {
            ApiError::bad_request("invalid_body", "failed to read upload request body")
        })?;
        let next_total = total_bytes.checked_add(chunk.len() as u64).ok_or_else(|| {
            ApiError::payload_too_large(format!(
                "blob exceeds maximum allowed size of {max_upload_bytes} bytes"
            ))
        })?;
        if next_total > max_upload_bytes {
            return Err(ApiError::payload_too_large(format!(
                "blob exceeds maximum allowed size of {max_upload_bytes} bytes"
            )));
        }

        hasher.update(&chunk);
        tmp_file.write_all(&chunk).await.map_err(|err| {
            tracing::error!(error = %err, "failed to write temp blob chunk");
            ApiError::internal("failed to write blob data")
        })?;
        total_bytes = next_total;
    }

    tmp_file.flush().await.map_err(|err| {
        tracing::error!(error = %err, "failed to flush temp blob file");
        ApiError::internal("failed to flush blob data")
    })?;
    drop(tmp_file);

    let actual_digest = encode_hex_lower(&hasher.finalize());
    if actual_digest != sha256 {
        return Err(ApiError::bad_request(
            "digest_mismatch",
            "uploaded blob sha256 does not match requested digest",
        ));
    }

    let store = Arc::clone(&state.store);
    let commit_digest = sha256.clone();
    let commit_tmp = tmp_path.clone();
    let meta = tokio::task::spawn_blocking(move || {
        store.commit_blob(&commit_digest, &commit_tmp, total_bytes, &mime, now_unix_ms())
    })
    .await
    .map_err(|_| ApiError::internal("storage worker failed"))?
    .map_err(|err| {
        tracing::error!(error = %err, "failed to commit uploaded blob");
        ApiError::internal("failed to commit blob")
    })?;

    temp_guard.disarm();

    Ok(Json(BlobUploadResponse {
        sha256: meta.sha256,
        byte_size: meta.byte_size,
    }))
}

async fn head_blob(
    State(state): State<Arc<RelayState>>,
    Path(sha256): Path<String>,
) -> Result<Response, ApiError> {
    validate_digest_param(&sha256)?;

    let store = Arc::clone(&state.store);
    let lookup_digest = sha256.clone();
    let meta = tokio::task::spawn_blocking(move || store.head_blob(&lookup_digest))
        .await
        .map_err(|_| ApiError::internal("storage worker failed"))?
        .map_err(|err| {
            tracing::error!(error = %err, "head_blob lookup failed");
            ApiError::internal("failed to inspect blob")
        })?;

    let Some(meta) = meta else {
        return Err(ApiError::not_found("blob not found"));
    };

    build_blob_response(StatusCode::OK, &meta.mime, meta.byte_size, &meta.sha256, Body::empty())
}

async fn get_blob(
    State(state): State<Arc<RelayState>>,
    Path(sha256): Path<String>,
) -> Result<Response, ApiError> {
    validate_digest_param(&sha256)?;

    let store = Arc::clone(&state.store);
    let lookup_digest = sha256.clone();
    let found = tokio::task::spawn_blocking(move || store.get_blob_for_read(&lookup_digest, now_unix_ms()))
        .await
        .map_err(|_| ApiError::internal("storage worker failed"))?
        .map_err(|err| {
            tracing::error!(error = %err, "get_blob lookup failed");
            ApiError::internal("failed to read blob metadata")
        })?;

    let Some((meta, path)) = found else {
        return Err(ApiError::not_found("blob not found"));
    };

    let file = match tokio::fs::File::open(&path).await {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(ApiError::not_found("blob not found"));
        }
        Err(err) => {
            tracing::error!(error = %err, "failed to open blob file for streaming");
            return Err(ApiError::internal("failed to read blob file"));
        }
    };

    let stream = ReaderStream::new(file);
    let body = Body::from_stream(stream);
    build_blob_response(StatusCode::OK, &meta.mime, meta.byte_size, &meta.sha256, body)
}

fn validate_digest_param(sha256: &str) -> Result<(), ApiError> {
    if !is_valid_sha256_hex(sha256) {
        return Err(ApiError::bad_request(
            "invalid_digest",
            "blob digest must be 64 lowercase ASCII hex characters",
        ));
    }
    Ok(())
}

fn build_blob_response(
    status: StatusCode,
    mime: &str,
    byte_size: u64,
    sha256: &str,
    body: Body,
) -> Result<Response, ApiError> {
    let content_type = HeaderValue::from_str(mime)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
    let content_length = HeaderValue::from_str(&byte_size.to_string())
        .map_err(|_| ApiError::internal("invalid content length header"))?;
    let etag = HeaderValue::from_str(&format!("\"{sha256}\""))
        .map_err(|_| ApiError::internal("invalid etag header"))?;

    let mut response = Response::new(body);
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, content_type);
    headers.insert(CONTENT_LENGTH, content_length);
    headers.insert(ETAG, etag);
    Ok(response)
}

/// Ensures partial upload temp files are deleted on error, abort, or disconnect.
struct TempFileGuard {
    path: Option<PathBuf>,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}
