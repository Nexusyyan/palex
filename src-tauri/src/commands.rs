//! Tauri v2 IPC command handlers and window/shortcut helpers.

use std::sync::Arc;

use tauri::{AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_global_shortcut::GlobalShortcutExt;

use crate::settings::AppSettings;
use crate::state::{
    ClearUnpinnedClipsResponse, DeleteClipResponse, DesktopState, ExecuteMode,
    ExecutePaletteItemResponse, PaletteCategory, PaletteSearchResponse, PaletteTab,
    RefreshAppIndexResponse, TogglePinClipResponse,
};

/// Window label for the primary always-available Command Palette window.
pub const PALETTE_WINDOW_LABEL: &str = "palette";

/// Window label for the lazily created, hard-destroyed Settings window.
pub const SETTINGS_WINDOW_LABEL: &str = "settings";

/// Event emitted whenever clipboard history or indexed apps refresh.
pub const EVENT_CLIPBOARD_UPDATED: &str = "palex://clipboard-updated";

/// Event emitted whenever persisted user settings change.
pub const EVENT_SETTINGS_UPDATED: &str = "palex://settings-updated";

/// Shows and focuses the primary palette window, or hides it when currently visible.
pub fn toggle_palette_window(app: &AppHandle) {
    let Some(window) = app.get_webview_window(PALETTE_WINDOW_LABEL) else {
        return;
    };
    if window.is_visible().unwrap_or(false) {
        let _ = window.hide();
    } else {
        show_palette_window(app);
    }
}

/// Brings the primary palette window forward and gives it keyboard focus.
pub fn show_palette_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(PALETTE_WINDOW_LABEL) {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

/// Hides the primary palette window without destroying it.
pub fn hide_palette(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(PALETTE_WINDOW_LABEL) {
        let _ = window.hide();
    }
}

/// Lazily creates the secondary Settings window, or focuses it when already open.
///
/// Closing this window destroys its WebView completely to reclaim RAM.
pub fn open_or_focus_settings(app: &AppHandle) -> Result<(), String> {
    if let Some(window) = app.get_webview_window(SETTINGS_WINDOW_LABEL) {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
        return Ok(());
    }

    let (theme_param, locale_param) = app
        .try_state::<Arc<DesktopState>>()
        .and_then(|state| state.get_settings().ok())
        .map(|s| (s.theme.as_str(), s.locale.as_str()))
        .unwrap_or(("light", "en"));

    let url = format!("index.html?view=settings&theme={theme_param}&locale={locale_param}");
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
) -> Result<PaletteSearchResponse, String> {
    let state = Arc::clone(state.inner());
    let limit = limit.unwrap_or(50);
    tauri::async_runtime::spawn_blocking(move || state.search_palette(&query, tab, limit))
        .await
        .map_err(|err| format!("search task join failed: {err}"))?
}

#[tauri::command]
pub async fn execute_palette_item(
    app: AppHandle,
    state: State<'_, Arc<DesktopState>>,
    id: String,
    category: PaletteCategory,
    mode: ExecuteMode,
) -> Result<ExecutePaletteItemResponse, String> {
    let shared = Arc::clone(state.inner());
    let outcome = tauri::async_runtime::spawn_blocking(move || {
        shared.execute_palette_item(&id, category, mode)
    })
    .await
    .map_err(|err| format!("execute task join failed: {err}"))??;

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
        open_or_focus_settings(&app)?;
    }
    if outcome.request_quit {
        state.stop_watcher();
        app.exit(0);
    }

    Ok(outcome.response)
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
pub fn update_settings(
    app: AppHandle,
    state: State<'_, Arc<DesktopState>>,
    settings: AppSettings,
) -> Result<AppSettings, String> {
    let (saved, hotkey_changed) = state.update_settings(settings)?;
    if hotkey_changed
        && let Err(err) = register_global_hotkey(&app, &saved.hotkey)
    {
        eprintln!("[palex] warning: {err}");
    }
    let _ = app.emit(EVENT_SETTINGS_UPDATED, &saved);
    Ok(saved)
}

#[tauri::command]
pub fn open_settings_window(app: AppHandle) -> Result<(), String> {
    hide_palette(&app);
    open_or_focus_settings(&app)
}

#[tauri::command]
pub fn hide_palette_window(app: AppHandle) {
    hide_palette(&app);
}
