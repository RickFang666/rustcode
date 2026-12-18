//! 工作区基础设施：JSONC 设置解析、快捷键映射、文件监视。
//!
//! 设置与快捷键都尽量兼容 VSCode 的文件格式，方便用户直接迁移配置。

pub mod keybindings;
pub mod settings;
pub mod watcher;

pub use keybindings::{Keybinding, Keymap};
pub use settings::{EditorSettings, Settings, WorkbenchSettings};
pub use watcher::{FileEvent, Watcher};

/// 去掉 JSONC 中的注释与尾逗号，得到可被 `serde_json` 解析的纯 JSON。
pub mod jsonc {
    /// 解析 JSONC 文本为 [`serde_json::Value`]。
    pub fn parse(input: &str) -> Result<serde_json::Value, serde_json::Error> {
        serde_json::from_str(&strip(input))
    }

    /// 去除 `//`、`/* */` 注释与尾逗号。
    pub fn strip(input: &str) -> String {
        let bytes = input.as_bytes();
        let mut out = String::with_capacity(input.len());
        let mut i = 0usize;
        let mut in_string = false;
        let mut escaped = false;

        while i < bytes.len() {
            let b = bytes[i];

            if in_string {
                out.push(b as char);
                if escaped {
                    escaped = false;
                } else if b == b'\\' {
                    escaped = true;
                } else if b == b'"' {
                    in_string = false;
                }
                i += 1;
                continue;
            }

            if b == b'"' {
                in_string = true;
                out.push('"');
                i += 1;
                continue;
            }

            if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }

            if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
                i += 2;
                while i < bytes.len() && !(bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/')) {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
                continue;
            }

            out.push(b as char);
            i += 1;
        }

        strip_trailing_commas(&out)
    }

    /// 删除 `]`、`}` 之前的尾逗号。
    fn strip_trailing_commas(json: &str) -> String {
        let bytes = json.as_bytes();
        let mut out = String::with_capacity(json.len());
        let mut pending_comma = false;

        for &b in bytes {
            match b {
                b',' => pending_comma = true,
                b' ' | b'\t' | b'\r' | b'\n' if pending_comma => {}
                b']' | b'}' => {
                    pending_comma = false;
                    out.push(b as char);
                }
                _ => {
                    if pending_comma {
                        out.push(',');
                        pending_comma = false;
                    }
                    out.push(b as char);
                }
            }
        }
        if pending_comma {
            out.push(',');
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::jsonc;
    use serde_json::json;

    #[test]
    fn strips_comments_and_trailing_commas() {
        let src = r#"{
            // 编辑器字号
            "editor": { "fontSize": 14, /* 块注释 */ "tabSize": 4, },
            "workbench": { "colorTheme": "Dark+", },
        }"#;
        let value = jsonc::parse(src).unwrap();
        assert_eq!(value["editor"]["fontSize"], json!(14));
        assert_eq!(value["workbench"]["colorTheme"], json!("Dark+"));
    }

    #[test]
    fn keeps_comment_markers_inside_strings() {
        let value = jsonc::parse(r#"{"url": "https://example.com/a", "s": "/* not a comment */"}"#)
            .unwrap();
        assert_eq!(value["url"], json!("https://example.com/a"));
        assert_eq!(value["s"], json!("/* not a comment */"));
    }
}
