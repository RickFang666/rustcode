//! Headless models for the bottom panel, task output channels, and Problems list.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use crate::lsp_client::Diagnostic;
use rc_tasks::{TaskDiagnostic, TaskDiagnosticSeverity};

/// Default cap for a single task output channel, in UTF-8 bytes.
pub const OUTPUT_LIMIT_BYTES: usize = 1_000_000;

/// Active tab in the VSCode-style bottom panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BottomPanelTab {
    Problems,
    Output,
    Terminal,
    DebugConsole,
}

/// Output channel state keyed by task label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskOutputState {
    pub channel: String,
    pub text: String,
    pub running: bool,
    pub status: String,
    pub exit_code: Option<i32>,
    pub duration_ms: Option<u64>,
}

impl TaskOutputState {
    pub fn new(channel: impl Into<String>) -> Self {
        Self {
            channel: channel.into(),
            text: String::new(),
            running: false,
            status: "????".into(),
            exit_code: None,
            duration_ms: None,
        }
    }
}

/// Append a chunk while retaining at most `limit` bytes and never splitting UTF-8.
pub fn append_output_bounded(buffer: &mut String, chunk: &str, limit: usize) {
    buffer.push_str(chunk);
    if buffer.len() <= limit {
        return;
    }
    let mut cut = buffer.len() - limit;
    while cut < buffer.len() && !buffer.is_char_boundary(cut) {
        cut += 1;
    }
    buffer.drain(..cut);
}

/// Flatten LSP diagnostics into a stable, file/position-sorted Problems list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProblemItem {
    pub path: PathBuf,
    pub line: u32,
    pub utf16_column: u32,
    pub severity: i64,
    pub message: String,
    pub source: String,
}

fn sort_problems(items: &mut [ProblemItem]) {
    items.sort_by(|a, b| {
        a.path
            .to_string_lossy()
            .to_lowercase()
            .cmp(&b.path.to_string_lossy().to_lowercase())
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.utf16_column.cmp(&b.utf16_column))
            .then_with(|| a.severity.cmp(&b.severity))
            .then_with(|| a.source.cmp(&b.source))
            .then_with(|| a.message.cmp(&b.message))
    });
}

pub fn collect_problems(diagnostics: &HashMap<PathBuf, Vec<Diagnostic>>) -> Vec<ProblemItem> {
    let mut items = Vec::new();
    for (path, entries) in diagnostics {
        for diagnostic in entries {
            items.push(ProblemItem {
                path: path.clone(),
                line: diagnostic.start_line,
                utf16_column: diagnostic.start_character,
                severity: diagnostic.severity,
                message: diagnostic.message.clone(),
                source: "LSP".into(),
            });
        }
    }
    sort_problems(&mut items);
    items
}

pub fn collect_task_problems(
    task_problems: &BTreeMap<String, Vec<TaskDiagnostic>>,
) -> Vec<ProblemItem> {
    let mut items = Vec::new();
    for (task, diagnostics) in task_problems {
        for diagnostic in diagnostics {
            items.push(ProblemItem {
                path: diagnostic.path.clone(),
                line: diagnostic.line,
                utf16_column: diagnostic.column,
                severity: match diagnostic.severity {
                    TaskDiagnosticSeverity::Error => 1,
                    TaskDiagnosticSeverity::Warning => 2,
                    TaskDiagnosticSeverity::Info => 3,
                },
                message: diagnostic.message.clone(),
                source: diagnostic
                    .source
                    .clone()
                    .unwrap_or_else(|| format!("Task {task}")),
            });
        }
    }
    sort_problems(&mut items);
    items
}

pub fn collect_all_problems(
    diagnostics: &HashMap<PathBuf, Vec<Diagnostic>>,
    task_problems: &BTreeMap<String, Vec<TaskDiagnostic>>,
) -> Vec<ProblemItem> {
    collect_all_problems_from_sets(std::iter::once(diagnostics), task_problems)
}

/// Collect problems from several language-server diagnostic maps without
/// cloning them into a temporary combined map.
pub fn collect_all_problems_from_sets<'a>(
    diagnostics_sets: impl IntoIterator<Item = &'a HashMap<PathBuf, Vec<Diagnostic>>>,
    task_problems: &BTreeMap<String, Vec<TaskDiagnostic>>,
) -> Vec<ProblemItem> {
    let mut items = Vec::new();
    for diagnostics in diagnostics_sets {
        items.extend(collect_problems(diagnostics));
    }
    items.extend(collect_task_problems(task_problems));
    sort_problems(&mut items);
    items
}

pub fn problem_counts(items: &[ProblemItem]) -> (usize, usize) {
    let errors = items.iter().filter(|item| item.severity == 1).count();
    let warnings = items.iter().filter(|item| item.severity == 2).count();
    (errors, warnings)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn diagnostic(line: u32, character: u32, severity: i64, message: &str) -> Diagnostic {
        Diagnostic {
            start_line: line,
            start_character: character,
            end_line: line,
            end_character: character + 1,
            severity,
            message: message.into(),
        }
    }

    #[test]
    fn output_is_bounded_on_utf8_boundaries() {
        let mut buffer = String::new();
        append_output_bounded(&mut buffer, "ab中文字", 10);
        assert!(buffer.len() <= 10);
        assert!(buffer.is_char_boundary(0));
        assert_eq!(buffer, "b中文字");
        append_output_bounded(&mut buffer, "xyz", 10);
        assert_eq!(buffer, "文字xyz");
    }

    #[test]
    fn problems_are_flattened_sorted_and_counted() {
        let mut diagnostics = HashMap::new();
        diagnostics.insert(
            PathBuf::from("b.rs"),
            vec![diagnostic(1, 2, 2, "warn"), diagnostic(1, 2, 1, "error")],
        );
        diagnostics.insert(PathBuf::from("a.rs"), vec![diagnostic(4, 0, 1, "first")]);
        let items = collect_problems(&diagnostics);
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].path, PathBuf::from("a.rs"));
        assert_eq!(items[1].message, "error");
        assert_eq!(items[2].message, "warn");
        assert_eq!(problem_counts(&items), (2, 1));
    }

    #[test]
    fn merges_task_diagnostics_into_problems_with_source() {
        let lsp = HashMap::new();
        let mut tasks = BTreeMap::new();
        tasks.insert(
            "build".into(),
            vec![
                TaskDiagnostic {
                    path: PathBuf::from("src/main.rs"),
                    line: 6,
                    column: 2,
                    severity: TaskDiagnosticSeverity::Error,
                    message: "expected semicolon".into(),
                    code: Some("E0001".into()),
                    source: Some("rustc".into()),
                    owner: "rustc".into(),
                },
                TaskDiagnostic {
                    path: PathBuf::from("src/lib.rs"),
                    line: 1,
                    column: 0,
                    severity: TaskDiagnosticSeverity::Warning,
                    message: "unused".into(),
                    code: None,
                    source: None,
                    owner: "custom".into(),
                },
            ],
        );
        let items = collect_all_problems(&lsp, &tasks);
        assert_eq!(items.len(), 2);
        let error = items
            .iter()
            .find(|item| item.message == "expected semicolon")
            .unwrap();
        assert_eq!(error.source, "rustc");
        assert_eq!(error.severity, 1);
        assert_eq!(error.line, 6);
        let warning = items.iter().find(|item| item.message == "unused").unwrap();
        assert_eq!(warning.source, "Task build");
        assert_eq!(problem_counts(&items), (1, 1));
    }

    #[test]
    fn collects_problems_from_multiple_language_server_sets() {
        let mut rust = HashMap::new();
        rust.insert(
            PathBuf::from("src/main.rs"),
            vec![diagnostic(1, 0, 1, "rust error")],
        );
        let mut python = HashMap::new();
        python.insert(
            PathBuf::from("app.py"),
            vec![diagnostic(2, 1, 2, "python warning")],
        );
        let items = collect_all_problems_from_sets([&rust, &python], &BTreeMap::new());
        assert_eq!(items.len(), 2);
        assert!(items.iter().any(|item| item.message == "rust error"));
        assert!(items.iter().any(|item| item.message == "python warning"));
        assert_eq!(problem_counts(&items), (1, 1));
    }
}
