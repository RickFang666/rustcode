//! Indentation-based code folding model.
//!
//! The state lives with each `DocumentState`, so tabs and split groups keep
//! their own collapsed ranges. Candidate computation is pure and unit-tested;
//! `EditorApp` renders folded rows without materializing a second text model.

use std::cmp::Reverse;
use std::collections::BTreeSet;

use rc_core::TextBuffer;

/// Inclusive buffer-line range folded into its `start` header line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct FoldRange {
    pub start: usize,
    pub end: usize,
}

impl FoldRange {
    pub(crate) fn span_lines(self) -> usize {
        self.end.saturating_sub(self.start)
    }
}

/// Compute foldable indentation blocks with a single stack pass over the
/// buffer. Trailing blank lines are excluded from each block's end.
pub(crate) fn compute_indentation_folds(buffer: &TextBuffer, tab_size: usize) -> Vec<FoldRange> {
    let tab_size = tab_size.clamp(1, 16);
    let line_count = buffer.len_lines().max(1);
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut ranges = Vec::new();
    let mut last_nonblank: Option<usize> = None;

    for line in 0..line_count {
        let text = buffer.line_text(line);
        let mut indent = 0usize;
        let mut blank = true;
        for ch in text.chars() {
            match ch {
                ' ' => indent += 1,
                '\t' => indent += tab_size - (indent % tab_size),
                other if other.is_whitespace() => indent += 1,
                _ => {
                    blank = false;
                    break;
                }
            }
        }
        if blank {
            continue;
        }
        while let Some(&(open_indent, open_line)) = stack.last() {
            if open_indent < indent {
                break;
            }
            stack.pop();
            if let Some(last) = last_nonblank {
                if last > open_line {
                    ranges.push(FoldRange {
                        start: open_line,
                        end: last,
                    });
                }
            }
        }
        stack.push((indent, line));
        last_nonblank = Some(line);
    }

    while let Some((_, open_line)) = stack.pop() {
        if let Some(last) = last_nonblank {
            if last > open_line {
                ranges.push(FoldRange {
                    start: open_line,
                    end: last,
                });
            }
        }
    }

    ranges.sort_by_key(|range| (range.start, Reverse(range.end)));
    ranges.dedup();
    ranges
}

/// Per-document fold candidates and collapsed header lines.
#[derive(Debug, Clone, Default)]
pub(crate) struct FoldingState {
    line_count: usize,
    ranges: Vec<FoldRange>,
    collapsed_starts: BTreeSet<usize>,
    dirty: bool,
}

impl FoldingState {
    pub(crate) fn rebuild(&mut self, buffer: &TextBuffer, tab_size: usize, enabled: bool) {
        self.line_count = buffer.len_lines().max(1);
        self.ranges = if enabled {
            compute_indentation_folds(buffer, tab_size)
        } else {
            Vec::new()
        };
        self.collapsed_starts
            .retain(|start| self.ranges.iter().any(|range| range.start == *start));
        self.dirty = false;
    }

    pub(crate) fn invalidate(&mut self, line_count: usize) {
        self.line_count = line_count.max(1);
        self.dirty = true;
        self.ranges
            .retain(|range| range.start + 1 < self.line_count);
        for range in &mut self.ranges {
            range.end = range.end.min(self.line_count.saturating_sub(1));
        }
        self.collapsed_starts
            .retain(|start| *start < self.line_count);
    }

    pub(crate) fn is_dirty(&self) -> bool {
        self.dirty
    }

    #[cfg(test)]
    pub(crate) fn ranges(&self) -> &[FoldRange] {
        &self.ranges
    }

    pub(crate) fn collapsed_ranges(&self) -> Vec<FoldRange> {
        self.collapsed_starts
            .iter()
            .filter_map(|start| self.range_starting_at(*start))
            .collect()
    }

    pub(crate) fn range_starting_at(&self, line: usize) -> Option<FoldRange> {
        let index = self.ranges.partition_point(|range| range.start < line);
        self.ranges
            .get(index)
            .copied()
            .filter(|range| range.start == line && range.end > range.start)
    }

    pub(crate) fn is_collapsed_start(&self, line: usize) -> bool {
        self.collapsed_starts.contains(&line)
    }

    pub(crate) fn collapsed_line_count_at_start(&self, line: usize) -> Option<usize> {
        self.collapsed_starts.contains(&line).then(|| {
            self.range_starting_at(line)
                .map_or(0, |range| range.span_lines())
        })
    }

    fn containing_ranges(&self, line: usize) -> Vec<FoldRange> {
        let mut ranges: Vec<FoldRange> = self
            .ranges
            .iter()
            .copied()
            .filter(|range| range.start <= line && line <= range.end)
            .collect();
        ranges.sort_by_key(|range| (range.span_lines(), Reverse(range.start)));
        ranges
    }

    fn collapsed_containing(&self, line: usize) -> Vec<FoldRange> {
        let mut ranges: Vec<FoldRange> = self
            .collapsed_ranges()
            .into_iter()
            .filter(|range| range.start <= line && line <= range.end)
            .collect();
        ranges.sort_by_key(|range| (range.span_lines(), Reverse(range.start)));
        ranges
    }

    pub(crate) fn fold_at(&mut self, line: usize, recursive: bool) -> Option<FoldRange> {
        let collapsed = self.collapsed_containing(line);
        let chosen = if let Some(inner) = collapsed.first().copied() {
            self.containing_ranges(line)
                .into_iter()
                .find(|range| range.span_lines() > inner.span_lines())
        } else {
            self.containing_ranges(line).into_iter().next()
        }?;
        self.collapse_range(chosen, recursive);
        Some(chosen)
    }

    fn collapse_range(&mut self, chosen: FoldRange, recursive: bool) {
        self.collapsed_starts.insert(chosen.start);
        if recursive {
            for range in &self.ranges {
                if range.start >= chosen.start && range.end <= chosen.end {
                    self.collapsed_starts.insert(range.start);
                }
            }
        }
    }

    pub(crate) fn toggle_at(&mut self, line: usize) -> Option<(bool, FoldRange)> {
        if let Some(existing) = self.collapsed_containing(line).into_iter().next() {
            self.collapsed_starts.remove(&existing.start);
            return Some((false, existing));
        }
        let chosen = self.fold_at(line, false)?;
        Some((true, chosen))
    }

    pub(crate) fn unfold_at(&mut self, line: usize, recursive: bool) -> Option<FoldRange> {
        let target = self.collapsed_containing(line).into_iter().next()?;
        if recursive {
            let to_remove: Vec<usize> = self
                .collapsed_starts
                .iter()
                .copied()
                .filter(|start| {
                    self.ranges.iter().any(|range| {
                        range.start == *start
                            && range.start >= target.start
                            && range.end <= target.end
                    })
                })
                .collect();
            for start in to_remove {
                self.collapsed_starts.remove(&start);
            }
        } else {
            self.collapsed_starts.remove(&target.start);
        }
        Some(target)
    }

    pub(crate) fn fold_all(&mut self) -> usize {
        let mut max_end: Option<usize> = None;
        let mut top_level = Vec::new();
        for range in &self.ranges {
            if max_end.is_some_and(|end| range.end <= end) {
                continue;
            }
            top_level.push(range.start);
            max_end = Some(range.end);
        }
        for start in top_level {
            self.collapsed_starts.insert(start);
        }
        self.collapsed_starts.len()
    }

    pub(crate) fn unfold_all(&mut self) -> usize {
        let count = self.collapsed_starts.len();
        self.collapsed_starts.clear();
        count
    }

    pub(crate) fn mapped_visible_line(&self, line: usize) -> usize {
        self.collapsed_ranges()
            .into_iter()
            .filter(|range| range.start < line && line <= range.end)
            .map(|range| range.start)
            .min()
            .unwrap_or(line)
    }

    pub(crate) fn reveal_line(&mut self, line: usize) -> bool {
        let to_remove: Vec<usize> = self
            .collapsed_starts
            .iter()
            .copied()
            .filter(|start| {
                self.range_starting_at(*start)
                    .is_some_and(|range| range.start < line && line <= range.end)
            })
            .collect();
        for start in &to_remove {
            self.collapsed_starts.remove(start);
        }
        !to_remove.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folds(text: &str, tab_size: usize) -> Vec<FoldRange> {
        compute_indentation_folds(&TextBuffer::from_str(text), tab_size)
    }

    #[test]
    fn computes_nested_blocks_and_excludes_trailing_blanks() {
        let ranges = folds(
            "fn main() {\n    let x = 1;\n    if x > 0 {\n        work();\n    }\n\n}\n",
            4,
        );
        assert_eq!(
            ranges,
            vec![
                FoldRange { start: 0, end: 4 },
                FoldRange { start: 2, end: 3 },
            ]
        );
    }

    #[test]
    fn tabs_use_configured_tab_stops() {
        let ranges = folds("root\n\tchild\n\t\tgrandchild\nnext\n", 2);
        assert_eq!(
            ranges,
            vec![
                FoldRange { start: 0, end: 2 },
                FoldRange { start: 1, end: 2 }
            ]
        );
    }

    #[test]
    fn fold_toggle_parent_and_unfold_obey_nesting() {
        let buffer = TextBuffer::from_str(
            "fn main() {\n    let x = 1;\n    if x > 0 {\n        work();\n    }\n}\n",
        );
        let mut state = FoldingState::default();
        state.rebuild(&buffer, 4, true);
        assert_eq!(state.ranges().len(), 2);

        let (collapsed, inner) = state.toggle_at(3).unwrap();
        assert!(collapsed);
        assert_eq!(inner, FoldRange { start: 2, end: 3 });
        assert!(state.is_collapsed_start(2));

        let (collapsed, outer) = state.toggle_at(0).unwrap();
        assert!(collapsed);
        assert_eq!(outer, FoldRange { start: 0, end: 4 });
        assert_eq!(state.collapsed_ranges().len(), 2);

        let (collapsed, _) = state.toggle_at(0).unwrap();
        assert!(!collapsed);
        assert!(!state.is_collapsed_start(0));
        assert!(state.is_collapsed_start(2));
        assert_eq!(state.mapped_visible_line(3), 2);
    }

    #[test]
    fn fold_all_uses_top_level_ranges_and_unfold_all_clears() {
        let buffer = TextBuffer::from_str(
            "fn main() {\n    let x = 1;\n    if x > 0 {\n        work();\n    }\n}\n",
        );
        let mut state = FoldingState::default();
        state.rebuild(&buffer, 4, true);
        assert_eq!(state.fold_all(), 1);
        assert!(state.is_collapsed_start(0));
        assert!(!state.is_collapsed_start(2));
        assert_eq!(state.unfold_all(), 1);
        assert!(state.collapsed_ranges().is_empty());
    }

    #[test]
    fn reveal_line_and_disable_clear_only_hidden_blocks() {
        let buffer = TextBuffer::from_str("root\n  child\n  more\n");
        let mut state = FoldingState::default();
        state.rebuild(&buffer, 2, true);
        state.fold_at(0, false);
        assert!(!state.reveal_line(0));
        assert!(state.reveal_line(1));
        assert!(state.collapsed_ranges().is_empty());

        state.rebuild(&buffer, 2, false);
        assert!(state.ranges().is_empty());
        assert!(state.collapsed_ranges().is_empty());
    }
}
