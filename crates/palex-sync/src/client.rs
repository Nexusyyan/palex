//! Async WebSocket sync client state machine with offline catch-up and reconnect backoff.

use std::collections::HashMap;
use std::fmt;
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
use crate::cursor::{PendingOp, SyncStateStore};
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
        ensure_rustls_crypto_provider();
        config.validate()?;

        let rt = tokio::runtime::Handle::try_current().map_err(|_| {
            SyncError::InvalidConfig(
                "SyncClient::start must be called inside a Tokio runtime".to_string(),
            )
        })?;

        let blob_client = RelayBlobClient::new(&config)?;
        let store = SyncStateStore::open(config.state_path.clone())?;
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

struct SyncWorker {
    config: SyncConfig,
    store: Arc<Mutex<SyncStateStore>>,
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

        // 3. Apply SyncBatch items & advance cursor monotonically.
        if let Err(err) = self.apply_sync_batch(batch_items, batch_latest_seq) {
            close_ws_gracefully(&mut ws_stream).await;
            return SessionOutcome::Reconnect {
                message: format!("failed to persist SyncBatch state: {err}"),
                reset_backoff: true,
            };
        }

        let mut latency_ms: Option<u64> = None;
        self.set_status(SyncStatus::Connected {
            latest_seq: self.last_seq.load(Ordering::Acquire),
            latency_ms,
        });

        // 4. Flush pending offline outbound operations in FIFO order.
        let mut in_flight: HashMap<String, PendingOp> = HashMap::new();
        if let Err(err) = self.flush_pending(&mut ws_stream, &mut in_flight).await {
            return SessionOutcome::Reconnect {
                message: format!("failed to flush offline queue: {err}"),
                reset_backoff: true,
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
                            if let Err(err) = self.flush_pending(&mut ws_stream, &mut in_flight).await {
                                return SessionOutcome::Reconnect {
                                    message: format!("failed to send outbound frame: {err}"),
                                    reset_backoff: true,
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
                                    if let Err(err) = self.apply_sync_batch(items, latest_seq) {
                                        close_ws_gracefully(&mut ws_stream).await;
                                        return SessionOutcome::Reconnect {
                                            message: format!("failed to persist SyncBatch: {err}"),
                                            reset_backoff: true,
                                        };
                                    }
                                    self.update_connected_seq(latency_ms);
                                }
                                ServerFrame::ItemEvent { item } => {
                                    if let Err(err) = self.apply_item_event(item) {
                                        close_ws_gracefully(&mut ws_stream).await;
                                        return SessionOutcome::Reconnect {
                                            message: format!("failed to persist cursor: {err}"),
                                            reset_backoff: true,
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
                                                && let Err(err) = self
                                                    .flush_pending(&mut ws_stream, &mut in_flight)
                                                    .await
                                            {
                                                return SessionOutcome::Reconnect {
                                                    message: format!("failed to flush superseded op: {err}"),
                                                    reset_backoff: true,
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
                                    latency_ms = Some(rtt_ms);
                                    self.set_status(SyncStatus::Connected {
                                        latest_seq: self.last_seq.load(Ordering::Acquire),
                                        latency_ms,
                                    });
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

    fn apply_sync_batch(&self, items: Vec<ClipItem>, latest_seq: u64) -> Result<(), SyncError> {
        let mut max_seq = latest_seq;
        for item in items {
            max_seq = max_seq.max(item.seq);
            if item.deleted {
                self.emit(SyncEvent::RemoteItemDeleted {
                    id: item.id,
                    seq: item.seq,
                });
            } else if item.origin_device_id != self.config.device_id {
                self.emit(SyncEvent::RemoteItemReceived(item));
            }
        }

        let advanced = {
            let mut guard = lock_store(&self.store)?;
            let changed = guard.advance_seq(max_seq)?;
            self.last_seq.store(guard.last_seq(), Ordering::Release);
            changed
        };
        if advanced {
            self.emit(SyncEvent::CursorAdvanced(self.last_seq.load(Ordering::Acquire)));
        }
        Ok(())
    }

    fn apply_item_event(&self, item: ClipItem) -> Result<(), SyncError> {
        let item_seq = item.seq;
        if item.deleted {
            self.emit(SyncEvent::RemoteItemDeleted {
                id: item.id,
                seq: item_seq,
            });
        } else if item.origin_device_id != self.config.device_id {
            self.emit(SyncEvent::RemoteItemReceived(item));
        }

        let advanced = {
            let mut guard = lock_store(&self.store)?;
            let changed = guard.advance_seq(item_seq)?;
            self.last_seq.store(guard.last_seq(), Ordering::Release);
            changed
        };
        if advanced {
            self.emit(SyncEvent::CursorAdvanced(self.last_seq.load(Ordering::Acquire)));
        }
        Ok(())
    }

    async fn flush_pending<S>(
        &self,
        ws_stream: &mut S,
        in_flight: &mut HashMap<String, PendingOp>,
    ) -> Result<(), SyncError>
    where
        S: SinkExt<Message, Error = WsError> + Unpin,
    {
        let pending = {
            let guard = lock_store(&self.store)?;
            guard.pending_ops()
        };

        for op in pending {
            // Allow at most one in-flight operation per item id so an Ack for an earlier op
            // can never discard a newer superseding op queued for the same id.
            if in_flight.contains_key(op.item_id()) {
                continue;
            }
            let frame = match &op {
                PendingOp::Push(item) => ClientFrame::PushItem { item: item.clone() },
                PendingOp::Delete { id } => ClientFrame::DeleteItem { id: id.clone() },
            };
            send_client_frame(ws_stream, &frame).await?;
            in_flight.insert(op.item_id().to_string(), op);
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
