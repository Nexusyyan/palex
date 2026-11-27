//! Discovery and strict validation for Tier 2 external plugin `manifest.json` files.
//!
//! Discovery scans `<plugins_dir>/*/manifest.json` at depth 1 (capped at 64 plugins,
//! sorted deterministically) and never spawns any child process.

use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use palex_plugin_api::{PluginError, PluginManifestFile, SettingFieldSchema, TriggerRule};

/// Only supported Tier 2 external plugin protocol version.
pub const SUPPORTED_API_VERSION: u32 = 1;

/// Maximum number of plugin directories scanned per plugins root.
pub const MAX_DISCOVERED_PLUGINS: usize = 64;

/// Maximum allowed `manifest.json` file size (256 KiB).
pub const MAX_MANIFEST_BYTES: u64 = 256 * 1024;

/// Maximum length of a plugin identifier slug.
pub const MAX_PLUGIN_ID_LEN: usize = 64;

/// Minimum per-request RPC timeout (milliseconds).
pub const MIN_TIMEOUT_MS: u64 = 200;

/// Maximum per-request RPC timeout (milliseconds).
pub const MAX_TIMEOUT_MS: u64 = 10_000;

/// Minimum idle TTL before reaping an external plugin process (milliseconds).
pub const MIN_IDLE_TIMEOUT_MS: u64 = 5_000;

/// Maximum idle TTL before reaping an external plugin process (milliseconds).
pub const MAX_IDLE_TIMEOUT_MS: u64 = 300_000;

/// Validated Tier 2 external plugin descriptor ready for lazy execution.
#[derive(Debug, Clone, PartialEq)]
pub struct ValidatedPluginManifest {
    pub manifest: PluginManifestFile,
    pub plugin_dir: PathBuf,
    pub entry_path: PathBuf,
}

/// Metadata retained for a discovered plugin whose manifest failed validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidPluginRecord {
    pub id: String,
    pub name: String,
    pub description: String,
    pub version: String,
    pub plugin_dir: PathBuf,
    pub reason: String,
}

/// Outcome of inspecting a single `<plugins_dir>/*/manifest.json` entry.
#[derive(Debug, Clone, PartialEq)]
pub enum DiscoveredPlugin {
    Valid(ValidatedPluginManifest),
    Invalid(InvalidPluginRecord),
}

impl DiscoveredPlugin {
    /// Returns the plugin's identifier (or directory fallback for invalid manifests).
    pub fn id(&self) -> &str {
        match self {
            Self::Valid(valid) => &valid.manifest.id,
            Self::Invalid(invalid) => &invalid.id,
        }
    }
}

/// Returns the canonical platform identifier for the current compilation target.
pub fn current_platform() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "macos"
    }
    #[cfg(target_os = "windows")]
    {
        "windows"
    }
    #[cfg(target_os = "linux")]
    {
        "linux"
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        std::env::consts::OS
    }
}

/// Checks whether `id` is a valid plugin identifier slug (`a-z0-9._-`, 1..=64 ASCII chars).
pub fn is_valid_plugin_id(id: &str) -> bool {
    if id.is_empty() || id.len() > MAX_PLUGIN_ID_LEN {
        return false;
    }
    if matches!(id, "." | "..") {
        return false;
    }
    id.bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
}

/// Formats trigger rules into human-readable labels for Settings diagnostics.
pub fn format_trigger_labels(triggers: &[TriggerRule]) -> Vec<String> {
    let mut labels = Vec::new();
    for rule in triggers {
        match rule {
            TriggerRule::Prefix(prefixes) => {
                for prefix in prefixes {
                    if !prefix.is_empty() {
                        labels.push(prefix.clone());
                    }
                }
            }
            TriggerRule::IntentMatcher => labels.push("intent".to_string()),
            TriggerRule::Ambient { min_len } => labels.push(format!("ambient:>={min_len}")),
        }
    }
    labels
}

/// Scans `<plugins_dir>/*/manifest.json` at depth 1 (capped at 64, sorted deterministically).
///
/// Missing `<plugins_dir>` returns an empty vector cleanly. Invalid individual plugins
/// are captured as [`DiscoveredPlugin::Invalid`] without interrupting discovery of siblings.
pub fn discover_plugins(plugins_dir: &Path) -> Result<Vec<DiscoveredPlugin>, PluginError> {
    let entries = match fs::read_dir(plugins_dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(PluginError::Io(err)),
    };

    let mut candidates: Vec<(String, PathBuf, PathBuf)> = Vec::new();
    for entry_res in entries {
        let Ok(entry) = entry_res else {
            continue;
        };
        let dir_path = entry.path();
        if !dir_path.is_dir() {
            continue;
        }
        let dir_name = entry.file_name().to_string_lossy().to_string();
        if dir_name.starts_with('.') {
            continue;
        }
        let manifest_path = dir_path.join("manifest.json");
        if manifest_path.exists() || manifest_path.symlink_metadata().is_ok() {
            candidates.push((dir_name, dir_path, manifest_path));
        }
    }

    candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    candidates.truncate(MAX_DISCOVERED_PLUGINS);

    let mut discovered = Vec::with_capacity(candidates.len());
    let mut seen_ids = BTreeSet::new();

    for (dir_name, plugin_dir, manifest_path) in candidates {
        match load_and_validate_manifest(&dir_name, &plugin_dir, &manifest_path) {
            Ok(valid) => {
                if !seen_ids.insert(valid.manifest.id.clone()) {
                    discovered.push(DiscoveredPlugin::Invalid(InvalidPluginRecord {
                        id: valid.manifest.id.clone(),
                        name: valid.manifest.name,
                        description: valid.manifest.description,
                        version: valid.manifest.version,
                        plugin_dir,
                        reason: format!("duplicate plugin id '{}'", valid.manifest.id),
                    }));
                } else {
                    discovered.push(DiscoveredPlugin::Valid(valid));
                }
            }
            Err(invalid) => discovered.push(DiscoveredPlugin::Invalid(*invalid)),
        }
    }

    Ok(discovered)
}

fn load_and_validate_manifest(
    dir_name: &str,
    plugin_dir: &Path,
    manifest_path: &Path,
) -> Result<ValidatedPluginManifest, Box<InvalidPluginRecord>> {
    let make_fallback_err = |reason: String| {
        Box::new(InvalidPluginRecord {
            id: dir_name.to_string(),
            name: dir_name.to_string(),
            description: String::new(),
            version: "0.0.0".to_string(),
            plugin_dir: plugin_dir.to_path_buf(),
            reason,
        })
    };

    let metadata = fs::metadata(manifest_path)
        .map_err(|err| make_fallback_err(format!("failed to read manifest metadata: {err}")))?;
    if !metadata.is_file() {
        return Err(make_fallback_err(
            "manifest.json must be a regular file".to_string(),
        ));
    }
    if metadata.len() > MAX_MANIFEST_BYTES {
        return Err(make_fallback_err(format!(
            "manifest.json exceeds maximum size of {MAX_MANIFEST_BYTES} bytes"
        )));
    }

    let raw = fs::read_to_string(manifest_path)
        .map_err(|err| make_fallback_err(format!("failed to read manifest.json: {err}")))?;
    let parsed: PluginManifestFile = serde_json::from_str(&raw)
        .map_err(|err| make_fallback_err(format!("invalid manifest.json: {err}")))?;

    validate_manifest(parsed, dir_name, plugin_dir)
}

/// Validates and normalizes an already-parsed [`PluginManifestFile`] against `plugin_dir`.
pub fn validate_manifest(
    mut manifest: PluginManifestFile,
    fallback_dir_name: &str,
    plugin_dir: &Path,
) -> Result<ValidatedPluginManifest, Box<InvalidPluginRecord>> {
    let make_err = |manifest: &PluginManifestFile, reason: String| {
        Box::new(InvalidPluginRecord {
            id: if manifest.id.trim().is_empty() {
                fallback_dir_name.to_string()
            } else {
                manifest.id.trim().to_string()
            },
            name: if manifest.name.trim().is_empty() {
                fallback_dir_name.to_string()
            } else {
                manifest.name.trim().to_string()
            },
            description: manifest.description.trim().to_string(),
            version: if manifest.version.trim().is_empty() {
                "0.0.0".to_string()
            } else {
                manifest.version.trim().to_string()
            },
            plugin_dir: plugin_dir.to_path_buf(),
            reason,
        })
    };

    if !is_valid_plugin_id(&manifest.id) {
        return Err(make_err(
            &manifest,
            "invalid plugin id: must be 1..=64 ASCII characters in [a-z0-9._-]".to_string(),
        ));
    }

    manifest.name = manifest.name.trim().to_string();
    if manifest.name.is_empty() {
        return Err(make_err(&manifest, "plugin name must not be empty".to_string()));
    }

    manifest.description = manifest.description.trim().to_string();

    manifest.version = manifest.version.trim().to_string();
    if manifest.version.is_empty() {
        return Err(make_err(
            &manifest,
            "plugin version must not be empty".to_string(),
        ));
    }

    if manifest.api_version != SUPPORTED_API_VERSION {
        return Err(make_err(
            &manifest,
            format!(
                "unsupported apiVersion {}: expected {SUPPORTED_API_VERSION}",
                manifest.api_version
            ),
        ));
    }

    let normalized_platforms: Vec<String> = manifest
        .platforms
        .iter()
        .map(|p| p.trim().to_ascii_lowercase())
        .filter(|p| !p.is_empty())
        .collect();
    if !normalized_platforms.is_empty() {
        let host_os = current_platform();
        if !normalized_platforms.iter().any(|p| p == host_os) {
            return Err(make_err(
                &manifest,
                format!(
                    "plugin does not support platform '{host_os}' (declared: {})",
                    normalized_platforms.join(", ")
                ),
            ));
        }
    }
    manifest.platforms = normalized_platforms;

    let entry_path = resolve_contained_entry(plugin_dir, &manifest.entry)
        .map_err(|reason| make_err(&manifest, reason))?;

    let normalized_triggers = normalize_triggers(&manifest.triggers)
        .map_err(|reason| make_err(&manifest, reason))?;
    manifest.triggers = normalized_triggers;

    manifest.timeout_ms = manifest.timeout_ms.clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS);
    manifest.idle_timeout_ms = manifest
        .idle_timeout_ms
        .clamp(MIN_IDLE_TIMEOUT_MS, MAX_IDLE_TIMEOUT_MS);

    manifest.permissions = normalize_permissions(&manifest.permissions);
    manifest.settings_schema = normalize_settings_schema(&manifest.settings_schema)
        .map_err(|reason| make_err(&manifest, reason))?;

    let canonical_dir = fs::canonicalize(plugin_dir)
        .map_err(|err| make_err(&manifest, format!("failed to canonicalize plugin dir: {err}")))?;

    Ok(ValidatedPluginManifest {
        manifest,
        plugin_dir: canonical_dir,
        entry_path,
    })
}

fn resolve_contained_entry(plugin_dir: &Path, raw_entry: &str) -> Result<PathBuf, String> {
    let trimmed = raw_entry.trim();
    if trimmed.is_empty() {
        return Err("entry path must not be empty".to_string());
    }
    if trimmed.contains('\0') {
        return Err("entry path contains null byte".to_string());
    }

    // Check both native path and backslash-normalized path so Windows-style `..\` traversal
    // is rejected on Unix and POSIX-style `../` traversal is rejected everywhere.
    let native_path = Path::new(trimmed);
    let slash_normalized = trimmed.replace('\\', "/");
    let slash_path = Path::new(&slash_normalized);

    for check_path in [native_path, slash_path] {
        if check_path.is_absolute() {
            return Err(format!("entry path must be relative: '{trimmed}'"));
        }
        for component in check_path.components() {
            match component {
                Component::ParentDir => {
                    return Err(format!(
                        "entry path must not escape plugin directory via '..': '{trimmed}'"
                    ));
                }
                Component::RootDir | Component::Prefix(_) => {
                    return Err(format!("entry path must be relative: '{trimmed}'"));
                }
                Component::CurDir | Component::Normal(_) => {}
            }
        }
    }

    // Also guard against drive-letter prefix like `C:foo` on non-Windows hosts.
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(format!("entry path must not specify a drive prefix: '{trimmed}'"));
    }

    let canonical_dir = fs::canonicalize(plugin_dir)
        .map_err(|err| format!("failed to resolve plugin directory: {err}"))?;
    let candidate = plugin_dir.join(native_path);
    if !candidate.exists() {
        return Err(format!("entry file does not exist: '{trimmed}'"));
    }

    let canonical_entry = fs::canonicalize(&candidate)
        .map_err(|err| format!("failed to resolve entry path '{trimmed}': {err}"))?;

    if !canonical_entry.starts_with(&canonical_dir) {
        return Err(format!(
            "entry path escapes plugin directory after resolution: '{trimmed}'"
        ));
    }
    if !canonical_entry.is_file() {
        return Err(format!("entry path must refer to a file: '{trimmed}'"));
    }

    Ok(canonical_entry)
}

fn normalize_triggers(triggers: &[TriggerRule]) -> Result<Vec<TriggerRule>, String> {
    if triggers.is_empty() {
        return Err("triggers must not be empty".to_string());
    }

    let mut normalized = Vec::with_capacity(triggers.len());
    for rule in triggers {
        match rule {
            TriggerRule::Prefix(prefixes) => {
                let mut cleaned = Vec::new();
                let mut seen = BTreeSet::new();
                for prefix in prefixes {
                    let trimmed = prefix.trim();
                    if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
                        cleaned.push(trimmed.to_string());
                    }
                }
                if cleaned.is_empty() {
                    return Err("prefix trigger rule must contain at least one non-empty token".to_string());
                }
                normalized.push(TriggerRule::Prefix(cleaned));
            }
            TriggerRule::IntentMatcher => normalized.push(TriggerRule::IntentMatcher),
            TriggerRule::Ambient { min_len } => {
                normalized.push(TriggerRule::Ambient {
                    min_len: (*min_len).max(1),
                });
            }
        }
    }

    if normalized.is_empty() {
        return Err("triggers must not be empty".to_string());
    }

    Ok(normalized)
}

fn normalize_permissions(permissions: &[String]) -> Vec<String> {
    let mut cleaned = Vec::new();
    let mut seen = BTreeSet::new();
    for perm in permissions {
        let trimmed = perm.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
            cleaned.push(trimmed.to_string());
        }
    }
    cleaned
}

fn normalize_settings_schema(
    schema: &[SettingFieldSchema],
) -> Result<Vec<SettingFieldSchema>, String> {
    let mut normalized = Vec::with_capacity(schema.len());
    let mut seen_keys = BTreeSet::new();
    for field in schema {
        let key = field.key.trim().to_string();
        if key.is_empty() {
            return Err("settingsSchema field key must not be empty".to_string());
        }
        let label = field.label.trim().to_string();
        if label.is_empty() {
            return Err(format!("settingsSchema field '{key}' label must not be empty"));
        }
        if !seen_keys.insert(key.clone()) {
            return Err(format!("duplicate settingsSchema key '{key}'"));
        }
        let mut cloned = field.clone();
        cloned.key = key;
        cloned.label = label;
        normalized.push(cloned);
    }
    Ok(normalized)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    fn write_plugin(
        root: &Path,
        folder: &str,
        manifest: serde_json::Value,
        create_entry: Option<&str>,
    ) {
        let dir = root.join(folder);
        fs::create_dir_all(&dir).expect("create plugin dir");
        if let Some(entry_rel) = create_entry {
            let entry_path = dir.join(entry_rel);
            if let Some(parent) = entry_path.parent() {
                fs::create_dir_all(parent).expect("create entry parent");
            }
            fs::write(&entry_path, b"#!/bin/sh\n").expect("write dummy entry");
        }
        fs::write(
            dir.join("manifest.json"),
            serde_json::to_string_pretty(&manifest).expect("serialize manifest"),
        )
        .expect("write manifest");
    }

    #[test]
    fn missing_plugins_dir_returns_empty_list() {
        let tmp = tempdir().expect("tempdir");
        let missing = tmp.path().join("does-not-exist");
        let discovered = discover_plugins(&missing).expect("discover missing");
        assert!(discovered.is_empty());
    }

    #[test]
    fn validates_clamping_triggers_and_rejects_bad_manifests_without_crashing_siblings() {
        let tmp = tempdir().expect("tempdir");
        let plugins_dir = tmp.path().join("plugins");
        fs::create_dir_all(&plugins_dir).expect("mkdir plugins");

        // Valid plugin with out-of-range timeouts that should clamp cleanly.
        write_plugin(
            &plugins_dir,
            "b-valid",
            json!({
                "id": "demo.valid_1",
                "name": "Valid Demo",
                "description": "Works cleanly",
                "version": "1.2.3",
                "apiVersion": 1,
                "entry": "bin/run.sh",
                "platforms": [current_platform()],
                "triggers": [{ "prefix": ["  demo ", "demo", "d"] }],
                "timeoutMs": 50,
                "idleTimeoutMs": 999999,
                "permissions": ["clipboard_read", "clipboard_read", " "],
                "settingsSchema": [
                    { "key": "mode", "label": "Mode", "kind": "string" }
                ]
            }),
            Some("bin/run.sh"),
        );

        // Invalid path traversal plugin.
        write_plugin(
            &plugins_dir,
            "a-traversal",
            json!({
                "id": "bad-traversal",
                "name": "Traversal",
                "version": "1.0.0",
                "apiVersion": 1,
                "entry": "../outside.sh",
                "triggers": [{ "prefix": ["bad"] }]
            }),
            None,
        );

        // Invalid apiVersion plugin.
        write_plugin(
            &plugins_dir,
            "c-apiversion",
            json!({
                "id": "bad-api",
                "name": "Old API",
                "version": "1.0.0",
                "apiVersion": 2,
                "entry": "run.sh",
                "triggers": [{ "prefix": ["old"] }]
            }),
            Some("run.sh"),
        );

        // Invalid platform plugin.
        write_plugin(
            &plugins_dir,
            "d-platform",
            json!({
                "id": "wrong-os",
                "name": "Wrong OS",
                "version": "1.0.0",
                "apiVersion": 1,
                "entry": "run.sh",
                "platforms": ["plan9"],
                "triggers": [{ "prefix": ["p9"] }]
            }),
            Some("run.sh"),
        );

        // Invalid id (uppercase).
        write_plugin(
            &plugins_dir,
            "e-bad-id",
            json!({
                "id": "BadUpperCase",
                "name": "Bad ID",
                "version": "1.0.0",
                "apiVersion": 1,
                "entry": "run.sh",
                "triggers": [{ "prefix": ["up"] }]
            }),
            Some("run.sh"),
        );

        // Empty triggers.
        write_plugin(
            &plugins_dir,
            "f-empty-triggers",
            json!({
                "id": "no-triggers",
                "name": "No Triggers",
                "version": "1.0.0",
                "apiVersion": 1,
                "entry": "run.sh",
                "triggers": [{ "prefix": ["   "] }]
            }),
            Some("run.sh"),
        );

        let discovered = discover_plugins(&plugins_dir).expect("discover plugins");
        assert_eq!(discovered.len(), 6);

        // Sorted deterministically by directory name: a-traversal, b-valid, c-apiversion, ...
        assert!(matches!(&discovered[0], DiscoveredPlugin::Invalid(r) if r.reason.contains("..")));

        let DiscoveredPlugin::Valid(valid) = &discovered[1] else {
            panic!("expected second entry to be valid, got {:?}", discovered[1]);
        };
        assert_eq!(valid.manifest.id, "demo.valid_1");
        assert_eq!(valid.manifest.timeout_ms, MIN_TIMEOUT_MS);
        assert_eq!(valid.manifest.idle_timeout_ms, MAX_IDLE_TIMEOUT_MS);
        assert_eq!(
            valid.manifest.triggers,
            vec![TriggerRule::Prefix(vec![
                "demo".to_string(),
                "d".to_string()
            ])]
        );
        assert_eq!(valid.manifest.permissions, vec!["clipboard_read"]);
        assert!(valid.entry_path.starts_with(&valid.plugin_dir));

        assert!(matches!(&discovered[2], DiscoveredPlugin::Invalid(r) if r.reason.contains("apiVersion")));
        assert!(matches!(&discovered[3], DiscoveredPlugin::Invalid(r) if r.reason.contains("platform")));
        assert!(matches!(&discovered[4], DiscoveredPlugin::Invalid(r) if r.reason.contains("plugin id")));
        assert!(matches!(&discovered[5], DiscoveredPlugin::Invalid(r) if r.reason.contains("prefix trigger")));
    }

    #[test]
    fn enforces_max_64_plugins_cap_deterministically() {
        let tmp = tempdir().expect("tempdir");
        let plugins_dir = tmp.path().join("plugins");
        fs::create_dir_all(&plugins_dir).expect("mkdir");

        for i in 0..70 {
            let folder = format!("plugin-{i:03}");
            write_plugin(
                &plugins_dir,
                &folder,
                json!({
                    "id": format!("plugin-{i:03}"),
                    "name": format!("Plugin {i}"),
                    "version": "0.1.0",
                    "apiVersion": 1,
                    "entry": "run.bin",
                    "triggers": [{ "prefix": [format!("p{i}")] }]
                }),
                Some("run.bin"),
            );
        }

        let discovered = discover_plugins(&plugins_dir).expect("discover");
        assert_eq!(discovered.len(), MAX_DISCOVERED_PLUGINS);
        assert_eq!(discovered[0].id(), "plugin-000");
        assert_eq!(discovered[63].id(), "plugin-063");
    }

    #[test]
    fn rejects_backslash_traversal_and_absolute_entry_paths() {
        let tmp = tempdir().expect("tempdir");
        let plugins_dir = tmp.path().join("plugins");
        fs::create_dir_all(&plugins_dir).expect("mkdir");

        write_plugin(
            &plugins_dir,
            "win-trav",
            json!({
                "id": "win-trav",
                "name": "Win Trav",
                "version": "1.0.0",
                "apiVersion": 1,
                "entry": "..\\secret.exe",
                "triggers": [{ "prefix": ["wt"] }]
            }),
            None,
        );

        let abs_entry = tmp.path().join("outside.bin");
        fs::write(&abs_entry, b"x").expect("write outside");
        write_plugin(
            &plugins_dir,
            "abs-entry",
            json!({
                "id": "abs-entry",
                "name": "Abs Entry",
                "version": "1.0.0",
                "apiVersion": 1,
                "entry": abs_entry.to_string_lossy().to_string(),
                "triggers": [{ "prefix": ["ab"] }]
            }),
            None,
        );

        let discovered = discover_plugins(&plugins_dir).expect("discover");
        assert_eq!(discovered.len(), 2);
        assert!(matches!(&discovered[0], DiscoveredPlugin::Invalid(r) if r.reason.contains("relative")));
        assert!(matches!(&discovered[1], DiscoveredPlugin::Invalid(r) if r.reason.contains("..")));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_escaping_plugin_directory() {
        use std::os::unix::fs::symlink;

        let tmp = tempdir().expect("tempdir");
        let outside = tmp.path().join("outside.sh");
        fs::write(&outside, b"#!/bin/sh\n").expect("write outside");

        let plugin_dir = tmp.path().join("plugins").join("sym-escape");
        fs::create_dir_all(&plugin_dir).expect("mkdir");
        symlink(&outside, plugin_dir.join("run.sh")).expect("create symlink");
        fs::write(
            plugin_dir.join("manifest.json"),
            serde_json::to_string(&json!({
                "id": "sym-escape",
                "name": "Symlink Escape",
                "version": "1.0.0",
                "apiVersion": 1,
                "entry": "run.sh",
                "triggers": [{ "prefix": ["sym"] }]
            }))
            .unwrap(),
        )
        .expect("write manifest");

        let discovered = discover_plugins(&tmp.path().join("plugins")).expect("discover");
        assert_eq!(discovered.len(), 1);
        assert!(matches!(
            &discovered[0],
            DiscoveredPlugin::Invalid(r) if r.reason.contains("escapes plugin directory")
        ));
    }
}
