//! Bounded 64px PNG disk icon cache with pure-Rust `.icns`/`.ico` decoding
//! and Win32 shell icon extraction for `.lnk`/`.exe` targets.
//!
//! Never retains uncompressed RGBA bitmaps in RAM: decoded icon buffers are
//! downscaled to `<= 64px` per edge, written atomically as PNG files on disk,
//! and dropped immediately.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufReader, Cursor};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use icns::{IconFamily, IconType, PixelFormat};
use image::codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder};
use image::imageops::FilterType;
use image::{ExtendedColorType, ImageEncoder, RgbaImage};
use sha2::{Digest, Sha256};

use crate::{AppEntry, CoreError};

/// Hard upper bound for cached icon width and height in pixels.
pub const MAX_ICON_EDGE_PX: u32 = 64;

/// Default maximum number of cached PNG icons kept on disk.
pub const DEFAULT_MAX_CACHE_ENTRIES: usize = 512;

/// Default maximum disk footprint for cached PNG icons (16 MiB).
pub const DEFAULT_MAX_CACHE_BYTES: u64 = 16 * 1024 * 1024;

/// Configuration parameters for [`IconCache`].
#[derive(Debug, Clone)]
pub struct IconCacheConfig {
    pub cache_dir: PathBuf,
    pub max_edge_px: u32,
    pub max_entries: usize,
    pub max_bytes: u64,
}

impl IconCacheConfig {
    /// Creates a configuration targeting `cache_dir` with 64px edge, 512 entries,
    /// and a 16 MiB byte budget.
    pub fn new(cache_dir: impl Into<PathBuf>) -> Self {
        Self {
            cache_dir: cache_dir.into(),
            max_edge_px: MAX_ICON_EDGE_PX,
            max_entries: DEFAULT_MAX_CACHE_ENTRIES,
            max_bytes: DEFAULT_MAX_CACHE_BYTES,
        }
    }

    fn effective_edge_px(&self) -> u32 {
        self.max_edge_px.clamp(1, MAX_ICON_EDGE_PX)
    }
}

/// Summary statistics of on-disk cached icons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IconCacheStats {
    pub entry_count: usize,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Copy)]
struct IndexedIconMeta {
    size: u64,
    modified: SystemTime,
    seq: u64,
}

#[derive(Debug, Default)]
struct IconCacheIndex {
    entries: HashMap<PathBuf, IndexedIconMeta>,
    total_bytes: u64,
    next_seq: u64,
}

impl IconCacheIndex {
    fn from_entries(disk_entries: Vec<CachedFileEntry>) -> Self {
        let mut index = Self::default();
        for entry in disk_entries {
            index.insert_or_update(entry.path, entry.size, entry.modified);
        }
        index
    }

    fn insert_or_update(&mut self, path: PathBuf, size: u64, modified: SystemTime) {
        self.next_seq = self.next_seq.wrapping_add(1);
        let seq = self.next_seq;
        if let Some(prev) = self.entries.insert(
            path,
            IndexedIconMeta {
                size,
                modified,
                seq,
            },
        ) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.size);
        }
        self.total_bytes = self.total_bytes.saturating_add(size);
    }

    fn touch(&mut self, path: &Path, modified: SystemTime) {
        if let Some(meta) = self.entries.get_mut(path) {
            self.next_seq = self.next_seq.wrapping_add(1);
            meta.modified = modified;
            meta.seq = self.next_seq;
        }
    }

    fn remove(&mut self, path: &Path) {
        if let Some(prev) = self.entries.remove(path) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.size);
        }
    }
}

/// Content/mtime-keyed disk cache storing bounded 64x64 PNG icons.
///
/// Maintains an in-memory size/mtime index so writes and evictions avoid O(N)
/// `read_dir` + `stat()` directory scans on every insert.
#[derive(Debug, Clone)]
pub struct IconCache {
    config: IconCacheConfig,
    index: Arc<Mutex<Option<IconCacheIndex>>>,
}

impl IconCache {
    /// Creates an [`IconCache`] and ensures its backing directory exists.
    pub fn new(config: IconCacheConfig) -> Result<Self, CoreError> {
        fs::create_dir_all(&config.cache_dir)?;
        Ok(Self {
            config,
            index: Arc::new(Mutex::new(None)),
        })
    }

    /// Returns the directory holding cached PNG icons.
    pub fn cache_dir(&self) -> &Path {
        &self.config.cache_dir
    }

    /// Returns the effective max icon edge length in pixels (`<= 64`).
    pub fn max_edge_px(&self) -> u32 {
        self.config.effective_edge_px()
    }

    /// Extracts and caches an icon from `source_path` (`.icns`, `.ico`, `.png`,
    /// or Windows `.lnk`/`.exe`), returning the path to the bounded PNG file on disk.
    pub fn cache_icon_from_path(&self, source_path: &Path) -> Result<PathBuf, CoreError> {
        if !source_path.is_file() {
            return Err(CoreError::InvalidPath(format!(
                "icon source file not found: {}",
                source_path.display()
            )));
        }

        let edge_px = self.config.effective_edge_px();
        let cache_key = compute_file_cache_key(source_path, edge_px)?;
        let cached_path = self.config.cache_dir.join(format!("{cache_key}.png"));

        if cached_path.is_file() {
            let now = touch_mtime(&cached_path);
            self.touch_in_index(&cached_path, now);
            return Ok(cached_path);
        }

        let rgba = decode_source_icon(source_path, edge_px)?;
        self.write_bounded_png(&cached_path, rgba, edge_px)?;
        Ok(cached_path)
    }

    /// Caches an application's icon if `app.icon_source` is present.
    pub fn cache_app_icon(&self, app: &AppEntry) -> Result<Option<PathBuf>, CoreError> {
        let Some(ref source) = app.icon_source else {
            return Ok(None);
        };
        self.cache_icon_from_path(source).map(Some)
    }

    /// Best-effort app icon cache lookup that swallows decode/IO errors for corrupted bundles.
    pub fn resolve_app_icon_best_effort(&self, app: &AppEntry) -> Option<PathBuf> {
        self.cache_app_icon(app).ok().flatten()
    }

    /// Extracts and caches a bounded 64px PNG icon for a file extension (e.g. `"rs"`, `".pdf"`).
    ///
    /// On Windows, uses `SHGetFileInfoW` with `SHGFI_ICON | SHGFI_LARGEICON | SHGFI_USEFILEATTRIBUTES`
    /// and `FILE_ATTRIBUTE_NORMAL` so bulk file search results never probe individual paths on disk,
    /// storing at most one PNG per extension under `ext_<clean_ext>.png`.
    /// On non-Windows platforms, returns `Ok(None)` cleanly.
    pub fn cache_file_extension_icon(&self, ext: &str) -> Result<Option<PathBuf>, CoreError> {
        let Some(clean_ext) = sanitize_file_extension(ext) else {
            return Ok(None);
        };

        #[cfg(target_os = "windows")]
        {
            let edge_px = self.config.effective_edge_px();
            let cache_key = extension_icon_cache_key(&clean_ext);
            let cached_path = self.config.cache_dir.join(format!("{cache_key}.png"));

            if cached_path.is_file() {
                let now = touch_mtime(&cached_path);
                self.touch_in_index(&cached_path, now);
                return Ok(Some(cached_path));
            }

            let rgba = extract_windows_extension_icon(&clean_ext)?;
            self.write_bounded_png(&cached_path, rgba, edge_px)?;
            Ok(Some(cached_path))
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = clean_ext;
            Ok(None)
        }
    }

    /// Caches raw RGBA pixel data under a deterministic content-keyed filename, resizing
    /// to fit within `max_edge_px` before saving as PNG.
    pub fn cache_rgba_icon(
        &self,
        key_seed: &str,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<PathBuf, CoreError> {
        let edge_px = self.config.effective_edge_px();
        let mut hasher = Sha256::new();
        hasher.update(key_seed.as_bytes());
        hasher.update(b"|");
        hasher.update(width.to_le_bytes());
        hasher.update(height.to_le_bytes());
        hasher.update(edge_px.to_le_bytes());
        hasher.update(rgba);
        let key = hex_prefix_24(&hasher.finalize());
        let cached_path = self.config.cache_dir.join(format!("{key}.png"));

        if cached_path.is_file() {
            let now = touch_mtime(&cached_path);
            self.touch_in_index(&cached_path, now);
            return Ok(cached_path);
        }

        let image = RgbaImage::from_raw(width, height, rgba.to_vec())
            .ok_or_else(|| CoreError::Icon("invalid RGBA buffer length".to_string()))?;
        self.write_bounded_png(&cached_path, image, edge_px)?;
        Ok(cached_path)
    }

    /// Evicts oldest PNG files until both `max_entries` and `max_bytes` caps are satisfied.
    pub fn enforce_limits(&self) -> Result<usize, CoreError> {
        let disk_entries = self.list_png_entries()?;
        let mut guard = self.index.lock().unwrap_or_else(|e| e.into_inner());
        let index = guard.insert(IconCacheIndex::from_entries(disk_entries));
        Ok(self.evict_locked(index, None))
    }

    /// Reports current cached entry count and total disk bytes.
    pub fn stats(&self) -> Result<IconCacheStats, CoreError> {
        let entries = self.list_png_entries()?;
        let total_bytes = entries.iter().map(|e| e.size).sum();
        let entry_count = entries.len();
        if let Ok(mut guard) = self.index.lock() {
            *guard = Some(IconCacheIndex::from_entries(entries));
        }
        Ok(IconCacheStats {
            entry_count,
            total_bytes,
        })
    }

    /// Deletes all cached PNG icons from the cache directory.
    pub fn clear(&self) -> Result<usize, CoreError> {
        let entries = self.list_png_entries()?;
        let mut removed = 0;
        for entry in entries {
            if fs::remove_file(&entry.path).is_ok() {
                removed += 1;
            }
        }
        if let Ok(mut guard) = self.index.lock() {
            *guard = Some(IconCacheIndex::default());
        }
        Ok(removed)
    }

    fn touch_in_index(&self, path: &Path, modified: SystemTime) {
        if let Ok(mut guard) = self.index.lock()
            && let Some(index) = guard.as_mut()
        {
            index.touch(path, modified);
        }
    }

    fn write_bounded_png(
        &self,
        target_path: &Path,
        rgba: RgbaImage,
        edge_px: u32,
    ) -> Result<(), CoreError> {
        let bounded = resize_to_bound(rgba, edge_px);
        let mut png_bytes = Vec::with_capacity(4096);
        let encoder = PngEncoder::new_with_quality(
            Cursor::new(&mut png_bytes),
            CompressionType::Fast,
            PngFilterType::Sub,
        );
        encoder
            .write_image(
                bounded.as_raw(),
                bounded.width(),
                bounded.height(),
                ExtendedColorType::Rgba8,
            )
            .map_err(|err| CoreError::Icon(format!("failed to encode PNG icon: {err}")))?;

        let tmp_name = format!(
            ".{}.{}.tmp",
            target_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("icon"),
            std::process::id()
        );
        let tmp_path = self.config.cache_dir.join(tmp_name);

        if let Err(err) = fs::write(&tmp_path, &png_bytes) {
            if err.kind() == std::io::ErrorKind::NotFound {
                fs::create_dir_all(&self.config.cache_dir)?;
                fs::write(&tmp_path, &png_bytes)?;
            } else {
                let _ = fs::remove_file(&tmp_path);
                return Err(err.into());
            }
        }

        if let Err(err) = fs::rename(&tmp_path, target_path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err.into());
        }

        let written_size = png_bytes.len() as u64;
        let now = SystemTime::now();
        let mut guard = self.index.lock().unwrap_or_else(|e| e.into_inner());
        let index = match guard.as_mut() {
            Some(existing) => existing,
            None => {
                let disk_entries = self.list_png_entries().unwrap_or_default();
                guard.insert(IconCacheIndex::from_entries(disk_entries))
            }
        };
        index.insert_or_update(target_path.to_path_buf(), written_size, now);
        if index.entries.len() > self.config.max_entries
            || index.total_bytes > self.config.max_bytes
        {
            let _ = self.evict_locked(index, Some(target_path));
        }
        Ok(())
    }

    fn evict_locked(&self, index: &mut IconCacheIndex, keep: Option<&Path>) -> usize {
        if index.entries.len() <= self.config.max_entries
            && index.total_bytes <= self.config.max_bytes
        {
            return 0;
        }

        let mut victims: Vec<(PathBuf, IndexedIconMeta)> = index
            .entries
            .iter()
            .map(|(path, meta)| (path.clone(), *meta))
            .collect();
        // Oldest modified files first (with monotonic sequence tie-breaker).
        victims.sort_by(|(pa, ma), (pb, mb)| {
            ma.modified
                .cmp(&mb.modified)
                .then_with(|| ma.seq.cmp(&mb.seq))
                .then_with(|| pa.cmp(pb))
        });

        let mut evicted = 0;
        for (path, _meta) in &victims {
            if index.entries.len() <= self.config.max_entries
                && index.total_bytes <= self.config.max_bytes
            {
                break;
            }
            if keep.is_some_and(|k| k == path.as_path()) {
                continue;
            }
            let removed_on_disk = match fs::remove_file(path) {
                Ok(()) => true,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => true,
                Err(_) => false,
            };
            if removed_on_disk {
                index.remove(path);
                evicted += 1;
            }
        }

        // If the only remaining file itself exceeds max_entries == 0 or max_bytes, remove it too.
        if (index.entries.len() > self.config.max_entries
            || index.total_bytes > self.config.max_bytes)
            && let Some(keep_path) = keep
            && fs::remove_file(keep_path).is_ok()
        {
            index.remove(keep_path);
            evicted += 1;
        }

        evicted
    }

    fn list_png_entries(&self) -> Result<Vec<CachedFileEntry>, CoreError> {
        if !self.config.cache_dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for dir_entry in fs::read_dir(&self.config.cache_dir)? {
            let Ok(entry) = dir_entry else {
                continue;
            };
            let path = entry.path();
            if !path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
            {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let modified = meta.modified().unwrap_or(UNIX_EPOCH);
            out.push(CachedFileEntry {
                path,
                size: meta.len(),
                modified,
            });
        }
        Ok(out)
    }
}

struct CachedFileEntry {
    path: PathBuf,
    size: u64,
    modified: SystemTime,
}

/// Converts a 32-bit top-down BGRA DIB pixel buffer into an [`RgbaImage`].
///
/// Swaps the blue and red channels. When every pixel in `bgra` has alpha `0`
/// (legacy 24-bit/mask Windows icons without an alpha channel), applies
/// `mask_bgra` if supplied (`(B | G | R) == 0` -> opaque `255`, non-zero ->
/// transparent `0`), or falls back to opaque `255` when no mask is provided so
/// legacy icons never render completely invisible.
pub fn bgra_dib_to_rgba(
    bgra: &[u8],
    mask_bgra: Option<&[u8]>,
    width: u32,
    height: u32,
) -> Result<RgbaImage, CoreError> {
    if width == 0 || height == 0 {
        return Err(CoreError::Icon(
            "icon dimensions must be non-zero".to_string(),
        ));
    }
    let expected_len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| CoreError::Icon("icon dimensions overflow buffer length".to_string()))?;

    if bgra.len() != expected_len {
        return Err(CoreError::Icon(format!(
            "BGRA buffer length mismatch: expected {expected_len}, got {}",
            bgra.len()
        )));
    }
    if let Some(mask) = mask_bgra
        && mask.len() != expected_len
    {
        return Err(CoreError::Icon(format!(
            "mask buffer length mismatch: expected {expected_len}, got {}",
            mask.len()
        )));
    }

    let (bgra_pixels, _) = bgra.as_chunks::<4>();
    let all_alpha_zero = bgra_pixels.iter().all(|px| px[3] == 0);
    let mut rgba = Vec::with_capacity(expected_len);

    if !all_alpha_zero {
        for &[b, g, r, a] in bgra_pixels {
            rgba.extend_from_slice(&[r, g, b, a]);
        }
    } else if let Some(mask) = mask_bgra {
        let (mask_pixels, _) = mask.as_chunks::<4>();
        for (&[b, g, r, _], &[mb, mg, mr, _]) in bgra_pixels.iter().zip(mask_pixels.iter()) {
            let alpha = if (mb | mg | mr) == 0 { 255 } else { 0 };
            rgba.extend_from_slice(&[r, g, b, alpha]);
        }
    } else {
        for &[b, g, r, _] in bgra_pixels {
            rgba.extend_from_slice(&[r, g, b, 255]);
        }
    }

    RgbaImage::from_raw(width, height, rgba)
        .ok_or_else(|| CoreError::Icon("failed to construct RGBA image from DIB".to_string()))
}

fn decode_source_icon(source_path: &Path, target_edge_px: u32) -> Result<RgbaImage, CoreError> {
    let ext = source_path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);

    match ext.as_deref() {
        Some("icns") => decode_icns_best_fit(source_path, target_edge_px),
        #[cfg(target_os = "windows")]
        Some("lnk" | "exe") => extract_windows_shell_icon(source_path),
        _ => {
            let img = image::open(source_path)
                .map_err(|err| CoreError::Icon(format!("failed to decode image icon: {err}")))?;
            Ok(img.to_rgba8())
        }
    }
}

fn sanitize_file_extension(ext: &str) -> Option<String> {
    let trimmed = ext.trim().trim_start_matches('.');
    if trimmed.is_empty() || trimmed.len() > 32 {
        return None;
    }
    if !trimmed.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    Some(trimmed.to_ascii_lowercase())
}

#[cfg(any(target_os = "windows", test))]
fn extension_icon_cache_key(clean_ext: &str) -> String {
    format!("ext_{clean_ext}")
}

#[cfg(target_os = "windows")]
fn extract_windows_shell_icon(source_path: &Path) -> Result<RgbaImage, CoreError> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::{SHGFI_ICON, SHGFI_LARGEICON};

    let path_w: Vec<u16> = source_path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    extract_windows_shell_icon_with_flags(
        &path_w,
        0,
        SHGFI_ICON | SHGFI_LARGEICON,
        &source_path.display().to_string(),
    )
}

#[cfg(target_os = "windows")]
fn extract_windows_extension_icon(clean_ext: &str) -> Result<RgbaImage, CoreError> {
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
    use windows_sys::Win32::UI::Shell::{SHGFI_ICON, SHGFI_LARGEICON, SHGFI_USEFILEATTRIBUTES};

    let pseudo_name = format!("palex_icon.{clean_ext}\0");
    let target_w: Vec<u16> = pseudo_name.encode_utf16().collect();

    extract_windows_shell_icon_with_flags(
        &target_w,
        FILE_ATTRIBUTE_NORMAL,
        SHGFI_ICON | SHGFI_LARGEICON | SHGFI_USEFILEATTRIBUTES,
        &format!(".{clean_ext}"),
    )
}

#[cfg(target_os = "windows")]
fn extract_windows_shell_icon_with_flags(
    target_w: &[u16],
    file_attributes: u32,
    flags: u32,
    label: &str,
) -> Result<RgbaImage, CoreError> {
    use std::mem::{size_of, zeroed};
    use std::ptr;

    use windows_sys::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK};
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC,
        GetDIBits, GetObjectW, HBITMAP, HDC, HGDIOBJ, ReleaseDC,
    };
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::{SHFILEINFOW, SHGetFileInfoW};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DestroyIcon, GetIconInfo, HICON, ICONINFO,
    };

    const MAX_WIN_ICON_DIM: u32 = 4096;

    struct ComGuard {
        should_uninit: bool,
    }

    impl ComGuard {
        fn init_sta() -> Result<Self, CoreError> {
            // SAFETY: Initializes COM STA on the current thread; `CoUninitialize` is
            // called in `Drop` strictly when `S_OK` or `S_FALSE` is returned, never on
            // `RPC_E_CHANGED_MODE`.
            let hr = unsafe { CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32) };
            if hr == S_OK || hr == S_FALSE {
                Ok(Self {
                    should_uninit: true,
                })
            } else if hr == RPC_E_CHANGED_MODE {
                Ok(Self {
                    should_uninit: false,
                })
            } else {
                Err(CoreError::Icon(format!(
                    "CoInitializeEx failed with HRESULT 0x{:08x}",
                    hr as u32
                )))
            }
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.should_uninit {
                // SAFETY: Balances the matching `CoInitializeEx` call on this thread.
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    struct IconGuard(HICON);

    impl Drop for IconGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: Releases the HICON returned by `SHGetFileInfoW`.
                unsafe {
                    DestroyIcon(self.0);
                }
            }
        }
    }

    struct BitmapGuard(HBITMAP);

    impl Drop for BitmapGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: Deletes the owned HBITMAP returned by `GetIconInfo`.
                unsafe {
                    DeleteObject(self.0 as HGDIOBJ);
                }
            }
        }
    }

    struct ScreenDcGuard(HDC);

    impl ScreenDcGuard {
        fn acquire() -> Result<Self, CoreError> {
            // SAFETY: Null HWND obtains the screen device context for `GetDIBits`.
            let hdc = unsafe { GetDC(ptr::null_mut()) };
            if hdc.is_null() {
                return Err(CoreError::Icon(
                    "GetDC(NULL) returned null screen DC".to_string(),
                ));
            }
            Ok(Self(hdc))
        }
    }

    impl Drop for ScreenDcGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: Releases the screen DC acquired via `GetDC(NULL)`.
                unsafe {
                    ReleaseDC(ptr::null_mut(), self.0);
                }
            }
        }
    }

    fn query_bitmap_dimensions(hbm: HBITMAP) -> Result<(u32, u32), CoreError> {
        // SAFETY: `BITMAP` is a plain Win32 C struct valid when zero-initialized.
        let mut bmp: BITMAP = unsafe { zeroed() };
        // SAFETY: `hbm` is a live HBITMAP owned by `BitmapGuard` and `bmp` has exact `BITMAP` size.
        let written = unsafe {
            GetObjectW(
                hbm as HGDIOBJ,
                size_of::<BITMAP>() as i32,
                (&mut bmp as *mut BITMAP).cast(),
            )
        };
        if written == 0 || bmp.bmWidth <= 0 || bmp.bmHeight <= 0 {
            return Err(CoreError::Icon(
                "GetObjectW failed to query icon bitmap dimensions".to_string(),
            ));
        }
        let width = bmp.bmWidth as u32;
        let height = bmp.bmHeight as u32;
        if width > MAX_WIN_ICON_DIM || height > MAX_WIN_ICON_DIM {
            return Err(CoreError::Icon(format!(
                "icon bitmap dimensions exceed limit: {width}x{height}"
            )));
        }
        Ok((width, height))
    }

    fn read_dib_bgra(
        hdc: HDC,
        hbm: HBITMAP,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, CoreError> {
        let width_i32 = i32::try_from(width)
            .map_err(|_| CoreError::Icon("icon width exceeds i32 range".to_string()))?;
        let height_i32 = i32::try_from(height)
            .map_err(|_| CoreError::Icon("icon height exceeds i32 range".to_string()))?;
        let buf_len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| CoreError::Icon("icon DIB buffer size overflow".to_string()))?;

        // SAFETY: `BITMAPINFO` is a plain Win32 C struct valid when zero-initialized.
        let mut bmi: BITMAPINFO = unsafe { zeroed() };
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width_i32,
            biHeight: -height_i32,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        };

        let mut pixels = vec![0u8; buf_len];
        // SAFETY: `hdc` is a live screen DC, `hbm` is not selected into `hdc`,
        // `pixels` holds `width * height * 4` bytes matching the 32-bit `bmiHeader`.
        let scanlines = unsafe {
            GetDIBits(
                hdc,
                hbm,
                0,
                height,
                pixels.as_mut_ptr().cast(),
                &mut bmi,
                DIB_RGB_COLORS,
            )
        };
        if scanlines == 0 {
            return Err(CoreError::Icon(
                "GetDIBits failed to copy icon pixels".to_string(),
            ));
        }
        Ok(pixels)
    }

    let _com_guard = ComGuard::init_sta()?;

    // SAFETY: `SHFILEINFOW` is a plain Win32 C struct valid when zero-initialized.
    let mut shfi: SHFILEINFOW = unsafe { zeroed() };
    // SAFETY: `target_w` is NUL-terminated UTF-16 and `shfi` has exact `SHFILEINFOW` size.
    let sh_ok = unsafe {
        SHGetFileInfoW(
            target_w.as_ptr(),
            file_attributes,
            &mut shfi,
            size_of::<SHFILEINFOW>() as u32,
            flags,
        )
    };
    let icon_guard = IconGuard(shfi.hIcon);
    if sh_ok == 0 || icon_guard.0.is_null() {
        return Err(CoreError::Icon(format!(
            "SHGetFileInfoW returned no icon for {label}"
        )));
    }

    // SAFETY: `ICONINFO` is a plain Win32 C struct valid when zero-initialized.
    let mut icon_info: ICONINFO = unsafe { zeroed() };
    // SAFETY: `icon_guard.0` is a valid HICON owned for the duration of this scope.
    let info_ok = unsafe { GetIconInfo(icon_guard.0, &mut icon_info) };
    let color_guard = BitmapGuard(icon_info.hbmColor);
    let mask_guard = BitmapGuard(icon_info.hbmMask);
    if info_ok == 0 {
        return Err(CoreError::Icon(format!("GetIconInfo failed for {label}")));
    }

    let dc_guard = ScreenDcGuard::acquire()?;

    if !color_guard.0.is_null() {
        let (width, height) = query_bitmap_dimensions(color_guard.0)?;
        let bgra = read_dib_bgra(dc_guard.0, color_guard.0, width, height)?;

        let all_alpha_zero = bgra.as_chunks::<4>().0.iter().all(|px| px[3] == 0);
        let mask_bgra = if all_alpha_zero && !mask_guard.0.is_null() {
            match query_bitmap_dimensions(mask_guard.0) {
                Ok((mw, mh)) if mw == width && mh == height => {
                    read_dib_bgra(dc_guard.0, mask_guard.0, width, height).ok()
                }
                _ => None,
            }
        } else {
            None
        };

        bgra_dib_to_rgba(&bgra, mask_bgra.as_deref(), width, height)
    } else if !mask_guard.0.is_null() {
        // Pure monochrome icon: `hbmMask` stores AND mask in top half and XOR bitmap in bottom half.
        let (width, total_height) = query_bitmap_dimensions(mask_guard.0)?;
        if total_height < 2 || total_height % 2 != 0 {
            return Err(CoreError::Icon(
                "monochrome icon mask has invalid height".to_string(),
            ));
        }
        let height = total_height / 2;
        let combined = read_dib_bgra(dc_guard.0, mask_guard.0, width, total_height)?;
        let half_len = combined.len() / 2;
        let (and_mask, xor_color) = combined.split_at(half_len);
        bgra_dib_to_rgba(xor_color, Some(and_mask), width, height)
    } else {
        Err(CoreError::Icon(
            "GetIconInfo returned neither color nor mask bitmap".to_string(),
        ))
    }
}

fn decode_icns_best_fit(path: &Path, target_edge_px: u32) -> Result<RgbaImage, CoreError> {
    let file = File::open(path)?;
    let family = IconFamily::read(BufReader::new(file))
        .map_err(|err| CoreError::Icon(format!("failed to parse icns: {err}")))?;

    let mut candidates = family.available_icons();
    if candidates.is_empty() {
        return Err(CoreError::Icon("icns contains no decodable icons".to_string()));
    }

    // Prefer the smallest icon whose edge is >= target_edge_px so we avoid decoding
    // 1024x1024 bitmaps when a 64x64 or 128x128 icon is already embedded.
    candidates.sort_by_key(|icon_type| icon_preference_key(*icon_type, target_edge_px));

    let mut last_err = String::from("no candidate decoded");
    for icon_type in candidates {
        match family.get_icon_with_type(icon_type) {
            Ok(decoded) => {
                let rgba = if decoded.pixel_format() == PixelFormat::RGBA {
                    decoded
                } else {
                    decoded.convert_to(PixelFormat::RGBA)
                };
                let w = rgba.width();
                let h = rgba.height();
                let pixels = rgba.into_data().into_vec();
                if let Some(buf) = RgbaImage::from_raw(w, h, pixels) {
                    return Ok(buf);
                }
                last_err = "icns pixel buffer dimensions mismatch".to_string();
            }
            Err(err) => {
                last_err = err.to_string();
            }
        }
    }

    Err(CoreError::Icon(format!(
        "failed to decode any icns representation: {last_err}"
    )))
}

fn icon_preference_key(icon_type: IconType, target_edge_px: u32) -> (u8, u32) {
    let edge = icon_type.pixel_width().min(icon_type.pixel_height());
    if edge >= target_edge_px {
        // Tier 0: >= target, smallest excess first.
        (0, edge - target_edge_px)
    } else {
        // Tier 1: < target, largest available first (smallest deficit).
        (1, target_edge_px - edge)
    }
}

fn resize_to_bound(rgba: RgbaImage, max_edge_px: u32) -> RgbaImage {
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 || (w <= max_edge_px && h <= max_edge_px) {
        return rgba;
    }
    let scale = f64::from(max_edge_px) / f64::from(w.max(h));
    let new_w = ((f64::from(w) * scale).round() as u32).clamp(1, max_edge_px);
    let new_h = ((f64::from(h) * scale).round() as u32).clamp(1, max_edge_px);
    image::imageops::resize(&rgba, new_w, new_h, FilterType::Lanczos3)
}

fn compute_file_cache_key(source_path: &Path, edge_px: u32) -> Result<String, CoreError> {
    let meta = fs::metadata(source_path)?;
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let canonical = fs::canonicalize(source_path).unwrap_or_else(|_| source_path.to_path_buf());

    let mut hasher = Sha256::new();
    hasher.update(canonical.to_string_lossy().as_bytes());
    hasher.update(b"|");
    hasher.update(meta.len().to_le_bytes());
    hasher.update(mtime_nanos.to_le_bytes());
    hasher.update(edge_px.to_le_bytes());
    Ok(hex_prefix_24(&hasher.finalize()))
}

fn hex_prefix_24(digest: &[u8]) -> String {
    let mut out = String::with_capacity(24);
    for byte in &digest[..12] {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn touch_mtime(path: &Path) -> SystemTime {
    let now = SystemTime::now();
    if let Ok(file) = File::options().write(true).open(path) {
        let _ = file.set_modified(now);
    }
    now
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{DynamicImage, ImageFormat};
    use std::time::Duration;

    fn write_test_icns(path: &Path, size: u32, rgba_pixel: [u8; 4]) {
        let mut family = IconFamily::new();
        let mut pixels = Vec::with_capacity((size * size * 4) as usize);
        for _ in 0..(size * size) {
            pixels.extend_from_slice(&rgba_pixel);
        }
        let img = icns::Image::from_data(PixelFormat::RGBA, size, size, pixels)
            .expect("create icns image");
        let icon_type = IconType::from_pixel_size(size, size).expect("supported icns size");
        family
            .add_icon_with_type(&img, icon_type)
            .expect("add icon");
        let file = File::create(path).expect("create icns file");
        family.write(file).expect("write icns");
    }

    #[test]
    fn extracts_icns_and_downscales_to_64px_png_cache() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let icns_path = tmp.path().join("Sample.icns");
        write_test_icns(&icns_path, 256, [217, 119, 87, 255]);

        let cache = IconCache::new(IconCacheConfig::new(tmp.path().join("icons")))
            .expect("init icon cache");

        let cached_first = cache
            .cache_icon_from_path(&icns_path)
            .expect("cache 256px icns");
        assert!(cached_first.is_file());

        let decoded = image::open(&cached_first).expect("open cached png");
        assert_eq!(decoded.width(), MAX_ICON_EDGE_PX);
        assert_eq!(decoded.height(), MAX_ICON_EDGE_PX);

        // Second call hits the mtime/content key without changing path.
        let cached_second = cache
            .cache_icon_from_path(&icns_path)
            .expect("cache hit");
        assert_eq!(cached_first, cached_second);
    }

    #[test]
    fn enforces_max_entries_and_max_bytes_eviction() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cache_dir = tmp.path().join("evict");
        let mut config = IconCacheConfig::new(&cache_dir);
        config.max_entries = 2;
        config.max_bytes = 1024 * 1024;

        let cache = IconCache::new(config).expect("init cache");
        let base_time = UNIX_EPOCH + Duration::from_secs(1_700_000_000);

        let p1 = cache
            .cache_rgba_icon("one", 128, 128, &vec![10u8; 128 * 128 * 4])
            .expect("cache 1");
        File::options()
            .write(true)
            .open(&p1)
            .expect("open p1")
            .set_modified(base_time)
            .expect("set mtime p1");

        let p2 = cache
            .cache_rgba_icon("two", 128, 128, &vec![80u8; 128 * 128 * 4])
            .expect("cache 2");
        File::options()
            .write(true)
            .open(&p2)
            .expect("open p2")
            .set_modified(base_time + Duration::from_secs(10))
            .expect("set mtime p2");

        let p3 = cache
            .cache_rgba_icon("three", 128, 128, &vec![200u8; 128 * 128 * 4])
            .expect("cache 3");

        assert!(!p1.exists(), "oldest entry should be evicted");
        assert!(p2.exists());
        assert!(p3.exists());
        let stats = cache.stats().expect("stats");
        assert_eq!(stats.entry_count, 2);

        // Now test tight byte cap eviction with a second cache handle pointing at same dir.
        let mut tight = IconCacheConfig::new(&cache_dir);
        tight.max_entries = 10;
        tight.max_bytes = stats.total_bytes / 2;
        let tight_cache = IconCache::new(tight).expect("tight cache");
        let evicted = tight_cache.enforce_limits().expect("enforce byte cap");
        assert!(evicted >= 1);
        let after = tight_cache.stats().expect("stats after");
        assert!(after.total_bytes <= stats.total_bytes / 2);
    }

    #[test]
    fn decodes_ico_and_downscales_to_64px_png_cache() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let ico_path = tmp.path().join("Sample.ico");
        let src = RgbaImage::from_pixel(128, 128, image::Rgba([217, 119, 87, 255]));
        DynamicImage::ImageRgba8(src)
            .save_with_format(&ico_path, ImageFormat::Ico)
            .expect("write test ico");

        let cache = IconCache::new(IconCacheConfig::new(tmp.path().join("icons")))
            .expect("init icon cache");

        let cached_first = cache
            .cache_icon_from_path(&ico_path)
            .expect("cache 128px ico");
        assert!(cached_first.is_file());

        let decoded = image::open(&cached_first).expect("open cached png");
        assert_eq!(decoded.width(), MAX_ICON_EDGE_PX);
        assert_eq!(decoded.height(), MAX_ICON_EDGE_PX);
        assert_eq!(
            decoded.to_rgba8().get_pixel(32, 32),
            &image::Rgba([217, 119, 87, 255])
        );

        let cached_second = cache.cache_icon_from_path(&ico_path).expect("ico cache hit");
        assert_eq!(cached_first, cached_second);
    }

    #[test]
    fn bgra_dib_to_rgba_preserves_alpha_and_swaps_channels() {
        // 2x1 BGRA with real alpha values: [B, G, R, A] -> [R, G, B, A].
        let bgra = [
            87u8, 119, 217, 200, // pixel (0,0): R=217, G=119, B=87, A=200
            10, 20, 30, 0, // pixel (1,0): transparent
        ];
        // Mask must be ignored when BGRA already carries non-zero alpha.
        let mask = [255u8, 255, 255, 0, 0, 0, 0, 0];

        let img = bgra_dib_to_rgba(&bgra, Some(&mask), 2, 1).expect("convert BGRA");
        assert_eq!(img.get_pixel(0, 0), &image::Rgba([217, 119, 87, 200]));
        assert_eq!(img.get_pixel(1, 0), &image::Rgba([30, 20, 10, 0]));
    }

    #[test]
    fn bgra_dib_to_rgba_applies_mask_when_all_alpha_zero() {
        // Legacy 24-bit Windows icon DIB: every alpha byte is 0.
        let bgra = [
            87u8, 119, 217, 0, // foreground (mask 0 -> opaque 255)
            50, 60, 70, 0, // background (mask != 0 -> transparent 0)
        ];
        let mask = [
            0u8, 0, 0, 0, // mask 0 => opaque
            255, 255, 255, 0, // mask != 0 => transparent
        ];

        let img = bgra_dib_to_rgba(&bgra, Some(&mask), 2, 1).expect("convert masked BGRA");
        assert_eq!(img.get_pixel(0, 0), &image::Rgba([217, 119, 87, 255]));
        assert_eq!(img.get_pixel(1, 0), &image::Rgba([70, 60, 50, 0]));

        // Without a mask, legacy all-zero-alpha icon falls back to opaque 255.
        let opaque = bgra_dib_to_rgba(&bgra, None, 2, 1).expect("convert unmasked BGRA");
        assert_eq!(opaque.get_pixel(0, 0), &image::Rgba([217, 119, 87, 255]));
        assert_eq!(opaque.get_pixel(1, 0), &image::Rgba([70, 60, 50, 255]));
    }

    #[test]
    fn bgra_dib_to_rgba_rejects_invalid_buffers() {
        assert!(matches!(
            bgra_dib_to_rgba(&[], None, 0, 1),
            Err(CoreError::Icon(_))
        ));
        assert!(matches!(
            bgra_dib_to_rgba(&[0u8; 4], None, 2, 1),
            Err(CoreError::Icon(_))
        ));
        assert!(matches!(
            bgra_dib_to_rgba(&[0u8; 8], Some(&[0u8; 4]), 2, 1),
            Err(CoreError::Icon(_))
        ));
    }

    #[test]
    fn sanitizes_file_extension_and_builds_cache_key() {
        assert_eq!(sanitize_file_extension(".PDF"), Some("pdf".to_string()));
        assert_eq!(sanitize_file_extension("  rs  "), Some("rs".to_string()));
        assert_eq!(sanitize_file_extension("...tar"), Some("tar".to_string()));
        assert_eq!(extension_icon_cache_key("pdf"), "ext_pdf");

        for invalid in ["", "   ", ".", "../etc", "a/b", "a\\b", "rs;rm", "x".repeat(40).as_str()] {
            assert_eq!(
                sanitize_file_extension(invalid),
                None,
                "expected '{invalid}' to be rejected"
            );
        }
    }

    #[test]
    fn cache_file_extension_icon_handles_invalid_and_platform_behavior() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cache = IconCache::new(IconCacheConfig::new(tmp.path().join("icons")))
            .expect("init icon cache");

        assert_eq!(
            cache
                .cache_file_extension_icon("../bad")
                .expect("invalid ext returns None"),
            None
        );
        assert_eq!(
            cache
                .cache_file_extension_icon("")
                .expect("empty ext returns None"),
            None
        );

        let res = cache
            .cache_file_extension_icon(".txt")
            .expect("valid ext should succeed");
        #[cfg(not(target_os = "windows"))]
        assert_eq!(res, None);

        #[cfg(target_os = "windows")]
        {
            let cached = res.expect("windows should cache .txt shell icon");
            assert!(cached.is_file());
            assert_eq!(
                cached.file_name().and_then(|s| s.to_str()),
                Some("ext_txt.png")
            );
            let decoded = image::open(&cached).expect("open cached ext png");
            assert!(decoded.width() <= MAX_ICON_EDGE_PX);
            assert!(decoded.height() <= MAX_ICON_EDGE_PX);
        }
    }
}
