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

/// 扩展清单。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtensionManifest {
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    /// 版本约束，例如 `{"rustcode": "^0.1"}`。
    #[serde(default)]
    pub engines: Value,
    #[serde(default)]
    pub activation_events: Vec<String>,
    /// 贡献点（commands、menus、languages…），原样保存以便后续解析。
    #[serde(default)]
    pub contributes: Value,
    /// WASM 入口，例如 `./target/wasm32-wasip1/release/hello.wasm`。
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
        let mut out = Vec::new();
        if let Some(commands) = self.contributes.get("commands").and_then(Value::as_array) {
            for cmd in commands {
                if let Some(id) = cmd.get("command").and_then(Value::as_str) {
                    out.push(id.to_string());
                }
            }
        }
        out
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
    }

    #[test]
    fn compatibility_check() {
        let m = ExtensionManifest::from_json(MANIFEST).unwrap();
        assert!(m.check_compatibility("0.1.3").is_ok());
        assert!(m.check_compatibility("0.2.0").is_err());
    }
}
