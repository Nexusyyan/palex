//! Multi-peer encrypted LAN P2P sync node, tie-breaking deduplication, heartbeat, and lazy blob sync.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::net::{SocketAddr, TcpListener as StdTcpListener};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use palex_protocol::{ClipItem, DevicePlatform, MAX_BLOB_BYTES};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch};
use tokio::time::MissedTickBehavior;

use crate::client::compute_backoff_ms;
use crate::config::{encode_lower_hex, validate_sha256_hex};
use crate::error::SyncError;
use crate::lan::config::LanConfig;
use crate::lan::crypto::derive_group_fingerprint;
use crate::lan::discovery::{DiscoveredPeer, DiscoveryTaskConfig, run_discovery_loop};
use crate::lan::error::LanError;
use crate::lan::protocol::{BLOB_CHUNK_SIZE, LanFrame, MAX_DELETE_ID_BYTES};
use crate::lan::transport::{
    DEFAULT_HANDSHAKE_TIMEOUT, EncryptedReader, EncryptedStream, EncryptedWriter, PeerIdentity,
    handshake_client, handshake_server,
};

const CTRL_CHANNEL_CAPACITY: usize = 256;
const BLOB_CHANNEL_CAPACITY: usize = 16;
const PENDING_BLOB_CHANNEL_CAPACITY: usize = 16;
const MAX_CONCURRENT_BLOB_SERVES: usize = 4;
const MAX_QUEUED_BLOB_REQUESTS: usize = 32;
const MAX_CONCURRENT_HANDSHAKES: usize = 32;
const MAX_CONCURRENT_DIALS: usize = 16;
const MAX_DISCOVERED_PEERS: usize = 64;
const DIAL_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const BLOB_CHUNK_TIMEOUT: Duration = Duration::from_secs(15);
const WRITER_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(200);
const INITIAL_RECONNECT_BACKOFF_MS: u64 = 400;
const MAX_RECONNECT_BACKOFF_MS: u64 = 15_000;
const AUTH_REJECT_BACKOFF_MS: u64 = 5_000;

/// Provides local content-addressed blob bytes so remote peers can lazily fetch media over LAN.
pub trait LocalBlobProvider: Send + Sync + 'static {
    /// Reads raw bytes for `sha256` from local storage, returning `Ok(None)` if not present locally.
    fn read_blob(&self, sha256: &str) -> Result<Option<Vec<u8>>, String>;
}

/// Default no-op blob provider that reports no locally stored blobs.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopBlobProvider;

impl LocalBlobProvider for NoopBlobProvider {
    fn read_blob(&self, _sha256: &str) -> Result<Option<Vec<u8>>, String> {
        Ok(None)
    }
}

/// How a LAN peer was discovered or configured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LanDiscoverySource {
    Multicast,
    Manual,
}

/// Live metadata for a discovered or connected LAN peer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanPeerInfo {
    pub device_id: String,
    pub platform: DevicePlatform,
    pub address: String,
    pub connected: bool,
    pub latency_ms: Option<u64>,
    pub last_seen_ms: i64,
    pub discovered_via: LanDiscoverySource,
}

/// Lifecycle state snapshot emitted by `LanNode`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum LanStatus {
    Disabled,
    Listening {
        listen_port: u16,
        peers: Vec<LanPeerInfo>,
    },
    Connected {
        listen_port: u16,
        latency_ms: Option<u64>,
        peers: Vec<LanPeerInfo>,
    },
    Error {
        message: String,
    },
}

/// Asynchronous events emitted by `LanNode` for the host application and UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum LanEvent {
    StatusChanged(LanStatus),
    RemoteItemReceived(ClipItem),
    RemoteItemDeleted { id: String },
    PeerAuthRejected { address: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnectionDirection {
    Outbound,
    Inbound,
}

/// Returns `true` if `direction` is the deterministic canonical direction for `(local_id, remote_id)`.
///
/// The lexicographically smaller `device_id` owns the canonical outbound connection, while the
/// larger `device_id` owns the canonical inbound connection. Both peers agree on the same socket.
fn is_preferred_direction(
    local_device_id: &str,
    remote_device_id: &str,
    direction: ConnectionDirection,
) -> bool {
    match direction {
        ConnectionDirection::Outbound => local_device_id < remote_device_id,
        ConnectionDirection::Inbound => local_device_id > remote_device_id,
    }
}

#[derive(Debug)]
enum BlobResponse {
    Chunk {
        sha256: String,
        offset: u64,
        total_size: u64,
        is_last: bool,
        data: Vec<u8>,
    },
    NotFound,
    Disconnected,
}

/// Inbound streaming file-transfer frame delivered over a backpressured bounded channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanFileFrameEvent {
    pub peer_id: String,
    pub conn_id: u64,
    pub frame: LanFrame,
}

#[derive(Clone)]
struct ActivePeerSender {
    conn_id: u64,
    device_id: String,
    ctrl_tx: mpsc::Sender<LanFrame>,
    blob_tx: mpsc::Sender<LanFrame>,
    latency_ms: Option<u64>,
}

struct SharedState {
    active_senders: RwLock<HashMap<String, ActivePeerSender>>,
    peers_snapshot: RwLock<Vec<LanPeerInfo>>,
    pending_blobs: Mutex<HashMap<(u64, u64), mpsc::Sender<BlobResponse>>>,
    file_frame_sink: RwLock<Option<mpsc::Sender<LanFileFrameEvent>>>,
    next_blob_req_id: AtomicU64,
}

impl SharedState {
    fn new() -> Self {
        Self {
            active_senders: RwLock::new(HashMap::new()),
            peers_snapshot: RwLock::new(Vec::new()),
            pending_blobs: Mutex::new(HashMap::new()),
            file_frame_sink: RwLock::new(None),
            next_blob_req_id: AtomicU64::new(1),
        }
    }

    fn lookup_file_frame_sink(&self) -> Option<mpsc::Sender<LanFileFrameEvent>> {
        self.file_frame_sink
            .read()
            .ok()
            .and_then(|guard| guard.clone())
    }

    fn lookup_blob_sender(
        &self,
        conn_id: u64,
        request_id: u64,
    ) -> Option<mpsc::Sender<BlobResponse>> {
        self.pending_blobs
            .lock()
            .ok()
            .and_then(|map| map.get(&(conn_id, request_id)).cloned())
    }

    fn notify_connection_closed(&self, conn_id: u64) {
        let mut to_notify = Vec::new();
        if let Ok(mut map) = self.pending_blobs.lock() {
            map.retain(|&(cid, _), tx| {
                if cid == conn_id {
                    to_notify.push(tx.clone());
                    false
                } else {
                    true
                }
            });
        }
        // Best-effort non-blocking signal; dropping the remaining senders closes the channels.
        for tx in to_notify {
            let _ = tx.try_send(BlobResponse::Disconnected);
        }
    }
}

struct PendingBlobGuard {
    shared: Arc<SharedState>,
    key: (u64, u64),
}

impl Drop for PendingBlobGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = self.shared.pending_blobs.lock() {
            map.remove(&self.key);
        }
    }
}

struct LanShutdownGuard {
    shutting_down: AtomicBool,
    shutdown_tx: watch::Sender<bool>,
}

impl LanShutdownGuard {
    fn trigger(&self) {
        if !self.shutting_down.swap(true, Ordering::SeqCst) {
            let _ = self.shutdown_tx.send(true);
        }
    }

    fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::SeqCst)
    }
}

impl Drop for LanShutdownGuard {
    fn drop(&mut self) {
        self.trigger();
    }
}

/// Thread-safe, cloneable control handle for a running `LanNode`.
#[derive(Clone)]
pub struct LanHandle {
    listen_port: u16,
    shared: Arc<SharedState>,
    status_rx: watch::Receiver<LanStatus>,
    shutdown_done_rx: watch::Receiver<bool>,
    shutdown_guard: Arc<LanShutdownGuard>,
}

impl fmt::Debug for LanHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LanHandle")
            .field("listen_port", &self.listen_port)
            .field("status", &self.status())
            .finish()
    }
}

impl LanHandle {
    /// Returns the actual bound TCP listen port (resolving ephemeral port `0`).
    pub fn listen_port(&self) -> u16 {
        self.listen_port
    }

    /// Validates `item` and broadcasts it to all connected peers, returning the count queued.
    ///
    /// Returns `Ok(0)` cleanly when no peers are currently connected.
    pub fn push_item(&self, item: ClipItem) -> Result<usize, SyncError> {
        if self.shutdown_guard.is_shutting_down() {
            return Err(SyncError::Shutdown);
        }
        if item.id.trim().is_empty() {
            return Err(SyncError::InvalidConfig(
                "push item id must not be empty".to_string(),
            ));
        }
        item.validate()?;
        let origin = item.origin_device_id.clone();
        let frame = LanFrame::PushItem { item };
        // Validate wire encodability and max frame size BEFORE queuing to peer writers.
        let _ = frame.encode().map_err(SyncError::from)?;

        let senders: Vec<ActivePeerSender> = self
            .shared
            .active_senders
            .read()
            .map(|guard| guard.values().cloned().collect())
            .unwrap_or_default();

        let mut sent = 0usize;
        for peer in senders {
            if peer.device_id == origin {
                continue;
            }
            if peer.ctrl_tx.try_send(frame.clone()).is_ok() {
                sent += 1;
            }
        }
        Ok(sent)
    }

    /// Broadcasts a tombstone delete for `id` to all connected peers, returning the count queued.
    pub fn delete_item(&self, id: String) -> Result<usize, SyncError> {
        if self.shutdown_guard.is_shutting_down() {
            return Err(SyncError::Shutdown);
        }
        if id.trim().is_empty() || id.len() > MAX_DELETE_ID_BYTES {
            return Err(SyncError::InvalidConfig(format!(
                "delete item id must be non-empty and <= {MAX_DELETE_ID_BYTES} bytes"
            )));
        }
        let frame = LanFrame::DeleteItem { id };
        // Validate wire encodability BEFORE queuing so peer writers never error on local input.
        let _ = frame
            .encode()
            .map_err(|err| SyncError::InvalidConfig(err.to_string()))?;

        let senders: Vec<ActivePeerSender> = self
            .shared
            .active_senders
            .read()
            .map(|guard| guard.values().cloned().collect())
            .unwrap_or_default();

        let mut sent = 0usize;
        for peer in senders {
            if peer.ctrl_tx.try_send(frame.clone()).is_ok() {
                sent += 1;
            }
        }
        Ok(sent)
    }

    /// Lazily fetches a content-addressed blob over encrypted LAN links, trying
    /// `preferred_device_id` first then remaining connected peers, enforcing `MAX_BLOB_BYTES`
    /// and incremental SHA-256 verification.
    pub async fn fetch_blob(
        &self,
        sha256: &str,
        preferred_device_id: Option<&str>,
    ) -> Result<Vec<u8>, SyncError> {
        if self.shutdown_guard.is_shutting_down() {
            return Err(SyncError::Shutdown);
        }
        validate_sha256_hex(sha256)?;

        let candidates = self.ordered_blob_candidates(preferred_device_id);
        if candidates.is_empty() {
            return Err(SyncError::BlobNotFound {
                sha256: sha256.to_string(),
            });
        }

        let mut strongest_error: Option<SyncError> = None;

        for peer in candidates {
            match self.fetch_blob_from_peer(&peer, sha256).await {
                Ok(bytes) => return Ok(bytes),
                Err(SyncError::BlobNotFound { .. }) => {
                    // Try the next connected peer.
                }
                Err(err @ SyncError::DigestMismatch { .. })
                | Err(err @ SyncError::BlobTooLarge { .. }) => {
                    strongest_error = Some(err);
                }
                Err(err) => {
                    if strongest_error.is_none() {
                        strongest_error = Some(err);
                    }
                }
            }
        }

        Err(strongest_error.unwrap_or_else(|| SyncError::BlobNotFound {
            sha256: sha256.to_string(),
        }))
    }

    /// Returns a deterministic snapshot of all currently known and connected LAN peers.
    pub fn peers(&self) -> Vec<LanPeerInfo> {
        self.shared
            .peers_snapshot
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// Returns the device IDs of all currently connected and mutually authenticated LAN peers.
    pub fn connected_peer_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .shared
            .active_senders
            .read()
            .map(|guard| guard.keys().cloned().collect())
            .unwrap_or_default();
        ids.sort();
        ids
    }

    /// Attaches (or clears) a bounded sink receiving inbound streaming file-transfer frames.
    ///
    /// Using a bounded channel applies natural TCP backpressure when disk writes are slower than
    /// the LAN link so large file transfers keep RAM strictly bounded.
    pub fn set_file_frame_sink(&self, sink: Option<mpsc::Sender<LanFileFrameEvent>>) {
        if let Ok(mut guard) = self.shared.file_frame_sink.write() {
            *guard = sink;
        }
    }

    /// Sends a single streaming file-transfer frame to `target_device_id` with backpressure.
    ///
    /// Control frames (`FileOffer`, `FileAccept`, `FileCancel`, etc.) travel on the high-priority
    /// control channel while `FileChunk` frames travel on the bounded bulk channel.
    pub async fn send_file_frame(
        &self,
        target_device_id: &str,
        frame: LanFrame,
    ) -> Result<(), SyncError> {
        if self.shutdown_guard.is_shutting_down() {
            return Err(SyncError::Shutdown);
        }
        if !frame.is_file_frame() {
            return Err(SyncError::InvalidConfig(
                "send_file_frame only accepts file-transfer LanFrame variants".to_string(),
            ));
        }
        let _ = frame.encode().map_err(SyncError::from)?;

        let peer = self
            .shared
            .active_senders
            .read()
            .ok()
            .and_then(|guard| guard.get(target_device_id).cloned())
            .ok_or_else(|| {
                SyncError::Io(format!(
                    "target LAN peer '{target_device_id}' is not currently connected"
                ))
            })?;

        let tx = if frame.is_bulk_data() {
            peer.blob_tx
        } else {
            peer.ctrl_tx
        };
        tx.send(frame).await.map_err(|_| {
            SyncError::Io(format!(
                "LAN connection to peer '{target_device_id}' closed during file transfer"
            ))
        })
    }

    /// Returns the latest `LanStatus` snapshot.
    pub fn status(&self) -> LanStatus {
        self.status_rx.borrow().clone()
    }

    /// Signals graceful shutdown without awaiting worker termination.
    pub fn request_shutdown(&self) {
        self.shutdown_guard.trigger();
    }

    /// Signals graceful shutdown of listener, discovery, and all peer links and awaits completion.
    pub async fn shutdown(&self) {
        self.shutdown_guard.trigger();
        let mut done_rx = self.shutdown_done_rx.clone();
        while !*done_rx.borrow() {
            if done_rx.changed().await.is_err() {
                break;
            }
        }
    }

    fn ordered_blob_candidates(&self, preferred_device_id: Option<&str>) -> Vec<ActivePeerSender> {
        let mut peers: Vec<ActivePeerSender> = self
            .shared
            .active_senders
            .read()
            .map(|guard| guard.values().cloned().collect())
            .unwrap_or_default();

        peers.sort_by(|left, right| {
            let left_pref = preferred_device_id == Some(left.device_id.as_str());
            let right_pref = preferred_device_id == Some(right.device_id.as_str());
            right_pref
                .cmp(&left_pref)
                .then_with(|| {
                    left.latency_ms
                        .unwrap_or(u64::MAX)
                        .cmp(&right.latency_ms.unwrap_or(u64::MAX))
                })
                .then_with(|| left.device_id.cmp(&right.device_id))
        });
        peers
    }

    async fn fetch_blob_from_peer(
        &self,
        peer: &ActivePeerSender,
        sha256: &str,
    ) -> Result<Vec<u8>, SyncError> {
        let request_id = self.shared.next_blob_req_id.fetch_add(1, Ordering::Relaxed);
        let key = (peer.conn_id, request_id);
        let (resp_tx, mut resp_rx) = mpsc::channel(PENDING_BLOB_CHANNEL_CAPACITY);

        {
            let mut pending = self
                .shared
                .pending_blobs
                .lock()
                .map_err(|_| SyncError::Io("pending blob map lock poisoned".to_string()))?;
            pending.insert(key, resp_tx);
        }
        let _guard = PendingBlobGuard {
            shared: Arc::clone(&self.shared),
            key,
        };

        peer.ctrl_tx
            .send(LanFrame::BlobRequest {
                request_id,
                sha256: sha256.to_string(),
            })
            .await
            .map_err(|_| SyncError::BlobNotFound {
                sha256: sha256.to_string(),
            })?;

        let mut buffer = Vec::new();
        let mut hasher = Sha256::new();
        let mut expected_offset: u64 = 0;
        let mut expected_total: Option<u64> = None;

        loop {
            let next_msg = tokio::time::timeout(BLOB_CHUNK_TIMEOUT, resp_rx.recv()).await;
            let response = match next_msg {
                Ok(Some(resp)) => resp,
                Ok(None) => {
                    return Err(SyncError::BlobNotFound {
                        sha256: sha256.to_string(),
                    });
                }
                Err(_) => {
                    return Err(SyncError::Io(
                        "timed out waiting for LAN blob chunk".to_string(),
                    ));
                }
            };

            match response {
                BlobResponse::NotFound | BlobResponse::Disconnected => {
                    return Err(SyncError::BlobNotFound {
                        sha256: sha256.to_string(),
                    });
                }
                BlobResponse::Chunk {
                    sha256: chunk_sha,
                    offset,
                    total_size,
                    is_last,
                    data,
                } => {
                    if chunk_sha != sha256 {
                        return Err(SyncError::DigestMismatch {
                            expected: sha256.to_string(),
                            actual: chunk_sha,
                        });
                    }
                    if total_size > MAX_BLOB_BYTES {
                        return Err(SyncError::BlobTooLarge {
                            actual: total_size,
                            limit: MAX_BLOB_BYTES,
                        });
                    }
                    if data.is_empty() && (!is_last || total_size > 0) {
                        return Err(SyncError::Io(
                            "peer sent empty BlobChunk for non-zero or non-final transfer"
                                .to_string(),
                        ));
                    }
                    match expected_total {
                        None => {
                            expected_total = Some(total_size);
                            let reserve = usize::try_from(total_size)
                                .unwrap_or(1024 * 1024)
                                .min(1024 * 1024);
                            buffer.reserve(reserve);
                        }
                        Some(prev_total) if prev_total != total_size => {
                            return Err(SyncError::Io(
                                "peer sent inconsistent BlobChunk total_size".to_string(),
                            ));
                        }
                        Some(_) => {}
                    }
                    if offset != expected_offset {
                        return Err(SyncError::Io(format!(
                            "out-of-order LAN blob chunk (expected offset {expected_offset}, got {offset})"
                        )));
                    }

                    let next_offset = expected_offset.saturating_add(data.len() as u64);
                    if next_offset > total_size || next_offset > MAX_BLOB_BYTES {
                        return Err(SyncError::BlobTooLarge {
                            actual: next_offset,
                            limit: MAX_BLOB_BYTES.min(total_size),
                        });
                    }

                    hasher.update(&data);
                    buffer.extend_from_slice(&data);
                    expected_offset = next_offset;

                    if is_last {
                        if expected_offset != total_size {
                            return Err(SyncError::Io(format!(
                                "truncated LAN blob transfer ({expected_offset} != {total_size} bytes)"
                            )));
                        }
                        let actual_digest = encode_lower_hex(&hasher.finalize());
                        if actual_digest != sha256 {
                            return Err(SyncError::DigestMismatch {
                                expected: sha256.to_string(),
                                actual: actual_digest,
                            });
                        }
                        return Ok(buffer);
                    }
                }
            }
        }
    }
}

/// Entrypoint for spawning an encrypted, mutually authenticated LAN P2P clipboard sync node.
pub struct LanNode;

impl LanNode {
    /// Validates `config`, binds the TCP listener immediately (resolving port `0`), and spawns
    /// the background peer coordinator and optional UDP multicast discovery task.
    pub fn start(
        config: LanConfig,
        blob_provider: Arc<dyn LocalBlobProvider>,
    ) -> Result<(LanHandle, mpsc::UnboundedReceiver<LanEvent>), SyncError> {
        config.validate()?;
        let manual_peers = config.normalized_manual_peers()?;

        let rt = tokio::runtime::Handle::try_current().map_err(|_| {
            SyncError::InvalidConfig(
                "LanNode::start must be called inside a Tokio runtime".to_string(),
            )
        })?;

        let bind_sock = SocketAddr::new(config.bind_addr, config.listen_port);
        let std_listener = bind_tcp_listener(bind_sock).map_err(|err| {
            SyncError::Io(format!("failed to bind LAN TCP listener on {bind_sock}: {err}"))
        })?;
        let listen_port = std_listener
            .local_addr()
            .map_err(|err| SyncError::Io(format!("failed to read listener addr: {err}")))?
            .port();
        let listener = {
            let _guard = rt.enter();
            TcpListener::from_std(std_listener).map_err(|err| {
                SyncError::Io(format!("failed to register LAN TCP listener: {err}"))
            })?
        };

        let shared = Arc::new(SharedState::new());
        let initial_status = LanStatus::Listening {
            listen_port,
            peers: Vec::new(),
        };

        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let (status_tx, status_rx) = watch::channel(initial_status);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (shutdown_done_tx, shutdown_done_rx) = watch::channel(false);

        let worker = LanNodeWorker {
            config,
            listen_port,
            listener: Some(listener),
            manual_peers,
            blob_provider,
            shared: Arc::clone(&shared),
            event_tx,
            status_tx,
            shutdown_rx,
            shutdown_done_tx,
        };

        rt.spawn(worker.run());

        let handle = LanHandle {
            listen_port,
            shared,
            status_rx,
            shutdown_done_rx,
            shutdown_guard: Arc::new(LanShutdownGuard {
                shutting_down: AtomicBool::new(false),
                shutdown_tx,
            }),
        };

        Ok((handle, event_rx))
    }

    /// Convenience wrapper that forwards all emitted `LanEvent`s to `on_event`.
    pub fn start_with_callback<F>(
        config: LanConfig,
        blob_provider: Arc<dyn LocalBlobProvider>,
        mut on_event: F,
    ) -> Result<LanHandle, SyncError>
    where
        F: FnMut(LanEvent) + Send + 'static,
    {
        let (handle, mut event_rx) = Self::start(config, blob_provider)?;
        tokio::spawn(async move {
            while let Some(event) = event_rx.recv().await {
                on_event(event);
            }
        });
        Ok(handle)
    }
}

fn bind_tcp_listener(addr: SocketAddr) -> std::io::Result<StdTcpListener> {
    let domain = Domain::for_address(addr);
    let socket = Socket::new(domain, Type::STREAM, Some(Protocol::TCP))?;
    #[cfg(unix)]
    {
        socket.set_reuse_address(true)?;
    }
    socket.bind(&addr.into())?;
    socket.listen(128)?;
    socket.set_nonblocking(true)?;
    Ok(socket.into())
}

struct ActiveConnection {
    conn_id: u64,
    direction: ConnectionDirection,
    ctrl_tx: mpsc::Sender<LanFrame>,
    blob_tx: mpsc::Sender<LanFrame>,
    close_tx: watch::Sender<bool>,
    last_activity_ms: Arc<AtomicI64>,
    pending_ping: Option<(i64, Instant)>,
}

struct PeerRecord {
    device_id: String,
    platform: DevicePlatform,
    address: String,
    discovered_via: LanDiscoverySource,
    latency_ms: Option<u64>,
    last_seen_ms: i64,
    last_seen_instant: Instant,
    active: Option<ActiveConnection>,
}

struct DialTarget {
    address: String,
    source: LanDiscoverySource,
    known_device_id: Option<String>,
    resolved_addr: Option<SocketAddr>,
    in_flight: bool,
    attempts: u32,
    next_retry_at: Instant,
    last_seen_instant: Instant,
}

enum CoordinatorMsg {
    InboundHandshake {
        peer_addr: SocketAddr,
        result: Result<(PeerIdentity, EncryptedStream), LanError>,
    },
    OutboundDial {
        target: String,
        source: LanDiscoverySource,
        resolved_addr: Option<SocketAddr>,
        result: Result<(PeerIdentity, EncryptedStream), LanError>,
    },
    PeerFrame {
        peer_id: String,
        conn_id: u64,
        frame: LanFrame,
    },
    ConnectionClosed {
        peer_id: String,
        conn_id: u64,
    },
}

struct LanNodeWorker {
    config: LanConfig,
    listen_port: u16,
    listener: Option<TcpListener>,
    manual_peers: Vec<String>,
    blob_provider: Arc<dyn LocalBlobProvider>,
    shared: Arc<SharedState>,
    event_tx: mpsc::UnboundedSender<LanEvent>,
    status_tx: watch::Sender<LanStatus>,
    shutdown_rx: watch::Receiver<bool>,
    shutdown_done_tx: watch::Sender<bool>,
}

impl LanNodeWorker {
    async fn run(mut self) {
        let listener = self.listener.take().expect("LAN TCP listener initialized");
        let handshake_sem = Arc::new(Semaphore::new(MAX_CONCURRENT_HANDSHAKES));
        let (coord_tx, mut coord_rx) = mpsc::unbounded_channel::<CoordinatorMsg>();
        let (disc_tx, mut disc_rx) = mpsc::unbounded_channel::<DiscoveredPeer>();

        let mut discovery_handle = None;
        if self.config.discovery_enabled {
            let disc_cfg = DiscoveryTaskConfig {
                device_id: self.config.device_id.clone(),
                platform: self.config.platform,
                tcp_port: self.listen_port,
                group_fp: derive_group_fingerprint(&self.config.pairing_secret),
                bind_addr: self.config.bind_addr,
                discovery_port: self.config.discovery_port,
                multicast_addr: self.config.discovery_multicast_addr,
                beacon_interval: self.config.beacon_interval,
            };
            let shutdown_rx = self.shutdown_rx.clone();
            discovery_handle = Some(tokio::spawn(run_discovery_loop(
                disc_cfg,
                disc_tx,
                shutdown_rx,
            )));
        }

        let mut peers: HashMap<String, PeerRecord> = HashMap::new();
        let mut dial_targets: HashMap<String, DialTarget> = HashMap::new();
        let mut next_conn_id: u64 = 1;
        let mut last_published_status = self.status_tx.borrow().clone();

        let now = Instant::now();
        for addr in &self.manual_peers {
            dial_targets.insert(
                addr.clone(),
                DialTarget {
                    address: addr.clone(),
                    source: LanDiscoverySource::Manual,
                    known_device_id: None,
                    resolved_addr: addr.parse::<SocketAddr>().ok(),
                    in_flight: false,
                    attempts: 0,
                    next_retry_at: now,
                    last_seen_instant: now,
                },
            );
        }

        // Kick off immediate outbound dials for configured manual peers.
        self.trigger_due_dials(&peers, &mut dial_targets, &coord_tx);

        let hb_tick = self
            .config
            .heartbeat_interval
            .min(self.config.peer_timeout.div_f32(2.0).max(Duration::from_millis(50)));
        let mut heartbeat_timer =
            tokio::time::interval_at(tokio::time::Instant::now() + hb_tick, hb_tick);
        heartbeat_timer.set_missed_tick_behavior(MissedTickBehavior::Delay);

        loop {
            let next_dial_wake = compute_next_dial_wake(&peers, &dial_targets);

            tokio::select! {
                biased;

                _ = wait_shutdown(&mut self.shutdown_rx) => {
                    break;
                }

                accept_res = listener.accept() => {
                    match accept_res {
                        Ok((stream, peer_addr)) => {
                            let Ok(hs_permit) = Arc::clone(&handshake_sem).try_acquire_owned() else {
                                drop(stream);
                                continue;
                            };
                            let tx = coord_tx.clone();
                            let local_id = self.config.device_id.clone();
                            let local_platform = self.config.platform;
                            let secret = self.config.pairing_secret.clone();
                            tokio::spawn(async move {
                                let _permit = hs_permit;
                                let result = handshake_server(
                                    stream,
                                    &local_id,
                                    local_platform,
                                    &secret,
                                    DEFAULT_HANDSHAKE_TIMEOUT,
                                )
                                .await;
                                let _ = tx.send(CoordinatorMsg::InboundHandshake {
                                    peer_addr,
                                    result,
                                });
                            });
                        }
                        Err(err) => {
                            // Brief backoff on transient EMFILE/ENFILE without crashing listener.
                            let _ = self.emit_error_if_fatal(&err);
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                    }
                }

                Some(discovered) = disc_rx.recv() => {
                    self.handle_discovered_peer(
                        discovered,
                        &mut peers,
                        &mut dial_targets,
                        &coord_tx,
                    );
                    self.publish_status(&peers, &mut last_published_status);
                }

                Some(msg) = coord_rx.recv() => {
                    match msg {
                        CoordinatorMsg::InboundHandshake { peer_addr, result } => {
                            match result {
                                Ok((identity, stream)) => {
                                    let canonical_addr = identity
                                        .listen_port
                                        .map(|port| SocketAddr::new(peer_addr.ip(), port))
                                        .unwrap_or(peer_addr);
                                    let addr_str = canonical_addr.to_string();
                                    let source = match_target_source(
                                        &mut dial_targets,
                                        &identity.device_id,
                                        &addr_str,
                                        Some(canonical_addr),
                                        LanDiscoverySource::Multicast,
                                    );
                                    self.install_connection(
                                        identity,
                                        addr_str,
                                        source,
                                        ConnectionDirection::Inbound,
                                        stream,
                                        &mut next_conn_id,
                                        &mut peers,
                                        &coord_tx,
                                    );
                                    self.publish_status(&peers, &mut last_published_status);
                                }
                                Err(LanError::AuthFailed) | Err(LanError::PeerRejected(_)) => {
                                    let _ = self.event_tx.send(LanEvent::PeerAuthRejected {
                                        address: peer_addr.to_string(),
                                    });
                                }
                                Err(_) => {}
                            }
                        }

                        CoordinatorMsg::OutboundDial {
                            target,
                            source,
                            resolved_addr,
                            result,
                        } => {
                            if let Some(entry) = dial_targets.get_mut(&target) {
                                entry.in_flight = false;
                                if let Some(sock) = resolved_addr {
                                    entry.resolved_addr = Some(sock);
                                }
                            }
                            match result {
                                Ok((identity, stream)) => {
                                    if let Some(entry) = dial_targets.get_mut(&target) {
                                        entry.attempts = 0;
                                        entry.known_device_id = Some(identity.device_id.clone());
                                        entry.last_seen_instant = Instant::now();
                                    }
                                    let display_addr = resolved_addr
                                        .map(|addr| addr.to_string())
                                        .unwrap_or_else(|| target.clone());
                                    let resolved_source = dial_targets
                                        .get(&target)
                                        .map(|entry| entry.source)
                                        .unwrap_or(source);
                                    self.install_connection(
                                        identity,
                                        display_addr,
                                        resolved_source,
                                        ConnectionDirection::Outbound,
                                        stream,
                                        &mut next_conn_id,
                                        &mut peers,
                                        &coord_tx,
                                    );
                                    self.publish_status(&peers, &mut last_published_status);
                                }
                                Err(err) => {
                                    let auth_rejected = matches!(
                                        err,
                                        LanError::AuthFailed | LanError::PeerRejected(_)
                                    );
                                    if auth_rejected {
                                        let _ = self.event_tx.send(LanEvent::PeerAuthRejected {
                                            address: target.clone(),
                                        });
                                    }
                                    if let Some(entry) = dial_targets.get_mut(&target) {
                                        entry.attempts = entry.attempts.saturating_add(1);
                                        let delay_ms = if auth_rejected {
                                            compute_backoff_ms(
                                                entry.attempts,
                                                AUTH_REJECT_BACKOFF_MS,
                                                MAX_RECONNECT_BACKOFF_MS * 2,
                                                &target,
                                            )
                                        } else {
                                            compute_backoff_ms(
                                                entry.attempts,
                                                INITIAL_RECONNECT_BACKOFF_MS,
                                                MAX_RECONNECT_BACKOFF_MS,
                                                &target,
                                            )
                                        };
                                        entry.next_retry_at =
                                            Instant::now() + Duration::from_millis(delay_ms);
                                    }
                                }
                            }
                        }

                        CoordinatorMsg::PeerFrame {
                            peer_id,
                            conn_id,
                            frame,
                        } => {
                            self.handle_peer_frame(
                                &peer_id,
                                conn_id,
                                frame,
                                &mut peers,
                                &mut last_published_status,
                            );
                        }

                        CoordinatorMsg::ConnectionClosed { peer_id, conn_id } => {
                            self.shared.notify_connection_closed(conn_id);
                            let mut closed_active = false;
                            let mut peer_addr_copy = None;
                            if let Some(record) = peers.get_mut(&peer_id)
                                && record.active.as_ref().is_some_and(|a| a.conn_id == conn_id)
                                && let Some(active) = record.active.take()
                            {
                                // Immediately flip close_rx so sibling reader/writer and pending
                                // serve_blob_request tasks abort promptly.
                                let _ = active.close_tx.send(true);
                                record.latency_ms = None;
                                peer_addr_copy = Some(record.address.clone());
                                closed_active = true;
                            }
                            if closed_active {
                                self.sync_shared_senders(&peers);
                                // Schedule swift reconnect for any dial target belonging to this peer.
                                let retry_at =
                                    Instant::now() + Duration::from_millis(INITIAL_RECONNECT_BACKOFF_MS);
                                for target in dial_targets.values_mut() {
                                    let matches_id =
                                        target.known_device_id.as_deref() == Some(peer_id.as_str());
                                    let matches_addr = peer_addr_copy.as_deref()
                                        == Some(target.address.as_str())
                                        || target
                                            .resolved_addr
                                            .map(|a| a.to_string())
                                            .as_deref()
                                            == peer_addr_copy.as_deref();
                                    if matches_id || matches_addr {
                                        target.attempts = 0;
                                        target.next_retry_at = retry_at;
                                    }
                                }
                                self.publish_status(&peers, &mut last_published_status);
                            }
                        }
                    }
                }

                _ = async {
                    match next_dial_wake {
                        Some(deadline) => tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    self.trigger_due_dials(&peers, &mut dial_targets, &coord_tx);
                }

                _ = heartbeat_timer.tick() => {
                    self.run_heartbeat_and_pruning(&mut peers, &mut dial_targets);
                    self.publish_status(&peers, &mut last_published_status);
                }
            }
        }

        // Cooperative shutdown: drop listener first so listen_port is strictly released before
        // signaling shutdown_done_tx, then close all active peer connections and discovery task.
        drop(listener);
        for record in peers.values_mut() {
            if let Some(active) = record.active.take() {
                let _ = active.close_tx.send(true);
                self.shared.notify_connection_closed(active.conn_id);
            }
        }
        self.sync_shared_senders(&peers);
        if let Ok(mut snap) = self.shared.peers_snapshot.write() {
            snap.clear();
        }

        if let Some(handle) = discovery_handle {
            let _ = tokio::time::timeout(Duration::from_secs(1), handle).await;
        }

        let _ = self.status_tx.send(LanStatus::Disabled);
        let _ = self.event_tx.send(LanEvent::StatusChanged(LanStatus::Disabled));
        let _ = self.shutdown_done_tx.send(true);
    }

    fn emit_error_if_fatal(&self, err: &std::io::Error) -> bool {
        if matches!(
            err.kind(),
            std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::InvalidInput
        ) {
            let status = LanStatus::Error {
                message: format!("LAN TCP accept error: {err}"),
            };
            let _ = self.status_tx.send(status.clone());
            let _ = self.event_tx.send(LanEvent::StatusChanged(status));
            return true;
        }
        false
    }

    fn handle_discovered_peer(
        &self,
        discovered: DiscoveredPeer,
        peers: &mut HashMap<String, PeerRecord>,
        dial_targets: &mut HashMap<String, DialTarget>,
        coord_tx: &mpsc::UnboundedSender<CoordinatorMsg>,
    ) {
        let now = Instant::now();
        let addr_str = discovered.address.to_string();

        if let Some(existing) = peers.get_mut(&discovered.device_id) {
            existing.last_seen_ms = discovered.seen_at_ms;
            existing.last_seen_instant = now;
            if existing.active.is_some() {
                return;
            }
            existing.address = addr_str.clone();
            existing.platform = discovered.platform;
        } else {
            let source = if dial_targets
                .values()
                .any(|t| t.source == LanDiscoverySource::Manual && (t.address == addr_str || t.resolved_addr == Some(discovered.address)))
            {
                LanDiscoverySource::Manual
            } else {
                LanDiscoverySource::Multicast
            };
            if source == LanDiscoverySource::Multicast
                && unauthenticated_multicast_peer_count(peers) >= MAX_DISCOVERED_PEERS
            {
                return;
            }
            peers.insert(
                discovered.device_id.clone(),
                PeerRecord {
                    device_id: discovered.device_id.clone(),
                    platform: discovered.platform,
                    address: addr_str.clone(),
                    discovered_via: source,
                    latency_ms: None,
                    last_seen_ms: discovered.seen_at_ms,
                    last_seen_instant: now,
                    active: None,
                },
            );
        }

        if let Some(existing_target) = dial_targets.get_mut(&addr_str) {
            existing_target.known_device_id = Some(discovered.device_id);
            existing_target.resolved_addr = Some(discovered.address);
            existing_target.last_seen_instant = now;
        } else {
            let multicast_targets = dial_targets
                .values()
                .filter(|t| t.source == LanDiscoverySource::Multicast)
                .count();
            if multicast_targets >= MAX_DISCOVERED_PEERS {
                return;
            }
            dial_targets.insert(
                addr_str.clone(),
                DialTarget {
                    address: addr_str,
                    source: LanDiscoverySource::Multicast,
                    known_device_id: Some(discovered.device_id),
                    resolved_addr: Some(discovered.address),
                    in_flight: false,
                    attempts: 0,
                    next_retry_at: now,
                    last_seen_instant: now,
                },
            );
        }

        self.trigger_due_dials(peers, dial_targets, coord_tx);
    }

    #[allow(clippy::too_many_arguments)]
    fn install_connection(
        &self,
        identity: PeerIdentity,
        address: String,
        source: LanDiscoverySource,
        direction: ConnectionDirection,
        stream: EncryptedStream,
        next_conn_id: &mut u64,
        peers: &mut HashMap<String, PeerRecord>,
        coord_tx: &mpsc::UnboundedSender<CoordinatorMsg>,
    ) {
        let peer_id = identity.device_id;
        let now_ms = now_unix_ms();
        let now = Instant::now();

        // Deterministic tie-breaking when an active connection already exists for this peer_id.
        if let Some(existing) = peers.get(&peer_id)
            && let Some(active) = existing.active.as_ref()
        {
            let new_preferred =
                is_preferred_direction(&self.config.device_id, &peer_id, direction);
            let old_preferred =
                is_preferred_direction(&self.config.device_id, &peer_id, active.direction);

            if !new_preferred && old_preferred {
                // Keep existing canonical connection; drop the duplicate cleanly.
                drop(stream);
                return;
            }
            // Otherwise either new is preferred over non-preferred old, or same direction
            // (peer reconnected after stale drop): replace old connection with new one.
        }

        let conn_id = *next_conn_id;
        *next_conn_id = next_conn_id.saturating_add(1);

        let (ctrl_tx, ctrl_rx) = mpsc::channel::<LanFrame>(CTRL_CHANNEL_CAPACITY);
        let (blob_tx, blob_rx) = mpsc::channel::<LanFrame>(BLOB_CHANNEL_CAPACITY);
        let (close_tx, close_rx) = watch::channel(false);
        let last_activity_ms = Arc::new(AtomicI64::new(now_ms));

        let (reader, writer) = stream.into_split();

        let peer_id_for_reader = peer_id.clone();
        let coord_for_reader = coord_tx.clone();
        let shared_for_reader = Arc::clone(&self.shared);
        let provider_for_reader = Arc::clone(&self.blob_provider);
        let ctrl_for_reader = ctrl_tx.clone();
        let blob_for_reader = blob_tx.clone();
        let activity_for_reader = Arc::clone(&last_activity_ms);
        let close_for_reader = close_rx.clone();

        tokio::spawn(run_peer_reader(
            peer_id_for_reader,
            conn_id,
            reader,
            ctrl_for_reader,
            blob_for_reader,
            coord_for_reader,
            shared_for_reader,
            provider_for_reader,
            activity_for_reader,
            close_for_reader,
        ));

        let peer_id_for_writer = peer_id.clone();
        let coord_for_writer = coord_tx.clone();
        tokio::spawn(run_peer_writer(
            peer_id_for_writer,
            conn_id,
            writer,
            ctrl_rx,
            blob_rx,
            coord_for_writer,
            close_rx,
        ));

        // Send an immediate initial Ping so peer RTT populates quickly after handshake.
        let ping_ts = now_unix_ms();
        let initial_ping = if ctrl_tx.try_send(LanFrame::Ping { ts_ms: ping_ts }).is_ok() {
            Some((ping_ts, Instant::now()))
        } else {
            None
        };

        let new_active = ActiveConnection {
            conn_id,
            direction,
            ctrl_tx,
            blob_tx,
            close_tx,
            last_activity_ms,
            pending_ping: initial_ping,
        };

        if let Some(existing) = peers.get_mut(&peer_id) {
            if let Some(old) = existing.active.replace(new_active) {
                let _ = old.close_tx.send(true);
                self.shared.notify_connection_closed(old.conn_id);
            }
            existing.platform = identity.platform;
            existing.address = address;
            if source == LanDiscoverySource::Manual {
                existing.discovered_via = LanDiscoverySource::Manual;
            }
            existing.last_seen_ms = now_ms;
            existing.last_seen_instant = now;
        } else {
            peers.insert(
                peer_id.clone(),
                PeerRecord {
                    device_id: peer_id,
                    platform: identity.platform,
                    address,
                    discovered_via: source,
                    latency_ms: None,
                    last_seen_ms: now_ms,
                    last_seen_instant: now,
                    active: Some(new_active),
                },
            );
        }

        self.sync_shared_senders(peers);
    }

    fn handle_peer_frame(
        &self,
        peer_id: &str,
        conn_id: u64,
        frame: LanFrame,
        peers: &mut HashMap<String, PeerRecord>,
        last_published: &mut LanStatus,
    ) {
        let Some(record) = peers.get_mut(peer_id) else {
            return;
        };
        let Some(active) = record.active.as_mut() else {
            return;
        };
        if active.conn_id != conn_id {
            return;
        }

        let now_ms = now_unix_ms();
        record.last_seen_ms = now_ms;
        record.last_seen_instant = Instant::now();

        match frame {
            LanFrame::PushItem { item } => {
                if item.origin_device_id != self.config.device_id {
                    let _ = self.event_tx.send(LanEvent::RemoteItemReceived(item));
                }
            }
            LanFrame::DeleteItem { id } => {
                let _ = self.event_tx.send(LanEvent::RemoteItemDeleted { id });
            }
            LanFrame::Pong { ts_ms } => {
                let rtt_ms = match active.pending_ping.take() {
                    Some((sent_ts, sent_at)) if sent_ts == ts_ms => {
                        sent_at.elapsed().as_millis() as u64
                    }
                    _ => now_ms.saturating_sub(ts_ms).max(0) as u64,
                };
                record.latency_ms = Some(rtt_ms);
                self.sync_shared_senders(peers);
                self.publish_status(peers, last_published);
            }
            LanFrame::Ping { .. }
            | LanFrame::BlobRequest { .. }
            | LanFrame::BlobChunk { .. }
            | LanFrame::BlobNotFound { .. }
            | LanFrame::FileOffer { .. }
            | LanFrame::FileAccept { .. }
            | LanFrame::FileReject { .. }
            | LanFrame::FileChunk { .. }
            | LanFrame::FileComplete { .. }
            | LanFrame::FileCancel { .. }
            | LanFrame::FilePullRequest { .. } => {}
        }
    }

    fn trigger_due_dials(
        &self,
        peers: &HashMap<String, PeerRecord>,
        dial_targets: &mut HashMap<String, DialTarget>,
        coord_tx: &mpsc::UnboundedSender<CoordinatorMsg>,
    ) {
        let now = Instant::now();
        let connected_addrs: HashSet<&str> = peers
            .values()
            .filter(|record| record.active.is_some())
            .map(|record| record.address.as_str())
            .collect();

        let mut in_flight_count = dial_targets.values().filter(|t| t.in_flight).count();
        let mut in_flight_device_ids: HashSet<String> = dial_targets
            .values()
            .filter(|t| t.in_flight)
            .filter_map(|t| t.known_device_id.clone())
            .collect();

        for target in dial_targets.values_mut() {
            if in_flight_count >= MAX_CONCURRENT_DIALS {
                break;
            }
            if target.in_flight || target.next_retry_at > now {
                continue;
            }
            if is_target_connected(target, peers, &connected_addrs) {
                continue;
            }
            if target
                .known_device_id
                .as_ref()
                .is_some_and(|id| in_flight_device_ids.contains(id))
            {
                continue;
            }

            target.in_flight = true;
            in_flight_count += 1;
            if let Some(ref dev_id) = target.known_device_id {
                in_flight_device_ids.insert(dev_id.clone());
            }
            let addr = target.address.clone();
            let source = target.source;
            let tx = coord_tx.clone();
            let local_id = self.config.device_id.clone();
            let local_platform = self.config.platform;
            let local_port = self.listen_port;
            let secret = self.config.pairing_secret.clone();

            tokio::spawn(async move {
                let connect_res =
                    tokio::time::timeout(DIAL_CONNECT_TIMEOUT, TcpStream::connect(&addr)).await;
                match connect_res {
                    Ok(Ok(stream)) => {
                        let resolved_addr = stream.peer_addr().ok();
                        let result = handshake_client(
                            stream,
                            &local_id,
                            local_platform,
                            local_port,
                            &secret,
                            DEFAULT_HANDSHAKE_TIMEOUT,
                        )
                        .await;
                        let _ = tx.send(CoordinatorMsg::OutboundDial {
                            target: addr,
                            source,
                            resolved_addr,
                            result,
                        });
                    }
                    Ok(Err(err)) => {
                        let _ = tx.send(CoordinatorMsg::OutboundDial {
                            target: addr,
                            source,
                            resolved_addr: None,
                            result: Err(LanError::Io(err.to_string())),
                        });
                    }
                    Err(_) => {
                        let _ = tx.send(CoordinatorMsg::OutboundDial {
                            target: addr,
                            source,
                            resolved_addr: None,
                            result: Err(LanError::Timeout("TCP dial timed out".to_string())),
                        });
                    }
                }
            });
        }
    }

    fn run_heartbeat_and_pruning(
        &self,
        peers: &mut HashMap<String, PeerRecord>,
        dial_targets: &mut HashMap<String, DialTarget>,
    ) {
        let now = Instant::now();
        let now_ms = now_unix_ms();
        let timeout_ms = self.config.peer_timeout.as_millis().min(i64::MAX as u128) as i64;
        let ping_timeout = self
            .config
            .heartbeat_interval
            .min(Duration::from_secs(15));

        let mut timed_out_conns = Vec::new();
        for record in peers.values_mut() {
            if let Some(active) = record.active.as_mut() {
                let last_act = active.last_activity_ms.load(Ordering::Acquire);
                record.last_seen_ms = record.last_seen_ms.max(last_act);

                let inactive_for_ms = now_ms.saturating_sub(last_act);
                let ping_expired = active
                    .pending_ping
                    .is_some_and(|(_, sent_at)| now.saturating_duration_since(sent_at) >= ping_timeout);

                if inactive_for_ms >= timeout_ms || ping_expired {
                    timed_out_conns.push(record.device_id.clone());
                } else if active.pending_ping.is_none() {
                    let ts_ms = now_unix_ms();
                    if active.ctrl_tx.try_send(LanFrame::Ping { ts_ms }).is_ok() {
                        active.pending_ping = Some((ts_ms, now));
                    }
                }
            }
        }

        let retry_at = now + Duration::from_millis(INITIAL_RECONNECT_BACKOFF_MS);
        for peer_id in timed_out_conns {
            let mut peer_addr_copy = None;
            if let Some(record) = peers.get_mut(&peer_id)
                && let Some(active) = record.active.take()
            {
                let _ = active.close_tx.send(true);
                self.shared.notify_connection_closed(active.conn_id);
                record.latency_ms = None;
                peer_addr_copy = Some(record.address.clone());
            }
            for target in dial_targets.values_mut() {
                let matches_id = target.known_device_id.as_deref() == Some(peer_id.as_str());
                let matches_addr = peer_addr_copy.as_deref() == Some(target.address.as_str())
                    || target
                        .resolved_addr
                        .map(|a| a.to_string())
                        .as_deref()
                        == peer_addr_copy.as_deref();
                if matches_id || matches_addr {
                    target.attempts = 0;
                    target.next_retry_at = retry_at;
                }
            }
        }

        // Prune disconnected multicast peers and targets after peer_timeout.
        peers.retain(|_, record| {
            record.active.is_some()
                || record.discovered_via == LanDiscoverySource::Manual
                || now.saturating_duration_since(record.last_seen_instant) < self.config.peer_timeout
        });
        dial_targets.retain(|_, target| {
            target.source == LanDiscoverySource::Manual
                || target.in_flight
                || now.saturating_duration_since(target.last_seen_instant) < self.config.peer_timeout
        });

        self.sync_shared_senders(peers);
    }

    fn sync_shared_senders(&self, peers: &HashMap<String, PeerRecord>) {
        if let Ok(mut guard) = self.shared.active_senders.write() {
            guard.clear();
            for record in peers.values() {
                if let Some(active) = record.active.as_ref() {
                    guard.insert(
                        record.device_id.clone(),
                        ActivePeerSender {
                            conn_id: active.conn_id,
                            device_id: record.device_id.clone(),
                            ctrl_tx: active.ctrl_tx.clone(),
                            blob_tx: active.blob_tx.clone(),
                            latency_ms: record.latency_ms,
                        },
                    );
                }
            }
        }
    }

    fn publish_status(&self, peers: &HashMap<String, PeerRecord>, last_published: &mut LanStatus) {
        let mut peer_list: Vec<LanPeerInfo> = peers
            .values()
            .map(|record| {
                let last_seen_ms = record
                    .active
                    .as_ref()
                    .map(|a| record.last_seen_ms.max(a.last_activity_ms.load(Ordering::Acquire)))
                    .unwrap_or(record.last_seen_ms);
                LanPeerInfo {
                    device_id: record.device_id.clone(),
                    platform: record.platform,
                    address: record.address.clone(),
                    connected: record.active.is_some(),
                    latency_ms: if record.active.is_some() {
                        record.latency_ms
                    } else {
                        None
                    },
                    last_seen_ms,
                    discovered_via: record.discovered_via,
                }
            })
            .collect();

        peer_list.sort_by(|left, right| {
            right
                .connected
                .cmp(&left.connected)
                .then_with(|| left.device_id.cmp(&right.device_id))
                .then_with(|| left.address.cmp(&right.address))
        });

        if let Ok(mut snap) = self.shared.peers_snapshot.write() {
            *snap = peer_list.clone();
        }

        let connected_count = peer_list.iter().filter(|p| p.connected).count();
        let next_status = if connected_count > 0 {
            let latency_ms = peer_list
                .iter()
                .filter(|p| p.connected)
                .filter_map(|p| p.latency_ms)
                .min();
            LanStatus::Connected {
                listen_port: self.listen_port,
                latency_ms,
                peers: peer_list,
            }
        } else {
            LanStatus::Listening {
                listen_port: self.listen_port,
                peers: peer_list,
            }
        };

        if !lan_status_semantically_eq(&next_status, last_published) {
            *last_published = next_status.clone();
            let _ = self.status_tx.send(next_status.clone());
            let _ = self.event_tx.send(LanEvent::StatusChanged(next_status));
        } else {
            // Keep the watch channel snapshot fresh (live RTT / last_seen_ms) without
            // broadcasting redundant UI status events on every 30s heartbeat jitter.
            let _ = self.status_tx.send(next_status);
        }
    }
}

fn unauthenticated_multicast_peer_count(peers: &HashMap<String, PeerRecord>) -> usize {
    peers
        .values()
        .filter(|record| {
            record.discovered_via == LanDiscoverySource::Multicast && record.active.is_none()
        })
        .count()
}

fn lan_peer_semantically_eq(left: &LanPeerInfo, right: &LanPeerInfo) -> bool {
    left.device_id == right.device_id
        && left.platform == right.platform
        && left.address == right.address
        && left.connected == right.connected
        && left.latency_ms.is_some() == right.latency_ms.is_some()
        && left.discovered_via == right.discovered_via
}

fn lan_status_semantically_eq(left: &LanStatus, right: &LanStatus) -> bool {
    match (left, right) {
        (LanStatus::Disabled, LanStatus::Disabled) => true,
        (
            LanStatus::Listening {
                listen_port: lp_a,
                peers: peers_a,
            },
            LanStatus::Listening {
                listen_port: lp_b,
                peers: peers_b,
            },
        ) => {
            lp_a == lp_b
                && peers_a.len() == peers_b.len()
                && peers_a
                    .iter()
                    .zip(peers_b.iter())
                    .all(|(a, b)| lan_peer_semantically_eq(a, b))
        }
        (
            LanStatus::Connected {
                listen_port: lp_a,
                latency_ms: lat_a,
                peers: peers_a,
            },
            LanStatus::Connected {
                listen_port: lp_b,
                latency_ms: lat_b,
                peers: peers_b,
            },
        ) => {
            lp_a == lp_b
                && lat_a.is_some() == lat_b.is_some()
                && peers_a.len() == peers_b.len()
                && peers_a
                    .iter()
                    .zip(peers_b.iter())
                    .all(|(a, b)| lan_peer_semantically_eq(a, b))
        }
        (
            LanStatus::Error { message: msg_a },
            LanStatus::Error { message: msg_b },
        ) => msg_a == msg_b,
        _ => false,
    }
}

fn match_target_source(
    dial_targets: &mut HashMap<String, DialTarget>,
    device_id: &str,
    canonical_addr: &str,
    canonical_sock: Option<SocketAddr>,
    default_source: LanDiscoverySource,
) -> LanDiscoverySource {
    for target in dial_targets.values_mut() {
        let matches = target.address == canonical_addr
            || (canonical_sock.is_some() && target.resolved_addr == canonical_sock)
            || target.known_device_id.as_deref() == Some(device_id);
        if matches {
            target.known_device_id = Some(device_id.to_string());
            if let Some(sock) = canonical_sock {
                target.resolved_addr = Some(sock);
            }
            if target.source == LanDiscoverySource::Manual {
                return LanDiscoverySource::Manual;
            }
        }
    }
    default_source
}

fn is_target_connected(
    target: &DialTarget,
    peers: &HashMap<String, PeerRecord>,
    connected_addrs: &HashSet<&str>,
) -> bool {
    if let Some(dev_id) = target.known_device_id.as_deref()
        && peers.get(dev_id).is_some_and(|record| record.active.is_some())
    {
        return true;
    }
    if connected_addrs.contains(target.address.as_str()) {
        return true;
    }
    if let Some(resolved) = target.resolved_addr
        && connected_addrs.contains(resolved.to_string().as_str())
    {
        return true;
    }
    false
}

fn compute_next_dial_wake(
    peers: &HashMap<String, PeerRecord>,
    dial_targets: &HashMap<String, DialTarget>,
) -> Option<Instant> {
    let connected_addrs: HashSet<&str> = peers
        .values()
        .filter(|record| record.active.is_some())
        .map(|record| record.address.as_str())
        .collect();

    dial_targets
        .values()
        .filter(|target| !target.in_flight && !is_target_connected(target, peers, &connected_addrs))
        .map(|target| target.next_retry_at)
        .min()
}

#[allow(clippy::too_many_arguments)]
async fn run_peer_reader(
    peer_id: String,
    conn_id: u64,
    mut reader: EncryptedReader,
    ctrl_tx: mpsc::Sender<LanFrame>,
    blob_tx: mpsc::Sender<LanFrame>,
    coord_tx: mpsc::UnboundedSender<CoordinatorMsg>,
    shared: Arc<SharedState>,
    blob_provider: Arc<dyn LocalBlobProvider>,
    last_activity_ms: Arc<AtomicI64>,
    mut close_rx: watch::Receiver<bool>,
) {
    let blob_sem = Arc::new(Semaphore::new(MAX_CONCURRENT_BLOB_SERVES));
    let blob_queue_sem = Arc::new(Semaphore::new(MAX_QUEUED_BLOB_REQUESTS));

    loop {
        let frame_res = tokio::select! {
            biased;
            _ = wait_shutdown(&mut close_rx) => break,
            res = reader.recv_frame() => res,
        };

        let frame = match frame_res {
            Ok(frame) => frame,
            Err(_) => break,
        };

        last_activity_ms.store(now_unix_ms(), Ordering::Release);

        match frame {
            LanFrame::Ping { ts_ms } => {
                // Reply immediately for accurate sub-ms RTT regardless of coordinator load.
                let _ = ctrl_tx.try_send(LanFrame::Pong { ts_ms });
            }
            LanFrame::BlobChunk {
                request_id,
                sha256,
                offset,
                total_size,
                is_last,
                data,
            } => {
                if let Some(tx) = shared.lookup_blob_sender(conn_id, request_id) {
                    let response = BlobResponse::Chunk {
                        sha256,
                        offset,
                        total_size,
                        is_last,
                        data,
                    };
                    tokio::select! {
                        biased;
                        _ = wait_shutdown(&mut close_rx) => break,
                        _ = tx.send(response) => {}
                    }
                }
            }
            LanFrame::BlobNotFound { request_id, .. } => {
                if let Some(tx) = shared.lookup_blob_sender(conn_id, request_id) {
                    tokio::select! {
                        biased;
                        _ = wait_shutdown(&mut close_rx) => break,
                        _ = tx.send(BlobResponse::NotFound) => {}
                    }
                }
            }
            LanFrame::BlobRequest { request_id, sha256 } => {
                let Ok(queue_permit) = Arc::clone(&blob_queue_sem).try_acquire_owned() else {
                    let _ = ctrl_tx.try_send(LanFrame::BlobNotFound { request_id, sha256 });
                    continue;
                };
                let provider = Arc::clone(&blob_provider);
                let ctrl = ctrl_tx.clone();
                let bulk = blob_tx.clone();
                let sem = Arc::clone(&blob_sem);
                let close = close_rx.clone();
                tokio::spawn(serve_blob_request(
                    request_id,
                    sha256,
                    provider,
                    ctrl,
                    bulk,
                    sem,
                    queue_permit,
                    close,
                ));
            }
            other @ (LanFrame::PushItem { .. }
            | LanFrame::DeleteItem { .. }
            | LanFrame::Pong { .. }) => {
                if coord_tx
                    .send(CoordinatorMsg::PeerFrame {
                        peer_id: peer_id.clone(),
                        conn_id,
                        frame: other,
                    })
                    .is_err()
                {
                    break;
                }
            }
            file_frame if file_frame.is_file_frame() => {
                if let Some(sink) = shared.lookup_file_frame_sink() {
                    let event = LanFileFrameEvent {
                        peer_id: peer_id.clone(),
                        conn_id,
                        frame: file_frame,
                    };
                    tokio::select! {
                        biased;
                        _ = wait_shutdown(&mut close_rx) => break,
                        _ = sink.send(event) => {}
                    }
                }
            }
            _ => {}
        }
    }

    let _ = coord_tx.send(CoordinatorMsg::ConnectionClosed { peer_id, conn_id });
}

async fn run_peer_writer(
    peer_id: String,
    conn_id: u64,
    mut writer: EncryptedWriter,
    mut ctrl_rx: mpsc::Receiver<LanFrame>,
    mut blob_rx: mpsc::Receiver<LanFrame>,
    coord_tx: mpsc::UnboundedSender<CoordinatorMsg>,
    mut close_rx: watch::Receiver<bool>,
) {
    loop {
        let next_frame = tokio::select! {
            biased;
            _ = wait_shutdown(&mut close_rx) => break,
            ctrl = ctrl_rx.recv() => {
                match ctrl {
                    Some(frame) => frame,
                    None => break,
                }
            }
            blob = blob_rx.recv() => {
                match blob {
                    Some(frame) => frame,
                    None => break,
                }
            }
        };

        let send_ok = tokio::select! {
            biased;
            _ = wait_shutdown(&mut close_rx) => false,
            res = writer.send_frame(&next_frame) => res.is_ok(),
        };
        if !send_ok {
            break;
        }
    }

    let _ = tokio::time::timeout(WRITER_SHUTDOWN_TIMEOUT, writer.shutdown()).await;
    let _ = coord_tx.send(CoordinatorMsg::ConnectionClosed { peer_id, conn_id });
}

#[allow(clippy::too_many_arguments)]
async fn serve_blob_request(
    request_id: u64,
    sha256: String,
    provider: Arc<dyn LocalBlobProvider>,
    ctrl_tx: mpsc::Sender<LanFrame>,
    blob_tx: mpsc::Sender<LanFrame>,
    sem: Arc<Semaphore>,
    _queue_permit: OwnedSemaphorePermit,
    mut close_rx: watch::Receiver<bool>,
) {
    let permit = tokio::select! {
        biased;
        _ = wait_shutdown(&mut close_rx) => return,
        res = sem.acquire_owned() => match res {
            Ok(p) => p,
            Err(_) => return,
        },
    };
    let _serve_permit = permit;
    if *close_rx.borrow() {
        return;
    }

    let lookup_sha = sha256.clone();
    let blob_res = tokio::task::spawn_blocking(move || provider.read_blob(&lookup_sha)).await;

    let maybe_bytes = match blob_res {
        Ok(Ok(Some(bytes))) if (bytes.len() as u64) <= MAX_BLOB_BYTES => Some(bytes),
        _ => None,
    };

    let Some(bytes) = maybe_bytes else {
        tokio::select! {
            biased;
            _ = wait_shutdown(&mut close_rx) => {}
            _ = ctrl_tx.send(LanFrame::BlobNotFound { request_id, sha256 }) => {}
        }
        return;
    };

    let total_size = bytes.len() as u64;
    if bytes.is_empty() {
        let frame = LanFrame::BlobChunk {
            request_id,
            sha256,
            offset: 0,
            total_size: 0,
            is_last: true,
            data: Vec::new(),
        };
        tokio::select! {
            biased;
            _ = wait_shutdown(&mut close_rx) => {}
            _ = blob_tx.send(frame) => {}
        }
        return;
    }

    let mut offset: usize = 0;
    while offset < bytes.len() {
        if *close_rx.borrow() {
            return;
        }
        let end = (offset + BLOB_CHUNK_SIZE).min(bytes.len());
        let is_last = end == bytes.len();
        let frame = LanFrame::BlobChunk {
            request_id,
            sha256: sha256.clone(),
            offset: offset as u64,
            total_size,
            is_last,
            data: bytes[offset..end].to_vec(),
        };
        let sent = tokio::select! {
            biased;
            _ = wait_shutdown(&mut close_rx) => false,
            res = blob_tx.send(frame) => res.is_ok(),
        };
        if !sent {
            return;
        }
        offset = end;
    }
}

async fn wait_shutdown(shutdown_rx: &mut watch::Receiver<bool>) {
    if *shutdown_rx.borrow() {
        return;
    }
    while shutdown_rx.changed().await.is_ok() {
        if *shutdown_rx.borrow() {
            return;
        }
    }
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|dur| dur.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tie_break_is_strictly_symmetric_between_any_two_distinct_device_ids() {
        // Connection 1: "alpha" dials "beta" (Outbound for alpha, Inbound for beta).
        assert!(is_preferred_direction(
            "alpha",
            "beta",
            ConnectionDirection::Outbound
        ));
        assert!(is_preferred_direction(
            "beta",
            "alpha",
            ConnectionDirection::Inbound
        ));

        // Connection 2: "beta" dials "alpha" (Outbound for beta, Inbound for alpha).
        assert!(!is_preferred_direction(
            "beta",
            "alpha",
            ConnectionDirection::Outbound
        ));
        assert!(!is_preferred_direction(
            "alpha",
            "beta",
            ConnectionDirection::Inbound
        ));
    }

    #[test]
    fn lan_status_and_peer_info_serialize_cleanly() {
        let peer = LanPeerInfo {
            device_id: "win-desktop".to_string(),
            platform: DevicePlatform::Windows,
            address: "192.168.1.25:48787".to_string(),
            connected: true,
            latency_ms: Some(3),
            last_seen_ms: 1_795_755_000_000,
            discovered_via: LanDiscoverySource::Multicast,
        };
        let status = LanStatus::Connected {
            listen_port: 48787,
            latency_ms: Some(3),
            peers: vec![peer],
        };
        let json = serde_json::to_value(&status).expect("serialize status");
        assert_eq!(json["state"], "connected");
        assert_eq!(json["listen_port"], 48787);
        assert_eq!(json["peers"][0]["discovered_via"], "multicast");
    }

    #[test]
    fn semantic_status_equality_ignores_last_seen_ms_and_rtt_jitter() {
        let peer_t1 = LanPeerInfo {
            device_id: "win-desktop".to_string(),
            platform: DevicePlatform::Windows,
            address: "192.168.1.25:48787".to_string(),
            connected: true,
            latency_ms: Some(3),
            last_seen_ms: 1_795_755_000_000,
            discovered_via: LanDiscoverySource::Multicast,
        };
        let mut peer_t2 = peer_t1.clone();
        peer_t2.last_seen_ms += 30_000;

        let s1 = LanStatus::Connected {
            listen_port: 48787,
            latency_ms: Some(3),
            peers: vec![peer_t1],
        };
        let s2 = LanStatus::Connected {
            listen_port: 48787,
            latency_ms: Some(3),
            peers: vec![peer_t2.clone()],
        };
        assert_ne!(s1, s2);
        assert!(lan_status_semantically_eq(&s1, &s2));

        // Steady-state millisecond RTT jitter (Some(3) -> Some(9)) must NOT emit
        // redundant StatusChanged events on every 30s heartbeat.
        let mut peer_lat = peer_t2.clone();
        peer_lat.latency_ms = Some(9);
        let s3 = LanStatus::Connected {
            listen_port: 48787,
            latency_ms: Some(9),
            peers: vec![peer_lat],
        };
        assert!(lan_status_semantically_eq(&s1, &s3));

        // Initial RTT population (None -> Some) MUST still count as a semantic change.
        let mut peer_no_rtt = peer_t2;
        peer_no_rtt.latency_ms = None;
        let s_initial = LanStatus::Connected {
            listen_port: 48787,
            latency_ms: None,
            peers: vec![peer_no_rtt],
        };
        assert!(!lan_status_semantically_eq(&s_initial, &s1));
    }

    #[test]
    fn bounded_pending_blob_channel_enforces_capacity_limit() {
        let shared = SharedState::new();
        let (tx, _rx) = mpsc::channel(PENDING_BLOB_CHANNEL_CAPACITY);
        shared
            .pending_blobs
            .lock()
            .expect("lock")
            .insert((1, 42), tx);

        let sender = shared.lookup_blob_sender(1, 42).expect("sender");
        for _ in 0..PENDING_BLOB_CHANNEL_CAPACITY {
            assert!(sender.try_send(BlobResponse::NotFound).is_ok());
        }
        // Capacity + 1 must apply backpressure instead of growing unboundedly.
        assert!(sender.try_send(BlobResponse::NotFound).is_err());
    }

    #[test]
    fn unauthenticated_multicast_peer_count_excludes_manual_and_connected_peers() {
        let now = Instant::now();
        let mut peers = HashMap::new();
        for idx in 0..MAX_DISCOVERED_PEERS {
            peers.insert(
                format!("mcast-{idx}"),
                PeerRecord {
                    device_id: format!("mcast-{idx}"),
                    platform: DevicePlatform::Linux,
                    address: format!("192.168.1.{}:48787", (idx % 200) + 10),
                    discovered_via: LanDiscoverySource::Multicast,
                    latency_ms: None,
                    last_seen_ms: 0,
                    last_seen_instant: now,
                    active: None,
                },
            );
        }
        peers.insert(
            "manual-peer".to_string(),
            PeerRecord {
                device_id: "manual-peer".to_string(),
                platform: DevicePlatform::Macos,
                address: "10.0.0.5:48787".to_string(),
                discovered_via: LanDiscoverySource::Manual,
                latency_ms: None,
                last_seen_ms: 0,
                last_seen_instant: now,
                active: None,
            },
        );
        assert_eq!(unauthenticated_multicast_peer_count(&peers), MAX_DISCOVERED_PEERS);
    }
}
