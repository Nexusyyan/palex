//! Radix base conversions (`0x`, `0b`, `0o`, decimal-to-base) and CSS color
//! parsing (`#RGB`, `#RRGGBB`, `rgb(r,g,b)`) emitting `DetailView::ColorSwatch`.

use palex_plugin_api::{
    DetailView, IconRef, PaletteAction, PaletteBadge, PastelTone, ProviderCategory,
    ProviderResultItem, RiskLevel,
};
use serde_json::json;

/// Parsed and converted RGB color representation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColorEval {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub hex: String,
    pub rgb: String,
    pub hsl: String,
}

/// Parses `#RGB`, `#RRGGBB`, or `rgb(r, g, b)` into HEX, RGB, and HSL strings.
pub fn parse_color(input: &str) -> Option<ColorEval> {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return None;
    }

    let (r, g, b) = if let Some(hex) = trimmed.strip_prefix('#') {
        if !hex.is_ascii() {
            return None;
        }
        match hex.len() {
            3 => {
                let bytes = hex.as_bytes();
                let r = parse_hex_nibble(bytes[0])? * 17;
                let g = parse_hex_nibble(bytes[1])? * 17;
                let b = parse_hex_nibble(bytes[2])? * 17;
                (r, g, b)
            }
            6 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                (r, g, b)
            }
            _ => return None,
        }
    } else if trimmed
        .get(..4)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("rgb("))
        && trimmed.ends_with(')')
    {
        let inner = &trimmed[4..trimmed.len() - 1];
        let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
        if parts.len() != 3 {
            return None;
        }
        let r = parts[0].parse::<u8>().ok()?;
        let g = parts[1].parse::<u8>().ok()?;
        let b = parts[2].parse::<u8>().ok()?;
        (r, g, b)
    } else {
        return None;
    };

    let hex = format!("#{r:02X}{g:02X}{b:02X}");
    let rgb = format!("rgb({r}, {g}, {b})");
    let (h, s, l) = rgb_to_hsl(r, g, b);
    let hsl = format!("hsl({h}, {s}%, {l}%)");

    Some(ColorEval {
        r,
        g,
        b,
        hex,
        rgb,
        hsl,
    })
}

fn parse_hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn rgb_to_hsl(r: u8, g: u8, b: u8) -> (u16, u8, u8) {
    let rf = f64::from(r) / 255.0;
    let gf = f64::from(g) / 255.0;
    let bf = f64::from(b) / 255.0;

    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let delta = max - min;
    let l = (max + min) / 2.0;

    if delta < 1e-9 {
        return (0, 0, (l * 100.0).round() as u8);
    }

    let s = delta / (1.0 - (2.0 * l - 1.0).abs());
    let mut h = if (max - rf).abs() < 1e-9 {
        60.0 * (((gf - bf) / delta) % 6.0)
    } else if (max - gf).abs() < 1e-9 {
        60.0 * (((bf - rf) / delta) + 2.0)
    } else {
        60.0 * (((rf - gf) / delta) + 4.0)
    };
    if h < 0.0 {
        h += 360.0;
    }
    let h_deg = (h.round() as u16) % 360;
    let s_pct = (s * 100.0).round().clamp(0.0, 100.0) as u8;
    let l_pct = (l * 100.0).round().clamp(0.0, 100.0) as u8;
    (h_deg, s_pct, l_pct)
}

/// Builds a highlight-card [`ProviderResultItem`] with `DetailView::ColorSwatch`.
pub fn build_color_item(provider_id: &str, color: &ColorEval) -> ProviderResultItem {
    ProviderResultItem {
        id: format!("smart_eval:color:{}", color.hex),
        provider_id: provider_id.to_string(),
        title: color.hex.clone(),
        subtitle: format!("{} | {}", color.rgb, color.hsl),
        category: ProviderCategory::Calculator,
        badge: Some(PaletteBadge {
            label: "Color".to_string(),
            tone: PastelTone::Peach,
        }),
        score: 975,
        match_indices: Vec::new(),
        icon: Some(IconRef::Builtin {
            name: "palette".to_string(),
            tone: Some(PastelTone::Peach),
        }),
        actions: vec![
            PaletteAction {
                id: "copy_hex".to_string(),
                label: "Copy HEX".to_string(),
                shortcut_hint: Some("Enter".to_string()),
                is_default: true,
                risk: RiskLevel::Normal,
            },
            PaletteAction {
                id: "copy_rgb".to_string(),
                label: "Copy RGB".to_string(),
                shortcut_hint: Some("Shift+Enter".to_string()),
                is_default: false,
                risk: RiskLevel::Normal,
            },
            PaletteAction {
                id: "copy_hsl".to_string(),
                label: "Copy HSL".to_string(),
                shortcut_hint: None,
                is_default: false,
                risk: RiskLevel::Normal,
            },
        ],
        preview: Some(DetailView::ColorSwatch {
            hex: color.hex.clone(),
            rgb: color.rgb.clone(),
            hsl: color.hsl.clone(),
        }),
        payload: Some(json!({
            "copyText": color.hex,
            "hex": color.hex,
            "rgb": color.rgb,
            "hsl": color.hsl,
        })),
        highlight_card: true,
        risk: RiskLevel::Normal,
    }
}

/// Evaluated integer radix conversion across decimal, hex, binary, and octal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RadixEval {
    pub value: u128,
    pub primary_output: String,
    pub dec: String,
    pub hex: String,
    pub bin: String,
    pub oct: String,
    pub target_label: &'static str,
}

/// Evaluates `0x...`, `0b...`, `0o...`, or `<integer> to hex|bin|oct|dec`.
pub fn evaluate_radix(input: &str) -> Option<RadixEval> {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed.len() > 160 {
        return None;
    }

    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    match tokens.as_slice() {
        [single] => {
            let (value, source_base) = parse_prefixed_radix(single)?;
            let dec = value.to_string();
            let hex = format!("0x{value:X}");
            let bin = format!("0b{value:b}");
            let oct = format!("0o{value:o}");
            let primary_output = match source_base {
                16 | 2 | 8 => dec.clone(),
                _ => hex.clone(),
            };
            Some(RadixEval {
                value,
                primary_output,
                dec,
                hex,
                bin,
                oct,
                target_label: "Radix",
            })
        }
        [num_tok, sep, target_tok]
            if matches!(sep.to_ascii_lowercase().as_str(), "to" | "in" | "->") =>
        {
            let value = parse_any_integer(num_tok)?;
            let dec = value.to_string();
            let hex = format!("0x{value:X}");
            let bin = format!("0b{value:b}");
            let oct = format!("0o{value:o}");
            let (primary_output, target_label) = match target_tok.to_ascii_lowercase().as_str() {
                "hex" | "hexadecimal" | "x" => (hex.clone(), "Hex"),
                "bin" | "binary" | "b" => (bin.clone(), "Binary"),
                "oct" | "octal" | "o" => (oct.clone(), "Octal"),
                "dec" | "decimal" | "d" => (dec.clone(), "Decimal"),
                _ => return None,
            };
            Some(RadixEval {
                value,
                primary_output,
                dec,
                hex,
                bin,
                oct,
                target_label,
            })
        }
        _ => None,
    }
}

fn parse_prefixed_radix(raw: &str) -> Option<(u128, u32)> {
    let cleaned = raw.replace('_', "");
    if let Some(hex) = cleaned
        .strip_prefix("0x")
        .or_else(|| cleaned.strip_prefix("0X"))
    {
        if hex.is_empty() {
            return None;
        }
        return u128::from_str_radix(hex, 16).ok().map(|v| (v, 16));
    }
    if let Some(bin) = cleaned
        .strip_prefix("0b")
        .or_else(|| cleaned.strip_prefix("0B"))
    {
        if bin.is_empty() {
            return None;
        }
        return u128::from_str_radix(bin, 2).ok().map(|v| (v, 2));
    }
    if let Some(oct) = cleaned
        .strip_prefix("0o")
        .or_else(|| cleaned.strip_prefix("0O"))
    {
        if oct.is_empty() {
            return None;
        }
        return u128::from_str_radix(oct, 8).ok().map(|v| (v, 8));
    }
    None
}

fn parse_any_integer(raw: &str) -> Option<u128> {
    if let Some((v, _)) = parse_prefixed_radix(raw) {
        return Some(v);
    }
    let cleaned = raw.replace('_', "");
    if cleaned.is_empty() || !cleaned.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    cleaned.parse::<u128>().ok()
}

/// Builds a highlight-card [`ProviderResultItem`] for a radix base conversion.
pub fn build_radix_item(provider_id: &str, eval: &RadixEval) -> ProviderResultItem {
    let subtitle = format!("DEC {} | HEX {} | OCT {}", eval.dec, eval.hex, eval.oct);
    let body = format!(
        "Decimal: {}\nHex:     {}\nBinary:  {}\nOctal:   {}",
        eval.dec, eval.hex, eval.bin, eval.oct
    );

    ProviderResultItem {
        id: format!("smart_eval:radix:{}", eval.value),
        provider_id: provider_id.to_string(),
        title: eval.primary_output.clone(),
        subtitle,
        category: ProviderCategory::Calculator,
        badge: Some(PaletteBadge {
            label: eval.target_label.to_string(),
            tone: PastelTone::Lilac,
        }),
        score: 965,
        match_indices: Vec::new(),
        icon: Some(IconRef::Builtin {
            name: "hash".to_string(),
            tone: Some(PastelTone::Lilac),
        }),
        actions: vec![
            PaletteAction {
                id: "copy_value".to_string(),
                label: "Copy Result".to_string(),
                shortcut_hint: Some("Enter".to_string()),
                is_default: true,
                risk: RiskLevel::Normal,
            },
            PaletteAction {
                id: "copy_formatted".to_string(),
                label: "Copy All Bases".to_string(),
                shortcut_hint: Some("Shift+Enter".to_string()),
                is_default: false,
                risk: RiskLevel::Normal,
            },
        ],
        preview: Some(DetailView::RichText {
            title: eval.primary_output.clone(),
            subtitle: Some("Radix Base Conversion".to_string()),
            body: body.clone(),
            mono: true,
            badges: vec![PaletteBadge {
                label: eval.target_label.to_string(),
                tone: PastelTone::Lilac,
            }],
        }),
        payload: Some(json!({
            "copyText": eval.primary_output,
            "formattedText": body,
        })),
        highlight_card: true,
        risk: RiskLevel::Normal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hex_and_rgb_colors_to_swatch_values() {
        let short = parse_color("#f0a").expect("short hex");
        assert_eq!(short.hex, "#FF00AA");
        assert_eq!(short.rgb, "rgb(255, 0, 170)");
        assert_eq!(short.hsl, "hsl(320, 100%, 50%)");

        let full = parse_color("#cf4529").expect("full hex");
        assert_eq!(full.hex, "#CF4529");
        assert_eq!(full.rgb, "rgb(207, 69, 41)");
        assert_eq!(full.hsl, "hsl(10, 67%, 49%)");

        let rgb = parse_color("rgb(207, 69, 41)").expect("rgb");
        assert_eq!(rgb.hex, "#CF4529");

        assert_eq!(parse_color("#12345"), None);
        assert_eq!(parse_color("rgb(300, 0, 0)"), None);
    }

    #[test]
    fn evaluates_radix_literals_and_explicit_targets() {
        let hex = evaluate_radix("0xFF").expect("hex");
        assert_eq!(hex.primary_output, "255");
        assert_eq!(hex.bin, "0b11111111");
        assert_eq!(hex.oct, "0o377");

        let bin = evaluate_radix("0b1010_0101").expect("bin");
        assert_eq!(bin.value, 165);
        assert_eq!(bin.hex, "0xA5");

        let oct = evaluate_radix("0o755").expect("oct");
        assert_eq!(oct.value, 493);

        let dec_to_hex = evaluate_radix("255 to hex").expect("dec to hex");
        assert_eq!(dec_to_hex.primary_output, "0xFF");

        let hex_to_bin = evaluate_radix("0xA to bin").expect("hex to bin");
        assert_eq!(hex_to_bin.primary_output, "0b1010");

        assert_eq!(evaluate_radix("255"), None);
    }
}
