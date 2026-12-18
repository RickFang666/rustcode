//! 扩展宿主：加载清单、注册贡献的命令、执行并隔离失败。
//!
//! 当前阶段只处理「清单 + 命令占位」；WASM 模块的加载与沙箱执行在 M2 接入
//! （见 `Cargo.toml` 的 `wasm` feature）。

use std::path::Path;

use serde_json::Value;

use crate::command::{CommandRegistry, CommandSource};
use crate::manifest::ExtensionManifest;
use crate::ExtensionError;

/// 一个已加载的扩展。
#[derive(Debug, Clone)]
pub struct LoadedExtension {
    pub manifest: ExtensionManifest,
    /// 扩展目录。
    pub dir: std::path::PathBuf,
}

/// 扩展宿主。
pub struct ExtensionHost {
    registry: CommandRegistry,
    extensions: Vec<LoadedExtension>,
}

impl Default for ExtensionHost {
    fn default() -> Self {
        Self::new()
    }
}

impl ExtensionHost {
    pub fn new() -> Self {
        Self {
            registry: CommandRegistry::new(),
            extensions: Vec::new(),
        }
    }

    /// 从目录加载一个扩展（读取 `package.json`，注册它贡献的命令）。
    pub fn load_dir(
        &mut self,
        dir: &Path,
        current_version: &str,
    ) -> Result<&LoadedExtension, ExtensionError> {
        let manifest = ExtensionManifest::load(dir)?;
        manifest.check_compatibility(current_version)?;

        let entry = LoadedExtension {
            manifest: manifest.clone(),
            dir: dir.to_path_buf(),
        };

        // 为清单声明的每个命令注册一个占位处理器；
        // 真正的实现在 M2 由 WASM 导出函数填充。
        for command in manifest.contributed_commands() {
            let id = command.clone();
            self.registry.register(
                command,
                format!(
                    "{}: {}",
                    manifest.display_name.as_deref().unwrap_or(&manifest.name),
                    id
                ),
                CommandSource::Extension(manifest.name.clone()),
                move |_| {
                    Err(format!(
                        "extension command `{id}` has no implementation yet"
                    ))
                },
            );
        }

        self.extensions.push(entry);
        Ok(self.extensions.last().expect("just pushed"))
    }

    /// 命令注册表。
    pub fn registry(&self) -> &CommandRegistry {
        &self.registry
    }

    /// 已加载的扩展。
    pub fn extensions(&self) -> &[LoadedExtension] {
        &self.extensions
    }

    /// 执行命令（内置或扩展贡献的）。
    pub fn execute(&self, id: &str, args: Value) -> Result<Value, ExtensionError> {
        self.registry
            .execute(id, args)
            .map_err(ExtensionError::CommandFailed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_extension(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("rc-ext-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("package.json"),
            r#"{
              "name": "demo",
              "version": "0.1.0",
              "engines": { "rustcode": "^0.1" },
              "contributes": { "commands": [{ "command": "demo.hello", "title": "Hello" }] }
            }"#,
        )
        .unwrap();
        dir
    }

    #[test]
    fn loads_extension_and_registers_commands() {
        let dir = temp_extension("load");
        let mut host = ExtensionHost::new();
        host.load_dir(&dir, "0.1.0").unwrap();

        assert_eq!(host.extensions().len(), 1);
        assert!(host.registry().contains("demo.hello"));
        // 尚未接入 WASM，占位处理器应返回错误而不是 panic
        assert!(host.execute("demo.hello", Value::Null).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_incompatible_extension() {
        let dir = temp_extension("compat");
        let mut host = ExtensionHost::new();
        assert!(matches!(
            host.load_dir(&dir, "9.0.0"),
            Err(ExtensionError::Incompatible(_, _))
        ));
        let _ = fs::remove_dir_all(&dir);
    }
}
