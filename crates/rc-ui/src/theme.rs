//! 主题：把语法 token 类别映射到具体样式。
//!
//! 默认主题提供一套深色配色；M1 起支持加载 TextMate 主题（`.tmTheme`）。
//!
//! [`Theme::from_tmtheme`] 解析 TextMate 的 plist XML，并把常见 scope 映射到
//! [`HighlightKind`]。主题未覆盖的 token 类别会回退到默认前景色。

use std::collections::HashMap;
use std::fmt;

use quick_xml::events::Event;
use quick_xml::Reader;
use rc_syntax::HighlightKind;

use crate::style::{Color, Style};

/// 解析 `.tmTheme` 时可能发生的错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThemeError {
    /// XML 文档本身不合法。
    Xml(String),
    /// XML 合法，但不是预期的 plist / `.tmTheme` 结构。
    InvalidPlist(String),
    /// 主题中的颜色值无法解析。
    InvalidColor(String),
}

impl fmt::Display for ThemeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Xml(message) => write!(f, "invalid .tmTheme XML: {message}"),
            Self::InvalidPlist(message) => write!(f, "invalid .tmTheme plist: {message}"),
            Self::InvalidColor(value) => write!(f, "invalid .tmTheme color: {value}"),
        }
    }
}

impl std::error::Error for ThemeError {}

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
        put(HighlightKind::Regex, 0xD16969, false, false);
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

    /// 从 TextMate `.tmTheme` plist XML 创建主题。
    ///
    /// 支持全局 `foreground` / `background`，以及常见 scope 到
    /// [`HighlightKind`] 的映射。主题未覆盖的类别回退到默认前景色。
    pub fn from_tmtheme(xml: &str) -> Result<Self, ThemeError> {
        let root = parse_plist(xml)?;
        let root = root
            .as_dict()
            .ok_or_else(|| ThemeError::InvalidPlist("expected a top-level <dict>".into()))?;

        let name = dict_get(root, "name")
            .and_then(PlistValue::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or("Untitled TextMate Theme")
            .to_string();

        let settings = dict_get(root, "settings")
            .ok_or_else(|| ThemeError::InvalidPlist("missing `settings` key".into()))?;

        let mut global = GlobalSettings::default();
        let mut rules = Vec::new();

        match settings {
            // 少数主题直接把全局设置放在 `settings` 字典里。
            PlistValue::Dict(entries) => parse_global_settings(entries, &mut global)?,
            PlistValue::Array(items) => {
                for item in items {
                    let Some(entries) = item.as_dict() else {
                        return Err(ThemeError::InvalidPlist(
                            "`settings` array items must be dictionaries".into(),
                        ));
                    };
                    let Some(values) = dict_get(entries, "settings").and_then(PlistValue::as_dict)
                    else {
                        continue;
                    };

                    let scope = dict_get(entries, "scope")
                        .and_then(PlistValue::as_str)
                        .map(str::trim);
                    match scope {
                        None | Some("") => parse_global_settings(values, &mut global)?,
                        Some(scope) => {
                            let style = parse_scope_style(values)?;
                            if style.has_any() {
                                rules.push((kinds_for_scope(scope), style));
                            }
                        }
                    }
                }
            }
            PlistValue::String(_) => {
                return Err(ThemeError::InvalidPlist(
                    "`settings` must be an array or a dictionary".into(),
                ))
            }
        }

        let editor_bg = global.bg.unwrap_or(Color::rgb(31, 31, 31));
        let default_fg = global
            .fg
            .unwrap_or_else(|| contrasting_foreground(editor_bg));
        let gutter_fg = global
            .gutter
            .unwrap_or_else(|| mix(default_fg, editor_bg, 0.35));
        let cursor_line_bg = global
            .line_highlight
            .unwrap_or_else(|| mix(editor_bg, default_fg, 0.06));
        let selection_bg = global
            .selection
            .unwrap_or_else(|| mix(editor_bg, default_fg, 0.22));

        let mut styles = HashMap::new();
        for (kinds, style) in rules {
            for kind in kinds {
                apply_style(&mut styles, kind, style, default_fg);
            }
        }

        Ok(Self {
            name,
            editor_bg,
            default_fg,
            gutter_fg,
            cursor_line_bg,
            selection_bg,
            styles,
        })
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

/// plist 字典，保留键的原始顺序。
type PlistDict = Vec<(String, PlistValue)>;

/// 解析 plist XML 时所需的最小值模型。
#[derive(Debug, Clone)]
enum PlistValue {
    String(String),
    Array(Vec<PlistValue>),
    Dict(PlistDict),
}

impl PlistValue {
    fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(value) => Some(value),
            _ => None,
        }
    }

    fn as_dict(&self) -> Option<&PlistDict> {
        match self {
            Self::Dict(dict) => Some(dict),
            _ => None,
        }
    }
}

fn dict_get<'a>(dict: &'a PlistDict, key: &str) -> Option<&'a PlistValue> {
    dict.iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
}

fn xml_error(error: impl fmt::Display) -> ThemeError {
    ThemeError::Xml(error.to_string())
}

fn unexpected_element(context: &str, name: &[u8]) -> ThemeError {
    ThemeError::InvalidPlist(format!(
        "unexpected element `<{}>` inside <{context}>",
        String::from_utf8_lossy(name)
    ))
}

fn parse_plist(xml: &str) -> Result<PlistValue, ThemeError> {
    // 去掉 UTF-8 BOM，quick-xml 不会自动跳过字符串中的 BOM。
    let xml = xml.strip_prefix('\u{feff}').unwrap_or(xml);

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    reader.config_mut().expand_empty_elements = true;

    loop {
        match reader.read_event().map_err(xml_error)? {
            Event::Start(element) => match element.name().as_ref() {
                b"plist" => {
                    let value = parse_plist_body(&mut reader)?;
                    loop {
                        match reader.read_event().map_err(xml_error)? {
                            Event::Text(text) => {
                                let text = text.decode().map_err(xml_error)?;
                                if !text.trim().is_empty() {
                                    return Err(ThemeError::InvalidPlist(format!(
                                        "unexpected text after </plist>: {text:?}"
                                    )));
                                }
                            }
                            Event::Comment(_) => {}
                            Event::End(_) => return Ok(value),
                            Event::Eof => {
                                return Err(ThemeError::Xml("unclosed <plist> element".into()))
                            }
                            _ => {
                                return Err(ThemeError::InvalidPlist(
                                    "unexpected content after </plist>".into(),
                                ))
                            }
                        }
                    }
                }
                b"dict" => return parse_dict(&mut reader),
                name => {
                    return Err(ThemeError::InvalidPlist(format!(
                        "unexpected root element `<{}>`",
                        String::from_utf8_lossy(name)
                    )))
                }
            },
            Event::Eof => {
                return Err(ThemeError::InvalidPlist(
                    "document contains no <plist> element".into(),
                ))
            }
            Event::Text(text) => {
                let text = text.decode().map_err(xml_error)?;
                if !text.trim().is_empty() {
                    return Err(ThemeError::InvalidPlist(format!(
                        "unexpected text at document root: {text:?}"
                    )));
                }
            }
            _ => {}
        }
    }
}

fn parse_plist_body(reader: &mut Reader<&[u8]>) -> Result<PlistValue, ThemeError> {
    loop {
        match reader.read_event().map_err(xml_error)? {
            Event::Start(element) => match element.name().as_ref() {
                b"dict" => return parse_dict(reader),
                b"array" => return parse_array(reader),
                name => return Err(unexpected_element("plist", name)),
            },
            Event::End(_) => {
                return Err(ThemeError::InvalidPlist(
                    "<plist> does not contain a dictionary".into(),
                ))
            }
            Event::Eof => {
                return Err(ThemeError::InvalidPlist(
                    "unterminated <plist> element".into(),
                ))
            }
            Event::Text(text) => {
                let text = text.decode().map_err(xml_error)?;
                if !text.trim().is_empty() {
                    return Err(ThemeError::InvalidPlist(format!(
                        "unexpected text inside <plist>: {text:?}"
                    )));
                }
            }
            _ => {}
        }
    }
}

fn parse_dict(reader: &mut Reader<&[u8]>) -> Result<PlistValue, ThemeError> {
    let mut entries = Vec::new();

    loop {
        match reader.read_event().map_err(xml_error)? {
            Event::Start(element) => {
                if element.name().as_ref() != b"key" {
                    return Err(unexpected_element("dict", element.name().as_ref()));
                }
                let key = read_text(reader)?;
                let value = parse_value(reader)?;
                entries.push((key, value));
            }
            Event::End(_) => return Ok(PlistValue::Dict(entries)),
            Event::Eof => {
                return Err(ThemeError::InvalidPlist(
                    "unterminated <dict> element".into(),
                ))
            }
            Event::Text(text) => {
                let text = text.decode().map_err(xml_error)?;
                if !text.trim().is_empty() {
                    return Err(ThemeError::InvalidPlist(format!(
                        "unexpected text inside <dict>: {text:?}"
                    )));
                }
            }
            _ => {}
        }
    }
}

fn parse_array(reader: &mut Reader<&[u8]>) -> Result<PlistValue, ThemeError> {
    let mut items = Vec::new();

    loop {
        match reader.read_event().map_err(xml_error)? {
            Event::Start(element) => {
                items.push(parse_value_element(reader, element.name().as_ref())?);
            }
            Event::Empty(element) => {
                items.push(empty_value(element.name().as_ref())?);
            }
            Event::End(_) => return Ok(PlistValue::Array(items)),
            Event::Eof => {
                return Err(ThemeError::InvalidPlist(
                    "unterminated <array> element".into(),
                ))
            }
            Event::Text(text) => {
                let text = text.decode().map_err(xml_error)?;
                if !text.trim().is_empty() {
                    return Err(ThemeError::InvalidPlist(format!(
                        "unexpected text inside <array>: {text:?}"
                    )));
                }
            }
            _ => {}
        }
    }
}

fn parse_value(reader: &mut Reader<&[u8]>) -> Result<PlistValue, ThemeError> {
    loop {
        match reader.read_event().map_err(xml_error)? {
            Event::Start(element) => {
                return parse_value_element(reader, element.name().as_ref());
            }
            Event::Empty(element) => return empty_value(element.name().as_ref()),
            Event::Text(text) => {
                let text = text.decode().map_err(xml_error)?;
                if !text.trim().is_empty() {
                    return Err(ThemeError::InvalidPlist(format!(
                        "unexpected text where a plist value was expected: {text:?}"
                    )));
                }
            }
            Event::Comment(_) => {}
            Event::End(_) => {
                return Err(ThemeError::InvalidPlist(
                    "dictionary key is missing its value".into(),
                ))
            }
            Event::Eof => {
                return Err(ThemeError::InvalidPlist(
                    "unexpected end of document while reading a value".into(),
                ))
            }
            _ => {
                return Err(ThemeError::InvalidPlist(
                    "expected a plist value after <key>".into(),
                ))
            }
        }
    }
}

fn parse_value_element(reader: &mut Reader<&[u8]>, name: &[u8]) -> Result<PlistValue, ThemeError> {
    match name {
        b"dict" => parse_dict(reader),
        b"array" => parse_array(reader),
        b"string" => Ok(PlistValue::String(read_text(reader)?)),
        // 主题不会用到这些标量；读取并丢弃其文本内容即可。
        b"true" | b"false" | b"integer" | b"real" | b"date" | b"data" => {
            let _ = read_text(reader)?;
            Ok(PlistValue::String(String::new()))
        }
        _ => Err(unexpected_element("dict", name)),
    }
}

fn empty_value(name: &[u8]) -> Result<PlistValue, ThemeError> {
    match name {
        b"string" | b"true" | b"false" | b"integer" | b"real" | b"date" | b"data" => {
            Ok(PlistValue::String(String::new()))
        }
        b"dict" => Ok(PlistValue::Dict(Vec::new())),
        b"array" => Ok(PlistValue::Array(Vec::new())),
        _ => Err(unexpected_element("dict", name)),
    }
}

fn read_text(reader: &mut Reader<&[u8]>) -> Result<String, ThemeError> {
    let mut value = String::new();

    loop {
        match reader.read_event().map_err(xml_error)? {
            Event::Text(text) => {
                let text = text.decode().map_err(xml_error)?;
                value.push_str(&text);
            }
            Event::CData(text) => {
                let text = text.decode().map_err(xml_error)?;
                value.push_str(&text);
            }
            Event::GeneralRef(reference) => {
                let name = reference.decode().map_err(xml_error)?;
                value.push_str(&resolve_entity(&name)?);
            }
            Event::End(_) => return Ok(value),
            Event::Eof => return Err(ThemeError::InvalidPlist("unterminated text value".into())),
            Event::Comment(_) => {}
            Event::Start(_) | Event::Empty(_) => {
                return Err(ThemeError::InvalidPlist(
                    "unexpected nested element inside a text value".into(),
                ))
            }
            _ => {}
        }
    }
}

fn resolve_entity(name: &str) -> Result<String, ThemeError> {
    match name {
        "amp" => Ok("&".into()),
        "lt" => Ok("<".into()),
        "gt" => Ok(">".into()),
        "quot" => Ok("\"".into()),
        "apos" => Ok("'".into()),
        _ => {
            let code =
                if let Some(hex) = name.strip_prefix("#x").or_else(|| name.strip_prefix("#X")) {
                    u32::from_str_radix(hex, 16).ok()
                } else {
                    name.strip_prefix('#')
                        .and_then(|decimal| decimal.parse().ok())
                };

            code.and_then(char::from_u32)
                .map(|ch| ch.to_string())
                .ok_or_else(|| ThemeError::Xml(format!("unsupported entity reference `&{name};`")))
        }
    }
}

#[derive(Debug, Default)]
struct GlobalSettings {
    fg: Option<Color>,
    bg: Option<Color>,
    gutter: Option<Color>,
    selection: Option<Color>,
    line_highlight: Option<Color>,
}

fn parse_global_settings(dict: &PlistDict, global: &mut GlobalSettings) -> Result<(), ThemeError> {
    if let Some(color) = optional_color(dict, &["foreground"])? {
        global.fg = Some(color);
    }
    if let Some(color) = optional_color(dict, &["background"])? {
        global.bg = Some(color);
    }
    if let Some(color) = optional_color(dict, &["gutter", "gutterForeground"])? {
        global.gutter = Some(color);
    }
    if let Some(color) = optional_color(dict, &["selection"])? {
        global.selection = Some(color);
    }
    if let Some(color) = optional_color(dict, &["lineHighlight", "line-highlight"])? {
        global.line_highlight = Some(color);
    }
    Ok(())
}

#[derive(Debug, Default, Clone, Copy)]
struct PartialStyle {
    fg: Option<Color>,
    bg: Option<Color>,
    bold: bool,
    italic: bool,
    underline: bool,
}

impl PartialStyle {
    fn has_any(&self) -> bool {
        self.fg.is_some() || self.bg.is_some() || self.bold || self.italic || self.underline
    }
}

fn parse_scope_style(dict: &PlistDict) -> Result<PartialStyle, ThemeError> {
    let mut style = PartialStyle {
        fg: optional_color(dict, &["foreground"])?,
        bg: optional_color(dict, &["background"])?,
        ..Default::default()
    };

    if let Some(font_style) = dict_get(dict, "fontStyle").and_then(PlistValue::as_str) {
        for word in font_style.split_whitespace() {
            match word.to_ascii_lowercase().as_str() {
                "bold" => style.bold = true,
                "italic" => style.italic = true,
                "underline" => style.underline = true,
                _ => {}
            }
        }
    }

    Ok(style)
}

fn optional_color(dict: &PlistDict, keys: &[&str]) -> Result<Option<Color>, ThemeError> {
    for key in keys {
        let Some(value) = dict_get(dict, key).and_then(PlistValue::as_str) else {
            continue;
        };
        let value = value.trim();
        if value.is_empty() {
            continue;
        }

        return parse_color(value)
            .map(Some)
            .ok_or_else(|| ThemeError::InvalidColor(value.to_string()));
    }

    Ok(None)
}

/// 解析 TextMate 主题中的颜色值。
///
/// 支持 `#rgb`、`#rrggbb`、`#rgba` 与 `#rrggbbaa`。
fn parse_color(value: &str) -> Option<Color> {
    let value = value.trim();
    let digits = value.strip_prefix('#').unwrap_or(value);

    match digits.len() {
        3 | 6 => Color::from_hex(digits),
        4 => {
            let mut color = Color::from_hex(&digits[..3])?;
            color.a = hex_digit(digits.as_bytes()[3])? * 17;
            Some(color)
        }
        8 => {
            let mut color = Color::from_hex(&digits[..6])?;
            color.a = u8::from_str_radix(&digits[6..], 16).ok()?;
            Some(color)
        }
        _ => None,
    }
}

fn hex_digit(byte: u8) -> Option<u8> {
    (byte as char).to_digit(16).map(|digit| digit as u8)
}

fn apply_style(
    styles: &mut HashMap<HighlightKind, Style>,
    kind: HighlightKind,
    partial: PartialStyle,
    default_fg: Color,
) {
    let style = styles.entry(kind).or_insert_with(|| Style {
        fg: Some(default_fg),
        ..Default::default()
    });

    if let Some(fg) = partial.fg {
        style.fg = Some(fg);
    }
    if let Some(bg) = partial.bg {
        style.bg = Some(bg);
    }
    style.bold |= partial.bold;
    style.italic |= partial.italic;
    style.underline |= partial.underline;
}

/// 常见 TextMate scope 到 [`HighlightKind`] 的映射。
///
/// 匹配时选择最长（最具体）的 scope 前缀，例如 `keyword.operator`
/// 会映射到 [`HighlightKind::Operator`] 而不是 [`HighlightKind::Keyword`]。
const SCOPE_KINDS: &[(&str, HighlightKind)] = &[
    ("keyword.operator", HighlightKind::Operator),
    ("constant.numeric", HighlightKind::Number),
    ("constant.language", HighlightKind::Constant),
    ("constant.character", HighlightKind::Constant),
    ("entity.name.function", HighlightKind::Function),
    ("support.function", HighlightKind::Function),
    ("entity.name.type", HighlightKind::Type),
    ("entity.name.class", HighlightKind::Type),
    ("entity.name.struct", HighlightKind::Type),
    ("entity.name.tag", HighlightKind::Tag),
    ("entity.other.attribute-name", HighlightKind::Tag),
    ("support.type", HighlightKind::Type),
    ("support.class", HighlightKind::Type),
    ("storage.type", HighlightKind::Keyword),
    ("storage.modifier", HighlightKind::Keyword),
    ("variable", HighlightKind::Variable),
    ("comment", HighlightKind::Comment),
    ("string.regexp", HighlightKind::Regex),
    ("string", HighlightKind::String),
    ("keyword", HighlightKind::Keyword),
    ("punctuation", HighlightKind::Punctuation),
    ("invalid", HighlightKind::Invalid),
    ("text", HighlightKind::Text),
];

/// 把一个逗号分隔的 TextMate scope 选择器映射到零个或多个高亮类别。
fn kinds_for_scope(scope: &str) -> Vec<HighlightKind> {
    let mut kinds = Vec::new();

    for selector in scope.split(',') {
        let mut best: Option<(usize, HighlightKind)> = None;
        let mut excluded = false;

        for token in selector.split_whitespace() {
            if token == "-" {
                excluded = true;
                continue;
            }
            if excluded || token.starts_with('-') {
                excluded = false;
                continue;
            }

            for (needle, kind) in SCOPE_KINDS {
                if scope_atom_matches(token, needle) {
                    let specificity = needle.len();
                    if best.is_none_or(|(current, _)| specificity > current) {
                        best = Some((specificity, *kind));
                    }
                }
            }
        }

        if let Some((_, kind)) = best {
            if !kinds.contains(&kind) {
                kinds.push(kind);
            }
        }
    }

    kinds
}

fn scope_atom_matches(atom: &str, scope: &str) -> bool {
    if atom.eq_ignore_ascii_case(scope) {
        return true;
    }

    match atom.get(..scope.len()) {
        Some(prefix) => {
            prefix.eq_ignore_ascii_case(scope) && atom.as_bytes().get(scope.len()) == Some(&b'.')
        }
        None => false,
    }
}

/// 按比例把 `from` 混合到 `to`（`amount == 0` 时返回 `from`）。
fn mix(from: Color, to: Color, amount: f32) -> Color {
    let amount = amount.clamp(0.0, 1.0);
    let channel =
        |start: u8, end: u8| (start as f32 + (end as f32 - start as f32) * amount).round() as u8;

    Color::rgb(
        channel(from.r, to.r),
        channel(from.g, to.g),
        channel(from.b, to.b),
    )
}

fn contrasting_foreground(background: Color) -> Color {
    if background.luminance() > 0.5 {
        Color::rgb(31, 31, 31)
    } else {
        Color::rgb(204, 204, 204)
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
            HighlightKind::Regex,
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

    #[test]
    fn parses_short_and_long_colors() {
        assert_eq!(parse_color("#abc"), Some(Color::rgb(170, 187, 204)));
        assert_eq!(parse_color("#FF8000"), Some(Color::rgb(255, 128, 0)));

        let color = parse_color("#11223344").expect("eight-digit color");
        assert_eq!(
            (color.r, color.g, color.b, color.a),
            (0x11, 0x22, 0x33, 0x44)
        );
    }

    #[test]
    fn maps_specific_scopes_before_generic_ones() {
        assert_eq!(
            kinds_for_scope("keyword.operator"),
            vec![HighlightKind::Operator]
        );
        assert_eq!(
            kinds_for_scope("keyword.control"),
            vec![HighlightKind::Keyword]
        );
        assert_eq!(
            kinds_for_scope("constant.numeric, constant.language"),
            vec![HighlightKind::Number, HighlightKind::Constant]
        );
        assert_eq!(
            kinds_for_scope("comment - punctuation.definition.comment"),
            vec![HighlightKind::Comment]
        );
        assert!(kinds_for_scope("meta.function").is_empty());
    }
}
