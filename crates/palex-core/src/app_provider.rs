//! Cross-platform application discovery and non-blocking application launcher.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(not(target_os = "windows"))]
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::CoreError;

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
            let canonical_bundle = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if !seen_paths.insert(canonical_bundle) {
                continue;
            }
            if let Some(entry) = parse_macos_app_bundle(&path) {
                if let Some(ref bid) = entry.bundle_id
                    && !seen_bundle_ids.insert(bid.to_lowercase())
                {
                    continue;
                }
                out.push(entry);
            }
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
    if let Some(ref bid) = bundle_id {
        push_unique_keyword(&mut keywords, &name, bid);
        if let Some(tail) = bid.rsplit('.').next() {
            push_unique_keyword(&mut keywords, &name, tail);
        }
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
        let mut child = Command::new("open")
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| CoreError::Launch(format!("failed to spawn open: {err}")))?;
        let _ = std::thread::Builder::new()
            .name("palex-open-reaper".to_string())
            .spawn(move || {
                let _ = child.wait();
            });
        Ok(())
    }

    #[cfg(target_os = "windows")]
    {
        launch_windows_shell_execute(path)
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let mut child = Command::new("xdg-open")
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| CoreError::Launch(format!("failed to spawn xdg-open: {err}")))?;
        let _ = std::thread::Builder::new()
            .name("palex-open-reaper".to_string())
            .spawn(move || {
                let _ = child.wait();
            });
        Ok(())
    }
}

#[cfg(target_os = "windows")]
fn launch_windows_shell_execute(path: &Path) -> Result<(), CoreError> {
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
    let path_w: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    // SAFETY: `open_w` and `path_w` are valid NUL-terminated UTF-16 buffers that
    // remain alive for the duration of `ShellExecuteW`.
    let result = unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            open_w.as_ptr(),
            path_w.as_ptr(),
            ptr::null(),
            ptr::null(),
            SW_SHOWNORMAL,
        )
    };

    let code = result as isize;
    if code <= 32 {
        return Err(CoreError::Launch(format!(
            "ShellExecuteW failed for {} with error code {code}",
            path.display()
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
}
