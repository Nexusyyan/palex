//! Tauri v2 IPC command handlers and window/shortcut helpers.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use palex_clipboard::{MergedTextCopyOutcome, MergedTextPlan};
use serde::Serialize;
use tauri::{
    AppHandle, DragDropEvent, Emitter, Manager, PhysicalPosition, State, WebviewUrl,
    WebviewWindowBuilder, WindowEvent,
};
use tauri_plugin_global_shortcut::GlobalShortcutExt;

use crate::file_transfer::{FileTransferDto, pick_local_files_dialog};
use crate::provider_hub::{
    CancelStreamTaskResponse, ClearProviderSecretResponse, CurrencyRatesRefreshDto,
    ExtensionSummaryDto, FileSearchTestDto, SaveProviderSecretResponse,
};
use crate::settings::{AppSettings, IdleMemoryReclaimMode, LocaleCode, ThemeMode};
use crate::state::{
    ClearUnpinnedClipsResponse, DeleteClipResponse, DesktopState, ExecuteMode,
    ExecutePaletteItemResponse, PaletteCategory, PaletteSearchResponse, PaletteTab,
    RefreshAppIndexResponse, TogglePinClipResponse,
};
use crate::sync_manager::{
    LanPeerDto, SaveLanSecretResponse, SaveSyncTokenResponse, SyncConnectionTestDto, SyncStatusDto,
};
use crate::updater::{self, UpdateApplyResult, UpdateStatusDto};

/// Window label for the primary always-available Command Palette window.
pub const PALETTE_WINDOW_LABEL: &str = "palette";

/// Logical width of the Command Palette window in CSS pixels (matches `tauri.conf.json`).
pub const PALETTE_WINDOW_WIDTH: f64 = 680.0;

/// Logical height of the Command Palette window in CSS pixels (matches `tauri.conf.json`).
pub const PALETTE_WINDOW_HEIGHT: f64 = 460.0;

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

/// Event emitted whenever a cross-device file transfer starts, progresses, or completes.
pub const EVENT_TRANSFER_UPDATED: &str = "palex://transfer-updated";

/// Event emitted when files are queued for Quick Send (via `--send` CLI, drag-drop, or `f ` search).
pub const EVENT_PENDING_SEND_FILES: &str = "palex://pending-send-files";

/// Event emitted when files are dragged over or leave the Command Palette window.
pub const EVENT_FILE_DROP_HOVER: &str = "palex://file-drop-hover";

/// Payload attached to [`EVENT_FILE_DROP_HOVER`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileDropHoverPayload {
    pub active: bool,
    pub count: usize,
}

/// Payload attached to [`EVENT_PALETTE_OPENED`] telling the frontend whether to reset search state
/// or pull updates that were silenced while the Palette window was hidden.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PaletteOpenedPayload {
    pub should_clear: bool,
    pub refresh_needed: bool,
    pub sync_refresh_needed: bool,
}

static PALETTE_WINDOW_OPENING: AtomicBool = AtomicBool::new(false);
static PALETTE_RECLAIM_GEN: AtomicU64 = AtomicU64::new(0);

/// Emits an event strictly to currently visible WebView windows so hidden windows never wake up
/// WebKit/JavaScriptCore in the background. Returns `true` if the Palette window was visible.
pub fn emit_to_visible_webviews<S: Serialize + Clone>(
    app: &AppHandle,
    event: &str,
    payload: S,
) -> bool {
    let mut palette_notified = false;
    for (label, window) in app.webview_windows() {
        if window.is_visible().unwrap_or(false) {
            if label == PALETTE_WINDOW_LABEL {
                palette_notified = true;
            }
            let _ = app.emit_to(label.as_str(), event, payload.clone());
        }
    }
    palette_notified
}

/// Emits an event directly to the Palette WebView only when it exists and is visible.
pub fn emit_to_visible_palette<S: Serialize + Clone>(app: &AppHandle, event: &str, payload: S) {
    if let Some(window) = app.get_webview_window(PALETTE_WINDOW_LABEL)
        && window.is_visible().unwrap_or(false)
    {
        let _ = app.emit_to(PALETTE_WINDOW_LABEL, event, payload);
    }
}

/// Notifies visible WebViews that clipboard or app-index data changed, recording a dirty flag
/// when the Palette window is hidden or reclaimed so it refreshes on next open.
pub fn emit_clipboard_updated(app: &AppHandle) {
    let palette_notified = emit_to_visible_webviews(app, EVENT_CLIPBOARD_UPDATED, ());
    if !palette_notified
        && let Some(state) = app.try_state::<Arc<DesktopState>>()
    {
        state.mark_palette_clipboard_dirty();
    }
}

/// Updates the native system tray state and notifies only visible WebViews about sync status.
pub fn emit_sync_status(app: &AppHandle, status: &SyncStatusDto) {
    crate::tray::update_tray_from_sync(app, status);
    let palette_notified = emit_to_visible_webviews(app, EVENT_SYNC_STATUS, status);
    if !palette_notified
        && let Some(state) = app.try_state::<Arc<DesktopState>>()
    {
        state.mark_palette_sync_dirty();
    }
}

/// Notifies only visible WebViews about updater progress or availability.
pub fn emit_update_status(app: &AppHandle, status: &UpdateStatusDto) {
    let _ = emit_to_visible_webviews(app, EVENT_UPDATE_STATUS, status);
}

/// Notifies only visible WebViews (Palette, Tray Popover, Settings) about live file transfer updates.
pub fn emit_transfer_updated(app: &AppHandle, transfer: &FileTransferDto) {
    let _ = emit_to_visible_webviews(app, EVENT_TRANSFER_UPDATED, transfer);
}

/// Notifies a visible Command Palette WebView that local files have been queued for Quick Send.
pub fn emit_pending_send_files(app: &AppHandle, paths: &[String]) {
    if paths.is_empty() {
        return;
    }
    emit_to_visible_palette(app, EVENT_PENDING_SEND_FILES, paths.to_vec());
}

fn resolve_idle_reclaim_env_override() -> Option<Duration> {
    let raw = std::env::var("PALEX_IDLE_RECLAIM_SECS").ok()?;
    let secs = raw.trim().parse::<u64>().ok()?;
    (secs >= 1).then(|| Duration::from_secs(secs))
}

fn current_idle_reclaim_mode(app: &AppHandle) -> IdleMemoryReclaimMode {
    app.try_state::<Arc<DesktopState>>()
        .and_then(|state| state.get_settings().ok())
        .map(|s| s.idle_memory_reclaim)
        .unwrap_or_default()
}

/// Resolves the idle reclamation duration for the hidden primary Palette WebView.
pub fn resolve_palette_idle_reclaim_delay(app: &AppHandle) -> Option<Duration> {
    let configured = current_idle_reclaim_mode(app).threshold()?;
    Some(resolve_idle_reclaim_env_override().unwrap_or(configured))
}

/// Resolves the idle reclamation duration for the hidden custom tray popover WebView.
pub fn resolve_tray_idle_reclaim_delay(app: &AppHandle) -> Option<Duration> {
    let configured = current_idle_reclaim_mode(app).tray_threshold()?;
    Some(resolve_idle_reclaim_env_override().unwrap_or(configured))
}

/// Cancels any pending single-shot idle reclamation task for the Palette WebView.
pub fn cancel_palette_idle_reclaim() {
    PALETTE_RECLAIM_GEN.fetch_add(1, Ordering::AcqRel);
}

/// Arms a single-shot idle reclamation timer that destroys the hidden Palette WebView once the
/// configured idle delay elapses (zero background polling).
pub fn schedule_palette_idle_reclaim(app: &AppHandle) {
    let generation = PALETTE_RECLAIM_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    let Some(delay) = resolve_palette_idle_reclaim_delay(app) else {
        return;
    };
    let app_handle = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(delay).await;
        if PALETTE_RECLAIM_GEN.load(Ordering::Acquire) != generation {
            return;
        }
        if PALETTE_WINDOW_OPENING.load(Ordering::Acquire) {
            return;
        }
        if resolve_palette_idle_reclaim_delay(&app_handle).is_none() {
            return;
        }
        if let Some(win) = app_handle.get_webview_window(PALETTE_WINDOW_LABEL)
            && !win.is_visible().unwrap_or(true)
        {
            let _ = win.destroy();
        }
    });
}

/// Re-evaluates pending idle WebView reclamation timers for both Palette and Tray Popup
/// after user preferences change.
pub fn reschedule_idle_reclaim(app: &AppHandle) {
    if let Some(win) = app.get_webview_window(PALETTE_WINDOW_LABEL)
        && !win.is_visible().unwrap_or(false)
    {
        schedule_palette_idle_reclaim(app);
    } else {
        cancel_palette_idle_reclaim();
    }
    crate::tray::reschedule_tray_popup_reclaim(app);
}

/// Attaches hide-on-close and native OS file drag-drop handlers to the primary Command Palette window.
pub fn attach_palette_window_events(app: &AppHandle, palette_window: &tauri::WebviewWindow) {
    let event_handle = app.clone();
    palette_window.on_window_event(move |event| match event {
        WindowEvent::CloseRequested { api, .. } => {
            api.prevent_close();
            hide_palette(&event_handle);
        }
        WindowEvent::DragDrop(drop_event) => match drop_event {
            DragDropEvent::Enter { paths, .. } => {
                emit_to_visible_palette(
                    &event_handle,
                    EVENT_FILE_DROP_HOVER,
                    FileDropHoverPayload {
                        active: true,
                        count: paths.len(),
                    },
                );
            }
            DragDropEvent::Leave => {
                emit_to_visible_palette(
                    &event_handle,
                    EVENT_FILE_DROP_HOVER,
                    FileDropHoverPayload {
                        active: false,
                        count: 0,
                    },
                );
            }
            DragDropEvent::Drop { paths, .. } => {
                emit_to_visible_palette(
                    &event_handle,
                    EVENT_FILE_DROP_HOVER,
                    FileDropHoverPayload {
                        active: false,
                        count: 0,
                    },
                );
                let path_strings: Vec<String> = paths
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .filter(|s| !s.trim().is_empty())
                    .collect();
                if !path_strings.is_empty()
                    && let Some(state) = event_handle.try_state::<Arc<DesktopState>>()
                {
                    let queued = state.enqueue_pending_send_files(path_strings);
                    emit_pending_send_files(&event_handle, &queued);
                }
            }
            DragDropEvent::Over { .. } | _ => {}
        },
        _ => {}
    });
}

fn build_palette_window(app: &AppHandle) -> tauri::Result<tauri::WebviewWindow> {
    let (theme_param, locale_param) = app
        .try_state::<Arc<DesktopState>>()
        .and_then(|state| state.get_settings().ok())
        .map(|s| (s.theme.as_str(), s.locale.as_str()))
        .unwrap_or((ThemeMode::Light.as_str(), LocaleCode::En.as_str()));

    let url = format!("index.html?theme={theme_param}&locale={locale_param}");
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
              root.dataset.view = 'palette';\
              root.lang = '{locale_param}';\
              root.style.background = 'transparent';\
            }};\
            apply();\
            document.addEventListener('DOMContentLoaded', apply, {{ once: true }});\
        }})();"
    );

    let window = WebviewWindowBuilder::new(app, PALETTE_WINDOW_LABEL, WebviewUrl::App(url.into()))
        .title("Palex")
        .inner_size(PALETTE_WINDOW_WIDTH, PALETTE_WINDOW_HEIGHT)
        .resizable(false)
        .decorations(false)
        .transparent(true)
        .shadow(true)
        .always_on_top(false)
        .visible(false)
        .initialization_script(&init_script)
        .build()?;

    attach_palette_window_events(app, &window);
    Ok(window)
}

fn present_existing_palette_window(app: &AppHandle, window: &tauri::WebviewWindow) {
    let was_visible = window.is_visible().unwrap_or(false);
    let (should_clear, refresh_needed, sync_refresh_needed) = if was_visible {
        (false, false, false)
    } else if let Some(state) = app.try_state::<Arc<DesktopState>>() {
        state.maybe_spawn_stale_app_refresh(true);
        (
            state.take_should_clear_on_palette_open(),
            state.take_palette_clipboard_dirty(),
            state.take_palette_sync_dirty(),
        )
    } else {
        (false, false, false)
    };
    if !was_visible {
        center_palette_on_monitor(app, window, true);
    }
    let _ = window.unminimize();
    let _ = window.show();
    bring_palette_to_front_non_topmost(window);
    let _ = window.set_focus();
    let _ = app.emit_to(
        PALETTE_WINDOW_LABEL,
        EVENT_PALETTE_OPENED,
        PaletteOpenedPayload {
            should_clear,
            refresh_needed,
            sync_refresh_needed,
        },
    );
}

fn ensure_and_show_palette_window(app: &AppHandle) {
    let Some(_guard) = AtomicFlagGuard::try_acquire(&PALETTE_WINDOW_OPENING) else {
        return;
    };
    cancel_palette_idle_reclaim();
    if let Some(existing) = app.get_webview_window(PALETTE_WINDOW_LABEL) {
        present_existing_palette_window(app, &existing);
        return;
    }

    let Ok(window) = build_palette_window(app) else {
        return;
    };
    if let Some(state) = app.try_state::<Arc<DesktopState>>() {
        state.maybe_spawn_stale_app_refresh(true);
        let _ = state.take_should_clear_on_palette_open();
        state.clear_palette_dirty_flags();
    }
    center_palette_on_monitor(app, &window, true);
    let _ = window.unminimize();
    let _ = window.show();
    bring_palette_to_front_non_topmost(&window);
    let _ = window.set_focus();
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
///
/// Transparently recreates the Palette WebView when it was destroyed by idle memory reclamation.
pub fn toggle_palette_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(PALETTE_WINDOW_LABEL)
        && window.is_visible().unwrap_or(false)
    {
        hide_palette(app);
        return;
    }
    show_palette_window(app);
}

/// Brings the primary palette window forward and gives it keyboard focus.
///
/// Automatically re-centers the palette on the active monitor's work area whenever it
/// transitions from hidden to visible, and raises it to the top of the normal Z-order
/// without enabling persistent `alwaysOnTop`. When the Palette WebView was destroyed by
/// idle memory reclamation, recreates it off the main event-loop callback so Windows
/// WebView2 STA never deadlocks.
pub fn show_palette_window(app: &AppHandle) {
    crate::tray::hide_tray_popup(app);
    cancel_palette_idle_reclaim();
    if let Some(window) = app.get_webview_window(PALETTE_WINDOW_LABEL) {
        present_existing_palette_window(app, &window);
        return;
    }
    let app_handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        ensure_and_show_palette_window(&app_handle);
    });
}

/// Hides the primary palette window without immediately destroying it, arming the configured
/// idle memory reclamation timer when enabled.
pub fn hide_palette(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(PALETTE_WINDOW_LABEL) {
        let was_visible = window.is_visible().unwrap_or(false);
        let _ = window.hide();
        if was_visible {
            if let Some(state) = app.try_state::<Arc<DesktopState>>() {
                state.mark_palette_hidden();
            }
            let _ = app.emit_to(PALETTE_WINDOW_LABEL, EVENT_PALETTE_HIDDEN, ());
            schedule_palette_idle_reclaim(app);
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
        #[cfg(target_os = "macos")]
        {
            let _ = app.set_activation_policy(tauri::ActivationPolicy::Regular);
            let _ = app.show();
        }
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
        if let Some(target_section) = valid_section {
            let _ = app.emit_to(SETTINGS_WINDOW_LABEL, EVENT_SETTINGS_SECTION, target_section);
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

    #[cfg(target_os = "macos")]
    {
        let _ = app.set_activation_policy(tauri::ActivationPolicy::Regular);
        let _ = app.show();
    }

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

    #[cfg(target_os = "macos")]
    {
        let app_for_close = app.clone();
        window.on_window_event(move |event| {
            if matches!(event, tauri::WindowEvent::Destroyed) {
                let _ = app_for_close.set_activation_policy(tauri::ActivationPolicy::Accessory);
            }
        });
    }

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
    if matches!(tab, PaletteTab::All | PaletteTab::Apps) {
        state.inner().maybe_spawn_stale_app_refresh(false);
    }
    let limit = limit.unwrap_or(50);
    let offset = offset.unwrap_or(0);
    state
        .inner()
        .search_palette_paged_offloaded(query, tab, limit, offset, query_id, scope)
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
        emit_clipboard_updated(&app);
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
        cancel_palette_idle_reclaim();
        crate::tray::cancel_tray_popup_reclaim();
        if let Some(guard) = app.try_state::<Arc<crate::single_instance::SingleInstanceGuard>>() {
            guard.shutdown();
        }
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
    tracing::info!(
        target: "audit",
        source = "gui",
        action = "toggle_pin_clip",
        object_id = %response.id,
        pinned = response.pinned,
    );
    emit_clipboard_updated(&app);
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
        tracing::info!(
            target: "audit",
            source = "gui",
            action = "delete_clip",
            object_id = %id,
        );
        emit_clipboard_updated(&app);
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
        tracing::info!(
            target: "audit",
            source = "gui",
            action = "clear_unpinned_clips",
            object_id = "unpinned",
            removed_count = response.removed_count,
        );
        emit_clipboard_updated(&app);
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
    emit_clipboard_updated(&app);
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
        tracing::warn!(error = %err, "failed to register updated hotkey");
    }
    if saved.launch_at_login != prev_launch_at_login
        && let Err(err) = crate::autostart::sync_launch_at_login(saved.launch_at_login)
    {
        tracing::warn!(error = %err, "failed to sync launch_at_login");
    }
    tracing::info!(
        target: "audit",
        source = "gui",
        action = "update_settings",
        object_id = "settings.json",
    );
    reschedule_idle_reclaim(&app);
    let _ = app.emit(EVENT_SETTINGS_UPDATED, &saved);
    emit_sync_status(&app, &sync_status);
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
    emit_sync_status(&app, &status);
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
    emit_sync_status(&app, &sync_status);
    Ok(response)
}

#[tauri::command]
pub async fn clear_sync_token(
    app: AppHandle,
    state: State<'_, Arc<DesktopState>>,
) -> Result<SaveSyncTokenResponse, String> {
    let (response, updated_settings, sync_status) = state.clear_sync_token_async().await?;
    let _ = app.emit(EVENT_SETTINGS_UPDATED, &updated_settings);
    emit_sync_status(&app, &sync_status);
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
    emit_sync_status(&app, &sync_status);
    Ok(response)
}

#[tauri::command]
pub async fn clear_lan_secret(
    app: AppHandle,
    state: State<'_, Arc<DesktopState>>,
) -> Result<SaveLanSecretResponse, String> {
    let (response, updated_settings, sync_status) = state.clear_lan_secret_async().await?;
    let _ = app.emit(EVENT_SETTINGS_UPDATED, &updated_settings);
    emit_sync_status(&app, &sync_status);
    Ok(response)
}

#[tauri::command]
pub fn get_lan_peers(state: State<'_, Arc<DesktopState>>) -> Result<Vec<LanPeerDto>, String> {
    Ok(state.get_lan_peers())
}

#[tauri::command]
pub async fn pick_files_to_send() -> Result<Vec<String>, String> {
    tauri::async_runtime::spawn_blocking(pick_local_files_dialog)
        .await
        .map_err(|err| format!("file picker task failed: {err}"))?
}

#[tauri::command]
pub fn take_pending_send_files(state: State<'_, Arc<DesktopState>>) -> Vec<String> {
    state.take_pending_send_files()
}

#[tauri::command]
pub async fn send_files(
    state: State<'_, Arc<DesktopState>>,
    paths: Vec<String>,
    target_device_id: Option<String>,
) -> Result<FileTransferDto, String> {
    state.send_files_async(paths, target_device_id).await
}

#[tauri::command]
pub async fn pull_transfer_file(
    state: State<'_, Arc<DesktopState>>,
    transfer_id: String,
) -> Result<FileTransferDto, String> {
    state.pull_transfer_file_async(&transfer_id).await
}

#[tauri::command]
pub async fn cancel_file_transfer(
    state: State<'_, Arc<DesktopState>>,
    transfer_id: String,
) -> Result<FileTransferDto, String> {
    state.cancel_file_transfer_async(&transfer_id).await
}

#[tauri::command]
pub fn list_file_transfers(state: State<'_, Arc<DesktopState>>) -> Vec<FileTransferDto> {
    state.list_file_transfers()
}

#[tauri::command]
pub fn clear_finished_transfers(state: State<'_, Arc<DesktopState>>) -> Vec<FileTransferDto> {
    state.clear_finished_transfers()
}

#[tauri::command]
pub fn copy_transfer_files_to_clipboard(
    state: State<'_, Arc<DesktopState>>,
    transfer_id: String,
) -> Result<usize, String> {
    state.copy_transfer_files_to_clipboard(&transfer_id)
}

#[tauri::command]
pub fn open_transfer_file(
    state: State<'_, Arc<DesktopState>>,
    transfer_id: String,
    file_index: Option<u32>,
) -> Result<(), String> {
    state.open_transfer_file(&transfer_id, file_index)
}

#[tauri::command]
pub fn reveal_transfer_file(
    state: State<'_, Arc<DesktopState>>,
    transfer_id: String,
    file_index: Option<u32>,
) -> Result<(), String> {
    state.reveal_transfer_file(&transfer_id, file_index)
}

#[tauri::command]
pub fn open_transfer_receive_dir(state: State<'_, Arc<DesktopState>>) -> Result<String, String> {
    state.open_transfer_receive_dir()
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

    if let Err(err) = updater::stage_and_spawn_self_replace(
        &artifact,
        env!("CARGO_PKG_VERSION"),
        state.data_dir(),
    ) {
        state.updater().mark_error(err.clone(), Some(&emitter));
        return Err(err);
    }

    cancel_palette_idle_reclaim();
    crate::tray::cancel_tray_popup_reclaim();
    crate::tray::hide_tray_popup(&app);
    hide_palette(&app);
    if let Some(guard) = app.try_state::<Arc<crate::single_instance::SingleInstanceGuard>>() {
        guard.shutdown();
    }
    state.shutdown();
    app.exit(0);
    Ok(())
}

#[tauri::command]
pub fn cancel_update_download(state: State<'_, Arc<DesktopState>>) -> bool {
    state.cancel_update_download()
}

#[tauri::command]
pub fn take_update_apply_result(state: State<'_, Arc<DesktopState>>) -> Option<UpdateApplyResult> {
    state.take_update_apply_result()
}

#[tauri::command]
pub fn open_release_page(state: State<'_, Arc<DesktopState>>) -> Result<(), String> {
    state.open_release_page()
}

#[tauri::command]
pub fn quit_app(app: AppHandle, state: State<'_, Arc<DesktopState>>) {
    cancel_palette_idle_reclaim();
    crate::tray::cancel_tray_popup_reclaim();
    crate::tray::hide_tray_popup(&app);
    if let Some(guard) = app.try_state::<Arc<crate::single_instance::SingleInstanceGuard>>() {
        guard.shutdown();
    }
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
