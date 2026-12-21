//! VSCode 兼容的 tasks.json 解析（JSONC）。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TaskGroup {
    Build,
    Test,
    #[default]
    None,
}

/// VSCode tasks.json 的执行方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TaskExecution {
    /// 直接启动可执行文件，不经过 shell。
    #[default]
    Process,
    /// 交给系统 shell 解析命令与参数。
    Shell,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TaskPresentation {
    pub reveal: Option<String>,
    pub panel: Option<String>,
    pub clear: bool,
    pub echo: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TaskOptions {
    pub cwd: Option<String>,
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskDefinition {
    pub label: String,
    pub command: String,
    pub args: Vec<String>,
    pub execution: TaskExecution,
    pub group: TaskGroup,
    /// `group: { "kind": "build", "isDefault": true }` 中的默认标记。
    pub is_default: bool,
    pub presentation: TaskPresentation,
    pub options: TaskOptions,
    pub source: PathBuf,
}

#[derive(Debug, thiserror::Error)]
pub enum TaskError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid tasks.json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid task definition: {0}")]
    Invalid(String),
}

pub fn load_tasks(root: &Path) -> Result<Vec<TaskDefinition>, TaskError> {
    let mut tasks = Vec::new();
    for relative in [".vscode/tasks.json", ".rustcode/tasks.json"] {
        let path = root.join(relative);
        if !path.is_file() {
            continue;
        }
        let text = std::fs::read_to_string(&path)?;
        tasks.extend(parse_tasks(&text, &path)?);
    }
    Ok(tasks)
}

pub fn parse_tasks(text: &str, source: &Path) -> Result<Vec<TaskDefinition>, TaskError> {
    let value = crate::jsonc::parse(text)?;
    let items = value
        .get("tasks")
        .and_then(Value::as_array)
        .ok_or_else(|| TaskError::Invalid("missing tasks array".into()))?;
    let mut result = Vec::new();
    for item in items {
        let label = item
            .get("label")
            .and_then(Value::as_str)
            .filter(|label| !label.trim().is_empty())
            .ok_or_else(|| TaskError::Invalid("task label is required".into()))?
            .to_string();
        let command = item
            .get("command")
            .and_then(Value::as_str)
            .filter(|command| !command.trim().is_empty())
            .ok_or_else(|| TaskError::Invalid(format!("task {label} has no command")))?
            .to_string();
        let args = item
            .get("args")
            .and_then(Value::as_array)
            .map(|args| args.iter().map(value_to_string).collect())
            .unwrap_or_default();
        let execution = match item.get("type").and_then(Value::as_str) {
            Some(kind) if kind.eq_ignore_ascii_case("shell") => TaskExecution::Shell,
            _ => TaskExecution::Process,
        };
        let (group, is_default) = parse_group_value(item.get("group"));
        let presentation = item
            .get("presentation")
            .map(parse_presentation)
            .unwrap_or_default();
        let options = item.get("options").map(parse_options).unwrap_or_default();
        result.push(TaskDefinition {
            label,
            command,
            args,
            execution,
            group,
            is_default,
            presentation,
            options,
            source: source.to_path_buf(),
        });
    }
    Ok(result)
}

fn value_to_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn parse_group(value: &str) -> TaskGroup {
    match value {
        "build" => TaskGroup::Build,
        "test" => TaskGroup::Test,
        _ => TaskGroup::None,
    }
}

fn parse_group_value(value: Option<&Value>) -> (TaskGroup, bool) {
    match value {
        Some(Value::String(group)) => (parse_group(group), false),
        Some(Value::Object(map)) => {
            let group = map
                .get("kind")
                .and_then(Value::as_str)
                .map(parse_group)
                .unwrap_or_default();
            let is_default = map
                .get("isDefault")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            (group, is_default)
        }
        _ => (TaskGroup::None, false),
    }
}

fn parse_presentation(value: &Value) -> TaskPresentation {
    TaskPresentation {
        reveal: value
            .get("reveal")
            .and_then(Value::as_str)
            .map(str::to_string),
        panel: value
            .get("panel")
            .and_then(Value::as_str)
            .map(str::to_string),
        clear: value.get("clear").and_then(Value::as_bool).unwrap_or(false),
        echo: value.get("echo").and_then(Value::as_bool).unwrap_or(true),
    }
}

fn parse_options(value: &Value) -> TaskOptions {
    let cwd = value.get("cwd").and_then(Value::as_str).map(str::to_string);
    let env = value
        .get("env")
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .filter_map(|(key, value)| {
                    value.as_str().map(|text| (key.clone(), text.to_string()))
                })
                .collect()
        })
        .unwrap_or_default();
    TaskOptions { cwd, env }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TASKS: &str = r#"{
        // build task
        "version": "2.0.0",
        "tasks": [
            {
                "label": "cargo build",
                "command": "cargo",
                "args": ["build", "--workspace"],
                "group": { "kind": "build", "isDefault": true },
                "presentation": { "reveal": "always", "panel": "dedicated", "clear": true },
                "options": { "cwd": ".", "env": { "RUST_LOG": "info" } },
            },
            { "label": "test", "command": "cargo", "args": ["test"], "group": "test" },
            { "label": "shell task", "type": "shell", "command": "echo hi" },
        ],
    }"#;

    #[test]
    fn parses_tasks_with_groups_and_options() {
        let tasks = parse_tasks(TASKS, Path::new("/repo/.vscode/tasks.json")).unwrap();
        assert_eq!(tasks.len(), 3);
        assert_eq!(tasks[0].label, "cargo build");
        assert_eq!(tasks[0].args, vec!["build", "--workspace"]);
        assert_eq!(tasks[0].group, TaskGroup::Build);
        assert!(tasks[0].is_default);
        assert_eq!(tasks[0].execution, TaskExecution::Process);
        assert_eq!(tasks[0].presentation.reveal.as_deref(), Some("always"));
        assert!(tasks[0].presentation.clear);
        assert_eq!(
            tasks[0].options.env.get("RUST_LOG").map(String::as_str),
            Some("info")
        );
        assert_eq!(tasks[1].group, TaskGroup::Test);
        assert_eq!(tasks[2].execution, TaskExecution::Shell);
    }

    #[test]
    fn rejects_task_without_command() {
        let error = parse_tasks(r#"{"tasks":[{"label":"broken"}]}"#, Path::new("x")).unwrap_err();
        assert!(matches!(error, TaskError::Invalid(_)));
    }

    #[test]
    fn loads_workspace_tasks_from_rustcode_dir() {
        let root = std::env::temp_dir().join(format!("rc-tasks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".rustcode")).unwrap();
        std::fs::write(
            root.join(".rustcode/tasks.json"),
            r#"{"tasks":[{"label":"x","command":"echo"}]}"#,
        )
        .unwrap();
        let tasks = load_tasks(&root).unwrap();
        assert_eq!(tasks.len(), 1);
        let _ = std::fs::remove_dir_all(root);
    }
}
