//! 工作区基础设施：JSONC 设置解析、快捷键映射、文件监视。
//!
//! 设置与快捷键都尽量兼容 VSCode 的文件格式，方便用户直接迁移配置。

pub mod file_ops;
pub mod keybindings;
pub mod lsp;
pub mod problem_matchers;
pub mod settings;
pub mod tasks;
pub mod toolchain;
pub mod watcher;

pub use file_ops::{
    copy_across_roots, move_across_roots, CrossRootCopy, FileOpError, FileOperations,
};
pub use keybindings::{Chord, ConditionContext, Keybinding, Keymap};
pub use lsp::{LanguageServerConfig, LanguageServerRegistry, LspConfigError};
pub use problem_matchers::{ProblemMatcherRegistration, ProblemMatcherRegistry};
pub use settings::{EditorSettings, Settings, WorkbenchSettings};
pub use tasks::{
    load_task_inputs, load_tasks, load_tasks_for_platform, load_tasks_for_platform_with_registry,
    load_tasks_with_registry, parse_task_inputs, parse_tasks_for_platform,
    parse_tasks_for_platform_with_registry, parse_tasks_with_registry, BaseProblemMatcher,
    CustomProblemMatcher, ProblemBackgroundMatcher, ProblemFileLocation, ProblemPattern,
    TaskDefinition, TaskDependsOrder, TaskExecution, TaskGroup, TaskInput, TaskInputKind,
    TaskInputOption, TaskOptions, TaskPresentation, TaskProblemMatcher,
};
pub use toolchain::{
    detect_toolchain, install_rust_analyzer, DetectOptions, InstallSummary, RustAnalyzerSource,
    RustAnalyzerStatus, ToolStatus, ToolchainError, ToolchainReport,
};
pub use watcher::{FileEvent, Watcher};

/// 去掉 JSONC 中的注释与尾逗号，得到可被 `serde_json` 解析的纯 JSON。
pub mod jsonc {
    /// 解析 JSONC 文本为 serde_json::Value。
    pub fn parse(input: &str) -> Result<serde_json::Value, serde_json::Error> {
        serde_json::from_str(&strip(input))
    }

    /// 去除注释与尾逗号。
    ///
    /// 直接复制 UTF-8 字节，且只在字符串外处理语法，
    /// 因而不会破坏中文，也不会误改字符串内容。
    pub fn strip(input: &str) -> String {
        let input = input.strip_prefix('\u{feff}').unwrap_or(input);
        let bytes = input.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0usize;
        let mut in_string = false;
        let mut escaped = false;

        while i < bytes.len() {
            let b = bytes[i];

            if in_string {
                out.push(b);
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

            match b {
                b'"' => {
                    in_string = true;
                    out.push(b);
                    i += 1;
                }
                b'/' if bytes.get(i + 1) == Some(&b'/') => {
                    i += 2;
                    while i < bytes.len() && bytes[i] != b'\n' {
                        i += 1;
                    }
                }
                b'/' if bytes.get(i + 1) == Some(&b'*') => {
                    i += 2;
                    while i < bytes.len() && !(bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/'))
                    {
                        i += 1;
                    }
                    i = (i + 2).min(bytes.len());
                }
                b',' => {
                    if matches!(next_code_byte(bytes, i + 1), Some(b']' | b'}')) {
                        i += 1;
                    } else {
                        out.push(b);
                        i += 1;
                    }
                }
                _ => {
                    out.push(b);
                    i += 1;
                }
            }
        }

        String::from_utf8(out).expect("stripping JSONC preserves valid UTF-8")
    }

    /// 跳过空白和注释，返回下一个有效 token 的首字节。
    fn next_code_byte(bytes: &[u8], mut i: usize) -> Option<u8> {
        loop {
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if bytes.get(i) == Some(&b'/') && bytes.get(i + 1) == Some(&b'/') {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if bytes.get(i) == Some(&b'/') && bytes.get(i + 1) == Some(&b'*') {
                i += 2;
                while i < bytes.len() && !(bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/')) {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
                continue;
            }
            return bytes.get(i).copied();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::jsonc;
    use serde_json::json;

    #[test]
    fn strips_utf8_bom_before_json() {
        let value = jsonc::parse("\u{feff}{\"enabled\": true}").unwrap();
        assert_eq!(value["enabled"], json!(true));
    }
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
    fn preserves_unicode_and_commas_inside_strings() {
        let src = r#"{
            "workbench": { "colorTheme": "中文 深色", },
            "note": "a,} // 仍属于字符串",
            "array": [1, 2, /* 尾逗号前的注释 */],
        }"#;
        let value = jsonc::parse(src).unwrap();
        assert_eq!(value["workbench"]["colorTheme"], json!("中文 深色"));
        assert_eq!(value["note"], json!("a,} // 仍属于字符串"));
        assert_eq!(value["array"], json!([1, 2]));
    }

    #[test]
    fn keeps_comment_markers_inside_strings() {
        let value = jsonc::parse(r#"{"url": "https://example.com/a", "s": "/* not a comment */"}"#)
            .unwrap();
        assert_eq!(value["url"], json!("https://example.com/a"));
        assert_eq!(value["s"], json!("/* not a comment */"));
    }
}
