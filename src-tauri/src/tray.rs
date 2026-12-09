//! Custom cross-platform system tray icon state machine and Warm Paper popover window.
//!
//! Mirrors Bypax's custom tray architecture while adhering to Palex's low-memory budget:
//! - Left-click on the tray icon hides any open popover and toggles the Command Palette.
//! - Right-click toggles a custom frameless Warm Paper popover anchored cleanly to the
//!   taskbar / menu bar within monitor work-area bounds, hiding automatically on blur or Esc.
//! - Uses all-platform full-color transparent Sunlit Command Knot tray icons (`44x44 @2x`
//!   non-template on macOS, `48x48` high-DPI on Windows/Linux) with knockout emerald/amber
//!   status dots reflecting cross-device sync state.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tauri::image::Image;
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, WebviewUrl, WebviewWindowBuilder, WindowEvent,
};

use crate::commands::{
    EVENT_TRAY_OPENED, resolve_tray_idle_reclaim_delay, toggle_palette_window,
};
use crate::settings::{LocaleCode, SyncMode, ThemeMode};
use crate::state::DesktopState;
use crate::sync_manager::{SyncStateKind, SyncStatusDto};

/// Stable Tauri tray icon identifier.
pub const TRAY_ID: &str = "palex-tray";

/// Window label for the custom Warm Paper tray popover.
pub const TRAY_POPUP_LABEL: &str = "tray-popup";

/// Logical width of the custom tray popover in CSS pixels.
pub const TRAY_POPUP_WIDTH: f64 = 312.0;

/// Logical height of the custom tray popover in CSS pixels.
pub const TRAY_POPUP_HEIGHT: f64 = 496.0;

const TRAY_ANCHOR_MARGIN_LOGICAL: f64 = 10.0;

#[cfg(target_os = "macos")]
const TRAY_COLOR_IDLE: &[u8] = include_bytes!("../icons/tray-color-2x.png");
#[cfg(target_os = "macos")]
const TRAY_COLOR_ACTIVE: &[u8] = include_bytes!("../icons/tray-color-2x-active.png");
#[cfg(target_os = "macos")]
const TRAY_COLOR_WARN: &[u8] = include_bytes!("../icons/tray-color-2x-warn.png");

#[cfg(not(target_os = "macos"))]
const TRAY_COLOR_IDLE: &[u8] = include_bytes!("../icons/tray-color.png");
#[cfg(not(target_os = "macos"))]
const TRAY_COLOR_ACTIVE: &[u8] = include_bytes!("../icons/tray-color-active.png");
#[cfg(not(target_os = "macos"))]
const TRAY_COLOR_WARN: &[u8] = include_bytes!("../icons/tray-color-warn.png");

/// Visual tray icon variant derived from cross-device sync state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum TrayVisualState {
    Idle = 1,
    Active = 2,
    Warn = 3,
}

impl TrayVisualState {
    /// Resolves the tray visual state from `(active, warn)` indicator flags.
    pub fn from_flags(active: bool, warn: bool) -> Self {
        if warn {
            Self::Warn
        } else if active {
            Self::Active
        } else {
            Self::Idle
        }
    }
}

/// Maps a [`SyncStatusDto`] to `(active, warn)` tray icon indicator flags.
pub fn tray_icon_state_for_sync(status: &SyncStatusDto) -> (bool, bool) {
    match status.state {
        SyncStateKind::Connected => (true, false),
        SyncStateKind::AuthError | SyncStateKind::Reconnecting => (false, true),
        SyncStateKind::Connecting | SyncStateKind::Disabled => (false, false),
    }
}

/// Formats a concise human-readable tray tooltip reflecting current sync state.
pub fn format_tray_tooltip(status: &SyncStatusDto) -> String {
    let base = match status.state {
        SyncStateKind::Connected => match status.mode {
            SyncMode::LanP2p => {
                if status.connected_peers == 1 {
                    "Palex - LAN P2P (1 peer)".to_string()
                } else {
                    format!("Palex - LAN P2P ({} peers)", status.connected_peers)
                }
            }
            SyncMode::Relay => "Palex - Relay Synced".to_string(),
        },
        SyncStateKind::Connecting => match status.mode {
            SyncMode::LanP2p => "Palex - LAN P2P Listening".to_string(),
            SyncMode::Relay => "Palex - Connecting...".to_string(),
        },
        SyncStateKind::Reconnecting => "Palex - Sync Reconnecting".to_string(),
        SyncStateKind::AuthError => "Palex - Sync Auth Error".to_string(),
        SyncStateKind::Disabled => "Palex - Local Ready".to_string(),
    };
    if status.auto_replace_paused && status.state == SyncStateKind::Connected {
        format!("{base} (Auto-Replace Paused)")
    } else {
        base
    }
}

/// Resolves whether a [`ThemeMode`] should render dark given the OS dark preference.
pub fn resolve_theme_is_dark(theme: ThemeMode, system_dark: bool) -> bool {
    match theme {
        ThemeMode::Dark => true,
        ThemeMode::Light => false,
        ThemeMode::System => system_dark,
    }
}

/// Computes the physical `(x, y)` top-left anchor for the tray popover within a monitor work area.
///
/// Places the popover above the click when the tray sits in the bottom half of the work area
/// (typical Windows taskbar) and below the click when it sits in the top half (typical macOS
/// menu bar), clamping cleanly inside `work_area` with a DPI-scaled margin.
#[allow(clippy::too_many_arguments)]
pub fn compute_tray_popup_position(
    click_x: f64,
    click_y: f64,
    work_x: i32,
    work_y: i32,
    work_w: u32,
    work_h: u32,
    scale: f64,
) -> (i32, i32) {
    let effective_scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let margin = (TRAY_ANCHOR_MARGIN_LOGICAL * effective_scale).round() as i32;
    let pop_w = (TRAY_POPUP_WIDTH * effective_scale).round() as i32;
    let pop_h = (TRAY_POPUP_HEIGHT * effective_scale).round() as i32;

    let min_x = work_x + margin;
    let max_x = (work_x + work_w as i32 - pop_w - margin).max(min_x);
    let desired_x = click_x.round() as i32 - pop_w / 2;
    let x = desired_x.clamp(min_x, max_x);

    let min_y = work_y + margin;
    let max_y = (work_y + work_h as i32 - pop_h - margin).max(min_y);
    let mid_y = work_y + (work_h as i32) / 2;
    let desired_y = if (click_y.round() as i32) >= mid_y {
        max_y.min(click_y.round() as i32 - pop_h - margin)
    } else {
        min_y.max(click_y.round() as i32 + margin)
    };
    let y = desired_y.clamp(min_y, max_y);

    (x, y)
}

static LAST_VISUAL_STATE: AtomicU8 = AtomicU8::new(0);
static LAST_TRAY_TOOLTIP: Mutex<Option<String>> = Mutex::new(None);
static TRAY_POPUP_RECLAIM_GEN: AtomicU64 = AtomicU64::new(0);

fn load_tray_icon(state: TrayVisualState) -> Option<Image<'static>> {
    let bytes = match state {
        TrayVisualState::Warn => TRAY_COLOR_WARN,
        TrayVisualState::Active => TRAY_COLOR_ACTIVE,
        TrayVisualState::Idle => TRAY_COLOR_IDLE,
    };
    Image::from_bytes(bytes).ok()
}

fn apply_tray_icon(tray: &tauri::tray::TrayIcon, state: TrayVisualState, force: bool) {
    let encoded = state as u8;
    let prev = LAST_VISUAL_STATE.swap(encoded, Ordering::AcqRel);
    if !force && prev == encoded {
        return;
    }
    if let Some(icon) = load_tray_icon(state) {
        #[cfg(target_os = "macos")]
        {
            let _ = tray.set_icon_with_as_template(Some(icon), false);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = tray.set_icon(Some(icon));
        }
    }
}

/// Registers the Palex system tray icon with custom popover behavior (no native OS menu).
pub fn setup_tray(app: &AppHandle) -> tauri::Result<()> {
    let initial_status = app
        .try_state::<Arc<DesktopState>>()
        .map(|state| state.get_sync_status())
        .unwrap_or_default();
    let (active, warn) = tray_icon_state_for_sync(&initial_status);
    let initial_visual = TrayVisualState::from_flags(active, warn);
    let tooltip = format_tray_tooltip(&initial_status);

    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip(&tooltip)
        .show_menu_on_left_click(false)
        .on_tray_icon_event(|tray, event| match event {
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } => {
                hide_tray_popup(tray.app_handle());
                toggle_palette_window(tray.app_handle());
            }
            TrayIconEvent::Click {
                button: MouseButton::Right,
                button_state: MouseButtonState::Up,
                position,
                ..
            } => {
                // Spawn off the main event-loop callback so lazy WebView2 creation on Windows
                // cannot deadlock the STA message pump.
                let app_handle = tray.app_handle().clone();
                tauri::async_runtime::spawn_blocking(move || {
                    toggle_tray_popup(&app_handle, position);
                });
            }
            _ => {}
        });

    if let Some(icon) = load_tray_icon(initial_visual) {
        builder = builder.icon(icon);
        #[cfg(target_os = "macos")]
        {
            builder = builder.icon_as_template(false);
        }
        LAST_VISUAL_STATE.store(initial_visual as u8, Ordering::Release);
    } else if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }

    builder.build(app)?;
    if let Ok(mut guard) = LAST_TRAY_TOOLTIP.lock() {
        *guard = Some(tooltip);
    }
    Ok(())
}

/// Updates the tray icon indicator dot and tooltip from the latest [`SyncStatusDto`].
pub fn update_tray_from_sync(app: &AppHandle, status: &SyncStatusDto) {
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };
    let (active, warn) = tray_icon_state_for_sync(status);
    let visual = TrayVisualState::from_flags(active, warn);
    apply_tray_icon(&tray, visual, false);
    let tooltip = format_tray_tooltip(status);
    let tooltip_changed = match LAST_TRAY_TOOLTIP.lock() {
        Ok(mut guard) => {
            if guard.as_deref() == Some(tooltip.as_str()) {
                false
            } else {
                *guard = Some(tooltip.clone());
                true
            }
        }
        Err(_) => true,
    };
    if tooltip_changed {
        let _ = tray.set_tooltip(Some(tooltip));
    }
}

/// Cancels any pending idle WebView reclamation timer for the custom tray popover.
pub fn cancel_tray_popup_reclaim() {
    TRAY_POPUP_RECLAIM_GEN.fetch_add(1, Ordering::AcqRel);
}

/// Schedules a single-shot idle reclamation task that destroys the hidden tray popover WebView
/// once the configured idle window elapses (zero background polling).
pub fn schedule_tray_popup_reclaim(app: &AppHandle) {
    let generation = TRAY_POPUP_RECLAIM_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    let Some(delay) = resolve_tray_idle_reclaim_delay(app) else {
        return;
    };
    let app_handle = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(delay).await;
        if TRAY_POPUP_RECLAIM_GEN.load(Ordering::Acquire) != generation {
            return;
        }
        if TRAY_POPUP_BUSY.load(Ordering::Acquire) {
            return;
        }
        if let Some(win) = app_handle.get_webview_window(TRAY_POPUP_LABEL)
            && !win.is_visible().unwrap_or(true)
        {
            let _ = win.destroy();
        }
    });
}

/// Re-evaluates the tray popover reclamation timer after user settings change.
pub fn reschedule_tray_popup_reclaim(app: &AppHandle) {
    if let Some(win) = app.get_webview_window(TRAY_POPUP_LABEL)
        && !win.is_visible().unwrap_or(false)
    {
        schedule_tray_popup_reclaim(app);
    } else {
        cancel_tray_popup_reclaim();
    }
}

/// Lazily creates the custom Warm Paper tray popover window so startup RAM stays minimal.
fn ensure_tray_popup(app: &AppHandle) -> tauri::Result<tauri::WebviewWindow> {
    if let Some(existing) = app.get_webview_window(TRAY_POPUP_LABEL) {
        return Ok(existing);
    }

    let (theme_param, locale_param) = app
        .try_state::<Arc<DesktopState>>()
        .and_then(|state| state.get_settings().ok())
        .map(|s| (s.theme.as_str(), s.locale.as_str()))
        .unwrap_or((ThemeMode::Light.as_str(), LocaleCode::En.as_str()));

    let url = format!("index.html?view=tray&theme={theme_param}&locale={locale_param}");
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
              root.dataset.view = 'tray';\
              root.lang = '{locale_param}';\
            }};\
            apply();\
            document.addEventListener('DOMContentLoaded', apply, {{ once: true }});\
        }})();"
    );

    let popup = WebviewWindowBuilder::new(app, TRAY_POPUP_LABEL, WebviewUrl::App(url.into()))
        .title("Palex Tray")
        .inner_size(TRAY_POPUP_WIDTH, TRAY_POPUP_HEIGHT)
        .resizable(false)
        .decorations(false)
        .transparent(true)
        .shadow(true)
        .always_on_top(true)
        .skip_taskbar(true)
        .visible(false)
        .initialization_script(&init_script)
        .build()?;

    let handle = app.clone();
    popup.on_window_event(move |event| match event {
        WindowEvent::Focused(false) => {
            if let Some(win) = handle.get_webview_window(TRAY_POPUP_LABEL) {
                let _ = win.hide();
                schedule_tray_popup_reclaim(&handle);
            }
        }
        WindowEvent::CloseRequested { api, .. } => {
            api.prevent_close();
            if let Some(win) = handle.get_webview_window(TRAY_POPUP_LABEL) {
                let _ = win.hide();
                schedule_tray_popup_reclaim(&handle);
            }
        }
        _ => {}
    });

    Ok(popup)
}

static TRAY_POPUP_BUSY: AtomicBool = AtomicBool::new(false);

struct TrayBusyGuard(&'static AtomicBool);

impl TrayBusyGuard {
    fn try_acquire(flag: &'static AtomicBool) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self(flag))
    }
}

impl Drop for TrayBusyGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Toggles the custom Warm Paper tray popover anchored cleanly near `click_pos`.
pub fn toggle_tray_popup(app: &AppHandle, click_pos: PhysicalPosition<f64>) {
    let Some(_guard) = TrayBusyGuard::try_acquire(&TRAY_POPUP_BUSY) else {
        return;
    };
    cancel_tray_popup_reclaim();
    let Ok(popup) = ensure_tray_popup(app) else {
        return;
    };
    if popup.is_visible().unwrap_or(false) {
        let _ = popup.hide();
        schedule_tray_popup_reclaim(app);
        return;
    }

    let monitor = app
        .available_monitors()
        .ok()
        .and_then(|list| {
            list.into_iter().find(|m| {
                let pos = m.position();
                let size = m.size();
                click_pos.x >= pos.x as f64
                    && click_pos.x <= (pos.x + size.width as i32) as f64
                    && click_pos.y >= pos.y as f64
                    && click_pos.y <= (pos.y + size.height as i32) as f64
            })
        })
        .or_else(|| popup.current_monitor().ok().flatten())
        .or_else(|| app.primary_monitor().ok().flatten());

    if let Some(mon) = monitor {
        let scale = mon.scale_factor();
        let work = mon.work_area();
        let (x, y) = compute_tray_popup_position(
            click_pos.x,
            click_pos.y,
            work.position.x,
            work.position.y,
            work.size.width,
            work.size.height,
            scale,
        );
        let _ = popup.set_position(PhysicalPosition::new(x, y));
    }

    let _ = app.emit_to(TRAY_POPUP_LABEL, EVENT_TRAY_OPENED, ());
    let _ = popup.unminimize();
    let _ = popup.show();
    let _ = popup.set_focus();
}

/// Hides the custom tray popover window if it exists and arms idle WebView reclamation.
pub fn hide_tray_popup(app: &AppHandle) {
    if let Some(win) = app.get_webview_window(TRAY_POPUP_LABEL) {
        let was_visible = win.is_visible().unwrap_or(false);
        let _ = win.hide();
        if was_visible {
            schedule_tray_popup_reclaim(app);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_popup_anchors_above_windows_bottom_right_taskbar() {
        // 1920x1080 display at 1.0x with bottom 40px taskbar -> work_area height 1040.
        let (x, y) = compute_tray_popup_position(1850.0, 1060.0, 0, 0, 1920, 1040, 1.0);
        // Right-clamped: 1920 - 312 - 10 = 1598
        assert_eq!(x, 1598);
        // Anchored above click and clamped inside work_area: 1040 - 496 - 10 = 534
        assert_eq!(y, 534);
    }

    #[test]
    fn tray_popup_anchors_below_macos_top_right_menubar_retina() {
        // 1440x900 logical @2x -> 2880x1800 physical, top menu bar 50px -> work_y=50, work_h=1750.
        let (x, y) = compute_tray_popup_position(2680.0, 24.0, 0, 50, 2880, 1750, 2.0);
        // pop_w = 624, margin = 20 -> max_x = 2880 - 624 - 20 = 2236
        assert_eq!(x, 2236);
        // Below top bar, clamped to min_y = 50 + 20 = 70
        assert_eq!(y, 70);
    }

    #[test]
    fn tray_popup_clamps_near_left_edge() {
        let (x, y) = compute_tray_popup_position(40.0, 20.0, 0, 25, 1280, 775, 1.0);
        assert_eq!(x, 10);
        assert_eq!(y, 35);
    }

    #[test]
    fn sync_status_maps_to_expected_tray_icon_state_and_tooltip() {
        let idle = SyncStatusDto::default();
        assert_eq!(tray_icon_state_for_sync(&idle), (false, false));
        assert_eq!(format_tray_tooltip(&idle), "Palex - Local Ready");

        let relay_ok = SyncStatusDto {
            mode: SyncMode::Relay,
            state: SyncStateKind::Connected,
            ..SyncStatusDto::default()
        };
        assert_eq!(tray_icon_state_for_sync(&relay_ok), (true, false));
        assert_eq!(format_tray_tooltip(&relay_ok), "Palex - Relay Synced");

        let lan_ok = SyncStatusDto {
            mode: SyncMode::LanP2p,
            state: SyncStateKind::Connected,
            connected_peers: 2,
            ..SyncStatusDto::default()
        };
        assert_eq!(tray_icon_state_for_sync(&lan_ok), (true, false));
        assert_eq!(format_tray_tooltip(&lan_ok), "Palex - LAN P2P (2 peers)");

        let auth_err = SyncStatusDto {
            mode: SyncMode::Relay,
            state: SyncStateKind::AuthError,
            ..SyncStatusDto::default()
        };
        assert_eq!(tray_icon_state_for_sync(&auth_err), (false, true));
        assert_eq!(format_tray_tooltip(&auth_err), "Palex - Sync Auth Error");
    }

    #[test]
    fn resolves_theme_dark_mode_deterministically() {
        assert!(!resolve_theme_is_dark(ThemeMode::Light, true));
        assert!(resolve_theme_is_dark(ThemeMode::Dark, false));
        assert!(resolve_theme_is_dark(ThemeMode::System, true));
        assert!(!resolve_theme_is_dark(ThemeMode::System, false));
    }

    #[test]
    fn tray_visual_state_prioritizes_warn_over_active_and_idle() {
        assert_eq!(
            TrayVisualState::from_flags(false, false),
            TrayVisualState::Idle
        );
        assert_eq!(
            TrayVisualState::from_flags(true, false),
            TrayVisualState::Active
        );
        assert_eq!(
            TrayVisualState::from_flags(false, true),
            TrayVisualState::Warn
        );
        assert_eq!(
            TrayVisualState::from_flags(true, true),
            TrayVisualState::Warn
        );
    }

    #[test]
    fn embedded_tray_icon_variants_decode_as_valid_rgba_images() {
        for state in [
            TrayVisualState::Idle,
            TrayVisualState::Active,
            TrayVisualState::Warn,
        ] {
            assert!(load_tray_icon(state).is_some());
        }
    }

    #[test]
    fn tray_busy_guard_prevents_concurrent_toggle_races() {
        static TEST_TRAY_FLAG: AtomicBool = AtomicBool::new(false);

        let guard = TrayBusyGuard::try_acquire(&TEST_TRAY_FLAG);
        assert!(guard.is_some());
        assert!(TrayBusyGuard::try_acquire(&TEST_TRAY_FLAG).is_none());

        drop(guard);
        assert!(TrayBusyGuard::try_acquire(&TEST_TRAY_FLAG).is_some());
    }
}
