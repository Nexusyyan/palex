//! Low-memory private clipboard relay server for Palex cross-device sync.

pub mod auth;
pub mod config;
pub mod error;
pub mod http;
pub mod hub;
pub mod storage;
pub mod sweeper;
pub mod ws;

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;

pub use crate::config::{
    DEFAULT_BIND_ADDR, DEFAULT_DATA_DIR, DEFAULT_HELLO_TIMEOUT_SECS, DEFAULT_MAX_BLOB_MB,
    DEFAULT_SWEEP_INTERVAL_SECS, DEFAULT_TTL_DAYS, DEFAULT_UPLOAD_IDLE_TIMEOUT_SECS,
    DEFAULT_UPLOAD_TOTAL_TIMEOUT_SECS, PLACEHOLDER_TOKEN, RelayConfig,
};
pub use crate::error::{ErrorBody, RelayError};
pub use crate::http::{BlobUploadResponse, HealthResponse};
pub use crate::storage::{BlobMeta, SweepReport, is_valid_sha256_hex};

use crate::auth::TokenVerifier;
use crate::hub::Hub;
use crate::storage::{RelayStore, now_unix_ms};

/// Shared internal state accessed by HTTP handlers, WebSocket sessions, and sweeper tasks.
pub(crate) struct RelayState {
    pub(crate) config: RelayConfig,
    pub(crate) verifier: TokenVerifier,
    pub(crate) store: Arc<RelayStore>,
    pub(crate) hub: Arc<Hub>,
    shutdown_tx: watch::Sender<bool>,
}

impl RelayState {
    pub(crate) fn subscribe_shutdown(&self) -> watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }

    pub(crate) fn trigger_shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }
}

/// Resolves as soon as the shutdown watch channel is `true` (including if already `true`),
/// dropping the non-`Send` `watch::Ref` guard immediately so callers remain `Send` in `select!`.
pub(crate) async fn wait_for_shutdown(rx: &mut watch::Receiver<bool>) {
    let _ = rx.wait_for(|&flag| flag).await;
}

/// Cloneable cooperative shutdown handle for a running relay instance.
#[derive(Clone)]
pub struct RelayShutdown {
    shutdown_tx: watch::Sender<bool>,
}

impl RelayShutdown {
    /// Signals the HTTP/WebSocket server and background sweeper to shut down cleanly.
    pub fn trigger(&self) {
        let _ = self.shutdown_tx.send(true);
    }
}

/// Constructed relay server holding opened SQLite WAL storage and WebSocket broadcast hub.
#[derive(Clone)]
pub struct RelayServer {
    state: Arc<RelayState>,
}

impl RelayServer {
    /// Validates configuration and initializes SQLite WAL database and blob storage directory.
    pub fn open(config: RelayConfig) -> Result<Self, RelayError> {
        config.validate()?;
        let verifier = TokenVerifier::new(&config.bearer_token)?;
        let store = Arc::new(RelayStore::open(
            &config.data_dir,
            config.max_blob_bytes,
            config.ttl,
        )?);
        let hub = Arc::new(Hub::new());
        let (shutdown_tx, _) = watch::channel(false);

        Ok(Self {
            state: Arc::new(RelayState {
                config,
                verifier,
                store,
                hub,
                shutdown_tx,
            }),
        })
    }

    /// Builds the Axum router serving `/health`, `/v1/ws`, and `/v1/blobs/{sha256}`.
    pub fn router(&self) -> Router {
        build_router(self)
    }

    /// Returns a cloneable shutdown handle bound to this server instance.
    pub fn shutdown_handle(&self) -> RelayShutdown {
        RelayShutdown {
            shutdown_tx: self.state.shutdown_tx.clone(),
        }
    }

    /// Returns the server's current authoritative monotonic sequence number.
    pub fn latest_seq(&self) -> Result<u64, RelayError> {
        self.state.store.latest_seq()
    }

    /// Returns the count of distinct connected WebSocket devices.
    pub fn connected_devices(&self) -> usize {
        self.state.hub.connected_devices()
    }

    /// Runs an immediate synchronous TTL and orphan-blob sweep using current wall-clock time.
    pub fn sweep_now(&self) -> Result<SweepReport, RelayError> {
        self.state.store.sweep_expired(now_unix_ms())
    }

    /// Runs a TTL and orphan-blob sweep evaluated at an explicit Unix millisecond timestamp.
    pub fn sweep_at(&self, now_ms: i64) -> Result<SweepReport, RelayError> {
        self.state.store.sweep_expired(now_ms)
    }
}

/// Builds the Axum router for an initialized [`RelayServer`].
pub fn build_router(server: &RelayServer) -> Router {
    http::build_router_from_state(Arc::clone(&server.state))
}

/// Handle to a live background relay server started by [`start_server`].
pub struct RunningRelay {
    addr: SocketAddr,
    server: RelayServer,
    server_task: JoinHandle<Result<(), std::io::Error>>,
    sweeper_task: JoinHandle<()>,
}

impl RunningRelay {
    /// Returns the actual bound TCP socket address (useful when binding `127.0.0.1:0`).
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Returns a reference to the underlying [`RelayServer`].
    pub fn server(&self) -> &RelayServer {
        &self.server
    }

    /// Returns a cloneable shutdown handle that stops the server and background sweeper.
    pub fn shutdown_handle(&self) -> RelayShutdown {
        self.server.shutdown_handle()
    }

    /// Signals cooperative shutdown and awaits clean termination of server and sweeper tasks.
    pub async fn shutdown(self) -> Result<(), RelayError> {
        self.server.state.trigger_shutdown();

        self.sweeper_task
            .await
            .map_err(|err| RelayError::TaskJoin(err.to_string()))?;

        let serve_res = self
            .server_task
            .await
            .map_err(|err| RelayError::TaskJoin(err.to_string()))?;
        serve_res?;
        Ok(())
    }
}

/// Starts a full relay server (TCP listener, Axum HTTP/WS router, and periodic TTL sweeper).
pub async fn start_server(config: RelayConfig) -> Result<RunningRelay, RelayError> {
    let bind_addr = config.bind_addr;
    let sweep_interval = config.sweep_interval;

    let server = RelayServer::open(config)?;
    let listener = TcpListener::bind(bind_addr).await?;
    let addr = listener.local_addr()?;

    let sweeper_task = sweeper::spawn_sweeper(
        Arc::clone(&server.state.store),
        sweep_interval,
        server.state.subscribe_shutdown(),
    );

    let router = build_router(&server);
    let mut serve_shutdown_rx = server.state.subscribe_shutdown();
    let server_task = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                let _ = serve_shutdown_rx.wait_for(|&flag| flag).await;
            })
            .await
    });

    Ok(RunningRelay {
        addr,
        server,
        server_task,
        sweeper_task,
    })
}
