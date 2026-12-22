//! 光标移动相关的纯函数：词边界、括号匹配。
//!
//! 这些逻辑与 UI 无关，全部基于 `Rope` 直接实现，便于单元测试，
//! 也方便 M1 的 GPUI 输入层直接复用。

use std::ops::Range;

use regex::Regex;
use ropey::Rope;

/// VS Code's default `editor.wordSeparators` setting.
pub const USUAL_WORD_SEPARATORS: &str = "`~!@#$%^&*()-=+[{]}\\|;:'\",.<>/?";

/// 字符类别（用于词边界判断）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CharKind {
    /// 字母、数字、下划线。
    Word,
    /// 空白。
    Whitespace,
    /// 其他符号。
    Punctuation,
}

/// 判断字符所属类别。
pub fn char_kind(c: char) -> CharKind {
    if c.is_alphanumeric() || c == '_' {
        CharKind::Word
    } else if c.is_whitespace() {
        CharKind::Whitespace
    } else {
        CharKind::Punctuation
    }
}

/// 光标所在「词」的区间。
pub fn word_range(rope: &Rope, offset: usize) -> Range<usize> {
    let len = rope.len_chars();
    let offset = offset.min(len);
    if offset >= len {
        return len..len;
    }

    let kind = char_kind(rope.get_char(offset).unwrap_or(' '));
    let mut start = offset;
    while start > 0 && char_kind(rope.get_char(start - 1).unwrap_or(' ')) == kind {
        start -= 1;
    }

    let mut end = offset + 1;
    while end < len && char_kind(rope.get_char(end).unwrap_or(' ')) == kind {
        end += 1;
    }

    start..end
}

/// 上一个词边界（`Ctrl+Left`）。
pub fn prev_word_boundary(rope: &Rope, offset: usize) -> usize {
    let mut i = offset.min(rope.len_chars());
    while i > 0 && rope.get_char(i - 1).unwrap_or(' ').is_whitespace() {
        i -= 1;
    }
    if i == 0 {
        return 0;
    }
    let kind = char_kind(rope.get_char(i - 1).unwrap_or(' '));
    while i > 0 && char_kind(rope.get_char(i - 1).unwrap_or(' ')) == kind {
        i -= 1;
    }
    i
}

/// 下一个词边界（`Ctrl+Right`）。
pub fn next_word_boundary(rope: &Rope, offset: usize) -> usize {
    let len = rope.len_chars();
    let mut i = offset.min(len);
    while i < len && rope.get_char(i).unwrap_or(' ').is_whitespace() {
        i += 1;
    }
    if i >= len {
        return len;
    }
    let kind = char_kind(rope.get_char(i).unwrap_or(' '));
    while i < len && char_kind(rope.get_char(i).unwrap_or(' ')) == kind {
        i += 1;
    }
    i
}

fn line_content_bounds(rope: &Rope, line: usize) -> (usize, usize) {
    let start = rope.line_to_char(line);
    let next_line = line.saturating_add(1);
    let mut end = if next_line < rope.len_lines() {
        rope.line_to_char(next_line)
    } else {
        rope.len_chars()
    };
    while end > start && matches!(rope.get_char(end - 1), Some('\r' | '\n')) {
        end -= 1;
    }
    (start, end)
}

fn patterned_line_kinds(
    rope: &Rope,
    line_start: usize,
    line_end: usize,
    pattern: &Regex,
) -> Vec<CharKind> {
    let text = rope.slice(line_start..line_end).to_string();
    let chars: Vec<char> = text.chars().collect();
    let mut is_word = vec![false; chars.len()];
    for matched in pattern.find_iter(&text) {
        if matched.start() == matched.end() {
            continue;
        }
        let start = text[..matched.start()].chars().count();
        let end = text[..matched.end()].chars().count();
        for flag in &mut is_word[start.min(chars.len())..end.min(chars.len())] {
            *flag = true;
        }
    }
    chars
        .iter()
        .zip(is_word)
        .map(|(ch, word)| {
            if word {
                CharKind::Word
            } else if ch.is_whitespace() {
                CharKind::Whitespace
            } else {
                CharKind::Punctuation
            }
        })
        .collect()
}

fn separator_line_kinds(
    rope: &Rope,
    line_start: usize,
    line_end: usize,
    separators: &str,
) -> Vec<CharKind> {
    rope.slice(line_start..line_end)
        .chars()
        .map(|ch| {
            if ch.is_whitespace() {
                CharKind::Whitespace
            } else if separators.contains(ch) {
                CharKind::Punctuation
            } else {
                CharKind::Word
            }
        })
        .collect()
}

/// Word range using VS Code `editor.wordSeparators` classification.
pub fn word_range_with_separators(rope: &Rope, offset: usize, separators: &str) -> Range<usize> {
    let len = rope.len_chars();
    let offset = offset.min(len);
    if offset >= len {
        return len..len;
    }
    let line = rope.char_to_line(offset);
    let (line_start, line_end) = line_content_bounds(rope, line);
    let line_len = line_end.saturating_sub(line_start);
    if line_len == 0 {
        return offset..offset;
    }
    let kinds = separator_line_kinds(rope, line_start, line_end, separators);
    let column = offset.saturating_sub(line_start).min(line_len - 1);
    let kind = kinds[column];
    let mut start = column;
    while start > 0 && kinds[start - 1] == kind {
        start -= 1;
    }
    let mut end = column + 1;
    while end < line_len && kinds[end] == kind {
        end += 1;
    }
    (line_start + start)..(line_start + end)
}

/// Previous word boundary using VS Code `editor.wordSeparators` classification.
pub fn prev_word_boundary_with_separators(rope: &Rope, offset: usize, separators: &str) -> usize {
    let len = rope.len_chars();
    let offset = offset.min(len);
    if offset == 0 {
        return 0;
    }
    let line = rope.char_to_line(offset.min(len - 1));
    let (line_start, line_end) = line_content_bounds(rope, line);
    if offset <= line_start || offset > line_end {
        return prev_word_boundary_with_separators_across_lines(rope, offset, separators);
    }
    let kinds = separator_line_kinds(rope, line_start, line_end, separators);
    let mut column = offset - line_start;
    while column > 0 && kinds[column - 1] == CharKind::Whitespace {
        column -= 1;
    }
    if column == 0 {
        return prev_word_boundary_with_separators_across_lines(rope, offset, separators);
    }
    let kind = kinds[column - 1];
    while column > 0 && kinds[column - 1] == kind {
        column -= 1;
    }
    line_start + column
}

fn prev_word_boundary_with_separators_across_lines(
    rope: &Rope,
    offset: usize,
    separators: &str,
) -> usize {
    let mut i = offset.min(rope.len_chars());
    while i > 0 && rope.get_char(i - 1).is_some_and(char::is_whitespace) {
        i -= 1;
    }
    if i == 0 {
        return 0;
    }
    let kind = separator_char_kind(rope.get_char(i - 1).unwrap_or(' '), separators);
    while i > 0 && separator_char_kind(rope.get_char(i - 1).unwrap_or(' '), separators) == kind {
        i -= 1;
    }
    i
}

/// Next word boundary using VS Code `editor.wordSeparators` classification.
pub fn next_word_boundary_with_separators(rope: &Rope, offset: usize, separators: &str) -> usize {
    let len = rope.len_chars();
    let offset = offset.min(len);
    if offset >= len {
        return len;
    }
    let line = rope.char_to_line(offset);
    let (line_start, line_end) = line_content_bounds(rope, line);
    if offset >= line_end {
        return next_word_boundary_with_separators_across_lines(rope, offset, separators);
    }
    let kinds = separator_line_kinds(rope, line_start, line_end, separators);
    let mut column = offset - line_start;
    while column < kinds.len() && kinds[column] == CharKind::Whitespace {
        column += 1;
    }
    if column >= kinds.len() {
        return next_word_boundary_with_separators_across_lines(rope, offset, separators);
    }
    let kind = kinds[column];
    while column < kinds.len() && kinds[column] == kind {
        column += 1;
    }
    line_start + column
}

fn next_word_boundary_with_separators_across_lines(
    rope: &Rope,
    offset: usize,
    separators: &str,
) -> usize {
    let len = rope.len_chars();
    let mut i = offset.min(len);
    while i < len && rope.get_char(i).is_some_and(char::is_whitespace) {
        i += 1;
    }
    if i >= len {
        return len;
    }
    let kind = separator_char_kind(rope.get_char(i).unwrap_or(' '), separators);
    while i < len && separator_char_kind(rope.get_char(i).unwrap_or(' '), separators) == kind {
        i += 1;
    }
    i
}

fn separator_char_kind(ch: char, separators: &str) -> CharKind {
    if ch.is_whitespace() {
        CharKind::Whitespace
    } else if separators.contains(ch) {
        CharKind::Punctuation
    } else {
        CharKind::Word
    }
}

/// Pattern-aware variant of [`word_range`] for language-configuration `wordPattern`.
///
/// The regex is evaluated on the caret's current line (newlines are never part
/// of a word range); characters covered by regex matches are `Word`, remaining
/// whitespace/punctuation groups behave like the built-in classifier.
pub fn word_range_with_pattern(rope: &Rope, offset: usize, pattern: &Regex) -> Range<usize> {
    let len = rope.len_chars();
    let offset = offset.min(len);
    if offset >= len {
        return len..len;
    }
    let line = rope.char_to_line(offset);
    let (line_start, line_end) = line_content_bounds(rope, line);
    let line_len = line_end.saturating_sub(line_start);
    if line_len == 0 {
        return offset..offset;
    }
    let kinds = patterned_line_kinds(rope, line_start, line_end, pattern);
    let column = (offset.saturating_sub(line_start)).min(line_len - 1);
    let kind = kinds[column];
    let mut start = column;
    while start > 0 && kinds[start - 1] == kind {
        start -= 1;
    }
    let mut end = column + 1;
    while end < line_len && kinds[end] == kind {
        end += 1;
    }
    (line_start + start)..(line_start + end)
}

/// Pattern-aware variant of [`prev_word_boundary`].
pub fn prev_word_boundary_with_pattern(rope: &Rope, offset: usize, pattern: &Regex) -> usize {
    let len = rope.len_chars();
    let offset = offset.min(len);
    if offset == 0 {
        return 0;
    }
    let line = rope.char_to_line(offset.min(len - 1));
    let (line_start, line_end) = line_content_bounds(rope, line);
    if offset <= line_start || offset > line_end {
        return prev_word_boundary(rope, offset);
    }
    let kinds = patterned_line_kinds(rope, line_start, line_end, pattern);
    let mut column = offset - line_start;
    while column > 0 && kinds[column - 1] == CharKind::Whitespace {
        column -= 1;
    }
    if column == 0 {
        return prev_word_boundary(rope, offset);
    }
    let kind = kinds[column - 1];
    while column > 0 && kinds[column - 1] == kind {
        column -= 1;
    }
    line_start + column
}

/// Pattern-aware variant of [`next_word_boundary`].
pub fn next_word_boundary_with_pattern(rope: &Rope, offset: usize, pattern: &Regex) -> usize {
    let len = rope.len_chars();
    let offset = offset.min(len);
    if offset >= len {
        return len;
    }
    let line = rope.char_to_line(offset);
    let (line_start, line_end) = line_content_bounds(rope, line);
    if offset >= line_end {
        return next_word_boundary(rope, offset);
    }
    let kinds = patterned_line_kinds(rope, line_start, line_end, pattern);
    let mut column = offset - line_start;
    while column < kinds.len() && kinds[column] == CharKind::Whitespace {
        column += 1;
    }
    if column >= kinds.len() {
        return next_word_boundary(rope, offset);
    }
    let kind = kinds[column];
    while column < kinds.len() && kinds[column] == kind {
        column += 1;
    }
    line_start + column
}

/// `Ctrl+Backspace` / `deleteWordLeft` 的删除区间（字符坐标）。
///
/// 规则对齐 VS Code 的常见行为：有选区时删除选区（由调用方处理）；折叠光标
/// 位于行首时只删除前一个换行符（CRLF 成对）；位于纯缩进之后时只删除当前行
/// 缩进；否则删除当前行内光标前的词及其相邻空白，不跨行吞并上一行内容。
pub fn delete_word_left_range(rope: &Rope, offset: usize) -> Range<usize> {
    delete_word_left_range_inner(rope, offset, WordBoundary::Builtin)
}

/// Pattern-aware variant of [`delete_word_left_range`].
pub fn delete_word_left_range_with_pattern(
    rope: &Rope,
    offset: usize,
    pattern: &Regex,
) -> Range<usize> {
    delete_word_left_range_inner(rope, offset, WordBoundary::Pattern(pattern))
}

/// VS Code `editor.wordSeparators` variant of [`delete_word_left_range`].
pub fn delete_word_left_range_with_separators(
    rope: &Rope,
    offset: usize,
    separators: &str,
) -> Range<usize> {
    delete_word_left_range_inner(rope, offset, WordBoundary::Separators(separators))
}

#[derive(Clone, Copy)]
enum WordBoundary<'a> {
    Builtin,
    Pattern(&'a Regex),
    Separators(&'a str),
}

fn delete_word_left_range_inner(
    rope: &Rope,
    offset: usize,
    boundary_kind: WordBoundary<'_>,
) -> Range<usize> {
    let len = rope.len_chars();
    let cursor = offset.min(len);
    if cursor == 0 {
        return 0..0;
    }
    let line = rope.char_to_line(cursor);
    let line_start = rope.line_to_char(line);
    if cursor == line_start {
        let mut start = cursor - 1;
        if rope.get_char(start) == Some('\n') && start > 0 && rope.get_char(start - 1) == Some('\r')
        {
            start -= 1;
        }
        return start..cursor;
    }
    if rope
        .slice(line_start..cursor)
        .chars()
        .all(|ch| ch == ' ' || ch == '\t')
    {
        return line_start..cursor;
    }
    let boundary = match boundary_kind {
        WordBoundary::Builtin => prev_word_boundary(rope, cursor),
        WordBoundary::Pattern(pattern) => prev_word_boundary_with_pattern(rope, cursor, pattern),
        WordBoundary::Separators(separators) => {
            prev_word_boundary_with_separators(rope, cursor, separators)
        }
    };
    let start = boundary.max(line_start);
    start..cursor
}

/// `Ctrl+Delete` / `deleteWordRight` 的删除区间（字符坐标）。
///
/// 行内空白只删除到下一个非空白；词/标点只删除同类字符组；行尾则删除一个
/// 换行符及下一行前导空白，但不会吞掉下一行的词本身。
pub fn delete_word_right_range(rope: &Rope, offset: usize) -> Range<usize> {
    delete_word_right_range_inner(rope, offset, WordBoundary::Builtin)
}

/// Pattern-aware variant of [`delete_word_right_range`].
pub fn delete_word_right_range_with_pattern(
    rope: &Rope,
    offset: usize,
    pattern: &Regex,
) -> Range<usize> {
    delete_word_right_range_inner(rope, offset, WordBoundary::Pattern(pattern))
}

/// VS Code `editor.wordSeparators` variant of [`delete_word_right_range`].
pub fn delete_word_right_range_with_separators(
    rope: &Rope,
    offset: usize,
    separators: &str,
) -> Range<usize> {
    delete_word_right_range_inner(rope, offset, WordBoundary::Separators(separators))
}

fn delete_word_right_range_inner(
    rope: &Rope,
    offset: usize,
    boundary_kind: WordBoundary<'_>,
) -> Range<usize> {
    let len = rope.len_chars();
    let cursor = offset.min(len);
    if cursor >= len {
        return len..len;
    }
    let line = rope.char_to_line(cursor);
    let line_start = rope.line_to_char(line);
    let next_line = (line + 1).min(rope.len_lines().saturating_sub(1));
    let mut content_end = if next_line > line {
        rope.line_to_char(next_line)
    } else {
        len
    };
    while content_end > line_start && matches!(rope.get_char(content_end - 1), Some('\r' | '\n')) {
        content_end -= 1;
    }

    if cursor < content_end {
        let ch = rope.get_char(cursor).unwrap_or(' ');
        if ch == ' ' || ch == '\t' {
            let mut end = cursor;
            while end < content_end && matches!(rope.get_char(end), Some(' ' | '\t')) {
                end += 1;
            }
            return cursor..end;
        }
        let boundary = match boundary_kind {
            WordBoundary::Builtin => next_word_boundary(rope, cursor),
            WordBoundary::Pattern(pattern) => {
                next_word_boundary_with_pattern(rope, cursor, pattern)
            }
            WordBoundary::Separators(separators) => {
                next_word_boundary_with_separators(rope, cursor, separators)
            }
        };
        let end = boundary.min(content_end).max(cursor + 1);
        return cursor..end;
    }

    // At/inside the line ending: delete one CRLF/LF and the next line's indent.
    let mut end = cursor;
    if rope.get_char(end) == Some('\r') {
        end += 1;
        if rope.get_char(end) == Some('\n') {
            end += 1;
        }
    } else if rope.get_char(end) == Some('\n') {
        end += 1;
    }
    while end < len && matches!(rope.get_char(end), Some(' ' | '\t')) {
        end += 1;
    }
    cursor..end
}

/// 括号配对：返回 `offset` 处括号对应的另一端偏移。
///
/// 当前实现不跳过字符串与注释中的括号，M1 接入语法树后再增强。
pub fn matching_bracket(rope: &Rope, offset: usize) -> Option<usize> {
    let current = rope.get_char(offset)?;
    // opener 始终是 ( [ {，closer 始终是 ) ] }
    let (opener, closer, forward) = match current {
        '(' => ('(', ')', true),
        '[' => ('[', ']', true),
        '{' => ('{', '}', true),
        ')' => ('(', ')', false),
        ']' => ('[', ']', false),
        '}' => ('{', '}', false),
        _ => return None,
    };

    let len = rope.len_chars();
    let mut depth = 0isize;

    if forward {
        // 从开括号向后：遇到开括号 +1，遇到闭括号 -1，减到 0 即配对
        for i in offset..len {
            match rope.get_char(i) {
                Some(c) if c == opener => depth += 1,
                Some(c) if c == closer => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i);
                    }
                }
                _ => {}
            }
        }
    } else {
        // 从闭括号向前：遇到闭括号 +1，遇到开括号 -1，减到 0 即配对
        for i in (0..=offset).rev() {
            match rope.get_char(i) {
                Some(c) if c == closer => depth += 1,
                Some(c) if c == opener => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i);
                    }
                }
                _ => {}
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rope(s: &str) -> Rope {
        Rope::from_str(s)
    }

    #[test]
    fn word_range_covers_identifier() {
        let r = rope("let some_var = 1;");
        assert_eq!(word_range(&r, 5), 4..12);
        assert_eq!(word_range(&r, 12), 12..13); // 空白
        assert_eq!(word_range(&r, 15), 15..16); // 数字
    }

    #[test]
    fn word_boundaries_navigate() {
        let r = rope("one two three");
        assert_eq!(prev_word_boundary(&r, 8), 4);
        assert_eq!(next_word_boundary(&r, 0), 3);
        assert_eq!(next_word_boundary(&r, 3), 7);
        assert_eq!(prev_word_boundary(&r, 0), 0);
        assert_eq!(next_word_boundary(&r, 13), 13);
    }

    #[test]
    fn brackets_match_forward_and_backward() {
        let r = rope("fn main() { if (x) { y } }");
        let open = r.to_string().find('{').unwrap();
        let close = matching_bracket(&r, open).unwrap();
        assert_eq!(r.get_char(close), Some('}'));
        assert_eq!(matching_bracket(&r, close), Some(open));
        assert_eq!(matching_bracket(&r, 0), None); // 'f' 不是括号
    }

    #[test]
    fn nested_brackets() {
        let r = rope("(a(b)c)");
        assert_eq!(matching_bracket(&r, 0), Some(6));
        assert_eq!(matching_bracket(&r, 2), Some(4));
        assert_eq!(matching_bracket(&r, 4), Some(2));
    }

    #[test]
    fn unicode_words() {
        let r = rope("中文 variable");
        // 中文字符按字母处理，词边界应停在空格前
        assert_eq!(word_range(&r, 0), 0..2);
    }

    #[test]
    fn delete_word_left_respects_word_indent_and_line_boundaries() {
        let r = rope("  alpha beta gamma\nnext");
        let gamma_end = r.to_string().find("gamma").unwrap() + "gamma".len();
        assert_eq!(delete_word_left_range(&r, gamma_end), 13..gamma_end);
        let after_beta_space = r.to_string().find("gamma").unwrap();
        assert_eq!(
            delete_word_left_range(&r, after_beta_space),
            8..after_beta_space
        );
        let line2 = r.line_to_char(1);
        assert_eq!(delete_word_left_range(&r, line2), line2 - 1..line2);
        let crlf = rope("foo\r\n    bar");
        let indent_end = crlf.line_to_char(1) + 4;
        assert_eq!(
            delete_word_left_range(&crlf, indent_end),
            crlf.line_to_char(1)..indent_end
        );
        assert_eq!(delete_word_left_range(&crlf, crlf.line_to_char(1)), 3..5);
        assert_eq!(delete_word_left_range(&rope(""), 0), 0..0);
    }

    #[test]
    fn delete_word_right_respects_whitespace_word_and_line_boundaries() {
        let r = rope("alpha beta   gamma");
        assert_eq!(delete_word_right_range(&r, 0), 0..5);
        assert_eq!(delete_word_right_range(&r, 5), 5..6);
        let spaces = r.to_string().find("   ").unwrap();
        assert_eq!(delete_word_right_range(&r, spaces), spaces..spaces + 3);
        let crlf = rope("alpha\r\n    beta");
        assert_eq!(delete_word_right_range(&crlf, 5), 5..11);
        assert_eq!(
            delete_word_right_range(&crlf, crlf.len_chars()),
            crlf.len_chars()..crlf.len_chars()
        );
    }

    #[test]
    fn word_pattern_ranges_and_boundaries_follow_language_regex() {
        let identifier = Regex::new(r"[A-Za-z_][A-Za-z0-9_]*").unwrap();
        let r = rope("foo-bar baz_2");
        assert_eq!(word_range_with_pattern(&r, 1, &identifier), 0..3);
        assert_eq!(word_range_with_pattern(&r, 3, &identifier), 3..4);
        assert_eq!(word_range_with_pattern(&r, 4, &identifier), 4..7);
        assert_eq!(word_range_with_pattern(&r, 10, &identifier), 8..13);
        assert_eq!(prev_word_boundary_with_pattern(&r, 7, &identifier), 4);
        assert_eq!(next_word_boundary_with_pattern(&r, 0, &identifier), 3);
        assert_eq!(next_word_boundary_with_pattern(&r, 3, &identifier), 4);
        assert_eq!(next_word_boundary_with_pattern(&r, 4, &identifier), 7);

        let hyphenated = Regex::new(r"[A-Za-z_][A-Za-z0-9_-]*").unwrap();
        assert_eq!(word_range_with_pattern(&r, 2, &hyphenated), 0..7);
        assert_eq!(prev_word_boundary_with_pattern(&r, 7, &hyphenated), 0);

        let multiline = rope("foo\n  bar");
        assert_eq!(
            prev_word_boundary_with_pattern(&multiline, 4, &identifier),
            0
        );
        assert_eq!(
            next_word_boundary_with_pattern(&multiline, 3, &identifier),
            9
        );
    }

    #[test]
    fn patterned_word_deletion_uses_language_matches() {
        let identifier = Regex::new(r"[A-Za-z_][A-Za-z0-9_]*").unwrap();
        let r = rope("foo-bar");
        assert_eq!(
            delete_word_left_range_with_pattern(&r, 7, &identifier),
            4..7
        );
        assert_eq!(
            delete_word_right_range_with_pattern(&r, 0, &identifier),
            0..3
        );
        assert_eq!(
            delete_word_right_range_with_pattern(&r, 3, &identifier),
            3..4
        );
        let hyphenated = Regex::new(r"[A-Za-z_][A-Za-z0-9_-]*").unwrap();
        assert_eq!(
            delete_word_left_range_with_pattern(&r, 7, &hyphenated),
            0..7
        );
        assert_eq!(
            delete_word_right_range_with_pattern(&r, 0, &hyphenated),
            0..7
        );
    }

    #[test]
    fn word_separator_settings_drive_boundaries_and_deletion() {
        let r = rope("foo-bar baz");
        assert_eq!(word_range(&r, 2), 0..3);
        assert_eq!(
            word_range_with_separators(&r, 2, USUAL_WORD_SEPARATORS),
            0..3
        );
        assert_eq!(word_range_with_separators(&r, 2, ""), 0..7);
        assert_eq!(
            prev_word_boundary_with_separators(&r, 7, USUAL_WORD_SEPARATORS),
            4
        );
        assert_eq!(prev_word_boundary_with_separators(&r, 7, ""), 0);
        assert_eq!(
            next_word_boundary_with_separators(&r, 0, USUAL_WORD_SEPARATORS),
            3
        );
        assert_eq!(next_word_boundary_with_separators(&r, 0, ""), 7);
        assert_eq!(
            delete_word_left_range_with_separators(&r, 7, USUAL_WORD_SEPARATORS),
            4..7
        );
        assert_eq!(delete_word_left_range_with_separators(&r, 7, ""), 0..7);
        assert_eq!(
            delete_word_right_range_with_separators(&r, 0, USUAL_WORD_SEPARATORS),
            0..3
        );
        assert_eq!(delete_word_right_range_with_separators(&r, 0, ""), 0..7);

        let multiline = rope("foo\n  bar");
        assert_eq!(
            prev_word_boundary_with_separators(&multiline, 4, USUAL_WORD_SEPARATORS),
            0
        );
        assert_eq!(
            next_word_boundary_with_separators(&multiline, 3, USUAL_WORD_SEPARATORS),
            9
        );
    }
}
