//! 撤销 / 重做历史。
//!
//! 采用「事务栈 + 逆事务」模型：撤销时对缓冲区应用事务的逆操作，
//! 因此不需要保存任何全文副本，内存开销与编辑量成正比而不是文档大小。

use crate::buffer::TextBuffer;
use crate::selection::Selection;
use crate::transaction::Transaction;

/// 主选区与额外选区的有序快照，供可恢复多光标的命令写入历史。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionState {
    pub primary: Selection,
    pub extras: Vec<Selection>,
}

#[derive(Debug, Clone)]
struct HistoryEntry {
    transaction: Transaction,
    selections: Option<(SelectionState, SelectionState)>,
}

/// 撤销/重做栈。
#[derive(Debug, Clone, Default)]
pub struct History {
    undo: Vec<HistoryEntry>,
    redo: Vec<HistoryEntry>,
    /// 栈中事务数量的上限，防止超长会话内存无限增长。
    capacity: usize,
}

/// 撤销合并策略：连续输入在一定条件下合并为一次撤销。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Merge {
    /// 不合并（删除、替换、粘贴、格式化等）。
    None,
    /// 与上一条相邻的纯插入合并（连续键入字符）。
    AdjacentInsert,
}

impl History {
    pub fn new() -> Self {
        Self::with_capacity(1024)
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            undo: Vec::new(),
            redo: Vec::new(),
            capacity: capacity.max(1),
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo_len(&self) -> usize {
        self.undo.len()
    }

    pub fn redo_len(&self) -> usize {
        self.redo.len()
    }

    /// 记录一次已应用到缓冲区的事务。
    pub fn push(&mut self, tx: Transaction, merge: Merge) {
        self.push_entry(tx, merge, None);
    }

    /// Record an applied transaction with its pre/post selection states so
    /// undo and redo can restore multi-cursor direction and extra selections.
    pub fn push_with_selection_states(
        &mut self,
        tx: Transaction,
        merge: Merge,
        before: SelectionState,
        after: SelectionState,
    ) {
        self.push_entry(tx, merge, Some((before, after)));
    }

    fn push_entry(
        &mut self,
        tx: Transaction,
        merge: Merge,
        selections: Option<(SelectionState, SelectionState)>,
    ) {
        if tx.is_empty() {
            return;
        }
        self.redo.clear();

        if merge == Merge::AdjacentInsert {
            if let Some(last) = self.undo.last() {
                if last.selections.is_none() && selections.is_none() {
                    if let Some(merged) = last.transaction.try_merge_adjacent(&tx) {
                        self.undo.pop();
                        self.undo.push(HistoryEntry {
                            transaction: merged,
                            selections: None,
                        });
                        return;
                    }
                }
            }
        }

        self.undo.push(HistoryEntry {
            transaction: tx,
            selections,
        });
        if self.undo.len() > self.capacity {
            self.undo.remove(0);
        }
    }

    /// 撤销一次，返回被撤销的事务（供 UI 更新选择区）。
    pub fn undo(&mut self, buffer: &mut TextBuffer) -> Option<Transaction> {
        self.undo_entry(buffer).map(|entry| entry.transaction)
    }

    /// Undo once and return optional selection snapshots `(before, after)`.
    pub fn undo_with_selection_states(
        &mut self,
        buffer: &mut TextBuffer,
    ) -> Option<(Transaction, Option<(SelectionState, SelectionState)>)> {
        let entry = self.undo_entry(buffer)?;
        Some((entry.transaction, entry.selections))
    }

    fn undo_entry(&mut self, buffer: &mut TextBuffer) -> Option<HistoryEntry> {
        let entry = self.undo.pop()?;
        entry.transaction.invert().apply_to(buffer.rope_mut());
        self.redo.push(entry.clone());
        Some(entry)
    }

    /// 重做一次，返回被重做的事务。
    pub fn redo(&mut self, buffer: &mut TextBuffer) -> Option<Transaction> {
        self.redo_entry(buffer).map(|entry| entry.transaction)
    }

    /// Redo once and return optional selection snapshots `(before, after)`.
    pub fn redo_with_selection_states(
        &mut self,
        buffer: &mut TextBuffer,
    ) -> Option<(Transaction, Option<(SelectionState, SelectionState)>)> {
        let entry = self.redo_entry(buffer)?;
        Some((entry.transaction, entry.selections))
    }

    fn redo_entry(&mut self, buffer: &mut TextBuffer) -> Option<HistoryEntry> {
        let entry = self.redo.pop()?;
        entry.transaction.apply_to(buffer.rope_mut());
        self.undo.push(entry.clone());
        Some(entry)
    }

    /// 清空历史（打开新文件、保存点重置时调用）。
    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buffer() -> TextBuffer {
        TextBuffer::from_str("abc")
    }

    #[test]
    fn undo_redo_round_trip() {
        let mut buf = buffer();
        let mut history = History::new();

        let tx = buf.replace_range(0..3, "xyz");
        history.push(tx, Merge::None);
        assert_eq!(buf.to_string(), "xyz");

        assert!(history.undo(&mut buf).is_some());
        assert_eq!(buf.to_string(), "abc");
        assert!(history.undo(&mut buf).is_none());

        assert!(history.redo(&mut buf).is_some());
        assert_eq!(buf.to_string(), "xyz");
        assert!(!history.can_redo());
    }

    #[test]
    fn adjacent_inserts_merge_into_one_undo_step() {
        let mut buf = buffer();
        let mut history = History::new();

        for ch in ["a", "b", "c"] {
            let at = buf.len_chars();
            let tx = buf.insert(at, ch);
            history.push(tx, Merge::AdjacentInsert);
        }
        assert_eq!(buf.to_string(), "abcabc");

        // 三次输入合并为一次撤销
        history.undo(&mut buf);
        assert_eq!(buf.to_string(), "abc");
    }

    #[test]
    fn new_edit_clears_redo_stack() {
        let mut buf = buffer();
        let mut history = History::new();

        history.push(buf.replace_range(0..1, "X"), Merge::None);
        history.undo(&mut buf);
        assert!(history.can_redo());

        history.push(buf.insert(0, "Y"), Merge::None);
        assert!(!history.can_redo());
    }

    #[test]
    fn selection_states_round_trip_through_undo_and_redo() {
        let mut buf = TextBuffer::from_str("abc");
        let mut history = History::new();
        let before = SelectionState {
            primary: Selection::new(3, 2),
            extras: vec![Selection::caret(1)],
        };
        let tx = buf.insert(3, "!");
        let after = SelectionState {
            primary: Selection::new(4, 3),
            extras: vec![Selection::caret(1)],
        };
        history.push_with_selection_states(tx, Merge::None, before.clone(), after.clone());
        assert_eq!(buf.to_string(), "abc!");

        let (_, cursors) = history.undo_with_selection_states(&mut buf).unwrap();
        assert_eq!(buf.to_string(), "abc");
        assert_eq!(cursors, Some((before.clone(), after.clone())));
        let (_, cursors) = history.redo_with_selection_states(&mut buf).unwrap();
        assert_eq!(buf.to_string(), "abc!");
        assert_eq!(cursors, Some((before, after)));
    }

    #[test]
    fn regular_edits_still_report_no_selection_snapshot() {
        let mut buf = TextBuffer::from_str("abc");
        let mut history = History::new();
        let tx = buf.insert(3, "!");
        history.push(tx, Merge::None);
        let (_, cursors) = history.undo_with_selection_states(&mut buf).unwrap();
        assert!(cursors.is_none());
    }
}
