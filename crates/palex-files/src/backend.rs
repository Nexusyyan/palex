//! Backend trait, file metadata entries, and diagnostic test DTOs for `palex-files`.

use std::fs::Metadata;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use palex_plugin_api::{PluginError, ProviderHealth};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

/// Windows FILETIME ticks (100ns intervals) between 1601-01-01 and 1970-01-01 UTC.
const WINDOWS_TO_UNIX_EPOCH_100NS: u64 = 116_444_736_000_000_000;

/// Single file or folder result produced by a [`FileSearchBackend`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_ms: Option<i64>,
}

impl FileEntry {
    /// Returns the lowercased ASCII/UTF-8 file extension for regular files, if present.
    pub fn extension(&self) -> Option<String> {
        if self.is_dir {
            return None;
        }
        self.path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(str::trim)
            .filter(|ext| !ext.is_empty())
            .map(|ext| ext.to_ascii_lowercase())
    }
}

/// Diagnostic connection test summary returned for Settings -> Extensions -> File Search.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileSearchTestResult {
    pub ok: bool,
    pub backend_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
}

/// Platform-specific or mock file search backend consumed by [`crate::FileSearchProvider`].
#[async_trait]
pub trait FileSearchBackend: Send + Sync {
    /// Human-readable backend name (e.g. `"Everything IPC"`, `"macOS Spotlight (mdfind)"`).
    fn name(&self) -> &str;

    /// Searches files and folders matching `query`, capped to at most `limit` items.
    async fn search(
        &self,
        query: &str,
        limit: usize,
        cancel: CancellationToken,
    ) -> Result<Vec<FileEntry>, PluginError>;

    /// Reports current backend operational health for Settings diagnostics.
    async fn health(&self) -> ProviderHealth;

    /// Executes an active connectivity/smoke check against the backend.
    async fn test_connection(&self) -> FileSearchTestResult;

    /// Updates an optional backend instance selector (used by Windows Everything IPC).
    fn set_instance_name(&self, _instance_name: &str) {}
}

/// Converts a [`SystemTime`] into signed Unix epoch milliseconds.
pub(crate) fn system_time_to_epoch_ms(time: SystemTime) -> Option<i64> {
    match time.duration_since(UNIX_EPOCH) {
        Ok(dur) => i64::try_from(dur.as_millis()).ok(),
        Err(err) => {
            let millis = i64::try_from(err.duration().as_millis()).ok()?;
            millis.checked_neg()
        }
    }
}

/// Builds a [`FileEntry`] from a filesystem path and optional `fs::Metadata`.
pub(crate) fn file_entry_from_path_and_meta(
    path: PathBuf,
    meta: Option<&Metadata>,
) -> Option<FileEntry> {
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .or_else(|| {
            let full = path.to_string_lossy().into_owned();
            if full.is_empty() { None } else { Some(full) }
        })?;
    if name.is_empty() {
        return None;
    }

    let is_dir = meta.is_some_and(Metadata::is_dir);
    let size_bytes = meta.and_then(|m| if m.is_dir() { None } else { Some(m.len()) });
    let modified_ms = meta
        .and_then(|m| m.modified().ok())
        .and_then(system_time_to_epoch_ms);

    Some(FileEntry {
        name,
        path,
        is_dir,
        size_bytes,
        modified_ms,
    })
}

/// Converts a Win32 `FILETIME` (`dwLowDateTime`, `dwHighDateTime`) to Unix epoch milliseconds.
///
/// Returns `None` for sentinel zero / `u64::MAX` values or timestamps predating 1970-01-01 UTC.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn filetime_to_epoch_ms(low: u32, high: u32) -> Option<i64> {
    let ticks = (u64::from(high) << 32) | u64::from(low);
    if ticks == 0 || ticks == u64::MAX {
        return None;
    }
    let unix_100ns = ticks.checked_sub(WINDOWS_TO_UNIX_EPOCH_100NS)?;
    i64::try_from(unix_100ns / 10_000).ok()
}

/// Joins an Everything IPC `Path` parent string with `FileName`, guarding bare drive roots
/// such as `"C:"` so they become `"C:\\file"` instead of drive-relative `"C:file"`.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn join_everything_path(parent: &str, name: &str) -> PathBuf {
    let trimmed_parent = parent.trim();
    if trimmed_parent.is_empty() {
        return PathBuf::from(name);
    }
    if trimmed_parent.ends_with(':') {
        return PathBuf::from(format!("{trimmed_parent}\\{name}"));
    }
    if trimmed_parent.ends_with('\\') || trimmed_parent.ends_with('/') {
        return PathBuf::from(format!("{trimmed_parent}{name}"));
    }
    PathBuf::from(trimmed_parent).join(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn file_search_test_result_serializes_as_camel_case() {
        let dto = FileSearchTestResult {
            ok: true,
            backend_name: "Everything IPC".to_string(),
            version: Some("1.5.0.1383".to_string()),
            message: "Connected".to_string(),
            latency_ms: Some(4),
        };
        let encoded = serde_json::to_value(&dto).expect("serialize test result");
        assert_eq!(encoded["ok"], true);
        assert_eq!(encoded["backendName"], "Everything IPC");
        assert_eq!(encoded["version"], "1.5.0.1383");
        assert_eq!(encoded["message"], "Connected");
        assert_eq!(encoded["latencyMs"], 4);

        let decoded: FileSearchTestResult =
            serde_json::from_value(encoded).expect("deserialize test result");
        assert_eq!(decoded, dto);
    }

    #[test]
    fn filetime_conversion_handles_epoch_modern_and_sentinels() {
        assert_eq!(filetime_to_epoch_ms(0, 0), None);
        assert_eq!(filetime_to_epoch_ms(u32::MAX, u32::MAX), None);

        let unix_epoch_low = WINDOWS_TO_UNIX_EPOCH_100NS as u32;
        let unix_epoch_high = (WINDOWS_TO_UNIX_EPOCH_100NS >> 32) as u32;
        assert_eq!(filetime_to_epoch_ms(unix_epoch_low, unix_epoch_high), Some(0));

        let sample_ms: u64 = 1_700_000_000_123;
        let sample_ticks = WINDOWS_TO_UNIX_EPOCH_100NS + sample_ms * 10_000;
        assert_eq!(
            filetime_to_epoch_ms(sample_ticks as u32, (sample_ticks >> 32) as u32),
            Some(sample_ms as i64)
        );
    }

    #[test]
    fn join_everything_path_handles_drive_roots_and_nested_dirs() {
        assert_eq!(join_everything_path("", "C:"), PathBuf::from("C:"));
        assert_eq!(
            join_everything_path("C:", "Windows"),
            PathBuf::from(r"C:\Windows")
        );
        assert_eq!(
            join_everything_path(r"C:\", "pagefile.sys"),
            PathBuf::from(r"C:\pagefile.sys")
        );
        let nested = join_everything_path(r"C:\Users\Alice", "report.pdf");
        assert!(nested.to_string_lossy().ends_with("report.pdf"));
    }

    #[test]
    fn system_time_conversion_works_for_valid_times() {
        let t = UNIX_EPOCH + Duration::from_millis(1_760_000_000_456);
        assert_eq!(system_time_to_epoch_ms(t), Some(1_760_000_000_456));
    }

    #[test]
    fn file_entry_extension_returns_lowercase_for_files_and_none_for_dirs() {
        let file = FileEntry {
            name: "Report.PDF".to_string(),
            path: PathBuf::from("/tmp/Report.PDF"),
            is_dir: false,
            size_bytes: Some(128),
            modified_ms: None,
        };
        assert_eq!(file.extension().as_deref(), Some("pdf"));

        let dir = FileEntry {
            name: "Archive.d".to_string(),
            path: PathBuf::from("/tmp/Archive.d"),
            is_dir: true,
            size_bytes: None,
            modified_ms: None,
        };
        assert_eq!(dir.extension(), None);
    }
}
