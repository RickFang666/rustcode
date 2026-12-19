//! 主题：把语法 token 类别映射到具体样式。
//!
//! 默认主题提供一套深色配色；M1 起支持加载 TextMate 主题（`.tmTheme`）。

use std::collections::HashMap;

use rc_syntax::HighlightKind;

use crate::style::{Color, Style};

/// 主题。
#[derive(Debug, Clone)]
pub struct Theme {
    pub name: String,
    pub editor_bg: Color,
    pub default_fg: Color,
    /// 行号与边栏颜色。
    pub gutter_fg: Color,
    /// 光标所在行背景。
    pub cursor_line_bg: Color,
    /// 选区背景。
    pub selection_bg: Color,
    styles: HashMap<HighlightKind, Style>,
}

impl Theme {
    /// 内置深色主题。
    pub fn dark_default() -> Self {
        let mut styles = HashMap::new();
        let mut put = |kind: HighlightKind, color: u32, bold: bool, italic: bool| {
            styles.insert(
                kind,
                Style {
                    fg: Some(Color::rgb(
                        (color >> 16) as u8,
                        (color >> 8) as u8,
                        color as u8,
                    )),
                    bg: None,
                    bold,
                    italic,
                    underline: false,
                },
            );
        };

        put(HighlightKind::Keyword, 0xC586C0, false, false);
        put(HighlightKind::String, 0xCE9178, false, false);
        put(HighlightKind::Comment, 0x6A9955, false, true);
        put(HighlightKind::Number, 0xB5CEA8, false, false);
        put(HighlightKind::Function, 0xDCDCAA, false, false);
        put(HighlightKind::Type, 0x4EC9B0, false, false);
        put(HighlightKind::Variable, 0x9CDCFE, false, false);
        put(HighlightKind::Constant, 0x569CD6, false, false);
        put(HighlightKind::Operator, 0xD4D4D4, false, false);
        put(HighlightKind::Punctuation, 0x808080, false, false);
        put(HighlightKind::Tag, 0x569CD6, false, false);
        put(HighlightKind::Invalid, 0xF44747, true, false);
        put(HighlightKind::Text, 0xD4D4D4, false, false);

        Self {
            name: "RustCode Dark Modern".into(),
            editor_bg: Color::rgb(31, 31, 31),
            default_fg: Color::rgb(204, 204, 204),
            gutter_fg: Color::rgb(133, 133, 133),
            cursor_line_bg: Color::rgb(42, 45, 46),
            selection_bg: Color::rgb(38, 79, 120),
            styles,
        }
    }

    /// 取某个 token 类别的样式。
    pub fn style(&self, kind: HighlightKind) -> Style {
        self.styles
            .get(&kind)
            .copied()
            .unwrap_or_else(|| self.default_style())
    }

    /// 普通文本样式。
    pub fn default_style(&self) -> Style {
        Style {
            fg: Some(self.default_fg),
            ..Default::default()
        }
    }
}

impl Default for Theme {
    fn default() -> Self {
        Self::dark_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_kinds_have_styles() {
        let theme = Theme::dark_default();
        for kind in [
            HighlightKind::Keyword,
            HighlightKind::String,
            HighlightKind::Comment,
            HighlightKind::Number,
            HighlightKind::Function,
            HighlightKind::Type,
            HighlightKind::Variable,
            HighlightKind::Constant,
            HighlightKind::Operator,
            HighlightKind::Punctuation,
            HighlightKind::Tag,
            HighlightKind::Invalid,
            HighlightKind::Text,
        ] {
            assert!(theme.style(kind).fg.is_some(), "missing style for {kind:?}");
        }
    }

    #[test]
    fn hex_colors_are_valid() {
        assert!(Color::from_hex("#1e1e1e").is_some());
    }
}
