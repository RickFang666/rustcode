//! tree-sitter 高亮引擎。
//!
//! 采用「节点类型 -> token 类别」的直接映射，而不是 `highlights.scm` 查询，
//! 这样无需在运行期编译查询，且对 tree-sitter 版本变化更稳健。
//! 后续可平滑切换为查询文件以获得更细粒度的语义。

use std::ops::Range;

use rc_core::Point;
use tree_sitter::{Node, Parser, Tree};

use crate::highlight::{byte_column_to_char_column, Highlight, HighlightKind, ParsedDocument};
use crate::{SyntaxEngine, SyntaxFoldRange};

/// 内置 Rust 语法。
pub const TS_RUST: &str = "rust";
/// Built-in JavaScript (including JSX) grammar.
pub const TS_JAVASCRIPT: &str = "javascript";
/// Built-in JavaScript React grammar (same JavaScript grammar, JSX enabled).
pub const TS_JAVASCRIPT_REACT: &str = "javascriptreact";
/// Built-in TypeScript grammar.
pub const TS_TYPESCRIPT: &str = "typescript";
/// Built-in TypeScript TSX grammar.
pub const TS_TYPESCRIPT_REACT: &str = "typescriptreact";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TreeSitterProfile {
    Rust,
    JavaScript,
    TypeScript,
    Tsx,
}

impl TreeSitterProfile {
    fn is_rust(self) -> bool {
        self == Self::Rust
    }

    fn highlight_kind(self, kind: &str) -> Option<HighlightKind> {
        match self {
            Self::Rust => kind_to_highlight_rust(kind),
            Self::JavaScript | Self::TypeScript | Self::Tsx => kind_to_highlight_js(kind),
        }
    }

    fn is_foldable(self, kind: &str) -> bool {
        match self {
            Self::Rust => is_foldable_rust_node(kind),
            Self::JavaScript | Self::TypeScript | Self::Tsx => is_foldable_js_node(kind),
        }
    }

    fn is_single_line_comment(self, kind: &str, start_line: usize, end_line: usize) -> bool {
        match self {
            // Rust line_comment nodes may include the terminating newline.
            Self::Rust => kind == "line_comment",
            Self::JavaScript | Self::TypeScript | Self::Tsx => {
                kind == "comment" && end_line == start_line
            }
        }
    }
}

fn node_kind_id(language: &tree_sitter::Language, kind: &str) -> Option<u16> {
    let id = language.id_for_node_kind(kind, true);
    language
        .node_kind_for_id(id)
        .is_some_and(|name| name == kind)
        .then_some(id)
}

fn node_kind_ids(language: &tree_sitter::Language, kinds: &[&str]) -> Vec<u16> {
    kinds
        .iter()
        .filter_map(|kind| node_kind_id(language, kind))
        .collect()
}

/// Precomputed numeric kind/field lookup tables for the bound grammar.
struct SyntaxTables {
    profile: TreeSitterProfile,
    kinds: Vec<Option<HighlightKind>>,
    function_name_parent_ids: Vec<u16>,
    call_expression_id: Option<u16>,
    name_field_id: Option<u16>,
    function_field_id: Option<u16>,
    property_field_id: Option<u16>,
    jsx_tag_parent_ids: Vec<u16>,
    jsx_attribute_id: Option<u16>,
}

impl SyntaxTables {
    fn for_language(language: &tree_sitter::Language, profile: TreeSitterProfile) -> Self {
        let kind_count = language.node_kind_count();
        let mut kinds = vec![None; kind_count];
        for (id, slot) in kinds.iter_mut().enumerate() {
            if let Some(name) = language.node_kind_for_id(id as u16) {
                *slot = profile.highlight_kind(name);
            }
        }
        let function_kinds: &[&str] = if profile.is_rust() {
            &["function_item"]
        } else {
            &[
                "function_declaration",
                "function_expression",
                "generator_function_declaration",
                "generator_function",
                "method_definition",
            ]
        };
        let jsx_kinds: &[&str] = if profile.is_rust() {
            &[]
        } else {
            &[
                "jsx_opening_element",
                "jsx_closing_element",
                "jsx_self_closing_element",
            ]
        };
        Self {
            profile,
            kinds,
            function_name_parent_ids: node_kind_ids(language, function_kinds),
            call_expression_id: node_kind_id(language, "call_expression"),
            name_field_id: language.field_id_for_name("name").map(|id| id.get()),
            function_field_id: language.field_id_for_name("function").map(|id| id.get()),
            property_field_id: language.field_id_for_name("property").map(|id| id.get()),
            jsx_tag_parent_ids: node_kind_ids(language, jsx_kinds),
            jsx_attribute_id: if profile.is_rust() {
                None
            } else {
                node_kind_id(language, "jsx_attribute")
            },
        }
    }

    fn highlight_kind(&self, kind_id: u16) -> Option<HighlightKind> {
        self.kinds.get(kind_id as usize).copied().flatten()
    }
}

#[derive(Debug, Clone, Default)]
struct LineTable {
    starts: Vec<usize>,
    ascii: Vec<bool>,
}

fn line_table(source: &str) -> LineTable {
    let mut starts = Vec::with_capacity(source.len() / 32 + 1);
    let mut ascii = Vec::with_capacity(source.len() / 32 + 1);
    starts.push(0);
    ascii.push(true);
    for (offset, byte) in source.bytes().enumerate() {
        if byte == b'\n' {
            starts.push(offset + 1);
            ascii.push(true);
        } else if !byte.is_ascii() {
            if let Some(last) = ascii.last_mut() {
                *last = false;
            }
        }
    }
    LineTable { starts, ascii }
}

/// Highlight in source byte coordinates. Byte offsets make single-edit
/// shifting and changed-range splicing cheap; char coordinates are produced
/// only for the `ParsedDocument` returned to the view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ByteHighlight {
    start_byte: usize,
    end_byte: usize,
    kind: HighlightKind,
}

#[derive(Default)]
struct TraversalCounts {
    nodes: usize,
    errors: usize,
}

/// Tree-sitter-backed syntax engine (Rust, JavaScript/JSX, TypeScript/TSX).
pub struct TreeSitterEngine {
    parser: Parser,
    language: &'static str,
    profile: TreeSitterProfile,
    tables: SyntaxTables,
    tree: Option<Tree>,
    source_len: usize,
    incremental_reparses: usize,
    cached_highlights: Vec<ByteHighlight>,
    cached_node_count: usize,
    cached_error_count: usize,
}

impl std::fmt::Debug for TreeSitterEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TreeSitterEngine")
            .field("language", &self.language)
            .finish()
    }
}

impl TreeSitterEngine {
    fn from_grammar(
        language: &'static str,
        profile: TreeSitterProfile,
        grammar: tree_sitter::Language,
    ) -> Self {
        let mut parser = Parser::new();
        let tables = SyntaxTables::for_language(&grammar, profile);
        // Grammars are statically linked; a mismatch is an unrecoverable build/ABI bug.
        parser
            .set_language(&grammar)
            .expect("tree-sitter grammar must match the tree-sitter ABI");
        Self {
            parser,
            language,
            profile,
            tables,
            tree: None,
            source_len: 0,
            incremental_reparses: 0,
            cached_highlights: Vec::new(),
            cached_node_count: 0,
            cached_error_count: 0,
        }
    }

    /// 创建 Rust 语法引擎。
    pub fn rust() -> Self {
        Self::from_grammar(
            TS_RUST,
            TreeSitterProfile::Rust,
            tree_sitter_rust::LANGUAGE.into(),
        )
    }

    /// Create a JavaScript/JSX syntax engine.
    pub fn javascript() -> Self {
        Self::from_grammar(
            TS_JAVASCRIPT,
            TreeSitterProfile::JavaScript,
            tree_sitter_javascript::LANGUAGE.into(),
        )
    }

    /// Create a JavaScript React syntax engine (JavaScript grammar with JSX).
    pub fn javascript_react() -> Self {
        Self::from_grammar(
            TS_JAVASCRIPT_REACT,
            TreeSitterProfile::JavaScript,
            tree_sitter_javascript::LANGUAGE.into(),
        )
    }

    /// Create a TypeScript syntax engine.
    pub fn typescript() -> Self {
        Self::from_grammar(
            TS_TYPESCRIPT,
            TreeSitterProfile::TypeScript,
            tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        )
    }

    /// Create a TypeScript TSX syntax engine.
    pub fn tsx() -> Self {
        Self::from_grammar(
            TS_TYPESCRIPT_REACT,
            TreeSitterProfile::Tsx,
            tree_sitter_typescript::LANGUAGE_TSX.into(),
        )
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
        let root_kind = tree.root_node().kind().to_string();
        let mut highlights = Vec::new();
        let mut counts = TraversalCounts::default();
        walk_intersecting(
            tree.root_node(),
            &(0..usize::MAX),
            &self.tables,
            &mut highlights,
            &mut counts,
        );
        self.cached_highlights = highlights;
        self.cached_node_count = counts.nodes;
        self.cached_error_count = counts.errors;
        self.source_len = source.len();
        self.tree = Some(tree);
        render_cached_document(
            self.language,
            root_kind,
            &self.cached_highlights,
            counts.nodes,
            counts.errors,
            source,
        )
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

    fn folding_ranges(&self) -> Vec<SyntaxFoldRange> {
        self.tree
            .as_ref()
            .map(|tree| compute_tree_folding_ranges(tree.root_node(), self.profile))
            .unwrap_or_default()
    }

    fn apply_edit(&mut self, edit: &crate::SourceEdit, source: &str) -> ParsedDocument {
        if let Some(old_tree) = self.tree.take() {
            let structurally_valid = edit.start_byte <= edit.old_end_byte
                && edit.start_byte <= edit.new_end_byte
                && edit.old_end_byte <= self.source_len
                && edit.new_end_byte <= source.len()
                && edit.start_row <= edit.old_end_row
                && edit.start_row <= edit.new_end_row
                && (edit.start_row != edit.old_end_row || edit.start_column <= edit.old_end_column)
                && (edit.start_row != edit.new_end_row || edit.start_column <= edit.new_end_column);
            if structurally_valid {
                let input_edit = tree_sitter::InputEdit {
                    start_byte: edit.start_byte,
                    old_end_byte: edit.old_end_byte,
                    new_end_byte: edit.new_end_byte,
                    start_position: syntax_point(edit.start_row, edit.start_column),
                    old_end_position: syntax_point(edit.old_end_row, edit.old_end_column),
                    new_end_position: syntax_point(edit.new_end_row, edit.new_end_column),
                };
                let mut edited_tree = old_tree.clone();
                edited_tree.edit(&input_edit);
                if let Some(new_tree) = self.parser.parse(source, Some(&edited_tree)) {
                    let changed: Vec<Range<usize>> = edited_tree
                        .changed_ranges(&new_tree)
                        .map(|range| range.start_byte..range.end_byte)
                        .collect();
                    let affected = affected_ranges(source, edit, &changed);
                    let delta = edit.new_end_byte as isize - edit.old_end_byte as isize;
                    let previous = std::mem::take(&mut self.cached_highlights);
                    let survivors = shift_and_filter_highlights(previous, edit, delta, &affected);
                    let mut additions = Vec::new();
                    let mut ignored_counts = TraversalCounts::default();
                    let root_node = new_tree.root_node();
                    for range in &affected {
                        walk_intersecting(
                            root_node,
                            range,
                            &self.tables,
                            &mut additions,
                            &mut ignored_counts,
                        );
                    }
                    additions.sort_by_key(|highlight| (highlight.start_byte, highlight.end_byte));
                    additions.dedup();
                    self.cached_highlights = merge_highlights(&survivors, additions);
                    self.cached_error_count = usize::from(root_node.has_error());
                    let root_kind = root_node.kind().to_string();
                    self.tree = Some(new_tree);
                    self.source_len = source.len();
                    self.incremental_reparses += 1;
                    return render_cached_document(
                        self.language,
                        root_kind,
                        &self.cached_highlights,
                        self.cached_node_count,
                        self.cached_error_count,
                        source,
                    );
                }
            }
        }
        self.source_len = 0;
        self.parse_fresh(source)
    }
}

fn affected_ranges(
    source: &str,
    edit: &crate::SourceEdit,
    changed: &[Range<usize>],
) -> Vec<Range<usize>> {
    let mut ranges = Vec::with_capacity(changed.len() + 1);
    if let Some(range) = line_range_for_span(source, edit.start_byte, edit.new_end_byte) {
        ranges.push(range);
    }
    for range in changed {
        if range.end > range.start {
            if let Some(expanded) = line_range_for_span(source, range.start, range.end) {
                ranges.push(expanded);
            }
        }
    }
    ranges.sort_by_key(|range| (range.start, range.end));
    let mut merged: Vec<Range<usize>> = Vec::new();
    for range in ranges {
        if range.start == range.end {
            continue;
        }
        if let Some(last) = merged.last_mut() {
            if range.start <= last.end {
                last.end = last.end.max(range.end);
                continue;
            }
        }
        merged.push(range);
    }
    merged
}

fn line_range_for_span(source: &str, start: usize, end: usize) -> Option<Range<usize>> {
    let len = source.len();
    let start = start.min(len);
    let end = end.min(len).max(start);
    let bytes = source.as_bytes();
    let line_start = bytes[..start]
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map(|index| index + 1)
        .unwrap_or(0);
    let line_end = bytes[end..]
        .iter()
        .position(|byte| *byte == b'\n')
        .map(|index| end + index + 1)
        .unwrap_or(len);
    (line_start < line_end).then_some(line_start..line_end)
}

fn shift_and_filter_highlights(
    previous: Vec<ByteHighlight>,
    edit: &crate::SourceEdit,
    delta: isize,
    affected: &[Range<usize>],
) -> Vec<ByteHighlight> {
    let mut survivors = Vec::with_capacity(previous.len());
    for highlight in previous {
        let shifted = if highlight.end_byte <= edit.start_byte {
            Some(highlight)
        } else if highlight.start_byte >= edit.old_end_byte {
            let start = offset_after_edit(highlight.start_byte, delta);
            let end = offset_after_edit(highlight.end_byte, delta);
            start.zip(end).map(|(start_byte, end_byte)| ByteHighlight {
                start_byte,
                end_byte,
                kind: highlight.kind,
            })
        } else {
            None
        };
        let Some(shifted) = shifted else {
            continue;
        };
        if affected
            .iter()
            .any(|range| shifted.start_byte < range.end && shifted.end_byte > range.start)
        {
            continue;
        }
        survivors.push(shifted);
    }
    survivors
}

fn offset_after_edit(offset: usize, delta: isize) -> Option<usize> {
    if delta >= 0 {
        offset.checked_add(delta as usize)
    } else {
        offset.checked_sub(delta.unsigned_abs())
    }
}

fn merge_highlights(
    survivors: &[ByteHighlight],
    additions: Vec<ByteHighlight>,
) -> Vec<ByteHighlight> {
    let mut merged = Vec::with_capacity(survivors.len() + additions.len());
    let mut left = 0usize;
    let mut right = 0usize;
    while left < survivors.len() && right < additions.len() {
        let left_key = (survivors[left].start_byte, survivors[left].end_byte);
        let right_key = (additions[right].start_byte, additions[right].end_byte);
        if left_key <= right_key {
            merged.push(survivors[left]);
            left += 1;
        } else {
            merged.push(additions[right]);
            right += 1;
        }
    }
    merged.extend_from_slice(&survivors[left..]);
    merged.extend_from_slice(&additions[right..]);
    merged.dedup();
    merged
}

fn render_cached_document(
    language: &'static str,
    root_kind: String,
    highlights: &[ByteHighlight],
    node_count: usize,
    error_count: usize,
    source: &str,
) -> ParsedDocument {
    let lines = line_table(source);
    let mut rendered = Vec::with_capacity(highlights.len());
    for highlight in highlights {
        let start = byte_to_point(highlight.start_byte, source, &lines);
        let end = byte_to_point(highlight.end_byte, source, &lines);
        if end > start {
            rendered.push(Highlight {
                start,
                end,
                kind: highlight.kind,
            });
        }
    }
    ParsedDocument {
        language,
        root_kind,
        node_count,
        error_count,
        highlights: rendered,
    }
}

fn byte_to_point(byte_offset: usize, source: &str, lines: &LineTable) -> Point {
    let row = lines
        .starts
        .partition_point(|start| *start <= byte_offset)
        .saturating_sub(1);
    let line_start = lines.starts.get(row).copied().unwrap_or(0);
    let line_end = lines
        .starts
        .get(row + 1)
        .copied()
        .unwrap_or(source.len())
        .max(line_start);
    let byte_column = byte_offset.min(line_end).saturating_sub(line_start);
    let column = if lines.ascii.get(row).copied().unwrap_or(false) {
        byte_column
    } else {
        byte_column_to_char_column(&source[line_start..line_end], byte_column) as usize
    };
    Point::new(row as u32, column as u32)
}

const MAX_SYNTAX_FOLD_RANGES: usize = 5_000;

fn is_foldable_rust_node(kind: &str) -> bool {
    matches!(
        kind,
        "function_item"
            | "struct_item"
            | "enum_item"
            | "union_item"
            | "impl_item"
            | "trait_item"
            | "mod_item"
            | "foreign_mod_item"
            | "const_item"
            | "static_item"
            | "type_item"
            | "macro_definition"
            | "enum_variant"
            | "block"
            | "match_expression"
            | "closure_expression"
            | "array_expression"
            | "struct_expression"
            | "field_initializer_list"
            | "token_tree"
            | "use_list"
            | "parameters"
            | "arguments"
            | "type_parameters"
            | "type_arguments"
            | "block_comment"
    )
}

fn is_foldable_js_node(kind: &str) -> bool {
    matches!(
        kind,
        "statement_block"
            | "class_body"
            | "object"
            | "object_pattern"
            | "array"
            | "array_pattern"
            | "arguments"
            | "formal_parameters"
            | "named_imports"
            | "export_clause"
            | "switch_body"
            | "interface_body"
            | "enum_body"
            | "type_parameters"
            | "type_arguments"
            | "object_type"
            | "comment"
            | "jsx_element"
            | "jsx_opening_element"
    )
}

fn normalize_syntax_folds(mut ranges: Vec<SyntaxFoldRange>) -> Vec<SyntaxFoldRange> {
    ranges.retain(|range| range.end_line > range.start_line);
    ranges.sort_by(|left, right| {
        left.start_line
            .cmp(&right.start_line)
            .then_with(|| right.end_line.cmp(&left.end_line))
    });
    let mut previous_start = None;
    ranges.retain(|range| {
        if previous_start == Some(range.start_line) {
            false
        } else {
            previous_start = Some(range.start_line);
            true
        }
    });
    ranges.truncate(MAX_SYNTAX_FOLD_RANGES);
    ranges
}

/// Derive VS Code-style line folds from a bound tree-sitter tree. Structural
/// blocks/collections/comments supply fold points; adjacent single-line
/// comments are grouped. Repeated start lines keep the widest range.
fn compute_tree_folding_ranges(root: Node<'_>, profile: TreeSitterProfile) -> Vec<SyntaxFoldRange> {
    let mut ranges = Vec::new();
    let mut line_comment_rows = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        let kind = node.kind();
        if !node.is_error() && !node.is_missing() {
            let start_line = node.start_position().row;
            let end_line = node.end_position().row;
            if profile.is_single_line_comment(kind, start_line, end_line) {
                line_comment_rows.push(start_line);
            } else if profile.is_foldable(kind) && end_line > start_line {
                ranges.push(SyntaxFoldRange {
                    start_line,
                    end_line,
                });
            }
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            stack.push(child);
        }
    }

    // Rust-analyzer groups adjacent line comments into a comment fold; mirror
    // that locally so rustdoc/comment blocks fold without an LSP round trip.
    line_comment_rows.sort_unstable();
    line_comment_rows.dedup();
    let mut cursor = 0usize;
    while cursor < line_comment_rows.len() {
        let start_line = line_comment_rows[cursor];
        let mut end_line = start_line;
        while cursor + 1 < line_comment_rows.len()
            && line_comment_rows[cursor + 1] == end_line.saturating_add(1)
        {
            cursor += 1;
            end_line = line_comment_rows[cursor];
        }
        if end_line > start_line {
            ranges.push(SyntaxFoldRange {
                start_line,
                end_line,
            });
        }
        cursor += 1;
    }
    normalize_syntax_folds(ranges)
}

fn walk_intersecting(
    node: Node,
    range: &Range<usize>,
    tables: &SyntaxTables,
    highlights: &mut Vec<ByteHighlight>,
    counts: &mut TraversalCounts,
) {
    let node_start = node.start_byte();
    let node_end = node.end_byte();
    if !range_intersects(node_start, node_end, range) {
        return;
    }
    counts.nodes += 1;
    if node.is_error() || node.is_missing() {
        counts.errors += 1;
    }

    let kind_id = node.kind_id();

    // Function/method definitions: highlight only the name, then walk the body.
    if tables.function_name_parent_ids.contains(&kind_id) {
        let name_id = tables
            .name_field_id
            .and_then(|field| node.child_by_field_id(field))
            .map(|name| name.id());
        walk_children_intersecting(node, name_id, None, range, tables, highlights, counts);
        return;
    }

    // Function calls: color the callable name without painting an entire member
    // expression or call result.
    if tables.call_expression_id == Some(kind_id) {
        let callee_id = tables
            .function_field_id
            .and_then(|field| node.child_by_field_id(field))
            .map(|callee| callee.id());
        walk_children_intersecting(node, None, callee_id, range, tables, highlights, counts);
        return;
    }

    if tables.jsx_tag_parent_ids.contains(&kind_id) {
        walk_jsx_tag_parent(node, range, tables, highlights, counts);
        return;
    }
    if tables.jsx_attribute_id == Some(kind_id) {
        walk_jsx_attribute(node, range, tables, highlights, counts);
        return;
    }

    if let Some(highlight_kind) = tables.highlight_kind(kind_id) {
        push_byte_highlight(node, highlight_kind, highlights);
        // Strings, comments and regex literals are opaque to nested token rules.
        if matches!(
            highlight_kind,
            HighlightKind::String | HighlightKind::Comment | HighlightKind::Regex
        ) {
            return;
        }
    }

    walk_children_intersecting(node, None, None, range, tables, highlights, counts);
}

fn range_intersects(node_start: usize, node_end: usize, range: &Range<usize>) -> bool {
    if node_start == node_end {
        range.start <= node_start && node_start < range.end
    } else {
        node_start < range.end && node_end > range.start
    }
}

fn walk_jsx_tag_parent(
    node: Node,
    range: &Range<usize>,
    tables: &SyntaxTables,
    highlights: &mut Vec<ByteHighlight>,
    counts: &mut TraversalCounts,
) {
    let mut cursor = node.walk();
    if cursor.goto_first_child() {
        loop {
            let child = cursor.node();
            if range_intersects(child.start_byte(), child.end_byte(), range) {
                match child.kind() {
                    "identifier" | "property_identifier" => {
                        push_byte_highlight(child, HighlightKind::Tag, highlights);
                    }
                    "member_expression" | "nested_identifier" => {
                        walk_jsx_tag_name(child, range, tables, highlights, counts);
                    }
                    _ => walk_intersecting(child, range, tables, highlights, counts),
                }
            }
            if !cursor.goto_next_sibling() {
                break;
            }
        }
    }
}

fn walk_jsx_tag_name(
    node: Node,
    range: &Range<usize>,
    tables: &SyntaxTables,
    highlights: &mut Vec<ByteHighlight>,
    counts: &mut TraversalCounts,
) {
    let mut cursor = node.walk();
    if cursor.goto_first_child() {
        loop {
            let child = cursor.node();
            if range_intersects(child.start_byte(), child.end_byte(), range) {
                match child.kind() {
                    "identifier" | "property_identifier" => {
                        push_byte_highlight(child, HighlightKind::Tag, highlights);
                    }
                    "member_expression" | "nested_identifier" => {
                        walk_jsx_tag_name(child, range, tables, highlights, counts);
                    }
                    _ => walk_intersecting(child, range, tables, highlights, counts),
                }
            }
            if !cursor.goto_next_sibling() {
                break;
            }
        }
    }
}

fn walk_jsx_attribute(
    node: Node,
    range: &Range<usize>,
    tables: &SyntaxTables,
    highlights: &mut Vec<ByteHighlight>,
    counts: &mut TraversalCounts,
) {
    let mut cursor = node.walk();
    if cursor.goto_first_child() {
        loop {
            let child = cursor.node();
            if range_intersects(child.start_byte(), child.end_byte(), range) {
                if child.kind() == "property_identifier" {
                    push_byte_highlight(child, HighlightKind::Tag, highlights);
                } else {
                    walk_intersecting(child, range, tables, highlights, counts);
                }
            }
            if !cursor.goto_next_sibling() {
                break;
            }
        }
    }
}

/// Traverse children while overriding one function-name or call-callee node.
#[allow(clippy::too_many_arguments)]
fn walk_children_intersecting(
    node: Node,
    function_name: Option<usize>,
    call_callee: Option<usize>,
    range: &Range<usize>,
    tables: &SyntaxTables,
    highlights: &mut Vec<ByteHighlight>,
    counts: &mut TraversalCounts,
) {
    let mut cursor = node.walk();
    if cursor.goto_first_child() {
        loop {
            let child = cursor.node();
            if range_intersects(child.start_byte(), child.end_byte(), range) {
                let child_id = child.id();
                if Some(child_id) == function_name {
                    push_byte_highlight(child, HighlightKind::Function, highlights);
                } else if Some(child_id) == call_callee {
                    if tables.profile.is_rust() {
                        push_byte_highlight(child, HighlightKind::Function, highlights);
                    } else {
                        match child.kind() {
                            "identifier" | "property_identifier" => {
                                push_byte_highlight(child, HighlightKind::Function, highlights);
                            }
                            "member_expression" | "nested_identifier" => {
                                walk_call_member_expression(
                                    child, range, tables, highlights, counts,
                                );
                            }
                            _ => walk_intersecting(child, range, tables, highlights, counts),
                        }
                    }
                } else {
                    walk_intersecting(child, range, tables, highlights, counts);
                }
            }
            if !cursor.goto_next_sibling() {
                break;
            }
        }
    }
}

fn walk_call_member_expression(
    node: Node,
    range: &Range<usize>,
    tables: &SyntaxTables,
    highlights: &mut Vec<ByteHighlight>,
    counts: &mut TraversalCounts,
) {
    let property_id = tables
        .property_field_id
        .and_then(|field| node.child_by_field_id(field))
        .map(|property| property.id());
    if let Some(property) = tables
        .property_field_id
        .and_then(|field| node.child_by_field_id(field))
    {
        push_byte_highlight(property, HighlightKind::Function, highlights);
    }
    let mut cursor = node.walk();
    if cursor.goto_first_child() {
        loop {
            let child = cursor.node();
            if Some(child.id()) != property_id
                && range_intersects(child.start_byte(), child.end_byte(), range)
            {
                walk_intersecting(child, range, tables, highlights, counts);
            }
            if !cursor.goto_next_sibling() {
                break;
            }
        }
    }
}

fn push_byte_highlight(node: Node, kind: HighlightKind, highlights: &mut Vec<ByteHighlight>) {
    let start_byte = node.start_byte();
    let end_byte = node.end_byte();
    if end_byte > start_byte {
        highlights.push(ByteHighlight {
            start_byte,
            end_byte,
            kind,
        });
    }
}

/// 节点类型到 token 类别的映射。
fn kind_to_highlight_rust(kind: &str) -> Option<HighlightKind> {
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

/// JavaScript / TypeScript / JSX node-kind to token category mapping.
fn kind_to_highlight_js(kind: &str) -> Option<HighlightKind> {
    use HighlightKind::*;
    Some(match kind {
        "comment" | "hash_bang_line" => Comment,
        "string" | "string_fragment" | "escape_sequence" => String,
        "regex" => Regex,
        "number" => Number,
        "type_identifier" | "predefined_type" | "this_type" => Type,
        "identifier"
        | "property_identifier"
        | "shorthand_property_identifier"
        | "shorthand_property_identifier_pattern"
        | "private_property_identifier"
        | "this"
        | "super" => Variable,
        "as" | "async" | "await" | "break" | "case" | "catch" | "class" | "const" | "continue"
        | "debugger" | "default" | "delete" | "do" | "else" | "export" | "extends" | "finally"
        | "for" | "from" | "function" | "get" | "if" | "import" | "in" | "instanceof" | "let"
        | "new" | "of" | "return" | "set" | "static" | "switch" | "target" | "throw" | "try"
        | "typeof" | "var" | "void" | "while" | "with" | "yield" | "abstract" | "declare"
        | "enum" | "implements" | "interface" | "keyof" | "namespace" | "private" | "protected"
        | "public" | "readonly" | "override" | "satisfies" | "type" | "is" | "infer"
        | "asserts" | "module" => Keyword,
        "true" | "false" | "null" | "undefined" => Constant,
        "+" | "-" | "*" | "/" | "%" | "**" | "=" | "==" | "===" | "!=" | "!==" | "<" | "<="
        | "<<" | "<<=" | ">" | ">=" | ">>" | ">>=" | ">>>" | ">>>=" | "~" | "^" | "^=" | "&"
        | "&=" | "|" | "|=" | "&&" | "||" | "??" | "&&=" | "||=" | "??=" | "!" | "=>" | "--"
        | "-=" | "++" | "+=" | "*=" | "/=" | "%=" | "**=" => Operator,
        "(" | ")" | "[" | "]" | "{" | "}" | "," | ";" | ":" | "." | "?" | "?."
        | "optional_chain" | "</" | "/>" | "@" => Punctuation,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::highlight::HighlightKind;

    fn point_to_byte_offset(source: &str, point: Point) -> usize {
        let mut line_start = 0usize;
        for _ in 0..point.line {
            let Some(newline) = source[line_start..].find('\n') else {
                return source.len();
            };
            line_start += newline + 1;
        }
        let column_bytes: usize = source[line_start..]
            .chars()
            .take(point.column as usize)
            .map(char::len_utf8)
            .sum();
        line_start + column_bytes
    }

    fn has_highlight(
        source: &str,
        document: &ParsedDocument,
        kind: HighlightKind,
        text: &str,
    ) -> bool {
        document.highlights.iter().any(|highlight| {
            highlight.kind == kind
                && &source[point_to_byte_offset(source, highlight.start)
                    ..point_to_byte_offset(source, highlight.end)]
                    == text
        })
    }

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
    fn incremental_highlight_cache_matches_fresh_parse_across_edits() {
        use crate::SourceEdit;
        use rc_core::TextBuffer;

        let source = "fn alpha() -> usize {\n    let value = \"中文\";\n    value.wrapping_add(1)\n}\n\nfn omega(x: u64) -> u64 {\n    x + 2\n}\n";
        let mut buffer = TextBuffer::from_str(source);
        let mut incremental = TreeSitterEngine::rust();
        incremental.parse(&buffer.to_string());

        let mut verify = |buffer: &TextBuffer, transaction: &rc_core::Transaction, count: usize| {
            let edit = SourceEdit::from_transaction(buffer, transaction).expect("single edit");
            let doc = incremental.apply_edit(&edit, &buffer.to_string());
            assert_eq!(incremental.incremental_reparses(), count);
            let mut fresh = TreeSitterEngine::rust();
            let expected = fresh.parse(&buffer.to_string());
            assert_eq!(doc.root_kind, expected.root_kind);
            assert_eq!(
                doc.highlights, expected.highlights,
                "cache diverged at edit {count}"
            );
        };

        let end = buffer.len_chars();
        let tx = buffer.insert(end, "\nfn added() -> usize { 42 }\n");
        verify(&buffer, &tx, 1);

        let tx = buffer.insert(0, "const PREFIX: &str = \"中文\";\n");
        verify(&buffer, &tx, 2);

        let prefix_chars = "const PREFIX: &str = \"中文\";\n".chars().count();
        let tx = buffer.delete(0..prefix_chars);
        verify(&buffer, &tx, 3);

        let alpha_start = buffer
            .rope()
            .byte_to_char(buffer.to_string().find("alpha").unwrap());
        let tx = buffer.replace_range(alpha_start..alpha_start + 5, "beta");
        verify(&buffer, &tx, 4);

        let current = buffer.to_string();
        let omega_start = buffer
            .rope()
            .byte_to_char(current.find("fn omega").unwrap());
        let added_start = buffer
            .rope()
            .byte_to_char(current.find("\nfn added").unwrap());
        let tx = buffer.delete(omega_start..added_start);
        verify(&buffer, &tx, 5);
        assert!(buffer.to_string().contains("fn beta"));
        assert!(buffer.to_string().contains("fn added"));
        assert!(!buffer.to_string().contains("fn omega"));
    }

    #[test]
    fn broken_code_reports_errors_but_never_panics() {
        let mut engine = TreeSitterEngine::rust();
        let doc = engine.parse("fn main( { let = ; }");
        assert!(doc.error_count > 0);
    }

    #[test]
    fn folding_ranges_cover_rust_items_blocks_comments_and_incremental_edits() {
        use crate::SourceEdit;
        use rc_core::TextBuffer;

        let source = "//! first\n//! second\n//! third\n\nfn outer() {\n    let values = [\n        1,\n        2,\n    ];\n    if true {\n        work();\n    }\n}\n\nstruct Demo {\n    first: i32,\n    second: i32,\n}\n\nimpl Demo {\n    fn method(&self) {\n        match 1 {\n            1 => {\n                println!(\"one\");\n            }\n            _ => {}\n        }\n    }\n}\n\n/* block\n   comment\n   body */\n";
        let mut engine = TreeSitterEngine::rust();
        engine.parse(source);
        let ranges = engine.folding_ranges();
        let fold = |start_line, end_line| SyntaxFoldRange {
            start_line,
            end_line,
        };
        assert!(
            ranges.contains(&fold(0, 2)),
            "line-comment fold: {ranges:?}"
        );
        assert!(ranges.contains(&fold(4, 12)), "function fold: {ranges:?}");
        assert!(ranges.contains(&fold(5, 8)), "array fold: {ranges:?}");
        assert!(ranges.contains(&fold(9, 11)), "block fold: {ranges:?}");
        assert!(ranges.contains(&fold(14, 17)), "struct fold: {ranges:?}");
        assert!(ranges.contains(&fold(19, 28)), "impl fold: {ranges:?}");
        assert!(ranges.contains(&fold(20, 27)), "method fold: {ranges:?}");
        assert!(ranges.contains(&fold(21, 26)), "match fold: {ranges:?}");
        assert!(ranges.contains(&fold(22, 24)), "arm block fold: {ranges:?}");
        assert!(ranges.contains(&fold(30, 32)), "comment fold: {ranges:?}");
        let starts: Vec<_> = ranges.iter().map(|range| range.start_line).collect();
        assert!(starts.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(ranges.len() <= MAX_SYNTAX_FOLD_RANGES);

        let mut buffer = TextBuffer::from_str(source);
        let insert_at = buffer.line_to_char(6);
        let transaction = buffer.insert(insert_at, "        // inserted\n");
        let edit = SourceEdit::from_transaction(&buffer, &transaction).expect("single edit");
        let _ = engine.apply_edit(&edit, &buffer.to_string());
        let edited = engine.folding_ranges();
        let outer = edited
            .iter()
            .find(|range| range.start_line == 4)
            .expect("outer function after incremental edit");
        assert_eq!(outer.end_line, 13, "incremental tree folding: {edited:?}");
        assert!(
            edited.contains(&fold(5, 9)),
            "shifted array fold: {edited:?}"
        );
        assert!(
            edited.contains(&fold(10, 12)),
            "shifted block fold: {edited:?}"
        );
    }
    #[test]
    fn javascript_highlights_functions_regex_templates_and_jsx() {
        let source = r#"function greet(name) {
    const pattern = /foo"bar/gi;
    const message = `Hello ${name}!`;
    return pattern.test(message);
}
const view = <button className="primary" onClick={() => greet("x")}>Hello</button>;
"#;
        let mut engine = TreeSitterEngine::javascript();
        let document = engine.parse(source);
        assert_eq!(document.root_kind, "program");
        assert!(!document.has_errors(), "unexpected JS errors");
        assert!(has_highlight(
            source,
            &document,
            HighlightKind::Function,
            "greet"
        ));
        assert!(has_highlight(
            source,
            &document,
            HighlightKind::Function,
            "test"
        ));
        assert!(has_highlight(
            source,
            &document,
            HighlightKind::Keyword,
            "function"
        ));
        assert!(has_highlight(
            source,
            &document,
            HighlightKind::Keyword,
            "return"
        ));
        assert!(has_highlight(
            source,
            &document,
            HighlightKind::Regex,
            "/foo\"bar/gi"
        ));
        assert!(has_highlight(
            source,
            &document,
            HighlightKind::String,
            "Hello "
        ));
        assert!(has_highlight(
            source,
            &document,
            HighlightKind::Variable,
            "name"
        ));
        assert!(has_highlight(
            source,
            &document,
            HighlightKind::Tag,
            "button"
        ));
        assert!(has_highlight(
            source,
            &document,
            HighlightKind::Tag,
            "className"
        ));
        assert!(has_highlight(
            source,
            &document,
            HighlightKind::Tag,
            "onClick"
        ));
        assert!(has_highlight(
            source,
            &document,
            HighlightKind::String,
            "\"primary\""
        ));
        assert!(engine
            .folding_ranges()
            .iter()
            .any(|range| range.start_line == 0 && range.end_line == 4));
    }

    #[test]
    fn typescript_highlights_types_keywords_and_tsx_tags() {
        let typescript = "interface User {\n  readonly id: number;\n  name?: string;\n}\ntype Maybe<T> = T | null;\nasync function load(user: User): Promise<User> {\n  return await fetchUser(user.id);\n}\n";
        let mut engine = TreeSitterEngine::typescript();
        let document = engine.parse(typescript);
        assert_eq!(document.root_kind, "program");
        assert!(!document.has_errors(), "unexpected TypeScript errors");
        for keyword in [
            "interface",
            "readonly",
            "type",
            "async",
            "function",
            "return",
            "await",
        ] {
            assert!(
                has_highlight(typescript, &document, HighlightKind::Keyword, keyword),
                "missing keyword {keyword}"
            );
        }
        for type_name in ["User", "number", "string", "Maybe", "Promise"] {
            assert!(
                has_highlight(typescript, &document, HighlightKind::Type, type_name),
                "missing type {type_name}"
            );
        }
        assert!(has_highlight(
            typescript,
            &document,
            HighlightKind::Function,
            "load"
        ));
        assert!(has_highlight(
            typescript,
            &document,
            HighlightKind::Function,
            "fetchUser"
        ));
        assert!(has_highlight(
            typescript,
            &document,
            HighlightKind::Constant,
            "null"
        ));
        assert!(engine
            .folding_ranges()
            .iter()
            .any(|range| range.start_line == 0 && range.end_line == 3));

        let tsx = "const View = () => <Panel title={value}><Icon size={2} /></Panel>;\n";
        let mut tsx_engine = TreeSitterEngine::tsx();
        let tsx_document = tsx_engine.parse(tsx);
        assert!(!tsx_document.has_errors(), "unexpected TSX errors");
        for tag in ["Panel", "Icon"] {
            assert!(has_highlight(tsx, &tsx_document, HighlightKind::Tag, tag));
        }
        for attribute in ["title", "size"] {
            assert!(has_highlight(
                tsx,
                &tsx_document,
                HighlightKind::Tag,
                attribute
            ));
        }
        assert!(has_highlight(
            tsx,
            &tsx_document,
            HighlightKind::Number,
            "2"
        ));
        assert!(has_highlight(
            tsx,
            &tsx_document,
            HighlightKind::Variable,
            "value"
        ));

        let mut plain_ts = TreeSitterEngine::typescript();
        assert!(plain_ts.parse(tsx).has_errors());
        let mut tsx_parser = TreeSitterEngine::tsx();
        assert!(!tsx_parser.parse(tsx).has_errors());
    }

    #[test]
    fn javascript_incremental_edit_updates_regex_and_multiline_folds() {
        use crate::SourceEdit;
        use rc_core::TextBuffer;
        let source = "const obj = {\n  key: /old/g,\n  items: [\n    1, 2\n  ],\n};\n";
        let mut buffer = TextBuffer::from_str(source);
        let mut engine = TreeSitterEngine::javascript();
        let initial = engine.parse(&buffer.to_string());
        assert!(!initial.has_errors(), "initial JS parse errors");
        let ranges = engine.folding_ranges();
        assert!(ranges
            .iter()
            .any(|range| (range.start_line, range.end_line) == (0, 5)));
        assert!(ranges
            .iter()
            .any(|range| (range.start_line, range.end_line) == (2, 4)));

        let start = source.find("/old/g").unwrap();
        let transaction = buffer.replace_range(start..start + "/old/g".len(), "/new\\/pattern/gi");
        let edit = SourceEdit::from_transaction(&buffer, &transaction).expect("single edit");
        let edited_source = buffer.to_string();
        let updated = engine.apply_edit(&edit, &edited_source);
        assert!(!updated.has_errors(), "updated JS parse errors");
        assert_eq!(engine.incremental_reparses(), 1);
        assert!(has_highlight(
            &edited_source,
            &updated,
            HighlightKind::Regex,
            "/new\\/pattern/gi"
        ));
        let ranges = engine.folding_ranges();
        assert!(ranges
            .iter()
            .any(|range| (range.start_line, range.end_line) == (0, 5)));
        assert!(ranges
            .iter()
            .any(|range| (range.start_line, range.end_line) == (2, 4)));

        let jsx = "const view = (\n  <Panel\n    title=\"x\"\n  >\n    <span>text</span>\n  </Panel>\n);\n";
        let mut jsx_engine = TreeSitterEngine::javascript();
        let parsed = jsx_engine.parse(jsx);
        assert!(!parsed.has_errors(), "multiline JSX parse errors");
        let ranges = jsx_engine.folding_ranges();
        assert!(
            ranges
                .iter()
                .any(|range| (range.start_line, range.end_line) == (1, 5)),
            "JSX fold missing: {ranges:?}"
        );
    }
}
