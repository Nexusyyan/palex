//! Palex Tauri v2 desktop host library wiring `palex-core`, `palex-clipboard`, `palex-sync`, and the React UI.

pub mod ai_core;
pub mod autostart;
pub mod cli;
pub mod commands;
pub mod file_transfer;
pub mod logging;
#[cfg(feature = "mcp")]
pub mod mcp;
pub mod profile;
pub mod provider_hub;
pub mod settings;
pub mod single_instance;
pub mod state;
pub mod sync_manager;
pub mod token_store;
pub mod tray;
pub mod updater;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;

use palex_clipboard::{
    ClipboardConfig, ClipboardService, ClipboardWatcher, DEFAULT_POLL_INTERVAL, PrivacyPolicy,
};
use palex_core::{FrecencyStore, IconCache, IconCacheConfig, LauncherEngine};
use palex_plugin_api::{SearchPatchEvent, TaskStreamEvent};
use serde::Deserialize;
use tauri::{AppHandle, Emitter, Manager, RunEvent};
use tauri_plugin_global_shortcut::ShortcutState;

use crate::commands::{
    EVENT_SEARCH_PATCH, EVENT_SETTINGS_UPDATED, EVENT_TASK_STREAM, PALETTE_WINDOW_LABEL,
    register_global_hotkey, toggle_palette_window,
};
use crate::file_transfer::FileTransferDto;
use crate::settings::{AppSettings, load_settings_checked, save_settings};
use crate::state::DesktopState;
use crate::sync_manager::{DesktopEventSink, SyncStatusDto};
use crate::token_store::create_desktop_token_store;
use crate::updater::UpdateStatusDto;

struct TauriEventSink {
    app: AppHandle,
}

impl DesktopEventSink for TauriEventSink {
    fn emit_clipboard_updated(&self) {
        commands::emit_clipboard_updated(&self.app);
    }

    fn emit_settings_updated(&self, settings: &AppSettings) {
        let _ = self.app.emit(EVENT_SETTINGS_UPDATED, settings);
    }

    fn emit_sync_status(&self, status: &SyncStatusDto) {
        commands::emit_sync_status(&self.app, status);
    }

    fn emit_search_patch(&self, patch: &SearchPatchEvent) {
        commands::emit_to_visible_palette(&self.app, EVENT_SEARCH_PATCH, patch);
    }

    fn emit_task_stream(&self, event: &TaskStreamEvent) {
        commands::emit_to_visible_palette(&self.app, EVENT_TASK_STREAM, event);
    }

    fn emit_update_status(&self, status: &UpdateStatusDto) {
        commands::emit_update_status(&self.app, status);
    }

    fn emit_transfer_updated(&self, transfer: &FileTransferDto) {
        commands::emit_transfer_updated(&self.app, transfer);
    }

    fn emit_pending_send_files(&self, paths: &[String]) {
        commands::emit_pending_send_files(&self.app, paths);
    }
}

#[derive(Deserialize)]
struct PortableMarker {
    #[serde(default)]
    portable: bool,
}

/// Resolves portable data and cache directories (`<exe_dir>/palex-data` and
/// `<exe_dir>/palex-data/cache`) when `<exe_dir>/portable.json` exists and
/// parses as JSON with `{"portable": true}`.
pub fn resolve_portable_data_dir(exe_dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let marker_path = exe_dir.join("portable.json");
    let raw = fs::read_to_string(&marker_path).ok()?;
    let trimmed = raw.trim_start_matches('\u{feff}');
    let marker: PortableMarker = serde_json::from_str(trimmed).ok()?;
    if !marker.portable {
        return None;
    }
    let data_dir = exe_dir.join("palex-data");
    let cache_dir = data_dir.join("cache");
    Some((data_dir, cache_dir))
}

fn resolve_data_and_cache_dirs(
    app: &tauri::App,
    cli_profile: Option<&Path>,
) -> Result<(PathBuf, PathBuf, PathBuf, bool), String> {
    if let Some(explicit) = cli_profile.filter(|p| !p.as_os_str().is_empty()) {
        let data_dir = explicit.to_path_buf();
        let cache_dir = data_dir.join("cache");
        let log_dir = data_dir.join("logs");
        return Ok((data_dir, cache_dir, log_dir, true));
    }

    if let Some(env_dir) = profile::resolve_env_profile_override() {
        let cache_dir = env_dir.join("cache");
        let log_dir = env_dir.join("logs");
        return Ok((env_dir, cache_dir, log_dir, true));
    }

    if let Ok(exe_path) = std::env::current_exe()
        && let Some(exe_dir) = exe_path.parent()
        && let Some((data_dir, cache_dir)) = resolve_portable_data_dir(exe_dir)
    {
        let log_dir = data_dir.join("logs");
        return Ok((data_dir, cache_dir, log_dir, false));
    }

    let data_dir: PathBuf = app
        .path()
        .app_data_dir()
        .map_err(|err| format!("failed to resolve app data dir: {err}"))?;
    let cache_dir: PathBuf = app
        .path()
        .app_cache_dir()
        .unwrap_or_else(|_| data_dir.join("cache"));
    let log_dir = data_dir.join("logs");
    Ok((data_dir, cache_dir, log_dir, false))
}

/// Boots the Palex desktop runtime using environment/default profile resolution.
pub fn run() {
    run_with_profile(None, Vec::new());
}

/// Boots the Palex desktop runtime, IPC commands, system tray, hotkey, and background watcher
/// with an optional CLI `--profile <DIR>` isolation override and optional `--send` paths.
pub fn run_with_profile(cli_profile: Option<PathBuf>, send_paths: Vec<PathBuf>) {
    let initial_intent = if send_paths.is_empty() {
        single_instance::parse_current_launch_intent()
    } else {
        single_instance::LaunchIntent::SendFiles(send_paths)
    };
    let single_instance_guard = match single_instance::acquire_or_notify_with_profile(
        cli_profile.as_deref(),
        &initial_intent,
    ) {
        single_instance::SingleInstanceOutcome::Primary(guard) => Arc::new(guard),
        single_instance::SingleInstanceOutcome::SecondaryNotified => return,
    };
    let setup_single_instance = Arc::clone(&single_instance_guard);
    let setup_cli_profile = cli_profile.clone();

    let app = tauri::Builder::default()
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, _shortcut, event| {
                    if event.state() == ShortcutState::Pressed {
                        toggle_palette_window(app);
                    }
                })
                .build(),
        )
        .setup(move |app| {
            // Keep Palex as a menu-bar-first launcher on macOS without cluttering the Dock;
            // the Dock icon appears only while the secondary Settings window is open.
            #[cfg(target_os = "macos")]
            {
                app.set_activation_policy(tauri::ActivationPolicy::Accessory);
            }

            let (data_dir, cache_dir, log_dir, is_isolated_profile) =
                resolve_data_and_cache_dirs(app, setup_cli_profile.as_deref())?;

            fs::create_dir_all(&data_dir)?;
            fs::create_dir_all(&cache_dir)?;
            fs::create_dir_all(&log_dir)?;
            if let Some(log_guard) = logging::init_logging(&log_dir) {
                app.manage(log_guard);
            }
            // Allow resolved data and cache directories in Tauri's asset protocol scope so
            // Portable Mode (`portable.json`) and `PALEX_DATA_DIR` serve cached icons cleanly.
            let _ = app.asset_protocol_scope().allow_directory(&data_dir, true);
            let _ = app.asset_protocol_scope().allow_directory(&cache_dir, true);

            let settings_path = data_dir.join("settings.json");
            let settings_outcome = load_settings_checked(&settings_path);
            let loaded_settings = settings_outcome.settings;
            if settings_outcome.needs_initial_save {
                // Persist auto-generated stable deviceId and OS locale on first launch or Phase 1 upgrade.
                if let Err(err) = save_settings(&settings_path, &loaded_settings) {
                    eprintln!("[palex] warning: failed to save initial settings: {err}");
                }
            }

            let icon_cache = IconCache::new(IconCacheConfig::new(cache_dir.join("icons"))).ok();
            let frecency = FrecencyStore::load_or_default(data_dir.join("frecency.json"))
                .unwrap_or_else(|_| FrecencyStore::new_in_memory());
            let launcher = LauncherEngine::new(icon_cache, frecency);

            let mut clip_config =
                ClipboardConfig::new(data_dir.join("clipboard"), loaded_settings.device_id.clone());
            clip_config.poll_interval = DEFAULT_POLL_INTERVAL;
            clip_config.max_unpinned_items = loaded_settings.max_clipboard_items;
            clip_config.retention_days = loaded_settings.clipboard_retention_days;
            clip_config.privacy =
                PrivacyPolicy::with_exact_denylist(loaded_settings.denylist_apps.iter().cloned());

            let clipboard = Arc::new(
                ClipboardService::with_default_backend(clip_config)
                    .map_err(|err| format!("failed to initialize clipboard service: {err}"))?,
            );
            // Seed change token so pre-existing clipboard contents are not captured unexpectedly.
            let _ = clipboard.seed_change_token();

            let token_store = create_desktop_token_store(&data_dir);
            let sync_state_dir = data_dir.join("sync-states");
            let plugins_dir = data_dir.join("plugins");
            let desktop_state = Arc::new(DesktopState::with_paths(
                launcher,
                Arc::clone(&clipboard),
                loaded_settings.clone(),
                settings_path,
                sync_state_dir,
                Some(cache_dir.clone()),
                plugins_dir,
                token_store,
            ));
            desktop_state.set_event_sink(Arc::new(TauriEventSink {
                app: app.handle().clone(),
            }));

            // Best-effort startup reconciliation of OS Launch-at-Login registration
            // (automatically a clean no-op when isolated via --profile / PALEX_PROFILE / PALEX_DATA_DIR).
            if !is_isolated_profile
                && let Err(err) = autostart::sync_launch_at_login(loaded_settings.launch_at_login)
            {
                tracing::warn!(error = %err, "failed to reconcile launch_at_login");
            }

            // Discover Tier 2 external plugin manifests without spawning any subprocesses.
            desktop_state.start_providers_discovery();

            // Start low-power clipboard watcher (< 1.5 idle wakeups/s at 750ms interval).
            let watcher_state = Arc::clone(&desktop_state);
            match ClipboardWatcher::start(
                Arc::clone(&clipboard),
                DEFAULT_POLL_INTERVAL,
                move |item| {
                    watcher_state.on_local_clip_captured(item);
                },
            ) {
                Ok(watcher) => desktop_state.attach_watcher(watcher),
                Err(err) => tracing::warn!(error = %err, "failed to start clipboard watcher"),
            }

            // Reconcile background relay sync without blocking initial UI paint.
            desktop_state.start_sync_if_enabled();

            // Register global shortcut without crashing on conflicts.
            if let Err(err) = register_global_hotkey(app.handle(), &loaded_settings.hotkey) {
                tracing::warn!(error = %err, "failed to register global shortcut");
            }

            // Keep primary palette window hidden instead of destroyed on OS close requests,
            // and align initial position to the usable monitor work area.
            if let Some(palette_window) = app.get_webview_window(PALETTE_WINDOW_LABEL) {
                commands::center_palette_on_monitor(app.handle(), &palette_window, false);
                commands::attach_palette_window_events(app.handle(), &palette_window);
            }

            // Run initial app scan on a background thread so first paint is immediate.
            let scan_state = Arc::clone(&desktop_state);
            let scan_handle = app.handle().clone();
            let _ = thread::Builder::new()
                .name("palex-initial-app-scan".to_string())
                .spawn(move || {
                    if scan_state.refresh_app_index().is_ok() {
                        commands::emit_clipboard_updated(&scan_handle);
                    }
                });

            // Quiet single-shot startup update check (15s after launch, zero idle polling,
            // skipped automatically during isolated --profile / PALEX_PROFILE / PALEX_DATA_DIR runs).
            if loaded_settings.auto_check_updates && !is_isolated_profile {
                let update_state = Arc::clone(&desktop_state);
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(15)).await;
                    let _ = update_state.check_for_updates_async().await;
                });
            }

            if let single_instance::LaunchIntent::SendFiles(ref initial_paths) = initial_intent {
                let path_strings: Vec<String> = initial_paths
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect();
                let queued = desktop_state.enqueue_pending_send_files(path_strings);
                commands::emit_pending_send_files(app.handle(), &queued);
            }

            app.manage(desktop_state);
            tray::setup_tray(app.handle())?;

            let intent_handle = app.handle().clone();
            setup_single_instance.install_intent_listener(move |intent| {
                let handle = intent_handle.clone();
                let _ = intent_handle.run_on_main_thread(move || {
                    match intent {
                        single_instance::LaunchIntent::Activate => {
                            commands::show_palette_window(&handle);
                        }
                        single_instance::LaunchIntent::SendFiles(paths) => {
                            let path_strings: Vec<String> = paths
                                .into_iter()
                                .map(|p| p.to_string_lossy().into_owned())
                                .collect();
                            let queued = handle
                                .try_state::<Arc<DesktopState>>()
                                .map(|state| state.enqueue_pending_send_files(path_strings.clone()))
                                .unwrap_or(path_strings);
                            commands::show_palette_window(&handle);
                            commands::emit_pending_send_files(&handle, &queued);
                        }
                    }
                });
            });
            app.manage(setup_single_instance);

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::search_palette,
            commands::execute_palette_item,
            commands::cancel_stream_task,
            commands::list_extensions,
            commands::refresh_extensions,
            commands::save_provider_secret,
            commands::clear_provider_secret,
            commands::test_file_search_backend,
            commands::refresh_currency_rates,
            commands::toggle_pin_clip,
            commands::delete_clip,
            commands::clear_unpinned_clips,
            commands::preview_merged_clips,
            commands::copy_merged_clips,
            commands::refresh_app_index,
            commands::get_settings,
            commands::update_settings,
            commands::get_sync_status,
            commands::set_auto_replace_paused,
            commands::save_sync_token,
            commands::clear_sync_token,
            commands::test_sync_connection,
            commands::save_lan_secret,
            commands::clear_lan_secret,
            commands::get_lan_peers,
            commands::pick_files_to_send,
            commands::take_pending_send_files,
            commands::send_files,
            commands::pull_transfer_file,
            commands::cancel_file_transfer,
            commands::list_file_transfers,
            commands::clear_finished_transfers,
            commands::copy_transfer_files_to_clipboard,
            commands::open_transfer_file,
            commands::reveal_transfer_file,
            commands::open_transfer_receive_dir,
            commands::open_settings_window,
            commands::hide_palette_window,
            commands::show_palette_window_cmd,
            commands::center_palette_window,
            commands::hide_tray_popup,
            commands::get_update_status,
            commands::check_for_updates,
            commands::install_update,
            commands::cancel_update_download,
            commands::take_update_apply_result,
            commands::open_release_page,
            commands::quit_app,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Palex desktop host");

    app.run(|app_handle, event| match event {
        // Keep the resident background agent, clipboard watcher, sync client, tray icon,
        // and global shortcut alive even after idle WebView reclamation destroys all windows.
        // Explicit `app.exit(0)` (Quit / self-update) sets `code: Some(_)` and macOS Cmd+Q
        // exits via NSApplication termination -> `RunEvent::Exit`.
        RunEvent::ExitRequested { api, code, .. } if code.is_none() => {
            api.prevent_exit();
        }
        RunEvent::Exit => {
            commands::cancel_palette_idle_reclaim();
            tray::cancel_tray_popup_reclaim();
            if let Some(guard) = app_handle.try_state::<Arc<single_instance::SingleInstanceGuard>>()
            {
                guard.shutdown();
            }
            if let Some(state) = app_handle.try_state::<Arc<DesktopState>>() {
                state.shutdown();
            }
        }
        #[cfg(target_os = "macos")]
        RunEvent::Reopen {
            has_visible_windows,
            ..
        } if !has_visible_windows => {
            commands::show_palette_window(app_handle);
        }
        _ => {}
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portable_mode_returns_none_when_marker_missing() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(resolve_portable_data_dir(dir.path()), None);
    }

    #[test]
    fn portable_mode_returns_none_when_false_or_omitted() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("portable.json"), r#"{"portable": false}"#)
            .expect("write false marker");
        assert_eq!(resolve_portable_data_dir(dir.path()), None);

        fs::write(dir.path().join("portable.json"), r#"{}"#).expect("write empty object");
        assert_eq!(resolve_portable_data_dir(dir.path()), None);
    }

    #[test]
    fn portable_mode_resolves_sibling_data_and_cache_dirs_when_true() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("portable.json"), r#"{"portable":true}"#)
            .expect("write true marker");
        let resolved = resolve_portable_data_dir(dir.path()).expect("portable dirs");
        assert_eq!(
            resolved,
            (
                dir.path().join("palex-data"),
                dir.path().join("palex-data").join("cache"),
            )
        );
    }

    #[test]
    fn portable_mode_handles_malformed_json_and_utf8_bom() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("portable.json"), "{ not valid json")
            .expect("write malformed json");
        assert_eq!(resolve_portable_data_dir(dir.path()), None);

        fs::write(dir.path().join("portable.json"), r#"{"portable": "yes"}"#)
            .expect("write wrong type");
        assert_eq!(resolve_portable_data_dir(dir.path()), None);

        let bom_payload = "\u{feff}{\"portable\":true}\n";
        fs::write(dir.path().join("portable.json"), bom_payload).expect("write bom marker");
        let resolved = resolve_portable_data_dir(dir.path()).expect("bom portable dirs");
        assert_eq!(resolved.0, dir.path().join("palex-data"));
        assert_eq!(resolved.1, dir.path().join("palex-data").join("cache"));
    }
}
