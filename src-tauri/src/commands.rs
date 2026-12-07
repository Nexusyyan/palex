//! Tauri v2 IPC command handlers and window/shortcut helpers.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use palex_clipboard::{MergedTextCopyOutcome, MergedTextPlan};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, State, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_global_shortcut::GlobalShortcutExt;

use crate::provider_hub::{
    CancelStreamTaskResponse, ClearProviderSecretResponse, CurrencyRatesRefreshDto,
    ExtensionSummaryDto, FileSearchTestDto, SaveProviderSecretResponse,
};
use crate::settings::AppSettings;
use crate::state::{
    ClearUnpinnedClipsResponse, DeleteClipResponse, DesktopState, ExecuteMode,
    ExecutePaletteItemResponse, PaletteCategory, PaletteSearchResponse, PaletteTab,
    RefreshAppIndexResponse, TogglePinClipResponse,
};
use crate::sync_manager::{
    LanPeerDto, SaveLanSecretResponse, SaveSyncTokenResponse, SyncConnectionTestDto, SyncStatusDto,
};
use crate::updater::{self, UpdateStatusDto};

/// Window label for the primary always-available Command Palette window.
pub const PALETTE_WINDOW_LABEL: &str = "palette";

/// Window label for the lazily created, hard-destroyed Settings window.
pub const SETTINGS_WINDOW_LABEL: &str = "settings";

/// Event emitted whenever clipboard history or indexed apps refresh.
pub const EVENT_CLIPBOARD_UPDATED: &str = "palex://clipboard-updated";

/// Event emitted whenever persisted user settings change.
pub const EVENT_SETTINGS_UPDATED: &str = "palex://settings-updated";

/// Event emitted whenever live cross-device sync status changes.
pub const EVENT_SYNC_STATUS: &str = "palex://sync-status";

/// Event emitted to jump an already-open Settings window to a specific section.
pub const EVENT_SETTINGS_SECTION: &str = "palex://settings-section";

/// Event emitted when Phase 2 asynchronous providers push incremental search results.
pub const EVENT_SEARCH_PATCH: &str = "palex://search-patch";

/// Event emitted as streaming Quick Shell tasks produce stdout/stderr output chunks.
pub const EVENT_TASK_STREAM: &str = "palex://task-stream";

/// Event emitted right before the custom tray popover becomes visible.
pub const EVENT_TRAY_OPENED: &str = "palex://tray-opened";

/// Event emitted whenever the Command Palette window is summoned to focus the search input reliably.
pub const EVENT_PALETTE_OPENED: &str = "palex://palette-opened";

/// Event emitted whenever the Command Palette window transitions from visible to hidden.
pub const EVENT_PALETTE_HIDDEN: &str = "palex://palette-hidden";

/// Event emitted whenever the in-app updater status or download progress changes.
pub const EVENT_UPDATE_STATUS: &str = "palex://update-status";

/// Payload attached to [`EVENT_PALETTE_OPENED`] telling the frontend whether to reset search state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PaletteOpenedPayload {
    pub should_clear: bool,
}

/// Computes the physical top-left `(x, y)` that centers a window of `win_w x win_h`
/// inside a monitor work area `(work_x, work_y, work_w, work_h)`, clamping to the
/// work-area origin on compact screens.
pub fn compute_centered_window_position(
    work_x: i32,
    work_y: i32,
    work_w: u32,
    work_h: u32,
    win_w: u32,
    win_h: u32,
) -> (i32, i32) {
    let work_w_i = i64::from(work_w);
    let work_h_i = i64::from(work_h);
    let win_w_i = i64::from(win_w);
    let win_h_i = i64::from(win_h);
    let x = i64::from(work_x) + ((work_w_i - win_w_i) / 2).max(0);
    let y = i64::from(work_y) + ((work_h_i - win_h_i) / 2).max(0);
    (x as i32, y as i32)
}

/// Returns whether physical cursor coordinates `(px, py)` fall inside monitor bounds.
pub fn point_in_monitor_bounds(
    px: f64,
    py: f64,
    mon_x: i32,
    mon_y: i32,
    mon_w: u32,
    mon_h: u32,
) -> bool {
    if !px.is_finite() || !py.is_finite() || mon_w == 0 || mon_h == 0 {
        return false;
    }
    let min_x = f64::from(mon_x);
    let min_y = f64::from(mon_y);
    let max_x = min_x + f64::from(mon_w);
    let max_y = min_y + f64::from(mon_h);
    px >= min_x && px < max_x && py >= min_y && py < max_y
}

/// Centers the Command Palette window within the target monitor's usable work area.
///
/// When `prefer_cursor_monitor` is `true` (reopening via hotkey or tray), prefers the
/// display under the current cursor; otherwise prefers the palette's current display.
pub fn center_palette_on_monitor(
    app: &AppHandle,
    window: &tauri::WebviewWindow,
    prefer_cursor_monitor: bool,
) {
    let cursor_monitor = if prefer_cursor_monitor {
        app.cursor_position().ok().and_then(|cursor| {
            app.available_monitors().ok().and_then(|monitors| {
                monitors.into_iter().find(|mon| {
                    let pos = mon.position();
                    let size = mon.size();
                    point_in_monitor_bounds(
                        cursor.x,
                        cursor.y,
                        pos.x,
                        pos.y,
                        size.width,
                        size.height,
                    )
                })
            })
        })
    } else {
        None
    };

    let monitor = cursor_monitor
        .or_else(|| window.current_monitor().ok().flatten())
        .or_else(|| app.primary_monitor().ok().flatten());

    if let (Some(mon), Ok(outer_size)) = (monitor, window.outer_size())
        && outer_size.width > 0
        && outer_size.height > 0
    {
        let work = mon.work_area();
        let (x, y) = compute_centered_window_position(
            work.position.x,
            work.position.y,
            work.size.width,
            work.size.height,
            outer_size.width,
            outer_size.height,
        );
        let _ = window.set_position(PhysicalPosition::new(x, y));
        return;
    }

    let _ = window.center();
}

#[cfg(target_os = "windows")]
fn bring_palette_to_front_non_topmost(window: &tauri::WebviewWindow) {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetForegroundWindow,
        SetWindowPos,
    };

    if let Ok(raw_hwnd) = window.hwnd() {
        let hwnd: HWND = raw_hwnd.0.cast();
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW;
        // SAFETY: `hwnd` belongs to the live Tauri `WebviewWindow`. A brief TOPMOST ->
        // NOTOPMOST pulse raises Palex above regular desktop windows even under Windows
        // foreground lock without keeping `WS_EX_TOPMOST` active, so screenshot overlays
        // (`WS_EX_TOPMOST`) always cover Palex cleanly and never let drags leak through.
        unsafe {
            let _ = SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, flags);
            let _ = SetWindowPos(hwnd, HWND_NOTOPMOST, 0, 0, 0, 0, flags);
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn bring_palette_to_front_non_topmost(_window: &tauri::WebviewWindow) {}

/// Shows and focuses the primary palette window, or hides it when currently visible.
pub fn toggle_palette_window(app: &AppHandle) {
    let Some(window) = app.get_webview_window(PALETTE_WINDOW_LABEL) else {
        return;
    };
    if window.is_visible().unwrap_or(false) {
        hide_palette(app);
    } else {
        show_palette_window(app);
    }
}

/// Brings the primary palette window forward and gives it keyboard focus.
///
/// Automatically re-centers the palette on the active monitor's work area whenever it
/// transitions from hidden to visible, and raises it to the top of the normal Z-order
/// without enabling persistent `alwaysOnTop`.
pub fn show_palette_window(app: &AppHandle) {
    crate::tray::hide_tray_popup(app);
    if let Some(window) = app.get_webview_window(PALETTE_WINDOW_LABEL) {
        let was_visible = window.is_visible().unwrap_or(false);
        let should_clear = if was_visible {
            false
        } else {
            app.try_state::<Arc<DesktopState>>()
                .map(|state| state.take_should_clear_on_palette_open())
                .unwrap_or(false)
        };
        if !was_visible {
            center_palette_on_monitor(app, &window, true);
        }
        let _ = window.unminimize();
        let _ = window.show();
        bring_palette_to_front_non_topmost(&window);
        let _ = window.set_focus();
        let _ = app.emit(EVENT_PALETTE_OPENED, PaletteOpenedPayload { should_clear });
    }
}

/// Hides the primary palette window without destroying it.
pub fn hide_palette(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(PALETTE_WINDOW_LABEL) {
        let was_visible = window.is_visible().unwrap_or(false);
        let _ = window.hide();
        if was_visible {
            if let Some(state) = app.try_state::<Arc<DesktopState>>() {
                state.mark_palette_hidden();
            }
            let _ = app.emit(EVENT_PALETTE_HIDDEN, ());
        }
    }
}

fn sanitize_settings_section(section: Option<&str>) -> Option<&'static str> {
    match section.map(str::trim) {
        Some("general") => Some("general"),
        Some("clipboard") => Some("clipboard"),
        Some("privacy") => Some("privacy"),
        Some("sync") => Some("sync"),
        Some("extensions") => Some("extensions"),
        Some("appearance") => Some("appearance"),
        _ => None,
    }
}

static SETTINGS_WINDOW_OPENING: AtomicBool = AtomicBool::new(false);

struct AtomicFlagGuard(&'static AtomicBool);

impl AtomicFlagGuard {
    fn try_acquire(flag: &'static AtomicBool) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self(flag))
    }
}

impl Drop for AtomicFlagGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Lazily creates the secondary Settings window, or focuses it when already open.
///
/// Closing this window destroys its WebView completely to reclaim RAM.
///
/// IMPORTANT (Windows WebView2): Never call this synchronously from a sync `#[tauri::command]`
/// or a main-thread event callback, because `WebviewWindowBuilder::build()` deadlocks the STA
/// message loop if invoked re-entrantly. Always use [`open_or_focus_settings_async`] from
/// commands or UI callbacks.
pub fn open_or_focus_settings(app: &AppHandle, section: Option<&str>) -> Result<(), String> {
    let Some(_guard) = AtomicFlagGuard::try_acquire(&SETTINGS_WINDOW_OPENING) else {
        return Ok(());
    };
    let valid_section = sanitize_settings_section(section);

    if let Some(window) = app.get_webview_window(SETTINGS_WINDOW_LABEL) {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
        if let Some(target_section) = valid_section {
            let _ = app.emit(EVENT_SETTINGS_SECTION, target_section);
        }
        return Ok(());
    }

    let (theme_param, locale_param) = app
        .try_state::<Arc<DesktopState>>()
        .and_then(|state| state.get_settings().ok())
        .map(|s| (s.theme.as_str(), s.locale.as_str()))
        .unwrap_or(("light", "en"));

    let mut url = format!("index.html?view=settings&theme={theme_param}&locale={locale_param}");
    if let Some(target_section) = valid_section {
        url.push_str("&section=");
        url.push_str(target_section);
    }
    let init_script = format!(
        "(function(){{\
            var mode = '{theme_param}';\
            var resolved = mode === 'system'\
              ? (window.matchMedia && window.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light')\
              : mode;\
            var apply = function(){{\
              var root = document.documentElement;\
              if (!root) return;\
              root.setAttribute('data-theme', resolved);\
              root.classList.toggle('dark', resolved === 'dark');\
              root.classList.add('palex-runtime-tauri');\
              root.dataset.runtime = 'tauri';\
              root.dataset.view = 'settings';\
              root.lang = '{locale_param}';\
            }};\
            apply();\
            document.addEventListener('DOMContentLoaded', apply, {{ once: true }});\
        }})();"
    );

    let window = WebviewWindowBuilder::new(app, SETTINGS_WINDOW_LABEL, WebviewUrl::App(url.into()))
        .title("Palex Settings")
        .inner_size(920.0, 640.0)
        .min_inner_size(720.0, 520.0)
        .decorations(false)
        .transparent(true)
        .shadow(true)
        .resizable(true)
        .center()
        .visible(true)
        .focused(true)
        .initialization_script(&init_script)
        .build()
        .map_err(|err| format!("failed to open settings window: {err}"))?;

    let _ = window.set_focus();
    Ok(())
}

/// Offloads Settings window creation onto a blocking worker thread so Windows WebView2
/// `CreateCoreWebView2Controller` never deadlocks the main UI message loop.
pub async fn open_or_focus_settings_async(
    app: AppHandle,
    section: Option<String>,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || open_or_focus_settings(&app, section.as_deref()))
        .await
        .map_err(|err| format!("settings window open task failed: {err}"))?
}

/// Registers (or replaces) the global activation shortcut without failing fatal app setup.
pub fn register_global_hotkey(app: &AppHandle, hotkey: &str) -> Result<(), String> {
    let shortcuts = app.global_shortcut();
    let _ = shortcuts.unregister_all();
    let trimmed = hotkey.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    shortcuts
        .register(trimmed)
        .map_err(|err| format!("failed to register global shortcut '{trimmed}': {err}"))
}

#[tauri::command]
pub async fn search_palette(
    state: State<'_, Arc<DesktopState>>,
    query: String,
    tab: PaletteTab,
    limit: Option<usize>,
    offset: Option<usize>,
    query_id: Option<u64>,
    scope: Option<String>,
) -> Result<PaletteSearchResponse, String> {
    let limit = limit.unwrap_or(50);
    let offset = offset.unwrap_or(0);
    state
        .search_palette_paged_async(&query, tab, limit, offset, query_id, scope.as_deref())
        .await
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn execute_palette_item(
    app: AppHandle,
    state: State<'_, Arc<DesktopState>>,
    id: String,
    category: PaletteCategory,
    mode: ExecuteMode,
    action_id: Option<String>,
    provider_id: Option<String>,
    payload: Option<serde_json::Value>,
    confirmed: Option<bool>,
) -> Result<ExecutePaletteItemResponse, String> {
    let outcome = state
        .execute_palette_item_with_context_async(
            &id,
            category,
            mode,
            action_id.as_deref(),
            provider_id.as_deref(),
            payload,
            confirmed.unwrap_or(false),
        )
        .await?;

    if outcome.emit_clipboard_updated {
        let _ = app.emit(EVENT_CLIPBOARD_UPDATED, ());
    }
    if let Some(ref updated_settings) = outcome.emit_settings_updated {
        let _ = app.emit(EVENT_SETTINGS_UPDATED, updated_settings);
    }
    if outcome.hide_palette {
        hide_palette(&app);
    }
    if outcome.open_settings {
        open_or_focus_settings_async(app.clone(), outcome.open_settings_section.clone()).await?;
    }
    if outcome.response.action == "check_updates" {
        let update_state = Arc::clone(&state);
        tauri::async_runtime::spawn(async move {
            let _ = update_state.check_for_updates_async().await;
        });
    }
    if outcome.request_quit {
        state.shutdown();
        app.exit(0);
    }

    Ok(outcome.response)
}

#[tauri::command]
pub async fn cancel_stream_task(
    state: State<'_, Arc<DesktopState>>,
    task_id: String,
) -> Result<CancelStreamTaskResponse, String> {
    Ok(state.cancel_stream_task(&task_id).await)
}

#[tauri::command]
pub async fn list_extensions(
    state: State<'_, Arc<DesktopState>>,
) -> Result<Vec<ExtensionSummaryDto>, String> {
    state.list_extensions().await
}

#[tauri::command]
pub async fn refresh_extensions(
    state: State<'_, Arc<DesktopState>>,
) -> Result<Vec<ExtensionSummaryDto>, String> {
    state.refresh_extensions().await
}

#[tauri::command]
pub fn save_provider_secret(
    app: AppHandle,
    state: State<'_, Arc<DesktopState>>,
    provider_id: String,
    key: String,
    value: String,
) -> Result<SaveProviderSecretResponse, String> {
    let (response, updated_settings) = state.save_provider_secret(&provider_id, &key, &value)?;
    let _ = app.emit(EVENT_SETTINGS_UPDATED, &updated_settings);
    Ok(response)
}

#[tauri::command]
pub fn clear_provider_secret(
    app: AppHandle,
    state: State<'_, Arc<DesktopState>>,
    provider_id: String,
    key: String,
) -> Result<ClearProviderSecretResponse, String> {
    let (response, updated_settings) = state.clear_provider_secret(&provider_id, &key)?;
    let _ = app.emit(EVENT_SETTINGS_UPDATED, &updated_settings);
    Ok(response)
}

#[tauri::command]
pub async fn test_file_search_backend(
    state: State<'_, Arc<DesktopState>>,
) -> Result<FileSearchTestDto, String> {
    Ok(state.test_file_search_backend().await)
}

#[tauri::command]
pub async fn refresh_currency_rates(
    state: State<'_, Arc<DesktopState>>,
) -> Result<CurrencyRatesRefreshDto, String> {
    Ok(state.refresh_currency_rates().await)
}

#[tauri::command]
pub fn toggle_pin_clip(
    app: AppHandle,
    state: State<'_, Arc<DesktopState>>,
    id: String,
) -> Result<TogglePinClipResponse, String> {
    let response = state.toggle_pin_clip(&id)?;
    let _ = app.emit(EVENT_CLIPBOARD_UPDATED, ());
    Ok(response)
}

#[tauri::command]
pub fn delete_clip(
    app: AppHandle,
    state: State<'_, Arc<DesktopState>>,
    id: String,
) -> Result<DeleteClipResponse, String> {
    let response = state.delete_clip(&id)?;
    if response.deleted {
        let _ = app.emit(EVENT_CLIPBOARD_UPDATED, ());
    }
    Ok(response)
}

#[tauri::command]
pub fn clear_unpinned_clips(
    app: AppHandle,
    state: State<'_, Arc<DesktopState>>,
) -> Result<ClearUnpinnedClipsResponse, String> {
    let response = state.clear_unpinned_clips()?;
    if response.removed_count > 0 {
        let _ = app.emit(EVENT_CLIPBOARD_UPDATED, ());
    }
    Ok(response)
}

#[tauri::command]
pub fn preview_merged_clips(
    state: State<'_, Arc<DesktopState>>,
    ids: Vec<String>,
    separator: String,
) -> Result<MergedTextPlan, String> {
    state.preview_merged_clips(&ids, &separator)
}

#[tauri::command]
pub fn copy_merged_clips(
    state: State<'_, Arc<DesktopState>>,
    ids: Vec<String>,
    separator: String,
) -> Result<MergedTextCopyOutcome, String> {
    state.copy_merged_clips(&ids, &separator)
}

#[tauri::command]
pub async fn refresh_app_index(
    app: AppHandle,
    state: State<'_, Arc<DesktopState>>,
) -> Result<RefreshAppIndexResponse, String> {
    let shared = Arc::clone(state.inner());
    let response = tauri::async_runtime::spawn_blocking(move || shared.refresh_app_index())
        .await
        .map_err(|err| format!("app refresh task join failed: {err}"))??;
    let _ = app.emit(EVENT_CLIPBOARD_UPDATED, ());
    Ok(response)
}

#[tauri::command]
pub fn get_settings(state: State<'_, Arc<DesktopState>>) -> Result<AppSettings, String> {
    state.get_settings()
}

#[tauri::command]
pub async fn update_settings(
    app: AppHandle,
    state: State<'_, Arc<DesktopState>>,
    settings: AppSettings,
) -> Result<AppSettings, String> {
    let prev_launch_at_login = state
        .get_settings()
        .map(|s| s.launch_at_login)
        .unwrap_or(false);
    let (saved, hotkey_changed, sync_status) = state.update_settings_async(settings).await?;
    if hotkey_changed
        && let Err(err) = register_global_hotkey(&app, &saved.hotkey)
    {
        eprintln!("[palex] warning: {err}");
    }
    if saved.launch_at_login != prev_launch_at_login
        && let Err(err) = crate::autostart::sync_launch_at_login(saved.launch_at_login)
    {
        eprintln!("[palex] warning: failed to sync launch_at_login: {err}");
    }
    let _ = app.emit(EVENT_SETTINGS_UPDATED, &saved);
    let _ = app.emit(EVENT_SYNC_STATUS, &sync_status);
    crate::tray::update_tray_from_sync(&app, &sync_status);
    Ok(saved)
}

#[tauri::command]
pub fn get_sync_status(state: State<'_, Arc<DesktopState>>) -> SyncStatusDto {
    state.get_sync_status()
}

#[tauri::command]
pub fn set_auto_replace_paused(
    app: AppHandle,
    state: State<'_, Arc<DesktopState>>,
    paused: bool,
) -> SyncStatusDto {
    let status = state.set_auto_replace_paused(paused);
    let _ = app.emit(EVENT_SYNC_STATUS, &status);
    crate::tray::update_tray_from_sync(&app, &status);
    status
}

#[tauri::command]
pub async fn save_sync_token(
    app: AppHandle,
    state: State<'_, Arc<DesktopState>>,
    token: String,
) -> Result<SaveSyncTokenResponse, String> {
    let (response, updated_settings, sync_status) = state.save_sync_token_async(&token).await?;
    let _ = app.emit(EVENT_SETTINGS_UPDATED, &updated_settings);
    let _ = app.emit(EVENT_SYNC_STATUS, &sync_status);
    crate::tray::update_tray_from_sync(&app, &sync_status);
    Ok(response)
}

#[tauri::command]
pub async fn clear_sync_token(
    app: AppHandle,
    state: State<'_, Arc<DesktopState>>,
) -> Result<SaveSyncTokenResponse, String> {
    let (response, updated_settings, sync_status) = state.clear_sync_token_async().await?;
    let _ = app.emit(EVENT_SETTINGS_UPDATED, &updated_settings);
    let _ = app.emit(EVENT_SYNC_STATUS, &sync_status);
    crate::tray::update_tray_from_sync(&app, &sync_status);
    Ok(response)
}

#[tauri::command]
pub async fn test_sync_connection(
    state: State<'_, Arc<DesktopState>>,
    relay_url: String,
    token: Option<String>,
) -> Result<SyncConnectionTestDto, String> {
    Ok(state
        .test_sync_connection(&relay_url, token.as_deref())
        .await)
}

#[tauri::command]
pub async fn save_lan_secret(
    app: AppHandle,
    state: State<'_, Arc<DesktopState>>,
    secret: String,
) -> Result<SaveLanSecretResponse, String> {
    let (response, updated_settings, sync_status) = state.save_lan_secret_async(&secret).await?;
    let _ = app.emit(EVENT_SETTINGS_UPDATED, &updated_settings);
    let _ = app.emit(EVENT_SYNC_STATUS, &sync_status);
    crate::tray::update_tray_from_sync(&app, &sync_status);
    Ok(response)
}

#[tauri::command]
pub async fn clear_lan_secret(
    app: AppHandle,
    state: State<'_, Arc<DesktopState>>,
) -> Result<SaveLanSecretResponse, String> {
    let (response, updated_settings, sync_status) = state.clear_lan_secret_async().await?;
    let _ = app.emit(EVENT_SETTINGS_UPDATED, &updated_settings);
    let _ = app.emit(EVENT_SYNC_STATUS, &sync_status);
    crate::tray::update_tray_from_sync(&app, &sync_status);
    Ok(response)
}

#[tauri::command]
pub fn get_lan_peers(state: State<'_, Arc<DesktopState>>) -> Result<Vec<LanPeerDto>, String> {
    Ok(state.get_lan_peers())
}

#[tauri::command]
pub async fn open_settings_window(
    app: AppHandle,
    section: Option<String>,
) -> Result<(), String> {
    crate::tray::hide_tray_popup(&app);
    hide_palette(&app);
    open_or_focus_settings_async(app, section).await
}

#[tauri::command]
pub fn hide_palette_window(app: AppHandle) {
    hide_palette(&app);
}

#[tauri::command]
pub fn show_palette_window_cmd(app: AppHandle) {
    crate::tray::hide_tray_popup(&app);
    show_palette_window(&app);
}

#[tauri::command]
pub fn center_palette_window(app: AppHandle) {
    if let Some(window) = app.get_webview_window(PALETTE_WINDOW_LABEL) {
        center_palette_on_monitor(&app, &window, false);
    }
}

#[tauri::command]
pub fn hide_tray_popup(app: AppHandle) {
    crate::tray::hide_tray_popup(&app);
}

#[tauri::command]
pub fn get_update_status(state: State<'_, Arc<DesktopState>>) -> UpdateStatusDto {
    state.get_update_status()
}

#[tauri::command]
pub async fn check_for_updates(
    state: State<'_, Arc<DesktopState>>,
) -> Result<UpdateStatusDto, String> {
    state.check_for_updates_async().await
}

#[tauri::command]
pub async fn install_update(
    app: AppHandle,
    state: State<'_, Arc<DesktopState>>,
) -> Result<(), String> {
    let artifact = state.download_and_verify_update_async().await?;
    let emitter = state.update_emitter();
    state.updater().mark_installing(Some(&emitter));

    if let Err(err) = updater::stage_and_spawn_self_replace(&artifact) {
        state.updater().mark_error(err.clone(), Some(&emitter));
        return Err(err);
    }

    crate::tray::hide_tray_popup(&app);
    hide_palette(&app);
    state.shutdown();
    app.exit(0);
    Ok(())
}

#[tauri::command]
pub fn open_release_page(state: State<'_, Arc<DesktopState>>) -> Result<(), String> {
    state.open_release_page()
}

#[tauri::command]
pub fn quit_app(app: AppHandle, state: State<'_, Arc<DesktopState>>) {
    crate::tray::hide_tray_popup(&app);
    state.shutdown();
    app.exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_flag_guard_prevents_reentrant_window_creation() {
        static TEST_FLAG: AtomicBool = AtomicBool::new(false);

        let first = AtomicFlagGuard::try_acquire(&TEST_FLAG);
        assert!(first.is_some());
        assert!(AtomicFlagGuard::try_acquire(&TEST_FLAG).is_none());

        drop(first);
        assert!(AtomicFlagGuard::try_acquire(&TEST_FLAG).is_some());
    }

    #[test]
    fn default_capability_covers_palette_settings_and_tray_popup() {
        let raw = include_str!("../capabilities/default.json");
        let parsed: serde_json::Value =
            serde_json::from_str(raw).expect("capabilities/default.json must be valid JSON");
        let windows: Vec<&str> = parsed["windows"]
            .as_array()
            .expect("windows array")
            .iter()
            .filter_map(|v| v.as_str())
            .collect();

        assert!(windows.contains(&PALETTE_WINDOW_LABEL));
        assert!(windows.contains(&SETTINGS_WINDOW_LABEL));
        assert!(windows.contains(&crate::tray::TRAY_POPUP_LABEL));
    }

    #[test]
    fn compute_centered_window_position_centers_in_work_area_and_clamps_small_screens() {
        // 3840x2160 @ 2.25x with 108px bottom taskbar -> work_area height 2052, palette 1530x1035.
        assert_eq!(
            compute_centered_window_position(0, 0, 3840, 2052, 1530, 1035),
            (1155, 508)
        );
        // Secondary display positioned to the left of primary with a top menu bar offset.
        assert_eq!(
            compute_centered_window_position(-1920, 40, 1920, 1040, 680, 460),
            (-1300, 330)
        );
        // Compact display smaller than the window clamps cleanly to work-area origin.
        assert_eq!(
            compute_centered_window_position(100, 50, 600, 400, 680, 460),
            (100, 50)
        );
    }

    #[test]
    fn point_in_monitor_bounds_handles_edges_negatives_and_non_finite_values() {
        assert!(point_in_monitor_bounds(0.0, 0.0, 0, 0, 1920, 1080));
        assert!(point_in_monitor_bounds(-100.0, 200.0, -1920, 0, 1920, 1080));
        assert!(!point_in_monitor_bounds(1920.0, 500.0, 0, 0, 1920, 1080));
        assert!(!point_in_monitor_bounds(f64::NAN, 10.0, 0, 0, 1920, 1080));
        assert!(!point_in_monitor_bounds(10.0, 10.0, 0, 0, 0, 1080));
    }

    #[test]
    fn palette_window_config_disables_persistent_always_on_top() {
        let raw = include_str!("../tauri.conf.json");
        let parsed: serde_json::Value =
            serde_json::from_str(raw).expect("tauri.conf.json must be valid JSON");
        let palette = parsed["app"]["windows"]
            .as_array()
            .expect("windows array")
            .iter()
            .find(|win| win["label"].as_str() == Some(PALETTE_WINDOW_LABEL))
            .expect("palette window entry");

        assert_eq!(palette["alwaysOnTop"].as_bool(), Some(false));
        assert_eq!(palette["center"].as_bool(), Some(true));
    }
}
