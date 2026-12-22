//! 零依赖的简易高亮器，作为没有 tree-sitter 时的兜底方案。
//!
//! 只做词法级别的分类（注释、字符串、数字、关键字、标识符），
//! 速度快但语义弱，适合作为默认关闭特性下的构建保证与测试基线。

use rc_core::Point;

use crate::highlight::{Highlight, HighlightKind, ParsedDocument};
use crate::SyntaxEngine;

/// 简易词法高亮引擎。
#[derive(Debug, Clone)]
pub struct PlainEngine {
    language: &'static str,
    keywords: &'static [&'static str],
}

const RUST_KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub",
    "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true", "type", "union",
    "unsafe", "use", "where", "while",
];

impl Default for PlainEngine {
    fn default() -> Self {
        Self::rust()
    }
}

impl PlainEngine {
    /// Rust 关键字集合的简易引擎。
    pub fn rust() -> Self {
        Self {
            language: "rust",
            keywords: RUST_KEYWORDS,
        }
    }

    /// 自定义关键字集合。
    pub fn new(language: &'static str, keywords: &'static [&'static str]) -> Self {
        Self { language, keywords }
    }

    fn is_keyword(&self, word: &str) -> bool {
        self.keywords.contains(&word)
    }

    fn supports_template_interpolation(&self) -> bool {
        matches!(
            self.language,
            "javascript"
                | "javascriptreact"
                | "typescript"
                | "typescriptreact"
                | "js"
                | "jsx"
                | "ts"
                | "tsx"
        )
    }

    fn supports_regex_literals(&self) -> bool {
        self.supports_template_interpolation()
    }
}

const MAX_TEMPLATE_NESTING: usize = 64;

/// Scan a JavaScript/TypeScript template literal into string-literal chunks.
/// `${ ... }` expression ranges are deliberately omitted from the returned
/// ranges so they are highlighted as code and bracket positions inside them
/// remain visible to the editor.
fn scan_template_literal(
    bytes: &[u8],
    start: usize,
    depth: usize,
) -> Option<(usize, Vec<(usize, usize)>)> {
    if depth > MAX_TEMPLATE_NESTING || bytes.get(start) != Some(&b'`') {
        return None;
    }
    let len = bytes.len();
    let mut segments = Vec::new();
    let mut segment_start = start;
    let mut i = start + 1;
    while i < len {
        match bytes[i] {
            b'\\' => i = (i + 2).min(len),
            b'`' => {
                segments.push((segment_start, i + 1));
                return Some((i + 1, segments));
            }
            b'$' if bytes.get(i + 1) == Some(&b'{') => {
                if i > segment_start {
                    segments.push((segment_start, i));
                }
                let end = scan_template_expression(bytes, i + 2, depth + 1)?;
                i = end;
                segment_start = end;
            }
            _ => i += 1,
        }
    }
    None
}

fn scan_template_expression(bytes: &[u8], start: usize, depth: usize) -> Option<usize> {
    if depth > MAX_TEMPLATE_NESTING {
        return None;
    }
    let len = bytes.len();
    let mut brace_depth = 1usize;
    let mut i = start;
    while i < len {
        match bytes[i] {
            b'"' | b'\'' => {
                i = skip_quoted_literal(bytes, i);
            }
            b'`' => {
                let (end, _) = scan_template_literal(bytes, i, depth + 1)?;
                i = end;
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                i += 2;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                if i + 1 >= len {
                    return None;
                }
                i += 2;
            }
            b'{' => {
                brace_depth = brace_depth.saturating_add(1);
                i += 1;
            }
            b'}' => {
                brace_depth = brace_depth.saturating_sub(1);
                i += 1;
                if brace_depth == 0 {
                    return Some(i);
                }
            }
            _ => i += 1,
        }
    }
    None
}

fn skip_quoted_literal(bytes: &[u8], start: usize) -> usize {
    let quote = bytes[start];
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i = (i + 2).min(bytes.len()),
            b'\n' => return i,
            byte if byte == quote => return i + 1,
            _ => i += 1,
        }
    }
    i
}

fn is_identifier_continue(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
}

/// Conservative JS/TS context check for distinguishing a regex literal from
/// division. Identifiers/closing delimiters/strings normally precede division;
/// expression-introducing operators and keywords allow a regex literal.
fn regex_literal_can_start(bytes: &[u8], slash: usize) -> bool {
    let mut pos = slash.min(bytes.len());
    while pos > 0 && bytes[pos - 1].is_ascii_whitespace() {
        pos -= 1;
    }
    if pos == 0 {
        return true;
    }
    let previous = bytes[pos - 1];
    if is_identifier_continue(previous) {
        let end = pos;
        let mut start = pos;
        while start > 0 && is_identifier_continue(bytes[start - 1]) {
            start -= 1;
        }
        return matches!(
            &bytes[start..end],
            b"return"
                | b"throw"
                | b"case"
                | b"delete"
                | b"void"
                | b"typeof"
                | b"instanceof"
                | b"in"
                | b"of"
                | b"yield"
                | b"await"
                | b"else"
                | b"do"
        );
    }
    if matches!(previous, b'+' | b'-') && pos >= 2 && bytes[pos - 2] == previous {
        // Postfix/prefix `++`/`--` is followed by division, not a regex.
        return false;
    }
    matches!(
        previous,
        b'(' | b'['
            | b'{'
            | b','
            | b';'
            | b':'
            | b'='
            | b'!'
            | b'?'
            | b'&'
            | b'|'
            | b'+'
            | b'-'
            | b'*'
            | b'%'
            | b'^'
            | b'~'
            | b'<'
            | b'>'
    )
}

fn scan_regex_literal(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&b'/') {
        return None;
    }
    let len = bytes.len();
    let mut i = start + 1;
    let mut in_class = false;
    let mut body_chars = 0usize;
    while i < len {
        match bytes[i] {
            b'\\' => {
                i += 1;
                if i >= len || matches!(bytes[i], b'\n' | b'\r') {
                    return None;
                }
                i += 1;
                body_chars += 1;
            }
            b'\n' | b'\r' => return None,
            b'[' => {
                in_class = true;
                i += 1;
                body_chars += 1;
            }
            b']' if in_class => {
                in_class = false;
                i += 1;
                body_chars += 1;
            }
            b'/' if !in_class => {
                if body_chars == 0 {
                    return None;
                }
                i += 1;
                let flags_start = i;
                while i < len && bytes[i].is_ascii_alphabetic() {
                    i += 1;
                }
                if bytes[flags_start..i]
                    .iter()
                    .any(|flag| !b"dgimsuvy".contains(flag))
                {
                    return None;
                }
                return Some(i);
            }
            _ => {
                i += 1;
                body_chars += 1;
            }
        }
    }
    None
}

impl SyntaxEngine for PlainEngine {
    fn language(&self) -> &'static str {
        self.language
    }

    fn engine_name(&self) -> &'static str {
        "plain"
    }

    fn parse(&mut self, source: &str) -> ParsedDocument {
        let line_starts = line_starts(source);
        let bytes = source.as_bytes();
        let len = bytes.len();
        let mut doc = ParsedDocument {
            language: self.language,
            root_kind: "plain".into(),
            ..Default::default()
        };

        let mut i = 0usize;
        while i < len {
            let b = bytes[i];

            // 行注释
            if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
                let start = i;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
                push(
                    &mut doc,
                    source,
                    &line_starts,
                    start,
                    i,
                    HighlightKind::Comment,
                );
                continue;
            }

            // 块注释
            if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
                let start = i;
                i += 2;
                while i < len && !(bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/')) {
                    i += 1;
                }
                i = (i + 2).min(len);
                push(
                    &mut doc,
                    source,
                    &line_starts,
                    start,
                    i,
                    HighlightKind::Comment,
                );
                continue;
            }

            // JS/TS regex literal: must be checked after `//` and `/*`
            // comments so those delimiters keep their comment classification.
            if b == b'/' && self.supports_regex_literals() && regex_literal_can_start(bytes, i) {
                if let Some(end) = scan_regex_literal(bytes, i) {
                    push(&mut doc, source, &line_starts, i, end, HighlightKind::Regex);
                    i = end;
                    continue;
                }
            }

            // JS/TS template literals keep `${...}` interpolation regions
            // unhighlighted as strings so bracket matching and typing see code.
            if b == b'`' && self.supports_template_interpolation() {
                if let Some((end, segments)) = scan_template_literal(bytes, i, 0) {
                    for (start, end) in segments {
                        push(
                            &mut doc,
                            source,
                            &line_starts,
                            start,
                            end,
                            HighlightKind::String,
                        );
                    }
                    i = end;
                } else {
                    i += 1;
                }
                continue;
            }

            // 字符串 / 字符字面量
            if b == b'"' || b == b'\'' || b == b'`' {
                let quote = b;
                let start = i;
                let mut j = i + 1;
                let mut closed = false;

                while j < len {
                    if bytes[j] == b'\\' {
                        j += 2;
                        continue;
                    }
                    if bytes[j] == quote {
                        j += 1;
                        closed = true;
                        break;
                    }
                    if bytes[j] == b'\n' {
                        break;
                    }
                    j += 1;
                }

                if closed {
                    push(
                        &mut doc,
                        source,
                        &line_starts,
                        start,
                        j,
                        HighlightKind::String,
                    );
                    i = j;
                } else {
                    // 未闭合的引号按普通字符处理，避免整段被染色
                    i = start + 1;
                }
                continue;
            }

            // 数字
            if b.is_ascii_digit() {
                let start = i;
                while i < len
                    && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'.' || bytes[i] == b'_')
                {
                    i += 1;
                }
                push(
                    &mut doc,
                    source,
                    &line_starts,
                    start,
                    i,
                    HighlightKind::Number,
                );
                continue;
            }

            // 标识符 / 关键字
            if b == b'_' || b.is_ascii_alphabetic() {
                let start = i;
                while i < len && (bytes[i] == b'_' || bytes[i].is_ascii_alphanumeric()) {
                    i += 1;
                }
                let word = &source[start..i];
                let kind = if self.is_keyword(word) {
                    HighlightKind::Keyword
                } else {
                    HighlightKind::Variable
                };
                push(&mut doc, source, &line_starts, start, i, kind);
                continue;
            }

            i += 1;
        }

        doc.highlights.sort_by_key(|h| (h.start, h.end));
        doc.node_count = doc.highlights.len();
        doc
    }
}

fn line_starts(source: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (i, b) in source.bytes().enumerate() {
        if b == b'\n' {
            starts.push(i + 1);
        }
    }
    starts
}

fn push(
    doc: &mut ParsedDocument,
    source: &str,
    line_starts: &[usize],
    start: usize,
    end: usize,
    kind: HighlightKind,
) {
    if end <= start {
        return;
    }
    let start_point = byte_to_point(source, line_starts, start);
    let end_point = byte_to_point(source, line_starts, end);
    if end_point > start_point {
        doc.highlights.push(Highlight {
            start: start_point,
            end: end_point,
            kind,
        });
    }
}

fn byte_to_point(source: &str, line_starts: &[usize], byte: usize) -> Point {
    let byte = byte.min(source.len());
    let line = match line_starts.binary_search(&byte) {
        Ok(idx) => idx,
        Err(insert) => insert - 1,
    };
    let line_start = line_starts[line];
    let col = source[line_start..byte].chars().count() as u32;
    Point::new(line as u32, col)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_basic_tokens() {
        let mut engine = PlainEngine::rust();
        let doc = engine.parse("fn main() {\n    let s = \"hi\"; // c\n}\n");
        assert!(doc
            .highlights
            .iter()
            .any(|h| h.kind == HighlightKind::Keyword));
        assert!(doc
            .highlights
            .iter()
            .any(|h| h.kind == HighlightKind::String));
        assert!(doc
            .highlights
            .iter()
            .any(|h| h.kind == HighlightKind::Comment));
    }

    #[test]
    fn does_not_highlight_unterminated_string_as_string() {
        let mut engine = PlainEngine::rust();
        let doc = engine.parse("let x = 'a; let y = 1;");
        assert!(doc
            .highlights
            .iter()
            .any(|h| h.kind == HighlightKind::Number));
    }

    #[test]
    fn positions_are_char_based() {
        let mut engine = PlainEngine::rust();
        let doc = engine.parse("中文 fn");
        let kw = doc
            .highlights
            .iter()
            .find(|h| h.kind == HighlightKind::Keyword)
            .unwrap();
        assert_eq!(kw.start, Point::new(0, 3));
    }

    #[test]
    fn js_template_interpolations_remain_code_for_highlighting() {
        let mut engine = PlainEngine::new("javascript", &[]);
        let source = "const s = `head ${name + {a: 1}.a} tail`;";
        let doc = engine.parse(source);
        let string_ranges: Vec<(u32, u32)> = doc
            .highlights
            .iter()
            .filter(|highlight| highlight.kind == HighlightKind::String)
            .map(|highlight| (highlight.start.column, highlight.end.column))
            .collect();
        let col = |needle: &str| source[..source.find(needle).unwrap()].chars().count() as u32;
        let string_covers = |column: u32| {
            string_ranges
                .iter()
                .any(|&(start, end)| start <= column && column < end)
        };
        let head = col("head");
        let dollar = col("${");
        let name = col("name");
        let brace = col("{a:");
        let tail = col("tail");
        assert!(string_covers(head), "{string_ranges:?}");
        assert!(!string_covers(dollar), "{string_ranges:?}");
        assert!(!string_covers(name), "{string_ranges:?}");
        assert!(!string_covers(brace), "{string_ranges:?}");
        assert!(string_covers(tail), "{string_ranges:?}");

        let nested = "const s = `a ${fn({x: `b ${y}`})} c`;";
        let doc = engine.parse(nested);
        let y_col = nested[..nested.find('y').unwrap()].chars().count() as u32;
        assert!(!doc.highlights.iter().any(|highlight| {
            highlight.kind == HighlightKind::String
                && highlight.start.column <= y_col
                && y_col < highlight.end.column
        }));
    }

    #[test]
    fn js_regex_literals_are_classified_without_marking_division() {
        let mut engine = PlainEngine::new("javascript", &[]);
        let source = "const re = /a[b\"'(]+\\/c/gi; const ratio = a / b / c; if (/x+/.test(s)) {} x++ / 2 / y; const s = \"/no-re/\"; function f() { return /z$/; }";
        let doc = engine.parse(source);
        let kind_at = |offset: usize| {
            doc.highlights
                .iter()
                .find(|highlight| {
                    highlight.start.line == 0
                        && highlight.start.column as usize <= offset
                        && offset < highlight.end.column as usize
                })
                .map(|highlight| highlight.kind)
        };

        let regex_start = source.find("/a[").unwrap();
        assert_eq!(kind_at(regex_start), Some(HighlightKind::Regex));
        let quote_inside_regex = source[regex_start..].find('"').unwrap() + regex_start;
        assert_eq!(kind_at(quote_inside_regex), Some(HighlightKind::Regex));
        let regex_flag = source.find("/gi").unwrap() + 1;
        assert_eq!(kind_at(regex_flag), Some(HighlightKind::Regex));

        let division = source.find("a / b").unwrap() + 2;
        assert_ne!(kind_at(division), Some(HighlightKind::Regex));
        let second_regex = source.find("/x+").unwrap();
        assert_eq!(kind_at(second_regex), Some(HighlightKind::Regex));
        let postfix_division = source.find("/ 2 /").unwrap();
        assert_ne!(kind_at(postfix_division), Some(HighlightKind::Regex));
        assert_ne!(kind_at(postfix_division + 4), Some(HighlightKind::Regex));

        let string_start = source.find("\"/no-re/\"").unwrap();
        assert_eq!(kind_at(string_start), Some(HighlightKind::String));
        assert_eq!(kind_at(string_start + 3), Some(HighlightKind::String));

        let returned_regex = source.find("/z$").unwrap();
        assert_eq!(kind_at(returned_regex), Some(HighlightKind::Regex));
    }

    #[test]
    fn non_script_engines_do_not_classify_regex_literals() {
        let mut engine = PlainEngine::rust();
        let doc = engine.parse("let value = /abc/;");
        assert!(!doc
            .highlights
            .iter()
            .any(|highlight| highlight.kind == HighlightKind::Regex));
    }
}
