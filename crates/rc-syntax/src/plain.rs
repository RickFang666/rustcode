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
}
