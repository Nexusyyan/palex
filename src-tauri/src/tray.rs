//! Custom cross-platform system tray icon state machine and Warm Paper popover window.
//!
//! Mirrors Bypax's custom tray architecture while adhering to Palex's low-memory budget:
//! - Left-click on the tray icon hides any open popover and toggles the Command Palette.
//! - Right-click toggles a custom frameless Warm Paper popover anchored cleanly to the
//!   taskbar / menu bar within monitor work-area bounds, hiding automatically on blur or Esc.
//! - Dynamically updates the 9-variant tray icon (macOS template + light/dark taskbar x
//!   idle/active/warn) and tooltip whenever cross-device sync state changes.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use tauri::image::Image;
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, WebviewUrl, WebviewWindowBuilder, WindowEvent,
};

#[cfg(target_os = "macos")]
use tauri::tray::TrayIcon;

use crate::commands::{EVENT_TRAY_OPENED, toggle_palette_window};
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
pub const TRAY_POPUP_HEIGHT: f64 = 456.0;

const TRAY_ANCHOR_MARGIN_LOGICAL: f64 = 10.0;

#[cfg(target_os = "macos")]
const TRAY_TEMPLATE_IDLE: &[u8] = include_bytes!("../icons/tray-template.png");

#[cfg(not(target_os = "macos"))]
const TRAY_LIGHT_IDLE: &[u8] = include_bytes!("../icons/tray-light.png");
const TRAY_LIGHT_ACTIVE: &[u8] = include_bytes!("../icons/tray-light-active.png");
const TRAY_LIGHT_WARN: &[u8] = include_bytes!("../icons/tray-light-warn.png");

#[cfg(not(target_os = "macos"))]
const TRAY_DARK_IDLE: &[u8] = include_bytes!("../icons/tray-dark.png");
const TRAY_DARK_ACTIVE: &[u8] = include_bytes!("../icons/tray-dark-active.png");
const TRAY_DARK_WARN: &[u8] = include_bytes!("../icons/tray-dark-warn.png");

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
    match status.state {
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

#[cfg(target_os = "windows")]
fn read_personalize_dword(value_name: &str) -> Option<u32> {
    use std::ptr;

    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, REG_DWORD, RegCloseKey, RegOpenKeyExW,
        RegQueryValueExW,
    };

    let subkey: Vec<u16> =
        "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize\0"
            .encode_utf16()
            .collect();
    let val_name: Vec<u16> = value_name
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    let mut hkey: HKEY = ptr::null_mut();
    // SAFETY: `subkey` is NUL-terminated UTF-16 and `hkey` receives the opened handle.
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            KEY_QUERY_VALUE,
            &mut hkey,
        )
    };
    if status != ERROR_SUCCESS || hkey.is_null() {
        return None;
    }

    let mut data: u32 = 1;
    let mut data_len = std::mem::size_of::<u32>() as u32;
    let mut reg_type: u32 = 0;
    // SAFETY: `hkey` is live, `val_name` is NUL-terminated UTF-16, and `data` has size 4 bytes.
    let query_status = unsafe {
        RegQueryValueExW(
            hkey,
            val_name.as_ptr(),
            ptr::null(),
            &mut reg_type,
            (&mut data as *mut u32).cast::<u8>(),
            &mut data_len,
        )
    };
    // SAFETY: Closes the handle opened above once.
    unsafe {
        let _ = RegCloseKey(hkey);
    }

    if query_status == ERROR_SUCCESS && reg_type == REG_DWORD {
        Some(data)
    } else {
        None
    }
}

#[cfg(target_os = "windows")]
fn is_system_taskbar_dark() -> bool {
    read_personalize_dword("SystemUsesLightTheme")
        .map(|val| val == 0)
        .unwrap_or(true)
}

#[cfg(target_os = "windows")]
fn start_windows_taskbar_theme_watcher(app: AppHandle) {
    use std::ptr;

    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_NOTIFY, KEY_QUERY_VALUE, REG_NOTIFY_CHANGE_LAST_SET,
        RegCloseKey, RegNotifyChangeKeyValue, RegOpenKeyExW,
    };

    let _ = std::thread::Builder::new()
        .name("palex-win-theme-watcher".to_string())
        .spawn(move || {
            let subkey: Vec<u16> =
                "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize\0"
                    .encode_utf16()
                    .collect();
            let mut hkey: HKEY = ptr::null_mut();
            // SAFETY: `subkey` is NUL-terminated UTF-16 and `hkey` receives the opened handle.
            let open_status = unsafe {
                RegOpenKeyExW(
                    HKEY_CURRENT_USER,
                    subkey.as_ptr(),
                    0,
                    KEY_NOTIFY | KEY_QUERY_VALUE,
                    &mut hkey,
                )
            };
            if open_status != ERROR_SUCCESS || hkey.is_null() {
                return;
            }

            loop {
                // SAFETY: Blocks in the Windows kernel with zero polling until a value in
                // `Themes\Personalize` changes (or the key handle becomes invalid).
                let wait_status = unsafe {
                    RegNotifyChangeKeyValue(
                        hkey,
                        0,
                        REG_NOTIFY_CHANGE_LAST_SET,
                        ptr::null_mut(),
                        0,
                    )
                };
                if wait_status != ERROR_SUCCESS {
                    break;
                }
                let Some(tray) = app.tray_by_id(TRAY_ID) else {
                    break;
                };
                let status = app
                    .try_state::<Arc<DesktopState>>()
                    .map(|state| state.get_sync_status())
                    .unwrap_or_default();
                let (active, warn) = tray_icon_state_for_sync(&status);
                apply_non_macos_tray_icon(&tray, TrayVisualState::from_flags(active, warn), false);
            }

            // SAFETY: Closes the registry handle opened above once.
            unsafe {
                let _ = RegCloseKey(hkey);
            }
        });
}

#[cfg(target_os = "macos")]
mod macos_tray {
    use super::{
        AtomicU8, Image, Ordering, TRAY_DARK_ACTIVE, TRAY_DARK_WARN, TRAY_LIGHT_ACTIVE,
        TRAY_LIGHT_WARN, TRAY_TEMPLATE_IDLE, TrayIcon, TrayVisualState,
    };

    use block2::RcBlock;
    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::Bool;
    use objc2::{AllocAnyThread, MainThreadOnly, define_class, msg_send};
    use objc2_app_kit::{
        NSAppearance, NSAppearanceName, NSAppearanceNameAqua, NSAppearanceNameDarkAqua,
        NSAppearanceNameVibrantDark, NSAppearanceNameVibrantLight, NSCellImagePosition,
        NSCompositingOperation, NSImage, NSView,
    };
    use objc2_foundation::{MainThreadMarker, NSArray, NSData, NSPoint, NSRect, NSSize};

    const TRAY_ICON_POINTS: f64 = 18.0;

    static LAST_VISUAL_STATE: AtomicU8 = AtomicU8::new(0);

    define_class!(
        #[unsafe(super(NSView))]
        #[thread_kind = MainThreadOnly]
        #[name = "PalexTrayAppearanceObserver"]
        #[ivars = ()]
        struct PalexTrayAppearanceObserver;

        impl PalexTrayAppearanceObserver {
            #[unsafe(method(hitTest:))]
            fn hit_test(&self, _point: NSPoint) -> *mut NSView {
                std::ptr::null_mut()
            }

            #[unsafe(method(viewDidMoveToWindow))]
            fn view_did_move_to_window(&self) {
                autoreleasepool(|_| {
                    // SAFETY: Superclass `NSView` implements `viewDidMoveToWindow` and `superview`.
                    unsafe {
                        let _: () = msg_send![super(self), viewDidMoveToWindow];
                        if let Some(superview) = self.superview() {
                            superview.setNeedsDisplay(true);
                        }
                    }
                });
            }

            #[unsafe(method(viewDidChangeEffectiveAppearance))]
            fn view_did_change_effective_appearance(&self) {
                autoreleasepool(|_| {
                    // SAFETY: Superclass `NSView` implements `viewDidChangeEffectiveAppearance` and `superview`.
                    unsafe {
                        let _: () = msg_send![super(self), viewDidChangeEffectiveAppearance];
                        if let Some(superview) = self.superview() {
                            superview.setNeedsDisplay(true);
                        }
                    }
                });
            }
        }
    );

    /// Returns whether an AppKit [`NSAppearance`] represents a dark menu bar surface.
    ///
    /// Inspects the live menu-bar appearance (including `VibrantDark` on Light-Mode desktops
    /// with a dark wallpaper) instead of the global `AppleInterfaceStyle` user default.
    pub(super) fn is_appearance_dark(appearance: &NSAppearance) -> bool {
        autoreleasepool(|_| {
            // SAFETY: Static `NSAppearanceName` extern constants are valid on macOS 10.14+.
            let (vibrant_dark, dark_aqua, vibrant_light, aqua) = unsafe {
                (
                    NSAppearanceNameVibrantDark,
                    NSAppearanceNameDarkAqua,
                    NSAppearanceNameVibrantLight,
                    NSAppearanceNameAqua,
                )
            };
            let candidates =
                NSArray::from_slice(&[vibrant_dark, dark_aqua, vibrant_light, aqua]);
            match appearance.bestMatchFromAppearancesWithNames(&candidates) {
                Some(matched) => {
                    let matched_ref: &NSAppearanceName = &matched;
                    matched_ref == vibrant_dark || matched_ref == dark_aqua
                }
                None => true,
            }
        })
    }

    /// Builds a dynamic non-template `NSImage` that selects the light or dark status-badge
    /// variant on every draw pass from `NSAppearance::currentDrawingAppearance()`.
    pub(super) fn build_adaptive_status_image(
        dark_png: &'static [u8],
        light_png: &'static [u8],
    ) -> Option<Retained<NSImage>> {
        autoreleasepool(|_| {
            let dark_data = NSData::with_bytes(dark_png);
            let light_data = NSData::with_bytes(light_png);
            let dark_img = NSImage::initWithData(NSImage::alloc(), &dark_data)?;
            let light_img = NSImage::initWithData(NSImage::alloc(), &light_data)?;
            let size = NSSize::new(TRAY_ICON_POINTS, TRAY_ICON_POINTS);
            let handler = RcBlock::new(move |dst_rect: NSRect| -> Bool {
                autoreleasepool(|_| {
                    let appearance = NSAppearance::currentDrawingAppearance();
                    let chosen = if is_appearance_dark(&appearance) {
                        &dark_img
                    } else {
                        &light_img
                    };
                    chosen.drawInRect_fromRect_operation_fraction(
                        dst_rect,
                        NSRect::ZERO,
                        NSCompositingOperation::SourceOver,
                        1.0,
                    );
                });
                Bool::YES
            });
            let adaptive = NSImage::imageWithSize_flipped_drawingHandler(size, false, &handler);
            adaptive.setTemplate(false);
            Some(adaptive)
        })
    }

    /// Attaches a zero-size non-hit-testing observer view to the status bar button so menu-bar
    /// wallpaper, Space, display, or system-theme transitions immediately invalidate the icon.
    pub(super) fn install_appearance_observer(tray: &TrayIcon) {
        let _ = tray.with_inner_tray_icon(|inner| {
            autoreleasepool(|_| {
                let Some(mtm) = MainThreadMarker::new() else {
                    return;
                };
                let Some(status_item) = inner.ns_status_item() else {
                    return;
                };
                let Some(button) = status_item.button(mtm) else {
                    return;
                };
                // SAFETY: `PalexTrayAppearanceObserver` subclasses `NSView` on the main thread.
                let observer: Retained<PalexTrayAppearanceObserver> = unsafe {
                    let allocated = mtm.alloc::<PalexTrayAppearanceObserver>().set_ivars(());
                    msg_send![super(allocated), initWithFrame: NSRect::ZERO]
                };
                button.addSubview(&observer);
            });
        });
    }

    pub(super) fn record_initial_idle_state() {
        LAST_VISUAL_STATE.store(TrayVisualState::Idle as u8, Ordering::Release);
    }

    pub(super) fn apply_tray_visual_state(
        tray: &TrayIcon,
        state: TrayVisualState,
        force: bool,
    ) {
        let encoded = state as u8;
        let prev = LAST_VISUAL_STATE.swap(encoded, Ordering::AcqRel);
        if !force && prev == encoded {
            return;
        }
        match state {
            TrayVisualState::Idle => {
                if let Ok(idle) = Image::from_bytes(TRAY_TEMPLATE_IDLE) {
                    let _ = tray.set_icon_with_as_template(Some(idle), true);
                }
            }
            TrayVisualState::Active | TrayVisualState::Warn => {
                let (dark_png, light_png) = match state {
                    TrayVisualState::Warn => (TRAY_DARK_WARN, TRAY_LIGHT_WARN),
                    _ => (TRAY_DARK_ACTIVE, TRAY_LIGHT_ACTIVE),
                };
                let _ = tray.with_inner_tray_icon(move |inner| {
                    autoreleasepool(|_| {
                        let Some(mtm) = MainThreadMarker::new() else {
                            return;
                        };
                        let Some(status_item) = inner.ns_status_item() else {
                            return;
                        };
                        let Some(button) = status_item.button(mtm) else {
                            return;
                        };
                        if let Some(adaptive) = build_adaptive_status_image(dark_png, light_png) {
                            button.setImage(Some(&adaptive));
                            button.setImagePosition(NSCellImagePosition::ImageLeft);
                            NSView::setNeedsDisplay(&button, true);
                        }
                    });
                });
            }
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn is_system_taskbar_dark() -> bool {
    true
}

/// Encodes `(dark_bar, state)` into a non-zero cache key for taskbar icon deduplication.
pub fn encode_bar_icon_key(dark_bar: bool, state: TrayVisualState) -> u8 {
    ((dark_bar as u8) << 2) | (state as u8)
}

#[cfg(not(target_os = "macos"))]
static LAST_NON_MACOS_ICON_KEY: AtomicU8 = AtomicU8::new(0);

#[cfg(not(target_os = "macos"))]
fn load_tray_icon_for_bar(dark_bar: bool, state: TrayVisualState) -> Option<Image<'static>> {
    let bytes = match (dark_bar, state) {
        (true, TrayVisualState::Warn) => TRAY_DARK_WARN,
        (true, TrayVisualState::Active) => TRAY_DARK_ACTIVE,
        (true, TrayVisualState::Idle) => TRAY_DARK_IDLE,
        (false, TrayVisualState::Warn) => TRAY_LIGHT_WARN,
        (false, TrayVisualState::Active) => TRAY_LIGHT_ACTIVE,
        (false, TrayVisualState::Idle) => TRAY_LIGHT_IDLE,
    };
    Image::from_bytes(bytes).ok()
}

#[cfg(not(target_os = "macos"))]
fn apply_non_macos_tray_icon(
    tray: &tauri::tray::TrayIcon,
    state: TrayVisualState,
    force: bool,
) {
    let dark_bar = is_system_taskbar_dark();
    let key = encode_bar_icon_key(dark_bar, state);
    let prev = LAST_NON_MACOS_ICON_KEY.swap(key, Ordering::AcqRel);
    if !force && prev == key {
        return;
    }
    if let Some(icon) = load_tray_icon_for_bar(dark_bar, state) {
        let _ = tray.set_icon(Some(icon));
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

    #[cfg(target_os = "macos")]
    {
        if let Ok(idle_icon) = Image::from_bytes(TRAY_TEMPLATE_IDLE) {
            builder = builder.icon(idle_icon).icon_as_template(true);
        } else if let Some(icon) = app.default_window_icon().cloned() {
            builder = builder.icon(icon);
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        let dark_bar = is_system_taskbar_dark();
        if let Some(icon) = load_tray_icon_for_bar(dark_bar, initial_visual) {
            builder = builder.icon(icon);
            LAST_NON_MACOS_ICON_KEY.store(
                encode_bar_icon_key(dark_bar, initial_visual),
                Ordering::Release,
            );
        } else if let Some(icon) = app.default_window_icon().cloned() {
            builder = builder.icon(icon);
        }
    }

    let tray = builder.build(app)?;

    #[cfg(target_os = "macos")]
    {
        macos_tray::install_appearance_observer(&tray);
        if initial_visual == TrayVisualState::Idle {
            macos_tray::record_initial_idle_state();
        } else {
            macos_tray::apply_tray_visual_state(&tray, initial_visual, true);
        }
    }
    #[cfg(target_os = "windows")]
    {
        let _ = &tray;
        start_windows_taskbar_theme_watcher(app.clone());
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = (&tray, initial_visual);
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
    #[cfg(target_os = "macos")]
    {
        macos_tray::apply_tray_visual_state(&tray, visual, false);
    }
    #[cfg(not(target_os = "macos"))]
    {
        apply_non_macos_tray_icon(&tray, visual, false);
    }
    let tooltip = format_tray_tooltip(status);
    let _ = tray.set_tooltip(Some(tooltip));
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
            }
        }
        WindowEvent::CloseRequested { api, .. } => {
            api.prevent_close();
            if let Some(win) = handle.get_webview_window(TRAY_POPUP_LABEL) {
                let _ = win.hide();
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
    let Ok(popup) = ensure_tray_popup(app) else {
        return;
    };
    if popup.is_visible().unwrap_or(false) {
        let _ = popup.hide();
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

    let _ = app.emit(EVENT_TRAY_OPENED, ());
    let _ = popup.unminimize();
    let _ = popup.show();
    let _ = popup.set_focus();
}

/// Hides the custom tray popover window if it exists.
pub fn hide_tray_popup(app: &AppHandle) {
    if let Some(win) = app.get_webview_window(TRAY_POPUP_LABEL) {
        let _ = win.hide();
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
        // Anchored above click and clamped inside work_area: 1040 - 456 - 10 = 574
        assert_eq!(y, 574);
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
    fn bar_icon_keys_are_unique_and_non_zero_across_all_bar_and_state_pairs() {
        let mut keys = std::collections::BTreeSet::new();
        for dark_bar in [false, true] {
            for state in [
                TrayVisualState::Idle,
                TrayVisualState::Active,
                TrayVisualState::Warn,
            ] {
                let key = encode_bar_icon_key(dark_bar, state);
                assert_ne!(key, 0);
                assert!(keys.insert(key), "duplicate bar icon key {key}");
            }
        }
        assert_eq!(keys.len(), 6);
    }

    #[test]
    fn embedded_tray_icon_variants_decode_as_valid_rgba_images() {
        assert!(Image::from_bytes(TRAY_LIGHT_ACTIVE).is_ok());
        assert!(Image::from_bytes(TRAY_LIGHT_WARN).is_ok());
        assert!(Image::from_bytes(TRAY_DARK_ACTIVE).is_ok());
        assert!(Image::from_bytes(TRAY_DARK_WARN).is_ok());
        #[cfg(target_os = "macos")]
        {
            assert!(Image::from_bytes(TRAY_TEMPLATE_IDLE).is_ok());
        }
        #[cfg(not(target_os = "macos"))]
        {
            for dark_bar in [false, true] {
                for state in [
                    TrayVisualState::Idle,
                    TrayVisualState::Active,
                    TrayVisualState::Warn,
                ] {
                    assert!(load_tray_icon_for_bar(dark_bar, state).is_some());
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_appearance_classifier_tracks_vibrant_and_aqua_surfaces() {
        use objc2_app_kit::{
            NSAppearance, NSAppearanceNameAqua, NSAppearanceNameDarkAqua,
            NSAppearanceNameVibrantDark, NSAppearanceNameVibrantLight,
        };

        // SAFETY: Static AppKit appearance name constants are valid on macOS 10.14+.
        let (vibrant_dark, dark_aqua, vibrant_light, aqua) = unsafe {
            (
                NSAppearanceNameVibrantDark,
                NSAppearanceNameDarkAqua,
                NSAppearanceNameVibrantLight,
                NSAppearanceNameAqua,
            )
        };

        let vd = NSAppearance::appearanceNamed(vibrant_dark).expect("VibrantDark");
        let da = NSAppearance::appearanceNamed(dark_aqua).expect("DarkAqua");
        let vl = NSAppearance::appearanceNamed(vibrant_light).expect("VibrantLight");
        let aq = NSAppearance::appearanceNamed(aqua).expect("Aqua");

        assert!(macos_tray::is_appearance_dark(&vd));
        assert!(macos_tray::is_appearance_dark(&da));
        assert!(!macos_tray::is_appearance_dark(&vl));
        assert!(!macos_tray::is_appearance_dark(&aq));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_adaptive_status_images_build_at_18pt_non_template() {
        let active =
            macos_tray::build_adaptive_status_image(TRAY_DARK_ACTIVE, TRAY_LIGHT_ACTIVE)
                .expect("adaptive active image");
        assert!(!active.isTemplate());
        assert!((active.size().width - 18.0).abs() < f64::EPSILON);
        assert!((active.size().height - 18.0).abs() < f64::EPSILON);

        let warn = macos_tray::build_adaptive_status_image(TRAY_DARK_WARN, TRAY_LIGHT_WARN)
            .expect("adaptive warn image");
        assert!(!warn.isTemplate());
        assert!((warn.size().width - 18.0).abs() < f64::EPSILON);
        assert!((warn.size().height - 18.0).abs() < f64::EPSILON);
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
