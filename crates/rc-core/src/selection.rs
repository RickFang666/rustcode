//! 选择区（多光标）。位置为字符偏移，anchor 与 active 可以交叉。

/// 单个选择区：`anchor` 是固定端，`active` 是用户正在移动的端。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Selection {
    pub anchor: usize,
    pub active: usize,
}

impl Selection {
    /// 空选择（光标）。
    pub fn caret(offset: usize) -> Self {
        Self {
            anchor: offset,
            active: offset,
        }
    }

    /// 从 anchor 到 active 的选择。
    pub fn new(anchor: usize, active: usize) -> Self {
        Self { anchor, active }
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.active
    }

    /// 较小的一端。
    pub fn start(&self) -> usize {
        self.anchor.min(self.active)
    }

    /// 较大的一端。
    pub fn end(&self) -> usize {
        self.anchor.max(self.active)
    }

    /// 规范化后的区间 `[start, end)`。
    pub fn range(&self) -> std::ops::Range<usize> {
        self.start()..self.end()
    }

    /// 以 `start` 为锚点重建选择（用于鼠标拖拽）。
    pub fn with_active(&self, active: usize) -> Self {
        Self {
            anchor: self.anchor,
            active,
        }
    }

    /// 判断偏移是否落在选择区内（半开区间，空选择永远返回 false）。
    pub fn contains(&self, offset: usize) -> bool {
        !self.is_empty() && offset >= self.start() && offset < self.end()
    }

    /// 光标是否位于选择区右端（用于「输入替换选择」判断）。
    pub fn is_caret_at(&self, offset: usize) -> bool {
        self.is_empty() && self.active == offset
    }
}

/// 一组选择区，保持按起点排序、互不重叠。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Selections {
    ranges: Vec<Selection>,
}

impl Selections {
    pub fn new() -> Self {
        Self { ranges: Vec::new() }
    }

    pub fn single(selection: Selection) -> Self {
        Self {
            ranges: vec![selection],
        }
    }

    pub fn caret(offset: usize) -> Self {
        Self::single(Selection::caret(offset))
    }

    pub fn ranges(&self) -> &[Selection] {
        &self.ranges
    }

    pub fn first(&self) -> Option<Selection> {
        self.ranges.first().copied()
    }

    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    pub fn len(&self) -> usize {
        self.ranges.len()
    }

    /// 替换全部选择区。调用方保证传入集合已排序且不重叠。
    pub fn replace(&mut self, ranges: impl IntoIterator<Item = Selection>) {
        self.ranges = ranges.into_iter().collect();
        self.ranges.sort_by_key(|s| s.start());
    }

    /// 添加一个选择区（自动去重与排序）。
    pub fn push(&mut self, selection: Selection) {
        if self.ranges.contains(&selection) {
            return;
        }
        self.ranges.push(selection);
        self.ranges.sort_by_key(|s| s.start());
    }

    /// 编辑发生后平移所有选择区。`start..end` 被替换为 `new_len` 个字符。
    ///
    /// 位于编辑内部的点会移动到编辑起点，这是编辑器最常见的行为。
    pub fn translate(&mut self, start: usize, end: usize, new_len: usize) {
        let delta = new_len as isize - (end - start) as isize;
        let map = |pos: usize| -> usize {
            if pos <= start {
                pos
            } else if pos >= end {
                (pos as isize + delta) as usize
            } else {
                start
            }
        };
        for s in &mut self.ranges {
            s.anchor = map(s.anchor);
            s.active = map(s.active);
        }
        self.ranges.sort_by_key(|s| s.start());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_range_is_normalized() {
        let s = Selection::new(10, 3);
        assert_eq!(s.start(), 3);
        assert_eq!(s.end(), 10);
        assert_eq!(s.range(), 3..10);
        assert!(!s.is_empty());
    }

    #[test]
    fn translate_after_insert_and_delete() {
        let mut sel = Selections::caret(10);
        sel.translate(0, 0, 4); // 在开头插入 4 个字符
        assert_eq!(sel.first().unwrap().active, 14);

        sel.translate(2, 6, 0); // 删除 [2, 6)
        assert_eq!(sel.first().unwrap().active, 10);
    }

    #[test]
    fn translate_clamps_inside_edit() {
        let mut sel = Selections::caret(5);
        sel.translate(2, 8, 1);
        assert_eq!(sel.first().unwrap().active, 2);
    }
}
