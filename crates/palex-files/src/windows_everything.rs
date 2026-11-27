//! Windows file search backend using voidtools Everything IPC (`everything-ipc`)
//! with automatic Everything 1.5 Named Pipe detection, Everything 1.4/1.5 `WM_COPYDATA`
//! querying, and graceful fallback to [`FallbackDirectoryBackend`].

use std::sync::RwLock;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use everything_ipc::IpcWindow;
use everything_ipc::pipe::{EverythingClient as PipeClient, IpcError as PipeIpcError};
use everything_ipc::wm::{IpcError as WmIpcError, RequestFlags, Sort};
use palex_plugin_api::{PluginError, ProviderHealth};
use tokio_util::sync::CancellationToken;

use crate::backend::{
    FileEntry, FileSearchBackend, FileSearchTestResult, filetime_to_epoch_ms, join_everything_path,
};
use crate::fallback_scan::FallbackDirectoryBackend;

const EVERYTHING_QUERY_TIMEOUT_MS: u64 = 1_500;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
const DEGRADED_FALLBACK_REASON: &str =
    "Everything service not detected; using quick folder fallback";

/// Windows Everything IPC backend supporting Everything 1.5 Named Pipe probing
/// and Everything 1.4/1.5 `WM_COPYDATA` queries.
#[derive(Debug)]
pub struct EverythingIpcBackend {
    instance_name: RwLock<String>,
}

impl EverythingIpcBackend {
    /// Creates an Everything IPC backend targeting `instance_name`
    /// (empty string auto-probes `"1.5a"` followed by the unnamed default instance `""`).
    pub fn new(instance_name: impl Into<String>) -> Self {
        Self {
            instance_name: RwLock::new(instance_name.into().trim().to_string()),
        }
    }

    /// Returns the currently configured Everything instance name.
    pub fn instance_name(&self) -> String {
        self.instance_name
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }
}

#[derive(Debug)]
struct EverythingProbe {
    window: IpcWindow,
    version: String,
    is_v15: bool,
    pipe_detected: bool,
    db_loaded: bool,
}

impl EverythingProbe {
    fn protocol_label(&self) -> &'static str {
        if self.pipe_detected {
            "v1.5 pipe"
        } else if self.is_v15 {
            "v1.5 wm"
        } else {
            "v1.4 wm"
        }
    }
}

/// Ordered candidate instance names for Everything 1.5/1.4 discovery.
///
/// When `configured` is empty, probes `"1.5a"` first and then the unnamed default (`None`).
fn candidate_instances(configured: &str) -> Vec<Option<String>> {
    let trimmed = configured.trim();
    if trimmed.is_empty() {
        vec![Some("1.5a".to_string()), None]
    } else {
        vec![Some(trimmed.to_string())]
    }
}

/// Probes the Everything 1.5 Named Pipe (`\\.\PIPE\Everything IPC`) for `candidates`.
///
/// Returns `Some(matched_instance)` if a 1.5 pipe responds (or reports busy).
fn probe_everything_v15_pipe(candidates: &[Option<String>]) -> Option<Option<String>> {
    for candidate in candidates {
        match PipeClient::try_new(candidate.as_deref()) {
            Ok(client) => {
                let _ = client.shutdown();
                return Some(candidate.clone());
            }
            Err(PipeIpcError::PipeBusy) => {
                return Some(candidate.clone());
            }
            Err(_) => continue,
        }
    }
    None
}

/// Detects a live Everything instance, checking Everything 1.5 Named Pipe first
/// and then resolving the matching `IpcWindow` for `WM_COPYDATA` search queries.
fn probe_everything_blocking(configured_instance: &str) -> Option<EverythingProbe> {
    let candidates = candidate_instances(configured_instance);
    let pipe_match = probe_everything_v15_pipe(&candidates);
    let pipe_detected = pipe_match.is_some();

    let mut window = pipe_match
        .as_ref()
        .and_then(|inst| IpcWindow::with_instance(inst.as_deref()))
        .filter(IpcWindow::is_ipc_available);

    if window.is_none() {
        for candidate in &candidates {
            if let Some(found) = IpcWindow::with_instance(candidate.as_deref())
                && found.is_ipc_available()
            {
                window = Some(found);
                break;
            }
        }
    }

    let window = window?;
    let ver = window.get_version();
    let version = format!("{}.{}.{}.{}", ver.major, ver.minor, ver.revision, ver.build);
    let is_v15 = ver.ge_15();
    let db_loaded = window.is_db_loaded();

    Some(EverythingProbe {
        window,
        version,
        is_v15,
        pipe_detected,
        db_loaded,
    })
}

fn map_wm_error(err: WmIpcError) -> PluginError {
    match err {
        WmIpcError::NoIpcWindow => {
            PluginError::Unavailable("Everything IPC window not found".to_string())
        }
        WmIpcError::Timeout => PluginError::Timeout(EVERYTHING_QUERY_TIMEOUT_MS),
        other => PluginError::Execution(format!("Everything IPC query failed: {other}")),
    }
}

fn query_everything_blocking(
    configured_instance: &str,
    query: &str,
    limit: usize,
    cancel: &CancellationToken,
) -> Result<Vec<FileEntry>, PluginError> {
    if cancel.is_cancelled() {
        return Err(PluginError::Cancelled);
    }

    let probe = probe_everything_blocking(configured_instance).ok_or_else(|| {
        PluginError::Unavailable("Everything service not detected".to_string())
    })?;

    if cancel.is_cancelled() {
        return Err(PluginError::Cancelled);
    }

    let client = probe.window.wm_client().map_err(map_wm_error)?;
    let max_results = u32::try_from(limit).unwrap_or(u32::MAX);
    let request_flags = RequestFlags::FileName
        | RequestFlags::Path
        | RequestFlags::Size
        | RequestFlags::DateModified
        | RequestFlags::Attributes;

    let list = client
        .query_wait(query)
        .request_flags(request_flags)
        .sort(Sort::NameAscending)
        .max_results(max_results)
        .timeout(Duration::from_millis(EVERYTHING_QUERY_TIMEOUT_MS))
        .call()
        .map_err(map_wm_error)?;

    if cancel.is_cancelled() {
        return Err(PluginError::Cancelled);
    }

    let mut entries = Vec::with_capacity(list.len().min(limit));
    for item in list.iter().take(limit) {
        if cancel.is_cancelled() {
            return Err(PluginError::Cancelled);
        }

        let Some(name) = item.get_string(RequestFlags::FileName) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }

        let parent = item.get_string(RequestFlags::Path).unwrap_or_default();
        let path = join_everything_path(&parent, &name);

        let is_dir = item
            .get_u32(RequestFlags::Attributes)
            .filter(|&attrs| attrs != u32::MAX)
            .map_or_else(
                || path.is_dir(),
                |attrs| (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0,
            );

        let size_bytes = if is_dir {
            None
        } else {
            item.get_size(RequestFlags::Size)
                .filter(|&size| size != u64::MAX)
        };

        let modified_ms = item
            .get_time(RequestFlags::DateModified)
            .and_then(|ft| filetime_to_epoch_ms(ft.dwLowDateTime, ft.dwHighDateTime));

        entries.push(FileEntry {
            name,
            path,
            is_dir,
            size_bytes,
            modified_ms,
        });
    }

    Ok(entries)
}

#[async_trait]
impl FileSearchBackend for EverythingIpcBackend {
    fn name(&self) -> &str {
        "Everything IPC"
    }

    fn set_instance_name(&self, instance_name: &str) {
        if let Ok(mut guard) = self.instance_name.write() {
            *guard = instance_name.trim().to_string();
        }
    }

    async fn search(
        &self,
        query: &str,
        limit: usize,
        cancel: CancellationToken,
    ) -> Result<Vec<FileEntry>, PluginError> {
        if cancel.is_cancelled() {
            return Err(PluginError::Cancelled);
        }
        let trimmed = query.trim();
        if trimmed.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }

        let configured = self.instance_name();
        let query_owned = trimmed.to_string();
        let cancel_worker = cancel.clone();

        let mut handle = tokio::task::spawn_blocking(move || {
            query_everything_blocking(&configured, &query_owned, limit, &cancel_worker)
        });

        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(PluginError::Cancelled),
            joined = &mut handle => match joined {
                Ok(res) => res,
                Err(err) => Err(PluginError::Execution(format!(
                    "Everything IPC worker task failed: {err}"
                ))),
            },
        }
    }

    async fn health(&self) -> ProviderHealth {
        let configured = self.instance_name();
        let probe = tokio::task::spawn_blocking(move || probe_everything_blocking(&configured))
            .await
            .ok()
            .flatten();

        match probe {
            Some(info) if !info.db_loaded => ProviderHealth::Degraded {
                reason: format!("Everything {} database is still loading", info.version),
            },
            Some(info) => ProviderHealth::Ready {
                detail: Some(format!(
                    "Everything {} ({})",
                    info.version,
                    info.protocol_label()
                )),
            },
            None => ProviderHealth::Unavailable {
                reason: "Everything service not detected".to_string(),
            },
        }
    }

    async fn test_connection(&self) -> FileSearchTestResult {
        let started = Instant::now();
        let configured = self.instance_name();

        let outcome = tokio::task::spawn_blocking(move || {
            let probe = probe_everything_blocking(&configured)?;
            let version = probe.version.clone();
            let protocol = probe.protocol_label();
            let db_loaded = probe.db_loaded;
            let client = probe.window.wm_client().ok()?;
            let query_ok = client
                .query_wait("")
                .request_flags(RequestFlags::FileName)
                .sort(Sort::NameAscending)
                .max_results(1)
                .timeout(Duration::from_millis(EVERYTHING_QUERY_TIMEOUT_MS))
                .call()
                .is_ok();
            Some((version, protocol, db_loaded, query_ok))
        })
        .await
        .ok()
        .flatten();

        let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

        match outcome {
            Some((version, protocol, db_loaded, true)) => {
                let message = format!(
                    "Connected to Everything {version} ({protocol}, db_loaded={db_loaded})"
                );
                FileSearchTestResult {
                    ok: true,
                    backend_name: self.name().to_string(),
                    version: Some(version),
                    message,
                    latency_ms: Some(latency_ms),
                }
            }
            Some((version, protocol, _, false)) => {
                let message = format!(
                    "Detected Everything {version} ({protocol}), but test query did not complete"
                );
                FileSearchTestResult {
                    ok: false,
                    backend_name: self.name().to_string(),
                    version: Some(version),
                    message,
                    latency_ms: Some(latency_ms),
                }
            }
            None => FileSearchTestResult {
                ok: false,
                backend_name: self.name().to_string(),
                version: None,
                message: "Everything service not detected. Start Everything 1.4 or 1.5 for instant disk-wide file search.".to_string(),
                latency_ms: Some(latency_ms),
            },
        }
    }
}

/// Composite Windows backend preferring [`EverythingIpcBackend`] and transparently
/// falling back to [`FallbackDirectoryBackend`] whenever Everything is unavailable.
#[derive(Debug)]
pub struct WindowsCompositeBackend {
    everything: EverythingIpcBackend,
    fallback: FallbackDirectoryBackend,
}

impl WindowsCompositeBackend {
    /// Creates a composite Windows backend with default user-folder fallback.
    pub fn new(instance_name: impl Into<String>) -> Self {
        Self::with_fallback(
            EverythingIpcBackend::new(instance_name),
            FallbackDirectoryBackend::new(),
        )
    }

    /// Creates a composite Windows backend with an explicit fallback scanner (useful for tests).
    pub fn with_fallback(
        everything: EverythingIpcBackend,
        fallback: FallbackDirectoryBackend,
    ) -> Self {
        Self {
            everything,
            fallback,
        }
    }
}

#[async_trait]
impl FileSearchBackend for WindowsCompositeBackend {
    fn name(&self) -> &str {
        self.everything.name()
    }

    fn set_instance_name(&self, instance_name: &str) {
        self.everything.set_instance_name(instance_name);
    }

    async fn search(
        &self,
        query: &str,
        limit: usize,
        cancel: CancellationToken,
    ) -> Result<Vec<FileEntry>, PluginError> {
        match self.everything.search(query, limit, cancel.clone()).await {
            Ok(entries) => Ok(entries),
            Err(PluginError::Cancelled) => Err(PluginError::Cancelled),
            Err(_) => self.fallback.search(query, limit, cancel).await,
        }
    }

    async fn health(&self) -> ProviderHealth {
        match self.everything.health().await {
            ProviderHealth::Ready { detail } => ProviderHealth::Ready { detail },
            ProviderHealth::Degraded { reason } => ProviderHealth::Degraded { reason },
            ProviderHealth::Unavailable { .. } | ProviderHealth::Disabled => {
                ProviderHealth::Degraded {
                    reason: DEGRADED_FALLBACK_REASON.to_string(),
                }
            }
        }
    }

    async fn test_connection(&self) -> FileSearchTestResult {
        let primary = self.everything.test_connection().await;
        if primary.ok {
            return primary;
        }

        let fallback_status = self.fallback.test_connection().await;
        FileSearchTestResult {
            ok: false,
            backend_name: "Everything IPC (Fallback Active)".to_string(),
            version: None,
            message: format!("{DEGRADED_FALLBACK_REASON} ({})", fallback_status.message),
            latency_ms: primary.latency_ms,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;

    #[test]
    fn candidate_instances_defaults_to_15a_then_unnamed() {
        assert_eq!(candidate_instances(""), vec![Some("1.5a".to_string()), None]);
        assert_eq!(
            candidate_instances("   "),
            vec![Some("1.5a".to_string()), None]
        );
        assert_eq!(
            candidate_instances("custom-ev"),
            vec![Some("custom-ev".to_string())]
        );
    }

    #[tokio::test]
    async fn composite_backend_falls_back_gracefully_when_everything_missing() {
        let tmp = tempfile::tempdir().expect("tempdir");
        File::create(tmp.path().join("invoice_2026.pdf")).expect("create file");

        let everything = EverythingIpcBackend::new("__palex_nonexistent_test_instance__");
        let fallback = FallbackDirectoryBackend::with_roots(vec![tmp.path().to_path_buf()]);
        let composite = WindowsCompositeBackend::with_fallback(everything, fallback);

        let health = composite.health().await;
        assert_eq!(
            health,
            ProviderHealth::Degraded {
                reason: DEGRADED_FALLBACK_REASON.to_string(),
            }
        );

        let entries = composite
            .search("invoice", 10, CancellationToken::new())
            .await
            .expect("fallback search should succeed");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "invoice_2026.pdf");

        let test_res = composite.test_connection().await;
        assert!(!test_res.ok);
        assert!(test_res.message.contains("quick folder fallback"));

        // Pre-cancelled query propagates Cancelled rather than falling back.
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let err = composite
            .search("invoice", 10, cancelled)
            .await
            .expect_err("cancelled must propagate");
        assert!(matches!(err, PluginError::Cancelled));
    }

    #[test]
    fn everything_backend_updates_instance_name() {
        let backend = EverythingIpcBackend::new("");
        assert_eq!(backend.instance_name(), "");
        backend.set_instance_name(" 1.5a ");
        assert_eq!(backend.instance_name(), "1.5a");
    }
}
