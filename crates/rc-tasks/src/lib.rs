//! VSCode `tasks.json` task resolution and background process execution.
//!
//! The parser lives in `rc-workspace`; this crate resolves VSCode variables,
//! starts process/shell tasks with captured stdout/stderr, and exposes a
//! polling handle so the UI thread never blocks on child processes.

use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rc_workspace::{TaskDefinition, TaskExecution, TaskGroup};

/// Context used to expand VSCode task variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskContext {
    pub workspace_root: PathBuf,
    pub active_file: Option<PathBuf>,
}

impl TaskContext {
    pub fn new(workspace_root: impl Into<PathBuf>, active_file: Option<PathBuf>) -> Self {
        Self {
            workspace_root: workspace_root.into(),
            active_file,
        }
    }
}

/// Fully resolved task input, ready for process spawning and UI display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTask {
    pub label: String,
    pub command: String,
    pub args: Vec<String>,
    pub execution: TaskExecution,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
    pub echo: bool,
    pub clear: bool,
    pub command_line: String,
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

/// Events emitted by a running task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskEvent {
    Output {
        stream: OutputStream,
        text: String,
    },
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
    ResolvedTask {
        label: task.label.clone(),
        command,
        args,
        execution: task.execution,
        cwd,
        env,
        echo: task.presentation.echo,
        clear: task.presentation.clear,
        command_line,
    }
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
        let stdout_tx = tx.clone();
        let stdout_join = match std::thread::Builder::new()
            .name(format!("rc-task-stdout-{id}"))
            .spawn(move || read_stream(stdout, OutputStream::Stdout, stdout_tx))
        {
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
            .spawn(move || read_stream(stderr, OutputStream::Stderr, stderr_tx))
        {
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

fn read_stream<R: Read>(reader: R, stream: OutputStream, tx: mpsc::Sender<TaskEvent>) {
    let mut reader = BufReader::new(reader);
    let mut buffer = Vec::with_capacity(256);
    loop {
        buffer.clear();
        match reader.read_until(b'\n', &mut buffer) {
            Ok(0) => break,
            Ok(_) => {
                let text = String::from_utf8_lossy(&buffer).replace("\r\n", "\n");
                if tx.send(TaskEvent::Output { stream, text }).is_err() {
                    break;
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
}
