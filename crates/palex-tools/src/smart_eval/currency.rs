//! Currency conversion parser, bundled offline baseline rates, and
//! stale-while-revalidate (SWR) live rate fetcher for `SmartEvalProvider`.

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use palex_plugin_api::{
    DetailView, IconRef, PaletteAction, PaletteBadge, PastelTone, ProviderCategory,
    ProviderResultItem, RiskLevel,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

/// Primary keyless JSON currency feed (`open.er-api.com`).
pub const DEFAULT_PRIMARY_RATES_URL: &str = "https://open.er-api.com/v6/latest/USD";

/// Fallback keyless ECB JSON currency feed (`api.frankfurter.dev`).
pub const DEFAULT_FALLBACK_RATES_URL: &str = "https://api.frankfurter.dev/v1/latest?base=USD";

/// `KvCache` namespace used for exchange rates.
pub const CURRENCY_CACHE_NAMESPACE: &str = "currency";

/// `KvCache` key storing USD-based exchange rates.
pub const CURRENCY_CACHE_KEY: &str = "rates_usd";

/// Freshness TTL (12 hours) before stale-while-revalidate refresh triggers.
pub const CURRENCY_CACHE_TTL: Duration = Duration::from_secs(12 * 3600);

/// Parsed natural-language currency conversion request.
#[derive(Debug, Clone, PartialEq)]
pub struct CurrencyQuery {
    pub amount: f64,
    pub from: String,
    pub to: String,
}

/// Cached USD-based exchange rate snapshot stored in `KvCache`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CachedCurrencyRates {
    pub base: String,
    pub source: String,
    pub updated_at_ms: i64,
    pub rates: BTreeMap<String, f64>,
}

/// Evaluated conversion result ready to render into a palette highlight card.
#[derive(Debug, Clone, PartialEq)]
pub struct CurrencyConversion {
    pub query: CurrencyQuery,
    pub converted: f64,
    pub unit_rate: f64,
    pub formatted_value: String,
    pub formatted_full: String,
    pub source_label: String,
    pub is_stale: bool,
    pub is_baseline: bool,
    pub updated_at_ms: Option<i64>,
}

/// Result DTO returned by `SmartEvalProvider::refresh_currency_rates`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CurrencyRefreshResult {
    pub ok: bool,
    pub source: String,
    pub currency_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at_ms: Option<i64>,
    pub message: String,
}

/// Bundled offline baseline rates relative to `1.0 USD` (36 major currencies).
///
/// Guarantees instant 0ms offline conversions even on first launch before any
/// network request has completed.
pub fn baseline_rates_usd() -> BTreeMap<String, f64> {
    let entries: &[(&str, f64)] = &[
        ("USD", 1.0),
        ("CNY", 7.24),
        ("EUR", 0.92),
        ("GBP", 0.79),
        ("JPY", 154.0),
        ("HKD", 7.80),
        ("TWD", 32.30),
        ("KRW", 1380.0),
        ("AUD", 1.53),
        ("CAD", 1.39),
        ("SGD", 1.34),
        ("CHF", 0.88),
        ("NZD", 1.67),
        ("SEK", 10.75),
        ("NOK", 11.00),
        ("DKK", 6.87),
        ("INR", 84.30),
        ("MYR", 4.42),
        ("THB", 34.40),
        ("VND", 25350.0),
        ("IDR", 15800.0),
        ("PHP", 58.60),
        ("BRL", 5.75),
        ("MXN", 20.20),
        ("ZAR", 18.00),
        ("TRY", 34.30),
        ("PLN", 4.04),
        ("CZK", 23.40),
        ("HUF", 378.0),
        ("ILS", 3.74),
        ("AED", 3.6725),
        ("SAR", 3.75),
        ("RUB", 97.50),
        ("ARS", 995.0),
        ("CLP", 965.0),
        ("COP", 4350.0),
    ];
    entries
        .iter()
        .map(|(code, rate)| ((*code).to_string(), *rate))
        .collect()
}

/// Normalizes a currency code or symbol alias into its canonical ISO-4217 code.
pub fn normalize_currency_code(raw: &str) -> Option<&'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    match trimmed {
        "$" => return Some("USD"),
        "\u{20AC}" => return Some("EUR"),
        "\u{00A3}" => return Some("GBP"),
        "\u{00A5}" => return Some("JPY"),
        "\u{20A9}" => return Some("KRW"),
        "\u{20B9}" => return Some("INR"),
        "\u{20BA}" => return Some("TRY"),
        "\u{20BD}" => return Some("RUB"),
        "\u{0E3F}" => return Some("THB"),
        "\u{20B1}" => return Some("PHP"),
        "\u{20AA}" => return Some("ILS"),
        "\u{20AB}" => return Some("VND"),
        // Common Simplified Chinese currency names for all 36 baseline currencies (pure 7-bit ASCII escapes).
        "\u{7F8E}\u{5143}" | "\u{7F8E}\u{91D1}" | "\u{7F8E}\u{5200}" => return Some("USD"),
        "\u{4EBA}\u{6C11}\u{5E01}" | "\u{5143}" | "\u{5757}" => return Some("CNY"),
        "\u{6B27}\u{5143}" | "\u{6B27}\u{5E01}" => return Some("EUR"),
        "\u{82F1}\u{9551}" | "\u{9551}" => return Some("GBP"),
        "\u{65E5}\u{5143}" | "\u{65E5}\u{5E01}" | "\u{65E5}\u{5706}" => return Some("JPY"),
        "\u{6E2F}\u{5E01}" | "\u{6E2F}\u{5143}" => return Some("HKD"),
        "\u{53F0}\u{5E01}" | "\u{65B0}\u{53F0}\u{5E01}" => return Some("TWD"),
        "\u{97E9}\u{5143}" | "\u{97E9}\u{5E01}" => return Some("KRW"),
        "\u{6FB3}\u{5143}" | "\u{6FB3}\u{5E01}" | "\u{6FB3}\u{5927}\u{5229}\u{4E9A}\u{5143}" => {
            return Some("AUD");
        }
        "\u{52A0}\u{5143}" | "\u{52A0}\u{5E01}" | "\u{52A0}\u{62FF}\u{5927}\u{5143}" => {
            return Some("CAD");
        }
        "\u{65B0}\u{5143}"
        | "\u{65B0}\u{5E01}"
        | "\u{65B0}\u{52A0}\u{5761}\u{5143}"
        | "\u{5761}\u{5E01}" => return Some("SGD"),
        "\u{745E}\u{90CE}" | "\u{745E}\u{58EB}\u{6CD5}\u{90CE}" | "\u{6CD5}\u{90CE}" => {
            return Some("CHF");
        }
        "\u{7EBD}\u{5143}" | "\u{7EBD}\u{5E01}" | "\u{65B0}\u{897F}\u{5170}\u{5143}" => {
            return Some("NZD");
        }
        "\u{745E}\u{5178}\u{514B}\u{6717}" => return Some("SEK"),
        "\u{632A}\u{5A01}\u{514B}\u{6717}" => return Some("NOK"),
        "\u{4E39}\u{9EA6}\u{514B}\u{6717}" => return Some("DKK"),
        "\u{5362}\u{6BD4}" | "\u{5370}\u{5EA6}\u{5362}\u{6BD4}" => return Some("INR"),
        "\u{9A6C}\u{5E01}"
        | "\u{6797}\u{5409}\u{7279}"
        | "\u{4EE4}\u{5409}"
        | "\u{9A6C}\u{6765}\u{897F}\u{4E9A}\u{6797}\u{5409}\u{7279}" => return Some("MYR"),
        "\u{6CF0}\u{94E2}" | "\u{94E2}" => return Some("THB"),
        "\u{8D8A}\u{5357}\u{76FE}" => return Some("VND"),
        "\u{5370}\u{5C3C}\u{76FE}" | "\u{5370}\u{5C3C}\u{5362}\u{6BD4}" => return Some("IDR"),
        "\u{83F2}\u{5F8B}\u{5BBE}\u{6BD4}\u{7D22}" | "\u{83F2}\u{6BD4}\u{7D22}" => {
            return Some("PHP");
        }
        "\u{96F7}\u{4E9A}\u{5C14}" | "\u{5DF4}\u{897F}\u{96F7}\u{4E9A}\u{5C14}" => {
            return Some("BRL");
        }
        "\u{58A8}\u{897F}\u{54E5}\u{6BD4}\u{7D22}" => return Some("MXN"),
        "\u{5170}\u{7279}" | "\u{5357}\u{975E}\u{5170}\u{7279}" => return Some("ZAR"),
        "\u{91CC}\u{62C9}" | "\u{571F}\u{8033}\u{5176}\u{91CC}\u{62C9}" => return Some("TRY"),
        "\u{5179}\u{7F57}\u{63D0}" | "\u{6CE2}\u{5170}\u{5179}\u{7F57}\u{63D0}" => {
            return Some("PLN");
        }
        "\u{6377}\u{514B}\u{514B}\u{6717}" => return Some("CZK"),
        "\u{798F}\u{6797}" | "\u{5308}\u{7259}\u{5229}\u{798F}\u{6797}" => return Some("HUF"),
        "\u{8C22}\u{514B}\u{5C14}"
        | "\u{4EE5}\u{8272}\u{5217}\u{8C22}\u{514B}\u{5C14}"
        | "\u{4EE5}\u{8272}\u{5217}\u{65B0}\u{8C22}\u{514B}\u{5C14}" => return Some("ILS"),
        "\u{8FEA}\u{62C9}\u{59C6}" | "\u{963F}\u{8054}\u{914B}\u{8FEA}\u{62C9}\u{59C6}" => {
            return Some("AED");
        }
        "\u{91CC}\u{4E9A}\u{5C14}" | "\u{6C99}\u{7279}\u{91CC}\u{4E9A}\u{5C14}" => {
            return Some("SAR");
        }
        "\u{5362}\u{5E03}" | "\u{4FC4}\u{7F57}\u{65AF}\u{5362}\u{5E03}" => return Some("RUB"),
        "\u{963F}\u{6839}\u{5EF7}\u{6BD4}\u{7D22}" => return Some("ARS"),
        "\u{667A}\u{5229}\u{6BD4}\u{7D22}" => return Some("CLP"),
        "\u{54E5}\u{4F26}\u{6BD4}\u{4E9A}\u{6BD4}\u{7D22}" => return Some("COP"),
        _ => {}
    }

    let upper = trimmed.to_ascii_uppercase();
    match upper.as_str() {
        "USD" | "US$" | "DOLLAR" | "DOLLARS" => Some("USD"),
        "CNY" | "RMB" | "CNH" | "YUAN" => Some("CNY"),
        "EUR" | "EURO" | "EUROS" => Some("EUR"),
        "GBP" | "POUND" | "POUNDS" => Some("GBP"),
        "JPY" | "YEN" => Some("JPY"),
        "HKD" | "HK$" => Some("HKD"),
        "TWD" | "NTD" | "NT$" => Some("TWD"),
        "KRW" | "WON" => Some("KRW"),
        "AUD" | "A$" | "AU$" => Some("AUD"),
        "CAD" | "C$" | "CA$" => Some("CAD"),
        "SGD" | "S$" | "SG$" => Some("SGD"),
        "CHF" => Some("CHF"),
        "NZD" | "NZ$" => Some("NZD"),
        "SEK" => Some("SEK"),
        "NOK" => Some("NOK"),
        "DKK" => Some("DKK"),
        "INR" | "RUPEE" | "RUPEES" => Some("INR"),
        "MYR" => Some("MYR"),
        "THB" | "BAHT" => Some("THB"),
        "VND" => Some("VND"),
        "IDR" => Some("IDR"),
        "PHP" => Some("PHP"),
        "BRL" | "R$" => Some("BRL"),
        "MXN" => Some("MXN"),
        "ZAR" => Some("ZAR"),
        "TRY" => Some("TRY"),
        "PLN" => Some("PLN"),
        "CZK" => Some("CZK"),
        "HUF" => Some("HUF"),
        "ILS" => Some("ILS"),
        "AED" => Some("AED"),
        "SAR" => Some("SAR"),
        "RUB" | "RUBLE" | "RUBLES" => Some("RUB"),
        "ARS" => Some("ARS"),
        "CLP" => Some("CLP"),
        "COP" => Some("COP"),
        _ => None,
    }
}

/// Parses natural currency conversion queries such as:
/// - `100 usd to cny`
/// - `500 jpy`
/// - `$49.99 to rmb`
/// - `25 eur in gbp`
/// - `1000hkd -> usd`
pub fn parse_currency_query(input: &str, default_currency: &str) -> Option<CurrencyQuery> {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return None;
    }

    let default_target = normalize_currency_code(default_currency).unwrap_or("CNY");
    let tokens = tokenize_currency_input(trimmed);
    if tokens.is_empty() || tokens.len() > 5 {
        return None;
    }

    // Pattern 1: <symbol/code> <amount> [sep <target> | <target>]
    // e.g. "$ 49.99 to rmb", "USD 100 to CNY", "$ 49.99"
    if let Some(from) = normalize_currency_code(&tokens[0])
        && let Some(amount) = tokens.get(1).and_then(|t| parse_amount(t))
    {
        let to = resolve_target_after(&tokens[2..], from, default_target)?;
        return Some(CurrencyQuery {
            amount,
            from: from.to_string(),
            to: to.to_string(),
        });
    }

    // Pattern 2: <amount> <from> [sep <target> | <target>]
    // e.g. "100 usd to cny", "500 jpy", "25 eur in gbp", "100 usd cny"
    if let Some(amount) = parse_amount(&tokens[0])
        && let Some(from) = tokens.get(1).and_then(|t| normalize_currency_code(t))
    {
        let to = resolve_target_after(&tokens[2..], from, default_target)?;
        return Some(CurrencyQuery {
            amount,
            from: from.to_string(),
            to: to.to_string(),
        });
    }

    None
}

fn resolve_target_after(
    rest: &[String],
    from: &'static str,
    default_target: &'static str,
) -> Option<&'static str> {
    match rest {
        [] => {
            if from == default_target {
                Some(if default_target == "USD" { "CNY" } else { "USD" })
            } else {
                Some(default_target)
            }
        }
        [target] => normalize_currency_code(target),
        [sep, target] if is_conversion_sep(sep) => normalize_currency_code(target),
        _ => None,
    }
}

fn is_conversion_sep(token: &str) -> bool {
    matches!(
        token.to_ascii_lowercase().as_str(),
        "to" | "in" | "as" | "->" | "=" | "=>" | "\u{8F6C}" | "\u{6362}" | "\u{5151}"
    )
}

fn parse_amount(token: &str) -> Option<f64> {
    let cleaned = token.replace(',', "");
    if cleaned.is_empty() {
        return None;
    }
    let has_digit = cleaned.bytes().any(|b| b.is_ascii_digit());
    if !has_digit {
        return None;
    }
    if cleaned.starts_with('+') || cleaned.starts_with('-') {
        return None;
    }
    let val: f64 = cleaned.parse().ok()?;
    if !val.is_finite() || val < 0.0 {
        return None;
    }
    Some(val)
}

/// Splits leading symbols (`$49.99`), trailing currency codes (`100usd`),
/// and inline arrows (`->`, `=>`, `=`) into clean tokens.
fn tokenize_currency_input(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw_part in input.split_whitespace() {
        if raw_part.is_empty() {
            continue;
        }
        // Handle multi-char prefix symbols like "US$100", "HK$50", "NT$200".
        if let Some((sym, rest)) = split_prefixed_symbol(raw_part) {
            out.push(sym.to_string());
            if !rest.is_empty() {
                push_split_num_alpha(rest, &mut out);
            }
            continue;
        }
        push_split_num_alpha(raw_part, &mut out);
    }
    out
}

fn split_prefixed_symbol(token: &str) -> Option<(&str, &str)> {
    for prefix in [
        "US$", "HK$", "NT$", "AU$", "CA$", "SG$", "NZ$", "A$", "C$", "S$", "R$", "$",
        "\u{20AC}", "\u{00A3}", "\u{00A5}", "\u{20A9}", "\u{20B9}", "\u{20BA}", "\u{20BD}",
        "\u{0E3F}", "\u{20B1}", "\u{20AA}", "\u{20AB}",
    ] {
        if let Some(head) = token.get(..prefix.len())
            && head.eq_ignore_ascii_case(prefix)
        {
            let tail = &token[prefix.len()..];
            if tail.is_empty()
                || tail
                    .as_bytes()
                    .first()
                    .is_some_and(|b| b.is_ascii_digit() || *b == b'.')
            {
                return Some((head, tail));
            }
        }
    }
    None
}

fn push_split_num_alpha(token: &str, out: &mut Vec<String>) {
    if is_conversion_sep(token) {
        out.push(token.to_string());
        return;
    }
    // Split attached trailing currency code, symbol, or localized name
    // such as "100usd", "3600\u{20BA}", "3600\u{91CC}\u{62C9}", or "100\u{6FB3}\u{5E01}\u{8F6C}\u{4EBA}\u{6C11}\u{5E01}".
    let bytes = token.as_bytes();
    let mut num_end = 0usize;
    let mut saw_digit = false;
    while num_end < bytes.len() {
        match bytes[num_end] {
            b'0'..=b'9' => {
                saw_digit = true;
                num_end += 1;
            }
            b'.' | b',' => {
                num_end += 1;
            }
            _ => break,
        }
    }
    if saw_digit && num_end < token.len() {
        let num_part = &token[..num_end];
        let rest_part = &token[num_end..];
        if rest_part.chars().all(|c| c.is_ascii_alphabetic())
            || normalize_currency_code(rest_part).is_some()
        {
            out.push(num_part.to_string());
            out.push(rest_part.to_string());
            return;
        }
        if let Some((from_part, sep, to_part)) = split_inline_localized_conversion(rest_part) {
            out.push(num_part.to_string());
            out.push(from_part.to_string());
            out.push(sep.to_string());
            out.push(to_part.to_string());
            return;
        }
    }
    if let Some((from_part, sep, to_part)) = split_inline_localized_conversion(token) {
        out.push(from_part.to_string());
        out.push(sep.to_string());
        out.push(to_part.to_string());
        return;
    }
    out.push(token.to_string());
}

fn split_inline_localized_conversion(segment: &str) -> Option<(&str, &str, &str)> {
    for sep in ["\u{8F6C}", "\u{6362}", "\u{5151}"] {
        if let Some((left, right)) = segment.split_once(sep)
            && !left.is_empty()
            && !right.is_empty()
            && normalize_currency_code(left).is_some()
            && normalize_currency_code(right).is_some()
        {
            return Some((left, sep, right));
        }
    }
    None
}

/// Converts `query` using a USD-based rate table, returning `(converted_amount, unit_rate)`.
pub fn convert_with_rates(
    query: &CurrencyQuery,
    rates: &BTreeMap<String, f64>,
) -> Option<(f64, f64)> {
    let from_rate = *rates.get(&query.from)?;
    let to_rate = *rates.get(&query.to)?;
    if !from_rate.is_finite() || !to_rate.is_finite() || from_rate <= 0.0 || to_rate <= 0.0 {
        return None;
    }
    let unit_rate = to_rate / from_rate;
    let converted = query.amount * unit_rate;
    if !converted.is_finite() || !unit_rate.is_finite() {
        return None;
    }
    Some((converted, unit_rate))
}

/// Evaluates `query` using cached rates if available, else bundled offline baseline rates.
pub fn evaluate_conversion(
    query: &CurrencyQuery,
    cached: Option<(&CachedCurrencyRates, bool)>,
) -> Option<CurrencyConversion> {
    if let Some((snapshot, is_stale)) = cached
        && let Some((converted, unit_rate)) = convert_with_rates(query, &snapshot.rates)
    {
        let formatted_value = format_currency_amount(converted, &query.to);
        let formatted_full = format!("{formatted_value} {}", query.to);
        return Some(CurrencyConversion {
            query: query.clone(),
            converted,
            unit_rate,
            formatted_value,
            formatted_full,
            source_label: snapshot.source.clone(),
            is_stale,
            is_baseline: false,
            updated_at_ms: Some(snapshot.updated_at_ms),
        });
    }

    let baseline = baseline_rates_usd();
    let (converted, unit_rate) = convert_with_rates(query, &baseline)?;
    let formatted_value = format_currency_amount(converted, &query.to);
    let formatted_full = format!("{formatted_value} {}", query.to);
    Some(CurrencyConversion {
        query: query.clone(),
        converted,
        unit_rate,
        formatted_value,
        formatted_full,
        source_label: "offline baseline".to_string(),
        is_stale: true,
        is_baseline: true,
        updated_at_ms: None,
    })
}

/// Formats a currency output amount cleanly with sensible precision.
pub fn format_currency_amount(amount: f64, currency: &str) -> String {
    let val = if amount.abs() < 1e-12 { 0.0 } else { amount };
    let abs = val.abs();
    if abs > 0.0 && abs < 0.01 {
        return format!("{val:.4}");
    }
    if matches!(currency, "JPY" | "KRW" | "VND" | "IDR" | "CLP") && abs >= 100.0 {
        return format!("{val:.0}");
    }
    format!("{val:.2}")
}

/// Builds the highlight-card [`ProviderResultItem`] for a currency conversion.
pub fn build_currency_item(
    provider_id: &str,
    conv: &CurrencyConversion,
    refreshing: bool,
) -> ProviderResultItem {
    let amount_str = palex_core::format_number(conv.query.amount);
    let rate_str = format!("{:.4}", conv.unit_rate);
    let status_note = if conv.is_baseline {
        if refreshing {
            "offline baseline, updating live rates...".to_string()
        } else {
            "offline baseline".to_string()
        }
    } else if conv.is_stale {
        if refreshing {
            format!("{} (stale, refreshing...)", conv.source_label)
        } else {
            format!("{} (stale)", conv.source_label)
        }
    } else {
        format!("{} (live cache)", conv.source_label)
    };

    let subtitle = format!(
        "{amount_str} {} -> {} | 1 {} = {rate_str} {} | {status_note}",
        conv.query.from, conv.query.to, conv.query.from, conv.query.to
    );

    let detail_body = format!(
        "{amount_str} {} = {}\nRate: 1 {} = {rate_str} {}\nSource: {status_note}",
        conv.query.from, conv.formatted_full, conv.query.from, conv.query.to
    );

    let badge_label = if conv.is_baseline {
        "FX Offline"
    } else if conv.is_stale {
        "FX Stale"
    } else {
        "Currency"
    };

    ProviderResultItem {
        id: format!(
            "smart_eval:fx:{}:{}:{}",
            conv.query.from, conv.query.to, amount_str
        ),
        provider_id: provider_id.to_string(),
        title: conv.formatted_full.clone(),
        subtitle,
        category: ProviderCategory::Calculator,
        badge: Some(PaletteBadge {
            label: badge_label.to_string(),
            tone: PastelTone::Butter,
        }),
        score: 970,
        match_indices: Vec::new(),
        icon: Some(IconRef::Builtin {
            name: "currency".to_string(),
            tone: Some(PastelTone::Butter),
        }),
        actions: vec![
            PaletteAction {
                id: "copy_value".to_string(),
                label: "Copy Amount".to_string(),
                shortcut_hint: Some("Enter".to_string()),
                is_default: true,
                risk: RiskLevel::Normal,
            },
            PaletteAction {
                id: "copy_formatted".to_string(),
                label: "Copy With Code".to_string(),
                shortcut_hint: Some("Shift+Enter".to_string()),
                is_default: false,
                risk: RiskLevel::Normal,
            },
        ],
        preview: Some(DetailView::RichText {
            title: conv.formatted_full.clone(),
            subtitle: Some(format!("{} -> {}", conv.query.from, conv.query.to)),
            body: detail_body,
            mono: true,
            badges: vec![PaletteBadge {
                label: badge_label.to_string(),
                tone: PastelTone::Butter,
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

/// Fetches fresh USD-based exchange rates from `primary_url`, falling back to
/// `fallback_url` when the primary endpoint fails or returns an invalid payload.
pub async fn fetch_live_rates(
    client: &reqwest::Client,
    primary_url: &str,
    fallback_url: &str,
) -> Result<CachedCurrencyRates, String> {
    let mut errors = Vec::new();

    if !primary_url.trim().is_empty() {
        match fetch_rates_from_url(client, primary_url, "open.er-api.com").await {
            Ok(snapshot) => return Ok(snapshot),
            Err(err) => errors.push(format!("primary failed: {err}")),
        }
    }

    if !fallback_url.trim().is_empty() {
        match fetch_rates_from_url(client, fallback_url, "frankfurter.dev").await {
            Ok(snapshot) => return Ok(snapshot),
            Err(err) => errors.push(format!("fallback failed: {err}")),
        }
    }

    if errors.is_empty() {
        Err("no currency rate endpoints configured".to_string())
    } else {
        Err(errors.join("; "))
    }
}

async fn fetch_rates_from_url(
    client: &reqwest::Client,
    url: &str,
    default_source: &str,
) -> Result<CachedCurrencyRates, String> {
    let resp = client
        .get(url)
        .timeout(Duration::from_secs(6))
        .send()
        .await
        .map_err(|e| format!("request error: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status().as_u16()));
    }

    let body: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("invalid JSON: {e}"))?;

    parse_rates_payload(&body, default_source)
}

/// Parses JSON responses from either `open.er-api.com` or `api.frankfurter.dev`.
pub fn parse_rates_payload(
    body: &serde_json::Value,
    source_name: &str,
) -> Result<CachedCurrencyRates, String> {
    if let Some(result_str) = body.get("result").and_then(serde_json::Value::as_str)
        && result_str.eq_ignore_ascii_case("error")
    {
        return Err("API returned error result".to_string());
    }

    let rates_obj = body
        .get("rates")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| "missing rates object".to_string())?;

    let mut rates = BTreeMap::new();
    for (code, val) in rates_obj {
        let Some(rate) = val.as_f64() else {
            continue;
        };
        if rate.is_finite() && rate > 0.0 && code.len() == 3 && code.is_ascii() {
            rates.insert(code.to_ascii_uppercase(), rate);
        }
    }
    rates.entry("USD".to_string()).or_insert(1.0);

    if rates.len() < 2 {
        return Err("insufficient currency rates in payload".to_string());
    }

    let updated_at_ms = body
        .get("time_last_update_unix")
        .and_then(serde_json::Value::as_i64)
        .map(|s| s.saturating_mul(1000))
        .unwrap_or_else(now_epoch_ms);

    Ok(CachedCurrencyRates {
        base: "USD".to_string(),
        source: source_name.to_string(),
        updated_at_ms,
        rates,
    })
}

pub fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_natural_currency_queries_and_aliases() {
        assert_eq!(
            parse_currency_query("100 usd to cny", "CNY"),
            Some(CurrencyQuery {
                amount: 100.0,
                from: "USD".to_string(),
                to: "CNY".to_string(),
            })
        );
        assert_eq!(
            parse_currency_query("500 jpy", "CNY"),
            Some(CurrencyQuery {
                amount: 500.0,
                from: "JPY".to_string(),
                to: "CNY".to_string(),
            })
        );
        assert_eq!(
            parse_currency_query("$49.99 to rmb", "EUR"),
            Some(CurrencyQuery {
                amount: 49.99,
                from: "USD".to_string(),
                to: "CNY".to_string(),
            })
        );
        assert_eq!(
            parse_currency_query("25 eur in gbp", "CNY"),
            Some(CurrencyQuery {
                amount: 25.0,
                from: "EUR".to_string(),
                to: "GBP".to_string(),
            })
        );
        assert_eq!(
            parse_currency_query("1,200cny", "CNY"),
            Some(CurrencyQuery {
                amount: 1200.0,
                from: "CNY".to_string(),
                to: "USD".to_string(),
            })
        );
        assert_eq!(
            parse_currency_query("\u{20AC}100 to usd", "CNY"),
            Some(CurrencyQuery {
                amount: 100.0,
                from: "EUR".to_string(),
                to: "USD".to_string(),
            })
        );
        assert_eq!(parse_currency_query("100", "CNY"), None);
        assert_eq!(parse_currency_query("hello world", "CNY"), None);
    }

    #[test]
    fn parses_turkish_lira_and_localized_currency_aliases() {
        let expected_try = Some(CurrencyQuery {
            amount: 3600.0,
            from: "TRY".to_string(),
            to: "CNY".to_string(),
        });
        assert_eq!(parse_currency_query("3600 TRY", "CNY"), expected_try);
        assert_eq!(parse_currency_query("\u{20BA}3600", "CNY"), expected_try);
        assert_eq!(parse_currency_query("3600\u{20BA}", "CNY"), expected_try);
        assert_eq!(
            parse_currency_query("3600\u{91CC}\u{62C9}", "CNY"),
            expected_try
        );
        assert_eq!(
            parse_currency_query("3600 \u{571F}\u{8033}\u{5176}\u{91CC}\u{62C9}", "CNY"),
            expected_try
        );
        assert_eq!(
            parse_currency_query(
                "3600 \u{91CC}\u{62C9} \u{8F6C} \u{4EBA}\u{6C11}\u{5E01}",
                "USD"
            ),
            expected_try
        );
        assert_eq!(
            parse_currency_query(
                "3600\u{91CC}\u{62C9}\u{8F6C}\u{4EBA}\u{6C11}\u{5E01}",
                "USD"
            ),
            expected_try
        );
        // Non-standard country codes (e.g. TUR) must not masquerade as ISO-4217 currency codes.
        assert_eq!(parse_currency_query("3600 TUR", "CNY"), None);
        assert_eq!(parse_currency_query("3600 TL", "CNY"), None);

        // Verify common Simplified Chinese currency names across major & regional currencies.
        let localized_cases: &[(&str, &str)] = &[
            ("100\u{7F8E}\u{5143}", "USD"),
            ("100\u{6B27}\u{5143}", "EUR"),
            ("100\u{82F1}\u{9551}", "GBP"),
            ("500\u{65E5}\u{5143}", "JPY"),
            ("500\u{65E5}\u{5E01}", "JPY"),
            ("100\u{6E2F}\u{5E01}", "HKD"),
            ("100\u{53F0}\u{5E01}", "TWD"),
            ("1000\u{97E9}\u{5E01}", "KRW"),
            ("100\u{6FB3}\u{5143}", "AUD"),
            ("100\u{6FB3}\u{5E01}", "AUD"),
            ("100\u{52A0}\u{5E01}", "CAD"),
            ("100\u{65B0}\u{5E01}", "SGD"),
            ("100\u{745E}\u{90CE}", "CHF"),
            ("100\u{7EBD}\u{5E01}", "NZD"),
            ("100\u{745E}\u{5178}\u{514B}\u{6717}", "SEK"),
            ("100\u{632A}\u{5A01}\u{514B}\u{6717}", "NOK"),
            ("100\u{4E39}\u{9EA6}\u{514B}\u{6717}", "DKK"),
            ("100\u{5370}\u{5EA6}\u{5362}\u{6BD4}", "INR"),
            ("100\u{9A6C}\u{5E01}", "MYR"),
            ("100\u{6797}\u{5409}\u{7279}", "MYR"),
            ("100\u{6CF0}\u{94E2}", "THB"),
            ("10000\u{8D8A}\u{5357}\u{76FE}", "VND"),
            ("10000\u{5370}\u{5C3C}\u{76FE}", "IDR"),
            ("100\u{83F2}\u{5F8B}\u{5BBE}\u{6BD4}\u{7D22}", "PHP"),
            ("100\u{5DF4}\u{897F}\u{96F7}\u{4E9A}\u{5C14}", "BRL"),
            ("100\u{58A8}\u{897F}\u{54E5}\u{6BD4}\u{7D22}", "MXN"),
            ("100\u{5357}\u{975E}\u{5170}\u{7279}", "ZAR"),
            ("100\u{6CE2}\u{5170}\u{5179}\u{7F57}\u{63D0}", "PLN"),
            ("100\u{6377}\u{514B}\u{514B}\u{6717}", "CZK"),
            ("100\u{5308}\u{7259}\u{5229}\u{798F}\u{6797}", "HUF"),
            ("100\u{8C22}\u{514B}\u{5C14}", "ILS"),
            ("100\u{8FEA}\u{62C9}\u{59C6}", "AED"),
            ("100\u{6C99}\u{7279}\u{91CC}\u{4E9A}\u{5C14}", "SAR"),
            ("100\u{5362}\u{5E03}", "RUB"),
            ("100\u{963F}\u{6839}\u{5EF7}\u{6BD4}\u{7D22}", "ARS"),
            ("100\u{667A}\u{5229}\u{6BD4}\u{7D22}", "CLP"),
            ("100\u{54E5}\u{4F26}\u{6BD4}\u{4E9A}\u{6BD4}\u{7D22}", "COP"),
        ];
        for (input, expected_from) in localized_cases {
            let parsed = parse_currency_query(input, "CNY")
                .unwrap_or_else(|| panic!("expected localized currency query to parse: {input}"));
            assert_eq!(parsed.from, *expected_from, "wrong currency for {input}");
            assert_eq!(parsed.to, "CNY");
        }
        assert_eq!(
            parse_currency_query("100\u{6FB3}\u{5E01}\u{8F6C}\u{4EBA}\u{6C11}\u{5E01}", "USD"),
            Some(CurrencyQuery {
                amount: 100.0,
                from: "AUD".to_string(),
                to: "CNY".to_string(),
            })
        );

        let q = parse_currency_query("3600\u{91CC}\u{62C9}", "CNY").expect("parse 3600 lira");
        let conv = evaluate_conversion(&q, None).expect("convert TRY baseline");
        assert_eq!(conv.query.from, "TRY");
        assert_eq!(conv.query.to, "CNY");
        assert!(conv.converted > 500.0);
    }

    #[test]
    fn baseline_covers_30_plus_currencies_and_converts_accurately() {
        let rates = baseline_rates_usd();
        assert!(rates.len() >= 30);

        let q = parse_currency_query("100 usd to cny", "CNY").expect("parse");
        let conv = evaluate_conversion(&q, None).expect("convert");
        assert!(conv.is_baseline);
        assert!((conv.converted - 724.0).abs() < 1e-6);
        assert_eq!(conv.formatted_full, "724.00 CNY");
    }

    #[test]
    fn parses_er_api_and_frankfurter_payloads() {
        let er = json!({
            "result": "success",
            "base_code": "USD",
            "time_last_update_unix": 1700000000,
            "rates": { "USD": 1.0, "CNY": 7.15, "EUR": 0.91 }
        });
        let parsed_er = parse_rates_payload(&er, "open.er-api.com").expect("er parse");
        assert_eq!(parsed_er.rates.get("CNY"), Some(&7.15));
        assert_eq!(parsed_er.updated_at_ms, 1_700_000_000_000);

        let ff = json!({
            "amount": 1.0,
            "base": "USD",
            "date": "2025-01-01",
            "rates": { "CNY": 7.20, "JPY": 155.0 }
        });
        let parsed_ff = parse_rates_payload(&ff, "frankfurter.dev").expect("ff parse");
        assert_eq!(parsed_ff.rates.get("USD"), Some(&1.0));
        assert_eq!(parsed_ff.rates.get("JPY"), Some(&155.0));
    }
}
