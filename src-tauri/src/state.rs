//! Shared GUI-independent desktop application state wiring `palex-core` and `palex-clipboard`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use palex_clipboard::{
    CaptureOutcome, ClipListOrder, ClipListQuery, ClipboardService, ClipboardWatcher,
    StoredClipItem,
};
use palex_core::{
    CMD_CLEAR_CLIPBOARD, CMD_QUIT, CMD_REFRESH_APPS, CMD_SETTINGS, CMD_TOGGLE_THEME,
    LauncherEngine, ResultCategory, ScoredPaletteEntry, SearchFilter, evaluate_expression,
    fuzzy_score_text,
};
use palex_protocol::{ClipKind, DevicePlatform};
use serde::{Deserialize, Serialize};

use crate::settings::{AppSettings, SyncMode, ThemeMode, save_settings};
use crate::sync_manager::{
    DesktopEventSink, LanPeerDto, NoopEventSink, SaveLanSecretResponse, SaveSyncTokenResponse,
    SyncConnectionTestDto, SyncManager, SyncStatusDto,
};
use crate::token_store::{MemoryTokenStore, TokenStore};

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
}

/// Palette result item category matching `src/types/ipc.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaletteCategory {
    App,
    Command,
    Clipboard,
    Calculator,
}

/// Execution mode matching `src/types/ipc.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecuteMode {
    #[default]
    Default,
    CopyPlain,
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
    pub blob_path: Option<String>,
    pub image_width: Option<u32>,
    pub image_height: Option<u32>,
    pub origin_device_id: String,
    pub origin_platform: DevicePlatform,
    pub source_app: Option<String>,
    pub created_at_ms: i64,
    pub pinned: bool,
}

impl From<StoredClipItem> for ClipboardEntryDto {
    fn from(item: StoredClipItem) -> Self {
        let thumb_data_url = item.thumb_b64.map(|raw| {
            if raw.starts_with("data:") {
                raw
            } else {
                format!("data:image/webp;base64,{raw}")
            }
        });
        Self {
            id: item.id,
            kind: item.kind,
            mime: item.mime,
            sha256: item.sha256,
            byte_size: item.byte_size,
            preview_text: item.preview_text,
            inline_text: item.inline_text,
            thumb_data_url,
            blob_path: item.blob_path,
            image_width: item.image_width,
            image_height: item.image_height,
            origin_device_id: item.origin_device_id,
            origin_platform: item.origin_platform,
            source_app: item.source_app,
            created_at_ms: item.last_used_at_ms.max(item.created_at_ms),
            pinned: item.pinned,
        }
    }
}

/// CamelCase ranked palette row matching `PaletteResultItem` in `src/types/ipc.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
}

/// Response DTO for `search_palette`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaletteSearchResponse {
    pub items: Vec<PaletteResultItem>,
    pub total_count: usize,
    pub indexed_app_count: usize,
    pub clipboard_count: usize,
}

/// Response DTO for `execute_palette_item`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutePaletteItemResponse {
    pub action: String,
    pub message: String,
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
    pub emit_clipboard_updated: bool,
    pub emit_settings_updated: Option<AppSettings>,
    pub request_quit: bool,
}

/// Strips the optional `"clip:"` prefix so IPC callers may pass either `"clip:<id>"` or `"<id>"`.
pub fn strip_clip_prefix(id: &str) -> &str {
    id.strip_prefix(CLIP_ID_PREFIX).unwrap_or(id)
}

/// Thread-safe desktop application state shared across Tauri commands, tray actions, watcher, and sync.
pub struct DesktopState {
    launcher: Mutex<LauncherEngine>,
    clipboard: Arc<ClipboardService>,
    settings: Arc<RwLock<AppSettings>>,
    settings_path: PathBuf,
    token_store: Arc<dyn TokenStore>,
    event_sink: Arc<RwLock<Arc<dyn DesktopEventSink>>>,
    sync_manager: Arc<SyncManager>,
    last_calculator_value: Mutex<Option<String>>,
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
            .map(|p| p.join("sync-state.json"))
            .unwrap_or_else(|| PathBuf::from("sync-state.json"));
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
        let sanitized = settings.sanitized();
        let _ = clipboard.update_device_id(&sanitized.device_id);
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

        Self {
            launcher: Mutex::new(launcher),
            clipboard,
            settings: shared_settings,
            settings_path,
            token_store,
            event_sink,
            sync_manager,
            last_calculator_value: Mutex::new(None),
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

    /// Cleanly stops both the clipboard watcher and the background sync client.
    pub fn shutdown(&self) {
        self.stop_watcher();
        self.sync_manager.shutdown_blocking();
    }

    /// Async shutdown helper for tests and async runtimes.
    pub async fn shutdown_async(&self) {
        self.stop_watcher();
        self.sync_manager.shutdown_async().await;
    }

    /// Schedules initial sync reconciliation on startup (non-blocking).
    pub fn start_sync_if_enabled(&self) {
        self.sync_manager.schedule_reconcile(false);
    }

    /// Handles a locally captured clipboard item from `ClipboardWatcher`: notifies UI and pushes to sync.
    pub fn on_local_clip_captured(&self, item: StoredClipItem) {
        if let Ok(guard) = self.event_sink.read() {
            guard.emit_clipboard_updated();
        }
        self.sync_manager.spawn_push_captured_item(item);
    }

    /// Polls the OS clipboard once and awaits any sync blob upload + metadata push (for deterministic E2E tests).
    pub async fn poll_clipboard_once_and_sync(&self) -> Result<CaptureOutcome, String> {
        let outcome = self
            .clipboard
            .poll_once()
            .map_err(|err| format!("failed to poll clipboard: {err}"))?;
        if let CaptureOutcome::Captured(ref item) = outcome {
            if let Ok(guard) = self.event_sink.read() {
                guard.emit_clipboard_updated();
            }
            self.sync_manager
                .push_captured_item_async((**item).clone())
                .await?;
        }
        Ok(outcome)
    }

    /// Rescans installed applications and updates the bounded 64px icon cache.
    pub fn refresh_app_index(&self) -> Result<RefreshAppIndexResponse, String> {
        let mut engine = self
            .launcher
            .lock()
            .map_err(|_| "launcher state lock poisoned".to_string())?;
        let indexed_app_count = engine.refresh_apps();
        Ok(RefreshAppIndexResponse { indexed_app_count })
    }

    /// Searches applications, built-in commands, inline calculator, and local clipboard history.
    pub fn search_palette(
        &self,
        query: &str,
        tab: PaletteTab,
        limit: usize,
    ) -> Result<PaletteSearchResponse, String> {
        let effective_limit = limit.clamp(1, 200);
        let trimmed = query.trim();
        let is_empty_query = trimmed.is_empty();

        let (indexed_app_count, launcher_entries) = {
            let engine = self
                .launcher
                .lock()
                .map_err(|_| "launcher state lock poisoned".to_string())?;
            let count = engine.app_count();
            let entries = match tab {
                PaletteTab::All => engine.search(trimmed, SearchFilter::All, usize::MAX),
                PaletteTab::Apps => engine.search(trimmed, SearchFilter::Apps, usize::MAX),
                PaletteTab::Clipboard | PaletteTab::Pinned => Vec::new(),
            };
            (count, entries)
        };

        let mut results = Vec::new();

        for entry in launcher_entries {
            if entry.category == ResultCategory::Calculator
                && let Ok(mut calc_guard) = self.last_calculator_value.lock()
            {
                *calc_guard = entry.calculator_value.clone();
            }
            results.push(map_launcher_entry(entry, trimmed, tab, is_empty_query));
        }

        let clipboard_count = self
            .clipboard
            .count_items()
            .map_err(|err| format!("failed to count clipboard items: {err}"))?;

        if matches!(tab, PaletteTab::All | PaletteTab::Clipboard | PaletteTab::Pinned) {
            let list_query = ClipListQuery {
                pinned_only: tab == PaletteTab::Pinned,
                kind: None,
                query: None,
                limit: if is_empty_query { 100 } else { 500 },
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
                if is_empty_query {
                    let score = match tab {
                        PaletteTab::All => {
                            if clip.pinned {
                                let rank = pinned_seen;
                                pinned_seen += 1;
                                if rank < 6 {
                                    600_u32.saturating_sub(rank as u32 * 4)
                                } else {
                                    320_u32.saturating_sub(rank as u32)
                                }
                            } else {
                                let rank = unpinned_seen;
                                unpinned_seen += 1;
                                if rank < 8 {
                                    540_u32.saturating_sub(rank as u32 * 4)
                                } else {
                                    300_u32.saturating_sub(rank as u32)
                                }
                            }
                        }
                        PaletteTab::Clipboard | PaletteTab::Pinned => {
                            900_u32.saturating_sub(idx as u32)
                        }
                        PaletteTab::Apps => 0,
                    };
                    results.push(map_clip_entry(clip, score, Vec::new()));
                } else if let Some((score, match_indices)) = score_clip_entry(trimmed, &clip) {
                    results.push(map_clip_entry(clip, score, match_indices));
                }
            }
        }

        results.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
                .then_with(|| a.id.cmp(&b.id))
        });

        let total_count = results.len();
        results.truncate(effective_limit);

        Ok(PaletteSearchResponse {
            items: results,
            total_count,
            indexed_app_count,
            clipboard_count,
        })
    }

    /// Executes a palette selection asynchronously, lazily fetching remote image blobs on demand.
    pub async fn execute_palette_item_async(
        &self,
        id: &str,
        category: PaletteCategory,
        mode: ExecuteMode,
    ) -> Result<ExecuteOutcome, String> {
        if category == PaletteCategory::Clipboard {
            let raw_id = strip_clip_prefix(id);
            let maybe_item = self
                .clipboard
                .get_item(raw_id)
                .map_err(|err| format!("failed to read clipboard item: {err}"))?;
            if let Some(item) = maybe_item
                && item.kind == ClipKind::Image
            {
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
                    response: ExecutePaletteItemResponse {
                        action: "copied_calculator".to_string(),
                        message: value,
                    },
                    hide_palette: false,
                    open_settings: false,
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
                    let text = item.inline_text.as_deref().unwrap_or(&item.preview_text);
                    self.clipboard
                        .copy_plain_text(text, true)
                        .map_err(|err| format!("failed to copy plain text: {err}"))?;
                    Ok(ExecuteOutcome {
                        response: ExecutePaletteItemResponse {
                            action: "copied_plain".to_string(),
                            message: item.preview_text,
                        },
                        hide_palette: false,
                        open_settings: false,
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
                        response: ExecutePaletteItemResponse {
                            action: if mode == ExecuteMode::CopyPlain {
                                "copied_plain".to_string()
                            } else {
                                "copied_clip".to_string()
                            },
                            message: copied.preview_text,
                        },
                        hide_palette: false,
                        open_settings: false,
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
                        response: ExecutePaletteItemResponse {
                            action: "copied_path".to_string(),
                            message: app_path,
                        },
                        hide_palette: false,
                        open_settings: false,
                        emit_clipboard_updated: false,
                        emit_settings_updated: None,
                        request_quit: false,
                    })
                } else {
                    engine
                        .launch_app_by_id(id)
                        .map_err(|err| format!("failed to launch application: {err}"))?;
                    Ok(ExecuteOutcome {
                        response: ExecutePaletteItemResponse {
                            action: "launched_app".to_string(),
                            message: app_name,
                        },
                        hide_palette: true,
                        open_settings: false,
                        emit_clipboard_updated: false,
                        emit_settings_updated: None,
                        request_quit: false,
                    })
                }
            }

            PaletteCategory::Command => self.execute_builtin_command(id),
        }
    }

    fn execute_builtin_command(&self, command_id: &str) -> Result<ExecuteOutcome, String> {
        match command_id {
            CMD_SETTINGS => Ok(ExecuteOutcome {
                response: ExecutePaletteItemResponse {
                    action: "open_settings".to_string(),
                    message: "open_settings".to_string(),
                },
                hide_palette: true,
                open_settings: true,
                emit_clipboard_updated: false,
                emit_settings_updated: None,
                request_quit: false,
            }),
            CMD_REFRESH_APPS => {
                let res = self.refresh_app_index()?;
                Ok(ExecuteOutcome {
                    response: ExecutePaletteItemResponse {
                        action: "refreshed_apps".to_string(),
                        message: res.indexed_app_count.to_string(),
                    },
                    hide_palette: false,
                    open_settings: false,
                    emit_clipboard_updated: true,
                    emit_settings_updated: None,
                    request_quit: false,
                })
            }
            CMD_CLEAR_CLIPBOARD => {
                let res = self.clear_unpinned_clips()?;
                Ok(ExecuteOutcome {
                    response: ExecutePaletteItemResponse {
                        action: "cleared_unpinned".to_string(),
                        message: res.removed_count.to_string(),
                    },
                    hide_palette: false,
                    open_settings: false,
                    emit_clipboard_updated: true,
                    emit_settings_updated: None,
                    request_quit: false,
                })
            }
            CMD_TOGGLE_THEME => {
                let mut next = self.get_settings()?;
                next.theme = match next.theme {
                    ThemeMode::Dark => ThemeMode::Light,
                    ThemeMode::Light | ThemeMode::System => ThemeMode::Dark,
                };
                let (saved, _) = self.update_settings(next)?;
                Ok(ExecuteOutcome {
                    response: ExecutePaletteItemResponse {
                        action: "toggled_theme".to_string(),
                        message: saved.theme.as_str().to_string(),
                    },
                    hide_palette: false,
                    open_settings: false,
                    emit_clipboard_updated: false,
                    emit_settings_updated: Some(saved),
                    request_quit: false,
                })
            }
            CMD_QUIT => Ok(ExecuteOutcome {
                response: ExecutePaletteItemResponse {
                    action: "quit".to_string(),
                    message: "quit".to_string(),
                },
                hide_palette: true,
                open_settings: false,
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

    /// Returns a snapshot of current persisted settings with live Keychain flags computed from `TokenStore`.
    pub fn get_settings(&self) -> Result<AppSettings, String> {
        let has_token = self.token_store.has_token().unwrap_or(false);
        let has_lan_secret = self.token_store.has_lan_secret().unwrap_or(false);
        self.settings
            .read()
            .map(|guard| guard.clone().with_secret_flags(has_token, has_lan_secret))
            .map_err(|_| "settings lock poisoned".to_string())
    }

    /// Persists updated settings, syncs clipboard privacy/retention/device_id, and schedules sync reconcile.
    pub fn update_settings(&self, incoming: AppSettings) -> Result<(AppSettings, bool), String> {
        let (saved, hotkey_changed) = self.persist_settings_inner(incoming)?;
        self.sync_manager.schedule_reconcile(false);
        Ok((saved, hotkey_changed))
    }

    /// Async settings update that awaits `SyncClient` reconciliation before returning.
    pub async fn update_settings_async(
        &self,
        incoming: AppSettings,
    ) -> Result<(AppSettings, bool, SyncStatusDto), String> {
        let (saved, hotkey_changed) = self.persist_settings_inner(incoming)?;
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

        let has_token = self.token_store.has_token().unwrap_or(false);
        let has_lan_secret = self.token_store.has_lan_secret().unwrap_or(false);
        Ok((
            sanitized.with_secret_flags(has_token, has_lan_secret),
            hotkey_changed,
        ))
    }

    /// Returns live sync status DTO.
    pub fn get_sync_status(&self) -> SyncStatusDto {
        self.sync_manager.status()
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

fn map_launcher_entry(
    entry: ScoredPaletteEntry,
    trimmed_query: &str,
    tab: PaletteTab,
    is_empty_query: bool,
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

    let score = if is_empty_query && tab == PaletteTab::All {
        match entry.category {
            ResultCategory::App => 460_u32.saturating_add(entry.score),
            ResultCategory::Command => 440_u32.saturating_add(entry.score),
            ResultCategory::Calculator | ResultCategory::Clipboard => entry.score,
        }
    } else {
        entry.score
    };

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
    }
}

fn map_clip_entry(
    clip: StoredClipItem,
    score: u32,
    match_indices: Vec<usize>,
) -> PaletteResultItem {
    let subtitle = format_clip_subtitle(&clip);
    let title = clip.preview_text.clone();
    let prefixed_id = format!("{CLIP_ID_PREFIX}{}", clip.id);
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
        clip: Some(ClipboardEntryDto::from(clip)),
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

fn score_clip_entry(query: &str, clip: &StoredClipItem) -> Option<(u32, Vec<usize>)> {
    let preview_match = fuzzy_score_text(query, &clip.preview_text);

    let mut best_secondary: u32 = 0;
    if let Some(ref text) = clip.inline_text
        && let Some((score, _)) = fuzzy_score_text(query, text)
    {
        best_secondary = best_secondary.max((score * 85) / 100);
    }
    if let Some(ref source_app) = clip.source_app
        && let Some((score, _)) = fuzzy_score_text(query, source_app)
    {
        best_secondary = best_secondary.max((score * 75) / 100);
    }
    if let Some((score, _)) = fuzzy_score_text(query, platform_label(clip.origin_platform)) {
        best_secondary = best_secondary.max((score * 65) / 100);
    }
    if let Some((score, _)) = fuzzy_score_text(query, &clip.origin_device_id) {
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
            ..AppSettings::default()
        };

        let (saved, hotkey_changed) = state.update_settings(next).expect("update settings");
        assert!(hotkey_changed);
        assert_eq!(saved.theme, ThemeMode::Dark);
        assert_eq!(saved.locale, LocaleCode::ZhCn);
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

        // Built-in settings & quit commands produce expected side-effect flags.
        let open_settings = state
            .execute_palette_item(CMD_SETTINGS, PaletteCategory::Command, ExecuteMode::Default)
            .expect("open settings");
        assert!(open_settings.open_settings);
        assert!(open_settings.hide_palette);

        let quit = state
            .execute_palette_item(CMD_QUIT, PaletteCategory::Command, ExecuteMode::Default)
            .expect("quit");
        assert!(quit.request_quit);
    }
}
