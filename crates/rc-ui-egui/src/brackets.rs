//! 语法感知的括号匹配与导航辅助。
//!
//! 只扫描未高亮为字符串或注释的括号；默认匹配与 VS Code 一致：`()`、`[]`、
//! `{}` 三类括号分别独立计数，也支持 `contributes.languages.configuration`
//! 提供的单字符自定义括号对，支持多行、UTF-8 和多光标。

use rc_core::{Point, TextBuffer};

/// Upper bound for one bracket search, so a malformed or huge file can never
/// turn cursor navigation into an unbounded main-thread scan.
const MAX_BRACKET_SCAN_CHARS: usize = 200_000;

/// 一对匹配括号在字符坐标系中的位置。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct BracketPair {
    pub open: usize,
    pub close: usize,
}

/// Default bracket pairs used when no single-character language configuration
/// overrides are supplied.
pub(super) const DEFAULT_BRACKET_PAIRS: &[(char, char)] = &[('(', ')'), ('[', ']'), ('{', '}')];

fn closing_for(open: char, pairs: &[(char, char)]) -> Option<char> {
    pairs
        .iter()
        .find(|(candidate, _)| *candidate == open)
        .map(|(_, close)| *close)
}

fn opening_for(close: char, pairs: &[(char, char)]) -> Option<char> {
    pairs
        .iter()
        .find(|(_, candidate)| *candidate == close)
        .map(|(open, _)| *open)
}

fn pair_index(open: char, pairs: &[(char, char)]) -> Option<usize> {
    pairs.iter().position(|(candidate, _)| *candidate == open)
}

pub(super) fn is_bracket_with_pairs(ch: char, pairs: &[(char, char)]) -> bool {
    closing_for(ch, pairs).is_some() || opening_for(ch, pairs).is_some()
}

fn ignored_at(buffer: &TextBuffer, offset: usize, is_ignored: &impl Fn(Point) -> bool) -> bool {
    offset < buffer.len_chars() && is_ignored(buffer.char_to_point(offset))
}

/// 从指定括号字符位置出发，查找同类括号的配对项。
#[cfg(test)]
pub(super) fn match_bracket_at(
    buffer: &TextBuffer,
    offset: usize,
    is_ignored: &impl Fn(Point) -> bool,
) -> Option<BracketPair> {
    match_bracket_at_with_pairs(buffer, offset, is_ignored, DEFAULT_BRACKET_PAIRS)
}

pub(super) fn match_bracket_at_with_pairs(
    buffer: &TextBuffer,
    offset: usize,
    is_ignored: &impl Fn(Point) -> bool,
    pairs: &[(char, char)],
) -> Option<BracketPair> {
    if offset >= buffer.len_chars() || ignored_at(buffer, offset, is_ignored) {
        return None;
    }
    let ch = buffer.rope().get_char(offset)?;

    if let Some(close) = closing_for(ch, pairs) {
        let mut depth = 0usize;
        for (step, candidate) in buffer
            .rope()
            .chars_at(offset + 1)
            .take(MAX_BRACKET_SCAN_CHARS)
            .enumerate()
        {
            let index = offset + 1 + step;
            if candidate != ch && candidate != close {
                continue;
            }
            if ignored_at(buffer, index, is_ignored) {
                continue;
            }
            if candidate == ch {
                depth = depth.saturating_add(1);
            } else if depth == 0 {
                return Some(BracketPair {
                    open: offset,
                    close: index,
                });
            } else {
                depth -= 1;
            }
        }
        return None;
    }

    let open = opening_for(ch, pairs)?;
    let mut depth = 0usize;
    for (step, candidate) in buffer
        .rope()
        .chars_at(offset)
        .reversed()
        .take(MAX_BRACKET_SCAN_CHARS)
        .enumerate()
    {
        let index = offset.checked_sub(step + 1)?;
        if candidate != ch && candidate != open {
            continue;
        }
        if ignored_at(buffer, index, is_ignored) {
            continue;
        }
        if candidate == ch {
            depth = depth.saturating_add(1);
        } else if depth == 0 {
            return Some(BracketPair {
                open: index,
                close: offset,
            });
        } else {
            depth -= 1;
        }
    }
    None
}

/// 光标位于括号字符之前或之后一格时都算位于该括号上，行为对齐 VS Code
/// 的包含端点位置范围；优先判断光标右侧字符，再判断左侧字符。
#[cfg(test)]
pub(super) fn match_bracket_at_cursor(
    buffer: &TextBuffer,
    cursor_offset: usize,
    is_ignored: &impl Fn(Point) -> bool,
) -> Option<BracketPair> {
    match_bracket_at_cursor_with_pairs(buffer, cursor_offset, is_ignored, DEFAULT_BRACKET_PAIRS)
}

pub(super) fn match_bracket_at_cursor_with_pairs(
    buffer: &TextBuffer,
    cursor_offset: usize,
    is_ignored: &impl Fn(Point) -> bool,
    pairs: &[(char, char)],
) -> Option<BracketPair> {
    let len = buffer.len_chars();
    let cursor_offset = cursor_offset.min(len);
    let mut candidates = [usize::MAX; 2];
    let mut count = 0usize;
    if cursor_offset < len {
        candidates[count] = cursor_offset;
        count += 1;
    }
    if cursor_offset > 0 {
        candidates[count] = cursor_offset - 1;
        count += 1;
    }
    for &offset in &candidates[..count] {
        let Some(ch) = buffer.rope().get_char(offset) else {
            continue;
        };
        if !is_bracket_with_pairs(ch, pairs) {
            continue;
        }
        if let Some(pair) = match_bracket_at_with_pairs(buffer, offset, is_ignored, pairs) {
            return Some(pair);
        }
    }
    None
}

/// 查找严格包围光标的最近一对括号。
///
/// 参考 VS Code 的线性回退算法：先向左有界扫描，分别记录三类括号最近的
/// 未闭合开括号；再按“开括号离光标最近优先”向右为它们寻找闭合括号。
/// 典型情况下只扫描附近几行，最坏扫描量也有固定上限。
#[cfg(test)]
pub(super) fn find_enclosing_brackets(
    buffer: &TextBuffer,
    cursor_offset: usize,
    is_ignored: &impl Fn(Point) -> bool,
) -> Option<BracketPair> {
    find_enclosing_brackets_with_pairs(buffer, cursor_offset, is_ignored, DEFAULT_BRACKET_PAIRS)
}

pub(super) fn find_enclosing_brackets_with_pairs(
    buffer: &TextBuffer,
    cursor_offset: usize,
    is_ignored: &impl Fn(Point) -> bool,
    pairs: &[(char, char)],
) -> Option<BracketPair> {
    if pairs.is_empty() {
        return None;
    }
    let len = buffer.len_chars();
    let cursor_offset = cursor_offset.min(len);
    let mut closes = vec![0usize; pairs.len()];
    let mut openers: Vec<Option<usize>> = vec![None; pairs.len()];
    let mut found = 0usize;

    for (step, ch) in buffer
        .rope()
        .chars_at(cursor_offset)
        .reversed()
        .take(MAX_BRACKET_SCAN_CHARS)
        .enumerate()
    {
        let Some(offset) = cursor_offset.checked_sub(step + 1) else {
            break;
        };
        if !is_bracket_with_pairs(ch, pairs) || ignored_at(buffer, offset, is_ignored) {
            continue;
        }
        if let Some(open) = opening_for(ch, pairs) {
            if let Some(index) = pair_index(open, pairs) {
                closes[index] = closes[index].saturating_add(1);
            }
        } else if closing_for(ch, pairs).is_some() {
            let Some(index) = pair_index(ch, pairs) else {
                continue;
            };
            if closes[index] > 0 {
                closes[index] -= 1;
            } else if openers[index].is_none() {
                openers[index] = Some(offset);
                found += 1;
                if found == pairs.len() {
                    break;
                }
            }
        }
    }

    let mut candidates: Vec<usize> = openers.into_iter().flatten().collect();
    candidates.sort_unstable_by(|left, right| right.cmp(left));
    candidates
        .into_iter()
        .find_map(|open| match_bracket_at_with_pairs(buffer, open, is_ignored, pairs))
}

/// 从光标处向右查找第一个未被字符串/注释高亮覆盖的括号字符。
#[cfg(test)]
pub(super) fn find_next_bracket(
    buffer: &TextBuffer,
    cursor_offset: usize,
    is_ignored: &impl Fn(Point) -> bool,
) -> Option<usize> {
    find_next_bracket_with_pairs(buffer, cursor_offset, is_ignored, DEFAULT_BRACKET_PAIRS)
}

pub(super) fn find_next_bracket_with_pairs(
    buffer: &TextBuffer,
    cursor_offset: usize,
    is_ignored: &impl Fn(Point) -> bool,
    pairs: &[(char, char)],
) -> Option<usize> {
    let cursor_offset = cursor_offset.min(buffer.len_chars());
    for (step, ch) in buffer
        .rope()
        .chars_at(cursor_offset)
        .take(MAX_BRACKET_SCAN_CHARS)
        .enumerate()
    {
        if !is_bracket_with_pairs(ch, pairs) {
            continue;
        }
        let offset = cursor_offset + step;
        if !ignored_at(buffer, offset, is_ignored) {
            return Some(offset);
        }
    }
    None
}

/// 判断折叠光标是否落在括号占用的闭区间 `[offset, offset + 1]` 内。
pub(super) fn cursor_touches_bracket(cursor_offset: usize, bracket_offset: usize) -> bool {
    cursor_offset == bracket_offset || cursor_offset == bracket_offset.saturating_add(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn never_ignored(_: Point) -> bool {
        false
    }

    #[test]
    fn matches_nested_and_multiline_brackets() {
        let buffer = TextBuffer::from_str("fn a() {\n    let x = [(1 + 2)];\n}\n");
        let outer = match_bracket_at(&buffer, 7, &never_ignored).unwrap();
        assert_eq!(outer, BracketPair { open: 7, close: 32 });
        assert_eq!(
            match_bracket_at(&buffer, 21, &never_ignored),
            Some(BracketPair {
                open: 21,
                close: 29
            })
        );
    }

    #[test]
    fn cursor_touches_either_side_and_prefers_right_bracket() {
        let buffer = TextBuffer::from_str("()");
        assert_eq!(
            match_bracket_at_cursor(&buffer, 0, &never_ignored),
            Some(BracketPair { open: 0, close: 1 })
        );
        assert_eq!(
            match_bracket_at_cursor(&buffer, 1, &never_ignored),
            Some(BracketPair { open: 0, close: 1 })
        );
        assert_eq!(
            match_bracket_at_cursor(&buffer, 2, &never_ignored),
            Some(BracketPair { open: 0, close: 1 })
        );
    }

    #[test]
    fn ignored_ranges_do_not_balance_outer_brackets() {
        let buffer = TextBuffer::from_str("(( ignored ))\n");
        let ignored = |point: Point| point.line == 0 && (1..=11).contains(&point.column);
        assert_eq!(
            match_bracket_at(&buffer, 0, &ignored),
            Some(BracketPair { open: 0, close: 12 })
        );
        assert_eq!(match_bracket_at(&buffer, 1, &ignored), None);
        assert_eq!(find_next_bracket(&buffer, 2, &ignored), Some(12));
    }

    #[test]
    fn enclosing_prefers_innermost_pair_before_and_after_cursor() {
        let buffer = TextBuffer::from_str("outside { outer [ inner { x } ] tail }");
        let cursor = 25;
        assert_eq!(
            find_enclosing_brackets(&buffer, cursor, &never_ignored),
            Some(BracketPair {
                open: 24,
                close: 28
            })
        );
        let cursor = 19;
        assert_eq!(
            find_enclosing_brackets(&buffer, cursor, &never_ignored),
            Some(BracketPair {
                open: 16,
                close: 30
            })
        );
    }

    #[test]
    fn next_bracket_respects_utf8_char_offsets() {
        let buffer = TextBuffer::from_str("中文 (value)");
        assert_eq!(find_next_bracket(&buffer, 0, &never_ignored), Some(3));
        assert_eq!(
            match_bracket_at(&buffer, 3, &never_ignored),
            Some(BracketPair { open: 3, close: 9 })
        );
    }
    #[test]
    fn custom_single_character_pairs_match_and_find_enclosing() {
        let pairs = [('«', '»'), ('‹', '›')];
        let buffer = TextBuffer::from_str("«outer ‹inner› tail»");
        let inner_open = "«outer ".chars().count();
        let inner_close = inner_open + "‹inner›".chars().count() - 1;
        let outer_close = buffer.len_chars() - 1;
        assert!(is_bracket_with_pairs('«', &pairs));
        assert!(!is_bracket_with_pairs('(', &pairs));
        assert_eq!(match_bracket_at(&buffer, 0, &never_ignored), None);
        assert_eq!(
            match_bracket_at_with_pairs(&buffer, 0, &never_ignored, &pairs),
            Some(BracketPair {
                open: 0,
                close: outer_close,
            })
        );
        assert_eq!(
            match_bracket_at_with_pairs(&buffer, inner_open, &never_ignored, &pairs),
            Some(BracketPair {
                open: inner_open,
                close: inner_close,
            })
        );
        assert_eq!(
            find_enclosing_brackets_with_pairs(&buffer, inner_open + 2, &never_ignored, &pairs),
            Some(BracketPair {
                open: inner_open,
                close: inner_close,
            })
        );
        assert_eq!(
            find_next_bracket_with_pairs(&buffer, 1, &never_ignored, &pairs),
            Some(inner_open)
        );
    }
}
