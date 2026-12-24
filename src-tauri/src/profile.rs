//! Unified `--profile <DIR>` / `PALEX_PROFILE` / `PALEX_DATA_DIR` isolation and
//! platform directory resolution shared across GUI, CLI, and MCP surfaces.

use std::path::{Path, PathBuf};

/// Primary AI-first profile isolation environment variable.
pub const PROFILE_ENV: &str = "PALEX_PROFILE";

/// Backward-compatible legacy data-dir isolation environment variable.
pub const DATA_DIR_ENV: &str = "PALEX_DATA_DIR";

/// Canonical application identifier matching `tauri.conf.json`.
pub const APP_IDENTIFIER: &str = "io.github.nexusyyan.palex";

/// Resolved runtime profile directories and isolation flags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedProfile {
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub log_dir: PathBuf,
    /// `true` when explicitly isolated via `--profile`, `PALEX_PROFILE`, or `PALEX_DATA_DIR`.
    pub isolated: bool,
    /// `true` when resolved via sibling `portable.json`.
    pub portable: bool,
}

/// Returns the first non-empty profile override from `PALEX_PROFILE` or `PALEX_DATA_DIR`.
pub fn resolve_env_profile_override() -> Option<PathBuf> {
    for key in [PROFILE_ENV, DATA_DIR_ENV] {
        if let Ok(raw) = std::env::var(key) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return Some(PathBuf::from(trimmed));
            }
        }
    }
    None
}

/// Returns `true` when `PALEX_PROFILE` or `PALEX_DATA_DIR` is set to a non-empty value.
pub fn is_env_profile_isolated() -> bool {
    resolve_env_profile_override().is_some()
}

/// Resolves the platform default application data directory without requiring a Tauri `App`.
pub fn default_platform_data_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join(APP_IDENTIFIER);
        }
    }

    #[cfg(target_os = "windows")]
    {
        if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
            return PathBuf::from(appdata).join(APP_IDENTIFIER);
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(xdg).join(APP_IDENTIFIER);
        }
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(home)
                .join(".local")
                .join("share")
                .join(APP_IDENTIFIER);
        }
    }

    std::env::temp_dir().join("palex")
}

/// Resolves effective profile paths in strict priority order:
/// 1. Explicit CLI `--profile <DIR>`
/// 2. `PALEX_PROFILE` env var
/// 3. `PALEX_DATA_DIR` env var (legacy alias)
/// 4. Portable mode (`<exe_dir>/portable.json` with `{"portable": true}`)
/// 5. Platform default application data directory
pub fn resolve_profile(cli_profile: Option<&Path>) -> ResolvedProfile {
    if let Some(explicit) = cli_profile.filter(|p| !p.as_os_str().is_empty()) {
        let data_dir = explicit.to_path_buf();
        return ResolvedProfile {
            cache_dir: data_dir.join("cache"),
            log_dir: data_dir.join("logs"),
            data_dir,
            isolated: true,
            portable: false,
        };
    }

    if let Some(env_dir) = resolve_env_profile_override() {
        return ResolvedProfile {
            cache_dir: env_dir.join("cache"),
            log_dir: env_dir.join("logs"),
            data_dir: env_dir,
            isolated: true,
            portable: false,
        };
    }

    if let Ok(exe_path) = std::env::current_exe()
        && let Some(exe_dir) = exe_path.parent()
        && let Some((data_dir, cache_dir)) = crate::resolve_portable_data_dir(exe_dir)
    {
        return ResolvedProfile {
            log_dir: data_dir.join("logs"),
            data_dir,
            cache_dir,
            isolated: false,
            portable: true,
        };
    }

    let data_dir = default_platform_data_dir();
    ResolvedProfile {
        cache_dir: data_dir.join("cache"),
        log_dir: data_dir.join("logs"),
        data_dir,
        isolated: false,
        portable: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_cli_profile_isolates_data_cache_and_logs() {
        let dir = Path::new("/tmp/palex-isolated-profile");
        let resolved = resolve_profile(Some(dir));
        assert!(resolved.isolated);
        assert!(!resolved.portable);
        assert_eq!(resolved.data_dir, dir);
        assert_eq!(resolved.cache_dir, dir.join("cache"));
        assert_eq!(resolved.log_dir, dir.join("logs"));
    }
}
