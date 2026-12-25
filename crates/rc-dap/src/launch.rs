//! VSCode-compatible launch configuration parsing and adapter discovery.
//!
//! Standard `type`, `request`, `name`, `program`, `args`, `cwd`, `env` and
//! `stopOnEntry` fields are preserved for the DAP `launch`/`attach` request.
//! Because RustCode has no extension host yet, adapter executables can be
//! supplied with `debugAdapter` (on a configuration or top-level
//! `debugAdapters` map) or discovered from the PATH and installed VSCode
//! extension directories.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use thiserror::Error;

/// A launch configuration file could not be loaded or parsed.
#[derive(Debug, Error)]
pub enum LaunchError {
    #[error("failed to read {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid launch.json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid launch configuration: {0}")]
    Invalid(String),
}

/// How RustCode starts a debug adapter process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugAdapterSpec {
    pub command: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub env: BTreeMap<String, String>,
}

impl DebugAdapterSpec {
    pub fn new(command: impl Into<String>) -> Self {
        Self {
            command: command.into(),
            args: Vec::new(),
            cwd: None,
            env: BTreeMap::new(),
        }
    }

    fn validate(&self) -> Result<(), LaunchError> {
        if self.command.trim().is_empty() {
            return Err(LaunchError::Invalid(
                "debug adapter command cannot be empty".into(),
            ));
        }
        Ok(())
    }
}

/// One resolved entry from `launch.json`.
#[derive(Debug, Clone, PartialEq)]
pub struct LaunchConfiguration {
    pub name: String,
    /// VSCode debugger type, for example `lldb`, `cppdbg`, or `debugpy`.
    /// Compound entries use the synthetic kind `compound`.
    pub kind: String,
    /// `launch` or `attach`. Compound entries use `launch`.
    pub request: String,
    pub adapter: DebugAdapterSpec,
    /// Fully expanded arguments sent to the DAP `launch` or `attach` request.
    /// Compound entries store `null`.
    pub arguments: Value,
    pub stop_on_entry: bool,
    /// VSCode task label to run and complete/ready before starting the session.
    pub pre_launch_task: Option<String>,
    /// VSCode task label to run after the debug session ends.
    pub post_debug_task: Option<String>,
    /// File from which this configuration was loaded.
    pub source: PathBuf,
    /// Non-empty for a VS Code `compounds` entry: names of configurations
    /// launched together, in declaration order.
    pub compound_members: Vec<String>,
    /// For compound entries, stop all sibling sessions when one is stopped.
    pub stop_all: bool,
}

impl LaunchConfiguration {
    pub fn is_compound(&self) -> bool {
        !self.compound_members.is_empty()
    }
}

/// Load configurations from `.vscode/launch.json` and `.rustcode/launch.json`.
/// Both files are merged in that order when present, matching task loading.
pub fn load_launch_configurations(
    workspace_root: &Path,
    active_file: Option<&Path>,
) -> Result<Vec<LaunchConfiguration>, LaunchError> {
    let mut configurations = Vec::new();
    for relative in [".vscode/launch.json", ".rustcode/launch.json"] {
        let path = workspace_root.join(relative);
        if !path.is_file() {
            continue;
        }
        let text = std::fs::read_to_string(&path).map_err(|source| LaunchError::Io {
            path: path.clone(),
            source,
        })?;
        configurations.extend(parse_launch_configurations(
            &text,
            &path,
            workspace_root,
            active_file,
        )?);
    }
    Ok(configurations)
}

/// Parse one JSONC launch document into resolved configurations.
pub fn parse_launch_configurations(
    text: &str,
    source: &Path,
    workspace_root: &Path,
    active_file: Option<&Path>,
) -> Result<Vec<LaunchConfiguration>, LaunchError> {
    let document = jsonc::parse(text)?;
    let configurations = document
        .get("configurations")
        .and_then(Value::as_array)
        .ok_or_else(|| LaunchError::Invalid("missing configurations array".into()))?;
    let adapters = document
        .get("debugAdapters")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let context = VariableContext {
        workspace_root,
        active_file,
    };

    let mut resolved = Vec::with_capacity(configurations.len());
    for (index, item) in configurations.iter().enumerate() {
        let Some(object) = item.as_object() else {
            return Err(LaunchError::Invalid(format!(
                "configuration #{index} must be an object"
            )));
        };
        let name = required_string(object, "name", index)?;
        let kind = required_string(object, "type", index)?;
        let request = required_string(object, "request", index)?.to_ascii_lowercase();
        if request != "launch" && request != "attach" {
            return Err(LaunchError::Invalid(format!(
                "configuration `{name}` has unsupported request `{request}` (expected launch or attach)"
            )));
        }

        let adapter_value = object.get("debugAdapter").or_else(|| adapters.get(&kind));
        let adapter = if let Some(value) = adapter_value {
            parse_adapter_value(value, &context).map_err(|error| {
                LaunchError::Invalid(format!("configuration `{name}` adapter: {error}"))
            })?
        } else if let Some(command) = object.get("debugAdapterCommand") {
            let command = command
                .as_str()
                .ok_or_else(|| {
                    LaunchError::Invalid(format!(
                        "configuration `{name}` debugAdapterCommand must be a string"
                    ))
                })
                .map(|value| expand_in_context(value, &context))?;
            let args =
                parse_string_list(object.get("debugAdapterArgs"), &context).map_err(|error| {
                    LaunchError::Invalid(format!("configuration `{name}` adapter: {error}"))
                })?;
            let mut spec = DebugAdapterSpec::new(command);
            spec.args = args;
            spec
        } else {
            discover_adapter(&kind, &context).ok_or_else(|| {
                LaunchError::Invalid(format!(
                    "no debug adapter found for type `{kind}`; install an adapter or configure `debugAdapter` / top-level `debugAdapters` in launch.json"
                ))
            })?
        };
        adapter.validate()?;
        let pre_launch_task = parse_task_reference(
            object.get("preLaunchTask"),
            "preLaunchTask",
            &name,
            &context,
        )?;
        let post_debug_task = parse_task_reference(
            object.get("postDebugTask"),
            "postDebugTask",
            &name,
            &context,
        )?;

        let mut arguments = Map::new();
        for (key, value) in object {
            if matches!(
                key.as_str(),
                "debugAdapter"
                    | "debugAdapterCommand"
                    | "debugAdapterArgs"
                    | "preLaunchTask"
                    | "postDebugTask"
            ) {
                continue;
            }
            arguments.insert(key.clone(), expand_value(value, &context));
        }
        // Adapters generally default to the workspace root, but making it
        // explicit gives deterministic behavior across adapters.
        arguments
            .entry("cwd".to_string())
            .or_insert_with(|| Value::String(workspace_root.to_string_lossy().into_owned()));
        let stop_on_entry = arguments
            .get("stopOnEntry")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        resolved.push(LaunchConfiguration {
            name,
            kind,
            request,
            adapter,
            arguments: Value::Object(arguments),
            stop_on_entry,
            pre_launch_task,
            post_debug_task,
            source: source.to_path_buf(),
            compound_members: Vec::new(),
            stop_all: false,
        });
    }

    if let Some(compounds) = document.get("compounds") {
        let compounds = compounds.as_array().ok_or_else(|| {
            LaunchError::Invalid("`compounds` must be an array of compound configurations".into())
        })?;
        let single_names: std::collections::BTreeSet<String> =
            resolved.iter().map(|config| config.name.clone()).collect();
        for (index, item) in compounds.iter().enumerate() {
            let Some(object) = item.as_object() else {
                return Err(LaunchError::Invalid(format!(
                    "compound #{index} must be an object"
                )));
            };
            let name = required_string(object, "name", index)?;
            if resolved.iter().any(|config| config.name == name) {
                return Err(LaunchError::Invalid(format!(
                    "compound `{name}` duplicates an existing configuration name"
                )));
            }
            let member_values = object
                .get("configurations")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    LaunchError::Invalid(format!(
                        "compound `{name}` requires a non-empty `configurations` array"
                    ))
                })?;
            if member_values.is_empty() {
                return Err(LaunchError::Invalid(format!(
                    "compound `{name}` requires at least one member configuration"
                )));
            }
            let mut compound_members = Vec::with_capacity(member_values.len());
            for member in member_values {
                let member = member
                    .as_str()
                    .map(|value| expand_in_context(value, &context))
                    .filter(|value| !value.trim().is_empty())
                    .ok_or_else(|| {
                        LaunchError::Invalid(format!(
                            "compound `{name}` configuration entries must be non-empty strings"
                        ))
                    })?;
                if !single_names.contains(&member) {
                    return Err(LaunchError::Invalid(format!(
                        "compound `{name}` references unknown configuration `{member}`"
                    )));
                }
                if compound_members.contains(&member) {
                    return Err(LaunchError::Invalid(format!(
                        "compound `{name}` references configuration `{member}` more than once"
                    )));
                }
                compound_members.push(member);
            }
            let pre_launch_task = parse_task_reference(
                object.get("preLaunchTask"),
                "preLaunchTask",
                &name,
                &context,
            )?;
            let post_debug_task = parse_task_reference(
                object.get("postDebugTask"),
                "postDebugTask",
                &name,
                &context,
            )?;
            let stop_all = object
                .get("stopAll")
                .map(|value| {
                    value.as_bool().ok_or_else(|| {
                        LaunchError::Invalid(format!(
                            "compound `{name}` `stopAll` must be a boolean"
                        ))
                    })
                })
                .transpose()?
                .unwrap_or(false);
            resolved.push(LaunchConfiguration {
                name,
                kind: "compound".into(),
                request: "launch".into(),
                adapter: DebugAdapterSpec::new(""),
                arguments: Value::Null,
                stop_on_entry: false,
                pre_launch_task,
                post_debug_task,
                source: source.to_path_buf(),
                compound_members,
                stop_all,
            });
        }
    }
    Ok(resolved)
}

fn parse_task_reference(
    value: Option<&Value>,
    field: &str,
    config_name: &str,
    context: &VariableContext<'_>,
) -> Result<Option<String>, LaunchError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(label)) => {
            let label = expand_in_context(label, context);
            if label.trim().is_empty() {
                return Err(LaunchError::Invalid(format!(
                    "configuration `{config_name}` `{field}` cannot be empty"
                )));
            }
            Ok(Some(label))
        }
        Some(Value::Object(reference)) => {
            let label = reference
                .get("label")
                .or_else(|| reference.get("task"))
                .and_then(Value::as_str)
                .map(|label| expand_in_context(label, context))
                .filter(|label| !label.trim().is_empty())
                .ok_or_else(|| {
                    LaunchError::Invalid(format!(
                        "configuration `{config_name}` `{field}` object requires a non-empty string `label`"
                    ))
                })?;
            Ok(Some(label))
        }
        Some(_) => Err(LaunchError::Invalid(format!(
            "configuration `{config_name}` `{field}` must be a task label string or object"
        ))),
    }
}

fn required_string(
    object: &Map<String, Value>,
    key: &str,
    index: usize,
) -> Result<String, LaunchError> {
    object
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_string)
        .ok_or_else(|| {
            LaunchError::Invalid(format!(
                "configuration #{index} requires a non-empty string `{key}`"
            ))
        })
}

fn parse_adapter_value(
    value: &Value,
    context: &VariableContext<'_>,
) -> Result<DebugAdapterSpec, String> {
    match value {
        Value::String(command) => {
            let command = expand_in_context(command, context);
            let spec = DebugAdapterSpec::new(command);
            spec.validate().map_err(|error| error.to_string())?;
            Ok(spec)
        }
        Value::Object(object) => {
            let command = object
                .get("command")
                .and_then(Value::as_str)
                .map(|value| expand_in_context(value, context))
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| {
                    "adapter object requires a non-empty string `command`".to_string()
                })?;
            let args = parse_string_list(object.get("args"), context)?;
            let cwd = object
                .get("cwd")
                .and_then(Value::as_str)
                .map(|value| expand_in_context(value, context))
                .filter(|value| !value.trim().is_empty())
                .map(|value| resolve_path(&value, context.workspace_root));
            let env = parse_env_map(object.get("env"), context)?;
            Ok(DebugAdapterSpec {
                command,
                args,
                cwd,
                env,
            })
        }
        _ => Err("adapter must be a command string or an object with `command`".into()),
    }
}

fn parse_string_list(
    value: Option<&Value>,
    context: &VariableContext<'_>,
) -> Result<Vec<String>, String> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let items = value
        .as_array()
        .ok_or_else(|| "`args` must be an array of strings".to_string())?;
    items
        .iter()
        .map(|item| match item {
            Value::String(text) => Ok(expand_in_context(text, context)),
            Value::Number(number) => Ok(number.to_string()),
            Value::Bool(flag) => Ok(flag.to_string()),
            _ => Err("`args` entries must be scalar values".into()),
        })
        .collect()
}

fn parse_env_map(
    value: Option<&Value>,
    context: &VariableContext<'_>,
) -> Result<BTreeMap<String, String>, String> {
    let Some(value) = value else {
        return Ok(BTreeMap::new());
    };
    let entries = value
        .as_object()
        .ok_or_else(|| "`env` must be an object".to_string())?;
    let mut env = BTreeMap::new();
    for (key, item) in entries {
        let value = match item {
            Value::String(text) => expand_in_context(text, context),
            Value::Number(number) => number.to_string(),
            Value::Bool(flag) => flag.to_string(),
            Value::Null => String::new(),
            _ => return Err(format!("environment variable `{key}` must be a scalar")),
        };
        env.insert(key.clone(), value);
    }
    Ok(env)
}

fn resolve_path(value: &str, workspace_root: &Path) -> PathBuf {
    let path = PathBuf::from(value);
    if path.is_absolute() {
        path
    } else {
        workspace_root.join(path)
    }
}

struct VariableContext<'a> {
    workspace_root: &'a Path,
    active_file: Option<&'a Path>,
}

fn expand_value(value: &Value, context: &VariableContext<'_>) -> Value {
    match value {
        Value::String(text) => Value::String(expand_in_context(text, context)),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| expand_value(item, context))
                .collect(),
        ),
        Value::Object(entries) => Value::Object(
            entries
                .iter()
                .map(|(key, value)| (key.clone(), expand_value(value, context)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Expand the common VSCode launch variables. Unknown variables stay intact so
/// adapter-specific placeholders are not silently corrupted.
pub fn expand_variables(input: &str, context_root: &Path, active_file: Option<&Path>) -> String {
    let context = VariableContext {
        workspace_root: context_root,
        active_file,
    };
    expand_in_context(input, &context)
}

fn expand_in_context(input: &str, context: &VariableContext<'_>) -> String {
    let mut output = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("${") {
        output.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            output.push_str(&rest[start..]);
            return output;
        };
        let name = &after[..end];
        if let Some(value) = variable_value(name, context) {
            output.push_str(&value);
        } else {
            output.push_str(&rest[start..start + 2 + end + 1]);
        }
        rest = &after[end + 1..];
    }
    output.push_str(rest);
    output
}

fn variable_value(name: &str, context: &VariableContext<'_>) -> Option<String> {
    let root = context.workspace_root;
    let active = context.active_file;
    let value = match name {
        "workspaceFolder" | "fileWorkspaceFolder" => root.to_string_lossy().into_owned(),
        "workspaceFolderBasename" => root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        "cwd" => root.to_string_lossy().into_owned(),
        "pathSeparator" | "/" => std::path::MAIN_SEPARATOR.to_string(),
        "file" => active?.to_string_lossy().into_owned(),
        "relativeFile" => {
            let file = active?;
            file.strip_prefix(root)
                .unwrap_or(file)
                .to_string_lossy()
                .into_owned()
        }
        "fileBasename" => active?
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        "fileBasenameNoExtension" => active?
            .file_stem()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        "fileDirname" => active?
            .parent()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default(),
        "fileExtname" => active?
            .extension()
            .map(|ext| format!(".{}", ext.to_string_lossy()))
            .unwrap_or_default(),
        other if other.starts_with("env:") => {
            let key = other.strip_prefix("env:")?;
            std::env::var(key).ok()?
        }
        _ => return None,
    };
    Some(value)
}

fn discover_adapter(kind: &str, context: &VariableContext<'_>) -> Option<DebugAdapterSpec> {
    let lower = kind.to_ascii_lowercase();
    match lower.as_str() {
        "lldb" | "codelldb" | "rust" | "rust-lldb" => discover_lldb_adapter(),
        "cppdbg" | "cppvsdbg" => discover_cpptools_adapter(),
        "gdb" => which("gdb").map(|command| {
            let mut spec = DebugAdapterSpec::new(command.to_string_lossy());
            spec.args.push("--interpreter=dap".into());
            spec
        }),
        "python" | "debugpy" => discover_python_adapter(),
        _ => {
            // An explicit type that names an executable (for example a custom
            // in-house adapter on PATH) works without extra configuration.
            which(kind).map(|command| DebugAdapterSpec::new(command.to_string_lossy()))
        }
    }
    .map(|mut spec| {
        if spec.cwd.is_none() {
            spec.cwd = Some(context.workspace_root.to_path_buf());
        }
        spec
    })
}

fn discover_lldb_adapter() -> Option<DebugAdapterSpec> {
    if let Some(path) = extension_adapter(
        "vadimcn.vscode-lldb-",
        if cfg!(windows) {
            "adapter/codelldb.exe"
        } else {
            "adapter/codelldb"
        },
    ) {
        return Some(DebugAdapterSpec::new(path.to_string_lossy()));
    }
    for candidate in ["lldb-dap", "lldb-vscode", "codelldb", "rust-lldb-dap"] {
        if let Some(path) = which(candidate) {
            return Some(DebugAdapterSpec::new(path.to_string_lossy()));
        }
    }
    None
}

fn discover_cpptools_adapter() -> Option<DebugAdapterSpec> {
    if let Some(path) = extension_adapter(
        "ms-vscode.cpptools-",
        if cfg!(windows) {
            "debugAdapters/bin/OpenDebugAD7.exe"
        } else {
            "debugAdapters/bin/OpenDebugAD7"
        },
    ) {
        return Some(DebugAdapterSpec::new(path.to_string_lossy()));
    }
    which("OpenDebugAD7").map(|path| DebugAdapterSpec::new(path.to_string_lossy()))
}

fn discover_python_adapter() -> Option<DebugAdapterSpec> {
    for candidate in ["python", "python3", "py"] {
        if let Some(path) = which(candidate) {
            let mut spec = DebugAdapterSpec::new(path.to_string_lossy());
            spec.args = vec!["-m".into(), "debugpy.adapter".into()];
            return Some(spec);
        }
    }
    None
}

fn extension_adapter(extension_prefix: &str, relative: &str) -> Option<PathBuf> {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)?;
    let mut roots = vec![
        home.join(".vscode").join("extensions"),
        home.join(".vscode-insiders").join("extensions"),
    ];
    if let Some(custom) = std::env::var_os("VSCODE_EXTENSIONS") {
        roots.insert(0, PathBuf::from(custom));
    }
    for root in roots {
        let Ok(entries) = std::fs::read_dir(&root) else {
            continue;
        };
        let mut matches: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(extension_prefix))
            })
            .collect();
        matches.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
        for directory in matches {
            let candidate = directory.join(relative);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let name_path = Path::new(name);
    if name_path.is_absolute() && name_path.is_file() {
        return Some(name_path.to_path_buf());
    }
    for directory in std::env::split_paths(&path) {
        let direct = directory.join(name);
        if direct.is_file() {
            return Some(direct);
        }
        #[cfg(windows)]
        if name_path.extension().is_none() {
            for extension in ["exe", "cmd", "bat"] {
                let candidate = directory.join(format!("{name}.{extension}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

/// JSONC stripping local to this crate so `rc-dap` stays independent from the
/// workspace settings/task modules.
mod jsonc {
    pub fn parse(input: &str) -> Result<serde_json::Value, serde_json::Error> {
        serde_json::from_str(&strip(input))
    }

    pub fn strip(input: &str) -> String {
        let input = input.strip_prefix('\u{feff}').unwrap_or(input);
        let bytes = input.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0usize;
        let mut in_string = false;
        let mut escaped = false;
        while i < bytes.len() {
            let byte = bytes[i];
            if in_string {
                out.push(byte);
                if escaped {
                    escaped = false;
                } else if byte == b'\\' {
                    escaped = true;
                } else if byte == b'"' {
                    in_string = false;
                }
                i += 1;
                continue;
            }
            match byte {
                b'"' => {
                    in_string = true;
                    out.push(byte);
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
                        out.push(byte);
                        i += 1;
                    }
                }
                _ => {
                    out.push(byte);
                    i += 1;
                }
            }
        }
        String::from_utf8(out).expect("stripping JSONC preserves valid UTF-8")
    }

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
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_utf8_bom_launch_json() {
        let text = "\u{feff}{\"configurations\":[{\"name\":\"bom\",\"type\":\"fake\",\"request\":\"launch\",\"debugAdapter\":\"fake-dap\"}]}";
        let configs = parse_launch_configurations(
            text,
            Path::new("D:/repo/.vscode/launch.json"),
            Path::new("D:/repo"),
            None,
        )
        .unwrap();
        assert_eq!(configs.len(), 1);
        assert_eq!(configs[0].name, "bom");
    }
    #[test]
    fn parses_jsonc_expands_variables_and_keeps_standard_arguments() {
        #[cfg(windows)]
        let root = Path::new("D:/repo");
        #[cfg(not(windows))]
        let root = Path::new("/repo");
        let active = root.join("src").join("main.rs");
        let launch = root.join(".vscode").join("launch.json");
        let expected_command = root.join("tools").join("debugger.exe").to_string_lossy().into_owned();
        let expected_program = root.join("target").join("debug").join("app.exe").to_string_lossy().into_owned();
        let expected_cwd = root.to_string_lossy().into_owned();
        let text = r#"{
            // ordinary VSCode JSONC
            "version": "0.2.0",
            "debugAdapters": {
                "my-debugger": {
                    "command": "${workspaceFolder}/tools/debugger.exe",
                    "args": ["--adapter", "--log=${env:RUSTCODE_DAP_TEST}"],
                    "cwd": "${workspaceFolder}",
                    "env": { "MODE": "test" }
                }
            },
            "configurations": [{
                "name": "Debug app",
                "type": "my-debugger",
                "request": "launch",
                "program": "${workspaceFolder}/target/debug/app.exe",
                "args": ["--input", "${fileBasename}"],
                "stopOnEntry": true,
                "env": { "APP_ENV": "dev" },
                "preLaunchTask": "build ${fileBasenameNoExtension}",
                "postDebugTask": { "label": "cleanup ${fileBasenameNoExtension}" },
                "debugAdapterCommand": "ignored-because-explicit-wins",
            },],
        }"#;
        let configs = parse_launch_configurations(text, &launch, root, Some(&active)).unwrap();
        assert_eq!(configs.len(), 1);
        let config = &configs[0];
        assert_eq!(config.name, "Debug app");
        assert_eq!(config.kind, "my-debugger");
        assert_eq!(config.request, "launch");
        assert_eq!(config.adapter.command, expected_command);
        assert_eq!(config.adapter.cwd.as_deref(), Some(root));
        assert_eq!(
            config.adapter.env.get("MODE").map(String::as_str),
            Some("test")
        );
        assert_eq!(config.arguments["program"], json!(expected_program));
        assert_eq!(config.arguments["args"], json!(["--input", "main.rs"]));
        assert_eq!(config.arguments["cwd"], json!(expected_cwd));
        assert!(config.arguments.get("debugAdapter").is_none());
        assert!(config.arguments.get("debugAdapterCommand").is_none());
        assert!(config.arguments.get("preLaunchTask").is_none());
        assert!(config.arguments.get("postDebugTask").is_none());
        assert_eq!(config.pre_launch_task.as_deref(), Some("build main"));
        assert_eq!(config.post_debug_task.as_deref(), Some("cleanup main"));
        assert!(config.stop_on_entry);
    }

    #[test]
    fn string_config_adapter_and_command_fields_are_supported() {
        let root = Path::new("/work");
        let text = r#"{
            "configurations": [{
                "name": "attach",
                "type": "custom",
                "request": "attach",
                "debugAdapterCommand": "${workspaceFolder}/dap",
                "debugAdapterArgs": ["9009"],
                "processId": 42
            }]
        }"#;
        let configs =
            parse_launch_configurations(text, Path::new("/work/launch.json"), root, None).unwrap();
        assert_eq!(configs[0].request, "attach");
        assert_eq!(configs[0].adapter.command, "/work/dap");
        assert_eq!(configs[0].adapter.args, vec!["9009"]);
        assert!(!configs[0].stop_on_entry);
    }

    #[test]
    fn missing_adapter_and_bad_request_are_clear_errors() {
        let root = Path::new("/work");
        let missing = r#"{"configurations":[{"name":"x","type":"definitely-not-installed-rustcode-adapter","request":"launch"}]}"#;
        let error =
            parse_launch_configurations(missing, Path::new("/work/launch.json"), root, None)
                .unwrap_err()
                .to_string();
        assert!(error.contains("no debug adapter found"), "{error}");

        let bad = r#"{"configurations":[{"name":"x","type":"fake","request":"pause","debugAdapter":"fake"}]}"#;
        let error = parse_launch_configurations(bad, Path::new("/work/launch.json"), root, None)
            .unwrap_err()
            .to_string();
        assert!(error.contains("unsupported request"), "{error}");
    }

    #[test]
    fn loader_merges_vscode_then_rustcode_files() {
        let unique = format!(
            "rustcode-dap-launch-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let root = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(root.join(".vscode")).unwrap();
        std::fs::create_dir_all(root.join(".rustcode")).unwrap();
        std::fs::write(root.join(".vscode/launch.json"), r#"{"configurations":[{"name":"first","type":"x","request":"launch","debugAdapter":"x"}]}"#).unwrap();
        std::fs::write(root.join(".rustcode/launch.json"), r#"{"configurations":[{"name":"second","type":"x","request":"attach","debugAdapter":"x"}]}"#).unwrap();
        let configs = load_launch_configurations(&root, None).unwrap();
        assert_eq!(
            configs
                .iter()
                .map(|config| config.name.as_str())
                .collect::<Vec<_>>(),
            vec!["first", "second"]
        );
        assert_eq!(configs[0].source, root.join(".vscode/launch.json"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn parses_compounds_with_members_tasks_and_stop_all() {
        let root = Path::new("/work");
        let text = r#"{
            // VS Code compound launch entry.
            "configurations": [
                {"name":"server","type":"fake","request":"launch","debugAdapter":"fake-dap"},
                {"name":"client","type":"fake","request":"launch","debugAdapter":"fake-dap"}
            ],
            "compounds": [
                {
                    "name":"Server + Client",
                    "configurations":["server","client"],
                    "preLaunchTask":"build all",
                    "postDebugTask":"cleanup all",
                    "stopAll":true
                },
                {"name":"Client only","configurations":["client"]}
            ]
        }"#;
        let configs =
            parse_launch_configurations(text, Path::new("/work/launch.json"), root, None).unwrap();
        assert_eq!(configs.len(), 4);
        assert!(!configs[0].is_compound());
        let compound = &configs[2];
        assert!(compound.is_compound());
        assert_eq!(compound.name, "Server + Client");
        assert_eq!(compound.kind, "compound");
        assert_eq!(compound.request, "launch");
        assert_eq!(compound.compound_members, vec!["server", "client"]);
        assert!(compound.stop_all);
        assert_eq!(compound.pre_launch_task.as_deref(), Some("build all"));
        assert_eq!(compound.post_debug_task.as_deref(), Some("cleanup all"));
        assert!(compound.arguments.is_null());
        let second = &configs[3];
        assert_eq!(second.compound_members, vec!["client"]);
        assert!(!second.stop_all);
    }

    #[test]
    fn rejects_invalid_compounds_with_actionable_errors() {
        let root = Path::new("/work");
        let source = Path::new("/work/launch.json");
        let base = r#"{"configurations":[{"name":"one","type":"fake","request":"launch","debugAdapter":"fake-dap"}],"compounds":[COMPOUND]}"#;
        for (compound, expected) in [
            (
                r#"{"name":"bad","configurations":[]}"#,
                "requires at least one member configuration",
            ),
            (
                r#"{"name":"bad","configurations":["missing"]}"#,
                "references unknown configuration `missing`",
            ),
            (
                r#"{"name":"bad","configurations":["one","one"]}"#,
                "more than once",
            ),
            (
                r#"{"name":"bad","configurations":["one"],"stopAll":"yes"}"#,
                "`stopAll` must be a boolean",
            ),
            (
                r#"{"name":"one","configurations":["one"]}"#,
                "duplicates an existing configuration name",
            ),
        ] {
            let text = base.replace("COMPOUND", compound);
            let error = parse_launch_configurations(&text, source, root, None).unwrap_err();
            assert!(
                error.to_string().contains(expected),
                "expected {expected:?}, got {error}"
            );
        }
    }
}
