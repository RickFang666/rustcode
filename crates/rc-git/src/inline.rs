//! Character-level inline diff for modified lines.
//!
//! The Git diff viewer uses this to highlight the changed spans inside a
//! modified old/new line pair, mirroring VS Code's diff editor word/character
//! decorations. The implementation trims the common prefix and suffix, then
//! runs a bounded LCS over the remaining characters. Equal runs of at most one
//! character between changes are coalesced, and dissimilar mid-sections are
//! highlighted as a single block instead of scattered characters. Oversized
//! inputs fall back to highlighting the whole trimmed middle and set
//! [`InlineDiff::approximate`].

use std::ops::Range;

/// Maximum `old_mid.len() * new_mid.len()` cells for the LCS table.
const MAX_LCS_CELLS: usize = 250_000;
/// Equal runs at or below this length between two change blocks are merged.
const MERGE_EQUAL_RUN: usize = 1;

/// Changed character ranges in a modified line pair.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InlineDiff {
    /// Changed character ranges in the old line (character offsets).
    pub old_ranges: Vec<Range<usize>>,
    /// Changed character ranges in the new line (character offsets).
    pub new_ranges: Vec<Range<usize>>,
    /// True when the LCS budget forced a whole-middle fallback highlight.
    pub approximate: bool,
}

impl InlineDiff {
    pub fn is_empty(&self) -> bool {
        self.old_ranges.is_empty() && self.new_ranges.is_empty()
    }
}

/// Compute character-level change ranges between two single lines.
pub fn inline_diff(old: &str, new: &str) -> InlineDiff {
    let old_chars: Vec<char> = old.chars().collect();
    let new_chars: Vec<char> = new.chars().collect();
    inline_diff_chars(&old_chars, &new_chars)
}

/// Character-slice variant used by tests and callers that already hold chars.
pub fn inline_diff_chars(old: &[char], new: &[char]) -> InlineDiff {
    if old == new {
        return InlineDiff::default();
    }
    let common = old.len().min(new.len());
    let mut prefix = 0usize;
    while prefix < common && old[prefix] == new[prefix] {
        prefix += 1;
    }
    let max_suffix = common - prefix;
    let mut suffix = 0usize;
    while suffix < max_suffix && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix] {
        suffix += 1;
    }
    let old_mid = &old[prefix..old.len() - suffix];
    let new_mid = &new[prefix..new.len() - suffix];
    if old_mid.is_empty() && new_mid.is_empty() {
        return InlineDiff::default();
    }
    if old_mid.is_empty() {
        return InlineDiff {
            old_ranges: Vec::new(),
            new_ranges: std::iter::once(prefix..prefix + new_mid.len()).collect(),
            approximate: false,
        };
    }
    if new_mid.is_empty() {
        return InlineDiff {
            old_ranges: std::iter::once(prefix..prefix + old_mid.len()).collect(),
            new_ranges: Vec::new(),
            approximate: false,
        };
    }
    if old_mid.len().saturating_mul(new_mid.len()) > MAX_LCS_CELLS {
        return InlineDiff {
            old_ranges: std::iter::once(prefix..prefix + old_mid.len()).collect(),
            new_ranges: std::iter::once(prefix..prefix + new_mid.len()).collect(),
            approximate: true,
        };
    }
    let blocks = lcs_change_blocks(old_mid, new_mid);
    let merged = merge_short_equal_runs(blocks, MERGE_EQUAL_RUN);
    InlineDiff {
        old_ranges: merged
            .iter()
            .filter(|(old_range, _)| !old_range.is_empty())
            .map(|(old_range, _)| prefix + old_range.start..prefix + old_range.end)
            .collect(),
        new_ranges: merged
            .iter()
            .filter(|(_, new_range)| !new_range.is_empty())
            .map(|(_, new_range)| prefix + new_range.start..prefix + new_range.end)
            .collect(),
        approximate: false,
    }
}

/// Longest-common-subsequence change blocks between two slices, in slice-local
/// character coordinates. Blocks with an empty side represent pure insertions
/// or deletions. Dissimilar slices collapse into one whole-middle block.
fn lcs_change_blocks(old: &[char], new: &[char]) -> Vec<(Range<usize>, Range<usize>)> {
    let rows = old.len();
    let cols = new.len();
    if rows == 0 || cols == 0 {
        return vec![(0..rows, 0..cols)];
    }
    let stride = cols + 1;
    let mut dp = vec![0u32; (rows + 1) * stride];
    for i in (0..rows).rev() {
        for j in (0..cols).rev() {
            dp[i * stride + j] = if old[i] == new[j] {
                dp[(i + 1) * stride + j + 1] + 1
            } else {
                dp[(i + 1) * stride + j].max(dp[i * stride + j + 1])
            };
        }
    }
    let lcs_len = dp[0] as usize;
    if lcs_len * 2 < rows.min(cols) {
        return vec![(0..rows, 0..cols)];
    }
    let mut matched = Vec::with_capacity(lcs_len);
    let (mut i, mut j) = (0usize, 0usize);
    while i < rows && j < cols {
        if old[i] == new[j] {
            matched.push((i, j));
            i += 1;
            j += 1;
        } else if dp[(i + 1) * stride + j] >= dp[i * stride + j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    let mut blocks = Vec::new();
    let (mut old_pos, mut new_pos) = (0usize, 0usize);
    for (match_old, match_new) in matched {
        if old_pos < match_old || new_pos < match_new {
            blocks.push((old_pos..match_old, new_pos..match_new));
        }
        old_pos = match_old + 1;
        new_pos = match_new + 1;
    }
    if old_pos < rows || new_pos < cols {
        blocks.push((old_pos..rows, new_pos..cols));
    }
    blocks
}

/// Merge adjacent change blocks separated by a short equal run so small
/// coincidental matches do not fragment a replacement into confetti.
fn merge_short_equal_runs(
    blocks: Vec<(Range<usize>, Range<usize>)>,
    max_equal: usize,
) -> Vec<(Range<usize>, Range<usize>)> {
    let mut merged: Vec<(Range<usize>, Range<usize>)> = Vec::new();
    for (old_range, new_range) in blocks {
        if let Some(last) = merged.last_mut() {
            let equal_old = old_range.start.saturating_sub(last.0.end);
            let equal_new = new_range.start.saturating_sub(last.1.end);
            if equal_old == equal_new && equal_old <= max_equal {
                last.0.end = old_range.end;
                last.1.end = new_range.end;
                continue;
            }
        }
        merged.push((old_range, new_range));
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(start: usize, end: usize) -> Range<usize> {
        start..end
    }

    #[test]
    fn identical_and_trivial_lines_have_no_or_single_sided_ranges() {
        assert!(inline_diff("let x = 1;", "let x = 1;").is_empty());
        assert!(inline_diff("", "").is_empty());

        let appended = inline_diff("foo", "foobar");
        assert!(appended.old_ranges.is_empty());
        assert_eq!(appended.new_ranges, vec![range(3, 6)]);

        let removed = inline_diff("foobar", "foo");
        assert_eq!(removed.old_ranges, vec![range(3, 6)]);
        assert!(removed.new_ranges.is_empty());

        let empty_to_text = inline_diff("", "hello");
        assert_eq!(empty_to_text.new_ranges, vec![range(0, 5)]);
        let text_to_empty = inline_diff("hello", "");
        assert_eq!(text_to_empty.old_ranges, vec![range(0, 5)]);
    }

    #[test]
    fn trims_common_prefix_and_suffix_before_diffing() {
        let single = inline_diff("abcXabc", "abcYabc");
        assert_eq!(single.old_ranges, vec![range(3, 4)]);
        assert_eq!(single.new_ranges, vec![range(3, 4)]);

        let structural = inline_diff("let x = 1;", "let y = 2;");
        assert_eq!(structural.old_ranges, vec![range(4, 5), range(8, 9)]);
        assert_eq!(structural.new_ranges, vec![range(4, 5), range(8, 9)]);
        assert!(!structural.approximate);
    }

    #[test]
    fn uses_character_offsets_for_cjk_and_emoji() {
        let cjk = inline_diff("变量名 = 1", "变量值 = 2");
        assert_eq!(cjk.old_ranges, vec![range(2, 3), range(6, 7)]);
        assert_eq!(cjk.new_ranges, vec![range(2, 3), range(6, 7)]);

        let emoji = inline_diff("😀 hello", "😀 world");
        // One emoji is one char: prefix is 2 chars ("😀 "), then "hello" vs "world"
        // is dissimilar, so the whole middle is one range on each side.
        assert_eq!(emoji.old_ranges, vec![range(2, 7)]);
        assert_eq!(emoji.new_ranges, vec![range(2, 7)]);
    }

    #[test]
    fn dissimilar_lines_highlight_one_block_instead_of_scattered_chars() {
        let diff = inline_diff("completely different", "nothing shared here");
        assert_eq!(diff.old_ranges.len(), 1);
        assert_eq!(diff.new_ranges.len(), 1);
        assert_eq!(diff.old_ranges[0], 0..20);
        assert_eq!(diff.new_ranges[0], 0..19);
        assert!(!diff.approximate);

        let one = inline_diff("alpha", "beta");
        // The shared trailing "a" is trimmed as a suffix before diffing.
        assert_eq!(one.old_ranges, vec![range(0, 4)]);
        assert_eq!(one.new_ranges, vec![range(0, 3)]);
    }

    #[test]
    fn oversized_inputs_fall_back_to_whole_middle_range() {
        let old = "a".repeat(600);
        let new = "b".repeat(600);
        let diff = inline_diff(&old, &new);
        assert!(diff.approximate);
        assert_eq!(diff.old_ranges, vec![range(0, 600)]);
        assert_eq!(diff.new_ranges, vec![range(0, 600)]);

        let prefixed_old = format!("prefix{}", "a".repeat(600));
        let prefixed_new = format!("prefix{}", "b".repeat(600));
        let diff = inline_diff(&prefixed_old, &prefixed_new);
        assert!(diff.approximate);
        assert_eq!(diff.old_ranges, vec![range(6, 606)]);
        assert_eq!(diff.new_ranges, vec![range(6, 606)]);
    }

    #[test]
    fn collapses_short_equal_runs_between_changes() {
        // LCS keeps the middle character, but a one-character equal run is
        // merged into a single replacement range on both sides.
        let diff = inline_diff("aaXbYcc", "aaPbQcc");
        assert_eq!(diff.old_ranges, vec![range(2, 5)]);
        assert_eq!(diff.new_ranges, vec![range(2, 5)]);

        // A longer meaningful equal run keeps two separate change blocks.
        let kept = inline_diff("letOldName = 1;", "letNewName = 2;");
        assert_eq!(kept.old_ranges, vec![range(3, 7), range(13, 14)]);
        assert_eq!(kept.new_ranges, vec![range(3, 7), range(13, 14)]);
    }
}
