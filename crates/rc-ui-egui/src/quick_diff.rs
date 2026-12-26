//! Background Git working-tree quick diff for gutter, inline removed-line and overview decorations.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use rc_git::QuickDiffKind;
use rc_workspace::Settings;

#[derive(Debug, Clone, PartialEq)]
struct QuickDiffConfig {
    show_decorations: bool,
    show_gutter: bool,
    inline_deletions: bool,
    gutter_width: f32,
    hover_only: bool,
    open_diff_on_click: bool,
}

impl QuickDiffConfig {
    fn from_settings(settings: &Settings) -> Self {
        let extra = &settings.extra;
        let mode = extra
            .get("scm.diffDecorations")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("all");
        let gutter_width = extra
            .get("scm.diffDecorationsGutterWidth")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(3.0)
            .clamp(1.0, 10.0) as f32;
        let hover_only = extra
            .get("scm.diffDecorationsGutterVisibility")
            .and_then(serde_json::Value::as_str)
            == Some("hover");
        let open_diff_on_click = extra
            .get("scm.diffDecorationsGutterAction")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("diff")
            != "none";
        Self {
            show_decorations: matches!(mode, "all" | "gutter" | "overview"),
            show_gutter: matches!(mode, "all" | "gutter"),
            inline_deletions: mode == "all",
            gutter_width,
            hover_only,
            open_diff_on_click,
        }
    }
}

struct QuickDiffMessage {
    generation: u64,
    result: Result<rc_git::QuickDiff, String>,
}

pub struct QuickDiffState {
    config: QuickDiffConfig,
    workspace: PathBuf,
    path: PathBuf,
    entries: BTreeMap<u32, Vec<QuickDiffKind>>,
    hunks: Vec<rc_git::DiffHunk>,
    hunk_actions_supported: bool,
    pub loading: bool,
    pub error: Option<String>,
    receiver: Option<Receiver<QuickDiffMessage>>,
    generation: u64,
    revision: u64,
}

impl std::fmt::Debug for QuickDiffState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QuickDiffState")
            .field("path", &self.path)
            .field("lines", &self.entries.len())
            .field("loading", &self.loading)
            .field("show_gutter", &self.config.show_gutter)
            .finish_non_exhaustive()
    }
}

impl QuickDiffState {
    pub fn new(workspace: PathBuf, path: PathBuf, settings: &Settings) -> Self {
        let mut state = Self {
            config: QuickDiffConfig::from_settings(settings),
            workspace,
            path,
            entries: BTreeMap::new(),
            hunks: Vec::new(),
            hunk_actions_supported: false,
            loading: false,
            error: None,
            receiver: None,
            generation: 0,
            revision: 0,
        };
        state.refresh();
        state
    }

    pub fn gutter_width(&self) -> f32 {
        self.config.gutter_width
    }

    pub fn open_diff_on_click(&self) -> bool {
        self.config.open_diff_on_click
    }

    pub fn inline_deletions_visible(&self) -> bool {
        self.config.inline_deletions && !self.hunks.is_empty()
    }

    /// Monotonic data revision for editor-side inline diff layout caching.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn kinds_on_line(&self, line: u32) -> &[QuickDiffKind] {
        self.entries.get(&line).map(Vec::as_slice).unwrap_or(&[])
    }

    pub fn hunks(&self) -> &[rc_git::DiffHunk] {
        &self.hunks
    }

    pub fn hunk_actions_supported(&self) -> bool {
        self.hunk_actions_supported
    }

    pub fn hunk_for_line(&self, line: u32) -> Option<usize> {
        self.hunks.iter().position(|hunk| {
            let anchor = hunk.new_start.max(1);
            if hunk.new_lines == 0 {
                line == anchor
            } else {
                line >= anchor && line < anchor.saturating_add(hunk.new_lines)
            }
        })
    }

    pub fn hunk_line_range(&self, index: usize) -> Option<(u32, u32)> {
        let hunk = self.hunks.get(index)?;
        let start = hunk.new_start.max(1);
        let end = if hunk.new_lines == 0 {
            start
        } else {
            start.saturating_add(hunk.new_lines.saturating_sub(1))
        };
        Some((start, end))
    }

    /// Mirrors VS Code QuickDiffModel navigation: inclusive finds the current
    /// change, exclusive advances past it, and both wrap around the file.
    pub fn find_next_change(&self, line: u32, inclusive: bool) -> Option<usize> {
        if self.hunks.is_empty() {
            return None;
        }
        for index in 0..self.hunks.len() {
            let (start, end) = self.hunk_line_range(index)?;
            if (inclusive && end >= line) || (!inclusive && start > line) {
                return Some(index);
            }
        }
        Some(0)
    }

    pub fn find_previous_change(&self, line: u32, inclusive: bool) -> Option<usize> {
        if self.hunks.is_empty() {
            return None;
        }
        for index in (0..self.hunks.len()).rev() {
            let (start, end) = self.hunk_line_range(index)?;
            if (inclusive && start <= line) || (!inclusive && end < line) {
                return Some(index);
            }
        }
        Some(self.hunks.len() - 1)
    }

    pub fn gutter_visible(&self, row_hovered: bool) -> bool {
        self.config.show_gutter
            && !self.entries.is_empty()
            && (!self.config.hover_only || row_hovered)
    }

    pub fn configure(&mut self, settings: &Settings) {
        let next = QuickDiffConfig::from_settings(settings);
        let should_refresh = self.config != next;
        self.config = next;
        if !self.config.show_decorations {
            self.clear();
        } else if should_refresh {
            self.refresh();
        }
    }

    /// 当前文档所属工作区根。
    pub fn workspace(&self) -> &Path {
        &self.workspace
    }

    pub fn set_document(&mut self, workspace: &Path, path: &Path) {
        self.workspace = workspace.to_path_buf();
        self.path = path.to_path_buf();
        self.refresh();
    }

    /// Hide decorations for unsaved edits so stale saved-file line numbers never render.
    pub fn invalidate_dirty(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.revision = self.revision.wrapping_add(1);
        self.receiver = None;
        self.loading = false;
        self.entries.clear();
        self.hunks.clear();
        self.hunk_actions_supported = false;
        self.error = None;
    }

    fn clear(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.revision = self.revision.wrapping_add(1);
        self.receiver = None;
        self.loading = false;
        self.entries.clear();
        self.hunks.clear();
        self.hunk_actions_supported = false;
        self.error = None;
    }

    pub fn refresh(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.revision = self.revision.wrapping_add(1);
        let generation = self.generation;
        self.receiver = None;
        self.loading = false;
        self.entries.clear();
        self.hunks.clear();
        self.hunk_actions_supported = false;
        self.error = None;
        if !self.config.show_decorations
            || self.workspace.as_os_str().is_empty()
            || self.path.as_os_str().is_empty()
            || !self.workspace.join(".git").exists()
        {
            return;
        }

        let workspace = self.workspace.clone();
        let path = self.path.clone();
        let (sender, receiver) = mpsc::channel();
        let spawn = std::thread::Builder::new()
            .name("rc-git-quick-diff".into())
            .spawn(move || {
                let result = run_quick_diff(&workspace, &path);
                let _ = sender.send(QuickDiffMessage { generation, result });
            });
        match spawn {
            Ok(_) => {
                self.loading = true;
                self.receiver = Some(receiver);
            }
            Err(error) => {
                self.error = Some(format!(
                    "Unable to start the Git Quick Diff thread: {error}"
                ));
            }
        }
    }

    pub fn poll(&mut self) -> bool {
        let received = match self.receiver.as_ref() {
            Some(receiver) => receiver.try_recv(),
            None => return false,
        };
        let message = match received {
            Ok(message) => message,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => {
                self.receiver = None;
                self.loading = false;
                self.revision = self.revision.wrapping_add(1);
                self.error = Some("The Git Quick Diff thread exited unexpectedly".into());
                return true;
            }
        };
        self.receiver = None;
        self.loading = false;
        if message.generation != self.generation {
            return false;
        }
        self.revision = self.revision.wrapping_add(1);
        match message.result {
            Ok(diff) => {
                self.entries.clear();
                for line in diff.lines {
                    let kinds = self.entries.entry(line.line).or_default();
                    if !kinds.contains(&line.kind) {
                        kinds.push(line.kind);
                    }
                }
                self.hunks = diff.hunks;
                self.hunk_actions_supported = diff.hunk_actions_supported;
                self.error = None;
            }
            Err(error) => {
                self.entries.clear();
                self.hunks.clear();
                self.hunk_actions_supported = false;
                self.error = Some(error);
            }
        }
        true
    }
}

fn run_quick_diff(workspace: &Path, path: &Path) -> Result<rc_git::QuickDiff, String> {
    let repo = rc_git::discover_repo(workspace)
        .ok_or_else(|| "The current workspace is not a Git repository".to_string())?;
    let relative = path
        .strip_prefix(&repo)
        .map_err(|_| "The current file is not inside a Git repository root".to_string())?;
    rc_git::quick_diff(&repo, relative).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quick_diff_settings_and_defaults() {
        let defaults = QuickDiffConfig::from_settings(&Settings::default_settings());
        assert!(defaults.show_decorations);
        assert!(defaults.show_gutter);
        assert!(defaults.inline_deletions);
        assert_eq!(defaults.gutter_width, 3.0);
        assert!(!defaults.hover_only);
        assert!(defaults.open_diff_on_click);

        let settings = Settings::from_jsonc(
            r#"{
                "scm.diffDecorations": "none",
                "scm.diffDecorationsGutterWidth": 99,
                "scm.diffDecorationsGutterVisibility": "hover",
                "scm.diffDecorationsGutterAction": "none"
            }"#,
        )
        .unwrap();
        let config = QuickDiffConfig::from_settings(&settings);
        assert!(!config.show_decorations);
        assert!(!config.show_gutter);
        assert!(!config.inline_deletions);
        assert_eq!(config.gutter_width, 10.0);
        assert!(config.hover_only);
        assert!(!config.open_diff_on_click);

        let gutter = Settings::from_jsonc(r#"{"scm.diffDecorations":"gutter"}"#).unwrap();
        let gutter = QuickDiffConfig::from_settings(&gutter);
        assert!(gutter.show_gutter);
        assert!(!gutter.inline_deletions);
        let overview = Settings::from_jsonc(r#"{"scm.diffDecorations":"overview"}"#).unwrap();
        let overview = QuickDiffConfig::from_settings(&overview);
        assert!(!overview.show_gutter);
        assert!(overview.show_decorations);
        assert!(!overview.inline_deletions);
    }

    #[test]
    fn hover_visibility_and_multi_kind_lines() {
        let mut state = QuickDiffState {
            config: QuickDiffConfig::from_settings(&Settings::default_settings()),
            workspace: PathBuf::new(),
            path: PathBuf::new(),
            entries: BTreeMap::new(),
            hunks: Vec::new(),
            hunk_actions_supported: false,
            loading: false,
            error: None,
            receiver: None,
            generation: 0,
            revision: 0,
        };
        state
            .entries
            .insert(2, vec![QuickDiffKind::Modified, QuickDiffKind::Deleted]);
        assert!(state.gutter_visible(false));
        assert_eq!(
            state.kinds_on_line(2),
            &[QuickDiffKind::Modified, QuickDiffKind::Deleted]
        );
        assert!(state.kinds_on_line(3).is_empty());

        state.config.hover_only = true;
        assert!(!state.gutter_visible(false));
        assert!(state.gutter_visible(true));
        state.config.show_gutter = false;
        assert!(!state.gutter_visible(true));

        state.hunks = vec![
            rc_git::DiffHunk {
                old_start: 2,
                old_lines: 1,
                new_start: 2,
                new_lines: 2,
                lines: Vec::new(),
            },
            rc_git::DiffHunk {
                old_start: 1,
                old_lines: 2,
                new_start: 0,
                new_lines: 0,
                lines: Vec::new(),
            },
        ];
        assert_eq!(state.hunk_for_line(2), Some(0));
        assert_eq!(state.hunk_for_line(3), Some(0));
        assert_eq!(state.hunk_for_line(4), None);
        assert_eq!(state.hunk_for_line(1), Some(1));

        state.hunks = vec![
            rc_git::DiffHunk {
                old_start: 2,
                old_lines: 1,
                new_start: 2,
                new_lines: 2,
                lines: Vec::new(),
            },
            rc_git::DiffHunk {
                old_start: 6,
                old_lines: 1,
                new_start: 6,
                new_lines: 1,
                lines: Vec::new(),
            },
        ];
        assert_eq!(state.find_next_change(1, true), Some(0));
        assert_eq!(state.find_next_change(3, true), Some(0));
        assert_eq!(state.find_next_change(4, true), Some(1));
        assert_eq!(state.find_next_change(7, true), Some(0));
        assert_eq!(state.find_next_change(2, false), Some(1));
        assert_eq!(state.find_next_change(6, false), Some(0));
        assert_eq!(state.find_previous_change(1, true), Some(1));
        assert_eq!(state.find_previous_change(2, true), Some(0));
        assert_eq!(state.find_previous_change(7, true), Some(1));
        assert_eq!(state.find_previous_change(6, false), Some(0));
        assert_eq!(state.find_previous_change(3, false), Some(1));
    }
}
