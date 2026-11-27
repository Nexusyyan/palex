//! Cross-platform OS clipboard backend abstraction and native macOS NSPasteboard implementation.

use std::sync::{Arc, Mutex};

use palex_protocol::DevicePlatform;

use crate::error::{ClipboardError, ClipboardResult};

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
    use crate::privacy::is_concealed_marker;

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
    use crate::error::{ClipboardError, ClipboardResult};
    use crate::os_clipboard::{ClipboardBackend, ClipboardSnapshot};

    /// Windows clipboard backend placeholder (Phase 1 cross-compilation target).
    #[derive(Debug, Default)]
    pub struct WindowsClipboardBackend;

    impl WindowsClipboardBackend {
        pub fn new() -> Self {
            Self
        }
    }

    impl ClipboardBackend for WindowsClipboardBackend {
        fn change_token(&self) -> ClipboardResult<u64> {
            Ok(0)
        }

        fn read_snapshot(&self) -> ClipboardResult<Option<ClipboardSnapshot>> {
            Ok(None)
        }

        fn write_text(&self, _text: &str) -> ClipboardResult<()> {
            Err(ClipboardError::Backend(
                "Windows native clipboard write backend is not enabled in this build".to_string(),
            ))
        }

        fn write_image_png(&self, _png_bytes: &[u8]) -> ClipboardResult<()> {
            Err(ClipboardError::Backend(
                "Windows native clipboard image backend is not enabled in this build".to_string(),
            ))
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
        let mut guard = self.state.lock().expect("memory backend lock");
        guard.token += 1;
        let token = guard.token;
        guard.snapshot = Some(ClipboardSnapshot {
            change_token: token,
            markers,
            source_app,
            source_bundle_id,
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
        let mut guard = self.state.lock().expect("memory backend lock");
        guard.token += 1;
        let token = guard.token;
        guard.snapshot = Some(ClipboardSnapshot {
            change_token: token,
            markers,
            source_app,
            source_bundle_id,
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
            payload: Some(ClipboardPayload::Image {
                bytes: png_bytes.to_vec(),
                mime: "image/png".to_string(),
            }),
        });
        Ok(())
    }
}
