//! 编辑辅助逻辑：行尾处理、自动缩进、缓冲内查找、注释切换。
//!
//! 这些函数都是「纯逻辑 + 事务」，不依赖 UI，可直接被快捷键与命令复用。

use std::ops::Range;

use crate::buffer::TextBuffer;
use crate::transaction::{Edit, Transaction};

/// 文档的换行风格。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineEnding {
    /// 无换行（空文档或单行）。
    None,
    Lf,
    Crlf,
    /// 同时存在 LF 与 CRLF。
    Mixed,
}

impl LineEnding {
    /// 该风格的换行符文本。
    pub fn as_str(self) -> &'static str {
        match self {
            LineEnding::Crlf => "\r\n",
            _ => "\n",
        }
    }
}

/// 检测文本的换行风格。
pub fn detect_line_ending(text: &str) -> LineEnding {
    let bytes = text.as_bytes();
    let mut crlf = false;
    let mut lf = false;
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
            crlf = true;
            i += 2;
        } else if bytes[i] == b'\n' {
            lf = true;
            i += 1;
        } else {
            i += 1;
        }
    }

    match (crlf, lf) {
        (false, false) => LineEnding::None,
        (true, false) => LineEnding::Crlf,
        (false, true) => LineEnding::Lf,
        (true, true) => LineEnding::Mixed,
    }
}

/// 缓冲内查找选项。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BufferSearchOptions {
    pub case_insensitive: bool,
    pub whole_word: bool,
    /// When true, `pattern` is a regular expression; otherwise it is escaped as a literal.
    pub regex: bool,
    pub max_results: Option<usize>,
}

impl TextBuffer {
    /// 当前文档的换行风格。
    pub fn line_ending(&self) -> LineEnding {
        let mut has_crlf = false;
        let mut has_lf = false;

        for (i, chunk) in self.rope().chunks().enumerate() {
            let bytes = chunk.as_bytes();
            let mut j = 0usize;
            while j < bytes.len() {
                if bytes[j] == b'\r' && bytes.get(j + 1) == Some(&b'\n') {
                    has_crlf = true;
                    j += 2;
                } else if bytes[j] == b'\n' {
                    has_lf = true;
                    j += 1;
                } else {
                    j += 1;
                }
            }
            if i > 64 {
                // 超大文档只扫描前若干块，剩余按已检测到的风格处理
                break;
            }
        }

        match (has_crlf, has_lf) {
            (false, false) => LineEnding::None,
            (true, false) => LineEnding::Crlf,
            (false, true) => LineEnding::Lf,
            (true, true) => LineEnding::Mixed,
        }
    }

    /// 插入新行时应使用的换行符。
    pub fn newline(&self) -> &'static str {
        match self.line_ending() {
            LineEnding::Crlf => "\r\n",
            _ => "\n",
        }
    }

    /// 在 `line` 末尾换行时的缩进字符串（自动缩进）。
    pub fn indent_for_newline(&self, line: usize, indent_unit: &str) -> String {
        let text = self.line_text(line);
        let indent: String = text
            .chars()
            .take_while(|c| matches!(c, ' ' | '\t'))
            .collect();
        let trimmed = text.trim_end();

        let extra = if trimmed.ends_with('{') || trimmed.ends_with(':') || trimmed.ends_with("=>") {
            indent_unit
        } else {
            ""
        };

        format!("{indent}{extra}")
    }

    /// 查找所有匹配，返回字符区间（按出现顺序）。
    ///
    /// 查询按字面量处理；大小写与全词匹配由 Unicode 正则规则实现。
    pub fn find_all(&self, pattern: &str, opts: &BufferSearchOptions) -> Vec<Range<usize>> {
        self.try_find_all(pattern, opts).unwrap_or_default()
    }

    /// Find all matches and preserve regular-expression syntax errors so a UI
    /// can report an invalid pattern instead of silently showing no results.
    pub fn try_find_all(
        &self,
        pattern: &str,
        opts: &BufferSearchOptions,
    ) -> Result<Vec<Range<usize>>, regex::Error> {
        self.try_find_all_with_word_separators(pattern, opts, None)
    }

    /// Search using VS Code `editor.wordSeparators` for whole-word filtering.
    /// When `word_separators` is `None`, the legacy `\b` behavior is retained.
    pub fn try_find_all_with_word_separators(
        &self,
        pattern: &str,
        opts: &BufferSearchOptions,
        word_separators: Option<&str>,
    ) -> Result<Vec<Range<usize>>, regex::Error> {
        if pattern.is_empty() {
            return Ok(Vec::new());
        }
        let expression = if opts.regex {
            pattern.to_string()
        } else {
            regex::escape(pattern)
        };
        let custom_whole_word = opts.whole_word && word_separators.is_some();
        let expression = if opts.whole_word && !custom_whole_word {
            format!(r"\b(?:{expression})\b")
        } else {
            expression
        };
        let regex = regex::RegexBuilder::new(&expression)
            .case_insensitive(opts.case_insensitive)
            .build()?;

        let text = self.to_string();
        let mut out = Vec::new();
        for found in regex.find_iter(&text) {
            if custom_whole_word
                && !Self::is_whole_word_match(
                    &text,
                    found.start(),
                    found.end(),
                    word_separators.unwrap_or_default(),
                )
            {
                continue;
            }
            out.push(
                self.rope().byte_to_char(found.start())..self.rope().byte_to_char(found.end()),
            );
            if opts.max_results.is_some_and(|max| out.len() >= max) {
                break;
            }
        }
        Ok(out)
    }

    fn is_regular_word_char(ch: char, separators: &str) -> bool {
        !ch.is_whitespace() && !separators.contains(ch)
    }

    fn is_whole_word_match(text: &str, start: usize, end: usize, separators: &str) -> bool {
        let left_boundary = if start == 0 {
            true
        } else {
            let before = text[..start].chars().next_back();
            let first = (end > start)
                .then(|| text[start..end].chars().next())
                .flatten();
            before.is_none_or(|ch| !Self::is_regular_word_char(ch, separators))
                || first.is_some_and(|ch| !Self::is_regular_word_char(ch, separators))
        };
        let right_boundary = if end >= text.len() {
            true
        } else {
            let after = text[end..].chars().next();
            let last = (end > start)
                .then(|| text[start..end].chars().next_back())
                .flatten();
            after.is_none_or(|ch| !Self::is_regular_word_char(ch, separators))
                || last.is_some_and(|ch| !Self::is_regular_word_char(ch, separators))
        };
        left_boundary && right_boundary
    }

    /// Plan a line-comment toggle without mutating the buffer. Non-empty
    /// lines touched by `range` are either all uncommented (removing `prefix`
    /// plus one optional following space at each line's first non-whitespace
    /// column) or all commented (inserting `prefix + " "` there). Empty lines
    /// are skipped.
    pub fn plan_line_comment_toggle(&self, range: Range<usize>, prefix: &str) -> Vec<Edit> {
        if prefix.is_empty() {
            return Vec::new();
        }
        let len = self.len_chars();
        let start = range.start.min(len);
        let end = range.end.min(len).max(start);

        let first = self.char_to_line(start);
        // The range end is exclusive: a selection ending at the start of the
        // next line must not toggle that next line.
        let last = if end > start {
            self.char_to_line(end - 1)
        } else {
            first
        };

        let mut all_commented = true;
        let mut has_content = false;
        for line in first..=last {
            let line_text = self.line_text(line);
            let trimmed = line_text.trim_start();
            if trimmed.is_empty() {
                continue;
            }
            has_content = true;
            if !trimmed.starts_with(prefix) {
                all_commented = false;
                break;
            }
        }

        let mut edits = Vec::new();
        let prefix_len = prefix.chars().count();
        for line in first..=last {
            let text = self.line_text(line);
            let indent = text.chars().take_while(|c| matches!(c, ' ' | '\t')).count();
            let at = self.line_to_char(line) + indent;

            if all_commented && has_content {
                let mut remove_end = (at + prefix_len).min(len);
                if self.text_range(remove_end..(remove_end + 1).min(len)) == " " {
                    remove_end += 1;
                }
                if self.text_range(at..remove_end).starts_with(prefix) {
                    let old = self.text_range(at..remove_end);
                    edits.push(Edit::delete(at, remove_end, old));
                }
            } else if !text.trim().is_empty() {
                edits.push(Edit::insert(at, format!("{prefix} ")));
            }
        }
        edits
    }

    /// 切换行注释：已全部注释则取消，否则添加。
    ///
    /// 返回单个事务，可整体撤销。
    pub fn toggle_line_comments(&mut self, range: Range<usize>, prefix: &str) -> Transaction {
        let edits = self.plan_line_comment_toggle(range, prefix);
        let transaction = Transaction::from_edits(edits);
        if !transaction.is_empty() {
            self.apply(&transaction);
        }
        transaction
    }

    /// Plan a block-comment toggle without mutating the buffer. Returns the
    /// edits in original coordinates plus the resulting selection/caret range
    /// in post-edit coordinates for this single range.
    pub fn plan_block_comment_toggle(
        &self,
        range: Range<usize>,
        open: &str,
        close: &str,
    ) -> (Vec<Edit>, Range<usize>) {
        let len = self.len_chars();
        let start = range.start.min(len);
        let end = range.end.min(len).max(start);
        let open_len = open.chars().count();
        let close_len = close.chars().count();
        if open_len == 0 || close_len == 0 {
            return (Vec::new(), start..end);
        }

        if start < end {
            let prefix_len = if start > open_len
                && self.text_range(start - open_len - 1..start) == format!("{open} ")
            {
                Some(open_len + 1)
            } else if start >= open_len && self.text_range(start - open_len..start) == open {
                Some(open_len)
            } else {
                None
            };
            let suffix_len = if end + close_len < len
                && self.text_range(end..end + close_len + 1) == format!(" {close}")
            {
                Some(close_len + 1)
            } else if end + close_len <= len && self.text_range(end..end + close_len) == close {
                Some(close_len)
            } else {
                None
            };
            if let (Some(prefix_len), Some(suffix_len)) = (prefix_len, suffix_len) {
                let edits = vec![
                    Edit::delete(
                        start - prefix_len,
                        start,
                        self.text_range(start - prefix_len..start),
                    ),
                    Edit::delete(
                        end,
                        end + suffix_len,
                        self.text_range(end..end + suffix_len),
                    ),
                ];
                return (edits, (start - prefix_len)..(end - prefix_len));
            }
            let prefix = format!("{open} ");
            let suffix = format!(" {close}");
            let prefix_len = prefix.chars().count();
            let edits = vec![Edit::insert(start, prefix), Edit::insert(end, suffix)];
            return (edits, (start + prefix_len)..(end + prefix_len));
        }

        let line_index = self.char_to_line(start);
        let line_start = self.line_to_char(line_index);
        let line_text = self.line_text(line_index);
        let line_chars: Vec<char> = line_text.chars().collect();
        let cursor_column = start.saturating_sub(line_start).min(line_chars.len());
        let before: String = line_chars[..cursor_column].iter().collect();
        let after: String = line_chars[cursor_column..].iter().collect();
        if let (Some(open_column), Some(close_relative)) = (
            find_last_chars(&before, open),
            find_first_chars(&after, close),
        ) {
            let close_column = cursor_column + close_relative;
            let follows_open_space = open_column + open_len < cursor_column
                && line_chars.get(open_column + open_len) == Some(&' ');
            let precedes_close_space = close_column > open_column + open_len
                && line_chars.get(close_column.saturating_sub(1)) == Some(&' ');
            let prefix_end = open_column + open_len + usize::from(follows_open_space);
            let suffix_start = close_column - usize::from(precedes_close_space);
            let suffix_end = close_column + close_len;
            let inner_len = suffix_start.saturating_sub(prefix_end);
            let mapped = open_column + cursor_column.saturating_sub(prefix_end).min(inner_len);
            let absolute_start = line_start + open_column;
            let absolute_prefix_end = line_start + prefix_end;
            let absolute_suffix_start = line_start + suffix_start;
            let absolute_suffix_end = line_start + suffix_end;
            let edits = if prefix_end <= suffix_start {
                vec![
                    Edit::delete(
                        absolute_start,
                        absolute_prefix_end,
                        self.text_range(absolute_start..absolute_prefix_end),
                    ),
                    Edit::delete(
                        absolute_suffix_start,
                        absolute_suffix_end,
                        self.text_range(absolute_suffix_start..absolute_suffix_end),
                    ),
                ]
            } else {
                vec![Edit::delete(
                    absolute_start,
                    absolute_suffix_end,
                    self.text_range(absolute_start..absolute_suffix_end),
                )]
            };
            let caret = line_start + mapped;
            return (edits, caret..caret);
        }

        let wrapper = format!("{open}  {close}");
        let edits = vec![Edit::insert(start, wrapper)];
        let caret = start + open_len + 1;
        (edits, caret..caret)
    }

    /// Toggle a block comment around a non-empty selection or at an empty
    /// caret. Returns the transaction plus the post-edit selection/caret range.
    /// Non-empty ranges inspect tokens immediately outside the selection;
    /// empty carets inspect the current line and fall back to inserting
    /// `open + "  " + close` with the caret between the two spaces.
    pub fn toggle_block_comment(
        &mut self,
        range: Range<usize>,
        open: &str,
        close: &str,
    ) -> (Transaction, Range<usize>) {
        let (edits, selection) = self.plan_block_comment_toggle(range, open, close);
        let transaction = Transaction::from_edits(edits);
        if !transaction.is_empty() {
            self.apply(&transaction);
        }
        (transaction, selection)
    }
}

fn find_last_chars(haystack: &str, needle: &str) -> Option<usize> {
    if needle.is_empty() {
        return None;
    }
    let mut found = None;
    let mut search_from = 0usize;
    while let Some(relative) = haystack[search_from..].find(needle) {
        let byte_index = search_from + relative;
        found = Some(haystack[..byte_index].chars().count());
        let advance = haystack[byte_index..].chars().next()?.len_utf8();
        search_from = byte_index + advance;
        if search_from >= haystack.len() {
            break;
        }
    }
    found
}

fn find_first_chars(haystack: &str, needle: &str) -> Option<usize> {
    if needle.is_empty() {
        return None;
    }
    haystack
        .find(needle)
        .map(|byte_index| haystack[..byte_index].chars().count())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_line_endings() {
        assert_eq!(detect_line_ending("a\nb"), LineEnding::Lf);
        assert_eq!(detect_line_ending("a\r\nb"), LineEnding::Crlf);
        assert_eq!(detect_line_ending("a\r\nb\nc"), LineEnding::Mixed);
        assert_eq!(detect_line_ending("abc"), LineEnding::None);
    }

    #[test]
    fn newline_matches_document_style() {
        assert_eq!(TextBuffer::from_str("a\r\nb").newline(), "\r\n");
        assert_eq!(TextBuffer::from_str("a\nb").newline(), "\n");
        assert_eq!(TextBuffer::from_str("abc").newline(), "\n");
    }

    #[test]
    fn indent_inherits_and_grows_after_brace() {
        let buf = TextBuffer::from_str("fn main() {\n    let x = 1;\n}\n");
        assert_eq!(buf.indent_for_newline(0, "    "), "    ");
        assert_eq!(buf.indent_for_newline(1, "    "), "    ");
    }

    #[test]
    fn find_all_returns_char_ranges() {
        let buf = TextBuffer::from_str("let x = 1; let y = 2;");
        let hits = buf.find_all("let", &BufferSearchOptions::default());
        assert_eq!(hits.len(), 2);
        assert_eq!(buf.text_range(hits[0].clone()), "let");

        let ci = buf.find_all(
            "LET",
            &BufferSearchOptions {
                case_insensitive: true,
                ..Default::default()
            },
        );
        assert_eq!(ci.len(), 2);

        let ww = buf.find_all(
            "le",
            &BufferSearchOptions {
                whole_word: true,
                ..Default::default()
            },
        );
        assert!(ww.is_empty());
    }

    #[test]
    fn whole_word_search_can_use_editor_word_separators() {
        let buf = TextBuffer::from_str("foo-bar foo foobar -");
        let options = BufferSearchOptions {
            whole_word: true,
            ..Default::default()
        };
        let custom = buf
            .try_find_all_with_word_separators("foo", &options, Some(""))
            .unwrap();
        assert_eq!(custom, vec![8..11]);
        let usual = buf
            .try_find_all_with_word_separators("foo", &options, Some("- "))
            .unwrap();
        assert_eq!(usual, vec![0..3, 8..11]);
        let punctuation = buf
            .try_find_all_with_word_separators("-", &options, Some("- "))
            .unwrap();
        assert_eq!(punctuation, vec![3..4, 19..20]);
        let regex = buf
            .try_find_all_with_word_separators(
                "fo+",
                &BufferSearchOptions {
                    whole_word: true,
                    regex: true,
                    ..Default::default()
                },
                Some("- "),
            )
            .unwrap();
        assert_eq!(regex, vec![0..3, 8..11]);
    }

    #[test]
    fn find_all_is_unicode_case_insensitive() {
        let buf = TextBuffer::from_str("Ä ä 中文");
        let hits = buf.find_all(
            "ä",
            &BufferSearchOptions {
                case_insensitive: true,
                ..Default::default()
            },
        );
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0], 0..1);
        assert_eq!(hits[1], 2..3);
    }

    #[test]
    fn find_all_respects_max_results() {
        let buf = TextBuffer::from_str("aaaa");
        let hits = buf.find_all(
            "a",
            &BufferSearchOptions {
                max_results: Some(2),
                ..Default::default()
            },
        );
        assert_eq!(hits.len(), 2);
    }

    #[test]
    fn toggles_comments_on_and_off() {
        let mut buf = TextBuffer::from_str("fn main() {\n    let x = 1;\n}\n");

        let tx = buf.toggle_line_comments(0..buf.len_chars(), "//");
        assert_eq!(buf.line_text(0), "// fn main() {");
        assert_eq!(buf.line_text(1), "    // let x = 1;");

        buf.revert(&tx);
        assert_eq!(buf.line_text(0), "fn main() {");

        let start = buf.line_to_char(1);
        let end = buf.line_to_char(2);
        let toggle_on = buf.toggle_line_comments(start..end, "//");
        assert_eq!(buf.line_text(0), "fn main() {");
        assert_eq!(buf.line_text(1), "    // let x = 1;");
        assert_eq!(buf.line_text(2), "}");
        let toggle_off = buf.toggle_line_comments(start..end, "//");
        assert_eq!(buf.line_text(1), "    let x = 1;");
        buf.revert(&toggle_off);
        buf.revert(&toggle_on);
        assert_eq!(buf.to_string(), "fn main() {\n    let x = 1;\n}\n");

        let tx2 = buf.toggle_line_comments(0..buf.len_chars(), "//");
        let tx3 = buf.toggle_line_comments(0..buf.len_chars(), "//");
        assert_eq!(buf.line_text(0), "fn main() {");
        assert!(tx2.edits.len() >= 3);
        assert!(!tx3.edits.is_empty());
    }

    #[test]
    fn comment_toggle_revert_restores_exact_text() {
        let original = "fn main() {\n    let x = 1;\n}\n";
        let mut buf = TextBuffer::from_str(original);
        let tx = buf.toggle_line_comments(0..buf.len_chars(), "//");
        buf.revert(&tx);
        assert_eq!(buf.to_string(), original);
    }

    #[test]
    fn comment_toggle_skips_empty_lines() {
        let mut buf = TextBuffer::from_str("a\n\nb\n");
        buf.toggle_line_comments(0..buf.len_chars(), "#");
        assert_eq!(buf.line_text(0), "# a");
        assert_eq!(buf.line_text(1), "");
        assert_eq!(buf.line_text(2), "# b");
    }
    #[test]
    fn toggles_block_comments_for_selection_and_caret() {
        let mut buf = TextBuffer::from_str("let value = 1;\n");
        let (_, selection) = buf.toggle_block_comment(4..9, "/*", "*/");
        assert_eq!(buf.to_string(), "let /* value */ = 1;\n");
        assert_eq!(selection, 7..12);
        let (_, selection) = buf.toggle_block_comment(selection.clone(), "/*", "*/");
        assert_eq!(buf.to_string(), "let value = 1;\n");
        assert_eq!(selection, 4..9);

        let mut dense = TextBuffer::from_str("a /*b*/ c\n");
        let (_, selection) = dense.toggle_block_comment(4..5, "/*", "*/");
        assert_eq!(dense.to_string(), "a b c\n");
        assert_eq!(selection, 2..3);

        let mut empty = TextBuffer::from_str("code here\n");
        let (_, caret) = empty.toggle_block_comment(0..0, "/*", "*/");
        assert_eq!(empty.to_string(), "/*  */code here\n");
        assert_eq!(caret, 3..3);
        let (_, caret) = empty.toggle_block_comment(caret, "/*", "*/");
        assert_eq!(empty.to_string(), "code here\n");
        assert_eq!(caret, 0..0);

        let mut inside = TextBuffer::from_str("/* foo */\n");
        let (_, caret) = inside.toggle_block_comment(5..5, "/*", "*/");
        assert_eq!(inside.to_string(), "foo\n");
        assert_eq!(caret, 2..2);

        let mut html = TextBuffer::from_str("hello\n");
        let (_, wrapped) = html.toggle_block_comment(0..5, "<!--", "-->");
        assert_eq!(html.to_string(), "<!-- hello -->\n");
        assert_eq!(wrapped, 5..10);
        let (_, unwrapped) = html.toggle_block_comment(wrapped, "<!--", "-->");
        assert_eq!(html.to_string(), "hello\n");
        assert_eq!(unwrapped, 0..5);
    }

    #[test]
    fn line_comment_planner_is_pure_and_returns_composable_edits() {
        let buffer = TextBuffer::from_str("alpha\n\n  beta\n");
        let edits = buffer.plan_line_comment_toggle(0..buffer.len_chars(), "//");
        assert_eq!(buffer.to_string(), "alpha\n\n  beta\n");
        let transaction = Transaction::from_edits(edits);
        let mut applied = buffer.clone();
        applied.apply(&transaction);
        assert_eq!(applied.to_string(), "// alpha\n\n  // beta\n");

        let remove = applied.plan_line_comment_toggle(0..applied.len_chars(), "//");
        let mut restored = applied.clone();
        restored.apply(&Transaction::from_edits(remove));
        assert_eq!(restored.to_string(), "alpha\n\n  beta\n");
        assert!(buffer
            .plan_line_comment_toggle(0..buffer.len_chars(), "")
            .is_empty());
    }

    #[test]
    fn block_comment_planner_is_pure_and_returns_composable_edits() {
        let buffer = TextBuffer::from_str("let value = 1;\n");
        let (edits, selection) = buffer.plan_block_comment_toggle(4..9, "/*", "*/");
        assert_eq!(buffer.to_string(), "let value = 1;\n");
        assert_eq!(selection, 7..12);
        let transaction = Transaction::from_edits(edits);
        let mut applied = buffer.clone();
        applied.apply(&transaction);
        assert_eq!(applied.to_string(), "let /* value */ = 1;\n");
    }

    #[test]
    fn regex_search_reports_invalid_patterns_and_returns_capture_ready_ranges() {
        let buf = TextBuffer::from_str("x-12 and y-345 and z\n");
        let opts = BufferSearchOptions {
            regex: true,
            ..Default::default()
        };
        let hits = buf.try_find_all(r"([a-z])-(\d+)", &opts).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(buf.text_range(hits[0].clone()), "x-12");
        assert_eq!(buf.text_range(hits[1].clone()), "y-345");
        assert!(buf.try_find_all("([a-z", &opts).is_err());
        assert!(buf.find_all("([a-z", &opts).is_empty());
        let literal = buf.find_all("([a-z]", &BufferSearchOptions::default());
        assert!(literal.is_empty());
    }
}
