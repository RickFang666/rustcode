//! 命令注册表：编辑器所有可执行动作的统一入口。
//!
//! 快捷键、命令面板、菜单、扩展贡献的命令都通过这里注册与执行，
//! 这是与 VSCode 行为模型保持一致的关键。

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::Value;

/// 命令处理器：接收参数，返回结果或错误消息。
pub type CommandHandler = Arc<dyn Fn(&Value) -> Result<Value, String> + Send + Sync>;

/// 一条命令。
#[derive(Clone)]
pub struct CommandEntry {
    pub id: String,
    pub title: String,
    /// 命令来源：内置 / 扩展。
    pub source: CommandSource,
    handler: CommandHandler,
}

impl std::fmt::Debug for CommandEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CommandEntry")
            .field("id", &self.id)
            .field("title", &self.title)
            .field("source", &self.source)
            .finish()
    }
}

/// 命令来源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandSource {
    Builtin,
    Extension(String),
}

/// 命令注册表。
#[derive(Default, Clone)]
pub struct CommandRegistry {
    commands: HashMap<String, CommandEntry>,
}

impl CommandRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// 注册命令（同名则覆盖）。
    pub fn register(
        &mut self,
        id: impl Into<String>,
        title: impl Into<String>,
        source: CommandSource,
        handler: impl Fn(&Value) -> Result<Value, String> + Send + Sync + 'static,
    ) {
        let id = id.into();
        self.commands.insert(
            id.clone(),
            CommandEntry {
                id,
                title: title.into(),
                source,
                handler: Arc::new(handler),
            },
        );
    }

    /// 执行命令。
    pub fn execute(&self, id: &str, args: Value) -> Result<Value, String> {
        let entry = self
            .commands
            .get(id)
            .ok_or_else(|| format!("unknown command: {id}"))?;
        (entry.handler)(&args)
    }

    /// Clone a registered handler so the host can execute it on a background
    /// worker while the original registry stays available for activation and
    /// palette queries.
    pub fn handler(&self, id: &str) -> Option<CommandHandler> {
        self.commands
            .get(id)
            .map(|entry| Arc::clone(&entry.handler))
    }

    pub fn contains(&self, id: &str) -> bool {
        self.commands.contains_key(id)
    }

    pub fn get(&self, id: &str) -> Option<&CommandEntry> {
        self.commands.get(id)
    }

    /// 所有命令，按 id 排序（命令面板使用）。
    pub fn list(&self) -> Vec<&CommandEntry> {
        let mut entries: Vec<&CommandEntry> = self.commands.values().collect();
        entries.sort_by(|a, b| a.id.cmp(&b.id));
        entries
    }

    pub fn len(&self) -> usize {
        self.commands.len()
    }

    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn register_and_execute() {
        let mut reg = CommandRegistry::new();
        reg.register("test.echo", "Echo", CommandSource::Builtin, |args| {
            Ok(args.clone())
        });

        let out = reg.execute("test.echo", json!({"n": 1})).unwrap();
        assert_eq!(out, json!({"n": 1}));
        assert!(reg.execute("missing", Value::Null).is_err());
        assert_eq!(reg.list().len(), 1);
    }

    #[test]
    fn handler_can_be_cloned_for_background_execution() {
        let mut reg = CommandRegistry::new();
        reg.register("echo", "Echo", CommandSource::Builtin, |args| {
            Ok(args.clone())
        });
        let handler = reg.handler("echo").expect("registered handler");
        assert_eq!(handler(&json!({"ok": true})).unwrap(), json!({"ok": true}));
        assert!(reg.handler("missing").is_none());
    }

    #[test]
    fn later_registration_wins() {
        let mut reg = CommandRegistry::new();
        reg.register("x", "One", CommandSource::Builtin, |_| Ok(json!(1)));
        reg.register("x", "Two", CommandSource::Builtin, |_| Ok(json!(2)));
        assert_eq!(reg.execute("x", Value::Null).unwrap(), json!(2));
    }
}
