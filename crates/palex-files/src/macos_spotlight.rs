//! macOS Spotlight file search backend powered by asynchronous `mdfind`.
//!
//! Spawns `/usr/bin/mdfind` directly with zero shell interpolation, coalesces rapid
//! keystroke bursts before forking, enforces single-flight cancellation so at most one
//! `mdfind` process runs at a time, reuses recent complete prefix results in memory,
//! and enriches bounded matched paths with `fs::metadata`.

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use palex_plugin_api::{PluginError, ProviderHealth};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::backend::{
    FileEntry, FileSearchBackend, FileSearchTestResult, file_entry_from_path_and_meta,
};

const MDFIND_SYSTEM_PATH: &str = "/usr/bin/mdfind";
const SPOTLIGHT_TEST_TIMEOUT_MS: u64 = 1_500;
const MAX_SPOTLIGHT_RESULTS: usize = 200;

/// Rapid keystroke burst window: when a new search arrives within this duration of
/// the previous search, briefly coalesce before forking `/usr/bin/mdfind` so intermediate
/// keystrokes cancel cleanly before spawning an OS child process.
const BURST_WINDOW: Duration = Duration::from_millis(250);
const BURST_COALESCE_DELAY: Duration = Duration::from_millis(60);

/// Short TTL cache for recent Spotlight responses to eliminate redundant `mdfind`
/// forks on backspace, tab toggles, and prefix narrowing of complete result sets.
const CACHE_TTL: Duration = Duration::from_secs(5);
const MAX_CACHE_ENTRIES: usize = 16;

#[derive(Debug, Clone)]
struct CachedSpotlightQuery {
    query_lower: String,
    requested_limit: usize,
    truncated: bool,
    cached_at: Instant,
    entries: Vec<FileEntry>,
}

/// Asynchronous macOS Spotlight backend using `mdfind -name <query>`.
#[derive(Debug, Clone, Default)]
pub struct SpotlightBackend {
    scope_dirs: Vec<PathBuf>,
    active_search: Arc<Mutex<Option<CancellationToken>>>,
    last_search_at: Arc<Mutex<Option<Instant>>>,
    cache: Arc<Mutex<VecDeque<CachedSpotlightQuery>>>,
}

impl SpotlightBackend {
    /// Creates a system-wide macOS Spotlight backend.
    pub fn new() -> Self {
        Self {
            scope_dirs: Vec::new(),
            active_search: Arc::new(Mutex::new(None)),
            last_search_at: Arc::new(Mutex::new(None)),
            cache: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    /// Creates a Spotlight backend restricted to specific `-onlyin` directories.
    pub fn with_scope_dirs(scope_dirs: Vec<PathBuf>) -> Self {
        Self {
            scope_dirs,
            active_search: Arc::new(Mutex::new(None)),
            last_search_at: Arc::new(Mutex::new(None)),
            cache: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    fn mdfind_executable() -> &'static str {
        if Path::new(MDFIND_SYSTEM_PATH).is_file() {
            MDFIND_SYSTEM_PATH
        } else {
            "mdfind"
        }
    }

    fn lookup_cached(&self, query_lower: &str, limit: usize, now: Instant) -> Option<Vec<FileEntry>> {
        let mut cache = self.cache.lock().ok()?;
        cache.retain(|entry| now.saturating_duration_since(entry.cached_at) <= CACHE_TTL);

        // 1. Exact query hit with sufficient coverage.
        if let Some(hit) = cache
            .iter()
            .rev()
            .find(|e| e.query_lower == query_lower && (!e.truncated || e.requested_limit >= limit))
        {
            return Some(hit.entries.iter().take(limit).cloned().collect());
        }

        // 2. Narrow an already-complete shorter prefix in memory with zero mdfind spawn.
        if let Some(prefix_hit) = cache
            .iter()
            .rev()
            .find(|e| !e.truncated && query_lower.starts_with(&e.query_lower))
        {
            let narrowed: Vec<FileEntry> = prefix_hit
                .entries
                .iter()
                .filter(|entry| entry.name.to_ascii_lowercase().contains(query_lower))
                .take(limit)
                .cloned()
                .collect();
            return Some(narrowed);
        }

        None
    }

    fn store_cached(
        &self,
        query_lower: String,
        requested_limit: usize,
        truncated: bool,
        entries: Vec<FileEntry>,
    ) {
        let Ok(mut cache) = self.cache.lock() else {
            return;
        };
        let now = Instant::now();
        cache.retain(|e| {
            e.query_lower != query_lower
                && now.saturating_duration_since(e.cached_at) <= CACHE_TTL
        });
        while cache.len() >= MAX_CACHE_ENTRIES {
            cache.pop_front();
        }
        cache.push_back(CachedSpotlightQuery {
            query_lower,
            requested_limit,
            truncated,
            cached_at: now,
            entries,
        });
    }

    fn begin_single_flight(&self) -> (CancellationToken, bool) {
        let my_token = CancellationToken::new();
        if let Ok(mut slot) = self.active_search.lock()
            && let Some(prev) = slot.replace(my_token.clone())
        {
            prev.cancel();
        }
        let now = Instant::now();
        let in_burst = if let Ok(mut last) = self.last_search_at.lock() {
            let burst = last
                .as_ref()
                .is_some_and(|prev| now.saturating_duration_since(*prev) < BURST_WINDOW);
            *last = Some(now);
            burst
        } else {
            false
        };
        (my_token, in_burst)
    }

    async fn search_internal(
        &self,
        query: &str,
        limit: usize,
        cancel: CancellationToken,
        allow_coalesce: bool,
    ) -> Result<Vec<FileEntry>, PluginError> {
        if cancel.is_cancelled() {
            return Err(PluginError::Cancelled);
        }
        let bounded_limit = limit.min(MAX_SPOTLIGHT_RESULTS);
        if bounded_limit == 0 {
            return Ok(Vec::new());
        }
        let Some(sanitized) = sanitize_spotlight_query(query) else {
            return Ok(Vec::new());
        };
        let query_lower = sanitized.to_ascii_lowercase();

        if let Some(cached) = self.lookup_cached(&query_lower, bounded_limit, Instant::now()) {
            return Ok(cached);
        }

        let (flight_cancel, in_burst) = self.begin_single_flight();

        // During rapid keystroke bursts, wait briefly before forking `/usr/bin/mdfind`
        // so superseded keystrokes cancel cleanly without fork+exec+kill churn.
        if allow_coalesce && in_burst {
            tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(PluginError::Cancelled),
                () = flight_cancel.cancelled() => return Err(PluginError::Cancelled),
                () = tokio::time::sleep(BURST_COALESCE_DELAY) => {}
            }
        }

        if cancel.is_cancelled() || flight_cancel.is_cancelled() {
            return Err(PluginError::Cancelled);
        }

        // Re-check cache after coalescing in case an overlapping query just populated it.
        if let Some(cached) = self.lookup_cached(&query_lower, bounded_limit, Instant::now()) {
            return Ok(cached);
        }

        let mut cmd = Command::new(Self::mdfind_executable());
        for dir in &self.scope_dirs {
            cmd.arg("-onlyin").arg(dir);
        }
        cmd.arg("-name")
            .arg(&sanitized)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|err| {
            PluginError::Unavailable(format!("failed to spawn mdfind: {err}"))
        })?;

        let stdout = child.stdout.take().ok_or_else(|| {
            PluginError::Execution("mdfind child stdout pipe unavailable".to_string())
        })?;

        let mut lines = BufReader::new(stdout).lines();
        let mut matched_paths = Vec::with_capacity(bounded_limit.min(64));
        let mut cancelled = false;
        let mut reached_eof = false;
        let mut read_error: Option<std::io::Error> = None;

        while matched_paths.len() < bounded_limit {
            tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    cancelled = true;
                    break;
                }
                () = flight_cancel.cancelled() => {
                    cancelled = true;
                    break;
                }
                line_res = lines.next_line() => {
                    match line_res {
                        Ok(Some(line)) => {
                            let trimmed = line.trim();
                            if !trimmed.is_empty() {
                                matched_paths.push(PathBuf::from(trimmed));
                            }
                        }
                        Ok(None) => {
                            reached_eof = true;
                            break;
                        }
                        Err(err) => {
                            read_error = Some(err);
                            break;
                        }
                    }
                }
            }
        }

        // Release stdout pipe first; only SIGKILL when stopping early before natural EOF.
        drop(lines);
        if !reached_eof || child.try_wait().ok().flatten().is_none() {
            if !reached_eof {
                let _ = child.kill().await;
            }
            let _ = child.wait().await;
        }

        if cancelled {
            return Err(PluginError::Cancelled);
        }
        if let Some(err) = read_error {
            return Err(PluginError::Io(err));
        }

        if matched_paths.is_empty() {
            self.store_cached(query_lower, bounded_limit, false, Vec::new());
            return Ok(Vec::new());
        }

        let entries = enrich_paths_with_metadata(matched_paths, cancel, flight_cancel).await?;
        let truncated = !reached_eof;
        self.store_cached(query_lower, bounded_limit, truncated, entries.clone());
        Ok(entries)
    }
}

/// Sanitizes a raw user query for direct argument passing to `mdfind -name`.
///
/// Removes NUL bytes and ASCII control characters, collapses surrounding whitespace,
/// and returns `None` when nothing searchable remains.
pub(crate) fn sanitize_spotlight_query(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|ch| *ch != '\0' && !ch.is_control())
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

#[async_trait]
impl FileSearchBackend for SpotlightBackend {
    fn name(&self) -> &str {
        "macOS Spotlight (mdfind)"
    }

    async fn search(
        &self,
        query: &str,
        limit: usize,
        cancel: CancellationToken,
    ) -> Result<Vec<FileEntry>, PluginError> {
        self.search_internal(query, limit, cancel, true).await
    }

    async fn health(&self) -> ProviderHealth {
        if Path::new(MDFIND_SYSTEM_PATH).is_file() {
            ProviderHealth::Ready {
                detail: Some("macOS Spotlight (mdfind)".to_string()),
            }
        } else {
            ProviderHealth::Unavailable {
                reason: "macOS Spotlight utility (mdfind) not found".to_string(),
            }
        }
    }

    async fn test_connection(&self) -> FileSearchTestResult {
        let started = Instant::now();
        let cancel = CancellationToken::new();
        let check = tokio::time::timeout(
            Duration::from_millis(SPOTLIGHT_TEST_TIMEOUT_MS),
            self.search_internal("Desktop", 1, cancel.clone(), false),
        )
        .await;
        let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

        match check {
            Ok(Ok(entries)) => FileSearchTestResult {
                ok: true,
                backend_name: self.name().to_string(),
                version: Some("Spotlight".to_string()),
                message: format!(
                    "macOS Spotlight (mdfind) ready ({} sample match(es))",
                    entries.len()
                ),
                latency_ms: Some(latency_ms),
            },
            Ok(Err(err)) => FileSearchTestResult {
                ok: false,
                backend_name: self.name().to_string(),
                version: None,
                message: format!("macOS Spotlight check failed: {err}"),
                latency_ms: Some(latency_ms),
            },
            Err(_) => {
                cancel.cancel();
                FileSearchTestResult {
                    ok: false,
                    backend_name: self.name().to_string(),
                    version: None,
                    message: format!(
                        "macOS Spotlight check timed out after {SPOTLIGHT_TEST_TIMEOUT_MS}ms"
                    ),
                    latency_ms: Some(latency_ms),
                }
            }
        }
    }
}

async fn enrich_paths_with_metadata(
    paths: Vec<PathBuf>,
    cancel: CancellationToken,
    flight_cancel: CancellationToken,
) -> Result<Vec<FileEntry>, PluginError> {
    let cancel_worker = cancel.clone();
    let flight_worker = flight_cancel.clone();
    let mut handle = tokio::task::spawn_blocking(move || {
        let mut out = Vec::with_capacity(paths.len());
        for path in paths {
            if cancel_worker.is_cancelled() || flight_worker.is_cancelled() {
                return Err(PluginError::Cancelled);
            }
            let meta = fs::metadata(&path)
                .or_else(|_| fs::symlink_metadata(&path))
                .ok();
            if let Some(entry) = file_entry_from_path_and_meta(path, meta.as_ref()) {
                out.push(entry);
            }
        }
        Ok(out)
    });

    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(PluginError::Cancelled),
        () = flight_cancel.cancelled() => Err(PluginError::Cancelled),
        joined = &mut handle => match joined {
            Ok(res) => res,
            Err(err) => Err(PluginError::Execution(format!(
                "spotlight metadata enrichment failed: {err}"
            ))),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_control_characters_and_blank_queries() {
        assert_eq!(sanitize_spotlight_query("   "), None);
        assert_eq!(sanitize_spotlight_query("\0\n\r\t"), None);
        assert_eq!(
            sanitize_spotlight_query("  report\0\n2026  "),
            Some("report2026".to_string())
        );
    }

    #[tokio::test]
    async fn complete_prefix_cache_narrows_in_memory_without_spawning() {
        let backend = SpotlightBackend::new();
        backend.store_cached(
            "rep".to_string(),
            30,
            false,
            vec![
                FileEntry {
                    name: "report_q1.pdf".to_string(),
                    path: PathBuf::from("/tmp/report_q1.pdf"),
                    is_dir: false,
                    size_bytes: Some(128),
                    modified_ms: Some(1_000),
                },
                FileEntry {
                    name: "replica_cfg.toml".to_string(),
                    path: PathBuf::from("/tmp/replica_cfg.toml"),
                    is_dir: false,
                    size_bytes: Some(64),
                    modified_ms: Some(1_000),
                },
            ],
        );

        let narrowed = backend
            .search("report", 10, CancellationToken::new())
            .await
            .expect("narrowed prefix search");
        assert_eq!(narrowed.len(), 1);
        assert_eq!(narrowed[0].name, "report_q1.pdf");
    }

    #[tokio::test]
    async fn single_flight_cancels_superseded_search_token() {
        let backend = SpotlightBackend::new();
        let (tok1, burst1) = backend.begin_single_flight();
        assert!(!tok1.is_cancelled());
        assert!(!burst1);

        let (tok2, burst2) = backend.begin_single_flight();
        assert!(tok1.is_cancelled(), "superseded search must be cancelled");
        assert!(!tok2.is_cancelled());
        assert!(burst2, "immediate follow-up search must enter burst coalesce");
    }

    #[tokio::test]
    async fn spotlight_smoke_test_and_cancellation() {
        let backend = SpotlightBackend::new();

        // Pre-cancelled token must short-circuit without spawning mdfind.
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let cancel_res = backend.search("Desktop", 5, cancelled).await;
        assert!(matches!(cancel_res, Err(PluginError::Cancelled)));

        // Health should report Ready on macOS where /usr/bin/mdfind exists.
        assert!(matches!(
            backend.health().await,
            ProviderHealth::Ready { .. }
        ));

        // Real mdfind smoke test: passes gracefully even if Spotlight indexing is disabled
        // in an isolated CI sandbox (0 results is still Ok).
        let search_res = tokio::time::timeout(
            Duration::from_secs(3),
            backend.search("Desktop", 5, CancellationToken::new()),
        )
        .await;
        if let Ok(Ok(entries)) = search_res {
            assert!(entries.len() <= 5);
            for entry in entries {
                assert!(!entry.name.is_empty());
                assert!(!entry.path.as_os_str().is_empty());
            }
        }

        let test_dto = backend.test_connection().await;
        assert_eq!(test_dto.backend_name, "macOS Spotlight (mdfind)");
        assert!(test_dto.latency_ms.is_some());
    }
}
