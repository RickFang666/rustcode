//! 查找/替换状态机，与具体 UI 后端无关。
//!
//! 匹配结果只在查询或文档变化时刷新，避免每帧扫描全文。

use std::ops::Range;

use rc_core::{BufferSearchOptions, Edit, TextBuffer, Transaction};

/// 查找/替换状态。
#[derive(Debug, Clone, Default)]
pub struct FindReplaceState {
    pub visible: bool,
    pub replace_visible: bool,
    pub query: String,
    pub replacement: String,
    pub case_insensitive: bool,
    pub whole_word: bool,
    matches: Vec<Range<usize>>,
    selected: Option<usize>,
}

impl FindReplaceState {
    /// 打开面板并计算第一批结果。
    pub fn open(&mut self, replace: bool, buffer: &TextBuffer, cursor: usize) {
        self.visible = true;
        self.replace_visible = replace;
        self.refresh(buffer, cursor);
    }

    pub fn close(&mut self) {
        self.visible = false;
    }

    /// 文档或查询变化后刷新，选择离光标最近的匹配。
    pub fn refresh(&mut self, buffer: &TextBuffer, cursor: usize) {
        self.matches = if self.query.is_empty() {
            Vec::new()
        } else {
            buffer.find_all(
                &self.query,
                &BufferSearchOptions {
                    case_insensitive: self.case_insensitive,
                    whole_word: self.whole_word,
                    max_results: None,
                },
            )
        };
        self.selected = self.nearest_match(cursor);
    }

    fn nearest_match(&self, cursor: usize) -> Option<usize> {
        if self.matches.is_empty() {
            return None;
        }
        if let Some(index) = self
            .matches
            .iter()
            .position(|range| cursor >= range.start && cursor <= range.end)
        {
            return Some(index);
        }
        Some(
            self.matches
                .iter()
                .position(|range| range.start >= cursor)
                .unwrap_or(0),
        )
    }

    pub fn matches(&self) -> &[Range<usize>] {
        &self.matches
    }

    pub fn selected_index(&self) -> Option<usize> {
        self.selected
    }

    pub fn selected_range(&self) -> Option<Range<usize>> {
        self.selected
            .and_then(|index| self.matches.get(index).cloned())
    }

    /// 选择下一个匹配，末尾循环到第一个。
    pub fn select_next(&mut self) -> Option<Range<usize>> {
        if self.matches.is_empty() {
            self.selected = None;
            return None;
        }
        let next = self
            .selected
            .map(|index| (index + 1) % self.matches.len())
            .unwrap_or(0);
        self.selected = Some(next);
        self.selected_range()
    }

    /// 选择上一个匹配，开头循环到最后一个。
    pub fn select_previous(&mut self) -> Option<Range<usize>> {
        if self.matches.is_empty() {
            self.selected = None;
            return None;
        }
        let previous = self
            .selected
            .map(|index| (index + self.matches.len() - 1) % self.matches.len())
            .unwrap_or(0);
        self.selected = Some(previous);
        self.selected_range()
    }

    /// 替换当前匹配并选中下一个。返回的事务可整体撤销。
    pub fn replace_current(&mut self, buffer: &mut TextBuffer) -> Option<Transaction> {
        let range = self.selected_range()?;
        let replacement = self.replacement.clone();
        let next_offset = range.start + replacement.chars().count();
        let tx = buffer.replace_range(range, &replacement);
        self.refresh(buffer, next_offset);
        Some(tx)
    }

    /// 用单个事务替换全部匹配。
    pub fn replace_all(&mut self, buffer: &mut TextBuffer) -> Option<Transaction> {
        if self.matches.is_empty() {
            return None;
        }

        let edits = self
            .matches
            .iter()
            .map(|range| {
                Edit::replace(
                    range.start,
                    range.end,
                    buffer.text_range(range.clone()),
                    self.replacement.clone(),
                )
            })
            .collect();
        let tx = Transaction::from_edits(edits);
        buffer.apply(&tx);
        self.refresh(buffer, 0);
        Some(tx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buffer() -> TextBuffer {
        TextBuffer::from_str("a cat\nanother cat\nCAT\n")
    }

    #[test]
    fn refresh_navigation_and_wrap() {
        let buf = buffer();
        let mut state = FindReplaceState {
            query: "cat".into(),
            ..Default::default()
        };
        state.open(false, &buf, 0);
        assert_eq!(state.match_count_for_test(), 2);
        assert_eq!(state.selected_range(), Some(2..5));
        state.select_next();
        assert_eq!(state.selected_range(), Some(14..17));
        state.select_next();
        assert_eq!(state.selected_range(), Some(2..5));
        state.select_previous();
        assert_eq!(state.selected_range(), Some(14..17));
    }

    #[test]
    fn case_insensitive_and_whole_word() {
        let buf = buffer();
        let mut state = FindReplaceState {
            query: "cat".into(),
            case_insensitive: true,
            whole_word: true,
            ..Default::default()
        };
        state.open(false, &buf, 0);
        assert_eq!(state.matches().len(), 3);
    }

    #[test]
    fn replace_current_advances_and_undoes() {
        let mut buf = buffer();
        let mut state = FindReplaceState {
            query: "cat".into(),
            replacement: "dog".into(),
            ..Default::default()
        };
        state.open(true, &buf, 0);
        let tx = state.replace_current(&mut buf).unwrap();
        assert_eq!(buf.to_string(), "a dog\nanother cat\nCAT\n");
        assert_eq!(state.selected_range(), Some(14..17));
        buf.revert(&tx);
        assert_eq!(buf.to_string(), "a cat\nanother cat\nCAT\n");
    }

    #[test]
    fn replace_all_is_one_transaction() {
        let mut buf = buffer();
        let mut state = FindReplaceState {
            query: "cat".into(),
            replacement: "动物".into(),
            case_insensitive: true,
            ..Default::default()
        };
        state.open(true, &buf, 0);
        let tx = state.replace_all(&mut buf).unwrap();
        assert_eq!(buf.to_string(), "a 动物\nanother 动物\n动物\n");
        assert!(state.matches().is_empty());
        buf.revert(&tx);
        assert_eq!(buf.to_string(), "a cat\nanother cat\nCAT\n");
    }

    #[test]
    fn empty_query_never_edits() {
        let mut buf = buffer();
        let mut state = FindReplaceState::default();
        state.open(true, &buf, 0);
        assert!(state.replace_current(&mut buf).is_none());
        assert!(state.replace_all(&mut buf).is_none());
    }

    impl FindReplaceState {
        fn match_count_for_test(&self) -> usize {
            self.matches.len()
        }
    }
}
