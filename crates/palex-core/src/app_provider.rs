//! Cross-platform application discovery and non-blocking application launcher.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::CoreError;
use crate::frecency::OsAppUsage;

/// Maximum directory recursion depth when scanning macOS application roots.
pub const MAX_APP_SCAN_DEPTH: usize = 2;

/// Maximum directory recursion depth when scanning Windows Start Menu roots
/// (allows `Programs/Vendor/Sub/App.lnk`).
pub const MAX_WINDOWS_SCAN_DEPTH: usize = 3;

/// Discovered desktop application metadata indexed by the launcher.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppEntry {
    pub id: String,
    pub name: String,
    pub bundle_id: Option<String>,
    pub path: PathBuf,
    pub icon_source: Option<PathBuf>,
    pub keywords: Vec<String>,
}

/// Returns the default OS-specific directories scanned for installed applications.
pub fn default_app_directories() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let mut dirs = vec![
            PathBuf::from("/Applications"),
            PathBuf::from("/System/Applications"),
            PathBuf::from("/System/Applications/Utilities"),
            PathBuf::from("/System/Library/CoreServices/Applications"),
            PathBuf::from("/System/Library/CoreServices/Finder.app"),
        ];
        if let Some(home) = std::env::var_os("HOME") {
            dirs.push(PathBuf::from(home).join("Applications"));
        }
        dirs
    }

    #[cfg(target_os = "windows")]
    {
        let mut dirs = Vec::new();
        if let Some(program_data) = std::env::var_os("ProgramData") {
            dirs.push(
                PathBuf::from(program_data)
                    .join("Microsoft")
                    .join("Windows")
                    .join("Start Menu")
                    .join("Programs"),
            );
        }
        if let Some(app_data) = std::env::var_os("APPDATA") {
            dirs.push(
                PathBuf::from(app_data)
                    .join("Microsoft")
                    .join("Windows")
                    .join("Start Menu")
                    .join("Programs"),
            );
        }
        dirs
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let mut dirs = vec![PathBuf::from("/usr/share/applications")];
        if let Some(home) = std::env::var_os("HOME") {
            dirs.push(
                PathBuf::from(home)
                    .join(".local")
                    .join("share")
                    .join("applications"),
            );
        }
        dirs
    }
}

/// Discovers installed applications from the platform's default application roots.
pub fn discover_installed_apps() -> Vec<AppEntry> {
    let dirs = default_app_directories();
    scan_app_directories(&dirs)
}

/// Scans the provided directories for applications using the active platform's conventions.
///
/// - On macOS: discovers `.app` bundles (depth `<= 2`) and parses `Contents/Info.plist`.
/// - On Windows: discovers `.lnk` / `.exe` Start Menu entries (depth `<= 3`).
/// - On other platforms: discovers `.desktop` or `.app` entries cleanly (depth `<= 2`).
pub fn scan_app_directories(dirs: &[PathBuf]) -> Vec<AppEntry> {
    #[cfg(target_os = "macos")]
    {
        scan_macos_app_bundles(dirs)
    }

    #[cfg(target_os = "windows")]
    {
        scan_windows_app_entries(dirs)
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        scan_fallback_app_entries(dirs)
    }
}

/// Scans `dirs` for macOS `.app` bundles up to depth `<= 2`, parsing `Contents/Info.plist`
/// and deduplicating deterministically by canonical bundle path and `CFBundleIdentifier`.
///
/// Exposed unconditionally so mock `.app` bundle tests run identically across all platforms.
pub fn scan_macos_app_bundles(dirs: &[PathBuf]) -> Vec<AppEntry> {
    let mut apps = Vec::new();
    let mut seen_paths: HashSet<PathBuf> = HashSet::new();
    let mut seen_bundle_ids: HashSet<String> = HashSet::new();
    let mut seen_dirs: HashSet<PathBuf> = HashSet::new();

    for root in dirs {
        if !root.is_dir() {
            continue;
        }
        if is_app_bundle_path(root) {
            record_macos_app_bundle(root, &mut seen_paths, &mut seen_bundle_ids, &mut apps);
            continue;
        }
        walk_macos_dir(
            root,
            0,
            &mut seen_dirs,
            &mut seen_paths,
            &mut seen_bundle_ids,
            &mut apps,
        );
    }

    apps.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.path.cmp(&b.path))
    });
    apps
}

fn walk_macos_dir(
    dir: &Path,
    depth: usize,
    seen_dirs: &mut HashSet<PathBuf>,
    seen_paths: &mut HashSet<PathBuf>,
    seen_bundle_ids: &mut HashSet<String>,
    out: &mut Vec<AppEntry>,
) {
    let canonical_dir = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if !seen_dirs.insert(canonical_dir) {
        return;
    }

    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<PathBuf> = read_dir.filter_map(|e| e.ok().map(|d| d.path())).collect();
    children.sort();

    for path in children {
        if is_hidden_name(&path) {
            continue;
        }
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }

        if is_app_bundle_path(&path) {
            record_macos_app_bundle(&path, seen_paths, seen_bundle_ids, out);
        } else if depth + 1 < MAX_APP_SCAN_DEPTH {
            walk_macos_dir(
                &path,
                depth + 1,
                seen_dirs,
                seen_paths,
                seen_bundle_ids,
                out,
            );
        }
    }
}

fn record_macos_app_bundle(
    path: &Path,
    seen_paths: &mut HashSet<PathBuf>,
    seen_bundle_ids: &mut HashSet<String>,
    out: &mut Vec<AppEntry>,
) {
    let canonical_bundle = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !seen_paths.insert(canonical_bundle) {
        return;
    }
    if let Some(entry) = parse_macos_app_bundle(path) {
        if let Some(ref bid) = entry.bundle_id
            && !seen_bundle_ids.insert(bid.to_lowercase())
        {
            return;
        }
        out.push(entry);
    }
}

fn is_app_bundle_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
}

fn is_hidden_name(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| name.starts_with('.'))
}

/// Parses a single macOS `.app` bundle's `Contents/Info.plist` into an [`AppEntry`].
pub fn parse_macos_app_bundle(bundle_path: &Path) -> Option<AppEntry> {
    let stem = bundle_path.file_stem()?.to_string_lossy().trim().to_string();
    if stem.is_empty() {
        return None;
    }

    let plist_path = bundle_path.join("Contents").join("Info.plist");
    let mut display_name: Option<String> = None;
    let mut bundle_name: Option<String> = None;
    let mut bundle_id: Option<String> = None;
    let mut icon_file: Option<String> = None;
    let mut icon_name: Option<String> = None;

    if plist_path.is_file()
        && let Ok(plist::Value::Dictionary(dict)) = plist::Value::from_file(&plist_path)
    {
        display_name = plist_non_empty_string(&dict, "CFBundleDisplayName");
        bundle_name = plist_non_empty_string(&dict, "CFBundleName");
        bundle_id = plist_non_empty_string(&dict, "CFBundleIdentifier");
        icon_file = plist_non_empty_string(&dict, "CFBundleIconFile");
        icon_name = plist_non_empty_string(&dict, "CFBundleIconName");
    }

    let name = display_name
        .or_else(|| bundle_name.clone())
        .unwrap_or_else(|| stem.clone());

    let id = match &bundle_id {
        Some(bid) => format!("app:{bid}"),
        None => format!("app:path:{}", short_path_hash(bundle_path)),
    };

    let mut keywords = Vec::new();
    push_unique_keyword(&mut keywords, &name, &stem);
    if let Some(ref bn) = bundle_name {
        push_unique_keyword(&mut keywords, &name, bn);
    }
    for localized in read_macos_localized_names(bundle_path) {
        push_unique_keyword(&mut keywords, &name, &localized);
    }
    // Only promote non-generic bundle identifier tails (e.g. `VSCode` from `com.microsoft.VSCode`).
    // Generic suffixes such as `desktop`, `mac`, `macos`, `client`, or `app` must NOT enter
    // high-priority keywords or they pollute unrelated searches (e.g. `desk` -> `com.foo.desktop`).
    if let Some(ref bid) = bundle_id
        && let Some(tail) = bid.rsplit('.').next()
        && !is_generic_bundle_segment(tail)
    {
        push_unique_keyword(&mut keywords, &name, tail);
    }

    let icon_source = resolve_macos_icon_path(
        bundle_path,
        icon_file.as_deref(),
        icon_name.as_deref(),
    );

    Some(AppEntry {
        id,
        name,
        bundle_id,
        path: bundle_path.to_path_buf(),
        icon_source,
        keywords,
    })
}

/// Returns `true` for generic packaging/platform bundle identifier segments that should not
/// become standalone search keywords (e.g. `com.foo.desktop` must not rank for `"desk"`).
pub(crate) fn is_generic_bundle_segment(segment: &str) -> bool {
    let lower = segment.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "" | "com"
            | "org"
            | "io"
            | "net"
            | "dev"
            | "ai"
            | "cn"
            | "co"
            | "me"
            | "xyz"
            | "github"
            | "gitlab"
            | "desktop"
            | "mac"
            | "macos"
            | "osx"
            | "darwin"
            | "win"
            | "win32"
            | "win64"
            | "windows"
            | "linux"
            | "client"
            | "app"
            | "application"
            | "gui"
            | "ui"
            | "main"
            | "launcher"
            | "helper"
            | "agent"
            | "service"
            | "daemon"
            | "core"
            | "host"
            | "shell"
            | "bin"
            | "release"
    )
}

/// Extracts localized display names (`CFBundleDisplayName` / `CFBundleName`) from a macOS
/// `.app` bundle's `InfoPlist.strings` (`zh-Hans`, `zh_CN`, `zh-Hant`, `en`) and macOS 13+
/// `InfoPlist.loctable` without spawning subprocesses.
fn read_macos_localized_names(bundle_path: &Path) -> Vec<String> {
    const LPROJ_DIRS: &[&str] = &[
        "zh-Hans.lproj",
        "zh_CN.lproj",
        "zh-Hant.lproj",
        "en.lproj",
    ];
    const LOCTABLE_LOCALES: &[&str] = &[
        "zh_CN",
        "zh-Hans",
        "zh_Hans",
        "zh-Hans_CN",
        "zh_TW",
        "zh-Hant",
        "en",
        "en_US",
    ];

    let resources_dir = bundle_path.join("Contents").join("Resources");
    if !resources_dir.is_dir() {
        return Vec::new();
    }

    let mut out = Vec::new();

    // 1. Legacy & third-party `*.lproj/InfoPlist.strings` (bplist, XML plist, UTF-8, or UTF-16).
    for lproj in LPROJ_DIRS {
        let strings_path = resources_dir.join(lproj).join("InfoPlist.strings");
        if let Ok(bytes) = fs::read(&strings_path) {
            for value in parse_infoplist_strings_names(&bytes) {
                if !out.iter().any(|e: &String| e.eq_ignore_ascii_case(&value)) {
                    out.push(value);
                }
            }
        }
    }

    // 2. Modern macOS 13+ system app `InfoPlist.loctable` (binary plist keyed by locale).
    let loctable_path = resources_dir.join("InfoPlist.loctable");
    if loctable_path.is_file()
        && let Ok(plist::Value::Dictionary(root)) = plist::Value::from_file(&loctable_path)
    {
        for locale in LOCTABLE_LOCALES {
            if let Some(plist::Value::Dictionary(locale_dict)) = root.get(locale) {
                for key in ["CFBundleDisplayName", "CFBundleName"] {
                    if let Some(value) = plist_non_empty_string(locale_dict, key)
                        && !out.iter().any(|e| e.eq_ignore_ascii_case(&value))
                    {
                        out.push(value);
                    }
                }
            }
        }
    }

    out
}

fn parse_infoplist_strings_names(bytes: &[u8]) -> Vec<String> {
    if bytes.is_empty() {
        return Vec::new();
    }

    // Binary plist (`bplist00...`) or XML plist (`<?xml...`).
    if bytes.starts_with(b"bplist") || bytes.starts_with(b"<?xml") {
        if let Ok(plist::Value::Dictionary(dict)) = plist::Value::from_reader(Cursor::new(bytes)) {
            let mut names = Vec::new();
            for key in ["CFBundleDisplayName", "CFBundleName"] {
                if let Some(v) = plist_non_empty_string(&dict, key)
                    && !names.iter().any(|e: &String| e.eq_ignore_ascii_case(&v))
                {
                    names.push(v);
                }
            }
            return names;
        }
        return Vec::new();
    }

    let Some(decoded) = decode_strings_text(bytes) else {
        return Vec::new();
    };
    parse_openstep_strings_names(&decoded)
}

fn decode_strings_text(bytes: &[u8]) -> Option<String> {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let payload = &bytes[2..];
        let units: Vec<u16> = payload
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        return Some(String::from_utf16_lossy(&units));
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let payload = &bytes[2..];
        let units: Vec<u16> = payload
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes(*c))
            .collect();
        return Some(String::from_utf16_lossy(&units));
    }
    let utf8_slice = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    Some(String::from_utf8_lossy(utf8_slice).into_owned())
}

fn parse_openstep_strings_names(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let len = chars.len();
    let mut i = 0;
    let mut display_name: Option<String> = None;
    let mut bundle_name: Option<String> = None;

    while i < len {
        skip_strings_ws_and_comments(&chars, &mut i);
        if i >= len {
            break;
        }
        let Some(key) = read_strings_token(&chars, &mut i) else {
            i += 1;
            continue;
        };
        skip_strings_ws_and_comments(&chars, &mut i);
        if i >= len || chars[i] != '=' {
            while i < len && chars[i] != ';' && chars[i] != '\n' {
                i += 1;
            }
            if i < len {
                i += 1;
            }
            continue;
        }
        i += 1; // consume '='
        skip_strings_ws_and_comments(&chars, &mut i);
        let Some(val) = read_strings_token(&chars, &mut i) else {
            while i < len && chars[i] != ';' && chars[i] != '\n' {
                i += 1;
            }
            if i < len {
                i += 1;
            }
            continue;
        };
        skip_strings_ws_and_comments(&chars, &mut i);
        if i < len && chars[i] == ';' {
            i += 1;
        }

        let trimmed = val.trim();
        if !trimmed.is_empty() {
            if key == "CFBundleDisplayName" && display_name.is_none() {
                display_name = Some(trimmed.to_string());
            } else if key == "CFBundleName" && bundle_name.is_none() {
                bundle_name = Some(trimmed.to_string());
            }
        }
    }

    let mut out = Vec::new();
    if let Some(dn) = display_name {
        out.push(dn);
    }
    if let Some(bn) = bundle_name
        && !out.iter().any(|e| e.eq_ignore_ascii_case(&bn))
    {
        out.push(bn);
    }
    out
}

fn skip_strings_ws_and_comments(chars: &[char], i: &mut usize) {
    let len = chars.len();
    while *i < len {
        let ch = chars[*i];
        if ch.is_whitespace() || ch == '\u{FEFF}' {
            *i += 1;
            continue;
        }
        if ch == '/' && *i + 1 < len {
            if chars[*i + 1] == '/' {
                *i += 2;
                while *i < len && chars[*i] != '\n' {
                    *i += 1;
                }
                continue;
            }
            if chars[*i + 1] == '*' {
                *i += 2;
                while *i + 1 < len && !(chars[*i] == '*' && chars[*i + 1] == '/') {
                    *i += 1;
                }
                *i = (*i + 2).min(len);
                continue;
            }
        }
        break;
    }
}

fn read_strings_token(chars: &[char], i: &mut usize) -> Option<String> {
    let len = chars.len();
    if *i >= len {
        return None;
    }
    if chars[*i] == '"' {
        *i += 1;
        let mut out = String::new();
        while *i < len {
            let ch = chars[*i];
            if ch == '"' {
                *i += 1;
                return Some(out);
            }
            if ch == '\\' && *i + 1 < len {
                *i += 1;
                let esc = chars[*i];
                match esc {
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    'U' | 'u' if *i + 4 < len => {
                        let hex: String = chars[*i + 1..=*i + 4].iter().collect();
                        if let Ok(code) = u32::from_str_radix(&hex, 16)
                            && let Some(decoded) = char::from_u32(code)
                        {
                            out.push(decoded);
                            *i += 4;
                        } else {
                            out.push(esc);
                        }
                    }
                    other => out.push(other),
                }
                *i += 1;
                continue;
            }
            out.push(ch);
            *i += 1;
        }
        return Some(out);
    }

    // Unquoted identifier key (e.g. `CFBundleDisplayName = "...";`).
    let start = *i;
    while *i < len && !chars[*i].is_whitespace() && chars[*i] != '=' && chars[*i] != ';' {
        *i += 1;
    }
    if *i > start {
        Some(chars[start..*i].iter().collect())
    } else {
        None
    }
}

fn plist_non_empty_string(dict: &plist::Dictionary, key: &str) -> Option<String> {
    dict.get(key)
        .and_then(|v| v.as_string())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn resolve_macos_icon_path(
    bundle_path: &Path,
    icon_file: Option<&str>,
    icon_name: Option<&str>,
) -> Option<PathBuf> {
    let resources_dir = bundle_path.join("Contents").join("Resources");
    if !resources_dir.is_dir() {
        return None;
    }

    for candidate in [icon_file, icon_name].into_iter().flatten() {
        let direct = resources_dir.join(candidate);
        if direct.is_file() {
            return Some(direct);
        }
        if !candidate.to_ascii_lowercase().ends_with(".icns") {
            let with_ext = resources_dir.join(format!("{candidate}.icns"));
            if with_ext.is_file() {
                return Some(with_ext);
            }
        }
    }

    let app_icon = resources_dir.join("AppIcon.icns");
    if app_icon.is_file() {
        return Some(app_icon);
    }

    let Ok(read_dir) = fs::read_dir(&resources_dir) else {
        return None;
    };
    let mut icns_files: Vec<PathBuf> = read_dir
        .filter_map(|e| e.ok().map(|d| d.path()))
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("icns"))
        })
        .collect();
    icns_files.sort();
    icns_files.into_iter().next()
}

fn push_unique_keyword(keywords: &mut Vec<String>, primary_name: &str, candidate: &str) {
    let trimmed = candidate.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(primary_name) {
        return;
    }
    if !keywords.iter().any(|k| k.eq_ignore_ascii_case(trimmed)) {
        keywords.push(trimmed.to_string());
    }
}

fn short_path_hash(path: &Path) -> String {
    let mut hasher = Sha256::new();
    hasher.update(path.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Returns `true` when a Windows Start Menu shortcut stem looks like an
/// uninstaller or installer helper that should be omitted from launcher results.
pub fn is_windows_uninstaller_name(stem: &str) -> bool {
    let trimmed = stem.trim();
    if trimmed.is_empty() {
        return false;
    }
    // Match Simplified Chinese "uninstall" using pure 7-bit ASCII escapes.
    if trimmed.contains("\u{5378}\u{8F7D}") {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("uninstall")
        || lower.starts_with("uninst")
        || lower.starts_with("unins0")
        || lower.starts_with("remove ")
        || lower.ends_with(" uninstall")
        || lower.contains(" uninstall ")
        || lower == "setup"
        || lower.starts_with("setup ")
        || lower.ends_with(" setup")
        || lower.ends_with("-setup")
        || lower.ends_with("_setup")
}

/// Scans `dirs` for Windows Start Menu `.lnk` and `.exe` entries up to
/// [`MAX_WINDOWS_SCAN_DEPTH`], skipping noisy uninstaller shortcuts, capturing
/// nested folder names as search keywords, and attaching `icon_source` for
/// Win32 shell icon extraction.
///
/// Exposed unconditionally so mock Start Menu tests run identically across all platforms.
pub fn scan_windows_app_entries(dirs: &[PathBuf]) -> Vec<AppEntry> {
    let mut apps = Vec::new();
    let mut seen_paths: HashSet<PathBuf> = HashSet::new();
    let mut seen_names: HashSet<String> = HashSet::new();
    let mut seen_dirs: HashSet<PathBuf> = HashSet::new();

    for root in dirs {
        if !root.is_dir() {
            continue;
        }
        walk_windows_dir(
            root,
            0,
            &[],
            &mut seen_dirs,
            &mut seen_paths,
            &mut seen_names,
            &mut apps,
        );
    }

    apps.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.path.cmp(&b.path))
    });
    apps
}

fn walk_windows_dir(
    dir: &Path,
    depth: usize,
    folder_keywords: &[String],
    seen_dirs: &mut HashSet<PathBuf>,
    seen_paths: &mut HashSet<PathBuf>,
    seen_names: &mut HashSet<String>,
    out: &mut Vec<AppEntry>,
) {
    let canonical_dir = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if !seen_dirs.insert(canonical_dir) {
        return;
    }
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<PathBuf> = read_dir.filter_map(|e| e.ok().map(|d| d.path())).collect();
    children.sort();

    for path in children {
        if is_hidden_name(&path) {
            continue;
        }
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            if depth + 1 < MAX_WINDOWS_SCAN_DEPTH {
                let mut next_keywords = folder_keywords.to_vec();
                if let Some(folder_name) = path
                    .file_name()
                    .map(|n| n.to_string_lossy().trim().to_string())
                    .filter(|n| !n.is_empty())
                {
                    next_keywords.push(folder_name);
                }
                walk_windows_dir(
                    &path,
                    depth + 1,
                    &next_keywords,
                    seen_dirs,
                    seen_paths,
                    seen_names,
                    out,
                );
            }
            continue;
        }
        let is_shortcut = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk") || ext.eq_ignore_ascii_case("exe"));
        if !is_shortcut {
            continue;
        }
        let canonical = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if !seen_paths.insert(canonical) {
            continue;
        }
        let Some(stem) = path.file_stem().map(|s| s.to_string_lossy().trim().to_string()) else {
            continue;
        };
        if stem.is_empty() || is_windows_uninstaller_name(&stem) {
            continue;
        }
        if !seen_names.insert(stem.to_lowercase()) {
            continue;
        }
        let mut keywords = Vec::new();
        if depth > 0 {
            for folder in folder_keywords {
                push_unique_keyword(&mut keywords, &stem, folder);
            }
        }
        let id = format!("app:win:{}", short_path_hash(&path));
        let icon_source = Some(path.clone());
        out.push(AppEntry {
            id,
            name: stem,
            bundle_id: None,
            path,
            icon_source,
            keywords,
        });
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn scan_fallback_app_entries(dirs: &[PathBuf]) -> Vec<AppEntry> {
    let mut apps = scan_macos_app_bundles(dirs);
    let mut seen_paths: HashSet<PathBuf> = apps.iter().map(|a| a.path.clone()).collect();

    for root in dirs {
        let Ok(read_dir) = fs::read_dir(root) else {
            continue;
        };
        let mut children: Vec<PathBuf> =
            read_dir.filter_map(|e| e.ok().map(|d| d.path())).collect();
        children.sort();

        for path in children {
            let is_desktop = path.is_file()
                && path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("desktop"));
            if !is_desktop || !seen_paths.insert(path.clone()) {
                continue;
            }
            let Some(stem) = path.file_stem().map(|s| s.to_string_lossy().trim().to_string())
            else {
                continue;
            };
            if stem.is_empty() {
                continue;
            }
            let id = format!("app:desktop:{}", short_path_hash(&path));
            apps.push(AppEntry {
                id,
                name: stem,
                bundle_id: None,
                path,
                icon_source: None,
                keywords: Vec::new(),
            });
        }
    }

    apps.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.path.cmp(&b.path))
    });
    apps
}

/// Parses XML or binary plist output from `mdls -plist - -name kMDItemUseCount -name kMDItemLastUsedDate`
/// into an ordered list of [`OsAppUsage`] entries matching the queried paths.
pub fn parse_mdls_plist_usage(bytes: &[u8]) -> Vec<OsAppUsage> {
    if bytes.is_empty() {
        return Vec::new();
    }
    let Ok(plist::Value::Array(items)) = plist::Value::from_reader(Cursor::new(bytes)) else {
        return Vec::new();
    };
    items
        .into_iter()
        .map(|value| {
            let plist::Value::Dictionary(dict) = value else {
                return OsAppUsage::default();
            };
            let use_count = dict
                .get("kMDItemUseCount")
                .and_then(|v| v.as_unsigned_integer().or_else(|| {
                    v.as_signed_integer()
                        .and_then(|n| u64::try_from(n).ok())
                }))
                .map(|n| n.min(u64::from(u32::MAX)) as u32)
                .unwrap_or(0);
            let last_used_ms = dict
                .get("kMDItemLastUsedDate")
                .and_then(|v| v.as_date())
                .and_then(|date| {
                    let st: SystemTime = date.into();
                    st.duration_since(UNIX_EPOCH)
                        .ok()
                        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
                });
            OsAppUsage {
                use_count,
                last_used_ms,
            }
        })
        .collect()
}

#[cfg(target_os = "macos")]
fn is_standard_macos_app_location(path: &Path) -> bool {
    if path.starts_with("/Applications")
        || path.starts_with("/System/Applications")
        || path.starts_with("/System/Library/CoreServices")
    {
        return true;
    }
    if let Some(home) = std::env::var_os("HOME") {
        let user_apps = PathBuf::from(home).join("Applications");
        if path.starts_with(&user_apps) {
            return true;
        }
    }
    false
}

/// Collects OS-level application usage metadata in a single background batch call on macOS
/// (reading Spotlight `kMDItemUseCount` and `kMDItemLastUsedDate` via `mdls -plist -` for apps
/// under standard macOS application roots). Returns an empty map on other platforms, when
/// `PALEX_DISABLE_OS_USAGE` is set, or on any I/O failure.
pub fn collect_os_app_usage(apps: &[AppEntry]) -> HashMap<PathBuf, OsAppUsage> {
    #[cfg(target_os = "macos")]
    {
        if std::env::var_os("PALEX_DISABLE_OS_USAGE").is_some() {
            return HashMap::new();
        }
        let eligible: Vec<&Path> = apps
            .iter()
            .map(|a| a.path.as_path())
            .filter(|p| is_standard_macos_app_location(p) && p.exists())
            .collect();
        if eligible.is_empty() {
            return HashMap::new();
        }

        let mut cmd = Command::new("mdls");
        cmd.args([
            "-plist",
            "-",
            "-name",
            "kMDItemUseCount",
            "-name",
            "kMDItemLastUsedDate",
        ]);
        for path in &eligible {
            cmd.arg(path);
        }
        cmd.stdin(Stdio::null()).stderr(Stdio::null());

        let Ok(output) = cmd.output() else {
            return HashMap::new();
        };
        if !output.status.success() {
            return HashMap::new();
        }

        let parsed = parse_mdls_plist_usage(&output.stdout);
        if parsed.len() != eligible.len() {
            return HashMap::new();
        }

        let mut map = HashMap::with_capacity(eligible.len());
        for (path, usage) in eligible.into_iter().zip(parsed) {
            if usage.use_count > 0 || usage.last_used_ms.is_some() {
                map.insert(path.to_path_buf(), usage);
            }
        }
        map
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = apps;
        HashMap::new()
    }
}

/// Launches an application bundle or shortcut asynchronously without blocking the caller.
pub fn launch_application(path: &Path) -> Result<(), CoreError> {
    if !path.exists() {
        return Err(CoreError::InvalidPath(format!(
            "application path does not exist: {}",
            path.display()
        )));
    }

    #[cfg(target_os = "macos")]
    {
        spawn_detached_os("open", &[path.as_os_str().to_os_string()], None)
    }

    #[cfg(target_os = "windows")]
    {
        launch_windows_shell_execute(path.as_os_str(), None, None)
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        spawn_detached_os("xdg-open", &[path.as_os_str().to_os_string()], None)
    }
}

/// Opens a local filesystem path or safe URL (`http://`, `https://`, `mailto:`, `file://`)
/// using the host operating system's default handler without blocking the caller.
pub fn open_path_or_url(target: &str) -> Result<(), CoreError> {
    let classified = classify_open_target(target)?;

    #[cfg(target_os = "macos")]
    {
        let arg = build_macos_open_arg(&classified);
        spawn_detached_os("open", &[arg], None)
    }

    #[cfg(target_os = "windows")]
    {
        let target_os = match classified {
            OpenTarget::Url(url) => OsString::from(url),
            OpenTarget::Path(path) => path.into_os_string(),
        };
        launch_windows_shell_execute(&target_os, None, None)
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let arg = match classified {
            OpenTarget::Url(url) => OsString::from(url),
            OpenTarget::Path(path) => path.into_os_string(),
        };
        spawn_detached_os("xdg-open", &[arg], None)
    }
}

/// Reveals a file or folder in the platform's native file manager
/// (Finder on macOS, Explorer on Windows, default desktop file manager on Linux).
pub fn reveal_in_file_manager(path: &Path) -> Result<(), CoreError> {
    if !path.exists() {
        return Err(CoreError::InvalidPath(format!(
            "path to reveal does not exist: {}",
            path.display()
        )));
    }

    #[cfg(target_os = "macos")]
    {
        let args = build_macos_reveal_args(path);
        spawn_detached_os("open", &args, None)
    }

    #[cfg(target_os = "windows")]
    {
        let params = OsString::from(build_windows_reveal_params(path));
        launch_windows_shell_execute(std::ffi::OsStr::new("explorer.exe"), Some(&params), None)
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let target_dir = build_linux_reveal_target(path);
        spawn_detached_os("xdg-open", &[target_dir.into_os_string()], None)
    }
}

/// Launches an external terminal window with an optional command, working directory,
/// and preferred terminal application.
///
/// - **Windows**: tries `wt.exe` first and falls back to `powershell.exe` (or honors an explicit
///   `powershell`/`pwsh` preference).
/// - **macOS**: supports `Terminal` (default), `iTerm` / `iTerm2`, and `Ghostty` via safe
///   escaped AppleScript or `open -a` / `open -na`.
/// - **Linux**: tries `preferred_app` (if given), `x-terminal-emulator`, `gnome-terminal`,
///   `konsole`, and `xterm`.
pub fn launch_external_terminal(
    command: Option<&str>,
    cwd: Option<&Path>,
    preferred_app: Option<&str>,
) -> Result<(), CoreError> {
    let clean_command = sanitize_optional_command(command)?;
    let clean_preferred = sanitize_optional_app_name(preferred_app)?;
    validate_optional_cwd(cwd)?;

    #[cfg(target_os = "macos")]
    {
        let spec = build_macos_terminal_invocation(clean_command, cwd, clean_preferred);
        let args: Vec<OsString> = spec.args.into_iter().map(OsString::from).collect();
        spawn_detached_os(&spec.program, &args, spec.cwd.as_deref())
    }

    #[cfg(target_os = "windows")]
    {
        let candidates = build_windows_terminal_invocations(clean_command, cwd, clean_preferred);
        spawn_terminal_fallback_chain(&candidates)
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let candidates = build_linux_terminal_invocations(clean_command, cwd, clean_preferred);
        spawn_terminal_fallback_chain(&candidates)
    }
}

/// Launches an external terminal window executing `program` with explicit `args` as safe argv
/// (never interpolating untrusted tokens into shell, AppleScript, or PowerShell code).
pub fn launch_external_terminal_argv(
    program: &str,
    args: &[&str],
    cwd: Option<&Path>,
    preferred_app: Option<&str>,
) -> Result<(), CoreError> {
    let clean_program = sanitize_argv_token(program, "program")?;
    let mut clean_args: Vec<&str> = Vec::with_capacity(args.len());
    for arg in args {
        clean_args.push(sanitize_argv_token(arg, "argument")?);
    }
    let clean_preferred = sanitize_optional_app_name(preferred_app)?;
    validate_optional_cwd(cwd)?;

    #[cfg(target_os = "macos")]
    {
        let spec = build_macos_terminal_argv_invocation(
            clean_program,
            &clean_args,
            cwd,
            clean_preferred,
        );
        let os_args: Vec<OsString> = spec.args.into_iter().map(OsString::from).collect();
        spawn_detached_os(&spec.program, &os_args, spec.cwd.as_deref())
    }

    #[cfg(target_os = "windows")]
    {
        let candidates = build_windows_terminal_argv_invocations(
            clean_program,
            &clean_args,
            cwd,
            clean_preferred,
        );
        spawn_terminal_fallback_chain(&candidates)
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let candidates = build_linux_terminal_argv_invocations(
            clean_program,
            &clean_args,
            cwd,
            clean_preferred,
        );
        spawn_terminal_fallback_chain(&candidates)
    }
}

fn validate_optional_cwd(cwd: Option<&Path>) -> Result<(), CoreError> {
    let Some(dir) = cwd else {
        return Ok(());
    };
    let dir_str = dir.to_string_lossy();
    if dir_str.bytes().any(|b| b == 0 || b == b'\r' || b == b'\n') {
        return Err(CoreError::InvalidPath(
            "terminal working directory contains control characters".to_string(),
        ));
    }
    if !dir.is_dir() {
        return Err(CoreError::InvalidPath(format!(
            "terminal working directory does not exist: {}",
            dir.display()
        )));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum OpenTarget {
    Url(String),
    Path(PathBuf),
}

fn classify_open_target(raw: &str) -> Result<OpenTarget, CoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CoreError::InvalidPath(
            "target path or URL cannot be empty".to_string(),
        ));
    }
    if trimmed.bytes().any(|b| b == 0 || b == b'\r' || b == b'\n') {
        return Err(CoreError::InvalidPath(
            "target path or URL contains control characters".to_string(),
        ));
    }

    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:")
        || lower.starts_with("file://")
    {
        return Ok(OpenTarget::Url(trimmed.to_string()));
    }
    if lower.starts_with("javascript:")
        || lower.starts_with("vbscript:")
        || lower.starts_with("data:")
    {
        return Err(CoreError::InvalidPath(format!(
            "disallowed URL scheme: {trimmed}"
        )));
    }

    let path = PathBuf::from(trimmed);
    if !path.exists() {
        return Err(CoreError::InvalidPath(format!(
            "target path does not exist: {}",
            path.display()
        )));
    }
    Ok(OpenTarget::Path(path))
}

#[cfg(any(target_os = "macos", test))]
fn build_macos_open_arg(target: &OpenTarget) -> OsString {
    match target {
        OpenTarget::Url(url) => OsString::from(url),
        OpenTarget::Path(path) => {
            if path.to_string_lossy().starts_with('-') {
                let mut prefixed = OsString::from("./");
                prefixed.push(path.as_os_str());
                prefixed
            } else {
                path.as_os_str().to_os_string()
            }
        }
    }
}

#[cfg(any(target_os = "macos", test))]
fn build_macos_reveal_args(path: &Path) -> Vec<OsString> {
    vec![OsString::from("-R"), path.as_os_str().to_os_string()]
}

#[cfg(any(target_os = "windows", test))]
fn build_windows_reveal_params(path: &Path) -> String {
    let clean = path.display().to_string().replace('"', "");
    format!("/select,\"{clean}\"")
}

#[cfg(any(not(any(target_os = "macos", target_os = "windows")), test))]
fn build_linux_reveal_target(path: &Path) -> PathBuf {
    if path.is_dir() {
        path.to_path_buf()
    } else {
        path.parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(path)
            .to_path_buf()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TerminalInvocation {
    program: String,
    args: Vec<String>,
    cwd: Option<PathBuf>,
    #[cfg(any(target_os = "windows", test))]
    new_console: bool,
}

fn sanitize_optional_command(command: Option<&str>) -> Result<Option<&str>, CoreError> {
    let Some(cmd) = command.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if cmd
        .bytes()
        .any(|b| b == 0 || b == b'\r' || b == b'\n' || (b < 0x20 && b != b'\t') || b == 0x7f)
    {
        return Err(CoreError::InvalidPath(
            "terminal command contains disallowed control characters".to_string(),
        ));
    }
    Ok(Some(cmd))
}

fn sanitize_argv_token<'a>(token: &'a str, label: &str) -> Result<&'a str, CoreError> {
    if token.is_empty() {
        return Err(CoreError::InvalidPath(format!(
            "terminal {label} cannot be empty"
        )));
    }
    if token.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(CoreError::InvalidPath(format!(
            "terminal {label} contains disallowed control characters"
        )));
    }
    Ok(token)
}

fn sanitize_optional_app_name(preferred: Option<&str>) -> Result<Option<&str>, CoreError> {
    let Some(app) = preferred.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if app.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(CoreError::InvalidPath(
            "preferred terminal name contains control characters".to_string(),
        ));
    }
    Ok(Some(app))
}

#[cfg(any(target_os = "macos", test))]
fn posix_shell_quote(input: &str) -> String {
    format!("'{}'", input.replace('\'', "'\"'\"'"))
}

#[cfg(any(target_os = "macos", test))]
fn format_posix_argv_command(program: &str, args: &[&str], cwd: Option<&Path>) -> String {
    let mut parts = Vec::with_capacity(args.len() + 1);
    parts.push(posix_shell_quote(program));
    for arg in args {
        parts.push(posix_shell_quote(arg));
    }
    let quoted_invocation = parts.join(" ");
    match cwd {
        Some(dir) => format!(
            "cd -- {} && {quoted_invocation}",
            posix_shell_quote(&dir.to_string_lossy())
        ),
        None => quoted_invocation,
    }
}

#[cfg(any(target_os = "macos", test))]
fn build_macos_osascript_argv_invocation(app_kind: &str, full_cmd: String) -> TerminalInvocation {
    let args = if app_kind == "iTerm" {
        vec![
            "-e".to_string(),
            "on run argv".to_string(),
            "-e".to_string(),
            "tell application \"iTerm\"".to_string(),
            "-e".to_string(),
            "activate".to_string(),
            "-e".to_string(),
            "set newWindow to (create window with default profile)".to_string(),
            "-e".to_string(),
            "tell current session of newWindow to write text (item 1 of argv)".to_string(),
            "-e".to_string(),
            "end tell".to_string(),
            "-e".to_string(),
            "end run".to_string(),
            "--".to_string(),
            full_cmd,
        ]
    } else {
        vec![
            "-e".to_string(),
            "on run argv".to_string(),
            "-e".to_string(),
            "tell application \"Terminal\"".to_string(),
            "-e".to_string(),
            "activate".to_string(),
            "-e".to_string(),
            "do script (item 1 of argv)".to_string(),
            "-e".to_string(),
            "end tell".to_string(),
            "-e".to_string(),
            "end run".to_string(),
            "--".to_string(),
            full_cmd,
        ]
    };
    TerminalInvocation {
        program: "osascript".to_string(),
        args,
        cwd: None,
        #[cfg(any(target_os = "windows", test))]
        new_console: false,
    }
}

#[cfg(any(target_os = "macos", test))]
enum MacTerminalApp<'a> {
    Terminal,
    ITerm,
    Ghostty,
    Custom(&'a str),
}

#[cfg(any(target_os = "macos", test))]
fn classify_macos_terminal_app(preferred_app: Option<&str>) -> MacTerminalApp<'_> {
    match preferred_app.map(str::to_ascii_lowercase).as_deref() {
        None | Some("terminal" | "terminal.app") => MacTerminalApp::Terminal,
        Some("iterm" | "iterm2" | "iterm.app" | "iterm2.app") => MacTerminalApp::ITerm,
        Some("ghostty" | "ghostty.app") => MacTerminalApp::Ghostty,
        Some(_) => MacTerminalApp::Custom(preferred_app.unwrap_or("Terminal")),
    }
}

#[cfg(any(target_os = "macos", test))]
fn build_macos_terminal_invocation(
    command: Option<&str>,
    cwd: Option<&Path>,
    preferred_app: Option<&str>,
) -> TerminalInvocation {
    let app = classify_macos_terminal_app(preferred_app);

    let Some(cmd) = command else {
        let app_name = match app {
            MacTerminalApp::Terminal => "Terminal",
            MacTerminalApp::ITerm => "iTerm",
            MacTerminalApp::Ghostty => "Ghostty",
            MacTerminalApp::Custom(name) => name,
        };
        let mut args = vec!["-a".to_string(), app_name.to_string()];
        if let Some(dir) = cwd {
            args.push(dir.to_string_lossy().into_owned());
        }
        return TerminalInvocation {
            program: "open".to_string(),
            args,
            cwd: None,
            #[cfg(any(target_os = "windows", test))]
            new_console: false,
        };
    };

    let full_cmd = match cwd {
        Some(dir) => format!("cd -- {} && {cmd}", posix_shell_quote(&dir.to_string_lossy())),
        None => cmd.to_string(),
    };

    match app {
        MacTerminalApp::Ghostty => TerminalInvocation {
            program: "open".to_string(),
            args: vec![
                "-na".to_string(),
                "Ghostty".to_string(),
                "--args".to_string(),
                "-e".to_string(),
                "/bin/sh".to_string(),
                "-c".to_string(),
                "if [ -n \"$1\" ]; then cd -- \"$1\" || exit 1; fi; eval \"$2\"; exec \"${SHELL:-/bin/zsh}\" -i".to_string(),
                "--".to_string(),
                cwd.map(|d| d.to_string_lossy().into_owned()).unwrap_or_default(),
                cmd.to_string(),
            ],
            cwd: None,
            #[cfg(any(target_os = "windows", test))]
            new_console: false,
        },
        MacTerminalApp::ITerm => build_macos_osascript_argv_invocation("iTerm", full_cmd),
        MacTerminalApp::Terminal | MacTerminalApp::Custom(_) => {
            build_macos_osascript_argv_invocation("Terminal", full_cmd)
        }
    }
}

#[cfg(any(target_os = "macos", test))]
fn build_macos_terminal_argv_invocation(
    program: &str,
    args: &[&str],
    cwd: Option<&Path>,
    preferred_app: Option<&str>,
) -> TerminalInvocation {
    let app = classify_macos_terminal_app(preferred_app);
    match app {
        MacTerminalApp::Ghostty => {
            let mut ghostty_args = vec![
                "-na".to_string(),
                "Ghostty".to_string(),
                "--args".to_string(),
                "-e".to_string(),
                "/bin/sh".to_string(),
                "-c".to_string(),
                "if [ -n \"$1\" ]; then cd -- \"$1\" || exit 1; fi; shift; \"$@\"; exec \"${SHELL:-/bin/zsh}\" -i".to_string(),
                "--".to_string(),
                cwd.map(|d| d.to_string_lossy().into_owned()).unwrap_or_default(),
                program.to_string(),
            ];
            ghostty_args.extend(args.iter().map(|s| (*s).to_string()));
            TerminalInvocation {
                program: "open".to_string(),
                args: ghostty_args,
                cwd: None,
                #[cfg(any(target_os = "windows", test))]
                new_console: false,
            }
        }
        MacTerminalApp::ITerm => {
            let full_cmd = format_posix_argv_command(program, args, cwd);
            build_macos_osascript_argv_invocation("iTerm", full_cmd)
        }
        MacTerminalApp::Terminal | MacTerminalApp::Custom(_) => {
            let full_cmd = format_posix_argv_command(program, args, cwd);
            build_macos_osascript_argv_invocation("Terminal", full_cmd)
        }
    }
}

#[cfg(any(target_os = "windows", test))]
fn ps_single_quote(input: &str) -> String {
    format!("'{}'", input.replace('\'', "''"))
}

#[cfg(any(target_os = "windows", test))]
fn encode_base64_standard(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 { u32::from(chunk[1]) } else { 0 };
        let b2 = if chunk.len() > 2 { u32::from(chunk[2]) } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[cfg(any(target_os = "windows", test))]
fn encode_powershell_utf16le_base64(script: &str) -> String {
    let mut bytes = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    encode_base64_standard(&bytes)
}

#[cfg(any(target_os = "windows", test))]
fn build_windows_powershell_encoded_invocations(
    encoded_script: Option<&str>,
    cwd: Option<&Path>,
    preferred_app: Option<&str>,
) -> Vec<TerminalInvocation> {
    let make_wt = || {
        let mut args = Vec::new();
        if let Some(dir) = cwd {
            args.push("-d".to_string());
            args.push(dir.to_string_lossy().into_owned());
        }
        if let Some(encoded) = encoded_script {
            args.push("powershell.exe".to_string());
            args.push("-NoProfile".to_string());
            args.push("-NoExit".to_string());
            args.push("-EncodedCommand".to_string());
            args.push(encoded.to_string());
        }
        TerminalInvocation {
            program: "wt.exe".to_string(),
            args,
            cwd: None,
            new_console: false,
        }
    };

    let make_shell = |exe: &str| {
        let mut args = vec!["-NoProfile".to_string(), "-NoExit".to_string()];
        if let Some(encoded) = encoded_script {
            args.push("-EncodedCommand".to_string());
            args.push(encoded.to_string());
        }
        TerminalInvocation {
            program: exe.to_string(),
            args,
            cwd: cwd.map(Path::to_path_buf),
            new_console: true,
        }
    };

    match preferred_app.map(str::to_ascii_lowercase).as_deref() {
        Some("powershell" | "powershell.exe") => vec![make_shell("powershell.exe"), make_wt()],
        Some("pwsh" | "pwsh.exe") => {
            vec![make_shell("pwsh.exe"), make_wt(), make_shell("powershell.exe")]
        }
        _ => vec![make_wt(), make_shell("powershell.exe")],
    }
}

#[cfg(any(target_os = "windows", test))]
fn build_windows_terminal_invocations(
    command: Option<&str>,
    cwd: Option<&Path>,
    preferred_app: Option<&str>,
) -> Vec<TerminalInvocation> {
    let encoded = command.map(encode_powershell_utf16le_base64);
    build_windows_powershell_encoded_invocations(encoded.as_deref(), cwd, preferred_app)
}

#[cfg(any(target_os = "windows", test))]
fn format_powershell_argv_script(program: &str, args: &[&str]) -> String {
    let mut script = format!("& {}", ps_single_quote(program));
    for arg in args {
        script.push(' ');
        script.push_str(&ps_single_quote(arg));
    }
    script
}

#[cfg(any(target_os = "windows", test))]
fn build_windows_terminal_argv_invocations(
    program: &str,
    args: &[&str],
    cwd: Option<&Path>,
    preferred_app: Option<&str>,
) -> Vec<TerminalInvocation> {
    let script = format_powershell_argv_script(program, args);
    let encoded = encode_powershell_utf16le_base64(&script);
    build_windows_powershell_encoded_invocations(Some(&encoded), cwd, preferred_app)
}

#[cfg(any(not(any(target_os = "macos", target_os = "windows")), test))]
fn build_linux_terminal_invocations(
    command: Option<&str>,
    cwd: Option<&Path>,
    preferred_app: Option<&str>,
) -> Vec<TerminalInvocation> {
    let mut programs: Vec<String> = Vec::new();
    if let Some(pref) = preferred_app {
        programs.push(pref.to_string());
    }
    for default_prog in ["x-terminal-emulator", "gnome-terminal", "konsole", "xterm"] {
        if !programs.iter().any(|p| p == default_prog) {
            programs.push(default_prog.to_string());
        }
    }

    programs
        .into_iter()
        .map(|program| {
            let args = match command {
                Some(cmd) => {
                    let prefix = if program.ends_with("gnome-terminal") {
                        "--"
                    } else {
                        "-e"
                    };
                    vec![
                        prefix.to_string(),
                        "sh".to_string(),
                        "-c".to_string(),
                        "eval \"$1\"; exec \"${SHELL:-sh}\" -i".to_string(),
                        "--".to_string(),
                        cmd.to_string(),
                    ]
                }
                None => Vec::new(),
            };
            TerminalInvocation {
                program,
                args,
                cwd: cwd.map(Path::to_path_buf),
                #[cfg(any(target_os = "windows", test))]
                new_console: false,
            }
        })
        .collect()
}

#[cfg(any(not(any(target_os = "macos", target_os = "windows")), test))]
fn build_linux_terminal_argv_invocations(
    program_bin: &str,
    program_args: &[&str],
    cwd: Option<&Path>,
    preferred_app: Option<&str>,
) -> Vec<TerminalInvocation> {
    let mut programs: Vec<String> = Vec::new();
    if let Some(pref) = preferred_app {
        programs.push(pref.to_string());
    }
    for default_prog in ["x-terminal-emulator", "gnome-terminal", "konsole", "xterm"] {
        if !programs.iter().any(|p| p == default_prog) {
            programs.push(default_prog.to_string());
        }
    }

    programs
        .into_iter()
        .map(|program| {
            let prefix = if program.ends_with("gnome-terminal") {
                "--"
            } else {
                "-e"
            };
            let mut args = vec![
                prefix.to_string(),
                "sh".to_string(),
                "-c".to_string(),
                "\"$@\"; exec \"${SHELL:-sh}\" -i".to_string(),
                "--".to_string(),
                program_bin.to_string(),
            ];
            args.extend(program_args.iter().map(|a| (*a).to_string()));
            TerminalInvocation {
                program,
                args,
                cwd: cwd.map(Path::to_path_buf),
                #[cfg(any(target_os = "windows", test))]
                new_console: false,
            }
        })
        .collect()
}

#[cfg(not(target_os = "windows"))]
fn spawn_detached_os(
    program: &str,
    args: &[OsString],
    cwd: Option<&Path>,
) -> Result<(), CoreError> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let mut child = cmd
        .spawn()
        .map_err(|err| CoreError::Launch(format!("failed to spawn {program}: {err}")))?;
    let _ = std::thread::Builder::new()
        .name("palex-open-reaper".to_string())
        .spawn(move || {
            let _ = child.wait();
        });
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn spawn_terminal_fallback_chain(candidates: &[TerminalInvocation]) -> Result<(), CoreError> {
    let mut last_err = String::from("no terminal emulator candidates configured");
    for spec in candidates {
        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(ref dir) = spec.cwd {
            cmd.current_dir(dir);
        }
        #[cfg(target_os = "windows")]
        if spec.new_console {
            use std::os::windows::process::CommandExt;
            const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
            cmd.creation_flags(CREATE_NEW_CONSOLE);
        }

        match cmd.spawn() {
            Ok(mut child) => {
                let _ = std::thread::Builder::new()
                    .name("palex-term-reaper".to_string())
                    .spawn(move || {
                        let _ = child.wait();
                    });
                return Ok(());
            }
            Err(err) => {
                last_err = format!("failed to spawn {}: {err}", spec.program);
            }
        }
    }
    Err(CoreError::Launch(last_err))
}

#[cfg(target_os = "windows")]
fn launch_windows_shell_execute(
    target: &std::ffi::OsStr,
    params: Option<&std::ffi::OsStr>,
    directory: Option<&std::ffi::OsStr>,
) -> Result<(), CoreError> {
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;

    use windows_sys::Win32::Foundation::{S_FALSE, S_OK};
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    struct ComGuard(bool);

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: Balances the matching `CoInitializeEx` call on this thread.
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    // SAFETY: Best-effort STA COM initialization recommended before `ShellExecuteW`
    // for Shell extension handlers; only uninitializes on `S_OK` or `S_FALSE`.
    let hr = unsafe { CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32) };
    let _com_guard = ComGuard(hr == S_OK || hr == S_FALSE);

    let open_w: Vec<u16> = "open\0".encode_utf16().collect();
    let target_w: Vec<u16> = target.encode_wide().chain(std::iter::once(0)).collect();
    let params_w: Option<Vec<u16>> = params.map(|p| p.encode_wide().chain(std::iter::once(0)).collect());
    let dir_w: Option<Vec<u16>> = directory.map(|d| d.encode_wide().chain(std::iter::once(0)).collect());

    // SAFETY: All UTF-16 slices are NUL-terminated and live across `ShellExecuteW`.
    let result = unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            open_w.as_ptr(),
            target_w.as_ptr(),
            params_w.as_ref().map_or(ptr::null(), Vec::as_ptr),
            dir_w.as_ref().map_or(ptr::null(), Vec::as_ptr),
            SW_SHOWNORMAL,
        )
    };

    let code = result as isize;
    if code <= 32 {
        return Err(CoreError::Launch(format!(
            "ShellExecuteW failed for {} with error code {code}",
            target.to_string_lossy()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_mock_app(
        parent: &Path,
        folder_name: &str,
        display_name: Option<&str>,
        bundle_name: Option<&str>,
        bundle_id: Option<&str>,
        icon_file: Option<&str>,
    ) -> PathBuf {
        let app_dir = parent.join(folder_name);
        let contents = app_dir.join("Contents");
        let resources = contents.join("Resources");
        fs::create_dir_all(&resources).expect("create mock app dirs");

        let mut dict = plist::Dictionary::new();
        if let Some(dn) = display_name {
            dict.insert(
                "CFBundleDisplayName".to_string(),
                plist::Value::String(dn.to_string()),
            );
        }
        if let Some(bn) = bundle_name {
            dict.insert(
                "CFBundleName".to_string(),
                plist::Value::String(bn.to_string()),
            );
        }
        if let Some(bid) = bundle_id {
            dict.insert(
                "CFBundleIdentifier".to_string(),
                plist::Value::String(bid.to_string()),
            );
        }
        if let Some(icon) = icon_file {
            dict.insert(
                "CFBundleIconFile".to_string(),
                plist::Value::String(icon.to_string()),
            );
            let filename = if icon.ends_with(".icns") {
                icon.to_string()
            } else {
                format!("{icon}.icns")
            };
            fs::write(resources.join(filename), b"mock-icns").expect("write mock icon");
        }

        plist::Value::Dictionary(dict)
            .to_file_xml(contents.join("Info.plist"))
            .expect("write Info.plist");

        app_dir
    }

    #[test]
    fn scans_mock_app_bundles_respecting_depth_plist_and_dedup() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root_a = tmp.path().join("Applications");
        let root_b = tmp.path().join("UserApps");
        let utils = root_a.join("Utilities");
        let too_deep = utils.join("NestedTooDeep");
        fs::create_dir_all(&too_deep).expect("create nested dirs");

        // Depth 1: display name overrides bundle name, icon omits .icns extension.
        create_mock_app(
            &root_a,
            "Alpha.app",
            Some("Alpha Studio"),
            Some("Alpha"),
            Some("com.example.alpha"),
            Some("AppIcon"),
        );

        // Depth 2 inside Utilities: should be discovered.
        create_mock_app(
            &utils,
            "TerminalMock.app",
            None,
            Some("Terminal Mock"),
            Some("com.example.terminal"),
            Some("Term.icns"),
        );

        // Depth 3 inside NestedTooDeep: must NOT be discovered (depth cap <= 2).
        create_mock_app(
            &too_deep,
            "HiddenDeep.app",
            Some("Hidden Deep"),
            None,
            Some("com.example.deep"),
            None,
        );

        // Duplicate bundle ID in second root: must be deduplicated deterministically.
        create_mock_app(
            &root_b,
            "AlphaCopy.app",
            Some("Alpha Duplicate"),
            None,
            Some("com.example.alpha"),
            None,
        );

        // Internal helper .app inside Alpha.app/Contents/Helpers must NOT be scanned.
        let helpers = root_a.join("Alpha.app").join("Contents").join("Helpers");
        fs::create_dir_all(&helpers).expect("helpers");
        create_mock_app(
            &helpers,
            "InternalHelper.app",
            Some("Internal Helper"),
            None,
            Some("com.example.helper"),
            None,
        );

        let discovered = scan_macos_app_bundles(&[root_a.clone(), utils.clone(), root_b.clone()]);
        assert_eq!(discovered.len(), 2);

        assert_eq!(discovered[0].name, "Alpha Studio");
        assert_eq!(discovered[0].id, "app:com.example.alpha");
        assert!(discovered[0].icon_source.as_ref().is_some_and(|p| p.ends_with("AppIcon.icns")));
        assert!(discovered[0].keywords.iter().any(|k| k == "Alpha"));

        assert_eq!(discovered[1].name, "Terminal Mock");
        assert_eq!(discovered[1].id, "app:com.example.terminal");
        assert!(discovered[1].icon_source.as_ref().is_some_and(|p| p.ends_with("Term.icns")));
    }

    #[test]
    fn parses_macos_localized_names_across_utf16_utf8_bplist_and_loctable_and_filters_generic_tails()
    {
        let tmp = tempfile::tempdir().expect("tempdir");
        let apps_dir = tmp.path().join("Applications");
        fs::create_dir_all(&apps_dir).expect("apps dir");

        // 1. UTF-16LE InfoPlist.strings (e.g. WeChat.app -> \u{5FAE}\u{4FE1}).
        let wechat = create_mock_app(
            &apps_dir,
            "WeChat.app",
            Some("WeChat"),
            Some("WeChat"),
            Some("com.tencent.xinWeChat"),
            None,
        );
        let wechat_zh = wechat.join("Contents").join("Resources").join("zh-Hans.lproj");
        fs::create_dir_all(&wechat_zh).expect("zh-Hans");
        let utf16_text =
            "/* comment */\n\"CFBundleDisplayName\" = \"\u{5FAE}\u{4FE1}\";\n";
        let mut utf16_bytes = vec![0xFFu8, 0xFEu8];
        for unit in utf16_text.encode_utf16() {
            utf16_bytes.extend_from_slice(&unit.to_le_bytes());
        }
        fs::write(wechat_zh.join("InfoPlist.strings"), utf16_bytes).expect("write utf16 strings");

        // 2. UTF-8 InfoPlist.strings (e.g. Lark.app -> \u{98DE}\u{4E66}).
        let lark = create_mock_app(
            &apps_dir,
            "Lark.app",
            Some("Lark"),
            Some("Feishu"),
            Some("com.electron.lark"),
            None,
        );
        let lark_zh = lark.join("Contents").join("Resources").join("zh_CN.lproj");
        fs::create_dir_all(&lark_zh).expect("zh_CN");
        fs::write(
            lark_zh.join("InfoPlist.strings"),
            "// line comment\nCFBundleName = \"\u{98DE}\u{4E66}\";\n",
        )
        .expect("write utf8 strings");

        // 3. Binary plist InfoPlist.loctable (macOS 13+ system apps, e.g. System Settings -> \u{7CFB}\u{7EDF}\u{8BBE}\u{7F6E}).
        let settings = create_mock_app(
            &apps_dir,
            "System Settings.app",
            Some("System Settings"),
            Some("System Settings"),
            Some("com.apple.systempreferences"),
            None,
        );
        let mut zh_dict = plist::Dictionary::new();
        zh_dict.insert(
            "CFBundleDisplayName".to_string(),
            plist::Value::String("\u{7CFB}\u{7EDF}\u{8BBE}\u{7F6E}".to_string()),
        );
        let mut loctable = plist::Dictionary::new();
        loctable.insert("zh_CN".to_string(), plist::Value::Dictionary(zh_dict));
        plist::Value::Dictionary(loctable)
            .to_file_binary(
                settings
                    .join("Contents")
                    .join("Resources")
                    .join("InfoPlist.loctable"),
            )
            .expect("write loctable");

        // 4. Generic `.desktop` bundle tail must be filtered out while `VSCode` tail is preserved.
        let unbind = create_mock_app(
            &apps_dir,
            "Unbind.app",
            Some("Unbind"),
            Some("Unbind"),
            Some("com.unbind.desktop"),
            None,
        );
        let vscode = create_mock_app(
            &apps_dir,
            "Visual Studio Code.app",
            Some("Code"),
            Some("Code"),
            Some("com.microsoft.VSCode"),
            None,
        );

        let wechat_entry = parse_macos_app_bundle(&wechat).expect("wechat");
        assert!(
            wechat_entry.keywords.iter().any(|k| k == "\u{5FAE}\u{4FE1}"),
            "expected Chinese display name in {:?}",
            wechat_entry.keywords
        );

        let lark_entry = parse_macos_app_bundle(&lark).expect("lark");
        assert!(lark_entry.keywords.iter().any(|k| k == "\u{98DE}\u{4E66}"));
        assert!(lark_entry.keywords.iter().any(|k| k == "Feishu"));

        let settings_entry = parse_macos_app_bundle(&settings).expect("settings");
        assert!(
            settings_entry
                .keywords
                .iter()
                .any(|k| k == "\u{7CFB}\u{7EDF}\u{8BBE}\u{7F6E}")
        );

        let unbind_entry = parse_macos_app_bundle(&unbind).expect("unbind");
        assert!(
            !unbind_entry
                .keywords
                .iter()
                .any(|k| k.eq_ignore_ascii_case("desktop")),
            "generic `desktop` suffix must not enter keywords: {:?}",
            unbind_entry.keywords
        );

        let vscode_entry = parse_macos_app_bundle(&vscode).expect("vscode");
        assert!(vscode_entry.keywords.iter().any(|k| k == "VSCode"));
        assert!(
            vscode_entry
                .keywords
                .iter()
                .any(|k| k == "Visual Studio Code")
        );

        // Direct `.app` root entry (like `/System/Library/CoreServices/Finder.app`) is scanned directly.
        let direct = scan_macos_app_bundles(&[settings]);
        assert_eq!(direct.len(), 1);
        assert_eq!(direct[0].name, "System Settings");
    }

    #[test]
    fn parses_mdls_plist_usage_counts_and_timestamps_safely() {
        let sample_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<array>
  <dict>
    <key>kMDItemLastUsedDate</key>
    <date>2026-12-26T16:25:44Z</date>
    <key>kMDItemUseCount</key>
    <integer>845</integer>
  </dict>
  <dict>
    <key>kMDItemUseCount</key>
    <integer>0</integer>
  </dict>
  <dict/>
</array>
</plist>"#;

        let parsed = parse_mdls_plist_usage(sample_xml);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].use_count, 845);
        assert!(parsed[0].last_used_ms.is_some_and(|ms| ms > 1_700_000_000_000));
        assert_eq!(parsed[1].use_count, 0);
        assert_eq!(parsed[1].last_used_ms, None);
        assert_eq!(parsed[2], OsAppUsage::default());

        assert!(parse_mdls_plist_usage(b"not a plist").is_empty());
        assert!(parse_mdls_plist_usage(b"").is_empty());
    }

    #[test]
    fn launch_application_rejects_missing_path() {
        let missing = Path::new("/nonexistent/palex-test-missing-app.app");
        let err = launch_application(missing).expect_err("missing path should fail");
        assert!(matches!(err, CoreError::InvalidPath(_)));
    }

    #[test]
    fn windows_uninstaller_filter_identifies_noisy_shortcuts() {
        for noisy in [
            "Uninstall",
            "Uninstall Visual Studio Code",
            "uninst",
            "unins000",
            "Remove Python 3.12",
            "Firefox Uninstall",
            "MyApp Uninstall Helper",
            "Setup",
            "Setup Wizard",
            "Git Setup",
            "App-Setup",
            "app_setup",
            "\u{5378}\u{8F7D}\u{5FAE}\u{4FE1}",
        ] {
            assert!(
                is_windows_uninstaller_name(noisy),
                "expected '{noisy}' to be filtered as uninstaller/setup"
            );
        }

        for legitimate in [
            "",
            "   ",
            "Visual Studio Code",
            "Windows Terminal",
            "Remote Desktop Connection",
            "Unity Hub",
            "Unison",
            "7-Zip File Manager",
            "Notepad++",
        ] {
            assert!(
                !is_windows_uninstaller_name(legitimate),
                "expected '{legitimate}' to remain indexed"
            );
        }
    }

    #[test]
    fn scans_windows_start_menu_with_folders_keywords_icon_source_and_filtering() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let common_programs = tmp.path().join("ProgramData").join("Programs");
        let user_programs = tmp.path().join("AppData").join("Programs");

        let vendor_dir = common_programs.join("Visual Studio");
        let nested_sub = vendor_dir.join("Tools");
        let too_deep = nested_sub.join("TooDeep");
        let obsidian_dir = user_programs.join("Obsidian");
        fs::create_dir_all(&too_deep).expect("create common start menu dirs");
        fs::create_dir_all(&obsidian_dir).expect("create user start menu dirs");

        // Depth 0: top-level shortcut.
        let notepad = common_programs.join("Notepad.lnk");
        fs::write(&notepad, b"mock-lnk").expect("write notepad");

        // Depth 1: Programs/Visual Studio/Code.lnk -> discovered with "Visual Studio" keyword.
        let vscode = vendor_dir.join("Visual Studio Code.lnk");
        fs::write(&vscode, b"mock-lnk").expect("write vscode");

        // Depth 2: Programs/Visual Studio/Tools/DevPrompt.exe -> discovered with folder keywords.
        let dev_prompt = nested_sub.join("Developer Command Prompt.exe");
        fs::write(&dev_prompt, b"mock-exe").expect("write dev prompt");

        // Depth 3: Programs/Visual Studio/Tools/TooDeep/Hidden.lnk -> skipped (cap <= 3).
        fs::write(too_deep.join("HiddenDeep.lnk"), b"mock-lnk").expect("write deep");

        // Noisy uninstallers & non-shortcut files -> skipped.
        fs::write(vendor_dir.join("Uninstall Visual Studio.lnk"), b"mock").expect("uninst");
        fs::write(common_programs.join("unins000.exe"), b"mock").expect("unins000");
        fs::write(common_programs.join("Remove Old Tool.lnk"), b"mock").expect("remove");
        fs::write(common_programs.join("Git Setup.lnk"), b"mock").expect("setup");
        fs::write(
            common_programs.join("\u{5378}\u{8F7D}\u{5FAE}\u{4FE1}.lnk"),
            b"mock",
        )
        .expect("zh uninstall");
        fs::write(common_programs.join("desktop.ini"), b"ini").expect("desktop.ini");

        // Duplicate name in second Start Menu root -> deduplicated deterministically.
        fs::write(user_programs.join("Visual Studio Code.lnk"), b"dup").expect("dup vscode");

        // Folder name identical to app stem -> should not duplicate keyword.
        let obsidian = obsidian_dir.join("Obsidian.lnk");
        fs::write(&obsidian, b"mock-lnk").expect("write obsidian");

        let discovered = scan_windows_app_entries(&[common_programs, user_programs]);
        let names: Vec<&str> = discovered.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "Developer Command Prompt",
                "Notepad",
                "Obsidian",
                "Visual Studio Code",
            ]
        );

        let dev_entry = &discovered[0];
        assert_eq!(dev_entry.icon_source.as_deref(), Some(dev_prompt.as_path()));
        assert!(dev_entry.keywords.iter().any(|k| k == "Visual Studio"));
        assert!(dev_entry.keywords.iter().any(|k| k == "Tools"));

        let notepad_entry = &discovered[1];
        assert_eq!(notepad_entry.icon_source.as_deref(), Some(notepad.as_path()));
        assert!(notepad_entry.keywords.is_empty());

        let obsidian_entry = &discovered[2];
        assert_eq!(
            obsidian_entry.icon_source.as_deref(),
            Some(obsidian.as_path())
        );
        assert!(
            obsidian_entry.keywords.is_empty(),
            "folder matching app name should not duplicate keyword"
        );

        let vscode_entry = &discovered[3];
        assert_eq!(vscode_entry.icon_source.as_deref(), Some(vscode.as_path()));
        assert_eq!(vscode_entry.keywords, vec!["Visual Studio".to_string()]);
    }

    #[test]
    fn open_path_or_url_validates_urls_schemes_and_missing_paths() {
        assert!(matches!(
            open_path_or_url("   "),
            Err(CoreError::InvalidPath(_))
        ));
        assert!(matches!(
            open_path_or_url("https://example.com\nfoo"),
            Err(CoreError::InvalidPath(_))
        ));
        assert!(matches!(
            open_path_or_url("javascript:alert(1)"),
            Err(CoreError::InvalidPath(_))
        ));
        assert!(matches!(
            open_path_or_url("/nonexistent/palex-missing-file.txt"),
            Err(CoreError::InvalidPath(_))
        ));

        assert_eq!(
            classify_open_target("  https://tauri.app/docs  ").expect("valid https"),
            OpenTarget::Url("https://tauri.app/docs".to_string())
        );
        assert_eq!(
            classify_open_target("mailto:dev@example.com").expect("valid mailto"),
            OpenTarget::Url("mailto:dev@example.com".to_string())
        );

        let tmp = tempfile::tempdir().expect("tempdir");
        let dash_file = tmp.path().join("-weird.txt");
        fs::write(&dash_file, b"ok").expect("write dash file");
        assert_eq!(
            classify_open_target(&dash_file.to_string_lossy()).expect("existing path"),
            OpenTarget::Path(dash_file)
        );
        assert_eq!(
            build_macos_open_arg(&OpenTarget::Path(PathBuf::from("-flag.txt"))),
            OsString::from("./-flag.txt")
        );
    }

    #[test]
    fn reveal_in_file_manager_validates_and_builds_platform_args() {
        let missing = Path::new("/nonexistent/palex-reveal-missing");
        assert!(matches!(
            reveal_in_file_manager(missing),
            Err(CoreError::InvalidPath(_))
        ));

        let tmp = tempfile::tempdir().expect("tempdir");
        let file = tmp.path().join("report.pdf");
        fs::write(&file, b"pdf").expect("write file");

        assert_eq!(
            build_macos_reveal_args(&file),
            vec![OsString::from("-R"), file.as_os_str().to_os_string()]
        );
        assert_eq!(
            build_windows_reveal_params(&file),
            format!("/select,\"{}\"", file.display())
        );
        assert_eq!(build_linux_reveal_target(&file), tmp.path().to_path_buf());
        assert_eq!(build_linux_reveal_target(tmp.path()), tmp.path().to_path_buf());
    }

    #[test]
    fn external_terminal_arg_builders_and_error_paths() {
        // Error paths: missing cwd, NUL/newline in command, newline in preferred app, control chars in argv.
        let missing_dir = Path::new("/nonexistent/palex-cwd-missing");
        assert!(matches!(
            launch_external_terminal(Some("echo hi"), Some(missing_dir), None),
            Err(CoreError::InvalidPath(_))
        ));
        assert!(matches!(
            launch_external_terminal(Some("echo\0hi"), None, None),
            Err(CoreError::InvalidPath(_))
        ));
        assert!(matches!(
            launch_external_terminal(Some("echo hi\nwhoami"), None, None),
            Err(CoreError::InvalidPath(_))
        ));
        assert!(matches!(
            launch_external_terminal(Some("echo hi\rwhoami"), None, None),
            Err(CoreError::InvalidPath(_))
        ));
        assert!(matches!(
            launch_external_terminal(None, None, Some("Terminal\nEvil")),
            Err(CoreError::InvalidPath(_))
        ));
        assert!(matches!(
            launch_external_terminal_argv("", &["arg"], None, None),
            Err(CoreError::InvalidPath(_))
        ));
        assert!(matches!(
            launch_external_terminal_argv("ssh", &["host\nid"], None, None),
            Err(CoreError::InvalidPath(_))
        ));

        let cwd = Path::new("/tmp/my 'project'");

        // macOS Terminal (no command) -> open -a Terminal <cwd>
        let mac_open = build_macos_terminal_invocation(None, Some(cwd), None);
        assert_eq!(mac_open.program, "open");
        assert_eq!(mac_open.args, vec!["-a", "Terminal", "/tmp/my 'project'"]);

        // macOS Terminal (with command + AppleScript injection attempt) -> passed strictly via `on run argv`
        let applescript_injection = "echo \"hi\" & (do shell script \"id\") \\ test";
        let mac_term = build_macos_terminal_invocation(
            Some(applescript_injection),
            Some(cwd),
            Some("Terminal"),
        );
        assert_eq!(mac_term.program, "osascript");
        assert!(mac_term.args.contains(&"on run argv".to_string()));
        assert!(mac_term.args.contains(&"do script (item 1 of argv)".to_string()));
        // None of the `-e` AppleScript source snippets may interpolate user data.
        for pair in mac_term.args.windows(2) {
            if pair[0] == "-e" {
                assert!(!pair[1].contains("do shell script"));
                assert!(!pair[1].contains("project"));
            }
        }
        let sep_idx = mac_term
            .args
            .iter()
            .position(|a| a == "--")
            .expect("argv separator");
        assert!(mac_term.args[sep_idx + 1].contains(r#"cd -- '/tmp/my '"'"'project'"'"''"#));
        assert!(mac_term.args[sep_idx + 1].contains(applescript_injection));

        // macOS iTerm2 uses `on run argv` as well
        let mac_iterm = build_macos_terminal_invocation(Some("ssh prod"), None, Some("iTerm2"));
        assert_eq!(mac_iterm.program, "osascript");
        assert!(mac_iterm.args.iter().any(|a| a.contains("\"iTerm\"")));
        assert!(
            mac_iterm
                .args
                .iter()
                .any(|a| a.contains("write text (item 1 of argv)"))
        );
        assert_eq!(mac_iterm.args.last().map(String::as_str), Some("ssh prod"));

        // macOS Ghostty passes cwd and cmd as positional argv after `--` (never interpolated into `-c`)
        let mac_ghostty = build_macos_terminal_invocation(
            Some("git status; echo $HOME"),
            Some(cwd),
            Some("Ghostty"),
        );
        assert_eq!(mac_ghostty.program, "open");
        assert_eq!(&mac_ghostty.args[..6], &["-na", "Ghostty", "--args", "-e", "/bin/sh", "-c"]);
        assert!(!mac_ghostty.args[6].contains("git status"));
        assert_eq!(mac_ghostty.args[7], "--");
        assert_eq!(mac_ghostty.args[8], "/tmp/my 'project'");
        assert_eq!(mac_ghostty.args[9], "git status; echo $HOME");

        // Structured argv builders safely neutralize shell/PowerShell/AppleScript metacharacters.
        let payload = "box;id$(whoami)`uname`'|\"&";
        let mac_argv_ghostty =
            build_macos_terminal_argv_invocation("ssh", &[payload], None, Some("Ghostty"));
        assert!(mac_argv_ghostty.args[6].contains("\"$@\""));
        assert!(!mac_argv_ghostty.args[6].contains(payload));
        assert_eq!(mac_argv_ghostty.args.last().map(String::as_str), Some(payload));

        let mac_argv_term =
            build_macos_terminal_argv_invocation("ssh", &[payload], None, Some("Terminal"));
        assert_eq!(mac_argv_term.program, "osascript");
        let term_cmd = mac_argv_term.args.last().expect("argv cmd");
        assert_eq!(term_cmd, &format!("'ssh' {}", posix_shell_quote(payload)));

        // Windows default chain: wt.exe -> powershell.exe using UTF-16LE Base64 -EncodedCommand
        let win_default = build_windows_terminal_invocations(Some("git status; whoami"), Some(cwd), None);
        assert_eq!(win_default.len(), 2);
        assert_eq!(win_default[0].program, "wt.exe");
        let expected_b64 = encode_powershell_utf16le_base64("git status; whoami");
        assert_eq!(
            win_default[0].args,
            vec![
                "-d",
                "/tmp/my 'project'",
                "powershell.exe",
                "-NoProfile",
                "-NoExit",
                "-EncodedCommand",
                expected_b64.as_str(),
            ]
        );
        // No raw `;` in wt.exe command arg (prevents Windows Terminal subcommand splitting).
        assert!(!win_default[0].args.last().unwrap().contains(';'));
        assert!(!win_default[0].new_console);
        assert_eq!(win_default[1].program, "powershell.exe");
        assert_eq!(
            win_default[1].args,
            vec!["-NoProfile", "-NoExit", "-EncodedCommand", expected_b64.as_str()]
        );
        assert_eq!(win_default[1].cwd, Some(cwd.to_path_buf()));
        assert!(win_default[1].new_console);

        // Windows structured argv single-quotes every arg inside -EncodedCommand (zero expansion).
        let win_argv = build_windows_terminal_argv_invocations("ssh", &[payload], None, None);
        let expected_ps_script = format!("& 'ssh' {}", ps_single_quote(payload));
        assert_eq!(
            win_argv[0].args.last().map(String::as_str),
            Some(encode_powershell_utf16le_base64(&expected_ps_script).as_str())
        );

        // Windows explicit pwsh preference
        let win_pwsh = build_windows_terminal_invocations(None, None, Some("pwsh"));
        assert_eq!(win_pwsh[0].program, "pwsh.exe");
        assert_eq!(win_pwsh[0].args, vec!["-NoProfile", "-NoExit"]);
        assert_eq!(win_pwsh[1].program, "wt.exe");

        // Linux chain: preferred -> x-terminal-emulator -> gnome-terminal -> konsole -> xterm
        let linux = build_linux_terminal_invocations(Some("ls -la"), Some(cwd), Some("alacritty"));
        let progs: Vec<&str> = linux.iter().map(|i| i.program.as_str()).collect();
        assert_eq!(
            progs,
            vec!["alacritty", "x-terminal-emulator", "gnome-terminal", "konsole", "xterm"]
        );
        assert_eq!(linux[0].args[0], "-e");
        assert!(!linux[0].args[3].contains("ls -la"));
        assert_eq!(linux[0].args[4], "--");
        assert_eq!(linux[0].args[5], "ls -la");
        assert_eq!(linux[2].args[0], "--");
        assert_eq!(linux[0].cwd, Some(cwd.to_path_buf()));

        let linux_argv = build_linux_terminal_argv_invocations("ssh", &[payload], None, Some("xterm"));
        assert!(linux_argv[0].args[3].contains("\"$@\""));
        assert!(!linux_argv[0].args[3].contains(payload));
        assert_eq!(linux_argv[0].args[5], "ssh");
        assert_eq!(linux_argv[0].args[6], payload);
    }
}
