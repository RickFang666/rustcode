//! 扩展清单（`package.json` 的兼容子集）。

use std::path::{Component, Path};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::snippets::{MAX_SNIPPET_FILES_PER_EXTENSION, SNIPPETS_FILE_EXTENSION};

/// 扩展权限声明。默认无权限，安装时向用户展示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Permission {
    /// 读取工作区文件。
    #[serde(rename = "fs.read")]
    FsRead,
    /// 写入工作区文件。
    #[serde(rename = "fs.write")]
    FsWrite,
    /// 启动子进程。
    #[serde(rename = "process.spawn")]
    ProcessSpawn,
    /// 访问网络。
    #[serde(rename = "net")]
    Net,
}

impl Permission {
    pub fn as_str(self) -> &'static str {
        match self {
            Permission::FsRead => "fs.read",
            Permission::FsWrite => "fs.write",
            Permission::ProcessSpawn => "process.spawn",
            Permission::Net => "net",
        }
    }
}

/// `contributes.commands` 中的一项命令贡献。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandContribution {
    pub command: String,
    pub title: String,
    pub category: Option<String>,
}

impl CommandContribution {
    /// 命令面板中展示的标题（带可选分类前缀）。
    pub fn display_title(&self) -> String {
        match self
            .category
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
        {
            Some(category) => format!("{category}: {}", self.title),
            None => self.title.clone(),
        }
    }
}

/// `contributes.languages` 中声明的语言关联。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageContribution {
    pub id: String,
    pub aliases: Vec<String>,
    pub extensions: Vec<String>,
    pub filenames: Vec<String>,
    /// Optional regex matched only against the first line when no filename or
    /// extension association matches.
    pub first_line: Option<String>,
    /// Optional relative path to a language-configuration JSON file.
    pub configuration: Option<String>,
}

impl LanguageContribution {
    pub fn display_name(&self) -> &str {
        self.aliases
            .first()
            .map(String::as_str)
            .filter(|alias| !alias.is_empty())
            .unwrap_or(&self.id)
    }

    pub fn matches_filename(&self, filename: &str) -> bool {
        self.filenames.iter().any(|candidate| {
            if cfg!(windows) {
                candidate.eq_ignore_ascii_case(filename)
            } else {
                candidate == filename
            }
        })
    }

    pub fn matches_extension(&self, extension: &str) -> bool {
        let normalized = normalize_language_extension(extension);
        !normalized.is_empty()
            && self
                .extensions
                .iter()
                .any(|candidate| candidate == &normalized)
    }

    /// Longest matching suffix from this contribution's normalized extensions
    /// (for example `.tar.gz` beats `.gz`). Matching is ASCII-case-insensitive
    /// like VS Code's `endsWithIgnoreCase` filename check.
    pub fn matching_extension_len(&self, filename: &str) -> Option<usize> {
        let filename = filename.to_ascii_lowercase();
        self.extensions
            .iter()
            .filter(|candidate| filename.ends_with(candidate.as_str()))
            .map(String::len)
            .max()
    }
}

/// `contributes.snippets` 中的一项片段文件贡献。
/// `language` 为空时路径必须是 `.code-snippets` 文件，并通过片段自身的 `scope` 选择语言。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnippetContribution {
    pub language: Option<String>,
    pub path: String,
}

/// 扩展配置项在设置 UI 中使用的控件种类与范围。
#[derive(Debug, Clone, PartialEq)]
pub enum ConfigurationValueKind {
    Bool,
    Integer { min: i64, max: i64 },
    Number { min: f64, max: f64, step: f64 },
    String,
    Choice(Vec<String>),
}

/// `contributes.configuration` 中的一项配置属性。
#[derive(Debug, Clone, PartialEq)]
pub struct ConfigurationPropertyContribution {
    pub key: String,
    pub label: String,
    pub description: String,
    pub category: String,
    pub default: Value,
    pub kind: ConfigurationValueKind,
}

/// `contributes.menus.<menuId>` 中的一项菜单贡献。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuEntryContribution {
    pub command: String,
    pub when_expr: Option<String>,
    pub group: Option<String>,
}

/// `contributes.keybindings` 中按当前平台解析后的默认快捷键。
#[derive(Debug, Clone, PartialEq)]
pub struct KeybindingContribution {
    pub key: String,
    pub command: String,
    pub when_expr: Option<String>,
    pub args: Option<Value>,
}

/// 扩展清单。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtensionManifest {
    pub name: String,
    pub version: String,
    #[serde(default, rename = "displayName", alias = "display_name")]
    pub display_name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    /// 版本约束，例如 `{"rustcode": "^0.1"}`。
    #[serde(default)]
    pub engines: Value,
    #[serde(default, rename = "activationEvents", alias = "activation_events")]
    pub activation_events: Vec<String>,
    /// 贡献点（commands、menus、languages…），原样保存以便后续解析。
    #[serde(default)]
    pub contributes: Value,
    /// WASM 入口（或开发期 `.wat`），例如 `./hello.wasm`；不允许 WASI 依赖。
    #[serde(default)]
    pub main: Option<String>,
    /// 权限声明。
    #[serde(default)]
    pub permissions: Vec<Permission>,
}

impl ExtensionManifest {
    /// 从 JSON 文本解析。
    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }

    /// 从扩展目录加载 `package.json`。
    pub fn load(dir: &Path) -> Result<Self, std::io::Error> {
        let path = dir.join("package.json");
        let text = std::fs::read_to_string(&path)?;
        Self::from_json(&text).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }

    /// 清单中声明的命令 id 列表。
    pub fn contributed_commands(&self) -> Vec<String> {
        self.command_contributions()
            .into_iter()
            .map(|command| command.command)
            .collect()
    }

    /// 解析 `contributes.commands`，保留 VSCode 的 `title` / `category` 语义。
    pub fn command_contributions(&self) -> Vec<CommandContribution> {
        let mut out = Vec::new();
        if let Some(commands) = self.contributes.get("commands").and_then(Value::as_array) {
            for cmd in commands {
                let Some(id) = cmd.get("command").and_then(Value::as_str) else {
                    continue;
                };
                let title = cmd
                    .get("title")
                    .and_then(Value::as_str)
                    .filter(|title| !title.trim().is_empty())
                    .unwrap_or(id)
                    .to_string();
                let category = cmd
                    .get("category")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|category| !category.is_empty())
                    .map(ToOwned::to_owned);
                out.push(CommandContribution {
                    command: id.to_string(),
                    title,
                    category,
                });
            }
        }
        out
    }

    /// `contributes.problemPatterns` 的原始声明，由工作区任务层解析命名 pattern。
    pub fn problem_pattern_contributions(&self) -> &[Value] {
        self.contributes
            .get("problemPatterns")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// `contributes.problemMatchers` 的原始声明，由工作区任务层解析命名 matcher。
    pub fn problem_matcher_contributions(&self) -> &[Value] {
        self.contributes
            .get("problemMatchers")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// 解析 `contributes.languages` 的语言 id、别名、扩展名与精确文件名关联。
    /// 缺少 id 或没有任何文件关联的条目仍保留 id/别名供显示，但不参与路径匹配。
    pub fn language_contributions(&self) -> Vec<LanguageContribution> {
        let mut out = Vec::new();
        let Some(languages) = self.contributes.get("languages").and_then(Value::as_array) else {
            return out;
        };
        for item in languages {
            let Some(id) = item
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
            else {
                continue;
            };
            let aliases = string_array(item.get("aliases"));
            let extensions = string_array(item.get("extensions"))
                .into_iter()
                .map(|extension| normalize_language_extension(&extension))
                .filter(|extension| !extension.is_empty())
                .collect();
            let filenames = string_array(item.get("filenames"));
            let first_line = item
                .get("firstLine")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|pattern| !pattern.is_empty() && pattern.chars().count() <= 1_024)
                .map(ToOwned::to_owned);
            let configuration = item
                .get("configuration")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|path| is_portable_relative_path(path))
                .map(ToOwned::to_owned);
            out.push(LanguageContribution {
                id: id.to_string(),
                aliases,
                extensions,
                filenames,
                first_line,
                configuration,
            });
        }
        out
    }

    /// 解析 `contributes.snippets`：相对路径、可选固定语言；
    /// 固定语言时忽略文件内 `scope`，省略语言时只接受 `.code-snippets`。
    /// 空路径、绝对路径、父目录穿越与非法条目被忽略，每扩展最多 64 个文件。
    pub fn snippet_contributions(&self) -> Vec<SnippetContribution> {
        let mut out = Vec::new();
        let Some(items) = self.contributes.get("snippets").and_then(Value::as_array) else {
            return out;
        };
        for item in items {
            let Some(raw_path) = item.get("path").and_then(Value::as_str) else {
                continue;
            };
            let path = raw_path.trim();
            if !is_portable_relative_path(path) {
                continue;
            }
            let language = match item.get("language") {
                None | Some(Value::Null) => None,
                Some(Value::String(language)) => {
                    let language = language.trim();
                    (!language.is_empty()).then(|| language.to_string())
                }
                Some(_) => continue,
            };
            if language.is_none() && !path.ends_with(SNIPPETS_FILE_EXTENSION) {
                continue;
            }
            out.push(SnippetContribution {
                language,
                path: path.to_string(),
            });
            if out.len() >= MAX_SNIPPET_FILES_PER_EXTENSION {
                break;
            }
        }
        out
    }

    /// 解析 `contributes.configuration`（对象或对象数组），展开所有 `properties`。
    /// 仅支持设置 UI 能安全编辑的 boolean / integer / number / string / string enum；
    /// array/object 或无有效类型的属性忽略。
    pub fn configuration_contributions(&self) -> Vec<ConfigurationPropertyContribution> {
        let Some(configuration) = self.contributes.get("configuration") else {
            return Vec::new();
        };
        let sections: Vec<&Value> = if let Some(array) = configuration.as_array() {
            array.iter().collect()
        } else if configuration.is_object() {
            vec![configuration]
        } else {
            return Vec::new();
        };
        let default_category = format!(
            "扩展: {}",
            self.display_name
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .unwrap_or(&self.name)
        );
        let mut out = Vec::new();
        for section in sections {
            let category = section
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|title| !title.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| default_category.clone());
            let Some(properties) = section.get("properties").and_then(Value::as_object) else {
                continue;
            };
            for (key, schema) in properties {
                let key = key.trim();
                if key.is_empty() || !schema.is_object() {
                    continue;
                }
                let enum_choices: Vec<String> = schema
                    .get("enum")
                    .and_then(Value::as_array)
                    .map(|values| {
                        values
                            .iter()
                            .filter_map(Value::as_str)
                            .map(ToOwned::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                let kind = if !enum_choices.is_empty()
                    && schema
                        .get("enum")
                        .and_then(Value::as_array)
                        .is_some_and(|values| values.iter().all(Value::is_string))
                {
                    ConfigurationValueKind::Choice(enum_choices)
                } else {
                    match schema.get("type").and_then(Value::as_str) {
                        Some("boolean") => ConfigurationValueKind::Bool,
                        Some("integer") => ConfigurationValueKind::Integer {
                            min: schema
                                .get("minimum")
                                .and_then(Value::as_f64)
                                .map(|value| value.ceil() as i64)
                                .unwrap_or(-1_000_000_000),
                            max: schema
                                .get("maximum")
                                .and_then(Value::as_f64)
                                .map(|value| value.floor() as i64)
                                .unwrap_or(1_000_000_000),
                        },
                        Some("number") => ConfigurationValueKind::Number {
                            min: schema
                                .get("minimum")
                                .and_then(Value::as_f64)
                                .unwrap_or(-1_000_000_000.0),
                            max: schema
                                .get("maximum")
                                .and_then(Value::as_f64)
                                .unwrap_or(1_000_000_000.0),
                            step: schema
                                .get("multipleOf")
                                .and_then(Value::as_f64)
                                .filter(|step| *step > 0.0)
                                .unwrap_or(1.0),
                        },
                        Some("string") => ConfigurationValueKind::String,
                        _ => continue,
                    }
                };
                let default = schema.get("default").cloned().unwrap_or(match &kind {
                    ConfigurationValueKind::Bool => Value::Bool(false),
                    ConfigurationValueKind::Integer { .. } => Value::from(0),
                    ConfigurationValueKind::Number { .. } => {
                        serde_json::Number::from_f64(0.0).map_or(Value::Null, Value::Number)
                    }
                    ConfigurationValueKind::String => Value::String(String::new()),
                    ConfigurationValueKind::Choice(choices) => choices
                        .first()
                        .cloned()
                        .map(Value::String)
                        .unwrap_or(Value::Null),
                });
                let description = schema
                    .get("markdownDescription")
                    .and_then(Value::as_str)
                    .or_else(|| schema.get("description").and_then(Value::as_str))
                    .map(str::trim)
                    .unwrap_or("")
                    .to_string();
                let label = schema
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|title| !title.is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| {
                        key.rsplit('.')
                            .next()
                            .filter(|segment| !segment.is_empty())
                            .unwrap_or(key)
                            .to_string()
                    });
                out.push(ConfigurationPropertyContribution {
                    key: key.to_string(),
                    label,
                    description,
                    category: category.clone(),
                    default,
                    kind,
                });
            }
        }
        out
    }

    /// 解析某个菜单 id 下的 `contributes.menus` 项；缺少命令的条目忽略。
    pub fn menu_contributions(&self, menu_id: &str) -> Vec<MenuEntryContribution> {
        let mut out = Vec::new();
        let Some(items) = self
            .contributes
            .get("menus")
            .and_then(|menus| menus.get(menu_id))
            .and_then(Value::as_array)
        else {
            return out;
        };
        for item in items {
            let Some(command) = item
                .get("command")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|command| !command.is_empty())
            else {
                continue;
            };
            let when_expr = item
                .get("when")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|when| !when.is_empty())
                .map(ToOwned::to_owned);
            let group = item
                .get("group")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|group| !group.is_empty())
                .map(ToOwned::to_owned);
            out.push(MenuEntryContribution {
                command: command.to_string(),
                when_expr,
                group,
            });
        }
        out
    }

    /// 解析 `contributes.keybindings`，按平台覆盖（`win`/`mac`/`linux`）
    /// 选择键位并回退到通用 `key`；缺少命令或有效键位的条目被忽略。
    pub fn keybinding_contributions(&self) -> Vec<KeybindingContribution> {
        let mut out = Vec::new();
        let Some(items) = self
            .contributes
            .get("keybindings")
            .and_then(Value::as_array)
        else {
            return out;
        };
        for item in items {
            let Some(command) = item
                .get("command")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|command| !command.is_empty())
            else {
                continue;
            };
            let Some(key) = platform_keybinding_key(item) else {
                continue;
            };
            let when_expr = item
                .get("when")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|when| !when.is_empty())
                .map(ToOwned::to_owned);
            out.push(KeybindingContribution {
                key: key.to_string(),
                command: command.to_string(),
                when_expr,
                args: item.get("args").cloned(),
            });
        }
        out
    }

    /// 检查清单是否贡献了指定命令。
    pub fn has_command(&self, id: &str) -> bool {
        self.contributes
            .get("commands")
            .and_then(Value::as_array)
            .is_some_and(|commands| {
                commands
                    .iter()
                    .any(|cmd| cmd.get("command").and_then(Value::as_str) == Some(id))
            })
    }

    /// 指定命令在命令面板中的展示标题。
    pub fn command_display_title(&self, id: &str) -> Option<String> {
        self.command_contributions()
            .into_iter()
            .find(|command| command.command == id)
            .map(|command| command.display_title())
    }

    /// 是否声明了某个权限。
    pub fn has_permission(&self, permission: Permission) -> bool {
        self.permissions.contains(&permission)
    }

    /// 检查 engines.rustcode 是否兼容当前版本（当前只做粗略的 `^x.y` 判断）。
    pub fn check_compatibility(&self, current: &str) -> Result<(), super::ExtensionError> {
        let Some(required) = self.engines.get("rustcode").and_then(Value::as_str) else {
            return Ok(());
        };
        let Some(required) = semver_lite::Requirement::parse(required) else {
            return Ok(());
        };
        if required.matches(current) {
            Ok(())
        } else {
            Err(super::ExtensionError::Incompatible(
                self.name.clone(),
                required.to_string(),
            ))
        }
    }
}

fn platform_keybinding_key(item: &Value) -> Option<&str> {
    let platform = if cfg!(target_os = "windows") {
        "win"
    } else if cfg!(target_os = "macos") {
        "mac"
    } else {
        "linux"
    };
    item.get(platform)
        .and_then(Value::as_str)
        .or_else(|| item.get("key").and_then(Value::as_str))
        .map(str::trim)
        .filter(|key| !key.is_empty())
}

fn string_array(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn is_portable_relative_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    if path.is_empty()
        || path.starts_with('/')
        || path.starts_with('\\')
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
        || path.split(['/', '\\']).any(|part| part == "..")
    {
        return false;
    }
    let parsed = Path::new(path);
    !parsed.is_absolute()
        && !parsed.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
}

fn normalize_language_extension(extension: &str) -> String {
    let trimmed = extension.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        String::new()
    } else if trimmed.starts_with('.') {
        trimmed
    } else {
        format!(".{trimmed}")
    }
}

/// 极简 semver 匹配（只覆盖 `^x.y.z`），避免引入额外依赖。
mod semver_lite {
    pub struct Requirement {
        raw: String,
        major: u64,
        minor: Option<u64>,
    }

    impl Requirement {
        pub fn parse(input: &str) -> Option<Self> {
            let raw = input.trim();
            let body = raw
                .strip_prefix('^')
                .or_else(|| raw.strip_prefix('='))
                .unwrap_or(raw);
            let mut parts = body.split('.');
            let major: u64 = parts.next()?.trim().parse().ok()?;
            let minor: Option<u64> = parts.next().and_then(|p| p.trim().parse().ok());
            Some(Self {
                raw: raw.to_string(),
                major,
                minor,
            })
        }

        pub fn matches(&self, version: &str) -> bool {
            let version = version.trim();
            if version == "*" || self.raw == "*" {
                return true;
            }
            let mut parts = version.split(['.', '-']);
            let Ok(major) = parts.next().unwrap_or("0").parse::<u64>() else {
                return false;
            };
            let Ok(minor) = parts.next().unwrap_or("0").parse::<u64>() else {
                return false;
            };
            match self.minor {
                // ^0.1 表示 >=0.1.0 <0.2.0
                Some(min) if self.major == 0 => major == 0 && minor == min,
                // ^1.2 表示 >=1.2.0 <2.0.0
                Some(min) => self.major == major && minor >= min,
                None => self.major == major,
            }
        }
    }

    impl std::fmt::Display for Requirement {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(&self.raw)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST: &str = r#"{
      "name": "hello",
      "version": "0.1.0",
      "engines": { "rustcode": "^0.1" },
      "activationEvents": ["onCommand:hello.say"],
      "contributes": { "commands": [{ "command": "hello.say", "title": "Say Hello" }] },
      "main": "./hello.wasm",
      "permissions": ["fs.read"]
    }"#;

    #[test]
    fn parses_manifest() {
        let m = ExtensionManifest::from_json(MANIFEST).unwrap();
        assert_eq!(m.name, "hello");
        assert_eq!(m.contributed_commands(), vec!["hello.say"]);
        assert!(m.has_permission(Permission::FsRead));
        assert!(!m.has_permission(Permission::Net));
        let commands = m.command_contributions();
        assert_eq!(commands[0].display_title(), "Say Hello");
        assert!(m.has_command("hello.say"));
    }

    #[test]
    fn accepts_vscode_camel_case_manifest_fields() {
        let m = ExtensionManifest::from_json(
            r#"{
              "name": "hello", "version": "0.1.0",
              "displayName": "Hello Extension",
              "activationEvents": ["onCommand:hello.say"]
            }"#,
        )
        .unwrap();
        assert_eq!(m.display_name.as_deref(), Some("Hello Extension"));
        assert_eq!(m.activation_events, vec!["onCommand:hello.say"]);
    }

    #[test]
    fn command_category_is_used_in_display_title() {
        let m = ExtensionManifest::from_json(
            r#"{
              "name": "demo", "version": "0.1.0",
              "contributes": {
                "commands": [
                  { "command": "demo.run", "title": "Run", "category": "Demo" },
                  { "command": "demo.bare" }
                ]
              }
            }"#,
        )
        .unwrap();
        let commands = m.command_contributions();
        assert_eq!(commands[0].display_title(), "Demo: Run");
        assert_eq!(commands[1].display_title(), "demo.bare");
    }

    #[test]
    fn exposes_problem_pattern_and_matcher_contributions() {
        let manifest = ExtensionManifest::from_json(
            r#"{
              "name": "lint", "version": "0.1.0",
              "contributes": {
                "problemPatterns": [{"name":"lint-line","regexp":"^(.+)$","file":1,"message":1}],
                "problemMatchers": [{"name":"lint","owner":"lint","pattern":"$lint-line"}]
              }
            }"#,
        )
        .unwrap();
        assert_eq!(manifest.problem_pattern_contributions().len(), 1);
        assert_eq!(
            manifest.problem_pattern_contributions()[0]["name"],
            "lint-line"
        );
        assert_eq!(manifest.problem_matcher_contributions().len(), 1);
        assert_eq!(manifest.problem_matcher_contributions()[0]["name"], "lint");
    }

    #[test]
    fn resolves_platform_keybindings_and_ignores_invalid_entries() {
        let manifest = ExtensionManifest::from_json(
            r#"{
              "name": "keys", "version": "0.1.0",
              "contributes": {
                "keybindings": [
                  {
                    "key": "ctrl+alt+1",
                    "win": "ctrl+alt+w",
                    "mac": "cmd+alt+m",
                    "linux": "ctrl+alt+l",
                    "command": "keys.run",
                    "when": "editorTextFocus",
                    "args": {"mode": "fast"}
                  },
                  {"key": "ctrl+alt+2", "command": "keys.second"},
                  {"key": "", "command": "keys.invalid"},
                  {"command": "keys.no-key"},
                  {"key": "ctrl+alt+3"}
                ]
              }
            }"#,
        )
        .unwrap();
        let bindings = manifest.keybinding_contributions();
        assert_eq!(bindings.len(), 2);
        let expected = if cfg!(target_os = "windows") {
            "ctrl+alt+w"
        } else if cfg!(target_os = "macos") {
            "cmd+alt+m"
        } else {
            "ctrl+alt+l"
        };
        assert_eq!(bindings[0].key, expected);
        assert_eq!(bindings[0].command, "keys.run");
        assert_eq!(bindings[0].when_expr.as_deref(), Some("editorTextFocus"));
        assert_eq!(bindings[0].args, Some(serde_json::json!({"mode": "fast"})));
        assert_eq!(bindings[1].key, "ctrl+alt+2");
        assert_eq!(bindings[1].command, "keys.second");
        assert!(bindings[1].when_expr.is_none());
        assert!(bindings[1].args.is_none());
    }

    #[test]
    fn parses_menu_contributions_per_menu_id() {
        let manifest = ExtensionManifest::from_json(
            r#"{
              "name": "menus", "version": "0.1.0",
              "contributes": {
                "menus": {
                  "commandPalette": [
                    {"command": "menus.run", "when": "editorTextFocus"},
                    {"when": "editorTextFocus"},
                    {"command": "menus.always"}
                  ],
                  "explorer/context": [
                    {"command": "menus.explorer", "when": "resourceIsFile", "group": "1_actions"}
                  ],
                  "view/title": [{"command": "menus.view"}]
                }
              }
            }"#,
        )
        .unwrap();
        let palette = manifest.menu_contributions("commandPalette");
        assert_eq!(palette.len(), 2);
        assert_eq!(palette[0].command, "menus.run");
        assert_eq!(palette[0].when_expr.as_deref(), Some("editorTextFocus"));
        assert!(palette[0].group.is_none());
        assert_eq!(palette[1].command, "menus.always");
        assert!(palette[1].when_expr.is_none());

        let explorer = manifest.menu_contributions("explorer/context");
        assert_eq!(explorer.len(), 1);
        assert_eq!(explorer[0].group.as_deref(), Some("1_actions"));
        assert!(manifest.menu_contributions("missing/menu").is_empty());
    }

    #[test]
    fn parses_extension_configuration_properties_and_controls() {
        let manifest = ExtensionManifest::from_json(
            r#"{
              "name": "config-demo",
              "displayName": "Config Demo",
              "version": "0.1.0",
              "contributes": {
                "configuration": [
                  {
                    "title": "Demo Features",
                    "properties": {
                      "demo.enabled": {"type": "boolean", "default": true, "description": "Enable demo"},
                      "demo.level": {"type": "integer", "minimum": 0, "maximum": 5, "markdownDescription": "**Level**"},
                      "demo.delay": {"type": "number", "minimum": 0, "maximum": 10, "multipleOf": 0.5, "default": 1.5},
                      "demo.mode": {"type": "string", "enum": ["fast", "slow"], "default": "fast"},
                      "demo.greeting": {"type": "string", "description": "Greeting text"},
                      "demo.items": {"type": "array"},
                      "demo.weirdEnum": {"type": "string", "enum": ["only", 1]}
                    }
                  },
                  {
                    "title": "Other",
                    "properties": {"demo.other": {"type": "boolean"}}
                  }
                ]
              }
            }"#,
        )
        .unwrap();
        let properties = manifest.configuration_contributions();
        assert_eq!(properties.len(), 7);
        let enabled = properties
            .iter()
            .find(|property| property.key == "demo.enabled")
            .unwrap();
        assert_eq!(enabled.category, "Demo Features");
        assert_eq!(enabled.label, "enabled");
        assert_eq!(enabled.description, "Enable demo");
        assert_eq!(enabled.default, Value::Bool(true));
        assert_eq!(enabled.kind, ConfigurationValueKind::Bool);
        let level = properties
            .iter()
            .find(|property| property.key == "demo.level")
            .unwrap();
        assert_eq!(
            level.kind,
            ConfigurationValueKind::Integer { min: 0, max: 5 }
        );
        assert_eq!(level.description, "**Level**");
        let delay = properties
            .iter()
            .find(|property| property.key == "demo.delay")
            .unwrap();
        assert_eq!(
            delay.kind,
            ConfigurationValueKind::Number {
                min: 0.0,
                max: 10.0,
                step: 0.5
            }
        );
        let mode = properties
            .iter()
            .find(|property| property.key == "demo.mode")
            .unwrap();
        assert_eq!(
            mode.kind,
            ConfigurationValueKind::Choice(vec!["fast".into(), "slow".into()])
        );
        assert_eq!(mode.default, Value::String("fast".into()));
        let weird = properties
            .iter()
            .find(|property| property.key == "demo.weirdEnum")
            .unwrap();
        assert_eq!(weird.kind, ConfigurationValueKind::String);
        assert_eq!(weird.default, Value::String(String::new()));
        assert!(!properties
            .iter()
            .any(|property| property.key == "demo.items"));
        assert_eq!(
            properties
                .iter()
                .find(|property| property.key == "demo.other")
                .unwrap()
                .category,
            "Other"
        );

        let single = ExtensionManifest::from_json(
            r#"{
              "name": "single-config", "displayName": "Single Config", "version": "0.1.0",
              "contributes": {"configuration": {"properties": {"single.value": {"type": "string"}}}}
            }"#,
        )
        .unwrap();
        let single = single.configuration_contributions();
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].category, "扩展: Single Config");
    }

    #[test]
    fn parses_language_associations_and_normalizes_extensions() {
        let manifest = ExtensionManifest::from_json(
            r#"{
              "name": "lang-demo", "displayName": "Language Demo", "version": "0.1.0",
              "contributes": {
                "languages": [
                  {
                    "id": "demo-lang",
                    "aliases": ["Demo Language", "Demo"],
                    "extensions": [".demo", "DEMO2"],
                    "filenames": ["DemoFile"],
                    "firstLine": "^#!.*demo",
                    "configuration": "./language-config.json"
                  },
                  {"id": "other-lang", "extensions": ["foo"], "configuration": "../escape.json", "firstLine": 42},
                  {"id": "alias-only", "aliases": ["Alias Only"]},
                  {"extensions": [".invalid"]}
                ]
              }
            }"#,
        )
        .unwrap();
        let languages = manifest.language_contributions();
        assert_eq!(languages.len(), 3);
        let demo = &languages[0];
        assert_eq!(demo.id, "demo-lang");
        assert_eq!(demo.display_name(), "Demo Language");
        assert_eq!(demo.extensions, vec![".demo", ".demo2"]);
        assert_eq!(demo.filenames, vec!["DemoFile"]);
        assert_eq!(demo.first_line.as_deref(), Some("^#!.*demo"));
        assert_eq!(
            demo.configuration.as_deref(),
            Some("./language-config.json")
        );
        assert!(demo.matches_extension(".DEMO"));
        assert!(demo.matches_extension("demo2"));
        assert!(demo.matches_filename("DemoFile"));
        assert_eq!(demo.matching_extension_len("src/foo.DEMO2"), Some(6));
        assert_eq!(languages[1].extensions, vec![".foo"]);
        assert_eq!(languages[1].first_line, None);
        assert_eq!(languages[1].configuration, None);
        assert!(languages[1].matches_extension("FOO"));
        assert_eq!(languages[2].display_name(), "Alias Only");
        assert!(languages[2].extensions.is_empty());
    }

    #[test]
    fn snippet_contributions_validate_language_and_portable_paths() {
        let manifest = ExtensionManifest::from_json(
            r#"{
              "name": "snippet-demo", "version": "0.1.0",
              "contributes": {
                "snippets": [
                  {"language": "rust", "path": "./snippets/rust.json"},
                  {"path": "./snippets/global.code-snippets"},
                  {"language": "  ", "path": "./snippets/scoped.code-snippets"},
                  {"language": "rust", "path": "./snippets/rust.json"},
                  {"path": "./snippets/needs-language.json"},
                  {"language": "rust", "path": "../escape.json"},
                  {"language": "rust", "path": "/absolute.json"},
                  {"language": "rust", "path": "C:\\absolute.json"},
                  {"language": "rust", "path": "  "},
                  {"language": 3, "path": "./snippets/not-string.code-snippets"},
                  {"language": "rust"}
                ]
              }
            }"#,
        )
        .unwrap();
        let snippets = manifest.snippet_contributions();
        assert_eq!(snippets.len(), 4);
        assert_eq!(snippets[0].language.as_deref(), Some("rust"));
        assert_eq!(snippets[0].path, "./snippets/rust.json");
        assert!(snippets[1].language.is_none());
        assert_eq!(snippets[1].path, "./snippets/global.code-snippets");
        assert_eq!(snippets[2].path, "./snippets/scoped.code-snippets");
        assert_eq!(snippets[2].language, None);
        // Duplicate contributions are preserved at manifest level and
        // deduplicated when the host queries snippets (matching VS Code's
        // location-keyed snippet-file table).
        assert_eq!(snippets[3].path, "./snippets/rust.json");
    }

    #[test]
    fn compatibility_check() {
        let m = ExtensionManifest::from_json(MANIFEST).unwrap();
        assert!(m.check_compatibility("0.1.3").is_ok());
        assert!(m.check_compatibility("0.2.0").is_err());
    }
}
