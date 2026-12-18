//! 光标移动相关的纯函数：词边界、括号匹配。
//!
//! 这些逻辑与 UI 无关，全部基于 `Rope` 直接实现，便于单元测试，
//! 也方便 M1 的 GPUI 输入层直接复用。

use std::ops::Range;

use ropey::Rope;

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
}
