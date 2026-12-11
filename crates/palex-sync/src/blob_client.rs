//! Content-addressed lazy HTTP blob client and relay connection diagnostics.

use std::fmt;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use http::header::{AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE};
use http::{HeaderValue, StatusCode};
use palex_protocol::{MAX_BLOB_BYTES, MAX_RELAY_FILE_BYTES};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::io::ReaderStream;
use tokio_util::sync::CancellationToken;

use crate::config::{
    AUTH_PROBE_DIGEST, SyncConfig, encode_lower_hex, ensure_rustls_crypto_provider, sha256_hex,
    validate_sha256_hex,
};
use crate::error::{SyncError, extract_error_message};

/// Result of a content-addressed blob upload request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadResult {
    pub sha256: String,
    pub byte_size: u64,
    pub already_existed: bool,
}

/// Diagnostic result from `RelayBlobClient::test_connection`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionTestReport {
    pub status: String,
    pub version: String,
    pub latest_seq: u64,
    pub connected_devices: usize,
    pub latency_ms: u64,
}

#[derive(Debug, Deserialize)]
struct HealthResponse {
    status: String,
    version: String,
    latest_seq: u64,
    connected_devices: usize,
}

#[derive(Debug, Deserialize)]
struct BlobPutResponse {
    sha256: String,
    byte_size: u64,
}

const FILE_TRANSFER_HTTP_TIMEOUT: Duration = Duration::from_secs(300);
const FILE_STREAM_CHUNK_BYTES: usize = 256 * 1024;

/// Computes the lowercase 64-char SHA-256 hex digest and byte size of a local file using bounded disk streaming.
pub async fn hash_file_streaming(
    path: &Path,
    cancel: Option<&CancellationToken>,
) -> Result<(String, u64), SyncError> {
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|err| SyncError::Io(format!("failed to open file for hashing: {err}")))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; FILE_STREAM_CHUNK_BYTES];
    let mut total: u64 = 0;

    loop {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(SyncError::Shutdown);
        }
        let n = file
            .read(&mut buf)
            .await
            .map_err(|err| SyncError::Io(format!("failed to read file for hashing: {err}")))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total = total.saturating_add(n as u64);
    }

    Ok((encode_lower_hex(&hasher.finalize()), total))
}

/// Async HTTP client for `/health` diagnostics, `/v1/blobs/{sha256}`, and `/v1/files/{sha256}` transfers.
#[derive(Clone)]
pub struct RelayBlobClient {
    http: reqwest::Client,
    config: SyncConfig,
    auth_header: HeaderValue,
}

impl fmt::Debug for RelayBlobClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelayBlobClient")
            .field("config", &self.config)
            .finish()
    }
}

impl RelayBlobClient {
    /// Constructs a new rustls-backed HTTP blob client validated against `config`.
    pub fn new(config: &SyncConfig) -> Result<Self, SyncError> {
        ensure_rustls_crypto_provider();
        config.validate()?;
        let auth_header = config.authorization_header_value()?;

        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(config.connect_timeout_secs))
            .timeout(Duration::from_secs(config.http_timeout_secs))
            .user_agent(concat!("palex-sync/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|err| SyncError::Http(format!("failed to build HTTP client: {err}")))?;

        Ok(Self {
            http,
            config: config.clone(),
            auth_header,
        })
    }

    /// Checks whether the relay already stores `sha256` via `HEAD /v1/blobs/{sha256}`.
    pub async fn blob_exists(&self, sha256: &str) -> Result<bool, SyncError> {
        let url = self.config.blob_url(sha256)?;
        let resp = self
            .http
            .head(url)
            .header(AUTHORIZATION, self.auth_header.clone())
            .send()
            .await
            .map_err(map_reqwest_error)?;

        match resp.status() {
            StatusCode::OK => Ok(true),
            StatusCode::NOT_FOUND => Ok(false),
            StatusCode::UNAUTHORIZED => {
                let body = resp.bytes().await.ok();
                Err(SyncError::Unauthorized(extract_error_message(
                    body.as_deref(),
                    "unauthorized bearer token",
                )))
            }
            status => {
                let body = resp.bytes().await.ok();
                Err(SyncError::HttpStatus {
                    status: status.as_u16(),
                    message: extract_error_message(body.as_deref(), "unexpected blob HEAD status"),
                })
            }
        }
    }

    /// Uploads a content-addressed blob after validating digest, size, and `HEAD` deduplication.
    pub async fn upload_blob(
        &self,
        sha256: &str,
        bytes: &[u8],
        mime: &str,
    ) -> Result<UploadResult, SyncError> {
        validate_sha256_hex(sha256)?;

        let byte_size = bytes.len() as u64;
        if byte_size > MAX_BLOB_BYTES {
            return Err(SyncError::BlobTooLarge {
                actual: byte_size,
                limit: MAX_BLOB_BYTES,
            });
        }

        let actual_digest = sha256_hex(bytes);
        if actual_digest != sha256 {
            return Err(SyncError::DigestMismatch {
                expected: sha256.to_string(),
                actual: actual_digest,
            });
        }

        if self.blob_exists(sha256).await? {
            return Ok(UploadResult {
                sha256: sha256.to_string(),
                byte_size,
                already_existed: true,
            });
        }

        let content_type = HeaderValue::from_str(mime.trim())
            .ok()
            .filter(|val| !val.is_empty())
            .unwrap_or_else(|| HeaderValue::from_static("application/octet-stream"));

        let url = self.config.blob_url(sha256)?;
        let resp = self
            .http
            .put(url)
            .header(AUTHORIZATION, self.auth_header.clone())
            .header(CONTENT_TYPE, content_type)
            .body(bytes.to_vec())
            .send()
            .await
            .map_err(map_reqwest_error)?;

        match resp.status() {
            StatusCode::OK | StatusCode::CREATED => {
                let parsed = resp.json::<BlobPutResponse>().await.map_err(|err| {
                    SyncError::Serialization(format!("invalid blob PUT response JSON: {err}"))
                })?;
                if parsed.sha256 != sha256 {
                    return Err(SyncError::DigestMismatch {
                        expected: sha256.to_string(),
                        actual: parsed.sha256,
                    });
                }
                Ok(UploadResult {
                    sha256: parsed.sha256,
                    byte_size: parsed.byte_size,
                    already_existed: false,
                })
            }
            StatusCode::UNAUTHORIZED => {
                let body = resp.bytes().await.ok();
                Err(SyncError::Unauthorized(extract_error_message(
                    body.as_deref(),
                    "unauthorized bearer token",
                )))
            }
            StatusCode::PAYLOAD_TOO_LARGE => Err(SyncError::BlobTooLarge {
                actual: byte_size,
                limit: MAX_BLOB_BYTES,
            }),
            status => {
                let body = resp.bytes().await.ok();
                Err(SyncError::HttpStatus {
                    status: status.as_u16(),
                    message: extract_error_message(body.as_deref(), "blob upload failed"),
                })
            }
        }
    }

    /// Lazily downloads a blob via `GET /v1/blobs/{sha256}`, enforcing size cap and SHA-256 integrity.
    pub async fn fetch_blob(&self, sha256: &str) -> Result<Vec<u8>, SyncError> {
        let url = self.config.blob_url(sha256)?;
        let mut resp = self
            .http
            .get(url)
            .header(AUTHORIZATION, self.auth_header.clone())
            .send()
            .await
            .map_err(map_reqwest_error)?;

        match resp.status() {
            StatusCode::OK => {}
            StatusCode::NOT_FOUND => {
                return Err(SyncError::BlobNotFound {
                    sha256: sha256.to_string(),
                });
            }
            StatusCode::UNAUTHORIZED => {
                let body = resp.bytes().await.ok();
                return Err(SyncError::Unauthorized(extract_error_message(
                    body.as_deref(),
                    "unauthorized bearer token",
                )));
            }
            status => {
                let body = resp.bytes().await.ok();
                return Err(SyncError::HttpStatus {
                    status: status.as_u16(),
                    message: extract_error_message(body.as_deref(), "blob fetch failed"),
                });
            }
        }

        if let Some(content_len) = resp.content_length()
            && content_len > MAX_BLOB_BYTES
        {
            return Err(SyncError::BlobTooLarge {
                actual: content_len,
                limit: MAX_BLOB_BYTES,
            });
        }

        let initial_cap = resp
            .content_length()
            .and_then(|len| usize::try_from(len).ok())
            .map(|len| len.min(1024 * 1024))
            .unwrap_or(0);
        let mut buffer = Vec::with_capacity(initial_cap);
        let mut hasher = Sha256::new();

        while let Some(chunk) = resp.chunk().await.map_err(map_reqwest_error)? {
            let next_len = (buffer.len() as u64).saturating_add(chunk.len() as u64);
            if next_len > MAX_BLOB_BYTES {
                return Err(SyncError::BlobTooLarge {
                    actual: next_len,
                    limit: MAX_BLOB_BYTES,
                });
            }
            hasher.update(&chunk);
            buffer.extend_from_slice(&chunk);
        }

        let actual_digest = encode_lower_hex(&hasher.finalize());
        if actual_digest != sha256 {
            return Err(SyncError::DigestMismatch {
                expected: sha256.to_string(),
                actual: actual_digest,
            });
        }

        Ok(buffer)
    }

    /// Checks whether the relay already stores file `sha256` via `HEAD /v1/files/{sha256}`.
    pub async fn file_exists(&self, sha256: &str) -> Result<bool, SyncError> {
        let url = self.config.file_url(sha256)?;
        let resp = self
            .http
            .head(url)
            .header(AUTHORIZATION, self.auth_header.clone())
            .send()
            .await
            .map_err(map_reqwest_error)?;

        match resp.status() {
            StatusCode::OK => Ok(true),
            StatusCode::NOT_FOUND => Ok(false),
            StatusCode::UNAUTHORIZED => {
                let body = resp.bytes().await.ok();
                Err(SyncError::Unauthorized(extract_error_message(
                    body.as_deref(),
                    "unauthorized bearer token",
                )))
            }
            status => {
                let body = resp.bytes().await.ok();
                Err(SyncError::HttpStatus {
                    status: status.as_u16(),
                    message: extract_error_message(body.as_deref(), "unexpected file HEAD status"),
                })
            }
        }
    }

    /// Streams a local file to `PUT /v1/files/{sha256}` without buffering the whole file in RAM.
    ///
    /// Enforces [`MAX_RELAY_FILE_BYTES`], deduplicates via `HEAD`, reports incremental progress,
    /// and honors cooperative cancellation.
    pub async fn upload_file_from_path<F>(
        &self,
        path: &Path,
        sha256: &str,
        byte_size: u64,
        mime: &str,
        on_progress: F,
        cancel: CancellationToken,
    ) -> Result<UploadResult, SyncError>
    where
        F: Fn(u64, u64) + Send + Sync + 'static,
    {
        validate_sha256_hex(sha256)?;
        if byte_size > MAX_RELAY_FILE_BYTES {
            return Err(SyncError::BlobTooLarge {
                actual: byte_size,
                limit: MAX_RELAY_FILE_BYTES,
            });
        }
        if cancel.is_cancelled() {
            return Err(SyncError::Shutdown);
        }

        if self.file_exists(sha256).await? {
            on_progress(byte_size, byte_size);
            return Ok(UploadResult {
                sha256: sha256.to_string(),
                byte_size,
                already_existed: true,
            });
        }

        let file = tokio::fs::File::open(path)
            .await
            .map_err(|err| SyncError::Io(format!("failed to open file for upload: {err}")))?;
        let sent_counter = Arc::new(AtomicU64::new(0));
        let progress_cb = Arc::new(on_progress);
        let stream_cancel = cancel.clone();
        let reader_stream = ReaderStream::with_capacity(file, FILE_STREAM_CHUNK_BYTES);
        let body_stream = reader_stream.map(move |chunk_res| {
            if stream_cancel.is_cancelled() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "transfer cancelled",
                ));
            }
            let chunk = chunk_res?;
            let uploaded = sent_counter
                .fetch_add(chunk.len() as u64, Ordering::AcqRel)
                .saturating_add(chunk.len() as u64);
            progress_cb(uploaded.min(byte_size), byte_size);
            Ok(chunk)
        });

        let content_type = HeaderValue::from_str(mime.trim())
            .ok()
            .filter(|val| !val.is_empty())
            .unwrap_or_else(|| HeaderValue::from_static("application/octet-stream"));

        let url = self.config.file_url(sha256)?;
        let resp = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(SyncError::Shutdown),
            res = self
                .http
                .put(url)
                .timeout(FILE_TRANSFER_HTTP_TIMEOUT)
                .header(AUTHORIZATION, self.auth_header.clone())
                .header(CONTENT_TYPE, content_type)
                .header(CONTENT_LENGTH, byte_size)
                .body(reqwest::Body::wrap_stream(body_stream))
                .send() => res.map_err(map_reqwest_error)?,
        };

        match resp.status() {
            StatusCode::OK | StatusCode::CREATED => {
                let parsed = resp.json::<BlobPutResponse>().await.map_err(|err| {
                    SyncError::Serialization(format!("invalid file PUT response JSON: {err}"))
                })?;
                if parsed.sha256 != sha256 {
                    return Err(SyncError::DigestMismatch {
                        expected: sha256.to_string(),
                        actual: parsed.sha256,
                    });
                }
                Ok(UploadResult {
                    sha256: parsed.sha256,
                    byte_size: parsed.byte_size,
                    already_existed: false,
                })
            }
            StatusCode::UNAUTHORIZED => {
                let body = resp.bytes().await.ok();
                Err(SyncError::Unauthorized(extract_error_message(
                    body.as_deref(),
                    "unauthorized bearer token",
                )))
            }
            StatusCode::PAYLOAD_TOO_LARGE => Err(SyncError::BlobTooLarge {
                actual: byte_size,
                limit: MAX_RELAY_FILE_BYTES,
            }),
            status => {
                let body = resp.bytes().await.ok();
                Err(SyncError::HttpStatus {
                    status: status.as_u16(),
                    message: extract_error_message(body.as_deref(), "file upload failed"),
                })
            }
        }
    }

    /// Streams `GET /v1/files/{sha256}` directly to `dest_part_path` with incremental SHA-256 verification.
    ///
    /// Automatically deletes `dest_part_path` on size violation, hash mismatch, I/O error, or cancellation.
    pub async fn download_file_to_path<F>(
        &self,
        sha256: &str,
        dest_part_path: &Path,
        expected_size: Option<u64>,
        on_progress: F,
        cancel: CancellationToken,
    ) -> Result<u64, SyncError>
    where
        F: Fn(u64, u64),
    {
        validate_sha256_hex(sha256)?;
        if cancel.is_cancelled() {
            return Err(SyncError::Shutdown);
        }

        let url = self.config.file_url(sha256)?;
        let mut resp = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(SyncError::Shutdown),
            res = self
                .http
                .get(url)
                .timeout(FILE_TRANSFER_HTTP_TIMEOUT)
                .header(AUTHORIZATION, self.auth_header.clone())
                .send() => res.map_err(map_reqwest_error)?,
        };

        match resp.status() {
            StatusCode::OK => {}
            StatusCode::NOT_FOUND => {
                return Err(SyncError::BlobNotFound {
                    sha256: sha256.to_string(),
                });
            }
            StatusCode::UNAUTHORIZED => {
                let body = resp.bytes().await.ok();
                return Err(SyncError::Unauthorized(extract_error_message(
                    body.as_deref(),
                    "unauthorized bearer token",
                )));
            }
            status => {
                let body = resp.bytes().await.ok();
                return Err(SyncError::HttpStatus {
                    status: status.as_u16(),
                    message: extract_error_message(body.as_deref(), "file download failed"),
                });
            }
        }

        let declared_total = resp.content_length().or(expected_size).unwrap_or(0);
        if declared_total > MAX_RELAY_FILE_BYTES {
            return Err(SyncError::BlobTooLarge {
                actual: declared_total,
                limit: MAX_RELAY_FILE_BYTES,
            });
        }

        if let Some(parent) = dest_part_path.parent()
            && !parent.as_os_str().is_empty()
        {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|err| SyncError::Io(format!("failed to create receive directory: {err}")))?;
        }

        let mut file = tokio::fs::File::create(dest_part_path)
            .await
            .map_err(|err| SyncError::Io(format!("failed to create temp file: {err}")))?;

        let mut hasher = Sha256::new();
        let mut downloaded: u64 = 0;

        let stream_result: Result<(), SyncError> = async {
            loop {
                let maybe_chunk = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(SyncError::Shutdown),
                    res = resp.chunk() => res.map_err(map_reqwest_error)?,
                };
                let Some(chunk) = maybe_chunk else {
                    break;
                };
                let next_total = downloaded.saturating_add(chunk.len() as u64);
                if next_total > MAX_RELAY_FILE_BYTES {
                    return Err(SyncError::BlobTooLarge {
                        actual: next_total,
                        limit: MAX_RELAY_FILE_BYTES,
                    });
                }
                hasher.update(&chunk);
                file.write_all(&chunk)
                    .await
                    .map_err(|err| SyncError::Io(format!("failed to write downloaded chunk: {err}")))?;
                downloaded = next_total;
                on_progress(downloaded, declared_total.max(downloaded));
            }
            file.flush()
                .await
                .map_err(|err| SyncError::Io(format!("failed to flush downloaded file: {err}")))?;
            Ok(())
        }
        .await;

        drop(file);

        if let Err(err) = stream_result {
            let _ = tokio::fs::remove_file(dest_part_path).await;
            return Err(err);
        }

        let actual_digest = encode_lower_hex(&hasher.finalize());
        if actual_digest != sha256 {
            let _ = tokio::fs::remove_file(dest_part_path).await;
            return Err(SyncError::DigestMismatch {
                expected: sha256.to_string(),
                actual: actual_digest,
            });
        }

        Ok(downloaded)
    }

    /// Probes `GET /health` for latency/metadata and validates Bearer auth via `HEAD /v1/blobs/00..00`.
    pub async fn test_connection(&self) -> Result<ConnectionTestReport, SyncError> {
        let health_url = self.config.health_url()?;
        let started = Instant::now();
        let resp = self
            .http
            .get(health_url)
            .send()
            .await
            .map_err(map_reqwest_error)?;
        let latency_ms = started.elapsed().as_millis() as u64;

        if resp.status() != StatusCode::OK {
            let status = resp.status().as_u16();
            let body = resp.bytes().await.ok();
            return Err(SyncError::HttpStatus {
                status,
                message: extract_error_message(body.as_deref(), "relay health check failed"),
            });
        }

        let health = resp.json::<HealthResponse>().await.map_err(|err| {
            SyncError::Serialization(format!("invalid /health response JSON: {err}"))
        })?;

        // 200 OK or 404 Not Found proves Bearer auth succeeded; 401 returns SyncError::Unauthorized.
        let _ = self.blob_exists(AUTH_PROBE_DIGEST).await?;

        Ok(ConnectionTestReport {
            status: health.status,
            version: health.version,
            latest_seq: health.latest_seq,
            connected_devices: health.connected_devices,
            latency_ms,
        })
    }
}

fn map_reqwest_error(err: reqwest::Error) -> SyncError {
    if err.is_timeout() {
        SyncError::Http("request timed out".to_string())
    } else if err.is_connect() {
        SyncError::Http("failed to connect to relay".to_string())
    } else {
        SyncError::Http(err.without_url().to_string())
    }
}
