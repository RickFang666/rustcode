//! 扩展清单（`package.json` 的兼容子集）。

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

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
    fn compatibility_check() {
        let m = ExtensionManifest::from_json(MANIFEST).unwrap();
        assert!(m.check_compatibility("0.1.3").is_ok());
        assert!(m.check_compatibility("0.2.0").is_err());
    }
}
