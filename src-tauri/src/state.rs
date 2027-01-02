//! Shared GUI-independent desktop application state wiring `palex-core` and `palex-clipboard`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime};

use palex_clipboard::{
    CaptureOutcome, ClipListOrder, ClipListQuery, ClipSearchCandidate, ClipboardService,
    ClipboardWatcher, MergedTextCopyOutcome, MergedTextPlan, StoredClipItem,
    is_text_entry_complete_fast,
};
use palex_core::{
    CMD_CHECK_UPDATES, CMD_CLEAR_CLIPBOARD, CMD_QUIT, CMD_REFRESH_APPS, CMD_SEND_FILES,
    CMD_SETTINGS, CMD_TOGGLE_THEME, CompiledQuery, LauncherEngine, ResultCategory,
    ScoredPaletteEntry, SearchFilter, evaluate_expression, open_path_or_url,
    reveal_in_file_manager,
};
use palex_files::{ACTION_SEND_TO_DEVICE, FILE_PROVIDER_ID};
use palex_plugin_api::{
    ConfirmationPrompt, DetailView, IconRef, PaletteAction, PaletteBadge, ProviderCategory,
    ProviderResultItem, RiskLevel, ScopeBadgeDto,
};
use palex_protocol::{ClipKind, DevicePlatform, FileRefPayload, FileTransferSourceMode};
use palex_tools::{DEEPL_API_KEY_NAME, OPENAI_API_KEY_NAME, TRANSLATOR_SECRET_NAMESPACE};
use serde::{Deserialize, Serialize};

use crate::file_transfer::{FileTransferDto, FileTransferManager, resolve_receive_dir};

use crate::provider_hub::{
    CancelStreamTaskResponse, ClearProviderSecretResponse, CurrencyRatesRefreshDto,
    ExtensionSummaryDto, FileSearchTestDto, ProviderHub, ProviderSearchBatch,
    SaveProviderSecretResponse,
};
use crate::settings::{
    AppSettings, AutoClearSearchMode, HomeScreenMode, SyncMode, ThemeMode, save_settings,
};
use crate::sync_manager::{
    DesktopEventSink, LanPeerDto, NoopEventSink, SaveLanSecretResponse, SaveSyncTokenResponse,
    SyncConnectionTestDto, SyncManager, SyncStatusDto,
};
use crate::token_store::{MemoryTokenStore, TokenStore};
use crate::updater::{
    UpdateApplyResult, UpdateEmitFn, UpdateManager, UpdateStatusDto, VerifiedArtifact,
    consume_update_apply_result,
};

/// Prefix applied to clipboard entry IDs in `PaletteResultItem.id`.
pub const CLIP_ID_PREFIX: &str = "clip:";

/// Prefix applied to calculator entry IDs in `PaletteResultItem.id`.
pub const CALC_ID_PREFIX: &str = "calc:";

/// Palette category tab filter matching `src/types/ipc.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaletteTab {
    #[default]
    All,
    Apps,
    Clipboard,
    Pinned,
    Commands,
}

/// Palette result item category matching `src/types/ipc.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaletteCategory {
    App,
    Command,
    Clipboard,
    Calculator,
    File,
    Plugin,
}

/// Execution mode matching `src/types/ipc.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecuteMode {
    #[default]
    Default,
    CopyPlain,
}

fn default_true() -> bool {
    true
}

/// CamelCase clipboard entry DTO matching `ClipboardEntryDto` in `src/types/ipc.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipboardEntryDto {
    pub id: String,
    pub kind: ClipKind,
    pub mime: String,
    pub sha256: String,
    pub byte_size: u64,
    pub preview_text: String,
    pub inline_text: Option<String>,
    pub thumb_data_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumb_path: Option<String>,
    pub blob_path: Option<String>,
    pub image_width: Option<u32>,
    pub image_height: Option<u32>,
    pub origin_device_id: String,
    pub origin_platform: DevicePlatform,
    pub source_app: Option<String>,
    pub created_at_ms: i64,
    pub pinned: bool,
    #[serde(default = "default_true")]
    pub is_text_complete: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_file_paths: Option<Vec<String>>,
}

impl ClipboardEntryDto {
    /// Converts a [`StoredClipItem`] into a frontend DTO, preferring a disk `thumb_path`
    /// (served through Tauri's `asset://` protocol) over inline Base64 `thumb_data_url`
    /// whenever a cached thumbnail file exists on disk.
    pub fn from_stored_with_thumb_path(
        item: StoredClipItem,
        disk_thumb_path: Option<PathBuf>,
    ) -> Self {
        Self::from_stored_with_paths(item, disk_thumb_path, None)
    }

    /// Converts a [`StoredClipItem`] into a frontend DTO with optional disk thumbnail path
    /// and resolved local file paths for `ClipKind::FileRef` entries.
    pub fn from_stored_with_paths(
        item: StoredClipItem,
        disk_thumb_path: Option<PathBuf>,
        local_file_paths: Option<Vec<String>>,
    ) -> Self {
        let is_text_complete = is_text_entry_complete_fast(&item);
        let (thumb_data_url, thumb_path) = match disk_thumb_path {
            Some(path) => (None, Some(path.to_string_lossy().into_owned())),
            None => {
                let data_url = item.thumb_b64.map(|raw| {
                    if raw.starts_with("data:") {
                        raw
                    } else {
                        format!("data:image/webp;base64,{raw}")
                    }
                });
                (data_url, None)
            }
        };
        Self {
            id: item.id,
            kind: item.kind,
            mime: item.mime,
            sha256: item.sha256,
            byte_size: item.byte_size,
            preview_text: item.preview_text,
            inline_text: item.inline_text,
            thumb_data_url,
            thumb_path,
            blob_path: item.blob_path,
            image_width: item.image_width,
            image_height: item.image_height,
            origin_device_id: item.origin_device_id,
            origin_platform: item.origin_platform,
            source_app: item.source_app,
            created_at_ms: item.last_used_at_ms.max(item.created_at_ms),
            pinned: item.pinned,
            is_text_complete,
            local_file_paths,
        }
    }
}

impl From<StoredClipItem> for ClipboardEntryDto {
    fn from(item: StoredClipItem) -> Self {
        Self::from_stored_with_thumb_path(item, None)
    }
}

/// CamelCase ranked palette row matching `PaletteResultItem` in `src/types/ipc.ts`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaletteResultItem {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub category: PaletteCategory,
    pub score: u32,
    pub match_indices: Vec<usize>,
    pub icon_path: Option<String>,
    pub command_id: Option<String>,
    pub app_path: Option<String>,
    pub calculator_value: Option<String>,
    pub clip: Option<ClipboardEntryDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge: Option<PaletteBadge>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<IconRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<PaletteAction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<DetailView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<serde_json::Value>,
    #[serde(default)]
    pub highlight_card: bool,
    #[serde(default)]
    pub risk: RiskLevel,
}

/// Response DTO for `search_palette`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaletteSearchResponse {
    pub items: Vec<PaletteResultItem>,
    pub total_count: usize,
    pub indexed_app_count: usize,
    pub clipboard_count: usize,
    #[serde(default)]
    pub pinned_count: usize,
    #[serde(default)]
    pub has_more: bool,
    #[serde(default)]
    pub command_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_scope: Option<ScopeBadgeDto>,
    #[serde(default)]
    pub pending_providers: Vec<String>,
}

/// Response DTO for `execute_palette_item`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutePaletteItemResponse {
    pub action: String,
    pub message: String,
    #[serde(default)]
    pub keep_open: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<DetailView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replace_query: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs_confirmation: Option<ConfirmationPrompt>,
}

impl ExecutePaletteItemResponse {
    pub fn simple(action: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            action: action.into(),
            message: message.into(),
            keep_open: false,
            detail: None,
            task_id: None,
            replace_query: None,
            needs_confirmation: None,
        }
    }
}

/// Response DTO for `toggle_pin_clip`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TogglePinClipResponse {
    pub id: String,
    pub pinned: bool,
}

/// Response DTO for `delete_clip`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteClipResponse {
    pub deleted: bool,
}

/// Response DTO for `clear_unpinned_clips`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClearUnpinnedClipsResponse {
    pub removed_count: usize,
}

/// Response DTO for `refresh_app_index`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshAppIndexResponse {
    pub indexed_app_count: usize,
}

/// Side-effect plan produced by [`DesktopState::execute_palette_item`] for Tauri command handlers.
#[derive(Debug, Clone)]
pub struct ExecuteOutcome {
    pub response: ExecutePaletteItemResponse,
    pub hide_palette: bool,
    pub open_settings: bool,
    pub open_settings_section: Option<String>,
    pub emit_clipboard_updated: bool,
    pub emit_settings_updated: Option<AppSettings>,
    pub request_quit: bool,
}

/// Strips the optional `"clip:"` prefix so IPC callers may pass either `"clip:<id>"` or `"<id>"`.
pub fn strip_clip_prefix(id: &str) -> &str {
    id.strip_prefix(CLIP_ID_PREFIX).unwrap_or(id)
}

/// Minimum interval between opportunistic app-directory `mtime` checks while typing.
const APP_STALENESS_CHECK_COOLDOWN: Duration = Duration::from_secs(3);

/// Lazy refresh interval for macOS OS-level application usage metadata (`mdls`) on palette open.
const OS_USAGE_REFRESH_INTERVAL: Duration = Duration::from_secs(30 * 60);

/// Number of top frequently used applications pinned above clipboard items in `FrequentFirst` mode.
const HOME_FREQUENT_APP_SLOTS: usize = 5;

/// Number of top pinned clipboard entries surfaced right below frequent apps in `FrequentFirst` mode.
const HOME_PINNED_CLIP_SLOTS: usize = 3;

/// Number of recent unpinned clipboard entries surfaced below pinned clips in `FrequentFirst` mode.
const HOME_RECENT_CLIP_SLOTS: usize = 6;

/// Thread-safe desktop application state shared across Tauri commands, tray actions, watcher, and sync.
pub struct DesktopState {
    launcher: Arc<Mutex<LauncherEngine>>,
    clipboard: Arc<ClipboardService>,
    settings: Arc<RwLock<AppSettings>>,
    settings_path: PathBuf,
    data_dir: PathBuf,
    token_store: Arc<dyn TokenStore>,
    event_sink: Arc<RwLock<Arc<dyn DesktopEventSink>>>,
    sync_manager: Arc<SyncManager>,
    file_transfer: Arc<FileTransferManager>,
    provider_hub: Arc<ProviderHub>,
    updater: Arc<UpdateManager>,
    pending_update_apply_result: Mutex<Option<UpdateApplyResult>>,
    pending_send_files: Mutex<Vec<String>>,
    last_calculator_value: Mutex<Option<String>>,
    last_palette_hidden: Mutex<Option<(Instant, SystemTime)>>,
    palette_clipboard_dirty: AtomicBool,
    palette_sync_dirty: AtomicBool,
    app_refresh_in_flight: AtomicBool,
    last_app_staleness_check: Mutex<Option<Instant>>,
    last_app_index_refreshed: Mutex<Option<Instant>>,
    watcher: Mutex<Option<ClipboardWatcher>>,
}

impl DesktopState {
    /// Creates a desktop state container with an isolated in-memory token store (convenience for tests).
    pub fn new(
        launcher: LauncherEngine,
        clipboard: Arc<ClipboardService>,
        settings: AppSettings,
        settings_path: PathBuf,
    ) -> Self {
        let sync_state_path = settings_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.join("sync-states"))
            .unwrap_or_else(|| PathBuf::from("sync-states"));
        Self::with_sync(
            launcher,
            clipboard,
            settings,
            settings_path,
            sync_state_path,
            Arc::new(MemoryTokenStore::new()),
        )
    }

    /// Creates a desktop state container wired with a `TokenStore` and persisted sync cursor path.
    pub fn with_sync(
        launcher: LauncherEngine,
        clipboard: Arc<ClipboardService>,
        settings: AppSettings,
        settings_path: PathBuf,
        sync_state_path: PathBuf,
        token_store: Arc<dyn TokenStore>,
    ) -> Self {
        let base_dir = settings_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf);
        let cache_dir = base_dir.as_ref().map(|d| d.join("cache"));
        let plugins_dir = base_dir
            .as_ref()
            .map(|d| d.join("plugins"))
            .unwrap_or_else(|| PathBuf::from("plugins"));
        Self::with_paths(
            launcher,
            clipboard,
            settings,
            settings_path,
            sync_state_path,
            cache_dir,
            plugins_dir,
            token_store,
        )
    }

    /// Creates a desktop state container with explicit cache and plugins directories (used by Tauri host).
    #[allow(clippy::too_many_arguments)]
    pub fn with_paths(
        launcher: LauncherEngine,
        clipboard: Arc<ClipboardService>,
        settings: AppSettings,
        settings_path: PathBuf,
        sync_state_path: PathBuf,
        cache_dir: Option<PathBuf>,
        plugins_dir: PathBuf,
        token_store: Arc<dyn TokenStore>,
    ) -> Self {
        let sanitized = settings.sanitized();
        let _ = clipboard.update_device_id(&sanitized.device_id);
        let initial_extensions = sanitized.extensions.clone();
        let shared_settings = Arc::new(RwLock::new(sanitized));
        let event_sink: Arc<RwLock<Arc<dyn DesktopEventSink>>> =
            Arc::new(RwLock::new(Arc::new(NoopEventSink)));
        let sync_manager = Arc::new(SyncManager::new(
            Arc::clone(&clipboard),
            Arc::clone(&shared_settings),
            Arc::clone(&token_store),
            sync_state_path,
            Arc::clone(&event_sink),
        ));
        let data_dir = settings_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let file_transfer = FileTransferManager::new(
            data_dir.clone(),
            Arc::clone(&shared_settings),
            Arc::clone(&clipboard),
            Arc::clone(&sync_manager),
            Arc::clone(&event_sink),
        );
        let file_transfer_hook = Arc::clone(&file_transfer);
        sync_manager.set_remote_file_ref_hook(Some(Arc::new(move |item| {
            file_transfer_hook.on_remote_file_ref_received(item);
        })));
        let shared_launcher = Arc::new(Mutex::new(launcher));
        let provider_hub = Arc::new(ProviderHub::new(
            cache_dir.as_deref(),
            plugins_dir,
            &initial_extensions,
            Arc::clone(&clipboard),
            Arc::clone(&shared_launcher),
            Arc::clone(&token_store),
            Arc::clone(&event_sink),
            sync_manager.runtime_handle(),
        ));

        let updater = Arc::new(UpdateManager::new(
            env!("CARGO_PKG_VERSION"),
            cache_dir.clone(),
        ));
        let pending_update_apply_result = consume_update_apply_result(&data_dir);

        Self {
            launcher: shared_launcher,
            clipboard,
            settings: shared_settings,
            settings_path,
            data_dir,
            token_store,
            event_sink,
            sync_manager,
            file_transfer,
            provider_hub,
            updater,
            pending_update_apply_result: Mutex::new(pending_update_apply_result),
            pending_send_files: Mutex::new(Vec::new()),
            last_calculator_value: Mutex::new(None),
            last_palette_hidden: Mutex::new(None),
            palette_clipboard_dirty: AtomicBool::new(false),
            palette_sync_dirty: AtomicBool::new(false),
            app_refresh_in_flight: AtomicBool::new(false),
            last_app_staleness_check: Mutex::new(None),
            last_app_index_refreshed: Mutex::new(None),
            watcher: Mutex::new(None),
        }
    }

    /// Attaches a UI event sink (for example the Tauri `AppHandle` emitter).
    pub fn set_event_sink(&self, sink: Arc<dyn DesktopEventSink>) {
        if let Ok(mut guard) = self.event_sink.write() {
            *guard = sink;
        }
    }

    /// Returns a handle to the underlying clipboard service.
    pub fn clipboard(&self) -> Arc<ClipboardService> {
        Arc::clone(&self.clipboard)
    }

    /// Returns a handle to the sync lifecycle manager.
    pub fn sync_manager(&self) -> Arc<SyncManager> {
        Arc::clone(&self.sync_manager)
    }

    /// Returns a handle to the streaming file transfer manager.
    pub fn file_transfer(&self) -> Arc<FileTransferManager> {
        Arc::clone(&self.file_transfer)
    }

    /// Queues local file paths (from `--send` CLI forwarding, drag-drop, or `f ` search)
    /// so the Command Palette opens the Quick Send panel immediately even across WebView restarts.
    pub fn enqueue_pending_send_files(&self, paths: Vec<String>) -> Vec<String> {
        let Ok(mut guard) = self.pending_send_files.lock() else {
            return Vec::new();
        };
        for raw in paths {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && !guard.iter().any(|existing| existing == trimmed) {
                guard.push(trimmed.to_string());
            }
        }
        guard.clone()
    }

    /// Drains any pending `--send` / drag-drop file paths queued for the Command Palette UI.
    pub fn take_pending_send_files(&self) -> Vec<String> {
        self.pending_send_files
            .lock()
            .map(|mut guard| std::mem::take(&mut *guard))
            .unwrap_or_default()
    }

    /// Returns all tracked file transfers ordered newest-first.
    pub fn list_file_transfers(&self) -> Vec<FileTransferDto> {
        self.file_transfer.list_transfers()
    }

    /// Starts an explicit streaming file transfer over LAN P2P (preferred) or Relay (`<= 200 MiB`).
    pub async fn send_files_async(
        &self,
        paths: Vec<String>,
        target_device_id: Option<String>,
    ) -> Result<FileTransferDto, String> {
        let path_bufs: Vec<PathBuf> = paths
            .into_iter()
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .collect();
        self.file_transfer
            .send_files(path_bufs, target_device_id, FileTransferSourceMode::ExplicitSend)
            .await
    }

    /// Pulls an `AvailableToPull` transfer on demand.
    pub async fn pull_transfer_file_async(&self, transfer_id: &str) -> Result<FileTransferDto, String> {
        self.file_transfer.pull_transfer(transfer_id).await
    }

    /// Cancels an active send or receive transfer.
    pub async fn cancel_file_transfer_async(&self, transfer_id: &str) -> Result<FileTransferDto, String> {
        self.file_transfer.cancel_transfer(transfer_id).await
    }

    /// Removes terminal (completed / failed / cancelled) transfers from history.
    pub fn clear_finished_transfers(&self) -> Vec<FileTransferDto> {
        self.file_transfer.clear_finished()
    }

    /// Copies the locally saved files of a transfer to the OS clipboard on explicit user click.
    pub fn copy_transfer_files_to_clipboard(&self, transfer_id: &str) -> Result<usize, String> {
        self.file_transfer.copy_transfer_files_to_clipboard(transfer_id)
    }

    /// Opens a locally saved (or sent) file from a transfer using the OS default application.
    pub fn open_transfer_file(&self, transfer_id: &str, file_index: Option<u32>) -> Result<(), String> {
        let target = self.resolve_transfer_target_path(transfer_id, file_index)?;
        open_path_or_url(&target.to_string_lossy())
            .map_err(|err| format!("failed to open file: {err}"))
    }

    /// Reveals a locally saved (or sent) file from a transfer in Explorer / Finder.
    pub fn reveal_transfer_file(&self, transfer_id: &str, file_index: Option<u32>) -> Result<(), String> {
        let target = self.resolve_transfer_target_path(transfer_id, file_index)?;
        reveal_in_file_manager(&target)
            .map_err(|err| format!("failed to reveal file: {err}"))
    }

    /// Opens the configured file receive directory (`~/Downloads/Palex` by default), creating it if needed.
    pub fn open_transfer_receive_dir(&self) -> Result<String, String> {
        let settings = self.get_settings()?;
        let dir = resolve_receive_dir(&settings.file_transfer);
        std::fs::create_dir_all(&dir)
            .map_err(|err| format!("failed to create receive folder: {err}"))?;
        let dir_str = dir.to_string_lossy().into_owned();
        open_path_or_url(&dir_str).map_err(|err| format!("failed to open receive folder: {err}"))?;
        Ok(dir_str)
    }

    fn resolve_transfer_target_path(
        &self,
        transfer_id: &str,
        file_index: Option<u32>,
    ) -> Result<PathBuf, String> {
        if let Some(idx) = file_index {
            for dto in self.file_transfer.list_transfers() {
                if dto.transfer_id == transfer_id
                    && let Some(file) = dto.files.iter().find(|f| f.file_index == idx)
                    && let Some(path) = file.local_path.as_deref()
                    && Path::new(path).exists()
                {
                    return Ok(PathBuf::from(path));
                }
            }
        }
        let paths = self.file_transfer.resolve_transfer_local_paths(transfer_id);
        let idx = file_index.unwrap_or(0) as usize;
        paths
            .get(idx)
            .or_else(|| paths.first())
            .cloned()
            .ok_or_else(|| "No local file exists on disk for this transfer.".to_string())
    }

    /// Returns a handle to the Tier 1 + Tier 2 provider coordinator.
    pub fn provider_hub(&self) -> Arc<ProviderHub> {
        Arc::clone(&self.provider_hub)
    }

    /// Returns the resolved application data directory for this desktop instance.
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// Returns a handle to the cross-platform GitHub Releases updater manager.
    pub fn updater(&self) -> Arc<UpdateManager> {
        Arc::clone(&self.updater)
    }

    /// Cancels an active update download if one is running.
    pub fn cancel_update_download(&self) -> bool {
        let emitter = self.update_emitter();
        self.updater.cancel_download(Some(&emitter))
    }

    /// Consumes the post-update apply outcome recorded by the detached update helper on previous launch.
    pub fn take_update_apply_result(&self) -> Option<UpdateApplyResult> {
        self.pending_update_apply_result
            .lock()
            .ok()
            .and_then(|mut guard| guard.take())
    }

    /// Returns a callback that forwards [`UpdateStatusDto`] snapshots to the active event sink.
    pub fn update_emitter(&self) -> UpdateEmitFn {
        let sink_lock = Arc::clone(&self.event_sink);
        Arc::new(move |status: &UpdateStatusDto| {
            if let Ok(guard) = sink_lock.read() {
                guard.emit_update_status(status);
            }
        })
    }

    /// Returns the latest cached updater status snapshot.
    pub fn get_update_status(&self) -> UpdateStatusDto {
        self.updater.status()
    }

    /// Queries GitHub Releases for a newer version of Palex and emits live status updates.
    pub async fn check_for_updates_async(&self) -> Result<UpdateStatusDto, String> {
        self.updater
            .check_for_updates(Some(self.update_emitter()))
            .await
    }

    /// Downloads and SHA-256 verifies the pending release artifact for this platform.
    pub async fn download_and_verify_update_async(&self) -> Result<VerifiedArtifact, String> {
        self.updater
            .download_and_verify(Some(self.update_emitter()))
            .await
    }

    /// Opens the latest GitHub Release web page in the user's default browser.
    pub fn open_release_page(&self) -> Result<(), String> {
        let url = self.updater.release_page_url();
        open_path_or_url(&url).map_err(|err| format!("failed to open release page: {err}"))
    }

    /// Records when the Command Palette window transitioned from visible to hidden.
    ///
    /// Captures both monotonic [`Instant`] (immune to backward wall-clock adjustments)
    /// and wall-clock [`SystemTime`] (advances across OS sleep) with zero background timers.
    pub fn mark_palette_hidden(&self) {
        self.mark_palette_hidden_at(Instant::now(), SystemTime::now());
    }

    fn mark_palette_hidden_at(&self, now_instant: Instant, now_wall: SystemTime) {
        if let Ok(mut guard) = self.last_palette_hidden.lock() {
            *guard = Some((now_instant, now_wall));
        }
    }

    /// Consumes the recorded hide timestamp when reopening the palette and decides whether
    /// the frontend should reset search query, scope, tab, and detail state to blank.
    pub fn take_should_clear_on_palette_open(&self) -> bool {
        self.take_should_clear_on_palette_open_at(Instant::now(), SystemTime::now())
    }

    fn take_should_clear_on_palette_open_at(
        &self,
        now_instant: Instant,
        now_wall: SystemTime,
    ) -> bool {
        let mode = self
            .settings
            .read()
            .map(|s| s.auto_clear_search)
            .unwrap_or(AutoClearSearchMode::Immediately);
        let hidden_at = self
            .last_palette_hidden
            .lock()
            .ok()
            .and_then(|mut guard| guard.take());

        match mode {
            AutoClearSearchMode::Immediately => true,
            AutoClearSearchMode::Never => false,
            timed => {
                let Some((hidden_instant, hidden_wall)) = hidden_at else {
                    return false;
                };
                let mono_elapsed = now_instant.saturating_duration_since(hidden_instant);
                let wall_elapsed = now_wall
                    .duration_since(hidden_wall)
                    .unwrap_or(Duration::ZERO);
                timed.should_clear_after(mono_elapsed.max(wall_elapsed))
            }
        }
    }

    /// Marks that clipboard or app-index data changed while the Palette window was hidden.
    pub fn mark_palette_clipboard_dirty(&self) {
        self.palette_clipboard_dirty.store(true, Ordering::Release);
    }

    /// Consumes the hidden-clipboard dirty flag when the Palette window reopens.
    pub fn take_palette_clipboard_dirty(&self) -> bool {
        self.palette_clipboard_dirty.swap(false, Ordering::AcqRel)
    }

    /// Marks that sync status changed while the Palette window was hidden.
    pub fn mark_palette_sync_dirty(&self) {
        self.palette_sync_dirty.store(true, Ordering::Release);
    }

    /// Consumes the hidden-sync dirty flag when the Palette window reopens.
    pub fn take_palette_sync_dirty(&self) -> bool {
        self.palette_sync_dirty.swap(false, Ordering::AcqRel)
    }

    /// Clears pending hidden-dirty flags (called when a fresh Palette WebView mounts from scratch).
    pub fn clear_palette_dirty_flags(&self) {
        self.palette_clipboard_dirty.store(false, Ordering::Release);
        self.palette_sync_dirty.store(false, Ordering::Release);
    }

    /// Schedules initial manifest discovery of `<data_dir>/plugins` without spawning child processes.
    pub fn start_providers_discovery(&self) {
        self.provider_hub.schedule_initial_plugin_discovery();
    }

    /// Stores the active background clipboard watcher for cooperative shutdown on exit.
    pub fn attach_watcher(&self, watcher: ClipboardWatcher) {
        if let Ok(mut guard) = self.watcher.lock() {
            *guard = Some(watcher);
        }
    }

    /// Stops and joins the background clipboard watcher if running.
    pub fn stop_watcher(&self) {
        if let Ok(mut guard) = self.watcher.lock()
            && let Some(watcher) = guard.take()
        {
            watcher.stop();
        }
    }

    /// Cleanly stops the clipboard watcher, file transfers, streaming shell tasks, external plugins, and sync client.
    pub fn shutdown(&self) {
        self.stop_watcher();
        self.file_transfer.shutdown();
        self.provider_hub.shutdown_blocking();
        self.sync_manager.shutdown_blocking();
    }

    /// Async shutdown helper for tests and async runtimes.
    pub async fn shutdown_async(&self) {
        self.stop_watcher();
        self.file_transfer.shutdown();
        self.provider_hub.shutdown_async().await;
        self.sync_manager.shutdown_async().await;
    }

    /// Schedules initial sync reconciliation on startup (non-blocking).
    pub fn start_sync_if_enabled(&self) {
        self.sync_manager.schedule_reconcile(false);
    }

    /// Handles a locally captured clipboard item from `ClipboardWatcher`: notifies UI and pushes to sync.
    pub fn on_local_clip_captured(&self, item: StoredClipItem) {
        self.sync_manager
            .note_local_clip_captured(item.created_at_ms);
        if let Ok(guard) = self.event_sink.read() {
            guard.emit_clipboard_updated();
        }
        if item.kind == ClipKind::FileRef {
            self.file_transfer.handle_local_clipboard_file_ref(item);
        } else {
            self.sync_manager.spawn_push_captured_item(item);
        }
    }

    /// Polls the OS clipboard once and awaits any sync blob upload + metadata push (for deterministic E2E tests).
    pub async fn poll_clipboard_once_and_sync(&self) -> Result<CaptureOutcome, String> {
        let outcome = self
            .clipboard
            .poll_once()
            .map_err(|err| format!("failed to poll clipboard: {err}"))?;
        if let CaptureOutcome::Captured(ref item) = outcome {
            self.sync_manager
                .note_local_clip_captured(item.created_at_ms);
            if let Ok(guard) = self.event_sink.read() {
                guard.emit_clipboard_updated();
            }
            if item.kind == ClipKind::FileRef {
                self.file_transfer
                    .handle_local_clipboard_file_ref((**item).clone());
            } else {
                self.sync_manager
                    .push_captured_item_async((**item).clone())
                    .await?;
            }
        }
        Ok(outcome)
    }

    /// Rescans installed applications off-lock and updates the bounded 64px icon cache.
    pub fn refresh_app_index(&self) -> Result<RefreshAppIndexResponse, String> {
        let (app_dirs, icon_cache) = {
            let engine = self
                .launcher
                .lock()
                .map_err(|_| "launcher state lock poisoned".to_string())?;
            engine.scan_snapshot()
        };
        let prepared = LauncherEngine::prepare_app_scan(&app_dirs, icon_cache.as_ref());
        let mut engine = self
            .launcher
            .lock()
            .map_err(|_| "launcher state lock poisoned".to_string())?;
        let indexed_app_count = engine.apply_prepared_apps(prepared);
        if let Ok(mut guard) = self.last_app_index_refreshed.lock() {
            *guard = Some(Instant::now());
        }
        Ok(RefreshAppIndexResponse { indexed_app_count })
    }

    /// Lazily checks whether any configured application directory changed `mtime` since the
    /// last index scan (or on macOS whether OS usage metadata is older than 30 minutes on open),
    /// spawning a single non-blocking background refresh when stale.
    ///
    /// Runs zero background timers or idle wakeups: called only when summoning the palette
    /// (`force_check = true`) or opportunistically during `All`/`Apps` searches (`force_check = false`,
    /// throttled to [`APP_STALENESS_CHECK_COOLDOWN`]).
    pub fn maybe_spawn_stale_app_refresh(self: &Arc<Self>, force_check: bool) -> bool {
        if self.app_refresh_in_flight.load(Ordering::Acquire) {
            return false;
        }
        let now = Instant::now();
        if let Ok(mut guard) = self.last_app_staleness_check.lock() {
            if !force_check
                && let Some(prev) = *guard
                && now.saturating_duration_since(prev) < APP_STALENESS_CHECK_COOLDOWN
            {
                return false;
            }
            *guard = Some(now);
        }

        let (is_dir_stale, has_app_dirs) = self
            .launcher
            .lock()
            .map(|engine| (engine.app_index_is_stale(), !engine.scan_snapshot().0.is_empty()))
            .unwrap_or((false, false));

        let is_os_usage_stale = cfg!(target_os = "macos")
            && force_check
            && has_app_dirs
            && self
                .last_app_index_refreshed
                .lock()
                .ok()
                .and_then(|guard| *guard)
                .is_some_and(|prev| now.saturating_duration_since(prev) >= OS_USAGE_REFRESH_INTERVAL);

        if !is_dir_stale && !is_os_usage_stale {
            return false;
        }

        if self
            .app_refresh_in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return false;
        }

        let state = Arc::clone(self);
        self.sync_manager.runtime_handle().spawn_blocking(move || {
            struct RefreshInFlightReset<'a>(&'a AtomicBool);
            impl Drop for RefreshInFlightReset<'_> {
                fn drop(&mut self) {
                    self.0.store(false, Ordering::Release);
                }
            }
            let _reset = RefreshInFlightReset(&state.app_refresh_in_flight);
            if state.refresh_app_index().is_ok()
                && let Ok(sink) = state.event_sink.read()
            {
                sink.emit_clipboard_updated();
            }
        });
        true
    }

    /// Searches applications, built-in commands, inline calculator, local clipboard history,
    /// and Tier 1/Tier 2 providers synchronously (backward-compatible entrypoint).
    pub fn search_palette(
        &self,
        query: &str,
        tab: PaletteTab,
        limit: usize,
    ) -> Result<PaletteSearchResponse, String> {
        self.search_palette_paged(query, tab, limit, 0)
    }

    /// Paginated synchronous palette search supporting `offset` for incremental browsing.
    pub fn search_palette_paged(
        &self,
        query: &str,
        tab: PaletteTab,
        limit: usize,
        offset: usize,
    ) -> Result<PaletteSearchResponse, String> {
        let effective_limit = limit.clamp(1, 1_000);
        let provider_limit = if tab == PaletteTab::Commands {
            offset.saturating_add(effective_limit).min(500)
        } else {
            effective_limit.min(200)
        };
        let provider_batch =
            self.provider_hub
                .search_blocking(query, tab, provider_limit, None, None);
        self.assemble_search_response(query, tab, effective_limit, offset, provider_batch)
    }

    /// Asynchronous two-phase palette search supporting `query_id` cancellation,
    /// scoped triggers (`f `, `tr `, `> `, `ssh `, etc.), and Phase 2 `search-patch` streaming.
    pub async fn search_palette_async(
        &self,
        query: &str,
        tab: PaletteTab,
        limit: usize,
        query_id: Option<u64>,
        scope: Option<&str>,
    ) -> Result<PaletteSearchResponse, String> {
        self.search_palette_paged_async(query, tab, limit, 0, query_id, scope)
            .await
    }

    /// Paginated asynchronous two-phase palette search supporting `offset` browsing.
    pub async fn search_palette_paged_async(
        &self,
        query: &str,
        tab: PaletteTab,
        limit: usize,
        offset: usize,
        query_id: Option<u64>,
        scope: Option<&str>,
    ) -> Result<PaletteSearchResponse, String> {
        let effective_limit = limit.clamp(1, 1_000);
        let provider_limit = if tab == PaletteTab::Commands {
            offset.saturating_add(effective_limit).min(500)
        } else {
            effective_limit.min(200)
        };
        let provider_batch = self
            .provider_hub
            .search_async(query, tab, provider_limit, query_id, scope)
            .await;
        self.assemble_search_response(query, tab, effective_limit, offset, provider_batch)
    }

    /// Offloads blocking SQLite FTS5 + fuzzy ranking work onto Tokio's blocking pool so
    /// interactive palette IPC never stalls async Tokio worker threads.
    pub async fn search_palette_paged_offloaded(
        self: &Arc<Self>,
        query: String,
        tab: PaletteTab,
        limit: usize,
        offset: usize,
        query_id: Option<u64>,
        scope: Option<String>,
    ) -> Result<PaletteSearchResponse, String> {
        let effective_limit = limit.clamp(1, 1_000);
        let provider_limit = if tab == PaletteTab::Commands {
            offset.saturating_add(effective_limit).min(500)
        } else {
            effective_limit.min(200)
        };
        let provider_batch = self
            .provider_hub
            .search_async(&query, tab, provider_limit, query_id, scope.as_deref())
            .await;
        let state = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            state.assemble_search_response(&query, tab, effective_limit, offset, provider_batch)
        })
        .await
        .map_err(|err| format!("search task join failed: {err}"))?
    }

    fn assemble_search_response(
        &self,
        query: &str,
        tab: PaletteTab,
        effective_limit: usize,
        offset: usize,
        provider_batch: ProviderSearchBatch,
    ) -> Result<PaletteSearchResponse, String> {
        let trimmed = query.trim();
        let is_empty_query = trimmed.is_empty();
        let exclusive_scope = provider_batch.exclusive_scope;
        let home_screen_mode = self
            .settings
            .read()
            .map(|s| s.home_screen_mode)
            .unwrap_or_default();
        let is_empty_all_home = !exclusive_scope && is_empty_query && tab == PaletteTab::All;
        let skip_clipboard_for_apps_only =
            is_empty_all_home && home_screen_mode == HomeScreenMode::AppsOnly;

        let (indexed_app_count, launcher_entries) = {
            let engine = self
                .launcher
                .lock()
                .map_err(|_| "launcher state lock poisoned".to_string())?;
            let count = engine.app_count();
            let entries = if exclusive_scope {
                Vec::new()
            } else {
                match tab {
                    PaletteTab::All => engine.search(trimmed, SearchFilter::All, usize::MAX),
                    PaletteTab::Apps => engine.search(trimmed, SearchFilter::Apps, usize::MAX),
                    PaletteTab::Clipboard | PaletteTab::Pinned | PaletteTab::Commands => Vec::new(),
                }
            };
            (count, entries)
        };

        let clipboard_count = self
            .clipboard
            .count_items()
            .map_err(|err| format!("failed to count clipboard items: {err}"))?;
        let pinned_count = self
            .clipboard
            .count_pinned_items()
            .map_err(|err| format!("failed to count pinned clipboard items: {err}"))?;

        let is_direct_clipboard_browse = !exclusive_scope
            && is_empty_query
            && matches!(tab, PaletteTab::Clipboard | PaletteTab::Pinned);

        if is_direct_clipboard_browse {
            let total_count = if tab == PaletteTab::Pinned {
                pinned_count
            } else {
                clipboard_count
            };
            let mut results = Vec::new();
            if offset < total_count {
                let list_query = ClipListQuery {
                    pinned_only: tab == PaletteTab::Pinned,
                    kind: None,
                    query: None,
                    limit: effective_limit,
                    offset,
                    order: ClipListOrder::PinnedFirst,
                };
                let clips = self
                    .clipboard
                    .list_items(&list_query)
                    .map_err(|err| format!("failed to list clipboard items: {err}"))?;
                results.reserve(clips.len());
                for (idx, clip) in clips.into_iter().enumerate() {
                    let rank = offset.saturating_add(idx);
                    let score =
                        1_000_000_u32.saturating_sub(u32::try_from(rank).unwrap_or(u32::MAX));
                    results.push(map_clip_entry(
                        clip,
                        score,
                        Vec::new(),
                        self.clipboard.as_ref(),
                    ));
                }
            }
            let has_more = offset.saturating_add(results.len()) < total_count;

            return Ok(PaletteSearchResponse {
                items: results,
                total_count,
                indexed_app_count,
                clipboard_count,
                pinned_count,
                has_more,
                command_count: provider_batch.command_count,
                query_id: Some(provider_batch.query_id),
                active_scope: provider_batch.active_scope,
                pending_providers: provider_batch.pending_providers,
            });
        }

        enum RankedItem {
            Ready(Box<PaletteResultItem>),
            DeferredClip {
                clip_id: String,
                score: u32,
                match_indices: Vec<usize>,
            },
        }

        struct SortSlot {
            score: u32,
            title_lower: String,
            id: String,
            item: RankedItem,
        }

        let mut ranked: Vec<SortSlot> = Vec::new();
        let mut extra_clip_total: usize = 0;

        if is_empty_all_home {
            let mut freq_app_rank = 0usize;
            let mut unused_app_rank = 0usize;
            let mut freq_cmd_rank = 0usize;
            let mut unused_cmd_rank = 0usize;

            for entry in launcher_entries {
                if home_screen_mode == HomeScreenMode::AppsOnly
                    && entry.category != ResultCategory::App
                {
                    continue;
                }
                let score = match home_screen_mode {
                    HomeScreenMode::AppsOnly => {
                        let rank = freq_app_rank;
                        freq_app_rank += 1;
                        1_000_000_u32.saturating_sub(u32::try_from(rank).unwrap_or(u32::MAX))
                    }
                    HomeScreenMode::FrequentFirst => match entry.category {
                        ResultCategory::App if entry.score > 0 => {
                            let rank = freq_app_rank;
                            freq_app_rank += 1;
                            if rank < HOME_FREQUENT_APP_SLOTS {
                                900_000_u32.saturating_sub((rank as u32) * 1_000)
                            } else {
                                480_000_u32.saturating_sub(
                                    ((rank - HOME_FREQUENT_APP_SLOTS) as u32) * 100,
                                )
                            }
                        }
                        ResultCategory::App => {
                            let rank = unused_app_rank;
                            unused_app_rank += 1;
                            400_000_u32.saturating_sub(u32::try_from(rank).unwrap_or(u32::MAX))
                        }
                        ResultCategory::Command if entry.score > 0 => {
                            let rank = freq_cmd_rank;
                            freq_cmd_rank += 1;
                            520_000_u32.saturating_sub((rank as u32) * 1_000)
                        }
                        ResultCategory::Command => {
                            let rank = unused_cmd_rank;
                            unused_cmd_rank += 1;
                            420_000_u32.saturating_sub((rank as u32) * 100)
                        }
                        ResultCategory::Calculator | ResultCategory::Clipboard => entry.score,
                    },
                    HomeScreenMode::ClipboardFirst => match entry.category {
                        ResultCategory::App if entry.score > 0 => {
                            let rank = freq_app_rank;
                            freq_app_rank += 1;
                            500_000_u32.saturating_sub((rank as u32) * 100)
                        }
                        ResultCategory::App => {
                            let rank = unused_app_rank;
                            unused_app_rank += 1;
                            420_000_u32.saturating_sub(u32::try_from(rank).unwrap_or(u32::MAX))
                        }
                        ResultCategory::Command if entry.score > 0 => {
                            let rank = freq_cmd_rank;
                            freq_cmd_rank += 1;
                            460_000_u32.saturating_sub((rank as u32) * 100)
                        }
                        ResultCategory::Command => {
                            let rank = unused_cmd_rank;
                            unused_cmd_rank += 1;
                            400_000_u32.saturating_sub((rank as u32) * 100)
                        }
                        ResultCategory::Calculator | ResultCategory::Clipboard => entry.score,
                    },
                };
                let mapped = map_launcher_entry_with_score(entry, trimmed, score);
                ranked.push(SortSlot {
                    score: mapped.score,
                    title_lower: mapped.title.to_lowercase(),
                    id: mapped.id.clone(),
                    item: RankedItem::Ready(Box::new(mapped)),
                });
            }
        } else if !exclusive_scope && is_empty_query && tab == PaletteTab::Apps {
            // Preserve LauncherEngine's exact blended frequency + recency + alphabetical order.
            for (rank, entry) in launcher_entries.into_iter().enumerate() {
                let score = 1_000_000_u32.saturating_sub(u32::try_from(rank).unwrap_or(u32::MAX));
                let mapped = map_launcher_entry_with_score(entry, trimmed, score);
                ranked.push(SortSlot {
                    score: mapped.score,
                    title_lower: mapped.title.to_lowercase(),
                    id: mapped.id.clone(),
                    item: RankedItem::Ready(Box::new(mapped)),
                });
            }
        } else {
            for entry in launcher_entries {
                if entry.category == ResultCategory::Calculator
                    && let Ok(mut calc_guard) = self.last_calculator_value.lock()
                {
                    *calc_guard = entry.calculator_value.clone();
                }
                let score = entry.score;
                let mapped = map_launcher_entry_with_score(entry, trimmed, score);
                ranked.push(SortSlot {
                    score: mapped.score,
                    title_lower: mapped.title.to_lowercase(),
                    id: mapped.id.clone(),
                    item: RankedItem::Ready(Box::new(mapped)),
                });
            }
        }

        if !exclusive_scope
            && !skip_clipboard_for_apps_only
            && matches!(tab, PaletteTab::All | PaletteTab::Clipboard | PaletteTab::Pinned)
        {
            let available_clips = if tab == PaletteTab::Pinned {
                pinned_count
            } else {
                clipboard_count
            };
            if available_clips > 0 {
                if is_empty_query {
                    let fetch_limit = available_clips.min(100);
                    let list_query = ClipListQuery {
                        pinned_only: tab == PaletteTab::Pinned,
                        kind: None,
                        query: None,
                        limit: fetch_limit,
                        offset: 0,
                        order: ClipListOrder::PinnedFirst,
                    };
                    let clips = self
                        .clipboard
                        .list_items(&list_query)
                        .map_err(|err| format!("failed to list clipboard items: {err}"))?;

                    let mut pinned_seen = 0usize;
                    let mut unpinned_seen = 0usize;

                    for (idx, clip) in clips.into_iter().enumerate() {
                        let score = match tab {
                            PaletteTab::All => {
                                let (pinned_cap, unpinned_cap) = match home_screen_mode {
                                    HomeScreenMode::FrequentFirst => {
                                        (HOME_PINNED_CLIP_SLOTS, HOME_RECENT_CLIP_SLOTS)
                                    }
                                    HomeScreenMode::ClipboardFirst => (6, 8),
                                    HomeScreenMode::AppsOnly => (0, 0),
                                };
                                if clip.pinned {
                                    let rank = pinned_seen;
                                    pinned_seen += 1;
                                    if rank < pinned_cap {
                                        700_000_u32.saturating_sub((rank as u32) * 1_000)
                                    } else {
                                        320_000_u32.saturating_sub((rank as u32) * 10)
                                    }
                                } else {
                                    let rank = unpinned_seen;
                                    unpinned_seen += 1;
                                    if rank < unpinned_cap {
                                        600_000_u32.saturating_sub((rank as u32) * 1_000)
                                    } else {
                                        300_000_u32.saturating_sub((rank as u32) * 10)
                                    }
                                }
                            }
                            PaletteTab::Clipboard | PaletteTab::Pinned => {
                                1_000_000_u32.saturating_sub(u32::try_from(idx).unwrap_or(u32::MAX))
                            }
                            PaletteTab::Apps | PaletteTab::Commands => 0,
                        };
                        let mapped =
                            map_clip_entry(clip, score, Vec::new(), self.clipboard.as_ref());
                        ranked.push(SortSlot {
                            score: mapped.score,
                            title_lower: mapped.title.to_lowercase(),
                            id: mapped.id.clone(),
                            item: RankedItem::Ready(Box::new(mapped)),
                        });
                    }
                } else {
                    // Indexed SQLite FTS5 search across the ENTIRE history (no 10k cutoff).
                    // Compile `Pattern::new` ONCE per query and hydrate full rows + stat()
                    // strictly AFTER ranking and slicing down to `effective_limit`.
                    let candidate_cap = offset
                        .saturating_add(effective_limit)
                        .saturating_add(200)
                        .max(1_000);
                    let search_res = self
                        .clipboard
                        .search_candidates(trimmed, tab == PaletteTab::Pinned, candidate_cap)
                        .map_err(|err| format!("failed to search clipboard items: {err}"))?;

                    let compiled = CompiledQuery::new(trimmed);
                    let indexed_fts_hit = !search_res.is_fuzzy_fallback;
                    let mut matched_clips = 0usize;
                    let mut body_only_candidates: Vec<ClipSearchCandidate> = Vec::new();

                    for candidate in search_res.candidates {
                        if let Some((score, match_indices)) =
                            score_clip_candidate_meta(&compiled, &candidate)
                        {
                            matched_clips += 1;
                            let adjusted_score = if tab == PaletteTab::All {
                                // Keep clipboard snippets discoverable in `All` without allowing
                                // path/log snippets (e.g. `~/Desktop/...`) to bury matching apps.
                                ((score * 72) / 100).max(1)
                            } else {
                                score
                            };
                            let prefixed_id = format!("{CLIP_ID_PREFIX}{}", candidate.id);
                            ranked.push(SortSlot {
                                score: adjusted_score,
                                title_lower: candidate.preview_text.to_lowercase(),
                                id: prefixed_id,
                                item: RankedItem::DeferredClip {
                                    clip_id: candidate.id,
                                    score: adjusted_score,
                                    match_indices,
                                },
                            });
                        } else if indexed_fts_hit {
                            // Hit matched deeper in `inline_text` (beyond `preview_text`) or spanned columns.
                            body_only_candidates.push(candidate);
                        }
                    }

                    // Only touch `inline_text` for the narrow subset of FTS5 hits that did NOT
                    // already match `preview_text` / metadata, avoiding FTS5 `snippet()` re-tokenization.
                    if !body_only_candidates.is_empty() {
                        let body_ids: Vec<&str> = body_only_candidates
                            .iter()
                            .map(|c| c.id.as_str())
                            .collect();
                        let body_texts: HashMap<String, String> = self
                            .clipboard
                            .get_inline_texts_by_ids(&body_ids)
                            .map_err(|err| format!("failed to load matched clip bodies: {err}"))?
                            .into_iter()
                            .collect();

                        for candidate in body_only_candidates {
                            let body_score = body_texts
                                .get(&candidate.id)
                                .and_then(|text| compiled.score_text_only(text))
                                .map(|s| (s * 85) / 100)
                                .unwrap_or(180);
                            let pin_bonus = if candidate.pinned { 18 } else { 0 };
                            let score = body_score.saturating_add(pin_bonus);
                            matched_clips += 1;
                            let adjusted_score = if tab == PaletteTab::All {
                                ((score * 72) / 100).max(1)
                            } else {
                                score
                            };
                            let prefixed_id = format!("{CLIP_ID_PREFIX}{}", candidate.id);
                            ranked.push(SortSlot {
                                score: adjusted_score,
                                title_lower: candidate.preview_text.to_lowercase(),
                                id: prefixed_id,
                                item: RankedItem::DeferredClip {
                                    clip_id: candidate.id,
                                    score: adjusted_score,
                                    match_indices: Vec::new(),
                                },
                            });
                        }
                    }

                    if let Some(exact_total) = search_res.exact_match_count {
                        extra_clip_total = exact_total.saturating_sub(matched_clips);
                    }
                }
            }
        }

        for provider_item in provider_batch.items {
            let mapped = map_provider_item(provider_item);
            ranked.push(SortSlot {
                score: mapped.score,
                title_lower: mapped.title.to_lowercase(),
                id: mapped.id.clone(),
                item: RankedItem::Ready(Box::new(mapped)),
            });
        }

        ranked.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| a.title_lower.cmp(&b.title_lower))
                .then_with(|| a.id.cmp(&b.id))
        });

        let total_count = ranked.len().saturating_add(extra_clip_total);
        let page_slots: Vec<SortSlot> = ranked
            .into_iter()
            .skip(offset)
            .take(effective_limit)
            .collect();

        // Batch-hydrate ONLY the deferred clipboard winners that survived pagination!
        let deferred_ids: Vec<&str> = page_slots
            .iter()
            .filter_map(|slot| match &slot.item {
                RankedItem::DeferredClip { clip_id, .. } => Some(clip_id.as_str()),
                RankedItem::Ready(_) => None,
            })
            .collect();

        let mut hydrated_map: HashMap<String, StoredClipItem> = if deferred_ids.is_empty() {
            HashMap::new()
        } else {
            self.clipboard
                .get_items_by_ids(&deferred_ids)
                .map_err(|err| format!("failed to hydrate clipboard search hits: {err}"))?
                .into_iter()
                .map(|item| (item.id.clone(), item))
                .collect()
        };

        let mut page_items = Vec::with_capacity(page_slots.len());
        for slot in page_slots {
            match slot.item {
                RankedItem::Ready(item) => page_items.push(*item),
                RankedItem::DeferredClip {
                    clip_id,
                    score,
                    match_indices,
                } => {
                    if let Some(clip) = hydrated_map.remove(&clip_id) {
                        page_items.push(map_clip_entry(
                            clip,
                            score,
                            match_indices,
                            self.clipboard.as_ref(),
                        ));
                    }
                }
            }
        }

        let has_more = offset.saturating_add(page_items.len()) < total_count;

        Ok(PaletteSearchResponse {
            items: page_items,
            total_count,
            indexed_app_count,
            clipboard_count,
            pinned_count,
            has_more,
            command_count: provider_batch.command_count,
            query_id: Some(provider_batch.query_id),
            active_scope: provider_batch.active_scope,
            pending_providers: provider_batch.pending_providers,
        })
    }

    /// Executes a palette selection asynchronously, lazily fetching remote image blobs on demand.
    pub async fn execute_palette_item_async(
        &self,
        id: &str,
        category: PaletteCategory,
        mode: ExecuteMode,
    ) -> Result<ExecuteOutcome, String> {
        self.execute_palette_item_with_context_async(id, category, mode, None, None, None, false)
            .await
    }

    /// Executes either a provider-owned item (Tier 1/Tier 2) or a core launcher/clipboard item.
    #[allow(clippy::too_many_arguments)]
    pub async fn execute_palette_item_with_context_async(
        &self,
        id: &str,
        category: PaletteCategory,
        mode: ExecuteMode,
        action_id: Option<&str>,
        provider_id: Option<&str>,
        payload: Option<serde_json::Value>,
        confirmed: bool,
    ) -> Result<ExecuteOutcome, String> {
        let target_provider = provider_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| ProviderHub::infer_provider_id(id))
            .or_else(|| (category == PaletteCategory::File).then_some(FILE_PROVIDER_ID));

        if let Some(pid) = target_provider {
            if pid == FILE_PROVIDER_ID && action_id == Some(ACTION_SEND_TO_DEVICE) {
                let target_path = payload
                    .as_ref()
                    .and_then(|val| val.get("path"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or_else(|| id.strip_prefix("file:"))
                    .ok_or_else(|| "missing file path for Send to Device action".to_string())?
                    .to_string();
                let queued = self.enqueue_pending_send_files(vec![target_path.clone()]);
                if let Ok(sink) = self.event_sink.read() {
                    sink.emit_pending_send_files(&queued);
                }
                let mut response =
                    ExecutePaletteItemResponse::simple("open_file_transfer", target_path);
                response.keep_open = true;
                return Ok(ExecuteOutcome {
                    response,
                    hide_palette: false,
                    open_settings: false,
                    open_settings_section: None,
                    emit_clipboard_updated: false,
                    emit_settings_updated: None,
                    request_quit: false,
                });
            }
            return self
                .provider_hub
                .execute_item(pid, id, mode, action_id, payload, confirmed)
                .await;
        }

        if category == PaletteCategory::Clipboard {
            let raw_id = strip_clip_prefix(id);
            let maybe_item = self
                .clipboard
                .get_item(raw_id)
                .map_err(|err| format!("failed to read clipboard item: {err}"))?;
            if let Some(item) = maybe_item {
                if item.kind == ClipKind::FileRef {
                    if let Some(file_ref) = item
                        .inline_text
                        .as_deref()
                        .and_then(FileRefPayload::from_json)
                    {
                        let local_paths = self
                            .file_transfer
                            .resolve_transfer_local_paths(&file_ref.transfer_id);
                        if local_paths.is_empty() {
                            let pulled = self
                                .file_transfer
                                .pull_transfer(&file_ref.transfer_id)
                                .await?;
                            let mut response = ExecutePaletteItemResponse::simple(
                                "pulled_file_transfer",
                                pulled.transfer_id,
                            );
                            response.keep_open = true;
                            return Ok(ExecuteOutcome {
                                response,
                                hide_palette: false,
                                open_settings: false,
                                open_settings_section: None,
                                emit_clipboard_updated: true,
                                emit_settings_updated: None,
                                request_quit: false,
                            });
                        }
                    }
                } else if item.kind == ClipKind::Image {
                    let needs_fetch = match item.blob_path.as_deref() {
                        Some(path) => !Path::new(path).is_file(),
                        None => true,
                    };
                    if needs_fetch {
                        let preferred_device = (!item.origin_device_id.trim().is_empty())
                            .then_some(item.origin_device_id.as_str());
                        let bytes = self
                            .sync_manager
                            .fetch_blob(&item.sha256, preferred_device)
                            .await?;
                        self.clipboard
                            .attach_remote_image_bytes(&item.id, &bytes, Some(&item.mime))
                            .map_err(|err| format!("failed to store fetched remote image: {err}"))?;
                    }
                } else if item.kind == ClipKind::Text && !is_text_entry_complete_fast(&item) {
                    let preferred_device = (!item.origin_device_id.trim().is_empty())
                        .then_some(item.origin_device_id.as_str());
                    if let Ok(bytes) = self
                        .sync_manager
                        .fetch_blob(&item.sha256, preferred_device)
                        .await
                    {
                        let _ = self.clipboard.attach_remote_text_bytes(&item.id, &bytes);
                    }
                }
            }
        }
        self.execute_palette_item(id, category, mode)
    }

    /// Executes a palette selection and returns a structured response plus window side effects.
    pub fn execute_palette_item(
        &self,
        id: &str,
        category: PaletteCategory,
        mode: ExecuteMode,
    ) -> Result<ExecuteOutcome, String> {
        match category {
            PaletteCategory::Calculator => {
                let expr = id.strip_prefix(CALC_ID_PREFIX).unwrap_or(id).trim();
                let value = if !expr.is_empty() && expr != "result" {
                    evaluate_expression(expr)
                        .map(|calc| calc.formatted)
                        .unwrap_or_else(|| expr.to_string())
                } else {
                    self.last_calculator_value
                        .lock()
                        .ok()
                        .and_then(|v| v.clone())
                        .unwrap_or_default()
                };

                if value.is_empty() {
                    return Err("calculator result is empty".to_string());
                }

                self.clipboard
                    .copy_plain_text(&value, true)
                    .map_err(|err| format!("failed to copy calculator result: {err}"))?;

                Ok(ExecuteOutcome {
                    response: ExecutePaletteItemResponse::simple("copied_calculator", value),
                    hide_palette: false,
                    open_settings: false,
                    open_settings_section: None,
                    emit_clipboard_updated: false,
                    emit_settings_updated: None,
                    request_quit: false,
                })
            }

            PaletteCategory::Clipboard => {
                let raw_id = strip_clip_prefix(id);
                let item = self
                    .clipboard
                    .get_item(raw_id)
                    .map_err(|err| format!("failed to read clipboard item: {err}"))?
                    .ok_or_else(|| format!("clipboard item not found: {raw_id}"))?;

                if mode == ExecuteMode::CopyPlain && item.kind != ClipKind::Image {
                    let text = self
                        .clipboard
                        .read_full_text(&item)
                        .map_err(|err| format!("failed to read full clipboard text: {err}"))?;
                    self.clipboard
                        .copy_plain_text(&text, true)
                        .map_err(|err| format!("failed to copy plain text: {err}"))?;
                    Ok(ExecuteOutcome {
                        response: ExecutePaletteItemResponse::simple(
                            "copied_plain",
                            item.preview_text,
                        ),
                        hide_palette: false,
                        open_settings: false,
                        open_settings_section: None,
                        emit_clipboard_updated: false,
                        emit_settings_updated: None,
                        request_quit: false,
                    })
                } else {
                    let copied = self
                        .clipboard
                        .copy_item_to_clipboard(raw_id)
                        .map_err(|err| format!("failed to copy clipboard item: {err}"))?;
                    Ok(ExecuteOutcome {
                        response: ExecutePaletteItemResponse::simple(
                            if mode == ExecuteMode::CopyPlain {
                                "copied_plain"
                            } else {
                                "copied_clip"
                            },
                            copied.preview_text,
                        ),
                        hide_palette: false,
                        open_settings: false,
                        open_settings_section: None,
                        emit_clipboard_updated: true,
                        emit_settings_updated: None,
                        request_quit: false,
                    })
                }
            }

            PaletteCategory::App => {
                let mut engine = self
                    .launcher
                    .lock()
                    .map_err(|_| "launcher state lock poisoned".to_string())?;
                let app_path = engine
                    .find_app_path(id)
                    .map(|p| p.to_string_lossy().into_owned())
                    .ok_or_else(|| format!("application not found: {id}"))?;
                let app_name = engine
                    .apps()
                    .into_iter()
                    .find(|app| app.id == id)
                    .map(|app| app.name.clone())
                    .unwrap_or_else(|| id.to_string());

                if mode == ExecuteMode::CopyPlain {
                    drop(engine);
                    self.clipboard
                        .copy_plain_text(&app_path, true)
                        .map_err(|err| format!("failed to copy application path: {err}"))?;
                    Ok(ExecuteOutcome {
                        response: ExecutePaletteItemResponse::simple("copied_path", app_path),
                        hide_palette: false,
                        open_settings: false,
                        open_settings_section: None,
                        emit_clipboard_updated: false,
                        emit_settings_updated: None,
                        request_quit: false,
                    })
                } else {
                    engine
                        .launch_app_by_id(id)
                        .map_err(|err| format!("failed to launch application: {err}"))?;
                    Ok(ExecuteOutcome {
                        response: ExecutePaletteItemResponse::simple("launched_app", app_name),
                        hide_palette: true,
                        open_settings: false,
                        open_settings_section: None,
                        emit_clipboard_updated: true,
                        emit_settings_updated: None,
                        request_quit: false,
                    })
                }
            }

            PaletteCategory::Command => self.execute_builtin_command(id),

            PaletteCategory::File | PaletteCategory::Plugin => Err(format!(
                "provider item `{id}` must be executed via execute_palette_item_with_context_async"
            )),
        }
    }

    fn execute_builtin_command(&self, command_id: &str) -> Result<ExecuteOutcome, String> {
        let record_command_frecency = |id: &str| {
            if let Ok(mut engine) = self.launcher.lock() {
                let _ = engine.record_launch(id);
            }
        };

        match command_id {
            CMD_SETTINGS => {
                record_command_frecency(CMD_SETTINGS);
                Ok(ExecuteOutcome {
                    response: ExecutePaletteItemResponse::simple("open_settings", "open_settings"),
                    hide_palette: true,
                    open_settings: true,
                    open_settings_section: None,
                    emit_clipboard_updated: true,
                    emit_settings_updated: None,
                    request_quit: false,
                })
            }
            CMD_REFRESH_APPS => {
                record_command_frecency(CMD_REFRESH_APPS);
                let res = self.refresh_app_index()?;
                Ok(ExecuteOutcome {
                    response: ExecutePaletteItemResponse::simple(
                        "refreshed_apps",
                        res.indexed_app_count.to_string(),
                    ),
                    hide_palette: false,
                    open_settings: false,
                    open_settings_section: None,
                    emit_clipboard_updated: true,
                    emit_settings_updated: None,
                    request_quit: false,
                })
            }
            CMD_CLEAR_CLIPBOARD => {
                record_command_frecency(CMD_CLEAR_CLIPBOARD);
                let res = self.clear_unpinned_clips()?;
                Ok(ExecuteOutcome {
                    response: ExecutePaletteItemResponse::simple(
                        "cleared_unpinned",
                        res.removed_count.to_string(),
                    ),
                    hide_palette: false,
                    open_settings: false,
                    open_settings_section: None,
                    emit_clipboard_updated: true,
                    emit_settings_updated: None,
                    request_quit: false,
                })
            }
            CMD_TOGGLE_THEME => {
                record_command_frecency(CMD_TOGGLE_THEME);
                let mut next = self.get_settings()?;
                next.theme = match next.theme {
                    ThemeMode::Dark => ThemeMode::Light,
                    ThemeMode::Light | ThemeMode::System => ThemeMode::Dark,
                };
                let (saved, _) = self.update_settings(next)?;
                Ok(ExecuteOutcome {
                    response: ExecutePaletteItemResponse::simple(
                        "toggled_theme",
                        saved.theme.as_str(),
                    ),
                    hide_palette: false,
                    open_settings: false,
                    open_settings_section: None,
                    emit_clipboard_updated: true,
                    emit_settings_updated: Some(saved),
                    request_quit: false,
                })
            }
            CMD_SEND_FILES => {
                record_command_frecency(CMD_SEND_FILES);
                let mut response =
                    ExecutePaletteItemResponse::simple("open_file_transfer", "send_files");
                response.keep_open = true;
                Ok(ExecuteOutcome {
                    response,
                    hide_palette: false,
                    open_settings: false,
                    open_settings_section: None,
                    emit_clipboard_updated: true,
                    emit_settings_updated: None,
                    request_quit: false,
                })
            }
            CMD_CHECK_UPDATES => {
                record_command_frecency(CMD_CHECK_UPDATES);
                Ok(ExecuteOutcome {
                    response: ExecutePaletteItemResponse::simple("check_updates", "general"),
                    hide_palette: true,
                    open_settings: true,
                    open_settings_section: Some("general".to_string()),
                    emit_clipboard_updated: true,
                    emit_settings_updated: None,
                    request_quit: false,
                })
            }
            CMD_QUIT => Ok(ExecuteOutcome {
                response: ExecutePaletteItemResponse::simple("quit", "quit"),
                hide_palette: true,
                open_settings: false,
                open_settings_section: None,
                emit_clipboard_updated: false,
                emit_settings_updated: None,
                request_quit: true,
            }),
            other => Err(format!("unknown built-in command: {other}")),
        }
    }

    /// Toggles pin state for a clipboard entry (accepts raw ID or `"clip:<id>"`).
    pub fn toggle_pin_clip(&self, id: &str) -> Result<TogglePinClipResponse, String> {
        let raw_id = strip_clip_prefix(id);
        let updated = self
            .clipboard
            .toggle_pin(raw_id)
            .map_err(|err| format!("failed to toggle pin: {err}"))?
            .ok_or_else(|| format!("clipboard item not found: {raw_id}"))?;
        Ok(TogglePinClipResponse {
            id: updated.id,
            pinned: updated.pinned,
        })
    }

    /// Deletes a single clipboard entry locally, cleans up orphaned blobs, and propagates tombstone if syncing.
    pub fn delete_clip(&self, id: &str) -> Result<DeleteClipResponse, String> {
        let raw_id = strip_clip_prefix(id);
        let deleted = self
            .clipboard
            .delete_item(raw_id)
            .map_err(|err| format!("failed to delete clipboard item: {err}"))?;
        if deleted {
            self.sync_manager.propagate_delete(raw_id);
        }
        Ok(DeleteClipResponse { deleted })
    }

    /// Removes all unpinned clipboard items while preserving pinned entries.
    pub fn clear_unpinned_clips(&self) -> Result<ClearUnpinnedClipsResponse, String> {
        let removed_count = self
            .clipboard
            .clear_unpinned()
            .map_err(|err| format!("failed to clear unpinned clipboard items: {err}"))?;
        Ok(ClearUnpinnedClipsResponse { removed_count })
    }

    /// Builds a verified, byte-exact merged text preview from ordered clipboard entry IDs
    /// (accepting raw IDs or `"clip:<id>"`) without touching the OS clipboard.
    pub fn preview_merged_clips(
        &self,
        ids: &[String],
        separator: &str,
    ) -> Result<MergedTextPlan, String> {
        let raw_ids: Vec<String> = ids
            .iter()
            .map(|id| strip_clip_prefix(id).to_string())
            .collect();
        self.clipboard
            .prepare_merged_text(&raw_ids, separator)
            .map_err(|err| format!("failed to preview merged clips: {err}"))
    }

    /// Validates completeness and privacy policy, then writes the ordered merged text
    /// byte-for-byte to the OS clipboard with EchoGuard armed.
    pub fn copy_merged_clips(
        &self,
        ids: &[String],
        separator: &str,
    ) -> Result<MergedTextCopyOutcome, String> {
        let raw_ids: Vec<String> = ids
            .iter()
            .map(|id| strip_clip_prefix(id).to_string())
            .collect();
        self.clipboard
            .copy_merged_texts(&raw_ids, separator)
            .map_err(|err| format!("failed to copy merged clips: {err}"))
    }

    fn stamp_secret_flags(&self, settings: AppSettings) -> AppSettings {
        let has_token = self.token_store.has_token().unwrap_or(false);
        let has_lan_secret = self.token_store.has_lan_secret().unwrap_or(false);
        let has_openai_key = self
            .token_store
            .has_provider_secret(TRANSLATOR_SECRET_NAMESPACE, OPENAI_API_KEY_NAME)
            .unwrap_or(false);
        let has_deepl_key = self
            .token_store
            .has_provider_secret(TRANSLATOR_SECRET_NAMESPACE, DEEPL_API_KEY_NAME)
            .unwrap_or(false);
        settings
            .with_secret_flags(has_token, has_lan_secret)
            .with_translator_secret_flags(has_openai_key, has_deepl_key)
    }

    /// Returns a snapshot of current persisted settings with live Keychain flags computed from `TokenStore`.
    pub fn get_settings(&self) -> Result<AppSettings, String> {
        let snapshot = self
            .settings
            .read()
            .map(|guard| guard.clone())
            .map_err(|_| "settings lock poisoned".to_string())?;
        Ok(self.stamp_secret_flags(snapshot))
    }

    /// Persists updated settings, syncs clipboard/providers, and schedules sync reconcile.
    pub fn update_settings(&self, incoming: AppSettings) -> Result<(AppSettings, bool), String> {
        let (saved, hotkey_changed) = self.persist_settings_inner(incoming)?;
        self.provider_hub.reconcile_settings_sync(&saved.extensions);
        self.sync_manager.schedule_reconcile(false);
        Ok((saved, hotkey_changed))
    }

    /// Async settings update that reconciles both providers and `SyncClient` before returning.
    pub async fn update_settings_async(
        &self,
        incoming: AppSettings,
    ) -> Result<(AppSettings, bool, SyncStatusDto), String> {
        let (saved, hotkey_changed) = self.persist_settings_inner(incoming)?;
        self.provider_hub
            .reconcile_settings_async(&saved.extensions)
            .await;
        let status = self.sync_manager.reconcile(false).await;
        Ok((saved, hotkey_changed, status))
    }

    fn persist_settings_inner(&self, mut incoming: AppSettings) -> Result<(AppSettings, bool), String> {
        let (hotkey_changed, existing_device_id) = {
            let current = self
                .settings
                .read()
                .map_err(|_| "settings lock poisoned".to_string())?;
            (
                current.hotkey != incoming.hotkey.trim(),
                current.device_id.clone(),
            )
        };
        if incoming.device_id.trim().is_empty() {
            incoming.device_id = existing_device_id;
        }
        let sanitized = incoming.sanitized();
        let hotkey_changed = {
            let current = self
                .settings
                .read()
                .map_err(|_| "settings lock poisoned".to_string())?;
            hotkey_changed || current.hotkey != sanitized.hotkey
        };

        save_settings(&self.settings_path, &sanitized)?;

        self.clipboard
            .replace_denylist(sanitized.denylist_apps.iter().cloned())
            .map_err(|err| format!("failed to update clipboard denylist: {err}"))?;
        self.clipboard
            .update_retention(
                sanitized.max_clipboard_items,
                sanitized.clipboard_retention_days,
            )
            .map_err(|err| format!("failed to update clipboard retention: {err}"))?;
        self.clipboard
            .update_device_id(&sanitized.device_id)
            .map_err(|err| format!("failed to update clipboard device_id: {err}"))?;
        let _ = self.clipboard.prune_retention();

        {
            let mut guard = self
                .settings
                .write()
                .map_err(|_| "settings lock poisoned".to_string())?;
            *guard = sanitized.clone();
        }

        Ok((self.stamp_secret_flags(sanitized), hotkey_changed))
    }

    /// Cancels an active streaming shell task cleanly.
    pub async fn cancel_stream_task(&self, task_id: &str) -> CancelStreamTaskResponse {
        self.provider_hub.cancel_stream_task(task_id).await
    }

    /// Lists all Tier 1 built-in providers and Tier 2 external plugins with live health diagnostics.
    pub async fn list_extensions(&self) -> Result<Vec<ExtensionSummaryDto>, String> {
        self.provider_hub.list_extensions().await
    }

    /// Reloads Tier 2 external plugins from `<data_dir>/plugins` and returns fresh summaries.
    pub async fn refresh_extensions(&self) -> Result<Vec<ExtensionSummaryDto>, String> {
        self.provider_hub.refresh_extensions().await
    }

    /// Validates and saves a provider-scoped secret in OS Keychain / Credential Manager.
    pub fn save_provider_secret(
        &self,
        provider_id: &str,
        key: &str,
        value: &str,
    ) -> Result<(SaveProviderSecretResponse, AppSettings), String> {
        self.token_store
            .set_provider_secret(provider_id, key, value)?;
        let updated_settings = self.get_settings()?;
        Ok((SaveProviderSecretResponse { saved: true }, updated_settings))
    }

    /// Removes a provider-scoped secret from OS Keychain / Credential Manager cleanly.
    pub fn clear_provider_secret(
        &self,
        provider_id: &str,
        key: &str,
    ) -> Result<(ClearProviderSecretResponse, AppSettings), String> {
        self.token_store.delete_provider_secret(provider_id, key)?;
        let updated_settings = self.get_settings()?;
        Ok((
            ClearProviderSecretResponse { saved: false },
            updated_settings,
        ))
    }

    /// Tests active connectivity against the configured file search backend (Everything / Spotlight).
    pub async fn test_file_search_backend(&self) -> FileSearchTestDto {
        self.provider_hub.test_file_search_backend().await
    }

    /// Fetches fresh live currency exchange rates and caches them in SQLite `KvCache`.
    pub async fn refresh_currency_rates(&self) -> CurrencyRatesRefreshDto {
        self.provider_hub.refresh_currency_rates().await
    }

    /// Returns live sync status DTO.
    pub fn get_sync_status(&self) -> SyncStatusDto {
        self.sync_manager.status()
    }

    /// Toggles runtime pause for seamless remote OS clipboard replacement.
    pub fn set_auto_replace_paused(&self, paused: bool) -> SyncStatusDto {
        self.sync_manager.set_auto_replace_paused(paused)
    }

    /// Returns currently discovered and connected LAN P2P peers.
    pub fn get_lan_peers(&self) -> Vec<LanPeerDto> {
        self.sync_manager.lan_peers()
    }

    /// Validates and saves the relay Bearer token in OS Keychain, restarting Relay sync if active.
    pub async fn save_sync_token_async(
        &self,
        token: &str,
    ) -> Result<(SaveSyncTokenResponse, AppSettings, SyncStatusDto), String> {
        self.token_store.set_token(token)?;
        let force_restart = self
            .settings
            .read()
            .map(|s| s.sync_mode == SyncMode::Relay)
            .unwrap_or(true);
        let status = self.sync_manager.reconcile(force_restart).await;
        let updated_settings = self.get_settings()?;
        Ok((
            SaveSyncTokenResponse {
                has_sync_token: updated_settings.has_sync_token,
            },
            updated_settings,
            status,
        ))
    }

    /// Removes the relay Bearer token from OS Keychain and cleanly stops Relay sync if active.
    pub async fn clear_sync_token_async(
        &self,
    ) -> Result<(SaveSyncTokenResponse, AppSettings, SyncStatusDto), String> {
        self.token_store.delete_token()?;
        let force_restart = self
            .settings
            .read()
            .map(|s| s.sync_mode == SyncMode::Relay)
            .unwrap_or(true);
        let status = self.sync_manager.reconcile(force_restart).await;
        let updated_settings = self.get_settings()?;
        Ok((
            SaveSyncTokenResponse {
                has_sync_token: updated_settings.has_sync_token,
            },
            updated_settings,
            status,
        ))
    }

    /// Validates and saves the LAN P2P pairing secret in OS Keychain, restarting LAN sync if active.
    pub async fn save_lan_secret_async(
        &self,
        secret: &str,
    ) -> Result<(SaveLanSecretResponse, AppSettings, SyncStatusDto), String> {
        self.token_store.set_lan_secret(secret)?;
        let force_restart = self
            .settings
            .read()
            .map(|s| s.sync_mode == SyncMode::LanP2p)
            .unwrap_or(false);
        let status = self.sync_manager.reconcile(force_restart).await;
        let updated_settings = self.get_settings()?;
        Ok((
            SaveLanSecretResponse {
                has_lan_secret: updated_settings.has_lan_secret,
            },
            updated_settings,
            status,
        ))
    }

    /// Removes the LAN P2P pairing secret from OS Keychain and cleanly stops LAN sync if active.
    pub async fn clear_lan_secret_async(
        &self,
    ) -> Result<(SaveLanSecretResponse, AppSettings, SyncStatusDto), String> {
        self.token_store.delete_lan_secret()?;
        let force_restart = self
            .settings
            .read()
            .map(|s| s.sync_mode == SyncMode::LanP2p)
            .unwrap_or(false);
        let status = self.sync_manager.reconcile(force_restart).await;
        let updated_settings = self.get_settings()?;
        Ok((
            SaveLanSecretResponse {
                has_lan_secret: updated_settings.has_lan_secret,
            },
            updated_settings,
            status,
        ))
    }

    /// Tests connectivity and Bearer authentication against `relay_url`.
    pub async fn test_sync_connection(
        &self,
        relay_url: &str,
        token: Option<&str>,
    ) -> SyncConnectionTestDto {
        self.sync_manager.test_connection(relay_url, token).await
    }
}

fn map_launcher_entry_with_score(
    entry: ScoredPaletteEntry,
    trimmed_query: &str,
    score: u32,
) -> PaletteResultItem {
    let category = match entry.category {
        ResultCategory::App => PaletteCategory::App,
        ResultCategory::Command => PaletteCategory::Command,
        ResultCategory::Clipboard => PaletteCategory::Clipboard,
        ResultCategory::Calculator => PaletteCategory::Calculator,
    };

    let id = if entry.category == ResultCategory::Calculator && !trimmed_query.is_empty() {
        format!("{CALC_ID_PREFIX}{trimmed_query}")
    } else {
        entry.id
    };

    let highlight_card = entry.category == ResultCategory::Calculator;

    PaletteResultItem {
        id,
        title: entry.title,
        subtitle: entry.subtitle,
        category,
        score,
        match_indices: entry.match_indices,
        icon_path: entry.icon_path,
        command_id: entry.command_id,
        app_path: entry.app_path,
        calculator_value: entry.calculator_value,
        clip: None,
        provider_id: None,
        badge: None,
        icon: None,
        actions: Vec::new(),
        preview: None,
        payload: None,
        highlight_card,
        risk: RiskLevel::Normal,
    }
}

fn map_clip_entry(
    clip: StoredClipItem,
    score: u32,
    match_indices: Vec<usize>,
    clipboard: &ClipboardService,
) -> PaletteResultItem {
    let subtitle = format_clip_subtitle(&clip);
    let title = clip.preview_text.clone();
    let prefixed_id = format!("{CLIP_ID_PREFIX}{}", clip.id);
    let disk_thumb_path = if clip.kind == ClipKind::Image {
        clipboard.resolve_thumbnail_path(&clip.sha256)
    } else {
        None
    };
    let local_file_paths = if clip.kind == ClipKind::FileRef {
        clip.inline_text
            .as_deref()
            .and_then(FileRefPayload::from_json)
            .map(|payload| clipboard.resolve_local_file_ref_paths(&payload.transfer_id))
            .filter(|paths| !paths.is_empty())
            .map(|paths| {
                paths
                    .into_iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect()
            })
    } else {
        None
    };
    PaletteResultItem {
        id: prefixed_id,
        title,
        subtitle,
        category: PaletteCategory::Clipboard,
        score,
        match_indices,
        icon_path: None,
        command_id: None,
        app_path: None,
        calculator_value: None,
        clip: Some(ClipboardEntryDto::from_stored_with_paths(
            clip,
            disk_thumb_path,
            local_file_paths,
        )),
        provider_id: None,
        badge: None,
        icon: None,
        actions: Vec::new(),
        preview: None,
        payload: None,
        highlight_card: false,
        risk: RiskLevel::Normal,
    }
}

fn map_provider_item(item: ProviderResultItem) -> PaletteResultItem {
    let category = match item.category {
        ProviderCategory::App => PaletteCategory::App,
        ProviderCategory::Command => PaletteCategory::Command,
        ProviderCategory::Clipboard => PaletteCategory::Clipboard,
        ProviderCategory::Calculator => PaletteCategory::Calculator,
        ProviderCategory::File => PaletteCategory::File,
        ProviderCategory::Plugin => PaletteCategory::Plugin,
    };

    let icon_path = match &item.icon {
        Some(IconRef::CachedPath { path }) => Some(path.clone()),
        _ => None,
    };

    let calculator_value = if item.category == ProviderCategory::Calculator {
        item.payload
            .as_ref()
            .and_then(|val| val.get("copyText"))
            .and_then(serde_json::Value::as_str)
            .map(ToString::to_string)
            .or_else(|| Some(item.title.clone()))
    } else {
        None
    };

    PaletteResultItem {
        id: item.id,
        title: item.title,
        subtitle: item.subtitle,
        category,
        score: item.score,
        match_indices: item.match_indices,
        icon_path,
        command_id: None,
        app_path: None,
        calculator_value,
        clip: None,
        provider_id: Some(item.provider_id),
        badge: item.badge,
        icon: item.icon,
        actions: item.actions,
        preview: item.preview,
        payload: item.payload,
        highlight_card: item.highlight_card,
        risk: item.risk,
    }
}

fn format_clip_subtitle(clip: &StoredClipItem) -> String {
    match clip.source_app.as_deref() {
        Some(app) if !app.trim().is_empty() => format!("{app} - {}", clip.origin_device_id),
        _ => clip.origin_device_id.clone(),
    }
}

fn platform_label(platform: DevicePlatform) -> &'static str {
    match platform {
        DevicePlatform::Macos => "macos",
        DevicePlatform::Windows => "windows",
        DevicePlatform::Ios => "ios",
        DevicePlatform::Linux => "linux",
    }
}

fn score_clip_candidate_meta(
    compiled: &CompiledQuery,
    clip: &ClipSearchCandidate,
) -> Option<(u32, Vec<usize>)> {
    let preview_match = compiled.score_text(&clip.preview_text);

    let mut best_secondary: u32 = 0;
    if let Some(ref source_app) = clip.source_app
        && let Some(score) = compiled.score_text_only(source_app)
    {
        best_secondary = best_secondary.max((score * 75) / 100);
    }
    if let Some(score) = compiled.score_text_only(platform_label(clip.origin_platform)) {
        best_secondary = best_secondary.max((score * 65) / 100);
    }
    if let Some(score) = compiled.score_text_only(&clip.origin_device_id) {
        best_secondary = best_secondary.max((score * 60) / 100);
    }

    let pin_bonus = if clip.pinned { 18 } else { 0 };
    match preview_match {
        Some((p_score, indices)) if p_score >= best_secondary => {
            Some((p_score.saturating_add(pin_bonus), indices))
        }
        Some(_) => Some((best_secondary.saturating_add(pin_bonus), Vec::new())),
        None if best_secondary > 0 => Some((best_secondary.saturating_add(pin_bonus), Vec::new())),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use palex_clipboard::{ClipboardConfig, ClipboardService, MemoryClipboardBackend};
    use palex_core::{AppEntry, FrecencyStore, LauncherEngine};

    use super::*;
    use crate::settings::{LocaleCode, load_settings};

    fn build_test_state() -> (tempfile::TempDir, Arc<MemoryClipboardBackend>, DesktopState) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let clip_dir = tmp.path().join("clipboard");
        let backend = Arc::new(MemoryClipboardBackend::new());
        let config = ClipboardConfig::new(&clip_dir, "test-mac");
        let clipboard =
            Arc::new(ClipboardService::new(config, backend.clone()).expect("clipboard service"));

        let mut engine =
            LauncherEngine::with_app_dirs(Vec::new(), None, FrecencyStore::new_in_memory());
        engine.set_apps(vec![
            AppEntry {
                id: "app:com.apple.Safari".to_string(),
                name: "Safari".to_string(),
                path: PathBuf::from("/System/Applications/Safari.app"),
                bundle_id: Some("com.apple.Safari".to_string()),
                icon_source: None,
                keywords: vec!["browser".to_string(), "web".to_string()],
            },
            AppEntry {
                id: "app:com.apple.Notes".to_string(),
                name: "Notes".to_string(),
                path: PathBuf::from("/System/Applications/Notes.app"),
                bundle_id: Some("com.apple.Notes".to_string()),
                icon_source: None,
                keywords: vec!["memo".to_string()],
            },
        ]);

        let settings_path = tmp.path().join("settings.json");
        let state = DesktopState::new(engine, clipboard, AppSettings::default(), settings_path);
        (tmp, backend, state)
    }

    #[test]
    fn search_combines_apps_commands_calculator_and_clipboard() {
        let (_tmp, backend, state) = build_test_state();

        backend.push_text(
            "cargo clippy --workspace",
            Vec::new(),
            Some("Terminal".to_string()),
            None,
        );
        state.clipboard().poll_once_at(10_000).expect("poll 1");

        backend.push_text(
            "Warm Paper Studio",
            Vec::new(),
            Some("Notes".to_string()),
            None,
        );
        state.clipboard().poll_once_at(20_000).expect("poll 2");

        // All tab empty query returns clips, apps, and built-in commands with accurate counts.
        let all = state
            .search_palette("", PaletteTab::All, 50)
            .expect("search all");
        assert_eq!(all.indexed_app_count, 2);
        assert_eq!(all.clipboard_count, 2);
        assert!(all.items.iter().any(|i| i.category == PaletteCategory::App));
        assert!(
            all.items
                .iter()
                .any(|i| i.category == PaletteCategory::Command)
        );
        assert!(
            all.items
                .iter()
                .any(|i| i.category == PaletteCategory::Clipboard && i.id.starts_with("clip:"))
        );

        // Calculator expression ranks first and copies computed value with echo suppression.
        let calc = state
            .search_palette("48 * 12", PaletteTab::All, 10)
            .expect("search calc");
        assert_eq!(calc.items[0].category, PaletteCategory::Calculator);
        assert_eq!(calc.items[0].calculator_value.as_deref(), Some("576"));
        let exec = state
            .execute_palette_item(
                &calc.items[0].id,
                PaletteCategory::Calculator,
                ExecuteMode::Default,
            )
            .expect("exec calc");
        assert_eq!(exec.response.action, "copied_calculator");
        assert_eq!(exec.response.message, "576");
        assert_eq!(backend.written_texts().last().map(String::as_str), Some("576"));

        // Fuzzy query matches clipboard item with accurate match indices.
        let clip_search = state
            .search_palette("clippy", PaletteTab::Clipboard, 10)
            .expect("search clip");
        assert_eq!(clip_search.items.len(), 1);
        assert!(clip_search.items[0].title.contains("clippy"));
        assert!(!clip_search.items[0].match_indices.is_empty());

        // Copy app path in CopyPlain mode without launching the application.
        let app_copy = state
            .execute_palette_item(
                "app:com.apple.Safari",
                PaletteCategory::App,
                ExecuteMode::CopyPlain,
            )
            .expect("copy app path");
        assert_eq!(app_copy.response.action, "copied_path");
        assert_eq!(
            backend.written_texts().last().map(String::as_str),
            Some("/System/Applications/Safari.app")
        );
    }

    #[test]
    fn prefix_and_raw_clip_ids_work_for_pin_copy_echo_delete_and_clear() {
        let (_tmp, backend, state) = build_test_state();

        backend.push_text("first clip", Vec::new(), Some("Notes".to_string()), None);
        let first = match state.clipboard().poll_once_at(1_000).expect("poll 1") {
            palex_clipboard::CaptureOutcome::Captured(item) => *item,
            other => panic!("expected captured clip, got {other:?}"),
        };

        backend.push_text("second clip", Vec::new(), Some("Notes".to_string()), None);
        let second = match state.clipboard().poll_once_at(2_000).expect("poll 2") {
            palex_clipboard::CaptureOutcome::Captured(item) => *item,
            other => panic!("expected captured clip, got {other:?}"),
        };

        // Toggle pin with clip: prefix.
        let pinned = state
            .toggle_pin_clip(&format!("clip:{}", first.id))
            .expect("toggle pin prefixed");
        assert_eq!(pinned.id, first.id);
        assert!(pinned.pinned);

        let pinned_tab = state
            .search_palette("", PaletteTab::Pinned, 10)
            .expect("pinned tab");
        assert_eq!(pinned_tab.items.len(), 1);
        assert_eq!(pinned_tab.items[0].id, format!("clip:{}", first.id));

        // Default copy with prefixed ID writes to backend and arms EchoGuard.
        let copied = state
            .execute_palette_item(
                &format!("clip:{}", first.id),
                PaletteCategory::Clipboard,
                ExecuteMode::Default,
            )
            .expect("copy default");
        assert_eq!(copied.response.action, "copied_clip");
        assert_eq!(
            backend.written_texts().last().map(String::as_str),
            Some("first clip")
        );
        // Immediate re-poll of the written clipboard value must be suppressed by EchoGuard.
        let echo_check = state.clipboard().poll_once().expect("poll echo");
        assert!(matches!(
            echo_check,
            palex_clipboard::CaptureOutcome::SuppressedEcho { .. }
        ));

        // Copy plain with prefixed ID writes plain text.
        let copied_plain = state
            .execute_palette_item(
                &format!("clip:{}", first.id),
                PaletteCategory::Clipboard,
                ExecuteMode::CopyPlain,
            )
            .expect("copy plain");
        assert_eq!(copied_plain.response.action, "copied_plain");

        // Built-in clear command removes unpinned second while preserving pinned first.
        let cleared = state
            .execute_palette_item(
                CMD_CLEAR_CLIPBOARD,
                PaletteCategory::Command,
                ExecuteMode::Default,
            )
            .expect("clear unpinned");
        assert_eq!(cleared.response.action, "cleared_unpinned");
        assert_eq!(cleared.response.message, "1");

        // Delete remaining pinned clip with raw ID.
        let deleted = state.delete_clip(&first.id).expect("delete raw id");
        assert!(deleted.deleted);
        let deleted_again = state
            .delete_clip(&format!("clip:{}", second.id))
            .expect("delete missing");
        assert!(!deleted_again.deleted);
    }

    #[test]
    fn settings_persist_and_sync_denylist_and_retention_immediately() {
        let (tmp, backend, state) = build_test_state();

        let next = AppSettings {
            theme: ThemeMode::Dark,
            locale: LocaleCode::ZhCn,
            hotkey: "CmdOrCtrl+Shift+Space".to_string(),
            max_clipboard_items: 120,
            clipboard_retention_days: 7,
            denylist_apps: vec!["SecretVault".to_string(), "secretvault".to_string()],
            launch_at_login: true,
            auto_check_updates: false,
            ..AppSettings::default()
        };

        let (saved, hotkey_changed) = state.update_settings(next).expect("update settings");
        assert!(hotkey_changed);
        assert_eq!(saved.theme, ThemeMode::Dark);
        assert_eq!(saved.locale, LocaleCode::ZhCn);
        assert!(!saved.auto_check_updates);
        assert_eq!(saved.denylist_apps, vec!["SecretVault".to_string()]);

        // Reload from settings.json on disk.
        let reloaded = load_settings(&tmp.path().join("settings.json"));
        assert_eq!(reloaded, saved);

        // Clipboard privacy policy immediately blocks newly added SecretVault app.
        backend.push_text(
            "top-secret-password",
            Vec::new(),
            Some("SecretVault".to_string()),
            None,
        );
        let outcome = state.clipboard().poll_once_at(50_000).expect("poll denied");
        assert!(matches!(
            outcome,
            palex_clipboard::CaptureOutcome::IgnoredPrivacy { .. }
        ));

        // Built-in toggle theme command flips dark -> light and persists.
        let toggled = state
            .execute_palette_item(
                CMD_TOGGLE_THEME,
                PaletteCategory::Command,
                ExecuteMode::Default,
            )
            .expect("toggle theme");
        assert_eq!(toggled.response.action, "toggled_theme");
        assert_eq!(toggled.response.message, "light");
        assert_eq!(state.get_settings().expect("get").theme, ThemeMode::Light);

        // Built-in settings, check updates & quit commands produce expected side-effect flags.
        let open_settings = state
            .execute_palette_item(CMD_SETTINGS, PaletteCategory::Command, ExecuteMode::Default)
            .expect("open settings");
        assert!(open_settings.open_settings);
        assert!(open_settings.hide_palette);

        let check_updates = state
            .execute_palette_item(
                CMD_CHECK_UPDATES,
                PaletteCategory::Command,
                ExecuteMode::Default,
            )
            .expect("check updates");
        assert_eq!(check_updates.response.action, "check_updates");
        assert!(check_updates.open_settings);
        assert_eq!(
            check_updates.open_settings_section.as_deref(),
            Some("general")
        );
        assert!(check_updates.hide_palette);

        let quit = state
            .execute_palette_item(CMD_QUIT, PaletteCategory::Command, ExecuteMode::Default)
            .expect("quit");
        assert!(quit.request_quit);
    }

    #[test]
    fn palette_auto_clear_respects_mode_sleep_and_clock_rollback() {
        let (_tmp, _backend, state) = build_test_state();
        let t0_mono = Instant::now();
        let t0_wall = SystemTime::now();

        // Default mode (Immediately): clears right away and even if hidden timestamp was absent.
        assert!(state.take_should_clear_on_palette_open_at(t0_mono, t0_wall));
        state.mark_palette_hidden_at(t0_mono, t0_wall);
        assert!(state.take_should_clear_on_palette_open_at(t0_mono, t0_wall));

        // Timed mode (After30s): preserves query within window and clears at >= 30s.
        let mut settings = state.get_settings().expect("get");
        settings.auto_clear_search = AutoClearSearchMode::After30s;
        state.update_settings(settings.clone()).expect("update 30s");

        state.mark_palette_hidden_at(t0_mono, t0_wall);
        assert!(!state.take_should_clear_on_palette_open_at(
            t0_mono + Duration::from_secs(12),
            t0_wall + Duration::from_secs(12),
        ));
        // Hidden timestamp was consumed on open; calling again without re-hiding stays false.
        assert!(!state.take_should_clear_on_palette_open_at(
            t0_mono + Duration::from_secs(120),
            t0_wall + Duration::from_secs(120),
        ));

        // OS sleep: monotonic stays short while wall clock advances past threshold -> clears.
        state.mark_palette_hidden_at(t0_mono, t0_wall);
        assert!(state.take_should_clear_on_palette_open_at(
            t0_mono + Duration::from_secs(2),
            t0_wall + Duration::from_secs(45),
        ));

        // NTP backward clock jump: wall clock jumps earlier while monotonic passes 30s -> clears.
        state.mark_palette_hidden_at(t0_mono, t0_wall);
        assert!(state.take_should_clear_on_palette_open_at(
            t0_mono + Duration::from_secs(31),
            t0_wall - Duration::from_secs(600),
        ));

        // Never mode: always preserves previous input even after long hidden durations.
        settings.auto_clear_search = AutoClearSearchMode::Never;
        state.update_settings(settings).expect("update never");
        state.mark_palette_hidden_at(t0_mono, t0_wall);
        assert!(!state.take_should_clear_on_palette_open_at(
            t0_mono + Duration::from_secs(3600),
            t0_wall + Duration::from_secs(3600),
        ));
    }

    #[test]
    fn execute_palette_item_restores_large_text_byte_exact_in_default_and_copy_plain_modes() {
        let (_tmp, backend, state) = build_test_state();

        let mut large_text = "a".repeat(palex_protocol::MAX_INLINE_TEXT_BYTES - 1);
        large_text.push_str("\u{4e2d}\u{6587}-\u{1F680}-");
        large_text.push_str(&"tail-block-".repeat(1_024));
        large_text.push_str("FINAL-BYTE-SENTINEL");

        backend.push_text(
            large_text.clone(),
            Vec::new(),
            Some("Notes".to_string()),
            None,
        );
        let captured = match state.clipboard().poll_once_at(10_000).expect("poll large") {
            palex_clipboard::CaptureOutcome::Captured(item) => *item,
            other => panic!("expected Captured, got {other:?}"),
        };

        state
            .execute_palette_item(
                &format!("clip:{}", captured.id),
                PaletteCategory::Clipboard,
                ExecuteMode::Default,
            )
            .expect("default restore");
        assert_eq!(
            backend.written_texts().last().expect("default write").as_bytes(),
            large_text.as_bytes()
        );

        state
            .execute_palette_item(
                &format!("clip:{}", captured.id),
                PaletteCategory::Clipboard,
                ExecuteMode::CopyPlain,
            )
            .expect("copy_plain restore");
        assert_eq!(
            backend
                .written_texts()
                .last()
                .expect("copy_plain write")
                .as_bytes(),
            large_text.as_bytes()
        );
    }

    #[test]
    fn preview_and_copy_merged_clips_support_prefixed_ids_large_utf8_and_incomplete_guard() {
        let (tmp, backend, state) = build_test_state();

        backend.push_text("First item", Vec::new(), Some("Notes".to_string()), None);
        let first = match state.clipboard().poll_once_at(1_000).expect("poll 1") {
            palex_clipboard::CaptureOutcome::Captured(item) => *item,
            other => panic!("expected Captured, got {other:?}"),
        };

        let mut large_text = "m".repeat(palex_protocol::MAX_INLINE_TEXT_BYTES - 1);
        large_text.push_str("\u{4e2d}\u{6587}-\u{1F680}-");
        large_text.push_str(&"chunk-".repeat(600));
        large_text.push_str("MERGE-END");
        backend.push_text(
            large_text.clone(),
            Vec::new(),
            Some("Code".to_string()),
            None,
        );
        let second = match state.clipboard().poll_once_at(2_000).expect("poll 2") {
            palex_clipboard::CaptureOutcome::Captured(item) => *item,
            other => panic!("expected Captured, got {other:?}"),
        };

        backend.push_text("Third item", Vec::new(), Some("Terminal".to_string()), None);
        let third = match state.clipboard().poll_once_at(3_000).expect("poll 3") {
            palex_clipboard::CaptureOutcome::Captured(item) => *item,
            other => panic!("expected Captured, got {other:?}"),
        };

        // Preview reordered prefixed IDs without modifying the OS clipboard.
        let ordered = vec![
            format!("clip:{}", third.id),
            format!("clip:{}", first.id),
            format!("clip:{}", second.id),
        ];
        let plan = state
            .preview_merged_clips(&ordered, "\n\n")
            .expect("preview merged");
        let expected = format!("Third item\n\nFirst item\n\n{large_text}");
        assert!(plan.complete);
        assert_eq!(plan.merged_text.as_bytes(), expected.as_bytes());
        assert!(backend.written_texts().is_empty());

        // Copy merged clips writes byte-exact payload to OS clipboard.
        let outcome = state
            .copy_merged_clips(&ordered, "\n\n")
            .expect("copy merged");
        assert_eq!(outcome.item_count, 3);
        assert_eq!(outcome.byte_size, expected.len() as u64);
        assert_eq!(
            backend
                .written_texts()
                .last()
                .expect("written merged text")
                .as_bytes(),
            expected.as_bytes()
        );

        // Insert a legacy truncated entry and verify search_palette marks it incomplete and copy fails.
        let legacy_full = "legacy-body-".repeat(7_000);
        let legacy_inline = palex_clipboard::truncate_utf8_bytes(
            &legacy_full,
            palex_protocol::MAX_INLINE_TEXT_BYTES,
        );
        {
            let store =
                palex_clipboard::ClipboardStore::open(tmp.path().join("clipboard").join("clipboard.db"))
                    .expect("open db");
            store
                .insert_or_bump(palex_clipboard::NewClipItem {
                    id: Some("legacy-state-1".to_string()),
                    kind: ClipKind::Text,
                    mime: "text/plain".to_string(),
                    sha256: palex_clipboard::sha256_hex(legacy_full.as_bytes()),
                    byte_size: legacy_full.len() as u64,
                    preview_text: "Legacy truncated state entry".to_string(),
                    inline_text: Some(legacy_inline),
                    thumb_b64: None,
                    blob_path: None,
                    image_width: None,
                    image_height: None,
                    origin_device_id: "legacy-win".to_string(),
                    origin_platform: DevicePlatform::Windows,
                    source_app: Some("Notes".to_string()),
                    now_ms: 4_000,
                    pinned: false,
                })
                .expect("insert legacy");
        }

        let search = state
            .search_palette("", PaletteTab::Clipboard, 20)
            .expect("search clipboard");
        let legacy_dto = search
            .items
            .iter()
            .find_map(|i| i.clip.as_ref().filter(|c| c.id == "legacy-state-1"))
            .expect("legacy clip present in search");
        assert!(!legacy_dto.is_text_complete);

        let writes_before_blocked = backend.written_texts().len();
        let blocked_ids = vec![format!("clip:{}", first.id), "clip:legacy-state-1".to_string()];
        let blocked_plan = state
            .preview_merged_clips(&blocked_ids, "\n")
            .expect("preview blocked");
        assert!(!blocked_plan.complete);
        assert!(state.copy_merged_clips(&blocked_ids, "\n").is_err());
        assert_eq!(backend.written_texts().len(), writes_before_blocked);
    }

    #[test]
    fn clipboard_pagination_full_db_search_exact_pinned_count_and_monotonic_scores() {
        let (tmp, _backend, state) = build_test_state();
        let total_items = 960usize;
        let pinned_items = 65usize;

        {
            let store = palex_clipboard::ClipboardStore::open(
                tmp.path().join("clipboard").join("clipboard.db"),
            )
            .expect("open clipboard db");
            for i in 0..total_items {
                let is_pinned = i < pinned_items;
                let text = if i == total_items - 1 {
                    "needle-beyond-500-ancient-record".to_string()
                } else {
                    format!("clipboard-history-entry-{i:04}")
                };
                store
                    .insert_or_bump(palex_clipboard::NewClipItem {
                        id: Some(format!("clip-page-{i:04}")),
                        kind: ClipKind::Text,
                        mime: "text/plain".to_string(),
                        sha256: palex_clipboard::sha256_hex(text.as_bytes()),
                        byte_size: text.len() as u64,
                        preview_text: text.clone(),
                        inline_text: Some(text),
                        thumb_b64: None,
                        blob_path: None,
                        image_width: None,
                        image_height: None,
                        origin_device_id: "test-mac".to_string(),
                        origin_platform: DevicePlatform::Macos,
                        source_app: Some("Notes".to_string()),
                        // Older indices get higher timestamps so entry 0 is newest and entry 959 is oldest.
                        now_ms: 10_000_000 - (i as i64 * 1_000),
                        pinned: is_pinned,
                    })
                    .expect("insert clip");
            }
        }

        // 1. Walk all 960 items page by page in Clipboard tab (page size 60).
        let mut collected_ids = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut prev_score = u32::MAX;
        let mut offset = 0usize;
        loop {
            let page = state
                .search_palette_paged("", PaletteTab::Clipboard, 60, offset)
                .expect("paged clipboard browse");
            assert_eq!(page.clipboard_count, total_items);
            assert_eq!(page.total_count, total_items);
            assert_eq!(page.pinned_count, pinned_items);
            for item in &page.items {
                assert!(
                    seen.insert(item.id.clone()),
                    "duplicate clip returned across pages: {}",
                    item.id
                );
                assert!(
                    item.score < prev_score,
                    "scores must stay strictly descending past 900 items ({} vs {})",
                    item.score,
                    prev_score
                );
                prev_score = item.score;
                collected_ids.push(item.id.clone());
            }
            offset += page.items.len();
            if !page.has_more {
                break;
            }
            assert!(!page.items.is_empty(), "has_more must not stall with empty page");
        }
        assert_eq!(collected_ids.len(), total_items);
        assert_eq!(collected_ids.first().map(String::as_str), Some("clip:clip-page-0000"));
        assert_eq!(collected_ids.last().map(String::as_str), Some("clip:clip-page-0959"));

        // Request past the end returns empty with has_more == false.
        let tail = state
            .search_palette_paged("", PaletteTab::Clipboard, 60, total_items + 10)
            .expect("past end page");
        assert!(tail.items.is_empty());
        assert!(!tail.has_more);
        assert_eq!(tail.total_count, total_items);

        // 2. Pinned tab paginates all 65 pinned entries accurately.
        let pin_page_1 = state
            .search_palette_paged("", PaletteTab::Pinned, 50, 0)
            .expect("pinned page 1");
        assert_eq!(pin_page_1.items.len(), 50);
        assert_eq!(pin_page_1.total_count, pinned_items);
        assert_eq!(pin_page_1.pinned_count, pinned_items);
        assert!(pin_page_1.has_more);

        let pin_page_2 = state
            .search_palette_paged("", PaletteTab::Pinned, 50, 50)
            .expect("pinned page 2");
        assert_eq!(pin_page_2.items.len(), 15);
        assert_eq!(pin_page_2.total_count, pinned_items);
        assert!(!pin_page_2.has_more);

        // 3. Non-empty search scans beyond the old 500-item ceiling on both Clipboard and All tabs.
        let deep_clip = state
            .search_palette("needle-beyond-500-ancient-record", PaletteTab::Clipboard, 20)
            .expect("deep clip search");
        assert_eq!(deep_clip.items.len(), 1);
        assert_eq!(deep_clip.items[0].id, "clip:clip-page-0959");
        assert!(!deep_clip.has_more);

        let deep_all = state
            .search_palette("needle-beyond-500-ancient-record", PaletteTab::All, 20)
            .expect("deep all search");
        assert!(
            deep_all.items.iter().any(|i| i.id == "clip:clip-page-0959"),
            "All tab keyword search must also find records beyond 500"
        );

        // 4. Paginated keyword search across > 60 matching entries.
        let match_p1 = state
            .search_palette_paged("clipboard-history-entry-", PaletteTab::Clipboard, 60, 0)
            .expect("match page 1");
        assert_eq!(match_p1.items.len(), 60);
        assert_eq!(match_p1.total_count, total_items - 1);
        assert!(match_p1.has_more);

        let match_p2 = state
            .search_palette_paged("clipboard-history-entry-", PaletteTab::Clipboard, 60, 60)
            .expect("match page 2");
        assert_eq!(match_p2.items.len(), 60);
        assert_ne!(match_p1.items[0].id, match_p2.items[0].id);
        assert!(match_p2.has_more);
    }

    #[test]
    fn clip_dto_prefers_disk_thumb_path_and_falls_back_to_data_url() {
        let base_item = StoredClipItem {
            id: "img-1".to_string(),
            kind: ClipKind::Image,
            mime: "image/png".to_string(),
            sha256: "a".repeat(64),
            byte_size: 4096,
            preview_text: "Image 200x100".to_string(),
            inline_text: None,
            thumb_b64: Some("data:image/webp;base64,UklGRg==".to_string()),
            blob_path: None,
            image_width: Some(200),
            image_height: Some(100),
            origin_device_id: "mac-local".to_string(),
            origin_platform: DevicePlatform::Macos,
            source_app: None,
            created_at_ms: 1_000,
            last_used_at_ms: 1_000,
            pinned: false,
        };

        let disk_dto = ClipboardEntryDto::from_stored_with_thumb_path(
            base_item.clone(),
            Some(PathBuf::from("/tmp/thumbs/test.webp")),
        );
        assert_eq!(disk_dto.thumb_path.as_deref(), Some("/tmp/thumbs/test.webp"));
        assert_eq!(disk_dto.thumb_data_url, None);

        let fallback_dto = ClipboardEntryDto::from_stored_with_thumb_path(base_item, None);
        assert_eq!(fallback_dto.thumb_path, None);
        assert_eq!(
            fallback_dto.thumb_data_url.as_deref(),
            Some("data:image/webp;base64,UklGRg==")
        );
    }

    #[test]
    fn palette_hidden_dirty_flags_set_consume_and_clear_atomically() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let clip_cfg = palex_clipboard::ClipboardConfig::new(tmp.path().join("clip"), "dev-1");
        let clipboard = Arc::new(
            ClipboardService::with_default_backend(clip_cfg).expect("clipboard service"),
        );
        let state = DesktopState::new(
            LauncherEngine::new(None, palex_core::FrecencyStore::new_in_memory()),
            clipboard,
            AppSettings::default(),
            tmp.path().join("settings.json"),
        );

        assert!(!state.take_palette_clipboard_dirty());
        assert!(!state.take_palette_sync_dirty());

        state.mark_palette_clipboard_dirty();
        state.mark_palette_sync_dirty();
        assert!(state.take_palette_clipboard_dirty());
        assert!(!state.take_palette_clipboard_dirty());
        assert!(state.take_palette_sync_dirty());
        assert!(!state.take_palette_sync_dirty());

        state.mark_palette_clipboard_dirty();
        state.mark_palette_sync_dirty();
        state.clear_palette_dirty_flags();
        assert!(!state.take_palette_clipboard_dirty());
        assert!(!state.take_palette_sync_dirty());
    }

    #[test]
    fn all_tab_prioritizes_matching_apps_over_noisy_desktop_clipboard_snippets() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let clip_dir = tmp.path().join("clipboard");
        let backend = Arc::new(MemoryClipboardBackend::new());
        let config = ClipboardConfig::new(&clip_dir, "test-mac");
        let clipboard =
            Arc::new(ClipboardService::new(config, backend.clone()).expect("clipboard service"));

        let mut engine =
            LauncherEngine::with_app_dirs(Vec::new(), None, FrecencyStore::new_in_memory());
        engine.set_apps(vec![
            AppEntry {
                id: "app:com.example.deskex".to_string(),
                name: "Deskex".to_string(),
                bundle_id: Some("com.example.deskex".to_string()),
                path: PathBuf::from("/Applications/Deskex.app"),
                icon_source: None,
                keywords: Vec::new(),
            },
            AppEntry {
                id: "app:io.example.usagedesk".to_string(),
                name: "UsageDesk".to_string(),
                bundle_id: Some("io.example.usagedesk".to_string()),
                path: PathBuf::from("/Applications/UsageDesk.app"),
                icon_source: None,
                keywords: Vec::new(),
            },
            AppEntry {
                id: "app:com.unbind.desktop".to_string(),
                name: "Unbind".to_string(),
                bundle_id: Some("com.unbind.desktop".to_string()),
                path: PathBuf::from("/Applications/Unbind.app"),
                icon_source: None,
                keywords: Vec::new(),
            },
            AppEntry {
                id: "app:com.tencent.xinWeChat".to_string(),
                name: "WeChat".to_string(),
                bundle_id: Some("com.tencent.xinWeChat".to_string()),
                path: PathBuf::from("/Applications/WeChat.app"),
                icon_source: None,
                keywords: vec!["\u{5FAE}\u{4FE1}".to_string()],
            },
        ]);

        let state = DesktopState::new(
            engine,
            clipboard,
            AppSettings::default(),
            tmp.path().join("settings.json"),
        );

        for i in 0..8 {
            backend.push_text(
                format!("~/Desktop/project-{i}/report.md"),
                Vec::new(),
                Some("Terminal".to_string()),
                None,
            );
            state
                .clipboard()
                .poll_once_at(10_000 + i * 1_000)
                .expect("poll desktop clip");
        }
        backend.push_text(
            "\u{5FAE}\u{4FE1} wx message snippet",
            Vec::new(),
            Some("WeChat".to_string()),
            None,
        );
        state.clipboard().poll_once_at(50_000).expect("poll wx clip");

        let desk = state
            .search_palette("desk", PaletteTab::All, 20)
            .expect("search desk");
        assert_eq!(desk.items[0].title, "Deskex");
        assert_eq!(desk.items[1].title, "UsageDesk");
        assert_eq!(desk.items[1].category, PaletteCategory::App);
        assert!(
            !desk.items.iter().any(|item| item.title == "Unbind"),
            "generic `.desktop` bundle ID must not surface Unbind on `desk`"
        );
        assert!(
            desk.items[2..].iter().any(|item| item.category == PaletteCategory::Clipboard),
            "clipboard items remain discoverable below matching apps"
        );

        let wx = state
            .search_palette("wx", PaletteTab::All, 10)
            .expect("search wx");
        assert_eq!(wx.items[0].title, "WeChat");
        assert_eq!(wx.items[0].category, PaletteCategory::App);

        let zh_wx = state
            .search_palette("\u{5FAE}\u{4FE1}", PaletteTab::All, 10)
            .expect("search chinese wechat");
        assert_eq!(zh_wx.items[0].title, "WeChat");
        assert_eq!(zh_wx.items[0].category, PaletteCategory::App);
    }

    #[test]
    fn lazy_stale_app_refresh_detects_new_app_and_updates_index_in_background() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let apps_dir = tmp.path().join("Applications");
        std::fs::create_dir_all(&apps_dir).expect("apps dir");

        let make_app = |folder: &str, name: &str, bid: &str| {
            let contents = apps_dir.join(folder).join("Contents");
            std::fs::create_dir_all(&contents).expect("contents");
            let xml = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleDisplayName</key><string>{name}</string>
<key>CFBundleIdentifier</key><string>{bid}</string>
</dict></plist>"#
            );
            std::fs::write(contents.join("Info.plist"), xml).expect("write plist");
        };

        make_app("FirstApp.app", "FirstApp", "com.example.first");

        let clip_cfg = palex_clipboard::ClipboardConfig::new(tmp.path().join("clip"), "dev-1");
        let clipboard = Arc::new(
            ClipboardService::with_default_backend(clip_cfg).expect("clipboard service"),
        );
        let engine = LauncherEngine::with_app_dirs(
            vec![apps_dir.clone()],
            None,
            FrecencyStore::new_in_memory(),
        );
        let state = Arc::new(DesktopState::new(
            engine,
            clipboard,
            AppSettings::default(),
            tmp.path().join("settings.json"),
        ));

        let initial = state.refresh_app_index().expect("initial scan");
        if cfg!(target_os = "macos") {
            assert_eq!(initial.indexed_app_count, 1);
            assert!(!state.maybe_spawn_stale_app_refresh(true));

            // Install a second app into the scanned directory.
            make_app("UsageDesk.app", "UsageDesk", "io.example.usagedesk");
            assert!(
                state.maybe_spawn_stale_app_refresh(true),
                "stale directory mtime must trigger background refresh"
            );

            // Wait up to 2s for background scan to land.
            let deadline = Instant::now() + Duration::from_secs(2);
            let mut found = false;
            while Instant::now() < deadline {
                let res = state
                    .search_palette("desk", PaletteTab::Apps, 10)
                    .expect("search");
                if res.items.iter().any(|i| i.title == "UsageDesk") {
                    found = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(found, "UsageDesk must appear automatically after lazy refresh");
        }
    }

    #[test]
    fn home_screen_modes_order_frequent_first_apps_only_and_clipboard_first() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let clip_dir = tmp.path().join("clipboard");
        let backend = Arc::new(MemoryClipboardBackend::new());
        let config = ClipboardConfig::new(&clip_dir, "test-mac");
        let clipboard =
            Arc::new(ClipboardService::new(config, backend.clone()).expect("clipboard service"));

        let mut engine =
            LauncherEngine::with_app_dirs(Vec::new(), None, FrecencyStore::new_in_memory());
        let app_specs = [
            ("app:one", "AppOne"),
            ("app:two", "AppTwo"),
            ("app:three", "AppThree"),
            ("app:four", "AppFour"),
            ("app:five", "AppFive"),
            ("app:six", "AppSix"),
            ("app:unused", "AppUnused"),
        ];
        engine.set_apps(
            app_specs
                .iter()
                .map(|(id, name)| AppEntry {
                    id: (*id).to_string(),
                    name: (*name).to_string(),
                    bundle_id: Some((*id).trim_start_matches("app:").to_string()),
                    path: PathBuf::from(format!("/Applications/{name}.app")),
                    icon_source: None,
                    keywords: Vec::new(),
                })
                .collect(),
        );

        let state = DesktopState::new(
            engine,
            clipboard,
            AppSettings::default(),
            tmp.path().join("settings.json"),
        );

        let now_ms = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(1_798_000_000_000);

        backend.push_text("Pinned note", Vec::new(), Some("Notes".to_string()), None);
        let pinned_clip = match state.clipboard().poll_once_at(now_ms - 10_000).expect("poll 1") {
            palex_clipboard::CaptureOutcome::Captured(item) => *item,
            other => panic!("expected Captured, got {other:?}"),
        };
        state.toggle_pin_clip(&pinned_clip.id).expect("pin clip");

        backend.push_text("Recent clip", Vec::new(), Some("Safari".to_string()), None);
        state.clipboard().poll_once_at(now_ms).expect("poll 2");

        // 1. Cold start under default FrequentFirst: zero used apps -> clips stay on top (no alphabetical app takeover).
        let cold_home = state
            .search_palette("", PaletteTab::All, 20)
            .expect("cold home");
        assert_eq!(cold_home.items[0].category, PaletteCategory::Clipboard);
        assert_eq!(cold_home.items[0].title, "Pinned note");
        assert_eq!(cold_home.items[1].title, "Recent clip");

        // 2. Record 6 frequently used apps (AppOne most frequent -> AppSix 6th) and verify top-5 quota.
        {
            let mut guard = state.launcher.lock().expect("lock");
            for (count, id) in [
                (12usize, "app:one"),
                (10, "app:two"),
                (8, "app:three"),
                (6, "app:four"),
                (4, "app:five"),
                (2, "app:six"),
            ] {
                for _ in 0..count {
                    guard.record_launch(id).expect("record");
                }
            }
        }

        let freq_home = state
            .search_palette("", PaletteTab::All, 20)
            .expect("frequent_first home");
        let top_titles: Vec<&str> = freq_home.items.iter().take(7).map(|i| i.title.as_str()).collect();
        assert_eq!(
            top_titles,
            vec![
                "AppOne",
                "AppTwo",
                "AppThree",
                "AppFour",
                "AppFive",
                "Pinned note",
                "Recent clip",
            ],
            "FrequentFirst must surface top 5 frequent apps followed immediately by pinned and recent clips"
        );
        assert!(
            freq_home.items.iter().skip(7).any(|i| i.title == "AppSix"),
            "6th frequent app remains below the initial clipboard block"
        );

        // 3. AppsOnly mode: empty All tab shows apps only in frequency order; keyword search still finds clips.
        let mut settings = state.get_settings().expect("get settings");
        settings.home_screen_mode = HomeScreenMode::AppsOnly;
        state.update_settings(settings.clone()).expect("set apps_only");

        let apps_only_home = state
            .search_palette("", PaletteTab::All, 20)
            .expect("apps_only home");
        assert!(
            apps_only_home
                .items
                .iter()
                .all(|i| i.category == PaletteCategory::App),
            "AppsOnly empty home must not mix clipboard or commands"
        );
        assert_eq!(
            apps_only_home
                .items
                .iter()
                .map(|i| i.title.as_str())
                .collect::<Vec<_>>(),
            vec![
                "AppOne",
                "AppTwo",
                "AppThree",
                "AppFour",
                "AppFive",
                "AppSix",
                "AppUnused",
            ]
        );
        let apps_only_search = state
            .search_palette("Pinned note", PaletteTab::All, 10)
            .expect("search in apps_only");
        assert!(
            apps_only_search
                .items
                .iter()
                .any(|i| i.category == PaletteCategory::Clipboard && i.title == "Pinned note"),
            "non-empty search in AppsOnly mode must still return clipboard matches"
        );

        // 4. ClipboardFirst mode: clips always precede frequent apps.
        settings.home_screen_mode = HomeScreenMode::ClipboardFirst;
        state
            .update_settings(settings)
            .expect("set clipboard_first");

        let clip_first_home = state
            .search_palette("", PaletteTab::All, 20)
            .expect("clipboard_first home");
        assert_eq!(clip_first_home.items[0].title, "Pinned note");
        assert_eq!(clip_first_home.items[1].title, "Recent clip");
        assert_eq!(clip_first_home.items[2].title, "AppOne");
        assert_eq!(clip_first_home.items[3].title, "AppTwo");
    }

    #[test]
    fn fts5_clipboard_search_finds_entries_beyond_10k_without_truncation() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let clip_dir = tmp.path().join("clipboard");
        let db_path = clip_dir.join("clipboard.db");
        {
            let _store = palex_clipboard::ClipboardStore::open(&db_path).expect("init db");
        }
        {
            let mut conn = rusqlite::Connection::open(&db_path).expect("open raw sqlite");
            let tx = conn.transaction().expect("tx");
            {
                let mut stmt = tx
                    .prepare(
                        "INSERT INTO clipboard_items (
                            id, kind, mime, sha256, byte_size, preview_text, inline_text,
                            thumb_b64, blob_path, image_width, image_height,
                            origin_device_id, origin_platform, source_app,
                            created_at_ms, last_used_at_ms, pinned
                        ) VALUES (
                            ?1, 'text', 'text/plain', ?2, ?3, ?4, ?5,
                            NULL, NULL, NULL, NULL,
                            'mac-fts', 'macos', 'Terminal',
                            ?6, ?6, 0
                        )",
                    )
                    .expect("prepare");
                let base_ts: i64 = 1_760_000_000_000;
                for idx in 0..10_500usize {
                    let ts = base_ts - (idx as i64) * 1000;
                    let text = if idx == 10_250 {
                        "ancient-beyond-10k-fts5-needle-token".to_string()
                    } else {
                        format!("routine-clipboard-entry-{idx:05}")
                    };
                    let sha = format!("{idx:064x}");
                    stmt.execute(rusqlite::params![
                        format!("id-{idx:05}"),
                        sha,
                        text.len() as i64,
                        &text,
                        &text,
                        ts,
                    ])
                    .expect("insert");
                }
            }
            tx.commit().expect("commit");
        }

        let backend = Arc::new(MemoryClipboardBackend::new());
        let config = ClipboardConfig::new(&clip_dir, "mac-fts");
        let clipboard = Arc::new(ClipboardService::new(config, backend).expect("service"));
        let engine =
            LauncherEngine::with_app_dirs(Vec::new(), None, FrecencyStore::new_in_memory());
        let state = DesktopState::new(
            engine,
            clipboard,
            AppSettings::default(),
            tmp.path().join("settings.json"),
        );

        let res = state
            .search_palette("ancient-beyond-10k-fts5-needle", PaletteTab::Clipboard, 20)
            .expect("search beyond 10k");
        assert_eq!(res.items.len(), 1);
        assert_eq!(res.items[0].id, "clip:id-10250");
        assert_eq!(res.clipboard_count, 10_500);
    }
}
