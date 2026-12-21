//! VSCode 兼容的 tasks.json 解析（JSONC）。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::problem_matchers::ProblemMatcherRegistry;
use crate::settings::user_config_dir;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TaskDependsOrder {
    #[default]
    Parallel,
    Sequence,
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
pub struct TaskInputOption {
    pub label: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TaskInputKind {
    PromptString {
        password: bool,
    },
    PickString {
        options: Vec<TaskInputOption>,
    },
    /// Executes a command and uses its returned string as the input value.
    Command {
        command: String,
        args: Value,
    },
}

/// A `tasks.json` `inputs` entry (`promptString`, `pickString` or `command`).
#[derive(Debug, Clone, PartialEq)]
pub struct TaskInput {
    pub id: String,
    pub description: Option<String>,
    pub default: Option<String>,
    pub kind: TaskInputKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ProblemFileLocation {
    #[default]
    Auto,
    Relative(Option<String>),
    Absolute,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProblemPattern {
    pub regexp: String,
    pub file: Option<usize>,
    pub line: Option<usize>,
    pub column: Option<usize>,
    pub severity: Option<usize>,
    pub message: Option<usize>,
    pub code: Option<usize>,
    /// Only meaningful on the last pattern of a multi-line sequence; keeps
    /// matching additional lines with the preceding captures retained.
    pub loop_pattern: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProblemBackgroundMatcher {
    pub active_on_start: bool,
    pub begins_pattern: Option<String>,
    pub ends_pattern: Option<String>,
    /// Optional capture index from `{ "regexp": "...", "file": n }`.
    pub begins_file: Option<usize>,
    pub ends_file: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomProblemMatcher {
    pub owner: String,
    pub source: Option<String>,
    pub severity: Option<String>,
    pub file_location: ProblemFileLocation,
    /// One pattern for a single line, or an ordered sequence for multi-line
    /// diagnostics (for example file header followed by line/message details).
    pub patterns: Vec<ProblemPattern>,
    /// Optional begins/ends patterns used to signal background-task readiness.
    pub background: Option<ProblemBackgroundMatcher>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseProblemMatcher {
    pub base: String,
    pub owner: Option<String>,
    pub source: Option<String>,
    pub severity: Option<String>,
    pub file_location: Option<ProblemFileLocation>,
    pub patterns: Option<Vec<ProblemPattern>>,
    pub background: Option<ProblemBackgroundMatcher>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskProblemMatcher {
    /// `$rustc`, `$gcc`, `$tsc` or `$msCompile`.
    Builtin(String),
    /// A resolved matcher that inherits a built-in matcher through `base` and
    /// overrides selected fields. Contributed named base chains are flattened
    /// to concrete `Base` or `Custom` values while tasks are loaded.
    Base(Box<BaseProblemMatcher>),
    Custom(Box<CustomProblemMatcher>),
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
    pub depends_on: Vec<String>,
    pub depends_order: TaskDependsOrder,
    pub is_background: bool,
    /// Whether closing RustCode with this task still running requires
    /// confirmation. Defaults to VSCode semantics: `!isBackground` when
    /// `isBackground`/`isWatching` is explicitly present, otherwise `true`.
    pub prompt_on_close: bool,
    pub problem_matcher: Vec<TaskProblemMatcher>,
    pub source: PathBuf,
}

impl TaskDefinition {
    /// Background tasks with begins/ends matchers wait for a readiness signal.
    pub fn waits_for_background_ready(&self) -> bool {
        self.is_background
            && self.problem_matcher.iter().any(|matcher| match matcher {
                TaskProblemMatcher::Custom(custom) => custom.background.is_some(),
                TaskProblemMatcher::Base(base) => base.background.is_some(),
                TaskProblemMatcher::Builtin(_) => false,
            })
    }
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
    load_tasks_for_platform(root, std::env::consts::OS)
}

/// Load tasks while resolving extension-contributed `$name` problem matchers
/// and named problem patterns through `registry`.
pub fn load_tasks_with_registry(
    root: &Path,
    registry: &ProblemMatcherRegistry,
) -> Result<Vec<TaskDefinition>, TaskError> {
    load_tasks_for_platform_with_registry(root, std::env::consts::OS, registry)
}

/// Load user-level `tasks.json`, then workspace `.vscode/tasks.json` and
/// `.rustcode/tasks.json`, applying VSCode `windows` / `linux` / `osx`
/// overrides for a specific platform name.
pub fn load_tasks_for_platform(
    root: &Path,
    platform: &str,
) -> Result<Vec<TaskDefinition>, TaskError> {
    let registry = ProblemMatcherRegistry::new();
    load_tasks_for_platform_with_registry(root, platform, &registry)
}

/// Platform-specific variant of [`load_tasks_with_registry`].
pub fn load_tasks_for_platform_with_registry(
    root: &Path,
    platform: &str,
    registry: &ProblemMatcherRegistry,
) -> Result<Vec<TaskDefinition>, TaskError> {
    let paths = [
        user_config_dir().join("tasks.json"),
        root.join(".vscode/tasks.json"),
        root.join(".rustcode/tasks.json"),
    ];
    load_tasks_layers(&paths, platform, registry)
}

fn load_tasks_layers(
    paths: &[PathBuf],
    platform: &str,
    registry: &ProblemMatcherRegistry,
) -> Result<Vec<TaskDefinition>, TaskError> {
    let mut tasks = Vec::new();
    let mut task_indices: BTreeMap<String, usize> = BTreeMap::new();
    for path in paths {
        if !path.is_file() {
            continue;
        }
        let text = std::fs::read_to_string(path)?;
        for task in parse_tasks_for_platform_with_registry(&text, path, platform, registry)? {
            if let Some(&index) = task_indices.get(&task.label) {
                // Workspace tasks override user tasks, and `.rustcode` overrides
                // `.vscode`, when labels collide.
                tasks[index] = task;
            } else {
                task_indices.insert(task.label.clone(), tasks.len());
                tasks.push(task);
            }
        }
    }
    Ok(tasks)
}

/// Load `inputs` definitions from user-level `tasks.json`, `.vscode/tasks.json`
/// and `.rustcode/tasks.json`; later layers override earlier ones by input id.
pub fn load_task_inputs(root: &Path) -> Result<BTreeMap<String, TaskInput>, TaskError> {
    let paths = [
        user_config_dir().join("tasks.json"),
        root.join(".vscode/tasks.json"),
        root.join(".rustcode/tasks.json"),
    ];
    load_task_inputs_layers(&paths)
}

fn load_task_inputs_layers(paths: &[PathBuf]) -> Result<BTreeMap<String, TaskInput>, TaskError> {
    let mut inputs = BTreeMap::new();
    for path in paths {
        if !path.is_file() {
            continue;
        }
        let text = std::fs::read_to_string(path)?;
        for input in parse_task_inputs(&text, path)? {
            inputs.insert(input.id.clone(), input);
        }
    }
    Ok(inputs)
}

/// Parse supported task inputs (`promptString`, `pickString`, `command`).
/// Malformed entries before a later command input are still hard errors.
pub fn parse_task_inputs(text: &str, _source: &Path) -> Result<Vec<TaskInput>, TaskError> {
    let value = crate::jsonc::parse(text)?;
    let Some(items) = value.get("inputs").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut result = Vec::new();
    let mut seen = BTreeSet::new();
    for (index, item) in items.iter().enumerate() {
        let Some(map) = item.as_object() else {
            return Err(TaskError::Invalid(format!(
                "task input[{index}] must be an object"
            )));
        };
        let id = map
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| {
                TaskError::Invalid(format!("task input[{index}] requires a non-empty id"))
            })?
            .to_string();
        if !seen.insert(id.clone()) {
            return Err(TaskError::Invalid(format!(
                "duplicate task input id `{id}`"
            )));
        }
        let kind_name = map
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| TaskError::Invalid(format!("task input `{id}` requires a type")))?;
        let default = map
            .get("default")
            .filter(|value| !value.is_null())
            .map(value_to_string);
        let description = map
            .get("description")
            .and_then(Value::as_str)
            .map(str::to_string);
        let kind = match kind_name {
            "promptString" => TaskInputKind::PromptString {
                password: map
                    .get("password")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            },
            "pickString" => {
                let raw_options =
                    map.get("options")
                        .and_then(Value::as_array)
                        .ok_or_else(|| {
                            TaskError::Invalid(format!(
                                "task input `{id}` pickString requires an options array"
                            ))
                        })?;
                let mut options = Vec::with_capacity(raw_options.len());
                for raw in raw_options {
                    match raw {
                        Value::String(value) => options.push(TaskInputOption {
                            label: value.clone(),
                            value: value.clone(),
                        }),
                        Value::Object(option) => {
                            let value = option
                                .get("value")
                                .map(value_to_string)
                                .or_else(|| option.get("label").map(value_to_string))
                                .ok_or_else(|| {
                                    TaskError::Invalid(format!(
                                        "task input `{id}` option requires value or label"
                                    ))
                                })?;
                            let label = option
                                .get("label")
                                .map(value_to_string)
                                .unwrap_or_else(|| value.clone());
                            options.push(TaskInputOption { label, value });
                        }
                        _ => {
                            return Err(TaskError::Invalid(format!(
                                "task input `{id}` option must be a string or object"
                            )))
                        }
                    }
                }
                if options.is_empty() {
                    return Err(TaskError::Invalid(format!(
                        "task input `{id}` pickString options must not be empty"
                    )));
                }
                TaskInputKind::PickString { options }
            }
            "command" => {
                let command = map
                    .get("command")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|command| !command.is_empty())
                    .ok_or_else(|| {
                        TaskError::Invalid(format!(
                            "task input `{id}` command requires a non-empty command"
                        ))
                    })?
                    .to_string();
                let args = match map.get("args") {
                    None | Some(Value::Null) => Value::Null,
                    Some(value @ (Value::String(_) | Value::Array(_) | Value::Object(_))) => {
                        value.clone()
                    }
                    Some(_) => {
                        return Err(TaskError::Invalid(format!(
                            "task input `{id}` command args must be an object, array or string"
                        )))
                    }
                };
                TaskInputKind::Command { command, args }
            }
            other => {
                return Err(TaskError::Invalid(format!(
                    "task input `{id}` has unsupported type `{other}`"
                )))
            }
        };
        result.push(TaskInput {
            id,
            description,
            default,
            kind,
        });
    }
    Ok(result)
}

pub fn parse_tasks(text: &str, source: &Path) -> Result<Vec<TaskDefinition>, TaskError> {
    parse_tasks_for_platform(text, source, std::env::consts::OS)
}

/// Parse `tasks.json` using contributed `problemMatchers` and named patterns.
pub fn parse_tasks_with_registry(
    text: &str,
    source: &Path,
    registry: &ProblemMatcherRegistry,
) -> Result<Vec<TaskDefinition>, TaskError> {
    parse_tasks_for_platform_with_registry(text, source, std::env::consts::OS, registry)
}

/// Parse `tasks.json` after overlaying the current platform's top-level
/// `windows`, `linux` or `osx` object onto each task, matching VSCode's
/// OS-specific task override behavior.
pub fn parse_tasks_for_platform(
    text: &str,
    source: &Path,
    platform: &str,
) -> Result<Vec<TaskDefinition>, TaskError> {
    let registry = ProblemMatcherRegistry::new();
    parse_tasks_for_platform_with_registry(text, source, platform, &registry)
}

/// Platform-specific variant of [`parse_tasks_with_registry`].
pub fn parse_tasks_for_platform_with_registry(
    text: &str,
    source: &Path,
    platform: &str,
    registry: &ProblemMatcherRegistry,
) -> Result<Vec<TaskDefinition>, TaskError> {
    let value = crate::jsonc::parse(text)?;
    let items = value
        .get("tasks")
        .and_then(Value::as_array)
        .ok_or_else(|| TaskError::Invalid("missing tasks array".into()))?;
    let platform_key = platform_override_key(platform);
    let mut result = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        result.push(parse_task_item(
            item,
            source,
            platform_key,
            index,
            registry,
        )?);
    }
    Ok(result)
}

fn platform_override_key(platform: &str) -> Option<&'static str> {
    match platform.to_ascii_lowercase().as_str() {
        "windows" | "win32" => Some("windows"),
        "linux" => Some("linux"),
        "macos" | "osx" | "darwin" | "mac" => Some("osx"),
        _ => None,
    }
}

fn parse_task_item(
    item: &Value,
    source: &Path,
    platform_key: Option<&'static str>,
    index: usize,
    registry: &ProblemMatcherRegistry,
) -> Result<TaskDefinition, TaskError> {
    let base = item
        .as_object()
        .ok_or_else(|| TaskError::Invalid(format!("task[{index}] definition must be an object")))?;
    let base_label = base
        .get("label")
        .and_then(Value::as_str)
        .filter(|label| !label.trim().is_empty())
        .ok_or_else(|| TaskError::Invalid(format!("task[{index}] label is required")))?
        .to_string();
    let mut merged = base.clone();
    if let Some(platform_key) = platform_key {
        if let Some(overrides) = base.get(platform_key) {
            let overrides = overrides.as_object().ok_or_else(|| {
                TaskError::Invalid(format!(
                    "task `{base_label}` `{platform_key}` override must be an object"
                ))
            })?;
            for (key, value) in overrides {
                merged.insert(key.clone(), value.clone());
            }
        }
    }
    let item = Value::Object(merged);

    let label = item
        .get("label")
        .and_then(Value::as_str)
        .filter(|label| !label.trim().is_empty())
        .ok_or_else(|| TaskError::Invalid("task label is required".into()))?
        .to_string();
    let depends_on = parse_depends_on(item.get("dependsOn"));
    let command = item
        .get("command")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    if command.is_empty() && depends_on.is_empty() {
        return Err(TaskError::Invalid(format!(
            "task {label} has no command or dependsOn"
        )));
    }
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
    let depends_order = parse_depends_order(item.get("dependsOrder"));
    let is_background_value = item
        .get("isBackground")
        .and_then(Value::as_bool)
        .or_else(|| item.get("isWatching").and_then(Value::as_bool));
    let is_background = is_background_value.unwrap_or(false);
    let prompt_on_close = item
        .get("promptOnClose")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| {
            if is_background_value.is_some() {
                !is_background
            } else {
                true
            }
        });
    let problem_matcher = parse_problem_matcher(item.get("problemMatcher"), &label, registry)?;
    Ok(TaskDefinition {
        label,
        command,
        args,
        execution,
        group,
        is_default,
        presentation,
        options,
        depends_on,
        depends_order,
        is_background,
        prompt_on_close,
        problem_matcher,
        source: source.to_path_buf(),
    })
}

fn value_to_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn parse_depends_on(value: Option<&Value>) -> Vec<String> {
    let mut dependencies = Vec::new();
    let mut push = |value: &Value| {
        let label = match value {
            Value::String(label) => Some(label.as_str()),
            Value::Object(map) => map.get("task").and_then(Value::as_str),
            _ => None,
        };
        if let Some(label) = label.map(str::trim).filter(|label| !label.is_empty()) {
            if !dependencies.iter().any(|existing| existing == label) {
                dependencies.push(label.to_string());
            }
        }
    };
    match value {
        Some(Value::Array(items)) => {
            for item in items {
                push(item);
            }
        }
        Some(item) => push(item),
        None => {}
    }
    dependencies
}

fn parse_depends_order(value: Option<&Value>) -> TaskDependsOrder {
    match value.and_then(Value::as_str) {
        Some(order) if order.eq_ignore_ascii_case("sequence") => TaskDependsOrder::Sequence,
        _ => TaskDependsOrder::Parallel,
    }
}

fn with_matcher_context(error: TaskError, location: &str) -> TaskError {
    match error {
        TaskError::Invalid(message) if message.starts_with(location) => TaskError::Invalid(message),
        TaskError::Invalid(message) => TaskError::Invalid(format!("{location}: {message}")),
        other => other,
    }
}

fn parse_problem_matcher(
    value: Option<&Value>,
    task_label: &str,
    registry: &ProblemMatcherRegistry,
) -> Result<Vec<TaskProblemMatcher>, TaskError> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let entries: Vec<&Value> = match value {
        Value::Array(items) => items.iter().collect(),
        other => vec![other],
    };
    let mut matchers = Vec::with_capacity(entries.len());
    for (index, entry) in entries.into_iter().enumerate() {
        let location = format!("task `{task_label}` problemMatcher[{index}]");
        let matcher = match entry {
            Value::String(name) => registry
                .resolve_task_reference(name)
                .map_err(|error| with_matcher_context(error, &location))?,
            Value::Object(map) => {
                let parsed = if map.contains_key("base") {
                    parse_base_problem_matcher(map, &location, registry)?
                } else {
                    TaskProblemMatcher::Custom(Box::new(parse_custom_problem_matcher(
                        map, &location, registry,
                    )?))
                };
                registry
                    .resolve_matcher_definition(parsed)
                    .map_err(|error| with_matcher_context(error, &location))?
            }
            _ => {
                return Err(TaskError::Invalid(format!(
                    "{location} must be a string or object"
                )))
            }
        };
        matchers.push(matcher);
    }
    Ok(matchers)
}

pub(crate) fn parse_matcher_severity(
    map: &serde_json::Map<String, Value>,
    location: &str,
) -> Result<Option<String>, TaskError> {
    map.get("severity")
        .and_then(Value::as_str)
        .map(normalize_matcher_severity)
        .transpose()
        .map_err(|error| TaskError::Invalid(format!("{location}: {error}")))
}

pub(crate) fn parse_matcher_patterns_value(
    pattern_value: &Value,
    location: &str,
    registry: Option<&ProblemMatcherRegistry>,
) -> Result<Vec<ProblemPattern>, TaskError> {
    if let Value::String(reference) = pattern_value {
        let Some(registry) = registry else {
            return Err(TaskError::Invalid(format!(
                "{location} must be an object or array"
            )));
        };
        return registry
            .resolve_pattern_reference(reference)
            .map_err(|error| with_matcher_context(error, location));
    }

    let pattern_maps: Vec<&serde_json::Map<String, Value>> = match pattern_value {
        Value::Object(pattern) => vec![pattern],
        Value::Array(items) if !items.is_empty() => items
            .iter()
            .enumerate()
            .map(|(pattern_index, item)| {
                item.as_object().ok_or_else(|| {
                    TaskError::Invalid(format!("{location}[{pattern_index}] must be an object"))
                })
            })
            .collect::<Result<Vec<_>, _>>()?,
        Value::Array(_) => {
            return Err(TaskError::Invalid(format!(
                "{location} must be a non-empty object or array"
            )))
        }
        _ => {
            return Err(TaskError::Invalid(format!(
                "{location} must be an object or array"
            )))
        }
    };
    let indexed = matches!(pattern_value, Value::Array(_));
    let pattern_count = pattern_maps.len();
    let mut patterns = Vec::with_capacity(pattern_count);
    for (pattern_index, pattern_map) in pattern_maps.into_iter().enumerate() {
        let pattern_location = if indexed {
            format!("{location}[{pattern_index}]")
        } else {
            location.to_string()
        };
        let loop_pattern = pattern_index + 1 == pattern_count;
        patterns.push(parse_problem_pattern_map(
            pattern_map,
            &pattern_location,
            loop_pattern,
        )?);
    }
    if !patterns.iter().any(|pattern| pattern.file.is_some()) {
        return Err(TaskError::Invalid(format!(
            "{location} requires at least one file capture"
        )));
    }
    if !patterns.iter().any(|pattern| pattern.message.is_some()) {
        return Err(TaskError::Invalid(format!(
            "{location} requires at least one message capture"
        )));
    }
    Ok(patterns)
}

pub(crate) fn parse_matcher_background(
    map: &serde_json::Map<String, Value>,
    location: &str,
) -> Result<Option<ProblemBackgroundMatcher>, TaskError> {
    let monitor = map
        .get("background")
        .filter(|value| !value.is_null())
        .or_else(|| map.get("watching").filter(|value| !value.is_null()));
    if let Some(monitor) = monitor {
        return parse_background_matcher(Some(monitor), location);
    }
    if let (Some(begins), Some(ends)) = (
        map.get("watchedTaskBeginsRegExp"),
        map.get("watchedTaskEndsRegExp"),
    ) {
        let (begins_pattern, begins_file) =
            parse_watching_pattern(Some(begins), &format!("{location}.watchedTaskBeginsRegExp"))?;
        let (ends_pattern, ends_file) =
            parse_watching_pattern(Some(ends), &format!("{location}.watchedTaskEndsRegExp"))?;
        if begins_pattern.is_some() && ends_pattern.is_some() {
            return Ok(Some(ProblemBackgroundMatcher {
                active_on_start: false,
                begins_pattern,
                ends_pattern,
                begins_file,
                ends_file,
            }));
        }
    }
    Ok(None)
}

fn parse_base_problem_matcher(
    map: &serde_json::Map<String, Value>,
    location: &str,
    registry: &ProblemMatcherRegistry,
) -> Result<TaskProblemMatcher, TaskError> {
    let base_raw = map
        .get("base")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|base| !base.is_empty())
        .ok_or_else(|| TaskError::Invalid(format!("{location}.base must be a non-empty string")))?;
    let base = registry
        .validate_base_reference(base_raw)
        .map_err(|error| with_matcher_context(error, location))?;
    let source = map
        .get("source")
        .and_then(Value::as_str)
        .map(str::to_string);
    let owner = map
        .get("owner")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|owner| !owner.is_empty())
        .map(str::to_string);
    let severity = parse_matcher_severity(map, location)?;
    let file_location = map
        .get("fileLocation")
        .filter(|value| !value.is_null())
        .map(|value| {
            parse_file_location(Some(value))
                .map_err(|error| TaskError::Invalid(format!("{location}: {error}")))
        })
        .transpose()?;
    let pattern_location = format!("{location}.pattern");
    let patterns = map
        .get("pattern")
        .filter(|value| !value.is_null())
        .map(|value| parse_matcher_patterns_value(value, &pattern_location, Some(registry)))
        .transpose()?;
    let background = parse_matcher_background(map, location)?;
    Ok(TaskProblemMatcher::Base(Box::new(BaseProblemMatcher {
        base,
        owner,
        source,
        severity,
        file_location,
        patterns,
        background,
    })))
}

fn parse_custom_problem_matcher(
    map: &serde_json::Map<String, Value>,
    location: &str,
    registry: &ProblemMatcherRegistry,
) -> Result<CustomProblemMatcher, TaskError> {
    let source = map
        .get("source")
        .and_then(Value::as_str)
        .map(str::to_string);
    let owner = map
        .get("owner")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|owner| !owner.is_empty())
        .map(str::to_string)
        .or_else(|| source.clone())
        .unwrap_or_else(|| "tasks".into());
    let severity = parse_matcher_severity(map, location)?;
    let file_location = parse_file_location(map.get("fileLocation"))
        .map_err(|error| TaskError::Invalid(format!("{location}: {error}")))?;
    let pattern_value = map
        .get("pattern")
        .ok_or_else(|| TaskError::Invalid(format!("{location} requires a pattern")))?;
    let patterns = parse_matcher_patterns_value(
        pattern_value,
        &format!("{location}.pattern"),
        Some(registry),
    )?;
    let background = parse_matcher_background(map, location)?;
    Ok(CustomProblemMatcher {
        owner,
        source,
        severity,
        file_location,
        patterns,
        background,
    })
}

pub(crate) fn parse_problem_pattern_map(
    pattern_map: &serde_json::Map<String, Value>,
    location: &str,
    is_last: bool,
) -> Result<ProblemPattern, TaskError> {
    let regexp = pattern_map
        .get("regexp")
        .and_then(Value::as_str)
        .filter(|regexp| !regexp.is_empty())
        .ok_or_else(|| TaskError::Invalid(format!("{location}.regexp is required")))?;
    regex::Regex::new(regexp)
        .map_err(|error| TaskError::Invalid(format!("{location}.regexp is invalid: {error}")))?;
    let capture = |key: &str| parse_capture_index(pattern_map, key, location);
    Ok(ProblemPattern {
        regexp: regexp.to_string(),
        file: capture("file")?,
        line: capture("line")?,
        column: capture("column")?,
        severity: capture("severity")?,
        message: capture("message")?,
        code: capture("code")?,
        // VSCode clears `loop` on non-final patterns; only a final pattern can loop.
        loop_pattern: is_last
            && pattern_map
                .get("loop")
                .and_then(Value::as_bool)
                .unwrap_or(false),
    })
}

fn parse_capture_index(
    map: &serde_json::Map<String, Value>,
    key: &str,
    location: &str,
) -> Result<Option<usize>, TaskError> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .filter(|value| *value > 0)
            .map(|value| Some(value as usize))
            .ok_or_else(|| {
                TaskError::Invalid(format!("{location}.{key} must be a positive capture index"))
            }),
    }
}

fn parse_background_matcher(
    value: Option<&Value>,
    matcher_location: &str,
) -> Result<Option<ProblemBackgroundMatcher>, TaskError> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let base = format!("{matcher_location}.background");
    let map = value
        .as_object()
        .ok_or_else(|| TaskError::Invalid(format!("{base} must be an object")))?;
    let (begins_pattern, begins_file) =
        parse_watching_pattern(map.get("beginsPattern"), &format!("{base}.beginsPattern"))?;
    let (ends_pattern, ends_file) =
        parse_watching_pattern(map.get("endsPattern"), &format!("{base}.endsPattern"))?;
    if begins_pattern.is_none() && ends_pattern.is_none() {
        return Err(TaskError::Invalid(format!(
            "{base} requires beginsPattern or endsPattern"
        )));
    }
    Ok(Some(ProblemBackgroundMatcher {
        active_on_start: map
            .get("activeOnStart")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        begins_pattern,
        ends_pattern,
        begins_file,
        ends_file,
    }))
}

fn parse_watching_pattern(
    value: Option<&Value>,
    location: &str,
) -> Result<(Option<String>, Option<usize>), TaskError> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok((None, None));
    };
    let (regexp, file) = match value {
        Value::String(text) => (text.as_str(), None),
        Value::Object(map) => {
            let Some(regexp) = map.get("regexp").and_then(Value::as_str) else {
                return Err(TaskError::Invalid(format!(
                    "{location}.regexp must be a non-empty string"
                )));
            };
            let file = match map.get("file") {
                None | Some(Value::Null) => None,
                Some(value) => Some(
                    value
                        .as_u64()
                        .filter(|value| *value > 0)
                        .map(|value| value as usize)
                        .ok_or_else(|| {
                            TaskError::Invalid(format!(
                                "{location}.file must be a positive capture index"
                            ))
                        })?,
                ),
            };
            (regexp, file)
        }
        _ => {
            return Err(TaskError::Invalid(format!(
                "{location} must be a non-empty string or object with regexp"
            )))
        }
    };
    let text = regexp.trim();
    if text.is_empty() {
        return Err(TaskError::Invalid(format!(
            "{location} must be a non-empty string or object with regexp"
        )));
    }
    regex::Regex::new(text)
        .map_err(|error| TaskError::Invalid(format!("{location} is invalid: {error}")))?;
    Ok((Some(text.to_string()), file))
}

pub(crate) fn parse_file_location(value: Option<&Value>) -> Result<ProblemFileLocation, String> {
    match value {
        None | Some(Value::Null) => Ok(ProblemFileLocation::Auto),
        Some(Value::String(kind)) if kind.eq_ignore_ascii_case("absolute") => {
            Ok(ProblemFileLocation::Absolute)
        }
        Some(Value::String(kind)) if kind.eq_ignore_ascii_case("relative") => {
            Ok(ProblemFileLocation::Relative(None))
        }
        Some(Value::String(kind)) if kind.eq_ignore_ascii_case("autoDetect") => {
            Ok(ProblemFileLocation::Auto)
        }
        Some(Value::Array(items)) => {
            let kind = items
                .first()
                .and_then(Value::as_str)
                .unwrap_or("autoDetect");
            if kind.eq_ignore_ascii_case("absolute") {
                Ok(ProblemFileLocation::Absolute)
            } else if kind.eq_ignore_ascii_case("relative") {
                Ok(ProblemFileLocation::Relative(
                    items.get(1).and_then(Value::as_str).map(str::to_string),
                ))
            } else {
                Ok(ProblemFileLocation::Auto)
            }
        }
        _ => Err("fileLocation must be a string or [kind, base] array".into()),
    }
}

fn normalize_matcher_severity(value: &str) -> Result<String, String> {
    match value.to_ascii_lowercase().as_str() {
        "error" => Ok("error".into()),
        "warning" | "warn" => Ok("warning".into()),
        "info" | "information" | "note" => Ok("info".into()),
        other => Err(format!("unsupported severity `{other}`")),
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
    fn prompt_on_close_follows_vscode_defaults_and_explicit_overrides() {
        let tasks = parse_tasks(
            r#"{
                "tasks": [
                    { "label": "implicit", "command": "echo" },
                    { "label": "background", "command": "tool", "isBackground": true },
                    { "label": "foreground", "command": "tool", "isBackground": false },
                    { "label": "explicit-bg", "command": "tool", "isBackground": true, "promptOnClose": true },
                    { "label": "explicit-fg", "command": "tool", "promptOnClose": false },
                    { "label": "legacy-watch", "command": "tool", "isWatching": true }
                ]
            }"#,
            Path::new("tasks.json"),
        )
        .unwrap();
        let prompt = |label: &str| {
            tasks
                .iter()
                .find(|task| task.label == label)
                .unwrap()
                .prompt_on_close
        };
        assert!(prompt("implicit"));
        assert!(!prompt("background"));
        assert!(prompt("foreground"));
        assert!(prompt("explicit-bg"));
        assert!(!prompt("explicit-fg"));
        assert!(!prompt("legacy-watch"));
    }

    #[test]
    fn applies_platform_specific_task_overrides() {
        let text = r#"{
            "version": "2.0.0",
            "tasks": [
                {
                    "label": "build",
                    "command": "cc",
                    "args": ["main.c"],
                    "group": "build",
                    "options": { "cwd": "base", "env": { "BASE": "1" } },
                    "windows": {
                        "command": "cl.exe",
                        "args": ["/nologo", "main.c"],
                        "type": "shell",
                        "group": { "kind": "build", "isDefault": true },
                        "isBackground": true,
                        "options": { "cwd": "win", "env": { "WINDOWS": "1" } }
                    },
                    "linux": {
                        "command": "gcc",
                        "args": ["-O2", "main.c"],
                        "group": "test"
                    },
                    "osx": { "command": "clang", "args": ["main.c"] }
                },
                {
                    "label": "composite",
                    "dependsOn": ["build"],
                    "windows": { "dependsOn": ["windows-prep"] }
                }
            ]
        }"#;
        let source = Path::new("tasks.json");

        let windows = parse_tasks_for_platform(text, source, "windows").unwrap();
        assert_eq!(windows[0].command, "cl.exe");
        assert_eq!(windows[0].args, vec!["/nologo", "main.c"]);
        assert_eq!(windows[0].execution, TaskExecution::Shell);
        assert_eq!(windows[0].group, TaskGroup::Build);
        assert!(windows[0].is_default);
        assert!(windows[0].is_background);
        assert_eq!(windows[0].options.cwd.as_deref(), Some("win"));
        assert_eq!(
            windows[0].options.env.get("WINDOWS").map(String::as_str),
            Some("1")
        );
        assert!(!windows[0].options.env.contains_key("BASE"));
        assert_eq!(windows[1].depends_on, vec!["windows-prep"]);

        let linux = parse_tasks_for_platform(text, source, "linux").unwrap();
        assert_eq!(linux[0].command, "gcc");
        assert_eq!(linux[0].args, vec!["-O2", "main.c"]);
        assert_eq!(linux[0].execution, TaskExecution::Process);
        assert_eq!(linux[0].group, TaskGroup::Test);
        assert!(!linux[0].is_default);
        assert!(!linux[0].is_background);
        assert_eq!(linux[0].options.cwd.as_deref(), Some("base"));
        assert_eq!(
            linux[0].options.env.get("BASE").map(String::as_str),
            Some("1")
        );
        assert_eq!(linux[1].depends_on, vec!["build"]);

        let macos = parse_tasks_for_platform(text, source, "macos").unwrap();
        assert_eq!(macos[0].command, "clang");
        assert_eq!(macos[0].args, vec!["main.c"]);

        let unknown = parse_tasks_for_platform(text, source, "freebsd").unwrap();
        assert_eq!(unknown[0].command, "cc");
    }

    #[test]
    fn platform_override_validation_and_deferred_command() {
        let source = Path::new("tasks.json");
        let win_only = r#"{"tasks":[
            {"label":"win-only","windows":{"command":"cmd.exe","args":["/C","echo ok"]}}
        ]}"#;
        let windows = parse_tasks_for_platform(win_only, source, "windows").unwrap();
        assert_eq!(windows[0].command, "cmd.exe");
        assert_eq!(windows[0].args, vec!["/C", "echo ok"]);
        assert!(matches!(
            parse_tasks_for_platform(win_only, source, "linux"),
            Err(TaskError::Invalid(_))
        ));

        let malformed = r#"{"tasks":[
            {"label":"bad","command":"cc","windows":"not-an-object"}
        ]}"#;
        assert!(matches!(
            parse_tasks_for_platform(malformed, source, "windows"),
            Err(TaskError::Invalid(_))
        ));
        let linux = parse_tasks_for_platform(malformed, source, "linux").unwrap();
        assert_eq!(linux[0].command, "cc");
    }

    #[test]
    fn rejects_task_without_command() {
        let error = parse_tasks(r#"{"tasks":[{"label":"broken"}]}"#, Path::new("x")).unwrap_err();
        assert!(matches!(error, TaskError::Invalid(_)));
    }

    #[test]
    fn parses_compound_and_background_tasks() {
        let tasks = parse_tasks(
            r#"{
                "tasks": [
                    {
                        "label": "all",
                        "dependsOn": ["compile", "watch"],
                        "dependsOrder": "sequence"
                    },
                    {
                        "label": "compile",
                        "command": "cargo",
                        "args": ["build"]
                    },
                    {
                        "label": "watch",
                        "command": "cargo",
                        "args": ["watch"],
                        "isBackground": true
                    }
                ]
            }"#,
            Path::new("tasks.json"),
        )
        .unwrap();
        assert_eq!(tasks[0].command, "");
        assert_eq!(tasks[0].depends_on, vec!["compile", "watch"]);
        assert!(!tasks[0].is_background);
        assert!(tasks[2].is_background);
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
    #[test]
    fn loads_user_tasks_and_inputs_with_workspace_overrides() {
        let root = std::env::temp_dir().join(format!(
            "rc-task-layers-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let user_path = root.join("user/tasks.json");
        let vscode_path = root.join("workspace/.vscode/tasks.json");
        let rustcode_path = root.join("workspace/.rustcode/tasks.json");
        for path in [&user_path, &vscode_path, &rustcode_path] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        }
        std::fs::write(
            &user_path,
            r#"{
                "tasks": [
                    { "label": "build", "command": "user-build" },
                    {
                        "label": "global-only",
                        "command": "global",
                        "windows": { "command": "global-windows" }
                    }
                ],
                "inputs": [{
                    "id": "target",
                    "type": "pickString",
                    "options": ["user"],
                    "default": "user"
                }]
            }"#,
        )
        .unwrap();
        std::fs::write(
            &vscode_path,
            r#"{
                "tasks": [{ "label": "build", "command": "vscode-build" }],
                "inputs": [{
                    "id": "target",
                    "type": "pickString",
                    "options": ["vscode"],
                    "default": "vscode"
                }]
            }"#,
        )
        .unwrap();
        std::fs::write(
            &rustcode_path,
            r#"{
                "tasks": [{ "label": "build", "command": "rustcode-build" }],
                "inputs": [{
                    "id": "target",
                    "type": "pickString",
                    "options": ["rustcode"],
                    "default": "rustcode"
                }]
            }"#,
        )
        .unwrap();

        let paths = [user_path, vscode_path, rustcode_path];
        let registry = ProblemMatcherRegistry::new();
        let windows = load_tasks_layers(&paths, "windows", &registry).unwrap();
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].label, "build");
        assert_eq!(windows[0].command, "rustcode-build");
        assert_eq!(windows[1].label, "global-only");
        assert_eq!(windows[1].command, "global-windows");

        let linux = load_tasks_layers(&paths, "linux", &registry).unwrap();
        assert_eq!(linux[0].command, "rustcode-build");
        assert_eq!(linux[1].command, "global");

        let inputs = load_task_inputs_layers(&paths).unwrap();
        assert_eq!(inputs.len(), 1);
        let target = inputs.get("target").expect("merged input");
        assert_eq!(target.default.as_deref(), Some("rustcode"));
        match &target.kind {
            TaskInputKind::PickString { options } => {
                assert_eq!(options.len(), 1);
                assert_eq!(options[0].value, "rustcode");
            }
            other => panic!("unexpected input kind: {other:?}"),
        }

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn parses_dependencies_order_and_problem_matchers() {
        let tasks = parse_tasks(
            r#"{
                "tasks": [{
                    "label": "all",
                    "command": "echo",
                    "dependsOn": ["compile", {"task": "lint"}, {"task": "compile"}],
                    "dependsOrder": "sequence",
                    "problemMatcher": [
                        "$rustc",
                        {
                            "owner": "custom",
                            "source": "mytool",
                            "severity": "warning",
                            "fileLocation": ["relative", "${workspaceFolder}"],
                            "pattern": {
                                "regexp": "^(\\S+):(\\d+):(\\d+): (.*)$",
                                "file": 1,
                                "line": 2,
                                "column": 3,
                                "message": 4
                            }
                        }
                    ]
                }]
            }"#,
            Path::new("/repo/.vscode/tasks.json"),
        )
        .unwrap();
        let task = &tasks[0];
        assert_eq!(task.depends_on, vec!["compile", "lint"]);
        assert_eq!(task.depends_order, TaskDependsOrder::Sequence);
        assert_eq!(task.problem_matcher.len(), 2);
        assert_eq!(
            task.problem_matcher[0],
            TaskProblemMatcher::Builtin("$rustc".into())
        );
        match &task.problem_matcher[1] {
            TaskProblemMatcher::Custom(custom) => {
                assert_eq!(custom.owner, "custom");
                assert_eq!(custom.source.as_deref(), Some("mytool"));
                assert_eq!(custom.severity.as_deref(), Some("warning"));
                assert_eq!(
                    custom.file_location,
                    ProblemFileLocation::Relative(Some("${workspaceFolder}".into()))
                );
                assert_eq!(custom.patterns.len(), 1);
                assert_eq!(custom.patterns[0].file, Some(1));
                assert_eq!(custom.patterns[0].line, Some(2));
                assert_eq!(custom.patterns[0].column, Some(3));
                assert_eq!(custom.patterns[0].message, Some(4));
            }
            other => panic!("expected custom matcher, got {other:?}"),
        }
    }

    #[test]
    fn parses_base_problem_matcher_and_overrides() {
        let tasks = parse_tasks(
            r#"{
                "tasks": [
                    {
                        "label": "gcc-based",
                        "type": "process",
                        "command": "gcc",
                        "isBackground": true,
                        "problemMatcher": {
                            "base": "$GCC",
                            "owner": "my-gcc",
                            "source": "My GCC",
                            "severity": "warning",
                            "fileLocation": ["relative", "${workspaceFolder}"],
                            "background": {
                                "activeOnStart": true,
                                "beginsPattern": "start",
                                "endsPattern": "end"
                            }
                        }
                    },
                    {
                        "label": "tsc-pattern-override",
                        "type": "process",
                        "command": "tsc",
                        "problemMatcher": {
                            "base": "$tsc",
                            "pattern": {
                                "regexp": "^(\\S+):(\\d+): (.*)$",
                                "file": 1,
                                "line": 2,
                                "message": 3
                            }
                        }
                    }
                ]
            }"#,
            Path::new("tasks.json"),
        )
        .unwrap();
        assert_eq!(tasks.len(), 2);
        assert!(tasks[0].waits_for_background_ready());
        match &tasks[0].problem_matcher[0] {
            TaskProblemMatcher::Base(base) => {
                assert_eq!(base.base, "$gcc");
                assert_eq!(base.owner.as_deref(), Some("my-gcc"));
                assert_eq!(base.source.as_deref(), Some("My GCC"));
                assert_eq!(base.severity.as_deref(), Some("warning"));
                assert_eq!(
                    base.file_location,
                    Some(ProblemFileLocation::Relative(Some(
                        "${workspaceFolder}".into()
                    )))
                );
                assert!(base.patterns.is_none());
                let background = base.background.as_ref().expect("background override");
                assert!(background.active_on_start);
                assert_eq!(background.begins_pattern.as_deref(), Some("start"));
                assert_eq!(background.ends_pattern.as_deref(), Some("end"));
            }
            other => panic!("expected base matcher, got {other:?}"),
        }
        match &tasks[1].problem_matcher[0] {
            TaskProblemMatcher::Base(base) => {
                assert_eq!(base.base, "$tsc");
                let patterns = base.patterns.as_ref().expect("pattern override");
                assert_eq!(patterns.len(), 1);
                assert_eq!(patterns[0].file, Some(1));
            }
            other => panic!("expected overridden base matcher, got {other:?}"),
        }

        let error = parse_tasks(
            r#"{"tasks":[{"label":"bad","command":"x","problemMatcher":{"base":"$missing"}}]}"#,
            Path::new("tasks.json"),
        )
        .unwrap_err();
        assert!(error.to_string().contains("unsupported base `$missing`"));
    }

    #[test]
    fn parses_multi_pattern_matcher_and_legacy_watching_aliases() {
        let tasks = parse_tasks(
            r#"{
                "tasks": [{
                    "label": "lint watch",
                    "command": "mylint",
                    "args": ["--watch"],
                    "isWatching": true,
                    "problemMatcher": {
                        "owner": "mylint",
                        "pattern": [
                            {
                                "regexp": "^CHECK (.+)$",
                                "file": 1
                            },
                            {
                                "regexp": "^\\s+(\\d+):(\\d+) (error|warning): (.+)$",
                                "line": 1,
                                "column": 2,
                                "severity": 3,
                                "message": 4,
                                "loop": true
                            }
                        ],
                        "watching": {
                            "activeOnStart": true,
                            "beginsPattern": {"regexp": "checking (.+)", "file": 1},
                            "endsPattern": "ready"
                        }
                    }
                }]
            }"#,
            Path::new("tasks.json"),
        )
        .unwrap();
        let task = &tasks[0];
        assert!(task.is_background);
        assert!(task.waits_for_background_ready());
        match &task.problem_matcher[0] {
            TaskProblemMatcher::Custom(custom) => {
                assert_eq!(custom.patterns.len(), 2);
                assert_eq!(custom.patterns[0].file, Some(1));
                assert_eq!(custom.patterns[0].message, None);
                assert_eq!(custom.patterns[1].file, None);
                assert_eq!(custom.patterns[1].line, Some(1));
                assert_eq!(custom.patterns[1].column, Some(2));
                assert_eq!(custom.patterns[1].severity, Some(3));
                assert_eq!(custom.patterns[1].message, Some(4));
                assert!(!custom.patterns[0].loop_pattern);
                assert!(custom.patterns[1].loop_pattern);
                let background = custom.background.as_ref().unwrap();
                assert!(background.active_on_start);
                assert_eq!(background.begins_pattern.as_deref(), Some("checking (.+)"));
                assert_eq!(background.begins_file, Some(1));
                assert_eq!(background.ends_pattern.as_deref(), Some("ready"));
                assert_eq!(background.ends_file, None);
            }
            other => panic!("expected custom matcher, got {other:?}"),
        }

        let empty = parse_tasks(
            r#"{"tasks":[{"label":"bad","command":"x","problemMatcher":{"pattern":[]}}]}"#,
            Path::new("tasks.json"),
        )
        .unwrap_err();
        assert!(
            matches!(empty, TaskError::Invalid(message) if message.contains("non-empty object or array"))
        );
        let no_message = parse_tasks(
            r#"{"tasks":[{"label":"bad","command":"x","problemMatcher":{"pattern":[{"regexp":"^(.+)$","file":1}]}}]}"#,
            Path::new("tasks.json"),
        )
        .unwrap_err();
        assert!(
            matches!(no_message, TaskError::Invalid(message) if message.contains("message capture"))
        );
    }

    #[test]
    fn non_final_pattern_loop_flag_is_cleared() {
        let tasks = parse_tasks(
            r#"{
                "tasks": [{
                    "label": "loop",
                    "command": "lint",
                    "problemMatcher": {
                        "pattern": [
                            {"regexp": "^FILE (.+)$", "file": 1, "loop": true},
                            {"regexp": "^  (.*)$", "message": 1}
                        ]
                    }
                }]
            }"#,
            Path::new("tasks.json"),
        )
        .unwrap();
        match &tasks[0].problem_matcher[0] {
            TaskProblemMatcher::Custom(custom) => {
                assert!(!custom.patterns[0].loop_pattern);
                assert!(!custom.patterns[1].loop_pattern);
            }
            other => panic!("expected custom matcher, got {other:?}"),
        }
    }

    #[test]
    fn parses_legacy_watched_regex_fields_and_validates_watching_objects() {
        let tasks = parse_tasks(
            r#"{
                "tasks": [{
                    "label": "legacy-watch",
                    "command": "builder",
                    "problemMatcher": {
                        "pattern": {"regexp": "^(.+):(\\d+): (.*)$", "file": 1, "line": 2, "message": 3},
                        "watchedTaskBeginsRegExp": "watch starting",
                        "watchedTaskEndsRegExp": "watch ready"
                    }
                }]
            }"#,
            Path::new("tasks.json"),
        )
        .unwrap();
        match &tasks[0].problem_matcher[0] {
            TaskProblemMatcher::Custom(custom) => {
                let background = custom.background.as_ref().unwrap();
                assert!(!background.active_on_start);
                assert_eq!(background.begins_pattern.as_deref(), Some("watch starting"));
                assert_eq!(background.ends_pattern.as_deref(), Some("watch ready"));
                assert_eq!(background.begins_file, None);
                assert_eq!(background.ends_file, None);
            }
            other => panic!("expected custom matcher, got {other:?}"),
        }

        for (pattern, expected) in [
            (
                r#"{"regexp":"^check (.+)$","file":0}"#,
                "beginsPattern.file must be a positive capture index",
            ),
            (r#"{"regexp":"["}"#, "beginsPattern is invalid"),
            (
                r#"42"#,
                "beginsPattern must be a non-empty string or object",
            ),
        ] {
            let json = format!(
                r#"{{"tasks":[{{"label":"bad","command":"x","problemMatcher":{{"pattern":{{"regexp":"^(.+)$","file":1,"message":1}},"background":{{"beginsPattern":{pattern}}}}}}}]}}"#
            );
            let error = parse_tasks(&json, Path::new("tasks.json")).unwrap_err();
            assert!(
                matches!(error, TaskError::Invalid(message) if message.contains(expected)),
                "unexpected error for {pattern}"
            );
        }
    }

    #[test]
    fn parses_background_problem_matcher_and_validates_patterns() {
        let tasks = parse_tasks(
            r#"{
                "tasks": [{
                    "label": "watch",
                    "command": "tool",
                    "isBackground": true,
                    "problemMatcher": {
                        "owner": "watch",
                        "pattern": {"regexp": "^(\\S+):(\\d+): (.*)$", "file": 1, "line": 2, "message": 3},
                        "background": {
                            "activeOnStart": true,
                            "beginsPattern": "watching",
                            "endsPattern": "ready"
                        }
                    }
                }]
            }"#,
            Path::new("tasks.json"),
        )
        .unwrap();
        assert!(tasks[0].waits_for_background_ready());
        match &tasks[0].problem_matcher[0] {
            TaskProblemMatcher::Custom(custom) => {
                let background = custom.background.as_ref().unwrap();
                assert!(background.active_on_start);
                assert_eq!(background.begins_pattern.as_deref(), Some("watching"));
                assert_eq!(background.ends_pattern.as_deref(), Some("ready"));
            }
            other => panic!("expected custom matcher, got {other:?}"),
        }

        let invalid = parse_tasks(
            r#"{"tasks":[{"label":"watch","command":"tool","problemMatcher":{"pattern":{"regexp":"^(.+)$","file":1,"message":1},"background":{"endsPattern":"["}}}]}"#,
            Path::new("tasks.json"),
        )
        .unwrap_err();
        assert!(
            matches!(invalid, TaskError::Invalid(message) if message.contains("background.endsPattern"))
        );
    }

    #[test]
    fn rejects_invalid_custom_problem_matcher_regex() {
        let error = parse_tasks(
            r#"{
                "tasks": [{
                    "label": "bad",
                    "command": "echo",
                    "problemMatcher": {
                        "pattern": {
                            "regexp": "[",
                            "file": 1,
                            "message": 2
                        }
                    }
                }]
            }"#,
            Path::new("tasks.json"),
        )
        .unwrap_err();
        assert!(
            matches!(error, TaskError::Invalid(message) if message.contains("regexp is invalid"))
        );

        let unsupported = parse_tasks(
            r#"{"tasks":[{"label":"bad","command":"echo","problemMatcher":"$unknown"}]}"#,
            Path::new("tasks.json"),
        )
        .unwrap_err();
        assert!(
            matches!(unsupported, TaskError::Invalid(message) if message.contains("unknown problem matcher"))
        );
    }

    #[test]
    fn parses_prompt_pick_and_command_task_inputs() {
        let inputs = parse_task_inputs(
            r#"{
                "inputs": [
                    {
                        "id": "target",
                        "type": "promptString",
                        "description": "Build target",
                        "default": "release",
                        "password": true
                    },
                    {
                        "id": "mode",
                        "type": "pickString",
                        "options": ["check", {"label": "Build only", "value": "build"}],
                        "default": "build"
                    },
                    {
                        "id": "dynamic",
                        "type": "command",
                        "command": "demo.choose",
                        "args": {"flavor": "fast", "items": [1, 2]}
                    }
                ],
                "tasks": []
            }"#,
            Path::new("tasks.json"),
        )
        .unwrap();
        assert_eq!(inputs.len(), 3);
        assert_eq!(inputs[0].id, "target");
        assert_eq!(inputs[0].description.as_deref(), Some("Build target"));
        assert_eq!(inputs[0].default.as_deref(), Some("release"));
        assert!(matches!(
            inputs[0].kind,
            TaskInputKind::PromptString { password: true }
        ));
        match &inputs[1].kind {
            TaskInputKind::PickString { options } => {
                assert_eq!(options.len(), 2);
                assert_eq!(options[1].label, "Build only");
                assert_eq!(options[1].value, "build");
            }
            other => panic!("expected pickString, got {other:?}"),
        }
        match &inputs[2].kind {
            TaskInputKind::Command { command, args } => {
                assert_eq!(command, "demo.choose");
                assert_eq!(
                    args,
                    &serde_json::json!({"flavor": "fast", "items": [1, 2]})
                );
            }
            other => panic!("expected command input, got {other:?}"),
        }

        let duplicate = parse_task_inputs(
            r#"{"inputs":[{"id":"x","type":"promptString"},{"id":"x","type":"promptString"}]}"#,
            Path::new("tasks.json"),
        )
        .unwrap_err();
        assert!(
            matches!(duplicate, TaskError::Invalid(message) if message.contains("duplicate task input id"))
        );
    }

    #[test]
    fn command_task_input_validates_command_and_args() {
        for (json, expected) in [
            (
                r#"{"inputs":[{"id":"x","type":"command"}]}"#,
                "requires a non-empty command",
            ),
            (
                r#"{"inputs":[{"id":"x","type":"command","command":"demo.run","args":42}]}"#,
                "args must be an object, array or string",
            ),
        ] {
            let error = parse_task_inputs(json, Path::new("tasks.json")).unwrap_err();
            assert!(
                matches!(error, TaskError::Invalid(message) if message.contains(expected)),
                "unexpected error for {json}"
            );
        }
        let inputs = parse_task_inputs(
            r#"{"inputs":[{"id":"a","type":"command","command":"demo.run","args":["--flag"]},{"id":"b","type":"command","command":"demo.run","args":"plain"}]}"#,
            Path::new("tasks.json"),
        )
        .unwrap();
        assert_eq!(inputs.len(), 2);
        assert!(
            matches!(&inputs[0].kind, TaskInputKind::Command { args, .. } if args == &serde_json::json!(["--flag"]))
        );
        assert!(
            matches!(&inputs[1].kind, TaskInputKind::Command { args, .. } if args == &serde_json::json!("plain"))
        );
    }
}
