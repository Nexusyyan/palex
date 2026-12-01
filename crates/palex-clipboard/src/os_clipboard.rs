//! Cross-platform OS clipboard backend abstraction with native macOS and Win32 implementations.

use std::io::Cursor;
use std::sync::{Arc, Mutex};

use image::ImageFormat;
use palex_protocol::DevicePlatform;

use crate::error::{ClipboardError, ClipboardResult};
use crate::privacy::{ClipboardSourceTrust, is_concealed_marker};

/// Clipboard payload extracted from the OS clipboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardPayload {
    Text(String),
    Image { bytes: Vec<u8>, mime: String },
}

/// Point-in-time snapshot of the system clipboard and active source application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardSnapshot {
    pub change_token: u64,
    pub markers: Vec<String>,
    pub source_app: Option<String>,
    pub source_bundle_id: Option<String>,
    pub source_trust: ClipboardSourceTrust,
    pub payload: Option<ClipboardPayload>,
}

/// Abstract OS clipboard interface enabling deterministic unit testing with mock backends.
pub trait ClipboardBackend: Send + Sync {
    /// Returns a fast O(1) monotonic change token (for example macOS `changeCount`).
    fn change_token(&self) -> ClipboardResult<u64>;

    /// Reads clipboard markers, source app identity, and payload if permitted.
    ///
    /// Native implementations MUST inspect OS concealed markers BEFORE reading clipboard data.
    fn read_snapshot(&self) -> ClipboardResult<Option<ClipboardSnapshot>>;

    /// Replaces the OS clipboard contents with UTF-8 plain text.
    fn write_text(&self, text: &str) -> ClipboardResult<()>;

    /// Replaces the OS clipboard contents with a PNG image payload.
    fn write_image_png(&self, png_bytes: &[u8]) -> ClipboardResult<()>;
}

/// Returns the [`DevicePlatform`] corresponding to the current compilation target.
pub fn current_platform() -> DevicePlatform {
    #[cfg(target_os = "macos")]
    {
        DevicePlatform::Macos
    }
    #[cfg(target_os = "windows")]
    {
        DevicePlatform::Windows
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        DevicePlatform::Linux
    }
}

/// Constructs the default OS clipboard backend for the active platform.
pub fn default_backend() -> Arc<dyn ClipboardBackend> {
    #[cfg(target_os = "macos")]
    {
        Arc::new(MacOsClipboardBackend::new())
    }
    #[cfg(target_os = "windows")]
    {
        Arc::new(WindowsClipboardBackend::new())
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        Arc::new(StubClipboardBackend::new())
    }
}

/// Upper safety cap for temporary raw Win32 DIB decoding before PNG transcoding (64 MiB).
pub const MAX_RAW_DIB_BYTES: usize = 64 * 1024 * 1024;

/// Maximum pixel edge (width or height) accepted when decoding Win32 clipboard DIB images.
pub const MAX_DIB_EDGE_PX: u32 = 16_384;

/// Upper safety cap for Win32 `CF_UNICODETEXT` clipboard reads (4 MiB).
pub const MAX_WIN32_TEXT_BYTES: usize = 4 * 1024 * 1024;

const BITMAPFILEHEADER_SIZE: usize = 14;
const BITMAPINFOHEADER_MIN_SIZE: u32 = 40;
const BITMAPV5HEADER_SIZE: u32 = 124;
const BI_BITFIELDS: u32 = 3;

/// Encodes UTF-8 text into a NUL-terminated UTF-16 buffer for Win32 `CF_UNICODETEXT` and W-APIs.
pub fn encode_utf16_nul_terminated(text: &str) -> Vec<u16> {
    let mut out: Vec<u16> = text.encode_utf16().collect();
    out.push(0);
    out
}

/// Decodes a NUL-terminated UTF-16 slice (such as Win32 `CF_UNICODETEXT`) into UTF-8.
///
/// Stops at the first `0u16` terminator if present, preserves `\r\n`, and replaces
/// unpaired UTF-16 surrogates with U+FFFD via lossy decoding.
pub fn decode_utf16_nul_terminated(slice: &[u16]) -> String {
    let len = slice.iter().position(|&unit| unit == 0).unwrap_or(slice.len());
    String::from_utf16_lossy(&slice[..len])
}

/// Converts raw Win32 `CF_DIB` or `CF_DIBV5` bytes (without `BITMAPFILEHEADER`) into PNG bytes.
///
/// Validates the minimum 40-byte `BITMAPINFOHEADER`, enforces dimension and byte caps before
/// decoding, computes `bfOffBits` cleanly (including color tables and optional `BI_BITFIELDS`
/// masks), prepends a 14-byte `BITMAPFILEHEADER`, decodes as BMP, and encodes to PNG.
pub fn dib_bytes_to_png(dib: &[u8]) -> ClipboardResult<Vec<u8>> {
    if dib.len() > MAX_RAW_DIB_BYTES {
        return Err(ClipboardError::BlobTooLarge {
            actual: dib.len() as u64,
            limit: MAX_RAW_DIB_BYTES as u64,
        });
    }
    if dib.len() < BITMAPINFOHEADER_MIN_SIZE as usize {
        return Err(ClipboardError::Image(format!(
            "DIB payload too short ({} bytes < 40-byte BITMAPINFOHEADER)",
            dib.len()
        )));
    }

    let bi_size = u32::from_le_bytes([dib[0], dib[1], dib[2], dib[3]]);
    if bi_size < BITMAPINFOHEADER_MIN_SIZE {
        return Err(ClipboardError::Image(format!(
            "unsupported DIB header size {bi_size} (minimum 40)"
        )));
    }
    if (bi_size as usize) > dib.len() {
        return Err(ClipboardError::Image(format!(
            "DIB header size ({bi_size}) exceeds payload size ({})",
            dib.len()
        )));
    }

    let raw_width = i32::from_le_bytes([dib[4], dib[5], dib[6], dib[7]]);
    let raw_height = i32::from_le_bytes([dib[8], dib[9], dib[10], dib[11]]);
    if raw_width <= 0 || raw_height == 0 || raw_height == i32::MIN {
        return Err(ClipboardError::Image(format!(
            "invalid DIB dimensions ({raw_width}x{raw_height})"
        )));
    }
    let width = raw_width as u32;
    let height = raw_height.unsigned_abs();
    if width > MAX_DIB_EDGE_PX || height > MAX_DIB_EDGE_PX {
        return Err(ClipboardError::Image(format!(
            "DIB dimensions {width}x{height} exceed {MAX_DIB_EDGE_PX}px edge limit"
        )));
    }

    // Guard against compressed/paletted BMP decompression bombs before allocating pixel buffers.
    let decoded_rgba_bytes = u64::from(width)
        .saturating_mul(u64::from(height))
        .saturating_mul(4);
    if decoded_rgba_bytes > MAX_RAW_DIB_BYTES as u64 {
        return Err(ClipboardError::BlobTooLarge {
            actual: decoded_rgba_bytes,
            limit: MAX_RAW_DIB_BYTES as u64,
        });
    }

    let bi_planes = u16::from_le_bytes([dib[12], dib[13]]);
    if bi_planes != 1 {
        return Err(ClipboardError::Image(format!(
            "invalid DIB color plane count ({bi_planes}, expected 1)"
        )));
    }

    let bi_bit_count = u16::from_le_bytes([dib[14], dib[15]]);
    if !matches!(bi_bit_count, 1 | 2 | 4 | 8 | 16 | 24 | 32) {
        return Err(ClipboardError::Image(format!(
            "unsupported DIB bit depth ({bi_bit_count})"
        )));
    }

    let bi_compression = u32::from_le_bytes([dib[16], dib[17], dib[18], dib[19]]);
    let bi_clr_used = u32::from_le_bytes([dib[32], dib[33], dib[34], dib[35]]);

    let color_table_entries: u64 = if bi_clr_used > 0 {
        if bi_bit_count <= 8 {
            let max_entries = 1u64 << u32::from(bi_bit_count);
            if u64::from(bi_clr_used) > max_entries {
                return Err(ClipboardError::Image(format!(
                    "DIB biClrUsed ({bi_clr_used}) exceeds palette limit ({max_entries})"
                )));
            }
        }
        u64::from(bi_clr_used)
    } else if bi_bit_count <= 8 {
        1u64 << u32::from(bi_bit_count)
    } else {
        0
    };

    let color_table_bytes = color_table_entries
        .checked_mul(4)
        .ok_or_else(|| ClipboardError::Image("DIB color table size overflow".to_string()))?;

    let bitfields_mask_bytes: u64 =
        if bi_size == BITMAPINFOHEADER_MIN_SIZE && bi_compression == BI_BITFIELDS {
            12
        } else if bi_size == BITMAPV5HEADER_SIZE
            && bi_compression == BI_BITFIELDS
            && color_table_entries == 0
        {
            // Windows GDI clipboard synthesis sometimes appends 12 duplicate RGB mask bytes
            // immediately after BITMAPV5HEADER when bV5Compression == BI_BITFIELDS.
            let row_stride = (u64::from(width) * u64::from(bi_bit_count)).div_ceil(32) * 4;
            let expected_pixels = row_stride.saturating_mul(u64::from(height));
            let header_len = bi_size as usize;
            if dib.len() as u64 == u64::from(bi_size) + 12 + expected_pixels
                && dib.len() >= header_len + 12
                && dib[header_len..header_len + 12] == dib[40..52]
            {
                12
            } else {
                0
            }
        } else {
            0
        };

    let bf_size_u64 = (BITMAPFILEHEADER_SIZE as u64)
        .checked_add(dib.len() as u64)
        .ok_or_else(|| ClipboardError::Image("BMP file size overflow".to_string()))?;
    let bf_size = u32::try_from(bf_size_u64)
        .map_err(|_| ClipboardError::Image("BMP file size exceeds u32::MAX".to_string()))?;

    let bf_off_bits_u64 = (BITMAPFILEHEADER_SIZE as u64)
        .checked_add(u64::from(bi_size))
        .and_then(|v| v.checked_add(bitfields_mask_bytes))
        .and_then(|v| v.checked_add(color_table_bytes))
        .ok_or_else(|| ClipboardError::Image("BMP pixel offset overflow".to_string()))?;
    if bf_off_bits_u64 > bf_size_u64 {
        return Err(ClipboardError::Image(format!(
            "DIB pixel offset ({bf_off_bits_u64}) exceeds total BMP size ({bf_size_u64})"
        )));
    }
    let bf_off_bits = u32::try_from(bf_off_bits_u64)
        .map_err(|_| ClipboardError::Image("BMP pixel offset exceeds u32::MAX".to_string()))?;

    let mut bmp = Vec::with_capacity(BITMAPFILEHEADER_SIZE + dib.len());
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&bf_size.to_le_bytes());
    bmp.extend_from_slice(&0u16.to_le_bytes());
    bmp.extend_from_slice(&0u16.to_le_bytes());
    bmp.extend_from_slice(&bf_off_bits.to_le_bytes());
    bmp.extend_from_slice(dib);

    let decoded = image::load_from_memory_with_format(&bmp, ImageFormat::Bmp)
        .map_err(|err| ClipboardError::Image(format!("failed to decode Win32 DIB: {err}")))?;
    drop(bmp);

    let mut png_bytes = Vec::new();
    decoded
        .write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
        .map_err(|err| ClipboardError::Image(format!("failed to encode Win32 DIB as PNG: {err}")))?;
    drop(decoded);

    if png_bytes.len() as u64 > palex_protocol::MAX_BLOB_BYTES {
        return Err(ClipboardError::BlobTooLarge {
            actual: png_bytes.len() as u64,
            limit: palex_protocol::MAX_BLOB_BYTES,
        });
    }

    Ok(png_bytes)
}

/// Converts PNG bytes into raw Win32 `CF_DIB` bytes by encoding to BMP and stripping the
/// 14-byte `BITMAPFILEHEADER`.
pub fn png_bytes_to_dib(png: &[u8]) -> ClipboardResult<Vec<u8>> {
    if png.is_empty() {
        return Err(ClipboardError::Image("empty PNG payload".to_string()));
    }
    if png.len() as u64 > palex_protocol::MAX_BLOB_BYTES {
        return Err(ClipboardError::BlobTooLarge {
            actual: png.len() as u64,
            limit: palex_protocol::MAX_BLOB_BYTES,
        });
    }

    let decoded = image::load_from_memory_with_format(png, ImageFormat::Png)
        .map_err(|err| ClipboardError::Image(format!("failed to decode PNG for Win32 DIB: {err}")))?;
    let width = decoded.width();
    let height = decoded.height();
    if width == 0 || height == 0 || width > MAX_DIB_EDGE_PX || height > MAX_DIB_EDGE_PX {
        return Err(ClipboardError::Image(format!(
            "PNG dimensions {width}x{height} exceed {MAX_DIB_EDGE_PX}px DIB limit"
        )));
    }
    let decoded_rgba_bytes = u64::from(width)
        .saturating_mul(u64::from(height))
        .saturating_mul(4);
    if decoded_rgba_bytes > MAX_RAW_DIB_BYTES as u64 {
        return Err(ClipboardError::BlobTooLarge {
            actual: decoded_rgba_bytes,
            limit: MAX_RAW_DIB_BYTES as u64,
        });
    }

    let mut bmp = Vec::new();
    decoded
        .write_to(&mut Cursor::new(&mut bmp), ImageFormat::Bmp)
        .map_err(|err| ClipboardError::Image(format!("failed to encode PNG as Win32 BMP: {err}")))?;
    drop(decoded);

    if bmp.len() <= BITMAPFILEHEADER_SIZE || &bmp[..2] != b"BM" {
        return Err(ClipboardError::Image(
            "encoded BMP missing valid 14-byte BITMAPFILEHEADER".to_string(),
        ));
    }

    bmp.drain(..BITMAPFILEHEADER_SIZE);
    Ok(bmp)
}

/// Parses a little-endian Win32 `DWORD` (`u32`) flag from clipboard data such as
/// `CanIncludeInClipboardHistory` or `CanUploadToCloudClipboard`.
///
/// Accepts buffers of at least 4 bytes because Win32 `GlobalSize` may round allocations up.
/// Returns `None` if fewer than 4 bytes are available.
pub fn parse_win32_dword_flag(bytes: &[u8]) -> Option<u32> {
    let raw: [u8; 4] = bytes.get(..4)?.try_into().ok()?;
    Some(u32::from_le_bytes(raw))
}

/// Extracts `(exe_filename, exe_stem)` from a Windows executable path.
///
/// For example, `C:\Program Files\1Password\1Password.exe` yields
/// `(Some("1Password.exe"), Some("1Password"))`, allowing [`crate::PrivacyPolicy`] to match
/// both `"1Password"` and `"1Password.exe"` consistently across platforms.
pub fn extract_exe_names(full_path: &str) -> (Option<String>, Option<String>) {
    let trimmed = full_path.trim().trim_end_matches('\0').trim();
    if trimmed.is_empty() {
        return (None, None);
    }

    let file_name = trimmed.rsplit(['\\', '/']).next().unwrap_or("");
    if file_name.is_empty() {
        return (None, None);
    }

    let exe_name = file_name.to_string();
    let stem = if file_name.len() >= 4
        && file_name[file_name.len() - 4..].eq_ignore_ascii_case(".exe")
    {
        let prefix = &file_name[..file_name.len() - 4];
        if prefix.is_empty() {
            None
        } else {
            Some(prefix.to_string())
        }
    } else {
        Some(exe_name.clone())
    };

    (Some(exe_name), stem)
}

const MAX_DWORD_CLIPBOARD_BYTES: usize = 64;

const FMT_EXCLUDE_MONITOR: &str = "ExcludeClipboardContentFromMonitorProcessing";
const FMT_CAN_INCLUDE_HISTORY: &str = "CanIncludeInClipboardHistory";
const FMT_CAN_UPLOAD_CLOUD: &str = "CanUploadToCloudClipboard";
const FMT_PNG: &str = "PNG";

/// Logical Win32 clipboard format identifiers inspected by the Windows snapshot reader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Win32ClipboardFormat {
    ExcludeMonitor,
    CanIncludeHistory,
    CanUploadCloud,
    UnicodeText,
    Png,
    DibV5,
    Dib,
}

/// Low-level Win32 clipboard operations used by `WindowsClipboardBackend` and synthetic tests.
///
/// Source attribution is bound strictly to the clipboard owner window (`GetClipboardOwner`)
/// and change sequence number (`GetClipboardSequenceNumber`), never the transient foreground
/// window.
pub trait Win32ClipboardDriver: Send + Sync {
    type Lock<'a>
    where
        Self: 'a;

    fn sequence_number(&self) -> u64;
    fn acquire_lock(&self) -> ClipboardResult<Self::Lock<'_>>;
    fn clipboard_owner(&self, lock: &Self::Lock<'_>) -> usize;
    fn process_image_path_for_window(&self, hwnd: usize) -> Option<String>;
    fn is_format_available(&self, lock: &Self::Lock<'_>, format: Win32ClipboardFormat) -> bool;
    fn read_format_bytes(
        &self,
        lock: &Self::Lock<'_>,
        format: Win32ClipboardFormat,
        max_bytes: usize,
    ) -> ClipboardResult<Option<Vec<u8>>>;
    fn write_text(&self, text: &str) -> ClipboardResult<()>;
    fn write_image_png(&self, png_bytes: &[u8]) -> ClipboardResult<()>;
}

/// Adapter exposing any [`Win32ClipboardDriver`] as a [`ClipboardBackend`].
#[derive(Debug)]
pub struct Win32DriverBackend<D> {
    driver: D,
}

impl<D: Win32ClipboardDriver> Win32DriverBackend<D> {
    pub fn new(driver: D) -> Self {
        Self { driver }
    }

    pub fn driver(&self) -> &D {
        &self.driver
    }
}

impl<D: Win32ClipboardDriver> ClipboardBackend for Win32DriverBackend<D> {
    fn change_token(&self) -> ClipboardResult<u64> {
        Ok(self.driver.sequence_number())
    }

    fn read_snapshot(&self) -> ClipboardResult<Option<ClipboardSnapshot>> {
        read_windows_snapshot_with(&self.driver)
    }

    fn write_text(&self, text: &str) -> ClipboardResult<()> {
        self.driver.write_text(text)
    }

    fn write_image_png(&self, png_bytes: &[u8]) -> ClipboardResult<()> {
        self.driver.write_image_png(png_bytes)
    }
}

fn read_driver_dword<D: Win32ClipboardDriver>(
    driver: &D,
    lock: &D::Lock<'_>,
    format: Win32ClipboardFormat,
) -> Option<u32> {
    let bytes = driver
        .read_format_bytes(lock, format, MAX_DWORD_CLIPBOARD_BYTES)
        .ok()??;
    parse_win32_dword_flag(&bytes)
}

fn resolve_owner_app_info<D: Win32ClipboardDriver>(
    driver: &D,
    owner_hwnd: usize,
) -> (Option<String>, Option<String>) {
    if owner_hwnd == 0 {
        return (None, None);
    }
    let Some(full_path) = driver.process_image_path_for_window(owner_hwnd) else {
        return (None, None);
    };
    let (exe_name, app_stem) = extract_exe_names(&full_path);
    (app_stem.or_else(|| exe_name.clone()), exe_name)
}

fn verify_owner_attribution<D: Win32ClipboardDriver>(
    driver: &D,
    lock: &D::Lock<'_>,
    seq_before: u64,
    owner_before: usize,
    resolved: &(Option<String>, Option<String>),
) -> (Option<String>, Option<String>, ClipboardSourceTrust) {
    let seq_after = driver.sequence_number();
    let owner_after = driver.clipboard_owner(lock);
    let verified = seq_before != 0
        && seq_after == seq_before
        && owner_before != 0
        && owner_after == owner_before
        && (resolved.0.is_some() || resolved.1.is_some());
    if verified {
        (
            resolved.0.clone(),
            resolved.1.clone(),
            ClipboardSourceTrust::Verified,
        )
    } else {
        (None, None, ClipboardSourceTrust::Unverified)
    }
}

/// Reads a Windows clipboard snapshot using `driver`, binding source attribution strictly to
/// the clipboard owner HWND and sequence number verified before and after reading data.
pub fn read_windows_snapshot_with<D: Win32ClipboardDriver>(
    driver: &D,
) -> ClipboardResult<Option<ClipboardSnapshot>> {
    let lock = driver.acquire_lock()?;
    let change_token = driver.sequence_number();
    let owner_hwnd = driver.clipboard_owner(&lock);
    let resolved_owner = resolve_owner_app_info(driver, owner_hwnd);

    // Privacy marker pre-check BEFORE reading text or image payloads.
    let mut markers = Vec::new();
    if driver.is_format_available(&lock, Win32ClipboardFormat::ExcludeMonitor) {
        markers.push(FMT_EXCLUDE_MONITOR.to_string());
    }
    if driver.is_format_available(&lock, Win32ClipboardFormat::CanIncludeHistory)
        && matches!(
            read_driver_dword(driver, &lock, Win32ClipboardFormat::CanIncludeHistory),
            None | Some(0)
        )
    {
        markers.push(FMT_CAN_INCLUDE_HISTORY.to_string());
    }
    if driver.is_format_available(&lock, Win32ClipboardFormat::CanUploadCloud)
        && read_driver_dword(driver, &lock, Win32ClipboardFormat::CanUploadCloud) == Some(0)
    {
        markers.push(FMT_CAN_UPLOAD_CLOUD.to_string());
    }

    if markers.iter().any(|marker| is_concealed_marker(marker)) {
        let (source_app, source_bundle_id, source_trust) =
            verify_owner_attribution(driver, &lock, change_token, owner_hwnd, &resolved_owner);
        return Ok(Some(ClipboardSnapshot {
            change_token,
            markers,
            source_app,
            source_bundle_id,
            source_trust,
            payload: None,
        }));
    }

    if driver.is_format_available(&lock, Win32ClipboardFormat::UnicodeText) {
        markers.push("CF_UNICODETEXT".to_string());
        if let Some(raw_bytes) =
            driver.read_format_bytes(&lock, Win32ClipboardFormat::UnicodeText, MAX_WIN32_TEXT_BYTES)?
        {
            let (source_app, source_bundle_id, source_trust) =
                verify_owner_attribution(driver, &lock, change_token, owner_hwnd, &resolved_owner);
            drop(lock);
            let (pairs, _remainder) = raw_bytes.as_chunks::<2>();
            let utf16: Vec<u16> = pairs.iter().copied().map(u16::from_le_bytes).collect();
            let text = decode_utf16_nul_terminated(&utf16);
            if !text.is_empty() {
                return Ok(Some(ClipboardSnapshot {
                    change_token,
                    markers,
                    source_app,
                    source_bundle_id,
                    source_trust,
                    payload: Some(ClipboardPayload::Text(text)),
                }));
            }
            return Ok(Some(ClipboardSnapshot {
                change_token,
                markers,
                source_app,
                source_bundle_id,
                source_trust,
                payload: None,
            }));
        }
    }

    if driver.is_format_available(&lock, Win32ClipboardFormat::Png) {
        markers.push(FMT_PNG.to_string());
        let max_png_bytes = usize::try_from(palex_protocol::MAX_BLOB_BYTES).unwrap_or(usize::MAX);
        if let Some(png_bytes) =
            driver.read_format_bytes(&lock, Win32ClipboardFormat::Png, max_png_bytes)?
            && !png_bytes.is_empty()
        {
            let (source_app, source_bundle_id, source_trust) =
                verify_owner_attribution(driver, &lock, change_token, owner_hwnd, &resolved_owner);
            return Ok(Some(ClipboardSnapshot {
                change_token,
                markers,
                source_app,
                source_bundle_id,
                source_trust,
                payload: Some(ClipboardPayload::Image {
                    bytes: png_bytes,
                    mime: "image/png".to_string(),
                }),
            }));
        }
    }

    let has_dibv5 = driver.is_format_available(&lock, Win32ClipboardFormat::DibV5);
    let has_dib = driver.is_format_available(&lock, Win32ClipboardFormat::Dib);

    if has_dibv5 {
        markers.push("CF_DIBV5".to_string());
        if let Some(raw_dibv5) =
            driver.read_format_bytes(&lock, Win32ClipboardFormat::DibV5, MAX_RAW_DIB_BYTES)?
            && !raw_dibv5.is_empty()
        {
            let (source_app, source_bundle_id, source_trust) =
                verify_owner_attribution(driver, &lock, change_token, owner_hwnd, &resolved_owner);
            // Release global Win32 clipboard lock before CPU-bound DIB -> PNG transcoding.
            drop(lock);
            match dib_bytes_to_png(&raw_dibv5) {
                Ok(png_bytes) => {
                    return Ok(Some(ClipboardSnapshot {
                        change_token,
                        markers,
                        source_app,
                        source_bundle_id,
                        source_trust,
                        payload: Some(ClipboardPayload::Image {
                            bytes: png_bytes,
                            mime: "image/png".to_string(),
                        }),
                    }));
                }
                Err(err) if matches!(err, ClipboardError::BlobTooLarge { .. }) || !has_dib => {
                    return Err(err);
                }
                Err(dibv5_err) => {
                    let fallback_lock = driver.acquire_lock()?;
                    let current_token = driver.sequence_number();
                    let current_owner = driver.clipboard_owner(&fallback_lock);
                    if current_token == change_token
                        && current_owner == owner_hwnd
                        && driver.is_format_available(&fallback_lock, Win32ClipboardFormat::Dib)
                    {
                        markers.push("CF_DIB".to_string());
                        if let Some(raw_dib) = driver.read_format_bytes(
                            &fallback_lock,
                            Win32ClipboardFormat::Dib,
                            MAX_RAW_DIB_BYTES,
                        )? && !raw_dib.is_empty()
                        {
                            let (fb_app, fb_bundle, fb_trust) = verify_owner_attribution(
                                driver,
                                &fallback_lock,
                                change_token,
                                owner_hwnd,
                                &resolved_owner,
                            );
                            drop(fallback_lock);
                            let png_bytes = dib_bytes_to_png(&raw_dib)?;
                            return Ok(Some(ClipboardSnapshot {
                                change_token,
                                markers,
                                source_app: fb_app,
                                source_bundle_id: fb_bundle,
                                source_trust: fb_trust,
                                payload: Some(ClipboardPayload::Image {
                                    bytes: png_bytes,
                                    mime: "image/png".to_string(),
                                }),
                            }));
                        }
                    }
                    return Err(dibv5_err);
                }
            }
        }
    }

    if has_dib {
        markers.push("CF_DIB".to_string());
        if let Some(raw_dib) =
            driver.read_format_bytes(&lock, Win32ClipboardFormat::Dib, MAX_RAW_DIB_BYTES)?
            && !raw_dib.is_empty()
        {
            let (source_app, source_bundle_id, source_trust) =
                verify_owner_attribution(driver, &lock, change_token, owner_hwnd, &resolved_owner);
            drop(lock);
            let png_bytes = dib_bytes_to_png(&raw_dib)?;
            return Ok(Some(ClipboardSnapshot {
                change_token,
                markers,
                source_app,
                source_bundle_id,
                source_trust,
                payload: Some(ClipboardPayload::Image {
                    bytes: png_bytes,
                    mime: "image/png".to_string(),
                }),
            }));
        }
    }

    let (source_app, source_bundle_id, source_trust) =
        verify_owner_attribution(driver, &lock, change_token, owner_hwnd, &resolved_owner);
    Ok(Some(ClipboardSnapshot {
        change_token,
        markers,
        source_app,
        source_bundle_id,
        source_trust,
        payload: None,
    }))
}

#[cfg(target_os = "macos")]
mod macos_impl {
    use std::io::Cursor;

    use image::ImageFormat;
    use objc2::rc::autoreleasepool;
    use objc2_app_kit::{
        NSPasteboard, NSPasteboardTypePNG, NSPasteboardTypeString, NSPasteboardTypeTIFF,
        NSWorkspace,
    };
    use objc2_foundation::{NSData, NSString};

    use crate::error::{ClipboardError, ClipboardResult};
    use crate::os_clipboard::{ClipboardBackend, ClipboardPayload, ClipboardSnapshot};
    use crate::privacy::{ClipboardSourceTrust, is_concealed_marker};

    /// Upper safety cap for temporary raw TIFF decoding before PNG transcoding (64 MB).
    const MAX_RAW_TIFF_BYTES: usize = 64 * 1024 * 1024;

    /// Native macOS clipboard backend backed by `NSPasteboard` and `NSWorkspace`.
    ///
    /// Every Objective-C FFI call is explicitly wrapped in `objc2::rc::autoreleasepool`
    /// to prevent autorelease memory growth during long-running background polling.
    #[derive(Debug, Default)]
    pub struct MacOsClipboardBackend;

    impl MacOsClipboardBackend {
        pub fn new() -> Self {
            Self
        }
    }

    impl ClipboardBackend for MacOsClipboardBackend {
        fn change_token(&self) -> ClipboardResult<u64> {
            autoreleasepool(|_| {
                let pb = NSPasteboard::generalPasteboard();
                Ok(pb.changeCount().max(0) as u64)
            })
        }

        fn read_snapshot(&self) -> ClipboardResult<Option<ClipboardSnapshot>> {
            autoreleasepool(|_| {
                let pb = NSPasteboard::generalPasteboard();
                let change_token = pb.changeCount().max(0) as u64;

                let mut markers = Vec::new();
                if let Some(types) = pb.types() {
                    for uti in types.iter() {
                        markers.push(uti.to_string());
                    }
                }

                let (source_app, source_bundle_id) = frontmost_app_info();

                // Inspect pasteboard UTIs for concealed/transient markers BEFORE reading data.
                if markers.iter().any(|marker| is_concealed_marker(marker)) {
                    return Ok(Some(ClipboardSnapshot {
                        change_token,
                        markers,
                        source_app,
                        source_bundle_id,
                        source_trust: ClipboardSourceTrust::Verified,
                        payload: None,
                    }));
                }

                let has_utf8_text = markers
                    .iter()
                    .any(|m| m == "public.utf8-plain-text" || m == "NSStringPboardType");
                if has_utf8_text {
                    let text = unsafe { pb.stringForType(NSPasteboardTypeString) }
                        .map(|s| s.to_string());
                    if let Some(text) = text
                        && !text.is_empty()
                    {
                        return Ok(Some(ClipboardSnapshot {
                            change_token,
                            markers,
                            source_app,
                            source_bundle_id,
                            source_trust: ClipboardSourceTrust::Verified,
                            payload: Some(ClipboardPayload::Text(text)),
                        }));
                    }
                }

                if markers.iter().any(|m| m == "public.png")
                    && let Some(data) = unsafe { pb.dataForType(NSPasteboardTypePNG) }
                {
                    let len = data.len() as u64;
                    if len > palex_protocol::MAX_BLOB_BYTES {
                        return Err(ClipboardError::BlobTooLarge {
                            actual: len,
                            limit: palex_protocol::MAX_BLOB_BYTES,
                        });
                    }
                    if len > 0 {
                        let bytes = data.to_vec();
                        return Ok(Some(ClipboardSnapshot {
                            change_token,
                            markers,
                            source_app,
                            source_bundle_id,
                            source_trust: ClipboardSourceTrust::Verified,
                            payload: Some(ClipboardPayload::Image {
                                bytes,
                                mime: "image/png".to_string(),
                            }),
                        }));
                    }
                }

                if markers
                    .iter()
                    .any(|m| m == "public.tiff" || m == "NeXT TIFF v4.0 pasteboard type")
                    && let Some(data) = unsafe { pb.dataForType(NSPasteboardTypeTIFF) }
                {
                    let len = data.len();
                    if len > MAX_RAW_TIFF_BYTES {
                        return Err(ClipboardError::BlobTooLarge {
                            actual: len as u64,
                            limit: MAX_RAW_TIFF_BYTES as u64,
                        });
                    }
                    if len > 0 {
                        let tiff_bytes = data.to_vec();
                        let png_bytes = convert_tiff_to_png(&tiff_bytes)?;
                        return Ok(Some(ClipboardSnapshot {
                            change_token,
                            markers,
                            source_app,
                            source_bundle_id,
                            source_trust: ClipboardSourceTrust::Verified,
                            payload: Some(ClipboardPayload::Image {
                                bytes: png_bytes,
                                mime: "image/png".to_string(),
                            }),
                        }));
                    }
                }

                Ok(Some(ClipboardSnapshot {
                    change_token,
                    markers,
                    source_app,
                    source_bundle_id,
                    source_trust: ClipboardSourceTrust::Verified,
                    payload: None,
                }))
            })
        }

        fn write_text(&self, text: &str) -> ClipboardResult<()> {
            autoreleasepool(|_| {
                let pb = NSPasteboard::generalPasteboard();
                pb.clearContents();
                let ns_text = NSString::from_str(text);
                let ok = unsafe { pb.setString_forType(&ns_text, NSPasteboardTypeString) };
                if !ok {
                    return Err(ClipboardError::Backend(
                        "NSPasteboard::setString_forType returned false".to_string(),
                    ));
                }
                Ok(())
            })
        }

        fn write_image_png(&self, png_bytes: &[u8]) -> ClipboardResult<()> {
            autoreleasepool(|_| {
                let pb = NSPasteboard::generalPasteboard();
                pb.clearContents();
                let ns_data = NSData::with_bytes(png_bytes);
                let ok = unsafe { pb.setData_forType(Some(&ns_data), NSPasteboardTypePNG) };
                if !ok {
                    return Err(ClipboardError::Backend(
                        "NSPasteboard::setData_forType returned false".to_string(),
                    ));
                }
                Ok(())
            })
        }
    }

    fn frontmost_app_info() -> (Option<String>, Option<String>) {
        let workspace = NSWorkspace::sharedWorkspace();
        let Some(app) = workspace.frontmostApplication() else {
            return (None, None);
        };
        let name = app.localizedName().map(|s| s.to_string());
        let bundle_id = app.bundleIdentifier().map(|s| s.to_string());
        (name, bundle_id)
    }

    fn convert_tiff_to_png(tiff_bytes: &[u8]) -> ClipboardResult<Vec<u8>> {
        if tiff_bytes.len() > MAX_RAW_TIFF_BYTES {
            return Err(ClipboardError::BlobTooLarge {
                actual: tiff_bytes.len() as u64,
                limit: MAX_RAW_TIFF_BYTES as u64,
            });
        }
        let decoded = image::load_from_memory_with_format(tiff_bytes, ImageFormat::Tiff)
            .map_err(|err| ClipboardError::Image(format!("failed to decode macOS TIFF: {err}")))?;
        let mut png_bytes = Vec::new();
        decoded
            .write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
            .map_err(|err| {
                ClipboardError::Image(format!("failed to encode macOS TIFF as PNG: {err}"))
            })?;
        Ok(png_bytes)
    }
}

#[cfg(target_os = "macos")]
pub use macos_impl::MacOsClipboardBackend;

#[cfg(target_os = "windows")]
mod windows_impl {
    use std::ptr;
    use std::slice;
    use std::sync::OnceLock;
    use std::thread;
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_INSUFFICIENT_BUFFER, FALSE, GetLastError, GlobalFree, HANDLE, HGLOBAL,
        HWND,
    };
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardOwner,
        GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
        RegisterClipboardFormatW, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
    };
    use windows_sys::Win32::System::Ole::{CF_DIB, CF_DIBV5, CF_UNICODETEXT};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

    use crate::error::{ClipboardError, ClipboardResult};
    use crate::os_clipboard::{
        ClipboardBackend, ClipboardSnapshot, FMT_CAN_INCLUDE_HISTORY, FMT_CAN_UPLOAD_CLOUD,
        FMT_EXCLUDE_MONITOR, FMT_PNG, Win32ClipboardDriver, Win32ClipboardFormat,
        decode_utf16_nul_terminated, encode_utf16_nul_terminated, png_bytes_to_dib,
        read_windows_snapshot_with,
    };

    const OPEN_CLIPBOARD_MAX_RETRIES: usize = 5;
    const OPEN_CLIPBOARD_RETRY_DELAY: Duration = Duration::from_millis(10);

    struct RegisteredFormats {
        exclude_monitor: u32,
        can_include_history: u32,
        can_upload_cloud: u32,
        png: u32,
    }

    fn registered_formats() -> &'static RegisteredFormats {
        static FORMATS: OnceLock<RegisteredFormats> = OnceLock::new();
        FORMATS.get_or_init(|| RegisteredFormats {
            exclude_monitor: register_format(FMT_EXCLUDE_MONITOR),
            can_include_history: register_format(FMT_CAN_INCLUDE_HISTORY),
            can_upload_cloud: register_format(FMT_CAN_UPLOAD_CLOUD),
            png: register_format(FMT_PNG),
        })
    }

    fn register_format(name: &str) -> u32 {
        let wide = encode_utf16_nul_terminated(name);
        // SAFETY: `wide` is a valid NUL-terminated UTF-16 buffer for the duration of the call.
        unsafe { RegisterClipboardFormatW(wide.as_ptr()) }
    }

    /// RAII guard for Win32 clipboard ownership (`OpenClipboard` / `CloseClipboard`).
    struct ClipboardLock;

    impl ClipboardLock {
        fn acquire() -> ClipboardResult<Self> {
            let mut last_err = 0u32;
            for attempt in 0..OPEN_CLIPBOARD_MAX_RETRIES {
                // SAFETY: NULL owner HWND is valid for reading and non-delayed writing;
                // `CloseClipboard` is guaranteed in `Drop`.
                let opened = unsafe { OpenClipboard(ptr::null_mut()) };
                if opened != FALSE {
                    return Ok(Self);
                }
                // SAFETY: `GetLastError` is thread-local and always safe to call.
                last_err = unsafe { GetLastError() };
                if attempt + 1 < OPEN_CLIPBOARD_MAX_RETRIES {
                    thread::sleep(OPEN_CLIPBOARD_RETRY_DELAY);
                }
            }
            Err(ClipboardError::Backend(format!(
                "OpenClipboard failed after {OPEN_CLIPBOARD_MAX_RETRIES} attempts (win32 error {last_err})"
            )))
        }
    }

    impl Drop for ClipboardLock {
        fn drop(&mut self) {
            // SAFETY: `ClipboardLock` is only constructed after `OpenClipboard` succeeded.
            unsafe {
                let _ = CloseClipboard();
            }
        }
    }

    /// RAII guard for Win32 `GlobalLock` / `GlobalUnlock`.
    struct GlobalLockGuard {
        handle: HGLOBAL,
        ptr: *mut core::ffi::c_void,
    }

    impl GlobalLockGuard {
        /// Locks a valid non-null `HGLOBAL` handle and unlocks it on drop.
        ///
        /// # Safety
        /// `handle` must be a valid non-null `HGLOBAL` that remains valid while locked.
        unsafe fn lock(handle: HGLOBAL) -> ClipboardResult<Self> {
            if handle.is_null() {
                return Err(ClipboardError::Backend(
                    "cannot lock null Win32 HGLOBAL handle".to_string(),
                ));
            }
            // SAFETY: Caller guarantees `handle` is a valid non-null HGLOBAL.
            let ptr = unsafe { GlobalLock(handle) };
            if ptr.is_null() {
                // SAFETY: `GetLastError` is always safe to call.
                let err = unsafe { GetLastError() };
                return Err(ClipboardError::Backend(format!(
                    "GlobalLock failed (win32 error {err})"
                )));
            }
            Ok(Self { handle, ptr })
        }

        fn as_ptr(&self) -> *const u8 {
            self.ptr.cast::<u8>()
        }

        fn as_mut_ptr(&mut self) -> *mut u8 {
            self.ptr.cast::<u8>()
        }
    }

    impl Drop for GlobalLockGuard {
        fn drop(&mut self) {
            // SAFETY: `self.handle` was locked by `GlobalLock` in `Self::lock`.
            unsafe {
                let _ = GlobalUnlock(self.handle);
            }
        }
    }

    /// RAII guard for owned Win32 kernel `HANDLE`s (for example from `OpenProcess`).
    struct OwnedHandle(HANDLE);

    impl OwnedHandle {
        fn from_raw(handle: HANDLE) -> Option<Self> {
            if handle.is_null() {
                None
            } else {
                Some(Self(handle))
            }
        }

        fn as_raw(&self) -> HANDLE {
            self.0
        }
    }

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a valid non-null owned Win32 HANDLE.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    /// RAII guard for a caller-owned `HGLOBAL` allocated via `GlobalAlloc`.
    ///
    /// Automatically calls `GlobalFree` on drop unless ownership is successfully transferred
    /// to Windows via `SetClipboardData`.
    struct OwnedGlobalAlloc {
        handle: HGLOBAL,
    }

    impl OwnedGlobalAlloc {
        fn from_bytes(bytes: &[u8]) -> ClipboardResult<Self> {
            if bytes.is_empty() {
                return Err(ClipboardError::Backend(
                    "cannot allocate zero-byte Win32 clipboard buffer".to_string(),
                ));
            }
            // SAFETY: `GlobalAlloc` with `GMEM_MOVEABLE` returns a new HGLOBAL or NULL.
            let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) };
            if handle.is_null() {
                // SAFETY: `GetLastError` is always safe to call.
                let err = unsafe { GetLastError() };
                return Err(ClipboardError::Backend(format!(
                    "GlobalAlloc({} bytes) failed (win32 error {err})",
                    bytes.len()
                )));
            }
            let alloc = Self { handle };
            {
                // SAFETY: `alloc.handle` is a valid newly allocated HGLOBAL of `bytes.len()` bytes.
                let mut locked = unsafe { GlobalLockGuard::lock(alloc.handle)? };
                // SAFETY: Destination has `bytes.len()` writable bytes and does not overlap `bytes`.
                unsafe {
                    ptr::copy_nonoverlapping(bytes.as_ptr(), locked.as_mut_ptr(), bytes.len());
                }
                // `locked` drops here so the handle is unlocked before `SetClipboardData`.
            }
            Ok(alloc)
        }

        fn set_clipboard_data(self, _lock: &ClipboardLock, format: u32) -> ClipboardResult<()> {
            // SAFETY: Clipboard is open via `_lock` and `self.handle` is unlocked and valid.
            let result = unsafe { SetClipboardData(format, self.handle) };
            if result.is_null() {
                // SAFETY: `GetLastError` is always safe to call.
                let err = unsafe { GetLastError() };
                // `self` drops here and calls `GlobalFree(self.handle)`.
                return Err(ClipboardError::Backend(format!(
                    "SetClipboardData(format={format}) failed (win32 error {err})"
                )));
            }
            // Ownership transferred to the OS clipboard; do NOT call `GlobalFree`.
            std::mem::forget(self);
            Ok(())
        }
    }

    impl Drop for OwnedGlobalAlloc {
        fn drop(&mut self) {
            // SAFETY: Ownership was never transferred to Windows, so we still own `self.handle`.
            unsafe {
                let _ = GlobalFree(self.handle);
            }
        }
    }

    fn is_format_available(_lock: &ClipboardLock, format: u32) -> bool {
        if format == 0 {
            return false;
        }
        // SAFETY: `IsClipboardFormatAvailable` is safe to call with any non-zero format ID.
        unsafe { IsClipboardFormatAvailable(format) != FALSE }
    }

    fn empty_clipboard(_lock: &ClipboardLock) -> ClipboardResult<()> {
        // SAFETY: Clipboard is open via `_lock`.
        let ok = unsafe { EmptyClipboard() };
        if ok == FALSE {
            // SAFETY: `GetLastError` is always safe to call.
            let err = unsafe { GetLastError() };
            return Err(ClipboardError::Backend(format!(
                "EmptyClipboard failed (win32 error {err})"
            )));
        }
        Ok(())
    }

    fn read_clipboard_bytes(
        _lock: &ClipboardLock,
        format: u32,
        max_bytes: usize,
    ) -> ClipboardResult<Option<Vec<u8>>> {
        if format == 0 {
            return Ok(None);
        }
        // SAFETY: Clipboard is open via `_lock`.
        let handle = unsafe { GetClipboardData(format) };
        if handle.is_null() {
            return Ok(None);
        }

        // SAFETY: `handle` is a non-null clipboard HGLOBAL while `_lock` is held.
        let size = unsafe { GlobalSize(handle) };
        if size == 0 {
            return Ok(None);
        }
        if size > max_bytes {
            return Err(ClipboardError::BlobTooLarge {
                actual: size as u64,
                limit: max_bytes as u64,
            });
        }

        // SAFETY: `handle` is a valid non-null clipboard HGLOBAL while `_lock` is held.
        let locked = unsafe { GlobalLockGuard::lock(handle)? };
        // SAFETY: `locked.as_ptr()` is valid for `size` readable bytes while locked.
        let slice = unsafe { slice::from_raw_parts(locked.as_ptr(), size) };
        Ok(Some(slice.to_vec()))
    }

    fn resolve_win32_format_id(format: Win32ClipboardFormat) -> u32 {
        let formats = registered_formats();
        match format {
            Win32ClipboardFormat::ExcludeMonitor => formats.exclude_monitor,
            Win32ClipboardFormat::CanIncludeHistory => formats.can_include_history,
            Win32ClipboardFormat::CanUploadCloud => formats.can_upload_cloud,
            Win32ClipboardFormat::UnicodeText => u32::from(CF_UNICODETEXT),
            Win32ClipboardFormat::Png => formats.png,
            Win32ClipboardFormat::DibV5 => u32::from(CF_DIBV5),
            Win32ClipboardFormat::Dib => u32::from(CF_DIB),
        }
    }

    fn process_image_path_for_hwnd(hwnd: HWND) -> Option<String> {
        if hwnd.is_null() {
            return None;
        }

        let mut pid: u32 = 0;
        // SAFETY: `hwnd` is non-null and `&mut pid` is a valid writable `u32` pointer.
        let _ = unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid == 0 {
            return None;
        }

        // SAFETY: `OpenProcess` returns a process HANDLE or NULL on access denial/exit.
        let process = OwnedHandle::from_raw(unsafe {
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid)
        })?;

        query_process_image_path(&process)
    }

    fn query_process_image_path(process: &OwnedHandle) -> Option<String> {
        let mut capacity: usize = 512;
        while capacity <= 32_768 {
            let mut buf = vec![0u16; capacity];
            let mut len = u32::try_from(buf.len()).ok()?;
            // SAFETY: `process.as_raw()` is a valid process HANDLE and `buf` is writable for `len` units.
            let ok = unsafe {
                QueryFullProcessImageNameW(
                    process.as_raw(),
                    PROCESS_NAME_WIN32,
                    buf.as_mut_ptr(),
                    &mut len,
                )
            };
            if ok != FALSE {
                let actual_len = usize::try_from(len).unwrap_or(buf.len()).min(buf.len());
                return Some(decode_utf16_nul_terminated(&buf[..actual_len]));
            }
            // SAFETY: `GetLastError` is always safe to call.
            let err = unsafe { GetLastError() };
            if err == ERROR_INSUFFICIENT_BUFFER {
                capacity = capacity.saturating_mul(2);
                continue;
            }
            return None;
        }
        None
    }

    struct NativeWin32ClipboardDriver;

    impl Win32ClipboardDriver for NativeWin32ClipboardDriver {
        type Lock<'a> = ClipboardLock;

        fn sequence_number(&self) -> u64 {
            // SAFETY: `GetClipboardSequenceNumber` is O(1), lock-free, and allocation-free.
            u64::from(unsafe { GetClipboardSequenceNumber() })
        }

        fn acquire_lock(&self) -> ClipboardResult<Self::Lock<'_>> {
            ClipboardLock::acquire()
        }

        fn clipboard_owner(&self, _lock: &Self::Lock<'_>) -> usize {
            // SAFETY: `GetClipboardOwner` takes no arguments and returns an HWND or NULL.
            unsafe { GetClipboardOwner() as usize }
        }

        fn process_image_path_for_window(&self, hwnd: usize) -> Option<String> {
            process_image_path_for_hwnd(hwnd as HWND)
        }

        fn is_format_available(&self, lock: &Self::Lock<'_>, format: Win32ClipboardFormat) -> bool {
            is_format_available(lock, resolve_win32_format_id(format))
        }

        fn read_format_bytes(
            &self,
            lock: &Self::Lock<'_>,
            format: Win32ClipboardFormat,
            max_bytes: usize,
        ) -> ClipboardResult<Option<Vec<u8>>> {
            read_clipboard_bytes(lock, resolve_win32_format_id(format), max_bytes)
        }

        fn write_text(&self, text: &str) -> ClipboardResult<()> {
            let utf16 = encode_utf16_nul_terminated(text);
            let mut raw_bytes = Vec::with_capacity(utf16.len() * 2);
            for unit in utf16 {
                raw_bytes.extend_from_slice(&unit.to_le_bytes());
            }

            let lock = ClipboardLock::acquire()?;
            empty_clipboard(&lock)?;

            let alloc = OwnedGlobalAlloc::from_bytes(&raw_bytes)?;
            alloc.set_clipboard_data(&lock, u32::from(CF_UNICODETEXT))
        }

        fn write_image_png(&self, png_bytes: &[u8]) -> ClipboardResult<()> {
            if png_bytes.is_empty() {
                return Err(ClipboardError::Image(
                    "cannot write empty PNG payload to Win32 clipboard".to_string(),
                ));
            }
            if png_bytes.len() as u64 > palex_protocol::MAX_BLOB_BYTES {
                return Err(ClipboardError::BlobTooLarge {
                    actual: png_bytes.len() as u64,
                    limit: palex_protocol::MAX_BLOB_BYTES,
                });
            }

            // Validate and convert PNG -> CF_DIB before clearing the user's clipboard.
            let dib_bytes = png_bytes_to_dib(png_bytes)?;
            let formats = registered_formats();

            let lock = ClipboardLock::acquire()?;
            empty_clipboard(&lock)?;

            if formats.png != 0 {
                let png_alloc = OwnedGlobalAlloc::from_bytes(png_bytes)?;
                png_alloc.set_clipboard_data(&lock, formats.png)?;
            }

            let dib_alloc = OwnedGlobalAlloc::from_bytes(&dib_bytes)?;
            dib_alloc.set_clipboard_data(&lock, u32::from(CF_DIB))?;
            Ok(())
        }
    }

    /// Native Win32 clipboard backend backed by `user32` / `kernel32` clipboard APIs.
    ///
    /// Uses RAII guards for `OpenClipboard`/`CloseClipboard`, `GlobalLock`/`GlobalUnlock`,
    /// `GlobalAlloc`/`GlobalFree`, and `OpenProcess`/`CloseHandle` to guarantee zero leaks,
    /// binds source attribution strictly to `GetClipboardOwner` + `GetClipboardSequenceNumber`,
    /// and evaluates Windows privacy clipboard formats BEFORE reading any clipboard payload.
    #[derive(Debug, Default)]
    pub struct WindowsClipboardBackend;

    impl WindowsClipboardBackend {
        pub fn new() -> Self {
            Self
        }
    }

    impl ClipboardBackend for WindowsClipboardBackend {
        fn change_token(&self) -> ClipboardResult<u64> {
            Ok(NativeWin32ClipboardDriver.sequence_number())
        }

        fn read_snapshot(&self) -> ClipboardResult<Option<ClipboardSnapshot>> {
            read_windows_snapshot_with(&NativeWin32ClipboardDriver)
        }

        fn write_text(&self, text: &str) -> ClipboardResult<()> {
            NativeWin32ClipboardDriver.write_text(text)
        }

        fn write_image_png(&self, png_bytes: &[u8]) -> ClipboardResult<()> {
            NativeWin32ClipboardDriver.write_image_png(png_bytes)
        }
    }
}

#[cfg(target_os = "windows")]
pub use windows_impl::WindowsClipboardBackend;

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod stub_impl {
    use crate::error::{ClipboardError, ClipboardResult};
    use crate::os_clipboard::{ClipboardBackend, ClipboardSnapshot};

    /// Fallback no-op clipboard backend for unsupported targets.
    #[derive(Debug, Default)]
    pub struct StubClipboardBackend;

    impl StubClipboardBackend {
        pub fn new() -> Self {
            Self
        }
    }

    impl ClipboardBackend for StubClipboardBackend {
        fn change_token(&self) -> ClipboardResult<u64> {
            Ok(0)
        }

        fn read_snapshot(&self) -> ClipboardResult<Option<ClipboardSnapshot>> {
            Ok(None)
        }

        fn write_text(&self, _text: &str) -> ClipboardResult<()> {
            Err(ClipboardError::Backend(
                "native clipboard backend is unavailable on this platform".to_string(),
            ))
        }

        fn write_image_png(&self, _png_bytes: &[u8]) -> ClipboardResult<()> {
            Err(ClipboardError::Backend(
                "native clipboard backend is unavailable on this platform".to_string(),
            ))
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub use stub_impl::StubClipboardBackend;

#[derive(Debug, Default)]
struct MemoryClipboardState {
    token: u64,
    snapshot: Option<ClipboardSnapshot>,
    written_texts: Vec<String>,
    written_images: Vec<Vec<u8>>,
    read_count: usize,
}

/// Thread-safe in-memory [`ClipboardBackend`] for deterministic unit and integration tests.
#[derive(Debug, Default)]
pub struct MemoryClipboardBackend {
    state: Mutex<MemoryClipboardState>,
}

impl MemoryClipboardBackend {
    pub fn new() -> Self {
        Self::default()
    }

    /// Simulates an external application copying text to the OS clipboard.
    pub fn push_text(
        &self,
        text: impl Into<String>,
        markers: Vec<String>,
        source_app: Option<String>,
        source_bundle_id: Option<String>,
    ) -> u64 {
        self.push_text_with_trust(
            text,
            markers,
            source_app,
            source_bundle_id,
            ClipboardSourceTrust::Verified,
        )
    }

    /// Simulates an external application copying text with explicit source verification trust.
    pub fn push_text_with_trust(
        &self,
        text: impl Into<String>,
        markers: Vec<String>,
        source_app: Option<String>,
        source_bundle_id: Option<String>,
        source_trust: ClipboardSourceTrust,
    ) -> u64 {
        let mut guard = self.state.lock().expect("memory backend lock");
        guard.token += 1;
        let token = guard.token;
        guard.snapshot = Some(ClipboardSnapshot {
            change_token: token,
            markers,
            source_app,
            source_bundle_id,
            source_trust,
            payload: Some(ClipboardPayload::Text(text.into())),
        });
        token
    }

    /// Simulates an external application copying an image to the OS clipboard.
    pub fn push_image(
        &self,
        bytes: Vec<u8>,
        mime: impl Into<String>,
        markers: Vec<String>,
        source_app: Option<String>,
        source_bundle_id: Option<String>,
    ) -> u64 {
        self.push_image_with_trust(
            bytes,
            mime,
            markers,
            source_app,
            source_bundle_id,
            ClipboardSourceTrust::Verified,
        )
    }

    /// Simulates an external application copying an image with explicit source verification trust.
    pub fn push_image_with_trust(
        &self,
        bytes: Vec<u8>,
        mime: impl Into<String>,
        markers: Vec<String>,
        source_app: Option<String>,
        source_bundle_id: Option<String>,
        source_trust: ClipboardSourceTrust,
    ) -> u64 {
        let mut guard = self.state.lock().expect("memory backend lock");
        guard.token += 1;
        let token = guard.token;
        guard.snapshot = Some(ClipboardSnapshot {
            change_token: token,
            markers,
            source_app,
            source_bundle_id,
            source_trust,
            payload: Some(ClipboardPayload::Image {
                bytes,
                mime: mime.into(),
            }),
        });
        token
    }

    /// Returns how many times `read_snapshot` was called (to verify zero-read idle polls).
    pub fn read_count(&self) -> usize {
        self.state.lock().expect("memory backend lock").read_count
    }

    /// Returns all text payloads written via `write_text`.
    pub fn written_texts(&self) -> Vec<String> {
        self.state
            .lock()
            .expect("memory backend lock")
            .written_texts
            .clone()
    }

    /// Returns all PNG image payloads written via `write_image_png`.
    pub fn written_images(&self) -> Vec<Vec<u8>> {
        self.state
            .lock()
            .expect("memory backend lock")
            .written_images
            .clone()
    }
}

impl ClipboardBackend for MemoryClipboardBackend {
    fn change_token(&self) -> ClipboardResult<u64> {
        let guard = self
            .state
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        Ok(guard.token)
    }

    fn read_snapshot(&self) -> ClipboardResult<Option<ClipboardSnapshot>> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        guard.read_count += 1;
        Ok(guard.snapshot.clone())
    }

    fn write_text(&self, text: &str) -> ClipboardResult<()> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        guard.token += 1;
        let token = guard.token;
        guard.written_texts.push(text.to_string());
        guard.snapshot = Some(ClipboardSnapshot {
            change_token: token,
            markers: vec!["public.utf8-plain-text".to_string()],
            source_app: Some("Palex".to_string()),
            source_bundle_id: Some("com.palex.desktop".to_string()),
            source_trust: ClipboardSourceTrust::Verified,
            payload: Some(ClipboardPayload::Text(text.to_string())),
        });
        Ok(())
    }

    fn write_image_png(&self, png_bytes: &[u8]) -> ClipboardResult<()> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| ClipboardError::LockPoisoned)?;
        guard.token += 1;
        let token = guard.token;
        guard.written_images.push(png_bytes.to_vec());
        guard.snapshot = Some(ClipboardSnapshot {
            change_token: token,
            markers: vec!["public.png".to_string()],
            source_app: Some("Palex".to_string()),
            source_bundle_id: Some("com.palex.desktop".to_string()),
            source_trust: ClipboardSourceTrust::Verified,
            payload: Some(ClipboardPayload::Image {
                bytes: png_bytes.to_vec(),
                mime: "image/png".to_string(),
            }),
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use image::{ImageFormat, Rgb, RgbImage, Rgba, RgbaImage};

    use super::*;
    use crate::privacy::{PrivacyDecision, PrivacyPolicy};

    fn make_rgb_png(width: u32, height: u32) -> (RgbImage, Vec<u8>) {
        let mut img = RgbImage::new(width, height);
        for (x, y, px) in img.enumerate_pixels_mut() {
            let r = ((x * 53 + y * 17) % 256) as u8;
            let g = ((x * 29 + y * 71) % 256) as u8;
            let b = ((x * 97 + y * 13) % 256) as u8;
            *px = Rgb([r, g, b]);
        }
        let mut png = Vec::new();
        image::DynamicImage::ImageRgb8(img.clone())
            .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
            .expect("encode test rgb png");
        (img, png)
    }

    fn make_rgba_png(width: u32, height: u32) -> (RgbaImage, Vec<u8>) {
        let mut img = RgbaImage::new(width, height);
        for (x, y, px) in img.enumerate_pixels_mut() {
            let r = ((x * 41 + 20) % 256) as u8;
            let g = ((y * 63 + 10) % 256) as u8;
            let b = (((x + y) * 37) % 256) as u8;
            let a = match (x + y) % 3 {
                0 => 255,
                1 => 128,
                _ => 0,
            };
            *px = Rgba([r, g, b, a]);
        }
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(img.clone())
            .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
            .expect("encode test rgba png");
        (img, png)
    }

    fn build_bitmap_info_header(
        bi_size: u32,
        width: i32,
        height: i32,
        bit_count: u16,
        compression: u32,
        clr_used: u32,
    ) -> Vec<u8> {
        let mut hdr = Vec::with_capacity(bi_size as usize);
        hdr.extend_from_slice(&bi_size.to_le_bytes());
        hdr.extend_from_slice(&width.to_le_bytes());
        hdr.extend_from_slice(&height.to_le_bytes());
        hdr.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
        hdr.extend_from_slice(&bit_count.to_le_bytes());
        hdr.extend_from_slice(&compression.to_le_bytes());
        hdr.extend_from_slice(&0u32.to_le_bytes()); // biSizeImage
        hdr.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
        hdr.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
        hdr.extend_from_slice(&clr_used.to_le_bytes());
        hdr.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant
        hdr
    }

    #[test]
    fn utf16_nul_terminated_roundtrip_and_edge_cases() {
        // Empty string encodes to single NUL terminator and decodes to empty string.
        assert_eq!(encode_utf16_nul_terminated(""), vec![0u16]);
        assert_eq!(decode_utf16_nul_terminated(&[0u16]), "");
        assert_eq!(decode_utf16_nul_terminated(&[]), "");

        // Preserves Windows CRLF, CJK, and supplementary-plane emoji surrogate pairs.
        let sample = "hello\r\nworld \u{4e2d}\u{6587} \u{1F680}";
        let encoded = encode_utf16_nul_terminated(sample);
        assert_eq!(encoded.last(), Some(&0u16));
        assert_eq!(decode_utf16_nul_terminated(&encoded), sample);

        // Stops at first NUL terminator even if GlobalSize includes trailing heap garbage.
        let mut with_garbage = encode_utf16_nul_terminated("clean\r\ntext");
        with_garbage.extend_from_slice(&[b'X' as u16, b'Y' as u16, 0xFFFF]);
        assert_eq!(decode_utf16_nul_terminated(&with_garbage), "clean\r\ntext");

        // Decodes slices without a trailing NUL cleanly.
        let no_nul = [b'O' as u16, b'K' as u16];
        assert_eq!(decode_utf16_nul_terminated(&no_nul), "OK");

        // Handles unpaired high and low surrogates via lossy replacement instead of failing.
        let malformed = [b'A' as u16, 0xD800, b'B' as u16, 0xDC00, 0];
        assert_eq!(
            decode_utf16_nul_terminated(&malformed),
            "A\u{FFFD}B\u{FFFD}"
        );
    }

    #[test]
    fn png_dib_roundtrip_preserves_24bit_rgb_and_32bit_rgba_pixels() {
        // 24-bit RGB with odd width (5x3) exercises 4-byte BMP row stride padding.
        let (expected_rgb, png_24) = make_rgb_png(5, 3);
        let dib_24 = png_bytes_to_dib(&png_24).expect("png -> 24-bit dib");
        assert_eq!(u32::from_le_bytes(dib_24[0..4].try_into().unwrap()), 40);
        assert_eq!(u16::from_le_bytes(dib_24[14..16].try_into().unwrap()), 24);
        assert_ne!(&dib_24[0..2], b"BM");

        let roundtrip_png_24 = dib_bytes_to_png(&dib_24).expect("24-bit dib -> png");
        let decoded_24 = image::load_from_memory_with_format(&roundtrip_png_24, ImageFormat::Png)
            .expect("decode roundtrip 24-bit png")
            .to_rgb8();
        assert_eq!(decoded_24, expected_rgb);

        // 32-bit RGBA preserves alpha via BITMAPV4HEADER (108 bytes).
        let (expected_rgba, png_32) = make_rgba_png(4, 3);
        let dib_32 = png_bytes_to_dib(&png_32).expect("png -> 32-bit dib");
        assert_eq!(u32::from_le_bytes(dib_32[0..4].try_into().unwrap()), 108);
        assert_eq!(u16::from_le_bytes(dib_32[14..16].try_into().unwrap()), 32);

        let roundtrip_png_32 = dib_bytes_to_png(&dib_32).expect("32-bit dib -> png");
        let decoded_32 = image::load_from_memory_with_format(&roundtrip_png_32, ImageFormat::Png)
            .expect("decode roundtrip 32-bit png")
            .to_rgba8();
        assert_eq!(decoded_32, expected_rgba);
    }

    #[test]
    fn dib_bytes_to_png_handles_32bit_bi_rgb_bi_bitfields_top_down_v5_and_palette() {
        // 1. Raw 40-byte BITMAPINFOHEADER, 32-bit BI_RGB (bottom-up 2x2).
        let mut dib_rgb32 = build_bitmap_info_header(40, 2, 2, 32, 0, 0);
        // Bottom row (y=1): (x=0: blue), (x=1: white); Top row (y=0): (x=0: red), (x=1: green).
        // BGRX order:
        dib_rgb32.extend_from_slice(&[
            255, 0, 0, 0, // (0, 1) blue
            255, 255, 255, 0, // (1, 1) white
            0, 0, 255, 0, // (0, 0) red
            0, 255, 0, 0, // (1, 0) green
        ]);
        let png_rgb32 = dib_bytes_to_png(&dib_rgb32).expect("decode 32-bit BI_RGB DIB");
        let img_rgb32 = image::load_from_memory_with_format(&png_rgb32, ImageFormat::Png)
            .expect("decode png")
            .to_rgb8();
        assert_eq!(img_rgb32.get_pixel(0, 0), &Rgb([255, 0, 0]));
        assert_eq!(img_rgb32.get_pixel(1, 0), &Rgb([0, 255, 0]));
        assert_eq!(img_rgb32.get_pixel(0, 1), &Rgb([0, 0, 255]));
        assert_eq!(img_rgb32.get_pixel(1, 1), &Rgb([255, 255, 255]));

        // 2. Raw 40-byte BITMAPINFOHEADER, 32-bit BI_BITFIELDS (compression=3) with 12-byte masks
        //    and top-down negative height (-2).
        let mut dib_bf = build_bitmap_info_header(40, 2, -2, 32, BI_BITFIELDS, 0);
        dib_bf.extend_from_slice(&0x00FF_0000u32.to_le_bytes()); // R mask
        dib_bf.extend_from_slice(&0x0000_FF00u32.to_le_bytes()); // G mask
        dib_bf.extend_from_slice(&0x0000_00FFu32.to_le_bytes()); // B mask
        // Top row (y=0), then bottom row (y=1) in BGRX:
        dib_bf.extend_from_slice(&[
            10, 20, 30, 0, // (0, 0) -> RGB(30, 20, 10)
            40, 50, 60, 0, // (1, 0) -> RGB(60, 50, 40)
            70, 80, 90, 0, // (0, 1) -> RGB(90, 80, 70)
            100, 110, 120, 0, // (1, 1) -> RGB(120, 110, 100)
        ]);
        let png_bf = dib_bytes_to_png(&dib_bf).expect("decode 32-bit BI_BITFIELDS DIB");
        let img_bf = image::load_from_memory_with_format(&png_bf, ImageFormat::Png)
            .expect("decode bitfields png")
            .to_rgb8();
        assert_eq!(img_bf.get_pixel(0, 0), &Rgb([30, 20, 10]));
        assert_eq!(img_bf.get_pixel(1, 0), &Rgb([60, 50, 40]));
        assert_eq!(img_bf.get_pixel(0, 1), &Rgb([90, 80, 70]));
        assert_eq!(img_bf.get_pixel(1, 1), &Rgb([120, 110, 100]));

        // 3. BITMAPV5HEADER (124 bytes) with BI_BITFIELDS, both standard and Windows-synthesized
        //    duplicate 12-byte mask quirk.
        let mut v5_header = build_bitmap_info_header(BITMAPV5HEADER_SIZE, 2, 1, 32, BI_BITFIELDS, 0);
        v5_header.extend_from_slice(&0x00FF_0000u32.to_le_bytes()); // bV5RedMask
        v5_header.extend_from_slice(&0x0000_FF00u32.to_le_bytes()); // bV5GreenMask
        v5_header.extend_from_slice(&0x0000_00FFu32.to_le_bytes()); // bV5BlueMask
        v5_header.extend_from_slice(&0xFF00_0000u32.to_le_bytes()); // bV5AlphaMask
        v5_header.extend_from_slice(&0x7352_4742u32.to_le_bytes()); // LCS_sRGB
        v5_header.resize(BITMAPV5HEADER_SIZE as usize, 0);

        let v5_pixels = [
            15u8, 25, 35, 200, // (0, 0) -> RGBA(35, 25, 15, 200)
            45, 55, 65, 255, // (1, 0) -> RGBA(65, 55, 45, 255)
        ];

        let mut v5_standard = v5_header.clone();
        v5_standard.extend_from_slice(&v5_pixels);
        let png_v5 = dib_bytes_to_png(&v5_standard).expect("decode standard BITMAPV5HEADER");
        let img_v5 = image::load_from_memory_with_format(&png_v5, ImageFormat::Png)
            .expect("decode v5 png")
            .to_rgba8();
        assert_eq!(img_v5.get_pixel(0, 0), &Rgba([35, 25, 15, 200]));
        assert_eq!(img_v5.get_pixel(1, 0), &Rgba([65, 55, 45, 255]));

        let mut v5_with_dup_masks = v5_header;
        v5_with_dup_masks.extend_from_slice(&0x00FF_0000u32.to_le_bytes());
        v5_with_dup_masks.extend_from_slice(&0x0000_FF00u32.to_le_bytes());
        v5_with_dup_masks.extend_from_slice(&0x0000_00FFu32.to_le_bytes());
        v5_with_dup_masks.extend_from_slice(&v5_pixels);
        let png_v5_dup = dib_bytes_to_png(&v5_with_dup_masks)
            .expect("decode BITMAPV5HEADER with Windows-synthesized extra masks");
        let img_v5_dup = image::load_from_memory_with_format(&png_v5_dup, ImageFormat::Png)
            .expect("decode v5 dup png")
            .to_rgba8();
        assert_eq!(img_v5_dup, img_v5);

        // 4. 8-bit paletted DIB with explicit 2-entry color table.
        let mut dib_pal = build_bitmap_info_header(40, 2, 1, 8, 0, 2);
        dib_pal.extend_from_slice(&[0, 0, 255, 0]); // index 0 -> red (BGR0)
        dib_pal.extend_from_slice(&[255, 0, 0, 0]); // index 1 -> blue (BGR0)
        dib_pal.extend_from_slice(&[0, 1, 0, 0]); // 2 pixels + 2 pad bytes
        let png_pal = dib_bytes_to_png(&dib_pal).expect("decode 8-bit paletted DIB");
        let img_pal = image::load_from_memory_with_format(&png_pal, ImageFormat::Png)
            .expect("decode paletted png")
            .to_rgb8();
        assert_eq!(img_pal.get_pixel(0, 0), &Rgb([255, 0, 0]));
        assert_eq!(img_pal.get_pixel(1, 0), &Rgb([0, 0, 255]));
    }

    #[test]
    fn dib_and_png_helpers_reject_corrupted_and_oversized_inputs() {
        // Too short (< 40 bytes).
        assert!(matches!(
            dib_bytes_to_png(&[]),
            Err(ClipboardError::Image(_))
        ));
        assert!(matches!(
            dib_bytes_to_png(&[0u8; 39]),
            Err(ClipboardError::Image(_))
        ));

        // biSize < 40 (for example 12-byte BITMAPCOREHEADER).
        let core_hdr = build_bitmap_info_header(12, 2, 2, 24, 0, 0);
        assert!(matches!(
            dib_bytes_to_png(&core_hdr),
            Err(ClipboardError::Image(_))
        ));

        // biSize larger than payload.
        let huge_hdr = build_bitmap_info_header(124, 2, 2, 32, 0, 0);
        assert!(matches!(
            dib_bytes_to_png(&huge_hdr),
            Err(ClipboardError::Image(_))
        ));

        // Invalid dimensions: negative width, zero width, zero height, i32::MIN height.
        for (w, h) in [(-4, 4), (0, 4), (4, 0), (4, i32::MIN)] {
            let bad = build_bitmap_info_header(40, w, h, 24, 0, 0);
            assert!(
                matches!(dib_bytes_to_png(&bad), Err(ClipboardError::Image(_))),
                "expected invalid dimensions ({w}x{h}) to fail"
            );
        }

        // Edge exceeding MAX_DIB_EDGE_PX (16384).
        let too_wide = build_bitmap_info_header(40, (MAX_DIB_EDGE_PX + 1) as i32, 1, 24, 0, 0);
        assert!(matches!(
            dib_bytes_to_png(&too_wide),
            Err(ClipboardError::Image(_))
        ));
        let too_tall = build_bitmap_info_header(40, 1, (MAX_DIB_EDGE_PX + 1) as i32, 24, 0, 0);
        assert!(matches!(
            dib_bytes_to_png(&too_tall),
            Err(ClipboardError::Image(_))
        ));

        // Decompression bomb: 8192x8192 would allocate 256 MiB RGBA (> MAX_RAW_DIB_BYTES).
        let bomb = build_bitmap_info_header(40, 8_192, 8_192, 1, 0, 2);
        assert!(matches!(
            dib_bytes_to_png(&bomb),
            Err(ClipboardError::BlobTooLarge { .. })
        ));

        // Truncated BI_BITFIELDS (claims compression=3 without 12-byte masks).
        let trunc_bf = build_bitmap_info_header(40, 1, 1, 32, BI_BITFIELDS, 0);
        assert!(matches!(
            dib_bytes_to_png(&trunc_bf),
            Err(ClipboardError::Image(_))
        ));

        // png_bytes_to_dib rejects empty and corrupted payloads.
        assert!(matches!(
            png_bytes_to_dib(&[]),
            Err(ClipboardError::Image(_))
        ));
        assert!(matches!(
            png_bytes_to_dib(b"not-a-valid-png"),
            Err(ClipboardError::Image(_))
        ));
    }

    #[test]
    fn parse_win32_dword_flag_decodes_le_u32_and_handles_padding_or_truncation() {
        assert_eq!(parse_win32_dword_flag(&0u32.to_le_bytes()), Some(0));
        assert_eq!(parse_win32_dword_flag(&1u32.to_le_bytes()), Some(1));
        assert_eq!(
            parse_win32_dword_flag(&[0x78, 0x56, 0x34, 0x12]),
            Some(0x1234_5678)
        );
        // Win32 GlobalSize can round a 4-byte allocation up to 8 or 16 bytes.
        assert_eq!(
            parse_win32_dword_flag(&[0, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF]),
            Some(0)
        );
        assert_eq!(
            parse_win32_dword_flag(&[1, 0, 0, 0, 0, 0, 0, 0]),
            Some(1)
        );
        // Truncated or empty buffers return None.
        assert_eq!(parse_win32_dword_flag(&[]), None);
        assert_eq!(parse_win32_dword_flag(&[0]), None);
        assert_eq!(parse_win32_dword_flag(&[0, 0, 0]), None);
    }

    #[test]
    fn extract_exe_names_parses_windows_paths_and_integrates_with_privacy_policy() {
        assert_eq!(
            extract_exe_names(r"C:\Program Files\1Password\1Password.exe"),
            (Some("1Password.exe".to_string()), Some("1Password".to_string()))
        );
        assert_eq!(
            extract_exe_names(r"C:\Users\dev\AppData\Local\Programs\Bitwarden\Bitwarden.EXE"),
            (Some("Bitwarden.EXE".to_string()), Some("Bitwarden".to_string()))
        );
        assert_eq!(
            extract_exe_names("C:/Program Files/KeePassXC/KeePassXC.exe"),
            (Some("KeePassXC.exe".to_string()), Some("KeePassXC".to_string()))
        );
        assert_eq!(
            extract_exe_names(r"C:\Program Files\Paint.NET\Paint.NET.exe"),
            (Some("Paint.NET.exe".to_string()), Some("Paint.NET".to_string()))
        );
        assert_eq!(
            extract_exe_names("notepad"),
            (Some("notepad".to_string()), Some("notepad".to_string()))
        );
        assert_eq!(extract_exe_names(r"C:\Windows\System32\"), (None, None));
        assert_eq!(extract_exe_names(""), (None, None));
        assert_eq!(extract_exe_names("   \0\0"), (None, None));
        assert_eq!(extract_exe_names(".exe"), (Some(".exe".to_string()), None));

        // Verify PrivacyPolicy blocks Windows password managers by both stem and .exe name.
        let mut policy = PrivacyPolicy::new();
        for path in [
            r"C:\Program Files\1Password\1Password.exe",
            r"C:\Users\alice\AppData\Local\Bitwarden\Bitwarden.exe",
            r"C:\Program Files\KeePassXC\KeePassXC.exe",
            r"C:\Program Files\Dashlane\Dashlane.EXE",
        ] {
            let (exe_name, app_stem) = extract_exe_names(path);
            let source_app = app_stem.or_else(|| exe_name.clone());
            let decision = policy.inspect(&[], source_app.as_deref(), exe_name.as_deref());
            assert!(
                matches!(decision, PrivacyDecision::BlockedDeniedApp(_)),
                "expected Windows password manager {path} to be blocked, got {decision:?}"
            );
        }

        // Regular Windows apps are allowed, while custom .exe denylist rules match cleanly.
        let (code_exe, code_stem) = extract_exe_names(r"C:\Users\dev\Microsoft VS Code\Code.exe");
        assert_eq!(
            policy.inspect(&[], code_stem.as_deref(), code_exe.as_deref()),
            PrivacyDecision::Allow
        );

        policy.set_denylist(["CorporateVault.exe"]);
        let (vault_exe, vault_stem) =
            extract_exe_names(r"C:\Program Files\Corp\CorporateVault.exe");
        assert!(matches!(
            policy.inspect(&[], vault_stem.as_deref(), vault_exe.as_deref()),
            PrivacyDecision::BlockedDeniedApp(_)
        ));
    }
}
