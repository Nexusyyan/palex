//! Lightweight index-time Pinyin alias generator for CJK application and command names.
//!
//! Precomputes deduplicated CamelCase full Pinyin (e.g. `WeiXin`, `WangYiYunYinYue`,
//! `uuYuanCheng`) and initials/abbreviations (e.g. `wx`, `wyyyy`, `uuyc`) once during
//! app indexing so per-keystroke searches pay zero conversion cost.

use pinyin::ToPinyinMulti;

use crate::fuzzy::is_cjk_han;

/// Hard upper bound on polyphone variant expansion per source string.
const MAX_PINYIN_VARIANTS: usize = 6;

/// Maximum distinct readings taken from a single polyphone character.
const MAX_READINGS_PER_CHAR: usize = 2;

/// Generates deduplicated Pinyin search aliases (CamelCase full Pinyin + initials) for
/// `text` when it contains at least one CJK Han character. Returns an empty `Vec` for
/// pure Latin/ASCII strings.
pub fn build_pinyin_aliases(text: &str) -> Vec<String> {
    if !text.chars().any(is_cjk_han) {
        return Vec::new();
    }

    // Build `(full_camel, initials)` tuples with bounded polyphone expansion.
    let mut variants: Vec<(String, String)> = vec![(String::new(), String::new())];
    let mut ascii_buf = String::new();

    let flush_ascii = |buf: &mut String, variants: &mut Vec<(String, String)>| {
        if buf.is_empty() {
            return;
        }
        let lower = buf.to_ascii_lowercase();
        for (full, initials) in variants.iter_mut() {
            full.push_str(&lower);
            initials.push_str(&lower);
        }
        buf.clear();
    };

    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            ascii_buf.push(ch);
            continue;
        }
        flush_ascii(&mut ascii_buf, &mut variants);

        if !is_cjk_han(ch) {
            continue;
        }

        let readings = collect_char_readings(ch);
        if readings.is_empty() {
            continue;
        }

        if readings.len() == 1 || variants.len() >= MAX_PINYIN_VARIANTS {
            let (camel, first) = &readings[0];
            for (full, initials) in &mut variants {
                full.push_str(camel);
                initials.push_str(first);
            }
        } else {
            let mut next_variants = Vec::with_capacity(
                (variants.len() * readings.len()).min(MAX_PINYIN_VARIANTS),
            );
            'outer: for (base_full, base_init) in &variants {
                for (camel, first) in &readings {
                    if next_variants.len() >= MAX_PINYIN_VARIANTS {
                        break 'outer;
                    }
                    let mut f = String::with_capacity(base_full.len() + camel.len());
                    f.push_str(base_full);
                    f.push_str(camel);
                    let mut i = String::with_capacity(base_init.len() + first.len());
                    i.push_str(base_init);
                    i.push_str(first);
                    next_variants.push((f, i));
                }
            }
            variants = next_variants;
        }
    }
    flush_ascii(&mut ascii_buf, &mut variants);

    let mut aliases: Vec<String> = Vec::with_capacity(variants.len() * 2);
    for (full, initials) in variants {
        push_unique_alias(&mut aliases, full);
        push_unique_alias(&mut aliases, initials);
    }
    aliases
}

fn collect_char_readings(ch: char) -> Vec<(String, String)> {
    let Some(multi) = ch.to_pinyin_multi() else {
        return Vec::new();
    };
    let mut readings: Vec<(String, String)> = Vec::new();
    for py in multi {
        let plain = py.plain();
        if plain.is_empty() {
            continue;
        }
        let camel = capitalize_ascii(plain);
        if readings.iter().any(|(existing, _)| existing == &camel) {
            continue;
        }
        let first = py.first_letter().to_ascii_lowercase();
        readings.push((camel, first));
        if readings.len() >= MAX_READINGS_PER_CHAR {
            break;
        }
    }
    readings
}

fn capitalize_ascii(s: &str) -> String {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out = String::with_capacity(s.len());
    out.push(first.to_ascii_uppercase());
    for c in chars {
        out.push(c.to_ascii_lowercase());
    }
    out
}

fn push_unique_alias(out: &mut Vec<String>, candidate: String) {
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return;
    }
    if !out.iter().any(|existing| existing.eq_ignore_ascii_case(trimmed)) {
        out.push(trimmed.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_text_produces_no_pinyin_aliases() {
        assert!(build_pinyin_aliases("Google Chrome").is_empty());
        assert!(build_pinyin_aliases("UsageDesk").is_empty());
    }

    #[test]
    fn generates_full_camel_and_initials_for_chinese_and_hybrid_names() {
        // WeChat = \u{5FAE}\u{4FE1}
        let wechat = build_pinyin_aliases("\u{5FAE}\u{4FE1}");
        assert!(wechat.iter().any(|a| a == "WeiXin"), "got {wechat:?}");
        assert!(wechat.iter().any(|a| a == "wx"), "got {wechat:?}");

        // System Settings = \u{7CFB}\u{7EDF}\u{8BBE}\u{7F6E}
        let settings = build_pinyin_aliases("\u{7CFB}\u{7EDF}\u{8BBE}\u{7F6E}");
        assert!(
            settings.iter().any(|a| a == "XiTongSheZhi"),
            "got {settings:?}"
        );
        assert!(settings.iter().any(|a| a == "xtsz"), "got {settings:?}");

        // UU Remote = UU\u{8FDC}\u{7A0B}
        let uu = build_pinyin_aliases("UU\u{8FDC}\u{7A0B}");
        assert!(uu.iter().any(|a| a == "uuYuanCheng"), "got {uu:?}");
        assert!(uu.iter().any(|a| a == "uuyc"), "got {uu:?}");

        // NetEase Cloud Music = \u{7F51}\u{6613}\u{4E91}\u{97F3}\u{4E50} (polyphone: yue / le)
        let music = build_pinyin_aliases("\u{7F51}\u{6613}\u{4E91}\u{97F3}\u{4E50}");
        assert!(
            music.iter().any(|a| a == "WangYiYunYinYue"),
            "expected yue reading in {music:?}"
        );
        assert!(
            music.iter().any(|a| a == "wyyyy" || a == "wyyyl"),
            "expected initials in {music:?}"
        );
    }
}
