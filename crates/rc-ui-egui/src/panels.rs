//! Headless models for the bottom panel, task output channels, and Problems list.

use std::collections::HashMap;
use std::path::PathBuf;

use crate::lsp_client::Diagnostic;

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
            });
        }
    }
    items.sort_by(|a, b| {
        a.path
            .to_string_lossy()
            .to_lowercase()
            .cmp(&b.path.to_string_lossy().to_lowercase())
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.utf16_column.cmp(&b.utf16_column))
            .then_with(|| a.severity.cmp(&b.severity))
            .then_with(|| a.message.cmp(&b.message))
    });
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
}
