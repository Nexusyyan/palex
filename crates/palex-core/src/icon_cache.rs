//! Bounded 64px PNG disk icon cache with pure-Rust `.icns` extraction.
//!
//! Never retains uncompressed RGBA bitmaps in RAM: decoded icon buffers are
//! downscaled to `<= 64px` per edge, written atomically as PNG files on disk,
//! and dropped immediately.

use std::fs::{self, File};
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use icns::{IconFamily, IconType, PixelFormat};
use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat, RgbaImage};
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

/// Content/mtime-keyed disk cache storing bounded 64x64 PNG icons.
#[derive(Debug, Clone)]
pub struct IconCache {
    config: IconCacheConfig,
}

impl IconCache {
    /// Creates an [`IconCache`] and ensures its backing directory exists.
    pub fn new(config: IconCacheConfig) -> Result<Self, CoreError> {
        fs::create_dir_all(&config.cache_dir)?;
        Ok(Self { config })
    }

    /// Returns the directory holding cached PNG icons.
    pub fn cache_dir(&self) -> &Path {
        &self.config.cache_dir
    }

    /// Returns the effective max icon edge length in pixels (`<= 64`).
    pub fn max_edge_px(&self) -> u32 {
        self.config.effective_edge_px()
    }

    /// Extracts and caches an icon from `source_path` (`.icns` or `.png`), returning
    /// the path to the bounded PNG file on disk.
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
            touch_mtime(&cached_path);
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
            touch_mtime(&cached_path);
            return Ok(cached_path);
        }

        let image = RgbaImage::from_raw(width, height, rgba.to_vec())
            .ok_or_else(|| CoreError::Icon("invalid RGBA buffer length".to_string()))?;
        self.write_bounded_png(&cached_path, image, edge_px)?;
        Ok(cached_path)
    }

    /// Evicts oldest PNG files until both `max_entries` and `max_bytes` caps are satisfied.
    pub fn enforce_limits(&self) -> Result<usize, CoreError> {
        self.enforce_limits_preserving(None)
    }

    /// Reports current cached entry count and total disk bytes.
    pub fn stats(&self) -> Result<IconCacheStats, CoreError> {
        let entries = self.list_png_entries()?;
        let total_bytes = entries.iter().map(|e| e.size).sum();
        Ok(IconCacheStats {
            entry_count: entries.len(),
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
        Ok(removed)
    }

    fn write_bounded_png(
        &self,
        target_path: &Path,
        rgba: RgbaImage,
        edge_px: u32,
    ) -> Result<(), CoreError> {
        fs::create_dir_all(&self.config.cache_dir)?;

        let bounded = resize_to_bound(rgba, edge_px);
        let tmp_name = format!(
            ".{}.{}.tmp",
            target_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("icon"),
            std::process::id()
        );
        let tmp_path = self.config.cache_dir.join(tmp_name);

        let write_result = DynamicImage::ImageRgba8(bounded)
            .save_with_format(&tmp_path, ImageFormat::Png)
            .map_err(|err| CoreError::Icon(format!("failed to encode PNG icon: {err}")));
        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }

        fs::rename(&tmp_path, target_path)?;
        let _ = self.enforce_limits_preserving(Some(target_path));
        Ok(())
    }

    fn enforce_limits_preserving(&self, keep: Option<&Path>) -> Result<usize, CoreError> {
        let mut entries = self.list_png_entries()?;
        let mut total_bytes: u64 = entries.iter().map(|e| e.size).sum();
        let mut count = entries.len();

        if count <= self.config.max_entries && total_bytes <= self.config.max_bytes {
            return Ok(0);
        }

        // Oldest modified files first (LRU order because hits touch mtime).
        entries.sort_by(|a, b| a.modified.cmp(&b.modified).then_with(|| a.path.cmp(&b.path)));

        let mut evicted = 0;
        for entry in &entries {
            if count <= self.config.max_entries && total_bytes <= self.config.max_bytes {
                break;
            }
            if keep.is_some_and(|k| k == entry.path.as_path()) {
                continue;
            }
            if fs::remove_file(&entry.path).is_ok() {
                count = count.saturating_sub(1);
                total_bytes = total_bytes.saturating_sub(entry.size);
                evicted += 1;
            }
        }

        // If the only remaining file itself exceeds max_entries == 0 or max_bytes, remove it too.
        if (count > self.config.max_entries || total_bytes > self.config.max_bytes)
            && let Some(keep_path) = keep
            && fs::remove_file(keep_path).is_ok()
        {
            evicted += 1;
        }

        Ok(evicted)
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

fn decode_source_icon(source_path: &Path, target_edge_px: u32) -> Result<RgbaImage, CoreError> {
    let is_icns = source_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("icns"));

    if is_icns {
        decode_icns_best_fit(source_path, target_edge_px)
    } else {
        let img = image::open(source_path)
            .map_err(|err| CoreError::Icon(format!("failed to decode image icon: {err}")))?;
        Ok(img.to_rgba8())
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

fn touch_mtime(path: &Path) {
    if let Ok(file) = File::options().write(true).open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
}
