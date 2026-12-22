//! 语法解析与高亮。
//!
//! - 默认特性 `tree-sitter`：增量解析 + 基于 tree-sitter 节点类型的高亮。
//! - 关闭该特性时使用 [`plain::PlainEngine`]，一个零依赖的简易词法高亮器，
//!   保证在无 C 编译器的环境里也能构建和跑测试。
//!
//! 高亮结果用 [`Highlight`] 表示，坐标为字符列（见 [`rc_core::Point`]）。

pub mod highlight;
pub mod plain;
pub mod symbols;

#[cfg(feature = "tree-sitter")]
pub mod tree_sitter_engine;

pub use highlight::{Highlight, HighlightKind, ParsedDocument};
pub use plain::PlainEngine;
pub use symbols::{document_symbols, DocumentSymbol, SymbolKind};

#[cfg(feature = "tree-sitter")]
pub use tree_sitter_engine::{
    TreeSitterEngine, TS_JAVASCRIPT, TS_JAVASCRIPT_REACT, TS_RUST, TS_TYPESCRIPT,
    TS_TYPESCRIPT_REACT,
};

use rc_core::{TextBuffer, Transaction};

/// A single post-edit source change converted to byte offsets and byte-column
/// positions for tree-sitter's `InputEdit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceEdit {
    pub start_byte: usize,
    pub old_end_byte: usize,
    pub new_end_byte: usize,
    pub start_row: usize,
    pub start_column: usize,
    pub old_end_row: usize,
    pub old_end_column: usize,
    pub new_end_row: usize,
    pub new_end_column: usize,
}

/// Inclusive 0-based line range reported by a language folding provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SyntaxFoldRange {
    pub start_line: usize,
    pub end_line: usize,
}

impl SourceEdit {
    /// Convert a single applied transaction edit into a syntax-tree edit.
    ///
    /// `buffer` must already contain the post-edit text. Multi-edit
    /// transactions return `None` so callers fall back to a full parse rather
    /// than invalidating an over-broad range.
    pub fn from_transaction(buffer: &TextBuffer, transaction: &Transaction) -> Option<Self> {
        let [edit] = transaction.edits.as_slice() else {
            return None;
        };
        if edit.old_text == edit.new_text || edit.start > buffer.len_chars() {
            return None;
        }
        let rope = buffer.rope();
        let start_row = rope.char_to_line(edit.start);
        let line_start = rope.line_to_char(start_row);
        let start_column = rope.slice(line_start..edit.start).to_string().len();
        let start_byte = rope.char_to_byte(edit.start);
        let (old_end_row, old_end_column) =
            advance_byte_position(start_row, start_column, &edit.old_text);
        let (new_end_row, new_end_column) =
            advance_byte_position(start_row, start_column, &edit.new_text);
        Some(Self {
            start_byte,
            old_end_byte: start_byte.saturating_add(edit.old_text.len()),
            new_end_byte: start_byte.saturating_add(edit.new_text.len()),
            start_row,
            start_column,
            old_end_row,
            old_end_column,
            new_end_row,
            new_end_column,
        })
    }
}

fn advance_byte_position(mut row: usize, mut column: usize, text: &str) -> (usize, usize) {
    if let Some(last_newline) = text.rfind('\n') {
        row += text.bytes().filter(|byte| *byte == b'\n').count();
        column = text.len().saturating_sub(last_newline + 1);
    } else {
        column = column.saturating_add(text.len());
    }
    (row, column)
}

/// 语法引擎统一接口，UI 层只依赖这个 trait。
pub trait SyntaxEngine {
    /// 语言标识，例如 `rust`。
    fn language(&self) -> &'static str;

    /// 引擎实现名称，用于基准报告与诊断。
    fn engine_name(&self) -> &'static str {
        "custom"
    }

    /// Number of successful incremental reparses; non-incremental engines stay at zero.
    fn incremental_reparses(&self) -> usize {
        0
    }

    /// 解析并返回高亮片段与诊断信息。
    fn parse(&mut self, source: &str) -> ParsedDocument;

    /// 基于旧语法树的增量解析（未实现时退化为全量解析）。
    fn reparse(&mut self, source: &str) -> ParsedDocument {
        self.parse(source)
    }

    /// Apply one source edit to the previous syntax tree and return fresh
    /// highlighting. Engines without incremental state fall back to parsing.
    fn apply_edit(&mut self, edit: &SourceEdit, source: &str) -> ParsedDocument {
        let _ = edit;
        self.parse(source)
    }

    /// Inclusive 0-based line ranges suitable for the editor folding model.
    /// Engines without a structural provider return an empty list; the UI
    /// merges this with region markers, indentation and LSP folding ranges.
    fn folding_ranges(&self) -> Vec<SyntaxFoldRange> {
        Vec::new()
    }
}

/// 高亮引擎工厂：按语言名返回引擎。
pub fn engine_for(language: &str) -> Option<Box<dyn SyntaxEngine>> {
    match language {
        #[cfg(feature = "tree-sitter")]
        "rust" | "rs" => Some(Box::new(TreeSitterEngine::rust())),
        #[cfg(feature = "tree-sitter")]
        "javascript" => Some(Box::new(TreeSitterEngine::javascript())),
        #[cfg(feature = "tree-sitter")]
        "javascriptreact" => Some(Box::new(TreeSitterEngine::javascript_react())),
        #[cfg(feature = "tree-sitter")]
        "typescript" => Some(Box::new(TreeSitterEngine::typescript())),
        #[cfg(feature = "tree-sitter")]
        "typescriptreact" => Some(Box::new(TreeSitterEngine::tsx())),
        _ => None,
    }
}

/// Name of the engine selected for a language without allocating an instance
/// when no semantic engine exists. Used in benchmark metadata and diagnostics.
pub fn engine_name_for(language: &str) -> &'static str {
    match language {
        #[cfg(feature = "tree-sitter")]
        "rust" | "rs" | "javascript" | "javascriptreact" | "typescript" | "typescriptreact" => {
            "tree-sitter"
        }
        _ => "plain",
    }
}

/// Infer a language from a shebang-style first line. This is a fallback used
/// only when no filename/extension association matched. Leading UTF-8 BOM and
/// `/usr/bin/env` argument forms (including `-S`) are supported.
pub fn language_for_first_line(first_line: &str) -> Option<&'static str> {
    let line = first_line
        .strip_prefix('\u{feff}')
        .unwrap_or(first_line)
        .trim_start();
    let rest = line.strip_prefix("#!")?;
    let mut tokens = rest.split_whitespace();
    let command = tokens.next()?;
    let base = command.rsplit(['/', '\\']).next().unwrap_or(command);
    let interpreter = if base == "env" {
        tokens.find(|token| !token.starts_with('-') && !token.contains('='))?
    } else {
        base
    };
    let interpreter = interpreter
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(interpreter);
    let lower = interpreter.to_ascii_lowercase();
    if lower == "python" || lower.starts_with("python2") || lower.starts_with("python3") {
        Some("python")
    } else if matches!(lower.as_str(), "node" | "nodejs") {
        Some("javascript")
    } else if matches!(lower.as_str(), "deno" | "ts-node" | "tsx") {
        Some("typescript")
    } else if matches!(
        lower.as_str(),
        "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish"
    ) {
        Some("shell")
    } else {
        None
    }
}

/// 从文件扩展名推断语言。
pub fn language_for_path(path: &std::path::Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "rs" => "rust",
        "md" => "markdown",
        "json" => "json",
        "toml" => "toml",
        "py" | "pyi" => "python",
        "js" | "mjs" | "cjs" => "javascript",
        "jsx" => "javascriptreact",
        "ts" | "mts" | "cts" => "typescript",
        "tsx" => "typescriptreact",
        "c" | "h" => "c",
        "cpp" | "cc" | "cxx" | "hpp" => "cpp",
        "go" => "go",
        "java" => "java",
        "css" => "css",
        "html" => "html",
        "yaml" | "yml" => "yaml",
        "sh" => "shell",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::Edit;

    #[test]
    fn language_ids_cover_common_web_and_python_extensions() {
        for (name, expected) in [
            ("a.py", "python"),
            ("a.pyi", "python"),
            ("a.js", "javascript"),
            ("a.mjs", "javascript"),
            ("a.cjs", "javascript"),
            ("a.jsx", "javascriptreact"),
            ("a.ts", "typescript"),
            ("a.mts", "typescript"),
            ("a.cts", "typescript"),
            ("a.tsx", "typescriptreact"),
        ] {
            assert_eq!(
                language_for_path(std::path::Path::new(name)),
                Some(expected),
                "{name}"
            );
        }
    }

    #[test]
    fn first_line_shebangs_detect_python_shell_and_javascript() {
        for (line, expected) in [
            ("#!/usr/bin/env python3", Some("python")),
            ("#!/usr/bin/python3.12 -u", Some("python")),
            ("#!/bin/bash -e", Some("shell")),
            ("#!/usr/bin/env -S FOO=1 zsh -f", Some("shell")),
            ("#!/usr/bin/env node", Some("javascript")),
            ("#!/usr/bin/env deno run", Some("typescript")),
            ("#!/usr/bin/env perl", None),
            ("plain text", None),
        ] {
            assert_eq!(language_for_first_line(line), expected, "{line}");
        }
        assert_eq!(
            language_for_first_line("\u{feff}#!/usr/bin/env python3\n"),
            Some("python")
        );
    }

    #[test]
    fn source_edit_uses_utf8_byte_columns_and_offsets() {
        let mut buffer = TextBuffer::from_str("a\n界x\n");
        let transaction = buffer.insert(3, "中");
        let edit = SourceEdit::from_transaction(&buffer, &transaction).expect("single edit");
        assert_eq!(edit.start_byte, 5);
        assert_eq!(edit.old_end_byte, 5);
        assert_eq!(edit.new_end_byte, 8);
        assert_eq!((edit.start_row, edit.start_column), (1, 3));
        assert_eq!((edit.old_end_row, edit.old_end_column), (1, 3));
        assert_eq!((edit.new_end_row, edit.new_end_column), (1, 6));
    }

    #[test]
    fn source_edit_tracks_multiline_new_text() {
        let mut buffer = TextBuffer::from_str("fn a() {}\n");
        let transaction = buffer.insert(8, "\n    let x = 1;\n");
        let edit = SourceEdit::from_transaction(&buffer, &transaction).expect("single edit");
        assert_eq!((edit.start_row, edit.start_column), (0, 8));
        assert_eq!((edit.new_end_row, edit.new_end_column), (2, 0));
        assert_eq!(edit.old_end_byte, 8);
        assert_eq!(edit.new_end_byte, 8 + "\n    let x = 1;\n".len());
    }

    #[test]
    fn source_edit_rejects_multi_edits_and_noops() {
        let buffer = TextBuffer::from_str("abc");
        let multi = Transaction::from_edits(vec![Edit::insert(0, "x"), Edit::insert(2, "y")]);
        assert!(SourceEdit::from_transaction(&buffer, &multi).is_none());
        let noop = Transaction::from_edit(Edit::replace(1, 2, "b", "b"));
        assert!(SourceEdit::from_transaction(&buffer, &noop).is_none());
    }
    #[cfg(feature = "tree-sitter")]
    #[test]
    fn tree_sitter_factory_covers_rust_and_web_script_languages() {
        for language in [
            "rust",
            "javascript",
            "javascriptreact",
            "typescript",
            "typescriptreact",
        ] {
            let engine = engine_for(language).expect("tree-sitter engine");
            assert_eq!(engine.language(), language);
            assert_eq!(engine.engine_name(), "tree-sitter");
            assert_eq!(engine_name_for(language), "tree-sitter");
        }
    }
}
