//! Unicode and CJK-aware fuzzy matching built on `nucleo-matcher`, with
//! CamelCase word-boundary scoring and bounded Damerau-Levenshtein typo fallback.

use std::cell::RefCell;

use nucleo_matcher::pattern::{AtomKind, CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};

/// Maximum normalized score returned by [`fuzzy_score_text`].
pub const MAX_FUZZY_SCORE: u32 = 1000;

/// Maximum score awarded by bounded typo-tolerance fallback so real subsequence
/// matches always rank above fuzzy edit-distance guesses.
pub const MAX_TYPO_SCORE: u32 = 620;

/// Minimum score floor for a contiguous CamelCase / script-boundary match in a title.
const CAMEL_BOUNDARY_BASE_FLOOR: u32 = 850;

/// Minimum score floor for a contiguous inner substring match of length >= 3.
const INNER_SUBSTRING_BASE_FLOOR: u32 = 760;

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

/// Scores `target` against `query` with [`fuzzy_score_text`], falling back to bounded
/// Optimal String Alignment (Damerau-Levenshtein) typo matching when `nucleo` returns `None`.
///
/// Intended for short high-intent catalogs (applications, aliases, built-in commands) rather
/// than large clipboard bodies:
/// - Handles single transpositions (`chorme` -> `Google Chrome`, `usagedsek` -> `UsageDesk`),
///   insertions (`chromee`, `telergram`), and substitutions (`obdisian`).
/// - Strictly capped at [`MAX_TYPO_SCORE`] (`<= 620`) and returns empty highlight indices so
///   real subsequence/prefix hits always win and UI highlights never misalign.
pub fn fuzzy_score_text_tolerant(query: &str, target: &str) -> Option<(u32, Vec<usize>)> {
    if let Some(hit) = fuzzy_score_text(query, target) {
        return Some(hit);
    }
    let trimmed_query = query.trim();
    if trimmed_query.is_empty() || target.is_empty() {
        return None;
    }
    typo_fallback_score(trimmed_query, target).map(|score| (score, Vec::new()))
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

    let mut base =
        ((f64::from(raw_score) / f64::from(max_raw)).clamp(0.0, 1.0) * 900.0).round() as u32;

    if target.trim().eq_ignore_ascii_case(trimmed_query)
        || target.trim().to_lowercase() == trimmed_query.to_lowercase()
    {
        return base.saturating_add(100).clamp(1, MAX_FUZZY_SCORE);
    }

    // Nucleo awards CamelCase boundaries only half the bonus of space/delimiter boundaries
    // (`BONUS_CAMEL123 = 5` vs `bonus_boundary_white = 10`), which unfairly buries compound
    // app titles such as `UsageDesk` or `LocalSend` behind spaced titles and file paths.
    if pattern.atoms.len() == 1
        && is_contiguous_match(match_indices, trimmed_query.chars().count())
        && let Some(&start) = match_indices.first()
        && start > 0
        && let Some((prev, curr)) = char_pair_at(target, start)
    {
        if is_camel_or_script_boundary(prev, curr) {
            base = base.max(CAMEL_BOUNDARY_BASE_FLOOR);
        } else if match_indices.len() >= 3 && !is_word_separator(prev) {
            base = base.max(INNER_SUBSTRING_BASE_FLOOR);
        }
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

fn is_contiguous_match(indices: &[usize], expected_len: usize) -> bool {
    if indices.is_empty() || indices.len() != expected_len {
        return false;
    }
    indices.windows(2).all(|w| w[1] == w[0] + 1)
}

fn char_pair_at(target: &str, start_char_idx: usize) -> Option<(char, char)> {
    if start_char_idx == 0 {
        return None;
    }
    if target.is_ascii() {
        let bytes = target.as_bytes();
        let prev = *bytes.get(start_char_idx - 1)? as char;
        let curr = *bytes.get(start_char_idx)? as char;
        return Some((prev, curr));
    }
    let mut chars = target.chars().skip(start_char_idx - 1);
    let prev = chars.next()?;
    let curr = chars.next()?;
    Some((prev, curr))
}

fn is_word_separator(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '-' | '_' | '/' | '\\' | '.' | ':' | '(' | ')' | '[' | ']')
}

fn is_camel_or_script_boundary(prev: char, curr: char) -> bool {
    if prev.is_ascii_lowercase() && curr.is_ascii_uppercase() {
        return true;
    }
    if (prev.is_ascii_alphabetic() && curr.is_ascii_digit())
        || (prev.is_ascii_digit() && curr.is_ascii_alphabetic())
    {
        return true;
    }
    if !is_word_separator(prev) && !is_word_separator(curr) {
        let prev_cjk = is_cjk_han(prev);
        let curr_cjk = is_cjk_han(curr);
        if prev_cjk != curr_cjk {
            return true;
        }
    }
    false
}

/// Returns `true` for Unified CJK Ideographs (Han characters).
pub(crate) fn is_cjk_han(ch: char) -> bool {
    matches!(
        ch,
        '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{20000}'..='\u{2A6DF}'
    )
}

struct TypoSegment {
    chars: Vec<char>,
    is_primary: bool,
}

fn extract_typo_segments(target: &str) -> Vec<TypoSegment> {
    let mut segments: Vec<TypoSegment> = Vec::new();
    let mut compact: Vec<char> = Vec::new();
    let mut current: Vec<char> = Vec::new();
    let mut prev_raw: Option<char> = None;
    let mut word_index: usize = 0;

    for ch in target.chars() {
        if is_word_separator(ch) || !ch.is_alphanumeric() {
            if !current.is_empty() {
                segments.push(TypoSegment {
                    chars: std::mem::take(&mut current),
                    is_primary: word_index == 0,
                });
                word_index += 1;
            }
            prev_raw = Some(ch);
            continue;
        }

        if let Some(prev) = prev_raw
            && !current.is_empty()
            && is_camel_or_script_boundary(prev, ch)
        {
            segments.push(TypoSegment {
                chars: std::mem::take(&mut current),
                is_primary: word_index == 0,
            });
            word_index += 1;
        }

        for lower in ch.to_lowercase() {
            current.push(lower);
            compact.push(lower);
        }
        prev_raw = Some(ch);
    }

    if !current.is_empty() {
        segments.push(TypoSegment {
            chars: current,
            is_primary: word_index == 0,
        });
    }

    if compact.len() >= 3
        && !segments.iter().any(|s| s.chars == compact)
    {
        segments.insert(
            0,
            TypoSegment {
                chars: compact,
                is_primary: true,
            },
        );
    }

    segments
}

fn typo_fallback_score(trimmed_query: &str, target: &str) -> Option<u32> {
    let query_tokens: Vec<&str> = trimmed_query.split_whitespace().collect();
    if query_tokens.is_empty() || query_tokens.len() > 4 {
        return None;
    }

    let segments = extract_typo_segments(target);
    if segments.is_empty() {
        return None;
    }

    let mut total_score: u32 = 0;
    let mut used_typo = false;

    for token in &query_tokens {
        // If this individual token matches cleanly via nucleo (e.g. "google" in "google chorme"),
        // give it a solid token credit without triggering typo fallback on it.
        if let Some((exact_or_fuzzy, _)) = fuzzy_score_text(token, target) {
            total_score = total_score.saturating_add(exact_or_fuzzy.min(MAX_TYPO_SCORE));
            continue;
        }

        let token_score = score_typo_token(token, &segments)?;
        used_typo = true;
        total_score = total_score.saturating_add(token_score);
    }

    if !used_typo {
        return None;
    }

    let avg = total_score / (query_tokens.len() as u32);
    Some(avg.clamp(1, MAX_TYPO_SCORE))
}

fn score_typo_token(token: &str, segments: &[TypoSegment]) -> Option<u32> {
    let q_chars: Vec<char> = token
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    let q_len = q_chars.len();
    if !(3..=48).contains(&q_len) || q_chars.iter().any(|&c| is_cjk_han(c)) {
        return None;
    }

    let max_dist = if q_len >= 6 { 2 } else { 1 };
    let mut best: Option<u32> = None;

    for seg in segments {
        let s_len = seg.chars.len();
        if !(2..=64).contains(&s_len) {
            continue;
        }

        // 1. Full segment comparison.
        if let Some(dist) = osa_distance_bounded(&q_chars, &seg.chars, max_dist)
            && is_acceptable_typo_match(&q_chars, &seg.chars, dist)
        {
            let score = compute_typo_points(dist, q_len, seg.is_primary, false);
            best = Some(best.map_or(score, |prev| prev.max(score)));
        }

        // 2. Prefix slice comparisons for longer segments (e.g. `chorm` -> `chrom` in `chrome`).
        if s_len > q_len {
            let min_prefix = if q_len == 3 {
                3
            } else {
                q_len.saturating_sub(max_dist).max(3)
            };
            let max_prefix = (q_len + max_dist).min(s_len - 1);
            for pref_len in min_prefix..=max_prefix {
                let slice = &seg.chars[..pref_len];
                if let Some(dist) = osa_distance_bounded(&q_chars, slice, max_dist)
                    && is_acceptable_typo_match(&q_chars, slice, dist)
                {
                    let score = compute_typo_points(dist, q_len, seg.is_primary, true);
                    best = Some(best.map_or(score, |prev| prev.max(score)));
                }
            }
        }
    }

    best
}

fn is_acceptable_typo_match(q: &[char], cand: &[char], dist: usize) -> bool {
    if dist == 0 {
        return true;
    }
    let q_len = q.len();
    let c_len = cand.len();
    if q_len == 3 {
        // For 3-char queries, allow 1 edit only when the leading character aligns or the
        // first two characters are transposed (e.g. `sfa` -> `saf`, `gti` -> `git`).
        if dist != 1 || c_len < 3 {
            return false;
        }
        return q[0] == cand[0] || (q[0] == cand[1] && q[1] == cand[0]);
    }
    if dist == 2 {
        // Require longer tokens (>= 6 query chars and >= 5 candidate chars) for 2-edit tolerance.
        return q_len >= 6 && c_len >= 5;
    }
    dist == 1
}

fn compute_typo_points(dist: usize, q_len: usize, is_primary: bool, is_prefix_slice: bool) -> u32 {
    let base: u32 = match dist {
        0 => MAX_TYPO_SCORE,
        1 => 575,
        _ => 470,
    };
    let len_bonus = ((q_len.min(12) as u32) * 3).min(36);
    let secondary_penalty = if is_primary { 0 } else { 25 };
    let prefix_penalty = if is_prefix_slice { 20 } else { 0 };
    base.saturating_add(len_bonus)
        .saturating_sub(secondary_penalty)
        .saturating_sub(prefix_penalty)
        .clamp(1, MAX_TYPO_SCORE)
}

/// Optimal String Alignment (restricted Damerau-Levenshtein) distance with early abort.
fn osa_distance_bounded(a: &[char], b: &[char], max_dist: usize) -> Option<usize> {
    let m = a.len();
    let n = b.len();
    if m.abs_diff(n) > max_dist {
        return None;
    }
    if m == 0 {
        return (n <= max_dist).then_some(n);
    }
    if n == 0 {
        return (m <= max_dist).then_some(m);
    }

    let mut prev2 = vec![0usize; n + 1];
    let mut prev1: Vec<usize> = (0..=n).collect();
    let mut curr = vec![0usize; n + 1];

    for i in 1..=m {
        curr[0] = i;
        let mut row_min = curr[0];
        for j in 1..=n {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut val = (prev1[j] + 1)
                .min(curr[j - 1] + 1)
                .min(prev1[j - 1] + cost);
            if i > 1
                && j > 1
                && a[i - 1] == b[j - 2]
                && a[i - 2] == b[j - 1]
                && a[i - 1] != a[i - 2]
            {
                val = val.min(prev2[j - 2] + 1);
            }
            curr[j] = val;
            if val < row_min {
                row_min = val;
            }
        }
        // Keep +1 slack so an upcoming transposition referencing `prev2` is never pruned early.
        if row_min > max_dist + 1 {
            return None;
        }
        std::mem::swap(&mut prev2, &mut prev1);
        std::mem::swap(&mut prev1, &mut curr);
    }

    (prev1[n] <= max_dist).then_some(prev1[n])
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
    fn camel_case_compound_titles_rank_on_par_with_spaced_word_boundaries() {
        let (prefix_ex, _) = fuzzy_score_text("desk", "Deskex").expect("prefix");
        let (camel, camel_idx) = fuzzy_score_text("desk", "UsageDesk").expect("camel");
        let (spaced, _) = fuzzy_score_text("desk", "WebCodex Desktop").expect("spaced");

        assert_eq!(camel_idx, vec![5, 6, 7, 8]);
        assert!(prefix_ex > camel, "prefix={prefix_ex} camel={camel}");
        assert!(camel >= 860, "UsageDesk camel match should score >= 860, got {camel}");
        assert!(
            camel >= spaced,
            "tighter camel match UsageDesk ({camel}) should be >= longer WebCodex Desktop ({spaced})"
        );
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

    #[test]
    fn typo_tolerant_matcher_recovers_common_typos_below_exact_matches() {
        let cases = [
            ("chorme", "Google Chrome"),
            ("chromee", "Google Chrome"),
            ("chorm", "Google Chrome"),
            ("google chorme", "Google Chrome"),
            ("wecaht", "WeChat"),
            ("vscdoe", "VSCode"),
            ("usagedsek", "UsageDesk"),
            ("dsek", "UsageDesk"),
            ("palxe", "Palex"),
            ("termianl", "Terminal"),
            ("obdisian", "Obsidian"),
            ("telergram", "Telegram"),
            ("gti", "Git"),
        ];

        for (query, target) in cases {
            let (score, indices) = fuzzy_score_text_tolerant(query, target)
                .unwrap_or_else(|| panic!("expected typo match for `{query}` against `{target}`"));
            assert!(
                score > 0 && score <= MAX_TYPO_SCORE,
                "typo score for `{query}` -> `{target}` should be in 1..={MAX_TYPO_SCORE}, got {score}"
            );
            assert!(
                indices.is_empty(),
                "typo fallback should not emit misaligned highlight indices"
            );
        }

        // Real subsequence match always outranks typo match.
        let (real_score, _) =
            fuzzy_score_text_tolerant("desk", "UsageDesk").expect("real camel match");
        let (typo_score, _) =
            fuzzy_score_text_tolerant("dsek", "UsageDesk").expect("typo camel match");
        assert!(real_score > typo_score, "real={real_score} typo={typo_score}");

        // Reject unrelated queries and noisy short mismatches.
        assert_eq!(fuzzy_score_text_tolerant("zzzzz", "Safari"), None);
        assert_eq!(fuzzy_score_text_tolerant("desk", "Unbind"), None);
        assert_eq!(fuzzy_score_text_tolerant("zx", "Safari"), None);
        assert_eq!(fuzzy_score_text_tolerant("bat", "Safari"), None);
        assert_eq!(fuzzy_score_text_tolerant("bar", "Car"), None);
    }
}
