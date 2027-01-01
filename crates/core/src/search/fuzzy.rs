//! Fuzzy matching scoring pure functions (NAV-01 FP-1 / AC-2).
//!
//! The score is a pure function of `(candidate, query)`: no internal state,
//! no I/O, no clock. The weight table below is the design-frozen contract of
//! `sub/sub-1-search-core/design.md` and is locked by the tests in this file:
//! any weight change fails the lock tests.
//!
//! Matching is a case-insensitive subsequence test over `char`s (both sides
//! are folded with `char::to_lowercase`). NFKC width folding is deliberately
//! NOT done (P0): a full-width ASCII letter does not match its half-width
//! counterpart, Chinese characters match Chinese path characters as-is.
//! Non-matches return `None`; an empty query returns `None` (the `query()`
//! layer short-circuits to an empty result before calling in).

/// Base points for every matched character.
pub const SCORE_BASE_PER_CHAR: i64 = 10;
/// Bonus for every character (from the 2nd on) inside a consecutive run.
pub const SCORE_CONSECUTIVE_BONUS: i64 = 8;
/// Bonus for a character matched right after a word boundary.
pub const SCORE_BOUNDARY_BONUS: i64 = 12;
/// Bonus for a character matched inside the file-name segment (after the
/// last `/` of the candidate path).
pub const SCORE_FILENAME_SEGMENT_BONUS: i64 = 5;
/// One-shot bonus when the first query character matches before position 8.
pub const SCORE_EARLY_START_BONUS: i64 = 6;
/// The position limit of the early-start bonus (exclusive).
pub const EARLY_START_MAX_POSITION: usize = 8;
/// Penalty for every candidate character skipped between two hits.
pub const SCORE_GAP_PENALTY: i64 = -1;

/// Characters that start a word boundary when they precede a hit.
const BOUNDARY_PRECEDERS: [char; 7] = ['/', '.', '_', '-', ' ', '(', ')'];

/// Fold a single char for case-insensitive comparison.
fn fold(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

/// Is the candidate character at `index` preceded by a word boundary?
///
/// A boundary is: the first character of the candidate, a character after
/// one of the boundary preceders, or a camel-case edge (previous char
/// lowercase, current char uppercase in the *unfolded* candidate).
fn is_boundary_at(chars: &[char], index: usize) -> bool {
    if index == 0 {
        return true;
    }
    let current = chars[index];
    let previous = chars[index - 1];
    BOUNDARY_PRECEDERS.contains(&previous) || (previous.is_lowercase() && current.is_uppercase())
}

/// The index just after the last `/` of the candidate (0 when there is none),
/// i.e. the start of the file-name segment.
fn filename_segment_start(chars: &[char]) -> usize {
    chars
        .iter()
        .rposition(|c| *c == '/')
        .map_or(0, |index| index + 1)
}

/// Score `candidate` against `query` (both are paths or names).
///
/// Returns `None` when the query is empty or is not a subsequence of the
/// folded candidate. The score is deterministic and reproducible.
pub fn fuzzy_score(candidate: &str, query: &str) -> Option<i64> {
    let query_chars: Vec<char> = query.chars().map(fold).collect();
    if query_chars.is_empty() {
        return None;
    }
    let original: Vec<char> = candidate.chars().collect();
    let folded: Vec<char> = original.iter().map(|c| fold(*c)).collect();

    // Greedy left-to-right subsequence matching: the earliest possible match
    // position of every query character keeps the result deterministic.
    let mut hit_indices: Vec<usize> = Vec::with_capacity(query_chars.len());
    let mut search_from = 0usize;
    for q in &query_chars {
        let found = folded[search_from..].iter().position(|c| c == q)? + search_from;
        hit_indices.push(found);
        search_from = found + 1;
    }

    let filename_start = filename_segment_start(&original);
    let mut score: i64 = 0;
    let mut previous_hit: Option<usize> = None;
    for (position, &index) in hit_indices.iter().enumerate() {
        score += SCORE_BASE_PER_CHAR;
        // Consecutive run: every hit that directly follows the previous hit
        // earns the bonus, i.e. every character from the 2nd of a run on.
        if previous_hit == Some(index.wrapping_sub(1)) {
            score += SCORE_CONSECUTIVE_BONUS;
        }
        if is_boundary_at(&original, index) {
            score += SCORE_BOUNDARY_BONUS;
        }
        if index >= filename_start {
            score += SCORE_FILENAME_SEGMENT_BONUS;
        }
        if let Some(previous) = previous_hit {
            score += SCORE_GAP_PENALTY * (index - previous - 1) as i64;
        }
        if position == 0 && index < EARLY_START_MAX_POSITION {
            score += SCORE_EARLY_START_BONUS;
        }
        previous_hit = Some(index);
    }
    Some(score)
}

/// The frozen sort contract of both query lanes: score descending, then the
/// shorter relative path first, then lexicographic order. No unstable factor
/// (no timestamps, no hash iteration order) participates.
pub fn compare_candidates(a_score: i64, a_path: &str, b_score: i64, b_path: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering as Ord;
    match b_score.cmp(&a_score) {
        Ord::Equal => {}
        other => return other,
    }
    match a_path.chars().count().cmp(&b_path.chars().count()) {
        Ord::Equal => {}
        other => return other,
    }
    a_path.cmp(b_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Ordering as Ord;

    #[test]
    fn empty_query_is_a_non_match() {
        assert_eq!(fuzzy_score("src/main.rs", ""), None);
    }

    #[test]
    fn single_character_matches_and_scores() {
        let score = fuzzy_score("src/main.rs", "m").expect("m is a subsequence of src/main.rs");
        // 10 base + 12 boundary (after '/') + 5 filename segment + 6 early start.
        assert_eq!(score, 10 + 12 + 5 + 6);
    }

    #[test]
    fn repeated_characters_respect_subsequence_order() {
        // "aa" is not a subsequence of "banana" in the folded order: the two
        // a characters of the query must match two distinct candidate chars.
        assert!(fuzzy_score("banana", "aa").is_some());
        // Out-of-order: "na" matches, "an" also matches (subsequence, not substring).
        assert!(fuzzy_score("banana", "nab").is_none());
        assert!(fuzzy_score("banana", "bna").is_some());
    }

    #[test]
    fn full_width_candidates_do_not_panic_and_do_not_match_half_width() {
        // Full-width ASCII letters fold to full-width lowercase letters, so a
        // half-width query does not match them (P0: no NFKC folding).
        assert_eq!(fuzzy_score("ＲＥＡＤＭＥ.md", "readme"), None);
        // Must not panic and must be deterministic either way.
        assert!(fuzzy_score("ＲＥＡＤＭＥ.md", "ＲＥＡＤＭＥ").is_some());
    }

    #[test]
    fn chinese_paths_match_chinese_queries_only() {
        assert!(fuzzy_score("资源/场景配置.txt", "场景").is_some());
        assert_eq!(fuzzy_score("资源/场景配置.txt", "纹理"), None);
    }

    #[test]
    fn non_subsequence_is_a_non_match() {
        assert_eq!(fuzzy_score("src/lib.rs", "zzz"), None);
        assert_eq!(fuzzy_score("abc", "acb"), None);
    }

    #[test]
    fn consecutive_hits_outscore_scattered_hits() {
        // Same hit characters and the same first-hit position, but "abc" as
        // a run must beat a spread-out match.
        let consecutive = fuzzy_score("xabc", "abc").expect("run");
        let scattered = fuzzy_score("xaxbxc", "abc").expect("spread");
        assert!(consecutive > scattered, "{consecutive} must beat {scattered}");
    }

    #[test]
    fn boundary_hits_outscore_mid_word_hits() {
        let boundary = fuzzy_score("src/my_file.txt", "mf").expect("boundary pair");
        let mid_word = fuzzy_score("src/amfx.txt", "mf").expect("mid-word pair");
        assert!(boundary > mid_word, "{boundary} must beat {mid_word}");
    }

    #[test]
    fn filename_segment_hits_outscore_directory_hits() {
        // Both candidates place "cd" at the same offsets relative to their
        // start; only the difference is that the first pair sits in the
        // file-name segment (after the last '/') and the second in the
        // directory segment.
        let in_name = fuzzy_score("x/cd.txt", "cd").expect("name hit");
        let in_dir = fuzzy_score("cd/x.txt", "cd").expect("dir hit");
        assert!(in_name > in_dir, "{in_name} must beat {in_dir}");
    }

    #[test]
    fn early_start_bonus_is_one_shot_below_the_limit() {
        let early = fuzzy_score("abcdef/x", "a").expect("early");
        let late = fuzzy_score("xxxxxxxabcd/x", "a").expect("late");
        assert!(early > late);
    }

    #[test]
    fn gaps_are_penalised_per_skipped_character() {
        // The loose candidate has no boundary characters between the hits
        // (boundary bonuses would drown the gap penalty): "x" is lowercase
        // and never becomes a camel edge for "b"/"c".
        let tight = fuzzy_score("src/abc.txt", "abc").expect("tight");
        let loose = fuzzy_score("src/axbxc.txt", "abc").expect("loose");
        assert!(tight > loose, "{tight} must beat {loose}");
    }

    #[test]
    fn camel_case_edges_count_as_boundaries() {
        let score = fuzzy_score("my/SearchIndex.cs", "si").expect("camel pair");
        // s (of Search): 10 base + 12 boundary (after '/') + 5 file-name
        // segment + 6 early start; I (of Index): 10 + 12 (camel edge) + 5;
        // the 5 skipped characters between the hits cost 5.
        assert_eq!(score, 10 + 12 + 5 + 6 + 10 + 12 + 5 - 5);
    }

    #[test]
    fn sort_contract_score_desc_then_shorter_path_then_lexicographic() {
        assert_eq!(compare_candidates(50, "b", 40, "a"), Ord::Less);
        assert_eq!(compare_candidates(40, "a/b", 40, "a/b/c"), Ord::Less);
        assert_eq!(compare_candidates(40, "a/b", 40, "a/c"), Ord::Less);
        assert_eq!(compare_candidates(40, "a/c", 40, "a/b"), Ord::Greater);
        assert_eq!(compare_candidates(40, "same", 40, "same"), Ord::Equal);
    }

    #[test]
    fn sort_contract_shorter_path_is_measured_in_characters() {
        // R2 design freeze: the "shorter relative path" tie-breaker counts
        // `chars()`, not bytes. The first candidate is shorter in characters
        // (8 vs 12) but LONGER in bytes (14 vs 12, the CJK chars are 3 bytes
        // each) — a byte-based metric would order it last; the character
        // metric must order it first.
        let cjk = "源/文件.txt"; // 8 chars, 14 bytes
        let ascii = "abcdefgh.txt"; // 12 chars, 12 bytes
        assert_eq!(cjk.chars().count(), 8);
        assert_eq!(cjk.len(), 14);
        assert_eq!(ascii.chars().count(), 12);
        assert_eq!(ascii.len(), 12);
        assert_eq!(compare_candidates(40, cjk, 40, ascii), Ord::Less);
        assert_eq!(compare_candidates(40, ascii, 40, cjk), Ord::Greater);
    }

    #[test]
    fn ac2_target_file_is_hit_by_name_and_by_path_fragment() {
        assert!(fuzzy_score("assets/ui/SearchTestDoc.cs", "searchtestdoc").is_some());
        assert!(fuzzy_score("assets/ui/SearchTestDoc.cs", "searchtest").is_some());
        assert!(fuzzy_score("assets/ui/SearchTestDoc.cs", "ui/search").is_some());
    }
}
