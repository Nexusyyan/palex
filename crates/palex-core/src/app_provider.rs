//! Cross-platform application discovery and non-blocking application launcher.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::CoreError;

/// Maximum directory recursion depth when scanning application roots.
pub const MAX_APP_SCAN_DEPTH: usize = 2;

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
/// - On Windows: discovers `.lnk` / `.exe` Start Menu entries (depth `<= 2`).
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

#[cfg(target_os = "windows")]
fn scan_windows_app_entries(dirs: &[PathBuf]) -> Vec<AppEntry> {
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

#[cfg(target_os = "windows")]
fn walk_windows_dir(
    dir: &Path,
    depth: usize,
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
            if depth + 1 < MAX_APP_SCAN_DEPTH {
                walk_windows_dir(
                    &path,
                    depth + 1,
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
        if stem.is_empty() || !seen_names.insert(stem.to_lowercase()) {
            continue;
        }
        let id = format!("app:win:{}", short_path_hash(&path));
        out.push(AppEntry {
            id,
            name: stem,
            bundle_id: None,
            path,
            icon_source: None,
            keywords: Vec::new(),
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
        Command::new("cmd")
            .args(["/C", "start", ""])
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| CoreError::Launch(format!("failed to spawn shell start: {err}")))?;
        Ok(())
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
}
