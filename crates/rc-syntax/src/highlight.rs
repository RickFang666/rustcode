//! 高亮数据结构。

use rc_core::Point;

/// 语法 token 类别，与 TextMate scope 的语义分组对应。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HighlightKind {
    /// 普通文本。
    Text,
    /// 关键字（`fn`、`if`、`class`）。
    Keyword,
    /// 字符串字面量。
    String,
    /// 正则表达式字面量（目前由 JS/TS 轻量引擎分类）。
    Regex,
    /// 注释。
    Comment,
    /// 数字字面量。
    Number,
    /// 函数定义 / 调用名。
    Function,
    /// 类型名。
    Type,
    /// 变量名。
    Variable,
    /// 常量 / 字面量（`true`、`None`、`self`）。
    Constant,
    /// 运算符。
    Operator,
    /// 标点符号。
    Punctuation,
    /// 标签 / 属性名（HTML、CSS 选择器等）。
    Tag,
    /// 无效语法。
    Invalid,
}

impl HighlightKind {
    /// 与主题 token 对应的名字，用于 TextMate 主题映射。
    pub fn as_str(self) -> &'static str {
        match self {
            HighlightKind::Text => "text",
            HighlightKind::Keyword => "keyword",
            HighlightKind::String => "string",
            HighlightKind::Regex => "string.regexp",
            HighlightKind::Comment => "comment",
            HighlightKind::Number => "constant.numeric",
            HighlightKind::Function => "entity.name.function",
            HighlightKind::Type => "entity.name.type",
            HighlightKind::Variable => "variable",
            HighlightKind::Constant => "constant.language",
            HighlightKind::Operator => "keyword.operator",
            HighlightKind::Punctuation => "punctuation",
            HighlightKind::Tag => "entity.name.tag",
            HighlightKind::Invalid => "invalid",
        }
    }
}

/// 一段高亮区间（行列为字符坐标，区间为闭开 `[start, end)`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Highlight {
    pub start: Point,
    pub end: Point,
    pub kind: HighlightKind,
}

/// 一次解析的产物。
#[derive(Debug, Clone, Default)]
pub struct ParsedDocument {
    /// 语言名。
    pub language: &'static str,
    /// 根节点类型（如 `source_file`），可用于快速判断语法是否可用。
    pub root_kind: String,
    /// 语法树节点总数，用于诊断与基准。
    pub node_count: usize,
    /// 语法错误节点数量。
    pub error_count: usize,
    /// 高亮片段，按 `start` 升序。
    pub highlights: Vec<Highlight>,
}

impl ParsedDocument {
    pub fn has_errors(&self) -> bool {
        self.error_count > 0
    }
}

/// 把字节列（tree-sitter 的 `Point.column`）转换为字符列。
///
/// tree-sitter 的列以字节计，而编辑器与 LSP 语义需要字符列，
/// 这里用「行首到该字节偏移之间的字符数」换算。
pub fn byte_column_to_char_column(line_prefix: &str, byte_column: usize) -> u32 {
    let byte_column = byte_column.min(line_prefix.len());
    // 保证落在字符边界上
    let mut cut = byte_column;
    while cut > 0 && !line_prefix.is_char_boundary(cut) {
        cut -= 1;
    }
    line_prefix[..cut].chars().count() as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_to_char_column_respects_utf8() {
        let line = "中文abc";
        // "中文" 占 6 字节、2 个字符
        assert_eq!(byte_column_to_char_column(line, 6), 2);
        assert_eq!(byte_column_to_char_column(line, 9), 5);
        assert_eq!(byte_column_to_char_column(line, 999), 5);
    }

    #[test]
    fn kinds_map_to_theme_tokens() {
        assert_eq!(HighlightKind::Keyword.as_str(), "keyword");
        assert_eq!(HighlightKind::Function.as_str(), "entity.name.function");
    }
}
