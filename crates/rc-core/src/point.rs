//! 行列坐标。列号以**字符**为单位（与 VSCode 内部一致；LSP 的 UTF-16 列由 `rc-lsp` 换算）。

use std::cmp::Ordering;

/// 文本中的二维坐标。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Point {
    pub line: u32,
    pub column: u32,
}

impl Point {
    pub const ZERO: Point = Point { line: 0, column: 0 };

    pub const fn new(line: u32, column: u32) -> Self {
        Self { line, column }
    }
}

impl PartialOrd for Point {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Point {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.line, self.column).cmp(&(other.line, other.column))
    }
}

impl std::fmt::Display for Point {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.line + 1, self.column + 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordering_is_lexicographic() {
        assert!(Point::new(0, 10) < Point::new(1, 0));
        assert!(Point::new(2, 3) < Point::new(2, 4));
    }
}
