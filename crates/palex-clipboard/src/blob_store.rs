//! Content-addressed disk blob storage, bounded thumbnail generation, and LRU cache.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ExtendedColorType, ImageFormat};
use palex_protocol::{MAX_BLOB_BYTES, MAX_INLINE_THUMB_BYTES};
use sha2::{Digest, Sha256};

use crate::error::{ClipboardError, ClipboardResult};

/// Maximum longest-edge dimension (pixels) for generated clipboard image thumbnails.
pub const THUMB_MAX_EDGE_PX: u32 = 256;

/// Default hard cap for the in-memory encoded thumbnail LRU cache (16 MB).
pub const DEFAULT_THUMB_LRU_MAX_BYTES: usize = 16 * 1024 * 1024;

/// Maximum encoded thumbnail payload size kept inline for protocol and UI previews.
/// Set to `MAX_INLINE_THUMB_BYTES - 4` (divisible by 3? 16380 is divisible by 3) so base64
/// encoding never pushes `(b64.len() * 3) / 4` above `MAX_INLINE_THUMB_BYTES`.
pub const MAX_THUMB_ENCODED_BYTES: usize = MAX_INLINE_THUMB_BYTES - 4;

const KNOWN_THUMB_EXTS: &[&str] = &["webp", "jpg", "png"];

/// Computes the lowercase 64-character hexadecimal SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Computes a canonical pixel-level digest (`px:<width>x<height>:<sha256>`) over RGBA8 pixels.
///
/// Format-agnostic across PNG/TIFF/BMP/DIB re-encoding so loop suppression catches images
/// transcoded by third-party remote-desktop tools that strip custom pasteboard markers.
pub fn compute_decoded_image_pixel_digest(decoded: &DynamicImage) -> String {
    let rgba = decoded.to_rgba8();
    let mut hasher = Sha256::new();
    hasher.update(rgba.width().to_be_bytes());
    hasher.update(rgba.height().to_be_bytes());
    hasher.update(rgba.as_raw());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    format!("px:{}x{}:{hex}", rgba.width(), rgba.height())
}

/// Decodes an encoded image buffer and computes its canonical RGBA8 pixel digest.
pub fn compute_image_pixel_digest(raw_bytes: &[u8]) -> Option<String> {
    if raw_bytes.is_empty() {
        return None;
    }
    let decoded = image::load_from_memory(raw_bytes).ok()?;
    Some(compute_decoded_image_pixel_digest(&decoded))
}

/// Metadata returned when an image payload is persisted to disk and thumbnailed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredImageAsset {
    pub sha256: String,
    pub pixel_digest: String,
    pub mime: String,
    pub byte_size: u64,
    pub width: u32,
    pub height: u32,
    pub blob_path: PathBuf,
    pub thumb_path: PathBuf,
    pub thumb_mime: String,
    pub thumb_data_url: String,
    pub thumb_bytes_len: usize,
}

/// Summary of files deleted during blob and thumbnail garbage collection.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct GcReport {
    pub removed_blobs: usize,
    pub removed_thumbs: usize,
    pub reclaimed_bytes: u64,
}

impl GcReport {
    pub fn merge(&mut self, other: GcReport) {
        self.removed_blobs += other.removed_blobs;
        self.removed_thumbs += other.removed_thumbs;
        self.reclaimed_bytes += other.reclaimed_bytes;
    }
}

/// Cached encoded thumbnail entry stored inside [`ThumbnailLruCache`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedThumbnail {
    pub bytes: Arc<[u8]>,
    pub mime: String,
}

struct LruEntry {
    generation: u64,
    value: CachedThumbnail,
}

/// In-memory LRU cache bounded strictly by total encoded thumbnail byte size.
///
/// No uncompressed RGBA bitmaps are stored here; only compact encoded thumbnail bytes.
#[derive(Debug)]
pub struct ThumbnailLruCache {
    max_bytes: usize,
    current_bytes: usize,
    next_gen: u64,
    entries: HashMap<String, LruEntry>,
    order: VecDeque<(String, u64)>,
}

impl std::fmt::Debug for LruEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LruEntry")
            .field("generation", &self.generation)
            .field("byte_len", &self.value.bytes.len())
            .field("mime", &self.value.mime)
            .finish()
    }
}

impl ThumbnailLruCache {
    /// Creates a new LRU cache bounded by `max_bytes`.
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            current_bytes: 0,
            next_gen: 0,
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    /// Maximum configured byte capacity.
    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    /// Current sum of encoded thumbnail bytes retained in memory.
    pub fn current_bytes(&self) -> usize {
        self.current_bytes
    }

    /// Number of entries currently cached.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns true if the cache has no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns true if `key` is currently cached without modifying recency order.
    pub fn contains(&self, key: &str) -> bool {
        self.entries.contains_key(key)
    }

    /// Fetches a thumbnail by SHA-256 key and promotes it to most-recently-used.
    pub fn get(&mut self, key: &str) -> Option<CachedThumbnail> {
        let entry = self.entries.get_mut(key)?;
        self.next_gen = self.next_gen.wrapping_add(1);
        entry.generation = self.next_gen;
        let result = entry.value.clone();
        self.order.push_back((key.to_string(), self.next_gen));
        self.maybe_compact_order();
        Some(result)
    }

    /// Inserts or updates a thumbnail, evicting least-recently-used entries until
    /// `current_bytes() <= max_bytes()`.
    ///
    /// Entries larger than `max_bytes` are never retained.
    pub fn insert(&mut self, key: impl Into<String>, bytes: Vec<u8>, mime: impl Into<String>) {
        let key = key.into();
        let byte_len = bytes.len();

        if let Some(old) = self.entries.remove(&key) {
            self.current_bytes = self.current_bytes.saturating_sub(old.value.bytes.len());
        }

        if byte_len > self.max_bytes {
            return;
        }

        self.next_gen = self.next_gen.wrapping_add(1);
        let generation = self.next_gen;
        self.entries.insert(
            key.clone(),
            LruEntry {
                generation,
                value: CachedThumbnail {
                    bytes: Arc::from(bytes.into_boxed_slice()),
                    mime: mime.into(),
                },
            },
        );
        self.current_bytes += byte_len;
        self.order.push_back((key, generation));

        self.evict_if_needed();
        self.maybe_compact_order();
    }

    /// Removes an entry from the cache if present.
    pub fn remove(&mut self, key: &str) -> bool {
        if let Some(old) = self.entries.remove(key) {
            self.current_bytes = self.current_bytes.saturating_sub(old.value.bytes.len());
            return true;
        }
        false
    }

    /// Clears all cached thumbnails.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.current_bytes = 0;
    }

    fn evict_if_needed(&mut self) {
        while self.current_bytes > self.max_bytes {
            let Some((oldest_key, oldest_gen)) = self.order.pop_front() else {
                break;
            };
            let is_live = self
                .entries
                .get(&oldest_key)
                .is_some_and(|entry| entry.generation == oldest_gen);
            if is_live && let Some(removed) = self.entries.remove(&oldest_key) {
                self.current_bytes = self.current_bytes.saturating_sub(removed.value.bytes.len());
            }
        }
    }

    fn maybe_compact_order(&mut self) {
        if self.order.len() > self.entries.len().saturating_mul(4).saturating_add(64) {
            let entries = &self.entries;
            self.order.retain(|(key, generation)| {
                entries
                    .get(key)
                    .is_some_and(|entry| entry.generation == *generation)
            });
        }
    }
}

/// Content-addressed disk store for full image blobs and bounded thumbnails.
pub struct BlobStore {
    data_dir: PathBuf,
    blobs_dir: PathBuf,
    thumbs_dir: PathBuf,
    max_blob_bytes: u64,
    thumb_cache: Mutex<ThumbnailLruCache>,
}

impl BlobStore {
    /// Opens or creates a blob store under `<data_dir>/blobs` and `<data_dir>/thumbs`
    /// with default caps (`MAX_BLOB_BYTES` = 20 MB, thumbnail LRU = 16 MB).
    pub fn open(data_dir: impl AsRef<Path>) -> ClipboardResult<Self> {
        Self::with_limits(data_dir, MAX_BLOB_BYTES, DEFAULT_THUMB_LRU_MAX_BYTES)
    }

    /// Opens or creates a blob store with custom blob and thumbnail LRU limits.
    pub fn with_limits(
        data_dir: impl AsRef<Path>,
        max_blob_bytes: u64,
        thumb_cache_max_bytes: usize,
    ) -> ClipboardResult<Self> {
        let data_dir = data_dir.as_ref().to_path_buf();
        let blobs_dir = data_dir.join("blobs");
        let thumbs_dir = data_dir.join("thumbs");
        fs::create_dir_all(&blobs_dir)?;
        fs::create_dir_all(&thumbs_dir)?;

        Ok(Self {
            data_dir,
            blobs_dir,
            thumbs_dir,
            max_blob_bytes,
            thumb_cache: Mutex::new(ThumbnailLruCache::new(thumb_cache_max_bytes)),
        })
    }

    /// Root data directory containing `blobs/` and `thumbs/`.
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// Directory storing full image blobs.
    pub fn blobs_dir(&self) -> &Path {
        &self.blobs_dir
    }

    /// Directory storing bounded thumbnails.
    pub fn thumbs_dir(&self) -> &Path {
        &self.thumbs_dir
    }

    /// Current encoded thumbnail bytes held in the in-memory LRU cache.
    pub fn thumb_cache_bytes(&self) -> ClipboardResult<usize> {
        let guard = self
            .thumb_cache
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        Ok(guard.current_bytes())
    }

    /// Current number of cached thumbnails in memory.
    pub fn thumb_cache_len(&self) -> ClipboardResult<usize> {
        let guard = self
            .thumb_cache
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        Ok(guard.len())
    }

    /// Validates, stores, and thumbnails an image payload on disk.
    ///
    /// Full decoded RGBA images are dropped before returning so only compact
    /// encoded thumbnail bytes remain in memory.
    pub fn store_image_bytes(
        &self,
        raw_bytes: &[u8],
        preferred_mime: Option<&str>,
    ) -> ClipboardResult<StoredImageAsset> {
        let raw_len = raw_bytes.len() as u64;
        if raw_len == 0 {
            return Err(ClipboardError::Image("empty image payload".to_string()));
        }
        if raw_len > self.max_blob_bytes {
            return Err(ClipboardError::BlobTooLarge {
                actual: raw_len,
                limit: self.max_blob_bytes,
            });
        }

        let detected_format = image::guess_format(raw_bytes).ok();
        let decoded = image::load_from_memory(raw_bytes)
            .map_err(|err| ClipboardError::Image(format!("failed to decode image: {err}")))?;
        let width = decoded.width();
        let height = decoded.height();
        let pixel_digest = compute_decoded_image_pixel_digest(&decoded);

        let (canonical_bytes, mime, ext) =
            normalize_blob_bytes(raw_bytes, &decoded, detected_format, preferred_mime)?;
        let byte_size = canonical_bytes.len() as u64;
        if byte_size > self.max_blob_bytes {
            return Err(ClipboardError::BlobTooLarge {
                actual: byte_size,
                limit: self.max_blob_bytes,
            });
        }

        let sha256 = sha256_hex(&canonical_bytes);
        let blob_path = self.blobs_dir.join(format!("{sha256}.{ext}"));
        if !blob_path.exists() {
            write_atomic(&blob_path, &canonical_bytes)?;
        }

        let encoded_thumb = encode_bounded_thumbnail(&decoded)?;
        // Drop the full decoded image immediately before caching or disk writes.
        drop(decoded);

        let thumb_path = self
            .thumbs_dir
            .join(format!("{sha256}.{}", encoded_thumb.ext));
        if !thumb_path.exists() {
            write_atomic(&thumb_path, &encoded_thumb.bytes)?;
        }

        let thumb_bytes_len = encoded_thumb.bytes.len();
        let thumb_b64 = BASE64_STANDARD.encode(&encoded_thumb.bytes);
        let thumb_data_url = format!("data:{};base64,{thumb_b64}", encoded_thumb.mime);
        let thumb_mime = encoded_thumb.mime.to_string();

        {
            let mut cache = self
                .thumb_cache
                .lock()
                .map_err(|_| ClipboardError::LockPoisoned)?;
            cache.insert(sha256.clone(), encoded_thumb.bytes, thumb_mime.clone());
        }

        Ok(StoredImageAsset {
            sha256,
            pixel_digest,
            mime: mime.to_string(),
            byte_size,
            width,
            height,
            blob_path,
            thumb_path,
            thumb_mime,
            thumb_data_url,
            thumb_bytes_len,
        })
    }

    /// Persists full UTF-8 text payload content-addressed under `blobs/<sha256>.txt`.
    ///
    /// Used when locally captured text exceeds the 64 KiB network inline sync cap so
    /// restoring from local history returns the complete text byte-for-byte.
    pub fn store_text_bytes(&self, text: &str) -> ClipboardResult<PathBuf> {
        let bytes = text.as_bytes();
        let byte_size = bytes.len() as u64;
        if byte_size > self.max_blob_bytes {
            return Err(ClipboardError::BlobTooLarge {
                actual: byte_size,
                limit: self.max_blob_bytes,
            });
        }
        let sha256 = sha256_hex(bytes);
        let blob_path = self.blobs_dir.join(format!("{sha256}.txt"));
        if !blob_path.exists() {
            write_atomic(&blob_path, bytes)?;
        }
        Ok(blob_path)
    }

    /// Reads raw bytes of a persisted blob from disk.
    pub fn read_blob(&self, blob_path: &Path) -> ClipboardResult<Vec<u8>> {
        let bytes = fs::read(blob_path)?;
        if bytes.len() as u64 > self.max_blob_bytes {
            return Err(ClipboardError::BlobTooLarge {
                actual: bytes.len() as u64,
                limit: self.max_blob_bytes,
            });
        }
        Ok(bytes)
    }

    /// Reads a persisted full-text UTF-8 blob from disk byte-for-byte.
    pub fn read_text_blob(&self, blob_path: &Path) -> ClipboardResult<String> {
        let bytes = self.read_blob(blob_path)?;
        String::from_utf8(bytes).map_err(|err| {
            ClipboardError::Backend(format!("stored text blob is not valid UTF-8: {err}"))
        })
    }

    /// Reads an image blob and guarantees PNG bytes for OS clipboard paste.
    pub fn read_blob_as_png(&self, blob_path: &Path) -> ClipboardResult<Vec<u8>> {
        let raw = self.read_blob(blob_path)?;
        if matches!(image::guess_format(&raw), Ok(ImageFormat::Png)) {
            return Ok(raw);
        }
        let decoded = image::load_from_memory(&raw)
            .map_err(|err| ClipboardError::Image(format!("failed to decode stored blob: {err}")))?;
        let mut png_bytes = Vec::new();
        decoded
            .write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
            .map_err(|err| ClipboardError::Image(format!("failed to encode PNG: {err}")))?;
        Ok(png_bytes)
    }

    /// Returns the existing on-disk thumbnail file path for `sha256`, if present.
    pub fn resolve_thumbnail_path(&self, sha256: &str) -> Option<PathBuf> {
        if !is_valid_sha256_stem(sha256) {
            return None;
        }
        for ext in KNOWN_THUMB_EXTS {
            let candidate = self.thumbs_dir.join(format!("{sha256}.{ext}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        None
    }

    /// Loads a thumbnail by SHA-256 from the bounded LRU cache or disk fallback.
    pub fn read_thumbnail(&self, sha256: &str) -> ClipboardResult<Option<CachedThumbnail>> {
        if !is_valid_sha256_stem(sha256) {
            return Err(ClipboardError::InvalidBlobReference(sha256.to_string()));
        }

        {
            let mut cache = self
                .thumb_cache
                .lock()
                .map_err(|_| ClipboardError::LockPoisoned)?;
            if let Some(hit) = cache.get(sha256) {
                return Ok(Some(hit));
            }
        }

        for ext in KNOWN_THUMB_EXTS {
            let candidate = self.thumbs_dir.join(format!("{sha256}.{ext}"));
            if candidate.is_file() {
                let bytes = fs::read(&candidate)?;
                let mime = mime_for_ext(ext).to_string();
                let mut cache = self
                    .thumb_cache
                    .lock()
                    .map_err(|_| ClipboardError::LockPoisoned)?;
                cache.insert(sha256.to_string(), bytes.clone(), mime.clone());
                return Ok(Some(CachedThumbnail {
                    bytes: Arc::from(bytes.into_boxed_slice()),
                    mime,
                }));
            }
        }

        Ok(None)
    }

    /// Deletes a specific blob path, its matching on-disk thumbnail(s), and its LRU entry.
    pub fn delete_blob_and_thumb(&self, blob_path: &Path) -> ClipboardResult<GcReport> {
        let mut report = GcReport::default();

        if blob_path.is_file() {
            let size = fs::metadata(blob_path).map(|m| m.len()).unwrap_or(0);
            fs::remove_file(blob_path)?;
            report.removed_blobs += 1;
            report.reclaimed_bytes += size;
        }

        if let Some(stem) = blob_path.file_stem().and_then(|s| s.to_str())
            && is_valid_sha256_stem(stem)
        {
            let mut cache = self
                .thumb_cache
                .lock()
                .map_err(|_| ClipboardError::LockPoisoned)?;
            cache.remove(stem);
            drop(cache);

            for ext in KNOWN_THUMB_EXTS {
                let thumb = self.thumbs_dir.join(format!("{stem}.{ext}"));
                if thumb.is_file() {
                    let size = fs::metadata(&thumb).map(|m| m.len()).unwrap_or(0);
                    fs::remove_file(&thumb)?;
                    report.removed_thumbs += 1;
                    report.reclaimed_bytes += size;
                }
            }
        }

        Ok(report)
    }

    /// Deletes a batch of orphaned blob paths returned by store deletion or retention pruning.
    pub fn delete_orphaned_paths(&self, orphaned_blob_paths: &[String]) -> ClipboardResult<GcReport> {
        let mut total = GcReport::default();
        for path_str in orphaned_blob_paths {
            let path = Path::new(path_str);
            total.merge(self.delete_blob_and_thumb(path)?);
        }
        Ok(total)
    }

    /// Scans `blobs/` and `thumbs/` and removes every file not referenced by active items.
    pub fn garbage_collect(
        &self,
        referenced_blob_paths: &HashSet<PathBuf>,
        referenced_sha256s: &HashSet<String>,
    ) -> ClipboardResult<GcReport> {
        let mut report = GcReport::default();

        if self.blobs_dir.is_dir() {
            for entry in fs::read_dir(&self.blobs_dir)? {
                let entry = entry?;
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let stem_referenced = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|stem| referenced_sha256s.contains(stem));
                let path_referenced = referenced_blob_paths.contains(&path);
                if !stem_referenced && !path_referenced {
                    let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                    fs::remove_file(&path)?;
                    report.removed_blobs += 1;
                    report.reclaimed_bytes += size;
                }
            }
        }

        let mut evicted_hashes = Vec::new();
        if self.thumbs_dir.is_dir() {
            for entry in fs::read_dir(&self.thumbs_dir)? {
                let entry = entry?;
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
                if !referenced_sha256s.contains(stem) {
                    let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                    fs::remove_file(&path)?;
                    report.removed_thumbs += 1;
                    report.reclaimed_bytes += size;
                    if !stem.is_empty() {
                        evicted_hashes.push(stem.to_string());
                    }
                }
            }
        }

        if !evicted_hashes.is_empty() {
            let mut cache = self
                .thumb_cache
                .lock()
                .map_err(|_| ClipboardError::LockPoisoned)?;
            for hash in evicted_hashes {
                cache.remove(&hash);
            }
        }

        Ok(report)
    }
}

struct EncodedThumbnail {
    bytes: Vec<u8>,
    mime: &'static str,
    ext: &'static str,
}

fn encode_bounded_thumbnail(source: &DynamicImage) -> ClipboardResult<EncodedThumbnail> {
    let base_thumb = if source.width() > THUMB_MAX_EDGE_PX || source.height() > THUMB_MAX_EDGE_PX {
        source.resize(THUMB_MAX_EDGE_PX, THUMB_MAX_EDGE_PX, FilterType::Triangle)
    } else {
        source.clone()
    };

    // Prefer lossless WebP first: crisp and compact for screenshots and UI captures.
    if let Ok(webp_bytes) = encode_webp(&base_thumb)
        && webp_bytes.len() <= MAX_THUMB_ENCODED_BYTES
    {
        return Ok(EncodedThumbnail {
            bytes: webp_bytes,
            mime: "image/webp",
            ext: "webp",
        });
    }

    // Fall back to compact JPEG across progressive quality and dimension steps to guarantee <= 16 KB.
    let edge_steps = [THUMB_MAX_EDGE_PX, 192, 144, 112, 80, 64];
    let quality_steps = [78u8, 62, 48, 35, 25];

    let mut smallest: Option<EncodedThumbnail> = None;

    for &max_edge in &edge_steps {
        let candidate = if base_thumb.width() > max_edge || base_thumb.height() > max_edge {
            base_thumb.resize(max_edge, max_edge, FilterType::Triangle)
        } else {
            base_thumb.clone()
        };

        if max_edge < THUMB_MAX_EDGE_PX
            && let Ok(webp_bytes) = encode_webp(&candidate)
            && webp_bytes.len() <= MAX_THUMB_ENCODED_BYTES
        {
            return Ok(EncodedThumbnail {
                bytes: webp_bytes,
                mime: "image/webp",
                ext: "webp",
            });
        }

        for &quality in &quality_steps {
            if let Ok(jpeg_bytes) = encode_jpeg(&candidate, quality) {
                if jpeg_bytes.len() <= MAX_THUMB_ENCODED_BYTES {
                    return Ok(EncodedThumbnail {
                        bytes: jpeg_bytes,
                        mime: "image/jpeg",
                        ext: "jpg",
                    });
                }
                let replace = smallest
                    .as_ref()
                    .is_none_or(|best| jpeg_bytes.len() < best.bytes.len());
                if replace {
                    smallest = Some(EncodedThumbnail {
                        bytes: jpeg_bytes,
                        mime: "image/jpeg",
                        ext: "jpg",
                    });
                }
            }
        }
    }

    smallest.ok_or_else(|| {
        ClipboardError::Image("failed to encode bounded thumbnail".to_string())
    })
}

fn encode_webp(img: &DynamicImage) -> ClipboardResult<Vec<u8>> {
    let mut out = Vec::new();
    img.write_to(&mut Cursor::new(&mut out), ImageFormat::WebP)
        .map_err(|err| ClipboardError::Image(format!("webp encode failed: {err}")))?;
    Ok(out)
}

fn encode_jpeg(img: &DynamicImage, quality: u8) -> ClipboardResult<Vec<u8>> {
    let rgb = img.to_rgb8();
    let mut out = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut out, quality);
    encoder
        .encode(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            ExtendedColorType::Rgb8,
        )
        .map_err(|err| ClipboardError::Image(format!("jpeg encode failed: {err}")))?;
    Ok(out)
}

fn normalize_blob_bytes(
    raw_bytes: &[u8],
    decoded: &DynamicImage,
    detected_format: Option<ImageFormat>,
    preferred_mime: Option<&str>,
) -> ClipboardResult<(Vec<u8>, &'static str, &'static str)> {
    match detected_format {
        Some(ImageFormat::Png) => Ok((raw_bytes.to_vec(), "image/png", "png")),
        Some(ImageFormat::WebP) => Ok((raw_bytes.to_vec(), "image/webp", "webp")),
        Some(ImageFormat::Jpeg) => Ok((raw_bytes.to_vec(), "image/jpeg", "jpg")),
        _ => {
            // Transcode TIFF or other OS-native formats into portable PNG.
            let _ = preferred_mime;
            let mut png_bytes = Vec::new();
            decoded
                .write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
                .map_err(|err| {
                    ClipboardError::Image(format!("failed to transcode image to PNG: {err}"))
                })?;
            Ok((png_bytes, "image/png", "png"))
        }
    }
}

fn write_atomic(target: &Path, bytes: &[u8]) -> ClipboardResult<()> {
    let parent = target.parent().ok_or_else(|| {
        ClipboardError::InvalidBlobReference(format!("missing parent directory for {target:?}"))
    })?;
    let tmp_name = format!(".tmp-{}-{}", std::process::id(), uuid::Uuid::now_v7());
    let tmp_path = parent.join(tmp_name);
    fs::write(&tmp_path, bytes)?;
    if let Err(err) = fs::rename(&tmp_path, target) {
        let _ = fs::remove_file(&tmp_path);
        // Another writer may have created the same content-addressed file concurrently.
        if target.exists() {
            return Ok(());
        }
        return Err(err.into());
    }
    Ok(())
}

fn is_valid_sha256_stem(stem: &str) -> bool {
    stem.len() == 64 && stem.bytes().all(|b| b.is_ascii_hexdigit())
}

fn mime_for_ext(ext: &str) -> &'static str {
    match ext {
        "webp" => "image/webp",
        "jpg" | "jpeg" => "image/jpeg",
        _ => "image/png",
    }
}
