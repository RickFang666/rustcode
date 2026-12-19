//! 多选区批量编辑。
//!
//! 所有选区一次构造为一个 Transaction，因此多光标输入/删除只需要一次撤销；
//! 返回的新光标位置基于编辑后的坐标系，已计入前面编辑造成的长度变化。

use crate::{Edit, TextBuffer, Transaction};

/// 一个字符偏移选区；start == end 表示光标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectionRange {
    pub start: usize,
    pub end: usize,
}

impl SelectionRange {
    pub fn caret(offset: usize) -> Self {
        Self {
            start: offset,
            end: offset,
        }
    }

    pub fn new(start: usize, end: usize) -> Self {
        Self {
            start: start.min(end),
            end: start.max(end),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.start == self.end
    }
}

/// 批量编辑结果：可撤销事务与编辑后的光标偏移（与输入选区升序对应）。
#[derive(Debug, Clone)]
pub struct MultiEditResult {
    pub transaction: Transaction,
    /// 每个编辑后的光标均位于插入文本末尾。
    pub cursors: Vec<usize>,
}

/// 规范化选区：裁剪到文档范围、去重、合并重叠区间。
pub fn normalize_selections(
    selections: &[SelectionRange],
    buffer_len: usize,
) -> Vec<SelectionRange> {
    let mut ranges: Vec<SelectionRange> = selections
        .iter()
        .map(|selection| {
            SelectionRange::new(
                selection.start.min(buffer_len),
                selection.end.min(buffer_len),
            )
        })
        .collect();
    ranges.sort_by_key(|range| (range.start, range.end));

    let mut normalized: Vec<SelectionRange> = Vec::with_capacity(ranges.len());
    for range in ranges {
        if let Some(last) = normalized.last_mut() {
            if range.start == last.start && range.end == last.end {
                continue;
            }
            if range.start < last.end {
                last.end = last.end.max(range.end);
                continue;
            }
        }
        normalized.push(range);
    }
    normalized
}

/// 用同一段文本替换每个选区（空选区即插入），返回单个事务与编辑后光标。
pub fn replace_selections(
    buffer: &mut TextBuffer,
    selections: &[SelectionRange],
    replacement: &str,
) -> MultiEditResult {
    let normalized = normalize_selections(selections, buffer.len_chars());
    let inserted_len = replacement.chars().count();
    let mut edits = Vec::with_capacity(normalized.len());
    let mut cursors = Vec::with_capacity(normalized.len());
    let mut shift = 0isize;

    for selection in &normalized {
        let old = buffer.text_range(selection.start..selection.end);
        let old_len = old.chars().count();
        let new_start = (selection.start as isize + shift) as usize;
        cursors.push(new_start + inserted_len);
        shift += inserted_len as isize - old_len as isize;
        edits.push(Edit::replace(
            selection.start,
            selection.end,
            old,
            replacement,
        ));
    }

    let transaction = Transaction::from_edits(edits);
    buffer.apply(&transaction);
    MultiEditResult {
        transaction,
        cursors,
    }
}

/// 每个光标/选区删除前一个字符（有选区时删除选区）。
pub fn delete_backward(buffer: &mut TextBuffer, selections: &[SelectionRange]) -> MultiEditResult {
    let normalized = normalize_selections(selections, buffer.len_chars());
    let mut edits = Vec::new();
    let mut targets = Vec::new();
    for selection in &normalized {
        if selection.start < selection.end {
            targets.push(selection.start);
            edits.push(Edit::delete(
                selection.start,
                selection.end,
                buffer.text_range(selection.start..selection.end),
            ));
        } else if selection.start > 0 {
            targets.push(selection.start - 1);
            edits.push(Edit::delete(
                selection.start - 1,
                selection.start,
                buffer.text_range(selection.start - 1..selection.start),
            ));
        }
    }
    apply_delete_edits(buffer, edits, targets)
}

/// 每个光标/选区删除后一个字符（有选区时删除选区）。
pub fn delete_forward(buffer: &mut TextBuffer, selections: &[SelectionRange]) -> MultiEditResult {
    let normalized = normalize_selections(selections, buffer.len_chars());
    let len = buffer.len_chars();
    let mut edits = Vec::new();
    let mut targets = Vec::new();
    for selection in &normalized {
        if selection.start < selection.end {
            targets.push(selection.start);
            edits.push(Edit::delete(
                selection.start,
                selection.end,
                buffer.text_range(selection.start..selection.end),
            ));
        } else if selection.start < len {
            targets.push(selection.start);
            edits.push(Edit::delete(
                selection.start,
                selection.start + 1,
                buffer.text_range(selection.start..selection.start + 1),
            ));
        }
    }
    apply_delete_edits(buffer, edits, targets)
}

fn apply_delete_edits(
    buffer: &mut TextBuffer,
    mut edits: Vec<Edit>,
    targets: Vec<usize>,
) -> MultiEditResult {
    edits.sort_by_key(|edit| edit.start);
    let mut cursors = Vec::with_capacity(targets.len());
    let mut removed_before = 0usize;
    for (index, edit) in edits.iter().enumerate() {
        cursors.push(targets[index].saturating_sub(removed_before));
        removed_before += edit.end - edit.start;
    }
    let transaction = Transaction::from_edits(edits);
    buffer.apply(&transaction);
    MultiEditResult {
        transaction,
        cursors,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ranges(values: &[(usize, usize)]) -> Vec<SelectionRange> {
        values
            .iter()
            .map(|&(s, e)| SelectionRange::new(s, e))
            .collect()
    }

    #[test]
    fn inserts_at_multiple_cursors_and_undoes_once() {
        let mut buffer = TextBuffer::from_str("one two\n");
        let result = replace_selections(&mut buffer, &ranges(&[(0, 0), (4, 4)]), ">");
        assert_eq!(buffer.to_string(), ">one >two\n");
        assert_eq!(result.cursors, vec![1, 6]);
        buffer.revert(&result.transaction);
        assert_eq!(buffer.to_string(), "one two\n");
    }

    #[test]
    fn replaces_multiple_selections_with_varying_lengths() {
        let mut buffer = TextBuffer::from_str("alpha beta gamma");
        let result = replace_selections(&mut buffer, &ranges(&[(0, 5), (11, 16)]), "X");
        assert_eq!(buffer.to_string(), "X beta X");
        assert_eq!(result.cursors, vec![1, 8]);
    }

    #[test]
    fn normalizes_duplicates_and_overlaps() {
        let normalized = normalize_selections(&ranges(&[(2, 5), (0, 2), (0, 2), (4, 8)]), 20);
        assert_eq!(normalized, ranges(&[(0, 2), (2, 8)]));
    }

    #[test]
    fn backspace_at_adjacent_cursors_deletes_both_characters() {
        let mut buffer = TextBuffer::from_str("abc");
        let result = delete_backward(&mut buffer, &ranges(&[(2, 2), (3, 3)]));
        assert_eq!(buffer.to_string(), "a");
        assert_eq!(result.cursors, vec![1, 1]);
        buffer.revert(&result.transaction);
        assert_eq!(buffer.to_string(), "abc");
    }

    #[test]
    fn forward_delete_skips_end_and_updates_positions() {
        let mut buffer = TextBuffer::from_str("abcd");
        let result = delete_forward(&mut buffer, &ranges(&[(1, 1), (3, 3), (4, 4)]));
        assert_eq!(buffer.to_string(), "ac");
        assert_eq!(result.cursors, vec![1, 2]);
    }
}
