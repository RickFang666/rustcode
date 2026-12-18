//! 扩展系统骨架。
//!
//! 扩展模型：`package.json` 风格清单 + 命令注册 + 权限声明。
//! WASM 沙箱执行（wasmtime）在 M2 接入，届时扩展只通过宿主暴露的 API 与编辑器交互。

pub mod command;
pub mod host;
pub mod manifest;

pub use command::{CommandEntry, CommandRegistry};
pub use host::ExtensionHost;
pub use manifest::{ExtensionManifest, Permission};

/// 扩展宿主错误。
#[derive(Debug, thiserror::Error)]
pub enum ExtensionError {
    #[error("failed to read manifest: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid manifest: {0}")]
    Manifest(#[from] serde_json::Error),
    #[error("extension `{0}` is not compatible (requires rustcode {1})")]
    Incompatible(String, String),
    #[error("unknown command: {0}")]
    UnknownCommand(String),
    #[error("command failed: {0}")]
    CommandFailed(String),
}
