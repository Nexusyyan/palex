//! Persistent desktop preferences (`settings.json`) matching the frontend IPC schema.

use std::fs;
use std::path::Path;

use palex_clipboard::{DEFAULT_MAX_UNPINNED_ITEMS, DEFAULT_RETENTION_DAYS, PrivacyPolicy};
use palex_sync::DEFAULT_LAN_PORT;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Default global activation shortcut for summoning the command palette.
pub const DEFAULT_HOTKEY: &str = "Alt+Space";

/// Maximum number of manual LAN peer entries persisted in `settings.json`.
pub const MAX_LAN_PEERS: usize = 64;

/// Active cross-device sync transport mode matching `src/types/ipc.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncMode {
    #[default]
    Relay,
    LanP2p,
}

/// Supported color themes matching `src/types/ipc.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    Light,
    Dark,
    System,
}

impl ThemeMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
            Self::System => "system",
        }
    }
}

/// Supported UI locales matching `src/types/ipc.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LocaleCode {
    #[default]
    #[serde(rename = "en")]
    En,
    #[serde(rename = "zh-CN")]
    ZhCn,
}

impl LocaleCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::ZhCn => "zh-CN",
        }
    }
}

/// Parses a POSIX or BCP-47 language tag (e.g. `"zh-Hans-CN"`, `"zh_CN.UTF-8"`, `"en_US"`)
/// into a supported [`LocaleCode`], ignoring non-locale sentinel values like `"C"` or `"POSIX"`.
pub fn parse_locale_tag(tag: &str) -> Option<LocaleCode> {
    let trimmed = tag.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower == "c" || lower == "posix" || lower.starts_with("c.") || lower.starts_with("posix.") {
        return None;
    }
    if lower == "zh" || lower.starts_with("zh-") || lower.starts_with("zh_") {
        return Some(LocaleCode::ZhCn);
    }
    Some(LocaleCode::En)
}

/// Detects the preferred OS locale for first-run defaults (`zh*` -> `zh-CN`, otherwise `en`).
pub fn detect_system_locale() -> LocaleCode {
    for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(value) = std::env::var(key)
            && let Some(locale) = parse_locale_tag(&value)
        {
            return locale;
        }
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(locale) = detect_macos_preferred_locale() {
            return locale;
        }
    }

    LocaleCode::En
}

#[cfg(target_os = "macos")]
fn detect_macos_preferred_locale() -> Option<LocaleCode> {
    use objc2::rc::autoreleasepool;
    use objc2_foundation::NSLocale;

    autoreleasepool(|_| {
        let langs = NSLocale::preferredLanguages();
        for idx in 0..langs.count() {
            let tag = langs.objectAtIndex(idx).to_string();
            if let Some(locale) = parse_locale_tag(&tag) {
                return Some(locale);
            }
        }
        None
    })
}

/// Generates a stable, anonymous ASCII device identifier (e.g. `mac-a1b2c3d4` / `win-a1b2c3d4`).
pub fn generate_default_device_id() -> String {
    let prefix = {
        #[cfg(target_os = "macos")]
        {
            "mac"
        }
        #[cfg(target_os = "windows")]
        {
            "win"
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            "desktop"
        }
    };
    let simple = Uuid::new_v4().simple().to_string();
    format!("{prefix}-{}", &simple[..8])
}

/// Persisted user preferences exchanged over Tauri IPC.
///
/// NOTE: `has_sync_token` and `has_lan_secret` are computed dynamically from the OS Keychain /
/// `TokenStore` and are NEVER persisted to `settings.json` nor trusted from client deserialization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    #[serde(default)]
    pub theme: ThemeMode,
    #[serde(default)]
    pub locale: LocaleCode,
    #[serde(default = "default_hotkey")]
    pub hotkey: String,
    #[serde(default = "default_max_clipboard_items")]
    pub max_clipboard_items: usize,
    #[serde(default = "default_retention_days")]
    pub clipboard_retention_days: u32,
    #[serde(default = "default_denylist_apps")]
    pub denylist_apps: Vec<String>,
    #[serde(default)]
    pub launch_at_login: bool,
    #[serde(default)]
    pub sync_enabled: bool,
    #[serde(default)]
    pub sync_mode: SyncMode,
    #[serde(default)]
    pub relay_url: String,
    #[serde(default = "generate_default_device_id")]
    pub device_id: String,
    #[serde(default)]
    pub auto_copy_remote_text: bool,
    #[serde(default, skip_deserializing)]
    pub has_sync_token: bool,
    #[serde(default = "default_lan_port")]
    pub lan_port: u16,
    #[serde(default = "default_lan_discovery_enabled")]
    pub lan_discovery_enabled: bool,
    #[serde(default)]
    pub lan_peers: Vec<String>,
    #[serde(default, skip_deserializing)]
    pub has_lan_secret: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PersistedAppSettings<'a> {
    theme: ThemeMode,
    locale: LocaleCode,
    hotkey: &'a str,
    max_clipboard_items: usize,
    clipboard_retention_days: u32,
    denylist_apps: &'a [String],
    launch_at_login: bool,
    sync_enabled: bool,
    sync_mode: SyncMode,
    relay_url: &'a str,
    device_id: &'a str,
    auto_copy_remote_text: bool,
    lan_port: u16,
    lan_discovery_enabled: bool,
    lan_peers: &'a [String],
}

fn default_hotkey() -> String {
    DEFAULT_HOTKEY.to_string()
}

fn default_max_clipboard_items() -> usize {
    DEFAULT_MAX_UNPINNED_ITEMS
}

fn default_retention_days() -> u32 {
    DEFAULT_RETENTION_DAYS
}

fn default_denylist_apps() -> Vec<String> {
    PrivacyPolicy::default_denylist()
}

fn default_lan_port() -> u16 {
    DEFAULT_LAN_PORT
}

fn default_lan_discovery_enabled() -> bool {
    true
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme: ThemeMode::Light,
            locale: LocaleCode::En,
            hotkey: default_hotkey(),
            max_clipboard_items: default_max_clipboard_items(),
            clipboard_retention_days: default_retention_days(),
            denylist_apps: default_denylist_apps(),
            launch_at_login: false,
            sync_enabled: false,
            sync_mode: SyncMode::Relay,
            relay_url: String::new(),
            device_id: generate_default_device_id(),
            auto_copy_remote_text: false,
            has_sync_token: false,
            lan_port: default_lan_port(),
            lan_discovery_enabled: default_lan_discovery_enabled(),
            lan_peers: Vec::new(),
            has_lan_secret: false,
        }
    }
}

impl AppSettings {
    /// Clamps numeric bounds, trims shortcut/relay/device/LAN fields, and deduplicates lists.
    pub fn sanitized(mut self) -> Self {
        let trimmed_hotkey = self.hotkey.trim();
        self.hotkey = if trimmed_hotkey.is_empty() {
            default_hotkey()
        } else {
            trimmed_hotkey.to_string()
        };

        self.max_clipboard_items = self.max_clipboard_items.clamp(50, 5_000);
        self.clipboard_retention_days = self.clipboard_retention_days.clamp(1, 365);

        let mut deduped = Vec::with_capacity(self.denylist_apps.len());
        for entry in self.denylist_apps {
            let trimmed = entry.trim();
            if trimmed.is_empty() {
                continue;
            }
            if !deduped
                .iter()
                .any(|existing: &String| existing.eq_ignore_ascii_case(trimmed))
            {
                deduped.push(trimmed.to_string());
            }
        }
        self.denylist_apps = deduped;

        self.relay_url = self.relay_url.trim().to_string();

        let cleaned_device: String = self
            .device_id
            .trim()
            .chars()
            .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
            .take(64)
            .collect();
        self.device_id = if cleaned_device.is_empty() {
            generate_default_device_id()
        } else {
            cleaned_device
        };

        // Allow 0 for ephemeral OS-assigned port in tests; clamp privileged ports 1..1024 up to 1024.
        if self.lan_port > 0 && self.lan_port < 1024 {
            self.lan_port = 1024;
        }

        let mut deduped_peers = Vec::with_capacity(self.lan_peers.len().min(MAX_LAN_PEERS));
        for peer in self.lan_peers {
            if deduped_peers.len() >= MAX_LAN_PEERS {
                break;
            }
            let trimmed = peer.trim();
            if trimmed.is_empty() {
                continue;
            }
            if !deduped_peers
                .iter()
                .any(|existing: &String| existing.eq_ignore_ascii_case(trimmed))
            {
                deduped_peers.push(trimmed.to_string());
            }
        }
        self.lan_peers = deduped_peers;

        self
    }

    /// Returns a copy stamped with the live `has_sync_token` flag from the OS Keychain.
    pub fn with_has_sync_token(mut self, has_token: bool) -> Self {
        self.has_sync_token = has_token;
        self
    }

    /// Returns a copy stamped with the live `has_lan_secret` flag from the OS Keychain.
    pub fn with_has_lan_secret(mut self, has_secret: bool) -> Self {
        self.has_lan_secret = has_secret;
        self
    }

    /// Returns a copy stamped with both live OS Keychain credential flags.
    pub fn with_secret_flags(mut self, has_sync_token: bool, has_lan_secret: bool) -> Self {
        self.has_sync_token = has_sync_token;
        self.has_lan_secret = has_lan_secret;
        self
    }
}

/// Loads settings from `path`, auto-detecting the OS locale when no settings file exists yet.
pub fn load_settings(path: &Path) -> AppSettings {
    let Ok(raw) = fs::read_to_string(path) else {
        return AppSettings {
            locale: detect_system_locale(),
            ..AppSettings::default()
        };
    };
    serde_json::from_str::<AppSettings>(&raw)
        .unwrap_or_else(|_| AppSettings {
            locale: detect_system_locale(),
            ..AppSettings::default()
        })
        .sanitized()
}

/// Persists non-secret settings atomically via a temporary sibling file and rename.
///
/// `hasSyncToken`, `hasLanSecret`, and any raw Keychain secrets are strictly excluded.
pub fn save_settings(path: &Path, settings: &AppSettings) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|err| format!("failed to create settings directory: {err}"))?;
    }

    let persisted = PersistedAppSettings {
        theme: settings.theme,
        locale: settings.locale,
        hotkey: &settings.hotkey,
        max_clipboard_items: settings.max_clipboard_items,
        clipboard_retention_days: settings.clipboard_retention_days,
        denylist_apps: &settings.denylist_apps,
        launch_at_login: settings.launch_at_login,
        sync_enabled: settings.sync_enabled,
        sync_mode: settings.sync_mode,
        relay_url: &settings.relay_url,
        device_id: &settings.device_id,
        auto_copy_remote_text: settings.auto_copy_remote_text,
        lan_port: settings.lan_port,
        lan_discovery_enabled: settings.lan_discovery_enabled,
        lan_peers: &settings.lan_peers,
    };

    let payload = serde_json::to_vec_pretty(&persisted)
        .map_err(|err| format!("failed to serialize settings: {err}"))?;
    let tmp_path = path.with_extension("json.tmp");
    fs::write(&tmp_path, payload)
        .map_err(|err| format!("failed to write temporary settings file: {err}"))?;
    fs::rename(&tmp_path, path)
        .map_err(|err| format!("failed to persist settings file: {err}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_posix_and_bcp47_locale_tags() {
        assert_eq!(parse_locale_tag("zh-Hans-CN"), Some(LocaleCode::ZhCn));
        assert_eq!(parse_locale_tag("zh_CN.UTF-8"), Some(LocaleCode::ZhCn));
        assert_eq!(parse_locale_tag("zh-Hant-TW"), Some(LocaleCode::ZhCn));
        assert_eq!(parse_locale_tag("ZH"), Some(LocaleCode::ZhCn));
        assert_eq!(parse_locale_tag("en_US.UTF-8"), Some(LocaleCode::En));
        assert_eq!(parse_locale_tag("en-GB"), Some(LocaleCode::En));
        assert_eq!(parse_locale_tag("ja-JP"), Some(LocaleCode::En));
        assert_eq!(parse_locale_tag("C"), None);
        assert_eq!(parse_locale_tag("C.UTF-8"), None);
        assert_eq!(parse_locale_tag("POSIX"), None);
        assert_eq!(parse_locale_tag("   "), None);
    }

    #[test]
    fn first_run_load_settings_uses_detected_system_locale_and_generates_device_id() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let missing = tmp.path().join("settings.json");
        let loaded = load_settings(&missing);
        assert_eq!(loaded.locale, detect_system_locale());
        assert_eq!(loaded.hotkey, DEFAULT_HOTKEY);
        assert!(!loaded.sync_enabled);
        assert_eq!(loaded.sync_mode, SyncMode::Relay);
        assert!(loaded.relay_url.is_empty());
        assert!(!loaded.auto_copy_remote_text);
        assert!(!loaded.has_sync_token);
        assert_eq!(loaded.lan_port, DEFAULT_LAN_PORT);
        assert!(loaded.lan_discovery_enabled);
        assert!(loaded.lan_peers.is_empty());
        assert!(!loaded.has_lan_secret);
        assert!(loaded.device_id.contains('-'));
        assert!(loaded.device_id.is_ascii());
    }

    #[test]
    fn phase1_and_phase2_settings_json_deserialize_cleanly_with_dual_mode_defaults() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("settings.json");
        let phase1_json = r#"{
            "theme": "dark",
            "locale": "zh-CN",
            "hotkey": "Alt+Space",
            "maxClipboardItems": 250,
            "clipboardRetentionDays": 14,
            "denylistApps": ["1Password"],
            "launchAtLogin": true
        }"#;
        fs::write(&path, phase1_json).expect("write phase1 json");

        let loaded = load_settings(&path);
        assert_eq!(loaded.theme, ThemeMode::Dark);
        assert_eq!(loaded.locale, LocaleCode::ZhCn);
        assert_eq!(loaded.max_clipboard_items, 250);
        assert_eq!(loaded.clipboard_retention_days, 14);
        assert!(!loaded.sync_enabled);
        assert_eq!(loaded.sync_mode, SyncMode::Relay);
        assert_eq!(loaded.relay_url, "");
        assert!(!loaded.auto_copy_remote_text);
        assert!(!loaded.has_sync_token);
        assert_eq!(loaded.lan_port, DEFAULT_LAN_PORT);
        assert!(loaded.lan_discovery_enabled);
        assert!(loaded.lan_peers.is_empty());
        assert!(!loaded.has_lan_secret);
        assert!(!loaded.device_id.is_empty());

        let phase2_json = r#"{
            "theme": "light",
            "locale": "en",
            "hotkey": "Alt+Space",
            "maxClipboardItems": 500,
            "clipboardRetentionDays": 30,
            "denylistApps": ["1Password"],
            "launchAtLogin": false,
            "syncEnabled": true,
            "relayUrl": "https://relay.example.com",
            "deviceId": "mac-phase2id",
            "autoCopyRemoteText": true,
            "hasSyncToken": true,
            "hasLanSecret": true
        }"#;
        fs::write(&path, phase2_json).expect("write phase2 json");

        let loaded_p2 = load_settings(&path);
        assert!(loaded_p2.sync_enabled);
        assert_eq!(loaded_p2.sync_mode, SyncMode::Relay);
        assert_eq!(loaded_p2.relay_url, "https://relay.example.com");
        assert_eq!(loaded_p2.device_id, "mac-phase2id");
        assert!(loaded_p2.auto_copy_remote_text);
        assert_eq!(loaded_p2.lan_port, DEFAULT_LAN_PORT);
        assert!(loaded_p2.lan_discovery_enabled);
        assert!(loaded_p2.lan_peers.is_empty());
        // skip_deserializing guarantees client-supplied or forged flags are never trusted.
        assert!(!loaded_p2.has_sync_token);
        assert!(!loaded_p2.has_lan_secret);
    }

    #[test]
    fn save_settings_never_persists_secret_flags_and_persists_lan_fields() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("settings.json");
        let settings = AppSettings {
            sync_enabled: true,
            sync_mode: SyncMode::LanP2p,
            relay_url: "https://relay.example.com".to_string(),
            device_id: "mac-1234abcd".to_string(),
            auto_copy_remote_text: true,
            has_sync_token: true,
            lan_port: 49001,
            lan_discovery_enabled: false,
            lan_peers: vec!["192.168.1.25:48787".to_string()],
            has_lan_secret: true,
            ..AppSettings::default()
        };

        save_settings(&path, &settings).expect("save");
        let raw = fs::read_to_string(&path).expect("read raw settings.json");
        assert!(!raw.contains("hasSyncToken"));
        assert!(!raw.contains("has_sync_token"));
        assert!(!raw.contains("hasLanSecret"));
        assert!(!raw.contains("has_lan_secret"));
        assert!(raw.contains("\"deviceId\": \"mac-1234abcd\""));
        assert!(raw.contains("\"relayUrl\": \"https://relay.example.com\""));
        assert!(raw.contains("\"syncMode\": \"lan_p2p\""));
        assert!(raw.contains("\"lanPort\": 49001"));
        assert!(raw.contains("\"lanDiscoveryEnabled\": false"));
        assert!(raw.contains("192.168.1.25:48787"));

        let reloaded = load_settings(&path);
        assert!(!reloaded.has_sync_token);
        assert!(!reloaded.has_lan_secret);
        assert_eq!(reloaded.device_id, "mac-1234abcd");
        assert!(reloaded.sync_enabled);
        assert_eq!(reloaded.sync_mode, SyncMode::LanP2p);
        assert!(reloaded.auto_copy_remote_text);
        assert_eq!(reloaded.lan_port, 49001);
        assert!(!reloaded.lan_discovery_enabled);
        assert_eq!(reloaded.lan_peers, vec!["192.168.1.25:48787".to_string()]);
    }

    #[test]
    fn sanitized_clamps_lan_port_and_deduplicates_and_caps_lan_peers() {
        let low_port = AppSettings {
            lan_port: 80,
            ..AppSettings::default()
        }
        .sanitized();
        assert_eq!(low_port.lan_port, 1024);

        let ephemeral = AppSettings {
            lan_port: 0,
            ..AppSettings::default()
        }
        .sanitized();
        assert_eq!(ephemeral.lan_port, 0);

        let mut peers = vec![
            "  192.168.1.10:48787  ".to_string(),
            "192.168.1.10:48787".to_string(),
            "".to_string(),
            "   ".to_string(),
            "Mac-Mini.local:48787".to_string(),
            "mac-mini.local:48787".to_string(),
        ];
        for i in 0..80 {
            peers.push(format!("10.0.0.{i}:48787"));
        }

        let cleaned = AppSettings {
            lan_peers: peers,
            ..AppSettings::default()
        }
        .sanitized();
        assert_eq!(cleaned.lan_peers.len(), MAX_LAN_PEERS);
        assert_eq!(cleaned.lan_peers[0], "192.168.1.10:48787");
        assert_eq!(cleaned.lan_peers[1], "Mac-Mini.local:48787");
    }
}
