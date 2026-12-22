//! 编辑器视图模型：把「缓冲 + 高亮 + 主题 + 光标」变成带样式的行。
//!
//! 这里不依赖任何窗口系统，因此可以被 CLI、测试、GPUI 后端共用。

use std::cmp::Reverse;
use std::ops::Range;

use rc_core::{BufferSnapshot, Point, Selections};
use rc_syntax::{HighlightKind, ParsedDocument};

use crate::ansi;
use crate::style::StyledSpan;
use crate::theme::Theme;

/// 一行渲染结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    /// 行号（从 1 开始）。
    pub number: usize,
    /// 该行的样式片段（按顺序拼接即整行文本）。
    pub spans: Vec<StyledSpan>,
    /// 是否为光标所在行。
    pub is_cursor_line: bool,
}

impl Line {
    /// 该行的纯文本。
    pub fn text(&self) -> String {
        self.spans.iter().map(|s| s.text.as_str()).collect()
    }
}

/// 编辑器视图。
#[derive(Debug, Clone, Default)]
struct HighlightIndex {
    /// `single[line_offsets[line]..line_offsets[line + 1]]` holds indices into
    /// `document.highlights` for single-line spans starting on that line.
    line_offsets: Vec<usize>,
    single: Vec<usize>,
    /// Multi-line spans are rare (block comments, raw strings) and remain a
    /// compact side list scanned per visible line.
    multiline: Vec<usize>,
}

impl HighlightIndex {
    fn build(document: &ParsedDocument, line_count: usize) -> Self {
        let mut single = Vec::new();
        let mut multiline = Vec::new();
        for (index, highlight) in document.highlights.iter().enumerate() {
            if highlight.start.line == highlight.end.line {
                single.push(index);
            } else {
                multiline.push(index);
            }
        }
        // ParsedDocument guarantees highlights are sorted by start. Filtering
        // preserves that order, so counting by start line yields contiguous
        // per-line slices in `single` without re-sorting on every edit.
        let mut line_offsets = vec![0usize; line_count.saturating_add(1)];
        for &index in &single {
            let line = document.highlights[index].start.line as usize;
            if line < line_count {
                line_offsets[line + 1] += 1;
            }
        }
        for index in 1..line_offsets.len() {
            line_offsets[index] += line_offsets[index - 1];
        }
        Self {
            line_offsets,
            single,
            multiline,
        }
    }
}

#[derive(Debug, Clone)]
pub struct EditorView {
    snapshot: BufferSnapshot,
    document: ParsedDocument,
    highlight_index: HighlightIndex,
    theme: Theme,
    first_line: usize,
    visible_lines: usize,
    cursor: Point,
    selections: Selections,
    show_line_numbers: bool,
}

impl EditorView {
    /// 用缓冲快照与解析结果创建视图。
    pub fn new(snapshot: BufferSnapshot, document: ParsedDocument) -> Self {
        let line_count = snapshot.len_lines().max(1);
        let highlight_index = HighlightIndex::build(&document, line_count);
        Self {
            snapshot,
            document,
            highlight_index,
            theme: Theme::dark_default(),
            first_line: 0,
            visible_lines: line_count.min(100),
            cursor: Point::ZERO,
            selections: Selections::caret(0),
            show_line_numbers: true,
        }
    }

    /// 替换文档内容（编辑后调用，重新解析的高亮结果随之更新）。
    pub fn set_document(&mut self, snapshot: BufferSnapshot, document: ParsedDocument) {
        let line_count = snapshot.len_lines().max(1);
        self.highlight_index = HighlightIndex::build(&document, line_count);
        self.snapshot = snapshot;
        self.document = document;
        self.clamp_viewport();
    }

    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
    }

    pub fn theme(&self) -> &Theme {
        &self.theme
    }

    pub fn set_show_line_numbers(&mut self, show: bool) {
        self.show_line_numbers = show;
    }

    /// 总行数（空文档视为 1 行）。
    pub fn line_count(&self) -> usize {
        self.snapshot.len_lines().max(1)
    }

    /// 可见行范围 `[first, last)`。
    pub fn visible_range(&self) -> Range<usize> {
        self.first_line..(self.first_line + self.visible_lines.max(1)).min(self.line_count())
    }

    /// 滚动到指定行（作为视口顶部）。
    pub fn scroll_to(&mut self, line: usize) {
        let max_start = self.line_count().saturating_sub(1);
        self.first_line = line.min(max_start);
    }

    pub fn first_line(&self) -> usize {
        self.first_line
    }

    pub fn set_visible_lines(&mut self, count: usize) {
        self.visible_lines = count.max(1);
        self.clamp_viewport();
    }

    pub fn cursor(&self) -> Point {
        self.cursor
    }

    /// 移动光标；必要时滚动使其可见。
    pub fn set_cursor(&mut self, cursor: Point) {
        self.cursor = cursor;
        let line = cursor.line as usize;
        if line < self.first_line {
            self.first_line = line;
        } else if line >= self.first_line + self.visible_lines {
            self.first_line = line + 1 - self.visible_lines;
        }
        self.clamp_viewport();
    }

    pub fn selections(&self) -> &Selections {
        &self.selections
    }

    pub fn set_selections(&mut self, selections: Selections) {
        self.selections = selections;
    }

    /// 渲染可见行。
    pub fn render(&self) -> Vec<Line> {
        let range = self.visible_range();
        if self.snapshot.is_empty() {
            return vec![Line {
                number: 1,
                spans: vec![],
                is_cursor_line: true,
            }];
        }
        range.map(|line| self.render_line(line)).collect()
    }

    /// 渲染单行（含语法高亮）。
    pub fn render_line(&self, line: usize) -> Line {
        let text = self.snapshot.line_text(line);
        let total = text.chars().count();
        let line_no = line as u32;

        // 1) 只取本行起始的单行 token，再补充稀有的跨行 span。
        let mut intervals: Vec<(usize, usize, HighlightKind)> = Vec::new();
        if let (Some(&start_index), Some(&end_index)) = (
            self.highlight_index.line_offsets.get(line),
            self.highlight_index.line_offsets.get(line + 1),
        ) {
            for &index in &self.highlight_index.single[start_index..end_index] {
                let highlight = self.document.highlights[index];
                if highlight.start.line != line_no {
                    continue;
                }
                let start = (highlight.start.column as usize).min(total);
                let end = (highlight.end.column as usize).min(total);
                if end > start {
                    intervals.push((start, end, highlight.kind));
                }
            }
        }
        for &index in &self.highlight_index.multiline {
            let highlight = self.document.highlights[index];
            if highlight.end.line < line_no || highlight.start.line > line_no {
                continue;
            }
            let start = if highlight.start.line == line_no {
                (highlight.start.column as usize).min(total)
            } else {
                0
            };
            let end = if highlight.end.line == line_no {
                (highlight.end.column as usize).min(total)
            } else {
                total
            };
            if end > start {
                intervals.push((start, end, highlight.kind));
            }
        }
        intervals.sort_by_key(|i| (i.0, i.1));

        // 2) 按区间切分文本，填充默认样式
        let default_style = self.theme.default_style();
        let mut spans = Vec::new();
        let mut col = 0usize;
        for (start, end, kind) in intervals {
            if start > col {
                spans.push(StyledSpan::new(
                    take_chars(&text, col, start),
                    default_style,
                ));
            }
            let s = start.max(col);
            if end > s {
                spans.push(StyledSpan::new(
                    take_chars(&text, s, end),
                    self.theme.style(kind),
                ));
                col = end;
            }
        }
        if col < total {
            spans.push(StyledSpan::new(
                take_chars(&text, col, total),
                default_style,
            ));
        }

        Line {
            number: line + 1,
            spans,
            is_cursor_line: line_no == self.cursor.line,
        }
    }

    /// 返回覆盖指定字符位置的最具体语法高亮类别。
    ///
    /// 高亮区间采用闭开区间 `[start, end)`，因此位于字符串首引号或注释
    /// 首字符上的点也会命中对应类别。相同跨度时后声明的片段优先。
    pub fn highlight_kind_at(&self, point: Point) -> Option<HighlightKind> {
        let line = point.line as usize;
        if line >= self.line_count() {
            return None;
        }
        let mut best: Option<(u32, HighlightKind)> = None;
        let mut consider = |highlight: &rc_syntax::Highlight| {
            if highlight.start <= point && point < highlight.end {
                let width = highlight
                    .end
                    .line
                    .saturating_sub(highlight.start.line)
                    .saturating_mul(1_000_000)
                    .saturating_add(highlight.end.column.saturating_sub(highlight.start.column));
                if best.is_none_or(|(best_width, _)| width <= best_width) {
                    best = Some((width, highlight.kind));
                }
            }
        };

        let start = self
            .highlight_index
            .line_offsets
            .get(line)
            .copied()
            .unwrap_or(0);
        let end = self
            .highlight_index
            .line_offsets
            .get(line + 1)
            .copied()
            .unwrap_or(start);
        for &index in &self.highlight_index.single[start..end] {
            consider(&self.document.highlights[index]);
        }
        for &index in &self.highlight_index.multiline {
            let highlight = &self.document.highlights[index];
            if highlight.end.line < point.line || highlight.start.line > point.line {
                continue;
            }
            consider(highlight);
        }
        best.map(|(_, kind)| kind)
    }

    /// Resolve per-character highlight kinds for one line. Smaller spans win
    /// over wider containers; equal-width spans keep the later source order,
    /// matching `highlight_kind_at`.
    pub fn highlight_kinds_for_line(
        &self,
        line: usize,
        line_char_count: usize,
    ) -> Vec<Option<HighlightKind>> {
        let mut kinds = vec![None; line_char_count];
        if line >= self.line_count() || line_char_count == 0 {
            return kinds;
        }
        let line_no = line as u32;
        let mut intervals: Vec<(usize, usize, u32, HighlightKind)> = Vec::new();
        if let (Some(&start_index), Some(&end_index)) = (
            self.highlight_index.line_offsets.get(line),
            self.highlight_index.line_offsets.get(line + 1),
        ) {
            for &index in &self.highlight_index.single[start_index..end_index] {
                let highlight = self.document.highlights[index];
                if highlight.start.line != line_no {
                    continue;
                }
                let start = (highlight.start.column as usize).min(line_char_count);
                let end = (highlight.end.column as usize).min(line_char_count);
                if end > start {
                    let width = highlight.end.column.saturating_sub(highlight.start.column);
                    intervals.push((start, end, width, highlight.kind));
                }
            }
        }
        for &index in &self.highlight_index.multiline {
            let highlight = self.document.highlights[index];
            if highlight.end.line < line_no || highlight.start.line > line_no {
                continue;
            }
            let start = if highlight.start.line == line_no {
                (highlight.start.column as usize).min(line_char_count)
            } else {
                0
            };
            let end = if highlight.end.line == line_no {
                (highlight.end.column as usize).min(line_char_count)
            } else {
                line_char_count
            };
            if end > start {
                let width = highlight
                    .end
                    .line
                    .saturating_sub(highlight.start.line)
                    .saturating_mul(1_000_000)
                    .saturating_add(highlight.end.column.saturating_sub(highlight.start.column));
                intervals.push((start, end, width, highlight.kind));
            }
        }
        intervals.sort_by_key(|&(_, _, width, _)| Reverse(width));
        for (start, end, _, kind) in intervals {
            for slot in &mut kinds[start..end] {
                *slot = Some(kind);
            }
        }
        kinds
    }

    /// 语法统计（节点数, 错误数）。
    pub fn document_stats(&self) -> (usize, usize) {
        (self.document.node_count, self.document.error_count)
    }

    /// 渲染为 ANSI 彩色文本（终端 / 日志用）。
    pub fn render_ansi(&self) -> String {
        ansi::render_lines(&self.render(), &self.theme, self.show_line_numbers)
    }

    fn clamp_viewport(&mut self) {
        let max_start = self.line_count().saturating_sub(1);
        if self.first_line > max_start {
            self.first_line = max_start;
        }
    }
}

/// 取 `[start, end)` 字符区间的文本。
fn take_chars(text: &str, start: usize, end: usize) -> String {
    text.chars()
        .skip(start)
        .take(end.saturating_sub(start))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::TextBuffer;
    use rc_syntax::{Highlight, HighlightKind, PlainEngine, SyntaxEngine};

    fn doc(source: &str) -> (BufferSnapshot, ParsedDocument) {
        let mut engine = PlainEngine::rust();
        (
            TextBuffer::from_str(source).snapshot(),
            engine.parse(source),
        )
    }

    #[test]
    fn renders_lines_with_default_style() {
        let (snap, parsed) = doc("hello\nworld");
        let view = EditorView::new(snap, parsed);
        let lines = view.render();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text(), "hello");
        assert_eq!(lines[1].text(), "world");
        assert_eq!(lines[0].number, 1);
    }

    #[test]
    fn highlights_are_split_into_spans() {
        let (snap, parsed) = doc("fn main() {}");
        let view = EditorView::new(snap, parsed);
        let line = view.render_line(0);
        assert!(line.spans.iter().any(|s| s.text == "fn"));
        assert!(line
            .spans
            .iter()
            .any(|s| s.style.fg != view.theme().default_style().fg));
    }

    #[test]
    fn multi_line_highlight_is_clipped_per_line() {
        let source = "/* a\nb */";
        let parsed = ParsedDocument {
            highlights: vec![Highlight {
                start: Point::new(0, 0),
                end: Point::new(1, 4),
                kind: HighlightKind::Comment,
            }],
            ..Default::default()
        };
        let snap = TextBuffer::from_str(source).snapshot();
        let view = EditorView::new(snap, parsed);

        let first = view.render_line(0);
        let second = view.render_line(1);
        assert_eq!(first.spans[0].text, "/* a");
        assert_eq!(second.spans[0].text, "b */");
        assert_eq!(first.spans[0].style, second.spans[0].style);
    }

    #[test]
    fn highlight_index_partitions_single_line_spans_and_keeps_multiline_side_list() {
        let source = "aaaa\nbbbb\ncccc";
        let parsed = ParsedDocument {
            highlights: vec![
                Highlight {
                    start: Point::new(0, 0),
                    end: Point::new(0, 1),
                    kind: HighlightKind::Keyword,
                },
                Highlight {
                    start: Point::new(0, 2),
                    end: Point::new(1, 2),
                    kind: HighlightKind::Comment,
                },
                Highlight {
                    start: Point::new(1, 0),
                    end: Point::new(1, 2),
                    kind: HighlightKind::String,
                },
                Highlight {
                    start: Point::new(2, 0),
                    end: Point::new(2, 4),
                    kind: HighlightKind::Function,
                },
            ],
            ..Default::default()
        };
        let snap = TextBuffer::from_str(source).snapshot();
        let mut view = EditorView::new(snap, parsed);
        assert_eq!(view.highlight_index.single, vec![0, 2, 3]);
        assert_eq!(view.highlight_index.multiline, vec![1]);
        assert_eq!(view.highlight_index.line_offsets, vec![0, 1, 2, 3]);
        assert_eq!(view.render_line(2).spans[0].text, "cccc");

        let replacement = ParsedDocument {
            highlights: vec![Highlight {
                start: Point::new(1, 1),
                end: Point::new(1, 3),
                kind: HighlightKind::Number,
            }],
            ..Default::default()
        };
        view.set_document(TextBuffer::from_str("x\n1234").snapshot(), replacement);
        assert_eq!(view.highlight_index.single, vec![0]);
        assert_eq!(view.highlight_index.multiline, Vec::<usize>::new());
        assert_eq!(view.highlight_index.line_offsets, vec![0, 0, 1]);
        assert!(view
            .render_line(1)
            .spans
            .iter()
            .any(|span| span.text == "23"));
    }

    #[test]
    fn cursor_scrolls_into_view() {
        let (snap, parsed) = doc((0..100)
            .map(|i| format!("line {i}\n"))
            .collect::<String>()
            .as_str());
        let mut view = EditorView::new(snap, parsed);
        view.set_visible_lines(10);
        assert_eq!(view.first_line(), 0);

        view.set_cursor(Point::new(50, 0));
        assert!(view.visible_range().contains(&50));

        view.set_cursor(Point::new(3, 0));
        assert!(view.visible_range().contains(&3));
    }

    #[test]
    fn empty_buffer_renders_single_empty_line() {
        let (snap, parsed) = doc("");
        let view = EditorView::new(snap, parsed);
        let lines = view.render();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text(), "");
    }

    #[test]
    fn ansi_output_contains_reset_codes() {
        let (snap, parsed) = doc("fn main() {}");
        let view = EditorView::new(snap, parsed);
        let out = view.render_ansi();
        assert!(out.contains("\x1b[0m"));
        assert!(out.contains("fn"));
    }
    #[test]
    fn highlight_kinds_for_line_track_strings_comments_and_plain_code() {
        let source = "fn main() { let s = \"(\"; // (\n}\n";
        let (snap, parsed) = doc(source);
        let view = EditorView::new(snap, parsed);
        let line = source.lines().next().unwrap();
        let kinds = view.highlight_kinds_for_line(0, line.chars().count());
        let string_quote = line.find("\"(").unwrap();
        let string_paren = string_quote + 1;
        let comment_paren = line.rfind('(').unwrap();
        let code_paren = line.find('(').unwrap();
        assert_eq!(kinds[string_quote], Some(HighlightKind::String));
        assert_eq!(kinds[string_paren], Some(HighlightKind::String));
        assert_eq!(kinds[comment_paren], Some(HighlightKind::Comment));
        assert_eq!(kinds[code_paren], None);

        let multiline = "/* (\n still ( */\nlet s = \"(\"; // (\n";
        let (snap, parsed) = doc(multiline);
        let view = EditorView::new(snap, parsed);
        for (line, text) in multiline.lines().enumerate() {
            let kinds = view.highlight_kinds_for_line(line, text.chars().count());
            for (column, kind) in kinds.iter().enumerate() {
                assert_eq!(
                    *kind,
                    view.highlight_kind_at(Point::new(line as u32, column as u32)),
                    "line {line} column {column}"
                );
            }
        }
    }

    #[test]
    fn highlight_kind_at_identifies_strings_comments_and_plain_code() {
        let source = "fn main() { let s = \"(\"; // (\n}\n";
        let (snap, parsed) = doc(source);
        let view = EditorView::new(snap, parsed);
        let line = &source.lines().next().unwrap();
        let string_quote = line.find("\"(").unwrap() as u32;
        let string_paren = string_quote + 1;
        let comment_paren = line.rfind('(').unwrap() as u32;
        let code_paren = line.find('(').unwrap() as u32;
        assert_eq!(
            view.highlight_kind_at(Point::new(0, string_quote)),
            Some(HighlightKind::String)
        );
        assert_eq!(
            view.highlight_kind_at(Point::new(0, string_paren)),
            Some(HighlightKind::String)
        );
        assert_eq!(
            view.highlight_kind_at(Point::new(0, comment_paren)),
            Some(HighlightKind::Comment)
        );
        assert_eq!(view.highlight_kind_at(Point::new(0, code_paren)), None);
    }
}
