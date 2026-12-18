//! Headless ANSI 渲染器：把带样式的行输出为 24-bit 彩色终端文本。
//!
//! 用途：
//! - `rustcode cat file.rs` 直接在终端里预览高亮效果；
//! - 截图测试 / 快照测试的基线输出；
//! - 在 GUI 尚未接入（M1 之前）验证整条语法链路。

use crate::style::{Color, Style};
use crate::theme::Theme;
use crate::view::Line;

const RESET: &str = "\x1b[0m";

/// 渲染行集合为 ANSI 文本。
pub fn render_lines(lines: &[Line], theme: &Theme, show_line_numbers: bool) -> String {
    let width = lines
        .last()
        .map(|l| l.number.to_string().len())
        .unwrap_or(1);
    let mut out = String::new();

    for (idx, line) in lines.iter().enumerate() {
        if show_line_numbers {
            let marker = if line.is_cursor_line { ">" } else { " " };
            let gutter = format!("{marker} {:>width$} ", line.number, width = width);
            out.push_str(&colorize(&gutter, theme.gutter_fg));
        }

        if line.spans.is_empty() {
            out.push('\n');
            continue;
        }

        for span in &line.spans {
            out.push_str(&styled(&span.text, span.style, theme.default_style()));
        }
        out.push('\n');

        if idx + 1 == lines.len() {
            // 去掉最后一个换行，方便调用方直接 print!
            out.pop();
        }
    }

    out
}

/// 把文本包裹为 ANSI 样式序列。
pub fn styled(text: &str, style: Style, base: Style) -> String {
    let mut codes = String::new();

    if let Some(fg) = style.fg.or(base.fg) {
        codes.push_str(&fg_code(fg));
    }
    if let Some(bg) = style.bg {
        codes.push_str(&bg_code(bg));
    }
    if style.bold {
        codes.push_str("\x1b[1m");
    }
    if style.italic {
        codes.push_str("\x1b[3m");
    }
    if style.underline {
        codes.push_str("\x1b[4m");
    }

    if codes.is_empty() {
        return text.to_string();
    }
    format!("{codes}{text}{RESET}")
}

/// 单色文本（用于行号等）。
pub fn colorize(text: &str, color: Color) -> String {
    format!("{}{text}{RESET}", fg_code(color))
}

fn fg_code(color: Color) -> String {
    format!("\x1b[38;2;{};{};{}m", color.r, color.g, color.b)
}

fn bg_code(color: Color) -> String {
    format!("\x1b[48;2;{};{};{}m", color.r, color.g, color.b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::StyledSpan;

    #[test]
    fn empty_line_is_just_newline() {
        let theme = Theme::dark_default();
        let lines = [Line {
            number: 1,
            spans: vec![],
            is_cursor_line: false,
        }];
        assert_eq!(render_lines(&lines, &theme, false), "\n");
    }

    #[test]
    fn styles_produce_truecolor_codes() {
        let theme = Theme::dark_default();
        let lines = [Line {
            number: 1,
            spans: vec![StyledSpan::new(
                "fn",
                Style {
                    bold: true,
                    ..Default::default()
                },
            )],
            is_cursor_line: true,
        }];
        let out = render_lines(&lines, &theme, false);
        assert!(out.contains("\x1b[1mfn\x1b[0m"));
    }

    #[test]
    fn line_numbers_and_cursor_marker() {
        let theme = Theme::dark_default();
        let lines = [
            Line {
                number: 1,
                spans: vec![StyledSpan::new("a", theme.default_style())],
                is_cursor_line: false,
            },
            Line {
                number: 2,
                spans: vec![StyledSpan::new("b", theme.default_style())],
                is_cursor_line: true,
            },
        ];
        let out = render_lines(&lines, &theme, true);
        assert!(out.contains("> 2 "));
        assert!(out.contains(" 1 "));
    }
}
