//! `.tmTheme` 导入的集成测试。

use rc_syntax::HighlightKind;
use rc_ui::style::{Color, Style};
use rc_ui::theme::{Theme, ThemeError};

const MONOKAI: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>name</key>
    <string>Monokai &amp; Test</string>
    <key>settings</key>
    <array>
        <dict>
            <key>settings</key>
            <dict>
                <key>background</key>
                <string>#272822</string>
                <key>foreground</key>
                <string>#F8F8F2</string>
                <key>gutter</key>
                <string>#908C81</string>
                <key>lineHighlight</key>
                <string>#3E3D32</string>
                <key>selection</key>
                <string>#49483E</string>
            </dict>
        </dict>
        <dict>
            <key>name</key>
            <string>Comment</string>
            <key>scope</key>
            <string>comment</string>
            <key>settings</key>
            <dict>
                <key>fontStyle</key>
                <string>italic</string>
                <key>foreground</key>
                <string>#75715E</string>
            </dict>
        </dict>
        <dict>
            <key>name</key>
            <string>String</string>
            <key>scope</key>
            <string>string</string>
            <key>settings</key>
            <dict>
                <key>foreground</key>
                <string>#E6DB74</string>
            </dict>
        </dict>
        <dict>
            <key>name</key>
            <string>Keyword</string>
            <key>scope</key>
            <string>keyword</string>
            <key>settings</key>
            <dict>
                <key>fontStyle</key>
                <string>bold</string>
                <key>foreground</key>
                <string>#F92672</string>
            </dict>
        </dict>
        <dict>
            <key>name</key>
            <string>Function</string>
            <key>scope</key>
            <string>entity.name.function</string>
            <key>settings</key>
            <dict>
                <key>foreground</key>
                <string>#A6E22E</string>
            </dict>
        </dict>
        <dict>
            <key>name</key>
            <string>Type</string>
            <key>scope</key>
            <string>entity.name.type, support.type</string>
            <key>settings</key>
            <dict>
                <key>foreground</key>
                <string>#66D9EF</string>
            </dict>
        </dict>
        <dict>
            <key>name</key>
            <string>Variable</string>
            <key>scope</key>
            <string>variable</string>
            <key>settings</key>
            <dict>
                <key>foreground</key>
                <string>#9CDCFE</string>
            </dict>
        </dict>
        <dict>
            <key>name</key>
            <string>Number</string>
            <key>scope</key>
            <string>constant.numeric, constant.language</string>
            <key>settings</key>
            <dict>
                <key>foreground</key>
                <string>#AE81FF</string>
            </dict>
        </dict>
        <dict>
            <key>name</key>
            <string>Operator</string>
            <key>scope</key>
            <string>keyword.operator</string>
            <key>settings</key>
            <dict>
                <key>foreground</key>
                <string>#F92672</string>
            </dict>
        </dict>
        <dict>
            <key>name</key>
            <string>Punctuation</string>
            <key>scope</key>
            <string>punctuation.definition.comment</string>
            <key>settings</key>
            <dict>
                <key>foreground</key>
                <string>#F8F8F2</string>
            </dict>
        </dict>
        <dict>
            <key>name</key>
            <string>Invalid</string>
            <key>scope</key>
            <string>invalid</string>
            <key>settings</key>
            <dict>
                <key>fontStyle</key>
                <string>bold italic</string>
                <key>foreground</key>
                <string>#F44747</string>
            </dict>
        </dict>
    </array>
</dict>
</plist>"#;

fn imported_theme() -> Theme {
    Theme::from_tmtheme(MONOKAI).expect("inline .tmTheme fixture should parse")
}

#[test]
fn preserves_name_and_global_settings() {
    let theme = imported_theme();

    assert_eq!(theme.name, "Monokai & Test");
    assert_eq!(theme.editor_bg, Color::rgb(0x27, 0x28, 0x22));
    assert_eq!(theme.default_fg, Color::rgb(0xF8, 0xF8, 0xF2));
    assert_eq!(theme.gutter_fg, Color::rgb(0x90, 0x8C, 0x81));
    assert_eq!(theme.cursor_line_bg, Color::rgb(0x3E, 0x3D, 0x32));
    assert_eq!(theme.selection_bg, Color::rgb(0x49, 0x48, 0x3E));
}

#[test]
fn maps_scope_settings_to_highlight_kinds() {
    let theme = imported_theme();

    assert_eq!(
        theme.style(HighlightKind::Comment),
        Style {
            fg: Some(Color::rgb(0x75, 0x71, 0x5E)),
            bg: None,
            bold: false,
            italic: true,
            underline: false,
        }
    );
    assert_eq!(
        theme.style(HighlightKind::String).fg,
        Some(Color::rgb(0xE6, 0xDB, 0x74))
    );
    assert_eq!(
        theme.style(HighlightKind::Keyword),
        Style {
            fg: Some(Color::rgb(0xF9, 0x26, 0x72)),
            bg: None,
            bold: true,
            italic: false,
            underline: false,
        }
    );
    assert_eq!(
        theme.style(HighlightKind::Function).fg,
        Some(Color::rgb(0xA6, 0xE2, 0x2E))
    );
    assert_eq!(
        theme.style(HighlightKind::Type).fg,
        Some(Color::rgb(0x66, 0xD9, 0xEF))
    );
    assert_eq!(
        theme.style(HighlightKind::Variable).fg,
        Some(Color::rgb(0x9C, 0xDC, 0xFE))
    );
    assert_eq!(
        theme.style(HighlightKind::Number).fg,
        Some(Color::rgb(0xAE, 0x81, 0xFF))
    );
    assert_eq!(
        theme.style(HighlightKind::Constant).fg,
        Some(Color::rgb(0xAE, 0x81, 0xFF))
    );
    assert_eq!(
        theme.style(HighlightKind::Punctuation).fg,
        Some(Color::rgb(0xF8, 0xF8, 0xF2))
    );

    let invalid = theme.style(HighlightKind::Invalid);
    assert_eq!(invalid.fg, Some(Color::rgb(0xF4, 0x47, 0x47)));
    assert!(invalid.bold);
    assert!(invalid.italic);
}

#[test]
fn specific_scope_wins_over_generic_scope() {
    let theme = imported_theme();

    // `keyword.operator` must not inherit the bold `keyword` style.
    let operator = theme.style(HighlightKind::Operator);
    assert_eq!(operator.fg, Some(Color::rgb(0xF9, 0x26, 0x72)));
    assert!(!operator.bold);
}

#[test]
fn unmapped_kinds_fall_back_to_default_foreground() {
    let theme = imported_theme();

    assert_eq!(theme.style(HighlightKind::Text).fg, Some(theme.default_fg));
    assert_eq!(theme.style(HighlightKind::Tag).fg, Some(theme.default_fg));
}

#[test]
fn rejects_invalid_xml() {
    let error = Theme::from_tmtheme("<plist><dict><key>name</key><string>broken</string></dict>")
        .expect_err("unclosed XML should fail");

    assert!(matches!(error, ThemeError::Xml(_)), "got {error:?}");
    assert!(error.to_string().contains("XML"), "got {error}");
}

#[test]
fn rejects_invalid_color() {
    let error = Theme::from_tmtheme(
        r#"<plist><dict><key>settings</key><array><dict><key>settings</key><dict>
            <key>background</key><string>not-a-color</string>
        </dict></dict></array></dict></plist>"#,
    )
    .expect_err("invalid color should fail");

    assert_eq!(error, ThemeError::InvalidColor("not-a-color".into()));
    assert!(error.to_string().contains("not-a-color"), "got {error}");
}

#[test]
fn rejects_missing_settings() {
    let error = Theme::from_tmtheme(
        r#"<plist><dict><key>name</key><string>No Settings</string></dict></plist>"#,
    )
    .expect_err("theme without settings should fail");

    assert!(
        matches!(error, ThemeError::InvalidPlist(_)),
        "got {error:?}"
    );
}
