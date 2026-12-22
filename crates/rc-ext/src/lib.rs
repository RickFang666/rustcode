//! RustCode 扩展系统。
//!
//! 扩展模型：`package.json` 风格清单 + 命令注册 + 显式权限声明。
//! 启用 `wasm` feature 后，扩展命令在 wasmi 沙箱中执行，只能通过宿主导入的
//! 有限 API 访问工作区资源。

pub mod activation;
pub mod builtin_languages;
pub mod command;
pub mod host;
pub mod language_config;
pub mod manifest;
pub mod snippets;
pub mod state;

#[cfg(feature = "wasm")]
pub mod process_host;
#[cfg(feature = "wasm")]
pub mod wasm;

#[cfg(feature = "wasm")]
pub use process_host::run_extension_host_stdio;

pub use activation::{manifest_matches, workspace_contains_matches, ActivationTrigger};
pub use builtin_languages::{builtin_language_configuration, BUILTIN_LANGUAGE_CONFIGURATION_IDS};
pub use command::{CommandEntry, CommandRegistry};
pub use host::{
    ExtensionCommandExecution, ExtensionCommandOutcome, ExtensionCommandPoll, ExtensionHost,
    ExtensionLoadFailure, ExtensionLoadReport, LoadedExtension, MenuContribution,
    StatusBarAlignment, StatusBarItem, WasmLog,
};
pub use language_config::{
    merge_language_configurations, AutoClosingConditions, AutoClosingPair, BeforeTextPattern,
    CharacterPair, EnterAction, IndentAction, IndentationRules, LanguageConfigurationContribution,
    LanguageConfigurationField, OnEnterRule, RegexPattern,
};
pub use manifest::{
    CommandContribution, ConfigurationPropertyContribution, ConfigurationValueKind,
    ExtensionManifest, KeybindingContribution, LanguageContribution, Permission,
    SnippetContribution,
};
pub use snippets::{ExtensionSnippet, SnippetTemplate};
pub use state::{load_extension_state, persist_extension_state, StateError};

/// 扩展宿主错误。
#[derive(Debug, thiserror::Error)]
pub enum ExtensionError {
    #[error("failed to read manifest: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid manifest: {0}")]
    Manifest(#[from] serde_json::Error),
    #[error("invalid extension: {0}")]
    Invalid(String),
    #[error("extension `{0}` is not compatible (requires rustcode {1})")]
    Incompatible(String, String),
    #[error("unknown command: {0}")]
    UnknownCommand(String),
    #[error("command failed: {0}")]
    CommandFailed(String),
}
