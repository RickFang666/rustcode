//! tree-sitter 高亮引擎。
//!
//! 采用「节点类型 -> token 类别」的直接映射，而不是 `highlights.scm` 查询，
//! 这样无需在运行期编译查询，且对 tree-sitter 版本变化更稳健。
//! 后续可平滑切换为查询文件以获得更细粒度的语义。

use rc_core::Point;
use tree_sitter::{Node, Parser, Tree};

use crate::highlight::{byte_column_to_char_column, Highlight, HighlightKind, ParsedDocument};
use crate::SyntaxEngine;

/// 内置 Rust 语法。
pub const TS_RUST: &str = "rust";

/// 基于 tree-sitter 的 Rust 语法引擎。
pub struct TreeSitterEngine {
    parser: Parser,
    language: &'static str,
    tree: Option<Tree>,
    source_len: usize,
    incremental_reparses: usize,
}

impl std::fmt::Debug for TreeSitterEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TreeSitterEngine")
            .field("language", &self.language)
            .finish()
    }
}

impl TreeSitterEngine {
    /// 创建 Rust 语法引擎。
    pub fn rust() -> Self {
        let mut parser = Parser::new();
        // 编译期已绑定语法，失败只可能出现在 ABI 不匹配，属不可恢复错误。
        parser
            .set_language(&tree_sitter_rust::LANGUAGE.into())
            .expect("tree-sitter-rust language must match the tree-sitter ABI");
        Self {
            parser,
            language: TS_RUST,
            tree: None,
            source_len: 0,
            incremental_reparses: 0,
        }
    }

    /// Full parse used to seed a syntax tree or recover from a stale edit.
    ///
    /// The name is retained for compatibility; subsequent single-edit updates
    /// should use [`SyntaxEngine::apply_edit`] to reuse this tree.
    pub fn parse_incremental(&mut self, source: &str) -> ParsedDocument {
        self.parse_fresh(source)
    }

    /// Number of successful tree-sitter incremental reparses since creation.
    pub fn incremental_reparses(&self) -> usize {
        self.incremental_reparses
    }

    fn parse_fresh(&mut self, source: &str) -> ParsedDocument {
        self.tree = None;
        self.source_len = 0;
        let tree = match self.parser.parse(source, None) {
            Some(tree) => tree,
            None => {
                return ParsedDocument {
                    language: self.language,
                    root_kind: "parse-failed".into(),
                    error_count: 1,
                    ..Default::default()
                }
            }
        };
        self.source_len = source.len();
        self.tree = Some(tree.clone());
        document_from_tree(self.language, &tree, source)
    }
}

fn syntax_point(row: usize, column: usize) -> tree_sitter::Point {
    tree_sitter::Point { row, column }
}

impl SyntaxEngine for TreeSitterEngine {
    fn language(&self) -> &'static str {
        self.language
    }

    fn engine_name(&self) -> &'static str {
        "tree-sitter"
    }

    fn incremental_reparses(&self) -> usize {
        self.incremental_reparses
    }

    fn parse(&mut self, source: &str) -> ParsedDocument {
        self.parse_fresh(source)
    }

    fn reparse(&mut self, source: &str) -> ParsedDocument {
        self.parse_fresh(source)
    }

    fn apply_edit(&mut self, edit: &crate::SourceEdit, source: &str) -> ParsedDocument {
        if let Some(mut tree) = self.tree.take() {
            let structurally_valid = edit.start_byte <= edit.old_end_byte
                && edit.start_byte <= edit.new_end_byte
                && edit.old_end_byte <= self.source_len
                && edit.new_end_byte <= source.len()
                && edit.start_row <= edit.old_end_row
                && edit.start_row <= edit.new_end_row
                && (edit.start_row != edit.old_end_row || edit.start_column <= edit.old_end_column)
                && (edit.start_row != edit.new_end_row || edit.start_column <= edit.new_end_column);
            if structurally_valid {
                tree.edit(&tree_sitter::InputEdit {
                    start_byte: edit.start_byte,
                    old_end_byte: edit.old_end_byte,
                    new_end_byte: edit.new_end_byte,
                    start_position: syntax_point(edit.start_row, edit.start_column),
                    old_end_position: syntax_point(edit.old_end_row, edit.old_end_column),
                    new_end_position: syntax_point(edit.new_end_row, edit.new_end_column),
                });
                if let Some(parsed) = self.parser.parse(source, Some(&tree)) {
                    self.tree = Some(parsed.clone());
                    self.source_len = source.len();
                    self.incremental_reparses += 1;
                    return document_from_tree(self.language, &parsed, source);
                }
            }
        }
        self.source_len = 0;
        self.parse_fresh(source)
    }
}

/// 把语法树转换成高亮文档。
fn document_from_tree(language: &'static str, tree: &Tree, source: &str) -> ParsedDocument {
    let line_starts = line_starts(source);
    let mut doc = ParsedDocument {
        language,
        root_kind: tree.root_node().kind().to_string(),
        ..Default::default()
    };

    walk(tree.root_node(), source, &line_starts, &mut doc);

    // 排序后去除被完全包含的区间，避免同一段文本被渲染两次
    // （例如函数名已经单独高亮，其 identifier 子节点不应再输出）。
    doc.highlights.sort_by_key(|h| (h.start, h.end));
    let mut cleaned: Vec<Highlight> = Vec::with_capacity(doc.highlights.len());
    for h in doc.highlights.drain(..) {
        if let Some(last) = cleaned.last() {
            if h.start >= last.start && h.end <= last.end {
                continue;
            }
        }
        cleaned.push(h);
    }
    doc.highlights = cleaned;
    doc
}

/// 每一行首字节的偏移，用于把 tree-sitter 的字节列换算成字符列。
fn line_starts(source: &str) -> Vec<usize> {
    let mut starts = Vec::with_capacity(source.len() / 32 + 1);
    starts.push(0);
    for (i, b) in source.bytes().enumerate() {
        if b == b'\n' {
            starts.push(i + 1);
        }
    }
    starts
}

/// 把 tree-sitter 的字节列坐标转换为字符列坐标。
fn node_point(p: tree_sitter::Point, source: &str, line_starts: &[usize]) -> Point {
    let row = p.row;
    let line_start = line_starts.get(row).copied().unwrap_or(source.len());
    let byte = (line_start + p.column).min(source.len());
    let col = byte_column_to_char_column(&source[line_start..], byte - line_start);
    Point::new(p.row as u32, col)
}

fn walk(node: Node, source: &str, line_starts: &[usize], doc: &mut ParsedDocument) {
    doc.node_count += 1;
    if node.is_error() || node.is_missing() {
        doc.error_count += 1;
    }

    let kind = node.kind();

    // 函数定义：只给函数名上色，避免整段函数体被染成同一颜色。
    if kind == "function_item" {
        let name = node.child_by_field_name("name");
        if let Some(name) = name {
            push_highlight(name, HighlightKind::Function, source, line_starts, doc);
        }
        walk_children(node, name, source, line_starts, doc);
        return;
    }

    // 函数调用：给被调用者上 Function 色。
    if kind == "call_expression" {
        let callee = node.child_by_field_name("function");
        if let Some(callee) = callee {
            push_highlight(callee, HighlightKind::Function, source, line_starts, doc);
        }
        walk_children(node, callee, source, line_starts, doc);
        return;
    }

    if let Some(highlight_kind) = kind_to_highlight(kind) {
        push_highlight(node, highlight_kind, source, line_starts, doc);
        // 字符串 / 注释整体上色，不再深入子节点
        if matches!(
            highlight_kind,
            HighlightKind::String | HighlightKind::Comment
        ) {
            return;
        }
    }

    walk_children(node, None, source, line_starts, doc);
}

/// 遍历子节点；`skip` 用于跳过已经被单独高亮过的子节点（如函数名）。
fn walk_children(
    node: Node,
    skip: Option<Node>,
    source: &str,
    line_starts: &[usize],
    doc: &mut ParsedDocument,
) {
    let skip_id = skip.map(|n| n.id());
    let mut cursor = node.walk();
    if cursor.goto_first_child() {
        loop {
            let child = cursor.node();
            if Some(child.id()) != skip_id {
                walk(child, source, line_starts, doc);
            }
            if !cursor.goto_next_sibling() {
                break;
            }
        }
    }
}

fn push_highlight(
    node: Node,
    kind: HighlightKind,
    source: &str,
    line_starts: &[usize],
    doc: &mut ParsedDocument,
) {
    let start = node_point(node.start_position(), source, line_starts);
    let end = node_point(node.end_position(), source, line_starts);
    if end > start {
        doc.highlights.push(Highlight { start, end, kind });
    }
}

/// 节点类型到 token 类别的映射。
fn kind_to_highlight(kind: &str) -> Option<HighlightKind> {
    use HighlightKind::*;
    Some(match kind {
        // 注释
        "line_comment" | "block_comment" | "doc_comment" => Comment,
        // 字符串与字符字面量
        "string_literal"
        | "raw_string_literal"
        | "char_literal"
        | "byte_literal"
        | "raw_byte_string_literal"
        | "c_string_literal" => String,
        // 数字
        "integer_literal" | "float_literal" => Number,
        // 类型
        "type_identifier" | "primitive_type" | "lifetime" => Type,
        // 变量 / 字段
        "identifier"
        | "field_identifier"
        | "property_identifier"
        | "shorthand_field_identifier" => Variable,
        // 关键字
        "fn" | "let" | "mut" | "const" | "static" | "if" | "else" | "match" | "while" | "loop"
        | "for" | "in" | "return" | "break" | "continue" | "struct" | "enum" | "trait" | "impl"
        | "pub" | "use" | "mod" | "crate" | "super" | "where" | "unsafe" | "async" | "await"
        | "move" | "ref" | "dyn" | "as" | "union" | "extern" | "macro_rules!" => Keyword,
        // 常量
        "true" | "false" | "self" | "Self" => Constant,
        // 运算符
        "+" | "-" | "*" | "/" | "%" | "=" | "==" | "!=" | "<" | ">" | "<=" | ">=" | "&&" | "||"
        | "!" | "&" | "|" | "^" | "<<" | ">>" | "+=" | "-=" | "*=" | "/=" | "?" | "->" | "=>"
        | ".." | "..=" | "::" => Operator,
        // 标点
        "(" | ")" | "{" | "}" | "[" | "]" | "," | ";" | ":" | "." | "#" => Punctuation,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::highlight::HighlightKind;

    #[test]
    fn parses_rust_and_highlights_keywords_and_strings() {
        let src = "fn main() {\n    let s = \"hello\"; // 注释\n}\n";
        let mut engine = TreeSitterEngine::rust();
        let doc = engine.parse(src);

        assert_eq!(doc.root_kind, "source_file");
        assert!(!doc.has_errors(), "unexpected syntax errors");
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
        assert!(doc
            .highlights
            .iter()
            .any(|h| h.kind == HighlightKind::Function));
    }

    #[test]
    fn function_name_is_not_highlighted_twice() {
        let src = "fn main() {}";
        let mut engine = TreeSitterEngine::rust();
        let doc = engine.parse(src);
        let name_spans: Vec<_> = doc
            .highlights
            .iter()
            .filter(|h| h.start.column == 3 && h.end.column == 7)
            .collect();
        assert_eq!(name_spans.len(), 1, "expected exactly one span for `main`");
    }

    #[test]
    fn incremental_reparse_is_stable() {
        let mut engine = TreeSitterEngine::rust();
        let first = engine.parse("fn a() {}");
        let second = engine.reparse("fn a() { let x = 1; }");
        assert_eq!(first.language, second.language);
        assert!(second.node_count >= first.node_count);
        assert!(
            second
                .highlights
                .iter()
                .any(|h| h.kind == HighlightKind::Number),
            "incremental parse must pick up newly added tokens"
        );
    }

    #[test]
    fn applies_single_edit_incrementally_and_recovers_from_invalid_edit() {
        use crate::SourceEdit;
        use rc_core::TextBuffer;

        let mut buffer = TextBuffer::from_str("fn a() {}\n");
        let mut engine = TreeSitterEngine::rust();
        let initial = engine.parse(&buffer.to_string());
        assert!(!initial.has_errors());
        assert_eq!(engine.incremental_reparses(), 0);

        let transaction = buffer.insert(8, "let x = 1; ");
        let edit = SourceEdit::from_transaction(&buffer, &transaction).expect("single edit");
        let edited = engine.apply_edit(&edit, &buffer.to_string());
        assert_eq!(engine.incremental_reparses(), 1);
        assert!(!edited.has_errors());
        assert!(
            edited
                .highlights
                .iter()
                .any(|h| h.kind == HighlightKind::Number),
            "incremental tree must include the inserted numeric literal"
        );

        let inverse = transaction.invert();
        buffer.revert(&transaction);
        let undo_edit = SourceEdit::from_transaction(&buffer, &inverse).expect("undo edit");
        let undone = engine.apply_edit(&undo_edit, &buffer.to_string());
        assert_eq!(engine.incremental_reparses(), 2);
        assert!(
            !undone
                .highlights
                .iter()
                .any(|h| h.kind == HighlightKind::Number),
            "incremental tree must remove highlights from deleted text"
        );

        let invalid = SourceEdit {
            start_byte: 0,
            old_end_byte: usize::MAX,
            new_end_byte: 0,
            start_row: 0,
            start_column: 0,
            old_end_row: 0,
            old_end_column: usize::MAX,
            new_end_row: 0,
            new_end_column: 0,
        };
        let recovered = engine.apply_edit(&invalid, &buffer.to_string());
        assert_eq!(engine.incremental_reparses(), 2);
        assert_eq!(recovered.root_kind, "source_file");
        assert!(!recovered.has_errors());
    }

    #[test]
    fn columns_are_chars_not_bytes() {
        let src = "let s = \"中文\";";
        let mut engine = TreeSitterEngine::rust();
        let doc = engine.parse(src);
        let string_span = doc
            .highlights
            .iter()
            .find(|h| h.kind == HighlightKind::String)
            .expect("string literal");
        // "中文" 之前有 8 个字符：let s = "
        assert_eq!(string_span.start.column, 8);
    }

    #[test]
    fn broken_code_reports_errors_but_never_panics() {
        let mut engine = TreeSitterEngine::rust();
        let doc = engine.parse("fn main( { let = ; }");
        assert!(doc.error_count > 0);
    }
}
