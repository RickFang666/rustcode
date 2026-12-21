//! 撤销 / 重做历史。
//!
//! 采用「事务栈 + 逆事务」模型：撤销时对缓冲区应用事务的逆操作，
//! 因此不需要保存任何全文副本，内存开销与编辑量成正比而不是文档大小。

use crate::buffer::TextBuffer;
use crate::transaction::Transaction;

/// 撤销/重做栈。
#[derive(Debug, Clone, Default)]
pub struct History {
    undo: Vec<Transaction>,
    redo: Vec<Transaction>,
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
        if tx.is_empty() {
            return;
        }
        self.redo.clear();

        if merge == Merge::AdjacentInsert {
            if let Some(last) = self.undo.last() {
                if let Some(merged) = last.try_merge_adjacent(&tx) {
                    self.undo.pop();
                    self.undo.push(merged);
                    return;
                }
            }
        }

        self.undo.push(tx);
        if self.undo.len() > self.capacity {
            self.undo.remove(0);
        }
    }

    /// 撤销一次，返回被撤销的事务（供 UI 更新选择区）。
    pub fn undo(&mut self, buffer: &mut TextBuffer) -> Option<Transaction> {
        let tx = self.undo.pop()?;
        tx.invert().apply_to(buffer.rope_mut());
        self.redo.push(tx.clone());
        Some(tx)
    }

    /// 重做一次。
    pub fn redo(&mut self, buffer: &mut TextBuffer) -> Option<Transaction> {
        let tx = self.redo.pop()?;
        tx.apply_to(buffer.rope_mut());
        self.undo.push(tx.clone());
        Some(tx)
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
}
