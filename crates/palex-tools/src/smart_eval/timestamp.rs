//! Pure-Rust timestamp, ISO-8601 civil date (Howard Hinnant algorithm), and
//! fixed-offset timezone evaluator with zero external date-time dependencies.

use std::time::{SystemTime, UNIX_EPOCH};

use palex_plugin_api::{
    DetailView, IconRef, PaletteAction, PaletteBadge, PastelTone, ProviderCategory,
    ProviderResultItem, RiskLevel,
};
use serde_json::json;

/// Named timezone offset in minutes relative to UTC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TzOffset {
    pub label: &'static str,
    pub minutes: i32,
}

/// Looks up a common timezone abbreviation (e.g. `UTC`, `CST`, `PST`, `JST`, `CET`).
pub fn lookup_timezone(raw: &str) -> Option<TzOffset> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "UTC" | "Z" => Some(TzOffset {
            label: "UTC",
            minutes: 0,
        }),
        "GMT" => Some(TzOffset {
            label: "GMT",
            minutes: 0,
        }),
        "CST" => Some(TzOffset {
            label: "CST",
            minutes: 8 * 60,
        }),
        "HKT" => Some(TzOffset {
            label: "HKT",
            minutes: 8 * 60,
        }),
        "SGT" => Some(TzOffset {
            label: "SGT",
            minutes: 8 * 60,
        }),
        "BJT" => Some(TzOffset {
            label: "BJT",
            minutes: 8 * 60,
        }),
        "JST" => Some(TzOffset {
            label: "JST",
            minutes: 9 * 60,
        }),
        "KST" => Some(TzOffset {
            label: "KST",
            minutes: 9 * 60,
        }),
        "PST" => Some(TzOffset {
            label: "PST",
            minutes: -8 * 60,
        }),
        "PDT" => Some(TzOffset {
            label: "PDT",
            minutes: -7 * 60,
        }),
        "MST" => Some(TzOffset {
            label: "MST",
            minutes: -7 * 60,
        }),
        "MDT" => Some(TzOffset {
            label: "MDT",
            minutes: -6 * 60,
        }),
        "EST" => Some(TzOffset {
            label: "EST",
            minutes: -5 * 60,
        }),
        "EDT" => Some(TzOffset {
            label: "EDT",
            minutes: -4 * 60,
        }),
        "CET" => Some(TzOffset {
            label: "CET",
            minutes: 60,
        }),
        "CEST" => Some(TzOffset {
            label: "CEST",
            minutes: 120,
        }),
        "BST" => Some(TzOffset {
            label: "BST",
            minutes: 60,
        }),
        "IST" => Some(TzOffset {
            label: "IST",
            minutes: 5 * 60 + 30,
        }),
        "AEST" => Some(TzOffset {
            label: "AEST",
            minutes: 10 * 60,
        }),
        "AEDT" => Some(TzOffset {
            label: "AEDT",
            minutes: 11 * 60,
        }),
        _ => None,
    }
}

/// Howard Hinnant's `days_from_civil`: returns days relative to `1970-01-01`.
pub fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m_adj = if month > 2 { month - 3 } else { month + 9 } as u64;
    let doy = (153 * m_adj + 2) / 5 + u64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

/// Howard Hinnant's `civil_from_days`: converts days since `1970-01-01` into `(year, month, day)`.
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m as u32, d as u32)
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Formats `epoch_secs` at `offset_mins` as ISO-8601 (`YYYY-MM-DDTHH:MM:SSZ` or `+HH:MM`).
pub fn format_iso8601(epoch_secs: i64, offset_mins: i32) -> String {
    let adjusted = epoch_secs.saturating_add(i64::from(offset_mins) * 60);
    let days = adjusted.div_euclid(86_400);
    let secs_of_day = adjusted.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;

    let tz_suffix = if offset_mins == 0 {
        "Z".to_string()
    } else {
        let sign = if offset_mins >= 0 { '+' } else { '-' };
        let abs = offset_mins.abs();
        format!("{sign}{:02}:{:02}", abs / 60, abs % 60)
    };

    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}{tz_suffix}")
}

/// Best-effort local UTC offset in minutes without `chrono` or unsafe FFI.
///
/// Reads the POSIX TZ footer from `/etc/localtime` on Unix when available and
/// falls back cleanly to `0` (UTC) on unsupported platforms.
pub fn detect_local_offset_minutes() -> i32 {
    #[cfg(unix)]
    {
        if let Ok(bytes) = std::fs::read("/etc/localtime")
            && let Some(mins) = parse_tzif_posix_offset(&bytes)
        {
            return mins;
        }
    }
    0
}

#[cfg(unix)]
fn parse_tzif_posix_offset(bytes: &[u8]) -> Option<i32> {
    if !bytes.starts_with(b"TZif") {
        return None;
    }
    // TZif v2/v3 appends `\n<POSIX-TZ>\n` at the end of the file.
    let without_trailing = bytes.strip_suffix(b"\n")?;
    let nl_pos = without_trailing.iter().rposition(|&b| b == b'\n')?;
    let posix = std::str::from_utf8(&without_trailing[nl_pos + 1..]).ok()?;
    parse_posix_tz_std_offset(posix)
}

#[cfg(any(unix, test))]
fn parse_posix_tz_std_offset(posix: &str) -> Option<i32> {
    // Example POSIX strings: "CST-8", "UTC0", "PST8PDT,M3.2.0,M11.1.0", "<+08>-8"
    let s = posix.trim();
    if s.is_empty() {
        return None;
    }
    let rest = if let Some(after_lt) = s.strip_prefix('<') {
        let end = after_lt.find('>')?;
        &after_lt[end + 1..]
    } else {
        let end = s
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(s.len());
        &s[end..]
    };
    if rest.is_empty() {
        return None;
    }
    // POSIX sign convention is inverted relative to ISO-8601: "CST-8" means UTC+08:00.
    let (posix_sign, digits_start) = match rest.as_bytes()[0] {
        b'+' => (1, 1),
        b'-' => (-1, 1),
        b'0'..=b'9' => (1, 0),
        _ => return None,
    };
    let tail = &rest[digits_start..];
    let mut parts = tail.split(':');
    let hours_str = parts.next()?;
    let h_end = hours_str
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(hours_str.len());
    if h_end == 0 {
        return None;
    }
    let hours: i32 = hours_str[..h_end].parse().ok()?;
    let mins: i32 = if h_end == hours_str.len() {
        if let Some(m_raw) = parts.next() {
            let m_end = m_raw
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(m_raw.len());
            if m_end > 0 {
                m_raw[..m_end].parse().ok()?
            } else {
                0
            }
        } else {
            0
        }
    } else {
        0
    };
    let iso_mins = -posix_sign * (hours * 60 + mins);
    if (-14 * 60..=14 * 60).contains(&iso_mins) {
        Some(iso_mins)
    } else {
        None
    }
}

/// Evaluated timestamp / timezone conversion result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimestampEval {
    pub title: String,
    pub subtitle: String,
    pub copy_primary: String,
    pub copy_secondary: String,
    pub detail_body: String,
    pub badge_label: &'static str,
}

/// Evaluates a timestamp or timezone query using the current system clock.
pub fn evaluate_timestamp(input: &str) -> Option<TimestampEval> {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0);
    evaluate_timestamp_at(input, now_ms, detect_local_offset_minutes())
}

/// Deterministic clock variant of [`evaluate_timestamp`] for unit tests.
pub fn evaluate_timestamp_at(
    input: &str,
    now_ms: i64,
    local_offset_mins: i32,
) -> Option<TimestampEval> {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let now_secs = now_ms.div_euclid(1000);

    // 1. Direct "now" / "utc" / "timestamp" / "unix" keywords.
    if matches!(lower.as_str(), "now" | "timestamp" | "unix") {
        let utc_iso = format_iso8601(now_secs, 0);
        let local_iso = format_iso8601(now_secs, local_offset_mins);
        let title = if lower == "now" {
            local_iso.clone()
        } else {
            now_secs.to_string()
        };
        let subtitle = format!("Unix: {now_secs}s | UTC: {utc_iso}");
        let detail_body = format!(
            "Local:      {local_iso}\nUTC:        {utc_iso}\nEpoch (s):  {now_secs}\nEpoch (ms): {now_ms}"
        );
        return Some(TimestampEval {
            title: title.clone(),
            subtitle,
            copy_primary: title,
            copy_secondary: now_secs.to_string(),
            detail_body,
            badge_label: "Time",
        });
    }

    if lower == "utc" {
        let utc_iso = format_iso8601(now_secs, 0);
        let subtitle = format!("Unix: {now_secs}s | {now_ms}ms");
        let detail_body = format!(
            "UTC:        {utc_iso}\nEpoch (s):  {now_secs}\nEpoch (ms): {now_ms}"
        );
        return Some(TimestampEval {
            title: utc_iso.clone(),
            subtitle,
            copy_primary: utc_iso,
            copy_secondary: now_secs.to_string(),
            detail_body,
            badge_label: "UTC",
        });
    }

    let tokens: Vec<&str> = trimmed.split_whitespace().collect();

    // 2. "now in <TZ>" / "now to <TZ>" / "utc to <TZ>" / "time in <TZ>" / "time <TZ>"
    if let Some(eval) = parse_now_in_tz(&tokens, now_secs, now_ms) {
        return Some(eval);
    }

    // 3. "HH:MM <SRC_TZ> to <DST_TZ>" (using today's UTC date)
    if let Some(eval) = parse_time_tz_conversion(&tokens, now_secs) {
        return Some(eval);
    }

    // 4. 10-digit Unix seconds or 13-digit Unix milliseconds (with optional `to/in <TZ>`)
    if let Some(eval) = parse_unix_epoch(&tokens, local_offset_mins) {
        return Some(eval);
    }

    // 5. ISO-8601 date (`YYYY-MM-DD`, `YYYY-MM-DDTHH:MM:SSZ`, `YYYY-MM-DD HH:MM[:SS] [TZ]`)
    if let Some(eval) = parse_iso_date_query(trimmed, local_offset_mins) {
        return Some(eval);
    }

    None
}

fn parse_now_in_tz(tokens: &[&str], now_secs: i64, now_ms: i64) -> Option<TimestampEval> {
    let target_tok = match tokens {
        [head, sep, tz]
            if matches!(
                head.to_ascii_lowercase().as_str(),
                "now" | "utc" | "time"
            ) && matches!(sep.to_ascii_lowercase().as_str(), "in" | "to" | "->") =>
        {
            *tz
        }
        [head, tz]
            if matches!(head.to_ascii_lowercase().as_str(), "now" | "time") =>
        {
            *tz
        }
        _ => return None,
    };

    let tz = lookup_timezone(target_tok)?;
    let formatted = format_iso8601(now_secs, tz.minutes);
    let utc_iso = format_iso8601(now_secs, 0);
    Some(TimestampEval {
        title: format!("{formatted} ({})", tz.label),
        subtitle: format!("UTC: {utc_iso} | Unix: {now_secs}"),
        copy_primary: formatted.clone(),
        copy_secondary: now_secs.to_string(),
        detail_body: format!(
            "{}:        {formatted}\nUTC:        {utc_iso}\nEpoch (s):  {now_secs}\nEpoch (ms): {now_ms}",
            tz.label
        ),
        badge_label: tz.label,
    })
}

fn parse_time_tz_conversion(tokens: &[&str], now_secs: i64) -> Option<TimestampEval> {
    let (time_tok, src_tok, dst_tok) = match tokens {
        [time, src, sep, dst]
            if matches!(sep.to_ascii_lowercase().as_str(), "to" | "in" | "->") =>
        {
            (*time, *src, *dst)
        }
        _ => return None,
    };

    let (hour, minute, second) = parse_hms(time_tok)?;
    let src_tz = lookup_timezone(src_tok)?;
    let dst_tz = lookup_timezone(dst_tok)?;

    let local_now = now_secs + i64::from(src_tz.minutes) * 60;
    let days = local_now.div_euclid(86_400);
    let src_epoch = days * 86_400 + i64::from(hour) * 3600 + i64::from(minute) * 60
        + i64::from(second)
        - i64::from(src_tz.minutes) * 60;

    let src_iso = format_iso8601(src_epoch, src_tz.minutes);
    let dst_iso = format_iso8601(src_epoch, dst_tz.minutes);
    let dst_time_short = dst_iso.get(11..16).unwrap_or(&dst_iso);

    Some(TimestampEval {
        title: format!("{dst_time_short} {}", dst_tz.label),
        subtitle: format!("{time_tok} {} -> {dst_iso} ({})", src_tz.label, dst_tz.label),
        copy_primary: dst_iso.clone(),
        copy_secondary: src_epoch.to_string(),
        detail_body: format!(
            "Source ({}): {src_iso}\nTarget ({}): {dst_iso}\nEpoch (s):   {src_epoch}",
            src_tz.label, dst_tz.label
        ),
        badge_label: "TZ",
    })
}

fn parse_unix_epoch(tokens: &[&str], local_offset_mins: i32) -> Option<TimestampEval> {
    let (raw_num, target_tz) = match tokens {
        [num] => (*num, None),
        [num, sep, tz]
            if matches!(sep.to_ascii_lowercase().as_str(), "to" | "in" | "->") =>
        {
            (*num, Some(lookup_timezone(tz)?))
        }
        [num, tz] => (*num, Some(lookup_timezone(tz)?)),
        _ => return None,
    };

    if !raw_num.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }

    let (secs, ms_part, unit_label) = match raw_num.len() {
        10 => {
            let secs: i64 = raw_num.parse().ok()?;
            (secs, 0i64, "Unix seconds")
        }
        13 => {
            let ms: i64 = raw_num.parse().ok()?;
            (ms.div_euclid(1000), ms.rem_euclid(1000), "Unix milliseconds")
        }
        _ => return None,
    };

    let utc_iso = format_iso8601(secs, 0);
    let (display_iso, display_label) = if let Some(tz) = target_tz {
        (format_iso8601(secs, tz.minutes), tz.label)
    } else if local_offset_mins != 0 {
        (format_iso8601(secs, local_offset_mins), "Local")
    } else {
        (utc_iso.clone(), "UTC")
    };

    let detail_body = format!(
        "Input:      {raw_num} ({unit_label})\n{display_label}:      {display_iso}\nUTC:        {utc_iso}\nEpoch (s):  {secs}\nEpoch (ms): {}",
        secs.saturating_mul(1000).saturating_add(ms_part)
    );

    Some(TimestampEval {
        title: display_iso.clone(),
        subtitle: format!("{unit_label} | UTC: {utc_iso}"),
        copy_primary: display_iso,
        copy_secondary: utc_iso,
        detail_body,
        badge_label: "Epoch",
    })
}

fn parse_iso_date_query(input: &str, local_offset_mins: i32) -> Option<TimestampEval> {
    // Support:
    // - "2025-01-15"
    // - "2025-01-15T12:30:00Z"
    // - "2025-01-15 12:30:00"
    // - "2025-01-15 12:30 UTC to CST"
    let bytes = input.as_bytes();
    if bytes.len() < 10
        || !bytes[..10].is_ascii()
        || bytes[4] != b'-'
        || bytes[7] != b'-'
    {
        return None;
    }
    let year: i64 = input[0..4].parse().ok()?;
    let month: u32 = input[5..7].parse().ok()?;
    let day: u32 = input[8..10].parse().ok()?;
    if !(1..=12).contains(&month) {
        return None;
    }
    let max_day = days_in_month(year, month);
    if day == 0 || day > max_day {
        return None;
    }

    let rest = input[10..].trim();
    let mut hour = 0u32;
    let mut minute = 0u32;
    let mut second = 0u32;
    let mut src_offset_mins = 0i32;
    let mut dst_tz: Option<TzOffset> = None;

    if !rest.is_empty() {
        let stripped = rest
            .strip_prefix('T')
            .or_else(|| rest.strip_prefix('t'))
            .unwrap_or(rest)
            .trim();
        let parts: Vec<&str> = stripped.split_whitespace().collect();
        match parts.as_slice() {
            [time_and_z] => {
                let time_only = time_and_z
                    .strip_suffix('Z')
                    .or_else(|| time_and_z.strip_suffix('z'))
                    .unwrap_or(time_and_z);
                (hour, minute, second) = parse_hms(time_only)?;
            }
            [time_tok, tz_tok] => {
                (hour, minute, second) = parse_hms(time_tok)?;
                src_offset_mins = lookup_timezone(tz_tok)?.minutes;
            }
            [time_tok, src_tok, sep, dst_tok]
                if matches!(sep.to_ascii_lowercase().as_str(), "to" | "in" | "->") =>
            {
                (hour, minute, second) = parse_hms(time_tok)?;
                src_offset_mins = lookup_timezone(src_tok)?.minutes;
                dst_tz = Some(lookup_timezone(dst_tok)?);
            }
            _ => return None,
        }
    }

    let days = days_from_civil(year, month, day);
    let epoch_secs = days * 86_400 + i64::from(hour) * 3600 + i64::from(minute) * 60
        + i64::from(second)
        - i64::from(src_offset_mins) * 60;
    let epoch_ms = epoch_secs.saturating_mul(1000);
    let utc_iso = format_iso8601(epoch_secs, 0);

    if let Some(tz) = dst_tz {
        let target_iso = format_iso8601(epoch_secs, tz.minutes);
        return Some(TimestampEval {
            title: format!("{target_iso} ({})", tz.label),
            subtitle: format!("UTC: {utc_iso} | Unix: {epoch_secs}"),
            copy_primary: target_iso.clone(),
            copy_secondary: epoch_secs.to_string(),
            detail_body: format!(
                "Target ({}): {target_iso}\nUTC:         {utc_iso}\nEpoch (s):   {epoch_secs}\nEpoch (ms):  {epoch_ms}",
                tz.label
            ),
            badge_label: tz.label,
        });
    }

    let local_iso = format_iso8601(epoch_secs, local_offset_mins);
    Some(TimestampEval {
        title: epoch_secs.to_string(),
        subtitle: format!("Unix seconds | UTC: {utc_iso} | ms: {epoch_ms}"),
        copy_primary: epoch_secs.to_string(),
        copy_secondary: epoch_ms.to_string(),
        detail_body: format!(
            "UTC:        {utc_iso}\nLocal:      {local_iso}\nEpoch (s):  {epoch_secs}\nEpoch (ms): {epoch_ms}"
        ),
        badge_label: "Epoch",
    })
}

fn parse_hms(tok: &str) -> Option<(u32, u32, u32)> {
    let parts: Vec<&str> = tok.split(':').collect();
    let (h, m, s) = match parts.as_slice() {
        [h, m] => (h.parse::<u32>().ok()?, m.parse::<u32>().ok()?, 0u32),
        [h, m, s] => (
            h.parse::<u32>().ok()?,
            m.parse::<u32>().ok()?,
            s.parse::<u32>().ok()?,
        ),
        _ => return None,
    };
    if h < 24 && m < 60 && s < 60 {
        Some((h, m, s))
    } else {
        None
    }
}

/// Builds a highlight-card [`ProviderResultItem`] for a timestamp evaluation.
pub fn build_timestamp_item(provider_id: &str, eval: &TimestampEval) -> ProviderResultItem {
    ProviderResultItem {
        id: format!("smart_eval:time:{}", eval.copy_primary),
        provider_id: provider_id.to_string(),
        title: eval.title.clone(),
        subtitle: eval.subtitle.clone(),
        category: ProviderCategory::Calculator,
        badge: Some(PaletteBadge {
            label: eval.badge_label.to_string(),
            tone: PastelTone::Sky,
        }),
        score: 960,
        match_indices: Vec::new(),
        icon: Some(IconRef::Builtin {
            name: "clock".to_string(),
            tone: Some(PastelTone::Sky),
        }),
        actions: vec![
            PaletteAction {
                id: "copy_value".to_string(),
                label: "Copy Primary".to_string(),
                shortcut_hint: Some("Enter".to_string()),
                is_default: true,
                risk: RiskLevel::Normal,
            },
            PaletteAction {
                id: "copy_formatted".to_string(),
                label: "Copy Alternate".to_string(),
                shortcut_hint: Some("Shift+Enter".to_string()),
                is_default: false,
                risk: RiskLevel::Normal,
            },
        ],
        preview: Some(DetailView::RichText {
            title: eval.title.clone(),
            subtitle: Some(eval.subtitle.clone()),
            body: eval.detail_body.clone(),
            mono: true,
            badges: vec![PaletteBadge {
                label: eval.badge_label.to_string(),
                tone: PastelTone::Sky,
            }],
        }),
        payload: Some(json!({
            "copyText": eval.copy_primary,
            "formattedText": eval.copy_secondary,
        })),
        highlight_card: true,
        risk: RiskLevel::Normal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_date_roundtrips_known_dates_including_leap_days() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(civil_from_days(0), (1970, 1, 1));

        assert_eq!(days_from_civil(2024, 2, 29), 19_782);
        assert_eq!(civil_from_days(19_782), (2024, 2, 29));

        assert_eq!(format_iso8601(1_700_000_000, 0), "2023-11-14T22:13:20Z");
        assert_eq!(
            format_iso8601(1_700_000_000, 480),
            "2023-11-15T06:13:20+08:00"
        );
    }

    #[test]
    fn evaluates_epoch_iso_now_and_timezones() {
        let now_ms = 1_700_000_000_000i64;

        let now_eval = evaluate_timestamp_at("now", now_ms, 480).expect("now");
        assert_eq!(now_eval.title, "2023-11-15T06:13:20+08:00");
        assert!(now_eval.subtitle.contains("1700000000"));

        let utc_eval = evaluate_timestamp_at("utc", now_ms, 480).expect("utc");
        assert_eq!(utc_eval.title, "2023-11-14T22:13:20Z");

        let epoch10 = evaluate_timestamp_at("1700000000", now_ms, 0).expect("10-digit epoch");
        assert_eq!(epoch10.title, "2023-11-14T22:13:20Z");

        let epoch13 =
            evaluate_timestamp_at("1700000000000 to jst", now_ms, 0).expect("13-digit epoch");
        assert_eq!(epoch13.title, "2023-11-15T07:13:20+09:00");

        let iso = evaluate_timestamp_at("2024-01-01", now_ms, 0).expect("iso date");
        assert_eq!(iso.title, "1704067200");

        let tz = evaluate_timestamp_at("14:30 utc to cst", now_ms, 0).expect("tz convert");
        assert_eq!(tz.title, "22:30 CST");

        assert_eq!(evaluate_timestamp_at("2023-02-29", now_ms, 0), None);
        assert_eq!(evaluate_timestamp_at("12345", now_ms, 0), None);
    }

    #[test]
    fn parses_posix_tz_offsets_accurately() {
        assert_eq!(parse_posix_tz_std_offset("CST-8"), Some(480));
        assert_eq!(parse_posix_tz_std_offset("PST8PDT,M3.2.0,M11.1.0"), Some(-480));
        assert_eq!(parse_posix_tz_std_offset("UTC0"), Some(0));
        assert_eq!(parse_posix_tz_std_offset("IST-5:30"), Some(330));
    }
}
