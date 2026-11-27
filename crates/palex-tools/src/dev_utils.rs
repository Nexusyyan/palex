//! 100% offline developer and text utilities (`uuid`, `b64`, `url`, `jwt`,
//! `sha256`, `json`, `pw`) with automatic clipboard fallback and concealed
//! CSPRNG password copying (`record_history: false`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use palex_plugin_api::{
    DetailView, ExecuteContext, HostContext, HostEffect, IconRef, PaletteAction, PaletteBadge,
    PastelTone, PluginError, ProviderCategory, ProviderHealth, ProviderManifest,
    ProviderResultItem, QueryPolicy, RiskLevel, SearchContext, SearchProvider, TriggerRule,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use url::form_urlencoded;
use uuid::Uuid;

/// Canonical provider ID for [`DevUtilsProvider`].
pub const DEV_UTILS_PROVIDER_ID: &str = "builtin.dev_utils";

/// Default generated password length when omitted (`pw`).
pub const DEFAULT_PASSWORD_LEN: usize = 20;

/// Minimum allowed generated password length.
pub const MIN_PASSWORD_LEN: usize = 8;

/// Maximum allowed generated password length.
pub const MAX_PASSWORD_LEN: usize = 128;

const UPPER_CHARS: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ";
const LOWER_CHARS: &[u8] = b"abcdefghijkmnopqrstuvwxyz";
const DIGIT_CHARS: &[u8] = b"23456789";
const SYMBOL_CHARS: &[u8] = b"!@#$%^&*-_=+?";
const FULL_PASSWORD_ALPHABET: &[u8] =
    b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789!@#$%^&*-_=+?";

/// Offline decoded JWT header, payload, and expiration inspection.
#[derive(Debug, Clone, PartialEq)]
pub struct DecodedJwt {
    pub alg: Option<String>,
    pub header: serde_json::Value,
    pub payload: serde_json::Value,
    pub exp_secs: Option<i64>,
    pub is_expired: Option<bool>,
    pub pretty_combined: String,
    pub pretty_payload: String,
}

/// Decodes a JWT string completely offline (base64url header & payload + `exp` check).
///
/// Never performs network I/O or signature key fetches.
pub fn decode_jwt_offline(token: &str, now_secs: i64) -> Result<DecodedJwt, String> {
    let cleaned = token.trim().strip_prefix("Bearer ").unwrap_or(token.trim());
    let parts: Vec<&str> = cleaned.split('.').collect();
    if parts.len() != 3 || parts[0].is_empty() || parts[1].is_empty() {
        return Err("expected 3 dot-separated JWT segments (header.payload.signature)".to_string());
    }

    let header_bytes = decode_base64url_segment(parts[0])
        .map_err(|e| format!("invalid JWT header base64url: {e}"))?;
    let payload_bytes = decode_base64url_segment(parts[1])
        .map_err(|e| format!("invalid JWT payload base64url: {e}"))?;

    let header: serde_json::Value = serde_json::from_slice(&header_bytes)
        .map_err(|e| format!("invalid JWT header JSON: {e}"))?;
    let payload: serde_json::Value = serde_json::from_slice(&payload_bytes)
        .map_err(|e| format!("invalid JWT payload JSON: {e}"))?;

    let alg = header
        .get("alg")
        .and_then(serde_json::Value::as_str)
        .map(ToString::to_string);

    let exp_secs = payload.get("exp").and_then(serde_json::Value::as_i64);
    let is_expired = exp_secs.map(|exp| exp <= now_secs);

    let pretty_header = serde_json::to_string_pretty(&header).unwrap_or_else(|_| "{}".to_string());
    let pretty_payload =
        serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string());
    let exp_line = match (exp_secs, is_expired) {
        (Some(exp), Some(true)) => format!("Status: EXPIRED (exp={exp})"),
        (Some(exp), Some(false)) => format!("Status: VALID (exp={exp}, {}s remaining)", exp - now_secs),
        _ => "Status: No exp claim".to_string(),
    };

    let pretty_combined = format!(
        "{exp_line}\n\n// Header\n{pretty_header}\n\n// Payload\n{pretty_payload}"
    );

    Ok(DecodedJwt {
        alg,
        header,
        payload,
        exp_secs,
        is_expired,
        pretty_combined,
        pretty_payload,
    })
}

fn decode_base64url_segment(segment: &str) -> Result<Vec<u8>, base64::DecodeError> {
    let trimmed = segment.trim_end_matches('=');
    URL_SAFE_NO_PAD
        .decode(trimmed)
        .or_else(|_| STANDARD_NO_PAD.decode(trimmed))
}

/// Generates a cryptographically secure random password using `getrandom::fill`
/// with unbiased rejection sampling and guaranteed character-class diversity.
///
/// Length is strictly clamped to `8..=128`.
pub fn generate_password(requested_len: usize) -> Result<String, PluginError> {
    let len = requested_len.clamp(MIN_PASSWORD_LEN, MAX_PASSWORD_LEN);
    let mut chars = Vec::with_capacity(len);

    // Guarantee at least one character from each class (upper, lower, digit, symbol).
    chars.push(pick_uniform_byte(UPPER_CHARS)?);
    chars.push(pick_uniform_byte(LOWER_CHARS)?);
    chars.push(pick_uniform_byte(DIGIT_CHARS)?);
    chars.push(pick_uniform_byte(SYMBOL_CHARS)?);

    while chars.len() < len {
        chars.push(pick_uniform_byte(FULL_PASSWORD_ALPHABET)?);
    }

    // CSPRNG Fisher-Yates shuffle.
    for i in (1..chars.len()).rev() {
        let j = random_index_below(i + 1)?;
        chars.swap(i, j);
    }

    String::from_utf8(chars)
        .map_err(|e| PluginError::Execution(format!("password UTF-8 error: {e}")))
}

fn pick_uniform_byte(alphabet: &[u8]) -> Result<u8, PluginError> {
    let idx = random_index_below(alphabet.len())?;
    Ok(alphabet[idx])
}

fn random_index_below(bound: usize) -> Result<usize, PluginError> {
    if bound <= 1 {
        return Ok(0);
    }
    let bound_u32 = u32::try_from(bound).unwrap_or(u32::MAX);
    let zone = u32::MAX - (u32::MAX % bound_u32);
    let mut buf = [0u8; 4];
    loop {
        getrandom::fill(&mut buf)
            .map_err(|e| PluginError::Execution(format!("OS CSPRNG error: {e}")))?;
        let sample = u32::from_le_bytes(buf);
        if sample < zone {
            return Ok((sample % bound_u32) as usize);
        }
    }
}

/// Computes lowercase SHA-256 hex digest of `input`.
pub fn sha256_hex(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Decodes a Base64 (standard or URL-safe, padded or unpadded) string into UTF-8.
pub fn try_decode_base64_utf8(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.len() < 4 || trimmed.contains(char::is_whitespace) {
        return None;
    }
    let bytes = STANDARD
        .decode(trimmed)
        .or_else(|_| STANDARD_NO_PAD.decode(trimmed))
        .or_else(|_| URL_SAFE.decode(trimmed))
        .or_else(|_| URL_SAFE_NO_PAD.decode(trimmed))
        .ok()?;
    if bytes.is_empty() {
        return None;
    }
    let decoded = String::from_utf8(bytes).ok()?;
    if decoded.chars().all(|c| !c.is_control() || c.is_whitespace()) {
        Some(decoded)
    } else {
        None
    }
}

/// Percent-decodes a URL-encoded string (also decoding `+` as space).
pub fn try_url_decode(input: &str) -> Option<String> {
    if !input.contains('%') && !input.contains('+') {
        return None;
    }
    let decoded: String = form_urlencoded::parse(input.as_bytes())
        .map(|(k, v)| {
            if v.is_empty() && !input.contains('=') {
                k.into_owned()
            } else if v.is_empty() {
                format!("{k}=")
            } else {
                format!("{k}={v}")
            }
        })
        .collect::<Vec<_>>()
        .join("&");

    if decoded.is_empty() || decoded == input {
        // Fallback to raw percent-decoding for single values containing `=` or raw paths.
        percent_decode_raw(input).filter(|s| s != input)
    } else {
        Some(decoded)
    }
}

fn percent_decode_raw(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = hex_val(bytes[i + 1])?;
            let lo = hex_val(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Tier 1 100%-offline Developer & Text Utilities provider.
pub struct DevUtilsProvider {
    manifest: ProviderManifest,
    enabled: AtomicBool,
}

impl DevUtilsProvider {
    /// Creates a new `DevUtilsProvider`.
    pub fn new(enabled: bool) -> Self {
        Self {
            manifest: ProviderManifest {
                id: DEV_UTILS_PROVIDER_ID.to_string(),
                name: "Dev Utils".to_string(),
                description:
                    "Offline UUID v4/v7, Base64, URL encode/decode, JWT inspector, SHA-256, JSON format, and CSPRNG password generator."
                        .to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                triggers: vec![TriggerRule::Prefix(vec![
                    "uuid".to_string(),
                    "b64".to_string(),
                    "url".to_string(),
                    "jwt".to_string(),
                    "sha256".to_string(),
                    "json".to_string(),
                    "pw".to_string(),
                ])],
                policy: QueryPolicy::Instant,
                timeout_ms: 150,
                permissions: vec!["clipboard:read".to_string()],
                settings_schema: Vec::new(),
            },
            enabled: AtomicBool::new(enabled),
        }
    }

    /// Enables or disables this provider at runtime.
    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Release);
    }

    /// Returns whether this provider is currently enabled.
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }
}

impl Default for DevUtilsProvider {
    fn default() -> Self {
        Self::new(true)
    }
}

fn parse_dev_command(ctx: &SearchContext) -> Option<(String, &str)> {
    if let Some(scope) = ctx.active_scope.as_deref() {
        let kw = scope.trim().to_ascii_lowercase();
        if is_dev_keyword(&kw) {
            return Some((kw, ctx.scoped_query.trim()));
        }
    }
    let raw = ctx.raw_query.trim();
    if raw.is_empty() {
        return None;
    }
    let (first, rest) = match raw.split_once(char::is_whitespace) {
        Some((f, r)) => (f, r.trim()),
        None => (raw, ""),
    };
    let kw = first.to_ascii_lowercase();
    if is_dev_keyword(&kw) {
        Some((kw, rest))
    } else {
        None
    }
}

fn is_dev_keyword(kw: &str) -> bool {
    matches!(kw, "uuid" | "b64" | "url" | "jwt" | "sha256" | "json" | "pw")
}

fn resolve_arg_or_clipboard(inline_arg: &str, host: &dyn HostContext) -> Option<(String, bool)> {
    let trimmed = inline_arg.trim();
    if !trimmed.is_empty() {
        return Some((trimmed.to_string(), false));
    }
    host.latest_clipboard_text()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(|s| (s, true))
}

#[allow(clippy::too_many_arguments)]
fn make_copy_item(
    id: String,
    title: String,
    subtitle: String,
    badge_label: &str,
    tone: PastelTone,
    score: u32,
    copy_text: String,
    record_history: bool,
    preview: Option<DetailView>,
) -> ProviderResultItem {
    ProviderResultItem {
        id,
        provider_id: DEV_UTILS_PROVIDER_ID.to_string(),
        title,
        subtitle,
        category: ProviderCategory::Command,
        badge: Some(PaletteBadge {
            label: badge_label.to_string(),
            tone,
        }),
        score,
        match_indices: Vec::new(),
        icon: Some(IconRef::Builtin {
            name: "code".to_string(),
            tone: Some(tone),
        }),
        actions: vec![PaletteAction {
            id: "copy".to_string(),
            label: if record_history {
                "Copy Result".to_string()
            } else {
                "Copy Concealed".to_string()
            },
            shortcut_hint: Some("Enter".to_string()),
            is_default: true,
            risk: RiskLevel::Normal,
        }],
        preview,
        payload: Some(json!({
            "copyText": copy_text,
            "recordHistory": record_history,
        })),
        highlight_card: false,
        risk: RiskLevel::Normal,
    }
}

fn now_epoch_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

#[async_trait]
impl SearchProvider for DevUtilsProvider {
    fn manifest(&self) -> &ProviderManifest {
        &self.manifest
    }

    async fn search(
        &self,
        ctx: &SearchContext,
        host: &dyn HostContext,
    ) -> Result<Vec<ProviderResultItem>, PluginError> {
        if !self.is_enabled() {
            return Ok(Vec::new());
        }

        let Some((cmd, inline_arg)) = parse_dev_command(ctx) else {
            return Ok(Vec::new());
        };

        let mut items = Vec::new();

        match cmd.as_str() {
            "uuid" => {
                let v4 = Uuid::new_v4().to_string();
                let v7 = Uuid::now_v7().to_string();
                items.push(make_copy_item(
                    "dev:uuid:v4".to_string(),
                    v4.clone(),
                    "Random UUID v4 -- Enter to copy".to_string(),
                    "UUID v4",
                    PastelTone::Teal,
                    960,
                    v4,
                    true,
                    None,
                ));
                items.push(make_copy_item(
                    "dev:uuid:v7".to_string(),
                    v7.clone(),
                    "Time-ordered UUID v7 -- Enter to copy".to_string(),
                    "UUID v7",
                    PastelTone::Sky,
                    950,
                    v7,
                    true,
                    None,
                ));
            }
            "b64" => {
                let Some((input, from_clip)) = resolve_arg_or_clipboard(inline_arg, host) else {
                    return Ok(Vec::new());
                };
                let src_note = if from_clip { " (from clipboard)" } else { "" };
                if let Some(decoded) = try_decode_base64_utf8(&input) {
                    items.push(make_copy_item(
                        "dev:b64:decode".to_string(),
                        decoded.clone(),
                        format!("Base64 Decode{src_note}"),
                        "B64 Decode",
                        PastelTone::Sage,
                        960,
                        decoded.clone(),
                        true,
                        Some(DetailView::RichText {
                            title: "Base64 Decoded".to_string(),
                            subtitle: Some(format!("{} bytes{src_note}", decoded.len())),
                            body: decoded,
                            mono: true,
                            badges: vec![PaletteBadge {
                                label: "Base64".to_string(),
                                tone: PastelTone::Sage,
                            }],
                        }),
                    ));
                }
                let encoded = STANDARD.encode(input.as_bytes());
                items.push(make_copy_item(
                    "dev:b64:encode".to_string(),
                    encoded.clone(),
                    format!("Base64 Encode{src_note}"),
                    "B64 Encode",
                    PastelTone::Teal,
                    940,
                    encoded.clone(),
                    true,
                    Some(DetailView::RichText {
                        title: "Base64 Encoded".to_string(),
                        subtitle: Some(format!("{} chars{src_note}", encoded.len())),
                        body: encoded,
                        mono: true,
                        badges: vec![PaletteBadge {
                            label: "Base64".to_string(),
                            tone: PastelTone::Teal,
                        }],
                    }),
                ));
            }
            "url" => {
                let Some((input, from_clip)) = resolve_arg_or_clipboard(inline_arg, host) else {
                    return Ok(Vec::new());
                };
                let src_note = if from_clip { " (from clipboard)" } else { "" };
                if let Some(decoded) = try_url_decode(&input) {
                    items.push(make_copy_item(
                        "dev:url:decode".to_string(),
                        decoded.clone(),
                        format!("URL Decode{src_note}"),
                        "URL Decode",
                        PastelTone::Sage,
                        960,
                        decoded,
                        true,
                        None,
                    ));
                }
                let encoded: String =
                    form_urlencoded::byte_serialize(input.as_bytes()).collect();
                items.push(make_copy_item(
                    "dev:url:encode".to_string(),
                    encoded.clone(),
                    format!("URL Encode{src_note}"),
                    "URL Encode",
                    PastelTone::Sky,
                    940,
                    encoded,
                    true,
                    None,
                ));
            }
            "jwt" => {
                let Some((input, from_clip)) = resolve_arg_or_clipboard(inline_arg, host) else {
                    return Ok(Vec::new());
                };
                let src_note = if from_clip { " (from clipboard)" } else { "" };
                match decode_jwt_offline(&input, now_epoch_secs()) {
                    Ok(decoded) => {
                        let (exp_label, exp_tone) = match decoded.is_expired {
                            Some(true) => ("Expired", PastelTone::Rose),
                            Some(false) => ("Valid", PastelTone::Sage),
                            None => ("No exp", PastelTone::Gray),
                        };
                        let mut badges = vec![PaletteBadge {
                            label: exp_label.to_string(),
                            tone: exp_tone,
                        }];
                        if let Some(alg) = &decoded.alg {
                            badges.push(PaletteBadge {
                                label: alg.clone(),
                                tone: PastelTone::Lilac,
                            });
                        }
                        let title = format!(
                            "JWT ({exp_label}{})",
                            decoded
                                .alg
                                .as_deref()
                                .map(|a| format!(", {a}"))
                                .unwrap_or_default()
                        );
                        items.push(make_copy_item(
                            "dev:jwt:inspect".to_string(),
                            title,
                            format!("Offline JWT inspector{src_note} -- Enter to copy payload JSON"),
                            exp_label,
                            exp_tone,
                            965,
                            decoded.pretty_payload.clone(),
                            true,
                            Some(DetailView::RichText {
                                title: "JWT Inspector (Offline)".to_string(),
                                subtitle: Some(format!("Never sent over network{src_note}")),
                                body: decoded.pretty_combined,
                                mono: true,
                                badges,
                            }),
                        ));
                    }
                    Err(err) => {
                        items.push(make_copy_item(
                            "dev:jwt:invalid".to_string(),
                            "Invalid JWT Token".to_string(),
                            format!("{err}{src_note}"),
                            "Invalid",
                            PastelTone::Rose,
                            900,
                            err.clone(),
                            true,
                            Some(DetailView::RichText {
                                title: "JWT Parse Error".to_string(),
                                subtitle: None,
                                body: err,
                                mono: true,
                                badges: vec![PaletteBadge {
                                    label: "Invalid".to_string(),
                                    tone: PastelTone::Rose,
                                }],
                            }),
                        ));
                    }
                }
            }
            "sha256" => {
                let Some((input, from_clip)) = resolve_arg_or_clipboard(inline_arg, host) else {
                    return Ok(Vec::new());
                };
                let src_note = if from_clip { " (from clipboard)" } else { "" };
                let digest = sha256_hex(&input);
                items.push(make_copy_item(
                    "dev:sha256".to_string(),
                    digest.clone(),
                    format!("SHA-256 hex digest{src_note} ({} input bytes)", input.len()),
                    "SHA-256",
                    PastelTone::Lilac,
                    960,
                    digest.clone(),
                    true,
                    Some(DetailView::RichText {
                        title: "SHA-256 Digest".to_string(),
                        subtitle: Some(format!("{} input bytes{src_note}", input.len())),
                        body: digest,
                        mono: true,
                        badges: vec![PaletteBadge {
                            label: "SHA-256".to_string(),
                            tone: PastelTone::Lilac,
                        }],
                    }),
                ));
            }
            "json" => {
                let Some((input, from_clip)) = resolve_arg_or_clipboard(inline_arg, host) else {
                    return Ok(Vec::new());
                };
                let src_note = if from_clip { " (from clipboard)" } else { "" };
                match serde_json::from_str::<serde_json::Value>(&input) {
                    Ok(val) => {
                        let pretty = serde_json::to_string_pretty(&val).unwrap_or_default();
                        let minified = serde_json::to_string(&val).unwrap_or_default();
                        items.push(make_copy_item(
                            "dev:json:pretty".to_string(),
                            "Format Pretty JSON".to_string(),
                            format!("Valid JSON ({} bytes){src_note} -- Enter to copy pretty", pretty.len()),
                            "Valid JSON",
                            PastelTone::Sage,
                            965,
                            pretty.clone(),
                            true,
                            Some(DetailView::RichText {
                                title: "Formatted JSON".to_string(),
                                subtitle: Some(format!("Valid JSON{src_note}")),
                                body: pretty,
                                mono: true,
                                badges: vec![PaletteBadge {
                                    label: "Valid".to_string(),
                                    tone: PastelTone::Sage,
                                }],
                            }),
                        ));
                        items.push(make_copy_item(
                            "dev:json:minify".to_string(),
                            "Minify JSON".to_string(),
                            format!("Compact single-line JSON ({} bytes){src_note}", minified.len()),
                            "Minify",
                            PastelTone::Sand,
                            945,
                            minified.clone(),
                            true,
                            Some(DetailView::RichText {
                                title: "Minified JSON".to_string(),
                                subtitle: Some(format!("{} bytes{src_note}", minified.len())),
                                body: minified,
                                mono: true,
                                badges: vec![PaletteBadge {
                                    label: "Compact".to_string(),
                                    tone: PastelTone::Sand,
                                }],
                            }),
                        ));
                    }
                    Err(err) => {
                        let msg = err.to_string();
                        items.push(make_copy_item(
                            "dev:json:invalid".to_string(),
                            "Invalid JSON".to_string(),
                            format!("{msg}{src_note}"),
                            "Invalid JSON",
                            PastelTone::Rose,
                            920,
                            msg.clone(),
                            true,
                            Some(DetailView::RichText {
                                title: "JSON Validation Error".to_string(),
                                subtitle: Some(format!("Syntax error{src_note}")),
                                body: msg,
                                mono: true,
                                badges: vec![PaletteBadge {
                                    label: "Error".to_string(),
                                    tone: PastelTone::Rose,
                                }],
                            }),
                        ));
                    }
                }
            }
            "pw" => {
                let requested = inline_arg
                    .trim()
                    .parse::<usize>()
                    .unwrap_or(DEFAULT_PASSWORD_LEN);
                let len = requested.clamp(MIN_PASSWORD_LEN, MAX_PASSWORD_LEN);
                let password = generate_password(len)?;
                items.push(make_copy_item(
                    format!("dev:pw:{len}"),
                    password.clone(),
                    format!(
                        "CSPRNG {len}-char password -- Enter copies concealed (not saved to clipboard history)"
                    ),
                    "Secret",
                    PastelTone::Rose,
                    970,
                    password,
                    false,
                    None,
                ));
            }
            _ => {}
        }

        if ctx.limit > 0 && items.len() > ctx.limit {
            items.truncate(ctx.limit);
        }
        Ok(items)
    }

    async fn execute(
        &self,
        ctx: &ExecuteContext,
        _host: &dyn HostContext,
    ) -> Result<HostEffect, PluginError> {
        let text = ctx
            .payload
            .get("copyText")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| PluginError::InvalidInput("missing dev_utils copyText".to_string()))?;

        let record_history = ctx
            .payload
            .get("recordHistory")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true);

        let message = if record_history {
            "Copied result".to_string()
        } else {
            format!(
                "Copied {}-char password (concealed from history)",
                text.len()
            )
        };

        Ok(HostEffect::CopyText {
            text: text.to_string(),
            record_history,
            message,
        })
    }

    async fn health(&self, _host: &dyn HostContext) -> ProviderHealth {
        if !self.is_enabled() {
            return ProviderHealth::Disabled;
        }
        ProviderHealth::Ready {
            detail: Some("Offline utilities: uuid, b64, url, jwt, sha256, json, pw".to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_clamped_csprng_passwords_with_all_classes() {
        let p_min = generate_password(2).expect("clamped min");
        assert_eq!(p_min.len(), MIN_PASSWORD_LEN);

        let p_max = generate_password(500).expect("clamped max");
        assert_eq!(p_max.len(), MAX_PASSWORD_LEN);

        let p_default = generate_password(DEFAULT_PASSWORD_LEN).expect("default len");
        assert_eq!(p_default.len(), DEFAULT_PASSWORD_LEN);
        assert!(p_default.bytes().any(|b| UPPER_CHARS.contains(&b)));
        assert!(p_default.bytes().any(|b| LOWER_CHARS.contains(&b)));
        assert!(p_default.bytes().any(|b| DIGIT_CHARS.contains(&b)));
        assert!(p_default.bytes().any(|b| SYMBOL_CHARS.contains(&b)));
    }

    #[test]
    fn decodes_jwt_offline_and_checks_expiration() {
        let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"HS256","typ":"JWT"}"#);
        let payload = URL_SAFE_NO_PAD.encode(r#"{"sub":"42","exp":1700001000}"#);
        let token = format!("{header}.{payload}.sig_placeholder");

        let valid = decode_jwt_offline(&token, 1_700_000_000).expect("valid jwt");
        assert_eq!(valid.alg.as_deref(), Some("HS256"));
        assert_eq!(valid.is_expired, Some(false));
        assert!(valid.pretty_payload.contains("\"sub\": \"42\""));

        let expired = decode_jwt_offline(&token, 1_700_002_000).expect("expired jwt");
        assert_eq!(expired.is_expired, Some(true));
    }

    #[test]
    fn hashes_sha256_and_roundtrips_base64_and_url() {
        assert_eq!(
            sha256_hex("hello"),
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
        assert_eq!(
            try_decode_base64_utf8("aGVsbG8gd29ybGQ="),
            Some("hello world".to_string())
        );
        assert_eq!(
            try_url_decode("hello%20world%21"),
            Some("hello world!".to_string())
        );
    }
}
