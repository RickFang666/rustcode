//! VSCode `tasks.json` task resolution and background process execution.
//!
//! The parser lives in `rc-workspace`; this crate resolves VSCode variables,
//! starts process/shell tasks with captured stdout/stderr, and exposes a
//! polling handle so the UI thread never blocks on child processes.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(test)]
use rc_workspace::BaseProblemMatcher;
use rc_workspace::{
    CustomProblemMatcher, ProblemBackgroundMatcher, ProblemFileLocation, ProblemPattern,
    TaskDefinition, TaskDependsOrder, TaskExecution, TaskGroup, TaskProblemMatcher,
};
use regex::Regex;

/// Context used to expand VSCode task variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskContext {
    pub workspace_root: PathBuf,
    pub active_file: Option<PathBuf>,
    pub inputs: BTreeMap<String, String>,
}

impl TaskContext {
    pub fn new(workspace_root: impl Into<PathBuf>, active_file: Option<PathBuf>) -> Self {
        Self {
            workspace_root: workspace_root.into(),
            active_file,
            inputs: BTreeMap::new(),
        }
    }

    pub fn with_inputs(mut self, inputs: BTreeMap<String, String>) -> Self {
        self.inputs = inputs;
        self
    }
}

/// Severity of a diagnostic discovered from task output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskDiagnosticSeverity {
    Error,
    Warning,
    Info,
}

/// A problem parsed from task stdout/stderr using `problemMatcher`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskDiagnostic {
    pub path: PathBuf,
    /// 0-based line, matching LSP/Problems-panel coordinates.
    pub line: u32,
    /// 0-based UTF-16 column.
    pub column: u32,
    pub severity: TaskDiagnosticSeverity,
    pub message: String,
    pub code: Option<String>,
    pub source: Option<String>,
    pub owner: String,
}

#[derive(Debug, Clone)]
struct CompiledPattern {
    regex: Regex,
    file: Option<usize>,
    line: Option<usize>,
    column: Option<usize>,
    severity: Option<usize>,
    message: Option<usize>,
    code: Option<usize>,
    loop_pattern: bool,
}

#[derive(Debug, Clone, Default)]
struct SequenceFields {
    file: Option<String>,
    line: Option<u32>,
    column: Option<u32>,
    severity: Option<TaskDiagnosticSeverity>,
    message: Option<String>,
    code: Option<String>,
}

impl SequenceFields {
    fn apply(
        &mut self,
        pattern: &CompiledPattern,
        captures: &regex::Captures<'_>,
        default_severity: TaskDiagnosticSeverity,
    ) {
        if let Some(value) = pattern.file.and_then(|index| captures.get(index)) {
            self.file = Some(value.as_str().to_string());
        }
        if let Some(value) = capture_u32(captures, pattern.line) {
            self.line = Some(value);
        }
        if let Some(value) = capture_u32(captures, pattern.column) {
            self.column = Some(value);
        }
        if let Some(value) = pattern.severity.and_then(|index| captures.get(index)) {
            self.severity = Some(parse_severity_name(value.as_str(), default_severity));
        }
        if let Some(value) = pattern.message.and_then(|index| captures.get(index)) {
            self.message = Some(value.as_str().to_string());
        }
        if let Some(value) = pattern.code.and_then(|index| captures.get(index)) {
            self.code = Some(value.as_str().to_string());
        }
    }

    fn reset(&mut self) {
        *self = Self::default();
    }

    fn into_diagnostic(
        self,
        base_dir: &Path,
        absolute: bool,
        default_severity: TaskDiagnosticSeverity,
        source: Option<String>,
        owner: String,
    ) -> Option<TaskDiagnostic> {
        let file = self.file?;
        let message = self.message.filter(|message| !message.is_empty())?;
        Some(TaskDiagnostic {
            path: diagnostic_path(&file, base_dir, absolute),
            line: self.line.unwrap_or(1).saturating_sub(1),
            column: self.column.unwrap_or(1).saturating_sub(1),
            severity: self.severity.unwrap_or(default_severity),
            message,
            code: self.code,
            source,
            owner,
        })
    }
}

#[derive(Debug, Clone, Default)]
struct SequenceState {
    next: usize,
    fields: SequenceFields,
}

#[derive(Debug, Clone)]
struct RustcPending {
    severity: TaskDiagnosticSeverity,
    code: Option<String>,
    message: String,
}

#[derive(Debug, Clone)]
enum CompiledMatcherKind {
    Patterns(Vec<CompiledPattern>),
    Sequence {
        patterns: Vec<CompiledPattern>,
        state: SequenceState,
    },
    Rustc {
        header: Regex,
        location: Regex,
        pending: Option<RustcPending>,
    },
}

#[derive(Debug, Clone)]
struct CompiledBackgroundMatcher {
    begins: Option<Regex>,
    ends: Option<Regex>,
    begins_file: Option<usize>,
    active: bool,
}

#[derive(Debug, Clone)]
struct CompiledProblemMatcher {
    owner: String,
    source: Option<String>,
    default_severity: TaskDiagnosticSeverity,
    kind: CompiledMatcherKind,
    base_dir: PathBuf,
    absolute: bool,
    background: Option<CompiledBackgroundMatcher>,
}

/// Fully resolved task input, ready for process spawning and UI display.
#[derive(Debug, Clone)]
pub struct ResolvedTask {
    pub label: String,
    pub command: String,
    pub args: Vec<String>,
    pub execution: TaskExecution,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
    pub echo: bool,
    pub clear: bool,
    pub is_background: bool,
    pub prompt_on_close: bool,
    pub wait_for_background_ready: bool,
    pub command_line: String,
    pub(crate) problem_matchers: Vec<CompiledProblemMatcher>,
}

/// Why a task could not be started.
#[derive(Debug, thiserror::Error)]
pub enum TaskRunError {
    #[error("cannot start task `{label}`: {source}")]
    Spawn {
        label: String,
        #[source]
        source: io::Error,
    },
    #[error("task `{label}` working directory does not exist: {cwd}")]
    MissingCwd { label: String, cwd: PathBuf },
}

/// Which child stream produced an output chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputStream {
    Stdout,
    Stderr,
}

/// Problems matching `owner` (and optionally `path`) should be cleared for the
/// next background-processing cycle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskProblemCleanup {
    pub owner: String,
    pub path: Option<PathBuf>,
}

/// Events emitted by a running task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskEvent {
    Output {
        stream: OutputStream,
        text: String,
    },
    Problem(TaskDiagnostic),
    ProblemCleanup(TaskProblemCleanup),
    BackgroundReady,
    Exited {
        code: Option<i32>,
        success: bool,
        cancelled: bool,
    },
}

/// Choose the task for VSCode's "Run Build Task" command.
///
/// Explicit `isDefault` wins; otherwise a single build task is selected
/// automatically. With multiple unmarked build tasks the caller should show
/// a picker, matching VSCode behavior.
pub fn default_build_task(tasks: &[TaskDefinition]) -> Option<&TaskDefinition> {
    let builds: Vec<&TaskDefinition> = tasks
        .iter()
        .filter(|task| task.group == TaskGroup::Build)
        .collect();
    builds
        .iter()
        .copied()
        .find(|task| task.is_default)
        .or_else(|| (builds.len() == 1).then_some(builds[0]))
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum TaskPlanError {
    #[error("task dependency `{0}` does not exist")]
    MissingDependency(String),
    #[error("task dependency cycle: {0}")]
    Cycle(String),
}

/// Build execution stages for a task and its `dependsOn` graph.
///
/// `dependsOrder: "parallel"` groups direct dependencies into one stage (the UI
/// runs them concurrently) while their own prerequisites form earlier stages.
/// `dependsOrder: "sequence"` emits dependencies in declaration order. A shared
/// dependency is included once, and missing tasks or cycles fail before any
/// process starts.
pub fn build_task_plan(
    tasks: &[TaskDefinition],
    target_label: &str,
) -> Result<Vec<Vec<TaskDefinition>>, TaskPlanError> {
    fn visit<'a>(
        label: &'a str,
        include_self: bool,
        tasks: &BTreeMap<&'a str, &'a TaskDefinition>,
        states: &mut BTreeMap<&'a str, u8>,
        stack: &mut Vec<&'a str>,
        stages: &mut Vec<Vec<TaskDefinition>>,
    ) -> Result<(), TaskPlanError> {
        if let Some(state) = states.get(label).copied() {
            if state == 1 {
                let mut cycle = stack.clone();
                cycle.push(label);
                return Err(TaskPlanError::Cycle(cycle.join(" -> ")));
            }
            if state == 2 {
                return Ok(());
            }
        }
        let Some(task) = tasks.get(label).copied() else {
            return Err(TaskPlanError::MissingDependency(label.to_string()));
        };
        states.insert(label, 1);
        stack.push(label);
        match task.depends_order {
            TaskDependsOrder::Sequence => {
                for dependency in &task.depends_on {
                    visit(dependency, true, tasks, states, stack, stages)?;
                }
            }
            TaskDependsOrder::Parallel => {
                let mut direct = Vec::new();
                let mut seen = BTreeSet::new();
                for dependency in &task.depends_on {
                    if !seen.insert(dependency.as_str()) {
                        continue;
                    }
                    visit(dependency, false, tasks, states, stack, stages)?;
                    if let Some(dependency_task) = tasks.get(dependency.as_str()).copied() {
                        if !dependency_task.command.trim().is_empty() {
                            direct.push(dependency_task.clone());
                        }
                    }
                }
                if !direct.is_empty() {
                    stages.push(direct);
                }
            }
        }
        if include_self && !task.command.trim().is_empty() {
            stages.push(vec![task.clone()]);
        }
        stack.pop();
        states.insert(label, 2);
        Ok(())
    }

    let map: BTreeMap<&str, &TaskDefinition> = tasks
        .iter()
        .map(|task| (task.label.as_str(), task))
        .collect();
    let mut states = BTreeMap::new();
    let mut stack = Vec::new();
    let mut stages = Vec::new();
    visit(
        target_label,
        true,
        &map,
        &mut states,
        &mut stack,
        &mut stages,
    )?;
    Ok(stages)
}
/// Return `${input:ID}` references in task fields, preserving first-seen order.
pub fn task_input_references(task: &TaskDefinition) -> Vec<String> {
    let mut references = Vec::new();
    let mut scan = |text: &str| {
        let mut rest = text;
        while let Some(start) = rest.find("${") {
            let after = &rest[start + 2..];
            let Some(end) = after.find('}') else {
                break;
            };
            let name = &after[..end];
            if let Some(id) = name.strip_prefix("input:") {
                let id = id.trim();
                if !id.is_empty() && !references.iter().any(|existing| existing == id) {
                    references.push(id.to_string());
                }
            }
            rest = &after[end + 1..];
        }
    };
    scan(&task.command);
    for arg in &task.args {
        scan(arg);
    }
    if let Some(cwd) = task.options.cwd.as_deref() {
        scan(cwd);
    }
    for value in task.options.env.values() {
        scan(value);
    }
    references
}

/// Resolve `${workspaceFolder}`, `${file}`, `${env:NAME}` and related VSCode
/// variables in a parsed task definition.
pub fn resolve_task(task: &TaskDefinition, context: &TaskContext) -> ResolvedTask {
    let command = substitute_variables(&task.command, context);
    let args = task
        .args
        .iter()
        .map(|arg| substitute_variables(arg, context))
        .collect::<Vec<_>>();
    let raw_cwd = task.options.cwd.as_deref().unwrap_or("${workspaceFolder}");
    let cwd = PathBuf::from(substitute_variables(raw_cwd, context));
    let env = task
        .options
        .env
        .iter()
        .map(|(key, value)| (key.clone(), substitute_variables(value, context)))
        .collect();
    let command_line = format_command_line(&command, &args);
    let problem_matchers = compile_problem_matchers(&task.problem_matcher, &cwd, context);
    ResolvedTask {
        label: task.label.clone(),
        command,
        args,
        execution: task.execution,
        cwd,
        env,
        echo: task.presentation.echo,
        clear: task.presentation.clear,
        is_background: task.is_background,
        prompt_on_close: task.prompt_on_close,
        wait_for_background_ready: task.waits_for_background_ready(),
        command_line,
        problem_matchers,
    }
}

struct BaseMatcherSpec<'a> {
    base: &'a str,
    owner: Option<&'a str>,
    source: Option<&'a str>,
    severity: Option<&'a str>,
    file_location: Option<&'a ProblemFileLocation>,
    patterns: Option<&'a [ProblemPattern]>,
    background: Option<&'a ProblemBackgroundMatcher>,
}

fn compile_problem_matchers(
    specs: &[TaskProblemMatcher],
    cwd: &Path,
    context: &TaskContext,
) -> Vec<CompiledProblemMatcher> {
    specs
        .iter()
        .filter_map(|spec| match spec {
            TaskProblemMatcher::Builtin(name) => compile_builtin_matcher(name, cwd),
            TaskProblemMatcher::Base(base) => compile_base_matcher(
                &BaseMatcherSpec {
                    base: &base.base,
                    owner: base.owner.as_deref(),
                    source: base.source.as_deref(),
                    severity: base.severity.as_deref(),
                    file_location: base.file_location.as_ref(),
                    patterns: base.patterns.as_deref(),
                    background: base.background.as_ref(),
                },
                cwd,
                context,
            ),
            TaskProblemMatcher::Custom(custom) => compile_custom_matcher(custom, cwd, context),
        })
        .collect()
}

fn compile_base_matcher(
    spec: &BaseMatcherSpec<'_>,
    cwd: &Path,
    context: &TaskContext,
) -> Option<CompiledProblemMatcher> {
    let mut compiled = compile_builtin_matcher(spec.base, cwd)?;
    if let Some(owner) = spec.owner {
        compiled.owner = owner.to_string();
    }
    if let Some(source) = spec.source {
        compiled.source = Some(source.to_string());
    }
    if let Some(severity) = spec.severity {
        compiled.default_severity = parse_severity_name(severity, TaskDiagnosticSeverity::Error);
    }
    if let Some(file_location) = spec.file_location {
        let (base_dir, absolute) = matcher_file_location(file_location, cwd, context);
        compiled.base_dir = base_dir;
        compiled.absolute = absolute;
    }
    if let Some(patterns) = spec.patterns {
        let compiled_patterns = patterns
            .iter()
            .map(compiled_custom_pattern)
            .collect::<Option<Vec<_>>>()?;
        if compiled_patterns.is_empty() {
            return None;
        }
        compiled.kind = CompiledMatcherKind::Sequence {
            patterns: compiled_patterns,
            state: SequenceState::default(),
        };
    }
    if let Some(background) = spec.background {
        compiled.background = compiled_background_matcher(background);
    }
    Some(compiled)
}

fn compile_builtin_matcher(name: &str, cwd: &Path) -> Option<CompiledProblemMatcher> {
    let owner = name.trim_start_matches('$').to_ascii_lowercase();
    let patterns = match name.to_ascii_lowercase().as_str() {
        "$gcc" => vec![capture_pattern(
            r"(?i)^(?P<file>.+?):(?P<line>\d+):(?P<column>\d+):\s*(?P<severity>fatal error|error|warning|note|info):\s*(?P<message>.+)$",
            1,
            Some(2),
            Some(3),
            Some(4),
            5,
            None,
        )?],
        "$tsc" => vec![
            capture_pattern(
                r"(?i)^(?P<file>.+?)\((?P<line>\d+),(?P<column>\d+)\):\s*(?P<severity>error|warning|message)\s+(?P<code>TS\d+):\s*(?P<message>.+)$",
                1,
                Some(2),
                Some(3),
                Some(4),
                6,
                Some(5),
            )?,
            capture_pattern(
                r"(?i)^(?P<file>.+?):(?P<line>\d+):(?P<column>\d+)\s+-\s+(?P<severity>error|warning)\s+(?P<code>TS\d+):\s*(?P<message>.+)$",
                1,
                Some(2),
                Some(3),
                Some(4),
                6,
                Some(5),
            )?,
        ],
        "$mscompile" => vec![capture_pattern(
            r"(?i)^(?P<file>.+?)\((?P<line>\d+)(?:,(?P<column>\d+))?\):\s*(?P<severity>error|warning|fatal error)\s*(?P<code>[A-Z]+\d+)?:?\s*(?P<message>.+)$",
            1,
            Some(2),
            Some(3),
            Some(4),
            6,
            Some(5),
        )?],
        "$rustc" => {
            let header = Regex::new(
                r"^(?P<severity>error|warning|note|help)(?:\[(?P<code>[A-Za-z0-9_]+)\])?:\s*(?P<message>.+)$",
            )
            .ok()?;
            let location =
                Regex::new(r"^\s*-->\s*(?P<file>.+?):(?P<line>\d+):(?P<column>\d+)(?::\d+)?\s*$")
                    .ok()?;
            return Some(CompiledProblemMatcher {
                owner: "rustc".into(),
                source: Some("rustc".into()),
                default_severity: TaskDiagnosticSeverity::Error,
                kind: CompiledMatcherKind::Rustc {
                    header,
                    location,
                    pending: None,
                },
                base_dir: cwd.to_path_buf(),
                absolute: false,
                background: None,
            });
        }
        _ => return None,
    };
    Some(CompiledProblemMatcher {
        owner: owner.clone(),
        source: Some(owner),
        default_severity: TaskDiagnosticSeverity::Error,
        kind: CompiledMatcherKind::Patterns(patterns),
        base_dir: cwd.to_path_buf(),
        absolute: false,
        background: None,
    })
}

fn matcher_file_location(
    file_location: &ProblemFileLocation,
    cwd: &Path,
    context: &TaskContext,
) -> (PathBuf, bool) {
    match file_location {
        ProblemFileLocation::Absolute => (context.workspace_root.clone(), true),
        ProblemFileLocation::Relative(Some(template)) => {
            let expanded = substitute_variables(template, context);
            let base = PathBuf::from(expanded);
            let base = if base.is_absolute() {
                base
            } else {
                context.workspace_root.join(base)
            };
            (base, false)
        }
        ProblemFileLocation::Relative(None) => (context.workspace_root.clone(), false),
        ProblemFileLocation::Auto => (cwd.to_path_buf(), false),
    }
}

fn compiled_background_matcher(
    background: &ProblemBackgroundMatcher,
) -> Option<CompiledBackgroundMatcher> {
    let begins = match &background.begins_pattern {
        Some(pattern) => Some(Regex::new(pattern).ok()?),
        None => None,
    };
    let ends = match &background.ends_pattern {
        Some(pattern) => Some(Regex::new(pattern).ok()?),
        None => None,
    };
    Some(CompiledBackgroundMatcher {
        begins,
        ends,
        begins_file: background.begins_file,
        active: background.active_on_start,
    })
}

fn compile_custom_matcher(
    custom: &CustomProblemMatcher,
    cwd: &Path,
    context: &TaskContext,
) -> Option<CompiledProblemMatcher> {
    let (base_dir, absolute) = matcher_file_location(&custom.file_location, cwd, context);
    let compiled = custom
        .patterns
        .iter()
        .map(compiled_custom_pattern)
        .collect::<Option<Vec<_>>>()?;
    if compiled.is_empty() {
        return None;
    }
    let background = custom
        .background
        .as_ref()
        .and_then(compiled_background_matcher);
    Some(CompiledProblemMatcher {
        owner: custom.owner.clone(),
        source: custom.source.clone(),
        default_severity: custom
            .severity
            .as_deref()
            .map(|severity| parse_severity_name(severity, TaskDiagnosticSeverity::Error))
            .unwrap_or(TaskDiagnosticSeverity::Error),
        kind: CompiledMatcherKind::Sequence {
            patterns: compiled,
            state: SequenceState::default(),
        },
        base_dir,
        absolute,
        background,
    })
}

fn compiled_custom_pattern(pattern: &ProblemPattern) -> Option<CompiledPattern> {
    Some(CompiledPattern {
        regex: Regex::new(&pattern.regexp).ok()?,
        file: pattern.file,
        line: pattern.line,
        column: pattern.column,
        severity: pattern.severity,
        message: pattern.message,
        code: pattern.code,
        loop_pattern: pattern.loop_pattern,
    })
}

#[allow(clippy::too_many_arguments)]
fn capture_pattern(
    regexp: &str,
    file: usize,
    line: Option<usize>,
    column: Option<usize>,
    severity: Option<usize>,
    message: usize,
    code: Option<usize>,
) -> Option<CompiledPattern> {
    Some(CompiledPattern {
        regex: Regex::new(regexp).ok()?,
        file: Some(file),
        line,
        column,
        severity,
        message: Some(message),
        code,
        loop_pattern: false,
    })
}

enum LineMatch {
    NoMatch,
    Pending,
    Diagnostic(TaskDiagnostic),
}

#[derive(Default)]
struct BackgroundObservation {
    ready: bool,
    cleanups: Vec<TaskProblemCleanup>,
}

impl CompiledProblemMatcher {
    fn observe_background(&mut self, line: &str) -> BackgroundObservation {
        let owner = self.owner.clone();
        let base_dir = self.base_dir.clone();
        let absolute = self.absolute;
        let Some(background) = &mut self.background else {
            return BackgroundObservation::default();
        };
        let mut cleanups = Vec::new();
        if !background.active {
            if let Some(captures) = background
                .begins
                .as_ref()
                .and_then(|pattern| pattern.captures(line))
            {
                background.active = true;
                let file = background
                    .begins_file
                    .and_then(|index| captures.get(index))
                    .map(|capture| capture.as_str().trim().trim_matches('"'))
                    .filter(|file| !file.is_empty());
                let path = file.map(|file| diagnostic_path(file, &base_dir, absolute));
                cleanups.push(TaskProblemCleanup { owner, path });
            }
        }
        if background.active
            && background
                .ends
                .as_ref()
                .is_some_and(|pattern| pattern.is_match(line))
        {
            background.active = false;
            return BackgroundObservation {
                ready: true,
                cleanups,
            };
        }
        BackgroundObservation {
            ready: false,
            cleanups,
        }
    }

    fn parse_line(&mut self, line: &str) -> LineMatch {
        let base_dir = self.base_dir.clone();
        let absolute = self.absolute;
        let source = self.source.clone();
        let owner = self.owner.clone();
        match &mut self.kind {
            CompiledMatcherKind::Patterns(patterns) => {
                for pattern in patterns {
                    let Some(captures) = pattern.regex.captures(line) else {
                        continue;
                    };
                    let Some(file) = pattern.file.and_then(|index| captures.get(index)) else {
                        continue;
                    };
                    let message = pattern
                        .message
                        .and_then(|index| captures.get(index))
                        .map(|m| m.as_str().to_string())
                        .unwrap_or_default();
                    if message.is_empty() {
                        continue;
                    }
                    let severity = pattern
                        .severity
                        .and_then(|index| captures.get(index))
                        .map(|m| parse_severity_name(m.as_str(), self.default_severity))
                        .unwrap_or(self.default_severity);
                    let code = pattern
                        .code
                        .and_then(|index| captures.get(index))
                        .map(|m| m.as_str().to_string());
                    return LineMatch::Diagnostic(TaskDiagnostic {
                        path: diagnostic_path(file.as_str(), &base_dir, absolute),
                        line: capture_u32(&captures, pattern.line)
                            .unwrap_or(1)
                            .saturating_sub(1),
                        column: capture_u32(&captures, pattern.column)
                            .unwrap_or(1)
                            .saturating_sub(1),
                        severity,
                        message,
                        code,
                        source: source.clone(),
                        owner: owner.clone(),
                    });
                }
                LineMatch::NoMatch
            }
            CompiledMatcherKind::Sequence { patterns, state } => {
                if patterns.is_empty() {
                    return LineMatch::NoMatch;
                }
                let apply_match = |state: &mut SequenceState,
                                   pattern_index: usize,
                                   captures: &regex::Captures<'_>|
                 -> LineMatch {
                    let pattern = &patterns[pattern_index];
                    let is_final = pattern_index + 1 == patterns.len();
                    let loop_base = (is_final && patterns.len() > 1 && pattern.loop_pattern)
                        .then(|| state.fields.clone());
                    state.fields.apply(pattern, captures, self.default_severity);
                    if !is_final {
                        state.next = pattern_index + 1;
                        return LineMatch::Pending;
                    }
                    state.next = 0;
                    let fields = if let Some(base) = loop_base {
                        state.next = patterns.len() - 1;
                        std::mem::replace(&mut state.fields, base)
                    } else {
                        std::mem::take(&mut state.fields)
                    };
                    fields
                        .into_diagnostic(
                            &base_dir,
                            absolute,
                            self.default_severity,
                            source.clone(),
                            owner.clone(),
                        )
                        .map(LineMatch::Diagnostic)
                        .unwrap_or(LineMatch::NoMatch)
                };
                if state.next > 0 && state.next < patterns.len() {
                    if let Some(captures) = patterns[state.next].regex.captures(line) {
                        let pattern_index = state.next;
                        return apply_match(state, pattern_index, &captures);
                    }
                    state.next = 0;
                    state.fields.reset();
                }
                let Some(captures) = patterns[0].regex.captures(line) else {
                    return LineMatch::NoMatch;
                };
                apply_match(state, 0, &captures)
            }
            CompiledMatcherKind::Rustc {
                header,
                location,
                pending,
            } => {
                if let Some(captures) = header.captures(line) {
                    let severity = captures
                        .name("severity")
                        .map(|m| parse_severity_name(m.as_str(), TaskDiagnosticSeverity::Error))
                        .unwrap_or(TaskDiagnosticSeverity::Error);
                    let code = captures.name("code").map(|m| m.as_str().to_string());
                    let message = captures
                        .name("message")
                        .map(|m| m.as_str().to_string())
                        .unwrap_or_default();
                    if !message.is_empty() {
                        *pending = Some(RustcPending {
                            severity,
                            code,
                            message,
                        });
                        return LineMatch::Pending;
                    }
                }
                if let Some(captures) = location.captures(line) {
                    let Some(file) = captures.name("file").map(|m| m.as_str()) else {
                        return LineMatch::NoMatch;
                    };
                    let Some(pending_entry) = pending.take() else {
                        return LineMatch::NoMatch;
                    };
                    return LineMatch::Diagnostic(TaskDiagnostic {
                        path: diagnostic_path(file, &base_dir, absolute),
                        line: captures
                            .name("line")
                            .and_then(|m| m.as_str().parse::<u32>().ok())
                            .unwrap_or(1)
                            .saturating_sub(1),
                        column: captures
                            .name("column")
                            .and_then(|m| m.as_str().parse::<u32>().ok())
                            .unwrap_or(1)
                            .saturating_sub(1),
                        severity: pending_entry.severity,
                        message: pending_entry.message,
                        code: pending_entry.code,
                        source: source.clone(),
                        owner: owner.clone(),
                    });
                }
                LineMatch::NoMatch
            }
        }
    }
}

fn capture_u32(captures: &regex::Captures<'_>, index: Option<usize>) -> Option<u32> {
    index
        .and_then(|index| captures.get(index))
        .and_then(|value| value.as_str().parse::<u32>().ok())
}

fn parse_severity_name(text: &str, default: TaskDiagnosticSeverity) -> TaskDiagnosticSeverity {
    let lower = text.to_ascii_lowercase();
    if lower.contains("fatal") || lower.contains("error") {
        TaskDiagnosticSeverity::Error
    } else if lower.starts_with("warn") {
        TaskDiagnosticSeverity::Warning
    } else if lower.contains("info") || lower.contains("note") || lower.contains("message") {
        TaskDiagnosticSeverity::Info
    } else {
        default
    }
}

fn diagnostic_path(file: &str, base_dir: &Path, absolute: bool) -> PathBuf {
    let file = file.trim().trim_matches('"');
    let path = PathBuf::from(file);
    if path.is_absolute() || absolute {
        path
    } else {
        base_dir.join(path)
    }
}

fn observe_background_line(
    line: &str,
    matchers: &mut [CompiledProblemMatcher],
) -> BackgroundObservation {
    let mut result = BackgroundObservation::default();
    for matcher in matchers {
        let observation = matcher.observe_background(line);
        result.ready |= observation.ready;
        result.cleanups.extend(observation.cleanups);
    }
    result
}

fn parse_task_output_line(
    line: &str,
    matchers: &mut [CompiledProblemMatcher],
) -> Option<TaskDiagnostic> {
    for matcher in matchers {
        match matcher.parse_line(line) {
            LineMatch::NoMatch => {}
            LineMatch::Pending => return None,
            LineMatch::Diagnostic(diagnostic) => return Some(diagnostic),
        }
    }
    None
}
fn default_cwd(context: &TaskContext) -> PathBuf {
    context.workspace_root.clone()
}

fn substitute_variables(input: &str, context: &TaskContext) -> String {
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

fn variable_value(name: &str, context: &TaskContext) -> Option<String> {
    let root = &context.workspace_root;
    let active = context.active_file.as_deref();
    let value = match name {
        "workspaceFolder" => root.to_string_lossy().into_owned(),
        "workspaceFolderBasename" => root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        "cwd" => default_cwd(context).to_string_lossy().into_owned(),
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
        other if other.starts_with("input:") => {
            let id = other.strip_prefix("input:")?;
            context.inputs.get(id).cloned()?
        }
        other if other.starts_with("env:") => {
            let key = other.strip_prefix("env:")?;
            std::env::var(key).ok()?
        }
        _ => return None,
    };
    Some(value)
}

fn format_command_line(command: &str, args: &[String]) -> String {
    let mut parts = Vec::with_capacity(args.len() + 1);
    parts.push(quote_for_display(command));
    parts.extend(args.iter().map(|arg| quote_for_display(arg)));
    parts.join(" ")
}

fn quote_for_display(value: &str) -> String {
    if value.is_empty() {
        return "\"\"".into();
    }
    if value.chars().any(char::is_whitespace) {
        format!("\"{}\"", value.replace('"', "\\\""))
    } else {
        value.to_string()
    }
}

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn shell_script(command: &str, args: &[String]) -> (String, Vec<String>) {
    #[cfg(windows)]
    {
        let shell = if find_in_path("pwsh.exe").is_some() {
            "pwsh.exe"
        } else {
            "powershell.exe"
        };
        let script = if args.is_empty() {
            command.to_string()
        } else {
            let mut script = format!("& {}", powershell_quote(command));
            for arg in args {
                script.push(' ');
                script.push_str(&powershell_quote(arg));
            }
            script
        };
        (
            shell.to_string(),
            vec![
                "-NoLogo".into(),
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-ExecutionPolicy".into(),
                "Bypass".into(),
                "-Command".into(),
                script,
            ],
        )
    }
    #[cfg(not(windows))]
    {
        let script = if args.is_empty() {
            command.to_string()
        } else {
            std::iter::once(command)
                .chain(args.iter().map(String::as_str))
                .map(posix_shell_quote)
                .collect::<Vec<_>>()
                .join(" ")
        };
        ("/bin/sh".to_string(), vec!["-lc".into(), script])
    }
}

#[cfg(windows)]
fn powershell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

#[cfg(not(windows))]
fn posix_shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(windows)]
fn find_in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn build_command(task: &ResolvedTask) -> Command {
    let mut command = match task.execution {
        TaskExecution::Process => {
            let mut command = Command::new(&task.command);
            command.args(&task.args);
            command
        }
        TaskExecution::Shell => {
            let (shell, args) = shell_script(&task.command, &task.args);
            let mut command = Command::new(shell);
            command.args(args);
            command
        }
    };
    command.current_dir(&task.cwd).envs(&task.env);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// A task running on a background waiter thread.
pub struct TaskRun {
    id: u64,
    label: String,
    command_line: String,
    started_at: Instant,
    receiver: Receiver<TaskEvent>,
    child: Arc<Mutex<Option<Child>>>,
    finished: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
    background: bool,
    prompt_on_close: bool,
    background_ready: Arc<AtomicBool>,
}

impl std::fmt::Debug for TaskRun {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskRun")
            .field("id", &self.id)
            .field("label", &self.label)
            .field("finished", &self.finished.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl TaskRun {
    /// Start a resolved task and return immediately.
    pub fn spawn(task: ResolvedTask, id: u64) -> Result<Self, TaskRunError> {
        if !task.cwd.is_dir() {
            return Err(TaskRunError::MissingCwd {
                label: task.label.clone(),
                cwd: task.cwd.clone(),
            });
        }
        let mut command = build_command(&task);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().map_err(|source| TaskRunError::Spawn {
            label: task.label.clone(),
            source,
        })?;
        let stdout = child.stdout.take().ok_or_else(|| TaskRunError::Spawn {
            label: task.label.clone(),
            source: io::Error::other("stdout pipe unavailable"),
        })?;
        let stderr = child.stderr.take().ok_or_else(|| TaskRunError::Spawn {
            label: task.label.clone(),
            source: io::Error::other("stderr pipe unavailable"),
        })?;

        let (tx, rx) = mpsc::channel();
        let stdout_matchers = task.problem_matchers.clone();
        let stderr_matchers = task.problem_matchers.clone();
        let background_ready = Arc::new(AtomicBool::new(false));
        let stdout_ready = Arc::clone(&background_ready);
        let stderr_ready = Arc::clone(&background_ready);
        let stdout_tx = tx.clone();
        let stdout_join = match std::thread::Builder::new()
            .name(format!("rc-task-stdout-{id}"))
            .spawn(move || {
                read_stream(
                    stdout,
                    OutputStream::Stdout,
                    stdout_tx,
                    stdout_matchers,
                    stdout_ready,
                )
            }) {
            Ok(handle) => handle,
            Err(source) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(TaskRunError::Spawn {
                    label: task.label,
                    source,
                });
            }
        };
        let stderr_tx = tx.clone();
        let stderr_join = match std::thread::Builder::new()
            .name(format!("rc-task-stderr-{id}"))
            .spawn(move || {
                read_stream(
                    stderr,
                    OutputStream::Stderr,
                    stderr_tx,
                    stderr_matchers,
                    stderr_ready,
                )
            }) {
            Ok(handle) => handle,
            Err(source) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(TaskRunError::Spawn {
                    label: task.label,
                    source,
                });
            }
        };

        let child = Arc::new(Mutex::new(Some(child)));
        let finished = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::new(AtomicBool::new(false));
        let wait_child = Arc::clone(&child);
        let wait_finished = Arc::clone(&finished);
        let wait_cancelled = Arc::clone(&cancelled);

        let wait_name = format!("rc-task-wait-{id}");
        let wait_result = std::thread::Builder::new().name(wait_name).spawn(move || {
            let result = loop {
                let polled = {
                    let mut guard = wait_child.lock().unwrap_or_else(|e| e.into_inner());
                    match guard.as_mut() {
                        Some(child) => match child.try_wait() {
                            Ok(Some(status)) => {
                                guard.take();
                                Some(Ok(status))
                            }
                            Ok(None) => None,
                            Err(error) => {
                                guard.take();
                                Some(Err(error))
                            }
                        },
                        None => Some(Err(io::Error::other("task process handle missing"))),
                    }
                };
                if let Some(result) = polled {
                    break result;
                }
                std::thread::sleep(Duration::from_millis(15));
            };

            // Drain both pipes before publishing Exited so no output is lost
            // when the UI drops its handle after observing completion.
            let _ = stdout_join.join();
            let _ = stderr_join.join();
            let was_cancelled = wait_cancelled.load(Ordering::Acquire);
            let event = match result {
                Ok(status) => TaskEvent::Exited {
                    code: status.code(),
                    success: status.success() && !was_cancelled,
                    cancelled: was_cancelled,
                },
                Err(_) => TaskEvent::Exited {
                    code: None,
                    success: false,
                    cancelled: was_cancelled,
                },
            };
            let _ = tx.send(event);
            wait_finished.store(true, Ordering::Release);
        });

        if let Err(error) = wait_result {
            if let Ok(mut guard) = child.lock() {
                if let Some(mut child) = guard.take() {
                    let _ = kill_process_tree(&mut child);
                    let _ = child.wait();
                }
            }
            return Err(TaskRunError::Spawn {
                label: task.label,
                source: io::Error::other(error.to_string()),
            });
        }

        Ok(Self {
            id,
            label: task.label,
            command_line: task.command_line,
            started_at: Instant::now(),
            receiver: rx,
            child,
            finished,
            cancelled,
            background: task.is_background,
            prompt_on_close: task.prompt_on_close,
            background_ready,
        })
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn command_line(&self) -> &str {
        &self.command_line
    }

    pub fn elapsed(&self) -> Duration {
        self.started_at.elapsed()
    }

    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }

    pub fn is_background(&self) -> bool {
        self.background
    }

    pub fn prompt_on_close(&self) -> bool {
        self.prompt_on_close
    }

    pub fn background_ready(&self) -> bool {
        self.background_ready.load(Ordering::Acquire)
    }

    /// Return all currently queued events without blocking.
    pub fn drain_events(&self) -> Vec<TaskEvent> {
        let mut events = Vec::new();
        while let Ok(event) = self.receiver.try_recv() {
            events.push(event);
        }
        events
    }

    /// Terminate the task process tree. Returns `true` if a live child was signalled.
    pub fn terminate(&self) -> bool {
        if self.finished.load(Ordering::Acquire) {
            return false;
        }
        self.cancelled.store(true, Ordering::Release);
        let mut guard = self.child.lock().unwrap_or_else(|e| e.into_inner());
        match guard.as_mut() {
            Some(child) => {
                let result = kill_process_tree(child);
                let _ = result;
                true
            }
            None => false,
        }
    }
}

impl Drop for TaskRun {
    fn drop(&mut self) {
        let _ = self.terminate();
    }
}

fn read_stream<R: Read>(
    reader: R,
    stream: OutputStream,
    tx: mpsc::Sender<TaskEvent>,
    mut matchers: Vec<CompiledProblemMatcher>,
    background_ready: Arc<AtomicBool>,
) {
    let mut reader = BufReader::new(reader);
    let mut buffer = Vec::with_capacity(256);
    loop {
        buffer.clear();
        match reader.read_until(b'\n', &mut buffer) {
            Ok(0) => break,
            Ok(_) => {
                let text = String::from_utf8_lossy(&buffer).replace("\r\n", "\n");
                let line = text.trim_end_matches(['\r', '\n']);
                let background = observe_background_line(line, &mut matchers);
                let diagnostic = if background.ready || !background.cleanups.is_empty() {
                    None
                } else {
                    parse_task_output_line(line, &mut matchers)
                };
                if tx.send(TaskEvent::Output { stream, text }).is_err() {
                    break;
                }
                if background.ready
                    && !background_ready.swap(true, Ordering::AcqRel)
                    && tx.send(TaskEvent::BackgroundReady).is_err()
                {
                    break;
                }
                let mut send_failed = false;
                for cleanup in background.cleanups {
                    if tx.send(TaskEvent::ProblemCleanup(cleanup)).is_err() {
                        send_failed = true;
                        break;
                    }
                }
                if send_failed {
                    break;
                }
                if let Some(diagnostic) = diagnostic {
                    if tx.send(TaskEvent::Problem(diagnostic)).is_err() {
                        break;
                    }
                }
            }
            Err(_) => break,
        }
    }
}

fn kill_process_tree(child: &mut Child) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let pid = child.id().to_string();
        let mut taskkill = Command::new("taskkill.exe");
        taskkill
            .args(["/PID", &pid, "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        let status = taskkill.status();
        let _ = child.kill();
        match status {
            Ok(status) if status.success() => Ok(()),
            Ok(_) => child.kill(),
            Err(_) => child.kill(),
        }
    }
    #[cfg(not(windows))]
    {
        child.kill()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::time::Instant;

    fn task(label: &str, command: &str, args: &[&str]) -> TaskDefinition {
        TaskDefinition {
            label: label.into(),
            command: command.into(),
            args: args.iter().map(|arg| (*arg).into()).collect(),
            execution: TaskExecution::Process,
            group: TaskGroup::None,
            is_default: false,
            presentation: Default::default(),
            options: Default::default(),
            depends_on: Vec::new(),
            depends_order: Default::default(),
            is_background: false,
            prompt_on_close: true,
            problem_matcher: Vec::new(),
            source: PathBuf::from("tasks.json"),
        }
    }

    fn collect_until_exit(run: &TaskRun, timeout: Duration) -> Vec<TaskEvent> {
        let deadline = Instant::now() + timeout;
        let mut events = Vec::new();
        while Instant::now() < deadline {
            events.extend(run.drain_events());
            if run.is_finished() {
                events.extend(run.drain_events());
                return events;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        panic!("task did not finish: {events:?}");
    }

    #[test]
    fn resolves_workspace_file_and_environment_variables() {
        let root = std::env::temp_dir().join("rustcode-demo");
        let file = root.join("src").join("main.rs");
        let context = TaskContext::new(&root, Some(file.clone()));
        let mut def = task(
            "build",
            "${workspaceFolder}/tool",
            &["--file", "${relativeFile}", "--dir", "${fileDirname}"],
        );
        def.options.cwd = Some("${workspaceFolder}".into());
        def.options
            .env
            .insert("ROOT".into(), "${workspaceFolder}".into());
        def.presentation.echo = true;
        let resolved = resolve_task(&def, &context);
        assert_eq!(resolved.cwd, root);
        assert_eq!(
            resolved.args[1],
            Path::new("src").join("main.rs").to_string_lossy()
        );
        assert_eq!(resolved.args[3], file.parent().unwrap().to_string_lossy());
        assert_eq!(resolved.env["ROOT"], root.to_string_lossy());
        assert!(resolved.command.ends_with("tool"));
        assert!(resolved.echo);
        assert!(resolved.command_line.contains("--file"));
    }

    #[test]
    fn resolves_path_separator_and_env_lookup() {
        let context = TaskContext::new(std::env::temp_dir(), None);
        let def = task(
            "env",
            "${env:PATH}",
            &["${pathSeparator}", "${unknownVariable}"],
        );
        let resolved = resolve_task(&def, &context);
        assert!(!resolved.command.is_empty());
        assert_eq!(resolved.args[0], std::path::MAIN_SEPARATOR.to_string());
        assert_eq!(resolved.args[1], "${unknownVariable}");
    }

    #[test]
    fn resolves_inputs_and_extracts_references_in_order() {
        let context = TaskContext::new(std::env::temp_dir(), None).with_inputs(
            [
                ("target".to_string(), "debug".to_string()),
                ("mode".to_string(), "build".to_string()),
            ]
            .into_iter()
            .collect(),
        );
        let mut def = task(
            "input",
            "${input:target}/tool",
            &["--mode", "${input:mode}", "${input:missing}"],
        );
        def.options.cwd = Some("${workspaceFolder}/${input:mode}".into());
        def.options
            .env
            .insert("TARGET".into(), "${input:target}".into());
        def.command.push_str("${input:target}");
        assert_eq!(
            task_input_references(&def),
            vec!["target", "mode", "missing"]
        );
        let resolved = resolve_task(&def, &context);
        assert_eq!(resolved.command, "debug/tooldebug");
        assert_eq!(resolved.args, vec!["--mode", "build", "${input:missing}"]);
        assert!(resolved.cwd.ends_with("build"));
        assert_eq!(resolved.env["TARGET"], "debug");
    }

    #[test]
    fn compound_task_plan_skips_self_and_keeps_background_dependency_flag() {
        let mut compile = task("compile", "cargo", &["build"]);
        compile.group = TaskGroup::Build;
        let mut watch = task("watch", "cargo", &["watch"]);
        watch.is_background = true;
        let mut all = task("all", "", &[]);
        all.depends_on = vec!["compile".into(), "watch".into()];
        all.depends_order = TaskDependsOrder::Parallel;
        let tasks = vec![compile, watch, all];
        let plan = build_task_plan(&tasks, "all").unwrap();
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].len(), 2);
        assert!(plan[0].iter().any(|task| task.label == "compile"));
        assert!(plan[0]
            .iter()
            .any(|task| task.label == "watch" && task.is_background));
        assert!(plan.iter().flatten().all(|task| task.label != "all"));

        let mut wrapper = task("wrapper", "echo", &["done"]);
        wrapper.depends_on = vec!["all".into()];
        let tasks = vec![
            tasks[0].clone(),
            tasks[1].clone(),
            tasks[2].clone(),
            wrapper,
        ];
        let wrapper_plan = build_task_plan(&tasks, "wrapper").unwrap();
        let labels: Vec<&str> = wrapper_plan
            .iter()
            .flatten()
            .map(|task| task.label.as_str())
            .collect();
        assert!(labels.contains(&"compile"));
        assert!(labels.contains(&"watch"));
        assert!(labels.contains(&"wrapper"));
        assert!(!labels.contains(&"all"));
    }

    #[test]
    fn background_matcher_signals_ready_without_waiting_for_exit() {
        let mut def = if cfg!(windows) {
            task(
                "watch",
                "powershell.exe",
                &[
                    "-NoLogo",
                    "-NoProfile",
                    "-Command",
                    "Write-Output 'watching src/watched.rs'; Start-Sleep -Milliseconds 60; Write-Output 'src/watched.rs:2:3: first'; Start-Sleep -Milliseconds 60; Write-Output ready; Start-Sleep -Seconds 30",
                ],
            )
        } else {
            task(
                "watch",
                "/bin/sh",
                &[
                    "-c",
                    "echo 'watching src/watched.rs'; sleep 0.06; echo 'src/watched.rs:2:3: first'; sleep 0.06; echo ready; exec sleep 30",
                ],
            )
        };
        def.is_background = true;
        def.problem_matcher = vec![TaskProblemMatcher::Custom(Box::new(CustomProblemMatcher {
            owner: "watch".into(),
            source: Some("watch".into()),
            severity: None,
            file_location: ProblemFileLocation::Auto,
            patterns: vec![ProblemPattern {
                regexp: r"^(\S+):(\d+):(\d+): (.+)$".into(),
                file: Some(1),
                line: Some(2),
                column: Some(3),
                severity: None,
                message: Some(4),
                code: None,
                loop_pattern: false,
            }],
            background: Some(rc_workspace::ProblemBackgroundMatcher {
                active_on_start: false,
                begins_pattern: Some(r"^watching (.+)$".into()),
                ends_pattern: Some("^ready$".into()),
                begins_file: Some(1),
                ends_file: None,
            }),
        }))];
        assert!(def.waits_for_background_ready());
        let context = TaskContext::new(std::env::temp_dir(), None);
        let resolved = resolve_task(&def, &context);
        assert!(resolved.wait_for_background_ready);
        let run = TaskRun::spawn(resolved, 9).expect("spawn gated background task");
        let deadline = Instant::now() + Duration::from_secs(8);
        let expected_path = context.workspace_root.join("src/watched.rs");
        let mut saw_cleanup = false;
        let mut saw_problem = false;
        let mut saw_ready_event = false;
        loop {
            for event in run.drain_events() {
                match event {
                    TaskEvent::BackgroundReady => saw_ready_event = true,
                    TaskEvent::ProblemCleanup(cleanup) => {
                        assert_eq!(cleanup.owner, "watch");
                        assert_eq!(cleanup.path.as_deref(), Some(expected_path.as_path()));
                        assert!(!saw_problem, "cleanup must precede the new diagnostics");
                        saw_cleanup = true;
                    }
                    TaskEvent::Problem(diagnostic) => {
                        assert!(
                            saw_cleanup,
                            "background begin must clear the previous cycle first"
                        );
                        assert_eq!(diagnostic.path, expected_path);
                        assert_eq!(diagnostic.line, 1);
                        assert_eq!(diagnostic.column, 2);
                        assert_eq!(diagnostic.message, "first");
                        assert_eq!(diagnostic.owner, "watch");
                        saw_problem = true;
                    }
                    _ => {}
                }
            }
            if saw_cleanup && saw_problem && saw_ready_event && run.background_ready() {
                break;
            }
            assert!(Instant::now() < deadline, "background ready timed out");
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(saw_cleanup && saw_problem);
        assert!(run.is_background());
        assert!(
            !run.is_finished(),
            "background process should still be running"
        );
        assert!(run.terminate());
        let deadline = Instant::now() + Duration::from_secs(5);
        while !run.is_finished() && Instant::now() < deadline {
            let _ = run.drain_events();
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(run.is_finished(), "background task did not terminate");
    }

    #[test]
    fn selects_explicit_or_single_build_task() {
        let mut first = task("one", "echo", &[]);
        first.group = TaskGroup::Build;
        let mut second = task("two", "echo", &[]);
        second.group = TaskGroup::Build;
        assert!(default_build_task(&[first.clone(), second.clone()]).is_none());
        second.is_default = true;
        assert_eq!(
            default_build_task(&[first.clone(), second.clone()])
                .unwrap()
                .label,
            "two"
        );
        assert_eq!(default_build_task(&[first]).unwrap().label, "one");
    }

    #[test]
    fn captures_stdout_stderr_and_exit_code() {
        let context = TaskContext::new(std::env::temp_dir(), None);
        let def = {
            #[cfg(windows)]
            {
                task(
                    "capture",
                    "cmd.exe",
                    &[
                        "/D",
                        "/C",
                        "echo stdout-line & echo stderr-line 1>&2 & exit /b 7",
                    ],
                )
            }
            #[cfg(not(windows))]
            {
                task(
                    "capture",
                    "/bin/sh",
                    &["-c", "echo stdout-line; echo stderr-line >&2; exit 7"],
                )
            }
        };
        let resolved = resolve_task(&def, &context);
        let run = TaskRun::spawn(resolved, 1).expect("spawn task");
        let events = collect_until_exit(&run, Duration::from_secs(8));
        let stdout: String = events
            .iter()
            .filter_map(|event| match event {
                TaskEvent::Output {
                    stream: OutputStream::Stdout,
                    text,
                } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        let stderr: String = events
            .iter()
            .filter_map(|event| match event {
                TaskEvent::Output {
                    stream: OutputStream::Stderr,
                    text,
                } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(stdout.contains("stdout-line"), "stdout={stdout:?}");
        assert!(stderr.contains("stderr-line"), "stderr={stderr:?}");
        assert!(events.iter().any(|event| matches!(
            event,
            TaskEvent::Exited {
                code: Some(7),
                success: false,
                cancelled: false
            }
        )));
    }

    #[test]
    fn shell_task_executes_commands_with_spaces_in_args() {
        let context = TaskContext::new(std::env::temp_dir(), None);
        let mut def = task("shell", "echo shell-task-ok", &[]);
        def.execution = TaskExecution::Shell;
        let run = TaskRun::spawn(resolve_task(&def, &context), 2).expect("spawn shell task");
        let events = collect_until_exit(&run, Duration::from_secs(8));
        let output: String = events
            .iter()
            .filter_map(|event| match event {
                TaskEvent::Output { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(output.contains("shell-task-ok"), "output={output:?}");
        assert!(events.iter().any(|event| matches!(
            event,
            TaskEvent::Exited {
                code: Some(0),
                success: true,
                cancelled: false
            }
        )));
    }

    #[test]
    fn terminate_stops_running_task_tree() {
        let context = TaskContext::new(std::env::temp_dir(), None);
        let def = {
            #[cfg(windows)]
            {
                task(
                    "sleep",
                    "powershell.exe",
                    &["-NoProfile", "-Command", "Start-Sleep -Seconds 20"],
                )
            }
            #[cfg(not(windows))]
            {
                task("sleep", "/bin/sh", &["-c", "sleep 20"])
            }
        };
        let run = TaskRun::spawn(resolve_task(&def, &context), 3).expect("spawn sleeper");
        assert!(run.terminate());
        let events = collect_until_exit(&run, Duration::from_secs(8));
        assert!(events.iter().any(|event| matches!(
            event,
            TaskEvent::Exited {
                success: false,
                cancelled: true,
                ..
            }
        )));
    }
    #[test]
    fn task_plan_respects_parallel_sequence_and_reports_cycles_or_missing_dependencies() {
        let prepare = task("prepare", "echo", &[]);
        let mut compile = task("compile", "echo", &[]);
        compile.depends_on = vec!["prepare".into()];
        compile.depends_order = TaskDependsOrder::Sequence;
        let mut lint = task("lint", "echo", &[]);
        lint.depends_on = vec!["prepare".into()];
        lint.depends_order = TaskDependsOrder::Sequence;
        let mut all = task("all", "echo", &[]);
        all.depends_on = vec!["compile".into(), "lint".into()];
        all.depends_order = TaskDependsOrder::Parallel;
        let tasks = vec![prepare.clone(), compile.clone(), lint.clone(), all.clone()];
        let stages = build_task_plan(&tasks, "all").unwrap();
        let labels: Vec<Vec<&str>> = stages
            .iter()
            .map(|stage| stage.iter().map(|task| task.label.as_str()).collect())
            .collect();
        assert_eq!(
            labels,
            vec![vec!["prepare"], vec!["compile", "lint"], vec!["all"]]
        );

        all.depends_order = TaskDependsOrder::Sequence;
        let tasks = vec![prepare, compile, lint, all];
        let stages = build_task_plan(&tasks, "all").unwrap();
        let labels: Vec<Vec<&str>> = stages
            .iter()
            .map(|stage| stage.iter().map(|task| task.label.as_str()).collect())
            .collect();
        assert_eq!(
            labels,
            vec![vec!["prepare"], vec!["compile"], vec!["lint"], vec!["all"]]
        );

        let mut x = task("x", "echo", &[]);
        x.depends_on = vec!["y".into()];
        let mut y = task("y", "echo", &[]);
        y.depends_on = vec!["x".into()];
        assert!(matches!(
            build_task_plan(&[x, y], "x").unwrap_err(),
            TaskPlanError::Cycle(message) if message.contains("x -> y -> x")
        ));

        let mut broken = task("broken", "echo", &[]);
        broken.depends_on = vec!["missing".into()];
        assert_eq!(
            build_task_plan(&[broken], "broken").unwrap_err(),
            TaskPlanError::MissingDependency("missing".into())
        );
    }

    #[test]
    fn emits_problem_events_from_real_task_output() {
        let root = std::env::temp_dir();
        let context = TaskContext::new(&root, None);
        let mut def = {
            #[cfg(windows)]
            {
                task(
                    "diagnose",
                    "cmd.exe",
                    &[
                        "/D",
                        "/C",
                        "echo src/main.rs:7:3: error: expected semicolon",
                    ],
                )
            }
            #[cfg(not(windows))]
            {
                task(
                    "diagnose",
                    "/bin/sh",
                    &[
                        "-c",
                        "printf 'src/main.rs:7:3: error: expected semicolon\\n'",
                    ],
                )
            }
        };
        def.problem_matcher = vec![TaskProblemMatcher::Builtin("$gcc".into())];
        let run = TaskRun::spawn(resolve_task(&def, &context), 4).expect("spawn diagnose task");
        let events = collect_until_exit(&run, Duration::from_secs(8));
        let diagnostic = events
            .iter()
            .find_map(|event| match event {
                TaskEvent::Problem(diagnostic) => Some(diagnostic),
                _ => None,
            })
            .expect("problem event");
        assert_eq!(diagnostic.path, root.join("src").join("main.rs"));
        assert_eq!(diagnostic.line, 6);
        assert_eq!(diagnostic.column, 2);
        assert_eq!(diagnostic.severity, TaskDiagnosticSeverity::Error);
        assert!(diagnostic.message.contains("expected semicolon"));
        assert_eq!(diagnostic.owner, "gcc");
    }

    #[test]
    fn base_problem_matcher_inherits_builtin_and_applies_overrides() {
        let root = std::env::temp_dir();
        let context = TaskContext::new(&root, None);
        let mut inherited = compile_problem_matchers(
            &[TaskProblemMatcher::Base(Box::new(BaseProblemMatcher {
                base: "$gcc".into(),
                owner: None,
                source: None,
                severity: None,
                file_location: None,
                patterns: None,
                background: None,
            }))],
            &root,
            &context,
        );
        let diagnostic = parse_task_output_line(
            "src/main.rs:7:3: error: inherited gcc pattern",
            &mut inherited,
        )
        .expect("inherited gcc diagnostic");
        assert_eq!(diagnostic.path, root.join("src").join("main.rs"));
        assert_eq!(diagnostic.line, 6);
        assert_eq!(diagnostic.column, 2);
        assert_eq!(diagnostic.owner, "gcc");
        assert_eq!(diagnostic.source.as_deref(), Some("gcc"));
        assert_eq!(diagnostic.severity, TaskDiagnosticSeverity::Error);

        let mut def = {
            #[cfg(windows)]
            {
                task(
                    "diagnose-base",
                    "cmd.exe",
                    &["/D", "/C", "echo src/main.rs:7: expected semicolon"],
                )
            }
            #[cfg(not(windows))]
            {
                task(
                    "diagnose-base",
                    "/bin/sh",
                    &["-c", "printf 'src/main.rs:7: expected semicolon\\n'"],
                )
            }
        };
        def.problem_matcher = vec![TaskProblemMatcher::Base(Box::new(BaseProblemMatcher {
            base: "$gcc".into(),
            owner: Some("my-gcc".into()),
            source: Some("My GCC".into()),
            severity: Some("warning".into()),
            file_location: Some(ProblemFileLocation::Relative(None)),
            patterns: Some(vec![ProblemPattern {
                regexp: r"^(?P<file>.+?):(?P<line>\d+):\s*(?P<message>.+)$".into(),
                file: Some(1),
                line: Some(2),
                column: None,
                severity: None,
                message: Some(3),
                code: None,
                loop_pattern: false,
            }]),
            background: None,
        }))];
        let run =
            TaskRun::spawn(resolve_task(&def, &context), 4).expect("spawn base diagnose task");
        let events = collect_until_exit(&run, Duration::from_secs(8));
        let diagnostic = events
            .iter()
            .find_map(|event| match event {
                TaskEvent::Problem(diagnostic) => Some(diagnostic),
                _ => None,
            })
            .expect("overridden problem event");
        assert_eq!(diagnostic.path, root.join("src").join("main.rs"));
        assert_eq!(diagnostic.line, 6);
        assert_eq!(diagnostic.severity, TaskDiagnosticSeverity::Warning);
        assert_eq!(diagnostic.owner, "my-gcc");
        assert_eq!(diagnostic.source.as_deref(), Some("My GCC"));
        assert!(diagnostic.message.contains("expected semicolon"));
    }

    #[test]
    fn emits_multi_pattern_problem_events_from_real_task_output() {
        let root = std::env::temp_dir();
        let context = TaskContext::new(&root, None);
        let mut def = {
            #[cfg(windows)]
            {
                task(
                    "multi-lint",
                    "cmd.exe",
                    &[
                        "/D",
                        "/C",
                        "echo CHECK src/main.rs & echo   7:3 warning [W1] unused variable & echo   8:5 error [E1] second failure",
                    ],
                )
            }
            #[cfg(not(windows))]
            {
                task(
                    "multi-lint",
                    "/bin/sh",
                    &[
                        "-c",
                        "printf 'CHECK src/main.rs\\n  7:3 warning [W1] unused variable\\n  8:5 error [E1] second failure\\n'",
                    ],
                )
            }
        };
        def.problem_matcher = vec![TaskProblemMatcher::Custom(Box::new(CustomProblemMatcher {
            owner: "mylint".into(),
            source: Some("mylint".into()),
            severity: None,
            file_location: ProblemFileLocation::Relative(None),
            patterns: vec![
                ProblemPattern {
                    regexp: r"^CHECK (.+?)\s*$".into(),
                    file: Some(1),
                    line: None,
                    column: None,
                    severity: None,
                    message: None,
                    code: None,
                    loop_pattern: false,
                },
                ProblemPattern {
                    regexp: r"^\s+(\d+):(\d+) (error|warning|info) \[([A-Z0-9]+)\]\s+(.+?)\s*$"
                        .into(),
                    file: None,
                    line: Some(1),
                    column: Some(2),
                    severity: Some(3),
                    message: Some(5),
                    code: Some(4),
                    loop_pattern: true,
                },
            ],
            background: None,
        }))];
        let run = TaskRun::spawn(resolve_task(&def, &context), 4).expect("spawn multi-lint task");
        let events = collect_until_exit(&run, Duration::from_secs(8));
        let diagnostics = events
            .iter()
            .filter_map(|event| match event {
                TaskEvent::Problem(diagnostic) => Some(diagnostic),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            diagnostics.len(),
            2,
            "loop should emit two diagnostics: {diagnostics:?}"
        );
        let first = diagnostics[0];
        assert_eq!(first.path, root.join("src").join("main.rs"));
        assert_eq!(first.line, 6);
        assert_eq!(first.column, 2);
        assert_eq!(first.severity, TaskDiagnosticSeverity::Warning);
        assert_eq!(first.code.as_deref(), Some("W1"));
        assert_eq!(first.message, "unused variable");
        assert_eq!(first.owner, "mylint");
        let second = diagnostics[1];
        assert_eq!(second.path, root.join("src").join("main.rs"));
        assert_eq!(second.line, 7);
        assert_eq!(second.column, 4);
        assert_eq!(second.severity, TaskDiagnosticSeverity::Error);
        assert_eq!(second.code.as_deref(), Some("E1"));
        assert_eq!(second.message, "second failure");
        assert_eq!(second.owner, "mylint");
    }

    #[test]
    fn rustc_and_custom_matchers_parse_multiline_and_custom_lines() {
        let root = Path::new("/repo");
        let context = TaskContext::new(root, None);
        let mut rustc = compile_problem_matchers(
            &[TaskProblemMatcher::Builtin("$rustc".into())],
            root,
            &context,
        );
        assert!(parse_task_output_line("error[E0308]: mismatched types", &mut rustc).is_none());
        let diagnostic = parse_task_output_line(" --> src/main.rs:12:5", &mut rustc).unwrap();
        assert_eq!(diagnostic.path, root.join("src").join("main.rs"));
        assert_eq!(diagnostic.line, 11);
        assert_eq!(diagnostic.column, 4);
        assert_eq!(diagnostic.code.as_deref(), Some("E0308"));
        assert_eq!(diagnostic.severity, TaskDiagnosticSeverity::Error);

        let custom = CustomProblemMatcher {
            owner: "lint".into(),
            source: Some("mylint".into()),
            severity: Some("warning".into()),
            file_location: ProblemFileLocation::Relative(None),
            background: None,
            patterns: vec![ProblemPattern {
                regexp: r"^LINT ([^:]+):(\d+):(\d+): (.+)$".into(),
                file: Some(1),
                line: Some(2),
                column: Some(3),
                severity: None,
                message: Some(4),
                code: None,
                loop_pattern: false,
            }],
        };
        let mut matchers = compile_problem_matchers(
            &[TaskProblemMatcher::Custom(Box::new(custom))],
            root,
            &context,
        );
        let diagnostic =
            parse_task_output_line("LINT lib.rs:4:2: remove this", &mut matchers).unwrap();
        assert_eq!(diagnostic.path, root.join("lib.rs"));
        assert_eq!(diagnostic.line, 3);
        assert_eq!(diagnostic.column, 1);
        assert_eq!(diagnostic.severity, TaskDiagnosticSeverity::Warning);
        assert_eq!(diagnostic.owner, "lint");
        assert_eq!(diagnostic.source.as_deref(), Some("mylint"));
    }

    #[test]
    fn custom_multi_pattern_matcher_spans_lines_and_recovers() {
        let root = Path::new("/repo");
        let context = TaskContext::new(root, None);
        let custom = CustomProblemMatcher {
            owner: "mylint".into(),
            source: Some("mylint".into()),
            severity: Some("warning".into()),
            file_location: ProblemFileLocation::Relative(None),
            patterns: vec![
                ProblemPattern {
                    regexp: r"^CHECK (.+)$".into(),
                    file: Some(1),
                    line: None,
                    column: None,
                    severity: None,
                    message: None,
                    code: None,
                    loop_pattern: false,
                },
                ProblemPattern {
                    regexp: r"^\s+(\d+):(\d+) (error|warning|info) \[([A-Z0-9]+)\]$".into(),
                    file: None,
                    line: Some(1),
                    column: Some(2),
                    severity: Some(3),
                    message: None,
                    code: Some(4),
                    loop_pattern: false,
                },
                ProblemPattern {
                    regexp: r"^\s+MESSAGE: (.+)$".into(),
                    file: None,
                    line: None,
                    column: None,
                    severity: None,
                    message: Some(1),
                    code: None,
                    loop_pattern: false,
                },
            ],
            background: None,
        };
        let mut matchers = compile_problem_matchers(
            &[TaskProblemMatcher::Custom(Box::new(custom))],
            root,
            &context,
        );

        assert!(parse_task_output_line("CHECK src/lib.rs", &mut matchers).is_none());
        assert!(parse_task_output_line("  12:4 warning [W017]", &mut matchers).is_none());
        let diagnostic =
            parse_task_output_line("  MESSAGE: unused variable", &mut matchers).unwrap();
        assert_eq!(diagnostic.path, root.join("src").join("lib.rs"));
        assert_eq!(diagnostic.line, 11);
        assert_eq!(diagnostic.column, 3);
        assert_eq!(diagnostic.severity, TaskDiagnosticSeverity::Warning);
        assert_eq!(diagnostic.code.as_deref(), Some("W017"));
        assert_eq!(diagnostic.message, "unused variable");
        assert_eq!(diagnostic.owner, "mylint");

        // An unrelated line drops a partial sequence; a fresh header can start again.
        assert!(parse_task_output_line("CHECK src/main.rs", &mut matchers).is_none());
        assert!(parse_task_output_line("unrelated noise", &mut matchers).is_none());
        assert!(parse_task_output_line("  MESSAGE: stale detail", &mut matchers).is_none());
        assert!(parse_task_output_line("CHECK src/main.rs", &mut matchers).is_none());
        assert!(parse_task_output_line("  3:9 error [E001]", &mut matchers).is_none());
        let diagnostic = parse_task_output_line("  MESSAGE: fresh error", &mut matchers).unwrap();
        assert_eq!(diagnostic.path, root.join("src").join("main.rs"));
        assert_eq!(diagnostic.line, 2);
        assert_eq!(diagnostic.column, 8);
        assert_eq!(diagnostic.severity, TaskDiagnosticSeverity::Error);
        assert_eq!(diagnostic.code.as_deref(), Some("E001"));
        assert_eq!(diagnostic.message, "fresh error");
    }

    #[test]
    fn custom_multi_pattern_loops_only_the_last_pattern_and_keeps_base_captures() {
        let root = Path::new("/repo");
        let context = TaskContext::new(root, None);
        let custom = CustomProblemMatcher {
            owner: "looping".into(),
            source: Some("looping".into()),
            severity: None,
            file_location: ProblemFileLocation::Relative(None),
            patterns: vec![
                ProblemPattern {
                    regexp: r"^FILE (.+?)\s*$".into(),
                    file: Some(1),
                    line: None,
                    column: None,
                    severity: None,
                    message: None,
                    code: None,
                    loop_pattern: false,
                },
                ProblemPattern {
                    regexp: r"^\s+(\d+):(\d+) (error|warning) \[([A-Z0-9]+)\]\s+(.+?)\s*$".into(),
                    file: None,
                    line: Some(1),
                    column: Some(2),
                    severity: Some(3),
                    message: Some(5),
                    code: Some(4),
                    loop_pattern: true,
                },
            ],
            background: None,
        };
        let mut matchers = compile_problem_matchers(
            &[TaskProblemMatcher::Custom(Box::new(custom))],
            root,
            &context,
        );

        assert!(parse_task_output_line("FILE src/a.rs", &mut matchers).is_none());
        let first =
            parse_task_output_line("  2:1 warning [W1] first issue", &mut matchers).unwrap();
        let second =
            parse_task_output_line("  9:4 error [E2] second issue", &mut matchers).unwrap();
        assert_eq!(first.path, root.join("src").join("a.rs"));
        assert_eq!(first.line, 1);
        assert_eq!(first.column, 0);
        assert_eq!(first.message, "first issue");
        assert_eq!(second.path, root.join("src").join("a.rs"));
        assert_eq!(second.line, 8);
        assert_eq!(second.column, 3);
        assert_eq!(second.severity, TaskDiagnosticSeverity::Error);
        assert_eq!(second.code.as_deref(), Some("E2"));
        assert_eq!(second.message, "second issue");

        // A new header interrupts the loop and starts a fresh pending sequence.
        assert!(parse_task_output_line("FILE src/b.rs", &mut matchers).is_none());
        let third = parse_task_output_line("  1:1 error [E3] on b", &mut matchers).unwrap();
        assert_eq!(third.path, root.join("src").join("b.rs"));
        assert_eq!(third.message, "on b");

        // Unrelated output clears loop state until a new header appears.
        assert!(parse_task_output_line("build finished", &mut matchers).is_none());
        assert!(parse_task_output_line("  5:2 error [E4] orphan detail", &mut matchers).is_none());
        assert!(parse_task_output_line("FILE src/c.rs", &mut matchers).is_none());
        let fourth = parse_task_output_line("  4:3 warning [W4] on c", &mut matchers).unwrap();
        assert_eq!(fourth.path, root.join("src").join("c.rs"));
        assert_eq!(fourth.line, 3);
        assert_eq!(fourth.message, "on c");
    }
}
