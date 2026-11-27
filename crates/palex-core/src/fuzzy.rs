//! Unicode and CJK-aware fuzzy matching built on `nucleo-matcher`.

use std::cell::RefCell;

use nucleo_matcher::pattern::{AtomKind, CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};

/// Maximum normalized score returned by [`fuzzy_score_text`].
pub const MAX_FUZZY_SCORE: u32 = 1000;

struct FuzzyScratch {
    matcher: Matcher,
    char_buf: Vec<char>,
    indices_buf: Vec<u32>,
}

impl FuzzyScratch {
    fn new() -> Self {
        let mut config = Config::DEFAULT;
        config.prefer_prefix = true;
        Self {
            matcher: Matcher::new(config),
            char_buf: Vec::with_capacity(128),
            indices_buf: Vec::with_capacity(32),
        }
    }
}

thread_local! {
    static SCRATCH: RefCell<FuzzyScratch> = RefCell::new(FuzzyScratch::new());
}

/// Scores `target` against `query` using Unicode/CJK-aware fuzzy matching.
///
/// Returns `Some((score, match_indices))` when `query` matches `target`:
/// - `score` is normalized into `1..=1000` for non-empty queries (`0` when `query` is blank).
/// - `match_indices` contains sorted, deduplicated 0-based character indices in `target`
///   suitable for UI highlight rendering.
///
/// Reuses thread-local matcher scratch memory so repeated invocations (such as ranking
/// clipboard items in `src-tauri`) avoid per-call slab allocations.
pub fn fuzzy_score_text(query: &str, target: &str) -> Option<(u32, Vec<usize>)> {
    let trimmed_query = query.trim();
    if trimmed_query.is_empty() {
        return Some((0, Vec::new()));
    }
    if target.is_empty() {
        return None;
    }

    let pattern = Pattern::new(
        trimmed_query,
        CaseMatching::Ignore,
        Normalization::Smart,
        AtomKind::Fuzzy,
    );
    if pattern.atoms.is_empty() {
        return Some((0, Vec::new()));
    }

    SCRATCH.with(|cell| {
        let mut scratch = cell.borrow_mut();
        let FuzzyScratch {
            matcher,
            char_buf,
            indices_buf,
        } = &mut *scratch;

        indices_buf.clear();
        let haystack = Utf32Str::new(target, char_buf);
        if haystack.len() > u32::MAX as usize {
            return None;
        }

        let raw_score = pattern.indices(haystack, matcher, indices_buf)?;
        indices_buf.sort_unstable();
        indices_buf.dedup();

        let match_indices: Vec<usize> = indices_buf.iter().map(|&idx| idx as usize).collect();
        let normalized = normalize_score(
            raw_score,
            &pattern,
            haystack.len(),
            &match_indices,
            trimmed_query,
            target,
        );
        Some((normalized, match_indices))
    })
}

fn normalize_score(
    raw_score: u32,
    pattern: &Pattern,
    haystack_len: usize,
    match_indices: &[usize],
    trimmed_query: &str,
    target: &str,
) -> u32 {
    // In nucleo-matcher, a perfect consecutive match starting at index 0 with prefer_prefix
    // scores approximately 18 + 26 * atom_chars per atom.
    let max_raw: u32 = pattern
        .atoms
        .iter()
        .map(|atom| 18u32.saturating_add(26u32.saturating_mul(atom.needle_text().len() as u32)))
        .sum::<u32>()
        .max(1);

    let base = ((f64::from(raw_score) / f64::from(max_raw)).clamp(0.0, 1.0) * 900.0).round() as u32;

    if target.trim().eq_ignore_ascii_case(trimmed_query)
        || target.trim().to_lowercase() == trimmed_query.to_lowercase()
    {
        return base.saturating_add(100).clamp(1, MAX_FUZZY_SCORE);
    }

    let denom = haystack_len.max(1) as f64;
    let matched = match_indices.len().min(haystack_len) as f64;
    let tightness = ((matched / denom).clamp(0.0, 1.0) * 80.0).round() as u32;
    let prefix_bonus = if match_indices.first() == Some(&0) {
        15
    } else {
        0
    };

    base.saturating_add(tightness)
        .saturating_add(prefix_bonus)
        .clamp(1, MAX_FUZZY_SCORE - 5)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_query_matches_with_zero_score_and_no_indices() {
        assert_eq!(fuzzy_score_text("", "Safari"), Some((0, Vec::new())));
        assert_eq!(fuzzy_score_text("   ", "Safari"), Some((0, Vec::new())));
    }

    #[test]
    fn exact_beats_prefix_beats_mid_string_beats_scattered() {
        let (exact, exact_idx) = fuzzy_score_text("safari", "Safari").expect("exact match");
        let (prefix, prefix_idx) =
            fuzzy_score_text("safari", "Safari Technology Preview").expect("prefix match");
        let (mid, mid_idx) = fuzzy_score_text("safari", "My Safari Helper").expect("mid match");
        let (scattered, _) =
            fuzzy_score_text("safari", "Super Automated Fast Archive Indexer").expect("scattered");

        assert_eq!(exact, MAX_FUZZY_SCORE);
        assert_eq!(exact_idx, vec![0, 1, 2, 3, 4, 5]);
        assert_eq!(prefix_idx, vec![0, 1, 2, 3, 4, 5]);
        assert_eq!(mid_idx, vec![3, 4, 5, 6, 7, 8]);
        assert!(exact > prefix, "exact={exact} prefix={prefix}");
        assert!(prefix > mid, "prefix={prefix} mid={mid}");
        assert!(mid > scattered, "mid={mid} scattered={scattered}");
    }

    #[test]
    fn multi_word_query_returns_sorted_unique_indices() {
        let (score, indices) =
            fuzzy_score_text("open set", "Open Settings").expect("multi-word match");
        assert!(score > 700);
        assert_eq!(indices, vec![0, 1, 2, 3, 5, 6, 7]);
    }

    #[test]
    fn unicode_and_cjk_matching_returns_accurate_char_indices() {
        // "\u{5FAE}\u{4FE1}" = WeChat in Simplified Chinese.
        let cjk_app = "\u{5FAE}\u{4FE1}\u{5F00}\u{53D1}\u{8005}\u{5DE5}\u{5177}";
        let cjk_query = "\u{5FAE}\u{4FE1}";
        let (score, indices) = fuzzy_score_text(cjk_query, cjk_app).expect("cjk match");
        assert!(score > 800);
        assert_eq!(indices, vec![0, 1]);

        // Accented Latin normalization ("cafe" matches "Caf\u{00E9}").
        let accented = "Caf\u{00E9} Notes";
        let (acc_score, acc_indices) = fuzzy_score_text("cafe", accented).expect("diacritic match");
        assert!(acc_score > 800);
        assert_eq!(acc_indices, vec![0, 1, 2, 3]);
    }

    #[test]
    fn non_matching_query_returns_none() {
        assert_eq!(fuzzy_score_text("zzzzz", "Safari"), None);
        assert_eq!(fuzzy_score_text("abc", ""), None);
    }
}
