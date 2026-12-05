//! Cross-platform GitHub Releases self-updater with mandatory SHA-256 verification
//! and rollback-safe atomic binary/bundle swap for macOS and Windows (including Portable Mode).

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

/// Default GitHub Releases latest endpoint for Palex.
pub const DEFAULT_UPDATE_API_URL: &str =
    "https://api.github.com/repos/Nexusyyan/palex/releases/latest";

/// Default GitHub Releases web page fallback URL.
pub const DEFAULT_RELEASES_PAGE_URL: &str = "https://github.com/Nexusyyan/palex/releases";

/// Optional environment variable overriding the update API URL (strictly for automated tests).
pub const UPDATE_API_URL_ENV: &str = "PALEX_UPDATE_API_URL";

/// Maximum accepted release artifact download size (100 MiB).
pub const MAX_UPDATE_ARTIFACT_BYTES: u64 = 100 * 1024 * 1024;

/// Maximum accepted `SHA256SUMS.txt` manifest size (256 KiB).
const MAX_CHECKSUMS_BYTES: usize = 256 * 1024;

const CHECK_TIMEOUT: Duration = Duration::from_secs(12);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(180);
const PROGRESS_THROTTLE: Duration = Duration::from_millis(120);

const ALLOWED_GITHUB_HOSTS: &[&str] = &[
    "github.com",
    "api.github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "uploads.github.com",
];

/// Current lifecycle phase of the in-app updater, matching `src/types/ipc.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdatePhase {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available,
    Downloading,
    Verifying,
    Installing,
    Error,
}

/// CamelCase updater state snapshot sent over IPC and `palex://update-status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStatusDto {
    pub phase: UpdatePhase,
    pub current_version: String,
    pub latest_version: Option<String>,
    pub release_tag: Option<String>,
    pub release_url: Option<String>,
    pub release_notes: Option<String>,
    pub published_at: Option<String>,
    pub asset_name: Option<String>,
    pub asset_size: Option<u64>,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub can_self_install: bool,
    pub checked_at_ms: Option<u64>,
    pub message: Option<String>,
}

impl UpdateStatusDto {
    pub fn idle(current_version: impl Into<String>) -> Self {
        Self {
            phase: UpdatePhase::Idle,
            current_version: current_version.into(),
            latest_version: None,
            release_tag: None,
            release_url: Some(DEFAULT_RELEASES_PAGE_URL.to_string()),
            release_notes: None,
            published_at: None,
            asset_name: None,
            asset_size: None,
            downloaded_bytes: 0,
            total_bytes: None,
            can_self_install: false,
            checked_at_ms: None,
            message: None,
        }
    }
}

/// Parsed semantic version `(major, minor, patch, optional_prerelease)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub prerelease: Option<String>,
}

/// Parses a `vX.Y.Z` or `X.Y.Z[-prerelease]` version string.
pub fn parse_semver(raw: &str) -> Option<SemVer> {
    let trimmed = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    let without_build = trimmed.split('+').next()?.trim();
    let (core, pre) = match without_build.split_once('-') {
        Some((c, p)) if !p.trim().is_empty() => (c, Some(p.trim().to_string())),
        Some(_) => return None,
        None => (without_build, None),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(SemVer {
        major,
        minor,
        patch,
        prerelease: pre,
    })
}

/// Returns `true` when `candidate` is strictly newer than `current` under SemVer ordering.
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    let (Some(cur), Some(cand)) = (parse_semver(current), parse_semver(candidate)) else {
        return false;
    };
    let core_ord = (cand.major, cand.minor, cand.patch).cmp(&(cur.major, cur.minor, cur.patch));
    if core_ord != std::cmp::Ordering::Equal {
        return core_ord == std::cmp::Ordering::Greater;
    }
    match (&cur.prerelease, &cand.prerelease) {
        (Some(_), None) => true,
        (None, Some(_)) | (None, None) => false,
        (Some(cur_pre), Some(cand_pre)) => cand_pre > cur_pre,
    }
}

/// Returns the expected GitHub Release artifact filename for the current target platform.
pub fn expected_platform_asset_name(tag: &str) -> Option<String> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        Some(format!("palex-{tag}-aarch64-macos.zip"))
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        Some(format!("palex-{tag}-x86_64-windows.exe"))
    }
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    )))]
    {
        let _ = tag;
        None
    }
}

/// Validates that a release download or API URL uses HTTPS on an allowlisted GitHub host
/// (or loopback HTTP strictly when `allow_loopback` is enabled by test configuration).
pub fn validate_release_url(raw: &str, allow_loopback: bool) -> Result<Url, String> {
    let url = Url::parse(raw.trim()).map_err(|err| format!("invalid update URL: {err}"))?;
    let host = url
        .host_str()
        .ok_or_else(|| "update URL is missing a host".to_string())?
        .to_ascii_lowercase();

    if allow_loopback
        && matches!(url.scheme(), "http" | "https")
        && matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1")
    {
        return Ok(url);
    }

    if url.scheme() != "https" {
        return Err("update URL must use HTTPS".to_string());
    }
    if !ALLOWED_GITHUB_HOSTS.contains(&host.as_str()) {
        return Err(format!("update URL host '{host}' is not allowed"));
    }
    Ok(url)
}

/// Parses a `SHA256SUMS.txt` manifest and returns the lowercase 64-hex SHA-256 for `filename`.
pub fn parse_sha256sums(contents: &str, filename: &str) -> Option<String> {
    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let digest = parts.next()?;
        let rest = parts.next()?;
        let candidate_name = rest.trim_start_matches('*').trim_start_matches("./");
        if candidate_name == filename
            && digest.len() == 64
            && digest.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Some(digest.to_ascii_lowercase());
        }
    }
    None
}

/// Resolves the enclosing `.app` bundle directory from a macOS executable path
/// (`.../Palex.app/Contents/MacOS/palex` -> `.../Palex.app`), rejecting dev `target/` paths.
pub fn resolve_macos_app_bundle(exe_path: &Path) -> Option<PathBuf> {
    if is_cargo_target_path(exe_path) {
        return None;
    }
    let macos_dir = exe_path.parent()?;
    if macos_dir.file_name()?.to_str()? != "MacOS" {
        return None;
    }
    let contents_dir = macos_dir.parent()?;
    if contents_dir.file_name()?.to_str()? != "Contents" {
        return None;
    }
    let bundle_dir = contents_dir.parent()?;
    let ext = bundle_dir.extension()?.to_str()?;
    if !ext.eq_ignore_ascii_case("app") {
        return None;
    }
    Some(bundle_dir.to_path_buf())
}

/// Returns `true` when `exe_path` appears to live inside a local Cargo `target/` build tree.
pub fn is_cargo_target_path(exe_path: &Path) -> bool {
    let lower = exe_path.to_string_lossy().to_ascii_lowercase();
    lower.contains("/target/debug/")
        || lower.contains("/target/release/")
        || lower.contains("\\target\\debug\\")
        || lower.contains("\\target\\release\\")
}

/// Determines whether the current process executable supports safe in-place self-replacement.
pub fn can_self_install_current_exe(exe_path: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        resolve_macos_app_bundle(exe_path).is_some()
    }
    #[cfg(target_os = "windows")]
    {
        !is_cargo_target_path(exe_path)
            && exe_path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = exe_path;
        false
    }
}

/// Generates a rollback-safe POSIX shell script to replace a macOS `.app` bundle after PID exit.
pub fn build_macos_swap_script(
    old_pid: u32,
    staged_app: &Path,
    target_app: &Path,
    staging_root: &Path,
) -> String {
    let staged = shell_single_quote(&staged_app.to_string_lossy());
    let target = shell_single_quote(&target_app.to_string_lossy());
    let backup = shell_single_quote(&format!("{}.palex-backup", target_app.to_string_lossy()));
    let cleanup = shell_single_quote(&staging_root.to_string_lossy());
    format!(
        "#!/bin/sh\n\
         set -u\n\
         OLD_PID={old_pid}\n\
         STAGED_APP={staged}\n\
         TARGET_APP={target}\n\
         BACKUP_APP={backup}\n\
         STAGING_ROOT={cleanup}\n\
         i=0\n\
         while kill -0 \"$OLD_PID\" 2>/dev/null && [ \"$i\" -lt 100 ]; do\n\
           sleep 0.1\n\
           i=$((i + 1))\n\
         done\n\
         rm -rf \"$BACKUP_APP\"\n\
         if ! mv \"$TARGET_APP\" \"$BACKUP_APP\"; then\n\
           exit 1\n\
         fi\n\
         if mv \"$STAGED_APP\" \"$TARGET_APP\" 2>/dev/null || /usr/bin/ditto \"$STAGED_APP\" \"$TARGET_APP\"; then\n\
           rm -rf \"$BACKUP_APP\" \"$STAGING_ROOT\"\n\
           /usr/bin/open -n \"$TARGET_APP\"\n\
         else\n\
           rm -rf \"$TARGET_APP\"\n\
           mv \"$BACKUP_APP\" \"$TARGET_APP\" 2>/dev/null || true\n\
           /usr/bin/open -n \"$TARGET_APP\"\n\
           exit 1\n\
         fi\n"
    )
}

/// Generates a rollback-safe PowerShell script to swap `palex.exe` in place after PID exit.
///
/// Preserves sibling `portable.json` and `./palex-data/` untouched.
pub fn build_windows_swap_script(
    old_pid: u32,
    staged_exe: &Path,
    target_exe: &Path,
    staging_root: &Path,
) -> String {
    let staged = ps_single_quote(&staged_exe.to_string_lossy());
    let target = ps_single_quote(&target_exe.to_string_lossy());
    let backup = ps_single_quote(&format!("{}.bak", target_exe.to_string_lossy()));
    let work_dir = ps_single_quote(
        &target_exe
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_string_lossy(),
    );
    let cleanup = ps_single_quote(&staging_root.to_string_lossy());
    format!(
        "$ErrorActionPreference = 'Stop'\n\
         $oldPid = {old_pid}\n\
         $staged = {staged}\n\
         $target = {target}\n\
         $backup = {backup}\n\
         $workDir = {work_dir}\n\
         $cleanup = {cleanup}\n\
         for ($i = 0; $i -lt 100; $i++) {{\n\
           if (-not (Get-Process -Id $oldPid -ErrorAction SilentlyContinue)) {{ break }}\n\
           Start-Sleep -Milliseconds 150\n\
         }}\n\
         Start-Sleep -Milliseconds 200\n\
         try {{\n\
           if (Test-Path -LiteralPath $backup) {{ Remove-Item -LiteralPath $backup -Force -ErrorAction SilentlyContinue }}\n\
           Move-Item -LiteralPath $target -Destination $backup -Force\n\
           Move-Item -LiteralPath $staged -Destination $target -Force\n\
           Remove-Item -LiteralPath $backup -Force -ErrorAction SilentlyContinue\n\
           Remove-Item -LiteralPath $cleanup -Recurse -Force -ErrorAction SilentlyContinue\n\
           Start-Process -FilePath $target -WorkingDirectory $workDir\n\
         }} catch {{\n\
           if ((-not (Test-Path -LiteralPath $target)) -and (Test-Path -LiteralPath $backup)) {{\n\
             Move-Item -LiteralPath $backup -Destination $target -Force -ErrorAction SilentlyContinue\n\
           }}\n\
           Start-Process -FilePath $target -WorkingDirectory $workDir -ErrorAction SilentlyContinue\n\
           exit 1\n\
         }}\n"
    )
}

fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn ps_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn sanitize_tag_for_path(tag: &str) -> String {
    let cleaned: String = tag
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    if cleaned.is_empty() {
        "latest".to_string()
    } else {
        cleaned
    }
}

fn truncate_release_notes(raw: Option<String>) -> Option<String> {
    let trimmed = raw?.trim().to_string();
    if trimmed.is_empty() {
        return None;
    }
    const MAX_CHARS: usize = 2400;
    if trimmed.chars().count() <= MAX_CHARS {
        Some(trimmed)
    } else {
        let truncated: String = trimmed.chars().take(MAX_CHARS).collect();
        Some(format!("{truncated}..."))
    }
}

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Debug, Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

#[derive(Debug, Clone)]
struct PendingRelease {
    tag: String,
    version: String,
    release_url: String,
    asset_name: Option<String>,
    asset_url: Option<String>,
    asset_size: Option<u64>,
    checksums_url: Option<String>,
}

/// Verified downloaded release artifact ready for atomic OS swap.
#[derive(Debug, Clone)]
pub struct VerifiedArtifact {
    pub tag: String,
    pub version: String,
    pub asset_name: String,
    pub artifact_path: PathBuf,
    pub staging_dir: PathBuf,
    pub expected_sha256: String,
}

/// Callback invoked whenever updater state changes or download progress advances.
pub type UpdateEmitFn = Arc<dyn Fn(&UpdateStatusDto) + Send + Sync>;

/// Outbound HTTP transport mode tried in priority order by [`UpdateManager`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdaterTransportMode {
    /// Uses live OS system proxy settings (Windows Internet Settings / macOS SCDynamicStore)
    /// and standard proxy environment variables (`HTTPS_PROXY`, `ALL_PROXY`, `HTTP_PROXY`).
    SystemProxy,
    /// Bypasses system and environment proxies (`reqwest::ClientBuilder::no_proxy()`).
    Direct,
}

/// Resolves the ordered outbound transport channels for an updater request.
///
/// Loopback test targets always bypass host proxies so local E2E mock servers never route
/// through an active OS proxy. Production requests prefer live system/env proxies when
/// present and automatically fall back to direct connections if the proxy is unreachable.
pub fn resolve_updater_transports(
    allow_loopback: bool,
    proxy_configured: bool,
) -> Vec<UpdaterTransportMode> {
    if allow_loopback {
        return vec![UpdaterTransportMode::Direct];
    }
    if proxy_configured {
        vec![
            UpdaterTransportMode::SystemProxy,
            UpdaterTransportMode::Direct,
        ]
    } else {
        vec![UpdaterTransportMode::Direct]
    }
}

fn should_retry_on_fallback_status(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 407 | 502 | 503 | 504)
}

fn has_env_proxy() -> bool {
    [
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ]
    .iter()
    .any(|key| {
        std::env::var(key)
            .ok()
            .is_some_and(|val| !val.trim().is_empty())
    })
}

#[cfg(target_os = "windows")]
fn has_windows_system_proxy() -> bool {
    use std::ptr;

    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, REG_DWORD, REG_SZ, RegCloseKey, RegOpenKeyExW,
        RegQueryValueExW,
    };

    let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings\0"
        .encode_utf16()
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
        return false;
    }

    let enable_name: Vec<u16> = "ProxyEnable\0".encode_utf16().collect();
    let mut enabled_val: u32 = 0;
    let mut enabled_len = std::mem::size_of::<u32>() as u32;
    let mut reg_type: u32 = 0;
    // SAFETY: `hkey` is live and `enabled_val` is 4 writable bytes.
    let enable_ok = unsafe {
        RegQueryValueExW(
            hkey,
            enable_name.as_ptr(),
            ptr::null(),
            &mut reg_type,
            (&mut enabled_val as *mut u32).cast::<u8>(),
            &mut enabled_len,
        )
    } == ERROR_SUCCESS
        && reg_type == REG_DWORD
        && enabled_val != 0;

    let mut has_server = false;
    if enable_ok {
        let server_name: Vec<u16> = "ProxyServer\0".encode_utf16().collect();
        let mut server_type: u32 = 0;
        let mut server_len: u32 = 0;
        // SAFETY: Query required byte size for `ProxyServer` string value.
        let size_ok = unsafe {
            RegQueryValueExW(
                hkey,
                server_name.as_ptr(),
                ptr::null(),
                &mut server_type,
                ptr::null_mut(),
                &mut server_len,
            )
        } == ERROR_SUCCESS
            && server_type == REG_SZ
            && server_len > 2;
        if size_ok && server_len <= 4096 {
            let mut buf = vec![0u16; (server_len as usize).div_ceil(2)];
            let mut actual_len = (buf.len() * 2) as u32;
            // SAFETY: `buf` has `actual_len` writable bytes.
            if unsafe {
                RegQueryValueExW(
                    hkey,
                    server_name.as_ptr(),
                    ptr::null(),
                    &mut server_type,
                    buf.as_mut_ptr().cast::<u8>(),
                    &mut actual_len,
                )
            } == ERROR_SUCCESS
            {
                let units = (actual_len as usize / 2).min(buf.len());
                let raw = String::from_utf16_lossy(&buf[..units]);
                has_server = !raw.trim_matches('\0').trim().is_empty();
            }
        }
    }

    // SAFETY: Closes the registry handle opened above once.
    unsafe {
        let _ = RegCloseKey(hkey);
    }

    enable_ok && has_server
}

fn has_configured_system_or_env_proxy() -> bool {
    if has_env_proxy() {
        return true;
    }
    #[cfg(target_os = "windows")]
    {
        has_windows_system_proxy()
    }
    #[cfg(target_os = "macos")]
    {
        // Let reqwest's `system-proxy` inspect SCDynamicStore on demand, falling back to Direct.
        true
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        false
    }
}

fn build_updater_client(
    current_version: &str,
    mode: UpdaterTransportMode,
) -> Result<Client, String> {
    let mut builder = Client::builder()
        .user_agent(format!("palex/{current_version}"))
        .connect_timeout(CONNECT_TIMEOUT)
        .redirect(reqwest::redirect::Policy::limited(5));
    if mode == UpdaterTransportMode::Direct {
        builder = builder.no_proxy();
    }
    builder
        .build()
        .map_err(|err| format!("failed to initialize updater HTTP client: {err}"))
}

/// Thread-safe desktop updater manager owned by `DesktopState`.
pub struct UpdateManager {
    current_version: String,
    api_url: String,
    allow_loopback: bool,
    updates_root: PathBuf,
    status: RwLock<UpdateStatusDto>,
    pending: Mutex<Option<PendingRelease>>,
    busy: AtomicBool,
}

struct BusyGuard<'a>(&'a AtomicBool);

impl<'a> BusyGuard<'a> {
    fn try_acquire(flag: &'a AtomicBool) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self(flag))
    }
}

impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl UpdateManager {
    /// Creates an updater targeting the canonical GitHub Releases API (or `PALEX_UPDATE_API_URL` in tests).
    pub fn new(current_version: impl Into<String>, cache_dir: Option<PathBuf>) -> Self {
        let env_override = std::env::var(UPDATE_API_URL_ENV)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let (api_url, allow_loopback) = match env_override {
            Some(url) => (url, true),
            None => (DEFAULT_UPDATE_API_URL.to_string(), false),
        };
        let updates_root = cache_dir
            .unwrap_or_else(std::env::temp_dir)
            .join("updates");
        Self::with_config(current_version, api_url, allow_loopback, updates_root)
    }

    /// Creates an updater with explicit endpoint and staging root (used by E2E tests).
    pub fn with_config(
        current_version: impl Into<String>,
        api_url: impl Into<String>,
        allow_loopback: bool,
        updates_root: PathBuf,
    ) -> Self {
        let current_version = current_version.into();

        Self {
            status: RwLock::new(UpdateStatusDto::idle(current_version.clone())),
            current_version,
            api_url: api_url.into(),
            allow_loopback,
            updates_root,
            pending: Mutex::new(None),
            busy: AtomicBool::new(false),
        }
    }

    async fn send_get_with_fallback(
        &self,
        url: &Url,
        accept: Option<&str>,
        timeout: Duration,
        preferred_mode: Option<UpdaterTransportMode>,
        err_prefix: &str,
    ) -> Result<(reqwest::Response, UpdaterTransportMode), String> {
        let channels = match preferred_mode {
            Some(UpdaterTransportMode::Direct) => vec![UpdaterTransportMode::Direct],
            Some(UpdaterTransportMode::SystemProxy) if !self.allow_loopback => vec![
                UpdaterTransportMode::SystemProxy,
                UpdaterTransportMode::Direct,
            ],
            _ => resolve_updater_transports(
                self.allow_loopback,
                has_configured_system_or_env_proxy(),
            ),
        };

        let mut last_err: Option<String> = None;
        for (idx, mode) in channels.iter().copied().enumerate() {
            let has_fallback = idx + 1 < channels.len();
            let client = match build_updater_client(&self.current_version, mode) {
                Ok(c) => c,
                Err(err) => {
                    last_err = Some(err);
                    if has_fallback {
                        continue;
                    }
                    break;
                }
            };

            let mut req = client.get(url.clone()).timeout(timeout);
            if let Some(header_val) = accept {
                req = req.header("Accept", header_val);
            }

            match req.send().await {
                Ok(resp) => {
                    if has_fallback && should_retry_on_fallback_status(resp.status()) {
                        last_err = Some(format!(
                            "{err_prefix}: HTTP {} via {:?}",
                            resp.status().as_u16(),
                            mode
                        ));
                        continue;
                    }
                    return Ok((resp, mode));
                }
                Err(err) => {
                    last_err = Some(format!("{err_prefix}: {err}"));
                    if has_fallback {
                        continue;
                    }
                }
            }
        }

        Err(last_err.unwrap_or_else(|| format!("{err_prefix}: no transport channel available")))
    }

    /// Returns the latest cached [`UpdateStatusDto`].
    pub fn status(&self) -> UpdateStatusDto {
        self.status
            .read()
            .map(|s| s.clone())
            .unwrap_or_else(|_| UpdateStatusDto::idle(self.current_version.clone()))
    }

    /// Returns the current release HTML URL (or canonical GitHub Releases page).
    pub fn release_page_url(&self) -> String {
        self.status()
            .release_url
            .filter(|u| validate_release_url(u, self.allow_loopback).is_ok())
            .unwrap_or_else(|| DEFAULT_RELEASES_PAGE_URL.to_string())
    }

    fn set_status(&self, next: UpdateStatusDto, emit: Option<&UpdateEmitFn>) {
        if let Ok(mut guard) = self.status.write() {
            *guard = next.clone();
        }
        if let Some(cb) = emit {
            cb(&next);
        }
    }

    /// Queries GitHub Releases `/latest`, compares SemVer, and updates cached status.
    pub async fn check_for_updates(
        &self,
        emit: Option<UpdateEmitFn>,
    ) -> Result<UpdateStatusDto, String> {
        let Some(_guard) = BusyGuard::try_acquire(&self.busy) else {
            return Ok(self.status());
        };

        let mut checking = self.status();
        checking.phase = UpdatePhase::Checking;
        checking.message = None;
        checking.downloaded_bytes = 0;
        checking.total_bytes = None;
        self.set_status(checking, emit.as_ref());

        match self.fetch_latest_release().await {
            Ok((next_status, pending)) => {
                if let Ok(mut guard) = self.pending.lock() {
                    *guard = pending;
                }
                self.set_status(next_status.clone(), emit.as_ref());
                Ok(next_status)
            }
            Err(err) => {
                let mut failed = self.status();
                failed.phase = UpdatePhase::Error;
                failed.checked_at_ms = Some(now_epoch_ms());
                failed.message = Some(err.clone());
                self.set_status(failed, emit.as_ref());
                Err(err)
            }
        }
    }

    async fn fetch_latest_release(&self) -> Result<(UpdateStatusDto, Option<PendingRelease>), String> {
        let api_url = validate_release_url(&self.api_url, self.allow_loopback)?;
        let (resp, _mode) = self
            .send_get_with_fallback(
                &api_url,
                Some("application/vnd.github+json"),
                CHECK_TIMEOUT,
                None,
                "failed to contact update server",
            )
            .await?;

        if !resp.status().is_success() {
            return Err(format!(
                "update server returned HTTP {}",
                resp.status().as_u16()
            ));
        }

        let release: GitHubRelease = resp
            .json()
            .await
            .map_err(|err| format!("failed to parse release metadata: {err}"))?;

        if release.draft || release.prerelease {
            return Ok((
                UpdateStatusDto {
                    phase: UpdatePhase::UpToDate,
                    current_version: self.current_version.clone(),
                    latest_version: Some(self.current_version.clone()),
                    release_tag: None,
                    release_url: Some(DEFAULT_RELEASES_PAGE_URL.to_string()),
                    release_notes: None,
                    published_at: None,
                    asset_name: None,
                    asset_size: None,
                    downloaded_bytes: 0,
                    total_bytes: None,
                    can_self_install: false,
                    checked_at_ms: Some(now_epoch_ms()),
                    message: None,
                },
                None,
            ));
        }

        let tag = release.tag_name.trim().to_string();
        let parsed = parse_semver(&tag)
            .ok_or_else(|| format!("release tag '{tag}' is not a valid SemVer tag"))?;
        let normalized_version = match parsed.prerelease {
            Some(pre) => format!("{}.{}.{}-{pre}", parsed.major, parsed.minor, parsed.patch),
            None => format!("{}.{}.{}", parsed.major, parsed.minor, parsed.patch),
        };
        let release_url = if validate_release_url(&release.html_url, self.allow_loopback).is_ok() {
            release.html_url.clone()
        } else {
            format!("{DEFAULT_RELEASES_PAGE_URL}/tag/{tag}")
        };

        let checked_at = now_epoch_ms();
        if !is_newer_version(&self.current_version, &tag) {
            return Ok((
                UpdateStatusDto {
                    phase: UpdatePhase::UpToDate,
                    current_version: self.current_version.clone(),
                    latest_version: Some(normalized_version),
                    release_tag: Some(tag),
                    release_url: Some(release_url),
                    release_notes: truncate_release_notes(release.body),
                    published_at: release.published_at,
                    asset_name: None,
                    asset_size: None,
                    downloaded_bytes: 0,
                    total_bytes: None,
                    can_self_install: false,
                    checked_at_ms: Some(checked_at),
                    message: None,
                },
                None,
            ));
        }

        let expected_asset = expected_platform_asset_name(&tag);
        let matched_asset = expected_asset.as_ref().and_then(|wanted| {
            release
                .assets
                .iter()
                .find(|asset| asset.name == *wanted)
        });
        let checksums_asset = release
            .assets
            .iter()
            .find(|asset| asset.name == "SHA256SUMS.txt");

        let asset_url = matched_asset
            .map(|a| a.browser_download_url.clone())
            .filter(|u| validate_release_url(u, self.allow_loopback).is_ok());
        let checksums_url = checksums_asset
            .map(|a| a.browser_download_url.clone())
            .filter(|u| validate_release_url(u, self.allow_loopback).is_ok());

        let exe_ok = std::env::current_exe()
            .ok()
            .is_some_and(|p| can_self_install_current_exe(&p));
        let can_self_install = exe_ok && asset_url.is_some() && checksums_url.is_some();

        let pending = PendingRelease {
            tag: tag.clone(),
            version: normalized_version.clone(),
            release_url: release_url.clone(),
            asset_name: matched_asset.map(|a| a.name.clone()),
            asset_url,
            asset_size: matched_asset.map(|a| a.size),
            checksums_url,
        };

        Ok((
            UpdateStatusDto {
                phase: UpdatePhase::Available,
                current_version: self.current_version.clone(),
                latest_version: Some(normalized_version),
                release_tag: Some(tag),
                release_url: Some(release_url),
                release_notes: truncate_release_notes(release.body),
                published_at: release.published_at,
                asset_name: pending.asset_name.clone(),
                asset_size: pending.asset_size,
                downloaded_bytes: 0,
                total_bytes: pending.asset_size,
                can_self_install,
                checked_at_ms: Some(checked_at),
                message: None,
            },
            Some(pending),
        ))
    }

    /// Downloads the pending release artifact and verifies its SHA-256 digest against `SHA256SUMS.txt`.
    pub async fn download_and_verify(
        &self,
        emit: Option<UpdateEmitFn>,
    ) -> Result<VerifiedArtifact, String> {
        let Some(_guard) = BusyGuard::try_acquire(&self.busy) else {
            return Err("an update check or download is already in progress".to_string());
        };

        let pending = self
            .pending
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .ok_or_else(|| "no available update cached; run Check for Updates first".to_string())?;

        match self.download_and_verify_inner(&pending, emit.as_ref()).await {
            Ok(artifact) => Ok(artifact),
            Err(err) => {
                let mut failed = self.status();
                failed.phase = UpdatePhase::Error;
                failed.message = Some(err.clone());
                self.set_status(failed, emit.as_ref());
                Err(err)
            }
        }
    }

    async fn download_and_verify_inner(
        &self,
        pending: &PendingRelease,
        emit: Option<&UpdateEmitFn>,
    ) -> Result<VerifiedArtifact, String> {
        let asset_name = pending
            .asset_name
            .as_ref()
            .ok_or_else(|| "no compatible installer asset was found for this platform".to_string())?;
        let asset_url_raw = pending
            .asset_url
            .as_ref()
            .ok_or_else(|| "update asset download URL is missing or invalid".to_string())?;
        let checksums_url_raw = pending
            .checksums_url
            .as_ref()
            .ok_or_else(|| "release is missing SHA256SUMS.txt integrity manifest".to_string())?;

        let asset_url = validate_release_url(asset_url_raw, self.allow_loopback)?;
        let checksums_url = validate_release_url(checksums_url_raw, self.allow_loopback)?;

        // 1. Fetch and parse SHA256SUMS.txt first so we never accept unverified bytes.
        let mut downloading = self.status();
        downloading.phase = UpdatePhase::Downloading;
        downloading.downloaded_bytes = 0;
        downloading.total_bytes = pending.asset_size;
        downloading.message = None;
        self.set_status(downloading, emit);

        let (sums_resp, active_mode) = self
            .send_get_with_fallback(
                &checksums_url,
                None,
                CHECK_TIMEOUT,
                None,
                "failed to download SHA256SUMS.txt",
            )
            .await?;
        if !sums_resp.status().is_success() {
            return Err(format!(
                "SHA256SUMS.txt request returned HTTP {}",
                sums_resp.status().as_u16()
            ));
        }
        let sums_bytes = sums_resp
            .bytes()
            .await
            .map_err(|err| format!("failed to read SHA256SUMS.txt: {err}"))?;
        if sums_bytes.len() > MAX_CHECKSUMS_BYTES {
            return Err("SHA256SUMS.txt exceeds maximum allowed size".to_string());
        }
        let sums_text = String::from_utf8_lossy(&sums_bytes);
        let expected_sha256 = parse_sha256sums(&sums_text, asset_name)
            .ok_or_else(|| format!("SHA256SUMS.txt does not contain a checksum for '{asset_name}'"))?;

        // 2. Prepare clean staging directory under cache_dir/updates/<tag>.
        let staging_dir = self.updates_root.join(sanitize_tag_for_path(&pending.tag));
        let _ = fs::remove_dir_all(&staging_dir);
        fs::create_dir_all(&staging_dir)
            .map_err(|err| format!("failed to create update staging directory: {err}"))?;

        let part_path = staging_dir.join(format!("{asset_name}.part"));
        let final_path = staging_dir.join(asset_name);

        // 3. Stream download with hard size cap and incremental SHA-256 hashing.
        let (mut resp, _download_mode) = self
            .send_get_with_fallback(
                &asset_url,
                None,
                DOWNLOAD_TIMEOUT,
                Some(active_mode),
                "failed to download update artifact",
            )
            .await?;
        if !resp.status().is_success() {
            return Err(format!(
                "update download returned HTTP {}",
                resp.status().as_u16()
            ));
        }
        let total_bytes = resp.content_length().or(pending.asset_size);
        if let Some(total) = total_bytes
            && total > MAX_UPDATE_ARTIFACT_BYTES
        {
            return Err("update artifact exceeds 100 MiB safety limit".to_string());
        }

        let mut file = File::create(&part_path)
            .map_err(|err| format!("failed to create staged update file: {err}"))?;
        let mut hasher = Sha256::new();
        let mut downloaded: u64 = 0;
        let mut last_emit = Instant::now() - PROGRESS_THROTTLE;

        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|err| format!("download stream interrupted: {err}"))?
        {
            downloaded = downloaded.saturating_add(chunk.len() as u64);
            if downloaded > MAX_UPDATE_ARTIFACT_BYTES {
                drop(file);
                let _ = fs::remove_file(&part_path);
                return Err("update artifact exceeded 100 MiB safety limit".to_string());
            }
            file.write_all(&chunk)
                .map_err(|err| format!("failed writing update chunk to disk: {err}"))?;
            hasher.update(&chunk);

            if last_emit.elapsed() >= PROGRESS_THROTTLE {
                let mut progress = self.status();
                progress.phase = UpdatePhase::Downloading;
                progress.downloaded_bytes = downloaded;
                progress.total_bytes = total_bytes;
                self.set_status(progress, emit);
                last_emit = Instant::now();
            }
        }
        file.flush()
            .map_err(|err| format!("failed flushing staged update file: {err}"))?;
        drop(file);

        // 4. Verify SHA-256 digest before renaming into place.
        let mut verifying = self.status();
        verifying.phase = UpdatePhase::Verifying;
        verifying.downloaded_bytes = downloaded;
        verifying.total_bytes = total_bytes.or(Some(downloaded));
        self.set_status(verifying, emit);

        let actual_sha256 = hex_lower(&hasher.finalize());
        if actual_sha256 != expected_sha256 {
            let _ = fs::remove_file(&part_path);
            return Err(format!(
                "SHA-256 checksum mismatch for {asset_name} (expected {expected_sha256}, got {actual_sha256})"
            ));
        }

        fs::rename(&part_path, &final_path)
            .map_err(|err| format!("failed to finalize staged update artifact: {err}"))?;

        Ok(VerifiedArtifact {
            tag: pending.tag.clone(),
            version: pending.version.clone(),
            asset_name: asset_name.clone(),
            artifact_path: final_path,
            staging_dir,
            expected_sha256,
        })
    }

    /// Marks the updater phase as `Installing` before spawning the platform swap helper.
    pub fn mark_installing(&self, emit: Option<&UpdateEmitFn>) {
        let mut next = self.status();
        next.phase = UpdatePhase::Installing;
        next.message = None;
        self.set_status(next, emit);
    }

    /// Marks an installation failure cleanly so the UI can surface the message and GitHub fallback.
    pub fn mark_error(&self, message: String, emit: Option<&UpdateEmitFn>) {
        let mut next = self.status();
        next.phase = UpdatePhase::Error;
        next.message = Some(message);
        self.set_status(next, emit);
    }

    /// Returns the release URL cached on the pending release, if any.
    pub fn pending_release_url(&self) -> Option<String> {
        self.pending
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|p| p.release_url.clone()))
    }
}

/// Validates the verified artifact and spawns a detached OS swap-and-relaunch helper.
///
/// The caller MUST shut down `DesktopState` and exit the process immediately after this returns `Ok(())`.
pub fn stage_and_spawn_self_replace(artifact: &VerifiedArtifact) -> Result<(), String> {
    let current_exe = std::env::current_exe()
        .map_err(|err| format!("failed to resolve current executable path: {err}"))?;

    #[cfg(target_os = "macos")]
    {
        stage_and_spawn_macos(&current_exe, artifact)
    }
    #[cfg(target_os = "windows")]
    {
        stage_and_spawn_windows(&current_exe, artifact)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = (&current_exe, artifact);
        Err("automatic in-place install is not supported on this platform; please download from GitHub Releases".to_string())
    }
}

#[cfg(target_os = "macos")]
fn stage_and_spawn_macos(current_exe: &Path, artifact: &VerifiedArtifact) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command, Stdio};

    let target_app = resolve_macos_app_bundle(current_exe).ok_or_else(|| {
        "in-place update requires running from an installed Palex.app bundle".to_string()
    })?;
    let parent_dir = target_app
        .parent()
        .ok_or_else(|| "cannot resolve parent directory of Palex.app".to_string())?;

    // Verify write permission in parent directory (catches read-only DMG mounts / App Translocation).
    let probe_path = parent_dir.join(format!(".palex-update-probe-{}", std::process::id()));
    File::create(&probe_path).map_err(|err| {
        format!(
            "cannot write to {} ({err}); move Palex.app to /Applications or download manually from GitHub",
            parent_dir.display()
        )
    })?;
    let _ = fs::remove_file(&probe_path);

    let extracted_dir = artifact.staging_dir.join("extracted");
    let _ = fs::remove_dir_all(&extracted_dir);
    fs::create_dir_all(&extracted_dir)
        .map_err(|err| format!("failed to create extraction directory: {err}"))?;

    let status = Command::new("/usr/bin/ditto")
        .args(["-x", "-k"])
        .arg(&artifact.artifact_path)
        .arg(&extracted_dir)
        .stdin(Stdio::null())
        .status()
        .map_err(|err| format!("failed to run ditto to extract update archive: {err}"))?;
    if !status.success() {
        return Err("failed to extract macOS update archive".to_string());
    }

    let staged_app = extracted_dir.join("Palex.app");
    let staged_bin = staged_app.join("Contents").join("MacOS").join("palex");
    if !staged_bin.is_file() {
        return Err("extracted archive is missing Palex.app/Contents/MacOS/palex".to_string());
    }

    let sig_status = Command::new("/usr/bin/codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(&staged_app)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|err| format!("failed to verify macOS app bundle signature: {err}"))?;
    if !sig_status.success() {
        return Err("downloaded Palex.app failed codesign integrity verification".to_string());
    }

    let script_path = artifact.staging_dir.join("apply-update.sh");
    let script_body = build_macos_swap_script(
        std::process::id(),
        &staged_app,
        &target_app,
        &artifact.staging_dir,
    );
    fs::write(&script_path, script_body)
        .map_err(|err| format!("failed to write macOS update helper script: {err}"))?;
    fs::set_permissions(&script_path, fs::Permissions::from_mode(0o700))
        .map_err(|err| format!("failed to mark update helper executable: {err}"))?;

    Command::new("/bin/sh")
        .arg(&script_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| format!("failed to spawn macOS update installer: {err}"))?;

    Ok(())
}

#[cfg(target_os = "windows")]
fn stage_and_spawn_windows(current_exe: &Path, artifact: &VerifiedArtifact) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    if is_cargo_target_path(current_exe) {
        return Err("in-place update is disabled for local development builds".to_string());
    }

    // Verify downloaded binary has a valid Win32 PE header (`MZ`) and plausible size.
    let head = fs::read(&artifact.artifact_path)
        .map_err(|err| format!("failed to inspect downloaded executable: {err}"))?;
    if head.len() < 1024 * 1024 || head.get(0..2) != Some(b"MZ") {
        return Err("downloaded file is not a valid Windows executable".to_string());
    }

    let staged_sibling = PathBuf::from(format!("{}.new", current_exe.to_string_lossy()));
    fs::copy(&artifact.artifact_path, &staged_sibling).map_err(|err| {
        format!(
            "cannot stage update next to {} ({err}); check folder permissions or download from GitHub",
            current_exe.display()
        )
    })?;

    let script_path = artifact.staging_dir.join("apply-update.ps1");
    let script_body = build_windows_swap_script(
        std::process::id(),
        &staged_sibling,
        current_exe,
        &artifact.staging_dir,
    );
    fs::write(&script_path, script_body)
        .map_err(|err| format!("failed to write Windows update helper script: {err}"))?;

    Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-InputFormat",
            "None",
            "-OutputFormat",
            "Text",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(&script_path)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| format!("failed to spawn Windows update installer: {err}"))?;

    Ok(())
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_parsing_and_ordering_handle_tags_and_prereleases() {
        assert!(is_newer_version("0.1.1", "v0.1.2"));
        assert!(is_newer_version("0.1.1", "0.2.0"));
        assert!(is_newer_version("0.1.1", "v1.0.0"));
        assert!(is_newer_version("0.2.0-rc.1", "0.2.0"));
        assert!(is_newer_version("0.2.0-alpha.1", "0.2.0-rc.1"));

        assert!(!is_newer_version("0.1.1", "v0.1.1"));
        assert!(!is_newer_version("0.1.1", "v0.1.0"));
        assert!(!is_newer_version("0.2.0", "0.2.0-rc.1"));
        assert!(!is_newer_version("0.1.1", "not-a-version"));
    }

    #[test]
    fn parses_standard_and_asterisk_sha256sums_manifests() {
        let manifest = "\
a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90  palex-v0.1.2-aarch64-macos.zip\n\
ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789 *palex-v0.1.2-x86_64-windows.exe\n\
short  palex-v0.1.2-invalid.bin\n";

        assert_eq!(
            parse_sha256sums(manifest, "palex-v0.1.2-aarch64-macos.zip").as_deref(),
            Some("a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90")
        );
        assert_eq!(
            parse_sha256sums(manifest, "palex-v0.1.2-x86_64-windows.exe").as_deref(),
            Some("abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789")
        );
        assert_eq!(parse_sha256sums(manifest, "palex-v0.1.2-invalid.bin"), None);
        assert_eq!(parse_sha256sums(manifest, "missing.zip"), None);
    }

    #[test]
    fn url_allowlist_permits_github_https_and_rejects_untrusted_or_plaintext_urls() {
        assert!(
            validate_release_url(
                "https://api.github.com/repos/Nexusyyan/palex/releases/latest",
                false
            )
            .is_ok()
        );
        assert!(
            validate_release_url(
                "https://github.com/Nexusyyan/palex/releases/download/v0.1.2/palex-v0.1.2-aarch64-macos.zip",
                false
            )
            .is_ok()
        );
        assert!(
            validate_release_url("https://objects.githubusercontent.com/some-blob", false).is_ok()
        );
        assert!(validate_release_url("http://github.com/Nexusyyan/palex", false).is_err());
        assert!(validate_release_url("https://example.com/evil.exe", false).is_err());
        assert!(validate_release_url("http://127.0.0.1:8080/releases/latest", false).is_err());
        assert!(validate_release_url("http://127.0.0.1:8080/releases/latest", true).is_ok());
    }

    #[test]
    fn macos_bundle_resolver_and_swap_scripts_quote_paths_and_reject_dev_targets() {
        assert_eq!(
            resolve_macos_app_bundle(Path::new("/Applications/Palex.app/Contents/MacOS/palex")),
            Some(PathBuf::from("/Applications/Palex.app"))
        );
        assert_eq!(
            resolve_macos_app_bundle(Path::new(
                "/tmp/repo/target/release/bundle/macos/Palex.app/Contents/MacOS/palex"
            )),
            None
        );
        assert_eq!(
            resolve_macos_app_bundle(Path::new("/usr/local/bin/palex")),
            None
        );

        let sh = build_macos_swap_script(
            4242,
            Path::new("/tmp/cache/Palex.app"),
            Path::new("/Applications/Palex's App.app"),
            Path::new("/tmp/cache"),
        );
        assert!(sh.contains("OLD_PID=4242"));
        assert!(sh.contains("Palex'\\''s App.app"));
        assert!(sh.contains("/usr/bin/ditto"));
        assert!(sh.contains("/usr/bin/open -n"));

        let ps = build_windows_swap_script(
            9999,
            Path::new(r"C:\Apps\Palex\palex.exe.new"),
            Path::new(r"C:\Apps\O'Brien\palex.exe"),
            Path::new(r"C:\Temp\updates\v0.1.2"),
        );
        assert!(ps.contains("$oldPid = 9999"));
        assert!(ps.contains("O''Brien"));
        assert!(ps.contains("Move-Item -LiteralPath $target -Destination $backup"));
        assert!(ps.contains("Start-Process -FilePath $target"));
    }

    #[test]
    fn transport_planner_prefers_system_proxy_with_direct_fallback_and_bypasses_loopback() {
        assert_eq!(
            resolve_updater_transports(true, true),
            vec![UpdaterTransportMode::Direct]
        );
        assert_eq!(
            resolve_updater_transports(true, false),
            vec![UpdaterTransportMode::Direct]
        );
        assert_eq!(
            resolve_updater_transports(false, true),
            vec![
                UpdaterTransportMode::SystemProxy,
                UpdaterTransportMode::Direct,
            ]
        );
        assert_eq!(
            resolve_updater_transports(false, false),
            vec![UpdaterTransportMode::Direct]
        );

        assert!(should_retry_on_fallback_status(
            reqwest::StatusCode::PROXY_AUTHENTICATION_REQUIRED
        ));
        assert!(should_retry_on_fallback_status(
            reqwest::StatusCode::BAD_GATEWAY
        ));
        assert!(should_retry_on_fallback_status(
            reqwest::StatusCode::SERVICE_UNAVAILABLE
        ));
        assert!(should_retry_on_fallback_status(
            reqwest::StatusCode::GATEWAY_TIMEOUT
        ));
        assert!(!should_retry_on_fallback_status(
            reqwest::StatusCode::NOT_FOUND
        ));
        assert!(!should_retry_on_fallback_status(
            reqwest::StatusCode::FORBIDDEN
        ));

        assert!(build_updater_client("0.1.8", UpdaterTransportMode::SystemProxy).is_ok());
        assert!(build_updater_client("0.1.8", UpdaterTransportMode::Direct).is_ok());
    }
}
