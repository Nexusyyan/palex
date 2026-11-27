//! Lazy-spawn NDJSON JSON-RPC 2.0 child process runtime for Tier 2 external plugins.
//!
//! Guarantees:
//! - Zero subprocesses spawned at discovery or idle rest.
//! - Explicit per-request timeouts, mid-flight `cancel` notifications, and 512 KiB line caps.
//! - Single lightweight idle TTL reaper per live process (zero background tasks when stopped).
//! - Consecutive failure circuit breaker tripping to [`ProviderHealth::Degraded`].

use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use async_trait::async_trait;
use palex_plugin_api::{
    ExecuteContext, HostContext, HostEffect, PluginError, ProviderHealth, ProviderManifest,
    ProviderResultItem, RpcRequest, RpcResponse, SearchContext, SearchProvider,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio::sync::{Mutex as AsyncMutex, Notify, oneshot};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::manifest::{SUPPORTED_API_VERSION, ValidatedPluginManifest};

/// Maximum single NDJSON response line accepted from an external plugin (512 KiB).
pub const MAX_RESPONSE_LINE_BYTES: usize = 512 * 1024;

/// Maximum stderr line bytes retained while draining child stderr.
const MAX_STDERR_LINE_BYTES: usize = 4 * 1024;

/// Maximum characters stored for the latest stderr snippet in diagnostics.
const MAX_STDERR_SNIPPET_CHARS: usize = 256;

/// Grace period given to the `shutdown` RPC before terminating the child process (ms).
pub const SHUTDOWN_GRACE_MS: u64 = 300;

/// Brief post-EOF wait before issuing SIGKILL / TerminateProcess (ms).
const EOF_EXIT_GRACE_MS: u64 = 100;

/// Timeout for best-effort `cancel` notification writes (ms).
const CANCEL_WRITE_TIMEOUT_MS: u64 = 150;

/// Minimum timeout budget for the one-time cold-spawn `initialize` handshake (ms).
const INIT_MIN_TIMEOUT_MS: u64 = 2_000;

/// Consecutive crash/timeout failures required to trip the circuit breaker.
pub const CIRCUIT_BREAKER_THRESHOLD: u32 = 3;

type PendingMap = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<RpcResponse, PluginError>>>>>;

enum RpcCallOutcome {
    Ok(Value),
    RpcAppError(PluginError),
    Cancelled,
    Fatal(PluginError),
}

struct LiveSession {
    plugin_id: String,
    generation: u64,
    in_flight: AtomicUsize,
    last_activity: Mutex<Instant>,
    activity_notify: Arc<Notify>,
    reap_cancel: CancellationToken,
    dead: AtomicBool,
    shutting_down: AtomicBool,
    next_rpc_id: AtomicU64,
    stdin: AsyncMutex<Option<ChildStdin>>,
    child: AsyncMutex<Option<Child>>,
    pending: PendingMap,
    last_stderr: Arc<Mutex<Option<String>>>,
    reader_task: AsyncMutex<Option<JoinHandle<()>>>,
    stderr_task: AsyncMutex<Option<JoinHandle<()>>>,
}

impl LiveSession {
    fn is_dead(&self) -> bool {
        self.dead.load(Ordering::SeqCst)
    }

    fn touch_activity(&self) {
        let mut guard = self
            .last_activity
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = Instant::now();
    }

    fn last_activity_instant(&self) -> Instant {
        *self
            .last_activity
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn last_stderr_snippet(&self) -> Option<String> {
        self.last_stderr
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    async fn write_ndjson(&self, req: &RpcRequest) -> Result<(), PluginError> {
        let mut payload = serde_json::to_string(req)?;
        payload.push('\n');

        let mut stdin_guard = self.stdin.lock().await;
        let Some(stdin) = stdin_guard.as_mut() else {
            return Err(PluginError::Rpc("plugin stdin is closed".to_string()));
        };
        stdin.write_all(payload.as_bytes()).await.map_err(|err| {
            PluginError::Rpc(format!("failed writing to plugin '{}': {err}", self.plugin_id))
        })?;
        stdin.flush().await.map_err(|err| {
            PluginError::Rpc(format!("failed flushing stdin for '{}': {err}", self.plugin_id))
        })?;
        Ok(())
    }

    async fn send_cancel_notification(&self, query_id: u64) {
        let notif = RpcRequest::notification("cancel", Some(json!({ "queryId": query_id })));
        let _ = tokio::time::timeout(
            Duration::from_millis(CANCEL_WRITE_TIMEOUT_MS),
            self.write_ndjson(&notif),
        )
        .await;
    }

    async fn call_rpc(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
        cancel: Option<&CancellationToken>,
        cancel_query_id: Option<u64>,
    ) -> RpcCallOutcome {
        if let Some(token) = cancel
            && token.is_cancelled()
        {
            return RpcCallOutcome::Cancelled;
        }

        let rpc_id = self.next_rpc_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut map = self
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            map.insert(rpc_id, tx);
        }

        let req = RpcRequest::new(rpc_id, method, Some(params));
        if let Err(err) = self.write_ndjson(&req).await {
            self.remove_pending(rpc_id);
            return RpcCallOutcome::Fatal(self.enrich_error(err));
        }

        let timeout_ms = timeout.as_millis().min(u128::from(u64::MAX)) as u64;
        let sleep = tokio::time::sleep(timeout);
        tokio::pin!(sleep);

        let recv_outcome = if let Some(token) = cancel {
            tokio::select! {
                res = rx => WaitRecv::Response(res),
                _ = token.cancelled() => WaitRecv::Cancelled,
                _ = &mut sleep => WaitRecv::TimedOut,
            }
        } else {
            tokio::select! {
                res = rx => WaitRecv::Response(res),
                _ = &mut sleep => WaitRecv::TimedOut,
            }
        };

        match recv_outcome {
            WaitRecv::Cancelled => {
                self.remove_pending(rpc_id);
                if let Some(query_id) = cancel_query_id {
                    self.send_cancel_notification(query_id).await;
                }
                RpcCallOutcome::Cancelled
            }
            WaitRecv::TimedOut => {
                self.remove_pending(rpc_id);
                RpcCallOutcome::Fatal(PluginError::Timeout(timeout_ms))
            }
            WaitRecv::Response(Ok(Ok(response))) => match response.into_result() {
                Ok(val) => RpcCallOutcome::Ok(val),
                Err(rpc_err) => RpcCallOutcome::RpcAppError(rpc_err),
            },
            WaitRecv::Response(Ok(Err(err))) => RpcCallOutcome::Fatal(self.enrich_error(err)),
            WaitRecv::Response(Err(_closed)) => {
                let err = PluginError::Rpc(format!(
                    "plugin '{}' exited before responding to '{method}'",
                    self.plugin_id
                ));
                RpcCallOutcome::Fatal(self.enrich_error(err))
            }
        }
    }

    fn remove_pending(&self, rpc_id: u64) {
        let mut map = self
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.remove(&rpc_id);
    }

    fn fail_all_pending(&self, reason: &str) {
        let drained: Vec<oneshot::Sender<Result<RpcResponse, PluginError>>> = {
            let mut map = self
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            map.drain().map(|(_, tx)| tx).collect()
        };
        for tx in drained {
            let _ = tx.send(Err(PluginError::Rpc(reason.to_string())));
        }
    }

    fn enrich_error(&self, err: PluginError) -> PluginError {
        let Some(stderr) = self.last_stderr_snippet() else {
            return err;
        };
        match err {
            PluginError::Rpc(msg) if !msg.contains(&stderr) => {
                PluginError::Rpc(format!("{msg} (stderr: {stderr})"))
            }
            other => other,
        }
    }

    async fn graceful_shutdown(&self) {
        let already_shutting_down = self.shutting_down.swap(true, Ordering::SeqCst);
        self.dead.store(true, Ordering::SeqCst);
        self.reap_cancel.cancel();

        if !already_shutting_down {
            let _ = self
                .call_rpc(
                    "shutdown",
                    json!({}),
                    Duration::from_millis(SHUTDOWN_GRACE_MS),
                    None,
                    None,
                )
                .await;
        }

        // Closing stdin signals EOF cleanly if the process is still reading lines.
        {
            let mut stdin_guard = self.stdin.lock().await;
            let _ = stdin_guard.take();
        }

        self.terminate_and_reap_child(true).await;
    }

    async fn force_kill_and_reap(&self) {
        self.shutting_down.store(true, Ordering::SeqCst);
        self.dead.store(true, Ordering::SeqCst);
        self.reap_cancel.cancel();

        {
            let mut stdin_guard = self.stdin.lock().await;
            let _ = stdin_guard.take();
        }

        self.terminate_and_reap_child(false).await;
    }

    async fn terminate_and_reap_child(&self, allow_eof_grace: bool) {
        self.fail_all_pending("plugin process terminated");

        let child_opt = {
            let mut child_guard = self.child.lock().await;
            child_guard.take()
        };

        if let Some(mut child) = child_opt {
            let exited = matches!(child.try_wait(), Ok(Some(_)));
            if !exited {
                let exited_gracefully = if allow_eof_grace {
                    tokio::time::timeout(Duration::from_millis(EOF_EXIT_GRACE_MS), child.wait())
                        .await
                        .is_ok()
                } else {
                    false
                };
                if !exited_gracefully {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                }
            }
        }

        if let Some(handle) = self.reader_task.lock().await.take() {
            handle.abort();
            let _ = handle.await;
        }
        if let Some(handle) = self.stderr_task.lock().await.take() {
            handle.abort();
            let _ = handle.await;
        }
    }
}

enum WaitRecv {
    Response(Result<Result<RpcResponse, PluginError>, oneshot::error::RecvError>),
    Cancelled,
    TimedOut,
}

/// RAII guard tracking an in-flight RPC call on a [`LiveSession`].
///
/// Guarantees `last_activity` is updated before `in_flight` returns to zero,
/// even if the caller's future is cancelled or dropped mid-flight.
struct InFlightGuard {
    session: Arc<LiveSession>,
}

impl InFlightGuard {
    fn acquire(session: Arc<LiveSession>) -> Self {
        session.in_flight.fetch_add(1, Ordering::SeqCst);
        session.touch_activity();
        Self { session }
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.session.touch_activity();
        let prev = self.session.in_flight.fetch_sub(1, Ordering::SeqCst);
        if prev == 1 {
            self.session.activity_notify.notify_one();
        }
    }
}

struct ProviderState {
    live: Option<Arc<LiveSession>>,
    generation: u64,
    consecutive_failures: u32,
    degraded_reason: Option<String>,
    disabled: bool,
    config: Value,
}

struct ProviderInner {
    validated: ValidatedPluginManifest,
    idle_timeout: Duration,
    request_timeout: Duration,
    spawn_lock: AsyncMutex<()>,
    state: Mutex<ProviderState>,
}

impl Drop for ProviderInner {
    fn drop(&mut self) {
        if let Ok(state) = self.state.lock()
            && let Some(live) = state.live.as_ref()
        {
            live.dead.store(true, Ordering::SeqCst);
            live.reap_cancel.cancel();
        }
    }
}

impl ProviderInner {
    fn mark_success(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.consecutive_failures = 0;
    }

    async fn record_failure(&self, detail: &str, failed_generation: Option<u64>) {
        let taken = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.consecutive_failures = state.consecutive_failures.saturating_add(1);
            if state.consecutive_failures >= CIRCUIT_BREAKER_THRESHOLD {
                state.degraded_reason = Some(format!(
                    "circuit breaker open after {} consecutive failures: {detail}",
                    state.consecutive_failures
                ));
            }
            match failed_generation {
                Some(gen_id)
                    if state
                        .live
                        .as_ref()
                        .is_some_and(|session| session.generation == gen_id) =>
                {
                    state.live.take()
                }
                _ => None,
            }
        };

        if let Some(session) = taken {
            session.force_kill_and_reap().await;
        }
    }

    fn detach_if_generation(&self, generation: u64) -> Option<Arc<LiveSession>> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state
            .live
            .as_ref()
            .is_some_and(|session| session.generation == generation)
        {
            state.live.take()
        } else {
            None
        }
    }
}

/// Tier 2 external process search provider backed by NDJSON JSON-RPC 2.0 over stdio.
pub struct ExternalPluginProvider {
    provider_manifest: ProviderManifest,
    inner: Arc<ProviderInner>,
}

impl ExternalPluginProvider {
    /// Creates a new lazy external plugin provider. Does NOT spawn any child process.
    pub fn new(
        validated: ValidatedPluginManifest,
        config: Value,
        disabled: bool,
    ) -> Self {
        let provider_manifest = validated.manifest.to_provider_manifest();
        let idle_timeout = Duration::from_millis(validated.manifest.idle_timeout_ms);
        let request_timeout = Duration::from_millis(validated.manifest.timeout_ms);
        let normalized_config = if config.is_object() {
            config
        } else {
            json!({})
        };

        Self {
            provider_manifest,
            inner: Arc::new(ProviderInner {
                validated,
                idle_timeout,
                request_timeout,
                spawn_lock: AsyncMutex::new(()),
                state: Mutex::new(ProviderState {
                    live: None,
                    generation: 0,
                    consecutive_failures: 0,
                    degraded_reason: None,
                    disabled,
                    config: normalized_config,
                }),
            }),
        }
    }

    /// Overrides the idle TTL reap timeout (primarily for fast integration tests).
    pub fn with_idle_timeout_override(mut self, timeout: Duration) -> Self {
        let inner = Arc::get_mut(&mut self.inner)
            .expect("with_idle_timeout_override must be called before sharing provider");
        inner.idle_timeout = timeout;
        self
    }

    /// Returns the validated plugin directory path.
    pub fn plugin_dir(&self) -> &Path {
        &self.inner.validated.plugin_dir
    }

    /// Returns the validated canonical executable entry path.
    pub fn entry_path(&self) -> &Path {
        &self.inner.validated.entry_path
    }

    /// Returns `true` when this plugin has a live child process currently running.
    pub fn is_running(&self) -> bool {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state
            .live
            .as_ref()
            .is_some_and(|session| !session.is_dead())
    }

    /// Returns `true` when this plugin is disabled by configuration.
    pub fn is_disabled(&self) -> bool {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .disabled
    }

    /// Enables or disables the plugin; disabling also shuts down any live child process.
    pub async fn set_disabled(&self, disabled: bool) {
        let taken = {
            let mut state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.disabled = disabled;
            if disabled { state.live.take() } else { None }
        };
        if let Some(session) = taken {
            session.graceful_shutdown().await;
        }
    }

    /// Resets the failure counter and clears a tripped circuit breaker back to `Ready`.
    pub fn reset_circuit_breaker(&self) {
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.consecutive_failures = 0;
        state.degraded_reason = None;
    }

    /// Returns the current synchronous [`ProviderHealth`] snapshot.
    pub fn current_health(&self) -> ProviderHealth {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.disabled {
            return ProviderHealth::Disabled;
        }
        if let Some(reason) = state.degraded_reason.as_ref() {
            return ProviderHealth::Degraded {
                reason: reason.clone(),
            };
        }
        let detail = if state
            .live
            .as_ref()
            .is_some_and(|session| !session.is_dead())
        {
            "running"
        } else {
            "idle"
        };
        ProviderHealth::Ready {
            detail: Some(detail.to_string()),
        }
    }

    async fn acquire_session(&self) -> Result<(Arc<LiveSession>, InFlightGuard), PluginError> {
        // Fast path: reuse existing healthy child process without waiting on spawn_lock.
        {
            let state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.disabled {
                return Err(PluginError::Unavailable(format!(
                    "plugin '{}' is disabled",
                    self.provider_manifest.id
                )));
            }
            if let Some(reason) = state.degraded_reason.as_ref() {
                return Err(PluginError::Unavailable(reason.clone()));
            }
            if let Some(session) = state.live.as_ref()
                && !session.is_dead()
            {
                let guard = InFlightGuard::acquire(Arc::clone(session));
                return Ok((Arc::clone(session), guard));
            }
        }

        // Slow path: serialize lazy spawn + initialize handshake.
        let _spawn_guard = self.inner.spawn_lock.lock().await;

        let (next_gen, config) = {
            let mut state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.disabled {
                return Err(PluginError::Unavailable(format!(
                    "plugin '{}' is disabled",
                    self.provider_manifest.id
                )));
            }
            if let Some(reason) = state.degraded_reason.as_ref() {
                return Err(PluginError::Unavailable(reason.clone()));
            }
            if let Some(session) = state.live.as_ref() {
                if !session.is_dead() {
                    let guard = InFlightGuard::acquire(Arc::clone(session));
                    return Ok((Arc::clone(session), guard));
                }
                let _ = state.live.take();
            }
            (state.generation.saturating_add(1), state.config.clone())
        };

        let session = self.spawn_and_initialize(next_gen, config).await?;

        let guard = {
            let mut state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.disabled {
                None
            } else {
                state.generation = next_gen;
                let guard = InFlightGuard::acquire(Arc::clone(&session));
                state.live = Some(Arc::clone(&session));
                Some(guard)
            }
        };
        let Some(guard) = guard else {
            session.graceful_shutdown().await;
            return Err(PluginError::Unavailable(format!(
                "plugin '{}' is disabled",
                self.provider_manifest.id
            )));
        };

        spawn_idle_reaper(
            Arc::downgrade(&self.inner),
            next_gen,
            self.inner.idle_timeout,
            session.reap_cancel.clone(),
            Arc::clone(&session.activity_notify),
        );

        Ok((session, guard))
    }

    async fn spawn_and_initialize(
        &self,
        generation: u64,
        config: Value,
    ) -> Result<Arc<LiveSession>, PluginError> {
        let mut cmd = Command::new(&self.inner.validated.entry_path);
        cmd.args(&self.inner.validated.manifest.args)
            .current_dir(&self.inner.validated.plugin_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        #[cfg(target_os = "windows")]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(err) => {
                let plugin_err = PluginError::Rpc(format!(
                    "failed to spawn plugin '{}': {err}",
                    self.provider_manifest.id
                ));
                self.inner.record_failure(&plugin_err.to_string(), None).await;
                return Err(plugin_err);
            }
        };

        let Some(stdin) = child.stdin.take() else {
            let _ = child.kill().await;
            let _ = child.wait().await;
            let err = PluginError::Rpc("failed to capture plugin stdin".to_string());
            self.inner.record_failure(&err.to_string(), None).await;
            return Err(err);
        };
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill().await;
            let _ = child.wait().await;
            let err = PluginError::Rpc("failed to capture plugin stdout".to_string());
            self.inner.record_failure(&err.to_string(), None).await;
            return Err(err);
        };
        let Some(stderr) = child.stderr.take() else {
            let _ = child.kill().await;
            let _ = child.wait().await;
            let err = PluginError::Rpc("failed to capture plugin stderr".to_string());
            self.inner.record_failure(&err.to_string(), None).await;
            return Err(err);
        };

        let session = Arc::new(LiveSession {
            plugin_id: self.provider_manifest.id.clone(),
            generation,
            in_flight: AtomicUsize::new(0),
            last_activity: Mutex::new(Instant::now()),
            activity_notify: Arc::new(Notify::new()),
            reap_cancel: CancellationToken::new(),
            dead: AtomicBool::new(false),
            shutting_down: AtomicBool::new(false),
            next_rpc_id: AtomicU64::new(1),
            stdin: AsyncMutex::new(Some(stdin)),
            child: AsyncMutex::new(Some(child)),
            pending: Arc::new(Mutex::new(HashMap::new())),
            last_stderr: Arc::new(Mutex::new(None)),
            reader_task: AsyncMutex::new(None),
            stderr_task: AsyncMutex::new(None),
        });

        let stderr_handle = spawn_stderr_drainer(
            stderr,
            Arc::clone(&session.last_stderr),
        );
        let reader_handle = spawn_stdout_reader(
            stdout,
            Arc::downgrade(&session),
            Arc::downgrade(&self.inner),
            generation,
        );

        *session.stderr_task.lock().await = Some(stderr_handle);
        *session.reader_task.lock().await = Some(reader_handle);

        let init_params = json!({
            "pluginId": self.provider_manifest.id,
            "apiVersion": SUPPORTED_API_VERSION,
            "config": config,
        });
        let init_timeout = self
            .inner
            .request_timeout
            .max(Duration::from_millis(INIT_MIN_TIMEOUT_MS));

        match session
            .call_rpc("initialize", init_params, init_timeout, None, None)
            .await
        {
            RpcCallOutcome::Ok(_) => Ok(session),
            RpcCallOutcome::RpcAppError(err) | RpcCallOutcome::Fatal(err) => {
                let enriched = session.enrich_error(err);
                session.force_kill_and_reap().await;
                self.inner.record_failure(&enriched.to_string(), None).await;
                Err(enriched)
            }
            RpcCallOutcome::Cancelled => {
                session.force_kill_and_reap().await;
                Err(PluginError::Cancelled)
            }
        }
    }

    async fn shutdown_internal(&self) {
        let _spawn_guard = self.inner.spawn_lock.lock().await;
        let taken = {
            let mut state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.live.take()
        };
        if let Some(session) = taken {
            session.graceful_shutdown().await;
        }
    }
}

#[async_trait]
impl SearchProvider for ExternalPluginProvider {
    fn manifest(&self) -> &ProviderManifest {
        &self.provider_manifest
    }

    async fn search(
        &self,
        ctx: &SearchContext,
        _host: &dyn HostContext,
    ) -> Result<Vec<ProviderResultItem>, PluginError> {
        if ctx.cancel.is_cancelled() {
            return Err(PluginError::Cancelled);
        }

        let (session, _in_flight) = self.acquire_session().await?;

        let params = json!({
            "queryId": ctx.query_id,
            "rawQuery": ctx.raw_query,
            "scopedQuery": ctx.scoped_query,
            "limit": ctx.limit,
        });

        let outcome = session
            .call_rpc(
                "query",
                params,
                self.inner.request_timeout,
                Some(&ctx.cancel),
                Some(ctx.query_id),
            )
            .await;

        match outcome {
            RpcCallOutcome::Ok(result_value) => {
                let items_val = if result_value.is_array() {
                    result_value
                } else {
                    result_value
                        .get("items")
                        .cloned()
                        .unwrap_or_else(|| Value::Array(Vec::new()))
                };
                let mut items: Vec<ProviderResultItem> =
                    serde_json::from_value(items_val).map_err(|err| {
                        PluginError::Rpc(format!(
                            "invalid query result items from '{}': {err}",
                            self.provider_manifest.id
                        ))
                    })?;

                for item in &mut items {
                    item.provider_id = self.provider_manifest.id.clone();
                }
                if ctx.limit > 0 && items.len() > ctx.limit {
                    items.truncate(ctx.limit);
                }

                self.inner.mark_success();
                Ok(items)
            }
            RpcCallOutcome::Cancelled => Err(PluginError::Cancelled),
            RpcCallOutcome::RpcAppError(err) => Err(err),
            RpcCallOutcome::Fatal(err) => {
                drop(_in_flight);
                self.inner
                    .record_failure(&err.to_string(), Some(session.generation))
                    .await;
                Err(err)
            }
        }
    }

    async fn execute(
        &self,
        ctx: &ExecuteContext,
        _host: &dyn HostContext,
    ) -> Result<HostEffect, PluginError> {
        let (session, _in_flight) = self.acquire_session().await?;

        let params = json!({
            "actionId": ctx.action_id,
            "payload": ctx.payload,
            "confirmed": ctx.confirmed,
        });

        let outcome = session
            .call_rpc("execute", params, self.inner.request_timeout, None, None)
            .await;

        match outcome {
            RpcCallOutcome::Ok(result_value) => {
                let effect_val = if result_value.get("kind").is_some() {
                    result_value
                } else if let Some(wrapped) = result_value.get("effect") {
                    wrapped.clone()
                } else {
                    result_value
                };

                let effect: HostEffect = serde_json::from_value(effect_val).map_err(|err| {
                    PluginError::Rpc(format!(
                        "invalid execute HostEffect from '{}': {err}",
                        self.provider_manifest.id
                    ))
                })?;

                self.inner.mark_success();
                Ok(effect)
            }
            RpcCallOutcome::Cancelled => Err(PluginError::Cancelled),
            RpcCallOutcome::RpcAppError(err) => Err(err),
            RpcCallOutcome::Fatal(err) => {
                drop(_in_flight);
                self.inner
                    .record_failure(&err.to_string(), Some(session.generation))
                    .await;
                Err(err)
            }
        }
    }

    async fn health(&self, _host: &dyn HostContext) -> ProviderHealth {
        self.current_health()
    }

    async fn shutdown(&self) {
        self.shutdown_internal().await;
    }
}

fn spawn_stdout_reader(
    stdout: ChildStdout,
    session_weak: Weak<LiveSession>,
    inner_weak: Weak<ProviderInner>,
    generation: u64,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut reader = BufReader::new(stdout);
        loop {
            match read_bounded_line(&mut reader, MAX_RESPONSE_LINE_BYTES).await {
                Ok(Some(line)) => {
                    if line.trim().is_empty() {
                        continue;
                    }
                    let Some(session) = session_weak.upgrade() else {
                        return;
                    };
                    match serde_json::from_str::<RpcResponse>(&line) {
                        Ok(resp) => {
                            if let Some(id) = resp.id.as_ref().and_then(Value::as_u64) {
                                let sender = {
                                    let mut map = session
                                        .pending
                                        .lock()
                                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                                    map.remove(&id)
                                };
                                if let Some(tx) = sender {
                                    let _ = tx.send(Ok(resp));
                                }
                            }
                        }
                        Err(err) => {
                            let reason = format!("malformed json-rpc response: {err}");
                            session.dead.store(true, Ordering::SeqCst);
                            session.reap_cancel.cancel();
                            session.fail_all_pending(&reason);
                            if let Some(inner) = inner_weak.upgrade() {
                                let _ = inner.detach_if_generation(generation);
                            }
                            return;
                        }
                    }
                }
                Ok(None) => {
                    if let Some(session) = session_weak.upgrade() {
                        session.dead.store(true, Ordering::SeqCst);
                        session.reap_cancel.cancel();
                        if !session.shutting_down.load(Ordering::SeqCst) {
                            session.fail_all_pending("plugin stdout closed unexpectedly");
                            if let Some(inner) = inner_weak.upgrade() {
                                let _ = inner.detach_if_generation(generation);
                            }
                        }
                    }
                    return;
                }
                Err(err) => {
                    if let Some(session) = session_weak.upgrade() {
                        session.dead.store(true, Ordering::SeqCst);
                        session.reap_cancel.cancel();
                        session.fail_all_pending(&err.to_string());
                        if let Some(inner) = inner_weak.upgrade() {
                            let _ = inner.detach_if_generation(generation);
                        }
                    }
                    return;
                }
            }
        }
    })
}

fn spawn_stderr_drainer(
    stderr: ChildStderr,
    last_stderr: Arc<Mutex<Option<String>>>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut reader = BufReader::new(stderr);
        let mut line_buf = Vec::new();
        loop {
            line_buf.clear();
            let mut discarded_overflow = false;
            loop {
                let available = match reader.fill_buf().await {
                    Ok(buf) => buf,
                    Err(_) => return,
                };
                if available.is_empty() {
                    if line_buf.is_empty() {
                        return;
                    }
                    break;
                }
                if let Some(pos) = available.iter().position(|&b| b == b'\n') {
                    let take = pos.min(MAX_STDERR_LINE_BYTES.saturating_sub(line_buf.len()));
                    if !discarded_overflow && take > 0 {
                        line_buf.extend_from_slice(&available[..take]);
                    }
                    reader.consume(pos + 1);
                    break;
                }
                let available_len = available.len();
                let remaining = MAX_STDERR_LINE_BYTES.saturating_sub(line_buf.len());
                if remaining > 0 {
                    let take = available_len.min(remaining);
                    line_buf.extend_from_slice(&available[..take]);
                } else {
                    discarded_overflow = true;
                }
                reader.consume(available_len);
            }

            if line_buf.last() == Some(&b'\r') {
                line_buf.pop();
            }
            let text = String::from_utf8_lossy(&line_buf);
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                let snippet: String = trimmed.chars().take(MAX_STDERR_SNIPPET_CHARS).collect();
                let mut guard = last_stderr
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                *guard = Some(snippet);
            }
        }
    })
}

enum ReaperStep {
    WaitForIdle,
    SleepUntil(Instant),
    Reap(Arc<LiveSession>),
    Exit,
}

fn spawn_idle_reaper(
    inner_weak: Weak<ProviderInner>,
    generation: u64,
    idle_timeout: Duration,
    reap_cancel: CancellationToken,
    activity_notify: Arc<Notify>,
) {
    tokio::spawn(async move {
        loop {
            let step = {
                let Some(inner) = inner_weak.upgrade() else {
                    return;
                };
                let mut state = inner
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let Some(live) = state.live.as_ref() else {
                    return;
                };
                if live.generation != generation || live.is_dead() {
                    ReaperStep::Exit
                } else if live.in_flight.load(Ordering::SeqCst) > 0 {
                    ReaperStep::WaitForIdle
                } else {
                    let deadline = live.last_activity_instant() + idle_timeout;
                    if Instant::now() >= deadline {
                        match state.live.take() {
                            Some(taken) => ReaperStep::Reap(taken),
                            None => ReaperStep::Exit,
                        }
                    } else {
                        ReaperStep::SleepUntil(deadline)
                    }
                }
            };

            match step {
                ReaperStep::Exit => return,
                ReaperStep::WaitForIdle => {
                    tokio::select! {
                        _ = activity_notify.notified() => {}
                        _ = reap_cancel.cancelled() => return,
                    }
                }
                ReaperStep::SleepUntil(deadline) => {
                    tokio::select! {
                        _ = tokio::time::sleep_until(deadline) => {}
                        _ = reap_cancel.cancelled() => return,
                    }
                }
                ReaperStep::Reap(session) => {
                    session.graceful_shutdown().await;
                    return;
                }
            }
        }
    });
}

/// Reads a single `\n`-delimited UTF-8 line without ever allocating beyond `max_bytes`.
async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<String>, PluginError> {
    let mut buf = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            if buf.len() + pos > max_bytes {
                reader.consume(pos + 1);
                return Err(PluginError::Rpc(format!(
                    "response line exceeded maximum size of {max_bytes} bytes"
                )));
            }
            buf.extend_from_slice(&available[..pos]);
            reader.consume(pos + 1);
            break;
        }
        let len = available.len();
        if buf.len() + len > max_bytes {
            reader.consume(len);
            return Err(PluginError::Rpc(format!(
                "response line exceeded maximum size of {max_bytes} bytes"
            )));
        }
        buf.extend_from_slice(available);
        reader.consume(len);
    }

    if buf.last() == Some(&b'\r') {
        buf.pop();
    }

    let line = String::from_utf8(buf)
        .map_err(|err| PluginError::Rpc(format!("non-utf8 plugin stdout: {err}")))?;
    Ok(Some(line))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[tokio::test]
    async fn read_bounded_line_handles_crlf_and_enforces_cap() {
        let data = b"hello\r\nworld\n";
        let mut reader = BufReader::new(Cursor::new(data.as_slice()));

        assert_eq!(
            read_bounded_line(&mut reader, 64).await.unwrap(),
            Some("hello".to_string())
        );
        assert_eq!(
            read_bounded_line(&mut reader, 64).await.unwrap(),
            Some("world".to_string())
        );
        assert_eq!(read_bounded_line(&mut reader, 64).await.unwrap(), None);

        let oversized = vec![b'a'; 128];
        let mut reader2 = BufReader::new(Cursor::new(oversized.as_slice()));
        let err = read_bounded_line(&mut reader2, 64)
            .await
            .expect_err("expected line cap error");
        assert!(matches!(err, PluginError::Rpc(msg) if msg.contains("maximum size")));
    }
}
