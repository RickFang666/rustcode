//! Pure planners for line indentation, movement and duplication.
//!
//! The planner works on immutable text plus selection offsets and returns one
//! `rc-core::Transaction` plus post-edit selections. Keeping the calculation
//! outside `EditorApp` makes multi-cursor conflict rules, newline preservation
//! and selection tracking directly unit-testable.

use std::collections::BTreeMap;

use rc_core::{Edit, Point, TextBuffer, Transaction};

#[derive(Debug, Clone)]
pub(super) struct IndentConfig {
    pub tab_size: usize,
    pub tab_stop: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LineOp {
    Indent,
    Outdent,
    MoveUp,
    MoveDown,
    CopyUp,
    CopyDown,
}

/// One normalized selection in priority order. `start`/`end` are character
/// offsets, `reverse` preserves the primary selection's active end, and
/// `primary` marks the selection restored to `DocumentState::{anchor,cursor}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct LineSelection {
    pub start: usize,
    pub end: usize,
    pub reverse: bool,
    pub primary: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PlannedSelection {
    pub start: Point,
    pub end: Point,
    pub reverse: bool,
    pub primary: bool,
}

#[derive(Debug, Clone)]
pub(super) struct LineOpPlan {
    pub transaction: Transaction,
    pub selections: Vec<PlannedSelection>,
    pub changed: bool,
}

impl LineOpPlan {
    fn noop(buffer: &TextBuffer, selections: &[LineSelection]) -> Self {
        let selections = selections
            .iter()
            .map(|selection| PlannedSelection {
                start: buffer.char_to_point(selection.start),
                end: buffer.char_to_point(selection.end),
                reverse: selection.reverse,
                primary: selection.primary,
            })
            .collect();
        Self {
            transaction: Transaction::new(),
            selections,
            changed: false,
        }
    }
}

pub(super) fn plan_line_op(
    buffer: &TextBuffer,
    selections: &[LineSelection],
    op: LineOp,
    indent: &IndentConfig,
) -> LineOpPlan {
    match op {
        LineOp::Indent => plan_indent(buffer, selections, indent, false),
        LineOp::Outdent => plan_indent(buffer, selections, indent, true),
        LineOp::MoveUp | LineOp::MoveDown | LineOp::CopyUp | LineOp::CopyDown => {
            plan_move_or_copy(buffer, selections, op)
        }
    }
}

fn logical_line_info(buffer: &TextBuffer) -> (usize, bool) {
    let len = buffer.len_chars();
    let raw_lines = buffer.len_lines().max(1);
    let trailing_newline = len > 0 && buffer.rope().get_char(len - 1) == Some('\n');
    let logical_count = if trailing_newline && raw_lines > 1 {
        raw_lines - 1
    } else {
        raw_lines
    }
    .max(1);
    (logical_count, trailing_newline)
}

fn selection_line_span(
    buffer: &TextBuffer,
    selection: LineSelection,
    logical_count: usize,
) -> (usize, usize) {
    let start_point = buffer.char_to_point(selection.start);
    let end_point = buffer.char_to_point(selection.end);
    let start_line = (start_point.line as usize).min(logical_count - 1);
    let mut end_line = (end_point.line as usize).min(logical_count - 1);
    if selection.end > selection.start
        && end_point.column == 0
        && end_point.line > start_point.line
        && end_line > start_line
    {
        end_line -= 1;
    }
    (start_line, end_line)
}

fn clamp_point(buffer: &TextBuffer, point: Point) -> Point {
    let last_line = buffer.len_lines().saturating_sub(1) as u32;
    let line = point.line.min(last_line);
    let max_column = buffer.line_text(line as usize).chars().count() as u32;
    Point::new(line, point.column.min(max_column))
}

fn plan_indent(
    buffer: &TextBuffer,
    selections: &[LineSelection],
    config: &IndentConfig,
    outdent: bool,
) -> LineOpPlan {
    if selections.is_empty() {
        return LineOpPlan::noop(buffer, selections);
    }
    let (logical_count, _) = logical_line_info(buffer);
    let tab_size = config.tab_size.clamp(1, 16);

    // Multiple cursors on one line share a single edit. Process selections in
    // priority order and allow an empty line to be indented when any selection
    // covering it is non-empty (for example a full-line selection of an empty
    // line).
    let mut line_allows_empty: BTreeMap<usize, bool> = BTreeMap::new();
    for &selection in selections {
        let (start_line, end_line) = selection_line_span(buffer, selection, logical_count);
        let has_selection = selection.end > selection.start;
        for line in start_line..=end_line {
            let allow_empty = has_selection || !buffer.line_text(line).is_empty();
            line_allows_empty
                .entry(line)
                .and_modify(|allowed| *allowed |= allow_empty)
                .or_insert(allow_empty);
        }
    }

    let tab_stop = config.tab_stop.as_str();
    let mut edits = Vec::new();
    let mut deltas: BTreeMap<usize, isize> = BTreeMap::new();
    for (&line, &allow_empty) in &line_allows_empty {
        let text = buffer.line_text(line);
        let line_start = buffer.line_to_char(line);
        if outdent {
            let remove = if text.starts_with('\t') {
                1
            } else {
                text.chars()
                    .take(tab_size)
                    .take_while(|ch| *ch == ' ')
                    .count()
            };
            if remove > 0 {
                let old: String = text.chars().take(remove).collect();
                edits.push(Edit::delete(line_start, line_start + remove, old));
                deltas.insert(line, -(remove as isize));
            }
        } else if allow_empty {
            let inserted = tab_stop.chars().count() as isize;
            edits.push(Edit::insert(line_start, tab_stop));
            deltas.insert(line, inserted);
        }
    }
    if edits.is_empty() {
        return LineOpPlan::noop(buffer, selections);
    }

    let transaction = Transaction::from_edits(edits);
    let mut post = buffer.clone();
    post.apply(&transaction);

    let planned = selections
        .iter()
        .map(|selection| {
            let collapsed = selection.start == selection.end;
            let map_point = |offset: usize| {
                let raw = buffer.char_to_point(offset);
                let delta = deltas.get(&(raw.line as usize)).copied().unwrap_or(0);
                let column = if !collapsed && raw.column == 0 {
                    0
                } else {
                    (raw.column as isize + delta).max(0) as u32
                };
                clamp_point(&post, Point::new(raw.line, column))
            };
            let start = map_point(selection.start);
            let end = map_point(selection.end);
            let (start, end) = if start <= end {
                (start, end)
            } else {
                (end, start)
            };
            PlannedSelection {
                start,
                end,
                reverse: selection.reverse,
                primary: selection.primary,
            }
        })
        .collect();
    LineOpPlan {
        transaction,
        selections: planned,
        changed: true,
    }
}

#[derive(Debug, Clone)]
struct Candidate {
    edit: Option<Edit>,
    /// Range reserved for priority/conflict checks in original coordinates.
    conflict_range: Option<(usize, usize)>,
    /// True when this candidate moves its selection by one line even if the
    /// text itself is unchanged (for example swapping two identical empty lines).
    moves: bool,
    dropped: bool,
}

fn build_join(
    lines: &[String],
    first_line: usize,
    logical_count: usize,
    trailing_newline: bool,
    newline: &str,
) -> String {
    let mut text = String::new();
    for (offset, line) in lines.iter().enumerate() {
        text.push_str(line);
        let logical_line = first_line + offset;
        if logical_line + 1 < logical_count || trailing_newline {
            text.push_str(newline);
        }
    }
    text
}

fn build_candidate(
    buffer: &TextBuffer,
    lines: &[String],
    logical_count: usize,
    trailing_newline: bool,
    newline: &str,
    selection: LineSelection,
    op: LineOp,
) -> Candidate {
    let (start_line, end_line) = selection_line_span(buffer, selection, logical_count);
    let mut conflict_range = None;
    let (edit, moves) = match op {
        LineOp::MoveUp => {
            if start_line == 0 {
                (None, false)
            } else {
                let first = start_line - 1;
                let mut block = lines[start_line..=end_line].to_vec();
                block.push(lines[first].clone());
                let region_start = buffer.line_to_char(first);
                let region_end = buffer.line_to_char(end_line + 1);
                conflict_range = Some((region_start, region_end));
                let old = buffer.text_range(region_start..region_end);
                let text = build_join(&block, first, logical_count, trailing_newline, newline);
                if old == text {
                    (None, true)
                } else {
                    (
                        Some(Edit::replace(region_start, region_end, old, text)),
                        true,
                    )
                }
            }
        }
        LineOp::MoveDown => {
            if end_line + 1 >= logical_count {
                (None, false)
            } else {
                let first = start_line;
                let mut block = vec![lines[end_line + 1].clone()];
                block.extend_from_slice(&lines[start_line..=end_line]);
                let region_start = buffer.line_to_char(start_line);
                let region_end = buffer.line_to_char(end_line + 2);
                conflict_range = Some((region_start, region_end));
                let old = buffer.text_range(region_start..region_end);
                let text = build_join(&block, first, logical_count, trailing_newline, newline);
                if old == text {
                    (None, true)
                } else {
                    (
                        Some(Edit::replace(region_start, region_end, old, text)),
                        true,
                    )
                }
            }
        }
        LineOp::CopyUp => {
            let block = lines[start_line..=end_line].join(newline);
            let at = buffer.line_to_char(end_line) + lines[end_line].chars().count();
            conflict_range = Some((at, at));
            (Some(Edit::insert(at, format!("{newline}{block}"))), false)
        }
        LineOp::CopyDown => {
            let block = lines[start_line..=end_line].join(newline);
            let at = buffer.line_to_char(start_line);
            conflict_range = Some((at, at));
            (Some(Edit::insert(at, format!("{block}{newline}"))), false)
        }
        LineOp::Indent | LineOp::Outdent => (None, false),
    };
    Candidate {
        edit,
        conflict_range,
        moves,
        dropped: false,
    }
}

fn edits_conflict(left: &(usize, usize), right: &(usize, usize)) -> bool {
    let (ls, le) = *left;
    let (rs, re) = *right;
    let left_insert = ls == le;
    let right_insert = rs == re;
    match (left_insert, right_insert) {
        (true, true) => ls == rs,
        (true, false) => rs <= ls && ls <= re,
        (false, true) => ls <= rs && rs <= le,
        (false, false) => ls < re && rs < le,
    }
}

fn map_copy_offset(
    offset: usize,
    edits: &[(usize, Edit)],
    skip_owner: Option<usize>,
    right_affinity: bool,
) -> usize {
    let mut mapped = offset as isize;
    for (owner, edit) in edits {
        if Some(*owner) == skip_owner {
            continue;
        }
        let delta = edit.new_text.chars().count() as isize;
        let applies = if right_affinity {
            edit.start <= offset
        } else {
            edit.start < offset
        };
        if applies {
            mapped += delta;
        }
    }
    mapped.max(0) as usize
}

fn plan_move_or_copy(buffer: &TextBuffer, selections: &[LineSelection], op: LineOp) -> LineOpPlan {
    if selections.is_empty() {
        return LineOpPlan::noop(buffer, selections);
    }
    let (logical_count, trailing_newline) = logical_line_info(buffer);
    let newline = buffer.newline();
    let lines: Vec<String> = (0..logical_count)
        .map(|line| buffer.line_text(line))
        .collect();
    let mut candidates: Vec<Candidate> = selections
        .iter()
        .map(|&selection| {
            build_candidate(
                buffer,
                &lines,
                logical_count,
                trailing_newline,
                newline,
                selection,
                op,
            )
        })
        .collect();

    // Accept edits in selection priority order (primary first). A conflicting
    // lower-priority candidate is dropped as a whole, matching VS Code's
    // line-operation conflict behavior rather than applying partial updates.
    let mut accepted: Vec<(usize, Edit)> = Vec::new();
    let mut accepted_ranges: Vec<(usize, usize)> = Vec::new();
    for (owner, candidate) in candidates.iter_mut().enumerate() {
        let Some(range) = candidate.conflict_range else {
            continue;
        };
        if accepted_ranges
            .iter()
            .any(|other| edits_conflict(&range, other))
        {
            candidate.dropped = true;
        } else {
            accepted_ranges.push(range);
            if let Some(edit) = candidate.edit.as_ref() {
                accepted.push((owner, edit.clone()));
            }
        }
    }
    let any_selection_move = candidates
        .iter()
        .any(|candidate| candidate.moves && !candidate.dropped);
    if accepted.is_empty() && !any_selection_move {
        return LineOpPlan::noop(buffer, selections);
    }
    accepted.sort_by_key(|(_, edit)| (edit.start, edit.end));
    let sorted_edits: Vec<Edit> = accepted.iter().map(|(_, edit)| edit.clone()).collect();
    let transaction = Transaction::from_edits(sorted_edits);
    let mut post = buffer.clone();
    if !transaction.is_empty() {
        post.apply(&transaction);
    }

    let is_copy = matches!(op, LineOp::CopyUp | LineOp::CopyDown);
    let copy_edits: Vec<(usize, Edit)> = accepted
        .iter()
        .map(|(owner, edit)| (*owner, edit.clone()))
        .collect();

    let mut planned = Vec::new();
    for (owner, selection) in selections.iter().enumerate() {
        if candidates[owner].dropped {
            continue;
        }
        let (start, end) = if is_copy {
            let right_affinity = op == LineOp::CopyDown;
            let skip_owner = (op == LineOp::CopyUp).then_some(owner);
            let mapped_start =
                map_copy_offset(selection.start, &copy_edits, skip_owner, right_affinity);
            let mapped_end =
                map_copy_offset(selection.end, &copy_edits, skip_owner, right_affinity);
            (
                post.char_to_point(mapped_start),
                post.char_to_point(mapped_end),
            )
        } else if candidates[owner].moves {
            let delta = if op == LineOp::MoveUp { -1i32 } else { 1i32 };
            let shift = |point: Point| {
                let line = (point.line as i32 + delta)
                    .clamp(0, post.len_lines().saturating_sub(1) as i32)
                    as u32;
                clamp_point(&post, Point::new(line, point.column))
            };
            (
                shift(buffer.char_to_point(selection.start)),
                shift(buffer.char_to_point(selection.end)),
            )
        } else {
            (
                clamp_point(&post, buffer.char_to_point(selection.start)),
                clamp_point(&post, buffer.char_to_point(selection.end)),
            )
        };
        let (start, end) = if start <= end {
            (start, end)
        } else {
            (end, start)
        };
        planned.push(PlannedSelection {
            start,
            end,
            reverse: selection.reverse,
            primary: selection.primary,
        });
    }
    if planned.is_empty() {
        return LineOpPlan::noop(buffer, selections);
    }
    LineOpPlan {
        transaction,
        selections: planned,
        changed: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(tab_size: usize, insert_spaces: bool) -> IndentConfig {
        IndentConfig {
            tab_size,
            tab_stop: if insert_spaces {
                " ".repeat(tab_size)
            } else {
                "\t".into()
            },
        }
    }

    fn selection(start: usize, end: usize, primary: bool) -> LineSelection {
        LineSelection {
            start,
            end,
            reverse: false,
            primary,
        }
    }

    fn points(plan: &LineOpPlan) -> Vec<(Point, Point, bool)> {
        plan.selections
            .iter()
            .map(|selection| (selection.start, selection.end, selection.primary))
            .collect()
    }

    #[test]
    fn multi_cursor_indent_deduplicates_shared_lines_and_moves_carets() {
        let buffer = TextBuffer::from_str("a\nb\nc\n");
        let selections = vec![
            selection(0, 0, true),
            selection(5, 5, false),
            selection(3, 3, false),
        ];
        let plan = plan_line_op(&buffer, &selections, LineOp::Indent, &config(2, true));
        assert_eq!(plan.transaction.edits.len(), 3);
        let mut post = buffer.clone();
        post.apply(&plan.transaction);
        assert_eq!(post.to_string(), "  a\n  b\n  c\n");
        assert_eq!(
            points(&plan),
            vec![
                (Point::new(0, 2), Point::new(0, 2), true),
                (Point::new(2, 3), Point::new(2, 3), false),
                (Point::new(1, 3), Point::new(1, 3), false),
            ]
        );
    }

    #[test]
    fn outdent_handles_tabs_spaces_and_shifted_selection_endpoints() {
        let buffer = TextBuffer::from_str("\tfoo\n    bar\n  baz\n");
        let selections = vec![
            selection(0, 0, true),
            selection(
                buffer.line_to_char(1) + 2,
                buffer.line_to_char(1) + 6,
                false,
            ),
            selection(buffer.line_to_char(2), buffer.line_to_char(2) + 2, false),
        ];
        let plan = plan_line_op(&buffer, &selections, LineOp::Outdent, &config(4, true));
        let mut post = buffer.clone();
        post.apply(&plan.transaction);
        assert_eq!(post.to_string(), "foo\nbar\nbaz\n");
        assert_eq!(plan.selections[0].start, Point::new(0, 0));
        assert_eq!(plan.selections[1].start, Point::new(1, 0));
        assert_eq!(plan.selections[1].end, Point::new(1, 2));
        assert_eq!(plan.selections[2].start, Point::new(2, 0));
        assert_eq!(plan.selections[2].end, Point::new(2, 0));
    }

    #[test]
    fn move_multiple_disjoint_lines_in_one_transaction() {
        let buffer = TextBuffer::from_str("a\nb\nc\nd\ne\n");
        let selections = vec![selection(2, 2, true), selection(6, 6, false)];
        let plan = plan_line_op(&buffer, &selections, LineOp::MoveUp, &config(4, true));
        assert_eq!(plan.transaction.edits.len(), 2);
        let mut post = buffer.clone();
        post.apply(&plan.transaction);
        assert_eq!(post.to_string(), "b\na\nd\nc\ne\n");
        assert_eq!(
            points(&plan),
            vec![
                (Point::new(0, 0), Point::new(0, 0), true),
                (Point::new(2, 0), Point::new(2, 0), false),
            ]
        );
    }

    #[test]
    fn move_conflict_drops_lower_priority_candidate_completely() {
        let buffer = TextBuffer::from_str("a\nb\nc\n");
        // Primary is line 3 moving up into line 2; the secondary line 2 move
        // overlaps the same region and is dropped instead of partially applied.
        let selections = vec![selection(4, 4, true), selection(2, 2, false)];
        let plan = plan_line_op(&buffer, &selections, LineOp::MoveUp, &config(4, true));
        let mut post = buffer.clone();
        post.apply(&plan.transaction);
        assert_eq!(post.to_string(), "a\nc\nb\n");
        assert_eq!(plan.selections.len(), 1);
        assert_eq!(plan.selections[0].start, Point::new(1, 0));
        assert!(plan.selections[0].primary);
    }

    #[test]
    fn copy_down_moves_each_cursor_to_its_lower_copy_atomically() {
        let buffer = TextBuffer::from_str("a\nb\nc\nd\n");
        let selections = vec![selection(0, 0, true), selection(4, 4, false)];
        let plan = plan_line_op(&buffer, &selections, LineOp::CopyDown, &config(4, true));
        assert_eq!(plan.transaction.edits.len(), 2);
        let mut post = buffer.clone();
        post.apply(&plan.transaction);
        assert_eq!(post.to_string(), "a\na\nb\nc\nc\nd\n");
        assert_eq!(
            points(&plan),
            vec![
                (Point::new(1, 0), Point::new(1, 0), true),
                (Point::new(4, 0), Point::new(4, 0), false),
            ]
        );
    }

    #[test]
    fn multiline_copy_down_tracks_full_line_selection_boundary() {
        let buffer = TextBuffer::from_str("a\nb\nc\nd\n");
        let selections = vec![selection(0, 4, true)];
        let plan = plan_line_op(&buffer, &selections, LineOp::CopyDown, &config(4, true));
        let mut post = buffer.clone();
        post.apply(&plan.transaction);
        assert_eq!(post.to_string(), "a\nb\na\nb\nc\nd\n");
        assert_eq!(
            points(&plan),
            vec![(Point::new(2, 0), Point::new(4, 0), true)]
        );
    }

    #[test]
    fn copy_up_keeps_selection_on_upper_copy_and_handles_crlf() {
        let buffer = TextBuffer::from_str("a\r\nb\r\nc\r\n");
        let selections = vec![selection(3, 3, true)];
        let plan = plan_line_op(&buffer, &selections, LineOp::CopyUp, &config(4, true));
        let mut post = buffer.clone();
        post.apply(&plan.transaction);
        assert_eq!(post.to_string(), "a\r\nb\r\nb\r\nc\r\n");
        assert_eq!(
            points(&plan),
            vec![(Point::new(1, 0), Point::new(1, 0), true)]
        );
    }

    #[test]
    fn moving_over_identical_empty_line_tracks_selection_without_text_edit() {
        let buffer = TextBuffer::from_str("a\n\n\n");
        let selections = vec![selection(3, 3, true)];
        let plan = plan_line_op(&buffer, &selections, LineOp::MoveUp, &config(4, true));
        assert!(plan.changed);
        assert!(plan.transaction.is_empty());
        assert_eq!(
            points(&plan),
            vec![(Point::new(1, 0), Point::new(1, 0), true)]
        );
    }

    #[test]
    fn boundary_moves_are_noops_and_do_not_create_transactions() {
        let buffer = TextBuffer::from_str("a\nb\n");
        let selections = vec![selection(0, 0, true)];
        let up = plan_line_op(&buffer, &selections, LineOp::MoveUp, &config(4, true));
        assert!(!up.changed);
        assert!(up.transaction.is_empty());
        let last = vec![selection(3, 3, true)];
        let down = plan_line_op(&buffer, &last, LineOp::MoveDown, &config(4, true));
        assert!(!down.changed);
        assert!(down.transaction.is_empty());
    }
}
