//! Cross-platform GitHub Releases self-updater with mandatory SHA-256 verification,
//! strict redirect allowlisting, header-only binary validation, cancellation support,
//! and rollback-safe detached `--apply-update --plan` atomic swap for macOS and Windows.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use url::Url;

/// Default GitHub Releases latest endpoint for Palex.
pub const DEFAULT_UPDATE_API_URL: &str =
    "https://api.github.com/repos/Nexusyyan/palex/releases/latest";

/// Default GitHub Releases web page fallback URL.
pub const DEFAULT_RELEASES_PAGE_URL: &str = "https://github.com/Nexusyyan/palex/releases";

/// Optional environment variable overriding the update API URL (strictly for automated tests).
pub const UPDATE_API_URL_ENV: &str = "PALEX_UPDATE_API_URL";

/// Filename inside `<data_dir>` persisting the latest detached update apply outcome.
pub const UPDATE_APPLY_RESULT_FILENAME: &str = "update-apply-result.json";

/// Maximum accepted release artifact download size (100 MiB).
pub const MAX_UPDATE_ARTIFACT_BYTES: u64 = 100 * 1024 * 1024;

/// Minimum plausible size for a production Windows desktop executable (1 MiB).
pub const MIN_WINDOWS_PE_BYTES: u64 = 1024 * 1024;

/// Minimum plausible size for a production macOS desktop executable (256 KiB).
pub const MIN_MACOS_MACHO_BYTES: u64 = 256 * 1024;

/// Default retry attempts for atomic rename (absorbs transient Windows AV/Explorer locks).
pub const DEFAULT_SWAP_RETRY_ATTEMPTS: usize = 25;

/// Default delay between atomic rename retry attempts.
pub const DEFAULT_SWAP_RETRY_DELAY: Duration = Duration::from_millis(200);

/// Maximum accepted `SHA256SUMS.txt` manifest size (256 KiB).
const MAX_CHECKSUMS_BYTES: usize = 256 * 1024;

const MAX_REDIRECT_HOPS: usize = 5;
const CHECK_TIMEOUT: Duration = Duration::from_secs(12);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(180);
const PROGRESS_THROTTLE: Duration = Duration::from_millis(120);
const PARENT_EXIT_WAIT_BUDGET: Duration = Duration::from_secs(15);
const CANCELLED_SENTINEL: &str = "__PALEX_UPDATE_DOWNLOAD_CANCELLED__";

const ALLOWED_GITHUB_HOSTS: &[&str] = &[
    "github.com",
    "api.github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "uploads.github.com",
];

const IMAGE_FILE_MACHINE_AMD64: u16 = 0x8664;
const PE32_PLUS_OPTIONAL_MAGIC: u16 = 0x020B;

const MH_MAGIC_64: u32 = 0xFEED_FACF;
const MH_CIGAM_64: u32 = 0xCFFA_EDFE;
const FAT_MAGIC: u32 = 0xCAFE_BABE;
const FAT_CIGAM: u32 = 0xBEBA_FECA;
const FAT_MAGIC_64: u32 = 0xCAFE_BABF;
const FAT_CIGAM_64: u32 = 0xBFBA_FECA;
const CPU_TYPE_X86_64: u32 = 0x0100_0007;
const CPU_TYPE_ARM64: u32 = 0x0100_000C;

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
    #[serde(default)]
    pub no_release_yet: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_reason: Option<String>,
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
            no_release_yet: false,
            blocked_reason: None,
        }
    }
}

/// Structured plan executed by the detached `--apply-update --plan <path>` helper process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdatePlan {
    pub parent_pid: u32,
    pub from_version: String,
    pub to_version: String,
    pub to_tag: String,
    pub staged_path: PathBuf,
    pub target_path: PathBuf,
    pub backup_path: PathBuf,
    pub staging_root: PathBuf,
    pub result_file: PathBuf,
    pub relaunch_path: PathBuf,
    #[serde(default)]
    pub relaunch_args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_sha256: Option<String>,
    #[serde(default)]
    pub is_macos_bundle: bool,
    #[serde(default)]
    pub verify_binary_header: bool,
}

/// Post-update apply outcome written by the detached helper and consumed once on next startup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateApplyResult {
    pub success: bool,
    pub from_version: String,
    pub to_version: String,
    pub to_tag: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub applied_at_ms: u64,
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

/// Returns `true` when `path` resides inside a macOS Gatekeeper App Translocation mount.
pub fn is_macos_app_translocated(path: &Path) -> bool {
    let normalized = path.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
    normalized.contains("/apptranslocation/")
}

/// Resolves the enclosing `.app` bundle directory from a macOS executable path
/// (`.../Palex.app/Contents/MacOS/palex` -> `.../Palex.app`), rejecting dev `target/`
/// and `/AppTranslocation/` paths.
pub fn resolve_macos_app_bundle(exe_path: &Path) -> Option<PathBuf> {
    if is_cargo_target_path(exe_path) || is_macos_app_translocated(exe_path) {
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

/// Probes whether `dir` is actually writable by creating and deleting a tiny temporary probe file.
pub fn is_dir_writable_probe(dir: &Path) -> bool {
    let probe = dir.join(format!(
        ".palex-update-probe-{}-{}",
        std::process::id(),
        now_epoch_ms()
    ));
    match File::create(&probe) {
        Ok(file) => {
            drop(file);
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Diagnoses whether `exe_path` supports safe in-place self-replacement, returning a machine-readable
/// blocker reason (`"app_translocation"`, `"dev_build"`, `"read_only_location"`, or `"unsupported_platform"`)
/// when in-app self-replace must fall back to manual GitHub download.
pub fn diagnose_self_install_support(exe_path: &Path) -> Result<(), &'static str> {
    if is_cargo_target_path(exe_path) {
        return Err("dev_build");
    }

    #[cfg(target_os = "macos")]
    {
        if is_macos_app_translocated(exe_path) {
            return Err("app_translocation");
        }
        let Some(bundle) = resolve_macos_app_bundle(exe_path) else {
            return Err("unsupported_layout");
        };
        let Some(parent) = bundle.parent() else {
            return Err("read_only_location");
        };
        if !is_dir_writable_probe(parent) {
            return Err("read_only_location");
        }
        Ok(())
    }

    #[cfg(target_os = "windows")]
    {
        let is_exe = exe_path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"));
        if !is_exe {
            return Err("unsupported_layout");
        }
        let Some(parent) = exe_path.parent() else {
            return Err("read_only_location");
        };
        if !is_dir_writable_probe(parent) {
            return Err("read_only_location");
        }
        Ok(())
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = exe_path;
        Err("unsupported_platform")
    }
}

/// Determines whether the current process executable supports safe in-place self-replacement.
pub fn can_self_install_current_exe(exe_path: &Path) -> bool {
    diagnose_self_install_support(exe_path).is_ok()
}

/// Validates a Windows PE64 (`x86_64`) executable using header-only file reads (never loading
/// the full artifact into RAM). Verifies minimum size, `MZ` DOS magic, `e_lfanew` bounds,
/// `PE\0\0` signature, `IMAGE_FILE_MACHINE_AMD64` (`0x8664`), and `PE32+` optional magic (`0x020B`).
pub fn validate_windows_pe64_file(path: &Path, min_size_bytes: u64) -> Result<(), String> {
    let meta = fs::metadata(path)
        .map_err(|err| format!("failed to stat downloaded executable: {err}"))?;
    let file_len = meta.len();
    if file_len < min_size_bytes.max(128) {
        return Err(format!(
            "downloaded executable is too small ({file_len} bytes; minimum {} bytes)",
            min_size_bytes.max(128)
        ));
    }

    let mut file = File::open(path)
        .map_err(|err| format!("failed to open downloaded executable for header validation: {err}"))?;
    let mut dos_header = [0u8; 64];
    file.read_exact(&mut dos_header)
        .map_err(|err| format!("failed to read DOS header: {err}"))?;
    if &dos_header[0..2] != b"MZ" {
        return Err("downloaded file is missing Windows MZ header".to_string());
    }

    let e_lfanew = u32::from_le_bytes([
        dos_header[60],
        dos_header[61],
        dos_header[62],
        dos_header[63],
    ]) as u64;
    if e_lfanew < 64 || e_lfanew.saturating_add(26) > file_len {
        return Err(format!("invalid PE e_lfanew offset ({e_lfanew})"));
    }

    file.seek(SeekFrom::Start(e_lfanew))
        .map_err(|err| format!("failed to seek to PE header: {err}"))?;
    let mut pe_and_coff = [0u8; 26];
    file.read_exact(&mut pe_and_coff)
        .map_err(|err| format!("failed to read PE/COFF header: {err}"))?;

    if &pe_and_coff[0..4] != b"PE\0\0" {
        return Err("downloaded file is missing PE\\0\\0 signature".to_string());
    }
    let machine = u16::from_le_bytes([pe_and_coff[4], pe_and_coff[5]]);
    if machine != IMAGE_FILE_MACHINE_AMD64 {
        return Err(format!(
            "downloaded Windows executable has unsupported machine architecture 0x{machine:04x} (expected AMD64 0x8664)"
        ));
    }
    let opt_header_size = u16::from_le_bytes([pe_and_coff[20], pe_and_coff[21]]);
    if opt_header_size < 2 {
        return Err("downloaded PE executable is missing Optional Header".to_string());
    }
    let opt_magic = u16::from_le_bytes([pe_and_coff[24], pe_and_coff[25]]);
    if opt_magic != PE32_PLUS_OPTIONAL_MAGIC {
        return Err(format!(
            "downloaded PE executable is not PE64/PE32+ (optional magic 0x{opt_magic:04x})"
        ));
    }
    Ok(())
}

/// Validates a macOS 64-bit Mach-O or Universal Fat binary using header-only reads,
/// asserting minimum size and matching target CPU architecture (`arm64` or `x86_64`).
pub fn validate_macos_macho_file(
    path: &Path,
    min_size_bytes: u64,
    expected_arch: &str,
) -> Result<(), String> {
    let expected_cpu = match expected_arch {
        "aarch64" | "arm64" => CPU_TYPE_ARM64,
        "x86_64" => CPU_TYPE_X86_64,
        other => {
            return Err(format!(
                "unsupported macOS target architecture '{other}' for Mach-O validation"
            ));
        }
    };

    let meta = fs::metadata(path)
        .map_err(|err| format!("failed to stat macOS binary for validation: {err}"))?;
    let file_len = meta.len();
    if file_len < min_size_bytes.max(32) {
        return Err(format!(
            "staged macOS binary is too small ({file_len} bytes)"
        ));
    }

    let mut file = File::open(path)
        .map_err(|err| format!("failed to open macOS binary for header validation: {err}"))?;
    let mut head = [0u8; 8];
    file.read_exact(&mut head)
        .map_err(|err| format!("failed to read Mach-O header: {err}"))?;

    let magic_be = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
    match magic_be {
        MH_MAGIC_64 => {
            let cputype = u32::from_be_bytes([head[4], head[5], head[6], head[7]]);
            if cputype != expected_cpu {
                return Err(format!(
                    "Mach-O CPU type mismatch: found 0x{cputype:08x}, expected 0x{expected_cpu:08x}"
                ));
            }
            Ok(())
        }
        MH_CIGAM_64 => {
            let cputype = u32::from_le_bytes([head[4], head[5], head[6], head[7]]);
            if cputype != expected_cpu {
                return Err(format!(
                    "Mach-O CPU type mismatch: found 0x{cputype:08x}, expected 0x{expected_cpu:08x}"
                ));
            }
            Ok(())
        }
        FAT_MAGIC | FAT_CIGAM | FAT_MAGIC_64 | FAT_CIGAM_64 => {
            let is_be = matches!(magic_be, FAT_MAGIC | FAT_MAGIC_64);
            let is_64 = matches!(magic_be, FAT_MAGIC_64 | FAT_CIGAM_64);
            let nfat = if is_be {
                u32::from_be_bytes([head[4], head[5], head[6], head[7]])
            } else {
                u32::from_le_bytes([head[4], head[5], head[6], head[7]])
            };
            if nfat == 0 || nfat > 16 {
                return Err(format!("invalid Universal Fat slice count ({nfat})"));
            }
            let entry_len = if is_64 { 32 } else { 20 };
            let mut buf = vec![0u8; entry_len];
            for _ in 0..nfat {
                file.read_exact(&mut buf)
                    .map_err(|err| format!("truncated Universal Fat header: {err}"))?;
                let cputype = if is_be {
                    u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]])
                } else {
                    u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]])
                };
                if cputype == expected_cpu {
                    return Ok(());
                }
            }
            Err(format!(
                "Universal Mach-O binary does not contain a slice for {expected_arch}"
            ))
        }
        other => Err(format!(
            "staged file is not a valid 64-bit Mach-O binary (magic 0x{other:08x})"
        )),
    }
}

/// Computes lowercase hex SHA-256 of `path` using a bounded streaming buffer (never loads whole file).
pub fn sha256_file_streaming(path: &Path) -> Result<String, String> {
    let mut file = File::open(path)
        .map_err(|err| format!("failed to open {} for SHA-256 verification: {err}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|err| format!("failed reading {} for SHA-256 verification: {err}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_lower(&hasher.finalize()))
}

/// Retries a filesystem operation up to `attempts` times with `delay` sleep between retries
/// (used to absorb brief Windows Defender / Explorer locks during binary replacement).
pub fn retry_fs_op<F>(attempts: usize, delay: Duration, mut op: F) -> Result<(), std::io::Error>
where
    F: FnMut() -> Result<(), std::io::Error>,
{
    let total = attempts.max(1);
    let mut last_err = None;
    for attempt in 0..total {
        match op() {
            Ok(()) => return Ok(()),
            Err(err) => {
                last_err = Some(err);
                if attempt + 1 < total && !delay.is_zero() {
                    std::thread::sleep(delay);
                }
            }
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("filesystem retry exhausted")))
}

/// Renames `from` to `to` with retry backoff.
pub fn rename_with_retry(
    from: &Path,
    to: &Path,
    attempts: usize,
    delay: Duration,
) -> Result<(), std::io::Error> {
    retry_fs_op(attempts, delay, || fs::rename(from, to))
}

/// Parses `--apply-update --plan <path>` from process arguments (skipping argv[0]).
pub fn parse_apply_update_plan_arg<I>(args: I) -> Option<PathBuf>
where
    I: IntoIterator<Item = String>,
{
    let collected: Vec<String> = args.into_iter().skip(1).collect();
    if !collected.iter().any(|arg| arg == "--apply-update") {
        return None;
    }
    let mut iter = collected.iter();
    while let Some(arg) = iter.next() {
        if arg == "--plan" {
            return iter
                .next()
                .map(|p| PathBuf::from(p.trim()))
                .filter(|p| !p.as_os_str().is_empty());
        }
        if let Some(rest) = arg.strip_prefix("--plan=") {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                return Some(PathBuf::from(trimmed));
            }
        }
    }
    None
}

/// Writes `UpdateApplyResult` atomically to `result_file`.
pub fn write_update_apply_result(
    result_file: &Path,
    result: &UpdateApplyResult,
) -> Result<(), String> {
    if let Some(parent) = result_file.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|err| format!("failed to create update result dir: {err}"))?;
    }
    let payload = serde_json::to_vec_pretty(result)
        .map_err(|err| format!("failed to serialize UpdateApplyResult: {err}"))?;
    let tmp = result_file.with_extension("json.tmp");
    fs::write(&tmp, payload)
        .map_err(|err| format!("failed to write temporary update result: {err}"))?;
    fs::rename(&tmp, result_file)
        .map_err(|err| format!("failed to finalize update result: {err}"))?;
    Ok(())
}

/// Reads and deletes `<data_dir>/update-apply-result.json` once at startup so the GUI
/// can present a single post-update confirmation or rollback error toast.
pub fn consume_update_apply_result(data_dir: &Path) -> Option<UpdateApplyResult> {
    let path = data_dir.join(UPDATE_APPLY_RESULT_FILENAME);
    let raw = fs::read_to_string(&path).ok()?;
    let _ = fs::remove_file(&path);
    serde_json::from_str::<UpdateApplyResult>(&raw).ok()
}

fn remove_path_any(path: &Path) -> Result<(), std::io::Error> {
    if !path.exists() {
        return Ok(());
    }
    if path.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

fn wait_for_parent_pid_exit(pid: u32, budget: Duration) {
    if pid == 0 || pid == std::process::id() {
        return;
    }

    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
        };

        // SAFETY: Requests SYNCHRONIZE handle to wait cleanly for parent PID exit.
        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        if !handle.is_null() {
            let timeout_ms = budget.as_millis().min(u32::MAX as u128) as u32;
            // SAFETY: `handle` is valid and closed unconditionally right after waiting.
            unsafe {
                let _ = WaitForSingleObject(handle, timeout_ms);
                let _ = CloseHandle(handle);
            }
            // Brief settle pause for file handle release on Windows.
            std::thread::sleep(Duration::from_millis(150));
        }
    }

    #[cfg(unix)]
    {
        let start = Instant::now();
        let pid_str = pid.to_string();
        while start.elapsed() < budget {
            let alive = Command::new("/bin/kill")
                .args(["-0", &pid_str])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if !alive {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    #[cfg(not(any(unix, target_os = "windows")))]
    {
        let _ = budget;
    }
}

fn relaunch_updated_app(plan: &UpdatePlan) {
    #[cfg(target_os = "macos")]
    {
        if plan.is_macos_bundle {
            let _ = Command::new("/usr/bin/open")
                .arg("-n")
                .arg(&plan.relaunch_path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
            return;
        }
    }

    let mut cmd = Command::new(&plan.relaunch_path);
    cmd.args(&plan.relaunch_args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(parent) = plan.relaunch_path.parent()
        && parent.is_dir()
    {
        cmd.current_dir(parent);
    }
    let _ = cmd.spawn();
}

fn move_staged_into_target(
    plan: &UpdatePlan,
    retry_attempts: usize,
    retry_delay: Duration,
) -> Result<(), String> {
    if rename_with_retry(&plan.staged_path, &plan.target_path, retry_attempts, retry_delay).is_ok()
    {
        return Ok(());
    }

    #[cfg(target_os = "macos")]
    if plan.is_macos_bundle {
        let status = Command::new("/usr/bin/ditto")
            .arg(&plan.staged_path)
            .arg(&plan.target_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|err| format!("failed to copy staged bundle with ditto: {err}"))?;
        if status.success() {
            return Ok(());
        }
        return Err("ditto failed to copy staged macOS app bundle".to_string());
    }

    Err(format!(
        "failed to move staged payload {} into {}",
        plan.staged_path.display(),
        plan.target_path.display()
    ))
}

fn verify_staged_plan_payload(plan: &UpdatePlan) -> Result<(), String> {
    if !plan.staged_path.exists() {
        return Err(format!(
            "staged update payload missing at {}",
            plan.staged_path.display()
        ));
    }

    if !plan.is_macos_bundle
        && let Some(expected_sha) = plan.expected_sha256.as_deref()
    {
        let actual = sha256_file_streaming(&plan.staged_path)?;
        if actual != expected_sha {
            return Err(format!(
                "staged update SHA-256 mismatch before swap (expected {expected_sha}, got {actual})"
            ));
        }
    }

    if plan.verify_binary_header {
        if plan.is_macos_bundle {
            let bin = plan.staged_path.join("Contents").join("MacOS").join("palex");
            validate_macos_macho_file(&bin, MIN_MACOS_MACHO_BYTES, std::env::consts::ARCH)?;
        } else {
            validate_windows_pe64_file(&plan.staged_path, MIN_WINDOWS_PE_BYTES)?;
        }
    }

    Ok(())
}

/// Executes an [`UpdatePlan`] with atomic backup, retry-backed swap, automatic rollback on
/// failure, and `UpdateApplyResult` persistence.
pub fn apply_update_plan_with_options(
    plan: &UpdatePlan,
    wait_for_parent: bool,
    relaunch: bool,
    retry_attempts: usize,
    retry_delay: Duration,
) -> UpdateApplyResult {
    if wait_for_parent {
        wait_for_parent_pid_exit(plan.parent_pid, PARENT_EXIT_WAIT_BUDGET);
    }

    let make_result = |success: bool, error: Option<String>| UpdateApplyResult {
        success,
        from_version: plan.from_version.clone(),
        to_version: plan.to_version.clone(),
        to_tag: plan.to_tag.clone(),
        error,
        applied_at_ms: now_epoch_ms(),
    };

    if let Err(err) = verify_staged_plan_payload(plan) {
        let res = make_result(false, Some(err));
        let _ = write_update_apply_result(&plan.result_file, &res);
        if relaunch {
            relaunch_updated_app(plan);
        }
        return res;
    }

    let _ = remove_path_any(&plan.backup_path);

    if let Err(err) = rename_with_retry(
        &plan.target_path,
        &plan.backup_path,
        retry_attempts,
        retry_delay,
    ) {
        let res = make_result(
            false,
            Some(format!(
                "failed to back up existing installation {} -> {}: {err}",
                plan.target_path.display(),
                plan.backup_path.display()
            )),
        );
        let _ = write_update_apply_result(&plan.result_file, &res);
        if relaunch {
            relaunch_updated_app(plan);
        }
        return res;
    }

    if let Err(swap_err) = move_staged_into_target(plan, retry_attempts, retry_delay) {
        // Automatic rollback: remove any partial target and restore backup atomically.
        let _ = remove_path_any(&plan.target_path);
        let rollback_note = match rename_with_retry(
            &plan.backup_path,
            &plan.target_path,
            retry_attempts,
            retry_delay,
        ) {
            Ok(()) => "rolled back to previous version".to_string(),
            Err(rb_err) => format!("rollback also failed: {rb_err}"),
        };
        let res = make_result(false, Some(format!("{swap_err}; {rollback_note}")));
        let _ = write_update_apply_result(&plan.result_file, &res);
        if relaunch {
            relaunch_updated_app(plan);
        }
        return res;
    }

    // Swap succeeded: clean up backup and staging artifacts best-effort.
    let _ = remove_path_any(&plan.backup_path);
    if plan.staging_root.exists() && plan.staging_root != plan.target_path {
        let _ = fs::remove_dir_all(&plan.staging_root);
    }

    let res = make_result(true, None);
    let _ = write_update_apply_result(&plan.result_file, &res);
    if relaunch {
        relaunch_updated_app(plan);
    }
    res
}

/// Top-level CLI entry point for `--apply-update --plan <path>`.
pub fn run_apply_update_helper(plan_path: &Path) -> ExitCode {
    let raw = match fs::read_to_string(plan_path) {
        Ok(raw) => raw,
        Err(err) => {
            eprintln!(
                "[palex] update helper failed to read plan {}: {err}",
                plan_path.display()
            );
            return ExitCode::from(1);
        }
    };
    let plan: UpdatePlan = match serde_json::from_str(&raw) {
        Ok(plan) => plan,
        Err(err) => {
            eprintln!(
                "[palex] update helper failed to parse plan {}: {err}",
                plan_path.display()
            );
            return ExitCode::from(1);
        }
    };

    let result = apply_update_plan_with_options(
        &plan,
        true,
        true,
        DEFAULT_SWAP_RETRY_ATTEMPTS,
        DEFAULT_SWAP_RETRY_DELAY,
    );
    if result.success {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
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
        true
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        false
    }
}

fn build_updater_redirect_policy(allow_loopback: bool) -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= MAX_REDIRECT_HOPS {
            return attempt.error(std::io::Error::other("too many updater redirects"));
        }
        match validate_release_url(attempt.url().as_str(), allow_loopback) {
            Ok(_) => attempt.follow(),
            Err(reason) => attempt.error(std::io::Error::other(format!(
                "blocked unsafe updater redirect: {reason}"
            ))),
        }
    })
}

fn build_updater_client(
    current_version: &str,
    mode: UpdaterTransportMode,
    allow_loopback: bool,
) -> Result<Client, String> {
    let mut builder = Client::builder()
        .user_agent(format!("palex/{current_version}"))
        .connect_timeout(CONNECT_TIMEOUT)
        .redirect(build_updater_redirect_policy(allow_loopback));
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
    cancel_token: Mutex<Option<CancellationToken>>,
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

struct CancelSlotGuard<'a>(&'a Mutex<Option<CancellationToken>>);

impl Drop for CancelSlotGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.0.lock() {
            *guard = None;
        }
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
            cancel_token: Mutex::new(None),
            busy: AtomicBool::new(false),
        }
    }

    /// Cancels an active update download cleanly, resetting status to `Available` (or `Idle`).
    pub fn cancel_download(&self, emit: Option<&UpdateEmitFn>) -> bool {
        let token = self.cancel_token.lock().ok().and_then(|mut g| g.take());
        let Some(token) = token else {
            return false;
        };
        token.cancel();

        let has_pending = self.pending.lock().ok().is_some_and(|g| g.is_some());
        let mut next = self.status();
        next.phase = if has_pending {
            UpdatePhase::Available
        } else {
            UpdatePhase::Idle
        };
        next.downloaded_bytes = 0;
        next.message = None;
        self.set_status(next, emit);
        true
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
            let client = match build_updater_client(&self.current_version, mode, self.allow_loopback)
            {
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
        checking.no_release_yet = false;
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

        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok((
                UpdateStatusDto {
                    phase: UpdatePhase::UpToDate,
                    current_version: self.current_version.clone(),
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
                    checked_at_ms: Some(now_epoch_ms()),
                    message: None,
                    no_release_yet: true,
                    blocked_reason: None,
                },
                None,
            ));
        }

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
                    no_release_yet: false,
                    blocked_reason: None,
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
                    no_release_yet: false,
                    blocked_reason: None,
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

        let (exe_ok, blocked_reason) = match std::env::current_exe() {
            Ok(path) => match diagnose_self_install_support(&path) {
                Ok(()) => (true, None),
                Err(reason) => (false, Some(reason.to_string())),
            },
            Err(_) => (false, Some("unsupported_layout".to_string())),
        };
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
                no_release_yet: false,
                blocked_reason,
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

        let token = CancellationToken::new();
        if let Ok(mut slot) = self.cancel_token.lock() {
            *slot = Some(token.clone());
        }
        let _cancel_cleanup = CancelSlotGuard(&self.cancel_token);

        match self
            .download_and_verify_inner(&pending, emit.as_ref(), token)
            .await
        {
            Ok(artifact) => Ok(artifact),
            Err(err) if err == CANCELLED_SENTINEL => {
                let mut cancelled = self.status();
                cancelled.phase = UpdatePhase::Available;
                cancelled.downloaded_bytes = 0;
                cancelled.message = None;
                self.set_status(cancelled, emit.as_ref());
                Err("update download cancelled".to_string())
            }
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
        cancel: CancellationToken,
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

        let (sums_resp, active_mode) = tokio::select! {
            _ = cancel.cancelled() => return Err(CANCELLED_SENTINEL.to_string()),
            res = self.send_get_with_fallback(
                &checksums_url,
                None,
                CHECK_TIMEOUT,
                None,
                "failed to download SHA256SUMS.txt",
            ) => res?,
        };
        if !sums_resp.status().is_success() {
            return Err(format!(
                "SHA256SUMS.txt request returned HTTP {}",
                sums_resp.status().as_u16()
            ));
        }
        let sums_bytes = tokio::select! {
            _ = cancel.cancelled() => return Err(CANCELLED_SENTINEL.to_string()),
            res = sums_resp.bytes() => res.map_err(|err| format!("failed to read SHA256SUMS.txt: {err}"))?,
        };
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

        // 3. Stream download with hard size cap, cancellation, and incremental SHA-256 hashing.
        let (mut resp, _download_mode) = tokio::select! {
            _ = cancel.cancelled() => return Err(CANCELLED_SENTINEL.to_string()),
            res = self.send_get_with_fallback(
                &asset_url,
                None,
                DOWNLOAD_TIMEOUT,
                Some(active_mode),
                "failed to download update artifact",
            ) => res?,
        };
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

        loop {
            let next_chunk = tokio::select! {
                _ = cancel.cancelled() => {
                    drop(file);
                    let _ = fs::remove_file(&part_path);
                    return Err(CANCELLED_SENTINEL.to_string());
                }
                chunk = resp.chunk() => chunk.map_err(|err| format!("download stream interrupted: {err}"))?,
            };
            let Some(chunk) = next_chunk else {
                break;
            };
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

    /// Marks the updater phase as `Installing` before spawning the detached swap helper.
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

/// Validates the verified artifact and spawns a detached `--apply-update --plan <path>` helper
/// process copied from the current executable.
///
/// The caller MUST shut down `DesktopState` and exit the process immediately after this returns `Ok(())`.
pub fn stage_and_spawn_self_replace(
    artifact: &VerifiedArtifact,
    current_version: &str,
    data_dir: &Path,
) -> Result<(), String> {
    let current_exe = std::env::current_exe()
        .map_err(|err| format!("failed to resolve current executable path: {err}"))?;

    #[cfg(target_os = "macos")]
    {
        stage_and_spawn_macos(&current_exe, artifact, current_version, data_dir)
    }
    #[cfg(target_os = "windows")]
    {
        stage_and_spawn_windows(&current_exe, artifact, current_version, data_dir)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = (&current_exe, artifact, current_version, data_dir);
        Err("automatic in-place install is not supported on this platform; please download from GitHub Releases".to_string())
    }
}

#[cfg(target_os = "macos")]
fn stage_and_spawn_macos(
    current_exe: &Path,
    artifact: &VerifiedArtifact,
    current_version: &str,
    data_dir: &Path,
) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;

    if is_macos_app_translocated(current_exe) {
        return Err(
            "Palex is running under macOS App Translocation; move Palex.app to /Applications to enable in-app updates"
                .to_string(),
        );
    }
    let target_app = resolve_macos_app_bundle(current_exe).ok_or_else(|| {
        "in-place update requires running from an installed Palex.app bundle".to_string()
    })?;
    let parent_dir = target_app
        .parent()
        .ok_or_else(|| "cannot resolve parent directory of Palex.app".to_string())?;

    if !is_dir_writable_probe(parent_dir) {
        return Err(format!(
            "cannot write to {}; move Palex.app to /Applications or download manually from GitHub",
            parent_dir.display()
        ));
    }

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
    validate_macos_macho_file(&staged_bin, MIN_MACOS_MACHO_BYTES, std::env::consts::ARCH)?;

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

    let helper_dir = std::env::temp_dir().join(format!("palex-updater-helper-{}", std::process::id()));
    let _ = fs::remove_dir_all(&helper_dir);
    fs::create_dir_all(&helper_dir)
        .map_err(|err| format!("failed to create updater helper dir: {err}"))?;
    let helper_bin = helper_dir.join("palex-update-helper");
    fs::copy(current_exe, &helper_bin)
        .map_err(|err| format!("failed to copy updater helper binary: {err}"))?;
    fs::set_permissions(&helper_bin, fs::Permissions::from_mode(0o700))
        .map_err(|err| format!("failed to mark updater helper executable: {err}"))?;

    let backup_app = PathBuf::from(format!("{}.palex-backup", target_app.to_string_lossy()));
    let plan = UpdatePlan {
        parent_pid: std::process::id(),
        from_version: current_version.to_string(),
        to_version: artifact.version.clone(),
        to_tag: artifact.tag.clone(),
        staged_path: staged_app,
        target_path: target_app.clone(),
        backup_path: backup_app,
        staging_root: artifact.staging_dir.clone(),
        result_file: data_dir.join(UPDATE_APPLY_RESULT_FILENAME),
        relaunch_path: target_app,
        relaunch_args: Vec::new(),
        expected_sha256: None,
        is_macos_bundle: true,
        verify_binary_header: true,
    };
    let plan_path = helper_dir.join("update-plan.json");
    let plan_bytes = serde_json::to_vec_pretty(&plan)
        .map_err(|err| format!("failed to serialize update plan: {err}"))?;
    fs::write(&plan_path, plan_bytes)
        .map_err(|err| format!("failed to write update plan: {err}"))?;

    Command::new(&helper_bin)
        .arg("--apply-update")
        .arg("--plan")
        .arg(&plan_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| format!("failed to spawn macOS update helper: {err}"))?;

    Ok(())
}

#[cfg(target_os = "windows")]
fn stage_and_spawn_windows(
    current_exe: &Path,
    artifact: &VerifiedArtifact,
    current_version: &str,
    data_dir: &Path,
) -> Result<(), String> {
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    if is_cargo_target_path(current_exe) {
        return Err("in-place update is disabled for local development builds".to_string());
    }

    // Header-only PE64 validation (never loads the entire binary into RAM).
    validate_windows_pe64_file(&artifact.artifact_path, MIN_WINDOWS_PE_BYTES)?;

    let staged_sibling = PathBuf::from(format!("{}.new", current_exe.to_string_lossy()));
    fs::copy(&artifact.artifact_path, &staged_sibling).map_err(|err| {
        format!(
            "cannot stage update next to {} ({err}); check folder permissions or download from GitHub",
            current_exe.display()
        )
    })?;

    let helper_dir = std::env::temp_dir().join(format!("palex-updater-helper-{}", std::process::id()));
    let _ = fs::remove_dir_all(&helper_dir);
    fs::create_dir_all(&helper_dir)
        .map_err(|err| format!("failed to create updater helper dir: {err}"))?;
    let helper_bin = helper_dir.join("palex-update-helper.exe");
    fs::copy(current_exe, &helper_bin)
        .map_err(|err| format!("failed to copy updater helper binary: {err}"))?;

    let backup_exe = PathBuf::from(format!("{}.bak", current_exe.to_string_lossy()));
    let plan = UpdatePlan {
        parent_pid: std::process::id(),
        from_version: current_version.to_string(),
        to_version: artifact.version.clone(),
        to_tag: artifact.tag.clone(),
        staged_path: staged_sibling,
        target_path: current_exe.to_path_buf(),
        backup_path: backup_exe,
        staging_root: artifact.staging_dir.clone(),
        result_file: data_dir.join(UPDATE_APPLY_RESULT_FILENAME),
        relaunch_path: current_exe.to_path_buf(),
        relaunch_args: Vec::new(),
        expected_sha256: Some(artifact.expected_sha256.clone()),
        is_macos_bundle: false,
        verify_binary_header: true,
    };
    let plan_path = helper_dir.join("update-plan.json");
    let plan_bytes = serde_json::to_vec_pretty(&plan)
        .map_err(|err| format!("failed to serialize update plan: {err}"))?;
    fs::write(&plan_path, plan_bytes)
        .map_err(|err| format!("failed to write update plan: {err}"))?;

    Command::new(&helper_bin)
        .arg("--apply-update")
        .arg("--plan")
        .arg(&plan_path)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| format!("failed to spawn Windows update helper: {err}"))?;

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

    fn build_synthetic_pe64(machine: u16, opt_magic: u16, total_len: usize) -> Vec<u8> {
        let mut buf = vec![0u8; total_len.max(256)];
        buf[0] = b'M';
        buf[1] = b'Z';
        let pe_offset: u32 = 0x80;
        buf[60..64].copy_from_slice(&pe_offset.to_le_bytes());
        let off = pe_offset as usize;
        buf[off..off + 4].copy_from_slice(b"PE\0\0");
        buf[off + 4..off + 6].copy_from_slice(&machine.to_le_bytes());
        buf[off + 20..off + 22].copy_from_slice(&240u16.to_le_bytes());
        buf[off + 24..off + 26].copy_from_slice(&opt_magic.to_le_bytes());
        buf
    }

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
    fn macos_bundle_resolver_detects_app_translocation_and_rejects_dev_targets() {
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

        let translocated = Path::new(
            "/private/var/folders/xx/abc/T/AppTranslocation/12345678-90AB-CDEF/d/Palex.app/Contents/MacOS/palex",
        );
        assert!(is_macos_app_translocated(translocated));
        assert_eq!(resolve_macos_app_bundle(translocated), None);
        assert!(!is_macos_app_translocated(Path::new(
            "/Applications/Palex.app/Contents/MacOS/palex"
        )));
    }

    #[test]
    fn pe64_header_validator_checks_mz_pe_machine_and_optional_magic() {
        let dir = tempfile::tempdir().expect("tempdir");

        // Valid PE64 AMD64 binary.
        let good = dir.path().join("good.exe");
        fs::write(&good, build_synthetic_pe64(IMAGE_FILE_MACHINE_AMD64, PE32_PLUS_OPTIONAL_MAGIC, 4096))
            .expect("write good pe64");
        assert!(validate_windows_pe64_file(&good, 1024).is_ok());

        // Truncated / too small rejected.
        assert!(validate_windows_pe64_file(&good, 8192).is_err());

        // HTML proxy error page rejected.
        let html = dir.path().join("proxy.exe");
        fs::write(&html, vec![b'<'; 4096]).expect("write html");
        assert!(validate_windows_pe64_file(&html, 1024).is_err());

        // Wrong machine arch (i386 0x014C) rejected.
        let x86 = dir.path().join("x86.exe");
        fs::write(&x86, build_synthetic_pe64(0x014C, 0x010B, 4096)).expect("write x86");
        assert!(validate_windows_pe64_file(&x86, 1024).is_err());

        // Wrong optional magic (PE32 0x010B instead of PE32+ 0x020B) rejected.
        let pe32 = dir.path().join("pe32.exe");
        fs::write(&pe32, build_synthetic_pe64(IMAGE_FILE_MACHINE_AMD64, 0x010B, 4096))
            .expect("write pe32");
        assert!(validate_windows_pe64_file(&pe32, 1024).is_err());

        // Corrupted PE signature rejected.
        let mut bad_sig = build_synthetic_pe64(IMAGE_FILE_MACHINE_AMD64, PE32_PLUS_OPTIONAL_MAGIC, 4096);
        bad_sig[0x80..0x84].copy_from_slice(b"NOPE");
        let bad_sig_path = dir.path().join("badsig.exe");
        fs::write(&bad_sig_path, bad_sig).expect("write bad sig");
        assert!(validate_windows_pe64_file(&bad_sig_path, 1024).is_err());
    }

    #[test]
    fn macho_header_validator_accepts_64bit_and_fat_matching_arch_and_rejects_mismatch() {
        let dir = tempfile::tempdir().expect("tempdir");

        // Little-endian 64-bit ARM64 Mach-O (MH_CIGAM_64 on big-endian read).
        let mut arm64_bin = vec![0u8; 2048];
        arm64_bin[0..4].copy_from_slice(&MH_CIGAM_64.to_be_bytes());
        arm64_bin[4..8].copy_from_slice(&CPU_TYPE_ARM64.to_le_bytes());
        let arm64_path = dir.path().join("palex-arm64");
        fs::write(&arm64_path, arm64_bin).expect("write arm64");
        assert!(validate_macos_macho_file(&arm64_path, 512, "aarch64").is_ok());
        assert!(validate_macos_macho_file(&arm64_path, 512, "x86_64").is_err());

        // Universal Fat binary containing x86_64 + arm64 slices.
        let mut fat_bin = vec![0u8; 2048];
        fat_bin[0..4].copy_from_slice(&FAT_MAGIC.to_be_bytes());
        fat_bin[4..8].copy_from_slice(&2u32.to_be_bytes());
        fat_bin[8..12].copy_from_slice(&CPU_TYPE_X86_64.to_be_bytes());
        fat_bin[28..32].copy_from_slice(&CPU_TYPE_ARM64.to_be_bytes());
        let fat_path = dir.path().join("palex-universal");
        fs::write(&fat_path, fat_bin).expect("write fat");
        assert!(validate_macos_macho_file(&fat_path, 512, "aarch64").is_ok());
        assert!(validate_macos_macho_file(&fat_path, 512, "x86_64").is_ok());

        // Plaintext junk rejected.
        let junk = dir.path().join("junk");
        fs::write(&junk, vec![b'A'; 2048]).expect("write junk");
        assert!(validate_macos_macho_file(&junk, 512, "aarch64").is_err());
    }

    #[test]
    fn retry_fs_op_recovers_from_transient_errors_and_fails_when_exhausted() {
        let mut attempts_seen = 0usize;
        let ok = retry_fs_op(5, Duration::from_millis(1), || {
            attempts_seen += 1;
            if attempts_seen < 3 {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "transient AV lock",
                ))
            } else {
                Ok(())
            }
        });
        assert!(ok.is_ok());
        assert_eq!(attempts_seen, 3);

        let mut fail_count = 0usize;
        let err = retry_fs_op(3, Duration::from_millis(1), || {
            fail_count += 1;
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "permanent lock",
            ))
        });
        assert!(err.is_err());
        assert_eq!(fail_count, 3);
    }

    #[test]
    fn apply_update_plan_swaps_atomically_and_rolls_back_cleanly_on_failure() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("palex.exe");
        let staged = dir.path().join("palex.exe.new");
        let backup = dir.path().join("palex.exe.bak");
        let staging_root = dir.path().join("staging");
        let result_file = dir.path().join(UPDATE_APPLY_RESULT_FILENAME);
        fs::create_dir_all(&staging_root).expect("staging dir");

        let v1_bytes = b"palex-old-binary-v1";
        let v2_bytes = b"palex-new-binary-v2";
        fs::write(&target, v1_bytes).expect("write v1");
        fs::write(&staged, v2_bytes).expect("write v2");
        let v2_sha = sha256_file_streaming(&staged).expect("sha256");

        let plan = UpdatePlan {
            parent_pid: 0,
            from_version: "0.1.16".to_string(),
            to_version: "0.2.0".to_string(),
            to_tag: "v0.2.0".to_string(),
            staged_path: staged.clone(),
            target_path: target.clone(),
            backup_path: backup.clone(),
            staging_root: staging_root.clone(),
            result_file: result_file.clone(),
            relaunch_path: target.clone(),
            relaunch_args: Vec::new(),
            expected_sha256: Some(v2_sha),
            is_macos_bundle: false,
            verify_binary_header: false,
        };

        let ok = apply_update_plan_with_options(&plan, false, false, 3, Duration::from_millis(1));
        assert!(ok.success, "expected swap success: {ok:?}");
        assert!(ok.error.is_none());
        assert_eq!(fs::read(&target).expect("read swapped target"), v2_bytes);
        assert!(!backup.exists());
        assert!(!staging_root.exists());

        // Consuming UpdateApplyResult returns it once and deletes the file.
        let consumed = consume_update_apply_result(dir.path()).expect("consume result");
        assert!(consumed.success);
        assert_eq!(consumed.to_version, "0.2.0");
        assert!(consume_update_apply_result(dir.path()).is_none());

        // Simulated mid-swap failure: staged is a directory while target's parent cannot replace
        // or staged disappears / is unwritable -> test rollback when target->backup succeeds
        // and staged->target fails by pointing staged to a non-empty directory while target is
        // replaced cleanly? Better: make staged a directory inside a separate nonexistent path or
        // test both pre-swap SHA mismatch AND mid-swap failure rollback!
        let rollback_dir = tempfile::tempdir().expect("rollback tempdir");
        let rb_target = rollback_dir.path().join("app.bin");
        let rb_backup = rollback_dir.path().join("app.bin.bak");
        let rb_staged = rollback_dir.path().join("staged.bin");
        let rb_result = rollback_dir.path().join(UPDATE_APPLY_RESULT_FILENAME);
        fs::write(&rb_target, b"stable-v1").expect("write stable v1");
        fs::write(&rb_staged, b"corrupted-v2").expect("write corrupted v2");

        // Case A: SHA-256 mismatch aborts BEFORE touching target and records error result.
        let bad_sha_plan = UpdatePlan {
            parent_pid: 0,
            from_version: "0.1.16".to_string(),
            to_version: "0.2.0".to_string(),
            to_tag: "v0.2.0".to_string(),
            staged_path: rb_staged.clone(),
            target_path: rb_target.clone(),
            backup_path: rb_backup.clone(),
            staging_root: rollback_dir.path().join("stage-a"),
            result_file: rb_result.clone(),
            relaunch_path: rb_target.clone(),
            relaunch_args: Vec::new(),
            expected_sha256: Some("0".repeat(64)),
            is_macos_bundle: false,
            verify_binary_header: false,
        };
        let bad_sha_res =
            apply_update_plan_with_options(&bad_sha_plan, false, false, 2, Duration::from_millis(1));
        assert!(!bad_sha_res.success);
        assert!(bad_sha_res.error.as_deref().is_some_and(|e| e.contains("SHA-256 mismatch")));
        assert_eq!(fs::read(&rb_target).expect("target untouched"), b"stable-v1");

        // Case B: Mid-swap rollback (target moved to backup, then staged cannot move into target
        // because staged_path == target_path after backup rename -> staged no longer exists!).
        let mid_fail_plan = UpdatePlan {
            parent_pid: 0,
            from_version: "0.1.16".to_string(),
            to_version: "0.2.0".to_string(),
            to_tag: "v0.2.0".to_string(),
            staged_path: rb_target.clone(),
            target_path: rb_target.clone(),
            backup_path: rb_backup.clone(),
            staging_root: rollback_dir.path().join("stage-b"),
            result_file: rb_result.clone(),
            relaunch_path: rb_target.clone(),
            relaunch_args: Vec::new(),
            expected_sha256: None,
            is_macos_bundle: false,
            verify_binary_header: false,
        };
        let mid_res =
            apply_update_plan_with_options(&mid_fail_plan, false, false, 2, Duration::from_millis(1));
        assert!(!mid_res.success);
        assert!(
            mid_res
                .error
                .as_deref()
                .is_some_and(|e| e.contains("rolled back to previous version")),
            "expected rollback message, got: {mid_res:?}"
        );
        assert_eq!(
            fs::read(&rb_target).expect("rolled back target must match original"),
            b"stable-v1"
        );
        assert!(!rb_backup.exists());

        // Plan arg parser test.
        let parsed = parse_apply_update_plan_arg([
            "palex".to_string(),
            "--apply-update".to_string(),
            "--plan".to_string(),
            "/tmp/plan.json".to_string(),
        ]);
        assert_eq!(parsed, Some(PathBuf::from("/tmp/plan.json")));
        assert_eq!(
            parse_apply_update_plan_arg(["palex".to_string(), "--plan".to_string(), "/tmp/x".to_string()]),
            None
        );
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

        assert!(build_updater_client("0.1.8", UpdaterTransportMode::SystemProxy, false).is_ok());
        assert!(build_updater_client("0.1.8", UpdaterTransportMode::Direct, false).is_ok());
    }
}
