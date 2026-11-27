//! Cross-platform clipboard capture, privacy filtering, and disk blob storage.

use palex_protocol::{MACOS_CONCEALED_MARKERS, WINDOWS_CONCEALED_FORMATS};

/// Returns true if any OS clipboard marker indicates concealed or transient content.
pub fn is_concealed_marker(marker: &str) -> bool {
    MACOS_CONCEALED_MARKERS.contains(&marker) || WINDOWS_CONCEALED_FORMATS.contains(&marker)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_concealed_clipboard_markers() {
        assert!(is_concealed_marker("org.nspasteboard.ConcealedType"));
        assert!(is_concealed_marker("ExcludeClipboardContentFromMonitorProcessing"));
        assert!(!is_concealed_marker("public.utf8-plain-text"));
    }
}
