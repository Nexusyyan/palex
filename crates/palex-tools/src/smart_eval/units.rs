//! Pure-Rust offline unit converter covering Data (SI + IEC), Length, Weight,
//! Temperature, and CSS (`16px` root) dimensions.

use palex_plugin_api::{
    DetailView, IconRef, PaletteAction, PaletteBadge, PastelTone, ProviderCategory,
    ProviderResultItem, RiskLevel,
};
use serde_json::json;

const CSS_ROOT_PX: f64 = 16.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dimension {
    Data,
    Length,
    Weight,
    Temperature,
    Css,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum UnitKind {
    // Data (factor in bytes)
    Byte,
    Kilobyte,
    Megabyte,
    Gigabyte,
    Terabyte,
    Kibibyte,
    Mebibyte,
    Gibibyte,
    Tebibyte,
    // Length (factor in meters)
    Millimeter,
    Centimeter,
    Meter,
    Kilometer,
    Inch,
    Foot,
    Yard,
    Mile,
    // Weight (factor in grams)
    Milligram,
    Gram,
    Kilogram,
    Ounce,
    Pound,
    // Temperature (affine)
    Celsius,
    Fahrenheit,
    Kelvin,
    // CSS (factor in px, 16px root)
    Px,
    Rem,
    Em,
    Pt,
}

impl UnitKind {
    fn dimension(self) -> Dimension {
        match self {
            Self::Byte
            | Self::Kilobyte
            | Self::Megabyte
            | Self::Gigabyte
            | Self::Terabyte
            | Self::Kibibyte
            | Self::Mebibyte
            | Self::Gibibyte
            | Self::Tebibyte => Dimension::Data,
            Self::Millimeter
            | Self::Centimeter
            | Self::Meter
            | Self::Kilometer
            | Self::Inch
            | Self::Foot
            | Self::Yard
            | Self::Mile => Dimension::Length,
            Self::Milligram | Self::Gram | Self::Kilogram | Self::Ounce | Self::Pound => {
                Dimension::Weight
            }
            Self::Celsius | Self::Fahrenheit | Self::Kelvin => Dimension::Temperature,
            Self::Px | Self::Rem | Self::Em | Self::Pt => Dimension::Css,
        }
    }

    fn symbol(self) -> &'static str {
        match self {
            Self::Byte => "B",
            Self::Kilobyte => "KB",
            Self::Megabyte => "MB",
            Self::Gigabyte => "GB",
            Self::Terabyte => "TB",
            Self::Kibibyte => "KiB",
            Self::Mebibyte => "MiB",
            Self::Gibibyte => "GiB",
            Self::Tebibyte => "TiB",
            Self::Millimeter => "mm",
            Self::Centimeter => "cm",
            Self::Meter => "m",
            Self::Kilometer => "km",
            Self::Inch => "in",
            Self::Foot => "ft",
            Self::Yard => "yd",
            Self::Mile => "mi",
            Self::Milligram => "mg",
            Self::Gram => "g",
            Self::Kilogram => "kg",
            Self::Ounce => "oz",
            Self::Pound => "lb",
            Self::Celsius => "C",
            Self::Fahrenheit => "F",
            Self::Kelvin => "K",
            Self::Px => "px",
            Self::Rem => "rem",
            Self::Em => "em",
            Self::Pt => "pt",
        }
    }

    fn linear_factor(self) -> Option<f64> {
        Some(match self {
            Self::Byte => 1.0,
            Self::Kilobyte => 1_000.0,
            Self::Megabyte => 1_000_000.0,
            Self::Gigabyte => 1_000_000_000.0,
            Self::Terabyte => 1_000_000_000_000.0,
            Self::Kibibyte => 1024.0,
            Self::Mebibyte => 1024.0 * 1024.0,
            Self::Gibibyte => 1024.0 * 1024.0 * 1024.0,
            Self::Tebibyte => 1024.0 * 1024.0 * 1024.0 * 1024.0,
            Self::Millimeter => 0.001,
            Self::Centimeter => 0.01,
            Self::Meter => 1.0,
            Self::Kilometer => 1000.0,
            Self::Inch => 0.0254,
            Self::Foot => 0.3048,
            Self::Yard => 0.9144,
            Self::Mile => 1609.344,
            Self::Milligram => 0.001,
            Self::Gram => 1.0,
            Self::Kilogram => 1000.0,
            Self::Ounce => 28.349_523_125,
            Self::Pound => 453.592_37,
            Self::Px => 1.0,
            Self::Rem | Self::Em => CSS_ROOT_PX,
            Self::Pt => 96.0 / 72.0,
            Self::Celsius | Self::Fahrenheit | Self::Kelvin => return None,
        })
    }
}

/// Evaluated unit conversion result.
#[derive(Debug, Clone, PartialEq)]
pub struct UnitConversion {
    pub input_value: f64,
    pub from_symbol: &'static str,
    pub to_symbol: &'static str,
    pub output_value: f64,
    pub formatted_value: String,
    pub formatted_full: String,
    pub category_label: &'static str,
}

fn parse_unit(token: &str) -> Option<UnitKind> {
    match token.trim().to_ascii_lowercase().as_str() {
        "b" | "byte" | "bytes" => Some(UnitKind::Byte),
        "kb" | "kilobyte" | "kilobytes" => Some(UnitKind::Kilobyte),
        "mb" | "megabyte" | "megabytes" => Some(UnitKind::Megabyte),
        "gb" | "gigabyte" | "gigabytes" => Some(UnitKind::Gigabyte),
        "tb" | "terabyte" | "terabytes" => Some(UnitKind::Terabyte),
        "kib" | "kibibyte" | "kibibytes" => Some(UnitKind::Kibibyte),
        "mib" | "mebibyte" | "mebibytes" => Some(UnitKind::Mebibyte),
        "gib" | "gibibyte" | "gibibytes" => Some(UnitKind::Gibibyte),
        "tib" | "tebibyte" | "tebibytes" => Some(UnitKind::Tebibyte),
        "mm" | "millimeter" | "millimeters" | "millimetre" | "millimetres" => {
            Some(UnitKind::Millimeter)
        }
        "cm" | "centimeter" | "centimeters" | "centimetre" | "centimetres" => {
            Some(UnitKind::Centimeter)
        }
        "m" | "meter" | "meters" | "metre" | "metres" => Some(UnitKind::Meter),
        "km" | "kilometer" | "kilometers" | "kilometre" | "kilometres" => Some(UnitKind::Kilometer),
        "in" | "inch" | "inches" => Some(UnitKind::Inch),
        "ft" | "foot" | "feet" => Some(UnitKind::Foot),
        "yd" | "yard" | "yards" => Some(UnitKind::Yard),
        "mi" | "mile" | "miles" => Some(UnitKind::Mile),
        "mg" | "milligram" | "milligrams" => Some(UnitKind::Milligram),
        "g" | "gram" | "grams" => Some(UnitKind::Gram),
        "kg" | "kilogram" | "kilograms" => Some(UnitKind::Kilogram),
        "oz" | "ounce" | "ounces" => Some(UnitKind::Ounce),
        "lb" | "lbs" | "pound" | "pounds" => Some(UnitKind::Pound),
        "c" | "celsius" | "degc" => Some(UnitKind::Celsius),
        "f" | "fahrenheit" | "degf" => Some(UnitKind::Fahrenheit),
        "k" | "kelvin" => Some(UnitKind::Kelvin),
        "px" => Some(UnitKind::Px),
        "rem" => Some(UnitKind::Rem),
        "em" => Some(UnitKind::Em),
        "pt" => Some(UnitKind::Pt),
        _ => None,
    }
}

fn is_separator(token: &str) -> bool {
    matches!(
        token.to_ascii_lowercase().as_str(),
        "to" | "in" | "as" | "->" | "=" | "=>"
    )
}

/// Evaluates natural unit conversion queries such as:
/// - `10 gb to mib`
/// - `100px to rem`
/// - `32f to c`
/// - `5 km in mi`
/// - `10 in to cm`
pub fn evaluate_unit_conversion(input: &str) -> Option<UnitConversion> {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return None;
    }

    let tokens = tokenize_unit_query(trimmed);
    if tokens.len() < 3 || tokens.len() > 4 {
        return None;
    }

    let value: f64 = tokens[0].replace(',', "").parse().ok()?;
    if !value.is_finite() {
        return None;
    }

    let (from_tok, to_tok) = match tokens.as_slice() {
        [_, from, sep, to] if is_separator(sep) => (from.as_str(), to.as_str()),
        [_, from, to] if !is_separator(to) => (from.as_str(), to.as_str()),
        _ => return None,
    };

    let from = parse_unit(from_tok)?;
    let to = parse_unit(to_tok)?;
    if from.dimension() != to.dimension() {
        return None;
    }

    let output_value = convert_value(value, from, to)?;
    let formatted_value = format_unit_number(output_value);
    let formatted_full = format!("{formatted_value} {}", to.symbol());
    let category_label = match from.dimension() {
        Dimension::Data => "Data",
        Dimension::Length => "Length",
        Dimension::Weight => "Weight",
        Dimension::Temperature => "Temp",
        Dimension::Css => "CSS",
    };

    Some(UnitConversion {
        input_value: value,
        from_symbol: from.symbol(),
        to_symbol: to.symbol(),
        output_value,
        formatted_value,
        formatted_full,
        category_label,
    })
}

fn tokenize_unit_query(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    for raw in input.split_whitespace() {
        if tokens.is_empty()
            && let Some((num, unit)) = split_leading_number_and_unit(raw)
        {
            tokens.push(num.to_string());
            tokens.push(unit.to_string());
            continue;
        }
        tokens.push(raw.to_string());
    }
    tokens
}

fn split_leading_number_and_unit(token: &str) -> Option<(&str, &str)> {
    let bytes = token.as_bytes();
    let mut i = 0usize;
    if bytes.first() == Some(&b'-') || bytes.first() == Some(&b'+') {
        i += 1;
    }
    let mut saw_digit = false;
    while i < bytes.len() {
        match bytes[i] {
            b'0'..=b'9' => {
                saw_digit = true;
                i += 1;
            }
            b'.' | b',' => i += 1,
            _ => break,
        }
    }
    if saw_digit && i < token.len() {
        let rest = &token[i..];
        if rest.chars().all(|c| c.is_ascii_alphabetic()) {
            return Some((&token[..i], rest));
        }
    }
    None
}

fn convert_value(value: f64, from: UnitKind, to: UnitKind) -> Option<f64> {
    if from == to {
        return Some(value);
    }
    if from.dimension() == Dimension::Temperature {
        let celsius = match from {
            UnitKind::Celsius => value,
            UnitKind::Fahrenheit => (value - 32.0) * 5.0 / 9.0,
            UnitKind::Kelvin => value - 273.15,
            _ => return None,
        };
        let out = match to {
            UnitKind::Celsius => celsius,
            UnitKind::Fahrenheit => celsius * 9.0 / 5.0 + 32.0,
            UnitKind::Kelvin => celsius + 273.15,
            _ => return None,
        };
        return out.is_finite().then_some(out);
    }

    let from_factor = from.linear_factor()?;
    let to_factor = to.linear_factor()?;
    let out = (value * from_factor) / to_factor;
    out.is_finite().then_some(out)
}

fn format_unit_number(value: f64) -> String {
    let val = if value.abs() < 1e-12 { 0.0 } else { value };
    let rounded = (val * 1_000_000.0).round() / 1_000_000.0;
    palex_core::format_number(rounded)
}

/// Builds a highlight-card [`ProviderResultItem`] for a unit conversion.
pub fn build_unit_item(provider_id: &str, conv: &UnitConversion) -> ProviderResultItem {
    let in_str = palex_core::format_number(conv.input_value);
    let subtitle = format!(
        "{in_str} {} -> {} ({})",
        conv.from_symbol, conv.to_symbol, conv.category_label
    );
    let body = format!("{in_str} {} = {}", conv.from_symbol, conv.formatted_full);

    ProviderResultItem {
        id: format!(
            "smart_eval:unit:{}:{}:{}",
            conv.from_symbol, conv.to_symbol, in_str
        ),
        provider_id: provider_id.to_string(),
        title: conv.formatted_full.clone(),
        subtitle,
        category: ProviderCategory::Calculator,
        badge: Some(PaletteBadge {
            label: conv.category_label.to_string(),
            tone: PastelTone::Teal,
        }),
        score: 965,
        match_indices: Vec::new(),
        icon: Some(IconRef::Builtin {
            name: "ruler".to_string(),
            tone: Some(PastelTone::Teal),
        }),
        actions: vec![
            PaletteAction {
                id: "copy_value".to_string(),
                label: "Copy Value".to_string(),
                shortcut_hint: Some("Enter".to_string()),
                is_default: true,
                risk: RiskLevel::Normal,
            },
            PaletteAction {
                id: "copy_formatted".to_string(),
                label: "Copy With Unit".to_string(),
                shortcut_hint: Some("Shift+Enter".to_string()),
                is_default: false,
                risk: RiskLevel::Normal,
            },
        ],
        preview: Some(DetailView::RichText {
            title: conv.formatted_full.clone(),
            subtitle: Some(format!("{} conversion", conv.category_label)),
            body,
            mono: true,
            badges: vec![PaletteBadge {
                label: conv.category_label.to_string(),
                tone: PastelTone::Teal,
            }],
        }),
        payload: Some(json!({
            "copyText": conv.formatted_value,
            "formattedText": conv.formatted_full,
        })),
        highlight_card: true,
        risk: RiskLevel::Normal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_data_si_and_iec_units() {
        let conv = evaluate_unit_conversion("1 GiB to MiB").expect("gib to mib");
        assert_eq!(conv.formatted_full, "1024 MiB");

        let dec = evaluate_unit_conversion("1 GB to MB").expect("gb to mb");
        assert_eq!(dec.formatted_full, "1000 MB");

        let cross = evaluate_unit_conversion("1024 B to KiB").expect("b to kib");
        assert_eq!(cross.formatted_full, "1 KiB");
    }

    #[test]
    fn converts_length_weight_temp_and_css() {
        let len = evaluate_unit_conversion("10 in to cm").expect("in to cm");
        assert_eq!(len.formatted_full, "25.4 cm");

        let len2 = evaluate_unit_conversion("1000 m in km").expect("m in km");
        assert_eq!(len2.formatted_full, "1 km");

        let weight = evaluate_unit_conversion("1 kg to g").expect("kg to g");
        assert_eq!(weight.formatted_full, "1000 g");

        let temp_f = evaluate_unit_conversion("0 c to f").expect("c to f");
        assert_eq!(temp_f.formatted_full, "32 F");

        let temp_c = evaluate_unit_conversion("212f to c").expect("f to c");
        assert_eq!(temp_c.formatted_full, "100 C");

        let temp_k = evaluate_unit_conversion("0 c to k").expect("c to k");
        assert_eq!(temp_k.formatted_full, "273.15 K");

        let css1 = evaluate_unit_conversion("24px to rem").expect("px to rem");
        assert_eq!(css1.formatted_full, "1.5 rem");

        let css2 = evaluate_unit_conversion("12pt to px").expect("pt to px");
        assert_eq!(css2.formatted_full, "16 px");
    }

    #[test]
    fn rejects_mismatched_dimensions_and_plain_words() {
        assert_eq!(evaluate_unit_conversion("10 kg to km"), None);
        assert_eq!(evaluate_unit_conversion("100 px to gb"), None);
        assert_eq!(evaluate_unit_conversion("hello world"), None);
    }
}
