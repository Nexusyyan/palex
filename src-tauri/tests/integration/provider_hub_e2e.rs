//! End-to-end integration tests for `ProviderHub` wired inside `DesktopState`:
//! - Two-phase progressive search (`palex://search-patch`) and `CancellationToken` cancellation
//! - SmartEval (`100 usd to cny`, `512 mb to gib`, `#cf4529`) with no duplicate arithmetic
//! - Web Quicklinks (`g rust`) and live settings reconciliation
//! - Quick Shell (`> echo hi` inline streaming, `> rm -rf /tmp/x` NeedsConfirmation -> confirmed, cancel)
//! - DevUtils (`uuid`, concealed `pw` non-recorded clipboard copy via EchoGuard, `b64` fallback)
//! - Provider Keychain secret isolation (`save_provider_secret` / `clear_provider_secret` vs `settings.json`)
//! - `list_extensions`, `refresh_extensions`, and `test_file_search_backend`

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use palex_clipboard::{
    CaptureOutcome, ClipboardConfig, ClipboardService, MemoryClipboardBackend,
};
use palex_core::{AppEntry, FrecencyStore, LauncherEngine};
use palex_files::{FileEntry, FileSearchBackend, FileSearchTestResult};
use palex_lib::provider_hub::{ExtensionHealthState, ExtensionTier};
use palex_lib::settings::{AppSettings, QuicklinkConfig};
use palex_lib::state::{DesktopState, ExecuteMode, PaletteCategory, PaletteTab};
use palex_lib::sync_manager::{DesktopEventSink, SyncStatusDto};
use palex_lib::token_store::MemoryTokenStore;
use palex_plugin_api::{
    DetailView, PluginError, ProviderHealth, RiskLevel, SearchPatchEvent, TaskStreamEvent,
};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

struct RecordingSink {
    patches: Mutex<Vec<SearchPatchEvent>>,
    task_events: Mutex<Vec<TaskStreamEvent>>,
}

impl RecordingSink {
    fn new() -> Self {
        Self {
            patches: Mutex::new(Vec::new()),
            task_events: Mutex::new(Vec::new()),
        }
    }

    fn patches(&self) -> Vec<SearchPatchEvent> {
        self.patches.lock().expect("lock patches").clone()
    }

    fn task_events(&self) -> Vec<TaskStreamEvent> {
        self.task_events.lock().expect("lock task_events").clone()
    }

    fn clear_patches(&self) {
        self.patches.lock().expect("lock patches").clear();
    }
}

impl DesktopEventSink for RecordingSink {
    fn emit_clipboard_updated(&self) {}
    fn emit_settings_updated(&self, _settings: &AppSettings) {}
    fn emit_sync_status(&self, _status: &SyncStatusDto) {}

    fn emit_search_patch(&self, patch: &SearchPatchEvent) {
        self.patches.lock().expect("lock patches").push(patch.clone());
    }

    fn emit_task_stream(&self, event: &TaskStreamEvent) {
        self.task_events
            .lock()
            .expect("lock task_events")
            .push(event.clone());
    }
}

struct ControlledFileBackend {
    entries: Vec<FileEntry>,
    slow_query_token: String,
    slow_delay: Duration,
    slow_started: tokio::sync::Notify,
    cancelled_count: AtomicUsize,
}

impl ControlledFileBackend {
    fn new(entries: Vec<FileEntry>, slow_query_token: &str, slow_delay: Duration) -> Self {
        Self {
            entries,
            slow_query_token: slow_query_token.to_string(),
            slow_delay,
            slow_started: tokio::sync::Notify::new(),
            cancelled_count: AtomicUsize::new(0),
        }
    }

    fn cancelled_count(&self) -> usize {
        self.cancelled_count.load(Ordering::Acquire)
    }

    async fn wait_for_slow_start(&self) {
        self.slow_started.notified().await;
    }
}

#[async_trait]
impl FileSearchBackend for ControlledFileBackend {
    fn name(&self) -> &str {
        "ControlledMockFileBackend"
    }

    async fn search(
        &self,
        query: &str,
        limit: usize,
        cancel: CancellationToken,
    ) -> Result<Vec<FileEntry>, PluginError> {
        if query.contains(&self.slow_query_token) {
            self.slow_started.notify_waiters();
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    self.cancelled_count.fetch_add(1, Ordering::AcqRel);
                    return Err(PluginError::Cancelled);
                }
                _ = tokio::time::sleep(self.slow_delay) => {}
            }
        }
        if cancel.is_cancelled() {
            self.cancelled_count.fetch_add(1, Ordering::AcqRel);
            return Err(PluginError::Cancelled);
        }

        let needle = query.to_ascii_lowercase();
        let matched = self
            .entries
            .iter()
            .filter(|entry| {
                entry.name.to_ascii_lowercase().contains(&needle)
                    || entry
                        .path
                        .to_string_lossy()
                        .to_ascii_lowercase()
                        .contains(&needle)
            })
            .take(limit)
            .cloned()
            .collect();
        Ok(matched)
    }

    async fn health(&self) -> ProviderHealth {
        ProviderHealth::Ready {
            detail: Some("Controlled mock ready".to_string()),
        }
    }

    async fn test_connection(&self) -> FileSearchTestResult {
        FileSearchTestResult {
            ok: true,
            backend_name: self.name().to_string(),
            version: Some("mock-1.5".to_string()),
            message: "Controlled mock backend healthy".to_string(),
            latency_ms: Some(2),
        }
    }
}

struct TestHost {
    dir: TempDir,
    backend: Arc<MemoryClipboardBackend>,
    sink: Arc<RecordingSink>,
    state: Arc<DesktopState>,
    settings_path: PathBuf,
    plugins_dir: PathBuf,
}

impl TestHost {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let clip_dir = dir.path().join("clipboard");
        let cache_dir = dir.path().join("cache");
        let plugins_dir = dir.path().join("plugins");
        let settings_path = dir.path().join("settings.json");
        let sync_state_path = dir.path().join("sync-state.json");

        let backend = Arc::new(MemoryClipboardBackend::new());
        let clip_cfg = ClipboardConfig::new(&clip_dir, "test-host-mac");
        let clipboard =
            Arc::new(ClipboardService::new(clip_cfg, backend.clone()).expect("clipboard"));

        let mut launcher =
            LauncherEngine::with_app_dirs(Vec::new(), None, FrecencyStore::new_in_memory());
        launcher.set_apps(vec![AppEntry {
            id: "app:com.example.ReportViewer".to_string(),
            name: "ReportViewer".to_string(),
            path: PathBuf::from("/Applications/ReportViewer.app"),
            bundle_id: Some("com.example.ReportViewer".to_string()),
            icon_source: None,
            keywords: vec!["report".to_string(), "pdf".to_string()],
        }]);

        let mut settings = AppSettings::default();
        // Disable background network currency fetches inside deterministic tests.
        settings.extensions.smart_eval.currency_auto_refresh = false;

        let token_store = Arc::new(MemoryTokenStore::new());
        let state = Arc::new(DesktopState::with_paths(
            launcher,
            clipboard,
            settings,
            settings_path.clone(),
            sync_state_path,
            Some(cache_dir),
            plugins_dir.clone(),
            token_store,
        ));
        let sink = Arc::new(RecordingSink::new());
        state.set_event_sink(sink.clone());

        Self {
            dir,
            backend,
            sink,
            state,
            settings_path,
            plugins_dir,
        }
    }
}

async fn wait_until<F>(timeout: Duration, desc: &str, mut cond: F)
where
    F: FnMut() -> bool,
{
    let deadline = Instant::now() + timeout;
    loop {
        if cond() {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for: {desc}");
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

#[tokio::test]
async fn two_phase_file_search_patch_and_query_cancellation() {
    let host = TestHost::new();
    let mock_files = Arc::new(ControlledFileBackend::new(
        vec![
            FileEntry {
                name: "quarterly_report.pdf".to_string(),
                path: PathBuf::from("/workspace/docs/quarterly_report.pdf"),
                is_dir: false,
                size_bytes: Some(8192),
                modified_ms: Some(1_760_000_000_000),
            },
            FileEntry {
                name: "slow_archive.tar.gz".to_string(),
                path: PathBuf::from("/workspace/slow_archive.tar.gz"),
                is_dir: false,
                size_bytes: Some(4096),
                modified_ms: Some(1_760_000_001_000),
            },
        ],
        "slow",
        Duration::from_millis(400),
    ));
    host.state
        .provider_hub()
        .replace_file_search_backend(mock_files.clone());

    // 1. Scoped `f report` suppresses apps/clipboard in Phase 1 and emits `search-patch` in Phase 2.
    let phase1 = host
        .state
        .search_palette_async("f report", PaletteTab::All, 20, Some(10), None)
        .await
        .expect("scoped file search");
    assert_eq!(phase1.query_id, Some(10));
    assert_eq!(
        phase1.active_scope.as_ref().map(|s| s.id.as_str()),
        Some("file_search")
    );
    assert!(
        phase1.items.is_empty(),
        "scoped file view must not leak apps/clipboard in Phase 1"
    );
    assert!(
        phase1
            .pending_providers
            .iter()
            .any(|id| id == "native.files")
    );

    wait_until(Duration::from_secs(2), "file search patch for query 10", || {
        host.sink
            .patches()
            .iter()
            .any(|p| p.query_id == 10 && p.provider_id == "native.files" && p.done)
    })
    .await;

    let patch10 = host
        .sink
        .patches()
        .into_iter()
        .find(|p| p.query_id == 10 && p.provider_id == "native.files")
        .expect("patch 10");
    assert_eq!(patch10.error, None);
    assert_eq!(patch10.items.len(), 1);
    assert_eq!(patch10.items[0].title, "quarterly_report.pdf");

    // 2. Newer `queryId` immediately cancels in-flight older `queryId` so stale patches never arrive.
    host.sink.clear_patches();
    let _slow_phase1 = host
        .state
        .search_palette_async("f slow", PaletteTab::All, 20, Some(11), None)
        .await
        .expect("slow query 11");

    // Wait deterministically until query 11 passes debounce and enters `ControlledFileBackend::search`.
    tokio::time::timeout(Duration::from_secs(2), mock_files.wait_for_slow_start())
        .await
        .expect("query 11 entered mock backend");

    let _fast_phase1 = host
        .state
        .search_palette_async("f report", PaletteTab::All, 20, Some(12), None)
        .await
        .expect("fast query 12");

    wait_until(Duration::from_secs(2), "patch for query 12 and cancel of 11", || {
        mock_files.cancelled_count() >= 1
            && host
                .sink
                .patches()
                .iter()
                .any(|p| p.query_id == 12 && p.provider_id == "native.files" && p.done)
    })
    .await;

    assert!(
        mock_files.cancelled_count() >= 1,
        "older slow file query 11 should observe CancellationToken cancellation"
    );
    assert!(
        !host.sink.patches().iter().any(|p| p.query_id == 11),
        "stale cancelled query 11 must never emit a search patch"
    );

    // 3. Ambient file search honors live settings toggle without restart.
    host.sink.clear_patches();
    let ambient_on = host
        .state
        .search_palette_async("report", PaletteTab::All, 20, Some(13), None)
        .await
        .expect("ambient on");
    assert!(
        ambient_on
            .items
            .iter()
            .any(|i| i.category == PaletteCategory::App && i.title == "ReportViewer")
    );
    assert!(
        ambient_on
            .pending_providers
            .iter()
            .any(|id| id == "native.files")
    );

    let mut updated = host.state.get_settings().expect("get settings");
    updated.extensions.file_search.ambient_enabled = false;
    host.state
        .update_settings_async(updated)
        .await
        .expect("disable ambient file search");

    let ambient_off = host
        .state
        .search_palette_async("report", PaletteTab::All, 20, Some(14), None)
        .await
        .expect("ambient off");
    assert!(
        !ambient_off
            .pending_providers
            .iter()
            .any(|id| id == "native.files"),
        "disabling ambient_enabled must stop ambient file search immediately"
    );

    host.state.shutdown_async().await;
}

#[tokio::test]
async fn smart_eval_handles_currency_units_color_and_no_duplicate_arithmetic() {
    let host = TestHost::new();

    // 1. Currency conversion (`100 usd to cny`)
    let fx = host
        .state
        .search_palette_async("100 usd to cny", PaletteTab::All, 10, Some(1), None)
        .await
        .expect("search currency");
    let fx_item = fx
        .items
        .iter()
        .find(|i| i.provider_id.as_deref() == Some("builtin.smart_eval"))
        .expect("smart eval currency item");
    assert_eq!(fx_item.category, PaletteCategory::Calculator);
    assert!(fx_item.highlight_card);
    assert!(fx_item.title.contains("CNY") || fx_item.title.contains("724"));

    let fx_exec = host
        .state
        .execute_palette_item_with_context_async(
            &fx_item.id,
            fx_item.category,
            ExecuteMode::Default,
            None,
            fx_item.provider_id.as_deref(),
            fx_item.payload.clone(),
            false,
        )
        .await
        .expect("execute currency copy");
    assert_eq!(fx_exec.response.action, "copied_text");
    assert!(
        host.backend
            .written_texts()
            .last()
            .is_some_and(|text| text.contains("724"))
    );

    // 2. Unit conversion (`512 mb to gib`)
    let unit = host
        .state
        .search_palette_async("512 mb to gib", PaletteTab::All, 10, Some(2), None)
        .await
        .expect("search unit");
    let unit_item = unit
        .items
        .iter()
        .find(|i| i.provider_id.as_deref() == Some("builtin.smart_eval"))
        .expect("smart eval unit item");
    assert!(unit_item.highlight_card);
    assert!(unit_item.title.to_ascii_lowercase().contains("gib"));

    // 3. CSS color swatch (`#cf4529`)
    let color = host
        .state
        .search_palette_async("#cf4529", PaletteTab::All, 10, Some(3), None)
        .await
        .expect("search color");
    let color_item = color
        .items
        .iter()
        .find(|i| i.provider_id.as_deref() == Some("builtin.smart_eval"))
        .expect("smart eval color item");
    assert!(matches!(
        color_item.preview,
        Some(DetailView::ColorSwatch { ref hex, .. }) if hex.eq_ignore_ascii_case("#CF4529")
    ));
    let rgb_exec = host
        .state
        .execute_palette_item_with_context_async(
            &color_item.id,
            color_item.category,
            ExecuteMode::Default,
            Some("copy_rgb"),
            color_item.provider_id.as_deref(),
            color_item.payload.clone(),
            false,
        )
        .await
        .expect("copy rgb");
    assert_eq!(rgb_exec.response.action, "copied_text");
    assert!(
        host.backend
            .written_texts()
            .last()
            .is_some_and(|text| text.starts_with("rgb("))
    );

    // 4. Pure arithmetic (`48 * 12`) must appear exactly once (LauncherEngine only, no SmartEval dup).
    let calc = host
        .state
        .search_palette_async("48 * 12", PaletteTab::All, 10, Some(4), None)
        .await
        .expect("search arithmetic");
    let calc_count = calc
        .items
        .iter()
        .filter(|i| i.category == PaletteCategory::Calculator)
        .count();
    assert_eq!(calc_count, 1, "expected single arithmetic row: {:?}", calc.items);
    assert_eq!(calc.items[0].calculator_value.as_deref(), Some("576"));

    host.state.shutdown_async().await;
}

#[tokio::test]
async fn quicklinks_search_copy_and_live_settings_reconcile() {
    let host = TestHost::new();

    let res = host
        .state
        .search_palette_async("g rust", PaletteTab::All, 10, Some(1), None)
        .await
        .expect("search quicklink g rust");
    assert_eq!(
        res.active_scope.as_ref().map(|s| s.id.as_str()),
        Some("quicklink:g")
    );
    assert_eq!(res.items.len(), 1);
    let item = &res.items[0];
    assert_eq!(item.provider_id.as_deref(), Some("builtin.quicklinks"));
    assert!(item.subtitle.contains("https://www.google.com/search?q=rust"));

    // Execute `copy_url` to test full dispatch without launching an external browser window.
    let copy_exec = host
        .state
        .execute_palette_item_with_context_async(
            &item.id,
            item.category,
            ExecuteMode::CopyPlain,
            Some("copy_url"),
            item.provider_id.as_deref(),
            item.payload.clone(),
            false,
        )
        .await
        .expect("copy quicklink url");
    assert_eq!(copy_exec.response.action, "copied_text");
    assert_eq!(
        host.backend.written_texts().last().map(String::as_str),
        Some("https://www.google.com/search?q=rust")
    );

    // Live-add a custom quicklink and verify immediate availability with zero restart.
    let mut settings = host.state.get_settings().expect("get settings");
    settings.extensions.quicklinks.items.push(QuicklinkConfig {
        id: "docs-rs".to_string(),
        keyword: "rs".to_string(),
        title: "Docs.rs".to_string(),
        url_template: "https://docs.rs/releases/search?query={query}".to_string(),
    });
    host.state
        .update_settings_async(settings)
        .await
        .expect("update quicklinks");

    let custom = host
        .state
        .search_palette_async("rs tokio", PaletteTab::All, 10, Some(2), None)
        .await
        .expect("search custom quicklink");
    assert_eq!(
        custom.active_scope.as_ref().map(|s| s.id.as_str()),
        Some("quicklink:rs")
    );
    assert_eq!(custom.items.len(), 1);
    assert!(
        custom.items[0]
            .subtitle
            .contains("https://docs.rs/releases/search?query=tokio")
    );

    host.state.shutdown_async().await;
}

#[tokio::test]
async fn quick_shell_streaming_confirmation_guard_and_cancel() {
    let host = TestHost::new();

    // 1. Safe inline command `> echo hi` streams stdout chunks and exits with code 0.
    let search_echo = host
        .state
        .search_palette_async("> echo hi", PaletteTab::All, 10, Some(1), None)
        .await
        .expect("search shell echo");
    assert_eq!(
        search_echo.active_scope.as_ref().map(|s| s.id.as_str()),
        Some("shell")
    );
    assert!(!search_echo.items.is_empty());
    let echo_item = &search_echo.items[0];
    assert_eq!(echo_item.provider_id.as_deref(), Some("builtin.shell"));
    assert_eq!(echo_item.risk, RiskLevel::Normal);
    assert!(
        host.sink.task_events().is_empty(),
        "OnSubmitOnly must never execute commands during search()"
    );

    let run_echo = host
        .state
        .execute_palette_item_with_context_async(
            &echo_item.id,
            echo_item.category,
            ExecuteMode::Default,
            Some("run_inline"),
            echo_item.provider_id.as_deref(),
            echo_item.payload.clone(),
            false,
        )
        .await
        .expect("execute echo hi");
    assert_eq!(run_echo.response.action, "started_stream_task");
    assert!(run_echo.response.keep_open);
    let echo_task_id = run_echo
        .response
        .task_id
        .clone()
        .expect("echo stream task_id");
    assert!(matches!(
        run_echo.response.detail,
        Some(DetailView::TerminalStream { running: true, .. })
    ));

    wait_until(Duration::from_secs(20), "echo hi task completion", || {
        host.sink
            .task_events()
            .iter()
            .any(|e| e.task_id == echo_task_id && e.done)
    })
    .await;

    let echo_events: Vec<_> = host
        .sink
        .task_events()
        .into_iter()
        .filter(|e| e.task_id == echo_task_id)
        .collect();
    let combined_stdout: String = echo_events
        .iter()
        .filter(|e| e.stream == "stdout")
        .map(|e| e.chunk.as_str())
        .collect();
    assert!(
        combined_stdout.contains("hi"),
        "expected stdout to contain 'hi', got: {combined_stdout:?}"
    );
    assert_eq!(
        echo_events.last().and_then(|e| e.exit_code),
        Some(0),
        "expected exit code 0"
    );

    // 2. Destructive command `> rm -rf /tmp/x` returns NeedsConfirmation when unconfirmed.
    let search_rm = host
        .state
        .search_palette_async("> rm -rf /tmp/x", PaletteTab::All, 10, Some(2), None)
        .await
        .expect("search destructive rm");
    let rm_item = &search_rm.items[0];
    assert_eq!(rm_item.risk, RiskLevel::Destructive);

    let unconfirmed = host
        .state
        .execute_palette_item_with_context_async(
            &rm_item.id,
            rm_item.category,
            ExecuteMode::Default,
            Some("run_inline"),
            rm_item.provider_id.as_deref(),
            rm_item.payload.clone(),
            false,
        )
        .await
        .expect("destructive unconfirmed");
    assert_eq!(unconfirmed.response.action, "needs_confirmation");
    assert!(unconfirmed.response.keep_open);
    assert!(unconfirmed.response.task_id.is_none());
    let prompt = unconfirmed
        .response
        .needs_confirmation
        .expect("confirmation prompt");
    assert_eq!(prompt.command_preview.as_deref(), Some("rm -rf /tmp/x"));

    // 3. Two-step confirmation flow (`confirmed = false` -> `confirmed = true`) using a harmless
    // comment-guarded destructive pattern (`#` comments out the tail in both zsh/sh and PowerShell).
    let safe_destructive = "echo palex_confirmed_ok # ; rm -rf /tmp/x";
    let search_guarded = host
        .state
        .search_palette_async(
            &format!("> {safe_destructive}"),
            PaletteTab::All,
            10,
            Some(3),
            None,
        )
        .await
        .expect("search guarded destructive");
    let guarded_item = &search_guarded.items[0];
    assert_eq!(guarded_item.risk, RiskLevel::Destructive);

    let first_attempt = host
        .state
        .execute_palette_item_with_context_async(
            &guarded_item.id,
            guarded_item.category,
            ExecuteMode::Default,
            Some("run_inline"),
            guarded_item.provider_id.as_deref(),
            guarded_item.payload.clone(),
            false,
        )
        .await
        .expect("first attempt needs confirmation");
    assert!(first_attempt.response.needs_confirmation.is_some());

    let confirmed_attempt = host
        .state
        .execute_palette_item_with_context_async(
            &guarded_item.id,
            guarded_item.category,
            ExecuteMode::Default,
            Some("run_inline"),
            guarded_item.provider_id.as_deref(),
            guarded_item.payload.clone(),
            true,
        )
        .await
        .expect("confirmed attempt runs");
    assert_eq!(confirmed_attempt.response.action, "started_stream_task");
    let confirmed_task_id = confirmed_attempt
        .response
        .task_id
        .clone()
        .expect("confirmed task_id");

    wait_until(Duration::from_secs(20), "confirmed task completion", || {
        host.sink
            .task_events()
            .iter()
            .any(|e| e.task_id == confirmed_task_id && e.done)
    })
    .await;

    let confirmed_stdout: String = host
        .sink
        .task_events()
        .into_iter()
        .filter(|e| e.task_id == confirmed_task_id && e.stream == "stdout")
        .map(|e| e.chunk)
        .collect();
    assert!(confirmed_stdout.contains("palex_confirmed_ok"));

    // 4. Cancel a long-running streaming command cleanly via `cancel_stream_task`.
    let sleep_cmd = if cfg!(windows) {
        "> Start-Sleep -Seconds 15"
    } else {
        "> sleep 15"
    };
    let search_sleep = host
        .state
        .search_palette_async(sleep_cmd, PaletteTab::All, 10, Some(4), None)
        .await
        .expect("search sleep");
    let sleep_exec = host
        .state
        .execute_palette_item_with_context_async(
            &search_sleep.items[0].id,
            search_sleep.items[0].category,
            ExecuteMode::Default,
            Some("run_inline"),
            search_sleep.items[0].provider_id.as_deref(),
            search_sleep.items[0].payload.clone(),
            false,
        )
        .await
        .expect("start sleep");
    let sleep_task_id = sleep_exec.response.task_id.expect("sleep task_id");

    let cancelled = host.state.cancel_stream_task(&sleep_task_id).await;
    assert!(cancelled.cancelled);
    assert!(
        host.sink
            .task_events()
            .iter()
            .any(|e| e.task_id == sleep_task_id && e.done)
    );

    host.state.shutdown_async().await;
}

#[tokio::test]
async fn dev_utils_uuid_and_concealed_password_copy_never_records_history() {
    let host = TestHost::new();

    // 1. `uuid` generates v4 + v7 and copies with normal history recording (`record_history = true`).
    let uuid_res = host
        .state
        .search_palette_async("uuid", PaletteTab::All, 10, Some(1), None)
        .await
        .expect("search uuid");
    assert_eq!(uuid_res.items.len(), 2);
    let uuid_item = &uuid_res.items[0];
    assert_eq!(uuid_item.provider_id.as_deref(), Some("builtin.dev_utils"));

    let uuid_exec = host
        .state
        .execute_palette_item_with_context_async(
            &uuid_item.id,
            uuid_item.category,
            ExecuteMode::Default,
            Some("copy"),
            uuid_item.provider_id.as_deref(),
            uuid_item.payload.clone(),
            false,
        )
        .await
        .expect("copy uuid");
    assert_eq!(uuid_exec.response.action, "copied_text");
    let copied_uuid = host
        .backend
        .written_texts()
        .last()
        .expect("uuid written to clipboard")
        .clone();
    assert_eq!(copied_uuid, uuid_item.title);

    // Polling clipboard captures the UUID because `record_history == true`.
    let uuid_poll = host.state.clipboard().poll_once().expect("poll uuid");
    assert!(matches!(uuid_poll, CaptureOutcome::Captured(_)));
    assert_eq!(host.state.clipboard().count_items().expect("count"), 1);

    // 2. `pw 24` generates a 24-char CSPRNG password and copies with EchoGuard suppression
    // (`record_history == false`) so it is NEVER recorded into local SQLite clipboard history.
    let pw_res = host
        .state
        .search_palette_async("pw 24", PaletteTab::All, 10, Some(2), None)
        .await
        .expect("search pw");
    assert_eq!(pw_res.items.len(), 1);
    let pw_item = &pw_res.items[0];
    assert_eq!(pw_item.title.len(), 24);

    let pw_exec = host
        .state
        .execute_palette_item_with_context_async(
            &pw_item.id,
            pw_item.category,
            ExecuteMode::Default,
            Some("copy"),
            pw_item.provider_id.as_deref(),
            pw_item.payload.clone(),
            false,
        )
        .await
        .expect("copy password");
    assert_eq!(pw_exec.response.action, "copied_text");
    let copied_pw = host
        .backend
        .written_texts()
        .last()
        .expect("password written to OS clipboard")
        .clone();
    assert_eq!(copied_pw, pw_item.title);

    let pw_poll = host.state.clipboard().poll_once().expect("poll pw");
    assert!(
        matches!(pw_poll, CaptureOutcome::SuppressedEcho { .. }),
        "concealed password copy must arm EchoGuard, got: {pw_poll:?}"
    );
    assert_eq!(
        host.state.clipboard().count_items().expect("count unchanged"),
        1,
        "generated password must NEVER enter local clipboard history"
    );

    // 3. `b64` with no inline argument falls back to latest recorded clipboard text (the UUID).
    let b64_res = host
        .state
        .search_palette_async("b64", PaletteTab::All, 10, Some(3), None)
        .await
        .expect("search b64 clipboard fallback");
    assert!(
        b64_res
            .items
            .iter()
            .any(|i| i.id == "dev:b64:encode" && i.subtitle.contains("clipboard"))
    );

    host.state.shutdown_async().await;
}

#[tokio::test]
async fn provider_secrets_isolate_keychain_keys_and_never_persist_to_settings_json() {
    let host = TestHost::new();

    // Seed sync credentials first to verify total isolation.
    host.state
        .save_sync_token_async("relay-secret-token-123")
        .await
        .expect("save sync token");
    host.state
        .save_lan_secret_async("lan-pairing-secret-456")
        .await
        .expect("save lan secret");

    // Save OpenAI and DeepL translator API keys.
    let (openai_resp, settings_after_openai) = host
        .state
        .save_provider_secret("translator", "openai_api_key", "sk-secret-openai-999")
        .expect("save openai key");
    assert!(openai_resp.saved);
    assert!(settings_after_openai.extensions.translator.has_openai_key);
    assert!(!settings_after_openai.extensions.translator.has_deepl_key);

    let (deepl_resp, settings_after_deepl) = host
        .state
        .save_provider_secret("translator", "deepl_api_key", "deepl-secret-key-888:fx")
        .expect("save deepl key");
    assert!(deepl_resp.saved);
    assert!(settings_after_deepl.extensions.translator.has_openai_key);
    assert!(settings_after_deepl.extensions.translator.has_deepl_key);

    // Persist settings to disk and assert zero secret values or secret flags leak into settings.json.
    let (saved, _, _) = host
        .state
        .update_settings_async(settings_after_deepl)
        .await
        .expect("persist settings");
    assert!(saved.has_sync_token);
    assert!(saved.has_lan_secret);
    assert!(saved.extensions.translator.has_openai_key);
    assert!(saved.extensions.translator.has_deepl_key);

    let raw_json = fs::read_to_string(&host.settings_path).expect("read settings.json");
    for forbidden in [
        "sk-secret-openai-999",
        "deepl-secret-key-888:fx",
        "relay-secret-token-123",
        "lan-pairing-secret-456",
        "hasOpenaiKey",
        "hasDeeplKey",
        "hasSyncToken",
        "hasLanSecret",
    ] {
        assert!(
            !raw_json.contains(forbidden),
            "settings.json must never contain `{forbidden}`"
        );
    }

    // Clear OpenAI key only -> DeepL, Relay token, and LAN secret must remain intact.
    let (clear_resp, settings_after_clear) = host
        .state
        .clear_provider_secret("translator", "openai_api_key")
        .expect("clear openai key");
    assert!(!clear_resp.saved);
    assert!(!settings_after_clear.extensions.translator.has_openai_key);
    assert!(settings_after_clear.extensions.translator.has_deepl_key);
    assert!(settings_after_clear.has_sync_token);
    assert!(settings_after_clear.has_lan_secret);

    host.state.shutdown_async().await;
}

#[tokio::test]
async fn extensions_listing_refresh_and_file_search_backend_diagnostics() {
    let host = TestHost::new();
    let mock_files = Arc::new(ControlledFileBackend::new(
        Vec::new(),
        "slow",
        Duration::from_millis(10),
    ));
    host.state
        .provider_hub()
        .replace_file_search_backend(mock_files);

    // 1. `list_extensions` includes all Tier 1 built-ins with `file_search` ID expected by UI.
    let initial = host.state.list_extensions().await.expect("list extensions");
    let file_ext = initial
        .iter()
        .find(|ext| ext.id == "file_search")
        .expect("file_search built-in summary");
    assert_eq!(file_ext.tier, ExtensionTier::Builtin);
    assert!(file_ext.enabled);
    assert_eq!(file_ext.health, ExtensionHealthState::Ready);
    assert!(initial.iter().any(|ext| ext.id == "smart_eval"));
    assert!(initial.iter().any(|ext| ext.id == "translator"));
    assert!(initial.iter().any(|ext| ext.id == "shell"));
    assert!(initial.iter().any(|ext| ext.id == "ssh"));
    assert!(initial.iter().any(|ext| ext.id == "quicklinks"));
    assert!(initial.iter().any(|ext| ext.id == "system_actions"));
    assert!(initial.iter().any(|ext| ext.id == "dev_utils"));

    // 2. Drop a Tier 2 external plugin manifest into `<plugins_dir>/demo-ext` and call `refresh_extensions`.
    let demo_dir = host.plugins_dir.join("demo-ext");
    fs::create_dir_all(&demo_dir).expect("create plugin dir");
    let entry_file = demo_dir.join("plugin.sh");
    fs::write(&entry_file, "#!/bin/sh\nexit 0\n").expect("write dummy entry");
    let manifest_json = serde_json::json!({
        "apiVersion": 1,
        "id": "ext.demo-notes",
        "name": "Demo Notes",
        "description": "External plugin discovered lazily without spawning",
        "version": "0.1.0",
        "entry": "plugin.sh",
        "triggers": [{ "prefix": ["note"] }],
        "policy": "instant",
        "timeoutMs": 500,
        "idleTimeoutMs": 15000,
        "permissions": ["clipboard.read"],
        "settingsSchema": []
    });
    fs::write(
        demo_dir.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest_json).expect("serialize manifest"),
    )
    .expect("write manifest");

    let refreshed = host
        .state
        .refresh_extensions()
        .await
        .expect("refresh extensions");
    let external = refreshed
        .iter()
        .find(|ext| ext.id == "ext.demo-notes")
        .expect("discovered external plugin");
    assert_eq!(external.tier, ExtensionTier::External);
    assert!(external.enabled);
    assert_eq!(external.health, ExtensionHealthState::Ready);
    assert_eq!(external.triggers, vec!["note".to_string()]);
    assert!(
        !host
            .state
            .provider_hub()
            .plugin_manager()
            .get_provider("ext.demo-notes")
            .expect("external provider handle")
            .is_running(),
        "discovery must never spawn a child process"
    );

    // 3. `test_file_search_backend` returns camelCase DTO matching `src/types/ipc.ts`.
    let test_dto = host.state.test_file_search_backend().await;
    assert!(test_dto.ok);
    assert_eq!(test_dto.backend_name, "ControlledMockFileBackend");
    assert_eq!(test_dto.version.as_deref(), Some("mock-1.5"));
    assert_eq!(test_dto.latency_ms, Some(2));
    let encoded = serde_json::to_value(&test_dto).expect("serialize FileSearchTestDto");
    assert_eq!(encoded["backendName"], "ControlledMockFileBackend");
    assert_eq!(encoded["latencyMs"], 2);

    // Keep tempdir alive until shutdown completes.
    host.state.shutdown_async().await;
    drop(host.dir);
}

#[tokio::test]
async fn smart_eval_turkish_lira_aliases_and_commands_tab_shortcut_catalog() {
    let host = TestHost::new();

    // 1. Standard ISO-4217 codes and localized Chinese currency aliases resolve cleanly (TRY, AUD).
    for (sample, expected_pair) in [
        ("3600 TRY", "TRY -> CNY"),
        ("3600\u{91CC}\u{62C9}", "TRY -> CNY"),
        ("3600 \u{571F}\u{8033}\u{5176}\u{91CC}\u{62C9}", "TRY -> CNY"),
        ("100\u{6FB3}\u{5143}", "AUD -> CNY"),
        ("100\u{6FB3}\u{5E01}", "AUD -> CNY"),
    ] {
        let fx = host
            .state
            .search_palette_async(sample, PaletteTab::All, 10, Some(1), None)
            .await
            .expect("search localized currency");
        let item = fx
            .items
            .iter()
            .find(|i| i.provider_id.as_deref() == Some("builtin.smart_eval"))
            .unwrap_or_else(|| panic!("expected currency result for `{sample}`"));
        assert!(item.title.contains("CNY"), "unexpected title for {sample}: {}", item.title);
        assert!(
            item.subtitle.contains(expected_pair),
            "unexpected subtitle for {sample}: {}",
            item.subtitle
        );
    }
    // Non-standard country code `TUR` must not match TRY.
    let tur_fx = host
        .state
        .search_palette_async("3600 TUR", PaletteTab::All, 10, Some(1), None)
        .await
        .expect("search 3600 TUR");
    assert!(
        !tur_fx
            .items
            .iter()
            .any(|i| i.provider_id.as_deref() == Some("builtin.smart_eval")),
        "country code TUR must not resolve as a currency"
    );

    // 2. Register an external Tier 2 plugin manifest and verify the Commands tab lists built-ins,
    // quicklinks, and external plugin triggers without spawning any child process.
    let demo_dir = host.plugins_dir.join("note-ext");
    fs::create_dir_all(&demo_dir).expect("create plugin dir");
    fs::write(demo_dir.join("plugin.sh"), "#!/bin/sh\nexit 0\n").expect("write entry");
    let manifest_json = serde_json::json!({
        "apiVersion": 1,
        "id": "ext.quick-note",
        "name": "Quick Note",
        "description": "Capture quick markdown notes",
        "version": "0.1.0",
        "entry": "plugin.sh",
        "triggers": [{ "prefix": ["note"] }],
        "policy": "instant",
        "timeoutMs": 500,
        "idleTimeoutMs": 15000,
        "permissions": [],
        "settingsSchema": []
    });
    fs::write(
        demo_dir.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest_json).expect("serialize manifest"),
    )
    .expect("write manifest");
    host.state.refresh_extensions().await.expect("refresh plugins");

    let catalog = host
        .state
        .search_palette_async("", PaletteTab::Commands, 50, Some(2), None)
        .await
        .expect("search commands tab");
    assert!(catalog.command_count >= 15);
    assert_eq!(catalog.items.len(), catalog.command_count);
    assert!(catalog.items.iter().any(|i| i.id == "shortcut:file_search"));
    assert!(catalog.items.iter().any(|i| i.id == "shortcut:translator"));
    assert!(catalog.items.iter().any(|i| i.id == "shortcut:quicklink:g"));
    assert!(catalog.items.iter().any(|i| i.id == "shortcut:plugin:ext.quick-note"));
    assert!(
        !host
            .state
            .provider_hub()
            .plugin_manager()
            .get_provider("ext.quick-note")
            .expect("plugin handle")
            .is_running(),
        "browsing Commands tab must never spawn external plugin subprocesses"
    );

    // 3. Filtering Commands tab by trigger or Chinese keyword narrows cleanly.
    let filtered = host
        .state
        .search_palette_async("\u{7FFB}\u{8BD1}", PaletteTab::Commands, 20, Some(3), None)
        .await
        .expect("filter commands by Chinese keyword");
    let tr_shortcut = filtered
        .items
        .iter()
        .find(|i| i.id == "shortcut:translator")
        .expect("translator shortcut match");

    // 4. Executing a shortcut catalog item returns `replace_input` with its active trigger.
    let applied = host
        .state
        .execute_palette_item_with_context_async(
            &tr_shortcut.id,
            tr_shortcut.category,
            ExecuteMode::Default,
            Some("apply"),
            tr_shortcut.provider_id.as_deref(),
            tr_shortcut.payload.clone(),
            false,
        )
        .await
        .expect("apply shortcut");
    assert_eq!(applied.response.action, "replace_input");
    assert_eq!(applied.response.replace_query.as_deref(), Some("tr "));

    // 5. Executing `open_settings` opens Settings -> Extensions.
    let cfg = host
        .state
        .execute_palette_item_with_context_async(
            &tr_shortcut.id,
            tr_shortcut.category,
            ExecuteMode::Default,
            Some("open_settings"),
            tr_shortcut.provider_id.as_deref(),
            tr_shortcut.payload.clone(),
            false,
        )
        .await
        .expect("configure shortcut");
    assert!(cfg.open_settings);
    assert_eq!(cfg.open_settings_section.as_deref(), Some("extensions"));

    host.state.shutdown_async().await;
    drop(host.dir);
}
