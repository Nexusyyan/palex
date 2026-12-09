//! Async WebSocket sync client state machine with offline catch-up and reconnect backoff.

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use http::StatusCode;
use http::header::AUTHORIZATION;
use palex_protocol::{ClientFrame, ClipItem, ServerFrame};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};
use tokio::time::{MissedTickBehavior, Sleep};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::error::Error as WsError;
use tokio_tungstenite::tungstenite::protocol::Message;

use crate::blob_client::{ConnectionTestReport, RelayBlobClient, UploadResult};
use crate::config::{SyncConfig, ensure_rustls_crypto_provider};
use crate::cursor::{DEFAULT_MAX_PENDING_OPS, PendingOp, SyncStateStore};
use crate::error::{SyncError, extract_error_message, sanitize_error_text};

const MAX_PONG_TIMEOUT_SECS: u64 = 15;
const GRACEFUL_CLOSE_TIMEOUT_MS: u64 = 500;

/// Connection lifecycle state exposed to the host application and UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SyncStatus {
    Disabled,
    Connecting,
    Connected {
        latest_seq: u64,
        latency_ms: Option<u64>,
    },
    Reconnecting {
        attempt: u32,
        message: String,
    },
    AuthError {
        message: String,
    },
}

/// Asynchronous events emitted by the sync client worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum SyncEvent {
    StatusChanged(SyncStatus),
    RemoteItemReceived(ClipItem),
    RemoteItemDeleted { id: String, seq: u64 },
    AckReceived { id: String, seq: u64 },
    CursorAdvanced(u64),
}

/// Delivery context indicating whether a remote item arrived live or via offline catch-up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteDeliveryMode {
    /// Real-time item pushed while connected (`ServerFrame::ItemEvent` or live LAN broadcast).
    Live,
    /// Historical item replayed during handshake/reconnect (`ServerFrame::SyncBatch`).
    CatchUp,
}

/// Durable local event applier invoked before advancing the persisted `last_seq` sync cursor.
///
/// Returning `Err` prevents `last_seq` from advancing past the failing event so the relay
/// will replay the event cleanly after reconnect or process restart.
pub trait RemoteEventApplier: Send + Sync + 'static {
    /// Persists a replicated remote clipboard item to durable local storage.
    fn apply_remote_item(&self, item: &ClipItem) -> Result<(), String>;

    /// Persists a replicated remote item with explicit live vs offline catch-up context.
    fn apply_remote_item_with_mode(
        &self,
        item: &ClipItem,
        _mode: RemoteDeliveryMode,
    ) -> Result<(), String> {
        self.apply_remote_item(item)
    }

    /// Invoked once after an entire `SyncBatch` catch-up completes and its cursor commits,
    /// receiving the latest non-deleted remote item from that batch (if any).
    fn on_sync_batch_complete(&self, _latest_remote_item: Option<&ClipItem>) {}

    /// Applies a replicated remote tombstone deletion to durable local storage.
    fn apply_remote_delete(&self, id: &str, seq: u64) -> Result<(), String>;
}

enum ClientCommand {
    Flush,
    Shutdown,
}

struct ShutdownGuard {
    shutting_down: AtomicBool,
    shutdown_tx: watch::Sender<bool>,
    cmd_tx: mpsc::UnboundedSender<ClientCommand>,
}

impl ShutdownGuard {
    fn trigger(&self) {
        if !self.shutting_down.swap(true, Ordering::SeqCst) {
            let _ = self.shutdown_tx.send(true);
            let _ = self.cmd_tx.send(ClientCommand::Shutdown);
        }
    }

    fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::SeqCst)
    }
}

impl Drop for ShutdownGuard {
    fn drop(&mut self) {
        self.trigger();
    }
}

/// Thread-safe, cloneable control handle for a running `SyncClient`.
#[derive(Clone)]
pub struct SyncHandle {
    store: Arc<Mutex<SyncStateStore>>,
    blob_client: RelayBlobClient,
    status_rx: watch::Receiver<SyncStatus>,
    last_seq: Arc<AtomicU64>,
    cmd_tx: mpsc::UnboundedSender<ClientCommand>,
    shutdown_done_rx: watch::Receiver<bool>,
    shutdown_guard: Arc<ShutdownGuard>,
}

impl fmt::Debug for SyncHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SyncHandle")
            .field("status", &self.status())
            .field("last_seq", &self.last_seq())
            .field("pending_count", &self.pending_count())
            .field("blob_client", &self.blob_client)
            .finish()
    }
}

impl SyncHandle {
    /// Validates and enqueues a local clipboard item for sync, flushing immediately if connected.
    pub fn push_item(&self, item: ClipItem) -> Result<(), SyncError> {
        if self.shutdown_guard.is_shutting_down() {
            return Err(SyncError::Shutdown);
        }
        if item.id.trim().is_empty() {
            return Err(SyncError::InvalidConfig(
                "push item id must not be empty".to_string(),
            ));
        }
        item.validate()?;
        {
            let mut guard = lock_store(&self.store)?;
            guard.enqueue_push(item)?;
        }
        let _ = self.cmd_tx.send(ClientCommand::Flush);
        Ok(())
    }

    /// Validates and durably enqueues a local media item together with its on-disk blob path.
    ///
    /// Persists the pending task BEFORE any network I/O; when connected (or after reconnect/restart),
    /// the worker uploads the blob first, sends metadata, and removes the task only after relay `Ack`.
    pub fn push_item_with_blob(
        &self,
        item: ClipItem,
        blob_path: PathBuf,
    ) -> Result<(), SyncError> {
        if self.shutdown_guard.is_shutting_down() {
            return Err(SyncError::Shutdown);
        }
        if item.id.trim().is_empty() {
            return Err(SyncError::InvalidConfig(
                "push item id must not be empty".to_string(),
            ));
        }
        if blob_path.as_os_str().is_empty() {
            return Err(SyncError::InvalidConfig(
                "blob_path must not be empty".to_string(),
            ));
        }
        item.validate()?;
        {
            let mut guard = lock_store(&self.store)?;
            guard.enqueue_push_with_blob(item, blob_path)?;
        }
        let _ = self.cmd_tx.send(ClientCommand::Flush);
        Ok(())
    }

    /// Enqueues a tombstone delete for `id`, flushing immediately if connected.
    pub fn delete_item(&self, id: String) -> Result<(), SyncError> {
        if self.shutdown_guard.is_shutting_down() {
            return Err(SyncError::Shutdown);
        }
        if id.trim().is_empty() {
            return Err(SyncError::InvalidConfig(
                "delete item id must not be empty".to_string(),
            ));
        }
        {
            let mut guard = lock_store(&self.store)?;
            guard.enqueue_delete(id)?;
        }
        let _ = self.cmd_tx.send(ClientCommand::Flush);
        Ok(())
    }

    /// Uploads a content-addressed blob via the relay HTTP API (with `HEAD` deduplication).
    pub async fn upload_blob(
        &self,
        sha256: &str,
        bytes: &[u8],
        mime: &str,
    ) -> Result<UploadResult, SyncError> {
        self.blob_client.upload_blob(sha256, bytes, mime).await
    }

    /// Lazily fetches and SHA-256 verifies a content-addressed blob from the relay.
    pub async fn fetch_blob(&self, sha256: &str) -> Result<Vec<u8>, SyncError> {
        self.blob_client.fetch_blob(sha256).await
    }

    /// Runs `/health` latency + Bearer token diagnostics against the configured relay.
    pub async fn test_connection(&self) -> Result<ConnectionTestReport, SyncError> {
        self.blob_client.test_connection().await
    }

    /// Returns the latest connection status snapshot.
    pub fn status(&self) -> SyncStatus {
        self.status_rx.borrow().clone()
    }

    /// Returns the latest monotonically persisted relay sequence cursor.
    pub fn last_seq(&self) -> u64 {
        self.last_seq.load(Ordering::Acquire)
    }

    /// Returns the number of queued outbound operations awaiting acknowledgement.
    pub fn pending_count(&self) -> usize {
        self.store
            .lock()
            .map(|guard| guard.pending_len())
            .unwrap_or(0)
    }

    /// Signals graceful shutdown without awaiting worker termination.
    pub fn request_shutdown(&self) {
        self.shutdown_guard.trigger();
    }

    /// Signals graceful WebSocket close and awaits background worker termination.
    pub async fn shutdown(&self) {
        self.shutdown_guard.trigger();
        let mut done_rx = self.shutdown_done_rx.clone();
        while !*done_rx.borrow() {
            if done_rx.changed().await.is_err() {
                break;
            }
        }
    }
}

/// Entrypoint for spawning the background WebSocket sync client state machine.
pub struct SyncClient;

impl SyncClient {
    /// Validates `config`, loads persisted cursor/queue state, and starts the background WS worker.
    pub fn start(
        config: SyncConfig,
    ) -> Result<(SyncHandle, mpsc::UnboundedReceiver<SyncEvent>), SyncError> {
        Self::start_inner(config, None)
    }

    /// Starts the background WS worker with a durable [`RemoteEventApplier`] that must succeed
    /// before the client advances and persists `last_seq` for remote inserts and deletes.
    pub fn start_with_applier(
        config: SyncConfig,
        applier: Arc<dyn RemoteEventApplier>,
    ) -> Result<(SyncHandle, mpsc::UnboundedReceiver<SyncEvent>), SyncError> {
        Self::start_inner(config, Some(applier))
    }

    fn start_inner(
        config: SyncConfig,
        applier: Option<Arc<dyn RemoteEventApplier>>,
    ) -> Result<(SyncHandle, mpsc::UnboundedReceiver<SyncEvent>), SyncError> {
        ensure_rustls_crypto_provider();
        config.validate()?;

        let rt = tokio::runtime::Handle::try_current().map_err(|_| {
            SyncError::InvalidConfig(
                "SyncClient::start must be called inside a Tokio runtime".to_string(),
            )
        })?;

        let blob_client = RelayBlobClient::new(&config)?;
        let namespace = config.sync_namespace()?;
        let store = SyncStateStore::open_scoped(
            config.state_path.clone(),
            namespace,
            DEFAULT_MAX_PENDING_OPS,
        )?;
        let initial_seq = store.last_seq();
        let store = Arc::new(Mutex::new(store));
        let last_seq = Arc::new(AtomicU64::new(initial_seq));

        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (status_tx, status_rx) = watch::channel(SyncStatus::Connecting);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (shutdown_done_tx, shutdown_done_rx) = watch::channel(false);

        let worker = SyncWorker {
            config,
            store: Arc::clone(&store),
            blob_client: blob_client.clone(),
            applier,
            last_seq: Arc::clone(&last_seq),
            event_tx,
            status_tx,
            cmd_rx,
            shutdown_rx,
            shutdown_done_tx,
        };

        rt.spawn(worker.run());

        let handle = SyncHandle {
            store,
            blob_client,
            status_rx,
            last_seq,
            cmd_tx: cmd_tx.clone(),
            shutdown_done_rx,
            shutdown_guard: Arc::new(ShutdownGuard {
                shutting_down: AtomicBool::new(false),
                shutdown_tx,
                cmd_tx,
            }),
        };

        Ok((handle, event_rx))
    }

    /// Convenience wrapper that forwards all emitted `SyncEvent`s to `on_event`.
    pub fn start_with_callback<F>(config: SyncConfig, mut on_event: F) -> Result<SyncHandle, SyncError>
    where
        F: FnMut(SyncEvent) + Send + 'static,
    {
        let (handle, mut event_rx) = Self::start(config)?;
        tokio::spawn(async move {
            while let Some(event) = event_rx.recv().await {
                on_event(event);
            }
        });
        Ok(handle)
    }
}

/// Computes deterministic exponential backoff with bounded jitter (`[80%, 100%]` of base delay).
pub fn compute_backoff_ms(
    attempt: u32,
    initial_backoff_ms: u64,
    max_backoff_ms: u64,
    seed: &str,
) -> u64 {
    let clamped_initial = initial_backoff_ms.max(1);
    let clamped_max = max_backoff_ms.max(clamped_initial);
    let shift = attempt.saturating_sub(1).min(30);
    let multiplier = 1u64.checked_shl(shift).unwrap_or(u64::MAX);
    let base = clamped_initial.saturating_mul(multiplier).min(clamped_max);

    let hash = fnv1a_64(seed.as_bytes(), attempt);
    // Deterministic jitter factor in [80, 100] percent so devices de-synchronize reconnects
    // without ever exceeding `max_backoff_ms`.
    let pct = 80 + (hash % 21);
    base.saturating_mul(pct).saturating_div(100).max(1)
}

fn fnv1a_64(bytes: &[u8], attempt: u32) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    for byte in attempt.to_le_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

enum SessionOutcome {
    Shutdown,
    AuthError(String),
    Reconnect { message: String, reset_backoff: bool },
}

enum FlushFailure {
    Shutdown,
    AuthError(String),
    Reconnect { message: String, reset_backoff: bool },
}

struct SyncWorker {
    config: SyncConfig,
    store: Arc<Mutex<SyncStateStore>>,
    blob_client: RelayBlobClient,
    applier: Option<Arc<dyn RemoteEventApplier>>,
    last_seq: Arc<AtomicU64>,
    event_tx: mpsc::UnboundedSender<SyncEvent>,
    status_tx: watch::Sender<SyncStatus>,
    cmd_rx: mpsc::UnboundedReceiver<ClientCommand>,
    shutdown_rx: watch::Receiver<bool>,
    shutdown_done_tx: watch::Sender<bool>,
}

impl SyncWorker {
    async fn run(mut self) {
        self.set_status(SyncStatus::Connecting);
        let mut attempt: u32 = 0;

        loop {
            if self.is_shutdown() {
                break;
            }

            match self.run_session().await {
                SessionOutcome::Shutdown => break,
                SessionOutcome::AuthError(message) => {
                    self.set_status(SyncStatus::AuthError { message });
                    self.wait_for_shutdown().await;
                    break;
                }
                SessionOutcome::Reconnect {
                    message,
                    reset_backoff,
                } => {
                    if self.is_shutdown() {
                        break;
                    }
                    if reset_backoff {
                        attempt = 0;
                    }
                    attempt = attempt.saturating_add(1);
                    self.set_status(SyncStatus::Reconnecting {
                        attempt,
                        message: sanitize_error_text(&message),
                    });

                    let delay_ms = compute_backoff_ms(
                        attempt,
                        self.config.initial_backoff_ms,
                        self.config.max_backoff_ms,
                        &self.config.device_id,
                    );

                    if !self.sleep_unless_shutdown(Duration::from_millis(delay_ms)).await {
                        break;
                    }
                }
            }
        }

        self.set_status(SyncStatus::Disabled);
        let _ = self.shutdown_done_tx.send(true);
    }

    async fn run_session(&mut self) -> SessionOutcome {
        let ws_url = match self.config.ws_url() {
            Ok(url) => url,
            Err(err) => {
                return SessionOutcome::AuthError(err.to_string());
            }
        };
        let auth_header = match self.config.authorization_header_value() {
            Ok(val) => val,
            Err(err) => {
                return SessionOutcome::AuthError(err.to_string());
            }
        };

        let mut request = match ws_url.as_str().into_client_request() {
            Ok(req) => req,
            Err(err) => {
                return SessionOutcome::Reconnect {
                    message: format!("failed to build WebSocket request: {err}"),
                    reset_backoff: false,
                };
            }
        };
        request.headers_mut().insert(AUTHORIZATION, auth_header);

        let connect_timeout = Duration::from_secs(self.config.connect_timeout_secs);
        let connect_fut = tokio::time::timeout(connect_timeout, connect_async(request));

        let ws_result = tokio::select! {
            biased;
            _ = wait_for_shutdown(&mut self.shutdown_rx) => return SessionOutcome::Shutdown,
            res = connect_fut => res,
        };

        let mut ws_stream = match ws_result {
            Ok(Ok((stream, _resp))) => stream,
            Ok(Err(WsError::Http(resp))) if resp.status() == StatusCode::UNAUTHORIZED => {
                let message = extract_error_message(
                    resp.body().as_deref(),
                    "relay rejected authentication (401 unauthorized)",
                );
                return SessionOutcome::AuthError(message);
            }
            Ok(Err(WsError::Http(resp))) => {
                let status = resp.status().as_u16();
                let message = extract_error_message(
                    resp.body().as_deref(),
                    &format!("WebSocket upgrade failed with HTTP {status}"),
                );
                return SessionOutcome::Reconnect {
                    message,
                    reset_backoff: false,
                };
            }
            Ok(Err(err)) => {
                return SessionOutcome::Reconnect {
                    message: format!("WebSocket connect failed: {err}"),
                    reset_backoff: false,
                };
            }
            Err(_) => {
                return SessionOutcome::Reconnect {
                    message: "WebSocket connect timed out".to_string(),
                    reset_backoff: false,
                };
            }
        };

        // 1. Send ClientFrame::Hello with our persisted monotonic cursor.
        let hello = ClientFrame::Hello {
            device_id: self.config.device_id.clone(),
            platform: self.config.platform,
            last_seq: self.last_seq.load(Ordering::Acquire),
        };
        if let Err(err) = send_client_frame(&mut ws_stream, &hello).await {
            return SessionOutcome::Reconnect {
                message: format!("failed to send Hello frame: {err}"),
                reset_backoff: false,
            };
        }

        // 2. Await ServerFrame::SyncBatch handshake response.
        let handshake_deadline = tokio::time::Instant::now() + connect_timeout;
        let (batch_items, batch_latest_seq) = loop {
            let recv_fut = ws_stream.next();
            let timeout_fut = tokio::time::sleep_until(handshake_deadline);

            let frame_opt = tokio::select! {
                biased;
                _ = wait_for_shutdown(&mut self.shutdown_rx) => {
                    close_ws_gracefully(&mut ws_stream).await;
                    return SessionOutcome::Shutdown;
                }
                _ = timeout_fut => {
                    close_ws_gracefully(&mut ws_stream).await;
                    return SessionOutcome::Reconnect {
                        message: "timed out waiting for SyncBatch handshake".to_string(),
                        reset_backoff: false,
                    };
                }
                msg = recv_fut => msg,
            };

            match frame_opt {
                Some(Ok(Message::Text(text))) => {
                    match serde_json::from_str::<ServerFrame>(text.as_str()) {
                        Ok(ServerFrame::SyncBatch { items, latest_seq }) => {
                            break (items, latest_seq);
                        }
                        Ok(ServerFrame::Error { code, message }) => {
                            close_ws_gracefully(&mut ws_stream).await;
                            if code.eq_ignore_ascii_case("unauthorized") {
                                return SessionOutcome::AuthError(sanitize_error_text(&message));
                            }
                            return SessionOutcome::Reconnect {
                                message: format!("relay handshake error ({code}): {message}"),
                                reset_backoff: false,
                            };
                        }
                        Ok(_) => {
                            // Ignore unexpected pre-handshake frames (such as Pong) while waiting for SyncBatch.
                        }
                        Err(err) => {
                            close_ws_gracefully(&mut ws_stream).await;
                            return SessionOutcome::Reconnect {
                                message: format!("invalid JSON during handshake: {err}"),
                                reset_backoff: false,
                            };
                        }
                    }
                }
                Some(Ok(Message::Ping(payload))) => {
                    let _ = ws_stream.send(Message::Pong(payload)).await;
                }
                Some(Ok(Message::Pong(_))) | Some(Ok(Message::Binary(_))) => {}
                Some(Ok(Message::Close(_))) | None => {
                    return SessionOutcome::Reconnect {
                        message: "relay closed connection during handshake".to_string(),
                        reset_backoff: false,
                    };
                }
                Some(Ok(Message::Frame(_))) => {}
                Some(Err(err)) => {
                    return SessionOutcome::Reconnect {
                        message: format!("WebSocket handshake read error: {err}"),
                        reset_backoff: false,
                    };
                }
            }
        };

        // 3. Apply SyncBatch items durably & advance cursor monotonically only after commit.
        if let Err(err) = self.apply_sync_batch(batch_items, batch_latest_seq).await {
            close_ws_gracefully(&mut ws_stream).await;
            return SessionOutcome::Reconnect {
                message: format!("failed to apply SyncBatch state: {err}"),
                reset_backoff: false,
            };
        }

        let mut latency_ms: Option<u64> = None;
        self.set_status(SyncStatus::Connected {
            latest_seq: self.last_seq.load(Ordering::Acquire),
            latency_ms,
        });

        // 4. Flush pending offline outbound operations in FIFO order (uploading blobs before PushItem).
        let mut in_flight: HashMap<String, PendingOp> = HashMap::new();
        if let Err(failure) = self.flush_pending(&mut ws_stream, &mut in_flight).await {
            return match failure {
                FlushFailure::Shutdown => {
                    close_ws_gracefully(&mut ws_stream).await;
                    SessionOutcome::Shutdown
                }
                FlushFailure::AuthError(message) => {
                    close_ws_gracefully(&mut ws_stream).await;
                    SessionOutcome::AuthError(message)
                }
                FlushFailure::Reconnect {
                    message,
                    reset_backoff,
                } => {
                    close_ws_gracefully(&mut ws_stream).await;
                    SessionOutcome::Reconnect {
                        message,
                        reset_backoff,
                    }
                }
            };
        }

        // 5. Enter steady-state connected select loop with periodic heartbeat.
        let heartbeat_dur = Duration::from_secs(self.config.heartbeat_secs);
        let pong_timeout_dur =
            Duration::from_secs(self.config.heartbeat_secs.clamp(1, MAX_PONG_TIMEOUT_SECS));
        let mut heartbeat = tokio::time::interval_at(
            tokio::time::Instant::now() + heartbeat_dur,
            heartbeat_dur,
        );
        heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);

        let mut pending_ping: Option<(i64, Instant)> = None;
        let mut pong_timer: Option<std::pin::Pin<Box<Sleep>>> = None;

        loop {
            tokio::select! {
                biased;

                _ = wait_for_shutdown(&mut self.shutdown_rx) => {
                    close_ws_gracefully(&mut ws_stream).await;
                    return SessionOutcome::Shutdown;
                }

                cmd = self.cmd_rx.recv() => {
                    match cmd {
                        Some(ClientCommand::Flush) => {
                            if let Err(failure) = self.flush_pending(&mut ws_stream, &mut in_flight).await {
                                return match failure {
                                    FlushFailure::Shutdown => {
                                        close_ws_gracefully(&mut ws_stream).await;
                                        SessionOutcome::Shutdown
                                    }
                                    FlushFailure::AuthError(message) => {
                                        close_ws_gracefully(&mut ws_stream).await;
                                        SessionOutcome::AuthError(message)
                                    }
                                    FlushFailure::Reconnect {
                                        message,
                                        reset_backoff,
                                    } => {
                                        close_ws_gracefully(&mut ws_stream).await;
                                        SessionOutcome::Reconnect {
                                            message,
                                            reset_backoff,
                                        }
                                    }
                                };
                            }
                        }
                        Some(ClientCommand::Shutdown) | None => {
                            close_ws_gracefully(&mut ws_stream).await;
                            return SessionOutcome::Shutdown;
                        }
                    }
                }

                _ = async {
                    if let Some(timer) = pong_timer.as_mut() {
                        timer.as_mut().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {
                    close_ws_gracefully(&mut ws_stream).await;
                    return SessionOutcome::Reconnect {
                        message: "heartbeat pong timed out".to_string(),
                        reset_backoff: true,
                    };
                }

                _ = heartbeat.tick() => {
                    if pending_ping.is_none() {
                        let ts_ms = now_unix_ms();
                        let ping = ClientFrame::Ping { ts_ms };
                        if let Err(err) = send_client_frame(&mut ws_stream, &ping).await {
                            return SessionOutcome::Reconnect {
                                message: format!("failed to send heartbeat Ping: {err}"),
                                reset_backoff: true,
                            };
                        }
                        pending_ping = Some((ts_ms, Instant::now()));
                        pong_timer = Some(Box::pin(tokio::time::sleep(pong_timeout_dur)));
                    }
                }

                incoming = ws_stream.next() => {
                    match incoming {
                        Some(Ok(Message::Text(text))) => {
                            let parsed = match serde_json::from_str::<ServerFrame>(text.as_str()) {
                                Ok(frame) => frame,
                                Err(_) => continue,
                            };

                            match parsed {
                                ServerFrame::SyncBatch { items, latest_seq } => {
                                    if let Err(err) = self.apply_sync_batch(items, latest_seq).await {
                                        close_ws_gracefully(&mut ws_stream).await;
                                        return SessionOutcome::Reconnect {
                                            message: format!("failed to apply SyncBatch: {err}"),
                                            reset_backoff: false,
                                        };
                                    }
                                    self.update_connected_seq(latency_ms);
                                }
                                ServerFrame::ItemEvent { item } => {
                                    if let Err(err) = self.apply_item_event(item).await {
                                        close_ws_gracefully(&mut ws_stream).await;
                                        return SessionOutcome::Reconnect {
                                            message: format!("failed to apply ItemEvent: {err}"),
                                            reset_backoff: false,
                                        };
                                    }
                                    self.update_connected_seq(latency_ms);
                                }
                                ServerFrame::Ack { id, seq } => {
                                    let expected_op = in_flight.remove(&id);
                                    let ack_res = match lock_store(&self.store) {
                                        Ok(mut guard) => {
                                            let res = match expected_op.as_ref() {
                                                Some(exp) => {
                                                    guard.acknowledge_if_matches(&id, exp, seq)
                                                }
                                                None => guard
                                                    .advance_seq(seq)
                                                    .map(|advanced| (false, advanced)),
                                            };
                                            let new_seq = guard.last_seq();
                                            res.map(|(removed, advanced)| (removed, advanced, new_seq))
                                        }
                                        Err(err) => Err(err),
                                    };

                                    match ack_res {
                                        Ok((removed, advanced, new_seq)) => {
                                            self.last_seq.store(new_seq, Ordering::Release);
                                            self.emit(SyncEvent::AckReceived { id, seq });
                                            if advanced {
                                                self.emit(SyncEvent::CursorAdvanced(new_seq));
                                                self.update_connected_seq(latency_ms);
                                            }
                                            // If a newer op for the same id superseded the in-flight op,
                                            // flush it immediately now that the id slot is free.
                                            if expected_op.is_some()
                                                && !removed
                                                && let Err(failure) = self
                                                    .flush_pending(&mut ws_stream, &mut in_flight)
                                                    .await
                                            {
                                                return match failure {
                                                    FlushFailure::Shutdown => {
                                                        close_ws_gracefully(&mut ws_stream).await;
                                                        SessionOutcome::Shutdown
                                                    }
                                                    FlushFailure::AuthError(message) => {
                                                        close_ws_gracefully(&mut ws_stream).await;
                                                        SessionOutcome::AuthError(message)
                                                    }
                                                    FlushFailure::Reconnect {
                                                        message,
                                                        reset_backoff,
                                                    } => {
                                                        close_ws_gracefully(&mut ws_stream).await;
                                                        SessionOutcome::Reconnect {
                                                            message,
                                                            reset_backoff,
                                                        }
                                                    }
                                                };
                                            }
                                        }
                                        Err(err) => {
                                            close_ws_gracefully(&mut ws_stream).await;
                                            return SessionOutcome::Reconnect {
                                                message: format!("failed to persist Ack: {err}"),
                                                reset_backoff: true,
                                            };
                                        }
                                    }
                                }
                                ServerFrame::Pong { ts_ms } => {
                                    let rtt_ms = match pending_ping.take() {
                                        Some((sent_ts, sent_at)) if sent_ts == ts_ms => {
                                            sent_at.elapsed().as_millis() as u64
                                        }
                                        _ => now_unix_ms().saturating_sub(ts_ms).max(0) as u64,
                                    };
                                    pong_timer = None;
                                    let first_rtt = latency_ms.is_none();
                                    latency_ms = Some(rtt_ms);
                                    if first_rtt {
                                        self.set_status(SyncStatus::Connected {
                                            latest_seq: self.last_seq.load(Ordering::Acquire),
                                            latency_ms,
                                        });
                                    } else {
                                        // Update status snapshot silently on steady-state Pong
                                        // jitter so hidden UI windows are never woken every 30s.
                                        self.update_connected_seq(latency_ms);
                                    }
                                }
                                ServerFrame::Error { code, message } => {
                                    if code.eq_ignore_ascii_case("unauthorized") {
                                        close_ws_gracefully(&mut ws_stream).await;
                                        return SessionOutcome::AuthError(sanitize_error_text(
                                            &message,
                                        ));
                                    }
                                }
                            }
                        }
                        Some(Ok(Message::Ping(payload))) => {
                            let _ = ws_stream.send(Message::Pong(payload)).await;
                        }
                        Some(Ok(Message::Pong(_))) | Some(Ok(Message::Binary(_))) | Some(Ok(Message::Frame(_))) => {}
                        Some(Ok(Message::Close(_))) | None => {
                            return SessionOutcome::Reconnect {
                                message: "relay closed WebSocket connection".to_string(),
                                reset_backoff: true,
                            };
                        }
                        Some(Err(err)) => {
                            return SessionOutcome::Reconnect {
                                message: format!("WebSocket stream error: {err}"),
                                reset_backoff: true,
                            };
                        }
                    }
                }
            }
        }
    }

    async fn apply_sync_batch(
        &self,
        mut items: Vec<ClipItem>,
        latest_seq: u64,
    ) -> Result<(), SyncError> {
        // Apply items strictly in ascending sequence order so cursor advancement never
        // skips past an item whose durable local persistence failed.
        items.sort_by_key(|item| item.seq);

        let mut max_seq = latest_seq;
        let mut latest_remote_item: Option<ClipItem> = None;
        for item in items {
            let item_seq = item.seq;
            max_seq = max_seq.max(item_seq);
            if item.deleted {
                self.apply_remote_delete_durable(&item.id, item_seq).await?;
                self.persist_advanced_seq(item_seq)?;
                if latest_remote_item
                    .as_ref()
                    .is_some_and(|candidate| candidate.id == item.id)
                {
                    latest_remote_item = None;
                }
                self.emit(SyncEvent::RemoteItemDeleted {
                    id: item.id,
                    seq: item_seq,
                });
            } else if item.origin_device_id != self.config.device_id {
                self.apply_remote_item_durable(&item, RemoteDeliveryMode::CatchUp)
                    .await?;
                self.persist_advanced_seq(item_seq)?;
                latest_remote_item = Some(item.clone());
                self.emit(SyncEvent::RemoteItemReceived(item));
            } else {
                self.persist_advanced_seq(item_seq)?;
            }
        }

        self.persist_advanced_seq(max_seq)?;
        if let Some(ref applier) = self.applier {
            let applier = Arc::clone(applier);
            let latest_clone = latest_remote_item;
            let _ = tokio::task::spawn_blocking(move || {
                applier.on_sync_batch_complete(latest_clone.as_ref());
            })
            .await;
        }
        Ok(())
    }

    async fn apply_item_event(&self, item: ClipItem) -> Result<(), SyncError> {
        let item_seq = item.seq;
        if item.deleted {
            self.apply_remote_delete_durable(&item.id, item_seq).await?;
            self.persist_advanced_seq(item_seq)?;
            self.emit(SyncEvent::RemoteItemDeleted {
                id: item.id,
                seq: item_seq,
            });
        } else if item.origin_device_id != self.config.device_id {
            self.apply_remote_item_durable(&item, RemoteDeliveryMode::Live)
                .await?;
            self.persist_advanced_seq(item_seq)?;
            self.emit(SyncEvent::RemoteItemReceived(item));
        } else {
            self.persist_advanced_seq(item_seq)?;
        }
        Ok(())
    }

    async fn apply_remote_item_durable(
        &self,
        item: &ClipItem,
        mode: RemoteDeliveryMode,
    ) -> Result<(), SyncError> {
        let Some(ref applier) = self.applier else {
            return Ok(());
        };
        let applier = Arc::clone(applier);
        let item_clone = item.clone();
        tokio::task::spawn_blocking(move || applier.apply_remote_item_with_mode(&item_clone, mode))
            .await
            .map_err(|err| SyncError::Apply(format!("remote apply task failed: {err}")))?
            .map_err(SyncError::Apply)
    }

    async fn apply_remote_delete_durable(&self, id: &str, seq: u64) -> Result<(), SyncError> {
        let Some(ref applier) = self.applier else {
            return Ok(());
        };
        let applier = Arc::clone(applier);
        let id_owned = id.to_string();
        tokio::task::spawn_blocking(move || applier.apply_remote_delete(&id_owned, seq))
            .await
            .map_err(|err| SyncError::Apply(format!("remote delete apply task failed: {err}")))?
            .map_err(SyncError::Apply)
    }

    fn persist_advanced_seq(&self, seq: u64) -> Result<(), SyncError> {
        let (advanced, current_seq) = {
            let mut guard = lock_store(&self.store)?;
            let changed = guard.advance_seq(seq)?;
            let current = guard.last_seq();
            self.last_seq.store(current, Ordering::Release);
            (changed, current)
        };
        if advanced {
            self.emit(SyncEvent::CursorAdvanced(current_seq));
        }
        Ok(())
    }

    async fn flush_pending<S>(
        &mut self,
        ws_stream: &mut S,
        in_flight: &mut HashMap<String, PendingOp>,
    ) -> Result<(), FlushFailure>
    where
        S: SinkExt<Message, Error = WsError> + Unpin,
    {
        let pending = {
            let guard = lock_store(&self.store).map_err(|err| FlushFailure::Reconnect {
                message: format!("failed to read offline queue: {err}"),
                reset_backoff: false,
            })?;
            guard.pending_ops()
        };

        for op in pending {
            // Allow at most one in-flight operation per item id so an Ack for an earlier op
            // can never discard a newer superseding op queued for the same id.
            if in_flight.contains_key(op.item_id()) {
                continue;
            }
            match &op {
                PendingOp::Push(item) => {
                    let frame = ClientFrame::PushItem { item: item.clone() };
                    send_client_frame(ws_stream, &frame).await.map_err(|err| {
                        FlushFailure::Reconnect {
                            message: format!("failed to send outbound PushItem: {err}"),
                            reset_backoff: true,
                        }
                    })?;
                    in_flight.insert(item.id.clone(), op);
                }
                PendingOp::PushWithBlob { item, blob_path } => {
                    let blob_sha = item
                        .blob_sha256
                        .as_deref()
                        .unwrap_or(&item.sha256)
                        .to_string();
                    let read_path = blob_path.clone();
                    let read_res = tokio::select! {
                        biased;
                        _ = wait_for_shutdown(&mut self.shutdown_rx) => {
                            return Err(FlushFailure::Shutdown);
                        }
                        res = tokio::task::spawn_blocking(move || std::fs::read(&read_path)) => res,
                    };

                    match read_res {
                        Ok(Ok(bytes)) => {
                            let upload_res = tokio::select! {
                                biased;
                                _ = wait_for_shutdown(&mut self.shutdown_rx) => {
                                    return Err(FlushFailure::Shutdown);
                                }
                                res = self.blob_client.upload_blob(&blob_sha, &bytes, &item.mime) => res,
                            };
                            match upload_res {
                                Ok(_) => {}
                                Err(SyncError::Unauthorized(msg)) => {
                                    return Err(FlushFailure::AuthError(msg));
                                }
                                Err(SyncError::BlobTooLarge { .. })
                                | Err(SyncError::InvalidDigest(_)) => {
                                    // Permanently invalid local blob; drop only if op was not superseded.
                                    if let Ok(mut guard) = lock_store(&self.store)
                                        && guard.pending_ops().iter().any(|p| p == &op)
                                    {
                                        let _ = guard.remove_by_id(&item.id);
                                    }
                                    continue;
                                }
                                Err(err) => {
                                    return Err(FlushFailure::Reconnect {
                                        message: format!("failed to upload pending blob: {err}"),
                                        reset_backoff: false,
                                    });
                                }
                            }
                        }
                        Ok(Err(io_err)) if io_err.kind() == std::io::ErrorKind::NotFound => {
                            let exists_res = tokio::select! {
                                biased;
                                _ = wait_for_shutdown(&mut self.shutdown_rx) => {
                                    return Err(FlushFailure::Shutdown);
                                }
                                res = self.blob_client.blob_exists(&blob_sha) => res,
                            };
                            match exists_res {
                                Ok(true) => {}
                                Ok(false) => {
                                    // Local file was deleted and relay does not hold it; drop stale task
                                    // so later queued operations are never blocked indefinitely.
                                    if let Ok(mut guard) = lock_store(&self.store)
                                        && guard.pending_ops().iter().any(|p| p == &op)
                                    {
                                        let _ = guard.remove_by_id(&item.id);
                                    }
                                    continue;
                                }
                                Err(SyncError::Unauthorized(msg)) => {
                                    return Err(FlushFailure::AuthError(msg));
                                }
                                Err(err) => {
                                    return Err(FlushFailure::Reconnect {
                                        message: format!("failed to check pending blob on relay: {err}"),
                                        reset_backoff: false,
                                    });
                                }
                            }
                        }
                        Ok(Err(io_err)) => {
                            return Err(FlushFailure::Reconnect {
                                message: format!("failed to read local pending blob: {io_err}"),
                                reset_backoff: false,
                            });
                        }
                        Err(join_err) => {
                            return Err(FlushFailure::Reconnect {
                                message: format!("local blob read task failed: {join_err}"),
                                reset_backoff: false,
                            });
                        }
                    }

                    // Ensure this PushWithBlob was not superseded (for example by a local Delete)
                    // while the HTTP blob upload was in flight.
                    let still_queued = lock_store(&self.store)
                        .map(|guard| guard.pending_ops().iter().any(|p| p == &op))
                        .unwrap_or(false);
                    if !still_queued {
                        continue;
                    }

                    let frame = ClientFrame::PushItem { item: item.clone() };
                    send_client_frame(ws_stream, &frame).await.map_err(|err| {
                        FlushFailure::Reconnect {
                            message: format!("failed to send outbound media PushItem: {err}"),
                            reset_backoff: true,
                        }
                    })?;
                    in_flight.insert(item.id.clone(), op);
                }
                PendingOp::Delete { id } => {
                    let frame = ClientFrame::DeleteItem { id: id.clone() };
                    send_client_frame(ws_stream, &frame).await.map_err(|err| {
                        FlushFailure::Reconnect {
                            message: format!("failed to send outbound DeleteItem: {err}"),
                            reset_backoff: true,
                        }
                    })?;
                    in_flight.insert(id.clone(), op);
                }
            }
        }
        Ok(())
    }

    fn set_status(&self, status: SyncStatus) {
        let _ = self.status_tx.send(status.clone());
        self.emit(SyncEvent::StatusChanged(status));
    }

    fn update_connected_seq(&self, latency_ms: Option<u64>) {
        let latest_seq = self.last_seq.load(Ordering::Acquire);
        let _ = self.status_tx.send(SyncStatus::Connected {
            latest_seq,
            latency_ms,
        });
    }

    fn emit(&self, event: SyncEvent) {
        let _ = self.event_tx.send(event);
    }

    fn is_shutdown(&self) -> bool {
        *self.shutdown_rx.borrow()
    }

    async fn wait_for_shutdown(&mut self) {
        wait_for_shutdown(&mut self.shutdown_rx).await;
    }

    async fn sleep_unless_shutdown(&mut self, duration: Duration) -> bool {
        tokio::select! {
            biased;
            _ = wait_for_shutdown(&mut self.shutdown_rx) => false,
            _ = tokio::time::sleep(duration) => true,
        }
    }
}

async fn wait_for_shutdown(shutdown_rx: &mut watch::Receiver<bool>) {
    while !*shutdown_rx.borrow() {
        if shutdown_rx.changed().await.is_err() {
            return;
        }
    }
}

async fn send_client_frame<S>(ws_stream: &mut S, frame: &ClientFrame) -> Result<(), SyncError>
where
    S: SinkExt<Message, Error = WsError> + Unpin,
{
    let encoded = serde_json::to_string(frame).map_err(|err| {
        SyncError::Serialization(format!("failed to serialize client frame: {err}"))
    })?;
    ws_stream
        .send(Message::text(encoded))
        .await
        .map_err(|err| SyncError::WebSocket(err.to_string()))
}

async fn close_ws_gracefully<S>(ws_stream: &mut S)
where
    S: SinkExt<Message, Error = WsError> + StreamExt<Item = Result<Message, WsError>> + Unpin,
{
    let _ = tokio::time::timeout(Duration::from_millis(GRACEFUL_CLOSE_TIMEOUT_MS), async {
        let _ = ws_stream.send(Message::Close(None)).await;
        let _ = ws_stream.flush().await;
        while let Some(msg) = ws_stream.next().await {
            if matches!(msg, Ok(Message::Close(_)) | Err(_)) {
                break;
            }
        }
    })
    .await;
}

fn lock_store(
    store: &Arc<Mutex<SyncStateStore>>,
) -> Result<std::sync::MutexGuard<'_, SyncStateStore>, SyncError> {
    store
        .lock()
        .map_err(|_| SyncError::Io("sync state mutex poisoned".to_string()))
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_is_deterministic_exponential_and_bounded() {
        let b1 = compute_backoff_ms(1, 1_000, 30_000, "mac-1");
        let b2 = compute_backoff_ms(2, 1_000, 30_000, "mac-1");
        let b3 = compute_backoff_ms(3, 1_000, 30_000, "mac-1");
        let b10 = compute_backoff_ms(10, 1_000, 30_000, "mac-1");

        assert_eq!(b1, compute_backoff_ms(1, 1_000, 30_000, "mac-1"));
        assert!((800..=1_000).contains(&b1));
        assert!((1_600..=2_000).contains(&b2));
        assert!((3_200..=4_000).contains(&b3));
        assert!((24_000..=30_000).contains(&b10));
        assert!(b10 <= 30_000);
    }

    #[test]
    fn sync_status_serializes_with_snake_case_state_tag() {
        let status = SyncStatus::Connected {
            latest_seq: 42,
            latency_ms: Some(18),
        };
        let encoded = serde_json::to_string(&status).expect("serialize");
        assert!(encoded.contains(r#""state":"connected""#));
        assert!(encoded.contains(r#""latest_seq":42"#));
        assert!(encoded.contains(r#""latency_ms":18"#));

        let decoded: SyncStatus = serde_json::from_str(&encoded).expect("deserialize");
        assert_eq!(decoded, status);
    }
}
