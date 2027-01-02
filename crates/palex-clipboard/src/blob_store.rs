//! Content-addressed disk blob storage and bounded fast thumbnail generation.
//!
//! Never retains uncompressed RGBA bitmaps or duplicate in-RAM thumbnail caches:
//! decoded image buffers are dropped immediately after writing the canonical blob
//! and compact disk thumbnail (`<= 256px`, `<= 16 KiB`), which the desktop UI serves
//! directly via Tauri's `asset://` protocol.

use std::collections::HashSet;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ExtendedColorType, ImageFormat, RgbImage};
use palex_protocol::{MAX_BLOB_BYTES, MAX_INLINE_THUMB_BYTES};
use sha2::{Digest, Sha256};

use crate::error::{ClipboardError, ClipboardResult};

/// Maximum longest-edge dimension (pixels) for generated clipboard image thumbnails.
pub const THUMB_MAX_EDGE_PX: u32 = 256;

/// Maximum encoded thumbnail payload size kept inline for protocol and UI previews.
/// Set to `MAX_INLINE_THUMB_BYTES - 4` (16,380 bytes, divisible by 3) so base64
/// encoding never pushes `(b64.len() * 3) / 4` above `MAX_INLINE_THUMB_BYTES`.
pub const MAX_THUMB_ENCODED_BYTES: usize = MAX_INLINE_THUMB_BYTES - 4;

/// Upper safety cap for raw uncompressed OS clipboard formats (TIFF / BMP) accepted
/// before single-pass PNG transcoding enforces `max_blob_bytes` on the canonical output.
const MAX_RAW_UNCOMPRESSED_IMAGE_BYTES: u64 = 64 * 1024 * 1024;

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
/// Borrows RGBA8 pixels directly with zero copy when already in `ImageRgba8` layout, and
/// streams `ImageRgb8` through a tiny stack chunk buffer to avoid full-image heap clones.
pub fn compute_decoded_image_pixel_digest(decoded: &DynamicImage) -> String {
    let mut hasher = Sha256::new();
    let width = decoded.width();
    let height = decoded.height();
    hasher.update(width.to_be_bytes());
    hasher.update(height.to_be_bytes());

    match decoded {
        DynamicImage::ImageRgba8(rgba) => {
            hasher.update(rgba.as_raw());
        }
        DynamicImage::ImageRgb8(rgb) => {
            // Expand RGB8 -> RGBA8 (alpha = 255) in a 16 KiB stack buffer with zero heap allocation.
            let mut chunk_buf = [255u8; 4096 * 4];
            let raw = rgb.as_raw();
            for rgb_block in raw.chunks(4096 * 3) {
                let px_count = rgb_block.len() / 3;
                for i in 0..px_count {
                    let s = i * 3;
                    let d = i * 4;
                    chunk_buf[d] = rgb_block[s];
                    chunk_buf[d + 1] = rgb_block[s + 1];
                    chunk_buf[d + 2] = rgb_block[s + 2];
                    chunk_buf[d + 3] = 255;
                }
                hasher.update(&chunk_buf[..px_count * 4]);
            }
        }
        _ => {
            let rgba = decoded.to_rgba8();
            hasher.update(rgba.as_raw());
        }
    }

    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    format!("px:{width}x{height}:{hex}")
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

/// Encoded thumbnail payload loaded from disk via [`BlobStore::read_thumbnail`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedThumbnail {
    pub bytes: Arc<[u8]>,
    pub mime: String,
}

/// Content-addressed disk store for full image blobs and bounded thumbnails.
pub struct BlobStore {
    data_dir: PathBuf,
    blobs_dir: PathBuf,
    thumbs_dir: PathBuf,
    max_blob_bytes: u64,
}

impl BlobStore {
    /// Opens or creates a blob store under `<data_dir>/blobs` and `<data_dir>/thumbs`
    /// with default cap (`MAX_BLOB_BYTES` = 20 MB).
    pub fn open(data_dir: impl AsRef<Path>) -> ClipboardResult<Self> {
        Self::with_limits(data_dir, MAX_BLOB_BYTES)
    }

    /// Opens or creates a blob store with a custom maximum blob byte limit.
    pub fn with_limits(data_dir: impl AsRef<Path>, max_blob_bytes: u64) -> ClipboardResult<Self> {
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

    /// Validates, decodes ONCE, stores, and thumbnails an image payload on disk.
    ///
    /// Accepts compressed formats (PNG/WebP/JPEG) as well as raw OS clipboard TIFF/BMP
    /// buffers, transcoding raw OS formats directly into canonical PNG and generating the
    /// bounded thumbnail from the same decoded image with zero double decode/encode.
    pub fn store_image_bytes(
        &self,
        raw_bytes: &[u8],
        preferred_mime: Option<&str>,
    ) -> ClipboardResult<StoredImageAsset> {
        let raw_len = raw_bytes.len() as u64;
        if raw_len == 0 {
            return Err(ClipboardError::Image("empty image payload".to_string()));
        }

        let detected_format = image::guess_format(raw_bytes).ok();
        let is_uncompressed_os_format = matches!(
            detected_format,
            Some(ImageFormat::Tiff | ImageFormat::Bmp)
        ) || matches!(preferred_mime, Some("image/tiff" | "image/bmp"));

        let pre_decode_limit = if is_uncompressed_os_format && self.max_blob_bytes >= 1024 * 1024 {
            self.max_blob_bytes.max(MAX_RAW_UNCOMPRESSED_IMAGE_BYTES)
        } else {
            self.max_blob_bytes
        };
        if raw_len > pre_decode_limit {
            return Err(ClipboardError::BlobTooLarge {
                actual: raw_len,
                limit: pre_decode_limit,
            });
        }

        let decoded = match detected_format {
            Some(fmt) => image::load_from_memory_with_format(raw_bytes, fmt),
            None => image::load_from_memory(raw_bytes),
        }
        .map_err(|err| ClipboardError::Image(format!("failed to decode image: {err}")))?;

        self.store_decoded_image(&decoded, Some((raw_bytes, detected_format)), preferred_mime)
    }

    /// Persists an already-decoded [`DynamicImage`] to disk and generates its bounded thumbnail
    /// without re-decoding the image buffer.
    pub fn store_decoded_image(
        &self,
        decoded: &DynamicImage,
        original_encoded: Option<(&[u8], Option<ImageFormat>)>,
        preferred_mime: Option<&str>,
    ) -> ClipboardResult<StoredImageAsset> {
        let width = decoded.width();
        let height = decoded.height();
        let pixel_digest = compute_decoded_image_pixel_digest(decoded);

        let (canonical_bytes, mime, ext) =
            normalize_blob_bytes(original_encoded, decoded, preferred_mime)?;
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

        let encoded_thumb = encode_bounded_thumbnail(decoded)?;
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

    /// Materializes a replicated remote thumbnail (raw base64 or `data:...;base64,...`)
    /// onto disk under `thumbs/<sha256>.<ext>` so desktop UI queries serve it via Tauri's
    /// `asset://` protocol instead of inline Base64 JSON payloads.
    pub fn store_remote_thumbnail(
        &self,
        sha256: &str,
        raw_or_data_url: &str,
    ) -> ClipboardResult<Option<PathBuf>> {
        if !is_valid_sha256_stem(sha256) {
            return Ok(None);
        }
        if let Some(existing) = self.resolve_thumbnail_path(sha256) {
            return Ok(Some(existing));
        }

        let raw_b64 = match raw_or_data_url.find(";base64,") {
            Some(idx) => &raw_or_data_url[idx + 8..],
            None => raw_or_data_url,
        }
        .trim();
        if raw_b64.is_empty() {
            return Ok(None);
        }

        let Ok(bytes) = BASE64_STANDARD.decode(raw_b64) else {
            return Ok(None);
        };
        if bytes.is_empty() || bytes.len() > MAX_INLINE_THUMB_BYTES {
            return Ok(None);
        }

        let ext = detect_thumb_ext_from_bytes(&bytes);
        let thumb_path = self.thumbs_dir.join(format!("{sha256}.{ext}"));
        if !thumb_path.exists() {
            write_atomic(&thumb_path, &bytes)?;
        }
        Ok(Some(thumb_path))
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
        encode_canonical_png(&decoded)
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

    /// Loads an encoded thumbnail by SHA-256 directly from disk.
    pub fn read_thumbnail(&self, sha256: &str) -> ClipboardResult<Option<CachedThumbnail>> {
        if !is_valid_sha256_stem(sha256) {
            return Err(ClipboardError::InvalidBlobReference(sha256.to_string()));
        }

        for ext in KNOWN_THUMB_EXTS {
            let candidate = self.thumbs_dir.join(format!("{sha256}.{ext}"));
            if candidate.is_file() {
                let bytes = fs::read(&candidate)?;
                let mime = mime_for_ext(ext).to_string();
                return Ok(Some(CachedThumbnail {
                    bytes: Arc::from(bytes.into_boxed_slice()),
                    mime,
                }));
            }
        }

        Ok(None)
    }

    /// Deletes a specific blob path and its matching on-disk thumbnail(s).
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
                }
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
    // Fast area-averaging downscale to <= 256px longest edge in one pass.
    let base_thumb = if source.width() > THUMB_MAX_EDGE_PX || source.height() > THUMB_MAX_EDGE_PX {
        source.thumbnail(THUMB_MAX_EDGE_PX, THUMB_MAX_EDGE_PX)
    } else {
        source.clone()
    };

    // Preserve transparency via lossless WebP only when the thumbnail actually contains
    // non-opaque pixels; opaque images skip slow lossless WebP and go straight to fast JPEG.
    if has_non_opaque_alpha(&base_thumb)
        && let Ok(webp_bytes) = encode_webp(&base_thumb)
        && webp_bytes.len() <= MAX_THUMB_ENCODED_BYTES
    {
        return Ok(EncodedThumbnail {
            bytes: webp_bytes,
            mime: "image/webp",
            ext: "webp",
        });
    }

    // Pass 1: single RGB conversion + JPEG q=76 at full thumbnail size (hits <= 16 KiB on >98% of images).
    let base_rgb = base_thumb.to_rgb8();
    let first = encode_jpeg_rgb(&base_rgb, 76)?;
    if first.len() <= MAX_THUMB_ENCODED_BYTES {
        return Ok(EncodedThumbnail {
            bytes: first,
            mime: "image/jpeg",
            ext: "jpg",
        });
    }

    // Pass 2 (deterministic): if within 2x budget, drop quality at same edge; otherwise downscale once.
    if first.len() <= MAX_THUMB_ENCODED_BYTES * 2 {
        let q = ((76u64 * (MAX_THUMB_ENCODED_BYTES as u64)) / (first.len() as u64))
            .clamp(38, 60) as u8;
        let second = encode_jpeg_rgb(&base_rgb, q)?;
        if second.len() <= MAX_THUMB_ENCODED_BYTES {
            return Ok(EncodedThumbnail {
                bytes: second,
                mime: "image/jpeg",
                ext: "jpg",
            });
        }
    }

    // Pass 3 (high-entropy noisy images): compute scaled target edge directly from byte ratio.
    let area_ratio = (MAX_THUMB_ENCODED_BYTES as f64 / first.len() as f64).clamp(0.08, 0.85);
    let edge_scale = area_ratio.sqrt();
    let scaled_edge = ((f64::from(base_rgb.width().max(base_rgb.height())) * edge_scale).round()
        as u32)
        .clamp(96, 192);
    let scaled = resize_rgb(&base_rgb, scaled_edge);
    let third = encode_jpeg_rgb(&scaled, 55)?;
    if third.len() <= MAX_THUMB_ENCODED_BYTES {
        return Ok(EncodedThumbnail {
            bytes: third,
            mime: "image/jpeg",
            ext: "jpg",
        });
    }

    // Final guaranteed fallback for adversarial random-noise images.
    let tiny = resize_rgb(&base_rgb, 80);
    let fallback = encode_jpeg_rgb(&tiny, 35)?;
    Ok(EncodedThumbnail {
        bytes: fallback,
        mime: "image/jpeg",
        ext: "jpg",
    })
}

fn has_non_opaque_alpha(img: &DynamicImage) -> bool {
    match img {
        DynamicImage::ImageRgba8(rgba) => rgba.as_raw().as_chunks::<4>().0.iter().any(|px| px[3] < 255),
        DynamicImage::ImageLumaA8(la) => la.as_raw().as_chunks::<2>().0.iter().any(|px| px[1] < 255),
        DynamicImage::ImageRgba16(rgba) => rgba
            .as_raw()
            .as_chunks::<4>()
            .0
            .iter()
            .any(|px| px[3] < u16::MAX),
        DynamicImage::ImageLumaA16(la) => la
            .as_raw()
            .as_chunks::<2>()
            .0
            .iter()
            .any(|px| px[1] < u16::MAX),
        _ => false,
    }
}

fn resize_rgb(src: &RgbImage, max_edge: u32) -> RgbImage {
    let (w, h) = src.dimensions();
    if w <= max_edge && h <= max_edge {
        return src.clone();
    }
    let scale = f64::from(max_edge) / f64::from(w.max(h));
    let new_w = ((f64::from(w) * scale).round() as u32).clamp(1, max_edge);
    let new_h = ((f64::from(h) * scale).round() as u32).clamp(1, max_edge);
    image::imageops::resize(src, new_w, new_h, FilterType::Triangle)
}

fn encode_webp(img: &DynamicImage) -> ClipboardResult<Vec<u8>> {
    let mut out = Vec::new();
    img.write_to(&mut Cursor::new(&mut out), ImageFormat::WebP)
        .map_err(|err| ClipboardError::Image(format!("webp encode failed: {err}")))?;
    Ok(out)
}

fn encode_jpeg_rgb(rgb: &RgbImage, quality: u8) -> ClipboardResult<Vec<u8>> {
    let mut out = Vec::with_capacity(8192);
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

fn encode_canonical_png(decoded: &DynamicImage) -> ClipboardResult<Vec<u8>> {
    let mut png_bytes = Vec::with_capacity(64 * 1024);
    decoded
        .write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
        .map_err(|err| ClipboardError::Image(format!("failed to encode PNG: {err}")))?;
    Ok(png_bytes)
}

fn normalize_blob_bytes(
    original_encoded: Option<(&[u8], Option<ImageFormat>)>,
    decoded: &DynamicImage,
    preferred_mime: Option<&str>,
) -> ClipboardResult<(Vec<u8>, &'static str, &'static str)> {
    if let Some((raw_bytes, detected_format)) = original_encoded {
        match detected_format {
            Some(ImageFormat::Png) => return Ok((raw_bytes.to_vec(), "image/png", "png")),
            Some(ImageFormat::WebP) => return Ok((raw_bytes.to_vec(), "image/webp", "webp")),
            Some(ImageFormat::Jpeg) => return Ok((raw_bytes.to_vec(), "image/jpeg", "jpg")),
            _ => {}
        }
    }
    // Transcode TIFF, BMP, or other OS-native formats into canonical portable PNG.
    let _ = preferred_mime;
    let png_bytes = encode_canonical_png(decoded)?;
    Ok((png_bytes, "image/png", "png"))
}

fn detect_thumb_ext_from_bytes(bytes: &[u8]) -> &'static str {
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "webp"
    } else if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        "jpg"
    } else if bytes.len() >= 8 && &bytes[0..8] == b"\x89PNG\r\n\x1a\n" {
        "png"
    } else {
        "webp"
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
