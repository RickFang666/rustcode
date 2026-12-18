//! 事务（Transaction）：一组原子编辑，支持正向应用与反向撤销。

use ropey::Rope;

/// 单个原子编辑：把 `[start, end)` 的旧文本替换为新文本。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    /// 编辑起点（字符偏移，替换前坐标）。
    pub start: usize,
    /// 编辑终点（字符偏移，替换前坐标）。
    pub end: usize,
    /// 被替换掉的旧文本，用于撤销。
    pub old_text: String,
    /// 写入的新文本。
    pub new_text: String,
}

impl Edit {
    pub fn insert(at: usize, text: impl Into<String>) -> Self {
        Self {
            start: at,
            end: at,
            old_text: String::new(),
            new_text: text.into(),
        }
    }

    pub fn delete(start: usize, end: usize, old_text: impl Into<String>) -> Self {
        Self {
            start,
            end,
            old_text: old_text.into(),
            new_text: String::new(),
        }
    }

    pub fn replace(
        start: usize,
        end: usize,
        old_text: impl Into<String>,
        new_text: impl Into<String>,
    ) -> Self {
        Self {
            start,
            end,
            old_text: old_text.into(),
            new_text: new_text.into(),
        }
    }

    pub fn is_insert(&self) -> bool {
        self.start == self.end
    }

    pub fn is_delete(&self) -> bool {
        self.new_text.is_empty() && self.start < self.end
    }

    /// 文本长度变化量（字符数）。
    pub fn delta(&self) -> isize {
        self.new_text.chars().count() as isize - self.old_text.chars().count() as isize
    }
}

/// 一组按坐标升序、互不重叠的编辑。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Transaction {
    pub edits: Vec<Edit>,
}

impl Transaction {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_edit(edit: Edit) -> Self {
        Self { edits: vec![edit] }
    }

    /// 由多条编辑构造事务（自动按起点排序）。
    pub fn from_edits(mut edits: Vec<Edit>) -> Self {
        edits.sort_by_key(|e| e.start);
        Self { edits }
    }

    pub fn insert(at: usize, text: impl Into<String>) -> Self {
        Self::from_edit(Edit::insert(at, text))
    }

    pub fn delete(start: usize, end: usize, old_text: impl Into<String>) -> Self {
        Self::from_edit(Edit::delete(start, end, old_text))
    }

    pub fn replace(
        start: usize,
        end: usize,
        old_text: impl Into<String>,
        new_text: impl Into<String>,
    ) -> Self {
        Self::from_edit(Edit::replace(start, end, old_text, new_text))
    }

    /// 追加一个编辑，保持升序（调用方保证区间不重叠）。
    pub fn push(&mut self, edit: Edit) {
        self.edits.push(edit);
        self.edits.sort_by_key(|e| e.start);
    }

    pub fn is_empty(&self) -> bool {
        self.edits.is_empty()
    }

    pub fn delta(&self) -> isize {
        self.edits.iter().map(Edit::delta).sum()
    }

    /// 生成逆事务。
    ///
    /// 关键点：逆编辑的坐标必须落在**事务应用之后**的坐标系里。
    /// 因此遍历（升序）时要累加前面编辑带来的长度偏移，
    /// 否则多编辑事务（如多行注释切换）撤销时会错位。
    pub fn invert(&self) -> Transaction {
        let mut shift = 0isize;
        let mut edits = Vec::with_capacity(self.edits.len());

        for e in &self.edits {
            let new_start = (e.start as isize + shift).max(0) as usize;
            let new_len = e.new_text.chars().count();
            edits.push(Edit {
                start: new_start,
                end: new_start + new_len,
                old_text: e.new_text.clone(),
                new_text: e.old_text.clone(),
            });
            shift += e.delta();
        }

        Transaction { edits }
    }

    /// 把事务应用到 rope 上。
    ///
    /// 编辑按**降序**应用：后面的编辑先落地，这样前面的编辑不会改变后面编辑的坐标。
    /// 调用方需保证 `edits` 已按起点升序排列且互不重叠。
    pub fn apply_to(&self, rope: &mut Rope) {
        for edit in self.edits.iter().rev() {
            rope.remove(edit.start..edit.end);
            if !edit.new_text.is_empty() {
                rope.insert(edit.start, &edit.new_text);
            }
        }
    }

    /// 合并两个相邻的纯插入事务（用于连续输入的撤销合并）。
    /// 只有两个事务都是单编辑、且首尾相接时才合并，否则返回 `None`。
    pub fn try_merge_adjacent(&self, next: &Transaction) -> Option<Transaction> {
        if self.edits.len() != 1 || next.edits.len() != 1 {
            return None;
        }
        let a = &self.edits[0];
        let b = &next.edits[0];
        if !a.is_insert() || !b.is_insert() {
            return None;
        }
        let a_end = a.start + a.new_text.chars().count();
        if a_end != b.start {
            return None;
        }
        Some(Transaction::from_edit(Edit::insert(
            a.start,
            format!("{}{}", a.new_text, b.new_text),
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invert_swaps_old_and_new() {
        let tx = Transaction::replace(2, 5, "old", "new");
        let inv = tx.invert();
        assert_eq!(inv.edits.len(), 1);
        assert_eq!(inv.edits[0].start, 2);
        assert_eq!(inv.edits[0].end, 2 + 3);
        assert_eq!(inv.edits[0].old_text, "new");
        assert_eq!(inv.edits[0].new_text, "old");
    }

    #[test]
    fn apply_and_undo_round_trip() {
        let mut rope = Rope::from_str("hello world");
        let tx = Transaction::replace(6, 11, "world", "rust");
        tx.apply_to(&mut rope);
        assert_eq!(rope.to_string(), "hello rust");
        tx.invert().apply_to(&mut rope);
        assert_eq!(rope.to_string(), "hello world");
    }

    #[test]
    fn multi_edit_inverse_uses_shifted_coordinates() {
        let mut rope = Rope::from_str("ab\ncd\nef");
        let mut tx = Transaction::new();
        tx.push(Edit::insert(0, "1"));
        tx.push(Edit::insert(3, "2"));
        tx.push(Edit::insert(6, "3"));
        tx.apply_to(&mut rope);
        assert_eq!(rope.to_string(), "1ab\n2cd\n3ef");

        tx.invert().apply_to(&mut rope);
        assert_eq!(rope.to_string(), "ab\ncd\nef");
    }

    #[test]
    fn merge_adjacent_inserts() {
        let a = Transaction::insert(0, "ab");
        let b = Transaction::insert(2, "cd");
        let merged = a.try_merge_adjacent(&b).unwrap();
        assert_eq!(merged.edits[0].new_text, "abcd");

        let c = Transaction::insert(9, "x");
        assert!(a.try_merge_adjacent(&c).is_none());
    }

    #[test]
    fn multi_edit_applies_in_order() {
        let mut rope = Rope::from_str("one two three");
        let mut tx = Transaction::new();
        tx.push(Edit::replace(0, 3, "one", "1"));
        tx.push(Edit::replace(4, 7, "two", "2"));
        tx.apply_to(&mut rope);
        assert_eq!(rope.to_string(), "1 2 three");
    }
}
