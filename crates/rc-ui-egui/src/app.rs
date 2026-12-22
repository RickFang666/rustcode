//! egui 编辑器窗口（M1）：语法着色、虚拟化滚动、选区、撤销、保存与中文输入法。

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use eframe::egui;
use egui::text::LayoutJob;
use egui::{Color32, FontId, RichText, Stroke, TextFormat};

use rc_core::{
    apply_conflict_choice, apply_conflict_choices, conflict_index_at_cursor, delete_backward,
    delete_forward, delete_word_left_range, delete_word_right_range, find_conflicts,
    next_word_boundary, normalize_selections, prev_word_boundary, replace_selections, word_range,
    BufferSearchOptions, ConflictBlock, ConflictChoice, Edit, Merge, Point, Selection,
    SelectionRange, SelectionState, TextBuffer, Transaction,
};
use rc_ext::ExtensionHost;
use rc_git::{GitCommitDetails, GitState};
use rc_tasks::{
    build_task_plan, default_build_task, resolve_task, task_input_references, OutputStream,
    TaskContext, TaskDiagnostic, TaskEvent, TaskProblemCleanup, TaskRun,
};

use crate::minimap::{scroll_target_for_fraction, MinimapConfig, MinimapState};
use crate::snippet::{
    expand_snippet, indent_multiline_snippet, SnippetContext, SnippetMirror, SnippetStop,
};

/// State of the interactive Settings window.
#[derive(Debug, Clone, Default)]
pub(super) struct SettingsUiState {
    pub query: String,
    pub focus_search: bool,
    pub error: Option<String>,
}

/// Result of matching one key press against the keymap.
enum KeybindingOutcome {
    Command(String),
    Pending,
    NoMatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EditorPointerHit {
    line: u32,
    char_column: u32,
    visible_column: u32,
}

/// A rectangular selection tracked in VS Code-style visible columns
/// (tabs advance to configured tab stops; full-width characters occupy two
/// columns). The active endpoint is always on `active_line`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ColumnSelectionBand {
    anchor_line: u32,
    anchor_visible_column: u32,
    active_line: u32,
    active_visible_column: u32,
}

/// In-memory identity for text copied from this editor. It mirrors the small
/// metadata record VS Code keeps beside the system clipboard so rectangular and
/// per-cursor copies paste back into the same shape even after focus changes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct EditorClipboardMetadata {
    text: String,
    is_block: bool,
    multicursor_text: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FoldAction {
    Fold,
    FoldRecursively,
    Unfold,
    UnfoldRecursively,
    Toggle,
    FoldAll,
    UnfoldAll,
}

/// Cached character-level highlights for one aligned side-by-side diff row.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct InlineDiffRow {
    pub old_ranges: Vec<std::ops::Range<usize>>,
    pub new_ranges: Vec<std::ops::Range<usize>>,
}

/// Inline highlights for one hunk. `rows` parallels `side_by_side_diff_rows`
/// and `unified` parallels `hunk.lines`, holding ranges for that line's side.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct InlineDiffHunk {
    pub rows: Vec<InlineDiffRow>,
    pub unified: Vec<Option<Vec<std::ops::Range<usize>>>>,
}

/// Git diff 查看器状态。
#[derive(Debug, Clone)]
pub(super) struct GitDiffView {
    pub path: PathBuf,
    pub staged: bool,
    pub files: Vec<rc_git::FileDiff>,
    pub side_by_side: bool,
    /// Character-level inline highlights precomputed when the view opens.
    /// Wrapped in `Arc` so the per-frame view clone stays cheap.
    pub inline: std::sync::Arc<Vec<Vec<InlineDiffHunk>>>,
}

impl GitDiffView {
    pub(super) fn new(
        path: PathBuf,
        staged: bool,
        files: Vec<rc_git::FileDiff>,
        side_by_side: bool,
    ) -> Self {
        let inline = std::sync::Arc::new(build_inline_diff_cache(&files));
        Self {
            path,
            staged,
            files,
            side_by_side,
            inline,
        }
    }
}

/// Cache key for folding-aware display rows.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FoldDisplayCacheKey {
    underlying_rows: usize,
    collapsed: Vec<FoldRange>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FoldHiddenSegment {
    display_start: usize,
    cumulative_hidden: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FoldDisplayLayout {
    total_rows: usize,
    underlying_total: usize,
    hidden: Vec<FoldHiddenSegment>,
}

impl FoldDisplayLayout {
    fn build(inline: &InlineDiffLayout, collapsed: &[FoldRange], line_count: usize) -> Self {
        let mut hidden_ranges: Vec<std::ops::Range<usize>> = collapsed
            .iter()
            .filter_map(|range| {
                let start_line = range.start.saturating_add(1);
                let end_line = range.end.saturating_add(1).min(line_count);
                if start_line >= end_line {
                    return None;
                }
                let rows = inline.underlying_range_for_buffer_lines(start_line, end_line);
                (rows.start < rows.end).then_some(rows)
            })
            .collect();
        hidden_ranges.sort_by_key(|range| (range.start, range.end));
        let mut merged: Vec<std::ops::Range<usize>> = Vec::new();
        for range in hidden_ranges {
            if let Some(last) = merged.last_mut() {
                if range.start <= last.end {
                    last.end = last.end.max(range.end);
                    continue;
                }
            }
            merged.push(range);
        }
        let mut cumulative = 0usize;
        let mut hidden = Vec::with_capacity(merged.len());
        for range in merged {
            let hidden_before = cumulative;
            cumulative += range.end.saturating_sub(range.start);
            hidden.push(FoldHiddenSegment {
                display_start: range.start.saturating_sub(hidden_before),
                cumulative_hidden: cumulative,
            });
        }
        Self {
            total_rows: inline.total_rows.saturating_sub(cumulative),
            underlying_total: inline.total_rows,
            hidden,
        }
    }

    fn map_row(&self, display_row: usize) -> usize {
        if self.underlying_total == 0 {
            return 0;
        }
        let display_row = display_row.min(self.total_rows.saturating_sub(1));
        let count = self
            .hidden
            .partition_point(|segment| segment.display_start <= display_row);
        let skipped = count
            .checked_sub(1)
            .and_then(|index| self.hidden.get(index))
            .map_or(0, |segment| segment.cumulative_hidden);
        display_row
            .saturating_add(skipped)
            .min(self.underlying_total.saturating_sub(1))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SideBySideDiffKind {
    Context,
    Modified,
    Removed,
    Added,
}

/// One aligned side-by-side diff row borrowed from a unified-diff hunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SideBySideDiffRow<'a> {
    pub old_line: Option<u32>,
    pub old_text: Option<&'a str>,
    pub new_line: Option<u32>,
    pub new_text: Option<&'a str>,
    pub kind: SideBySideDiffKind,
}

/// Align removed/added blocks into left/right rows while keeping context
/// lines synchronized, mirroring VS Code's split diff layout.
pub(super) fn side_by_side_diff_rows(hunk: &rc_git::DiffHunk) -> Vec<SideBySideDiffRow<'_>> {
    let mut rows = Vec::with_capacity(hunk.lines.len());
    let mut old_line = if hunk.old_lines == 0 {
        hunk.old_start.saturating_add(1)
    } else {
        hunk.old_start
    };
    let mut new_line = if hunk.new_lines == 0 {
        hunk.new_start.saturating_add(1)
    } else {
        hunk.new_start
    };
    let lines = &hunk.lines;
    let mut index = 0usize;
    while index < lines.len() {
        match lines[index].kind {
            rc_git::DiffLineKind::Context => {
                let line = &lines[index];
                rows.push(SideBySideDiffRow {
                    old_line: Some(old_line),
                    old_text: Some(line.text.as_str()),
                    new_line: Some(new_line),
                    new_text: Some(line.text.as_str()),
                    kind: SideBySideDiffKind::Context,
                });
                old_line = old_line.saturating_add(1);
                new_line = new_line.saturating_add(1);
                index += 1;
            }
            rc_git::DiffLineKind::Removed => {
                let removed_start = index;
                while index < lines.len() && lines[index].kind == rc_git::DiffLineKind::Removed {
                    index += 1;
                }
                let removed = &lines[removed_start..index];
                let added_start = index;
                while index < lines.len() && lines[index].kind == rc_git::DiffLineKind::Added {
                    index += 1;
                }
                let added = &lines[added_start..index];
                for offset in 0..removed.len().max(added.len()) {
                    let old = removed.get(offset).map(|line| {
                        let number = old_line;
                        old_line = old_line.saturating_add(1);
                        (number, line.text.as_str())
                    });
                    let new = added.get(offset).map(|line| {
                        let number = new_line;
                        new_line = new_line.saturating_add(1);
                        (number, line.text.as_str())
                    });
                    let kind = match (&old, &new) {
                        (Some(_), Some(_)) => SideBySideDiffKind::Modified,
                        (Some(_), None) => SideBySideDiffKind::Removed,
                        _ => SideBySideDiffKind::Added,
                    };
                    rows.push(SideBySideDiffRow {
                        old_line: old.map(|item| item.0),
                        old_text: old.map(|item| item.1),
                        new_line: new.map(|item| item.0),
                        new_text: new.map(|item| item.1),
                        kind,
                    });
                }
            }
            rc_git::DiffLineKind::Added => {
                let line = &lines[index];
                rows.push(SideBySideDiffRow {
                    old_line: None,
                    old_text: None,
                    new_line: Some(new_line),
                    new_text: Some(line.text.as_str()),
                    kind: SideBySideDiffKind::Added,
                });
                new_line = new_line.saturating_add(1);
                index += 1;
            }
        }
    }
    rows
}

/// Precompute character-level highlights for every aligned modified row and
/// every unified diff line of each file.
pub(super) fn build_inline_diff_cache(files: &[rc_git::FileDiff]) -> Vec<Vec<InlineDiffHunk>> {
    files
        .iter()
        .map(|file| file.hunks.iter().map(build_inline_diff_hunk).collect())
        .collect()
}

/// Pair removed/added lines exactly like `side_by_side_diff_rows`, computing
/// `rc_git::inline_diff` only for aligned modified pairs.
pub(super) fn build_inline_diff_hunk(hunk: &rc_git::DiffHunk) -> InlineDiffHunk {
    let lines = &hunk.lines;
    let mut cache = InlineDiffHunk {
        rows: Vec::with_capacity(lines.len()),
        unified: vec![None; lines.len()],
    };
    let mut index = 0usize;
    while index < lines.len() {
        match lines[index].kind {
            rc_git::DiffLineKind::Context => {
                cache.rows.push(InlineDiffRow::default());
                index += 1;
            }
            rc_git::DiffLineKind::Removed => {
                let removed_start = index;
                while index < lines.len() && lines[index].kind == rc_git::DiffLineKind::Removed {
                    index += 1;
                }
                let removed_end = index;
                let added_start = index;
                while index < lines.len() && lines[index].kind == rc_git::DiffLineKind::Added {
                    index += 1;
                }
                let added_end = index;
                let removed = &lines[removed_start..removed_end];
                let added = &lines[added_start..added_end];
                for offset in 0..removed.len().max(added.len()) {
                    let row = match (removed.get(offset), added.get(offset)) {
                        (Some(old), Some(new)) => {
                            let diff = rc_git::inline_diff(&old.text, &new.text);
                            if !diff.old_ranges.is_empty() {
                                cache.unified[removed_start + offset] =
                                    Some(diff.old_ranges.clone());
                            }
                            if !diff.new_ranges.is_empty() {
                                cache.unified[added_start + offset] = Some(diff.new_ranges.clone());
                            }
                            InlineDiffRow {
                                old_ranges: diff.old_ranges,
                                new_ranges: diff.new_ranges,
                            }
                        }
                        _ => InlineDiffRow::default(),
                    };
                    cache.rows.push(row);
                }
            }
            rc_git::DiffLineKind::Added => {
                cache.rows.push(InlineDiffRow::default());
                index += 1;
            }
        }
    }
    cache
}

/// Cache key for bracket highlights on the active editor group.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BracketHighlightCacheKey {
    cursor: Point,
    anchor: Point,
    extras: Vec<(usize, usize)>,
    mode: u8,
}

#[derive(Debug, Clone, Default)]
struct BracketHighlightCache {
    key: Option<BracketHighlightCacheKey>,
    pairs: Vec<BracketPair>,
}

/// One visual editor row: either a real buffer line or a virtual removed line
/// from a Quick Diff hunk.
#[derive(Debug, Clone, PartialEq, Eq)]
enum EditorDisplayRow {
    BufferLine(usize),
    RemovedLine {
        hunk_index: usize,
        old_line: u32,
        anchor_line: usize,
        text: String,
    },
}

#[derive(Debug, Clone)]
struct VirtualRemovedRow {
    row_index: usize,
    hunk_index: usize,
    old_line: u32,
    anchor_line: usize,
    text: String,
}

/// Cached row-index mapping from the rendered editor back to buffer lines.
/// Only removed lines are stored; buffer rows are derived by subtracting the
/// number of virtual rows before them, so large unchanged files stay O(1) in
/// memory even when inline diff is enabled.
#[derive(Debug, Clone)]
struct InlineDiffLayout {
    revision: u64,
    line_count: usize,
    total_rows: usize,
    virtual_rows: Vec<VirtualRemovedRow>,
    /// Buffer line index (0-based) mapped to character ranges changed relative
    /// to the index; rendered as translucent inserted-text highlights.
    modified_ranges: BTreeMap<usize, Vec<std::ops::Range<usize>>>,
    /// Buffer line indices that exist only in the working tree; rendered with
    /// a full-line inserted background.
    added_lines: BTreeSet<usize>,
}

impl InlineDiffLayout {
    fn build(revision: u64, line_count: usize, hunks: &[rc_git::DiffHunk]) -> Self {
        let line_count = line_count.max(1);
        let mut grouped: BTreeMap<usize, Vec<(usize, u32, String)>> = BTreeMap::new();
        let mut modified_ranges: BTreeMap<usize, Vec<std::ops::Range<usize>>> = BTreeMap::new();
        let mut added_lines: BTreeSet<usize> = BTreeSet::new();
        for (hunk_index, hunk) in hunks.iter().enumerate() {
            collect_quick_diff_line_decorations(
                hunk,
                line_count,
                &mut modified_ranges,
                &mut added_lines,
            );
            let mut removed = Vec::new();
            let mut old_line = hunk.old_start;
            for line in &hunk.lines {
                match line.kind {
                    rc_git::DiffLineKind::Context => {
                        old_line = old_line.saturating_add(1);
                    }
                    rc_git::DiffLineKind::Removed => {
                        removed.push((hunk_index, old_line, line.text.clone()));
                        old_line = old_line.saturating_add(1);
                    }
                    rc_git::DiffLineKind::Added => {}
                }
            }
            if removed.is_empty() {
                continue;
            }
            let anchor = if hunk.new_lines > 0 {
                hunk.new_start.saturating_sub(1) as usize
            } else if hunk.new_start == 0 {
                0
            } else {
                hunk.new_start as usize
            }
            .min(line_count);
            grouped.entry(anchor).or_default().extend(removed);
        }

        let mut virtual_rows = Vec::new();
        let mut inserted = 0usize;
        for (anchor_line, removed) in grouped {
            for (hunk_index, old_line, text) in removed {
                virtual_rows.push(VirtualRemovedRow {
                    row_index: anchor_line.saturating_add(inserted),
                    hunk_index,
                    old_line,
                    anchor_line,
                    text,
                });
                inserted = inserted.saturating_add(1);
            }
        }
        Self {
            revision,
            line_count,
            total_rows: line_count.saturating_add(virtual_rows.len()),
            virtual_rows,
            modified_ranges,
            added_lines,
        }
    }

    fn row(&self, row_index: usize) -> Option<EditorDisplayRow> {
        if row_index >= self.total_rows {
            return None;
        }
        let virtuals_up_to = self
            .virtual_rows
            .partition_point(|row| row.row_index <= row_index);
        if let Some(removed) = virtuals_up_to
            .checked_sub(1)
            .and_then(|index| self.virtual_rows.get(index))
            .filter(|row| row.row_index == row_index)
        {
            return Some(EditorDisplayRow::RemovedLine {
                hunk_index: removed.hunk_index,
                old_line: removed.old_line,
                anchor_line: removed.anchor_line,
                text: removed.text.clone(),
            });
        }
        Some(EditorDisplayRow::BufferLine(
            row_index.saturating_sub(virtuals_up_to),
        ))
    }

    fn buffer_line_for_row(&self, row_index: usize) -> usize {
        let virtuals_up_to = self
            .virtual_rows
            .partition_point(|row| row.row_index <= row_index);
        row_index
            .saturating_sub(virtuals_up_to)
            .min(self.line_count.saturating_sub(1))
    }

    /// Underlying row interval covering buffer lines `[start_line, end_line)`,
    /// including virtual removed rows anchored to those hidden lines.
    fn underlying_range_for_buffer_lines(
        &self,
        start_line: usize,
        end_line: usize,
    ) -> std::ops::Range<usize> {
        let start = if start_line >= self.line_count {
            self.total_rows
        } else {
            start_line
                + self
                    .virtual_rows
                    .partition_point(|row| row.anchor_line < start_line)
        };
        let end = if end_line >= self.line_count {
            self.total_rows
        } else {
            end_line
                + self
                    .virtual_rows
                    .partition_point(|row| row.anchor_line < end_line)
        };
        start.min(self.total_rows)..end.max(start).min(self.total_rows)
    }

    fn visible_buffer_range(&self, rows: std::ops::Range<usize>) -> std::ops::Range<u32> {
        let end = rows.end.min(self.total_rows);
        if rows.start >= end {
            return 0..0;
        }
        let first = self.buffer_line_for_row(rows.start);
        let last = self.buffer_line_for_row(end - 1);
        first as u32..last.saturating_add(1) as u32
    }

    /// Character ranges on `line_index` changed relative to the index.
    fn modified_ranges(&self, line_index: usize) -> &[std::ops::Range<usize>] {
        self.modified_ranges
            .get(&line_index)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Whether `line_index` is a line that exists only in the working tree.
    fn is_added_line(&self, line_index: usize) -> bool {
        self.added_lines.contains(&line_index)
    }
}

/// Derive per-buffer-line Quick Diff decorations from one zero-context hunk.
///
/// Removed and following added runs are paired by offset (mirroring the
/// side-by-side diff view): aligned pairs produce character-level ranges on
/// the working-tree line, while surplus added lines are marked as fully added.
/// Lines outside the current document are ignored.
fn collect_quick_diff_line_decorations(
    hunk: &rc_git::DiffHunk,
    line_count: usize,
    modified_ranges: &mut BTreeMap<usize, Vec<std::ops::Range<usize>>>,
    added_lines: &mut BTreeSet<usize>,
) {
    let lines = &hunk.lines;
    let mut new_line = if hunk.new_lines == 0 {
        hunk.new_start.saturating_add(1)
    } else {
        hunk.new_start
    };
    let mut index = 0usize;
    while index < lines.len() {
        match lines[index].kind {
            rc_git::DiffLineKind::Context => {
                new_line = new_line.saturating_add(1);
                index += 1;
            }
            rc_git::DiffLineKind::Removed => {
                let removed_start = index;
                while index < lines.len() && lines[index].kind == rc_git::DiffLineKind::Removed {
                    index += 1;
                }
                let removed_end = index;
                let added_start = index;
                while index < lines.len() && lines[index].kind == rc_git::DiffLineKind::Added {
                    index += 1;
                }
                let removed = &lines[removed_start..removed_end];
                let added = &lines[added_start..index];
                for offset in 0..removed.len().max(added.len()) {
                    let line_index = new_line
                        .checked_sub(1)
                        .map(|line| line as usize)
                        .filter(|line| *line < line_count);
                    match (removed.get(offset), added.get(offset)) {
                        (Some(old), Some(new)) => {
                            if let Some(line_index) = line_index {
                                let diff = rc_git::inline_diff(&old.text, &new.text);
                                if !diff.new_ranges.is_empty() {
                                    modified_ranges.insert(line_index, diff.new_ranges);
                                }
                            }
                            new_line = new_line.saturating_add(1);
                        }
                        (None, Some(_)) => {
                            if let Some(line_index) = line_index {
                                added_lines.insert(line_index);
                            }
                            new_line = new_line.saturating_add(1);
                        }
                        _ => {}
                    }
                }
            }
            rc_git::DiffLineKind::Added => {
                if let Some(line_index) = new_line
                    .checked_sub(1)
                    .map(|line| line as usize)
                    .filter(|line| *line < line_count)
                {
                    added_lines.insert(line_index);
                }
                new_line = new_line.saturating_add(1);
                index += 1;
            }
        }
    }
}

/// File layers backing the live settings and keymap.
#[derive(Debug, Clone, Default)]
struct AppConfigPaths {
    settings: Vec<PathBuf>,
    keybindings: Vec<PathBuf>,
}

impl AppConfigPaths {
    fn for_workspace(root: &Path) -> Self {
        Self {
            settings: Settings::workspace_paths(root),
            keybindings: Keymap::workspace_paths(root),
        }
    }

    fn watch_paths(&self) -> impl Iterator<Item = &PathBuf> {
        self.settings.iter().chain(self.keybindings.iter())
    }
}

/// Anchored inline quick-diff peek for one changed hunk.
#[derive(Debug, Clone)]
pub(super) struct GitInlinePeekState {
    pub path: PathBuf,
    pub hunk_index: usize,
    pub hunk: rc_git::DiffHunk,
    pub anchor_x: f32,
    pub anchor_y: f32,
    pub error: Option<String>,
}

/// Background-loaded commit details opened from a Blame line.
#[derive(Debug, Clone)]
pub(super) struct GitCommitViewState {
    pub target_hash: String,
    pub short_hash: String,
    pub loading: bool,
    pub details: Option<GitCommitDetails>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ConflictDiffKind {
    Equal,
    Removed,
    Added,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ConflictDiffRow {
    pub left: Option<(usize, String)>,
    pub right: Option<(usize, String)>,
    pub kind: ConflictDiffKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MergeEditorChoice {
    Current,
    Incoming,
    Both,
    Base,
}

impl MergeEditorChoice {
    fn label(self) -> &'static str {
        match self {
            Self::Current => "采用当前",
            Self::Incoming => "采用传入",
            Self::Both => "保留双方",
            Self::Base => "采用基线",
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct MergeConflictView {
    pub current_label: String,
    pub incoming_label: String,
    pub current: String,
    pub base: Option<String>,
    pub incoming: String,
}

/// Dedicated editable three-pane merge editor for one conflicted document.
/// The result starts as the original marker text; choosing a side rebuilds it
/// from those pristine blocks, after which the user may edit it freely.
#[derive(Debug, Clone)]
pub(super) struct MergeEditorState {
    pub path: PathBuf,
    pub original_text: String,
    pub blocks: Vec<ConflictBlock>,
    pub conflicts: Vec<MergeConflictView>,
    pub choices: Vec<Option<MergeEditorChoice>>,
    pub selected: usize,
    pub result: String,
    pub result_edited: bool,
    pub focus_result: bool,
}

#[derive(Debug, Clone)]
pub(super) struct ConflictCompareView {
    pub path: PathBuf,
    pub index: usize,
    pub total: usize,
    pub current_label: String,
    pub incoming_label: String,
    pub rows: Vec<ConflictDiffRow>,
}

use rc_search::{list_files, SearchOptions};
use rc_syntax::{language_for_path, HighlightKind};
use rc_ui::{EditorView, Theme};
use rc_workspace::{
    load_task_inputs, load_tasks_with_registry, Chord, ConditionContext, FileOperations, Keymap,
    LanguageServerRegistry, ProblemMatcherRegistry, Settings, TaskDefinition, TaskGroup, TaskInput,
    TaskInputKind,
};

use crate::blame::GitBlameState;
use crate::brackets::{
    cursor_touches_bracket, find_enclosing_brackets, find_next_bracket, match_bracket_at,
    match_bracket_at_cursor, BracketPair,
};
use crate::debug::{DebugManager, DebugStopLocation};
use crate::document::DocumentState;

use crate::explorer::{ExplorerSelection, FileTree};
use crate::file_monitor::{file_stamp, ExternalFileChange, FileMonitor, FileStamp};
use crate::find::FindReplaceState;
use crate::folding::FoldRange;
use crate::line_ops::{plan_line_op, IndentConfig, LineOp, LineOpPlan, LineSelection};
use crate::lsp_client::{
    char_column_from_utf16, utf16_column, CodeActionItem, CompletionEditRange, Diagnostic,
    LspAction, LspDocumentSymbol, LspLocation, LspManager, LspPositionRange, LspTextEdit,
    SemanticToken, SemanticTokensLegend,
};
use crate::panels::{append_output_bounded, BottomPanelTab, TaskOutputState, OUTPUT_LIMIT_BYTES};
use crate::quick_diff::QuickDiffState;
use crate::tabs::{remap_path, TabManager};
use crate::terminals::{
    open_external_url_with_policy, terminal_cwd, terminal_external_uri_scheme, TerminalLinkPolicy,
    TerminalManager,
};
use crate::workspace::{discover_workspace_root, filter_files, relative_display};
use crate::workspace_search::WorkspaceSearchState;
use crate::workspace_symbols::{
    filtered_indices as filtered_workspace_symbol_indices, WorkspaceSymbolEntry,
    WorkspaceSymbolsState,
};

#[path = "shell.rs"]
mod shell;

/// 默认字号；可通过 settings.json 的 editor.fontSize 覆盖。
const DEFAULT_FONT_SIZE: f32 = 15.0;

/// 内置命令表（id 与 VSCode 命名保持一致，便于后续接入扩展命令）。
const COMMANDS: &[(&str, &str)] = &[
    ("workbench.action.save", "保存文件"),
    ("workbench.action.quickOpen", "快速打开文件"),
    ("workbench.action.globalSearch", "在工作区中搜索"),
    ("workbench.action.globalReplace", "在工作区中替换"),
    ("workbench.action.showExplorer", "显示资源管理器"),
    (
        "workbench.files.action.showActiveFileInExplorer",
        "在资源管理器中显示活动文件",
    ),
    ("workbench.action.showSourceControl", "显示源代码管理"),
    ("workbench.action.gotoSymbol", "转到文件中的符号"),
    ("workbench.action.showAllSymbols", "转到工作区中的符号"),
    ("workbench.action.gotoLine", "转到行/列…"),
    ("editor.action.formatDocument", "格式化文档"),
    ("editor.action.formatSelection", "格式化选区"),
    ("editor.action.format", "格式化选区或文档"),
    ("editor.action.goToReferences", "查找所有引用"),
    ("editor.action.rename", "重命名符号"),
    ("editor.action.quickFix", "快速修复 / 代码动作"),
    (
        "editor.action.triggerParameterHints",
        "触发参数提示 (Ctrl+Shift+Space)",
    ),
    (
        "workbench.action.importTheme",
        "导入 TextMate 主题（拖入 .tmTheme）",
    ),
    ("git.checkoutBranch", "Git: 切换分支…"),
    ("git.stash", "Git: 储藏更改…"),
    ("git.stashList", "Git: 管理储藏…"),
    ("git.stashPop", "Git: 弹出最新储藏"),
    ("git.fetch", "Git: 获取远程更新（Fetch）"),
    ("git.pull", "Git: 拉取（Fast-forward）"),
    ("git.push", "Git: 推送"),
    ("git.sync", "Git: 同步（拉取后推送）"),
    ("git.refresh", "刷新 Git 状态"),
    (
        "git.blame.toggleEditorDecoration",
        "Git: 切换 Git Blame 编辑器装饰",
    ),
    (
        "git.blame.toggleStatusBarItem",
        "Git: 切换 Git Blame 状态栏项",
    ),
    ("git.viewCommit", "Git: 查看当前行提交"),
    ("editor.action.dirtydiff.next", "显示下一个更改 (Alt+F3)"),
    (
        "editor.action.dirtydiff.previous",
        "显示上一个更改 (Shift+Alt+F3)",
    ),
    (
        "workbench.action.editor.nextChange",
        "转到下一个更改 (Alt+F5)",
    ),
    (
        "workbench.action.editor.previousChange",
        "转到上一个更改 (Shift+Alt+F5)",
    ),
    ("merge-conflict.accept.current", "合并冲突: 采用当前更改"),
    ("merge-conflict.accept.incoming", "合并冲突: 采用传入更改"),
    (
        "merge-conflict.accept.selection",
        "合并冲突: 采用光标所在侧",
    ),
    ("merge-conflict.accept.both", "合并冲突: 保留双方更改"),
    (
        "merge-conflict.accept.all-current",
        "合并冲突: 全部采用当前更改",
    ),
    (
        "merge-conflict.accept.all-incoming",
        "合并冲突: 全部采用传入更改",
    ),
    (
        "merge-conflict.accept.all-both",
        "合并冲突: 全部保留双方更改",
    ),
    ("merge-conflict.next", "合并冲突: 下一处冲突"),
    ("merge-conflict.previous", "合并冲突: 上一处冲突"),
    ("merge-conflict.compare", "合并冲突: 比较当前与传入更改"),
    ("merge-conflict.openMergeEditor", "合并冲突: 打开合并编辑器"),
    ("workbench.action.debug.start", "运行/继续调试 (F5)"),
    ("workbench.action.debug.pause", "暂停调试 (F6)"),
    ("workbench.action.debug.stop", "停止调试 (Shift+F5)"),
    ("workbench.action.debug.restart", "重启调试 (Ctrl+Shift+F5)"),
    ("workbench.action.debug.editBreakpoint", "编辑断点条件…"),
    ("workbench.action.debug.stepOver", "单步跳过 (F10)"),
    ("workbench.action.debug.stepInto", "单步进入 (F11)"),
    ("workbench.action.debug.stepOut", "单步跳出 (Shift+F11)"),
    ("workbench.action.debug.toggleBreakpoint", "切换断点 (F9)"),
    (
        "workbench.action.debug.configure",
        "打开调试配置 (launch.json)",
    ),
    ("workbench.action.debug.showConsole", "显示调试控制台"),
    (
        "workbench.action.debug.showRunAndDebug",
        "显示运行和调试视图 (Ctrl+Shift+D)",
    ),
    ("workbench.action.toggleExplorer", "显示/隐藏资源管理器"),
    ("workbench.action.splitEditor", "拆分编辑器 (Ctrl+\\)"),
    ("workbench.action.joinAllGroups", "合并所有编辑器组"),
    (
        "workbench.action.moveEditorToNextGroup",
        "移动当前标签到另一编辑器组",
    ),
    (
        "workbench.action.focusFirstEditorGroup",
        "聚焦第一个编辑器组 (Ctrl+1)",
    ),
    (
        "workbench.action.focusSecondEditorGroup",
        "聚焦第二个编辑器组 (Ctrl+2)",
    ),
    ("workbench.action.closeTab", "关闭标签页"),
    ("workbench.action.nextTab", "下一个标签页"),
    ("workbench.action.previousTab", "上一个标签页"),
    ("edit.undo", "撤销"),
    ("edit.redo", "重做"),
    ("edit.selectAll", "全选"),
    ("workbench.action.find", "查找"),
    ("workbench.action.replace", "替换"),
    ("cursorWordLeft", "向左按词移动 (Ctrl+Left)"),
    ("cursorWordLeftSelect", "向左按词扩展选区 (Ctrl+Shift+Left)"),
    ("cursorWordRight", "向右按词移动 (Ctrl+Right)"),
    (
        "cursorWordRightSelect",
        "向右按词扩展选区 (Ctrl+Shift+Right)",
    ),
    ("deleteWordLeft", "删除左侧词 (Ctrl+Backspace)"),
    ("deleteWordRight", "删除右侧词 (Ctrl+Delete)"),
    (
        "editor.action.insertCursorAbove",
        "在上方添加光标 (Ctrl+Alt+Up)",
    ),
    (
        "editor.action.insertCursorBelow",
        "在下方添加光标 (Ctrl+Alt+Down)",
    ),
    ("cursorColumnSelectUp", "向上扩展列选择 (Ctrl+Shift+Alt+Up)"),
    (
        "cursorColumnSelectDown",
        "向下扩展列选择 (Ctrl+Shift+Alt+Down)",
    ),
    (
        "cursorColumnSelectLeft",
        "向左扩展列选择 (Ctrl+Shift+Alt+Left)",
    ),
    (
        "cursorColumnSelectRight",
        "向右扩展列选择 (Ctrl+Shift+Alt+Right)",
    ),
    (
        "cursorColumnSelectPageUp",
        "向上翻页扩展列选择 (Ctrl+Shift+Alt+PageUp)",
    ),
    (
        "cursorColumnSelectPageDown",
        "向下翻页扩展列选择 (Ctrl+Shift+Alt+PageDown)",
    ),
    ("editor.action.toggleColumnSelection", "切换列选择模式"),
    ("editor.fold", "折叠当前区域 (Ctrl+Shift+[)"),
    ("editor.unfold", "展开当前区域 (Ctrl+Shift+])"),
    ("editor.toggleFold", "切换折叠 (Ctrl+K Ctrl+L)"),
    ("editor.foldRecursively", "递归折叠"),
    ("editor.unfoldRecursively", "递归展开"),
    ("editor.foldAll", "全部折叠 (Ctrl+K Ctrl+0)"),
    ("editor.unfoldAll", "全部展开 (Ctrl+K Ctrl+J)"),
    ("edit.toggleComment", "切换行注释"),
    (
        "editor.action.jumpToBracket",
        "转到匹配括号 (Ctrl+Shift+\\)",
    ),
    ("editor.action.selectToBracket", "选择到括号"),
    (
        "editor.action.removeBrackets",
        "移除匹配括号 (Ctrl+Alt+Backspace)",
    ),
    ("editor.action.indentLines", "增加行缩进"),
    ("editor.action.outdentLines", "减少行缩进"),
    ("editor.action.moveLinesUpAction", "向上移动行 (Alt+Up)"),
    ("editor.action.moveLinesDownAction", "向下移动行 (Alt+Down)"),
    (
        "editor.action.copyLinesUpAction",
        "向上复制行 (Shift+Alt+Up)",
    ),
    (
        "editor.action.copyLinesDownAction",
        "向下复制行 (Shift+Alt+Down)",
    ),
    ("view.toggleLineNumbers", "显示/隐藏行号"),
    ("editor.action.toggleMinimap", "切换缩略图 (Minimap)"),
    ("workbench.action.openSettings", "首选项: 打开设置"),
    (
        "workbench.action.openSettingsJson",
        "首选项: 打开用户设置 (JSON)",
    ),
    (
        "workbench.action.openGlobalKeybindings",
        "首选项: 打开键盘快捷方式 (JSON)",
    ),
    ("rustcode.reloadConfig", "重新加载设置与快捷键"),
    ("rustcode.lsp.hover", "LSP: 显示悬停信息"),
    ("rustcode.lsp.definition", "LSP: 转到定义"),
    ("rustcode.lsp.completion", "LSP: 触发补全"),
    ("workbench.action.terminal.focusFind", "终端: 查找"),
    ("workbench.action.terminal.copySelection", "终端: 复制选区"),
    ("workbench.action.quit", "退出"),
];

/// 命令面板的两种模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PaletteMode {
    Commands,
    Files,
    Symbols,
    Tasks,
    References,
    CodeActions,
    WorkspaceSymbols,
    GoToLine,
    Branches,
    Stashes,
}

/// 资源管理器文件操作输入框类型。
#[derive(Debug, Clone)]
pub(super) enum FilePromptKind {
    NewFile,
    NewFolder,
    Rename(PathBuf),
    Delete(Vec<PathBuf>),
}

#[derive(Debug, Clone)]
pub(super) struct FilePrompt {
    pub kind: FilePromptKind,
    pub input: String,
    pub focus: bool,
}

/// F2 rename input anchored to a symbol position.
/// User decision for closing a dirty editor tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CloseTabDecision {
    Save,
    Discard,
    Cancel,
}

#[derive(Debug)]
struct PendingDebugStart {
    config: rc_dap::LaunchConfiguration,
    task_label: String,
    restarting: bool,
}

#[derive(Debug)]
enum TaskProblemUpdate {
    Diagnostic(TaskDiagnostic),
    Cleanup(TaskProblemCleanup),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TaskClosePrompt {
    pub labels: Vec<String>,
}

#[derive(Debug)]
pub(super) struct RunningTaskPlan {
    pub target: String,
    pub stages: VecDeque<Vec<TaskDefinition>>,
    pub current_labels: Vec<String>,
    pub owned_labels: HashSet<String>,
}

#[derive(Debug, Clone)]
pub(super) struct GitStashPrompt {
    pub message: String,
    pub include_untracked: bool,
    pub focus: bool,
}

#[derive(Debug, Clone)]
pub(super) struct SnippetSession {
    pub path: PathBuf,
    pub stops: Vec<SnippetStop>,
    pub current: usize,
}

#[derive(Debug, Clone)]
pub(super) struct TaskInputPrompt {
    pub target: String,
    pub stages: Vec<Vec<TaskDefinition>>,
    pub current: TaskInput,
    pub remaining: VecDeque<TaskInput>,
    pub answers: BTreeMap<String, String>,
    pub secrets: Vec<String>,
    pub value: String,
    pub selected: usize,
    pub total: usize,
    pub focus: bool,
    pub error: Option<String>,
}

impl TaskInputPrompt {
    fn new(
        target: String,
        stages: Vec<Vec<TaskDefinition>>,
        inputs: Vec<TaskInput>,
    ) -> Option<Self> {
        let total = inputs.len();
        let mut remaining = VecDeque::from(inputs);
        let current = remaining.pop_front()?;
        let mut prompt = Self {
            target,
            stages,
            current,
            remaining,
            answers: BTreeMap::new(),
            secrets: Vec::new(),
            value: String::new(),
            selected: 0,
            total,
            focus: true,
            error: None,
        };
        let current = prompt.current.clone();
        prompt.set_current(current);
        Some(prompt)
    }

    fn set_current(&mut self, input: TaskInput) {
        self.value = input.default.clone().unwrap_or_default();
        self.selected = match &input.kind {
            TaskInputKind::PickString { options } => options
                .iter()
                .position(|option| {
                    input.default.as_deref() == Some(option.value.as_str())
                        || input.default.as_deref() == Some(option.label.as_str())
                })
                .unwrap_or(0),
            TaskInputKind::PromptString { .. } | TaskInputKind::Command { .. } => 0,
        };
        self.current = input;
        self.focus = true;
        self.error = None;
    }
}

#[derive(Debug, Clone)]
enum PendingGitOperation {
    Remote(rc_git::GitRemoteAction),
    Stash(rc_git::GitStashAction),
}

#[derive(Debug, Clone)]
pub(super) struct ExternalChangePrompt {
    pub path: PathBuf,
    /// `None` means the file was removed from disk.
    pub observed_stamp: Option<FileStamp>,
}

/// Confirmation shown when a terminal URI uses a scheme not yet listed in
/// terminal.integrated.allowedLinkSchemes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TerminalSchemePrompt {
    pub scheme: String,
    pub uri: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ExternalChangeDecision {
    ReloadFromDisk,
    OverwriteDisk,
    Dismiss,
}

/// Side-by-side read-only comparison of the unsaved editor buffer (left) and
/// the conflicting on-disk revision (right). The original prompt is retained
/// so closing the comparison restores the decision dialog.
#[derive(Debug, Clone)]
pub(super) struct ExternalCompareView {
    pub prompt: ExternalChangePrompt,
    pub rows: Vec<ConflictDiffRow>,
}

#[derive(Debug, Clone)]
pub(super) struct RenamePrompt {
    pub path: PathBuf,
    pub line: u32,
    pub utf16_column: u32,
    pub old_name: String,
    pub new_name: String,
    pub focus: bool,
}

/// 左侧主侧边栏当前视图。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SidebarView {
    Explorer,
    Search,
    SourceControl,
    Debug,
}

/// Physical side of a split editor group. The active pane's state lives in
/// `EditorApp::{document, tabs}` while the inactive pane's state lives in
/// `inactive_document`/`inactive_tabs`; swapping these roles preserves each
/// document on the side where the user is working.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum EditorGroupSide {
    Left,
    Right,
}

impl EditorGroupSide {
    pub(super) fn other(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }
}

/// 编辑器控件 id（用于焦点与 IME 归属）。
#[allow(deprecated)] // Id::new 仍是稳定来源；egui 0.38 的替代 API 尚在变动
fn editor_id() -> egui::Id {
    egui::Id::new("rustcode-editor")
}

#[allow(deprecated)]
fn terminal_id() -> egui::Id {
    egui::Id::new("rustcode-terminal-surface")
}

/// 编辑器应用状态。
pub struct EditorApp {
    document: DocumentState,
    tabs: TabManager,
    pub(super) inactive_document: Option<DocumentState>,
    pub(super) inactive_tabs: Option<TabManager>,
    pub(super) active_editor_group: EditorGroupSide,
    pub(super) editor_split_ratio: f32,
    pub(super) inactive_scroll_offset: f32,
    pub(super) pending_inactive_scroll: Option<f32>,
    /// Optional JSON session file for restoring/persisting the workspace layout.
    workspace_state_path: Option<PathBuf>,
    /// Last observed layout fingerprint while session persistence is enabled.
    layout_fingerprint: Option<u64>,
    /// Debounced session-layout write deadline.
    pub(super) layout_save_due: Option<Instant>,
    #[cfg(test)]
    pub(super) last_editor_pane_rects: Option<(egui::Rect, egui::Rect)>,
    #[cfg(test)]
    pub(super) last_editor_content_rect: Option<egui::Rect>,
    workspace_root: PathBuf,
    workspace_files: Vec<PathBuf>,
    explorer: FileTree,
    explorer_open: bool,
    pub(super) sidebar_view: SidebarView,
    pub(super) workspace_search: WorkspaceSearchState,
    pub(super) git: GitState,
    pub(super) git_blame: GitBlameState,
    pub(super) quick_diff: QuickDiffState,
    inline_diff_layout: Option<InlineDiffLayout>,
    fold_display_layout: Option<FoldDisplayLayout>,
    fold_display_key: Option<FoldDisplayCacheKey>,
    bracket_cache: BracketHighlightCache,
    pub(super) minimap: MinimapState,
    pub(super) debug: DebugManager,
    pending_debug_start: Option<PendingDebugStart>,
    pending_git_action: Option<PendingGitOperation>,
    pub(super) git_diff: Option<GitDiffView>,
    pub(super) git_inline_peek: Option<GitInlinePeekState>,
    pub(super) git_commit_view: Option<GitCommitViewState>,
    git_commit_request:
        Option<std::sync::mpsc::Receiver<(String, Result<GitCommitDetails, String>)>>,
    pub(super) conflict_compare: Option<ConflictCompareView>,
    pub(super) merge_editor: Option<MergeEditorState>,
    pub(super) git_stash_prompt: Option<GitStashPrompt>,
    pub(super) palette_stashes: Vec<rc_git::GitStashEntry>,
    pub(super) explorer_selection: ExplorerSelection,
    /// The Explorer has logical keyboard focus after a row click or explicit
    /// show command; the egui text focus remains on the editor so global
    /// shortcuts continue to work while arrow/Delete/F2 are intercepted.
    pub(super) explorer_keyboard_active: bool,
    explorer_tree_rect: Option<egui::Rect>,
    pub(super) pending_explorer_reveal: Option<PathBuf>,
    /// Paths currently being dragged from the Explorer tree.
    pub(super) explorer_drag_paths: Option<Vec<PathBuf>>,
    /// Directory row currently hovered by an active Explorer drag.
    pub(super) explorer_drop_target: Option<PathBuf>,
    #[cfg(test)]
    pub(super) last_explorer_entry_rects: Vec<(PathBuf, egui::Rect)>,
    #[cfg(test)]
    pub(super) last_explorer_root_rect: Option<egui::Rect>,
    pub(super) file_prompt: Option<FilePrompt>,
    pub(super) rename_prompt: Option<RenamePrompt>,
    pub(super) close_tab_prompt: Option<usize>,
    pub(super) external_change_prompt: Option<ExternalChangePrompt>,
    pub(super) external_compare: Option<ExternalCompareView>,
    deferred_external_changes: Vec<ExternalFileChange>,
    pub(super) file_monitor: FileMonitor,
    pub(super) terminals: TerminalManager,
    pub(super) terminal_link_policy: TerminalLinkPolicy,
    pub(super) terminal_scheme_prompt: Option<TerminalSchemePrompt>,
    pub(super) bottom_panel: Option<BottomPanelTab>,
    pub(super) task_outputs: BTreeMap<String, TaskOutputState>,
    pub(super) running_tasks: Vec<TaskRun>,
    pub(super) active_output_channel: Option<String>,
    pub(super) task_problems: BTreeMap<String, Vec<TaskDiagnostic>>,
    pub(super) task_plan: Option<RunningTaskPlan>,
    pub(super) task_input_prompt: Option<TaskInputPrompt>,
    pub(super) task_close_prompt: Option<TaskClosePrompt>,
    allow_close: bool,
    task_input_values: BTreeMap<String, String>,
    task_secret_values: Vec<String>,
    pub(super) workspace_tasks: Vec<TaskDefinition>,
    problem_matcher_registry: ProblemMatcherRegistry,
    next_task_id: u64,
    palette_task_scope: Option<TaskGroup>,
    pub(super) terminal_keyboard_active: bool,
    pub(super) terminal_focus: bool,
    pub(super) commit_message: String,
    pub(super) palette_symbols: Vec<rc_syntax::DocumentSymbol>,
    pub(super) palette_locations: Vec<LspLocation>,
    pub(super) palette_code_actions: Vec<CodeActionItem>,
    pub(super) palette_branches: Vec<rc_git::Branch>,
    pub(super) workspace_symbols: WorkspaceSymbolsState,
    pub(super) outline_symbols: Vec<rc_syntax::DocumentSymbol>,
    pub(super) outline_collapsed: HashSet<usize>,
    pub(super) outline_open: bool,
    palette_mode: PaletteMode,
    /// 鼠标点击产生的待应用光标位置。
    pending_cursor: Option<Point>,
    /// Active keyboard/mouse column selection, if any.
    column_selection: Option<ColumnSelectionBand>,
    /// Anchor `(buffer line, visible column)` captured on Alt/Shift+Alt press.
    column_drag_origin: Option<(u32, u32)>,
    /// Character-offset anchor captured on ordinary mouse-drag selection.
    selection_drag_origin: Option<usize>,
    /// Metadata for the last text copied/cut from this editor.
    clipboard_metadata: Option<EditorClipboardMetadata>,
    /// 输入法组合中的预编辑文本。
    preedit: String,
    /// 光标行最后一次渲染的矩形（用于 IME 候选窗定位）。
    last_cursor_rect: Option<egui::Rect>,
    status: String,
    /// 是否显示命令面板。
    palette_open: bool,
    /// Interactive Settings window state (search query and transient error).
    pub(super) settings_ui: Option<SettingsUiState>,
    /// 命令面板的过滤关键字。
    palette_query: String,
    /// 命令面板当前选中项。
    palette_selected: usize,
    /// 是否显示行号。
    show_line_numbers: bool,
    settings: Settings,
    keymap: Keymap,
    /// First chord(s) of an in-progress multi-chord keybinding (`ctrl+k` ...).
    pending_chord: Vec<Chord>,
    /// Currently active language server and its document language ID.
    lsp: LspManager,
    lsp_registry: LanguageServerRegistry,
    /// `(user, workspace)` files backing `lsp_registry`; watched for hot reload.
    lsp_config_paths: (PathBuf, PathBuf),
    /// Watches both `lsp.json` layers and wakes the UI on disk changes.
    pub(super) lsp_config_monitor: FileMonitor,
    /// Settings/keybindings layers backing the live configuration.
    config_paths: AppConfigPaths,
    /// Watches settings and keybindings files and wakes the UI on changes.
    pub(super) config_monitor: FileMonitor,
    /// Managers for other languages stay initialized while their tab is inactive.
    lsp_inactive: BTreeMap<String, LspManager>,
    lsp_active_key: Option<String>,
    lsp_language_id: Option<String>,
    /// 当前补全插入的交互式代码片段（Tab/Shift+Tab 导航）。
    pub(super) snippet_session: Option<SnippetSession>,
    /// Path whose format-on-save request is currently in flight.
    format_on_save_pending: Option<PathBuf>,
    /// 最近一次本地编辑对应的 LSP 同步截止时间（防抖）。
    pub(super) lsp_sync_due: Option<Instant>,
    /// 参数提示在同步完成后触发的截止时间与触发字符。
    signature_help_due: Option<Instant>,
    signature_help_trigger: Option<String>,
    signature_help_trigger_kind: u32,
    signature_help_is_retrigger: bool,
    /// 最近一次编辑后的 Outline 重建截止时间（防抖，避免每键全量扫描）。
    pub(super) outline_refresh_due: Option<Instant>,
    /// Debounced recomputation deadline for indentation fold candidates.
    pub(super) fold_refresh_due: Option<Instant>,
    /// 当前文档版本号；后台 Outline 结果只有与它一致才会被采用。
    outline_generation: u64,
    outline_applied_generation: u64,
    /// Last `LspManager` document-symbol generation applied to the Outline.
    lsp_outline_generation: u64,
    /// Last `LspManager` folding-range generation applied to `FoldingState`.
    lsp_folding_generation: u64,
    /// 正在后台运行的 Outline 扫描结果通道。
    outline_worker: Option<std::sync::mpsc::Receiver<(u64, Vec<rc_syntax::DocumentSymbol>)>>,
    /// Benchmark-only switch forcing a full syntax parse for A/B latency runs.
    pub(super) benchmark_full_syntax_reparse: bool,
    /// 查找/替换面板状态。
    find: FindReplaceState,
    /// 打开查找面板后只请求一次输入框焦点。
    focus_find_query: bool,
    /// 光标移动后需要滚动到可见区域。
    ensure_cursor_visible: bool,
    /// 上一帧是否有浮层打开，用于在浮层关闭后恢复编辑器焦点。
    pub(super) overlay_was_open: bool,
    /// 编辑器 ScrollArea 最近一帧的纵向滚动偏移（像素），用于测试与性能观测。
    pub(super) editor_scroll_offset: f32,
    /// 下一帧应用到编辑器 ScrollArea 的纵向偏移（缩略图点击/拖动）。
    pub(super) pending_editor_scroll: Option<f32>,
    /// 最近一帧 `show_rows` 的可见行半开范围，用于大文件语义 token 视口请求。
    pub(super) visible_lines: std::ops::Range<u32>,
    /// 工作区与用户目录中的 WASM 扩展宿主。
    extensions: ExtensionHost,
    /// 启动/重载时加载失败的扩展说明。
    extension_load_failures: Vec<String>,
    /// 当前正在拖拽重排的标签索引。
    pub(super) tab_drag: Option<usize>,
    /// Owning physical group for `tab_drag` (used for cross-group drops).
    pub(super) tab_drag_group: EditorGroupSide,
    #[cfg(test)]
    pub(super) last_tab_pane_rects: Option<(egui::Rect, egui::Rect)>,
}

fn clean_path_for_clipboard(path: &Path) -> String {
    let raw = path.to_string_lossy();
    raw.strip_prefix("\\\\?\\").unwrap_or(&raw).to_string()
}

impl EditorApp {
    /// 打开文件（不存在时创建空缓冲）。
    pub fn new(path: PathBuf) -> Self {
        let path = absolutize(path);
        let workspace_root = discover_workspace_root(&path);
        let lsp_registry;
        let lsp_config_error = match LanguageServerRegistry::load_for_workspace(&workspace_root) {
            Ok(registry) => {
                lsp_registry = registry;
                None
            }
            Err(error) => {
                lsp_registry = LanguageServerRegistry::default();
                Some(error.to_string())
            }
        };
        Self::new_loaded(path, workspace_root, lsp_registry, lsp_config_error)
    }

    #[cfg(test)]
    fn new_with_lsp_registry(path: PathBuf, lsp_registry: LanguageServerRegistry) -> Self {
        let path = absolutize(path);
        let workspace_root = discover_workspace_root(&path);
        Self::new_loaded(path, workspace_root, lsp_registry, None)
    }

    /// Test-only constructor that loads and watches explicit config paths so
    /// hot-reload tests never touch the real user profile.
    #[cfg(test)]
    fn new_with_lsp_config(path: PathBuf, user_config: PathBuf, workspace_config: PathBuf) -> Self {
        let registry =
            LanguageServerRegistry::load_with_workspace_gate(&user_config, &workspace_config)
                .unwrap_or_default();
        let mut app = Self::new_with_lsp_registry(path, registry);
        app.lsp_config_paths = (user_config.clone(), workspace_config.clone());
        app.lsp_config_monitor = FileMonitor::new();
        for config_path in [&user_config, &workspace_config] {
            app.lsp_config_monitor
                .watch(config_path, file_stamp(config_path));
        }
        app
    }

    /// Test-only constructor with explicit settings/keybinding layers so hot
    /// reload tests never depend on the machine profile.
    #[cfg(test)]
    fn new_with_config_paths(
        path: PathBuf,
        settings_paths: Vec<PathBuf>,
        keybinding_paths: Vec<PathBuf>,
    ) -> Self {
        let mut app = Self::new_with_lsp_registry(path, LanguageServerRegistry::default());
        if let Ok(settings) = Settings::load_strict(&settings_paths) {
            app.apply_loaded_settings(settings);
        }
        if let Ok(keymap) = Keymap::load_from_paths(&keybinding_paths) {
            app.keymap = keymap;
        }
        app.config_paths = AppConfigPaths {
            settings: settings_paths,
            keybindings: keybinding_paths,
        };
        app.config_monitor = FileMonitor::new();
        for config_path in app.config_paths.watch_paths() {
            app.config_monitor
                .watch(config_path, file_stamp(config_path));
        }
        app
    }

    fn new_loaded(
        path: PathBuf,
        workspace_root: PathBuf,
        lsp_registry: LanguageServerRegistry,
        lsp_config_error: Option<String>,
    ) -> Self {
        let (document, status) = DocumentState::open(path);
        let workspace_files =
            list_files(&workspace_root, &SearchOptions::default()).unwrap_or_default();
        let explorer = FileTree::new(workspace_root.clone());
        let mut git = GitState::default();
        git.set_workspace(workspace_root.clone());
        let lsp_selection = resolve_lsp_selection(&workspace_root, &document.path, &lsp_registry);
        let lsp = lsp_selection
            .as_ref()
            .map(|selection| start_lsp_manager(&workspace_root, &document.path, selection))
            .unwrap_or_else(|| LspManager::disabled("当前文档没有已配置的语言服务器"));
        let lsp_active_key = lsp_selection
            .as_ref()
            .map(|selection| selection.cache_key.clone());
        let lsp_language_id = language_for_path(&document.path).map(str::to_string);
        let settings = Settings::load_for_workspace(&workspace_root);
        let git_blame =
            GitBlameState::new(workspace_root.clone(), document.path.clone(), &settings);
        let quick_diff =
            QuickDiffState::new(workspace_root.clone(), document.path.clone(), &settings);
        let (extensions, mut extension_load_failures) = load_workspace_extensions(&workspace_root);
        let (problem_matcher_registry, matcher_failures) =
            load_workspace_problem_matchers(&extensions);
        extension_load_failures.extend(matcher_failures);
        let status = if extension_load_failures.is_empty() && lsp_config_error.is_none() {
            status
        } else {
            let mut warnings = Vec::new();
            if let Some(error) = lsp_config_error {
                warnings.push(format!("语言服务器配置错误: {error}"));
            }
            if !extension_load_failures.is_empty() {
                warnings.push(format!(
                    "{} 个扩展或问题匹配器贡献加载失败",
                    extension_load_failures.len()
                ));
            }
            format!("{status} · {}", warnings.join(" · "))
        };
        let keymap = Keymap::load_for_workspace(&workspace_root);
        let show_line_numbers = settings.editor.line_numbers.unwrap_or(true);
        let workspace_tasks = load_tasks_with_registry(&workspace_root, &problem_matcher_registry)
            .unwrap_or_default();
        let debug = DebugManager::new(workspace_root.clone());
        let file_monitor = FileMonitor::new();
        file_monitor.watch(&document.path, document.disk_stamp);
        let lsp_config_paths = LanguageServerRegistry::default_paths(&workspace_root);
        let lsp_config_monitor = FileMonitor::new();
        for config_path in [&lsp_config_paths.0, &lsp_config_paths.1] {
            lsp_config_monitor.watch(config_path, file_stamp(config_path));
        }
        let config_paths = AppConfigPaths::for_workspace(&workspace_root);
        let config_monitor = FileMonitor::new();
        for config_path in config_paths.watch_paths() {
            config_monitor.watch(config_path, file_stamp(config_path));
        }
        let outline_language = language_for_path(&document.path).unwrap_or("plain");
        let outline_symbols =
            rc_syntax::document_symbols(&document.buffer.to_string(), outline_language);

        let mut app = Self {
            tabs: TabManager::new(document.path.clone()),
            document,
            inactive_document: None,
            inactive_tabs: None,
            active_editor_group: EditorGroupSide::Left,
            editor_split_ratio: 0.5,
            inactive_scroll_offset: 0.0,
            pending_inactive_scroll: None,
            workspace_state_path: None,
            layout_fingerprint: None,
            layout_save_due: None,
            #[cfg(test)]
            last_editor_pane_rects: None,
            #[cfg(test)]
            last_editor_content_rect: None,
            workspace_root: workspace_root.clone(),
            workspace_files,
            explorer,
            explorer_open: true,
            sidebar_view: SidebarView::Explorer,
            workspace_search: WorkspaceSearchState::default(),
            git,
            git_blame,
            quick_diff,
            inline_diff_layout: None,
            fold_display_layout: None,
            fold_display_key: None,
            bracket_cache: BracketHighlightCache::default(),
            minimap: MinimapState::new(),
            debug,
            pending_debug_start: None,
            pending_git_action: None,
            git_diff: None,
            git_inline_peek: None,
            git_commit_view: None,
            git_commit_request: None,
            conflict_compare: None,
            merge_editor: None,
            git_stash_prompt: None,
            palette_stashes: Vec::new(),
            explorer_selection: ExplorerSelection::default(),
            explorer_keyboard_active: false,
            explorer_tree_rect: None,
            pending_explorer_reveal: None,
            explorer_drag_paths: None,
            explorer_drop_target: None,
            #[cfg(test)]
            last_explorer_entry_rects: Vec::new(),
            #[cfg(test)]
            last_explorer_root_rect: None,
            file_prompt: None,
            rename_prompt: None,
            close_tab_prompt: None,
            external_change_prompt: None,
            external_compare: None,
            deferred_external_changes: Vec::new(),
            file_monitor,
            terminals: TerminalManager::new(),
            terminal_link_policy: TerminalLinkPolicy::from_settings(&settings.extra),
            terminal_scheme_prompt: None,
            bottom_panel: None,
            task_outputs: BTreeMap::new(),
            running_tasks: Vec::new(),
            active_output_channel: None,
            task_problems: BTreeMap::new(),
            task_plan: None,
            task_input_prompt: None,
            task_close_prompt: None,
            allow_close: false,
            task_input_values: BTreeMap::new(),
            task_secret_values: Vec::new(),
            workspace_tasks,
            problem_matcher_registry,
            next_task_id: 1,
            palette_task_scope: None,
            terminal_keyboard_active: false,
            terminal_focus: false,
            commit_message: String::new(),
            palette_symbols: Vec::new(),
            palette_locations: Vec::new(),
            palette_code_actions: Vec::new(),
            palette_branches: Vec::new(),
            workspace_symbols: WorkspaceSymbolsState::default(),
            outline_symbols,
            outline_collapsed: HashSet::new(),
            outline_open: true,
            palette_mode: PaletteMode::Commands,
            settings,
            keymap,
            pending_chord: Vec::new(),
            lsp,
            lsp_registry,
            lsp_config_paths,
            lsp_config_monitor,
            config_paths,
            config_monitor,
            lsp_inactive: BTreeMap::new(),
            lsp_active_key,
            lsp_language_id,
            snippet_session: None,
            format_on_save_pending: None,
            lsp_sync_due: None,
            signature_help_due: None,
            signature_help_trigger: None,
            signature_help_trigger_kind: 1,
            signature_help_is_retrigger: false,
            outline_refresh_due: None,
            fold_refresh_due: None,
            outline_generation: 0,
            outline_applied_generation: 0,
            lsp_outline_generation: 0,
            lsp_folding_generation: 0,
            outline_worker: None,
            benchmark_full_syntax_reparse: false,
            status,
            pending_cursor: None,
            column_selection: None,
            column_drag_origin: None,
            selection_drag_origin: None,
            clipboard_metadata: None,
            preedit: String::new(),
            last_cursor_rect: None,
            palette_open: false,
            settings_ui: None,
            palette_query: String::new(),
            palette_selected: 0,
            show_line_numbers,
            find: FindReplaceState::default(),
            focus_find_query: false,
            ensure_cursor_visible: false,
            overlay_was_open: false,
            editor_scroll_offset: 0.0,
            pending_editor_scroll: None,
            visible_lines: 0..0,
            extensions,
            extension_load_failures,
            tab_drag: None,
            tab_drag_group: EditorGroupSide::Left,
            #[cfg(test)]
            last_tab_pane_rects: None,
        };
        app.rebuild_folding_now();
        app
    }

    /// 当前路径。
    pub fn path(&self) -> &Path {
        &self.document.path
    }

    /// 是否有未保存修改。
    pub fn is_dirty(&self) -> bool {
        self.document.dirty
    }

    fn font_size(&self) -> f32 {
        self.settings
            .editor
            .font_size
            .unwrap_or(DEFAULT_FONT_SIZE)
            .clamp(8.0, 48.0)
    }

    fn line_height(&self) -> f32 {
        let font = self.font_size();
        (font * self.settings.editor.line_height.unwrap_or(1.5))
            .round()
            .max(font + 4.0)
    }

    fn gutter_width(&self) -> f32 {
        (self.font_size() * 3.8).max(48.0) + 14.0
    }

    fn tab_size(&self) -> u32 {
        self.settings.editor.tab_size.unwrap_or(4).clamp(1, 16)
    }

    fn tab_stop(&self) -> String {
        if self.settings.editor.insert_spaces.unwrap_or(true) {
            " ".repeat(self.settings.editor.tab_size.unwrap_or(4).clamp(1, 16) as usize)
        } else {
            "\t".into()
        }
    }

    /// 文本区左侧偏移（行号栏隐藏时为 0）。
    fn text_x_offset(&self) -> f32 {
        if self.show_line_numbers {
            self.gutter_width()
        } else {
            8.0
        }
    }

    /// 是否存在选区。
    fn has_selection(&self) -> bool {
        self.document.anchor != self.document.cursor
    }

    /// 选区的字符区间（无选区时返回 `None`）。
    fn selection_offsets(&self) -> Option<(usize, usize)> {
        if !self.has_selection() {
            return None;
        }
        let a = self.document.buffer.point_to_char(self.document.anchor);
        let b = self.document.buffer.point_to_char(self.document.cursor);
        Some((a.min(b), a.max(b)))
    }

    fn all_selection_offsets(&self) -> Vec<(usize, usize)> {
        let mut ranges = self.document.extra_selections.clone();
        if let Some(range) = self.selection_offsets() {
            ranges.push(range);
        } else {
            let offset = self.document.buffer.point_to_char(self.document.cursor);
            ranges.push((offset, offset));
        }
        let normalized = normalize_selections(
            &ranges
                .iter()
                .map(|&(start, end)| SelectionRange::new(start, end))
                .collect::<Vec<_>>(),
            self.document.buffer.len_chars(),
        );
        normalized
            .into_iter()
            .map(|range| (range.start, range.end))
            .collect()
    }

    fn all_selection_ranges(&self) -> Vec<SelectionRange> {
        self.all_selection_offsets()
            .into_iter()
            .map(|(start, end)| SelectionRange::new(start, end))
            .collect()
    }

    fn has_extra_cursors(&self) -> bool {
        !self.document.extra_selections.is_empty()
    }

    /// 应用批量编辑后的光标偏移；最后一个作为主光标。
    fn apply_multi_cursors(&mut self, cursors: &[usize]) {
        let carets: Vec<_> = cursors
            .iter()
            .map(|&offset| SelectionRange::caret(offset))
            .collect();
        let mut normalized = normalize_selections(&carets, self.document.buffer.len_chars());
        let Some(last) = normalized.pop() else {
            return;
        };
        self.document.extra_selections = normalized
            .into_iter()
            .map(|range| (range.start, range.end))
            .collect();
        let point = self.document.buffer.char_to_point(last.start);
        self.document.cursor = point;
        self.document.anchor = point;
        self.document.view.set_cursor(point);
        self.ensure_cursor_visible = true;
    }

    /// 每一行与所有选区相交的列区间，用于绘制多个选区背景。
    fn all_selection_columns_for_line(&self, line: usize) -> Vec<(usize, usize)> {
        let line_len = self.document.buffer.line_text(line).chars().count();
        let mut columns = Vec::new();
        for (start, end) in self.all_selection_offsets() {
            if start >= end {
                continue;
            }
            let start_point = self.document.buffer.char_to_point(start);
            let end_point = self.document.buffer.char_to_point(end);
            if end_point.line < line as u32 || start_point.line > line as u32 {
                continue;
            }
            let start_col = if start_point.line == line as u32 {
                start_point.column as usize
            } else {
                0
            };
            let end_col = if end_point.line == line as u32 {
                (end_point.column as usize).min(line_len)
            } else {
                line_len
            };
            if end_col > start_col {
                columns.push((start_col.min(line_len), end_col));
            }
        }
        columns
    }

    /// Character columns of secondary cursors/active selection ends on `line`.
    /// Extra selection direction is not stored separately; column selections
    /// inherit their active side from the primary band, while other multi-cursor
    /// selections activate at their normalized end.
    fn extra_caret_columns_for_line(&self, line: usize) -> Vec<u32> {
        let reverse = self
            .column_selection
            .is_some_and(|band| band.active_visible_column < band.anchor_visible_column);
        let mut columns: Vec<u32> = self
            .document
            .extra_selections
            .iter()
            .filter_map(|&(start, end)| {
                let active = if reverse && start < end { start } else { end };
                let point = self.document.buffer.char_to_point(active);
                (point.line as usize == line).then_some(point.column)
            })
            .collect();
        columns.sort_unstable();
        columns.dedup();
        columns
    }

    fn bracket_match_mode(&self) -> u8 {
        match self.settings.extra.get("editor.matchBrackets") {
            Some(serde_json::Value::Bool(false)) => 2,
            Some(serde_json::Value::String(mode)) if mode.eq_ignore_ascii_case("never") => 2,
            Some(serde_json::Value::String(mode)) if mode.eq_ignore_ascii_case("near") => 1,
            _ => 0,
        }
    }

    fn match_bracket_near_cursor(&self, offset: usize) -> Option<BracketPair> {
        let view = &self.document.view;
        match_bracket_at_cursor(&self.document.buffer, offset, &|point| {
            bracket_position_ignored(view, point)
        })
    }

    fn match_bracket_at_offset(&self, offset: usize) -> Option<BracketPair> {
        let view = &self.document.view;
        match_bracket_at(&self.document.buffer, offset, &|point| {
            bracket_position_ignored(view, point)
        })
    }

    fn find_enclosing_bracket_pair(&self, offset: usize) -> Option<BracketPair> {
        let view = &self.document.view;
        find_enclosing_brackets(&self.document.buffer, offset, &|point| {
            bracket_position_ignored(view, point)
        })
    }

    fn find_next_bracket_offset(&self, offset: usize) -> Option<usize> {
        let view = &self.document.view;
        find_next_bracket(&self.document.buffer, offset, &|point| {
            bracket_position_ignored(view, point)
        })
    }

    /// Return columns of matched bracket characters on one rendered line.
    /// Matching is cached by cursor/selection/settings and invalidated on edits.
    fn bracket_columns_for_line(&mut self, line: usize) -> Vec<usize> {
        let mode = self.bracket_match_mode();
        let cache_hit = self.bracket_cache.key.as_ref().is_some_and(|key| {
            key.cursor == self.document.cursor
                && key.anchor == self.document.anchor
                && key.extras == self.document.extra_selections
                && key.mode == mode
        });
        if !cache_hit {
            let selections = self.all_selection_offsets();
            let mut pairs = Vec::new();
            if mode != 2 {
                for &(start, _) in selections
                    .iter()
                    .filter(|(start, end)| start == end)
                    .take(100)
                {
                    let direct = self.match_bracket_near_cursor(start);
                    let pair = if mode == 0 {
                        direct.or_else(|| self.find_enclosing_bracket_pair(start))
                    } else {
                        direct
                    };
                    if let Some(pair) = pair {
                        pairs.push(pair);
                    }
                }
            }
            pairs.sort();
            pairs.dedup();
            self.bracket_cache = BracketHighlightCache {
                key: Some(BracketHighlightCacheKey {
                    cursor: self.document.cursor,
                    anchor: self.document.anchor,
                    extras: self.document.extra_selections.clone(),
                    mode,
                }),
                pairs,
            };
        }

        let mut columns = Vec::new();
        if line < self.document.view.line_count() {
            for pair in &self.bracket_cache.pairs {
                for offset in [pair.open, pair.close] {
                    let point = self.document.buffer.char_to_point(offset);
                    if point.line as usize == line {
                        columns.push(point.column as usize);
                    }
                }
            }
        }
        columns.sort_unstable();
        columns.dedup();
        columns
    }

    /// Move every selection start to its matching bracket. When it is not on a
    /// bracket, jump to the enclosing pair's closing bracket, then the next
    /// bracket, mirroring VS Code's `editor.action.jumpToBracket`.
    fn jump_to_bracket(&mut self) {
        self.column_selection = None;
        self.column_drag_origin = None;
        let cursors: Vec<usize> = self
            .all_selection_offsets()
            .into_iter()
            .map(|(start, _)| start)
            .collect();
        if cursors.is_empty() {
            return;
        }
        let mut targets = Vec::with_capacity(cursors.len());
        let mut changed = false;
        for offset in cursors {
            let target = if let Some(pair) = self.match_bracket_near_cursor(offset) {
                if cursor_touches_bracket(offset, pair.open)
                    && !cursor_touches_bracket(offset, pair.close)
                {
                    pair.close
                } else if cursor_touches_bracket(offset, pair.close) {
                    pair.open
                } else {
                    pair.close
                }
            } else if let Some(pair) = self.find_enclosing_bracket_pair(offset) {
                pair.close
            } else if let Some(next) = self.find_next_bracket_offset(offset) {
                next
            } else {
                offset
            };
            changed |= target != offset;
            targets.push(target);
        }
        if changed {
            self.cancel_snippet_session();
            self.apply_multi_cursors(&targets);
            self.terminal_keyboard_active = false;
            self.status = format!("已转到匹配括号（{} 个光标）", targets.len());
        }
    }

    /// Select matching brackets for every selection's normalized start,
    /// preserving VS Code's direction when the cursor starts on a closing bracket.
    fn select_to_bracket(&mut self) {
        self.column_selection = None;
        self.column_drag_origin = None;
        let selections = self.all_selection_offsets();
        let buffer_len = self.document.buffer.len_chars();
        let mut requested = Vec::new();
        let mut reverse_flags = Vec::new();
        for (start, _) in selections {
            let pair = self.match_bracket_near_cursor(start).or_else(|| {
                self.find_enclosing_bracket_pair(start).or_else(|| {
                    self.find_next_bracket_offset(start)
                        .and_then(|next| self.match_bracket_at_offset(next))
                })
            });
            let Some(pair) = pair else {
                continue;
            };
            let range = SelectionRange::new(pair.open, pair.close.saturating_add(1));
            requested.push(range);
            reverse_flags.push(cursor_touches_bracket(start, pair.close));
        }
        if requested.is_empty() {
            return;
        }
        let normalized = normalize_selections(&requested, buffer_len);
        let Some(&primary) = normalized.last() else {
            return;
        };
        let reverse = requested
            .iter()
            .zip(reverse_flags.iter())
            .rev()
            .find(|(range, _)| range.start == primary.start && range.end == primary.end)
            .is_some_and(|(_, reverse)| *reverse);
        self.cancel_snippet_session();
        self.document.extra_selections = normalized[..normalized.len() - 1]
            .iter()
            .map(|range| (range.start, range.end))
            .collect();
        let (anchor, cursor) = if reverse {
            (primary.end, primary.start)
        } else {
            (primary.start, primary.end)
        };
        self.document.anchor = self.document.buffer.char_to_point(anchor);
        self.document.cursor = self.document.buffer.char_to_point(cursor);
        self.document.view.set_cursor(self.document.cursor);
        self.ensure_cursor_visible = true;
        self.terminal_keyboard_active = false;
        self.status = format!("已选择匹配括号（{} 处）", normalized.len());
    }

    /// Delete the opening and closing characters of every matched/enclosing
    /// pair in one undoable multi-edit transaction.
    fn remove_brackets(&mut self) {
        let selections = self.all_selection_offsets();
        let mut pairs = Vec::new();
        for (start, _) in &selections {
            if let Some(pair) = self
                .match_bracket_near_cursor(*start)
                .or_else(|| self.find_enclosing_bracket_pair(*start))
            {
                pairs.push(pair);
            }
        }
        pairs.sort();
        pairs.dedup();
        let mut removed_offsets: Vec<usize> = pairs
            .iter()
            .flat_map(|pair| [pair.open, pair.close])
            .collect();
        removed_offsets.sort_unstable();
        removed_offsets.dedup();
        if removed_offsets.is_empty() {
            return;
        }
        let edits = removed_offsets
            .iter()
            .filter_map(|&offset| {
                let old = self.document.buffer.rope().get_char(offset)?;
                Some(Edit::delete(offset, offset + 1, old.to_string()))
            })
            .collect();
        let transaction = Transaction::from_edits(edits);
        self.cancel_snippet_session();
        let before_selections = self.capture_selection_state();
        self.document.buffer.apply(&transaction);
        self.document.dirty = true;
        let shift_after_deletions =
            |offset: usize| offset - removed_offsets.partition_point(|&removed| removed < offset);
        let shifted: Vec<SelectionRange> = selections
            .iter()
            .map(|&(start, end)| {
                SelectionRange::new(shift_after_deletions(start), shift_after_deletions(end))
            })
            .collect();
        let normalized = normalize_selections(&shifted, self.document.buffer.len_chars());
        if let Some((last, rest)) = normalized.split_last() {
            self.set_primary_aware_selections(*last, false, rest.to_vec());
        }
        let after_selections = self.capture_selection_state();
        self.document.history.push_with_selection_states(
            transaction.clone(),
            Merge::None,
            before_selections,
            after_selections,
        );
        self.status = format!("已移除 {} 对匹配括号", pairs.len());
        self.refresh_view_with_transaction(&transaction);
        self.document.view.set_cursor(self.document.cursor);
    }

    /// 全量刷新视图；用于打开、重载或多编辑回退。
    fn refresh_view(&mut self) {
        self.snippet_session = None;
        self.refresh_view_impl(None);
    }

    /// 用已应用的单条编辑驱动引擎增量更新语法树。
    fn refresh_view_with_transaction(&mut self, transaction: &Transaction) {
        self.refresh_view_impl(Some(transaction));
    }

    fn refresh_view_impl(&mut self, transaction: Option<&Transaction>) {
        self.column_selection = None;
        self.column_drag_origin = None;
        self.selection_drag_origin = None;
        self.bracket_cache = BracketHighlightCache::default();
        if self.document.dirty {
            // VSCode 语义：预览标签一旦被编辑就自动固定，避免后续预览替换。
            self.tabs.pin_active();
            self.git_blame.invalidate_uncommitted();
            self.quick_diff.invalidate_dirty();
        }
        let document = {
            let DocumentState { syntax, buffer, .. } = &mut self.document;
            if self.benchmark_full_syntax_reparse {
                syntax.parse(buffer)
            } else {
                match transaction {
                    Some(transaction) => syntax.apply_edit(buffer, transaction),
                    None => syntax.parse(buffer),
                }
            }
        };
        self.document
            .view
            .set_document(self.document.buffer.snapshot(), document);
        self.sync_shared_documents(transaction);
        self.minimap.sync_after_edit(&self.document, transaction);
        if self.find.visible {
            let cursor = self.document.buffer.point_to_char(self.document.cursor);
            self.find.refresh(&self.document.buffer, cursor);
        }
        self.outline_generation = self.outline_generation.wrapping_add(1);
        self.outline_refresh_due = Some(Instant::now() + Duration::from_millis(120));
        self.document
            .folding
            .invalidate(self.document.buffer.len_lines());
        self.fold_display_layout = None;
        self.fold_display_key = None;
        self.fold_refresh_due = Some(Instant::now() + Duration::from_millis(200));
        self.schedule_lsp_sync();
    }

    fn sync_shared_documents(&mut self, transaction: Option<&Transaction>) {
        let path = self.document.path.clone();
        match transaction {
            Some(transaction) => {
                let history = self.document.history.clone();
                if let Some(inactive) = self.inactive_document.as_mut() {
                    if inactive.path == path {
                        inactive.apply_shared_transaction(transaction);
                        inactive.history = history.clone();
                    }
                }
                self.tabs
                    .apply_shared_transaction(&path, transaction, &history);
                if let Some(tabs) = self.inactive_tabs.as_mut() {
                    tabs.apply_shared_transaction(&path, transaction, &history);
                }
            }
            None => {
                let needs_duplicate = self
                    .inactive_document
                    .as_ref()
                    .is_some_and(|inactive| inactive.path == path);
                if needs_duplicate {
                    let duplicate = self.document.duplicate_for_split();
                    self.inactive_document = Some(duplicate);
                }
            }
        }
    }

    fn sync_saved_state_to_duplicates(&mut self, path: &Path, stamp: Option<FileStamp>) {
        self.tabs.mark_path_saved(path, stamp);
        if let Some(inactive) = self.inactive_document.as_mut() {
            if inactive.path == path {
                inactive.mark_saved(stamp);
            }
        }
        if let Some(tabs) = self.inactive_tabs.as_mut() {
            tabs.mark_path_saved(path, stamp);
        }
    }

    /// Whether the current selection spans multiple lines or covers a whole
    /// single line. Those are the cases where Tab indents lines instead of
    /// replacing the selection with indentation, matching VS Code.
    fn selection_wants_line_indent(&self) -> bool {
        let anchor = self.document.anchor;
        let cursor = self.document.cursor;
        if anchor == cursor {
            return false;
        }
        let (start_pt, end_pt) = if (anchor.line, anchor.column) <= (cursor.line, cursor.column) {
            (anchor, cursor)
        } else {
            (cursor, anchor)
        };
        if start_pt.line != end_pt.line {
            return true;
        }
        let line_len = self
            .document
            .buffer
            .line_text(start_pt.line as usize)
            .chars()
            .count() as u32;
        start_pt.column == 0 && line_len > 0 && end_pt.column >= line_len
    }

    /// Build line-operation inputs in priority order: the primary selection
    /// first, then extra selections in their stored order. Offset ranges are
    /// normalized without losing the primary selection's direction.
    fn line_op_selections(&self) -> Vec<LineSelection> {
        let anchor = self.document.buffer.point_to_char(self.document.anchor);
        let cursor = self.document.buffer.point_to_char(self.document.cursor);
        let primary_start = anchor.min(cursor);
        let primary_end = anchor.max(cursor);
        let mut selections = vec![LineSelection {
            start: primary_start,
            end: primary_end,
            reverse: anchor > cursor,
            primary: true,
        }];
        for &(start, end) in &self.document.extra_selections {
            let (start, end) = (start.min(end), start.max(end));
            if start == primary_start && end == primary_end {
                continue;
            }
            selections.push(LineSelection {
                start,
                end,
                reverse: false,
                primary: false,
            });
        }
        selections
    }

    /// Capture primary direction plus ordered extra selections as character
    /// offsets for undo/redo metadata.
    fn capture_selection_state(&self) -> SelectionState {
        let anchor = self.document.buffer.point_to_char(self.document.anchor);
        let active = self.document.buffer.point_to_char(self.document.cursor);
        let extras = self
            .document
            .extra_selections
            .iter()
            .map(|&(start, end)| Selection::new(start, end))
            .collect();
        SelectionState {
            primary: Selection::new(anchor, active),
            extras,
        }
    }

    /// Restore a history selection snapshot after its corresponding buffer
    /// transaction has been applied. Offsets are clamped through the normal
    /// primary-aware selection writer.
    fn restore_selection_state(&mut self, state: &SelectionState) {
        let primary = SelectionRange::new(state.primary.start(), state.primary.end());
        let reverse = state.primary.active < state.primary.anchor;
        let extras = state
            .extras
            .iter()
            .map(|selection| SelectionRange::new(selection.start(), selection.end()))
            .collect();
        self.set_primary_aware_selections(primary, reverse, extras);
    }

    /// Apply a primary selection plus normalized secondary selections while
    /// preserving the primary selection's direction. Used by navigation and
    /// line operations after computing post-edit coordinates.
    fn set_primary_aware_selections(
        &mut self,
        primary: SelectionRange,
        mut reverse: bool,
        mut extras: Vec<SelectionRange>,
    ) {
        let len = self.document.buffer.len_chars();
        let primary = SelectionRange::new(primary.start.min(len), primary.end.min(len));
        if primary.is_empty() {
            reverse = false;
        }
        for range in &mut extras {
            *range = SelectionRange::new(range.start.min(len), range.end.min(len));
        }
        extras.retain(|range| {
            if range.start == range.end {
                if primary.start == primary.end {
                    return range.start != primary.start;
                }
                return !(primary.start < range.start && range.start < primary.end);
            }
            !(range.start < primary.end && primary.start < range.end)
        });
        let normalized_extras = normalize_selections(&extras, len);
        self.document.extra_selections = normalized_extras
            .into_iter()
            .map(|range| (range.start, range.end))
            .collect();
        let start_point = self.document.buffer.char_to_point(primary.start);
        let end_point = self.document.buffer.char_to_point(primary.end);
        if reverse {
            self.document.anchor = end_point;
            self.document.cursor = start_point;
        } else {
            self.document.anchor = start_point;
            self.document.cursor = end_point;
        }
        self.document.view.set_cursor(self.document.cursor);
        self.ensure_cursor_visible = true;
        self.terminal_keyboard_active = false;
    }

    /// Commit a line-operation plan as one transaction, then restore all
    /// surviving selections from post-edit coordinates. Conflicting secondary
    /// candidates are omitted by the planner; the primary selection is always
    /// processed first and therefore survives.
    fn apply_line_op_plan(&mut self, plan: LineOpPlan) -> bool {
        if !plan.changed {
            return false;
        }
        let transaction = plan.transaction;
        let buffer_changed = !transaction.is_empty();
        let before_selections = self.capture_selection_state();
        self.snippet_session = None;
        if buffer_changed {
            self.document.buffer.apply(&transaction);
            self.document.dirty = true;
        }

        let clamp = |point: Point| {
            let last_line = self.document.buffer.len_lines().saturating_sub(1) as u32;
            let line = point.line.min(last_line);
            let max_column = self
                .document
                .buffer
                .line_text(line as usize)
                .chars()
                .count() as u32;
            Point::new(line, point.column.min(max_column))
        };

        let mut primary: Option<(usize, usize, bool)> = None;
        let mut extras: Vec<SelectionRange> = Vec::new();
        for selection in plan.selections {
            let start = clamp(selection.start);
            let end = clamp(selection.end);
            let start_offset = self.document.buffer.point_to_char(start);
            let end_offset = self.document.buffer.point_to_char(end);
            if selection.primary && primary.is_none() {
                primary = Some((
                    start_offset.min(end_offset),
                    start_offset.max(end_offset),
                    selection.reverse,
                ));
            } else {
                extras.push(SelectionRange::new(start_offset, end_offset));
            }
        }
        let (primary_start, primary_end, reverse) = primary.unwrap_or_else(|| {
            let fallback = extras.pop().unwrap_or(SelectionRange::caret(0));
            (fallback.start, fallback.end, false)
        });
        self.set_primary_aware_selections(
            SelectionRange::new(primary_start, primary_end),
            reverse,
            extras,
        );
        if buffer_changed {
            let after_selections = self.capture_selection_state();
            self.document.history.push_with_selection_states(
                transaction.clone(),
                Merge::None,
                before_selections,
                after_selections,
            );
            self.refresh_view_with_transaction(&transaction);
            self.document.view.set_cursor(self.document.cursor);
        }
        true
    }

    /// Indent or outdent every logical line touched by any selection or caret.
    /// Shared lines receive one edit, all edits form one atomic transaction,
    /// and every surviving selection is mapped into the post-edit buffer.
    fn indent_selection_lines(&mut self, outdent: bool) -> bool {
        let selections = self.line_op_selections();
        let config = IndentConfig {
            tab_size: self.settings.editor.tab_size.unwrap_or(4).clamp(1, 16) as usize,
            tab_stop: self.tab_stop(),
        };
        let operation = if outdent {
            LineOp::Outdent
        } else {
            LineOp::Indent
        };
        let plan = plan_line_op(&self.document.buffer, &selections, operation, &config);
        if !self.apply_line_op_plan(plan) {
            return false;
        }
        self.status = if outdent {
            "已减少行缩进"
        } else {
            "已增加行缩进"
        }
        .into();
        true
    }

    /// Move or copy the selected/current logical lines for every selection.
    /// Non-overlapping blocks edit one transaction; when edit regions conflict,
    /// the primary selection wins and a conflicting secondary operation is
    /// dropped as a whole, matching VS Code's command semantics.
    fn move_or_copy_lines(&mut self, direction: i32, copy: bool) {
        let selections = self.line_op_selections();
        let operation = match (copy, direction < 0) {
            (false, true) => LineOp::MoveUp,
            (false, false) => LineOp::MoveDown,
            (true, true) => LineOp::CopyUp,
            (true, false) => LineOp::CopyDown,
        };
        let config = IndentConfig {
            tab_size: self.settings.editor.tab_size.unwrap_or(4).clamp(1, 16) as usize,
            tab_stop: self.tab_stop(),
        };
        let plan = plan_line_op(&self.document.buffer, &selections, operation, &config);
        if !self.apply_line_op_plan(plan) {
            return;
        }
        self.status = match (copy, direction < 0) {
            (false, true) => "已向上移动行",
            (false, false) => "已向下移动行",
            (true, true) => "已向上复制行",
            (true, false) => "已向下复制行",
        }
        .into();
    }

    /// Copy the current selections (or whole lines for empty carets) and
    /// optionally cut them in one undoable transaction. Rectangular selections
    /// keep the copied row identity for block paste after focus changes.
    fn copy_selection(&mut self, ctx: &egui::Context, cut: bool) {
        let newline = self.document.buffer.newline().to_string();
        let offsets = self.all_selection_offsets();
        if offsets.is_empty() {
            return;
        }
        let is_block = self.column_selection.is_some();
        let has_non_empty = offsets.iter().any(|&(start, end)| start < end);
        let has_empty = offsets.iter().any(|&(start, end)| start == end);
        let mut texts = Vec::new();
        let mut delete_ranges = Vec::new();
        if !has_non_empty && has_empty {
            let mut previous_line = None;
            for &(start, _) in &offsets {
                let point = self.document.buffer.char_to_point(start);
                if previous_line == Some(point.line) {
                    continue;
                }
                previous_line = Some(point.line);
                let line_text = self.document.buffer.line_text(point.line as usize);
                texts.push(format!("{line_text}{newline}"));
                delete_ranges.push(clipboard_line_range(
                    &self.document.buffer,
                    point.line as usize,
                ));
            }
        } else {
            for &(start, end) in &offsets {
                if start < end {
                    texts.push(self.document.buffer.text_range(start..end));
                    delete_ranges.push(SelectionRange::new(start, end));
                } else {
                    let point = self.document.buffer.char_to_point(start);
                    let line_text = self.document.buffer.line_text(point.line as usize);
                    texts.push(format!("{line_text}{newline}"));
                    delete_ranges.push(clipboard_line_range(
                        &self.document.buffer,
                        point.line as usize,
                    ));
                }
            }
        }
        if texts.is_empty() {
            return;
        }
        let multicursor_text = (texts.len() > 1).then(|| texts.clone());
        let text = if !has_non_empty && has_empty {
            texts.concat()
        } else {
            texts.join(&newline)
        };
        self.clipboard_metadata = Some(EditorClipboardMetadata {
            text: text.clone(),
            is_block,
            multicursor_text,
        });
        let copied_units = texts.len();
        ctx.copy_text(text);
        if !cut {
            self.status = if copied_units == 1 && !has_non_empty {
                "已复制当前行".into()
            } else {
                format!("已复制 {copied_units} 处选区")
            };
            return;
        }
        let normalized = normalize_selections(&delete_ranges, self.document.buffer.len_chars());
        let before = self.capture_selection_state();
        let result = replace_selections(&mut self.document.buffer, &normalized, "");
        if result.transaction.is_empty() {
            return;
        }
        let transaction = result.transaction;
        let mut after_cursors = result.cursors.clone();
        let primary_cursor = after_cursors.pop().unwrap_or(0);
        let after = SelectionState {
            primary: Selection::caret(primary_cursor),
            extras: after_cursors
                .iter()
                .map(|&offset| Selection::caret(offset))
                .collect(),
        };
        self.document.history.push_with_selection_states(
            transaction.clone(),
            Merge::None,
            before,
            after,
        );
        self.document.dirty = true;
        self.apply_multi_cursors(&result.cursors);
        self.refresh_view_with_transaction(&transaction);
        self.status = if normalized.len() == 1 && !has_non_empty {
            "已剪切当前行".into()
        } else {
            format!("已剪切 {} 处选区", normalized.len())
        };
    }

    /// Paste clipboard text. Rectangular metadata/current column selection uses
    /// block distribution; multiple cursors spread matching line counts and
    /// otherwise receive the complete text at every selection.
    fn paste_text(&mut self, clipboard: &str) {
        if clipboard.is_empty() {
            return;
        }
        let normalized_clipboard = normalize_clipboard_newlines(clipboard);
        let metadata = self.clipboard_metadata.clone().filter(|metadata| {
            metadata.text == clipboard
                || normalize_clipboard_newlines(&metadata.text) == normalized_clipboard
        });
        if metadata.is_none() {
            self.clipboard_metadata = None;
        }
        let lf_text = normalized_clipboard;
        let document_newline = self.document.buffer.newline().to_string();
        let selections = self.all_selection_offsets();
        let is_block = self.column_selection.is_some()
            || metadata.as_ref().is_some_and(|metadata| metadata.is_block);
        let pasted_lines = split_clipboard_lines(&lf_text);
        if is_block && lf_text.contains('\n') && self.paste_block_lines(&pasted_lines) {
            self.status = format!("已粘贴列块（{} 行）", pasted_lines.len());
            return;
        }
        if selections.len() > 1
            && pasted_lines.len() == selections.len()
            && self.paste_distributed_lines(&pasted_lines)
        {
            self.status = format!("已向 {} 个光标分发粘贴", pasted_lines.len());
            return;
        }
        let normalized = if document_newline == "\r\n" {
            lf_text.replace('\n', "\r\n")
        } else {
            lf_text
        };
        self.insert_text(&normalized);
        self.status = format!("已粘贴 {} 个字符", normalized.chars().count());
    }

    fn paste_distributed_lines(&mut self, lines: &[String]) -> bool {
        let ranges = self.all_selection_offsets();
        if ranges.len() != lines.len() || ranges.is_empty() {
            return false;
        }
        let newline = self.document.buffer.newline().to_string();
        let mut edits = Vec::with_capacity(ranges.len());
        let mut cursors = Vec::with_capacity(ranges.len());
        let mut shift = 0isize;
        for ((start, end), line) in ranges.iter().copied().zip(lines.iter()) {
            let replacement = if newline == "\r\n" {
                line.replace('\n', "\r\n")
            } else {
                line.clone()
            };
            let old_text = self.document.buffer.text_range(start..end);
            let new_start = (start as isize + shift) as usize;
            cursors.push(new_start + replacement.chars().count());
            shift += replacement.chars().count() as isize - old_text.chars().count() as isize;
            edits.push(Edit::replace(start, end, old_text, replacement));
        }
        let transaction = Transaction::from_edits(edits);
        if transaction.is_empty() {
            return false;
        }
        self.document.buffer.apply(&transaction);
        self.document.history.push(transaction.clone(), Merge::None);
        self.document.dirty = true;
        self.apply_multi_cursors(&cursors);
        self.refresh_view_with_transaction(&transaction);
        true
    }

    fn paste_block_lines(&mut self, lines: &[String]) -> bool {
        if lines.is_empty() {
            return false;
        }
        let tab_size = self.tab_size();
        let newline = self.document.buffer.newline().to_string();
        let current_selections = self.all_selection_offsets();
        let (target_start_line, base_visible_column, mut selections_by_line) = if let Some(band) =
            self.column_selection
        {
            let first_line = band.anchor_line.min(band.active_line);
            let last_line = band.anchor_line.max(band.active_line);
            let base_visible = band.anchor_visible_column.min(band.active_visible_column);
            let mut by_line = BTreeMap::new();
            for &(start, end) in &current_selections {
                let point = self.document.buffer.char_to_point(start);
                if point.line >= first_line && point.line <= last_line {
                    by_line.insert(point.line, SelectionRange::new(start, end));
                }
            }
            (first_line, base_visible, by_line)
        } else {
            let start_offset = self
                .selection_offsets()
                .map(|(start, _)| start)
                .unwrap_or_else(|| self.document.buffer.point_to_char(self.document.cursor));
            let start_point = self.document.buffer.char_to_point(start_offset);
            let line_text = self.document.buffer.line_text(start_point.line as usize);
            let base_visible =
                visible_column_from_char_column(&line_text, start_point.column as usize, tab_size);
            let mut by_line = BTreeMap::new();
            if let Some((start, end)) = self.selection_offsets() {
                by_line.insert(start_point.line, SelectionRange::new(start, end));
            }
            (start_point.line, base_visible, by_line)
        };

        let buffer = &self.document.buffer;
        let last_line = buffer.len_lines().saturating_sub(1);
        let mut edits = Vec::new();
        let mut overflow_lines = Vec::new();
        for (index, line) in lines.iter().enumerate() {
            let target_line = target_start_line as usize + index;
            let replacement = if newline == "\r\n" {
                line.replace('\n', "\r\n")
            } else {
                line.clone()
            };
            if target_line > last_line {
                overflow_lines.push(replacement);
                continue;
            }
            if let Some(range) = selections_by_line.remove(&(target_line as u32)) {
                if !range.is_empty() {
                    let old_text = buffer.text_range(range.start..range.end);
                    edits.push(Edit::replace(range.start, range.end, old_text, replacement));
                    continue;
                }
                let point = buffer.char_to_point(range.start);
                let line_text = buffer.line_text(target_line);
                let end_visible =
                    visible_column_from_char_column(&line_text, point.column as usize, tab_size);
                let padding = if point.column as usize >= line_text.chars().count()
                    && end_visible < base_visible_column
                {
                    " ".repeat((base_visible_column - end_visible) as usize)
                } else {
                    String::new()
                };
                edits.push(Edit::replace(
                    range.start,
                    range.start,
                    String::new(),
                    format!("{padding}{replacement}"),
                ));
            } else {
                let line_text = buffer.line_text(target_line);
                let column =
                    char_column_from_visible_column(&line_text, base_visible_column, tab_size);
                let offset = buffer.point_to_char(Point::new(target_line as u32, column));
                let end_visible =
                    visible_column_from_char_column(&line_text, column as usize, tab_size);
                let padding = if column as usize >= line_text.chars().count()
                    && end_visible < base_visible_column
                {
                    " ".repeat((base_visible_column - end_visible) as usize)
                } else {
                    String::new()
                };
                edits.push(Edit::replace(
                    offset,
                    offset,
                    String::new(),
                    format!("{padding}{replacement}"),
                ));
            }
        }
        if !overflow_lines.is_empty() {
            let padding = " ".repeat(base_visible_column as usize);
            let mut tail = String::new();
            for line in overflow_lines {
                tail.push_str(&newline);
                tail.push_str(&padding);
                tail.push_str(&line);
            }
            let end = buffer.len_chars();
            edits.push(Edit::replace(end, end, String::new(), tail));
        }
        if edits.is_empty() {
            return false;
        }
        edits.sort_by_key(|edit| (edit.start, edit.end));
        if edits.windows(2).any(|pair| pair[0].end > pair[1].start) {
            return false;
        }
        let mut shift = 0isize;
        let mut final_cursor = 0usize;
        for edit in &edits {
            final_cursor = (edit.start as isize + shift) as usize + edit.new_text.chars().count();
            shift +=
                edit.new_text.chars().count() as isize - edit.old_text.chars().count() as isize;
        }
        let transaction = Transaction::from_edits(edits);
        self.document.buffer.apply(&transaction);
        self.document.history.push(transaction.clone(), Merge::None);
        self.document.dirty = true;
        let point = self.document.buffer.char_to_point(final_cursor);
        self.column_selection = None;
        self.column_drag_origin = None;
        self.document.extra_selections.clear();
        self.document.cursor = point;
        self.document.anchor = point;
        self.document.view.set_cursor(point);
        self.ensure_cursor_visible = true;
        self.refresh_view_with_transaction(&transaction);
        self.document.view.set_cursor(self.document.cursor);
        true
    }

    /// 在所有光标/选区处插入同一段文本；单个事务，可一次撤销。
    fn insert_text(&mut self, text: &str) {
        let ranges = self.all_selection_ranges();
        let multiple_cursors = ranges.len() > 1;
        let result = replace_selections(&mut self.document.buffer, &ranges, text);
        if result.transaction.is_empty() {
            return;
        }
        let transaction =
            self.update_snippet_session_after_transaction(result.transaction, multiple_cursors);
        self.document.history.push(transaction.clone(), Merge::None);
        self.document.dirty = true;
        self.apply_multi_cursors(&result.cursors);
        let count = self.document.extra_selections.len() + 1;
        self.status = if count > 1 {
            format!("在 {count} 个光标处插入")
        } else {
            format!("输入 {} 字符", text.chars().count())
        };
        self.refresh_view_with_transaction(&transaction);
        let mut chars = text.chars();
        if let (Some(ch), None) = (chars.next(), chars.next()) {
            self.maybe_schedule_signature_help(ch);
        }
    }

    /// 输入普通字符或配对符号；已有配对闭符号时只越过，不重复插入。
    fn type_char(&mut self, ch: char) {
        self.column_selection = None;
        self.column_drag_origin = None;
        if matches!(ch, ')' | ']' | '}' | '"' | '\'') && !self.has_selection() {
            let offsets = self.all_selection_offsets();
            if !offsets.is_empty()
                && offsets
                    .iter()
                    .all(|&(start, _)| self.document.buffer.rope().get_char(start) == Some(ch))
            {
                let next: Vec<usize> = offsets.iter().map(|&(start, _)| start + 1).collect();
                self.apply_multi_cursors(&next);
                self.status = format!("越过 {ch}");
                return;
            }
        }

        match ch {
            '(' => {
                self.insert_pair('(', ')');
                self.maybe_schedule_signature_help('(');
            }
            '[' => {
                self.insert_pair('[', ']');
                self.maybe_schedule_signature_help('[');
            }
            '{' => {
                self.insert_pair('{', '}');
                self.maybe_schedule_signature_help('{');
            }
            '"' => {
                self.insert_pair('"', '"');
                self.maybe_schedule_signature_help('"');
            }
            '\'' => {
                self.insert_pair('\'', '\'');
                self.maybe_schedule_signature_help('\'');
            }
            other => {
                let mut text = String::new();
                text.push(other);
                self.insert_text(&text);
            }
        }
    }

    /// 插入成对括号/引号；单光标时包裹选区，多光标时成对插入并回退一格。
    fn insert_pair(&mut self, open: char, close: char) {
        if self.has_extra_cursors() {
            self.insert_text(&format!("{open}{close}"));
            let mut offsets = self.all_selection_offsets();
            for (start, _) in &mut offsets {
                *start = start.saturating_sub(1);
            }
            let carets: Vec<usize> = offsets.into_iter().map(|(start, _)| start).collect();
            self.apply_multi_cursors(&carets);
            self.status = format!("在多个光标处配对 {open}{close}");
            return;
        }

        if let Some((start, end)) = self.selection_offsets() {
            if self.snippet_session.is_some() {
                self.insert_text(&format!("{open}{close}"));
                let caret = self
                    .document
                    .buffer
                    .point_to_char(self.document.cursor)
                    .saturating_sub(1);
                let point = self.document.buffer.char_to_point(caret);
                self.document.cursor = point;
                self.document.anchor = point;
                self.document.view.set_cursor(point);
                self.ensure_cursor_visible = true;
                self.status = format!("自动配对 {open}{close}");
                return;
            }
            let selected = self.document.buffer.text_range(start..end);
            let wrapped = format!("{open}{selected}{close}");
            let tx = self.document.buffer.replace_range(start..end, &wrapped);
            let tx = self.update_snippet_session_after_transaction(tx, false);
            self.document.history.push(tx.clone(), Merge::None);
            self.document.anchor = self.document.buffer.char_to_point(start + 1);
            self.document.cursor = self
                .document
                .buffer
                .char_to_point(start + 1 + selected.chars().count());
            self.document.dirty = true;
            self.document.view.set_cursor(self.document.cursor);
            self.ensure_cursor_visible = true;
            self.refresh_view_with_transaction(&tx);
            self.status = format!("用 {open}{close} 包裹选区");
            return;
        }

        let text = format!("{open}{close}");
        self.insert_text(&text);
        self.document.cursor.column = self.document.cursor.column.saturating_sub(1);
        self.document.anchor = self.document.cursor;
        self.document.view.set_cursor(self.document.cursor);
        self.status = format!("自动配对 {open}{close}");
    }

    /// 退格删除光标前一个字符（多光标/多选区为单事务）。
    fn backspace(&mut self) {
        let ranges = self.all_selection_ranges();
        let multiple_cursors = ranges.len() > 1;
        let result = delete_backward(&mut self.document.buffer, &ranges);
        if result.transaction.is_empty() {
            return;
        }
        let transaction =
            self.update_snippet_session_after_transaction(result.transaction, multiple_cursors);
        self.document.history.push(transaction.clone(), Merge::None);
        self.document.dirty = true;
        self.apply_multi_cursors(&result.cursors);
        self.status = "删除".into();
        self.refresh_view_with_transaction(&transaction);
    }

    /// 删除光标处字符（多光标/多选区为单事务）。
    fn delete_forward(&mut self) {
        let ranges = self.all_selection_ranges();
        let multiple_cursors = ranges.len() > 1;
        let result = delete_forward(&mut self.document.buffer, &ranges);
        if result.transaction.is_empty() {
            return;
        }
        let transaction =
            self.update_snippet_session_after_transaction(result.transaction, multiple_cursors);
        self.document.history.push(transaction.clone(), Merge::None);
        self.document.dirty = true;
        self.apply_multi_cursors(&result.cursors);
        self.status = "删除".into();
        self.refresh_view_with_transaction(&transaction);
    }

    /// Ctrl+D：无选区时选中当前词，再次触发时添加下一个相同文本选区。
    fn add_selection_to_next_match(&mut self) {
        self.snippet_session = None;
        self.column_selection = None;
        self.column_drag_origin = None;
        let offset = self.document.buffer.point_to_char(self.document.cursor);
        let has_primary = self.document.anchor != self.document.cursor;
        if !has_primary && !self.has_extra_cursors() {
            let range = word_range(self.document.buffer.rope(), offset);
            if range.is_empty() {
                return;
            }
            self.document.anchor = self.document.buffer.char_to_point(range.start);
            self.document.cursor = self.document.buffer.char_to_point(range.end);
            self.document.view.set_cursor(self.document.cursor);
            self.ensure_cursor_visible = true;
            self.status = "已选中当前词，再按 Ctrl+D 添加下一个".into();
            return;
        }

        let Some((primary_start, primary_end)) = self.selection_offsets() else {
            return;
        };
        if primary_start == primary_end {
            return;
        }
        let needle = self.document.buffer.text_range(primary_start..primary_end);
        let matches = self
            .document
            .buffer
            .find_all(&needle, &BufferSearchOptions::default());
        let existing = self.all_selection_offsets();
        let Some(next) = matches
            .into_iter()
            .find(|range| !existing.contains(&(range.start, range.end)))
        else {
            self.status = "没有更多匹配项".into();
            return;
        };

        // 原主选区降级为额外选区，新匹配成为主选区。
        self.document
            .extra_selections
            .push((primary_start, primary_end));
        self.document.extra_selections.sort_unstable();
        self.document.extra_selections.dedup();
        self.document.anchor = self.document.buffer.char_to_point(next.start);
        self.document.cursor = self.document.buffer.char_to_point(next.end);
        self.document.view.set_cursor(self.document.cursor);
        self.ensure_cursor_visible = true;
        self.status = format!("{} 个光标/选区", self.document.extra_selections.len() + 1);
    }

    /// 移动光标；extend 为 true 时扩展选区。
    fn move_cursor(&mut self, dc: i32, dl: i32, extend: bool) {
        if self.snippet_session.is_some() && self.has_selection() && (dc < 0 || dl < 0) {
            if let Some((start, _)) = self.selection_offsets() {
                let point = self.document.buffer.char_to_point(start);
                self.document.anchor = point;
                self.document.cursor = point;
                self.document.view.set_cursor(point);
            }
        }
        self.cancel_snippet_session();
        self.column_selection = None;
        self.column_drag_origin = None;
        if self.has_extra_cursors() {
            self.move_multiple_cursors(dc, dl, extend);
            return;
        }
        let last_line = self.document.buffer.len_lines().saturating_sub(1) as i32;
        let mut line = ((self.document.cursor.line as i32) + dl).clamp(0, last_line) as u32;
        let mut col = self.document.cursor.column as i32;

        if dl == 0 && dc < 0 && col == 0 && line > 0 {
            line -= 1;
            col = self
                .document
                .buffer
                .line_text(line as usize)
                .chars()
                .count() as i32;
        } else if dl == 0 && dc > 0 {
            let current_len = self
                .document
                .buffer
                .line_text(line as usize)
                .chars()
                .count() as i32;
            if col >= current_len && (line as i32) < last_line {
                line += 1;
                col = 0;
            } else {
                col = (col + dc).clamp(0, current_len);
            }
        } else {
            let max_col = self
                .document
                .buffer
                .line_text(line as usize)
                .chars()
                .count() as i32;
            col = if dc == 0 {
                col
            } else {
                (col + dc).clamp(0, max_col)
            };
        }

        self.document.cursor = Point::new(line, col.max(0) as u32);
        if !extend {
            self.document.anchor = self.document.cursor;
            self.document.extra_selections.clear();
        }
        self.lsp.hover = None;
        self.document.view.set_cursor(self.document.cursor);
        self.ensure_cursor_visible = true;
        self.status = format!(
            "光标 {}{}",
            self.document.cursor,
            if extend { "（选区）" } else { "" }
        );
    }

    /// Move every selection/active caret one step. This path is only used when
    /// extra selections exist; single-cursor movement keeps its established
    /// implementation above.
    fn move_multiple_cursors(&mut self, dc: i32, dl: i32, extend: bool) {
        let buffer = &self.document.buffer;
        let last_line = buffer.len_lines().saturating_sub(1) as i32;
        let step = |point: Point| -> Point {
            let mut line = point.line as i32;
            let mut column = point.column as i32;
            let max_column =
                |line: i32| buffer.line_text(line.max(0) as usize).chars().count() as i32;
            if dl != 0 {
                line = (line + dl).clamp(0, last_line);
                column = column.min(max_column(line));
            } else if dc < 0 {
                if column == 0 && line > 0 {
                    line -= 1;
                    column = max_column(line);
                } else {
                    column = (column + dc).max(0);
                }
            } else if dc > 0 {
                let current_length = max_column(line);
                if column >= current_length && line < last_line {
                    line += 1;
                    column = 0;
                } else {
                    column = (column + dc).min(current_length);
                }
            }
            Point::new(line as u32, column.max(0) as u32)
        };

        let anchor_offset = buffer.point_to_char(self.document.anchor);
        let active_offset = buffer.point_to_char(self.document.cursor);
        let primary_range = SelectionRange::new(anchor_offset, active_offset);
        let mut requests = vec![(
            self.document.cursor,
            buffer.char_to_point(primary_range.start),
            true,
        )];
        for &(start, end) in &self.document.extra_selections {
            let (start, end) = (start.min(end), start.max(end));
            requests.push((
                buffer.char_to_point(end),
                buffer.char_to_point(start),
                false,
            ));
        }

        let mut primary = SelectionRange::caret(primary_range.start);
        let mut primary_reverse = false;
        let mut extras = Vec::new();
        for (active, normalized_start, is_primary) in requests {
            let target = step(active);
            let (range, reverse) = if extend {
                let range = SelectionRange::new(
                    buffer.point_to_char(normalized_start),
                    buffer.point_to_char(target),
                );
                (range, target < normalized_start)
            } else {
                let offset = buffer.point_to_char(target);
                (SelectionRange::caret(offset), false)
            };
            if is_primary {
                primary = range;
                primary_reverse = reverse;
            } else {
                extras.push(range);
            }
        }
        self.set_primary_aware_selections(primary, primary_reverse, extras);
        self.lsp.hover = None;
        self.status = format!("{} 个光标", self.all_selection_offsets().len());
    }

    /// Home/End for every cursor. Extending keeps the normalized selection
    /// start as anchor; non-extending moves collapse each selection to its
    /// target line edge.
    fn move_to_line_edge(&mut self, end: bool, extend: bool) {
        self.cancel_snippet_session();
        self.column_selection = None;
        self.column_drag_origin = None;
        let buffer = &self.document.buffer;
        let anchor_offset = buffer.point_to_char(self.document.anchor);
        let active_offset = buffer.point_to_char(self.document.cursor);
        let primary_range = SelectionRange::new(anchor_offset, active_offset);
        let mut requests = vec![(
            self.document.cursor,
            buffer.char_to_point(primary_range.start),
            true,
        )];
        for &(start, end_offset) in &self.document.extra_selections {
            let (start, end_offset) = (start.min(end_offset), start.max(end_offset));
            requests.push((
                buffer.char_to_point(end_offset),
                buffer.char_to_point(start),
                false,
            ));
        }
        let mut primary = SelectionRange::caret(0);
        let mut primary_reverse = false;
        let mut extras = Vec::new();
        for (active, normalized_start, is_primary) in requests {
            let line = active.line.min(buffer.len_lines().saturating_sub(1) as u32);
            let column = if end {
                buffer.line_text(line as usize).chars().count() as u32
            } else {
                0
            };
            let target = Point::new(line, column);
            let (range, reverse) = if extend {
                (
                    SelectionRange::new(
                        buffer.point_to_char(normalized_start),
                        buffer.point_to_char(target),
                    ),
                    target < normalized_start,
                )
            } else {
                (SelectionRange::caret(buffer.point_to_char(target)), false)
            };
            if is_primary {
                primary = range;
                primary_reverse = reverse;
            } else {
                extras.push(range);
            }
        }
        self.set_primary_aware_selections(primary, primary_reverse, extras);
        self.lsp.hover = None;
        self.status = if end {
            "移动到行尾"
        } else {
            "移动到行首"
        }
        .into();
    }

    /// Add translated copies of every current selection one line above/below,
    /// as VS Code's insertCursorAbove/Below actions do. Each copy is a new
    /// caret or selection in `extras`; the primary selection stays in place.
    fn add_cursor_vertical(&mut self, direction: i32) {
        self.snippet_session = None;
        self.column_selection = None;
        self.column_drag_origin = None;
        let before_count = self.all_selection_offsets().len();
        if before_count >= 10_000 {
            self.status = "光标数量已达到上限".into();
            return;
        }
        let buffer = &self.document.buffer;
        let raw_lines = buffer.len_lines().max(1) as i32;
        let anchor_offset = buffer.point_to_char(self.document.anchor);
        let active_offset = buffer.point_to_char(self.document.cursor);
        let primary_range = SelectionRange::new(anchor_offset, active_offset);
        let primary_reverse = anchor_offset > active_offset;
        let mut extras: Vec<SelectionRange> = self
            .document
            .extra_selections
            .iter()
            .map(|&(start, end)| SelectionRange::new(start, end))
            .collect();
        let mut requests = vec![primary_range];
        requests.extend(extras.iter().copied());
        for range in requests {
            let start = buffer.char_to_point(range.start);
            let end = buffer.char_to_point(range.end);
            let start_line = start.line as i32 + direction;
            let end_line = end.line as i32 + direction;
            if start_line < 0 || end_line < 0 || start_line >= raw_lines || end_line >= raw_lines {
                continue;
            }
            let clamp_column = |line: i32, column: u32| {
                column.min(buffer.line_text(line as usize).chars().count() as u32)
            };
            let translated_start =
                Point::new(start_line as u32, clamp_column(start_line, start.column));
            let translated_end = Point::new(end_line as u32, clamp_column(end_line, end.column));
            extras.push(SelectionRange::new(
                buffer.point_to_char(translated_start),
                buffer.point_to_char(translated_end),
            ));
        }
        self.set_primary_aware_selections(primary_range, primary_reverse, extras);
        self.lsp.hover = None;
        let after_count = self.all_selection_offsets().len();
        self.status = if after_count > before_count {
            format!("已添加 {} 个光标", after_count - before_count)
        } else {
            "已到达行边界，未添加光标".into()
        };
    }

    /// Add one caret at an Alt+Click position without disturbing an existing
    /// selection or the primary cursor.
    fn add_cursor_at_point(&mut self, point: Point) {
        self.snippet_session = None;
        self.column_selection = None;
        self.column_drag_origin = None;
        let before_count = self.all_selection_offsets().len();
        let anchor_offset = self.document.buffer.point_to_char(self.document.anchor);
        let active_offset = self.document.buffer.point_to_char(self.document.cursor);
        let primary_range = SelectionRange::new(anchor_offset, active_offset);
        let primary_reverse = anchor_offset > active_offset;
        let offset = self.document.buffer.point_to_char(point);
        let point = self.document.buffer.char_to_point(offset);
        let mut extras: Vec<SelectionRange> = self
            .document
            .extra_selections
            .iter()
            .map(|&(start, end)| SelectionRange::new(start, end))
            .collect();
        extras.push(SelectionRange::caret(offset));
        self.set_primary_aware_selections(primary_range, primary_reverse, extras);
        self.lsp.hover = None;
        let after_count = self.all_selection_offsets().len();
        self.status = if after_count > before_count {
            format!("已添加光标 {point}")
        } else {
            "该位置已有光标".into()
        };
    }

    /// Materialize a column band into primary + secondary selections, matching
    /// VS Code's grapheme/visible-column behavior. Lines whose reachable visible
    /// range does not intersect the band are skipped; when none qualify, every
    /// line receives a caret at its end.
    fn apply_column_selection_band(&mut self) {
        let Some(band) = self.column_selection else {
            return;
        };
        let tab_size = self.tab_size();
        let buffer = &self.document.buffer;
        let last_line = buffer.len_lines().saturating_sub(1) as u32;
        let anchor_line = band.anchor_line.min(last_line);
        let active_line = band.active_line.min(last_line);
        let first_line = anchor_line.min(active_line) as usize;
        let final_line = anchor_line.max(active_line) as usize;
        let is_ltr = band.anchor_visible_column < band.active_visible_column;
        let is_rtl = band.anchor_visible_column > band.active_visible_column;
        let mut generated: Vec<(u32, SelectionRange)> = Vec::new();
        for line in first_line..=final_line {
            let text = buffer.line_text(line);
            let start_column =
                char_column_from_visible_column(&text, band.anchor_visible_column, tab_size);
            let end_column =
                char_column_from_visible_column(&text, band.active_visible_column, tab_size);
            let visible_start =
                visible_column_from_char_column(&text, start_column as usize, tab_size);
            let visible_end = visible_column_from_char_column(&text, end_column as usize, tab_size);
            if is_ltr
                && (visible_start > band.active_visible_column
                    || visible_end < band.anchor_visible_column)
            {
                continue;
            }
            if is_rtl
                && (visible_end > band.anchor_visible_column
                    || visible_start < band.active_visible_column)
            {
                continue;
            }
            let line = line as u32;
            let start = buffer.point_to_char(Point::new(line, start_column));
            let end = buffer.point_to_char(Point::new(line, end_column));
            generated.push((line, SelectionRange::new(start, end)));
        }
        if generated.is_empty() {
            for line in first_line..=final_line {
                let line_len = buffer.line_text(line).chars().count() as u32;
                let point = Point::new(line as u32, line_len);
                generated.push((
                    line as u32,
                    SelectionRange::caret(buffer.point_to_char(point)),
                ));
            }
        }
        let primary_index = generated
            .iter()
            .position(|(line, _)| *line == active_line)
            .unwrap_or_else(|| {
                if active_line >= anchor_line {
                    generated.len().saturating_sub(1)
                } else {
                    0
                }
            });
        let primary = generated.remove(primary_index).1;
        let reverse =
            !primary.is_empty() && band.active_visible_column < band.anchor_visible_column;
        let extras = generated.into_iter().map(|(_, range)| range).collect();
        self.set_primary_aware_selections(primary, reverse, extras);
        self.lsp.hover = None;
        self.status = format!(
            "列选择：{} 行 / {} 个光标",
            final_line.saturating_sub(first_line) + 1,
            self.all_selection_offsets().len()
        );
    }

    /// Run one `cursorColumnSelect*` command. Starting from a normal caret or
    /// selection captures its normalized anchor and active visible columns, like
    /// VS Code's implicit `IColumnSelectData`; subsequent commands preserve the
    /// original anchor while moving only the active endpoint.
    fn run_column_selection_command(&mut self, line_delta: i32, column_delta: i32) {
        self.snippet_session = None;
        self.column_drag_origin = None;
        let tab_size = self.tab_size();
        let buffer = &self.document.buffer;
        let last_line = buffer.len_lines().saturating_sub(1) as i32;
        let mut band = if let Some(band) = self.column_selection {
            band
        } else {
            let anchor_offset = buffer
                .point_to_char(self.document.anchor)
                .min(buffer.point_to_char(self.document.cursor));
            let active_offset = buffer.point_to_char(self.document.cursor);
            let anchor = buffer.char_to_point(anchor_offset);
            let active = buffer.char_to_point(active_offset);
            let anchor_visible_column = visible_column_from_char_column(
                &buffer.line_text(anchor.line as usize),
                anchor.column as usize,
                tab_size,
            );
            let active_visible_column = visible_column_from_char_column(
                &buffer.line_text(active.line as usize),
                active.column as usize,
                tab_size,
            );
            ColumnSelectionBand {
                anchor_line: anchor.line,
                anchor_visible_column,
                active_line: active.line,
                active_visible_column,
            }
        };
        if line_delta != 0 {
            band.active_line = (band.active_line as i32 + line_delta).clamp(0, last_line) as u32;
        }
        if column_delta > 0 {
            let first = band.anchor_line.min(band.active_line) as usize;
            let last = band.anchor_line.max(band.active_line) as usize;
            let max_visible_column = (first..=last)
                .map(|line| {
                    let text = buffer.line_text(line);
                    visible_column_from_char_column(&text, text.chars().count(), tab_size)
                })
                .max()
                .unwrap_or(0);
            if band.active_visible_column < max_visible_column {
                band.active_visible_column = band
                    .active_visible_column
                    .saturating_add(column_delta as u32)
                    .min(max_visible_column);
            }
        } else if column_delta < 0 {
            band.active_visible_column = band
                .active_visible_column
                .saturating_sub(column_delta.unsigned_abs());
        }
        self.column_selection = Some(band);
        self.apply_column_selection_band();
    }

    /// Resolve the visible display row under `pointer.y` back to a buffer line,
    /// accounting for both folding and Quick Diff virtual removed rows.
    fn buffer_line_for_display_row(&self, display_row: usize) -> u32 {
        let underlying_row = self
            .fold_display_layout
            .as_ref()
            .map_or(display_row, |layout| layout.map_row(display_row));
        let line = self
            .inline_diff_layout
            .as_ref()
            .and_then(|layout| layout.row(underlying_row))
            .map(|row| match row {
                EditorDisplayRow::BufferLine(line) => line,
                EditorDisplayRow::RemovedLine { anchor_line, .. } => anchor_line,
            })
            .unwrap_or(underlying_row);
        line.min(self.document.buffer.len_lines().saturating_sub(1)) as u32
    }

    /// Convert a pointer position inside the editor viewport to a buffer line,
    /// character column and VS Code-style visible column. Positions outside the
    /// viewport clamp to its nearest visible row/column.
    fn editor_pointer_hit(
        &self,
        ui: &egui::Ui,
        content_rect: egui::Rect,
        pointer: egui::Pos2,
    ) -> Option<EditorPointerHit> {
        if self.editor_row_count() == 0 {
            return None;
        }
        let line_height = self.line_height().max(1.0);
        let rows = self.editor_row_count();
        let top = content_rect.top();
        let bottom = content_rect.bottom().max(top + line_height);
        let pointer_y = pointer.y.clamp(top, bottom);
        let display_y = (pointer_y - top + self.editor_scroll_offset).max(0.0);
        let display_row = ((display_y / line_height).floor() as usize).min(rows - 1);
        let line = self.buffer_line_for_display_row(display_row);
        let text = self.document.buffer.line_text(line as usize);
        let text_x = (pointer.x - content_rect.left() - self.text_x_offset()).max(0.0);
        let char_column = column_at_x(ui, &text, text_x, self.font_size());
        let visible_column =
            visible_column_from_char_column(&text, char_column as usize, self.tab_size());
        Some(EditorPointerHit {
            line,
            char_column,
            visible_column,
        })
    }

    fn column_pointer_hit(
        &self,
        ui: &egui::Ui,
        content_rect: egui::Rect,
        pointer: egui::Pos2,
    ) -> Option<(u32, u32)> {
        self.editor_pointer_hit(ui, content_rect, pointer)
            .map(|hit| (hit.line, hit.visible_column))
    }

    /// Auto-scroll when a mouse selection is dragged inside the top/bottom
    /// edge band or beyond the viewport. Returns true when the target offset
    /// changed; `pending_editor_scroll` is consumed by the next frame's
    /// ScrollArea so continuous dragging reaches off-screen lines.
    fn auto_scroll_pointer_drag(&mut self, pointer_y: f32, content_rect: egui::Rect) -> bool {
        let height = content_rect.height();
        if height <= 0.0 {
            return false;
        }
        let line_height = self.line_height().max(1.0);
        let edge = (height / 3.0).clamp(8.0, 24.0);
        let (delta, intensity) = if pointer_y < content_rect.top() + edge {
            let distance = content_rect.top() + edge - pointer_y;
            (
                -line_height * (0.4 + 0.6 * (distance / edge).clamp(0.0, 1.0)),
                true,
            )
        } else if pointer_y > content_rect.bottom() - edge {
            let distance = pointer_y - (content_rect.bottom() - edge);
            (
                line_height * (0.4 + 0.6 * (distance / edge).clamp(0.0, 1.0)),
                true,
            )
        } else {
            (0.0, false)
        };
        if !intensity {
            return false;
        }
        let rows = self.editor_row_count().max(1);
        let max_scroll = (rows as f32 * line_height - height).max(0.0);
        let current = self.editor_scroll_offset.clamp(0.0, max_scroll);
        let next = (current + delta).clamp(0.0, max_scroll);
        if (next - current).abs() <= 0.01 {
            return false;
        }
        self.editor_scroll_offset = next;
        self.pending_editor_scroll = Some(next);
        true
    }

    /// Track ordinary mouse-drag selection and Alt/Shift+Alt (or configured
    /// plain) rectangular dragging without breaking click gestures. Both drag
    /// modes share edge auto-scroll and display-row mapping.
    pub(super) fn handle_editor_pointer_drag(
        &mut self,
        ui: &egui::Ui,
        ctx: &egui::Context,
        content_rect: egui::Rect,
    ) {
        struct PointerSnapshot {
            alt: bool,
            ctrl: bool,
            shift: bool,
            primary_pressed: bool,
            primary_down: bool,
            any_released: bool,
            decided_drag: bool,
            press_origin: Option<egui::Pos2>,
            latest_pos: Option<egui::Pos2>,
        }
        let column_mode = self.column_selection_mode_enabled();
        let pointer = ctx.input(|input| PointerSnapshot {
            alt: input.modifiers.alt,
            ctrl: input.modifiers.ctrl || input.modifiers.command,
            shift: input.modifiers.shift,
            primary_pressed: input.pointer.primary_pressed(),
            primary_down: input.pointer.primary_down(),
            any_released: input.pointer.any_released(),
            decided_drag: input.pointer.is_decidedly_dragging(),
            press_origin: input.pointer.press_origin(),
            latest_pos: input.pointer.latest_pos(),
        });
        if pointer.primary_pressed {
            self.column_drag_origin = None;
            self.selection_drag_origin = None;
            if !pointer.ctrl {
                if let Some(origin) = pointer.press_origin.or(pointer.latest_pos) {
                    let text_left = content_rect.left() + self.text_x_offset();
                    if content_rect.y_range().contains(origin.y)
                        && origin.x >= text_left
                        && origin.x <= content_rect.right()
                    {
                        self.cancel_snippet_session();
                        if pointer.alt || column_mode {
                            self.column_drag_origin =
                                self.column_pointer_hit(ui, content_rect, origin);
                        } else if let Some(hit) = self.editor_pointer_hit(ui, content_rect, origin)
                        {
                            let origin_offset = if pointer.shift {
                                self.document.buffer.point_to_char(self.document.anchor)
                            } else {
                                self.document
                                    .buffer
                                    .point_to_char(Point::new(hit.line, hit.char_column))
                            };
                            self.selection_drag_origin = Some(origin_offset);
                        }
                    }
                }
            }
        }
        if self.column_drag_origin.is_none() && self.selection_drag_origin.is_none() {
            return;
        }
        let active_pos = pointer.latest_pos.or(pointer.press_origin);
        if pointer.decided_drag && pointer.primary_down {
            if let Some(pos) = active_pos {
                let _ = self.auto_scroll_pointer_drag(pos.y, content_rect);
            }
        }
        if pointer.decided_drag && (pointer.primary_down || pointer.any_released) {
            if let Some(pos) = active_pos {
                if let Some((anchor_line, anchor_visible_column)) = self.column_drag_origin {
                    if let Some(active) = self.column_pointer_hit(ui, content_rect, pos) {
                        self.selection_drag_origin = None;
                        self.column_selection = Some(ColumnSelectionBand {
                            anchor_line,
                            anchor_visible_column,
                            active_line: active.0,
                            active_visible_column: active.1,
                        });
                        self.apply_column_selection_band();
                        self.ensure_cursor_visible = false;
                        ctx.request_repaint();
                    }
                } else if let Some(anchor_offset) = self.selection_drag_origin {
                    if let Some(hit) = self.editor_pointer_hit(ui, content_rect, pos) {
                        let buffer_len = self.document.buffer.len_chars();
                        let anchor = self
                            .document
                            .buffer
                            .char_to_point(anchor_offset.min(buffer_len));
                        let active = self.document.buffer.char_to_point(
                            self.document
                                .buffer
                                .point_to_char(Point::new(hit.line, hit.char_column)),
                        );
                        self.column_selection = None;
                        self.column_drag_origin = None;
                        self.document.extra_selections.clear();
                        self.document.anchor = anchor;
                        self.document.cursor = active;
                        self.document.view.set_cursor(active);
                        self.ensure_cursor_visible = false;
                        self.lsp.hover = None;
                        self.status = format!("已选择至 {active}");
                        ctx.request_repaint();
                    }
                }
            }
        }
        if pointer.any_released {
            self.column_drag_origin = None;
            self.selection_drag_origin = None;
        }
    }

    fn extend_selection_to_point(&mut self, point: Point) {
        self.cancel_snippet_session();
        self.column_selection = None;
        self.column_drag_origin = None;
        self.selection_drag_origin = None;
        self.document.extra_selections.clear();
        self.document.cursor = point;
        self.document.view.set_cursor(point);
        self.ensure_cursor_visible = false;
        self.lsp.hover = None;
        self.status = format!("已选择至 {point}");
    }

    fn extend_column_selection_to_point(&mut self, point: Point) {
        self.cancel_snippet_session();
        let tab_size = self.tab_size();
        let (anchor_line, anchor_visible_column) = if let Some(band) = self.column_selection {
            (band.anchor_line, band.anchor_visible_column)
        } else {
            let anchor = self.document.anchor;
            let text = self.document.buffer.line_text(anchor.line as usize);
            (
                anchor.line,
                visible_column_from_char_column(&text, anchor.column as usize, tab_size),
            )
        };
        let line_text = self.document.buffer.line_text(point.line as usize);
        let active_visible_column =
            visible_column_from_char_column(&line_text, point.column as usize, tab_size);
        self.column_selection = Some(ColumnSelectionBand {
            anchor_line,
            anchor_visible_column,
            active_line: point.line,
            active_visible_column,
        });
        self.apply_column_selection_band();
        self.ensure_cursor_visible = false;
    }

    /// Escape first exits an active snippet, otherwise removes secondary
    /// cursors while preserving the primary selection and caret.
    fn escape_editor(&mut self) {
        if self.snippet_session.is_some() {
            self.cancel_snippet_session();
        } else if !self.document.extra_selections.is_empty() || self.column_selection.is_some() {
            self.document.extra_selections.clear();
            self.column_selection = None;
            self.column_drag_origin = None;
            self.selection_drag_origin = None;
            self.document.view.set_cursor(self.document.cursor);
            self.status = "已收起额外光标".into();
        }
    }

    /// Move every cursor/selection by one word in `left` or `right`
    /// direction. Without `extend`, the active end crosses the boundary and
    /// collapses; with `extend`, the normalized selection start stays anchored
    /// while the active end moves, matching VS Code's cursorWord* commands.
    fn move_by_word(&mut self, left: bool, extend: bool) {
        self.snippet_session = None;
        self.column_selection = None;
        self.column_drag_origin = None;
        let buffer = &self.document.buffer;
        let primary_start = buffer
            .point_to_char(self.document.anchor)
            .min(buffer.point_to_char(self.document.cursor));
        let primary_end = buffer
            .point_to_char(self.document.anchor)
            .max(buffer.point_to_char(self.document.cursor));
        let primary_active = buffer.point_to_char(self.document.cursor);
        let mut requests = vec![(primary_start, primary_end, primary_active, true)];
        for &(start, end) in &self.document.extra_selections {
            let (start, end) = (start.min(end), start.max(end));
            requests.push((start, end, end, false));
        }

        let mut primary = SelectionRange::caret(primary_active);
        let mut primary_reverse = false;
        let mut extras = Vec::new();
        for (start, _end, active, is_primary) in requests {
            let boundary = if left {
                prev_word_boundary(buffer.rope(), active)
            } else {
                next_word_boundary(buffer.rope(), active)
            };
            let (from, to, reverse) = if extend {
                if boundary < start {
                    (boundary, start, true)
                } else {
                    (start, boundary, false)
                }
            } else {
                (boundary, boundary, false)
            };
            let range = SelectionRange::new(from, to);
            if is_primary {
                primary = range;
                primary_reverse = reverse;
            } else {
                extras.push(range);
            }
        }
        self.set_primary_aware_selections(primary, primary_reverse, extras);
        self.lsp.hover = None;
        self.status = match (left, extend) {
            (true, true) => "向左按词扩展选区",
            (false, true) => "向右按词扩展选区",
            (true, false) => "向左按词移动",
            (false, false) => "向右按词移动",
        }
        .into();
    }

    /// Delete the selection or one word in the requested direction for every
    /// cursor in a single undoable transaction. Selection deletion always
    /// collapses to the normalized selection start, while collapsed cursors
    /// use the line-aware ranges from `rc-core::motion`.
    fn delete_word(&mut self, left: bool) {
        self.snippet_session = None;
        let buffer = &self.document.buffer;
        let primary_start = buffer
            .point_to_char(self.document.anchor)
            .min(buffer.point_to_char(self.document.cursor));
        let primary_end = buffer
            .point_to_char(self.document.anchor)
            .max(buffer.point_to_char(self.document.cursor));
        let primary_active = buffer.point_to_char(self.document.cursor);
        let mut requests = vec![(primary_start, primary_end, primary_active, true)];
        for &(start, end) in &self.document.extra_selections {
            let (start, end) = (start.min(end), start.max(end));
            requests.push((start, end, end, false));
        }

        let mut deletions = Vec::new();
        let mut destinations = Vec::with_capacity(requests.len());
        for (start, end, active, is_primary) in requests {
            let range = if start < end {
                start..end
            } else if left {
                delete_word_left_range(buffer.rope(), active)
            } else {
                delete_word_right_range(buffer.rope(), active)
            };
            let target = if range.is_empty() {
                active
            } else {
                range.start
            };
            destinations.push((is_primary, target));
            if !range.is_empty() {
                deletions.push(SelectionRange::new(range.start, range.end));
            }
        }
        if deletions.is_empty() {
            return;
        }
        let merged = normalize_selections(&deletions, buffer.len_chars());
        let edits: Vec<Edit> = merged
            .iter()
            .map(|range| {
                Edit::delete(
                    range.start,
                    range.end,
                    buffer.text_range(range.start..range.end),
                )
            })
            .collect();
        let transaction = Transaction::from_edits(edits);
        let before_selections = self.capture_selection_state();
        self.document.buffer.apply(&transaction);
        self.document.dirty = true;

        let map_position = |position: usize| {
            let mut removed = 0usize;
            for range in &merged {
                if position >= range.end {
                    removed += range.end - range.start;
                } else if position > range.start {
                    removed += position - range.start;
                }
            }
            position.saturating_sub(removed)
        };
        let mut primary = SelectionRange::caret(map_position(destinations[0].1));
        let mut extras = Vec::new();
        for (is_primary, target) in destinations.into_iter().skip(1) {
            let mapped = SelectionRange::caret(map_position(target));
            if is_primary {
                primary = mapped;
            } else {
                extras.push(mapped);
            }
        }
        self.set_primary_aware_selections(primary, false, extras);
        let after_selections = self.capture_selection_state();
        self.document.history.push_with_selection_states(
            transaction.clone(),
            Merge::None,
            before_selections,
            after_selections,
        );
        self.refresh_view_with_transaction(&transaction);
        self.document.view.set_cursor(self.document.cursor);
        self.status = if left {
            "已删除左侧词"
        } else {
            "已删除右侧词"
        }
        .into();
    }

    /// 全选。
    fn select_all(&mut self) {
        self.cancel_snippet_session();
        self.column_selection = None;
        self.column_drag_origin = None;
        self.document.extra_selections.clear();
        self.document.anchor = Point::ZERO;
        let last = self.document.buffer.len_lines().saturating_sub(1);
        self.document.cursor = Point::new(
            last as u32,
            self.document.buffer.line_text(last).chars().count() as u32,
        );
        self.document.view.set_cursor(self.document.cursor);
        self.status = "全选".into();
    }

    /// Undo one history entry. Entries with selection metadata restore the
    /// exact primary direction and all extra selections; regular edits keep
    /// the legacy cursor placement at the first/last edit boundary.
    fn undo_once(&mut self) {
        self.snippet_session = None;
        self.column_selection = None;
        self.column_drag_origin = None;
        let Some((tx, selections)) = self
            .document
            .history
            .undo_with_selection_states(&mut self.document.buffer)
        else {
            return;
        };
        if let Some((before, _after)) = selections {
            self.restore_selection_state(&before);
        } else {
            let point = self.cursor_after_undo(&tx);
            self.document.cursor = point;
            self.document.anchor = point;
            self.document.extra_selections.clear();
            self.document.view.set_cursor(point);
        }
        self.document.dirty = true;
        self.ensure_cursor_visible = true;
        let applied = tx.invert();
        self.refresh_view_with_transaction(&applied);
        self.document.view.set_cursor(self.document.cursor);
    }

    fn redo_once(&mut self) {
        self.snippet_session = None;
        self.column_selection = None;
        self.column_drag_origin = None;
        let Some((tx, selections)) = self
            .document
            .history
            .redo_with_selection_states(&mut self.document.buffer)
        else {
            return;
        };
        if let Some((_before, after)) = selections {
            self.restore_selection_state(&after);
        } else {
            let point = self.cursor_after_redo(&tx);
            self.document.cursor = point;
            self.document.anchor = point;
            self.document.extra_selections.clear();
            self.document.view.set_cursor(point);
        }
        self.document.dirty = true;
        self.ensure_cursor_visible = true;
        self.refresh_view_with_transaction(&tx);
        self.document.view.set_cursor(self.document.cursor);
    }

    /// 撤销后把光标放到被撤销编辑的起点。
    fn cursor_after_undo(&self, tx: &Transaction) -> Point {
        tx.edits
            .first()
            .map(|e| self.document.buffer.char_to_point(e.start))
            .unwrap_or(self.document.cursor)
    }

    /// 重做后把光标放到编辑终点。
    fn cursor_after_redo(&self, tx: &Transaction) -> Point {
        tx.edits
            .last()
            .map(|e| {
                self.document
                    .buffer
                    .char_to_point(e.start + e.new_text.chars().count())
            })
            .unwrap_or(self.document.cursor)
    }

    /// 处理输入法事件：组合期只显示预编辑，提交时才写入缓冲。
    fn handle_ime(&mut self, event: egui::ImeEvent) {
        match event {
            egui::ImeEvent::Preedit { text, .. } => {
                self.preedit = text;
                self.status = "输入法组合中".into();
            }
            egui::ImeEvent::Commit(text) => {
                self.preedit.clear();
                self.insert_text(&text);
            }
            _ => {}
        }
    }

    /// 打开查找或替换面板。
    fn open_find(&mut self, replace: bool) {
        self.palette_open = false;
        if self.find.query.is_empty() {
            if let Some((start, end)) = self.selection_offsets() {
                self.find.query = self.document.buffer.text_range(start..end);
            }
        }
        let cursor = self.document.buffer.point_to_char(self.document.cursor);
        self.find.open(replace, &self.document.buffer, cursor);
        self.focus_find_query = true;
    }

    /// 选中一个匹配并滚动到可见区域。
    fn select_match(&mut self, range: std::ops::Range<usize>) {
        self.snippet_session = None;
        self.column_selection = None;
        self.column_drag_origin = None;
        let start = self.document.buffer.char_to_point(range.start);
        let end = self.document.buffer.char_to_point(range.end);
        self.document.extra_selections.clear();
        self.document.anchor = start;
        self.document.cursor = end;
        self.document.view.set_cursor(end);
        self.ensure_cursor_visible = true;
    }

    fn find_next(&mut self) {
        if let Some(range) = self.find.select_next() {
            self.select_match(range);
        }
    }

    fn find_previous(&mut self) {
        if let Some(range) = self.find.select_previous() {
            self.select_match(range);
        }
    }

    fn replace_current(&mut self) {
        self.snippet_session = None;
        let Some(tx) = self.find.replace_current(&mut self.document.buffer) else {
            return;
        };
        let fallback = tx.edits.first().map(|edit| {
            self.document
                .buffer
                .char_to_point(edit.start + edit.new_text.chars().count())
        });
        self.document.history.push(tx.clone(), Merge::None);
        self.document.dirty = true;
        self.refresh_view_with_transaction(&tx);
        if let Some(range) = self.find.selected_range() {
            self.select_match(range);
        } else if let Some(point) = fallback {
            self.document.cursor = point;
            self.document.anchor = point;
            self.document.view.set_cursor(point);
            self.ensure_cursor_visible = true;
        }
    }

    fn replace_all(&mut self) {
        self.snippet_session = None;
        let Some(tx) = self.find.replace_all(&mut self.document.buffer) else {
            return;
        };
        self.document.history.push(tx.clone(), Merge::None);
        self.document.dirty = true;
        self.refresh_view_with_transaction(&tx);
        if let Some(range) = self.find.selected_range() {
            self.select_match(range);
        }
        self.status = "已替换全部匹配".into();
    }

    fn keybinding_command(&self, key: egui::Key, modifiers: &egui::Modifiers) -> Option<String> {
        let chord = key_chord(key, modifiers)?;
        let context = ConditionContext::new()
            .with("editorTextFocus", true)
            .with("inputFocus", false);
        self.keymap
            .resolve_best(&chord, &context)
            .map(|binding| binding.command.clone())
    }

    /// Feed one key press into the keymap, handling multi-chord sequences
    /// (`ctrl+k ctrl+s`). An exact command wins immediately, a strict enabled
    /// prefix is buffered and reported as pending, and anything else clears the
    /// buffer so the caller can fall back to the key's own single binding.
    fn resolve_keybinding_input(
        &mut self,
        key: egui::Key,
        modifiers: &egui::Modifiers,
    ) -> KeybindingOutcome {
        let Some(spec) = key_chord(key, modifiers) else {
            self.pending_chord.clear();
            return KeybindingOutcome::NoMatch;
        };
        let mut sequence = std::mem::take(&mut self.pending_chord);
        sequence.push(Chord::parse(&spec));
        let context = ConditionContext::new()
            .with("editorTextFocus", true)
            .with("inputFocus", false);
        if let Some(binding) = self.keymap.resolve_sequence_best(&sequence, &context) {
            return KeybindingOutcome::Command(binding.command.clone());
        }
        if self.keymap.is_chord_prefix(&sequence, &context) {
            let labels = sequence
                .iter()
                .map(Chord::label)
                .collect::<Vec<_>>()
                .join(" ");
            self.status = format!("快捷键前缀 {labels}，等待下一键（Esc 取消）");
            self.pending_chord = sequence;
            return KeybindingOutcome::Pending;
        }
        KeybindingOutcome::NoMatch
    }

    fn open_workspace_search(&mut self, replace: bool) {
        self.explorer_open = true;
        self.sidebar_view = SidebarView::Search;
        self.workspace_search.open(replace);
        self.palette_open = false;
        self.find.close();
    }

    fn load_theme_file(&mut self, path: &Path) -> Result<(), String> {
        let xml = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
        let theme = Theme::from_tmtheme(&xml).map_err(|error| error.to_string())?;
        let name = theme.name.clone();
        self.document.view.set_theme(theme);
        self.minimap.invalidate();
        self.status = format!("已加载主题 {name}");
        Ok(())
    }

    pub(super) fn begin_file_prompt(&mut self, kind: FilePromptKind) {
        match &kind {
            FilePromptKind::Delete(paths) if paths.is_empty() => {
                self.status = "请先在资源管理器中选择文件或文件夹".into();
                return;
            }
            FilePromptKind::Rename(path) if !path.starts_with(&self.workspace_root) => {
                self.status = "重命名目标不在当前工作区内".into();
                return;
            }
            _ => {}
        }
        let mut input = String::new();
        if let FilePromptKind::Rename(path) = &kind {
            input = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
        }
        self.file_prompt = Some(FilePrompt {
            kind,
            input,
            focus: true,
        });
    }

    fn relative_for_input(&self, input: &str) -> PathBuf {
        let input = Path::new(input.trim());
        if input.is_absolute() {
            return input.to_path_buf();
        }
        let mut base = self
            .explorer_selection
            .active()
            .and_then(|selected| {
                selected
                    .strip_prefix(&self.workspace_root)
                    .ok()
                    .map(Path::to_path_buf)
            })
            .unwrap_or_default();
        if !base.as_os_str().is_empty() && !base.is_dir() {
            base.pop();
        }
        base.join(input)
    }

    /// Refresh the Explorer after a filesystem mutation, pruning stale
    /// selections and keeping search, Git, and external-change watches in sync.
    pub(super) fn refresh_explorer_after_fs_change(&mut self) {
        self.explorer_selection.prune_missing();
        self.explorer.refresh();
        self.workspace_files =
            list_files(&self.workspace_root, &SearchOptions::default()).unwrap_or_default();
        self.git.refresh();
        self.sync_file_monitor_with_open_tabs();
    }

    /// Rewrite open-tab, document, LSP and file-monitor identities after a
    /// successful move without reloading buffers or losing undo history.
    fn remap_open_paths_after_move(&mut self, moves: &[(PathBuf, PathBuf)]) {
        if moves.is_empty() {
            return;
        }
        for (old, _) in moves {
            self.file_monitor.unwatch(old);
            self.lsp.did_close(old);
            for manager in self.lsp_inactive.values_mut() {
                manager.did_close(old);
            }
        }
        self.tabs.remap_paths(moves);
        if let Some(mapped) = remap_path(&self.document.path, moves) {
            self.document.remap_path(mapped);
        }
        if let Some(tabs) = self.inactive_tabs.as_mut() {
            tabs.remap_paths(moves);
        }
        if let Some(document) = self.inactive_document.as_mut() {
            if let Some(mapped) = remap_path(&document.path, moves) {
                document.remap_path(mapped);
            }
        }
        self.git_blame
            .set_document(&self.workspace_root, &self.document.path);
        self.quick_diff
            .set_document(&self.workspace_root, &self.document.path);
        self.sync_lsp_document();
        self.sync_file_monitor_with_open_tabs();
    }

    /// Move selected Explorer paths into `target_dir`. The entire batch is
    /// preflighted by `FileOperations::rename_many` so a conflict or invalid
    /// target leaves every source untouched; successful moves rewrite any
    /// open tabs and select the destinations for follow-up actions.
    pub(super) fn move_explorer_paths(&mut self, paths: &[PathBuf], target_dir: &Path) -> bool {
        let paths = crate::explorer::normalize_move_paths(paths);
        if paths.is_empty() {
            self.status = "请先在资源管理器中选择要移动的项目".into();
            return false;
        }
        let target_dir =
            std::fs::canonicalize(target_dir).unwrap_or_else(|_| target_dir.to_path_buf());
        if !target_dir.starts_with(&self.workspace_root) || !target_dir.is_dir() {
            self.status = "移动目标必须是当前工作区内的文件夹".into();
            return false;
        }
        let Ok(target_relative) = target_dir.strip_prefix(&self.workspace_root) else {
            self.status = "移动目标不在当前工作区内".into();
            return false;
        };
        let mut requests: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut old_paths: Vec<PathBuf> = Vec::new();
        for source in &paths {
            if source == &target_dir || target_dir.starts_with(source) {
                self.status = "不能把文件夹移动到自身或其子文件夹中".into();
                self.explorer_drag_paths = None;
                self.explorer_drop_target = None;
                return false;
            }
            if source.parent() == Some(target_dir.as_path()) {
                continue;
            }
            let Some(file_name) = source.file_name() else {
                self.status = "无法确定源文件名".into();
                return false;
            };
            let Ok(from_relative) = source.strip_prefix(&self.workspace_root) else {
                self.status = "源路径不在当前工作区内".into();
                return false;
            };
            requests.push((from_relative.to_path_buf(), target_relative.join(file_name)));
            old_paths.push(source.clone());
        }
        if requests.is_empty() {
            self.status = "所选项目已位于该文件夹中".into();
            self.explorer_drag_paths = None;
            self.explorer_drop_target = None;
            return false;
        }
        let Ok(operations) = FileOperations::new(&self.workspace_root) else {
            self.status = "无法打开工作区文件操作".into();
            return false;
        };
        self.explorer_drag_paths = None;
        self.explorer_drop_target = None;
        match operations.rename_many(&requests) {
            Ok(destinations) => {
                let mapping: Vec<(PathBuf, PathBuf)> =
                    old_paths.into_iter().zip(destinations).collect();
                let moved_count = mapping.len();
                if target_dir != self.workspace_root {
                    self.explorer.expand(&target_dir);
                }
                self.remap_open_paths_after_move(&mapping);
                self.explorer_selection.clear();
                self.refresh_explorer_after_fs_change();
                let visible = self.explorer_visible_paths();
                let destinations: Vec<PathBuf> =
                    mapping.iter().map(|(_, target)| target.clone()).collect();
                let visible_destinations: Vec<PathBuf> = visible
                    .iter()
                    .filter(|path| destinations.contains(path))
                    .cloned()
                    .collect();
                for (index, path) in visible_destinations.iter().enumerate() {
                    if index == 0 {
                        self.explorer_selection.select_single(path);
                    } else {
                        self.explorer_selection.click(
                            &visible,
                            path,
                            crate::explorer::ExplorerSelectMode::Toggle,
                        );
                    }
                }
                if self.explorer_selection.is_empty() {
                    if let Some(path) = destinations.first() {
                        self.explorer_selection.select_single(path);
                    }
                }
                self.status = format!("已移动 {moved_count} 项");
                true
            }
            Err(error) => {
                self.status = format!("移动失败（未覆盖任何现有文件）: {error}");
                false
            }
        }
    }

    pub(super) fn submit_file_prompt(&mut self, confirm: bool) {
        let Some(prompt) = self.file_prompt.take() else {
            return;
        };
        if !confirm {
            return;
        }
        let Ok(ops) = FileOperations::new(&self.workspace_root) else {
            self.status = "无法打开工作区文件操作".into();
            return;
        };
        let result: Result<Option<PathBuf>, String> = match prompt.kind.clone() {
            FilePromptKind::NewFile => {
                if prompt.input.trim().is_empty() {
                    self.file_prompt = Some(prompt);
                    return;
                }
                let relative = self.relative_for_input(&prompt.input);
                ops.create_file(&relative, "")
                    .map(Some)
                    .map_err(|e| e.to_string())
            }
            FilePromptKind::NewFolder => {
                if prompt.input.trim().is_empty() {
                    self.file_prompt = Some(prompt);
                    return;
                }
                let relative = self.relative_for_input(&prompt.input);
                ops.create_directory(&relative)
                    .map(Some)
                    .map_err(|e| e.to_string())
            }
            FilePromptKind::Rename(path) => {
                let name = prompt.input.trim();
                if name.is_empty() || name.contains('/') || name.contains('\\') {
                    self.status = "重命名只接受文件名，不接受路径分隔符".into();
                    return;
                }
                let from = path
                    .strip_prefix(&self.workspace_root)
                    .unwrap_or(&path)
                    .to_path_buf();
                let mut to = from.clone();
                to.set_file_name(name);
                ops.rename(&from, &to).map(Some).map_err(|e| e.to_string())
            }
            FilePromptKind::Delete(paths) => {
                let mut deleted = 0usize;
                let mut failure = None;
                for path in &paths {
                    let relative = path.strip_prefix(&self.workspace_root).unwrap_or(path);
                    match ops.delete(relative) {
                        Ok(()) => deleted += 1,
                        Err(error) => {
                            failure = Some((path.clone(), error));
                            break;
                        }
                    }
                }
                match failure {
                    Some((path, error)) => Err(format!(
                        "已删除 {deleted} 项；{}: {error}",
                        relative_display(&path, &self.workspace_root)
                    )),
                    None => Ok(None),
                }
            }
        };
        match result {
            Ok(changed) => {
                let mut selected_after = changed.clone();
                match (&prompt.kind, &changed) {
                    (FilePromptKind::Rename(old), Some(new)) => {
                        // Keep existing tabs/history alive under the new URI
                        // and remap descendants when a folder is renamed.
                        self.remap_open_paths_after_move(&[(old.clone(), new.clone())]);
                        selected_after = Some(new.clone());
                    }
                    (FilePromptKind::NewFile, Some(path)) if path.is_file() => {
                        self.open_path(path.clone());
                    }
                    _ => {}
                }
                self.explorer_keyboard_active = false;
                self.refresh_explorer_after_fs_change();
                if let Some(path) = selected_after {
                    if path.exists() {
                        self.explorer_selection.select_single(&path);
                    }
                }
                self.status = match &prompt.kind {
                    FilePromptKind::Delete(paths) => format!("已删除 {} 项", paths.len()),
                    FilePromptKind::Rename(_) => "已重命名".into(),
                    FilePromptKind::NewFile => "已创建文件".into(),
                    FilePromptKind::NewFolder => "已创建文件夹".into(),
                };
            }
            Err(error) => {
                self.explorer_keyboard_active = false;
                self.status = format!("文件操作失败: {error}");
                // A multi-delete can stop after earlier entries were removed;
                // refresh even on failure so stale rows/tabs never linger.
                if matches!(prompt.kind, FilePromptKind::Delete(_)) {
                    self.refresh_explorer_after_fs_change();
                }
            }
        }
    }

    fn explorer_visible_paths(&self) -> Vec<PathBuf> {
        self.explorer
            .entries()
            .iter()
            .map(|entry| entry.path.clone())
            .collect()
    }

    fn explorer_entry_is_dir(&self, path: &Path) -> bool {
        self.explorer
            .entries()
            .iter()
            .find(|entry| entry.path == path)
            .is_some_and(|entry| entry.is_dir)
    }

    /// Handle Explorer-only keys while preserving global keybindings. The
    /// caller keeps editor text focus so Ctrl+P/Ctrl+Shift+E and friends still
    /// reach the normal keybinding pipeline when this returns false.
    fn handle_explorer_keyboard(&mut self, events: &[egui::Event], ctx: &egui::Context) -> bool {
        let visible = self.explorer_visible_paths();
        let mut handled = false;
        for event in events {
            match event {
                egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } => {
                    if *key == egui::Key::Escape {
                        self.explorer_keyboard_active = false;
                        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
                        return true;
                    }
                    if *key == egui::Key::F2 && !modifiers.ctrl && !modifiers.command {
                        let paths = self.explorer_selection.paths_in_order(&visible);
                        if paths.len() == 1 {
                            self.begin_file_prompt(FilePromptKind::Rename(paths[0].clone()));
                        } else {
                            self.status = "重命名需要恰好选择一个文件或文件夹".into();
                        }
                        return true;
                    }
                    if *key == egui::Key::Delete && !modifiers.alt {
                        let paths = self.explorer_selection.paths_in_order(&visible);
                        if paths.is_empty() {
                            self.status = "请先在资源管理器中选择文件或文件夹".into();
                        } else {
                            self.begin_file_prompt(FilePromptKind::Delete(paths));
                        }
                        return true;
                    }

                    let command = modifiers.ctrl || modifiers.command;
                    if command {
                        if *key == egui::Key::A && !modifiers.shift && !modifiers.alt {
                            self.explorer_selection.select_all(&visible);
                            self.status = format!(
                                "已选择资源管理器中的 {} 项",
                                self.explorer_selection.len()
                            );
                            return true;
                        }
                        continue;
                    }
                    if modifiers.alt {
                        continue;
                    }

                    match key {
                        egui::Key::ArrowDown
                        | egui::Key::ArrowUp
                        | egui::Key::Home
                        | egui::Key::End => {
                            if visible.is_empty() {
                                continue;
                            }
                            let current = self
                                .explorer_selection
                                .active()
                                .and_then(|active| visible.iter().position(|path| path == active));
                            let target_index = match key {
                                egui::Key::ArrowDown => current
                                    .map(|index| (index + 1).min(visible.len() - 1))
                                    .unwrap_or(0),
                                egui::Key::ArrowUp => current
                                    .map(|index| index.saturating_sub(1))
                                    .unwrap_or(visible.len() - 1),
                                egui::Key::Home => 0,
                                egui::Key::End => visible.len() - 1,
                                _ => unreachable!(),
                            };
                            let target = visible[target_index].clone();
                            if modifiers.shift {
                                self.explorer_selection.click(
                                    &visible,
                                    &target,
                                    crate::explorer::ExplorerSelectMode::Range,
                                );
                            } else {
                                self.explorer_selection.select_single(&target);
                            }
                            self.pending_explorer_reveal = Some(target.clone());
                            if !self.explorer_entry_is_dir(&target) {
                                self.preview_path(target);
                            }
                            handled = true;
                        }
                        egui::Key::Enter => {
                            let Some(target) =
                                self.explorer_selection.active().map(Path::to_path_buf)
                            else {
                                continue;
                            };
                            if self.explorer_entry_is_dir(&target) {
                                self.explorer.toggle(&target);
                                self.pending_explorer_reveal = Some(target);
                            } else {
                                self.open_path(target);
                                self.explorer_keyboard_active = false;
                                ctx.memory_mut(|memory| memory.request_focus(editor_id()));
                            }
                            return true;
                        }
                        egui::Key::Space => {
                            if let Some(active) =
                                self.explorer_selection.active().map(Path::to_path_buf)
                            {
                                self.explorer_selection.click(
                                    &visible,
                                    &active,
                                    crate::explorer::ExplorerSelectMode::Toggle,
                                );
                            }
                            handled = true;
                        }
                        _ => {}
                    }
                }
                // Plain text/paste must not leak into the editor while the
                // Explorer is logically focused. Global chords arrive as Key
                // events and were already allowed to fall through above.
                egui::Event::Text(_)
                | egui::Event::Paste(_)
                | egui::Event::Copy
                | egui::Event::Cut => handled = true,
                _ => {}
            }
        }
        handled
    }

    fn ensure_terminal(&mut self) {
        if self.terminals.is_empty() {
            let cwd = terminal_cwd(&self.workspace_root);
            let (_, result) = self.terminals.spawn(Some(&cwd));
            if let Err(error) = result {
                self.status = format!("终端启动失败: {error}");
            }
        }
        self.terminal_focus = true;
    }

    fn new_terminal(&mut self) {
        let cwd = terminal_cwd(&self.workspace_root);
        let (_, result) = self.terminals.spawn(Some(&cwd));
        if let Err(error) = result {
            self.status = format!("终端启动失败: {error}");
        } else if let Some(instance) = self.terminals.active() {
            self.status = format!("已新建终端 {}", instance.label);
        }
        self.terminal_keyboard_active = true;
        self.terminal_focus = true;
        self.bottom_panel = Some(BottomPanelTab::Terminal);
    }

    pub(super) fn activate_terminal(&mut self, index: usize) {
        if self.terminals.activate(index) {
            self.terminal_keyboard_active = true;
            self.terminal_focus = true;
            if let Some(instance) = self.terminals.active() {
                self.status = format!("终端 {}", instance.label);
            }
        }
    }

    pub(super) fn close_terminal(&mut self, index: usize) {
        if !self.terminals.close(index) {
            return;
        }
        if self.terminals.is_empty() {
            self.bottom_panel = None;
            self.terminal_keyboard_active = false;
            self.overlay_was_open = true;
            self.status = "已关闭最后一个终端".into();
        } else {
            self.terminal_keyboard_active = true;
            self.terminal_focus = true;
            self.status = "已关闭终端".into();
        }
    }

    fn show_bottom_panel(&mut self, tab: BottomPanelTab) {
        self.bottom_panel = Some(tab);
        if tab == BottomPanelTab::Terminal {
            self.ensure_terminal();
        } else {
            self.terminal_keyboard_active = false;
        }
        if tab == BottomPanelTab::DebugConsole {
            self.debug.console_focus_requested = true;
            self.overlay_was_open = true;
        }
    }

    fn toggle_bottom_panel(&mut self, tab: BottomPanelTab) {
        if self.bottom_panel == Some(tab) {
            self.bottom_panel = None;
            if tab == BottomPanelTab::Terminal {
                self.terminal_keyboard_active = false;
            }
        } else {
            self.show_bottom_panel(tab);
        }
    }

    fn toggle_terminal(&mut self) {
        self.toggle_bottom_panel(BottomPanelTab::Terminal);
    }

    fn toggle_output_panel(&mut self) {
        self.toggle_bottom_panel(BottomPanelTab::Output);
    }

    fn toggle_problems_panel(&mut self) {
        self.toggle_bottom_panel(BottomPanelTab::Problems);
    }

    fn show_debug_console(&mut self) {
        self.show_bottom_panel(BottomPanelTab::DebugConsole);
    }

    pub(super) fn continue_or_start_debug(&mut self) {
        let active_file = self.document.path.clone();
        if self.debug.is_stopped() {
            let result = self.debug.continue_or_start(Some(&active_file));
            self.finish_debug_start(result, true, false);
            return;
        }
        self.start_new_debug(&active_file, false);
    }

    fn start_new_debug(&mut self, active_file: &Path, restarting: bool) {
        let config = match self.debug.prepare_start(Some(active_file)) {
            Ok(config) => config,
            Err(error) => {
                self.explorer_open = true;
                self.sidebar_view = SidebarView::Debug;
                self.status = error;
                return;
            }
        };
        if let Some(label) = config.pre_launch_task.clone() {
            self.begin_prelaunch_debug(config, label, restarting);
        } else {
            let result = self.debug.start_prepared(config);
            self.finish_debug_start(result, false, restarting);
        }
    }

    fn begin_prelaunch_debug(
        &mut self,
        config: rc_dap::LaunchConfiguration,
        task_label: String,
        restarting: bool,
    ) {
        self.explorer_open = true;
        self.sidebar_view = SidebarView::Debug;
        if let Err(error) = self.reload_workspace_tasks() {
            self.status = error;
            return;
        }
        let Some(task) = self
            .workspace_tasks
            .iter()
            .find(|task| task.label == task_label)
            .cloned()
        else {
            let message = format!(
                "preLaunchTask `{task_label}` 未找到，无法启动调试 `{}`",
                config.name
            );
            self.status = message.clone();
            self.debug.status = message;
            return;
        };
        self.pending_debug_start = Some(PendingDebugStart {
            config,
            task_label: task_label.clone(),
            restarting,
        });
        self.status = format!("preLaunchTask 运行中: {task_label}（完成或就绪后启动调试）");
        if !self.run_task(task) {
            self.pending_debug_start = None;
        }
    }

    fn launch_pending_debug(&mut self) {
        let Some(PendingDebugStart {
            config,
            task_label,
            restarting,
        }) = self.pending_debug_start.take()
        else {
            return;
        };
        let name = config.name.clone();
        let result = self.debug.start_prepared(config);
        if result.is_ok() {
            self.status = format!("preLaunchTask `{task_label}` 已完成，开始调试: {name}");
        }
        self.finish_debug_start(result, false, restarting);
    }

    fn finish_debug_start(
        &mut self,
        result: Result<String, String>,
        was_stopped: bool,
        restarting: bool,
    ) {
        match result {
            Ok(name) => {
                self.explorer_open = true;
                self.sidebar_view = SidebarView::Debug;
                if was_stopped {
                    self.status = format!("继续调试: {name}");
                } else {
                    self.bottom_panel = Some(BottomPanelTab::DebugConsole);
                    self.debug.console_focus_requested = true;
                    self.terminal_keyboard_active = false;
                    self.overlay_was_open = true;
                    self.status = if restarting {
                        format!("正在重启调试: {name}")
                    } else {
                        format!("开始调试: {name}")
                    };
                }
            }
            Err(error) => {
                self.explorer_open = true;
                self.sidebar_view = SidebarView::Debug;
                self.status = error;
            }
        }
    }

    pub(super) fn restart_debug(&mut self) {
        let active_file = self.document.path.clone();
        self.debug.reset_session();
        self.start_new_debug(&active_file, true);
    }

    pub(super) fn edit_debug_breakpoint_at_cursor(&mut self) {
        let path = self.document.path.clone();
        let line = self.document.cursor.line + 1;
        if self.debug.open_breakpoint_editor(&path, line) {
            self.overlay_was_open = true;
            self.status = format!("编辑断点 {}:{line}", path.display());
        } else {
            self.status = self.debug.status.clone();
        }
    }
    fn pause_debug(&mut self) {
        if self.debug.pause() {
            self.status = self.debug.status.clone();
        } else {
            self.status = "当前无法暂停调试".into();
        }
    }

    fn stop_debug(&mut self) {
        self.debug.stop();
        if !self.debug.status.is_empty() {
            self.status = self.debug.status.clone();
        }
    }

    fn step_over_debug(&mut self) {
        if self.debug.step_over() {
            self.status = self.debug.status.clone();
        } else {
            self.status = "当前无法单步跳过".into();
        }
    }

    fn step_into_debug(&mut self) {
        if self.debug.step_into() {
            self.status = self.debug.status.clone();
        } else {
            self.status = "当前无法单步进入".into();
        }
    }

    fn step_out_debug(&mut self) {
        if self.debug.step_out() {
            self.status = self.debug.status.clone();
        } else {
            self.status = "当前无法单步跳出".into();
        }
    }

    pub(super) fn toggle_debug_breakpoint_at_cursor(&mut self) {
        let line = self.document.cursor.line + 1;
        let path = self.document.path.clone();
        let enabled = self.debug.toggle_breakpoint(&path, line);
        self.status = if enabled {
            format!("已添加断点：第 {line} 行")
        } else {
            format!("已移除断点：第 {line} 行")
        };
    }

    pub(super) fn toggle_debug_breakpoint(&mut self, path: PathBuf, line: u32) {
        let enabled = self.debug.toggle_breakpoint(&path, line);
        self.status = if enabled {
            format!("已添加断点：{}:{line}", path.display())
        } else {
            format!("已移除断点：{}:{line}", path.display())
        };
    }

    pub(super) fn open_debug_configuration(&mut self) {
        let active_file = self.document.path.clone();
        match self.debug.ensure_launch_file() {
            Ok(path) => {
                self.open_path(path.clone());
                self.debug.reload(Some(&active_file));
                self.explorer_open = true;
                self.sidebar_view = SidebarView::Debug;
                self.status = format!("已打开调试配置 {}", path.display());
            }
            Err(error) => self.status = format!("无法创建 launch.json: {error}"),
        }
    }

    pub(super) fn open_debug_location(&mut self, location: &DebugStopLocation) {
        if !location.path.is_file() {
            self.status = format!("调试源文件不存在: {}", location.path.display());
            return;
        }
        self.open_path(location.path.clone());
        self.column_selection = None;
        self.column_drag_origin = None;
        let last_line = self.document.buffer.len_lines().saturating_sub(1);
        let line = (location.line.saturating_sub(1) as usize).min(last_line);
        let text = self.document.buffer.line_text(line);
        let column = char_column_from_utf16(&text, location.column.saturating_sub(1));
        let point = Point::new(line as u32, column);
        self.document.cursor = point;
        self.document.anchor = point;
        self.document.extra_selections.clear();
        self.document.view.set_cursor(point);
        self.ensure_cursor_visible = true;
        self.lsp.hover = None;
        self.status = format!(
            "调试位置 {}:{}:{}",
            self.document.path.display(),
            line + 1,
            column + 1
        );
    }

    /// Poll the DAP worker, launch `runInTerminal` targets, and follow stop locations.
    pub(super) fn poll_debug(&mut self) {
        self.debug.poll();
        if let Some(label) = self.debug.take_post_debug_task() {
            self.run_post_debug_task(label);
        }
        let requests = self.debug.take_terminal_requests();
        for request in requests {
            let Some(command) = request.args.first().cloned() else {
                self.debug.status = "调试适配器发起了空的 runInTerminal 请求".into();
                continue;
            };
            let cwd = request
                .cwd
                .map(|path| {
                    if path.is_absolute() {
                        path
                    } else {
                        self.workspace_root.join(path)
                    }
                })
                .unwrap_or_else(|| self.workspace_root.clone());
            let (_, result) = self.terminals.spawn_command(
                request.title.as_deref(),
                Some(&cwd),
                &command,
                &request.args[1..],
                &request.env,
            );
            if result.is_ok() {
                self.bottom_panel = Some(BottomPanelTab::Terminal);
                self.terminal_keyboard_active = true;
                self.terminal_focus = true;
                self.overlay_was_open = true;
                self.status = format!("已为调试启动终端: {command}");
            } else if let Err(error) = result {
                self.debug.status = format!("调试终端启动失败: {error}");
                self.status = format!("调试终端启动失败: {error}");
            }
        }
        if let Some(location) = self.debug.take_open_location() {
            self.open_debug_location(&location);
        }
    }

    fn run_post_debug_task(&mut self, label: String) {
        if let Err(error) = self.reload_workspace_tasks() {
            self.status = format!("postDebugTask `{label}` 无法加载: {error}");
            return;
        }
        let Some(task) = self
            .workspace_tasks
            .iter()
            .find(|task| task.label == label)
            .cloned()
        else {
            self.status = format!("postDebugTask `{label}` 未找到");
            return;
        };
        self.status = format!("运行 postDebugTask: {label}");
        if !self.run_task(task) {
            let reason = self.status.clone();
            self.status = format!("无法运行 postDebugTask `{label}`: {reason}");
        }
    }

    fn reload_workspace_tasks(&mut self) -> Result<(), String> {
        match load_tasks_with_registry(&self.workspace_root, &self.problem_matcher_registry) {
            Ok(tasks) => {
                self.workspace_tasks = tasks;
                Ok(())
            }
            Err(error) => {
                self.status = format!("读取 tasks.json 失败: {error}");
                Err(error.to_string())
            }
        }
    }

    fn open_task_palette(&mut self, scope: Option<TaskGroup>) {
        let _ = self.reload_workspace_tasks();
        self.open_palette(PaletteMode::Tasks);
        self.palette_task_scope = scope;
    }

    fn run_build_task(&mut self) {
        let _ = self.reload_workspace_tasks();
        if let Some(task) = default_build_task(&self.workspace_tasks).cloned() {
            self.run_task(task);
            return;
        }
        let has_build = self
            .workspace_tasks
            .iter()
            .any(|task| task.group == TaskGroup::Build);
        if has_build {
            self.open_task_palette(Some(TaskGroup::Build));
        } else if !self.workspace_tasks.is_empty() {
            self.open_task_palette(None);
            self.status = "没有默认生成任务，请选择要运行的任务".into();
        } else {
            self.status = "未找到 .vscode/tasks.json 或 .rustcode/tasks.json 中的任务".into();
        }
    }

    pub(super) fn run_task(&mut self, task: TaskDefinition) -> bool {
        let foreground_running = self
            .running_tasks
            .iter()
            .any(|run| !run.is_background() && !run.is_finished());
        if self.task_plan.is_some() || foreground_running {
            self.status = "已有前台任务正在运行；请等待完成或先终止当前任务".into();
            return false;
        }
        let plan = if self
            .workspace_tasks
            .iter()
            .any(|candidate| candidate.label == task.label)
        {
            build_task_plan(&self.workspace_tasks, &task.label)
        } else {
            Ok(vec![vec![task.clone()]])
        };
        match plan {
            Ok(stages) if !stages.is_empty() => {
                let target = task.label.clone();
                self.prepare_task_plan_inputs(target, stages)
            }
            Ok(_) => {
                self.status = format!("任务 `{}` 没有可执行阶段", task.label);
                false
            }
            Err(error) => {
                let message = format!("无法运行任务 `{}`: {error}", task.label);
                self.status = message.clone();
                let channel = format!("task-plan:{}", task.label);
                let output = self
                    .task_outputs
                    .entry(channel.clone())
                    .or_insert_with(|| TaskOutputState::new(channel.clone()));
                output.running = false;
                output.exit_code = None;
                output.status = "任务依赖错误".into();
                append_output_bounded(
                    &mut output.text,
                    &format!("{message}\r\n"),
                    OUTPUT_LIMIT_BYTES,
                );
                self.active_output_channel = Some(channel);
                self.bottom_panel = Some(BottomPanelTab::Output);
                false
            }
        }
    }

    fn prepare_task_plan_inputs(
        &mut self,
        target: String,
        stages: Vec<Vec<TaskDefinition>>,
    ) -> bool {
        let mut referenced: Vec<String> = Vec::new();
        for stage in &stages {
            for task in stage {
                for id in task_input_references(task) {
                    if !referenced.iter().any(|existing| existing == &id) {
                        referenced.push(id);
                    }
                }
            }
        }
        if referenced.is_empty() {
            return self.start_task_plan(target, stages, BTreeMap::new(), Vec::new());
        }
        let definitions = match load_task_inputs(&self.workspace_root) {
            Ok(definitions) => definitions,
            Err(error) => {
                self.status = format!("读取任务 inputs 失败: {error}");
                return false;
            }
        };
        let mut inputs = Vec::with_capacity(referenced.len());
        for id in referenced {
            let Some(input) = definitions.get(&id).cloned() else {
                self.status = format!(
                    "任务 `{target}` 引用了未定义或不支持的输入 `{id}`（支持 promptString/pickString/command）"
                );
                return false;
            };
            inputs.push(input);
        }
        if let Some(prompt) = TaskInputPrompt::new(target, stages, inputs) {
            self.task_input_prompt = Some(prompt);
            return self.advance_task_input_prompt();
        }
        false
    }

    /// 依次解析 command 输入，遇到 promptString/pickString 时停下交给 UI。
    fn advance_task_input_prompt(&mut self) -> bool {
        loop {
            let Some(current) = self
                .task_input_prompt
                .as_ref()
                .map(|prompt| prompt.current.clone())
            else {
                return false;
            };
            match &current.kind {
                TaskInputKind::PromptString { .. } | TaskInputKind::PickString { .. } => {
                    self.status = "请填写任务输入".into();
                    return true;
                }
                TaskInputKind::Command { command, args } => {
                    let command = command.clone();
                    let args = args.clone();
                    match self.resolve_task_input_command(&current.id, &command, &args) {
                        Ok(Some(answer)) => {
                            let finished = if let Some(prompt) = self.task_input_prompt.as_mut() {
                                prompt.answers.insert(current.id.clone(), answer);
                                if let Some(next) = prompt.remaining.pop_front() {
                                    prompt.set_current(next);
                                    false
                                } else {
                                    true
                                }
                            } else {
                                return false;
                            };
                            if finished {
                                let Some(prompt) = self.task_input_prompt.take() else {
                                    return false;
                                };
                                return self.start_task_plan(
                                    prompt.target,
                                    prompt.stages,
                                    prompt.answers,
                                    prompt.secrets,
                                );
                            }
                        }
                        Ok(None) => {
                            self.task_input_prompt = None;
                            self.pending_debug_start = None;
                            self.status = "已取消任务输入，未启动任务".into();
                            return false;
                        }
                        Err(error) => {
                            self.task_input_prompt = None;
                            self.pending_debug_start = None;
                            self.status = format!("任务输入命令 `{command}` 失败: {error}");
                            return false;
                        }
                    }
                }
            }
        }
    }

    fn resolve_task_input_command(
        &mut self,
        input_id: &str,
        command: &str,
        args: &serde_json::Value,
    ) -> Result<Option<String>, String> {
        if !self.extensions.registry().contains(command) {
            return Err(format!(
                "未找到提供返回值的扩展命令（任务输入 `{input_id}` 引用 `{command}`）"
            ));
        }
        match self.invoke_extension_command(command, args.clone(), false)? {
            serde_json::Value::String(value) => Ok(Some(value)),
            serde_json::Value::Null => Ok(None),
            other => Err(format!(
                "命令 `{command}` 必须返回 string 或 null，实际为 {}",
                json_value_kind(&other)
            )),
        }
    }

    pub(super) fn submit_task_input_prompt(&mut self) {
        if self
            .task_input_prompt
            .as_ref()
            .is_some_and(|prompt| matches!(&prompt.current.kind, TaskInputKind::Command { .. }))
        {
            self.advance_task_input_prompt();
            return;
        }
        let Some(prompt) = self.task_input_prompt.as_mut() else {
            return;
        };
        let answer = match &prompt.current.kind {
            TaskInputKind::PromptString { password } => {
                if *password && !prompt.value.is_empty() {
                    prompt.secrets.push(prompt.value.clone());
                }
                prompt.value.clone()
            }
            TaskInputKind::PickString { options } => {
                let Some(option) = options.get(prompt.selected) else {
                    prompt.error = Some("请选择一个有效选项".into());
                    return;
                };
                option.value.clone()
            }
            TaskInputKind::Command { .. } => return,
        };
        let id = prompt.current.id.clone();
        prompt.answers.insert(id, answer);
        if let Some(next) = prompt.remaining.pop_front() {
            prompt.set_current(next);
            self.advance_task_input_prompt();
            return;
        }
        let Some(prompt) = self.task_input_prompt.take() else {
            return;
        };
        self.start_task_plan(prompt.target, prompt.stages, prompt.answers, prompt.secrets);
    }

    pub(super) fn cancel_task_input_prompt(&mut self) {
        if self.task_input_prompt.take().is_some() {
            self.pending_debug_start = None;
            self.status = "已取消任务输入，未启动任务".into();
        }
    }

    fn start_task_plan(
        &mut self,
        target: String,
        mut stages: Vec<Vec<TaskDefinition>>,
        inputs: BTreeMap<String, String>,
        secrets: Vec<String>,
    ) -> bool {
        self.task_input_values = inputs;
        self.task_secret_values = secrets;
        let Some(first_stage) = stages.first().cloned() else {
            self.status = format!("任务 `{target}` 没有可执行阶段");
            return false;
        };
        stages.remove(0);
        let all_labels: Vec<String> = first_stage.iter().map(|task| task.label.clone()).collect();
        let wait_labels: Vec<String> = first_stage
            .iter()
            .filter(|task| !task.is_background || task.waits_for_background_ready())
            .map(|task| task.label.clone())
            .collect();
        let background_only_standalone = wait_labels.is_empty() && stages.is_empty();
        let owned_labels: HashSet<String> = all_labels.iter().cloned().collect();
        if !background_only_standalone {
            self.task_plan = Some(RunningTaskPlan {
                target: target.clone(),
                stages: VecDeque::from(stages),
                current_labels: wait_labels.clone(),
                owned_labels,
            });
        } else {
            self.task_plan = None;
        }
        let mut started = Vec::new();
        for task in first_stage {
            let label = task.label.clone();
            if !self.spawn_task(task) {
                for run in &self.running_tasks {
                    if started.iter().any(|label: &String| label == run.label()) {
                        run.terminate();
                    }
                }
                self.task_plan = None;
                self.status = format!("任务计划启动失败：{label} 无法启动");
                return false;
            }
            started.push(label);
        }
        if background_only_standalone {
            self.status = format!("已启动后台任务：{target}");
            if self
                .pending_debug_start
                .as_ref()
                .is_some_and(|pending| pending.task_label == target)
            {
                self.launch_pending_debug();
            }
            return true;
        }
        if wait_labels.is_empty() {
            self.advance_task_plan(&[], &[]);
            return true;
        }
        self.status = format!(
            "正在运行任务计划：{target}（{} 个阶段）",
            1 + self.task_plan.as_ref().map_or(0, |plan| plan.stages.len())
        );
        true
    }

    fn spawn_task(&mut self, task: TaskDefinition) -> bool {
        let context = TaskContext::new(
            self.workspace_root.clone(),
            Some(self.document.path.clone()),
        )
        .with_inputs(self.task_input_values.clone());
        let resolved = resolve_task(&task, &context);
        let label = task.label.clone();
        let clear = task.presentation.clear;
        let echo = task.presentation.echo;
        let command_line = resolved.command_line.clone();
        let id = self.next_task_id;
        self.next_task_id = self.next_task_id.saturating_add(1);
        self.task_problems.remove(&label);

        match TaskRun::spawn(resolved, id) {
            Ok(run) => {
                let output = self
                    .task_outputs
                    .entry(label.clone())
                    .or_insert_with(|| TaskOutputState::new(label.clone()));
                if clear {
                    output.text.clear();
                }
                output.running = true;
                output.exit_code = None;
                output.duration_ms = None;
                output.status = if task.is_background {
                    "后台运行中".into()
                } else {
                    "正在运行".into()
                };
                if echo {
                    let display_line = redact_secrets(&command_line, &self.task_secret_values);
                    let header = format!("> {label}: {display_line}\r\n");
                    append_output_bounded(&mut output.text, &header, OUTPUT_LIMIT_BYTES);
                }
                self.active_output_channel = Some(label.clone());
                self.running_tasks.push(run);
                self.bottom_panel = Some(BottomPanelTab::Output);
                self.status = if task.is_background {
                    format!("正在运行后台任务: {label}")
                } else {
                    format!("正在运行任务: {label}")
                };
                true
            }
            Err(error) => {
                let output = self
                    .task_outputs
                    .entry(label.clone())
                    .or_insert_with(|| TaskOutputState::new(label.clone()));
                output.running = false;
                output.exit_code = None;
                output.status = "启动失败".into();
                append_output_bounded(
                    &mut output.text,
                    &format!("{error}\r\n"),
                    OUTPUT_LIMIT_BYTES,
                );
                self.active_output_channel = Some(label.clone());
                self.bottom_panel = Some(BottomPanelTab::Output);
                self.status = error.to_string();
                false
            }
        }
    }

    fn handle_close_request(&mut self, ctx: &egui::Context) {
        let labels: Vec<String> = self
            .running_tasks
            .iter()
            .filter(|run| !run.is_finished() && run.prompt_on_close())
            .map(|run| run.label().to_string())
            .collect();
        if labels.is_empty() {
            self.save_workspace_layout();
            self.allow_close = true;
            self.task_plan = None;
            for run in &self.running_tasks {
                if !run.is_finished() {
                    run.terminate();
                }
            }
            return;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        self.task_close_prompt = Some(TaskClosePrompt {
            labels: labels.clone(),
        });
        self.status = format!("有 {} 个任务正在运行，等待确认退出", labels.len());
    }

    pub(super) fn confirm_close_with_tasks(&mut self, ctx: &egui::Context) {
        self.save_workspace_layout();
        self.allow_close = true;
        self.task_close_prompt = None;
        self.task_plan = None;
        for run in &self.running_tasks {
            if !run.is_finished() {
                run.terminate();
            }
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    pub(super) fn cancel_close_with_tasks(&mut self) {
        self.task_close_prompt = None;
        self.status = "已取消退出，任务继续运行".into();
    }

    fn terminate_active_task(&mut self) {
        if let Some(pending) = self.pending_debug_start.take() {
            self.status = format!(
                "已取消待启动的调试 `{}`（preLaunchTask `{}`）",
                pending.config.name, pending.task_label
            );
        }
        if let Some(plan) = self.task_plan.take() {
            let mut signalled = 0usize;
            for run in &self.running_tasks {
                if plan.owned_labels.contains(run.label()) && run.terminate() {
                    signalled += 1;
                }
            }
            self.status = format!(
                "正在终止任务计划 `{}`（{signalled} 个运行中任务）",
                plan.target
            );
            return;
        }
        let active = self.active_output_channel.clone();
        let index = self
            .running_tasks
            .iter()
            .rposition(|run| active.as_deref() == Some(run.label()))
            .or_else(|| self.running_tasks.len().checked_sub(1));
        let Some(index) = index else {
            self.status = "没有正在运行的任务".into();
            return;
        };
        let label = self.running_tasks[index].label().to_string();
        if self.running_tasks[index].terminate() {
            self.status = format!("正在终止任务: {label}");
        } else {
            self.status = format!("任务已结束: {label}");
        }
    }

    fn clear_active_output(&mut self) {
        if let Some(channel) = &self.active_output_channel {
            if let Some(output) = self.task_outputs.get_mut(channel) {
                output.text.clear();
            }
        }
    }

    fn task_indices(&self) -> Vec<usize> {
        let query = self.palette_query.trim().to_lowercase();
        self.workspace_tasks
            .iter()
            .enumerate()
            .filter(|(_, task)| {
                self.palette_task_scope
                    .map(|scope| task.group == scope)
                    .unwrap_or(true)
            })
            .filter(|(_, task)| {
                query.is_empty()
                    || task.label.to_lowercase().contains(&query)
                    || task.command.to_lowercase().contains(&query)
                    || task
                        .args
                        .iter()
                        .any(|arg| arg.to_lowercase().contains(&query))
            })
            .map(|(index, _)| index)
            .collect()
    }

    pub(super) fn poll_tasks(&mut self) {
        let snapshots: Vec<(u64, String, Vec<TaskEvent>, u64, bool)> = self
            .running_tasks
            .iter()
            .map(|run| {
                let mut events = run.drain_events();
                let finished = run.is_finished();
                if finished {
                    // The waiter sends Exited before publishing `finished` with
                    // release ordering. A second drain after observing finished
                    // closes the send/drain race so completion cannot be dropped.
                    events.extend(run.drain_events());
                }
                (
                    run.id(),
                    run.label().to_string(),
                    events,
                    run.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
                    finished,
                )
            })
            .collect();
        let mut pending_problem_events: Vec<(String, TaskProblemUpdate)> = Vec::new();
        let mut finished_ids = HashSet::new();
        let mut finished_labels = Vec::new();
        let mut ready_labels = Vec::new();
        for (run_id, channel, events, elapsed_ms, finished) in snapshots {
            if finished {
                finished_ids.insert(run_id);
                finished_labels.push(channel.clone());
            }
            if events
                .iter()
                .any(|event| matches!(event, TaskEvent::BackgroundReady))
            {
                ready_labels.push(channel.clone());
            }
            let Some(output) = self.task_outputs.get_mut(&channel) else {
                continue;
            };
            for event in events {
                match event {
                    TaskEvent::Output { stream, text } => {
                        if stream == OutputStream::Stderr && !output.text.ends_with('\n') {
                            append_output_bounded(&mut output.text, "\n", OUTPUT_LIMIT_BYTES);
                        }
                        append_output_bounded(&mut output.text, &text, OUTPUT_LIMIT_BYTES);
                    }
                    TaskEvent::Problem(diagnostic) => {
                        pending_problem_events
                            .push((channel.clone(), TaskProblemUpdate::Diagnostic(diagnostic)));
                    }
                    TaskEvent::ProblemCleanup(cleanup) => {
                        pending_problem_events
                            .push((channel.clone(), TaskProblemUpdate::Cleanup(cleanup)));
                    }
                    TaskEvent::BackgroundReady => {
                        output.status = "后台任务就绪".into();
                    }
                    TaskEvent::Exited {
                        code,
                        success,
                        cancelled,
                    } => {
                        output.running = false;
                        output.exit_code = code;
                        output.duration_ms = Some(elapsed_ms);
                        output.status = if cancelled {
                            "已终止".into()
                        } else if success {
                            "任务完成（退出代码 0）".into()
                        } else if let Some(code) = code {
                            format!("退出代码 {code}")
                        } else {
                            "任务异常结束".into()
                        };
                        self.status = format!("任务 {channel}: {}", output.status);
                    }
                }
            }
            if finished && output.running {
                output.running = false;
                output.duration_ms = Some(elapsed_ms);
                if matches!(
                    output.status.as_str(),
                    "正在运行" | "后台运行中" | "后台任务就绪"
                ) {
                    output.status = "已结束".into();
                }
            }
        }
        for (channel, update) in pending_problem_events {
            self.apply_task_problem_update(&channel, update);
        }
        // Only remove runs whose completion was observed in this snapshot.
        // A run finishing after the snapshot stays until its final events are drained.
        self.running_tasks
            .retain(|run| !finished_ids.contains(&run.id()));
        self.advance_task_plan(&finished_labels, &ready_labels);
    }

    fn apply_task_problem_update(&mut self, channel: &str, update: TaskProblemUpdate) {
        match update {
            TaskProblemUpdate::Diagnostic(diagnostic) => {
                let entries = self.task_problems.entry(channel.to_string()).or_default();
                if entries.len() < 4_000 {
                    entries.push(diagnostic);
                }
            }
            TaskProblemUpdate::Cleanup(cleanup) => {
                let mut empty = false;
                if let Some(entries) = self.task_problems.get_mut(channel) {
                    entries.retain(|diagnostic| {
                        if diagnostic.owner != cleanup.owner {
                            return true;
                        }
                        cleanup
                            .path
                            .as_deref()
                            .is_some_and(|path| !same_file_path(&diagnostic.path, path))
                    });
                    empty = entries.is_empty();
                }
                if empty {
                    self.task_problems.remove(channel);
                }
            }
        }
    }

    fn advance_task_plan(&mut self, finished_labels: &[String], ready_labels: &[String]) {
        let Some(mut plan) = self.task_plan.take() else {
            return;
        };
        let stage_finished = plan.current_labels.is_empty()
            || plan.current_labels.iter().all(|label| {
                finished_labels.iter().any(|finished| finished == label)
                    || ready_labels.iter().any(|ready| ready == label)
            });
        if !stage_finished {
            self.task_plan = Some(plan);
            return;
        }
        let failed = plan
            .current_labels
            .iter()
            .find(|label| {
                !ready_labels.iter().any(|ready| ready == *label)
                    && self
                        .task_outputs
                        .get(*label)
                        .is_none_or(|output| output.exit_code != Some(0))
            })
            .cloned();
        if let Some(failed) = failed {
            if let Some(pending) = self.pending_debug_start.take() {
                let message = format!(
                    "preLaunchTask `{}` 未成功（{failed}），已取消启动调试 `{}`",
                    pending.task_label, pending.config.name
                );
                self.status = message.clone();
                self.debug.status = message;
            } else {
                self.status = format!("任务 `{failed}` 未成功，已停止后续任务链：{}", plan.target);
            }
            return;
        }
        let Some(next_stage) = plan.stages.pop_front() else {
            let target = plan.target.clone();
            if self
                .pending_debug_start
                .as_ref()
                .is_some_and(|pending| pending.task_label == target)
            {
                self.launch_pending_debug();
            } else {
                self.status = format!("任务计划完成：{target}");
            }
            return;
        };
        let all_labels: Vec<String> = next_stage.iter().map(|task| task.label.clone()).collect();
        let wait_labels: Vec<String> = next_stage
            .iter()
            .filter(|task| !task.is_background || task.waits_for_background_ready())
            .map(|task| task.label.clone())
            .collect();
        plan.current_labels = wait_labels.clone();
        plan.owned_labels.extend(all_labels.iter().cloned());
        let target = plan.target.clone();
        let has_more_stages = !plan.stages.is_empty();
        let background_only_standalone = wait_labels.is_empty() && !has_more_stages;
        if !background_only_standalone {
            self.task_plan = Some(plan);
        }
        let mut started = Vec::new();
        for task in next_stage {
            let label = task.label.clone();
            if !self.spawn_task(task) {
                for run in &self.running_tasks {
                    if started
                        .iter()
                        .any(|started: &String| started == run.label())
                    {
                        run.terminate();
                    }
                }
                self.task_plan = None;
                if let Some(pending) = self.pending_debug_start.take() {
                    let message = format!(
                        "preLaunchTask `{}` 启动失败（{label}），已取消启动调试 `{}`",
                        pending.task_label, pending.config.name
                    );
                    self.status = message.clone();
                    self.debug.status = message;
                } else {
                    self.status = format!("任务计划启动失败：{label} 无法启动");
                }
                return;
            }
            started.push(label);
        }
        if background_only_standalone {
            self.status = format!("已启动后台任务：{target}");
            if self
                .pending_debug_start
                .as_ref()
                .is_some_and(|pending| pending.task_label == target)
            {
                self.launch_pending_debug();
            }
            return;
        }
        if wait_labels.is_empty() {
            self.advance_task_plan(&[], &[]);
            return;
        }
        self.status = format!(
            "任务计划 `{target}` 正在运行（剩余 {} 个阶段）",
            self.task_plan.as_ref().map_or(0, |plan| plan.stages.len())
        );
    }

    pub(super) fn poll_terminal(&mut self) {
        self.terminals.poll_all();
    }

    pub(super) fn clear_terminal(&mut self) {
        self.terminals.clear_active();
    }

    fn write_terminal(&mut self, bytes: &[u8]) -> bool {
        match self.terminals.write_active(bytes) {
            Ok(()) => true,
            Err(error) => {
                self.status = format!("终端输入失败: {error}");
                false
            }
        }
    }

    pub(super) fn open_terminal_search(&mut self) {
        if self.bottom_panel != Some(BottomPanelTab::Terminal) {
            self.show_bottom_panel(BottomPanelTab::Terminal);
        }
        if self.terminals.active().is_some() {
            self.terminals.open_search_active();
            self.terminal_keyboard_active = false;
            self.status = "终端查找：Enter 下一个，Shift+Enter 上一个，Esc 关闭".into();
        }
    }

    pub(super) fn copy_terminal_selection(&mut self, ctx: &egui::Context) -> bool {
        if let Some(text) = self.terminals.selection_text() {
            let count = text.chars().count();
            ctx.copy_text(text);
            self.status = format!("已复制终端选区（{count} 个字符）");
            true
        } else {
            self.status = "终端没有选中的文本".into();
            false
        }
    }
    pub(super) fn open_terminal_link(
        &mut self,
        link: &crate::terminals::TerminalLink,
        ctx: &egui::Context,
    ) {
        match &link.target {
            crate::terminals::TerminalLinkTarget::Url(url) => {
                match terminal_external_uri_scheme(url) {
                    Ok(scheme) if self.terminal_link_policy.allows(&scheme) => {
                        match open_external_url_with_policy(url, &self.terminal_link_policy) {
                            Ok(()) => self.status = format!("已打开链接: {url}"),
                            Err(error) => self.status = error,
                        }
                    }
                    Ok(scheme) => {
                        self.status = format!("终端链接请求打开未允许的 {scheme}: 协议，等待确认");
                        self.terminal_scheme_prompt = Some(TerminalSchemePrompt {
                            scheme,
                            uri: url.clone(),
                        });
                    }
                    Err(error) => self.status = error,
                }
            }
            crate::terminals::TerminalLinkTarget::File { path, line, column } => {
                if !path.is_file() {
                    self.status = format!("终端链接文件不存在: {}", path.display());
                    return;
                }
                self.terminal_keyboard_active = false;
                self.goto_location(
                    path.clone(),
                    line.unwrap_or(0),
                    column.unwrap_or(0),
                    "已打开终端链接",
                );
                ctx.memory_mut(|memory| memory.request_focus(editor_id()));
            }
        }
    }

    /// Persist an explicitly confirmed terminal URI scheme into the user
    /// settings layer and update the in-memory policy without restarting.
    fn allow_terminal_link_scheme(&mut self, scheme: &str) -> Result<(), String> {
        let next = self
            .terminal_link_policy
            .with_scheme(scheme)
            .ok_or_else(|| format!("不允许启用不安全的 URI 协议 {scheme}:"))?;
        self.write_user_setting(
            "terminal.integrated.allowedLinkSchemes",
            next.as_json_value(),
        )?;
        self.terminal_link_policy = next;
        Ok(())
    }

    pub(super) fn resolve_terminal_scheme_prompt(&mut self, allow: bool) {
        let Some(prompt) = self.terminal_scheme_prompt.take() else {
            return;
        };
        if !allow {
            self.status = format!("已取消打开 {}: 终端链接", prompt.scheme);
            return;
        }
        if let Err(error) = self.allow_terminal_link_scheme(&prompt.scheme) {
            self.status = format!("无法允许终端链接协议 {}: {error}", prompt.scheme);
            return;
        }
        match open_external_url_with_policy(&prompt.uri, &self.terminal_link_policy) {
            Ok(()) => {
                self.status = format!("已允许 {}: 协议并打开终端链接", prompt.scheme);
            }
            Err(error) => self.status = error,
        }
    }

    fn handle_terminal_shortcut(
        &mut self,
        key: egui::Key,
        modifiers: &egui::Modifiers,
        ctx: &egui::Context,
    ) -> bool {
        let ctrl = modifiers.ctrl || modifiers.command;
        if !ctrl && key == egui::Key::F3 {
            if self
                .terminals
                .active()
                .is_some_and(|instance| instance.search.visible)
            {
                self.terminals.search_step_active(!modifiers.shift);
                return true;
            }
            return false;
        }
        if !ctrl && key == egui::Key::Escape {
            let search_open = self
                .terminals
                .active()
                .is_some_and(|instance| instance.search.visible);
            if search_open {
                self.terminals.close_search_active();
                self.terminal_keyboard_active = true;
                self.terminal_focus = false;
                ctx.memory_mut(|m| m.request_focus(terminal_id()));
                return true;
            }
            if self
                .terminals
                .active()
                .is_some_and(|instance| instance.selection.is_some())
            {
                self.terminals.clear_selection_active();
                self.status = "已清除终端选区".into();
                return true;
            }
            return false;
        }
        if ctrl && modifiers.shift {
            match key {
                egui::Key::C => {
                    self.copy_terminal_selection(ctx);
                    true
                }
                egui::Key::P => {
                    self.terminal_keyboard_active = false;
                    self.open_palette(PaletteMode::Commands);
                    true
                }
                egui::Key::Backtick => {
                    self.new_terminal();
                    true
                }
                egui::Key::B => {
                    self.run_build_task();
                    true
                }
                egui::Key::M => {
                    self.toggle_problems_panel();
                    self.terminal_keyboard_active = false;
                    ctx.memory_mut(|m| m.request_focus(editor_id()));
                    true
                }
                egui::Key::U => {
                    self.toggle_output_panel();
                    self.terminal_keyboard_active = false;
                    ctx.memory_mut(|m| m.request_focus(editor_id()));
                    true
                }
                _ => false,
            }
        } else if ctrl {
            match key {
                egui::Key::Backtick => {
                    let was_visible = self.bottom_panel == Some(BottomPanelTab::Terminal);
                    self.toggle_terminal();
                    if was_visible {
                        self.terminal_keyboard_active = false;
                        ctx.memory_mut(|m| m.request_focus(editor_id()));
                    }
                    true
                }
                egui::Key::F => {
                    self.open_terminal_search();
                    true
                }
                egui::Key::P => {
                    self.terminal_keyboard_active = false;
                    self.open_palette(PaletteMode::Files);
                    true
                }
                egui::Key::Q => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    true
                }
                _ => false,
            }
        } else {
            false
        }
    }

    fn handle_terminal_input(&mut self, events: &[egui::Event], ctx: &egui::Context) {
        for event in events {
            match event {
                egui::Event::Text(text) => {
                    if !text.is_empty() {
                        self.write_terminal(text.as_bytes());
                    }
                }
                egui::Event::Paste(text) => {
                    if !text.is_empty() {
                        self.write_terminal(text.as_bytes());
                    }
                }
                egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } => {
                    if self.handle_terminal_shortcut(*key, modifiers, ctx) {
                        continue;
                    }
                    let ctrl = modifiers.ctrl || modifiers.command;
                    if ctrl {
                        if let Some(byte) = terminal_ctrl_byte(*key) {
                            self.write_terminal(&[byte]);
                        }
                    } else if let Some(sequence) = terminal_key_sequence(*key) {
                        self.write_terminal(sequence);
                    }
                }
                _ => {}
            }
        }
    }

    fn show_quick_diff_inline_at(&mut self, index: usize) -> bool {
        let Some(hunk) = self.quick_diff.hunks().get(index).cloned() else {
            self.status = "当前文件没有可导航的 Git 更改".into();
            return false;
        };
        let (anchor_x, anchor_y) = self
            .last_cursor_rect
            .map(|rect| (rect.left(), rect.bottom() + 4.0))
            .unwrap_or((380.0, 140.0));
        let total = self.quick_diff.hunks().len();
        self.git_inline_peek = Some(GitInlinePeekState {
            path: self.document.path.clone(),
            hunk_index: index,
            hunk,
            anchor_x,
            anchor_y,
            error: None,
        });
        self.status = format!("Git 更改 {} / {}", index + 1, total);
        true
    }

    fn show_quick_diff_change(&mut self, forward: bool) {
        let total = self.quick_diff.hunks().len();
        if total == 0 {
            self.git_inline_peek = None;
            self.status = "当前文件没有可导航的 Git 更改".into();
            return;
        }
        if let Some(peek) = self.git_inline_peek.as_ref() {
            let next = if forward {
                (peek.hunk_index + 1) % total
            } else {
                (peek.hunk_index + total - 1) % total
            };
            let path = peek.path.clone();
            let anchor_x = peek.anchor_x;
            let anchor_y = peek.anchor_y;
            let Some(hunk) = self.quick_diff.hunks().get(next).cloned() else {
                return;
            };
            self.git_inline_peek = Some(GitInlinePeekState {
                path,
                hunk_index: next,
                hunk,
                anchor_x,
                anchor_y,
                error: None,
            });
            self.status = format!("Git 更改 {} / {}", next + 1, total);
            return;
        }
        let line = self.document.cursor.line + 1;
        let next = if forward {
            self.quick_diff.find_next_change(line, true)
        } else {
            self.quick_diff.find_previous_change(line, true)
        };
        if let Some(index) = next {
            self.show_quick_diff_inline_at(index);
        } else {
            self.status = "当前文件没有可导航的 Git 更改".into();
        }
    }

    fn goto_quick_diff_change(&mut self, forward: bool) {
        let line = self.document.cursor.line + 1;
        let next = if forward {
            self.quick_diff.find_next_change(line, false)
        } else {
            self.quick_diff.find_previous_change(line, false)
        };
        let Some(index) = next else {
            self.status = "当前文件没有可导航的 Git 更改".into();
            return;
        };
        let Some((start, end)) = self.quick_diff.hunk_line_range(index) else {
            return;
        };
        let total = self.quick_diff.hunks().len();
        self.git_inline_peek = None;
        let last_line = self.document.buffer.len_lines().saturating_sub(1) as u32;
        let target = start.saturating_sub(1).min(last_line);
        let point = Point::new(target, 0);
        self.column_selection = None;
        self.column_drag_origin = None;
        self.document.cursor = point;
        self.document.anchor = point;
        self.document.extra_selections.clear();
        self.document.view.set_cursor(point);
        self.ensure_cursor_visible = true;
        self.status = if start == end {
            format!("Git 更改 {} / {}（第 {start} 行）", index + 1, total)
        } else {
            format!("Git 更改 {} / {}（第 {start}–{end} 行）", index + 1, total)
        };
    }

    pub(super) fn ensure_inline_diff_layout(&mut self) {
        let line_count = self.document.view.line_count().max(1);
        if self
            .document
            .folding
            .reveal_line(self.document.cursor.line as usize)
        {
            self.fold_display_layout = None;
            self.fold_display_key = None;
        }
        let revision = self.quick_diff.revision();
        let reusable = self
            .inline_diff_layout
            .as_ref()
            .is_some_and(|layout| layout.revision == revision && layout.line_count == line_count);
        if !reusable {
            let hunks: &[rc_git::DiffHunk] = if self.quick_diff.inline_deletions_visible() {
                self.quick_diff.hunks()
            } else {
                &[]
            };
            let layout = InlineDiffLayout::build(revision, line_count, hunks);
            self.inline_diff_layout = Some(layout);
            self.fold_display_layout = None;
            self.fold_display_key = None;
        }

        let collapsed = self.document.folding.collapsed_ranges();
        let inline = self
            .inline_diff_layout
            .as_ref()
            .expect("inline diff layout is ensured above");
        let key = FoldDisplayCacheKey {
            underlying_rows: inline.total_rows,
            collapsed: collapsed.clone(),
        };
        if self.fold_display_key.as_ref() != Some(&key) {
            self.fold_display_layout =
                Some(FoldDisplayLayout::build(inline, &collapsed, line_count));
            self.fold_display_key = Some(key);
        }
    }

    pub(super) fn editor_row_count(&self) -> usize {
        if let Some(layout) = &self.fold_display_layout {
            return layout.total_rows;
        }
        self.inline_diff_layout.as_ref().map_or_else(
            || self.document.view.line_count().max(1),
            |layout| layout.total_rows,
        )
    }

    pub(super) fn visible_buffer_lines_for_rows(
        &self,
        rows: std::ops::Range<usize>,
    ) -> std::ops::Range<u32> {
        if rows.start >= rows.end {
            return 0..0;
        }
        if let (Some(fold), Some(layout)) = (&self.fold_display_layout, &self.inline_diff_layout) {
            if rows.start >= fold.total_rows || fold.total_rows == 0 {
                return 0..0;
            }
            let first = fold.map_row(rows.start);
            let last_display = rows.end.saturating_sub(1).min(fold.total_rows - 1);
            let last = fold.map_row(last_display);
            return layout.visible_buffer_range(first..last.saturating_add(1));
        }
        if let Some(layout) = &self.inline_diff_layout {
            return layout.visible_buffer_range(rows);
        }
        let line_count = self.document.view.line_count().max(1);
        let start = rows.start.min(line_count.saturating_sub(1)) as u32;
        let end = rows
            .end
            .min(line_count)
            .max(rows.start.saturating_add(1))
            .min(line_count) as u32;
        start..end
    }

    pub(super) fn render_editor_row(&mut self, ui: &mut egui::Ui, row_index: usize) {
        self.ensure_inline_diff_layout();
        let underlying_row = self
            .fold_display_layout
            .as_ref()
            .map_or(row_index, |layout| layout.map_row(row_index));
        let Some(row) = self
            .inline_diff_layout
            .as_ref()
            .and_then(|layout| layout.row(underlying_row))
        else {
            return;
        };
        match row {
            EditorDisplayRow::BufferLine(line) => {
                if line < self.document.view.line_count() {
                    self.render_line(ui, line);
                }
            }
            EditorDisplayRow::RemovedLine {
                hunk_index,
                old_line,
                anchor_line,
                text,
            } => self.render_virtual_removed_line(ui, hunk_index, old_line, anchor_line, &text),
        }
    }

    fn render_virtual_removed_line(
        &mut self,
        ui: &mut egui::Ui,
        hunk_index: usize,
        old_line: u32,
        _anchor_line: usize,
        text: &str,
    ) {
        let line_height = self.line_height();
        let font_size = self.font_size();
        let (rect, response) = ui.allocate_exact_size(
            egui::vec2(ui.available_width().max(200.0), line_height),
            egui::Sense::click(),
        );
        let base = Color32::from_rgb(0x3b, 0x22, 0x22);
        let hovered = Color32::from_rgb(0x4a, 0x28, 0x28);
        let fg = Color32::from_rgb(0xf4, 0x87, 0x71);
        let muted = Color32::from_rgb(0xd1, 0x6a, 0x5a);
        ui.painter().rect_filled(
            rect,
            egui::CornerRadius::ZERO,
            if response.hovered() { hovered } else { base },
        );
        ui.painter().rect_filled(
            egui::Rect::from_min_size(rect.left_top(), egui::vec2(3.0, rect.height())),
            egui::CornerRadius::ZERO,
            fg,
        );
        if self.show_line_numbers {
            ui.painter().text(
                egui::pos2(rect.left() + self.gutter_width() - 28.0, rect.center().y),
                egui::Align2::RIGHT_CENTER,
                old_line.to_string(),
                FontId::monospace(font_size),
                muted,
            );
        }
        let text_rect = egui::Rect::from_min_max(
            egui::pos2(rect.left() + self.text_x_offset() + 3.0, rect.top()),
            egui::pos2(rect.right() - 4.0, rect.bottom()),
        );
        let display = format!("- {text}");
        ui.painter().with_clip_rect(text_rect).text(
            egui::pos2(text_rect.left(), rect.center().y),
            egui::Align2::LEFT_CENTER,
            display,
            FontId::monospace(font_size),
            fg,
        );
        let response = response.on_hover_text("单击打开此删除块的差异预览");
        if response.clicked() {
            let anchor_x = rect.left() + self.text_x_offset();
            self.terminal_keyboard_active = false;
            if self.open_git_inline_peek_by_index(
                self.document.path.clone(),
                hunk_index,
                anchor_x,
                rect.bottom() + 4.0,
            ) {
                self.status = format!(
                    "Git 更改 {} / {}（第 {} 行删除）",
                    hunk_index + 1,
                    self.quick_diff.hunks().len(),
                    old_line
                );
            }
        }
    }

    /// Center the active document at a normalized minimap position.
    /// Clicks also move the caret; slider drags only scroll.
    pub(super) fn scroll_to_minimap_fraction(
        &mut self,
        fraction: f32,
        viewport_height: f32,
        move_cursor: bool,
    ) {
        self.ensure_inline_diff_layout();
        let line_count = self.document.view.line_count().max(1);
        let row_count = self.editor_row_count().max(1);
        let (target_row, offset) =
            scroll_target_for_fraction(fraction, row_count, self.line_height(), viewport_height);
        let underlying_row = self
            .fold_display_layout
            .as_ref()
            .map_or(target_row, |layout| layout.map_row(target_row));
        let target_line = self
            .inline_diff_layout
            .as_ref()
            .and_then(|layout| layout.row(underlying_row))
            .map(|row| match row {
                EditorDisplayRow::BufferLine(line) => line,
                EditorDisplayRow::RemovedLine { anchor_line, .. } => anchor_line,
            })
            .unwrap_or(target_row)
            .min(line_count.saturating_sub(1));
        self.pending_editor_scroll = Some(offset);
        if move_cursor {
            self.cancel_snippet_session();
            self.column_selection = None;
            self.column_drag_origin = None;
            let point = Point::new(target_line as u32, 0);
            self.document.cursor = point;
            self.document.anchor = point;
            self.document.extra_selections.clear();
            self.document.view.set_cursor(point);
            self.ensure_cursor_visible = false;
            self.terminal_keyboard_active = false;
            self.status = format!("光标 {}:1", target_line + 1);
        }
    }

    fn open_git_inline_peek(
        &mut self,
        path: PathBuf,
        line: u32,
        anchor_x: f32,
        anchor_y: f32,
    ) -> bool {
        let Some(hunk_index) = self.quick_diff.hunk_for_line(line) else {
            return false;
        };
        self.open_git_inline_peek_by_index(path, hunk_index, anchor_x, anchor_y)
    }

    fn open_git_inline_peek_by_index(
        &mut self,
        path: PathBuf,
        hunk_index: usize,
        anchor_x: f32,
        anchor_y: f32,
    ) -> bool {
        let Some(hunk) = self.quick_diff.hunks().get(hunk_index).cloned() else {
            return false;
        };
        self.git_inline_peek = Some(GitInlinePeekState {
            path,
            hunk_index,
            hunk,
            anchor_x,
            anchor_y,
            error: None,
        });
        true
    }

    pub(super) fn apply_git_inline_peek_action(&mut self, action: rc_git::QuickDiffHunkAction) {
        let Some(peek) = self.git_inline_peek.clone() else {
            return;
        };
        if self.quick_diff.hunks().get(peek.hunk_index) != Some(&peek.hunk) {
            if let Some(state) = self.git_inline_peek.as_mut() {
                state.error = Some("差异已变化，请关闭并重新打开该差异块".into());
            }
            return;
        }
        let Some(repo) = rc_git::discover_repo(&self.workspace_root) else {
            if let Some(state) = self.git_inline_peek.as_mut() {
                state.error = Some("当前工作区不是 Git 仓库".into());
            }
            return;
        };
        let Ok(relative) = peek.path.strip_prefix(&repo) else {
            if let Some(state) = self.git_inline_peek.as_mut() {
                state.error = Some("当前文件不在 Git 仓库根目录内".into());
            }
            return;
        };
        match rc_git::apply_quick_diff_hunk(&repo, relative, peek.hunk_index, &peek.hunk, action) {
            Ok(()) => {
                self.git_inline_peek = None;
                self.git.refresh();
                self.git_blame.refresh();
                if action == rc_git::QuickDiffHunkAction::Revert && self.document.path == peek.path
                {
                    let active_reloaded =
                        self.reload_open_paths_all_groups(std::slice::from_ref(&peek.path));
                    if active_reloaded {
                        self.reset_document_ui();
                        self.refresh_view();
                        self.sync_lsp_document();
                    }
                    self.sync_file_monitor_with_open_tabs();
                    self.status = format!("已还原差异块 #{}", peek.hunk_index + 1);
                } else {
                    self.quick_diff.refresh();
                    self.status = format!("已暂存差异块 #{}", peek.hunk_index + 1);
                }
            }
            Err(error) => {
                if let Some(state) = self.git_inline_peek.as_mut() {
                    state.error = Some(error.to_string());
                }
                self.status = format!("逐块操作失败: {error}");
            }
        }
    }

    fn open_git_diff(&mut self, path: PathBuf, staged: bool) {
        let Some(repo) = rc_git::discover_repo(&self.workspace_root) else {
            self.status = "当前工作区不是 Git 仓库".into();
            return;
        };
        let relative = path
            .strip_prefix(&repo)
            .map(Path::to_path_buf)
            .unwrap_or_else(|_| path.file_name().map(PathBuf::from).unwrap_or(path.clone()));
        match rc_git::diff_path(&repo, &relative, staged) {
            Ok(file) => {
                let files = file.into_iter().collect();
                let side_by_side = self
                    .settings
                    .extra
                    .get("diffEditor.renderSideBySide")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(true);
                self.git_diff = Some(GitDiffView::new(path, staged, files, side_by_side));
            }
            Err(error) => self.status = format!("读取 Git diff 失败: {error}"),
        }
    }

    fn toggle_git_stage(&mut self, path: PathBuf, currently_staged: bool) {
        let Some(repo) = rc_git::discover_repo(&self.workspace_root) else {
            return;
        };
        let was_conflict = self.git.status.changes.iter().any(|change| {
            change.kind == rc_git::GitChangeKind::Conflict && same_file_path(&change.path, &path)
        });
        if !currently_staged
            && self
                .tabs
                .dirty_paths(&self.document)
                .iter()
                .any(|dirty| same_file_path(dirty, &path))
        {
            self.status = "请先保存该文件，再暂存或标记为已解决".into();
            return;
        }
        let relative = path
            .strip_prefix(&repo)
            .map(Path::to_path_buf)
            .unwrap_or_else(|_| path.file_name().map(PathBuf::from).unwrap_or(path.clone()));
        let result = if currently_staged {
            rc_git::unstage_paths(&repo, &[relative])
        } else {
            rc_git::stage_paths(&repo, &[relative])
        };
        match result {
            Ok(()) => {
                self.status = if currently_staged {
                    "已取消暂存".into()
                } else if was_conflict {
                    "已标记为已解决并暂存".into()
                } else {
                    "已暂存文件".into()
                };
                self.git.refresh();
                self.quick_diff.refresh();
            }
            Err(error) => self.status = format!("Git 暂存失败: {error}"),
        }
    }

    pub(super) fn active_file_conflicts(&self) -> Vec<rc_core::ConflictBlock> {
        let is_git_conflict = self.git.status.changes.iter().any(|change| {
            matches!(change.kind, rc_git::GitChangeKind::Conflict)
                && same_file_path(&change.path, &self.document.path)
        });
        if !is_git_conflict {
            return Vec::new();
        }
        find_conflicts(&self.document.buffer.to_string())
    }

    fn conflict_containing_cursor(&self, conflicts: &[rc_core::ConflictBlock]) -> Option<usize> {
        let cursor = self.document.buffer.point_to_char(self.document.cursor);
        conflicts
            .iter()
            .position(|block| cursor >= block.start && cursor <= block.end)
    }

    pub(super) fn active_conflict_index(
        &self,
        conflicts: &[rc_core::ConflictBlock],
    ) -> Option<usize> {
        let cursor = self.document.buffer.point_to_char(self.document.cursor);
        conflict_index_at_cursor(conflicts, cursor, self.document.buffer.len_chars())
    }

    fn merge_conflict_auto_navigate(&self) -> bool {
        self.settings
            .extra
            .get("merge-conflict.autoNavigateNextConflict.enabled")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
    }

    fn finish_conflict_resolution(&mut self, transaction: Transaction, target: usize) {
        self.snippet_session = None;
        self.conflict_compare = None;
        let target = target.min(self.document.buffer.len_chars());
        let point = self.document.buffer.char_to_point(target);
        self.document.history.push(transaction.clone(), Merge::None);
        self.document.dirty = true;
        self.document.cursor = point;
        self.document.anchor = point;
        self.document.extra_selections.clear();
        self.document.view.set_cursor(point);
        self.ensure_cursor_visible = true;
        self.refresh_view_with_transaction(&transaction);
    }

    fn resolve_git_conflict_at_index(
        &mut self,
        index: usize,
        choice: ConflictChoice,
        auto_navigate: bool,
    ) -> bool {
        let conflicts = self.active_file_conflicts();
        if conflicts.is_empty() {
            self.status = "当前文件没有可解决的 Git 冲突标记".into();
            return false;
        }
        let Some(block) = conflicts.get(index) else {
            self.status = "目标冲突块已失效，请重新导航".into();
            return false;
        };
        let target = block.start;
        let Some(transaction) = apply_conflict_choice(&mut self.document.buffer, block, choice)
        else {
            self.status = "无法解析当前冲突块".into();
            return false;
        };
        let remaining = conflicts.len().saturating_sub(1);
        self.finish_conflict_resolution(transaction, target);
        self.status = if remaining == 0 {
            "已解决文件内全部冲突；请保存并暂存文件以标记为已解决".into()
        } else {
            format!("{}，剩余 {remaining} 处冲突", choice.label())
        };
        if auto_navigate && remaining > 0 {
            self.goto_next_conflict();
        }
        true
    }

    fn open_conflict_compare_at(&mut self, index: usize) -> bool {
        let conflicts = self.active_file_conflicts();
        if conflicts.is_empty() {
            self.status = "当前文件没有可比较的 Git 冲突标记".into();
            return false;
        }
        let Some(block) = conflicts.get(index) else {
            self.status = "目标冲突块已失效，请重新导航".into();
            return false;
        };
        let current = self
            .document
            .buffer
            .text_range(block.ours_start..block.ours_end());
        let incoming = self
            .document
            .buffer
            .text_range(block.theirs_start..block.theirs_end());
        self.conflict_compare = Some(ConflictCompareView {
            path: self.document.path.clone(),
            index,
            total: conflicts.len(),
            current_label: if block.ours_label.is_empty() {
                "当前".into()
            } else {
                block.ours_label.clone()
            },
            incoming_label: if block.theirs_label.is_empty() {
                "传入".into()
            } else {
                block.theirs_label.clone()
            },
            rows: build_conflict_diff_rows(&current, &incoming),
        });
        self.status = format!("正在比较第 {} / {} 处冲突", index + 1, conflicts.len());
        true
    }

    fn open_conflict_compare(&mut self) -> bool {
        let conflicts = self.active_file_conflicts();
        if conflicts.is_empty() {
            self.status = "当前文件没有可比较的 Git 冲突标记".into();
            return false;
        }
        let Some(index) = self.conflict_containing_cursor(&conflicts) else {
            self.status = "光标不在合并冲突内，请先转到要比较的冲突".into();
            return false;
        };
        self.open_conflict_compare_at(index)
    }

    /// Open the editable three-pane merge editor for the active document.
    pub(super) fn open_merge_editor(&mut self) -> bool {
        let text = self.document.buffer.to_string();
        let conflicts = find_conflicts(&text);
        if conflicts.is_empty() {
            self.status = "当前文件没有可编辑的 Git 冲突标记".into();
            return false;
        }
        if conflicts.len() > 500 || text.len() > 4 * 1024 * 1024 {
            self.status = "冲突块过多或文件过大，无法打开合并编辑器".into();
            return false;
        }
        let selected = self.active_conflict_index(&conflicts).unwrap_or(0);
        let views = conflicts
            .iter()
            .map(|block| MergeConflictView {
                current_label: if block.ours_label.is_empty() {
                    "当前".into()
                } else {
                    block.ours_label.clone()
                },
                incoming_label: if block.theirs_label.is_empty() {
                    "传入".into()
                } else {
                    block.theirs_label.clone()
                },
                current: merge_slice_chars(&text, block.ours_start, block.ours_end()),
                base: merge_conflict_base(&text, block),
                incoming: merge_slice_chars(&text, block.theirs_start, block.theirs_end()),
            })
            .collect();
        let count = conflicts.len();
        self.merge_editor = Some(MergeEditorState {
            path: self.document.path.clone(),
            original_text: text.clone(),
            blocks: conflicts,
            conflicts: views,
            choices: vec![None; count],
            selected,
            result: text,
            result_edited: false,
            focus_result: true,
        });
        self.conflict_compare = None;
        self.status = format!("已打开合并编辑器：{count} 处冲突");
        true
    }

    /// Choose a resolution for the selected conflict and rebuild the Result
    /// pane from the pristine original. Manual edits disable quick choices
    /// until the user resets the Result pane.
    pub(super) fn set_merge_editor_choice(&mut self, choice: Option<MergeEditorChoice>) -> bool {
        let Some(state) = self.merge_editor.as_mut() else {
            return false;
        };
        if state.result_edited {
            self.status = "合并结果已手动编辑；请先重置结果再使用快捷选择".into();
            return false;
        }
        let Some(slot) = state.choices.get_mut(state.selected) else {
            return false;
        };
        *slot = choice;
        regenerate_merge_result(state);
        self.status = match choice {
            Some(choice) => format!("冲突 {}：{}", state.selected + 1, choice.label()),
            None => format!("已重置冲突 {}", state.selected + 1),
        };
        true
    }

    pub(super) fn select_merge_conflict(&mut self, forward: bool) -> bool {
        let Some(state) = self.merge_editor.as_mut() else {
            return false;
        };
        let len = state.conflicts.len();
        if len == 0 {
            return false;
        }
        state.selected = if forward {
            (state.selected + 1) % len
        } else {
            (state.selected + len - 1) % len
        };
        state.focus_result = false;
        self.status = format!("合并编辑器：冲突 {} / {len}", state.selected + 1);
        true
    }

    pub(super) fn reset_merge_editor_result(&mut self) {
        let Some(state) = self.merge_editor.as_mut() else {
            return;
        };
        state.choices.fill(None);
        regenerate_merge_result(state);
        self.status = "已重置合并结果并恢复全部冲突标记".into();
    }

    /// Apply the edited Result pane to the document as one undoable
    /// transaction. Incomplete conflict markers are rejected.
    pub(super) fn apply_merge_editor_result(&mut self) -> bool {
        let Some(state) = self.merge_editor.as_ref() else {
            return false;
        };
        if merge_result_has_markers(&state.result) {
            self.status = "合并结果仍包含未解决的冲突标记；请选择处理方式或手动清除全部标记".into();
            return false;
        }
        if state.path != self.document.path {
            self.status = "活动文档已切换；请返回原文件后重新打开合并编辑器".into();
            return false;
        }
        let result = state.result.clone();
        let current = self.document.buffer.to_string();
        if result == current {
            self.merge_editor = None;
            self.status = "合并结果没有变化".into();
            return true;
        }
        let len = self.document.buffer.len_chars();
        let transaction = self.document.buffer.replace_range(0..len, &result);
        self.merge_editor = None;
        self.finish_conflict_resolution(transaction, 0);
        self.status = "已应用合并编辑器结果；请保存并暂存文件以标记为已解决".into();
        true
    }

    pub(super) fn resolve_git_conflict(&mut self, choice: ConflictChoice) -> bool {
        let conflicts = self.active_file_conflicts();
        if conflicts.is_empty() {
            self.status = "当前文件没有可解决的 Git 冲突标记".into();
            return false;
        }
        let Some(index) = self.active_conflict_index(&conflicts) else {
            self.status = "光标不在合并冲突内，请先转到下一处冲突".into();
            return false;
        };
        let auto_navigate = self.merge_conflict_auto_navigate();
        self.resolve_git_conflict_at_index(index, choice, auto_navigate)
    }

    pub(super) fn resolve_git_conflict_block(
        &mut self,
        index: usize,
        choice: ConflictChoice,
    ) -> bool {
        self.resolve_git_conflict_at_index(index, choice, false)
    }

    pub(super) fn resolve_all_git_conflicts(&mut self, choice: ConflictChoice) -> bool {
        let conflicts = self.active_file_conflicts();
        if conflicts.is_empty() {
            self.status = "当前文件没有可解决的 Git 冲突标记".into();
            return false;
        }
        let count = conflicts.len();
        let target = conflicts.first().map(|block| block.start).unwrap_or(0);
        let Some(transaction) =
            apply_conflict_choices(&mut self.document.buffer, &conflicts, choice)
        else {
            self.status = "无法批量解析当前文件中的冲突".into();
            return false;
        };
        self.finish_conflict_resolution(transaction, target);
        self.status = format!("已解决文件内全部 {count} 处冲突；请保存并暂存文件以标记为已解决");
        true
    }

    pub(super) fn accept_conflict_selection(&mut self) -> bool {
        let conflicts = self.active_file_conflicts();
        if conflicts.is_empty() {
            self.status = "当前文件没有可解决的 Git 冲突标记".into();
            return false;
        }
        let Some(index) = self.conflict_containing_cursor(&conflicts) else {
            self.status = "光标不在合并冲突内".into();
            return false;
        };
        let block = &conflicts[index];
        let cursor = self.document.buffer.point_to_char(self.document.cursor);
        let choice = if cursor < block.ours_end() {
            Some(ConflictChoice::Current)
        } else if cursor >= block.theirs_start && cursor <= block.end {
            Some(ConflictChoice::Incoming)
        } else {
            None
        };
        let Some(choice) = choice else {
            self.status = if cursor < block.separator_start {
                "光标位于共同祖先内容中，请移到当前或传入内容后再采用".into()
            } else {
                "光标位于冲突分隔标记上，请移到当前或传入内容后再采用".into()
            };
            return false;
        };
        self.resolve_git_conflict_at_index(index, choice, false)
    }

    fn navigate_conflict(&mut self, forward: bool) -> bool {
        let conflicts = self.active_file_conflicts();
        if conflicts.is_empty() {
            self.status = "此文件没有合并冲突".into();
            return false;
        }
        let current = self.conflict_containing_cursor(&conflicts);
        if conflicts.len() == 1 && current == Some(0) {
            self.status = "此文件没有其他合并冲突".into();
            return false;
        }
        let cursor = self.document.buffer.point_to_char(self.document.cursor);
        let index = if forward {
            conflicts
                .iter()
                .enumerate()
                .find(|(index, block)| Some(*index) != current && block.start > cursor)
                .map(|(index, _)| index)
                .unwrap_or(0)
        } else {
            conflicts
                .iter()
                .enumerate()
                .rev()
                .find(|(index, block)| Some(*index) != current && block.start < cursor)
                .map(|(index, _)| index)
                .unwrap_or(conflicts.len() - 1)
        };
        let point = self.document.buffer.char_to_point(conflicts[index].start);
        self.column_selection = None;
        self.column_drag_origin = None;
        self.document.cursor = point;
        self.document.anchor = point;
        self.document.extra_selections.clear();
        self.document.view.set_cursor(point);
        self.ensure_cursor_visible = true;
        self.status = format!("已转到第 {} / {} 处冲突", index + 1, conflicts.len());
        true
    }

    pub(super) fn goto_next_conflict(&mut self) -> bool {
        self.navigate_conflict(true)
    }

    pub(super) fn goto_previous_conflict(&mut self) -> bool {
        self.navigate_conflict(false)
    }

    fn commit_git(&mut self) {
        let message = self.commit_message.trim().to_string();
        if message.is_empty() {
            self.status = "请输入提交消息".into();
            return;
        }
        let Some(repo) = rc_git::discover_repo(&self.workspace_root) else {
            return;
        };
        match rc_git::commit(&repo, &message) {
            Ok(()) => {
                self.commit_message.clear();
                self.status = "提交成功".into();
                self.git.refresh();
                self.git_blame.refresh();
                self.quick_diff.refresh();
            }
            Err(error) => self.status = format!("提交失败: {error}"),
        }
    }

    fn reload_open_files_after_git_change(&mut self) {
        let open_paths = self.all_open_paths();
        let active_reloaded = self.reload_open_paths_all_groups(&open_paths);
        self.reset_document_ui();
        if active_reloaded {
            self.refresh_view();
        }
        self.sync_file_monitor_with_open_tabs();
        self.sync_lsp_document();
        self.explorer.refresh();
        self.workspace_files =
            list_files(&self.workspace_root, &SearchOptions::default()).unwrap_or_default();
    }

    pub(super) fn run_git_remote_action(&mut self, action: rc_git::GitRemoteAction) {
        if matches!(
            action,
            rc_git::GitRemoteAction::Pull | rc_git::GitRemoteAction::Sync
        ) && self.any_dirty_all_groups()
        {
            self.status = "Git 拉取/同步已取消：存在未保存的标签页".into();
            return;
        }
        if self.git.action_loading {
            self.status = "Git 操作正在执行，请稍候".into();
            return;
        }
        if !self.git.status.is_repo {
            self.status = "当前工作区不是 Git 仓库".into();
            return;
        }
        if self.git.run_action(action) {
            self.pending_git_action = Some(PendingGitOperation::Remote(action));
            self.status = format!("Git: {}…", action.label());
        }
    }

    pub(super) fn run_git_stash_action(&mut self, action: rc_git::GitStashAction) {
        let mutates_worktree = !matches!(action, rc_git::GitStashAction::Drop { .. });
        if mutates_worktree && self.any_dirty_all_groups() {
            self.status = "Git 储藏操作已取消：存在未保存的标签页".into();
            return;
        }
        if self.git.action_loading {
            self.status = "Git 操作正在执行，请稍候".into();
            return;
        }
        if !self.git.status.is_repo {
            self.status = "当前工作区不是 Git 仓库".into();
            return;
        }
        let label = action.label();
        if self.git.run_stash_action(action.clone()) {
            self.pending_git_action = Some(PendingGitOperation::Stash(action));
            self.status = format!("Git: {label}…");
        }
    }

    pub(super) fn poll_git_actions(&mut self) {
        let Some(result) = self.git.poll_action() else {
            return;
        };
        let action = self.pending_git_action.take();
        match result {
            Ok(message) => {
                let reload_worktree = matches!(
                    &action,
                    Some(PendingGitOperation::Remote(
                        rc_git::GitRemoteAction::Pull | rc_git::GitRemoteAction::Sync
                    )) | Some(PendingGitOperation::Stash(
                        rc_git::GitStashAction::Push { .. }
                            | rc_git::GitStashAction::Apply { .. }
                            | rc_git::GitStashAction::Pop { .. }
                    ))
                );
                if reload_worktree {
                    self.reload_open_files_after_git_change();
                }
                self.status = format!("Git: {message}");
            }
            Err(error) => self.status = format!("Git 操作失败: {error}"),
        }
        self.git.refresh();
    }

    pub(super) fn open_git_stash_prompt(&mut self) {
        if !self.git.status.is_repo {
            self.status = "当前工作区不是 Git 仓库".into();
            return;
        }
        if self.any_dirty_all_groups() {
            self.status = "储藏前请先保存所有未保存的标签页".into();
            return;
        }
        self.palette_open = false;
        self.find.close();
        self.git_stash_prompt = Some(GitStashPrompt {
            message: String::new(),
            include_untracked: true,
            focus: true,
        });
    }

    pub(super) fn submit_git_stash_prompt(&mut self) {
        let Some(prompt) = self.git_stash_prompt.take() else {
            return;
        };
        self.run_git_stash_action(rc_git::GitStashAction::Push {
            message: prompt.message,
            include_untracked: prompt.include_untracked,
        });
    }

    pub(super) fn open_stash_palette(&mut self) {
        let Some(repo) = rc_git::discover_repo(&self.workspace_root) else {
            self.status = "当前工作区不是 Git 仓库".into();
            return;
        };
        match rc_git::list_stashes(&repo) {
            Ok(stashes) if stashes.is_empty() => {
                self.status = "没有已储藏的更改".into();
            }
            Ok(stashes) => {
                self.palette_stashes = stashes;
                self.find.close();
                self.palette_open = true;
                self.palette_mode = PaletteMode::Stashes;
                self.palette_query.clear();
                self.palette_selected = 0;
                self.palette_task_scope = None;
                self.status = format!("{} 个储藏", self.palette_stashes.len());
            }
            Err(error) => self.status = format!("读取储藏失败: {error}"),
        }
    }

    pub(super) fn stash_indices(&self) -> Vec<usize> {
        let query = self.palette_query.trim().to_lowercase();
        self.palette_stashes
            .iter()
            .enumerate()
            .filter(|(_, stash)| {
                query.is_empty()
                    || stash.message.to_lowercase().contains(&query)
                    || stash.selector.to_lowercase().contains(&query)
                    || stash
                        .branch
                        .as_deref()
                        .is_some_and(|branch| branch.to_lowercase().contains(&query))
            })
            .map(|(index, _)| index)
            .collect()
    }

    pub(super) fn apply_stash_at(&mut self, index: usize, pop: bool) {
        let Some(stash) = self.palette_stashes.get(index).cloned() else {
            return;
        };
        self.palette_open = false;
        let action = if pop {
            rc_git::GitStashAction::Pop {
                selector: stash.selector,
            }
        } else {
            rc_git::GitStashAction::Apply {
                selector: stash.selector,
            }
        };
        self.run_git_stash_action(action);
    }

    pub(super) fn apply_selected_stash(&mut self, pop: bool) {
        let indices = self.stash_indices();
        if indices.is_empty() {
            return;
        }
        let index = indices
            .get(self.palette_selected.min(indices.len() - 1))
            .copied()
            .unwrap_or(0);
        self.apply_stash_at(index, pop);
    }

    pub(super) fn drop_stash_at(&mut self, index: usize) {
        let Some(stash) = self.palette_stashes.get(index).cloned() else {
            return;
        };
        self.palette_open = false;
        self.run_git_stash_action(rc_git::GitStashAction::Drop {
            selector: stash.selector,
        });
    }

    pub(super) fn drop_selected_stash(&mut self) {
        let indices = self.stash_indices();
        if indices.is_empty() {
            return;
        }
        let index = indices
            .get(self.palette_selected.min(indices.len() - 1))
            .copied()
            .unwrap_or(0);
        self.drop_stash_at(index);
    }

    fn pop_latest_stash(&mut self) {
        let Some(repo) = rc_git::discover_repo(&self.workspace_root) else {
            self.status = "当前工作区不是 Git 仓库".into();
            return;
        };
        match rc_git::list_stashes(&repo) {
            Ok(stashes) => match stashes.first() {
                Some(stash) => self.run_git_stash_action(rc_git::GitStashAction::Pop {
                    selector: stash.selector.clone(),
                }),
                None => self.status = "没有已储藏的更改".into(),
            },
            Err(error) => self.status = format!("读取储藏失败: {error}"),
        }
    }

    fn open_source_control(&mut self) {
        self.explorer_open = true;
        self.sidebar_view = SidebarView::SourceControl;
        self.git.refresh();
    }

    fn show_explorer(&mut self) {
        self.explorer_open = true;
        self.sidebar_view = SidebarView::Explorer;
        self.explorer_keyboard_active = true;
    }

    /// Reveal the active document in the Explorer tree by expanding all of
    /// its workspace ancestors, selecting the row and requesting scroll-to-row.
    pub(super) fn reveal_active_file_in_explorer(&mut self) -> bool {
        let path = self.document.path.clone();
        if self.explorer.reveal(&path) {
            self.explorer_open = true;
            self.sidebar_view = SidebarView::Explorer;
            self.explorer_selection.select_single(&path);
            self.pending_explorer_reveal = Some(path.clone());
            self.explorer_keyboard_active = true;
            self.status = format!(
                "已在资源管理器中显示 {}",
                relative_display(&path, &self.workspace_root)
            );
            true
        } else if !path.starts_with(&self.workspace_root) {
            self.status = "活动文件不在当前工作区内，无法在资源管理器中显示".into();
            false
        } else {
            self.status = "活动文件被忽略或不在当前文件树中".into();
            false
        }
    }

    fn explorer_auto_reveal_enabled(&self) -> bool {
        self.settings
            .extra
            .get("explorer.autoReveal")
            .and_then(serde_json::Value::as_bool)
            .or_else(|| {
                self.settings
                    .extra
                    .pointer("/explorer/autoReveal")
                    .and_then(serde_json::Value::as_bool)
            })
            .unwrap_or(true)
    }

    /// Copy an absolute or workspace-relative Explorer path to the system
    /// clipboard using a clean path without the Windows verbatim prefix.
    pub(super) fn copy_explorer_path(&mut self, path: &Path, relative: bool, ctx: &egui::Context) {
        let text = if relative {
            let value = relative_display(path, &self.workspace_root);
            if value.is_empty() {
                ".".to_string()
            } else {
                value
            }
        } else {
            clean_path_for_clipboard(path)
        };
        ctx.copy_text(text.clone());
        self.status = if relative {
            format!("已复制相对路径: {text}")
        } else {
            format!("已复制路径: {text}")
        };
    }

    fn open_search_hit(&mut self, hit: &rc_search::SearchHit) {
        self.open_path(hit.path.clone());
        let last_line = self.document.buffer.len_lines().saturating_sub(1) as u32;
        let line = (hit.line.saturating_sub(1) as u32).min(last_line);
        let column = hit.column.saturating_sub(1) as u32;
        let point = Point::new(line, column);
        self.column_selection = None;
        self.column_drag_origin = None;
        self.document.anchor = point;
        self.document.cursor = point;
        self.document.extra_selections.clear();
        self.document.view.set_cursor(point);
        self.ensure_cursor_visible = true;
        self.status = format!("{}:{}:{}", hit.path.display(), hit.line, hit.column);
    }

    fn replace_all_workspace(&mut self) {
        if self.any_dirty_all_groups() {
            self.workspace_search.error = Some("请先保存所有打开的文件，再执行工作区替换".into());
            return;
        }
        let replaced = self.workspace_search.results.len();
        match self.workspace_search.replace_all() {
            Ok(changed) => {
                let active_reloaded = self.reload_open_paths_all_groups(&changed);
                if active_reloaded {
                    self.reset_document_ui();
                    self.refresh_view();
                }
                self.sync_file_monitor_with_open_tabs();
                self.explorer.refresh();
                self.workspace_files =
                    list_files(&self.workspace_root, &SearchOptions::default()).unwrap_or_default();
                self.workspace_search.error = None;
                self.status = format!("已在 {} 个文件中替换 {} 处", changed.len(), replaced);
                self.workspace_search.start(&self.workspace_root);
            }
            Err(error) => self.workspace_search.error = Some(error),
        }
    }

    fn refresh_outline_symbols(&mut self) {
        let lsp_symbols = self
            .lsp
            .document_symbols_for(&self.document.path)
            .map(<[LspDocumentSymbol]>::to_vec);
        if let Some(symbols) = lsp_symbols {
            self.outline_symbols = lsp_document_symbols_to_syntax(&self.document.buffer, &symbols);
        } else {
            let language = rc_syntax::language_for_path(&self.document.path).unwrap_or("plain");
            let text = self.document.buffer.to_string();
            self.outline_symbols = rc_syntax::document_symbols(&text, language);
        }
        self.lsp_outline_generation = self.lsp.document_symbols_generation();
        self.outline_applied_generation = self.outline_generation;
        self.outline_refresh_due = None;
        self.outline_worker = None;
    }

    fn start_outline_worker(&mut self) {
        if self.outline_worker.is_some() {
            return;
        }
        if self.lsp.document_symbols_for(&self.document.path).is_some() {
            self.refresh_outline_symbols();
            return;
        }
        self.outline_refresh_due = None;
        let generation = self.outline_generation;
        let language = rc_syntax::language_for_path(&self.document.path)
            .unwrap_or("plain")
            .to_string();
        let text = self.document.buffer.to_string();
        let (sender, receiver) = std::sync::mpsc::channel();
        match std::thread::Builder::new()
            .name("rc-outline-refresh".into())
            .spawn(move || {
                let symbols = rc_syntax::document_symbols(&text, &language);
                let _ = sender.send((generation, symbols));
            }) {
            Ok(_) => self.outline_worker = Some(receiver),
            Err(_) => self.refresh_outline_symbols(),
        }
    }

    pub(super) fn poll_outline_worker(&mut self) {
        let Some(worker) = self.outline_worker.as_ref() else {
            return;
        };
        match worker.try_recv() {
            Ok((generation, symbols)) => {
                self.outline_worker = None;
                if generation == self.outline_generation {
                    if self.lsp.document_symbols_for(&self.document.path).is_some() {
                        self.refresh_outline_symbols();
                    } else {
                        self.outline_symbols = symbols;
                        self.outline_applied_generation = generation;
                        self.outline_refresh_due = None;
                    }
                } else {
                    // The document changed while scanning; reschedule for the newest version.
                    self.outline_refresh_due = Some(Instant::now());
                }
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.outline_worker = None;
                self.refresh_outline_symbols();
            }
        }
    }

    pub(super) fn outline_worker_active(&self) -> bool {
        self.outline_worker.is_some()
    }

    fn active_fold_lines(&self) -> Vec<usize> {
        let mut lines = vec![self.document.cursor.line as usize];
        for &(start, end) in &self.document.extra_selections {
            let offset = start.max(end);
            lines.push(self.document.buffer.char_to_point(offset).line as usize);
        }
        lines.sort_unstable();
        lines.dedup();
        lines
    }

    fn refresh_selection_after_fold(&mut self) {
        let (primary, reverse, extras) = {
            let buffer = &self.document.buffer;
            let folding = &self.document.folding;
            let map_offset = |offset: usize| {
                let point = buffer.char_to_point(offset);
                let line = folding.mapped_visible_line(point.line as usize);
                let column = point
                    .column
                    .min(buffer.line_text(line).chars().count() as u32);
                buffer.point_to_char(Point::new(line as u32, column))
            };
            let anchor = map_offset(buffer.point_to_char(self.document.anchor));
            let active = map_offset(buffer.point_to_char(self.document.cursor));
            let primary = SelectionRange::new(anchor, active);
            let extras = self
                .document
                .extra_selections
                .iter()
                .map(|&(start, end)| {
                    SelectionRange::new(map_offset(start.min(end)), map_offset(start.max(end)))
                })
                .collect();
            (primary, active < anchor, extras)
        };
        self.set_primary_aware_selections(primary, reverse, extras);
        self.fold_display_layout = None;
        self.fold_display_key = None;
        self.lsp.hover = None;
        self.ensure_cursor_visible = true;
    }

    fn run_fold_action(&mut self, action: FoldAction) {
        if !self.folding_enabled() {
            self.status = "代码折叠已通过 editor.folding=false 禁用".into();
            return;
        }
        self.ensure_folding_fresh();
        let lines = self.active_fold_lines();
        let mut changed = 0usize;
        match action {
            FoldAction::Fold => {
                for line in lines {
                    changed += usize::from(self.document.folding.fold_at(line, false).is_some());
                }
            }
            FoldAction::FoldRecursively => {
                for line in lines {
                    changed += usize::from(self.document.folding.fold_at(line, true).is_some());
                }
            }
            FoldAction::Unfold => {
                for line in lines {
                    changed += usize::from(self.document.folding.unfold_at(line, false).is_some());
                }
            }
            FoldAction::UnfoldRecursively => {
                for line in lines {
                    changed += usize::from(self.document.folding.unfold_at(line, true).is_some());
                }
            }
            FoldAction::Toggle => {
                for line in lines {
                    changed += usize::from(self.document.folding.toggle_at(line).is_some());
                }
            }
            FoldAction::FoldAll => {
                let before = self.document.folding.collapsed_ranges().len();
                self.document.folding.fold_all();
                changed = self
                    .document
                    .folding
                    .collapsed_ranges()
                    .len()
                    .saturating_sub(before);
            }
            FoldAction::UnfoldAll => {
                changed = self.document.folding.unfold_all();
            }
        }
        if changed == 0 {
            self.status = match action {
                FoldAction::Unfold | FoldAction::UnfoldRecursively | FoldAction::UnfoldAll => {
                    "当前位置没有已折叠区域".into()
                }
                FoldAction::FoldAll => "没有可折叠区域".into(),
                _ => "当前位置没有可折叠区域".into(),
            };
            return;
        }
        self.refresh_selection_after_fold();
        self.status = match action {
            FoldAction::Fold | FoldAction::FoldRecursively => format!("已折叠 {changed} 个区域"),
            FoldAction::Unfold | FoldAction::UnfoldRecursively => {
                format!("已展开 {changed} 个区域")
            }
            FoldAction::Toggle => format!("已切换 {changed} 个折叠区域"),
            FoldAction::FoldAll => format!("已折叠 {changed} 个顶层区域"),
            FoldAction::UnfoldAll => format!("已展开 {changed} 个区域"),
        };
    }

    fn toggle_fold_at_line(&mut self, line: usize) {
        if !self.folding_enabled() {
            self.status = "代码折叠已禁用".into();
            return;
        }
        self.ensure_folding_fresh();
        let Some((collapsed, range)) = self.document.folding.toggle_at(line) else {
            return;
        };
        self.refresh_selection_after_fold();
        self.status = if collapsed {
            format!("已折叠 {} 行", range.span_lines())
        } else {
            "已展开折叠区域".into()
        };
    }

    fn folding_enabled(&self) -> bool {
        self.settings
            .extra
            .get("editor.folding")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true)
    }

    fn column_selection_mode_enabled(&self) -> bool {
        self.settings
            .extra
            .get("editor.columnSelection")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
    }

    fn rebuild_folding_now(&mut self) {
        let tab_size = self.settings.editor.tab_size.unwrap_or(4).clamp(1, 16) as usize;
        let enabled = self.folding_enabled();
        let mut providers: Vec<FoldRange> = if enabled {
            self.document
                .syntax
                .folding_ranges()
                .into_iter()
                .filter(|range| range.end_line > range.start_line)
                .map(|range| FoldRange {
                    start: range.start_line,
                    end: range.end_line,
                })
                .collect()
        } else {
            Vec::new()
        };
        if enabled {
            if let Some(ranges) = self.lsp.folding_ranges_for(&self.document.path) {
                providers.extend(ranges.iter().filter_map(|range| {
                    let start = range.start_line as usize;
                    let end = range.end_line as usize;
                    (end > start).then_some(FoldRange { start, end })
                }));
            }
        }
        self.document.folding.rebuild_with_providers(
            &self.document.buffer,
            tab_size,
            enabled,
            &providers,
        );
        self.lsp_folding_generation = self.lsp.folding_ranges_generation();
        self.fold_display_layout = None;
        self.fold_display_key = None;
        self.fold_refresh_due = None;
    }

    fn ensure_folding_fresh(&mut self) {
        if self.document.folding.is_dirty() {
            self.rebuild_folding_now();
        }
    }

    pub(super) fn flush_folding_refresh_if_due(&mut self) {
        if self
            .fold_refresh_due
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            if self.document.folding.is_dirty() {
                self.rebuild_folding_now();
            } else {
                self.fold_refresh_due = None;
            }
        }
    }

    pub(super) fn flush_outline_refresh_if_due(&mut self) {
        if self.outline_worker.is_none()
            && self
                .outline_refresh_due
                .is_some_and(|deadline| Instant::now() >= deadline)
        {
            self.start_outline_worker();
        }
    }

    fn flush_outline_refresh_now(&mut self) {
        if self.outline_refresh_due.take().is_some()
            || self.outline_worker.is_some()
            || self.outline_applied_generation != self.outline_generation
        {
            self.refresh_outline_symbols();
        }
    }

    fn open_symbol_palette(&mut self) {
        // 符号面板必须展示当前缓冲区，即使编辑后的防抖窗口尚未到期。
        self.flush_outline_refresh_now();
        self.palette_symbols = self
            .outline_symbols
            .iter()
            .flat_map(rc_syntax::DocumentSymbol::flatten)
            .cloned()
            .collect();
        self.open_palette(PaletteMode::Symbols);
        self.status = format!("{} 个符号", self.palette_symbols.len());
    }

    fn open_goto_line(&mut self) {
        self.find.close();
        self.palette_mode = PaletteMode::GoToLine;
        self.palette_open = true;
        self.palette_query.clear();
        self.palette_selected = 0;
        self.palette_task_scope = None;
        self.status = "输入行号，或 行号:列号".into();
    }

    pub(super) fn submit_goto_line(&mut self) {
        let line_count = self.document.buffer.len_lines();
        let Some((line, column)) = parse_goto_line(&self.palette_query, line_count) else {
            self.status = format!("无效行号；当前文件共 {line_count} 行");
            return;
        };
        let line_index = line.saturating_sub(1).min(line_count.saturating_sub(1));
        let line_len = self.document.buffer.line_text(line_index).chars().count();
        let column_index = column.saturating_sub(1).min(line_len);
        let point = Point::new(line_index as u32, column_index as u32);
        self.column_selection = None;
        self.column_drag_origin = None;
        self.document.cursor = point;
        self.document.anchor = point;
        self.document.extra_selections.clear();
        self.document.view.set_cursor(point);
        self.ensure_cursor_visible = true;
        self.palette_open = false;
        self.status = format!("第 {} 行，第 {} 列", line_index + 1, column_index + 1);
    }

    fn open_branch_palette(&mut self) {
        let Some(repo) = rc_git::discover_repo(&self.workspace_root) else {
            self.status = "当前工作区不是 Git 仓库".into();
            return;
        };
        match rc_git::branches(&repo) {
            Ok(branches) => {
                self.palette_branches = branches;
                self.find.close();
                self.palette_mode = PaletteMode::Branches;
                self.palette_open = true;
                self.palette_query.clear();
                self.palette_selected = 0;
                self.palette_task_scope = None;
                let local = self
                    .palette_branches
                    .iter()
                    .filter(|branch| !branch.remote)
                    .count();
                self.status = format!("{local} 个本地分支");
            }
            Err(error) => self.status = format!("读取分支失败: {error}"),
        }
    }

    pub(super) fn branch_indices(&self) -> Vec<usize> {
        let query = self.palette_query.trim().to_lowercase();
        self.palette_branches
            .iter()
            .enumerate()
            .filter(|(_, branch)| !branch.remote)
            .filter(|(_, branch)| query.is_empty() || branch.name.to_lowercase().contains(&query))
            .map(|(index, _)| index)
            .collect()
    }

    pub(super) fn activate_branch(&mut self, index: usize) {
        let Some(branch) = self.palette_branches.get(index).cloned() else {
            return;
        };
        if branch.current {
            self.palette_open = false;
            self.status = format!("已在分支 {}", branch.name);
            return;
        }
        if self.any_dirty_all_groups() {
            self.palette_open = false;
            self.status = "切换分支已取消：存在未保存的标签页".into();
            return;
        }
        let Some(repo) = rc_git::discover_repo(&self.workspace_root) else {
            self.status = "当前工作区不是 Git 仓库".into();
            return;
        };
        match rc_git::checkout(&repo, &branch.name) {
            Ok(()) => {
                self.palette_open = false;
                let open_paths = self.all_open_paths();
                self.reload_open_paths_all_groups(&open_paths);
                self.reset_document_ui();
                self.sync_file_monitor_with_open_tabs();
                self.sync_lsp_document();
                self.explorer.refresh();
                self.workspace_files =
                    list_files(&self.workspace_root, &SearchOptions::default()).unwrap_or_default();
                self.git.refresh();
                self.status = format!("已切换到分支 {}", branch.name);
            }
            Err(error) => {
                self.palette_open = false;
                self.status = format!("切换分支失败: {error}");
            }
        }
    }

    fn open_workspace_symbol_palette(&mut self) {
        self.find.close();
        self.lsp.cancel_workspace_symbols();
        self.workspace_files =
            list_files(&self.workspace_root, &SearchOptions::default()).unwrap_or_default();
        self.workspace_symbols.start(self.workspace_files.clone());
        self.palette_mode = PaletteMode::WorkspaceSymbols;
        self.palette_open = true;
        self.palette_query.clear();
        self.palette_selected = 0;
        self.palette_task_scope = None;
        self.status = "正在索引工作区符号…".into();
    }

    pub(super) fn poll_workspace_symbols(&mut self) {
        if self.palette_open && self.palette_mode == PaletteMode::WorkspaceSymbols {
            self.workspace_symbols
                .schedule_lsp_query(&self.palette_query);
            if let Some(query) = self.workspace_symbols.take_lsp_query_due(Instant::now()) {
                if !self.lsp.request_workspace_symbol(&query) {
                    self.workspace_symbols.finish_lsp_query_unavailable(&query);
                }
            }
        }
        if self.workspace_symbols.poll() {
            if let Some(error) = &self.workspace_symbols.error {
                self.status = format!("工作区符号索引失败: {error}");
            } else {
                let elapsed = self.workspace_symbols.elapsed_ms.unwrap_or_default();
                self.status = format!(
                    "工作区符号：{} 个（{} ms）",
                    self.workspace_symbols.entries.len(),
                    elapsed
                );
            }
        }
    }

    pub(super) fn workspace_symbol_indices(&self) -> Vec<usize> {
        filtered_workspace_symbol_indices(
            &self.palette_query,
            &self.workspace_symbols.entries,
            &self.workspace_root,
        )
    }

    pub(super) fn activate_workspace_symbol(&mut self, index: usize) {
        let Some(entry) = self.workspace_symbols.entries.get(index).cloned() else {
            return;
        };
        if entry.needs_resolve {
            let Some(lsp_index) = entry.lsp_index else {
                self.status = "该工作区符号缺少可解析索引".into();
                return;
            };
            if !self.workspace_symbols.begin_resolve(index) {
                self.status = "正在解析工作区符号位置…".into();
                return;
            }
            if self.lsp.request_workspace_symbol_resolve(lsp_index) {
                self.status = "正在解析工作区符号位置…".into();
            } else {
                self.workspace_symbols.resolving = None;
                self.status = "LSP 尚未就绪或未声明 workspaceSymbol/resolve".into();
            }
            return;
        }
        self.palette_open = false;
        self.navigate_resolved_workspace_symbol(entry);
    }

    fn navigate_resolved_workspace_symbol(&mut self, entry: WorkspaceSymbolEntry) {
        self.lsp.cancel_workspace_symbols();
        self.open_path(entry.path.clone());
        let offset = if let Some(utf16_column) = entry.utf16_column {
            let last_line = self.document.buffer.len_lines().saturating_sub(1);
            let line = (entry.line as usize).min(last_line);
            let line_text = self.document.buffer.line_text(line);
            let column = char_column_from_utf16(&line_text, utf16_column)
                .min(line_text.chars().count() as u32);
            self.document
                .buffer
                .point_to_char(Point::new(line as u32, column))
        } else {
            entry.offset.min(self.document.buffer.len_chars())
        };
        self.select_match(offset..offset);
        self.status = format!("已转到 {}", entry.name);
    }

    fn open_palette(&mut self, mode: PaletteMode) {
        self.explorer_keyboard_active = false;
        if self.palette_mode == PaletteMode::WorkspaceSymbols
            && mode != PaletteMode::WorkspaceSymbols
        {
            self.workspace_symbols.cancel();
            self.lsp.cancel_workspace_symbols();
        }
        self.find.close();
        self.palette_mode = mode;
        self.palette_open = true;
        self.palette_query.clear();
        self.palette_selected = 0;
        self.palette_task_scope = None;
        if mode == PaletteMode::Files {
            self.workspace_files =
                list_files(&self.workspace_root, &SearchOptions::default()).unwrap_or_default();
        } else if mode == PaletteMode::Tasks {
            let _ = self.reload_workspace_tasks();
        }
    }

    fn palette_file_candidates(&self) -> Vec<PathBuf> {
        filter_files(
            &self.palette_query,
            &self.workspace_files,
            &self.workspace_root,
        )
    }

    /// Switch to the configured server for the active document and reuse
    /// already-initialized managers when returning to a previous language.
    fn ensure_lsp_for_document(&mut self) {
        let selection = resolve_lsp_selection(
            &self.workspace_root,
            &self.document.path,
            &self.lsp_registry,
        );
        let new_key = selection
            .as_ref()
            .map(|selection| selection.cache_key.clone());
        let new_language = language_for_path(&self.document.path).map(str::to_string);
        if self.lsp_active_key == new_key {
            self.lsp_language_id = new_language;
            return;
        }

        self.lsp.clear_completions();
        self.lsp.hover = None;
        self.lsp.signature_help = None;
        let old_key = self.lsp_active_key.take();
        let new_manager = if let Some(selection) = selection {
            if let Some(existing) = self.lsp_inactive.remove(&selection.cache_key) {
                existing
            } else {
                start_lsp_manager(&self.workspace_root, &self.document.path, &selection)
            }
        } else {
            LspManager::disabled("当前文档没有已配置的语言服务器")
        };
        let old_manager = std::mem::replace(&mut self.lsp, new_manager);
        if let Some(key) = old_key {
            self.lsp_inactive.insert(key, old_manager);
        }
        self.lsp_active_key = new_key;
        self.lsp_language_id = new_language;
        // A pooled manager may already hold folding ranges for this document;
        // rebuild immediately after switching managers rather than waiting for
        // a new LSP response.
        self.rebuild_folding_now();
    }

    /// Hot-swap the LSP registry without restarting the editor process.
    /// Existing server processes are intentionally stopped so edited command,
    /// env, initializationOptions, rootMarkers or language mappings take
    /// effect on the next initialize handshake.
    fn apply_lsp_registry(&mut self, registry: LanguageServerRegistry) {
        self.lsp_registry = registry;
        self.lsp_inactive.clear();
        self.lsp = LspManager::disabled("语言服务器配置已重载，正在重新启动…");
        self.lsp_active_key = None;
        self.lsp_language_id = None;
        self.lsp_sync_due = None;
        self.signature_help_due = None;
        self.sync_lsp_document();
    }

    /// Re-read both `lsp.json` layers. Returns `Ok(false)` when the effective
    /// registry is unchanged so formatting-only saves do not restart servers.
    fn reload_lsp_configuration(&mut self) -> Result<bool, String> {
        let (user_path, workspace_path) = self.lsp_config_paths.clone();
        let registry =
            LanguageServerRegistry::load_with_workspace_gate(&user_path, &workspace_path)
                .map_err(|error| error.to_string())?;
        if registry == self.lsp_registry {
            return Ok(false);
        }
        self.apply_lsp_registry(registry);
        Ok(true)
    }

    /// Consume pending user/workspace `lsp.json` watcher events and hot-reload.
    /// An invalid save keeps the previous servers alive; fixing the file changes
    /// its stamp again and triggers another reload automatically.
    pub(super) fn poll_lsp_config_changes(&mut self) {
        let changes = self.lsp_config_monitor.poll_changes();
        if changes.is_empty() {
            return;
        }
        for change in changes {
            self.lsp_config_monitor
                .acknowledge(&change.path, change.stamp);
        }
        match self.reload_lsp_configuration() {
            Ok(true) => {
                self.status = "LSP 配置已变化，已自动重载并重启受影响的服务器".to_string();
            }
            Ok(false) => {}
            Err(error) => {
                self.status = format!("LSP 配置自动重载失败（保留旧服务器）: {error}");
            }
        }
    }

    /// Apply freshly loaded settings and refresh derived UI state without
    /// restarting the editor or reloading LSP servers/extensions/tasks.
    fn apply_loaded_settings(&mut self, settings: Settings) {
        let changed = settings != self.settings;
        self.terminal_link_policy = TerminalLinkPolicy::from_settings(&settings.extra);
        self.settings = settings;
        self.git_blame.configure(&self.settings);
        self.quick_diff.configure(&self.settings);
        self.minimap.invalidate();
        self.show_line_numbers = self.settings.editor.line_numbers.unwrap_or(true);
        if changed {
            self.inline_diff_layout = None;
            self.fold_display_layout = None;
            self.fold_display_key = None;
            self.rebuild_folding_now();
        }
    }

    /// Consume settings.json / keybindings.json watcher events and hot-reload
    /// them in place. Invalid layers keep the last known-good values and report
    /// the offending path; the next successful save recovers automatically.
    pub(super) fn poll_config_changes(&mut self) {
        let changes = self.config_monitor.poll_changes();
        if changes.is_empty() {
            return;
        }
        for change in changes {
            self.config_monitor.acknowledge(&change.path, change.stamp);
        }
        let mut errors = Vec::new();
        let mut changed = false;
        match Settings::load_strict(&self.config_paths.settings) {
            Ok(settings) => {
                if settings != self.settings {
                    self.apply_loaded_settings(settings);
                    changed = true;
                }
            }
            Err(error) => errors.push(format!("settings.json: {error}")),
        }
        match Keymap::load_from_paths(&self.config_paths.keybindings) {
            Ok(keymap) => {
                if keymap != self.keymap {
                    self.keymap = keymap;
                    self.pending_chord.clear();
                    changed = true;
                }
            }
            Err(error) => errors.push(format!("keybindings.json: {error}")),
        }
        if !errors.is_empty() {
            self.status = format!(
                "设置/快捷键自动重载失败（保留旧配置）: {}",
                errors.join("; ")
            );
        } else if changed {
            self.status = "设置与快捷键已自动重载".to_string();
        }
    }

    pub(super) fn any_lsp_busy(&self) -> bool {
        self.lsp.busy()
            || self
                .lsp_inactive
                .values()
                .any(LspManager::has_immediate_activity)
    }

    pub(super) fn has_inactive_lsp(&self) -> bool {
        !self.lsp_inactive.is_empty()
    }

    pub(super) fn lsp_diagnostic_sets(
        &self,
    ) -> impl Iterator<Item = &std::collections::HashMap<PathBuf, Vec<Diagnostic>>> + '_ {
        std::iter::once(&self.lsp.diagnostics).chain(
            self.lsp_inactive
                .values()
                .map(|manager| &manager.diagnostics),
        )
    }

    fn lsp_character(&self) -> (u32, u32) {
        let line = self.document.cursor.line;
        let text = self.document.buffer.line_text(line as usize);
        (
            line,
            utf16_column(&text, self.document.cursor.column as usize),
        )
    }

    fn lsp_point_for_offset(&self, offset: usize) -> (u32, u32) {
        let point = self.document.buffer.char_to_point(offset);
        let text = self.document.buffer.line_text(point.line as usize);
        (point.line, utf16_column(&text, point.column as usize))
    }

    /// 把当前文档内容同步给语言服务器。
    fn sync_lsp_document(&mut self) {
        self.ensure_lsp_for_document();
        let Some(language) = self.lsp_language_id.clone() else {
            return;
        };
        if !self.lsp.ready {
            return;
        }
        let text = self.document.buffer.to_string();
        self.lsp.did_change(&self.document.path, &language, &text);
    }

    fn schedule_lsp_sync(&mut self) {
        if self.format_on_save_pending.take().is_some() {
            self.lsp.cancel_formatting();
        }
        if self.lsp_language_id.is_none() || !self.lsp.ready {
            return;
        }
        let signature_was_open = self.lsp.signature_help.is_some();
        // Bump the expected version and cancel in-flight requests now; the
        // incremental/full didChange itself is coalesced for 120 ms.
        self.lsp.invalidate_document(&self.document.path);
        self.lsp_sync_due = Some(Instant::now() + Duration::from_millis(120));
        if signature_was_open {
            self.schedule_signature_help(None, 3, true);
        }
    }

    fn schedule_signature_help(
        &mut self,
        trigger: Option<String>,
        trigger_kind: u32,
        is_retrigger: bool,
    ) {
        if self.lsp_language_id.is_none() || !self.lsp.ready {
            return;
        }
        self.signature_help_due = Some(Instant::now() + Duration::from_millis(120));
        self.signature_help_trigger = trigger;
        self.signature_help_trigger_kind = trigger_kind;
        self.signature_help_is_retrigger = is_retrigger;
    }

    fn maybe_schedule_signature_help(&mut self, ch: char) {
        let popup_open = self.lsp.signature_help.is_some();
        let triggered = self.lsp.is_signature_trigger_character(ch);
        let retriggered = popup_open && self.lsp.is_signature_retrigger_character(ch);
        if triggered || retriggered {
            self.schedule_signature_help(Some(ch.to_string()), 2, popup_open);
        }
    }

    fn cycle_signature_help(&mut self, delta: isize) -> bool {
        let Some(state) = self.lsp.signature_help.as_mut() else {
            return false;
        };
        let count = state.signatures.len();
        if count <= 1 {
            return false;
        }
        let current = state.active_signature.min(count - 1);
        let next = if delta < 0 {
            (current + count - delta.unsigned_abs() % count) % count
        } else {
            (current + delta.unsigned_abs()) % count
        };
        state.active_signature = next;
        let parameters = state.signatures[next].parameters.len();
        state.active_parameter = if parameters == 0 {
            0
        } else {
            state.active_parameter.min(parameters - 1)
        };
        true
    }

    fn flush_lsp_sync_if_due(&mut self) {
        if self
            .lsp_sync_due
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            self.lsp_sync_due = None;
            self.sync_lsp_document();
        }
        if self
            .signature_help_due
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            let trigger = self.signature_help_trigger.take();
            let trigger_kind = self.signature_help_trigger_kind;
            let is_retrigger = self.signature_help_is_retrigger;
            self.signature_help_due = None;
            self.signature_help_trigger_kind = 1;
            self.signature_help_is_retrigger = false;
            let _ = self.request_signature_help_from_cursor(
                trigger.as_deref(),
                trigger_kind,
                is_retrigger,
            );
        }
    }

    fn goto_location(&mut self, path: PathBuf, line: u32, utf16_col: u32, label: &str) {
        self.open_path(path);
        let last_line = self.document.buffer.len_lines().saturating_sub(1) as u32;
        let line = line.min(last_line);
        let text = self.document.buffer.line_text(line as usize);
        let column = char_column_from_utf16(&text, utf16_col);
        let point = Point::new(line, column);
        self.column_selection = None;
        self.column_drag_origin = None;
        self.document.cursor = point;
        self.document.anchor = point;
        self.document.extra_selections.clear();
        self.document.view.set_cursor(point);
        self.ensure_cursor_visible = true;
        self.status = label.to_string();
    }

    fn goto_definition(&mut self, path: PathBuf, line: u32, utf16_col: u32) {
        self.goto_location(path, line, utf16_col, "已跳转到定义");
    }

    pub(super) fn goto_problem(&mut self, path: PathBuf, line: u32, utf16_col: u32) {
        self.goto_location(path, line, utf16_col, "已定位到问题");
    }

    fn request_signature_help_from_cursor(
        &mut self,
        trigger_character: Option<&str>,
        trigger_kind: u32,
        is_retrigger: bool,
    ) -> bool {
        if self.lsp_language_id.is_none() || !self.lsp.ready {
            self.status = "LSP 尚未就绪".into();
            return false;
        }
        let (line, character) = self.lsp_character();
        let path = self.document.path.clone();
        if self.lsp.request_signature_help_with_context(
            &path,
            line,
            character,
            trigger_character,
            trigger_kind,
            is_retrigger,
        ) {
            self.status = "正在请求参数提示…".into();
            true
        } else {
            self.status = "LSP 尚未就绪".into();
            false
        }
    }

    fn request_signature_help_now(&mut self) {
        if self.lsp_sync_due.take().is_some() {
            self.sync_lsp_document();
        }
        self.signature_help_due = None;
        self.signature_help_trigger = None;
        self.signature_help_trigger_kind = 1;
        self.signature_help_is_retrigger = false;
        let _ = self.request_signature_help_from_cursor(None, 1, false);
    }

    fn request_hover(&mut self) {
        let (line, character) = self.lsp_character();
        let path = self.document.path.clone();
        if !self.lsp.request_hover(&path, line, character) {
            self.status = "LSP 尚未就绪".into();
        }
    }

    fn request_definition(&mut self) {
        let (line, character) = self.lsp_character();
        let path = self.document.path.clone();
        if !self.lsp.request_definition(&path, line, character) {
            self.status = "LSP 尚未就绪".into();
        }
    }

    fn request_completion(&mut self) {
        self.lsp.hover = None;
        let (line, character) = self.lsp_character();
        let line_text = self.document.buffer.line_text(line as usize);
        let before_cursor: String = line_text
            .chars()
            .take(self.document.cursor.column as usize)
            .collect();
        let prefix_chars = before_cursor
            .chars()
            .rev()
            .take_while(|ch| ch.is_alphanumeric() || *ch == '_')
            .count();
        let path = self.document.path.clone();
        if !self
            .lsp
            .request_completion(&path, line, character, prefix_chars)
        {
            self.status = "LSP 尚未就绪".into();
        } else {
            self.status = "正在请求补全…".into();
        }
    }

    fn request_references(&mut self) {
        let (line, character) = self.lsp_character();
        let path = self.document.path.clone();
        if self.lsp.request_references(&path, line, character) {
            self.status = "正在查找引用…".into();
        } else {
            self.status = "LSP 尚未就绪".into();
        }
    }

    fn request_formatting(&mut self) {
        let path = self.document.path.clone();
        let tab_size = self.settings.editor.tab_size.unwrap_or(4);
        let insert_spaces = self.settings.editor.insert_spaces.unwrap_or(true);
        if self.lsp.request_formatting(&path, tab_size, insert_spaces) {
            self.status = "正在格式化文档…".into();
        } else if self.lsp.ready {
            self.status = "当前语言服务器不支持格式化".into();
        } else {
            self.status = "LSP 尚未就绪".into();
        }
    }

    fn request_range_formatting(&mut self) {
        let path = self.document.path.clone();
        let range = format_selection_range(
            &self.document.buffer,
            self.selection_offsets(),
            self.document.cursor,
        );
        let tab_size = self.settings.editor.tab_size.unwrap_or(4);
        let insert_spaces = self.settings.editor.insert_spaces.unwrap_or(true);
        if self.lsp.request_range_formatting(
            &path,
            range.start_line,
            range.start_character,
            range.end_line,
            range.end_character,
            tab_size,
            insert_spaces,
        ) {
            self.status = "正在格式化选区…".into();
        } else if self.lsp.ready {
            self.status = "当前语言服务器不支持选区格式化".into();
        } else {
            self.status = "LSP 尚未就绪".into();
        }
    }

    fn request_format_or_selection(&mut self) {
        if self.has_selection() && self.lsp.supports_range_formatting() {
            self.request_range_formatting();
        } else {
            self.request_formatting();
        }
    }

    fn request_code_actions(&mut self) {
        let cursor = self.document.buffer.point_to_char(self.document.cursor);
        let (start, end) = self.selection_offsets().unwrap_or((cursor, cursor));
        let start = self.lsp_point_for_offset(start);
        let end = self.lsp_point_for_offset(end);
        let path = self.document.path.clone();
        if self.lsp.request_code_actions(&path, start, end) {
            self.status = "正在请求代码动作…".into();
        } else {
            self.status = "LSP 尚未就绪".into();
        }
    }

    fn begin_rename(&mut self) {
        if !self.lsp.ready {
            self.status = "LSP 尚未就绪".into();
            return;
        }
        if self.lsp.supports_prepare_rename() {
            let (line, character) = self.lsp_character();
            let path = self.document.path.clone();
            if self.lsp.request_prepare_rename(&path, line, character) {
                self.status = "正在准备重命名…".into();
                return;
            }
        }
        self.begin_local_rename();
    }

    fn begin_local_rename(&mut self) {
        let offset = self.document.buffer.point_to_char(self.document.cursor);
        let range = word_range(self.document.buffer.rope(), offset);
        if range.is_empty() {
            self.status = "请把光标放在要重命名的符号上".into();
            return;
        }
        let start_point = self.document.buffer.char_to_point(range.start);
        let old_name = self.document.buffer.text_range(range);
        let line_text = self.document.buffer.line_text(start_point.line as usize);
        let utf16_column = utf16_column(&line_text, start_point.column as usize);
        self.rename_prompt = Some(RenamePrompt {
            path: self.document.path.clone(),
            line: start_point.line,
            utf16_column,
            new_name: old_name.clone(),
            old_name,
            focus: true,
        });
    }

    fn open_prepared_rename(
        &mut self,
        path: PathBuf,
        range: Option<LspPositionRange>,
        placeholder: Option<String>,
    ) {
        if !same_file_path(&path, &self.document.path) {
            self.status = "重命名目标已不在当前文档，已取消".into();
            return;
        }
        let Some(range) = range else {
            self.begin_local_rename();
            return;
        };
        let (start, end) = lsp_range_to_char_offsets(&self.document.buffer, range);
        let old_text = self.document.buffer.text_range(start..end);
        let old_name = placeholder
            .filter(|value| !value.is_empty())
            .unwrap_or(old_text);
        if old_name.is_empty() {
            self.status = "服务器返回了空的重命名范围".into();
            return;
        }
        self.rename_prompt = Some(RenamePrompt {
            path,
            line: range.start_line,
            utf16_column: range.start_character,
            new_name: old_name.clone(),
            old_name,
            focus: true,
        });
        self.status = "已通过 prepareRename 验证重命名范围".into();
    }

    pub(super) fn submit_rename(&mut self) {
        let Some(prompt) = self.rename_prompt.as_ref() else {
            return;
        };
        let new_name = prompt.new_name.trim().to_string();
        if new_name.is_empty() {
            self.status = "新名称不能为空".into();
            return;
        }
        if new_name == prompt.old_name {
            self.status = "名称没有变化".into();
            return;
        }
        let prompt = self.rename_prompt.take().expect("rename prompt checked");
        if self
            .lsp
            .request_rename(&prompt.path, prompt.line, prompt.utf16_column, &new_name)
        {
            self.status = format!("正在重命名为 {new_name}…");
        } else {
            self.status = "LSP 尚未就绪".into();
        }
    }

    fn open_references_palette(&mut self, locations: Vec<LspLocation>) {
        if locations.is_empty() {
            self.status = "没有找到引用".into();
            return;
        }
        self.find.close();
        self.palette_locations = locations;
        self.palette_query.clear();
        self.palette_selected = 0;
        self.palette_task_scope = None;
        self.palette_mode = PaletteMode::References;
        self.palette_open = true;
        self.status = format!("{} 处引用", self.palette_locations.len());
    }

    fn open_code_action_palette(&mut self, actions: Vec<CodeActionItem>) {
        if actions.is_empty() {
            self.status = "该位置没有代码动作".into();
            return;
        }
        self.find.close();
        self.palette_code_actions = actions;
        self.palette_query.clear();
        self.palette_selected = 0;
        self.palette_task_scope = None;
        self.palette_mode = PaletteMode::CodeActions;
        self.palette_open = true;
        self.status = format!("{} 个代码动作", self.palette_code_actions.len());
    }

    pub(super) fn reference_indices(&self) -> Vec<usize> {
        let query = self.palette_query.trim().to_lowercase();
        self.palette_locations
            .iter()
            .enumerate()
            .filter(|(_, location)| {
                query.is_empty()
                    || location
                        .path
                        .to_string_lossy()
                        .to_lowercase()
                        .contains(&query)
                    || format!(":{}:{}", location.line + 1, location.utf16_column + 1)
                        .contains(&query)
            })
            .map(|(index, _)| index)
            .collect()
    }

    pub(super) fn code_action_indices(&self) -> Vec<usize> {
        let query = self.palette_query.trim().to_lowercase();
        self.palette_code_actions
            .iter()
            .enumerate()
            .filter(|(_, action)| {
                query.is_empty()
                    || action.title.to_lowercase().contains(&query)
                    || action
                        .kind
                        .as_deref()
                        .is_some_and(|kind| kind.to_lowercase().contains(&query))
            })
            .map(|(index, _)| index)
            .collect()
    }

    fn trigger_code_action(&mut self, action: CodeActionItem) {
        let path = self.document.path.clone();
        if let Some(next) = self.lsp.execute_code_action(&action, &path) {
            self.handle_lsp_action(next);
        } else {
            self.status = self.lsp.status.clone();
        }
    }

    fn handle_lsp_action(&mut self, action: LspAction) {
        match action {
            LspAction::SyncActive => {
                self.sync_lsp_document();
                if self.palette_open && self.palette_mode == PaletteMode::WorkspaceSymbols {
                    self.workspace_symbols.retry_lsp_query();
                }
            }
            LspAction::GotoDefinition {
                path,
                line,
                utf16_column,
            } => self.goto_definition(path, line, utf16_column),
            LspAction::ShowReferences { locations } => self.open_references_palette(locations),
            LspAction::ApplyWorkspaceEdit { changes, label } => {
                let _ = self.apply_workspace_edit(changes, &label);
            }
            LspAction::FormattingForSave {
                path,
                changes,
                error,
            } => {
                if self.format_on_save_pending.as_deref() != Some(path.as_path()) {
                    return;
                }
                self.format_on_save_pending = None;
                let active = same_file_path(&self.document.path, &path);
                let mut apply_error = None;
                if active
                    && !changes.is_empty()
                    && !self.apply_workspace_edit(changes, "保存前格式化")
                {
                    apply_error = Some(self.status.clone());
                }
                if active {
                    self.save_to_disk();
                    if let Some(error) = error {
                        self.status = format!("保存前格式化失败，已直接保存: {error}");
                    } else if let Some(error) = apply_error {
                        self.status = format!("保存前格式化未应用，已直接保存: {error}");
                    }
                }
            }
            LspAction::PrepareRename {
                path,
                range,
                placeholder,
            } => self.open_prepared_rename(path, range, placeholder),
            LspAction::ShowCodeActions { actions } => self.open_code_action_palette(actions),
            LspAction::ShowWorkspaceSymbols {
                query,
                symbols,
                error,
            } => {
                let entries = symbols
                    .into_iter()
                    .enumerate()
                    .map(|(index, symbol)| WorkspaceSymbolEntry {
                        name: symbol.name,
                        kind: symbol.kind,
                        path: symbol.path,
                        offset: 0,
                        line: symbol.line,
                        utf16_column: Some(symbol.utf16_column),
                        needs_resolve: !symbol.resolved,
                        lsp_index: Some(index),
                    })
                    .collect();
                if self
                    .workspace_symbols
                    .apply_lsp_results(&query, entries, error.clone())
                    && self.palette_open
                    && self.palette_mode == PaletteMode::WorkspaceSymbols
                {
                    if let Some(error) = error {
                        self.status = format!("LSP 工作区符号查询失败: {error}");
                    } else if !self.workspace_symbols.lsp_entries.is_empty() {
                        self.status = format!(
                            "工作区符号：{} 个（含 LSP）",
                            self.workspace_symbols.entries.len()
                        );
                    }
                }
            }
            LspAction::WorkspaceSymbolResolved {
                query,
                index,
                result,
            } => match result {
                Ok(symbol) => {
                    let entry = WorkspaceSymbolEntry {
                        name: symbol.name,
                        kind: symbol.kind,
                        path: symbol.path,
                        offset: 0,
                        line: symbol.line,
                        utf16_column: Some(symbol.utf16_column),
                        needs_resolve: false,
                        lsp_index: Some(index),
                    };
                    let navigation_entry = entry.clone();
                    if self
                        .workspace_symbols
                        .apply_resolved_entry(&query, index, entry)
                        && self.palette_open
                        && self.palette_mode == PaletteMode::WorkspaceSymbols
                    {
                        self.palette_open = false;
                        self.navigate_resolved_workspace_symbol(navigation_entry);
                    }
                }
                Err(error) => {
                    if self
                        .workspace_symbols
                        .fail_resolve(&query, index, error.clone())
                        && self.palette_open
                        && self.palette_mode == PaletteMode::WorkspaceSymbols
                    {
                        self.status = format!("解析工作区符号失败: {error}");
                    }
                }
            },
        }
    }

    fn apply_workspace_edit(
        &mut self,
        changes: BTreeMap<PathBuf, Vec<LspTextEdit>>,
        label: &str,
    ) -> bool {
        if changes.is_empty() {
            self.status = "没有可应用的修改".into();
            return false;
        }
        self.snippet_session = None;
        let active_path = canonical_or_self(&self.document.path);
        let mut normalized: BTreeMap<PathBuf, Vec<LspTextEdit>> = BTreeMap::new();
        for (path, edits) in changes {
            normalized
                .entry(canonical_or_self(&path))
                .or_default()
                .extend(edits);
        }

        let dirty_other = self
            .tabs
            .dirty_paths(&self.document)
            .into_iter()
            .map(|path| canonical_or_self(&path))
            .any(|path| path != active_path);
        let touches_other = normalized.keys().any(|path| path != &active_path);
        if touches_other && dirty_other {
            self.status = "已取消工作区编辑：其他标签页存在未保存修改".into();
            return false;
        }

        // Prepare every disk edit before touching the active buffer, so a
        // parse/validation error cannot leave a half-applied rename.
        let mut disk_updates: Vec<(PathBuf, TextBuffer)> = Vec::new();
        for (path, edits) in &normalized {
            if path == &active_path {
                continue;
            }
            let mut buffer = match TextBuffer::load(path) {
                Ok(buffer) => buffer,
                Err(error) => {
                    self.status = format!("无法读取 {}: {error}", path.display());
                    return false;
                }
            };
            let transaction = match build_lsp_transaction(&buffer, edits) {
                Ok(transaction) => transaction,
                Err(error) => {
                    self.status = format!("无效工作区编辑: {error}");
                    return false;
                }
            };
            if transaction.is_empty() {
                continue;
            }
            buffer.apply(&transaction);
            disk_updates.push((path.clone(), buffer));
        }

        let active_transaction = match normalized.get(&active_path) {
            Some(edits) => match build_lsp_transaction(&self.document.buffer, edits) {
                Ok(transaction) => Some(transaction),
                Err(error) => {
                    self.status = format!("无效工作区编辑: {error}");
                    return false;
                }
            },
            None => None,
        };
        let changes_active = active_transaction
            .as_ref()
            .is_some_and(|transaction| !transaction.is_empty());
        if !changes_active && disk_updates.is_empty() {
            self.status = "文档已是最新状态".into();
            return false;
        }

        let mut changed_paths = Vec::new();
        for (path, buffer) in &disk_updates {
            if let Err(error) = buffer.save(path) {
                self.status = format!("写入 {} 失败: {error}", path.display());
                return false;
            }
            changed_paths.push(path.clone());
        }

        let mut applied_transaction = None;
        if changes_active {
            let transaction = active_transaction.expect("checked active transaction");
            self.document.buffer.apply(&transaction);
            self.document.history.push(transaction.clone(), Merge::None);
            applied_transaction = Some(transaction);
            self.document.dirty = true;
            let offset = self
                .document
                .buffer
                .point_to_char(self.document.cursor)
                .min(self.document.buffer.len_chars());
            let cursor = self.document.buffer.char_to_point(offset);
            self.document.cursor = cursor;
            self.document.anchor = cursor;
            self.document.extra_selections.clear();
        }
        if !changed_paths.is_empty() {
            self.reload_open_paths_all_groups(&changed_paths);
            self.sync_file_monitor_with_open_tabs();
        }
        match applied_transaction.as_ref() {
            Some(transaction) => self.refresh_view_with_transaction(transaction),
            None => self.refresh_view(),
        }
        let file_count = changed_paths.len() + usize::from(changes_active);
        self.status = format!("{label}（{file_count} 个文件）");
        true
    }

    fn selected_completion_commit_character(&self, text: &str) -> Option<char> {
        let mut chars = text.chars();
        let ch = chars.next()?;
        if chars.next().is_some() {
            return None;
        }
        let state = self.lsp.completions.as_ref()?;
        state
            .items
            .get(state.selected)?
            .commit_characters
            .contains(&ch)
            .then_some(ch)
    }

    fn enter_snippet_stop(&mut self, index: usize) {
        let Some(stop) = self
            .snippet_session
            .as_ref()
            .and_then(|session| session.stops.get(index))
            .cloned()
        else {
            return;
        };
        let max = self.document.buffer.len_chars();
        let start = stop.start.min(max);
        let end = stop.end.min(max).max(start);
        if stop.select_text && end > start {
            self.document.anchor = self.document.buffer.char_to_point(start);
            self.document.cursor = self.document.buffer.char_to_point(end);
        } else {
            let point = self.document.buffer.char_to_point(start);
            self.document.anchor = point;
            self.document.cursor = point;
        }
        self.document.extra_selections.clear();
        self.document.view.set_cursor(self.document.cursor);
        self.ensure_cursor_visible = true;
        if let Some(session) = self.snippet_session.as_mut() {
            session.current = index;
        }
    }

    fn advance_snippet(&mut self, forward: bool) -> bool {
        self.column_selection = None;
        self.column_drag_origin = None;
        let Some(session) = self.snippet_session.as_ref() else {
            return false;
        };
        let count = session.stops.len();
        if count == 0 {
            self.snippet_session = None;
            return true;
        }
        let current = session.current.min(count.saturating_sub(1));
        let next = if forward {
            (current + 1 < count).then_some(current + 1)
        } else {
            Some(current.saturating_sub(1))
        };
        if let Some(next) = next {
            self.enter_snippet_stop(next);
            self.status = format!("代码片段 Tab 位 {}/{}", next + 1, count);
        } else {
            self.snippet_session = None;
            if self.has_selection() {
                self.document.anchor = self.document.cursor;
                self.document.view.set_cursor(self.document.cursor);
            }
            self.status = "已完成代码片段导航".into();
        }
        true
    }

    pub(super) fn cancel_snippet_session(&mut self) {
        if self.snippet_session.take().is_some() {
            if self.has_selection() {
                self.document.anchor = self.document.cursor;
                self.document.view.set_cursor(self.document.cursor);
            }
            self.status = "已退出代码片段导航".into();
        }
    }

    /// Remap snippet stops across a user transaction. When the edit lands in
    /// the active placeholder, every mirror of that tabstop is updated in the
    /// same transaction so undo, LSP sync and incremental syntax stay atomic.
    fn update_snippet_session_after_transaction(
        &mut self,
        transaction: Transaction,
        multiple_cursors: bool,
    ) -> Transaction {
        if multiple_cursors {
            self.snippet_session = None;
            return transaction;
        }
        let document_path = self.document.path.clone();
        let Some(session) = self.snippet_session.as_ref() else {
            return transaction;
        };
        if session.path != document_path {
            self.snippet_session = None;
            return transaction;
        }
        let buffer_len = self.document.buffer.len_chars();
        let (active_index, active_old, active_range) = {
            let session = self
                .snippet_session
                .as_ref()
                .expect("snippet session checked above");
            let Some(stop) = session.stops.get(session.current) else {
                return transaction;
            };
            (
                session.current,
                (stop.start, stop.end),
                map_snippet_range(stop.start, stop.end, &transaction.edits, buffer_len),
            )
        };
        let desired = self
            .document
            .buffer
            .text_range(active_range.0..active_range.1);

        // Plan mirror replacements in post-edit coordinates. Mirrors and other
        // stops are external to the active edit, so an edit touching their
        // boundary shifts them rather than expanding them.
        let mut mirror_edits = Vec::new();
        let mut edited_post_ranges = Vec::new();
        {
            let session = self
                .snippet_session
                .as_ref()
                .expect("snippet session checked above");
            let Some(stop) = session.stops.get(active_index) else {
                return transaction;
            };
            for mirror in &stop.mirrors {
                let (start, end) = map_external_snippet_range(
                    mirror.start,
                    mirror.end,
                    &transaction.edits,
                    buffer_len,
                );
                let overlaps_primary = start < active_range.1 && active_range.0 < end;
                let zero_inside_primary =
                    start == end && start > active_range.0 && start < active_range.1;
                if overlaps_primary || zero_inside_primary {
                    continue;
                }
                let old_text = self.document.buffer.text_range(start..end);
                if old_text == desired {
                    continue;
                }
                mirror_edits.push(Edit::replace(start, end, old_text, desired.clone()));
                edited_post_ranges.push((start, end));
            }
        }

        let mirror_transaction = Transaction::from_edits(mirror_edits.clone());
        let mut combined = transaction.clone();
        if !mirror_edits.is_empty() {
            // Fold mirror edits back into pre-transaction coordinates so
            // history, incremental syntax and shared-document sync see one
            // atomic transaction.
            for edit in &mirror_edits {
                let start = translate_post_snippet_offset(edit.start, false, &transaction.edits);
                let end =
                    translate_post_snippet_offset(edit.end, true, &transaction.edits).max(start);
                combined.edits.push(Edit {
                    start,
                    end,
                    old_text: edit.old_text.clone(),
                    new_text: edit.new_text.clone(),
                });
            }
            combined.edits.sort_by_key(|edit| (edit.start, edit.end));
            if combined
                .edits
                .windows(2)
                .any(|pair| pair[0].end > pair[1].start)
            {
                return transaction;
            }
            self.document.buffer.apply(&mirror_transaction);
        }
        let final_len = self.document.buffer.len_chars();

        if let Some(session) = self.snippet_session.as_mut() {
            for (index, stop) in session.stops.iter_mut().enumerate() {
                let is_active = index == active_index;
                let contains_active = !is_active
                    && stop.start <= active_old.0
                    && stop.end >= active_old.1
                    && (stop.start < active_old.0 || stop.end > active_old.1);
                let (start, end) = if is_active || contains_active {
                    map_snippet_range(stop.start, stop.end, &transaction.edits, buffer_len)
                } else {
                    map_external_snippet_range(stop.start, stop.end, &transaction.edits, buffer_len)
                };
                let (start, end) =
                    map_external_snippet_range(start, end, &mirror_transaction.edits, final_len);
                stop.start = start;
                stop.end = end;
                for mirror in &mut stop.mirrors {
                    let (start, end) = map_external_snippet_range(
                        mirror.start,
                        mirror.end,
                        &transaction.edits,
                        buffer_len,
                    );
                    let edited = edited_post_ranges.contains(&(start, end));
                    let (start, end) = if edited {
                        map_snippet_range(start, end, &mirror_transaction.edits, final_len)
                    } else {
                        map_external_snippet_range(start, end, &mirror_transaction.edits, final_len)
                    };
                    mirror.start = start;
                    mirror.end = end;
                }
            }
        }
        combined
    }

    fn accept_completion(&mut self) {
        let Some(state) = self.lsp.completions.take() else {
            return;
        };
        self.lsp.clear_completions();
        let Some(item) = state.items.get(state.selected).cloned() else {
            return;
        };
        let cursor_offset = self.document.buffer.point_to_char(self.document.cursor);
        let (primary_start, primary_end) = match completion_primary_range(
            &self.document.buffer,
            cursor_offset,
            state.prefix_chars,
            &item,
        ) {
            Ok(range) => range,
            Err(error) => {
                self.status = format!("无法应用补全 {}: {error}", item.label);
                return;
            }
        };
        let expanded_snippet = if item.insert_text_format == 2 {
            let insertion_line = self.document.buffer.char_to_point(primary_start).line as usize;
            let line_text = self.document.buffer.line_text(insertion_line);
            let base_indent: String = line_text
                .chars()
                .take_while(|ch| matches!(ch, ' ' | '\t'))
                .collect();
            let context = SnippetContext::new(
                Some(&self.document.path),
                Some(&self.workspace_root),
                insertion_line as u32,
                self.lsp_language_id
                    .as_deref()
                    .or_else(|| language_for_path(&self.document.path)),
            );
            let expanded = expand_snippet(&item.insert_text, &context);
            Some(indent_multiline_snippet(&expanded, &base_indent))
        } else {
            None
        };
        let text = expanded_snippet
            .as_ref()
            .map(|expanded| expanded.text.clone())
            .unwrap_or_else(|| item.insert_text.clone());
        let (transaction, new_cursor) = match build_completion_transaction(
            &self.document.buffer,
            primary_start,
            primary_end,
            &text,
            &item.additional_edits,
        ) {
            Ok(result) => result,
            Err(error) => {
                self.status = format!("无法应用补全 {}: {error}", item.label);
                return;
            }
        };
        let insertion_start = new_cursor.saturating_sub(text.chars().count());
        self.document.buffer.apply(&transaction);
        self.document.history.push(transaction.clone(), Merge::None);
        self.document.dirty = true;
        self.snippet_session = None;
        let mapped_stops: Vec<SnippetStop> = expanded_snippet
            .as_ref()
            .filter(|expanded| expanded.has_navigation())
            .map(|expanded| {
                let max = self.document.buffer.len_chars();
                expanded
                    .stops
                    .iter()
                    .map(|stop| {
                        let start = insertion_start.saturating_add(stop.start).min(max);
                        let mirrors = stop
                            .mirrors
                            .iter()
                            .map(|mirror| {
                                let start = insertion_start.saturating_add(mirror.start).min(max);
                                SnippetMirror {
                                    start,
                                    end: insertion_start
                                        .saturating_add(mirror.end)
                                        .min(max)
                                        .max(start),
                                }
                            })
                            .collect();
                        SnippetStop {
                            index: stop.index,
                            start,
                            end: insertion_start.saturating_add(stop.end).min(max).max(start),
                            select_text: stop.select_text,
                            mirrors,
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.apply_multi_cursors(&[new_cursor]);
        let snippet_active = !mapped_stops.is_empty();
        if snippet_active {
            self.snippet_session = Some(SnippetSession {
                path: self.document.path.clone(),
                stops: mapped_stops,
                current: 0,
            });
            self.enter_snippet_stop(0);
        }
        self.status = if snippet_active {
            format!(
                "已补全 {}（代码片段：Tab/Shift+Tab 切换，Esc 退出）",
                item.label
            )
        } else if item.additional_edits.is_empty() {
            format!("已补全 {}", item.label)
        } else {
            format!(
                "已补全 {}（含 {} 个附加编辑）",
                item.label,
                item.additional_edits.len()
            )
        };
        self.refresh_view_with_transaction(&transaction);
        if self.lsp.ready {
            if let Some(command) = item.command.as_ref() {
                // Execute the completion command against the post-insertion
                // document version instead of waiting for the sync debounce.
                self.lsp_sync_due = None;
                self.sync_lsp_document();
                let path = self.document.path.clone();
                self.lsp
                    .execute_command(command, &path, command.title.clone());
            }
        }
    }

    fn poll_lsp(&mut self) {
        self.flush_lsp_sync_if_due();
        let (actions, status_changed) = self.lsp.poll();
        if status_changed {
            self.status = self.lsp.status.clone();
        }
        for action in actions {
            self.handle_lsp_action(action);
        }
        if let Some(path) = self.format_on_save_pending.clone() {
            if !self.lsp.ready {
                self.format_on_save_pending = None;
                if same_file_path(&self.document.path, &path) {
                    self.save_to_disk();
                    self.status = "保存前格式化服务不可用，已直接保存".into();
                }
            }
        }
        for manager in self.lsp_inactive.values_mut() {
            let _ = manager.poll();
        }
        self.request_visible_semantic_tokens();
        let lsp_outline_generation = self.lsp.document_symbols_generation();
        if lsp_outline_generation != self.lsp_outline_generation {
            self.refresh_outline_symbols();
            if self.palette_open && self.palette_mode == PaletteMode::Symbols {
                self.palette_symbols = self
                    .outline_symbols
                    .iter()
                    .flat_map(rc_syntax::DocumentSymbol::flatten)
                    .cloned()
                    .collect();
            }
        }
        let folding_generation = self.lsp.folding_ranges_generation();
        if folding_generation != self.lsp_folding_generation {
            self.lsp_folding_generation = folding_generation;
            if self.folding_enabled() {
                self.rebuild_folding_now();
            }
        }
    }

    fn request_visible_semantic_tokens(&mut self) {
        let path = self.document.path.clone();
        if !self.lsp.ready || !self.lsp.semantic_tokens_uses_ranges(&path) {
            return;
        }
        if let Some((start, end)) = semantic_token_viewport_range(
            &self.visible_lines,
            self.document.buffer.len_lines(),
            100,
        ) {
            let _ = self.lsp.request_semantic_tokens_range(&path, start, end);
        }
    }

    fn diagnostic_columns_for_line(&self, line: usize) -> Vec<(usize, usize, i64)> {
        let Some(diagnostics) = self.lsp.diagnostics.get(&self.document.path) else {
            return Vec::new();
        };
        let line_no = line as u32;
        let text = self.document.buffer.line_text(line);
        let line_len = text.chars().count();
        let mut ranges = Vec::new();
        for diagnostic in diagnostics {
            if diagnostic.end_line < line_no || diagnostic.start_line > line_no {
                continue;
            }
            let start = if diagnostic.start_line == line_no {
                (char_column_from_utf16(&text, diagnostic.start_character) as usize).min(line_len)
            } else {
                0
            };
            let end = if diagnostic.end_line == line_no {
                (char_column_from_utf16(&text, diagnostic.end_character) as usize).min(line_len)
            } else {
                line_len
            };
            if end > start {
                ranges.push((start, end, diagnostic.severity));
            }
        }
        ranges
    }

    /// 重置与文档相关的临时 UI 状态。
    fn reset_document_ui(&mut self) {
        self.pending_cursor = None;
        self.column_selection = None;
        self.column_drag_origin = None;
        self.selection_drag_origin = None;
        self.snippet_session = None;
        self.format_on_save_pending = None;
        self.lsp.cancel_formatting();
        self.conflict_compare = None;
        self.preedit.clear();
        self.last_cursor_rect = None;
        self.find.close();
        self.lsp_sync_due = None;
        self.signature_help_due = None;
        self.signature_help_trigger = None;
        self.signature_help_trigger_kind = 1;
        self.signature_help_is_retrigger = false;
        self.lsp.clear_completions();
        self.lsp.signature_help = None;
        self.outline_refresh_due = None;
        self.outline_worker = None;
        self.visible_lines = 0..0;
        self.outline_generation = self.outline_generation.wrapping_add(1);
        self.outline_collapsed.clear();
        self.refresh_outline_symbols();
        self.ensure_cursor_visible = false;
        self.git_inline_peek = None;
        self.inline_diff_layout = None;
        self.fold_display_layout = None;
        self.fold_display_key = None;
        self.fold_refresh_due = None;
        self.bracket_cache = BracketHighlightCache::default();
        self.pending_editor_scroll = None;
        self.minimap.invalidate();
        self.git_blame
            .set_document(&self.workspace_root, &self.document.path);
        self.quick_diff
            .set_document(&self.workspace_root, &self.document.path);
        self.rebuild_folding_now();
    }

    /// Create (when missing) and open the user-level settings or keybindings
    /// file. The path comes from the watched config layers, so saving the tab
    /// feeds directly into the automatic configuration hot reload.
    fn open_user_config_layer(&mut self, keybindings: bool) {
        let (path, default_contents, label) = if keybindings {
            (
                self.config_paths.keybindings.first().cloned(),
                "[]\n",
                "keybindings.json",
            )
        } else {
            (
                self.config_paths.settings.first().cloned(),
                "{}\n",
                "settings.json",
            )
        };
        let Some(path) = path else {
            self.status = "未配置用户级配置文件路径".into();
            return;
        };
        if !path.is_file() {
            let created = path
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| std::fs::write(&path, default_contents));
            if let Err(error) = created {
                self.status = format!("无法创建 {}: {error}", path.display());
                return;
            }
        }
        self.open_path(path);
        self.status = format!("已打开 {label}（保存后自动热重载）");
    }

    /// Open the interactive Settings window with a focused empty search box.
    fn open_settings_ui(&mut self) {
        self.settings_ui = Some(SettingsUiState {
            query: String::new(),
            focus_search: true,
            error: None,
        });
        self.palette_open = false;
        self.find.close();
        self.status = "已打开设置".into();
    }

    /// Write one flat VS Code-style setting into the user settings layer and
    /// apply it immediately. Invalid existing JSON is never overwritten.
    fn write_user_setting(&mut self, key: &str, value: serde_json::Value) -> Result<(), String> {
        let Some(path) = self.config_paths.settings.first().cloned() else {
            return Err("未配置用户级设置文件路径".into());
        };
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(format!("无法读取 {}: {error}", path.display())),
        };
        let mut root = crate::settings_ui::parse_editable_settings(&text)?;
        crate::settings_ui::set_setting_value(&mut root, key, value);
        let pretty = serde_json::to_string_pretty(&root).map_err(|error| error.to_string())?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        std::fs::write(&path, format!("{pretty}\n")).map_err(|error| error.to_string())?;
        self.config_monitor.acknowledge(&path, file_stamp(&path));
        let settings = Settings::load_strict(&self.config_paths.settings)?;
        self.apply_loaded_settings(settings);
        Ok(())
    }

    /// Hash of session-relevant layout state: focused side, split ratio and
    /// the tabs/active indices of both physical groups.
    fn layout_fingerprint(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.active_editor_group.hash(&mut hasher);
        ((self.editor_split_ratio * 1000.0).round() as i32).hash(&mut hasher);
        self.tabs.paths().hash(&mut hasher);
        self.tabs.active_index().hash(&mut hasher);
        match &self.inactive_tabs {
            Some(tabs) => {
                true.hash(&mut hasher);
                tabs.paths().hash(&mut hasher);
                tabs.active_index().hash(&mut hasher);
            }
            None => false.hash(&mut hasher),
        }
        hasher.finish()
    }

    /// Snapshot the open editors and split layout for persistence.
    pub(super) fn capture_workspace_layout(&self) -> crate::layout::WorkspaceLayout {
        use crate::layout::{GroupLayout, WorkspaceLayout};
        let active_group = GroupLayout {
            paths: self.tabs.paths(),
            active: self.tabs.active_index(),
        };
        let inactive_group = self
            .inactive_tabs
            .as_ref()
            .map(|tabs| GroupLayout {
                paths: tabs.paths(),
                active: tabs.active_index(),
            })
            .unwrap_or_default();
        let (left, right) = match self.active_editor_group {
            EditorGroupSide::Left => (active_group, inactive_group),
            EditorGroupSide::Right => (inactive_group, active_group),
        };
        WorkspaceLayout {
            split: self.has_split_editor(),
            split_ratio: self.editor_split_ratio.clamp(0.25, 0.75),
            active_group: match self.active_editor_group {
                EditorGroupSide::Left => "left".into(),
                EditorGroupSide::Right => "right".into(),
            },
            left,
            right,
        }
    }

    /// Persist the current layout when session persistence is enabled.
    pub(super) fn save_workspace_layout(&self) {
        let Some(state_path) = self.workspace_state_path.as_ref() else {
            return;
        };
        let layout = self.capture_workspace_layout();
        let _ = crate::layout::store_workspace_layout(state_path, &self.workspace_root, &layout);
    }

    /// Restore the saved tabs and split layout for this workspace. Missing
    /// files are skipped and the initially opened document is preserved when
    /// it is not part of the saved session. Returns true when a layout applied.
    pub(super) fn restore_workspace_layout(&mut self) -> bool {
        let Some(state_path) = self.workspace_state_path.clone() else {
            return false;
        };
        let Some(layout) = crate::layout::load_workspace_layout(&state_path, &self.workspace_root)
        else {
            return false;
        };
        fn existing_unique(paths: &[PathBuf]) -> Vec<PathBuf> {
            let mut unique = Vec::new();
            for path in paths {
                if !path.is_file() {
                    continue;
                }
                let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.clone());
                if !unique.contains(&canonical) {
                    unique.push(canonical);
                }
            }
            unique
        }
        let left_paths = existing_unique(&layout.left.paths);
        let right_paths = existing_unique(&layout.right.paths);
        let current_path = std::fs::canonicalize(&self.document.path)
            .unwrap_or_else(|_| self.document.path.clone());
        let active_right = layout.active_group.eq_ignore_ascii_case("right");

        if layout.split && !left_paths.is_empty() && !right_paths.is_empty() {
            let mut left = left_paths;
            let mut right = right_paths;
            let mut left_active = layout.left.active.min(left.len() - 1);
            let mut right_active = layout.right.active.min(right.len() - 1);
            let saved_contains_current =
                left.contains(&current_path) || right.contains(&current_path);
            if !saved_contains_current {
                if active_right {
                    right.push(current_path);
                    right_active = right.len() - 1;
                } else {
                    left.push(current_path);
                    left_active = left.len() - 1;
                }
            }
            let Some((left_tabs, left_document)) = TabManager::from_restored(&left, left_active)
            else {
                return false;
            };
            let Some((right_tabs, right_document)) =
                TabManager::from_restored(&right, right_active)
            else {
                return false;
            };
            if active_right {
                self.tabs = right_tabs;
                self.document = right_document;
                self.inactive_tabs = Some(left_tabs);
                self.inactive_document = Some(left_document);
                self.active_editor_group = EditorGroupSide::Right;
            } else {
                self.tabs = left_tabs;
                self.document = left_document;
                self.inactive_tabs = Some(right_tabs);
                self.inactive_document = Some(right_document);
                self.active_editor_group = EditorGroupSide::Left;
            }
            self.editor_split_ratio = layout.split_ratio.clamp(0.25, 0.75);
        } else {
            let mut merged = left_paths;
            for path in right_paths {
                if !merged.contains(&path) {
                    merged.push(path);
                }
            }
            if merged.is_empty() {
                return false;
            }
            let mut active = layout.left.active.min(merged.len() - 1);
            let saved_active_valid = layout.left.active < layout.left.paths.len();
            match merged.iter().position(|path| *path == current_path) {
                Some(index) => {
                    if !saved_active_valid {
                        active = index;
                    }
                }
                None => {
                    merged.push(current_path);
                    active = merged.len() - 1;
                }
            }
            let Some((tabs, document)) = TabManager::from_restored(&merged, active) else {
                return false;
            };
            self.tabs = tabs;
            self.document = document;
            self.inactive_tabs = None;
            self.inactive_document = None;
            self.active_editor_group = EditorGroupSide::Left;
            self.editor_split_ratio = layout.split_ratio.clamp(0.25, 0.75);
        }
        self.editor_scroll_offset = 0.0;
        self.inactive_scroll_offset = 0.0;
        self.pending_editor_scroll = None;
        self.pending_inactive_scroll = None;
        self.reset_document_ui();
        self.sync_lsp_document();
        self.sync_file_monitor_with_open_tabs();
        self.layout_fingerprint = Some(self.layout_fingerprint());
        self.layout_save_due = None;
        self.status = "已恢复上次会话布局".into();
        true
    }

    /// Enable user-level session persistence and restore this workspace.
    fn enable_workspace_state_persistence(&mut self) {
        let state_path =
            rc_workspace::settings::user_config_dir().join(crate::layout::WORKSPACE_STATE_FILE);
        self.enable_workspace_state_persistence_at(state_path);
    }

    /// Persistence entry point with an explicit state file (also used by tests).
    fn enable_workspace_state_persistence_at(&mut self, state_path: PathBuf) {
        self.workspace_state_path = Some(state_path);
        let restored = self.restore_workspace_layout();
        // A restored layout is already on disk; a fresh workspace keeps the
        // baseline unset so the first rendered frame schedules an initial save.
        self.layout_fingerprint = restored.then(|| self.layout_fingerprint());
    }

    /// Track layout changes and write the session file after a short debounce.
    /// Called once per rendered frame after tabs and the splitter have updated.
    pub(super) fn poll_layout_persistence(&mut self, ctx: &egui::Context) {
        if self.workspace_state_path.is_none() {
            return;
        }
        let fingerprint = self.layout_fingerprint();
        if self.layout_fingerprint != Some(fingerprint) {
            self.layout_fingerprint = Some(fingerprint);
            self.layout_save_due = Some(Instant::now() + Duration::from_millis(400));
        }
        if self
            .layout_save_due
            .is_some_and(|due| Instant::now() >= due)
        {
            self.layout_save_due = None;
            self.save_workspace_layout();
            self.layout_fingerprint = Some(self.layout_fingerprint());
        } else if self.layout_save_due.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    fn open_path(&mut self, path: PathBuf) {
        self.open_path_mode(path, false);
    }

    /// 以预览标签打开；若当前活动页是干净的预览标签，则原地替换。
    fn preview_path(&mut self, path: PathBuf) {
        self.open_path_mode(path, true);
    }

    fn open_path_mode(&mut self, path: PathBuf, preview: bool) {
        let absolute = if path.is_absolute() {
            path
        } else {
            std::env::current_dir().unwrap_or_default().join(path)
        };
        let absolute = std::fs::canonicalize(&absolute).unwrap_or(absolute);
        let selection_path = absolute.clone();
        let status = if preview {
            self.tabs.open_preview(absolute, &mut self.document)
        } else {
            self.tabs.open(absolute, &mut self.document)
        };
        self.explorer_selection.select_single(&selection_path);
        if self.explorer_auto_reveal_enabled() && selection_path.starts_with(&self.workspace_root) {
            let visible = self
                .explorer
                .entries()
                .iter()
                .any(|entry| entry.path == selection_path);
            if visible || self.explorer.reveal(&selection_path) {
                self.pending_explorer_reveal = Some(selection_path.clone());
            }
        }
        if let Some(status) = status {
            self.status = status;
        }
        self.reset_document_ui();
        self.sync_lsp_document();
        self.sync_file_monitor_with_open_tabs();
    }

    fn activate_tab(&mut self, index: usize) {
        self.tabs.activate(index, &mut self.document);
        self.reset_document_ui();
        self.sync_lsp_document();
    }

    pub(super) fn has_split_editor(&self) -> bool {
        self.inactive_document.is_some()
    }

    pub(super) fn split_editor(&mut self) {
        if self.inactive_document.is_some() {
            self.status = "编辑器已拆分（仅支持两个并排组）".into();
            return;
        }
        let duplicate = self.document.duplicate_for_split();
        let path = duplicate.path.clone();
        self.inactive_document = Some(duplicate);
        self.inactive_tabs = Some(TabManager::new(path));
        self.active_editor_group = EditorGroupSide::Left;
        self.editor_split_ratio = self.editor_split_ratio.clamp(0.25, 0.75);
        self.inactive_scroll_offset = self.editor_scroll_offset;
        self.pending_inactive_scroll = Some(self.editor_scroll_offset);
        self.sync_file_monitor_with_open_tabs();
        self.status = "已拆分编辑器（Ctrl+\\ 或命令面板可合并）".into();
    }

    pub(super) fn join_all_editor_groups(&mut self) {
        let Some(tabs) = self.inactive_tabs.take() else {
            self.status = "当前没有拆分编辑器".into();
            return;
        };
        let Some(document) = self.inactive_document.take() else {
            self.inactive_tabs = Some(tabs);
            self.status = "当前没有拆分编辑器".into();
            return;
        };
        self.tabs.absorb(tabs, document);
        self.active_editor_group = EditorGroupSide::Left;
        self.pending_editor_scroll = Some(self.editor_scroll_offset);
        self.pending_inactive_scroll = None;
        self.inactive_scroll_offset = 0.0;
        self.sync_file_monitor_with_open_tabs();
        self.status = "已合并所有编辑器组".into();
    }

    /// Focus a physical editor side without moving its document. The active
    /// state and inactive-group storage swap logical roles, while
    /// `active_editor_group` keeps each document on the same physical side.
    fn move_active_tab_to_other_group(&mut self) {
        if !self.has_split_editor() {
            self.status = "请先拆分编辑器，再将标签移动到另一组".into();
            return;
        }
        let source = self.active_editor_group;
        let target = source.other();
        let from = self.tabs.active_index();
        self.move_tab_between_groups(source, from, target, usize::MAX);
    }

    /// Move one tab between the two editor groups while preserving its
    /// DocumentState. When the source group becomes empty it is collapsed.
    pub(super) fn move_tab_between_groups(
        &mut self,
        source: EditorGroupSide,
        from: usize,
        target: EditorGroupSide,
        to: usize,
    ) -> bool {
        if !self.has_split_editor() || source == target {
            return false;
        }
        if self.active_editor_group != source {
            self.focus_editor_group(source, None, None);
        }
        let Some(mut target_tabs) = self.inactive_tabs.take() else {
            return false;
        };
        let Some(mut target_document) = self.inactive_document.take() else {
            self.inactive_tabs = Some(target_tabs);
            return false;
        };
        if self.tabs.len() <= 1 {
            self.tabs.absorb(target_tabs, target_document);
            self.active_editor_group = EditorGroupSide::Left;
            self.pending_editor_scroll = Some(self.editor_scroll_offset);
            self.pending_inactive_scroll = None;
            self.inactive_scroll_offset = 0.0;
            self.sync_file_monitor_with_open_tabs();
            self.status = "已移动标签并自动收起空编辑器组".into();
            return true;
        }
        let Some((path, state, preview)) = self.tabs.detach(from, &mut self.document) else {
            self.inactive_tabs = Some(target_tabs);
            self.inactive_document = Some(target_document);
            return false;
        };
        let display_name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        if let Some(existing) = target_tabs.index_of(&path) {
            // Same-path duplicates are kept in sync already; moving one into
            // a group that already shows it activates the existing tab rather
            // than creating two tabs for the same file.
            target_tabs.activate(existing, &mut target_document);
            drop(state);
        } else {
            target_tabs.insert_and_activate(to, path, state, preview, &mut target_document);
        }
        self.inactive_tabs = Some(target_tabs);
        self.inactive_document = Some(target_document);
        self.reset_document_ui();
        self.sync_lsp_document();
        self.focus_editor_group(target, None, Some(0.0));
        self.status = format!("已将 {display_name} 移动到另一编辑器组");
        true
    }

    pub(super) fn focus_editor_group(
        &mut self,
        side: EditorGroupSide,
        cursor: Option<Point>,
        scroll_offset: Option<f32>,
    ) {
        if self.inactive_document.is_none() || self.inactive_tabs.is_none() {
            self.active_editor_group = EditorGroupSide::Left;
            if let Some(point) = cursor {
                self.set_active_cursor(point);
            }
            return;
        }
        if side != self.active_editor_group {
            let previous_active_scroll = self.editor_scroll_offset;
            let mut other_document = self
                .inactive_document
                .take()
                .expect("checked split document");
            let mut other_tabs = self.inactive_tabs.take().expect("checked split tabs");
            std::mem::swap(&mut self.document, &mut other_document);
            std::mem::swap(&mut self.tabs, &mut other_tabs);
            self.inactive_document = Some(other_document);
            self.inactive_tabs = Some(other_tabs);
            self.active_editor_group = side;
            self.reset_document_ui();
            let desired_scroll = scroll_offset.unwrap_or(self.inactive_scroll_offset);
            self.pending_editor_scroll = Some(desired_scroll);
            self.pending_inactive_scroll = Some(previous_active_scroll);
            self.inactive_scroll_offset = previous_active_scroll;
            self.editor_scroll_offset = desired_scroll;
            self.sync_lsp_document();
            self.sync_file_monitor_with_open_tabs();
        }
        if let Some(point) = cursor {
            self.set_active_cursor(point);
        }
        self.status = match self.active_editor_group {
            EditorGroupSide::Left => "焦点：左侧编辑器组".into(),
            EditorGroupSide::Right => "焦点：右侧编辑器组".into(),
        };
    }

    fn set_active_cursor(&mut self, point: Point) {
        let last_line = self.document.buffer.len_lines().saturating_sub(1) as u32;
        let line = point.line.min(last_line);
        let column = point.column.min(
            self.document
                .buffer
                .line_text(line as usize)
                .chars()
                .count() as u32,
        );
        let point = Point::new(line, column);
        self.cancel_snippet_session();
        self.column_selection = None;
        self.column_drag_origin = None;
        self.document.cursor = point;
        self.document.anchor = point;
        self.document.extra_selections.clear();
        self.document.view.set_cursor(point);
        self.ensure_cursor_visible = false;
        self.terminal_keyboard_active = false;
    }

    pub(super) fn any_dirty_all_groups(&self) -> bool {
        self.tabs.any_dirty(&self.document)
            || self
                .inactive_tabs
                .as_ref()
                .zip(self.inactive_document.as_ref())
                .is_some_and(|(tabs, document)| tabs.any_dirty(document))
    }

    pub(super) fn dirty_paths_all_groups(&self) -> Vec<PathBuf> {
        let mut paths = self.tabs.dirty_paths(&self.document);
        if let Some((tabs, document)) = self
            .inactive_tabs
            .as_ref()
            .zip(self.inactive_document.as_ref())
        {
            paths.extend(tabs.dirty_paths(document));
        }
        paths.sort();
        paths.dedup();
        paths
    }

    fn close_tab(&mut self, index: usize) {
        if index >= self.tabs.len() {
            return;
        }
        let closing_last_in_split = self.tabs.len() == 1
            && self.inactive_tabs.is_some()
            && self.inactive_document.is_some();
        if self.tabs.len() <= 1 && !closing_last_in_split {
            self.status = "至少保留一个标签页".into();
            return;
        }
        if self.tabs.is_dirty(index, &self.document) {
            self.close_tab_prompt = Some(index);
            return;
        }
        self.close_tab_now(index, false);
    }

    fn close_tab_now(&mut self, index: usize, force: bool) {
        if index >= self.tabs.len() {
            return;
        }
        // Closing the last tab of one side of a split closes that editor
        // group and focuses the surviving group, matching VS Code.
        if self.tabs.len() == 1 && self.inactive_tabs.is_some() && self.inactive_document.is_some()
        {
            if self.tabs.is_dirty(index, &self.document) && !force {
                self.status = "标签页有未保存修改".into();
                return;
            }
            let closing_path = self.tabs.path(index).map(Path::to_path_buf);
            let Some(tabs) = self.inactive_tabs.take() else {
                return;
            };
            let Some(document) = self.inactive_document.take() else {
                self.inactive_tabs = Some(tabs);
                return;
            };
            self.tabs = tabs;
            self.document = document;
            self.active_editor_group = self.active_editor_group.other();
            if let Some(path) = closing_path {
                if !self.is_path_open_any_group(&path) {
                    self.file_monitor.unwatch(&path);
                }
            }
            self.editor_split_ratio = self.editor_split_ratio.clamp(0.25, 0.75);
            self.inactive_scroll_offset = 0.0;
            self.pending_editor_scroll = Some(0.0);
            self.pending_inactive_scroll = None;
            self.reset_document_ui();
            self.sync_lsp_document();
            self.sync_file_monitor_with_open_tabs();
            self.status = "已关闭最后一个标签并收起编辑器组".into();
            return;
        }
        let closing_path = self.tabs.path(index).map(Path::to_path_buf);
        let closed = if force {
            self.tabs.force_close(index, &mut self.document)
        } else {
            self.tabs.close(index, &mut self.document)
        };
        if closed {
            if let Some(path) = closing_path {
                if !self.is_path_open_any_group(&path) {
                    self.file_monitor.unwatch(&path);
                }
            }
            self.reset_document_ui();
            self.sync_lsp_document();
            self.status = "已关闭标签页".into();
        } else if self.tabs.is_dirty(index, &self.document) {
            self.status = "标签页有未保存修改".into();
        } else {
            self.status = "至少保留一个标签页".into();
        }
    }

    fn all_open_paths(&self) -> Vec<PathBuf> {
        let mut paths = self.tabs.paths();
        if let Some(tabs) = self.inactive_tabs.as_ref() {
            paths.extend(tabs.paths());
        }
        paths.sort();
        paths.dedup();
        paths
    }

    fn is_path_open_any_group(&self, path: &Path) -> bool {
        self.tabs.index_of(path).is_some()
            || self
                .inactive_tabs
                .as_ref()
                .is_some_and(|tabs| tabs.index_of(path).is_some())
    }

    fn reload_open_paths_all_groups(&mut self, paths: &[PathBuf]) -> bool {
        let active_reloaded = self.tabs.reload_paths(paths, &mut self.document);
        if let Some((tabs, document)) = self
            .inactive_tabs
            .as_mut()
            .zip(self.inactive_document.as_mut())
        {
            tabs.reload_paths(paths, document);
        }
        active_reloaded
    }

    fn sync_file_monitor_with_open_tabs(&self) {
        for (path, stamp) in self.tabs.open_stamps(&self.document) {
            self.file_monitor.watch(&path, stamp);
        }
        if let Some((tabs, document)) = self
            .inactive_tabs
            .as_ref()
            .zip(self.inactive_document.as_ref())
        {
            for (path, stamp) in tabs.open_stamps(document) {
                self.file_monitor.watch(&path, stamp);
            }
        }
    }

    pub(super) fn poll_external_changes(&mut self) {
        let changes = self.file_monitor.poll_changes();
        for change in changes {
            self.handle_external_change(change);
        }
    }

    fn handle_external_change(&mut self, change: ExternalFileChange) {
        if self.tabs.index_of(&change.path).is_none() {
            let in_inactive = self
                .inactive_tabs
                .as_ref()
                .is_some_and(|tabs| tabs.index_of(&change.path).is_some());
            if in_inactive {
                let side = self.active_editor_group.other();
                self.focus_editor_group(side, None, None);
            }
        }
        let Some(index) = self.tabs.index_of(&change.path) else {
            self.file_monitor.unwatch(&change.path);
            return;
        };
        if self.external_change_prompt.is_some() || self.external_compare.is_some() {
            let active_prompt_path = self
                .external_change_prompt
                .as_ref()
                .map(|prompt| &prompt.path)
                .or_else(|| self.external_compare.as_ref().map(|view| &view.prompt.path));
            if active_prompt_path.is_some_and(|path| path != &change.path) {
                self.deferred_external_changes.push(change);
            }
            return;
        }
        let dirty = self.tabs.is_dirty(index, &self.document);
        if change.stamp.is_some() && !dirty {
            let active_reloaded =
                self.reload_open_paths_all_groups(std::slice::from_ref(&change.path));
            self.file_monitor.acknowledge(&change.path, change.stamp);
            if active_reloaded {
                self.reset_document_ui();
                self.sync_lsp_document();
            }
            self.status = format!("已重新加载外部修改的文件 {}", change.path.display());
            return;
        }
        self.status = "检测到文件在磁盘上发生变化，等待处理".into();
        self.external_change_prompt = Some(ExternalChangePrompt {
            path: change.path,
            observed_stamp: change.stamp,
        });
    }

    fn flush_deferred_external_changes(&mut self) {
        let deferred = std::mem::take(&mut self.deferred_external_changes);
        for change in deferred {
            self.handle_external_change(change);
        }
    }

    /// Open the read-only side-by-side comparison for the pending external
    /// change. Removed/unreadable files keep the decision dialog intact.
    pub(super) fn open_external_compare(&mut self) -> bool {
        let Some(prompt) = self.external_change_prompt.take() else {
            return false;
        };
        let display = relative_display(&prompt.path, &self.workspace_root);
        if prompt.observed_stamp.is_none() {
            self.status = "文件已从磁盘删除，没有可比较的磁盘内容".into();
            self.external_change_prompt = Some(prompt);
            return false;
        }
        if self.document.path != prompt.path {
            if let Some(index) = self.tabs.index_of(&prompt.path) {
                self.activate_tab(index);
            }
        }
        match std::fs::read_to_string(&prompt.path) {
            Ok(disk) => {
                let editor = self.document.buffer.to_string();
                let rows = build_conflict_diff_rows(&editor, &disk);
                self.external_compare = Some(ExternalCompareView { prompt, rows });
                self.status = format!("正在比较 {display} 的编辑器内容与磁盘内容");
                true
            }
            Err(error) => {
                self.status = format!("无法读取磁盘内容进行比较: {error}");
                self.external_change_prompt = Some(prompt);
                false
            }
        }
    }

    /// Close the comparison and either resolve the underlying external-change
    /// prompt with the chosen action or restore the prompt for later decision.
    pub(super) fn resolve_external_compare(&mut self, decision: Option<ExternalChangeDecision>) {
        let Some(view) = self.external_compare.take() else {
            return;
        };
        self.external_change_prompt = Some(view.prompt);
        if let Some(decision) = decision {
            self.resolve_external_change_prompt(decision);
        } else {
            self.status = "已关闭差异比较，可继续选择如何处理外部更改".into();
        }
    }

    pub(super) fn resolve_external_change_prompt(&mut self, decision: ExternalChangeDecision) {
        let Some(prompt) = self.external_change_prompt.take() else {
            return;
        };
        let path = prompt.path.clone();
        let Some(index) = self.tabs.index_of(&path) else {
            self.file_monitor.unwatch(&path);
            self.flush_deferred_external_changes();
            return;
        };
        let display = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        match decision {
            ExternalChangeDecision::ReloadFromDisk if prompt.observed_stamp.is_none() => {
                self.tabs
                    .acknowledge_disk_stamp(&path, prompt.observed_stamp, &mut self.document);
                self.file_monitor.acknowledge(&path, prompt.observed_stamp);
                self.status = format!("文件已删除，保留编辑器中的 {display}");
            }
            ExternalChangeDecision::ReloadFromDisk => {
                let active_reloaded =
                    self.reload_open_paths_all_groups(std::slice::from_ref(&path));
                self.file_monitor.acknowledge(&path, prompt.observed_stamp);
                if active_reloaded {
                    self.reset_document_ui();
                    self.sync_lsp_document();
                }
                self.status = format!("已从磁盘重新加载 {display}");
            }
            ExternalChangeDecision::OverwriteDisk => {
                if index != self.tabs.active_index() {
                    self.activate_tab(index);
                }
                self.save();
                if self.document.dirty {
                    self.status = "覆盖磁盘失败，未保存的编辑器内容仍保留".into();
                    self.external_change_prompt = Some(prompt);
                } else {
                    self.status = format!("已用编辑器内容覆盖磁盘 {display}");
                }
            }
            ExternalChangeDecision::Dismiss => {
                self.tabs
                    .acknowledge_disk_stamp(&path, prompt.observed_stamp, &mut self.document);
                self.file_monitor.acknowledge(&path, prompt.observed_stamp);
                self.status = format!("已保留编辑器内容；保存时将覆盖磁盘上的 {display}");
            }
        }
        if self.external_change_prompt.is_none() {
            self.flush_deferred_external_changes();
        }
    }

    pub(super) fn resolve_close_tab_prompt(&mut self, decision: CloseTabDecision) {
        let Some(index) = self.close_tab_prompt.take() else {
            return;
        };
        match decision {
            CloseTabDecision::Cancel => {
                self.status = "已取消关闭标签页".into();
            }
            CloseTabDecision::Save => {
                if index != self.tabs.active_index() {
                    self.activate_tab(index);
                }
                self.save();
                if !self.document.dirty {
                    self.close_tab_now(index, false);
                }
            }
            CloseTabDecision::Discard => {
                self.close_tab_now(index, true);
            }
        }
    }

    /// 命令面板中可见的全部命令：内置命令在前，扩展贡献命令在后。
    fn command_palette_entries(&self) -> Vec<(String, String)> {
        let query = self.palette_query.trim().to_lowercase();
        let mut seen = HashSet::new();
        let mut entries = Vec::new();
        for (id, title) in filtered_commands(&self.palette_query) {
            seen.insert(id);
            entries.push((id.to_string(), title.to_string()));
        }
        for (id, title) in self.extensions.palette_commands() {
            if seen.contains(id.as_str()) {
                continue;
            }
            if command_matches(&query, &id, &title) {
                entries.push((id, title));
            }
        }
        entries
    }

    /// 执行扩展贡献的命令，把日志和返回值写入 Output 面板。
    fn execute_extension_command(&mut self, id: &str, args: serde_json::Value) {
        let _ = self.invoke_extension_command(id, args, true);
    }

    fn invoke_extension_command(
        &mut self,
        id: &str,
        args: serde_json::Value,
        reveal_output: bool,
    ) -> Result<serde_json::Value, String> {
        let Some(extension) = self.extensions.extension_for_command(id) else {
            let message = format!("未知命令: {id}");
            self.status = message.clone();
            return Err(message);
        };
        let extension_name = extension
            .manifest
            .display_name
            .clone()
            .unwrap_or_else(|| extension.manifest.name.clone());
        let channel = format!("扩展: {extension_name}");
        // 丢弃旧命令遗留的日志，避免串到本次输出。
        let _ = self.extensions.drain_logs();
        let started = Instant::now();
        let result = self.extensions.execute(id, args);
        let elapsed = started.elapsed();
        let logs = self.extensions.drain_logs();

        let mut entry = format!("> {id}\n");
        for log in logs {
            entry.push_str(&format!("[{}] {}\n", log.level_label(), log.message));
        }
        let (status, exit_code) = match &result {
            Ok(value) => {
                entry.push_str(&format!("result: {value}\n"));
                (format!("已完成 · {} ms", elapsed.as_millis()), 0)
            }
            Err(error) => {
                entry.push_str(&format!("error: {error}\n"));
                (format!("失败 · {} ms", elapsed.as_millis()), 1)
            }
        };
        entry.push('\n');

        let output = self
            .task_outputs
            .entry(channel.clone())
            .or_insert_with(|| TaskOutputState::new(channel.clone()));
        append_output_bounded(&mut output.text, &entry, OUTPUT_LIMIT_BYTES);
        output.running = false;
        output.status = status;
        output.exit_code = Some(exit_code);
        output.duration_ms = Some(elapsed.as_millis().min(u128::from(u64::MAX)) as u64);

        self.active_output_channel = Some(channel);
        if reveal_output || result.is_err() {
            self.bottom_panel = Some(BottomPanelTab::Output);
        }
        self.status = match &result {
            Ok(_) => format!("扩展命令完成: {id}"),
            Err(error) => format!("扩展命令失败: {error}"),
        };
        match result {
            Ok(value) => Ok(value),
            Err(error) => Err(error.to_string()),
        }
    }

    /// 打开当前光标行 Blame 对应的提交详情（后台加载，不阻塞 UI）。
    pub(super) fn open_blame_commit(&mut self) {
        if self.git_blame.is_uncommitted() {
            self.status = "当前行尚未提交".into();
            return;
        }
        let line = self.document.cursor.line + 1;
        let Some(info) = self.git_blame.line_info(line).cloned() else {
            self.status = "当前行没有可用的 Blame 提交信息".into();
            return;
        };
        if info.is_uncommitted() {
            self.status = "当前行尚未提交".into();
            return;
        }
        let Some(repo_root) = rc_git::discover_repo(&self.document.path)
            .or_else(|| rc_git::discover_repo(&self.workspace_root))
        else {
            self.status = "当前工作区不是 Git 仓库".into();
            return;
        };
        let target_hash = info.commit.clone();
        let short_hash = target_hash.chars().take(7).collect::<String>();
        let (sender, receiver) = std::sync::mpsc::channel();
        let worker_hash = target_hash.clone();
        let spawned = std::thread::Builder::new()
            .name("rc-git-commit".into())
            .spawn(move || {
                let result = rc_git::show_commit(&repo_root, &worker_hash)
                    .map_err(|error| error.to_string());
                let _ = sender.send((worker_hash, result));
            });
        if spawned.is_err() {
            self.status = "无法启动提交加载线程".into();
            return;
        }
        self.git_commit_request = Some(receiver);
        self.git_commit_view = Some(GitCommitViewState {
            target_hash,
            short_hash: short_hash.clone(),
            loading: true,
            details: None,
            error: None,
        });
        self.status = format!("正在加载提交 {short_hash}");
    }

    pub(super) fn close_git_commit_view(&mut self) {
        self.git_commit_request = None;
        if self.git_commit_view.take().is_some() {
            self.status = "已关闭提交视图".into();
        }
    }

    pub(super) fn git_commit_loading(&self) -> bool {
        self.git_commit_request.is_some()
    }

    pub(super) fn poll_git_commit(&mut self) {
        let Some(receiver) = self.git_commit_request.as_ref() else {
            return;
        };
        let outcome = match receiver.try_recv() {
            Ok(outcome) => outcome,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.git_commit_request = None;
                if let Some(view) = self.git_commit_view.as_mut() {
                    let error = "提交加载线程意外断开".to_string();
                    view.loading = false;
                    view.error = Some(error.clone());
                    self.status = format!("加载提交失败: {error}");
                }
                return;
            }
        };
        self.git_commit_request = None;
        let (hash, result) = outcome;
        let mut status_update = None;
        if let Some(view) = self.git_commit_view.as_mut() {
            if view.target_hash != hash {
                return;
            }
            view.loading = false;
            match result {
                Ok(details) => {
                    view.short_hash = details.short_hash.clone();
                    status_update = Some(format!("已打开提交 {}", details.short_hash));
                    view.details = Some(details);
                }
                Err(error) => {
                    status_update = Some(format!("加载提交失败: {error}"));
                    view.error = Some(error);
                }
            }
        }
        if let Some(status) = status_update {
            self.status = status;
        }
    }

    /// 执行一条内置或扩展命令。
    fn execute_command(&mut self, id: &str, ctx: &egui::Context) {
        match id {
            "workbench.action.save" | "workbench.action.files.save" => self.save(),
            "workbench.action.quickOpen" => self.open_palette(PaletteMode::Files),
            "workbench.action.showCommands" => self.open_palette(PaletteMode::Commands),
            "workbench.action.search" | "workbench.action.globalSearch" => {
                self.open_workspace_search(false)
            }
            "workbench.action.globalReplace" => self.open_workspace_search(true),
            "workbench.action.showExplorer" => self.show_explorer(),
            "workbench.files.action.showActiveFileInExplorer" => {
                self.reveal_active_file_in_explorer();
            }
            "workbench.action.importTheme" => {
                self.status = "将 .tmTheme 文件拖入窗口即可应用主题".into();
            }
            "workbench.action.gotoSymbol" => self.open_symbol_palette(),
            "workbench.action.showAllSymbols" => self.open_workspace_symbol_palette(),
            "workbench.action.gotoLine" => self.open_goto_line(),
            "workbench.action.showSourceControl" => {
                self.explorer_open = true;
                self.sidebar_view = SidebarView::SourceControl;
                self.git.refresh();
            }
            "git.checkoutBranch" => self.open_branch_palette(),
            "git.stash" => self.open_git_stash_prompt(),
            "git.stashList" => self.open_stash_palette(),
            "git.stashPop" => self.pop_latest_stash(),
            "git.fetch" => self.run_git_remote_action(rc_git::GitRemoteAction::Fetch),
            "git.pull" => self.run_git_remote_action(rc_git::GitRemoteAction::Pull),
            "git.push" => self.run_git_remote_action(rc_git::GitRemoteAction::Push),
            "git.sync" => self.run_git_remote_action(rc_git::GitRemoteAction::Sync),
            "git.refresh" => self.git.refresh(),
            "git.viewCommit" | "git.openCommit" => self.open_blame_commit(),
            "git.closeCommit" => self.close_git_commit_view(),
            "editor.action.dirtydiff.next" => self.show_quick_diff_change(true),
            "editor.action.dirtydiff.previous" => self.show_quick_diff_change(false),
            "workbench.action.editor.nextChange" => self.goto_quick_diff_change(true),
            "workbench.action.editor.previousChange" => self.goto_quick_diff_change(false),
            "git.blame.toggleEditorDecoration" => {
                let enabled = self.git_blame.toggle_editor_decoration();
                self.status = if enabled {
                    "已显示 Git Blame 编辑器装饰".into()
                } else {
                    "已隐藏 Git Blame 编辑器装饰".into()
                };
            }
            "git.blame.toggleStatusBarItem" => {
                let enabled = self.git_blame.toggle_status_bar_item();
                self.status = if enabled {
                    "已显示 Git Blame 状态栏项".into()
                } else {
                    "已隐藏 Git Blame 状态栏项".into()
                };
            }
            "merge-conflict.accept.current" | "git.acceptCurrentChange" => {
                self.resolve_git_conflict(ConflictChoice::Current);
            }
            "merge-conflict.accept.incoming" | "git.acceptIncomingChange" => {
                self.resolve_git_conflict(ConflictChoice::Incoming);
            }
            "merge-conflict.accept.both" | "git.acceptBothChanges" => {
                self.resolve_git_conflict(ConflictChoice::Both);
            }
            "merge-conflict.accept.selection" => {
                self.accept_conflict_selection();
            }
            "merge-conflict.accept.all-current" => {
                self.resolve_all_git_conflicts(ConflictChoice::Current);
            }
            "merge-conflict.accept.all-incoming" => {
                self.resolve_all_git_conflicts(ConflictChoice::Incoming);
            }
            "merge-conflict.accept.all-both" => {
                self.resolve_all_git_conflicts(ConflictChoice::Both);
            }
            "merge-conflict.next" | "git.nextConflict" => {
                self.goto_next_conflict();
            }
            "merge-conflict.previous" => {
                self.goto_previous_conflict();
            }
            "merge-conflict.compare" => {
                self.open_conflict_compare();
            }
            "merge-conflict.openMergeEditor" => {
                self.open_merge_editor();
            }
            "workbench.action.toggleSidebar" => self.explorer_open = !self.explorer_open,
            "rustcode.lsp.hover" => self.request_hover(),
            "rustcode.lsp.definition" => self.request_definition(),
            "rustcode.lsp.completion" => self.request_completion(),
            "editor.action.formatDocument" => self.request_formatting(),
            "editor.action.formatSelection" => self.request_range_formatting(),
            "editor.action.format" => self.request_format_or_selection(),
            "editor.action.goToReferences" => self.request_references(),
            "editor.action.triggerParameterHints" => self.request_signature_help_now(),
            "editor.action.rename" => self.begin_rename(),
            "editor.action.quickFix" => self.request_code_actions(),
            "workbench.action.tasks.runTask" => self.open_task_palette(None),
            "workbench.action.tasks.build" => self.run_build_task(),
            "workbench.action.tasks.terminate" => self.terminate_active_task(),
            "workbench.action.output.toggleOutput" => self.toggle_output_panel(),
            "workbench.action.problems.focus" => self.toggle_problems_panel(),
            "workbench.action.openSettings" => self.open_settings_ui(),
            "workbench.action.openSettingsJson" => self.open_user_config_layer(false),
            "workbench.action.openGlobalKeybindings" => self.open_user_config_layer(true),
            "rustcode.reloadConfig" => {
                self.apply_loaded_settings(Settings::load_for_workspace(&self.workspace_root));
                self.keymap = Keymap::load_for_workspace(&self.workspace_root);
                self.pending_chord.clear();
                self.debug.reload(Some(&self.document.path.clone()));
                let lsp_reload_error = self.reload_lsp_configuration().err();
                let (extensions, mut failures) = load_workspace_extensions(&self.workspace_root);
                self.extensions = extensions;
                let (registry, matcher_failures) =
                    load_workspace_problem_matchers(&self.extensions);
                self.problem_matcher_registry = registry;
                failures.extend(matcher_failures);
                self.extension_load_failures = failures;
                let _ = self.reload_workspace_tasks();
                self.explorer.refresh();
                self.workspace_files =
                    list_files(&self.workspace_root, &SearchOptions::default()).unwrap_or_default();
                let mut message = if self.extension_load_failures.is_empty() {
                    "已重新加载设置、快捷键、扩展与 LSP 配置".to_string()
                } else {
                    format!(
                        "已重新加载设置、快捷键、扩展与 LSP 配置（{} 个扩展或贡献项加载失败）",
                        self.extension_load_failures.len()
                    )
                };
                if let Some(error) = lsp_reload_error {
                    message.push_str(&format!("；LSP 配置错误（保留旧服务器）: {error}"));
                }
                self.status = message;
            }
            "workbench.action.terminal.toggle" => self.toggle_terminal(),
            "workbench.action.terminal.new" => self.new_terminal(),
            "workbench.action.terminal.focusFind" => self.open_terminal_search(),
            "workbench.action.terminal.copySelection" => {
                self.copy_terminal_selection(ctx);
            }
            "workbench.action.debug.start" | "workbench.action.debug.continue" => {
                self.continue_or_start_debug()
            }
            "workbench.action.debug.pause" => self.pause_debug(),
            "workbench.action.debug.stop" => self.stop_debug(),
            "workbench.action.debug.restart" => self.restart_debug(),
            "workbench.action.debug.editBreakpoint" => self.edit_debug_breakpoint_at_cursor(),
            "workbench.action.debug.stepOver" => self.step_over_debug(),
            "workbench.action.debug.stepInto" => self.step_into_debug(),
            "workbench.action.debug.stepOut" => self.step_out_debug(),
            "workbench.action.debug.toggleBreakpoint" => self.toggle_debug_breakpoint_at_cursor(),
            "workbench.action.debug.configure" => self.open_debug_configuration(),
            "workbench.action.debug.showConsole" => self.show_debug_console(),
            "workbench.action.debug.showRunAndDebug" => {
                self.explorer_open = true;
                self.sidebar_view = SidebarView::Debug;
                let active = self.document.path.clone();
                self.debug.reload(Some(&active));
            }
            "edit.addSelectionToNextFindMatch" => self.add_selection_to_next_match(),
            "workbench.action.toggleExplorer" => self.explorer_open = !self.explorer_open,
            "workbench.action.splitEditor" => self.split_editor(),
            "workbench.action.joinAllGroups" => self.join_all_editor_groups(),
            "workbench.action.moveEditorToNextGroup" => self.move_active_tab_to_other_group(),
            "workbench.action.focusFirstEditorGroup" => {
                self.focus_editor_group(EditorGroupSide::Left, None, None)
            }
            "workbench.action.focusSecondEditorGroup" => {
                self.focus_editor_group(EditorGroupSide::Right, None, None)
            }
            "workbench.action.closeTab" => {
                let index = self.tabs.active_index();
                self.close_tab(index);
            }
            "workbench.action.nextTab" => self.tabs.next(&mut self.document),
            "workbench.action.previousTab" => self.tabs.previous(&mut self.document),
            "edit.undo" => self.undo_once(),
            "edit.redo" => self.redo_once(),
            "edit.selectAll" => self.select_all(),
            "workbench.action.find" => self.open_find(false),
            "workbench.action.replace" => self.open_find(true),
            "editor.fold" => self.run_fold_action(FoldAction::Fold),
            "editor.foldRecursively" => self.run_fold_action(FoldAction::FoldRecursively),
            "editor.unfold" => self.run_fold_action(FoldAction::Unfold),
            "editor.unfoldRecursively" => self.run_fold_action(FoldAction::UnfoldRecursively),
            "editor.toggleFold" => self.run_fold_action(FoldAction::Toggle),
            "editor.foldAll" => self.run_fold_action(FoldAction::FoldAll),
            "editor.unfoldAll" => self.run_fold_action(FoldAction::UnfoldAll),
            "editor.action.jumpToBracket" => self.jump_to_bracket(),
            "editor.action.selectToBracket" => self.select_to_bracket(),
            "editor.action.removeBrackets" => self.remove_brackets(),
            "editor.action.indentLines" => {
                self.indent_selection_lines(false);
            }
            "editor.action.outdentLines" => {
                self.indent_selection_lines(true);
            }
            "editor.action.moveLinesUpAction" => self.move_or_copy_lines(-1, false),
            "editor.action.moveLinesDownAction" => self.move_or_copy_lines(1, false),
            "editor.action.copyLinesUpAction" => self.move_or_copy_lines(-1, true),
            "editor.action.copyLinesDownAction" => self.move_or_copy_lines(1, true),
            "edit.toggleComment" => {
                self.snippet_session = None;
                let (start, end) = self.selection_offsets().unwrap_or_else(|| {
                    let line = self.document.cursor.line as usize;
                    (
                        self.document.buffer.line_to_char(line),
                        self.document.buffer.line_to_char(line + 1),
                    )
                });
                let Some(prefix) = comment_prefix_for_path(&self.document.path) else {
                    self.status = "当前语言没有行注释语法".into();
                    return;
                };
                let tx = self
                    .document
                    .buffer
                    .toggle_line_comments(start..end, prefix);
                self.document.history.push(tx.clone(), Merge::None);
                self.document.dirty = true;
                self.status = "切换行注释".into();
                self.refresh_view_with_transaction(&tx);
            }
            "view.toggleLineNumbers" => self.show_line_numbers = !self.show_line_numbers,
            "cursorColumnSelectUp" => self.run_column_selection_command(-1, 0),
            "cursorColumnSelectDown" => self.run_column_selection_command(1, 0),
            "cursorColumnSelectLeft" => self.run_column_selection_command(0, -1),
            "cursorColumnSelectRight" => self.run_column_selection_command(0, 1),
            "cursorColumnSelectPageUp" => self.run_column_selection_command(-20, 0),
            "cursorColumnSelectPageDown" => self.run_column_selection_command(20, 0),
            "editor.action.toggleColumnSelection" => {
                let enabled = !self.column_selection_mode_enabled();
                match self
                    .write_user_setting("editor.columnSelection", serde_json::Value::Bool(enabled))
                {
                    Ok(()) => {
                        self.status = if enabled {
                            "已启用列选择模式".into()
                        } else {
                            "已停用列选择模式".into()
                        };
                    }
                    Err(error) => self.status = format!("切换列选择模式失败: {error}"),
                }
            }
            "editor.action.insertCursorAbove" => self.add_cursor_vertical(-1),
            "editor.action.insertCursorBelow" => self.add_cursor_vertical(1),
            "cursorWordLeft" => self.move_by_word(true, false),
            "cursorWordLeftSelect" => self.move_by_word(true, true),
            "cursorWordRight" => self.move_by_word(false, false),
            "cursorWordRightSelect" => self.move_by_word(false, true),
            "deleteWordLeft" => self.delete_word(true),
            "deleteWordRight" => self.delete_word(false),
            "editor.action.toggleMinimap" => {
                let enabled = !MinimapConfig::from_settings(&self.settings).enabled;
                self.settings.editor.minimap_enabled = Some(enabled);
                if let Some(extra) = self.settings.extra.as_object_mut() {
                    extra.insert(
                        "editor.minimap.enabled".into(),
                        serde_json::Value::Bool(enabled),
                    );
                }
                self.minimap.last_rect = None;
                self.status = if enabled {
                    "已显示缩略图".into()
                } else {
                    "已隐藏缩略图".into()
                };
            }
            "workbench.action.quit" => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            other if self.extensions.registry().contains(other) => {
                self.execute_extension_command(other, serde_json::Value::Null)
            }
            other => self.status = format!("未知命令: {other}"),
        }
    }

    /// 处理键盘与输入法事件。
    fn handle_input(&mut self, ctx: &egui::Context) {
        let events = ctx.input(|i| i.events.clone());
        if ctx.input(|input| input.pointer.any_click()) {
            self.pending_chord.clear();
        }

        // 命令面板打开时只处理面板导航，避免按键同时写入缓冲区。
        if self.palette_open {
            for event in &events {
                if let egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } = event
                {
                    if self.palette_mode == PaletteMode::Stashes {
                        if *key == egui::Key::Delete {
                            self.drop_selected_stash();
                            continue;
                        }
                        if *key == egui::Key::Enter && (modifiers.ctrl || modifiers.command) {
                            self.apply_selected_stash(false);
                            continue;
                        }
                    }
                    if modifiers.ctrl || modifiers.command {
                        if *key == egui::Key::P {
                            let mode = if modifiers.shift {
                                PaletteMode::Commands
                            } else {
                                PaletteMode::Files
                            };
                            self.open_palette(mode);
                        }
                        continue;
                    }
                    match key {
                        egui::Key::Escape => {
                            if self.palette_mode == PaletteMode::WorkspaceSymbols {
                                self.workspace_symbols.cancel();
                                self.lsp.cancel_workspace_symbols();
                            }
                            self.palette_open = false;
                        }
                        egui::Key::ArrowDown => {
                            self.palette_selected = self.palette_selected.saturating_add(1);
                        }
                        egui::Key::ArrowUp => {
                            self.palette_selected = self.palette_selected.saturating_sub(1);
                        }
                        egui::Key::Enter => match self.palette_mode {
                            PaletteMode::Commands => {
                                let commands = self.command_palette_entries();
                                if let Some((id, _)) = commands.get(self.palette_selected) {
                                    let id = id.clone();
                                    self.palette_open = false;
                                    self.execute_command(&id, ctx);
                                }
                            }
                            PaletteMode::Files => {
                                if let Some(path) = self
                                    .palette_file_candidates()
                                    .get(self.palette_selected)
                                    .cloned()
                                {
                                    self.palette_open = false;
                                    self.open_path(path);
                                }
                            }
                            PaletteMode::Symbols => {
                                let indices = filtered_symbol_indices(
                                    &self.palette_query,
                                    &self.palette_symbols,
                                );
                                if let Some(&index) = indices.get(self.palette_selected) {
                                    let offset = self.palette_symbols[index].selection_range.start;
                                    self.palette_open = false;
                                    self.select_match(offset..offset);
                                    self.status =
                                        format!("已转到 {}", self.palette_symbols[index].name);
                                }
                            }
                            PaletteMode::Tasks => {
                                let indices = self.task_indices();
                                if let Some(&index) = indices.get(self.palette_selected) {
                                    let task = self.workspace_tasks[index].clone();
                                    self.palette_open = false;
                                    self.run_task(task);
                                }
                            }
                            PaletteMode::References => {
                                let indices = self.reference_indices();
                                if let Some(&index) = indices.get(self.palette_selected) {
                                    let location = self.palette_locations[index].clone();
                                    self.palette_open = false;
                                    self.goto_location(
                                        location.path,
                                        location.line,
                                        location.utf16_column,
                                        "已转到引用",
                                    );
                                }
                            }
                            PaletteMode::CodeActions => {
                                let indices = self.code_action_indices();
                                if let Some(&index) = indices.get(self.palette_selected) {
                                    let action = self.palette_code_actions[index].clone();
                                    self.palette_open = false;
                                    self.trigger_code_action(action);
                                }
                            }
                            PaletteMode::WorkspaceSymbols => {
                                let indices = self.workspace_symbol_indices();
                                if let Some(&index) = indices.get(self.palette_selected) {
                                    self.activate_workspace_symbol(index);
                                }
                            }
                            PaletteMode::GoToLine => self.submit_goto_line(),
                            PaletteMode::Branches => {
                                let indices = self.branch_indices();
                                if let Some(&index) = indices.get(self.palette_selected) {
                                    self.activate_branch(index);
                                }
                            }
                            PaletteMode::Stashes => self.apply_selected_stash(true),
                        },
                        _ => {}
                    }
                }
            }
            return;
        }

        // 查找面板打开时保留全局快捷键，其他字符交给面板的 TextEdit。
        if self.find.visible {
            for event in &events {
                if let egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } = event
                {
                    match key {
                        egui::Key::F if modifiers.ctrl || modifiers.command => {
                            self.open_find(false)
                        }
                        egui::Key::H if modifiers.ctrl || modifiers.command => self.open_find(true),
                        egui::Key::Escape => self.find.close(),
                        egui::Key::F3 if modifiers.shift => self.find_previous(),
                        egui::Key::F3 => self.find_next(),
                        egui::Key::Enter if modifiers.ctrl => self.replace_all(),
                        egui::Key::Enter if modifiers.shift => self.find_previous(),
                        egui::Key::Enter => self.find_next(),
                        _ => {}
                    }
                }
            }
            return;
        }

        // F5/F9/F10/F11 等调试快捷键在侧栏、监视输入框和调试控制台中同样有效。
        for event in &events {
            if let egui::Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } = event
            {
                if let Some(command) = self.keybinding_command(*key, modifiers) {
                    if command.starts_with("workbench.action.debug.") {
                        self.execute_command(&command, ctx);
                        return;
                    }
                }
            }
        }

        // 终端聚焦时把文本、粘贴和按键序列直接写入 PTY，保留全局面板/快速打开快捷键。
        if self.bottom_panel == Some(BottomPanelTab::Terminal)
            && self.terminal_keyboard_active
            && ctx.memory(|m| m.has_focus(terminal_id()))
        {
            self.handle_terminal_input(&events, ctx);
            return;
        }

        // 资源管理器获得逻辑键盘焦点时优先处理树导航、全选与文件操作，
        // 同时让未消费的全局组合键继续走原有快捷键管线。
        if self.explorer_keyboard_active
            && self.explorer_open
            && self.sidebar_view == SidebarView::Explorer
            && self.handle_explorer_keyboard(&events, ctx)
        {
            return;
        }

        // 侧边栏输入框等非编辑器控件持有焦点时，不把按键写进文本缓冲。
        if !ctx.memory(|m| m.has_focus(editor_id())) {
            return;
        }

        // 补全弹窗：方向键选择，Enter/Tab 接受，其他按键关闭后继续输入。
        if self.lsp.completions.is_some() {
            let mut handled = false;
            let mut received_edit_event = false;
            for event in &events {
                match event {
                    egui::Event::Key {
                        key, pressed: true, ..
                    } => {
                        received_edit_event = true;
                        match key {
                            egui::Key::ArrowDown => {
                                if let Some(state) = self.lsp.completions.as_mut() {
                                    state.selected = (state.selected + 1)
                                        .min(state.items.len().saturating_sub(1));
                                }
                                handled = true;
                            }
                            egui::Key::ArrowUp => {
                                if let Some(state) = self.lsp.completions.as_mut() {
                                    state.selected = state.selected.saturating_sub(1);
                                }
                                handled = true;
                            }
                            egui::Key::Enter | egui::Key::Tab => {
                                self.accept_completion();
                                handled = true;
                            }
                            egui::Key::Escape => {
                                self.lsp.clear_completions();
                                handled = true;
                            }
                            _ => {}
                        }
                    }
                    egui::Event::Text(text) => {
                        if let Some(ch) = self.selected_completion_commit_character(text) {
                            let label = self
                                .lsp
                                .completions
                                .as_ref()
                                .and_then(|state| state.items.get(state.selected))
                                .map(|item| item.label.clone())
                                .unwrap_or_default();
                            self.accept_completion();
                            self.type_char(ch);
                            self.status = format!("已补全 {label} 并输入 {ch}");
                            handled = true;
                            break;
                        }
                        received_edit_event = true;
                    }
                    egui::Event::Copy => {
                        self.copy_selection(ctx, false);
                        handled = true;
                    }
                    egui::Event::Cut => {
                        self.copy_selection(ctx, true);
                        handled = true;
                    }
                    egui::Event::Paste(_) | egui::Event::Ime(_) => {
                        received_edit_event = true;
                    }
                    _ => {}
                }
            }
            if handled {
                return;
            }
            // Empty frames and pointer-only events (including clicks on the popup,
            // which render after input handling) must not dismiss completions.
            if !received_edit_event {
                return;
            }
            self.lsp.clear_completions();
        }

        if self.lsp.signature_help.is_some()
            && events.iter().any(|event| {
                matches!(
                    event,
                    egui::Event::Key {
                        key: egui::Key::Escape,
                        pressed: true,
                        ..
                    }
                )
            })
        {
            self.lsp.signature_help = None;
            return;
        }

        if self
            .lsp
            .signature_help
            .as_ref()
            .is_some_and(|state| state.signatures.len() > 1)
        {
            let mut delta = 0isize;
            let mut saw_cycle_key = false;
            for event in &events {
                if let egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } = event
                {
                    if !modifiers.ctrl
                        && !modifiers.command
                        && !modifiers.shift
                        && matches!(key, egui::Key::ArrowUp | egui::Key::ArrowDown)
                    {
                        saw_cycle_key = true;
                        delta += if *key == egui::Key::ArrowDown { 1 } else { -1 };
                    }
                }
            }
            if saw_cycle_key {
                if delta != 0 {
                    self.cycle_signature_help(delta);
                }
                return;
            }
        }

        for event in events {
            match event {
                egui::Event::Copy => self.copy_selection(ctx, false),
                egui::Event::Cut => self.copy_selection(ctx, true),
                egui::Event::Paste(text) => self.paste_text(&text),
                egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } => {
                    let shift = modifiers.shift;
                    let command_chord = modifiers.ctrl
                        || modifiers.command
                        || modifiers.alt
                        || (key as u32) >= (egui::Key::F1 as u32);

                    if command_chord || !self.pending_chord.is_empty() {
                        let had_pending = !self.pending_chord.is_empty();
                        match self.resolve_keybinding_input(key, &modifiers) {
                            KeybindingOutcome::Command(command) => {
                                self.execute_command(&command, ctx);
                                continue;
                            }
                            KeybindingOutcome::Pending => continue,
                            KeybindingOutcome::NoMatch => {
                                // A pending prefix falls back to the key's own
                                // single-chord binding when it does not continue.
                                if had_pending {
                                    if let Some(command) = self.keybinding_command(key, &modifiers)
                                    {
                                        self.execute_command(&command, ctx);
                                        continue;
                                    }
                                }
                            }
                        }
                    }

                    if modifiers.ctrl || modifiers.command {
                        match key {
                            egui::Key::S => self.save(),
                            egui::Key::W => {
                                let index = self.tabs.active_index();
                                self.close_tab(index);
                            }
                            egui::Key::Tab => self.tabs.next(&mut self.document),
                            egui::Key::PageDown => self.tabs.next(&mut self.document),
                            egui::Key::PageUp => self.tabs.previous(&mut self.document),
                            egui::Key::Z => self.undo_once(),
                            egui::Key::Y => self.redo_once(),
                            egui::Key::A => self.select_all(),
                            egui::Key::Space => self.request_completion(),
                            egui::Key::F => self.open_find(false),
                            egui::Key::H => self.open_find(true),
                            egui::Key::P if modifiers.shift => {
                                self.open_palette(PaletteMode::Commands)
                            }
                            egui::Key::P => self.open_palette(PaletteMode::Files),
                            egui::Key::B => self.explorer_open = !self.explorer_open,
                            egui::Key::Backslash => self.split_editor(),
                            egui::Key::Num1 => {
                                self.focus_editor_group(EditorGroupSide::Left, None, None)
                            }
                            egui::Key::Num2 => {
                                self.focus_editor_group(EditorGroupSide::Right, None, None)
                            }
                            egui::Key::Q => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                            egui::Key::ArrowLeft => self.move_by_word(true, modifiers.shift),
                            egui::Key::ArrowRight => self.move_by_word(false, modifiers.shift),
                            egui::Key::Backspace => self.delete_word(true),
                            egui::Key::Delete => self.delete_word(false),
                            _ => {}
                        }
                        continue;
                    }

                    match key {
                        egui::Key::Escape => self.escape_editor(),
                        egui::Key::F1 => self.request_hover(),
                        egui::Key::F12 => self.request_definition(),
                        egui::Key::F3 if shift => self.find_previous(),
                        egui::Key::F3 => self.find_next(),
                        egui::Key::ArrowUp if shift && self.column_selection_mode_enabled() => {
                            self.run_column_selection_command(-1, 0)
                        }
                        egui::Key::ArrowDown if shift && self.column_selection_mode_enabled() => {
                            self.run_column_selection_command(1, 0)
                        }
                        egui::Key::ArrowLeft if shift && self.column_selection_mode_enabled() => {
                            self.run_column_selection_command(0, -1)
                        }
                        egui::Key::ArrowRight if shift && self.column_selection_mode_enabled() => {
                            self.run_column_selection_command(0, 1)
                        }
                        egui::Key::PageUp if shift && self.column_selection_mode_enabled() => {
                            self.run_column_selection_command(-20, 0)
                        }
                        egui::Key::PageDown if shift && self.column_selection_mode_enabled() => {
                            self.run_column_selection_command(20, 0)
                        }
                        egui::Key::ArrowUp => self.move_cursor(0, -1, shift),
                        egui::Key::ArrowDown => self.move_cursor(0, 1, shift),
                        egui::Key::ArrowLeft => self.move_cursor(-1, 0, shift),
                        egui::Key::ArrowRight => self.move_cursor(1, 0, shift),
                        egui::Key::PageUp => self.move_cursor(0, -20, shift),
                        egui::Key::PageDown => self.move_cursor(0, 20, shift),
                        egui::Key::Home => self.move_to_line_edge(false, shift),
                        egui::Key::End => self.move_to_line_edge(true, shift),
                        egui::Key::Backspace => self.backspace(),
                        egui::Key::Delete => self.delete_forward(),
                        egui::Key::Enter => {
                            let tab_stop = self.tab_stop();
                            let indent = self
                                .document
                                .buffer
                                .indent_for_newline(self.document.cursor.line as usize, &tab_stop);
                            let text = format!("{}{}", self.document.buffer.newline(), indent);
                            self.insert_text(&text);
                        }
                        egui::Key::Tab => {
                            if self.snippet_session.is_some() {
                                self.advance_snippet(!shift);
                            } else if shift {
                                self.indent_selection_lines(true);
                            } else if self.selection_wants_line_indent() {
                                self.indent_selection_lines(false);
                            } else {
                                let tab_stop = self.tab_stop();
                                self.insert_text(&tab_stop);
                            }
                        }
                        egui::Key::Space => self.insert_text(" "),
                        _ => {
                            if let Some(ch) = key_to_char(key, shift) {
                                self.type_char(ch);
                            }
                        }
                    }
                }
                egui::Event::Ime(ime) => self.handle_ime(ime),
                _ => {}
            }
        }
    }

    /// Save the active file, optionally running LSP formatting first.
    fn save(&mut self) {
        if let Some(error) = &self.document.load_error {
            self.status = format!("拒绝保存：原文件读取失败（{error}）");
            return;
        }
        let path = self.document.path.clone();
        if self.format_on_save_pending.as_ref() == Some(&path) {
            self.status = "正在等待保存前格式化…".into();
            return;
        }
        if self.format_on_save_pending.take().is_some() {
            self.lsp.cancel_formatting();
        }
        if self.settings.editor.format_on_save.unwrap_or(false) && self.lsp.supports_formatting() {
            let tab_size = self.settings.editor.tab_size.unwrap_or(4);
            let insert_spaces = self.settings.editor.insert_spaces.unwrap_or(true);
            if self
                .lsp
                .request_formatting_for_save(&path, tab_size, insert_spaces)
            {
                self.format_on_save_pending = Some(path);
                self.status = "保存前格式化中…".into();
                return;
            }
        }
        self.save_to_disk();
    }

    fn save_to_disk(&mut self) {
        let path = self.document.path.clone();
        match self.document.buffer.save(&path) {
            Ok(()) => {
                self.document.dirty = false;
                let stamp = file_stamp(&path);
                self.document.disk_stamp = stamp;
                self.sync_saved_state_to_duplicates(&path, stamp);
                self.file_monitor.acknowledge(&path, stamp);
                self.status = format!("已保存 {}", path.display());
                self.git_blame.refresh();
                self.quick_diff.refresh();
            }
            Err(e) => self.status = format!("保存失败: {e}"),
        }
    }

    /// 渲染单行：选区背景、行号、语法着色文本、光标行高亮。
    #[allow(deprecated)]
    fn render_line(&mut self, ui: &mut egui::Ui, index: usize) {
        let theme = self.document.view.theme().clone();
        let font_size = self.font_size();
        let line = self.document.view.render_line(index);
        let fold_range = self.document.folding.range_starting_at(index);
        let fold_collapsed = self.document.folding.is_collapsed_start(index);
        let folded_lines = self.document.folding.collapsed_line_count_at_start(index);
        let bracket_columns = self.bracket_columns_for_line(index);
        let semantic_overlays = self
            .lsp
            .semantic_tokens_for_line(&self.document.path, index as u32)
            .map(|(tokens, legend)| semantic_overlay_spans(&line, tokens, legend))
            .unwrap_or_default();

        let mut rect = ui.available_rect_before_wrap();
        rect.max.y = rect.min.y + self.line_height();
        if line.is_cursor_line {
            self.last_cursor_rect = Some(rect);
            if self.ensure_cursor_visible {
                ui.scroll_to_rect(rect, Some(egui::Align::Center));
                self.ensure_cursor_visible = false;
            }
            ui.painter().rect_filled(
                rect,
                egui::CornerRadius::ZERO,
                theme.cursor_line_bg.into_color32(),
            );
        }

        let debug_line_number = line.number as u32;
        let debug_yellow = Color32::from_rgb(0xcc, 0xa7, 0x00);
        let debug_icon_font = FontId::new(
            15.0,
            egui::FontFamily::Name(crate::codicons::FONT_FAMILY.into()),
        );
        let debug_icon = |name: &str| crate::codicons::glyph(name).unwrap_or('?').to_string();
        let execution_line = self.debug.is_stopped()
            && self
                .debug
                .session()
                .and_then(|session| session.stack_frames().first())
                .is_some_and(|frame| {
                    frame.line == debug_line_number
                        && frame
                            .source_path
                            .as_deref()
                            .is_some_and(|path| same_file_path(path, &self.document.path))
                });
        if execution_line {
            ui.painter().rect_filled(
                rect,
                egui::CornerRadius::ZERO,
                Color32::from_rgba_unmultiplied(0xcc, 0xa7, 0x00, 30),
            );
            let stripe = egui::Rect::from_min_size(rect.left_top(), egui::vec2(3.0, rect.height()));
            ui.painter()
                .rect_filled(stripe, egui::CornerRadius::ZERO, debug_yellow);
            ui.painter().text(
                egui::pos2(rect.left() + 4.0, rect.center().y),
                egui::Align2::LEFT_CENTER,
                debug_icon("debug-stackframe-focused"),
                debug_icon_font.clone(),
                debug_yellow,
            );
        }
        let breakpoint = self
            .debug
            .breakpoint(&self.document.path, debug_line_number)
            .cloned();
        if let Some(breakpoint) = &breakpoint {
            let color = if breakpoint.verified == Some(false) {
                Color32::from_rgb(0x8a, 0x8a, 0x8a)
            } else {
                Color32::from_rgb(0xe5, 0x14, 0x00)
            };
            let icon = if breakpoint.verified == Some(false) {
                "debug-breakpoint-unverified"
            } else if breakpoint.condition.is_some() || breakpoint.log_message.is_some() {
                "debug-breakpoint-conditional"
            } else {
                "debug-breakpoint"
            };
            ui.painter().text(
                egui::pos2(rect.left() + 22.0, rect.center().y),
                egui::Align2::CENTER_CENTER,
                debug_icon(icon),
                debug_icon_font,
                color,
            );
        }

        if let Some(range) = fold_range {
            let icon = if fold_collapsed {
                "chevron-right"
            } else {
                "chevron-down"
            };
            let fold_font = FontId::new(
                13.0,
                egui::FontFamily::Name(crate::codicons::FONT_FAMILY.into()),
            );
            ui.painter().text(
                egui::pos2(rect.left() + self.gutter_width() - 9.0, rect.center().y),
                egui::Align2::CENTER_CENTER,
                debug_icon(icon),
                fold_font,
                Color32::from_rgb(0xc5, 0xc5, 0xc5),
            );
            let _ = range;
        }

        // Quick Diff 行内装饰（相对暂存区）：仅 scm.diffDecorations="all" 时
        // 构建布局，新增行整行浅绿底，修改行按字符范围叠加更明显的插入文本底色。
        if let Some(layout) = self.inline_diff_layout.as_ref() {
            if layout.is_added_line(index) {
                ui.painter().rect_filled(
                    rect,
                    egui::CornerRadius::ZERO,
                    Color32::from_rgba_unmultiplied(0x9b, 0xb9, 0x55, 34),
                );
            } else {
                let ranges = layout.modified_ranges(index);
                if !ranges.is_empty() {
                    let text = line.text();
                    let text_x = rect.left() + self.text_x_offset();
                    for range in ranges {
                        let start_x =
                            measure_text(ui, &prefix_chars(&text, range.start), font_size);
                        let end_x = measure_text(ui, &prefix_chars(&text, range.end), font_size);
                        if end_x <= start_x {
                            continue;
                        }
                        let highlight = egui::Rect::from_min_max(
                            egui::pos2(text_x + start_x, rect.top() + 2.0),
                            egui::pos2(text_x + end_x, rect.bottom() - 2.0),
                        );
                        ui.painter().rect_filled(
                            highlight,
                            egui::CornerRadius::same(2),
                            Color32::from_rgba_unmultiplied(0x9b, 0xb9, 0x55, 72),
                        );
                    }
                }
            }
        }

        // 选区背景（主选区 + 多光标选区）
        for (start_col, end_col) in self.all_selection_columns_for_line(index) {
            let text = line.text();
            let start_x = measure_text(ui, &prefix_chars(&text, start_col), font_size);
            let end_x = measure_text(ui, &prefix_chars(&text, end_col), font_size);
            let x = rect.left() + self.text_x_offset() + start_x;
            let w = end_x - start_x;
            let selection_rect = egui::Rect::from_min_max(
                egui::pos2(x, rect.top() + 2.0),
                egui::pos2(x + w, rect.bottom() - 2.0),
            );
            ui.painter().rect_filled(
                selection_rect,
                egui::CornerRadius::ZERO,
                theme.selection_bg.into_color32(),
            );
        }

        // 匹配括号：背景使用 VS Code 默认 #0064001a，边框 #888888。
        if !bracket_columns.is_empty() {
            let text = line.text();
            let text_chars = text.chars().count();
            let base_x = rect.left() + self.text_x_offset();
            let fill = Color32::from_rgba_unmultiplied(0, 100, 0, 26);
            let border = Color32::from_rgb(0x88, 0x88, 0x88);
            for col in bracket_columns {
                let start_x = measure_text(ui, &prefix_chars(&text, col), font_size);
                let end_x = measure_text(
                    ui,
                    &prefix_chars(&text, (col + 1).min(text_chars)),
                    font_size,
                );
                let width = (end_x - start_x).max(font_size * 0.45);
                let bracket_rect = egui::Rect::from_min_max(
                    egui::pos2(base_x + start_x, rect.top() + 2.0),
                    egui::pos2(base_x + start_x + width, rect.bottom() - 2.0),
                );
                ui.painter()
                    .rect_filled(bracket_rect, egui::CornerRadius::same(2), fill);
                ui.painter().rect_stroke(
                    bracket_rect,
                    egui::CornerRadius::same(2),
                    Stroke::new(1.0, border),
                    egui::StrokeKind::Inside,
                );
            }
        }

        // 诊断波浪下划线（当前以实线表示，颜色区分严重度）
        for (start_col, end_col, severity) in self.diagnostic_columns_for_line(index) {
            let text = line.text();
            let start_x = rect.left()
                + self.text_x_offset()
                + measure_text(ui, &prefix_chars(&text, start_col), font_size);
            let end_x = rect.left()
                + self.text_x_offset()
                + measure_text(ui, &prefix_chars(&text, end_col), font_size);
            let color = match severity {
                1 => Color32::from_rgb(244, 71, 71),
                2 => Color32::from_rgb(255, 165, 0),
                3 => Color32::from_rgb(86, 156, 214),
                _ => Color32::from_rgb(150, 150, 150),
            };
            let y = rect.bottom() - 3.0;
            ui.painter().line_segment(
                [
                    egui::pos2(start_x, y),
                    egui::pos2(end_x.max(start_x + 4.0), y),
                ],
                Stroke::new(1.5, color),
            );
        }

        // Git 工作区快速差异 gutter 装饰（相对暂存区）。
        let quick_kinds = if self
            .quick_diff
            .gutter_visible(ui.rect_contains_pointer(rect))
        {
            self.quick_diff.kinds_on_line(debug_line_number).to_vec()
        } else {
            Vec::new()
        };
        if !quick_kinds.is_empty() {
            let bar_x = rect.left() + if execution_line { 4.0 } else { 1.0 };
            let bar_width = self.quick_diff.gutter_width();
            let added_color = Color32::from_rgb(0x48, 0x7e, 0x02);
            let modified_color = Color32::from_rgb(0x1b, 0x81, 0xa8);
            let deleted_color = Color32::from_rgb(0xf4, 0x87, 0x71);
            for kind in &quick_kinds {
                match kind {
                    rc_git::QuickDiffKind::Added => {
                        ui.painter().rect_filled(
                            egui::Rect::from_min_max(
                                egui::pos2(bar_x, rect.top() + 1.0),
                                egui::pos2(bar_x + bar_width, rect.bottom() - 1.0),
                            ),
                            egui::CornerRadius::same(1),
                            added_color,
                        );
                    }
                    rc_git::QuickDiffKind::Modified => {
                        ui.painter().rect_filled(
                            egui::Rect::from_min_max(
                                egui::pos2(bar_x, rect.top() + 1.0),
                                egui::pos2(bar_x + bar_width, rect.bottom() - 1.0),
                            ),
                            egui::CornerRadius::same(1),
                            modified_color,
                        );
                    }
                    rc_git::QuickDiffKind::Deleted => {
                        let x = bar_x + bar_width + 1.0;
                        let bottom = rect.bottom() - 1.0;
                        ui.painter().add(egui::Shape::convex_polygon(
                            vec![
                                egui::pos2(x, bottom - 6.0),
                                egui::pos2(x + 6.0, bottom),
                                egui::pos2(x, bottom),
                            ],
                            deleted_color,
                            Stroke::NONE,
                        ));
                    }
                }
            }
        }

        // 光标（主光标与额外光标均以细竖线显示，位于真实字符边界）
        let mut caret_columns = self.extra_caret_columns_for_line(index);
        if line.is_cursor_line {
            caret_columns.push(self.document.cursor.column);
        }
        caret_columns.sort_unstable();
        caret_columns.dedup();
        if !caret_columns.is_empty() {
            let text = line.text();
            for column in caret_columns {
                let prefix = prefix_chars(&text, column as usize);
                let caret_x =
                    rect.left() + self.text_x_offset() + measure_text(ui, &prefix, font_size);
                let caret_rect = egui::Rect::from_min_size(
                    egui::pos2(caret_x, rect.top() + 3.0),
                    egui::vec2(2.0, (self.line_height() - 6.0).max(8.0)),
                );
                ui.painter().rect_filled(
                    caret_rect,
                    egui::CornerRadius::ZERO,
                    theme.default_fg.into_color32(),
                );
            }
        }

        // 鼠标点击定位：把点击位置换算为字符列
        let response = ui.interact(
            rect,
            egui::Id::new(("editor-line", index)),
            egui::Sense::click(),
        );
        if response.clicked() {
            let pointer = response.interact_pointer_pos();
            let quick_diff_gutter = !quick_kinds.is_empty()
                && self.quick_diff.open_diff_on_click()
                && pointer.is_some_and(|pos| {
                    pos.x >= rect.left()
                        && pos.x <= rect.left() + self.quick_diff.gutter_width() + 8.0
                });
            let fold_gutter = self.show_line_numbers
                && fold_range.is_some()
                && pointer.is_some_and(|pos| {
                    pos.x >= rect.left() + self.gutter_width() - 22.0
                        && pos.x <= rect.left() + self.gutter_width() + 2.0
                });
            let breakpoint_gutter =
                self.show_line_numbers && pointer.is_some_and(|pos| pos.x <= rect.left() + 29.0);
            if quick_diff_gutter {
                let path = self.document.path.clone();
                if !self.open_git_inline_peek(
                    path.clone(),
                    debug_line_number,
                    rect.left() + self.text_x_offset(),
                    rect.top(),
                ) {
                    self.open_git_diff(path, false);
                }
            } else if fold_gutter {
                self.toggle_fold_at_line(index);
            } else if breakpoint_gutter {
                let path = self.document.path.clone();
                let enabled = self.debug.toggle_breakpoint(&path, line.number as u32);
                self.status = if enabled {
                    format!("已添加断点：第 {} 行", line.number)
                } else {
                    format!("已移除断点：第 {} 行", line.number)
                };
            } else if let Some(pos) = pointer {
                let text_x = pos.x - rect.left() - self.text_x_offset();
                let col = column_at_x(ui, &line.text(), text_x, font_size);
                let point = Point::new(index as u32, col);
                let modifiers = ui.input(|input| input.modifiers);
                if modifiers.alt {
                    self.add_cursor_at_point(point);
                } else if modifiers.shift {
                    if self.column_selection_mode_enabled() {
                        self.extend_column_selection_to_point(point);
                    } else {
                        self.extend_selection_to_point(point);
                    }
                } else {
                    self.pending_cursor = Some(point);
                }
            }
            self.terminal_keyboard_active = false;
            ui.ctx().memory_mut(|m| m.request_focus(editor_id()));
        }

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.set_height(self.line_height());

            if self.show_line_numbers {
                let (gutter_rect, _) = ui.allocate_exact_size(
                    egui::vec2(self.gutter_width(), self.line_height()),
                    egui::Sense::hover(),
                );
                ui.painter().text(
                    egui::pos2(gutter_rect.right() - 28.0, gutter_rect.center().y),
                    egui::Align2::RIGHT_CENTER,
                    format!("{}", line.number),
                    FontId::monospace(self.font_size()),
                    theme.gutter_fg.into_color32(),
                );
            } else {
                ui.add_space(8.0);
            }

            let job = if !self.preedit.is_empty() && self.document.cursor.line as usize == index {
                build_preedit_job(
                    &line,
                    &self.preedit,
                    self.document.cursor,
                    &theme,
                    font_size,
                )
            } else {
                build_line_job_with_semantic_overlays(&line, &theme, font_size, &semantic_overlays)
            };
            // Paint the text without an interactive Label so the row-level
            // editor interaction remains the pointer target across the full
            // text area (fold placeholders and inline values keep their own
            // hover widgets later in the row).
            let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
            let (_, text_rect) = ui.allocate_space(galley.size());
            ui.painter().galley(
                egui::pos2(text_rect.left(), rect.center().y - galley.size().y * 0.5),
                galley,
                theme.default_fg.into_color32(),
            );
            if let Some(hidden_lines) = folded_lines.filter(|count| *count > 0) {
                ui.add_space(4.0);
                let placeholder_bg = Color32::from_rgb(0x3a, 0x3a, 0x3a);
                let placeholder_fg = Color32::from_rgb(0x9d, 0x9d, 0x9d);
                egui::Frame::NONE
                    .fill(placeholder_bg)
                    .corner_radius(egui::CornerRadius::same(3))
                    .inner_margin(egui::Margin::symmetric(4, 0))
                    .show(ui, |ui| {
                        ui.add(egui::Label::new(
                            RichText::new("...")
                                .monospace()
                                .size((font_size - 2.0).max(10.0))
                                .color(placeholder_fg),
                        ))
                        .on_hover_text(format!("已折叠 {hidden_lines} 行"));
                    });
            }
            if self.debug.is_stopped() {
                let values = self
                    .debug
                    .inline_values_for_line(&self.document.path, debug_line_number);
                let total = values.len();
                for value in values.into_iter().take(3) {
                    ui.add_space(12.0);
                    let display = value.display_text();
                    let mut tooltip = value.value.clone();
                    if let Some(type_name) = &value.type_name {
                        tooltip.push_str(&format!("\n类型: {type_name}"));
                    }
                    if let Some(expression) = &value.expression {
                        tooltip.push_str(&format!("\n表达式: {expression}"));
                    }
                    egui::Frame::NONE
                        .fill(Color32::from_rgb(0x26, 0x38, 0x4a))
                        .corner_radius(egui::CornerRadius::same(3))
                        .inner_margin(egui::Margin::symmetric(4, 1))
                        .show(ui, |ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(display)
                                        .monospace()
                                        .size((font_size - 2.5).max(10.5))
                                        .color(Color32::from_rgb(0x9c, 0xdc, 0xfe)),
                                )
                                .extend(),
                            )
                            .on_hover_text(tooltip);
                        });
                }
                if total > 3 {
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(format!("+{}", total - 3))
                            .size(10.5)
                            .color(Color32::from_rgb(0x9c, 0xdc, 0xfe)),
                    )
                    .on_hover_text(format!("该行还有 {} 个内联值未显示", total - 3));
                }
            }
            if line.is_cursor_line && self.git_blame.editor_enabled() {
                if let Some(label) = self
                    .git_blame
                    .editor_label(line.number as u32, crate::blame::unix_now())
                {
                    ui.add_space(48.0);
                    let color = Color32::from_rgb(0x8b, 0x94, 0x9e);
                    let decoration = ui.label(
                        RichText::new(label)
                            .italics()
                            .size((font_size - 3.0).max(10.0))
                            .color(color),
                    );
                    if let Some(tooltip) = self.git_blame.tooltip(line.number as u32) {
                        decoration.on_hover_text(tooltip);
                    }
                }
            }
        });
    }
}

fn redact_secrets(command_line: &str, secrets: &[String]) -> String {
    let mut ordered: Vec<&str> = secrets
        .iter()
        .map(String::as_str)
        .filter(|secret| !secret.is_empty())
        .collect();
    ordered.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
    let mut redacted = command_line.to_string();
    for secret in ordered {
        redacted = redacted.replace(secret, "******");
    }
    redacted
}

const MAX_CONFLICT_COMPARE_LCS_CELLS: usize = 250_000;

/// Build aligned side-by-side rows for one merge-conflict block.
fn build_conflict_diff_rows(current: &str, incoming: &str) -> Vec<ConflictDiffRow> {
    let left: Vec<&str> = current.lines().collect();
    let right: Vec<&str> = incoming.lines().collect();
    if left.len().saturating_mul(right.len()) > MAX_CONFLICT_COMPARE_LCS_CELLS {
        return build_conflict_diff_rows_fallback(&left, &right);
    }
    let mut dp = vec![vec![0u32; right.len() + 1]; left.len() + 1];
    for i in (0..left.len()).rev() {
        for j in (0..right.len()).rev() {
            dp[i][j] = if left[i] == right[j] {
                1 + dp[i + 1][j + 1]
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }
    let mut rows = Vec::with_capacity(left.len() + right.len());
    let (mut i, mut j) = (0usize, 0usize);
    while i < left.len() || j < right.len() {
        if i < left.len() && j < right.len() && left[i] == right[j] {
            rows.push(ConflictDiffRow {
                left: Some((i + 1, left[i].to_string())),
                right: Some((j + 1, right[j].to_string())),
                kind: ConflictDiffKind::Equal,
            });
            i += 1;
            j += 1;
        } else if j >= right.len() || (i < left.len() && dp[i + 1][j] >= dp[i][j + 1]) {
            rows.push(ConflictDiffRow {
                left: Some((i + 1, left[i].to_string())),
                right: None,
                kind: ConflictDiffKind::Removed,
            });
            i += 1;
        } else {
            rows.push(ConflictDiffRow {
                left: None,
                right: Some((j + 1, right[j].to_string())),
                kind: ConflictDiffKind::Added,
            });
            j += 1;
        }
    }
    rows
}

fn build_conflict_diff_rows_fallback(left: &[&str], right: &[&str]) -> Vec<ConflictDiffRow> {
    let mut rows = Vec::with_capacity(left.len() + right.len());
    for index in 0..left.len().max(right.len()) {
        if let (Some(a), Some(b)) = (left.get(index), right.get(index)) {
            if a == b {
                rows.push(ConflictDiffRow {
                    left: Some((index + 1, (*a).to_string())),
                    right: Some((index + 1, (*b).to_string())),
                    kind: ConflictDiffKind::Equal,
                });
                continue;
            }
        }
        if let Some(a) = left.get(index) {
            rows.push(ConflictDiffRow {
                left: Some((index + 1, (*a).to_string())),
                right: None,
                kind: ConflictDiffKind::Removed,
            });
        }
        if let Some(b) = right.get(index) {
            rows.push(ConflictDiffRow {
                left: None,
                right: Some((index + 1, (*b).to_string())),
                kind: ConflictDiffKind::Added,
            });
        }
    }
    rows
}

fn merge_slice_chars(text: &str, start: usize, end: usize) -> String {
    let start = start.min(end);
    text.chars()
        .skip(start)
        .take(end.saturating_sub(start))
        .collect()
}

fn merge_char_offset_after_newline(text: &str, start: usize) -> Option<usize> {
    let mut offset = start;
    for ch in text.chars().skip(start) {
        offset += 1;
        if ch == '\n' {
            return Some(offset);
        }
    }
    None
}

fn merge_base_range(text: &str, block: &ConflictBlock) -> Option<(usize, usize)> {
    let marker_start = block.base_separator_start?;
    let base_start = merge_char_offset_after_newline(text, marker_start)?;
    (base_start <= block.separator_start).then_some((base_start, block.separator_start))
}

fn merge_conflict_base(text: &str, block: &ConflictBlock) -> Option<String> {
    merge_base_range(text, block).map(|(start, end)| merge_slice_chars(text, start, end))
}

fn push_merge_char_range(out: &mut String, chars: &[char], start: usize, end: usize) {
    let len = chars.len();
    let start = start.min(len);
    let end = end.min(len).max(start);
    out.extend(chars[start..end].iter());
}

fn regenerate_merge_result(state: &mut MergeEditorState) {
    let chars: Vec<char> = state.original_text.chars().collect();
    let mut out = String::with_capacity(state.original_text.len());
    let mut cursor = 0usize;
    for (index, block) in state.blocks.iter().enumerate() {
        let marker_start = block.start.min(chars.len());
        if marker_start > cursor {
            push_merge_char_range(&mut out, &chars, cursor, marker_start);
        }
        let choice = state.choices.get(index).copied().flatten();
        match choice {
            None => push_merge_char_range(&mut out, &chars, block.start, block.end),
            Some(MergeEditorChoice::Current) => {
                push_merge_char_range(&mut out, &chars, block.ours_start, block.ours_end());
            }
            Some(MergeEditorChoice::Incoming) => {
                push_merge_char_range(&mut out, &chars, block.theirs_start, block.theirs_end());
            }
            Some(MergeEditorChoice::Both) => {
                push_merge_char_range(&mut out, &chars, block.ours_start, block.ours_end());
                push_merge_char_range(&mut out, &chars, block.theirs_start, block.theirs_end());
            }
            Some(MergeEditorChoice::Base) => {
                if let Some((start, end)) = merge_base_range(&state.original_text, block) {
                    push_merge_char_range(&mut out, &chars, start, end);
                } else {
                    push_merge_char_range(&mut out, &chars, block.start, block.end);
                }
            }
        }
        cursor = block.end.min(chars.len());
    }
    if cursor < chars.len() {
        push_merge_char_range(&mut out, &chars, cursor, chars.len());
    }
    state.result = out;
    state.result_edited = false;
}

fn merge_result_has_markers(result: &str) -> bool {
    if !find_conflicts(result).is_empty() {
        return true;
    }
    result.lines().any(|line| {
        let line = line.trim_end_matches('\r');
        line.starts_with("<<<<<<< ")
            || line.starts_with("||||||| ")
            || line.starts_with(">>>>>>> ")
            || line.trim_end() == "======="
    })
}

/// Advance one rendered tab stop, matching VS Code `CursorColumns`.
fn next_render_tab_stop(visible_column: u32, tab_size: u32) -> u32 {
    let tab_size = tab_size.max(1);
    visible_column + tab_size - (visible_column % tab_size)
}

fn next_visible_column(character: char, visible_column: u32, tab_size: u32) -> u32 {
    if character == '\t' {
        return next_render_tab_stop(visible_column, tab_size);
    }
    let width = unicode_width::UnicodeWidthChar::width(character).unwrap_or(0);
    if width >= 2 {
        visible_column.saturating_add(2)
    } else {
        visible_column.saturating_add(1)
    }
}

/// Convert a 0-based character boundary to VS Code's approximate visible
/// column (Tab stops, full-width CJK and emoji occupy two columns).
fn visible_column_from_char_column(text: &str, char_column: usize, tab_size: u32) -> u32 {
    let mut visible = 0u32;
    for character in text.chars().take(char_column) {
        visible = next_visible_column(character, visible, tab_size);
    }
    visible
}

/// Convert a visible column to the nearest character boundary. Ties prefer the
/// boundary before the character, mirroring `CursorColumns.columnFromVisibleColumn`.
fn char_column_from_visible_column(text: &str, visible_column: u32, tab_size: u32) -> u32 {
    if visible_column == 0 {
        return 0;
    }
    let mut before_visible = 0u32;
    let mut before_char = 0u32;
    for (index, character) in text.chars().enumerate() {
        let after_visible = next_visible_column(character, before_visible, tab_size);
        let after_char = index as u32 + 1;
        if after_visible >= visible_column {
            let before_delta = visible_column.saturating_sub(before_visible);
            let after_delta = after_visible.saturating_sub(visible_column);
            return if after_delta < before_delta {
                after_char
            } else {
                before_char
            };
        }
        before_visible = after_visible;
        before_char = after_char;
    }
    text.chars().count() as u32
}

fn clipboard_line_range(buffer: &TextBuffer, line: usize) -> SelectionRange {
    let start = buffer.line_to_char(line);
    let end = buffer.line_to_char(line.saturating_add(1));
    if start == end && start > 0 {
        let rope = buffer.rope();
        let newline_start = if start >= 2
            && rope.get_char(start - 2) == Some('\r')
            && rope.get_char(start - 1) == Some('\n')
        {
            start - 2
        } else {
            start - 1
        };
        return SelectionRange::new(newline_start, start);
    }
    SelectionRange::new(start, end)
}

fn normalize_clipboard_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn split_clipboard_lines(text: &str) -> Vec<String> {
    let text = text.strip_suffix('\n').unwrap_or(text);
    text.split('\n').map(str::to_string).collect()
}

/// 取前 count 个字符。
fn bracket_position_ignored(view: &EditorView, point: Point) -> bool {
    matches!(
        view.highlight_kind_at(point),
        Some(HighlightKind::String | HighlightKind::Comment)
    )
}

fn prefix_chars(text: &str, count: usize) -> String {
    text.chars().take(count).collect()
}

/// 用真实字体布局测量文本宽度，支持中文等宽字符。
fn measure_text(ui: &egui::Ui, text: &str, font_size: f32) -> f32 {
    ui.fonts_mut(|fonts| {
        fonts
            .layout_no_wrap(
                text.to_string(),
                FontId::monospace(font_size),
                Color32::WHITE,
            )
            .rect
            .width()
    })
}

/// 把横向点击位置换算为最近的字符列。
fn column_at_x(ui: &egui::Ui, text: &str, x: f32, font_size: f32) -> u32 {
    let len = text.chars().count();
    let mut low = 0usize;
    let mut high = len;

    while low < high {
        let mid = (low + high) / 2;
        let width = measure_text(ui, &prefix_chars(text, mid), font_size);
        if width < x {
            low = mid + 1;
        } else {
            high = mid;
        }
    }

    if low == 0 {
        return 0;
    }
    if low >= len {
        return len as u32;
    }

    let left = measure_text(ui, &prefix_chars(text, low - 1), font_size);
    let right = measure_text(ui, &prefix_chars(text, low), font_size);
    if x - left < right - x {
        (low - 1) as u32
    } else {
        low as u32
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SemanticOverlaySpan {
    /// Character columns on this line.
    start: usize,
    end: usize,
    style: rc_ui::Style,
}

fn semantic_overlay_spans(
    line: &rc_ui::Line,
    tokens: &[SemanticToken],
    legend: &SemanticTokensLegend,
) -> Vec<SemanticOverlaySpan> {
    let text = line.text();
    let line_len = text.chars().count();
    let mut overlays = Vec::new();
    for token in tokens {
        let Some(kind) = legend.token_types.get(token.token_type as usize) else {
            continue;
        };
        let Some(style) = semantic_token_style(kind, token.modifiers, legend) else {
            continue;
        };
        let start = (char_column_from_utf16(&text, token.start_utf16) as usize).min(line_len);
        let end =
            (char_column_from_utf16(&text, token.start_utf16.saturating_add(token.length_utf16))
                as usize)
                .min(line_len);
        if start < end {
            overlays.push(SemanticOverlaySpan { start, end, style });
        }
    }
    overlays.sort_by_key(|overlay| (overlay.start, std::cmp::Reverse(overlay.end)));
    let mut normalized: Vec<SemanticOverlaySpan> = Vec::with_capacity(overlays.len());
    for mut overlay in overlays {
        if let Some(previous) = normalized.last() {
            if overlay.start < previous.end {
                if overlay.end <= previous.end {
                    continue;
                }
                overlay.start = previous.end;
            }
        }
        if overlay.start < overlay.end {
            normalized.push(overlay);
        }
    }
    normalized
}

fn semantic_token_style(
    token_type: &str,
    modifiers: u32,
    legend: &SemanticTokensLegend,
) -> Option<rc_ui::Style> {
    let has_modifier = |name: &str| {
        legend
            .token_modifiers
            .iter()
            .position(|modifier| modifier == name)
            .is_some_and(|index| index < 32 && (modifiers & (1u32 << index)) != 0)
    };
    let (rgb, italic) = match token_type {
        "namespace" | "type" | "class" | "enum" | "interface" | "struct" | "typeParameter"
        | "event" => (0x4ec9b0, false),
        "parameter" | "variable" | "property" => (0x9cdcfe, false),
        "enumMember" => (0x4fc1ff, false),
        "function" | "method" | "macro" | "decorator" => (0xdcdcaa, false),
        "keyword" | "modifier" => (0x569cd6, false),
        "comment" => (0x6a9955, true),
        "string" | "regexp" => (0xce9178, false),
        "number" => (0xb5cea8, false),
        "operator" => (0xd4d4d4, false),
        "label" => (0xc8c8c8, false),
        _ => return None,
    };
    let color = rc_ui::Color::rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8);
    Some(rc_ui::Style {
        fg: Some(color),
        italic: italic || has_modifier("documentation"),
        underline: has_modifier("deprecated"),
        ..Default::default()
    })
}

fn build_line_job_with_semantic_overlays(
    line: &rc_ui::Line,
    theme: &Theme,
    font_size: f32,
    overlays: &[SemanticOverlaySpan],
) -> LayoutJob {
    let mut job = LayoutJob::default();
    let normal = TextFormat {
        font_id: FontId::monospace(font_size),
        color: theme.default_fg.into_color32(),
        ..Default::default()
    };
    if overlays.is_empty() {
        for span in &line.spans {
            let color = span.style.fg.unwrap_or(theme.default_fg).into_color32();
            job.append(
                &span.text,
                0.0,
                TextFormat {
                    font_id: FontId::monospace(font_size),
                    color,
                    ..Default::default()
                },
            );
        }
        if line.spans.is_empty() {
            job.append(" ", 0.0, normal);
        }
        return job;
    }
    let mut span_start = 0usize;
    for span in &line.spans {
        let span_chars = span.text.chars().count();
        let span_end = span_start + span_chars;
        let first_overlay = overlays.partition_point(|overlay| overlay.end <= span_start);
        let has_overlay = overlays
            .get(first_overlay)
            .is_some_and(|overlay| overlay.start < span_end);
        if !has_overlay {
            let color = span.style.fg.unwrap_or(theme.default_fg).into_color32();
            job.append(
                &span.text,
                0.0,
                TextFormat {
                    font_id: FontId::monospace(font_size),
                    color,
                    ..Default::default()
                },
            );
            span_start = span_end;
            continue;
        }
        let chars: Vec<char> = span.text.chars().collect();
        let mut chunk_start = span_start;
        while chunk_start < span_end {
            let overlay_index = overlays.partition_point(|overlay| overlay.end <= chunk_start);
            let (chunk_end, overlay_style) = match overlays.get(overlay_index) {
                Some(overlay) if overlay.start <= chunk_start => {
                    (overlay.end.min(span_end), Some(overlay.style))
                }
                Some(overlay) => (overlay.start.min(span_end), None),
                None => (span_end, None),
            };
            let chunk_end = chunk_end.max(chunk_start + 1).min(span_end);
            let local_start = chunk_start - span_start;
            let local_end = chunk_end - span_start;
            let text: String = chars[local_start..local_end].iter().collect();
            let style = overlay_style
                .map(|overlay| span.style.merge(overlay))
                .unwrap_or(span.style);
            let color = style.fg.unwrap_or(theme.default_fg).into_color32();
            job.append(
                &text,
                0.0,
                TextFormat {
                    font_id: FontId::monospace(font_size),
                    color,
                    italics: style.italic,
                    underline: if style.underline {
                        Stroke::new(1.0, color)
                    } else {
                        Stroke::NONE
                    },
                    ..Default::default()
                },
            );
            chunk_start = chunk_end;
        }
        span_start = span_end;
    }
    if line.spans.is_empty() {
        job.append(" ", 0.0, normal);
    }
    job
}

/// 把一行的样式片段拼成单个 LayoutJob，保持等宽对齐。
#[cfg(test)]
fn build_line_job(line: &rc_ui::Line, theme: &Theme, font_size: f32) -> LayoutJob {
    build_line_job_with_semantic_overlays(line, theme, font_size, &[])
}

/// 构造带输入法预编辑文本的行（组合期显示下划线，不写入缓冲）。
fn build_preedit_job(
    line: &rc_ui::Line,
    preedit: &str,
    cursor: Point,
    theme: &Theme,
    font_size: f32,
) -> LayoutJob {
    let text = line.text();
    let col = (cursor.column as usize).min(text.chars().count());
    let prefix: String = text.chars().take(col).collect();
    let suffix: String = text.chars().skip(col).collect();

    let mut job = LayoutJob::default();
    let normal = TextFormat {
        font_id: FontId::monospace(font_size),
        color: theme.default_fg.into_color32(),
        ..Default::default()
    };
    let composing = TextFormat {
        font_id: FontId::monospace(font_size),
        color: theme.default_fg.into_color32(),
        underline: Stroke::new(1.0, theme.cursor_line_bg.into_color32()),
        ..Default::default()
    };

    job.append(&prefix, 0.0, normal.clone());
    job.append(preedit, 0.0, composing);
    job.append(&suffix, 0.0, normal);
    job
}

impl eframe::App for EditorApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if ctx.input(|input| input.viewport().close_requested()) && !self.allow_close {
            self.handle_close_request(&ctx);
        }
        shell::render_workbench(self, ui);
    }
}

/// 根据文件语言返回行注释前缀。
fn comment_prefix_for_path(path: &Path) -> Option<&'static str> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    match extension.as_str() {
        "rs" | "js" | "ts" | "jsx" | "tsx" | "c" | "h" | "cpp" | "cc" | "hpp" | "java" | "go"
        | "css" | "json" | "jsonc" => Some("//"),
        "py" | "sh" | "toml" | "yaml" | "yml" | "ini" | "conf" => Some("#"),
        _ => None,
    }
}

fn json_value_kind(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "boolean",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

fn command_matches(query: &str, id: &str, title: &str) -> bool {
    query.is_empty() || id.to_lowercase().contains(query) || title.to_lowercase().contains(query)
}

/// 按关键字过滤内置命令（匹配 id 或中文标题）。
fn filtered_commands(query: &str) -> Vec<(&'static str, &'static str)> {
    let query = query.trim().to_lowercase();
    COMMANDS
        .iter()
        .copied()
        .filter(|(id, title)| command_matches(&query, id, title))
        .collect()
}

/// 扫描工作区 `.rustcode/extensions` 与用户扩展目录。
fn load_workspace_extensions(workspace_root: &Path) -> (ExtensionHost, Vec<String>) {
    let mut host = ExtensionHost::new();
    let mut failures = Vec::new();
    let mut roots = vec![workspace_root.join(".rustcode").join("extensions")];
    if let Some(user_root) = user_extensions_dir() {
        if !roots.iter().any(|root| root == &user_root) {
            roots.push(user_root);
        }
    }
    for root in roots {
        let report = host.load_extensions_dir(&root, workspace_root, env!("CARGO_PKG_VERSION"));
        for failure in report.failures {
            failures.push(format!("{}: {}", failure.dir.display(), failure.message));
        }
    }
    (host, failures)
}

fn load_workspace_problem_matchers(
    extensions: &ExtensionHost,
) -> (ProblemMatcherRegistry, Vec<String>) {
    let patterns = extensions.problem_pattern_contributions();
    let matchers = extensions.problem_matcher_contributions();
    let report = ProblemMatcherRegistry::from_contributions(&patterns, &matchers);
    (report.registry, report.failures)
}

fn user_extensions_dir() -> Option<PathBuf> {
    if let Some(raw) = std::env::var_os("RUSTCODE_EXTENSIONS") {
        if !raw.is_empty() {
            return Some(PathBuf::from(raw));
        }
    }
    #[cfg(windows)]
    if let Some(appdata) = std::env::var_os("APPDATA") {
        if !appdata.is_empty() {
            return Some(PathBuf::from(appdata).join("RustCode").join("extensions"));
        }
    }
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|home| !home.is_empty())
        .map(|home| PathBuf::from(home).join(".rustcode").join("extensions"))
}

fn semantic_token_viewport_range(
    visible: &std::ops::Range<u32>,
    line_count: usize,
    padding: u32,
) -> Option<(u32, u32)> {
    let total_lines = u32::try_from(line_count.max(1)).unwrap_or(u32::MAX);
    let last_line = total_lines.saturating_sub(1);
    let visible_start = visible.start.min(last_line);
    let visible_end = visible
        .end
        .max(visible_start.saturating_add(1))
        .min(total_lines);
    let start = visible_start.saturating_sub(padding);
    let end = visible_end.saturating_add(padding).min(total_lines);
    (end > start).then_some((start, end))
}

fn format_selection_range(
    buffer: &TextBuffer,
    selection: Option<(usize, usize)>,
    cursor: Point,
) -> LspPositionRange {
    let (start_offset, end_offset) = selection.unwrap_or_else(|| {
        let line = (cursor.line as usize).min(buffer.len_lines().saturating_sub(1));
        let start = buffer.point_to_char(Point::new(line as u32, 0));
        let line_len = buffer.line_text(line).chars().count();
        (start, start.saturating_add(line_len))
    });
    let max = buffer.len_chars();
    let start = buffer.char_to_point(start_offset.min(max));
    let end = buffer.char_to_point(end_offset.min(max).max(start_offset.min(max)));
    let start_text = buffer.line_text(start.line as usize);
    let end_text = buffer.line_text(end.line as usize);
    LspPositionRange {
        start_line: start.line,
        start_character: utf16_column(&start_text, start.column as usize),
        end_line: end.line,
        end_character: utf16_column(&end_text, end.column as usize),
    }
}

fn lsp_range_to_char_offsets(buffer: &TextBuffer, range: LspPositionRange) -> (usize, usize) {
    let last_line = buffer.len_lines().saturating_sub(1);
    let to_offset = |line: u32, utf16: u32| {
        let line_index = (line as usize).min(last_line);
        let line_text = buffer.line_text(line_index);
        let column =
            char_column_from_utf16(&line_text, utf16).min(line_text.chars().count() as u32);
        buffer.point_to_char(Point::new(line_index as u32, column))
    };
    let start = to_offset(range.start_line, range.start_character);
    let end = to_offset(range.end_line, range.end_character);
    if end < start {
        (start, start)
    } else {
        (start, end)
    }
}

fn lsp_document_symbol_to_syntax(
    buffer: &TextBuffer,
    symbol: &LspDocumentSymbol,
) -> rc_syntax::DocumentSymbol {
    let (range_start, range_end) = lsp_range_to_char_offsets(buffer, symbol.range);
    let (selection_start, selection_end) =
        lsp_range_to_char_offsets(buffer, symbol.selection_range);
    rc_syntax::DocumentSymbol {
        name: symbol.name.clone(),
        kind: symbol.kind,
        range: range_start..range_end,
        selection_range: selection_start..selection_end,
        children: symbol
            .children
            .iter()
            .map(|child| lsp_document_symbol_to_syntax(buffer, child))
            .collect(),
    }
}

fn lsp_document_symbols_to_syntax(
    buffer: &TextBuffer,
    symbols: &[LspDocumentSymbol],
) -> Vec<rc_syntax::DocumentSymbol> {
    symbols
        .iter()
        .map(|symbol| lsp_document_symbol_to_syntax(buffer, symbol))
        .collect()
}

fn filtered_symbol_indices(query: &str, symbols: &[rc_syntax::DocumentSymbol]) -> Vec<usize> {
    let query = query.trim().to_lowercase();
    symbols
        .iter()
        .enumerate()
        .filter(|(_, symbol)| query.is_empty() || symbol.name.to_lowercase().contains(&query))
        .map(|(index, _)| index)
        .collect()
}

/// 将 egui 按键与修饰键转换为 keybindings.json 风格的组合键。
fn key_chord(key: egui::Key, modifiers: &egui::Modifiers) -> Option<String> {
    use egui::Key;
    let name = match key {
        Key::A => "a",
        Key::B => "b",
        Key::C => "c",
        Key::D => "d",
        Key::E => "e",
        Key::F => "f",
        Key::G => "g",
        Key::H => "h",
        Key::I => "i",
        Key::J => "j",
        Key::K => "k",
        Key::L => "l",
        Key::M => "m",
        Key::N => "n",
        Key::O => "o",
        Key::P => "p",
        Key::Q => "q",
        Key::R => "r",
        Key::S => "s",
        Key::T => "t",
        Key::U => "u",
        Key::V => "v",
        Key::W => "w",
        Key::X => "x",
        Key::Y => "y",
        Key::Z => "z",
        Key::Num0 => "0",
        Key::Num1 => "1",
        Key::Num2 => "2",
        Key::Num3 => "3",
        Key::Num4 => "4",
        Key::Num5 => "5",
        Key::Num6 => "6",
        Key::Num7 => "7",
        Key::Num8 => "8",
        Key::Num9 => "9",
        Key::F1 => "f1",
        Key::F2 => "f2",
        Key::F3 => "f3",
        Key::F4 => "f4",
        Key::F5 => "f5",
        Key::F6 => "f6",
        Key::F7 => "f7",
        Key::F8 => "f8",
        Key::F9 => "f9",
        Key::F10 => "f10",
        Key::F11 => "f11",
        Key::F12 => "f12",
        Key::Slash => "/",
        Key::Backtick => "`",
        Key::Minus => "-",
        Key::Equals => "=",
        Key::Comma => ",",
        Key::Period => ".",
        Key::Semicolon => ";",
        Key::Quote => "'",
        Key::OpenBracket => "[",
        Key::CloseBracket => "]",
        Key::Backslash => "\\",
        Key::Space => "space",
        Key::Enter => "enter",
        Key::Tab => "tab",
        Key::Escape => "escape",
        Key::Backspace => "backspace",
        Key::Delete => "delete",
        Key::ArrowUp => "up",
        Key::ArrowDown => "down",
        Key::ArrowLeft => "left",
        Key::ArrowRight => "right",
        Key::Home => "home",
        Key::End => "end",
        Key::PageUp => "pageup",
        Key::PageDown => "pagedown",
        _ => return None,
    };
    let mut chord = String::new();
    if modifiers.ctrl || modifiers.command {
        chord.push_str("ctrl+");
    }
    if modifiers.alt {
        chord.push_str("alt+");
    }
    if modifiers.shift {
        chord.push_str("shift+");
    }
    chord.push_str(name);
    Some(chord)
}

fn terminal_key_sequence(key: egui::Key) -> Option<&'static [u8]> {
    use egui::Key;
    match key {
        Key::Enter => Some(b"\r"),
        Key::Backspace => Some(b"\x7f"),
        Key::Tab => Some(b"\t"),
        Key::Escape => Some(b"\x1b"),
        Key::ArrowUp => Some(b"\x1b[A"),
        Key::ArrowDown => Some(b"\x1b[B"),
        Key::ArrowRight => Some(b"\x1b[C"),
        Key::ArrowLeft => Some(b"\x1b[D"),
        Key::Home => Some(b"\x1b[H"),
        Key::End => Some(b"\x1b[F"),
        Key::Delete => Some(b"\x1b[3~"),
        Key::PageUp => Some(b"\x1b[5~"),
        Key::PageDown => Some(b"\x1b[6~"),
        _ => None,
    }
}

fn terminal_ctrl_byte(key: egui::Key) -> Option<u8> {
    use egui::Key;
    match key {
        Key::A => Some(0x01),
        Key::C => Some(0x03),
        Key::D => Some(0x04),
        Key::E => Some(0x05),
        Key::L => Some(0x0c),
        Key::U => Some(0x15),
        Key::W => Some(0x17),
        Key::Z => Some(0x1a),
        _ => None,
    }
}

fn parse_goto_line(input: &str, line_count: usize) -> Option<(usize, usize)> {
    if line_count == 0 {
        return None;
    }
    let input = input.trim();
    let (line_text, column_text) = match input.split_once(':') {
        Some((line, column)) => (line.trim(), Some(column.trim())),
        None => (input, None),
    };
    let line: usize = line_text.parse().ok()?;
    if line == 0 || line > line_count {
        return None;
    }
    let column: usize = match column_text {
        Some(text) if !text.is_empty() => text.parse().ok()?,
        Some(_) => return None,
        None => 1,
    };
    if column == 0 {
        return None;
    }
    Some((line, column))
}

fn same_file_path(a: &Path, b: &Path) -> bool {
    if cfg!(windows) {
        a.to_string_lossy()
            .replace('/', "\\")
            .eq_ignore_ascii_case(&b.to_string_lossy().replace('/', "\\"))
    } else {
        a == b
    }
}

fn canonical_or_self(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Convert LSP UTF-16 text edits into one non-overlapping core transaction.
fn lsp_text_edit_range(buffer: &TextBuffer, edit: &LspTextEdit) -> Result<(usize, usize), String> {
    let last_line = buffer.len_lines().saturating_sub(1) as u32;
    let start_line = edit.start_line.min(last_line);
    let end_line = edit.end_line.min(last_line);
    let start_column =
        char_column_from_utf16(&buffer.line_text(start_line as usize), edit.start_character);
    let end_column =
        char_column_from_utf16(&buffer.line_text(end_line as usize), edit.end_character);
    let start = buffer.point_to_char(Point::new(start_line, start_column));
    let end = buffer.point_to_char(Point::new(end_line, end_column));
    if end < start {
        return Err(format!(
            "range end precedes start at line {}",
            edit.start_line + 1
        ));
    }
    Ok((start, end))
}

fn build_lsp_transaction(
    buffer: &TextBuffer,
    edits: &[LspTextEdit],
) -> Result<Transaction, String> {
    if edits.is_empty() {
        return Ok(Transaction::from_edits(Vec::new()));
    }
    let mut ranges = Vec::with_capacity(edits.len());
    for edit in edits {
        let (start, end) = lsp_text_edit_range(buffer, edit)?;
        ranges.push((start, end, edit));
    }
    ranges.sort_by_key(|(start, end, _)| (*start, *end));
    for pair in ranges.windows(2) {
        if pair[0].1 > pair[1].0 {
            return Err("overlapping text edits are not supported".into());
        }
    }
    let core_edits = ranges
        .into_iter()
        .map(|(start, end, edit)| {
            Edit::replace(
                start,
                end,
                buffer.text_range(start..end),
                edit.new_text.clone(),
            )
        })
        .collect();
    Ok(Transaction::from_edits(core_edits))
}

fn completion_range_offsets(
    buffer: &TextBuffer,
    range: CompletionEditRange,
) -> Result<(usize, usize), String> {
    lsp_text_edit_range(
        buffer,
        &LspTextEdit {
            start_line: range.start_line,
            start_character: range.start_character,
            end_line: range.end_line,
            end_character: range.end_character,
            new_text: String::new(),
        },
    )
}

fn completion_primary_range(
    buffer: &TextBuffer,
    cursor_offset: usize,
    prefix_chars: usize,
    item: &crate::lsp_client::CompletionItem,
) -> Result<(usize, usize), String> {
    if let Some(replace_range) = item.replace_range {
        let replace = completion_range_offsets(buffer, replace_range)?;
        if prefix_chars > 0 && replace.0 <= cursor_offset && cursor_offset <= replace.1 {
            return Ok(replace);
        }
        if let Some(insert_range) = item.insert_range {
            return completion_range_offsets(buffer, insert_range);
        }
        return Ok(replace);
    }
    if let Some(edit_range) = item.edit_range {
        return completion_range_offsets(buffer, edit_range);
    }
    Ok((cursor_offset.saturating_sub(prefix_chars), cursor_offset))
}

/// Translate a character offset across transaction edits that use pre-edit
/// coordinates. `is_end` gives a right boundary affinity so a selection over a
/// replaced range expands to cover the inserted text.
fn translate_snippet_offset(position: usize, is_end: bool, edits: &[Edit]) -> usize {
    let mut delta_before = 0isize;
    for edit in edits {
        let old_len = edit.end.saturating_sub(edit.start) as isize;
        let new_len = edit.new_text.chars().count() as isize;
        let delta = new_len - old_len;
        if position < edit.start {
            return (position as isize + delta_before).max(0) as usize;
        }
        if position > edit.end {
            delta_before += delta;
            continue;
        }
        if edit.start == edit.end {
            let mapped = position as isize + delta_before + if is_end { new_len } else { 0 };
            return mapped.max(0) as usize;
        }
        if position == edit.start {
            let mapped = position as isize + delta_before + if is_end { new_len } else { 0 };
            return mapped.max(0) as usize;
        }
        if position == edit.end {
            // `edit.end` is the right boundary of the replaced range: both
            // start and end affinities land after the inserted text.
            let mapped = position as isize + delta_before + delta;
            return mapped.max(0) as usize;
        }
        return (edit.start as isize + delta_before + new_len).max(0) as usize;
    }
    (position as isize + delta_before).max(0) as usize
}

/// Map a half-open snippet range through one transaction, clamping both ends
/// to the post-transaction buffer and normalizing inverted ranges.
fn map_snippet_range(start: usize, end: usize, edits: &[Edit], max: usize) -> (usize, usize) {
    let mapped_start = translate_snippet_offset(start, false, edits).min(max);
    let mapped_end = translate_snippet_offset(end, true, edits).min(max);
    if mapped_end < mapped_start {
        (mapped_end, mapped_start)
    } else {
        (mapped_start, mapped_end)
    }
}

/// Map a range that is disjoint from the edits (a sibling tabstop, a mirror,
/// or a caret). Text inserted at a range's end stays outside it while text
/// inserted at its start pushes the range right.
fn map_external_snippet_range(
    start: usize,
    end: usize,
    edits: &[Edit],
    max: usize,
) -> (usize, usize) {
    let clamp = |value: isize| value.clamp(0, max as isize) as usize;
    let mut prior = 0isize;
    for edit in edits {
        let delta = edit.delta();
        let new_len = edit.new_text.chars().count() as isize;
        if start == end {
            if start < edit.start {
                let mapped = clamp(start as isize + prior);
                return (mapped, mapped);
            }
            if start >= edit.end {
                prior += delta;
                continue;
            }
            let mapped = clamp(edit.start as isize + prior + new_len);
            return (mapped, mapped);
        }
        if end <= edit.start {
            return (clamp(start as isize + prior), clamp(end as isize + prior));
        }
        if start >= edit.end {
            prior += delta;
            continue;
        }
        // Ranges that overlap an edit are expected to use the affinity mapper;
        // this branch keeps the result monotonic for defensive callers.
        let new_start = if start <= edit.start {
            clamp(start as isize + prior)
        } else {
            clamp(edit.start as isize + prior + new_len)
        };
        let new_end = if end >= edit.end {
            clamp(end as isize + prior + delta)
        } else {
            clamp(edit.start as isize + prior + new_len)
        };
        return (new_start, new_end.max(new_start));
    }
    (clamp(start as isize + prior), clamp(end as isize + prior))
}

/// Translate an offset from post-edit coordinates back to pre-edit
/// coordinates. Used to fold mirrored placeholder edits into one transaction.
fn translate_post_snippet_offset(position: usize, is_end: bool, edits: &[Edit]) -> usize {
    let mut shift = 0isize;
    for edit in edits {
        let new_start = (edit.start as isize + shift).max(0) as usize;
        let new_len = edit.new_text.chars().count();
        let new_end = new_start + new_len;
        if position < new_start {
            return (position as isize - shift).max(0) as usize;
        }
        if position > new_end {
            shift += edit.delta();
            continue;
        }
        if new_start == new_end {
            return if is_end { edit.end } else { edit.start };
        }
        if position == new_start {
            return edit.start;
        }
        if position == new_end {
            return edit.end;
        }
        return if is_end { edit.end } else { edit.start };
    }
    (position as isize - shift).max(0) as usize
}

/// Build one atomic transaction for the primary completion replacement plus
/// server-provided same-document `additionalTextEdits`, returning the caret
/// offset after the primary insertion in the resulting document.
fn build_completion_transaction(
    buffer: &TextBuffer,
    prefix_start: usize,
    cursor_offset: usize,
    insert_text: &str,
    additional_edits: &[LspTextEdit],
) -> Result<(Transaction, usize), String> {
    if prefix_start > cursor_offset {
        return Err("completion prefix starts after the caret".into());
    }
    let mut planned = Vec::with_capacity(additional_edits.len() + 1);
    for edit in additional_edits {
        let (start, end) = lsp_text_edit_range(buffer, edit)?;
        planned.push((start, end, edit.new_text.clone(), false));
    }
    planned.push((prefix_start, cursor_offset, insert_text.to_string(), true));
    planned
        .sort_by_key(|(start, end, _, primary)| (*start, *end, if *primary { 0u8 } else { 1u8 }));
    for pair in planned.windows(2) {
        if pair[0].1 > pair[1].0 {
            return Err("overlapping completion edits are not supported".into());
        }
    }
    let mut shift = 0isize;
    let mut cursor_after = prefix_start + insert_text.chars().count();
    let mut edits = Vec::with_capacity(planned.len());
    for (start, end, new_text, primary) in planned {
        let new_start = (start as isize + shift).max(0) as usize;
        if primary {
            cursor_after = new_start + new_text.chars().count();
        }
        let old_text = buffer.text_range(start..end);
        shift += new_text.chars().count() as isize - old_text.chars().count() as isize;
        edits.push(Edit::replace(start, end, old_text, new_text));
    }
    Ok((Transaction::from_edits(edits), cursor_after))
}

#[derive(Debug, Clone, PartialEq)]
struct LspSelection {
    cache_key: String,
    language_id: String,
    name: String,
    /// `None` means the built-in rust-analyzer route.
    command: Option<PathBuf>,
    args: Vec<String>,
    env: BTreeMap<String, String>,
    initialization_options: Option<serde_json::Value>,
    root: PathBuf,
}

fn resolve_lsp_selection(
    workspace_root: &Path,
    path: &Path,
    registry: &LanguageServerRegistry,
) -> Option<LspSelection> {
    let language_id = language_for_path(path)?.to_string();
    if let Some(server) = registry.for_language(&language_id) {
        let workspace = workspace_root
            .canonicalize()
            .unwrap_or_else(|_| workspace_root.to_path_buf());
        let root = server.root_for_path(&workspace, path);
        let cache_key = if root == workspace {
            format!("config:{}", server.name)
        } else {
            format!("config:{}@{}", server.name, root.display())
        };
        return Some(LspSelection {
            cache_key,
            language_id,
            name: server.name.clone(),
            command: Some(server.command.clone()),
            args: server.args.clone(),
            env: server.env.clone(),
            initialization_options: server.initialization_options.clone(),
            root,
        });
    }
    if language_id.eq_ignore_ascii_case("rust") && workspace_root.join("Cargo.toml").is_file() {
        return Some(LspSelection {
            cache_key: "builtin:rust-analyzer".into(),
            language_id,
            name: "rust-analyzer".into(),
            command: None,
            args: Vec::new(),
            env: BTreeMap::new(),
            initialization_options: None,
            root: workspace_root
                .canonicalize()
                .unwrap_or_else(|_| workspace_root.to_path_buf()),
        });
    }
    None
}

fn start_lsp_manager(
    workspace_root: &Path,
    document_path: &Path,
    selection: &LspSelection,
) -> LspManager {
    if let Some(command) = &selection.command {
        LspManager::start_command_with_options(
            &selection.root,
            selection.name.clone(),
            command.clone(),
            selection.args.clone(),
            selection.env.clone(),
            selection.initialization_options.clone(),
        )
    } else {
        LspManager::start(workspace_root, document_path)
    }
}

/// 把路径规范化为绝对路径，便于标签页去重。
fn absolutize(path: PathBuf) -> PathBuf {
    let absolute = if path.is_absolute() {
        path
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    std::fs::canonicalize(&absolute).unwrap_or(absolute)
}

/// Build a view from a buffer and an already parsed syntax document.
pub(crate) fn build_view_with_document(
    buffer: &TextBuffer,
    document: rc_syntax::ParsedDocument,
) -> EditorView {
    let mut view = EditorView::new(buffer.snapshot(), document);
    view.set_visible_lines(100);
    view
}

/// 把 egui 的 `Key` 映射为字符（仅处理 ASCII 子集；中文由 IME 通道处理）。
fn key_to_char(key: egui::Key, shift: bool) -> Option<char> {
    use egui::Key;
    let lower = match key {
        Key::A => 'a',
        Key::B => 'b',
        Key::C => 'c',
        Key::D => 'd',
        Key::E => 'e',
        Key::F => 'f',
        Key::G => 'g',
        Key::H => 'h',
        Key::I => 'i',
        Key::J => 'j',
        Key::K => 'k',
        Key::L => 'l',
        Key::M => 'm',
        Key::N => 'n',
        Key::O => 'o',
        Key::P => 'p',
        Key::Q => 'q',
        Key::R => 'r',
        Key::S => 's',
        Key::T => 't',
        Key::U => 'u',
        Key::V => 'v',
        Key::W => 'w',
        Key::X => 'x',
        Key::Y => 'y',
        Key::Z => 'z',
        Key::Num0 => '0',
        Key::Num1 => '1',
        Key::Num2 => '2',
        Key::Num3 => '3',
        Key::Num4 => '4',
        Key::Num5 => '5',
        Key::Num6 => '6',
        Key::Num7 => '7',
        Key::Num8 => '8',
        Key::Num9 => '9',
        Key::Space => ' ',
        Key::Comma => ',',
        Key::Period => '.',
        Key::Semicolon => ';',
        Key::Colon => ':',
        Key::Minus => '-',
        Key::Equals => '=',
        Key::Slash => '/',
        Key::Backslash => '\\',
        Key::Quote => '\'',
        Key::Backtick => '`',
        Key::OpenBracket => '[',
        Key::CloseBracket => ']',
        Key::OpenCurlyBracket => '{',
        Key::CloseCurlyBracket => '}',
        _ => return None,
    };

    if !shift {
        return Some(lower);
    }
    // Shift 组合：字母大写、数字变符号（常用子集）
    Some(match lower {
        'a'..='z' => lower.to_ascii_uppercase(),
        '1' => '!',
        '2' => '@',
        '3' => '#',
        '4' => '$',
        '5' => '%',
        '6' => '^',
        '7' => '&',
        '8' => '*',
        '9' => '(',
        '0' => ')',
        '-' => '_',
        '=' => '+',
        '[' => '{',
        ']' => '}',
        '\\' => '|',
        ';' => ':',
        '\'' => '"',
        '`' => '~',
        ',' => '<',
        '.' => '>',
        '/' => '?',
        other => other,
    })
}

/// 把 `rc_ui::Color` 转换为 egui 颜色。
trait IntoColor32 {
    fn into_color32(self) -> Color32;
}

impl IntoColor32 for rc_ui::Color {
    fn into_color32(self) -> Color32 {
        Color32::from_rgba_unmultiplied(self.r, self.g, self.b, self.a)
    }
}

/// 启动编辑器窗口。
pub fn run(path: PathBuf) -> Result<(), eframe::Error> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_decorations(false)
            .with_inner_size([1280.0, 800.0])
            .with_maximized(true)
            .with_min_inner_size([900.0, 560.0])
            .with_title(format!("RustCode — {}", path.display())),
        ..Default::default()
    };

    eframe::run_native(
        "RustCode",
        options,
        Box::new(move |cc| {
            shell::configure_style(&cc.egui_ctx);
            let mut app = EditorApp::new(path);
            app.enable_workspace_state_persistence();
            Ok(Box::new(app))
        }),
    )
}

struct PerfWorkspace {
    root: PathBuf,
}

impl PerfWorkspace {
    fn create() -> Result<Self, String> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default();
        let root = std::env::temp_dir().join(format!(
            "rustcode-interactive-perf-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).map_err(|error| error.to_string())?;
        Ok(Self { root })
    }
}

impl Drop for PerfWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn perf_input(events: Vec<egui::Event>) -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1280.0, 800.0),
        )),
        events,
        ..Default::default()
    }
}

fn perf_key_event(key: egui::Key) -> egui::Event {
    egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }
}

fn perf_percentile(samples: &[Duration], fraction: f64) -> Duration {
    if samples.is_empty() {
        return Duration::ZERO;
    }
    let mut sorted = samples.to_vec();
    sorted.sort();
    let index =
        ((sorted.len().saturating_sub(1) as f64) * fraction.clamp(0.0, 1.0)).round() as usize;
    sorted[index.min(sorted.len() - 1)]
}

fn latency_report(
    name: &'static str,
    iterations: usize,
    samples: &[Duration],
) -> serde_json::Value {
    let total: Duration = samples.iter().copied().sum();
    let iterations = iterations.max(1);
    let ms = |duration: Duration| duration.as_secs_f64() * 1000.0;
    serde_json::json!({
        "name": name,
        "iterations": iterations,
        "totalMs": ms(total),
        "meanMs": ms(total) / iterations as f64,
        "p50Ms": ms(perf_percentile(samples, 0.50)),
        "p95Ms": ms(perf_percentile(samples, 0.95)),
        "p99Ms": ms(perf_percentile(samples, 0.99)),
        "maxMs": ms(perf_percentile(samples, 1.0)),
        "opsPerSecond": if total.is_zero() { 0.0 } else { iterations as f64 / total.as_secs_f64() },
    })
}

struct TypingBenchOutcome {
    samples: Vec<Duration>,
    inserted_chars: usize,
    outline_flush: Option<Duration>,
    outline_worker: Option<Duration>,
    outline_symbols: usize,
    syntax_engine: &'static str,
    incremental_reparses: usize,
}

fn run_typing_benchmark(
    path: PathBuf,
    cursor_line: u32,
    iterations: usize,
    full_syntax_reparse: bool,
) -> Result<TypingBenchOutcome, String> {
    let mut app = EditorApp::new(path.clone());
    app.benchmark_full_syntax_reparse = full_syntax_reparse;
    app.document.cursor = Point::new(cursor_line, 0);
    app.document.anchor = app.document.cursor;
    app.document.view.set_cursor(app.document.cursor);
    app.ensure_cursor_visible = true;
    let ctx = egui::Context::default();
    shell::configure_style(&ctx);
    ctx.memory_mut(|memory| memory.request_focus(editor_id()));
    for _ in 0..4 {
        let mut output = ctx.run_ui(perf_input(Vec::new()), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        output.textures_delta.clear();
    }
    for _ in 0..4 {
        let mut output = ctx.run_ui(perf_input(vec![perf_key_event(egui::Key::X)]), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        output.textures_delta.clear();
    }
    let before_chars = app.document.buffer.len_chars();
    let mut samples = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let started = Instant::now();
        let mut output = ctx.run_ui(perf_input(vec![perf_key_event(egui::Key::X)]), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        let elapsed = started.elapsed();
        output.textures_delta.clear();
        samples.push(elapsed);
    }
    let inserted_chars = app.document.buffer.len_chars().saturating_sub(before_chars);
    if inserted_chars != iterations {
        return Err(format!(
            "typing benchmark `{}` applied {inserted_chars}/{iterations} synthetic key events",
            path.display()
        ));
    }
    // Trigger one due refresh: measure the UI dispatch frame separately from the
    // background worker completion time so debounce cannot hide outline cost.
    let mut outline_worker = None;
    let outline_flush = if app.outline_refresh_due.is_some() {
        app.outline_refresh_due = Some(Instant::now() - Duration::from_millis(1));
        let started = Instant::now();
        let mut output = ctx.run_ui(perf_input(Vec::new()), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        let dispatch_elapsed = started.elapsed();
        output.textures_delta.clear();
        let deadline = started + Duration::from_secs(5);
        loop {
            app.poll_outline_worker();
            if !app.outline_worker_active()
                && app.outline_applied_generation == app.outline_generation
            {
                break;
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "background outline refresh timed out for `{}`",
                    path.display()
                ));
            }
            std::thread::sleep(Duration::from_micros(200));
        }
        outline_worker = Some(started.elapsed());
        Some(dispatch_elapsed)
    } else {
        None
    };
    if app.outline_refresh_due.is_some()
        || app.outline_worker_active()
        || app.outline_applied_generation != app.outline_generation
    {
        return Err(format!(
            "outline refresh did not complete for `{}`",
            path.display()
        ));
    }
    Ok(TypingBenchOutcome {
        samples,
        inserted_chars,
        outline_flush,
        outline_worker,
        outline_symbols: app.outline_symbols.len(),
        syntax_engine: app.document.syntax.engine_name(),
        incremental_reparses: app.document.syntax.incremental_reparses(),
    })
}

/// Headless CPU-side interactive latency benchmark.
///
/// Measures synthetic key input and wheel-scroll input through the real egui
/// workbench render path. It excludes OS event-loop wakeup, display present
/// time and GPU synchronization, so results are not a cross-editor desktop
/// input-latency ranking on their own.
pub fn run_interactive_benchmarks(iterations: usize) -> Result<serde_json::Value, String> {
    run_interactive_benchmarks_with_mode(iterations, true)
}

/// Run the interactive benchmark in incremental mode or the full-reparse A/B baseline.
pub fn run_interactive_benchmarks_with_mode(
    iterations: usize,
    incremental_syntax: bool,
) -> Result<serde_json::Value, String> {
    let iterations = iterations.clamp(1, 2_000);
    let workspace = PerfWorkspace::create()?;
    let typing_path = workspace.root.join("typing.txt");
    let rust_typing_path = workspace.root.join("typing.rs");
    let scroll_path = workspace.root.join("scroll.txt");
    let typing_source = (0..2_000)
        .map(|i| format!("line {i:05}: the quick brown fox jumps over the lazy dog 0123456789\n"))
        .collect::<String>();
    let rust_typing_source = (0..2_000)
        .map(|i| {
            format!(
                "pub fn generated_{i:05}(value: usize) -> usize {{ value.wrapping_add({i}) }}\n"
            )
        })
        .collect::<String>();
    let scroll_source = (0..10_000)
        .map(|i| format!("line {i:05}: scroll virtualization row with stable text payload\n"))
        .collect::<String>();
    std::fs::write(&typing_path, typing_source).map_err(|error| error.to_string())?;
    std::fs::write(&rust_typing_path, rust_typing_source).map_err(|error| error.to_string())?;
    std::fs::write(&scroll_path, scroll_source).map_err(|error| error.to_string())?;

    // Typing: RawInput Key(X) -> editor input handling -> rope/syntax/outline -> full workbench frame.
    let typing = run_typing_benchmark(typing_path, 2_000, iterations, !incremental_syntax)?;
    let rust_typing =
        run_typing_benchmark(rust_typing_path, 2_000, iterations, !incremental_syntax)?;

    // Scrolling: pointer over editor + alternating mouse-wheel scroll frames on a 10k-line document.
    let mut scroll_app = EditorApp::new(scroll_path);
    let scroll_ctx = egui::Context::default();
    shell::configure_style(&scroll_ctx);
    scroll_ctx.memory_mut(|memory| memory.request_focus(editor_id()));
    let pointer = egui::pos2(700.0, 420.0);
    for _ in 0..4 {
        let mut output =
            scroll_ctx.run_ui(perf_input(vec![egui::Event::PointerMoved(pointer)]), |ui| {
                shell::render_workbench(&mut scroll_app, ui);
            });
        output.textures_delta.clear();
    }
    let mut scroll_samples = Vec::with_capacity(iterations);
    let mut max_scroll_offset = 0.0_f32;
    for iteration in 0..iterations {
        let direction = if (iteration / 10) % 2 == 0 {
            -90.0
        } else {
            90.0
        };
        let events = vec![
            egui::Event::PointerMoved(pointer),
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, direction),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
                modifiers: egui::Modifiers::NONE,
            },
        ];
        let started = Instant::now();
        let mut output = scroll_ctx.run_ui(perf_input(events), |ui| {
            shell::render_workbench(&mut scroll_app, ui);
        });
        let elapsed = started.elapsed();
        output.textures_delta.clear();
        max_scroll_offset = max_scroll_offset.max(scroll_app.editor_scroll_offset);
        scroll_samples.push(elapsed);
    }
    if max_scroll_offset <= 0.5 {
        return Err(format!(
            "scroll benchmark did not move the editor (max offset {max_scroll_offset:.2} px)"
        ));
    }
    let final_scroll_offset = scroll_app.editor_scroll_offset;
    drop(scroll_app);

    if rust_typing.syntax_engine != "tree-sitter" {
        return Err(format!(
            "Rust typing benchmark expected tree-sitter, got {}",
            rust_typing.syntax_engine
        ));
    }
    let expected_incremental_reparses = if incremental_syntax {
        iterations + 4
    } else {
        0
    };
    if rust_typing.incremental_reparses != expected_incremental_reparses {
        return Err(format!(
            "Rust typing benchmark reused the incremental tree {} times; expected {expected_incremental_reparses} (mode: {})",
            rust_typing.incremental_reparses,
            if incremental_syntax { "incremental" } else { "full-reparse-baseline" }
        ));
    }

    Ok(serde_json::json!({
        "schemaVersion": 1,
        "tool": "rustcode",
        "version": env!("CARGO_PKG_VERSION"),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "profile": if cfg!(debug_assertions) { "debug" } else { "release" },
        "syntaxEngine": rust_typing.syntax_engine,
        "syntaxMode": if incremental_syntax { "incremental-edit" } else { "full-reparse-baseline" },
        "viewport": { "width": 1280.0, "height": 800.0 },
        "scenarios": {
            "typingLines": 2_000,
            "typingInsertedChars": typing.inserted_chars,
            "typingOutlineFlushMs": typing.outline_flush.map(|duration| duration.as_secs_f64() * 1000.0),
            "typingOutlineWorkerMs": typing.outline_worker.map(|duration| duration.as_secs_f64() * 1000.0),
            "rustTypingLines": 2_000,
            "rustTypingFunctions": 2_000,
            "rustTypingInsertedChars": rust_typing.inserted_chars,
            "rustTypingOutlineFlushMs": rust_typing.outline_flush.map(|duration| duration.as_secs_f64() * 1000.0),
            "rustTypingOutlineWorkerMs": rust_typing.outline_worker.map(|duration| duration.as_secs_f64() * 1000.0),
            "rustTypingOutlineSymbolsAfterFlush": rust_typing.outline_symbols,
            "rustTypingIncrementalReparses": rust_typing.incremental_reparses,
            "scrollLines": 10_000,
            "scrollMaxOffsetPx": max_scroll_offset,
            "scrollFinalOffsetPx": final_scroll_offset,
        },
        "measurement": {
            "typing": "RawInput Key(X) -> handle_input -> buffer/syntax update -> full headless egui workbench frame for plain .txt and 2k-function .rs; both modes use the persistent tree-sitter engine, with syntaxMode=incremental-edit splicing only the changed range and full-reparse-baseline forcing a fresh parse per key; Outline is debounced onto a background worker (UI dispatch and completion recorded separately); excludes OS event wakeup and GPU present",
            "scroll": "RawInput PointerMoved + MouseWheel -> full headless egui workbench frame with row virtualization; excludes OS event wakeup and GPU present",
        },
        "results": [
            latency_report("ui/type-key-to-frame-2k-lines", iterations, &typing.samples),
            latency_report("ui/type-key-to-frame-rust-2k-functions", iterations, &rust_typing.samples),
            latency_report("ui/wheel-scroll-frame-10k-lines", iterations, &scroll_samples),
        ],
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_lsp_registry(json: &str) -> LanguageServerRegistry {
        LanguageServerRegistry::parse_layers(&[(PathBuf::from("test-lsp.json"), json.into())])
            .unwrap()
    }

    fn test_completion_item(label: &str, insert_text: &str) -> crate::lsp_client::CompletionItem {
        crate::lsp_client::CompletionItem {
            label: label.into(),
            detail: String::new(),
            insert_text: insert_text.into(),
            insert_text_format: 1,
            kind: 3,
            documentation: None,
            additional_edits: Vec::new(),
            command: None,
            edit_range: None,
            insert_range: None,
            replace_range: None,
            commit_characters: Vec::new(),
            raw: serde_json::Value::Null,
            resolve_attempted: false,
        }
    }

    #[test]
    fn lsp_selection_prefers_config_and_falls_back_to_builtin_rust() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-lsp-select-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
        let rust = root.join("main.rs");
        let python = root.join("main.py");
        let notes = root.join("notes.md");
        std::fs::write(&rust, "fn main() {}\n").unwrap();
        std::fs::write(&python, "print(1)\n").unwrap();
        std::fs::write(&notes, "# notes\n").unwrap();

        let configured = test_lsp_registry(
            r#"{"servers":{
                "pyright":{"command":"pyright-langserver","args":["--stdio"],"languageIds":["python"]},
                "custom-rust":{"command":"custom-rust-analyzer","args":["--stdio"],"languageIds":["rust"]}
            }}"#,
        );
        let python_selection = resolve_lsp_selection(&root, &python, &configured).unwrap();
        assert_eq!(python_selection.cache_key, "config:pyright");
        assert_eq!(python_selection.root, std::fs::canonicalize(&root).unwrap());
        assert_eq!(python_selection.language_id, "python");
        assert_eq!(
            python_selection.command,
            Some(PathBuf::from("pyright-langserver"))
        );
        let rust_selection = resolve_lsp_selection(&root, &rust, &configured).unwrap();
        assert_eq!(rust_selection.cache_key, "config:custom-rust");
        assert!(resolve_lsp_selection(&root, &notes, &configured).is_none());

        let empty = LanguageServerRegistry::default();
        let builtin = resolve_lsp_selection(&root, &rust, &empty).unwrap();
        assert_eq!(builtin.cache_key, "builtin:rust-analyzer");
        assert_eq!(builtin.language_id, "rust");
        assert!(builtin.command.is_none());
        assert!(resolve_lsp_selection(&root, &python, &empty).is_none());

        std::fs::remove_file(root.join("Cargo.toml")).unwrap();
        assert!(resolve_lsp_selection(&root, &rust, &empty).is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn switching_documents_reuses_per_language_lsp_managers() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-lsp-pool-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let python = root.join("main.py");
        let typescript = root.join("app.ts");
        let notes = root.join("notes.md");
        std::fs::write(&python, "print(1)\n").unwrap();
        std::fs::write(&typescript, "const value = 1;\n").unwrap();
        std::fs::write(&notes, "# notes\n").unwrap();
        let registry = test_lsp_registry(
            r#"{"servers":{
                "pyright":{"command":"definitely-missing-rustcode-pyright","args":["--stdio"],"languageIds":["python"]},
                "tsserver":{"command":"definitely-missing-rustcode-tsserver","args":["--stdio"],"languageIds":["typescript"]}
            }}"#,
        );

        let mut app = EditorApp::new_with_lsp_registry(python.clone(), registry);
        assert_eq!(app.lsp_active_key.as_deref(), Some("config:pyright"));
        assert_eq!(app.lsp_language_id.as_deref(), Some("python"));
        assert!(app.lsp_inactive.is_empty());

        app.open_path(typescript.clone());
        assert_eq!(app.lsp_active_key.as_deref(), Some("config:tsserver"));
        assert_eq!(app.lsp_language_id.as_deref(), Some("typescript"));
        assert!(app.lsp_inactive.contains_key("config:pyright"));
        assert_eq!(app.lsp_inactive.len(), 1);

        app.open_path(notes);
        assert!(app.lsp_active_key.is_none());
        assert_eq!(app.lsp_language_id.as_deref(), Some("markdown"));
        assert!(app.lsp_inactive.contains_key("config:pyright"));
        assert!(app.lsp_inactive.contains_key("config:tsserver"));
        assert_eq!(app.lsp_inactive.len(), 2);
        assert_eq!(app.lsp_diagnostic_sets().count(), 3);

        app.open_path(typescript);
        assert_eq!(app.lsp_active_key.as_deref(), Some("config:tsserver"));
        assert_eq!(app.lsp_language_id.as_deref(), Some("typescript"));
        assert!(app.lsp_inactive.contains_key("config:pyright"));
        assert!(!app.lsp_inactive.contains_key("config:tsserver"));
        assert_eq!(app.lsp_diagnostic_sets().count(), 2);

        app.open_path(python);
        assert_eq!(app.lsp_active_key.as_deref(), Some("config:pyright"));
        assert_eq!(app.lsp_language_id.as_deref(), Some("python"));
        assert!(app.lsp_inactive.contains_key("config:tsserver"));
        assert!(!app.lsp_inactive.contains_key("config:pyright"));

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn rust_edits_reuse_incremental_syntax_tree_and_fallback_on_multi_edit() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-incremental-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("main.rs");
        std::fs::write(&path, "fn main() {}\n").unwrap();
        let mut app = EditorApp::new(path);
        let engine = app.document.syntax.engine_name();
        assert_eq!(engine, rc_syntax::engine_name_for("rust"));
        let before = app.document.syntax.incremental_reparses();

        app.document.cursor = Point::new(0, 11);
        app.document.anchor = app.document.cursor;
        app.insert_text("let x = 1; ");
        let after_insert = app.document.syntax.incremental_reparses();
        if engine == "tree-sitter" {
            assert_eq!(after_insert, before + 1);
        }
        assert!(app.document.buffer.to_string().contains("let x = 1;"));

        let ctx = egui::Context::default();
        app.execute_command("edit.undo", &ctx);
        assert_eq!(app.document.buffer.to_string(), "fn main() {}\n");
        let after_undo = app.document.syntax.incremental_reparses();
        if engine == "tree-sitter" {
            assert_eq!(after_undo, before + 2);
        }

        app.document.cursor = Point::ZERO;
        app.document.anchor = Point::ZERO;
        app.document.extra_selections = vec![(4, 4)];
        app.insert_text("Z");
        assert_eq!(
            app.document.syntax.incremental_reparses(),
            after_undo,
            "multi-cursor fallback must rebuild without counting an incremental reparse"
        );
        assert_eq!(app.document.buffer.to_string().matches('Z').count(), 2);
        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn key_mapping_handles_ascii_subset() {
        assert_eq!(key_to_char(egui::Key::A, false), Some('a'));
        assert_eq!(key_to_char(egui::Key::A, true), Some('A'));
        assert_eq!(key_to_char(egui::Key::Num1, true), Some('!'));
        assert_eq!(key_to_char(egui::Key::Space, false), Some(' '));
    }

    #[test]
    fn line_job_contains_all_spans() {
        let line = rc_ui::Line {
            number: 1,
            spans: vec![rc_ui::StyledSpan::new("fn", rc_ui::Style::default())],
            is_cursor_line: true,
        };
        let job = build_line_job(&line, &Theme::dark_default(), DEFAULT_FONT_SIZE);
        assert_eq!(job.text, "fn");
    }

    #[test]
    fn semantic_overlays_split_syntax_spans_with_utf16_columns() {
        let base_style = rc_ui::Style {
            fg: Some(rc_ui::Color::WHITE),
            ..Default::default()
        };
        let line = rc_ui::Line {
            number: 1,
            spans: vec![rc_ui::StyledSpan::new("let 😀value = foo();", base_style)],
            is_cursor_line: false,
        };
        let legend = SemanticTokensLegend {
            token_types: vec!["variable".into(), "function".into()],
            token_modifiers: vec!["deprecated".into()],
        };
        let tokens = vec![
            SemanticToken {
                start_utf16: 6,
                length_utf16: 5,
                token_type: 0,
                modifiers: 0,
            },
            SemanticToken {
                start_utf16: 14,
                length_utf16: 3,
                token_type: 1,
                modifiers: 1,
            },
        ];
        let overlays = semantic_overlay_spans(&line, &tokens, &legend);
        assert_eq!(
            overlays
                .iter()
                .map(|span| (span.start, span.end))
                .collect::<Vec<_>>(),
            vec![(5, 10), (13, 16)]
        );
        let job = build_line_job_with_semantic_overlays(
            &line,
            &Theme::dark_default(),
            DEFAULT_FONT_SIZE,
            &overlays,
        );
        assert_eq!(job.text, "let 😀value = foo();");
        let colored_section = |text: &str, color: Color32| {
            job.sections.iter().any(|section| {
                job.text
                    .get(section.byte_range.start.0..section.byte_range.end.0)
                    == Some(text)
                    && section.format.color == color
            })
        };
        assert!(colored_section(
            "value",
            Color32::from_rgb(0x9c, 0xdc, 0xfe)
        ));
        assert!(colored_section("foo", Color32::from_rgb(0xdc, 0xdc, 0xaa)));
    }

    #[test]
    fn bracket_pairs_keep_cursor_in_middle() {
        let dir = std::env::temp_dir().join(format!("rc-gui-pair-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("pair.txt");
        std::fs::write(&path, "abc\n").unwrap();

        let mut app = EditorApp::new(path);
        app.insert_pair('(', ')');
        assert_eq!(app.document.buffer.to_string(), "()abc\n");
        assert_eq!(app.document.cursor, Point::new(0, 1));
        assert!(!app.has_selection());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn closing_pair_overtypes_instead_of_duplicating() {
        let dir = std::env::temp_dir().join(format!("rc-gui-close-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("pair.txt");
        std::fs::write(&path, "abc\n").unwrap();

        let mut app = EditorApp::new(path);
        app.type_char('(');
        app.type_char(')');
        assert_eq!(app.document.buffer.to_string(), "()abc\n");
        assert_eq!(app.document.cursor, Point::new(0, 2));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pair_wraps_existing_selection() {
        let dir = std::env::temp_dir().join(format!("rc-gui-wrap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("wrap.txt");
        std::fs::write(&path, "abc\n").unwrap();

        let mut app = EditorApp::new(path);
        app.document.anchor = Point::new(0, 0);
        app.document.cursor = Point::new(0, 3);
        app.insert_pair('[', ']');
        assert_eq!(app.document.buffer.to_string(), "[abc]\n");
        assert_eq!(app.document.anchor, Point::new(0, 1));
        assert_eq!(app.document.cursor, Point::new(0, 4));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn horizontal_cursor_crosses_lines() {
        let dir = std::env::temp_dir().join(format!("rc-gui-lines-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("lines.txt");
        std::fs::write(&path, "ab\ncd\n").unwrap();

        let mut app = EditorApp::new(path);
        app.document.cursor = Point::new(0, 2);
        app.move_cursor(1, 0, false);
        assert_eq!(app.document.cursor, Point::new(1, 0));
        app.move_cursor(-1, 0, false);
        assert_eq!(app.document.cursor, Point::new(0, 2));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn workspace_settings_change_font_tabs_and_line_numbers() {
        let root = std::env::temp_dir().join(format!("rc-gui-settings-{}", std::process::id()));
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join(".rustcode")).unwrap();
        std::fs::write(
            root.join(".rustcode/settings.json"),
            r#"{"editor":{"fontSize":20,"tabSize":2,"insertSpaces":true,"lineNumbers":false}}"#,
        )
        .unwrap();
        let path = root.join("main.rs");
        std::fs::write(&path, "fn main() {}").unwrap();

        let app = EditorApp::new(path);
        assert_eq!(app.font_size(), 20.0);
        assert_eq!(app.tab_stop(), "  ");
        assert!(!app.show_line_numbers);

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn workspace_keybinding_overrides_command_resolution() {
        let root = std::env::temp_dir().join(format!("rc-gui-keys-{}", std::process::id()));
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join(".rustcode")).unwrap();
        std::fs::write(
            root.join(".rustcode/keybindings.json"),
            r#"[{"key":"ctrl+alt+k","command":"workbench.action.quickOpen"}]"#,
        )
        .unwrap();
        let path = root.join("main.rs");
        std::fs::write(&path, "fn main() {}").unwrap();

        let app = EditorApp::new(path);
        let modifiers = egui::Modifiers {
            ctrl: true,
            alt: true,
            ..Default::default()
        };
        assert_eq!(
            app.keybinding_command(egui::Key::K, &modifiers).as_deref(),
            Some("workbench.action.quickOpen")
        );

        let _ = std::fs::remove_dir_all(root);
    }

    struct HoldingReader {
        gate: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    }

    impl std::io::Read for HoldingReader {
        fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            let (lock, cvar) = &*self.gate;
            let mut closed = lock.lock().unwrap();
            while !*closed {
                closed = cvar.wait(closed).unwrap();
            }
            Ok(0)
        }
    }

    #[test]
    fn prelaunch_task_runs_before_debug_and_postdebug_task_runs_after_exit() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-debug-prepost-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join(".vscode")).unwrap();
        std::fs::create_dir_all(root.join(".rustcode")).unwrap();
        let (prepare_command, prepare_args, cleanup_command, cleanup_args) = if cfg!(windows) {
            (
                "cmd.exe",
                vec!["/D", "/C", "echo prepare-ok"],
                "cmd.exe",
                vec!["/D", "/C", "echo cleanup-ok"],
            )
        } else {
            (
                "/bin/echo",
                vec!["prepare-ok"],
                "/bin/echo",
                vec!["cleanup-ok"],
            )
        };
        let tasks = serde_json::json!({
            "version": "2.0.0",
            "tasks": [
                {
                    "label": "prepare-debug",
                    "type": "process",
                    "command": prepare_command,
                    "args": prepare_args,
                    "presentation": {"echo": true, "clear": true}
                },
                {
                    "label": "cleanup-debug",
                    "type": "process",
                    "command": cleanup_command,
                    "args": cleanup_args,
                    "presentation": {"echo": true, "clear": true}
                }
            ]
        });
        std::fs::write(
            root.join(".rustcode/tasks.json"),
            serde_json::to_string_pretty(&tasks).unwrap(),
        )
        .unwrap();
        let adapter = if cfg!(windows) {
            serde_json::json!({"command": "cmd.exe", "args": ["/D", "/C", "exit", "0"]})
        } else {
            serde_json::json!({"command": "/bin/true"})
        };
        let launch = serde_json::json!({
            "version": "0.2.0",
            "configurations": [{
                "name": "prepost-demo",
                "type": "fake",
                "request": "launch",
                "debugAdapter": adapter,
                "preLaunchTask": "prepare-debug",
                "postDebugTask": "cleanup-debug"
            }]
        });
        std::fs::write(
            root.join(".vscode/launch.json"),
            serde_json::to_string_pretty(&launch).unwrap(),
        )
        .unwrap();
        let file = root.join("main.txt");
        std::fs::write(&file, "demo\n").unwrap();
        let mut app = EditorApp::new(file);
        app.continue_or_start_debug();
        assert!(app.pending_debug_start.is_some());
        assert!(app.debug.session().is_none());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            app.poll_tasks();
            app.poll_debug();
            if app.pending_debug_start.is_none() && app.debug.session().is_some() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "preLaunchTask did not launch debug: {} / {:?}",
                app.status,
                app.task_outputs
                    .get("prepare-debug")
                    .map(|o| (&o.text, &o.status))
            );
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        assert!(app.task_outputs["prepare-debug"]
            .text
            .contains("prepare-ok"));
        assert_eq!(app.task_outputs["prepare-debug"].exit_code, Some(0));
        assert_eq!(app.sidebar_view, SidebarView::Debug);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            app.poll_debug();
            app.poll_tasks();
            let cleanup_done = app
                .task_outputs
                .get("cleanup-debug")
                .is_some_and(|output| !output.running && output.exit_code == Some(0));
            if cleanup_done {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "postDebugTask did not run after fake adapter exit: {} debug={:?}",
                app.status,
                app.debug.state()
            );
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        assert!(app.task_outputs["cleanup-debug"]
            .text
            .contains("cleanup-ok"));

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn failed_prelaunch_task_prevents_debug_session_start() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-debug-prelaunch-fail-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join(".vscode")).unwrap();
        std::fs::create_dir_all(root.join(".rustcode")).unwrap();
        let (command, args) = if cfg!(windows) {
            ("cmd.exe", vec!["/D", "/C", "exit", "7"])
        } else {
            ("/bin/sh", vec!["-c", "exit 7"])
        };
        std::fs::write(
            root.join(".rustcode/tasks.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "version": "2.0.0",
                "tasks": [{
                    "label": "failing-prepare",
                    "type": "process",
                    "command": command,
                    "args": args,
                    "presentation": {"echo": false}
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        let adapter = if cfg!(windows) {
            serde_json::json!({"command": "cmd.exe", "args": ["/D", "/C", "exit", "0"]})
        } else {
            serde_json::json!({"command": "/bin/true"})
        };
        std::fs::write(
            root.join(".vscode/launch.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "version": "0.2.0",
                "configurations": [{
                    "name": "must-not-start",
                    "type": "fake",
                    "request": "launch",
                    "debugAdapter": adapter,
                    "preLaunchTask": "failing-prepare"
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        let file = root.join("main.txt");
        std::fs::write(&file, "demo\n").unwrap();
        let mut app = EditorApp::new(file);
        app.continue_or_start_debug();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            app.poll_tasks();
            app.poll_debug();
            if app.pending_debug_start.is_none() && app.task_outputs.contains_key("failing-prepare")
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "failing preLaunchTask timed out"
            );
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        assert!(app.debug.session().is_none());
        assert!(app.status.contains("preLaunchTask"), "{}", app.status);
        assert!(app.status.contains("failing-prepare"), "{}", app.status);

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn debug_sidebar_console_breakpoints_toolbar_and_keybindings_render_headlessly() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-debug-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join(".vscode")).unwrap();
        std::fs::write(
            root.join(".vscode/launch.json"),
            r#"{
                "version": "0.2.0",
                "configurations": [{
                    "name": "Run debug demo",
                    "type": "fake",
                    "request": "launch",
                    "program": "${workspaceFolder}/demo",
                    "debugAdapter": "fake-dap"
                }]
            }"#,
        )
        .unwrap();
        let path = root.join("main.rs");
        std::fs::write(&path, "fn main() {\n    let answer = 42;\n}\n").unwrap();

        let mut app = EditorApp::new(path.clone());
        let canonical_path = app.document.path.clone();
        assert_eq!(app.debug.configurations.len(), 1);
        app.explorer_open = true;
        app.sidebar_view = SidebarView::Debug;
        app.document.cursor = Point::new(1, 4);
        app.toggle_debug_breakpoint_at_cursor();
        assert!(app.debug.has_breakpoint(&canonical_path, 2));
        assert!(app.debug.add_watch("answer + 1"));
        app.debug.watch_input = "frame".into();
        app.bottom_panel = Some(BottomPanelTab::DebugConsole);

        let default_modifiers = egui::Modifiers::default();
        assert_eq!(
            app.keybinding_command(egui::Key::F5, &default_modifiers)
                .as_deref(),
            Some("workbench.action.debug.start")
        );
        assert_eq!(
            app.keybinding_command(egui::Key::F9, &default_modifiers)
                .as_deref(),
            Some("workbench.action.debug.toggleBreakpoint")
        );
        assert_eq!(
            app.keybinding_command(egui::Key::F10, &default_modifiers)
                .as_deref(),
            Some("workbench.action.debug.stepOver")
        );
        assert_eq!(
            app.keybinding_command(egui::Key::F11, &default_modifiers)
                .as_deref(),
            Some("workbench.action.debug.stepInto")
        );
        let ctrl_shift = egui::Modifiers {
            ctrl: true,
            shift: true,
            ..Default::default()
        };
        assert_eq!(
            app.keybinding_command(egui::Key::F5, &ctrl_shift)
                .as_deref(),
            Some("workbench.action.debug.restart")
        );
        let shift = egui::Modifiers {
            shift: true,
            ..Default::default()
        };
        assert_eq!(
            app.keybinding_command(egui::Key::F11, &shift).as_deref(),
            Some("workbench.action.debug.stepOut")
        );
        assert_eq!(
            app.keybinding_command(egui::Key::F5, &shift).as_deref(),
            Some("workbench.action.debug.stop")
        );
        assert_eq!(
            app.keybinding_command(egui::Key::F6, &default_modifiers)
                .as_deref(),
            Some("workbench.action.debug.pause")
        );

        // Install an in-memory session so Starting-state controls, floating
        // toolbar, Variables, Call Stack and Debug Console render together.
        let gate = std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let service = rc_dap::DapService::from_streams(
            HoldingReader { gate: gate.clone() },
            std::io::sink(),
            "fake-dap",
            std::time::Duration::from_secs(5),
        );
        let config = app.debug.selected_configuration().unwrap().clone();
        app.debug.session = Some(rc_dap::DebugSession::from_service(
            service,
            config,
            rc_dap::BreakpointMap::new(),
        ));
        assert!(app.debug.is_active());

        let ctx = egui::Context::default();
        super::shell::configure_style(&ctx);
        let frame = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1440.0, 900.0),
            )),
            ..Default::default()
        };
        let mut rendered = ctx.run_ui(frame(), |ui| super::shell::render_workbench(&mut app, ui));
        rendered.textures_delta.clear();

        // A second in-memory session renders the compound/session selector and
        // active-session label in the Run and Debug view.
        let gate2 = std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let service2 = rc_dap::DapService::from_streams(
            HoldingReader {
                gate: gate2.clone(),
            },
            std::io::sink(),
            "fake-dap-2",
            std::time::Duration::from_secs(5),
        );
        let mut config2 = app.debug.selected_configuration().unwrap().clone();
        config2.name = "Second Session".into();
        let secondary =
            rc_dap::DebugSession::from_service(service2, config2, rc_dap::BreakpointMap::new());
        app.debug
            .set_secondary_sessions_for_test(vec![secondary], Some("Pair"), true);
        assert_eq!(app.debug.session_count(), 2);
        let mut rendered = ctx.run_ui(frame(), |ui| super::shell::render_workbench(&mut app, ui));
        rendered.textures_delta.clear();
        let shapes = format!("{:?}", rendered.shapes);
        assert!(
            shapes.contains("复合配置"),
            "compound label missing: {shapes}"
        );
        assert!(shapes.contains("Pair"), "compound name missing: {shapes}");
        assert!(app.debug.select_session(1));
        app.debug.select_session(0);

        app.debug.variables_open = false;
        app.debug.watch_open = false;
        app.debug.call_stack_open = false;
        app.debug.breakpoints_open = false;
        let mut rendered = ctx.run_ui(frame(), |ui| super::shell::render_workbench(&mut app, ui));
        rendered.textures_delta.clear();
        assert!(app.debug.has_breakpoint(&canonical_path, 2));

        assert!(app.debug.open_breakpoint_editor(&canonical_path, 2));
        app.debug.breakpoint_editor.as_mut().unwrap().condition = "answer == 42".into();
        let mut rendered = ctx.run_ui(frame(), |ui| super::shell::render_workbench(&mut app, ui));
        rendered.textures_delta.clear();
        assert!(app.debug.save_breakpoint_editor());
        assert_eq!(
            app.debug
                .breakpoint(&canonical_path, 2)
                .and_then(|breakpoint| breakpoint.condition.as_deref()),
            Some("answer == 42")
        );
        let mut rendered = ctx.run_ui(frame(), |ui| super::shell::render_workbench(&mut app, ui));
        rendered.textures_delta.clear();

        let (lock, cvar) = &*gate;
        *lock.lock().unwrap() = true;
        cvar.notify_all();
        let (lock, cvar) = &*gate2;
        *lock.lock().unwrap() = true;
        cvar.notify_all();
        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn workbench_shell_renders_headlessly_with_search_sidebar() {
        let root = std::env::temp_dir().join(format!("rc-gui-shell-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("sample.rs");
        std::fs::write(&path, "fn needle() {}\n").unwrap();

        let mut app = EditorApp::new(path);
        app.sidebar_view = SidebarView::Search;
        app.workspace_search.query = "needle".into();
        app.workspace_search.start(&app.workspace_root);
        assert!(app
            .workspace_search
            .wait_for_results(std::time::Duration::from_secs(3)));
        assert_eq!(app.workspace_search.results.len(), 1);

        let ctx = egui::Context::default();
        super::shell::configure_style(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1440.0, 900.0),
            )),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| super::shell::render_workbench(&mut app, ui));
        output.textures_delta.clear();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn build_task_runs_and_bottom_panels_render_headlessly() {
        let root = std::env::temp_dir().join(format!("rc-gui-tasks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".rustcode")).unwrap();
        std::fs::write(
            root.join(".rustcode/tasks.json"),
            r#"{
                "version": "2.0.0",
                "tasks": [
                    {
                        "label": "prepare demo",
                        "type": "shell",
                        "command": "echo prepare-ok",
                        "presentation": { "echo": true, "clear": true }
                    },
                    {
                        "label": "build demo",
                        "type": "shell",
                        "command": "echo task-panel-ok; echo 'src/main.rs:3:2: warning: task warning'",
                        "dependsOn": ["prepare demo"],
                        "dependsOrder": "sequence",
                        "problemMatcher": "$gcc",
                        "group": { "kind": "build", "isDefault": true },
                        "presentation": { "echo": true, "clear": true }
                    }
                ]
            }"#,
        )
        .unwrap();
        let path = root.join("main.rs");
        std::fs::write(&path, "fn main() {}\n").unwrap();

        let mut app = EditorApp::new(path);
        assert_eq!(app.workspace_tasks.len(), 2);
        app.run_build_task();
        assert_eq!(app.bottom_panel, Some(BottomPanelTab::Output));

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(12);
        loop {
            app.poll_tasks();
            let finished = app.task_plan.is_none()
                && app.running_tasks.is_empty()
                && app
                    .task_outputs
                    .get("build demo")
                    .is_some_and(|output| !output.running);
            if finished {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "task plan did not finish: plan={:?}, outputs={:?}",
                app.task_plan,
                app.task_outputs
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let output = &app.task_outputs["build demo"];
        assert!(
            output.text.contains("task-panel-ok"),
            "output={:?}",
            output.text
        );
        assert_eq!(output.exit_code, Some(0));
        assert!(!output.running);
        assert!(app.task_plan.is_none());
        assert!(app.task_outputs["prepare demo"].text.contains("prepare-ok"));
        let task_diagnostics = app
            .task_problems
            .get("build demo")
            .unwrap_or_else(|| panic!("task problem: outputs={:?}", app.task_outputs));
        assert_eq!(task_diagnostics.len(), 1);
        assert_eq!(
            task_diagnostics[0].path,
            app.workspace_root.join("src").join("main.rs")
        );
        assert_eq!(task_diagnostics[0].line, 2);
        assert_eq!(task_diagnostics[0].column, 1);
        assert_eq!(
            task_diagnostics[0].severity,
            rc_tasks::TaskDiagnosticSeverity::Warning
        );
        assert!(task_diagnostics[0].message.contains("task warning"));

        let ctx = egui::Context::default();
        super::shell::configure_style(&ctx);
        let frame = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1440.0, 900.0),
            )),
            ..Default::default()
        };
        let mut rendered = ctx.run_ui(frame(), |ui| super::shell::render_workbench(&mut app, ui));
        rendered.textures_delta.clear();
        app.bottom_panel = Some(BottomPanelTab::Problems);
        let mut rendered = ctx.run_ui(frame(), |ui| super::shell::render_workbench(&mut app, ui));
        rendered.textures_delta.clear();
        app.terminals
            .push_emulator_for_test("test-terminal", rc_terminal::TerminalEmulator::new(14, 120));
        app.terminals
            .active_mut()
            .expect("test terminal")
            .emulator
            .process_text("\x1b[1;31mred\x1b[0m\r\n\x1b[38;2;1;2;3mrgb\x1b[0m");
        app.bottom_panel = Some(BottomPanelTab::Terminal);
        let mut rendered = ctx.run_ui(frame(), |ui| super::shell::render_workbench(&mut app, ui));
        rendered.textures_delta.clear();

        app.terminals
            .active_mut()
            .expect("test terminal")
            .emulator
            .process_text("\r\nneedle one\r\nneedle two");
        app.terminals.open_search_active();
        app.terminals.active_mut().unwrap().search.query = "needle".into();
        app.terminals.refresh_search_active(true);
        app.terminals.active_mut().unwrap().selection = Some(crate::terminals::TerminalSelection {
            anchor: crate::terminals::TerminalPoint { row: 0, col: 0 },
            focus: crate::terminals::TerminalPoint { row: 1, col: 5 },
            dragging: false,
        });
        let mut rendered = ctx.run_ui(frame(), |ui| super::shell::render_workbench(&mut app, ui));
        rendered.textures_delta.clear();
        assert_eq!(app.terminals.active().unwrap().search.matches.len(), 2);
        assert!(app.copy_terminal_selection(&ctx));
        assert!(app.terminals.search_step_active(true));
        assert_eq!(app.terminals.active().unwrap().search.selected, 1);
        app.terminals.close_search_active();
        app.terminals.clear_selection_active();
        let mut rendered = ctx.run_ui(frame(), |ui| super::shell::render_workbench(&mut app, ui));
        rendered.textures_delta.clear();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn extension_problem_matcher_chain_drives_real_task_diagnostics() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-extension-matcher-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let extension = root.join(".rustcode/extensions/demo-lint");
        std::fs::create_dir_all(&extension).unwrap();
        std::fs::create_dir_all(root.join(".rustcode")).unwrap();
        std::fs::write(
            extension.join("package.json"),
            r#"{
              "name": "demo-lint",
              "version": "0.1.0",
              "engines": { "rustcode": "^0.1" },
              "contributes": {
                "problemPatterns": [
                  {
                    "name": "demo-line",
                    "regexp": "^(?P<file>.+?):(?P<line>\\d+):(?P<column>\\d+):\\s*(?P<severity>error|warning):\\s*(?P<message>.+)$",
                    "file": 1,
                    "line": 2,
                    "column": 3,
                    "severity": 4,
                    "message": 5
                  }
                ],
                "problemMatchers": [
                  {
                    "name": "demo-base",
                    "base": "$gcc",
                    "owner": "demo-base"
                  },
                  {
                    "name": "demo-lint",
                    "label": "Demo lint",
                    "base": "$demo-base",
                    "owner": "demo",
                    "source": "demo",
                    "severity": "warning",
                    "fileLocation": ["relative", "${workspaceFolder}"],
                    "pattern": "$demo-line",
                    "background": {
                      "activeOnStart": true,
                      "beginsPattern": "WATCH START",
                      "endsPattern": "WATCH READY"
                    }
                  },
                  {
                    "name": "broken",
                    "owner": "broken",
                    "pattern": "$not-contributed"
                  }
                ]
              }
            }"#,
        )
        .unwrap();

        let message = "src/reported.rs:8:4: warning: contributed matcher warning";
        let (command, args) = if cfg!(windows) {
            (
                "powershell.exe",
                serde_json::json!([
                    "-NoLogo",
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    format!("Write-Output '{message}'")
                ]),
            )
        } else {
            (
                "/bin/sh",
                serde_json::json!(["-c", format!("printf '%s\\n' '{message}'")]),
            )
        };
        let tasks = serde_json::json!({
            "version": "2.0.0",
            "tasks": [{
                "label": "extension-matcher-diagnostic",
                "type": "process",
                "command": command,
                "args": args,
                "problemMatcher": "$demo-lint",
                "presentation": { "echo": true, "clear": true }
            }]
        });
        std::fs::write(
            root.join(".rustcode/tasks.json"),
            serde_json::to_string_pretty(&tasks).unwrap(),
        )
        .unwrap();
        let file = root.join("main.rs");
        std::fs::write(&file, "fn main() {}\n").unwrap();

        let mut app = EditorApp::new(file);
        assert_eq!(app.extension_load_failures.len(), 1);
        assert!(
            app.extension_load_failures[0].contains("$not-contributed"),
            "{:?}",
            app.extension_load_failures
        );
        assert_eq!(app.workspace_tasks.len(), 1);
        let task = app.workspace_tasks[0].clone();
        let rc_workspace::TaskProblemMatcher::Base(matcher) = &task.problem_matcher[0] else {
            panic!(
                "expected flattened extension matcher, got {:?}",
                task.problem_matcher
            );
        };
        assert_eq!(matcher.base, "$gcc");
        assert_eq!(matcher.owner.as_deref(), Some("demo"));
        assert_eq!(matcher.source.as_deref(), Some("demo"));
        assert_eq!(matcher.severity.as_deref(), Some("warning"));
        assert_eq!(matcher.patterns.as_ref().unwrap()[0].message, Some(5));
        assert!(matcher.background.is_some());

        app.run_task(task);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(12);
        loop {
            app.poll_tasks();
            let finished = app.running_tasks.is_empty()
                && app
                    .task_outputs
                    .get("extension-matcher-diagnostic")
                    .is_some_and(|output| !output.running);
            if finished {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "extension matcher task timed out: {}",
                app.status
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let diagnostics = app
            .task_problems
            .get("extension-matcher-diagnostic")
            .unwrap_or_else(|| panic!("missing task diagnostics: {:?}", app.task_outputs));
        assert_eq!(diagnostics.len(), 1);
        let diagnostic = &diagnostics[0];
        assert_eq!(
            diagnostic.path,
            app.workspace_root.join("src").join("reported.rs")
        );
        assert_eq!(diagnostic.line, 7);
        assert_eq!(diagnostic.column, 3);
        assert_eq!(
            diagnostic.severity,
            rc_tasks::TaskDiagnosticSeverity::Warning
        );
        assert_eq!(diagnostic.message, "contributed matcher warning");
        assert_eq!(diagnostic.owner, "demo");
        assert_eq!(diagnostic.source.as_deref(), Some("demo"));

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }
    #[test]
    fn signature_help_triggers_renders_active_parameter_and_closes_on_escape() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-signature-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("main.rs");
        std::fs::write(&path, "fn main() { demo(1, 2); }\n").unwrap();
        let mut app = EditorApp::new(path);
        app.lsp.ready = true;
        app.document.cursor = Point::new(0, 12);
        app.document.anchor = app.document.cursor;
        app.type_char('(');
        assert!(app.signature_help_due.is_some());
        assert_eq!(app.signature_help_trigger.as_deref(), Some("("));
        assert_eq!(app.signature_help_trigger_kind, 2);
        assert!(!app.signature_help_is_retrigger);
        app.type_char(',');
        assert!(app.signature_help_due.is_some());
        assert_eq!(app.signature_help_trigger.as_deref(), Some(","));
        assert_eq!(app.signature_help_trigger_kind, 2);
        app.signature_help_due = None;
        app.signature_help_trigger = None;
        app.signature_help_is_retrigger = false;

        app.lsp.signature_help = Some(crate::lsp_client::SignatureHelpState {
            signatures: vec![
                crate::lsp_client::SignatureItem {
                    label: "fn demo(x: i32, name: &str) -> i32".into(),
                    documentation: Some("first signature docs".into()),
                    parameters: vec![
                        crate::lsp_client::SignatureParameter {
                            label: "x: i32".into(),
                            documentation: Some("active x docs".into()),
                            highlight: Some((8, 14)),
                        },
                        crate::lsp_client::SignatureParameter {
                            label: "name: &str".into(),
                            documentation: None,
                            highlight: Some((16, 26)),
                        },
                    ],
                },
                crate::lsp_client::SignatureItem {
                    label: "fn demo(value: Vec<u8>)".into(),
                    documentation: None,
                    parameters: vec![crate::lsp_client::SignatureParameter {
                        label: "value: Vec<u8>".into(),
                        documentation: None,
                        highlight: Some((8, 22)),
                    }],
                },
            ],
            active_signature: 0,
            active_parameter: 0,
        });
        let ctx = egui::Context::default();
        shell::configure_style(&ctx);
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let frame = |events| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1440.0, 900.0),
            )),
            events,
            ..Default::default()
        };
        let mut warmup = ctx.run_ui(frame(Vec::new()), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        warmup.textures_delta.clear();
        let mut output = ctx.run_ui(frame(Vec::new()), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        output.textures_delta.clear();
        let shapes = format!("{:?}", output.shapes);
        assert!(shapes.contains("1/2"), "signature index missing: {shapes}");
        assert!(
            shapes.contains("first signature docs"),
            "signature docs missing: {shapes}"
        );
        assert!(
            shapes.contains("active x docs"),
            "parameter docs missing: {shapes}"
        );
        assert!(
            shapes.contains("fn demo("),
            "signature label missing: {shapes}"
        );

        let cursor_before_cycle = app.document.cursor;
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut output = ctx.run_ui(
            frame(vec![egui::Event::Key {
                key: egui::Key::ArrowDown,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }]),
            |ui| shell::render_workbench(&mut app, ui),
        );
        output.textures_delta.clear();
        assert_eq!(app.lsp.signature_help.as_ref().unwrap().active_signature, 1);
        assert_eq!(app.document.cursor, cursor_before_cycle);
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut output = ctx.run_ui(
            frame(vec![egui::Event::Key {
                key: egui::Key::ArrowUp,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }]),
            |ui| shell::render_workbench(&mut app, ui),
        );
        output.textures_delta.clear();
        assert_eq!(app.lsp.signature_help.as_ref().unwrap().active_signature, 0);
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut output = ctx.run_ui(
            frame(vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }]),
            |ui| shell::render_workbench(&mut app, ui),
        );
        output.textures_delta.clear();
        assert!(app.lsp.signature_help.is_none());

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn signature_help_uses_advertised_trigger_and_retrigger_characters() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-signature-triggers-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("main.rs");
        std::fs::write(&path, "fn main() {}\n").unwrap();
        let mut app = EditorApp::new(path);
        app.lsp
            .handle_event(rc_lsp::ServiceEvent::Initialized(Ok(serde_json::json!({
                "signatureHelpProvider": {
                    "triggerCharacters": ["<"],
                    "retriggerCharacters": [","]
                }
            }))));
        app.document.cursor = Point::new(0, 11);
        app.document.anchor = app.document.cursor;

        app.type_char('<');
        assert_eq!(app.signature_help_trigger.as_deref(), Some("<"));
        assert_eq!(app.signature_help_trigger_kind, 2);
        assert!(!app.signature_help_is_retrigger);

        app.signature_help_due = None;
        app.signature_help_trigger = None;
        app.signature_help_is_retrigger = false;
        app.lsp.signature_help = Some(crate::lsp_client::SignatureHelpState {
            signatures: vec![crate::lsp_client::SignatureItem {
                label: "fn demo(x: i32)".into(),
                documentation: None,
                parameters: vec![crate::lsp_client::SignatureParameter {
                    label: "x: i32".into(),
                    documentation: None,
                    highlight: Some((8, 14)),
                }],
            }],
            active_signature: 0,
            active_parameter: 0,
        });
        app.type_char(',');
        assert_eq!(app.signature_help_trigger.as_deref(), Some(","));
        assert_eq!(app.signature_help_trigger_kind, 2);
        assert!(app.signature_help_is_retrigger);

        app.signature_help_due = None;
        app.signature_help_trigger = None;
        app.signature_help_is_retrigger = false;
        app.lsp.signature_help = None;
        app.type_char('(');
        assert!(app.signature_help_due.is_none());

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn completion_popup_renders_selected_item_documentation_side_panel() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-completion-docs-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("main.rs");
        std::fs::write(&path, "fn main() { demo }\n").unwrap();
        let mut app = EditorApp::new(path);
        app.lsp.completions = Some(crate::lsp_client::CompletionState {
            items: vec![
                crate::lsp_client::CompletionItem {
                    label: "demo".into(),
                    detail: "fn demo()".into(),
                    insert_text: "demo".into(),
                    insert_text_format: 1,
                    kind: 3,
                    documentation: Some("Detailed completion docs body".into()),
                    additional_edits: Vec::new(),
                    command: None,
                    edit_range: None,
                    insert_range: None,
                    replace_range: None,
                    commit_characters: Vec::new(),
                    raw: serde_json::Value::Null,
                    resolve_attempted: false,
                },
                crate::lsp_client::CompletionItem {
                    label: "other".into(),
                    detail: String::new(),
                    insert_text: "other".into(),
                    insert_text_format: 1,
                    kind: 6,
                    documentation: None,
                    additional_edits: Vec::new(),
                    command: None,
                    edit_range: None,
                    insert_range: None,
                    replace_range: None,
                    commit_characters: Vec::new(),
                    raw: serde_json::Value::Null,
                    resolve_attempted: false,
                },
            ],
            selected: 0,
            prefix_chars: 4,
        });
        let ctx = egui::Context::default();
        shell::configure_style(&ctx);
        let frame = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1440.0, 900.0),
            )),
            ..Default::default()
        };
        // egui lays out a newly created Area on its first pass. An idle frame
        // must keep completion state so the popup is painted on the next pass.
        let mut warmup = ctx.run_ui(frame(), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        warmup.textures_delta.clear();
        assert!(
            app.lsp.completions.is_some(),
            "idle frame dismissed the completion popup"
        );
        let mut output = ctx.run_ui(frame(), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        output.textures_delta.clear();
        let shapes = format!("{:?}", output.shapes);
        assert!(
            shapes.contains("fn demo()"),
            "completion detail missing: {shapes}"
        );
        assert!(
            shapes.contains("Detailed completion docs body"),
            "completion docs missing: {shapes}"
        );
        assert!(
            shapes.contains("文档"),
            "completion docs heading missing: {shapes}"
        );
        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn accept_completion_applies_additional_edits_and_undoes_once() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-completion-apply-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("main.rs");
        let original = "fn main() {
    let value = dem
}
";
        std::fs::write(&path, original).unwrap();
        let mut app = EditorApp::new(path);
        app.document.cursor = Point::new(1, 19);
        app.document.anchor = app.document.cursor;
        app.lsp.completions = Some(crate::lsp_client::CompletionState {
            items: vec![crate::lsp_client::CompletionItem {
                label: "demo".into(),
                detail: "fn demo()".into(),
                insert_text: "demo()".into(),
                insert_text_format: 1,
                kind: 3,
                documentation: None,
                additional_edits: vec![LspTextEdit {
                    start_line: 0,
                    start_character: 0,
                    end_line: 0,
                    end_character: 0,
                    new_text: "use demo;\n".into(),
                }],
                command: None,
                edit_range: None,
                insert_range: None,
                replace_range: None,
                commit_characters: Vec::new(),
                raw: serde_json::Value::Null,
                resolve_attempted: false,
            }],
            selected: 0,
            prefix_chars: 3,
        });

        app.accept_completion();

        assert_eq!(
            app.document.buffer.to_string(),
            "use demo;\nfn main() {\n    let value = demo()\n}\n"
        );
        assert_eq!(app.document.cursor, Point::new(2, 22));
        assert!(app.status.contains("1 个附加编辑"), "status={}", app.status);
        assert!(app.lsp.completions.is_none());
        assert!(app
            .document
            .history
            .undo(&mut app.document.buffer)
            .is_some());
        assert_eq!(app.document.buffer.to_string(), original);

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn snippet_completion_tracks_placeholder_ranges_with_tab_shift_tab_and_escape() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-snippet-tabs-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("main.rs");
        let original = "ca\n";
        std::fs::write(&path, original).unwrap();
        let mut app = EditorApp::new(path);
        app.document.cursor = Point::new(0, 2);
        app.document.anchor = app.document.cursor;
        let mut item = test_completion_item("call", "call(${1:value}, ${2:count})$0");
        item.insert_text_format = 2;
        app.lsp.completions = Some(crate::lsp_client::CompletionState {
            items: vec![item],
            selected: 0,
            prefix_chars: 2,
        });

        app.accept_completion();
        assert_eq!(app.document.buffer.to_string(), "call(value, count)\n");
        assert_eq!(app.selection_offsets(), Some((5, 10)));
        assert_eq!(app.document.anchor, Point::new(0, 5));
        assert_eq!(app.document.cursor, Point::new(0, 10));
        assert!(app.snippet_session.is_some());
        assert!(app.status.contains("Tab/Shift+Tab"));

        app.insert_text("left");
        assert_eq!(app.document.buffer.to_string(), "call(left, count)\n");
        assert_eq!(app.snippet_session.as_ref().unwrap().stops[0].start, 5);
        assert_eq!(app.snippet_session.as_ref().unwrap().stops[0].end, 9);

        let ctx = egui::Context::default();
        shell::configure_style(&ctx);
        let frame = |events| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 800.0),
            )),
            events,
            ..Default::default()
        };
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut output = ctx.run_ui(
            frame(vec![egui::Event::Key {
                key: egui::Key::Tab,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }]),
            |ui| shell::render_workbench(&mut app, ui),
        );
        output.textures_delta.clear();
        assert_eq!(app.selection_offsets(), Some((11, 16)));

        app.insert_text("42");
        assert_eq!(app.document.buffer.to_string(), "call(left, 42)\n");
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut output = ctx.run_ui(
            frame(vec![egui::Event::Key {
                key: egui::Key::Tab,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::SHIFT,
            }]),
            |ui| shell::render_workbench(&mut app, ui),
        );
        output.textures_delta.clear();
        assert_eq!(app.selection_offsets(), Some((5, 9)));
        assert_eq!(app.document.buffer.text_range(5..9), "left");

        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut output = ctx.run_ui(
            frame(vec![egui::Event::Key {
                key: egui::Key::Tab,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }]),
            |ui| shell::render_workbench(&mut app, ui),
        );
        output.textures_delta.clear();
        assert_eq!(app.selection_offsets(), Some((11, 13)));
        assert_eq!(app.document.buffer.text_range(11..13), "42");

        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut output = ctx.run_ui(
            frame(vec![egui::Event::Key {
                key: egui::Key::Tab,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }]),
            |ui| shell::render_workbench(&mut app, ui),
        );
        output.textures_delta.clear();
        assert_eq!(app.selection_offsets(), None);
        assert_eq!(app.document.buffer.point_to_char(app.document.cursor), 14);
        assert!(app.snippet_session.is_some());

        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut output = ctx.run_ui(
            frame(vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }]),
            |ui| shell::render_workbench(&mut app, ui),
        );
        output.textures_delta.clear();
        assert!(app.snippet_session.is_none());
        assert!(!app.advance_snippet(true));

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn snippet_mirrors_follow_placeholder_edits_and_undo_atomically() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-snippet-mirrors-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("main.rs");
        std::fs::write(&path, "pl\n").unwrap();
        let mut app = EditorApp::new(path);
        app.document.cursor = Point::new(0, 2);
        app.document.anchor = app.document.cursor;
        let mut item = test_completion_item("pair", "let ${1:value} = $1;");
        item.insert_text_format = 2;
        app.lsp.completions = Some(crate::lsp_client::CompletionState {
            items: vec![item],
            selected: 0,
            prefix_chars: 2,
        });
        app.accept_completion();
        assert_eq!(app.document.buffer.to_string(), "let value = value;\n");
        {
            let session = app.snippet_session.as_ref().unwrap();
            assert_eq!(session.stops.len(), 2);
            assert_eq!((session.stops[0].start, session.stops[0].end), (4, 9));
            assert_eq!(
                session.stops[0].mirrors,
                vec![SnippetMirror { start: 12, end: 17 }]
            );
            assert_eq!((session.stops[1].start, session.stops[1].end), (18, 18));
        }

        // Replacing the selected placeholder updates the mirror in one step.
        app.insert_text("answer");
        assert_eq!(app.document.buffer.to_string(), "let answer = answer;\n");
        {
            let session = app.snippet_session.as_ref().unwrap();
            assert_eq!((session.stops[0].start, session.stops[0].end), (4, 10));
            assert_eq!(
                session.stops[0].mirrors,
                vec![SnippetMirror { start: 13, end: 19 }]
            );
            assert_eq!((session.stops[1].start, session.stops[1].end), (20, 20));
        }

        // Collapsed-caret insertion extends both copies as the user types.
        app.insert_text("!");
        assert_eq!(app.document.buffer.to_string(), "let answer! = answer!;\n");
        assert_eq!(
            app.snippet_session.as_ref().unwrap().stops[0].mirrors,
            vec![SnippetMirror { start: 14, end: 21 }]
        );

        // Backspace shrinks the active placeholder and its mirror together.
        app.backspace();
        assert_eq!(app.document.buffer.to_string(), "let answer = answer;\n");
        app.insert_text("!");
        assert_eq!(app.document.buffer.to_string(), "let answer! = answer!;\n");

        // Each keystroke/backspace and its mirror edit undo as one step. Undo
        // order: retyped "!", backspace, first "!", then placeholder replacement.
        let ctx = egui::Context::default();
        app.execute_command("edit.undo", &ctx);
        assert_eq!(app.document.buffer.to_string(), "let answer = answer;\n");
        assert!(app.snippet_session.is_none());
        app.execute_command("edit.undo", &ctx);
        assert_eq!(app.document.buffer.to_string(), "let answer! = answer!;\n");
        app.execute_command("edit.undo", &ctx);
        assert_eq!(app.document.buffer.to_string(), "let answer = answer;\n");
        app.execute_command("edit.undo", &ctx);
        assert_eq!(app.document.buffer.to_string(), "let value = value;\n");
        for expected in [
            "let answer = answer;\n",
            "let answer! = answer!;\n",
            "let answer = answer;\n",
            "let answer! = answer!;\n",
        ] {
            app.execute_command("edit.redo", &ctx);
            assert_eq!(app.document.buffer.to_string(), expected);
        }

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn multiple_mirrored_tabstops_sync_independently_across_tab_navigation() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-snippet-multi-mirrors-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("main.rs");
        std::fs::write(&path, "pl\n").unwrap();
        let mut app = EditorApp::new(path);
        app.document.cursor = Point::new(0, 2);
        app.document.anchor = app.document.cursor;
        let mut item = test_completion_item("pair", "${1:left}|${2:right}|$1|$2");
        item.insert_text_format = 2;
        app.lsp.completions = Some(crate::lsp_client::CompletionState {
            items: vec![item],
            selected: 0,
            prefix_chars: 2,
        });
        app.accept_completion();
        assert_eq!(app.document.buffer.to_string(), "left|right|left|right\n");

        app.insert_text("A");
        assert_eq!(app.document.buffer.to_string(), "A|right|A|right\n");
        app.advance_snippet(true);
        assert_eq!(app.selection_offsets(), Some((2, 7)));
        assert_eq!(app.document.buffer.text_range(2..7), "right");
        app.insert_text("B");
        assert_eq!(app.document.buffer.to_string(), "A|B|A|B\n");
        {
            let session = app.snippet_session.as_ref().unwrap();
            assert_eq!((session.stops[0].start, session.stops[0].end), (0, 1));
            assert_eq!(
                session.stops[0].mirrors,
                vec![SnippetMirror { start: 4, end: 5 }]
            );
            assert_eq!((session.stops[1].start, session.stops[1].end), (2, 3));
            assert_eq!(
                session.stops[1].mirrors,
                vec![SnippetMirror { start: 6, end: 7 }]
            );
        }

        // Advancing to $0 and typing must not disturb earlier mirrors.
        app.advance_snippet(true);
        assert_eq!(app.selection_offsets(), None);
        app.insert_text("!");
        assert_eq!(app.document.buffer.to_string(), "A|B|A|B!\n");
        assert_eq!(
            app.snippet_session.as_ref().unwrap().stops[1].mirrors,
            vec![SnippetMirror { start: 6, end: 7 }]
        );

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn adjacent_snippet_tabstops_keep_their_ranges_after_editing_the_first() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-snippet-adjacent-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("main.rs");
        std::fs::write(&path, "pl\n").unwrap();
        let mut app = EditorApp::new(path);
        app.document.cursor = Point::new(0, 2);
        app.document.anchor = app.document.cursor;
        let mut item = test_completion_item("pair", "${1:a}${2:b}$0");
        item.insert_text_format = 2;
        app.lsp.completions = Some(crate::lsp_client::CompletionState {
            items: vec![item],
            selected: 0,
            prefix_chars: 2,
        });
        app.accept_completion();
        assert_eq!(app.document.buffer.to_string(), "ab\n");
        app.insert_text("first");
        assert_eq!(app.document.buffer.to_string(), "firstb\n");
        {
            let session = app.snippet_session.as_ref().unwrap();
            assert_eq!((session.stops[0].start, session.stops[0].end), (0, 5));
            assert_eq!((session.stops[1].start, session.stops[1].end), (5, 6));
            assert_eq!((session.stops[2].start, session.stops[2].end), (6, 6));
        }
        app.advance_snippet(true);
        assert_eq!(app.selection_offsets(), Some((5, 6)));
        assert_eq!(app.document.buffer.text_range(5..6), "b");
        app.insert_text("second");
        assert_eq!(app.document.buffer.to_string(), "firstsecond\n");

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn snippet_stops_account_for_additional_edits_and_plain_text_keeps_dollar_literals() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-snippet-additional-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("main.rs");
        let original = "fn main() {
    let value = dem
}
";
        std::fs::write(&path, original).unwrap();
        let mut app = EditorApp::new(path);
        app.document.cursor = Point::new(1, 19);
        app.document.anchor = app.document.cursor;
        let mut item = test_completion_item("run", "run(${1:arg})$0");
        item.insert_text_format = 2;
        item.additional_edits = vec![LspTextEdit {
            start_line: 0,
            start_character: 0,
            end_line: 0,
            end_character: 0,
            new_text: "use demo;\n".into(),
        }];
        app.lsp.completions = Some(crate::lsp_client::CompletionState {
            items: vec![item],
            selected: 0,
            prefix_chars: 3,
        });
        app.accept_completion();
        assert_eq!(
            app.document.buffer.to_string(),
            "use demo;\nfn main() {\n    let value = run(arg)\n}\n"
        );
        assert_eq!(app.selection_offsets(), Some((42, 45)));
        assert_eq!(app.document.buffer.text_range(42..45), "arg");
        assert_eq!(app.snippet_session.as_ref().unwrap().stops[0].start, 42);

        let mut plain = test_completion_item("dollar", "$0");
        plain.insert_text_format = 1;
        app.document.extra_selections.clear();
        app.document.cursor = app.document.buffer.char_to_point(0);
        app.document.anchor = app.document.cursor;
        app.lsp.completions = Some(crate::lsp_client::CompletionState {
            items: vec![plain],
            selected: 0,
            prefix_chars: 0,
        });
        app.accept_completion();
        assert!(app.document.buffer.to_string().starts_with("$0use demo;"));
        assert!(app.snippet_session.is_none());

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn multiline_snippet_completion_normalizes_indentation_and_stop_offsets() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-snippet-indent-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("main.rs");
        std::fs::write(&path, "fn main() {\n    \n}\n").unwrap();
        let mut app = EditorApp::new(path);
        app.document.cursor = Point::new(1, 4);
        app.document.anchor = app.document.cursor;
        let mut item = test_completion_item("if-block", "if ${1:cond} {\n    ${2:work()}$0\n}");
        item.insert_text_format = 2;
        app.lsp.completions = Some(crate::lsp_client::CompletionState {
            items: vec![item],
            selected: 0,
            prefix_chars: 0,
        });
        app.accept_completion();
        assert_eq!(
            app.document.buffer.to_string(),
            "fn main() {\n    if cond {\n        work()\n    }\n}\n"
        );
        let (start, end) = app
            .selection_offsets()
            .expect("first placeholder selection");
        assert_eq!(app.document.buffer.text_range(start..end), "cond");
        assert!(app.snippet_session.is_some());

        app.advance_snippet(true);
        let (start, end) = app
            .selection_offsets()
            .expect("second placeholder selection");
        assert_eq!(app.document.buffer.text_range(start..end), "work()");
        app.insert_text("run()");
        assert!(app
            .document
            .buffer
            .to_string()
            .contains("        run()\n    }\n}\n"));
        app.advance_snippet(true);
        assert_eq!(app.selection_offsets(), None);
        assert_eq!(
            app.snippet_session.as_ref().unwrap().current,
            app.snippet_session.as_ref().unwrap().stops.len() - 1
        );

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn semantic_token_viewport_range_pads_and_clamps_large_documents() {
        assert_eq!(
            semantic_token_viewport_range(&(500..520), 1_000, 100),
            Some((400, 620))
        );
        assert_eq!(
            semantic_token_viewport_range(&(0..0), 1_000, 100),
            Some((0, 101))
        );
        assert_eq!(
            semantic_token_viewport_range(&(990..1_000), 1_000, 100),
            Some((890, 1_000))
        );
        assert_eq!(
            semantic_token_viewport_range(&(20..30), 10, 100),
            Some((0, 10))
        );
        assert_eq!(semantic_token_viewport_range(&(0..1), 1, 100), Some((0, 1)));
    }

    #[test]
    fn snippet_offset_translation_preserves_boundary_affinity_across_edits() {
        let edits = vec![Edit::replace(5, 10, "12345", "xy"), Edit::insert(12, "z")];
        assert_eq!(translate_snippet_offset(5, false, &edits), 5);
        assert_eq!(translate_snippet_offset(5, true, &edits), 7);
        assert_eq!(translate_snippet_offset(10, true, &edits), 7);
        assert_eq!(
            translate_snippet_offset(10, false, &edits),
            7,
            "a range starting at the replaced range's end maps after the inserted text"
        );
        assert_eq!(translate_snippet_offset(8, false, &edits), 7);
        assert_eq!(translate_snippet_offset(12, false, &edits), 9);
        assert_eq!(translate_snippet_offset(12, true, &edits), 10);
        assert_eq!(translate_snippet_offset(13, false, &edits), 11);

        // Sibling ranges stay outside text inserted at their boundary while
        // zero-length stops move past it.
        let insertion = vec![Edit::insert(7, "!")];
        assert_eq!(
            map_external_snippet_range(6, 7, &insertion, 8),
            (6, 7),
            "a mirror ending at the insertion point must not absorb typed text"
        );
        assert_eq!(
            map_external_snippet_range(7, 7, &insertion, 8),
            (8, 8),
            "a caret at the insertion point moves after the typed text"
        );
        assert_eq!(
            map_external_snippet_range(7, 12, &insertion, 13),
            (8, 13),
            "a sibling starting at the insertion point shifts right"
        );
        assert_eq!(
            map_external_snippet_range(3, 6, &insertion, 8),
            (3, 6),
            "a sibling before the insertion point is unchanged"
        );
        let at_one = vec![Edit::insert(1, "!")];
        assert_eq!(
            map_snippet_range(1, 1, &at_one, 8),
            (1, 2),
            "the active empty placeholder expands over typed text"
        );
    }

    #[test]
    fn completion_primary_range_uses_server_text_edit_and_insert_replace_ranges() {
        let mut buffer = TextBuffer::from_str("let value = foo.bar\n");
        let cursor = buffer.point_to_char(Point::new(0, 19));
        let replace = CompletionEditRange {
            start_line: 0,
            start_character: 16,
            end_line: 0,
            end_character: 19,
        };
        let insert = CompletionEditRange {
            start_line: 0,
            start_character: 19,
            end_line: 0,
            end_character: 19,
        };
        let mut item = test_completion_item("bar", "baz");
        item.replace_range = Some(replace);
        item.insert_range = Some(insert);
        assert_eq!(
            completion_primary_range(&buffer, cursor, 3, &item).unwrap(),
            (16, 19)
        );
        assert_eq!(
            completion_primary_range(&buffer, cursor, 0, &item).unwrap(),
            (19, 19)
        );

        item.replace_range = None;
        item.insert_range = None;
        item.edit_range = Some(replace);
        assert_eq!(
            completion_primary_range(&buffer, cursor, 3, &item).unwrap(),
            (16, 19)
        );

        let (transaction, new_cursor) =
            build_completion_transaction(&buffer, 16, 19, "baz", &[]).unwrap();
        buffer.apply(&transaction);
        assert_eq!(buffer.to_string(), "let value = foo.baz\n");
        assert_eq!(buffer.char_to_point(new_cursor), Point::new(0, 19));
    }

    #[test]
    fn commit_character_accepts_completion_and_inserts_character() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-completion-commit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("main.rs");
        std::fs::write(&path, "fn main() { demo }\n").unwrap();
        let mut app = EditorApp::new(path);
        app.document.cursor = Point::new(0, 16);
        app.document.anchor = app.document.cursor;
        let mut item = test_completion_item("demo", "demo()");
        item.commit_characters = vec!['.'];
        app.lsp.completions = Some(crate::lsp_client::CompletionState {
            items: vec![item],
            selected: 0,
            prefix_chars: 4,
        });
        let ctx = egui::Context::default();
        shell::configure_style(&ctx);
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let frame = |events| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1440.0, 900.0),
            )),
            events,
            ..Default::default()
        };
        let mut warmup = ctx.run_ui(frame(Vec::new()), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        warmup.textures_delta.clear();
        assert!(app.lsp.completions.is_some());

        let mut output = ctx.run_ui(frame(vec![egui::Event::Text(".".into())]), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        output.textures_delta.clear();
        assert_eq!(app.document.buffer.to_string(), "fn main() { demo(). }\n");
        assert_eq!(app.document.cursor, Point::new(0, 19));
        assert!(app.lsp.completions.is_none());

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn lsp_transaction_applies_multiple_edits_and_rejects_overlaps() {
        let buffer = TextBuffer::from_str("let old = old;\n");
        let edits = vec![
            LspTextEdit {
                start_line: 0,
                start_character: 4,
                end_line: 0,
                end_character: 7,
                new_text: "new".into(),
            },
            LspTextEdit {
                start_line: 0,
                start_character: 10,
                end_line: 0,
                end_character: 13,
                new_text: "new".into(),
            },
        ];
        let transaction = build_lsp_transaction(&buffer, &edits).unwrap();
        let mut changed = buffer.clone();
        changed.apply(&transaction);
        assert_eq!(changed.to_string(), "let new = new;\n");

        let overlap = vec![
            LspTextEdit {
                start_line: 0,
                start_character: 0,
                end_line: 0,
                end_character: 5,
                new_text: "x".into(),
            },
            LspTextEdit {
                start_line: 0,
                start_character: 4,
                end_line: 0,
                end_character: 7,
                new_text: "y".into(),
            },
        ];
        assert!(build_lsp_transaction(&buffer, &overlap).is_err());
    }

    #[test]
    fn completion_transaction_applies_additional_edits_atomically_and_rejects_overlap() {
        let original = "// 😀
fn main() {
    let value = dem
}
";
        let mut buffer = TextBuffer::from_str(original);
        let prefix_start = buffer.point_to_char(Point::new(2, 16));
        let cursor_offset = buffer.point_to_char(Point::new(2, 19));
        let additional = vec![LspTextEdit {
            start_line: 0,
            start_character: 5,
            end_line: 0,
            end_character: 5,
            new_text: "!".into(),
        }];
        let (transaction, new_cursor) = build_completion_transaction(
            &buffer,
            prefix_start,
            cursor_offset,
            "demo()",
            &additional,
        )
        .unwrap();
        buffer.apply(&transaction);
        assert_eq!(
            buffer.to_string(),
            "// 😀!
fn main() {
    let value = demo()
}
"
        );
        assert_eq!(buffer.char_to_point(new_cursor), Point::new(2, 22));
        assert_eq!(transaction.edits.len(), 2);

        let inverse = transaction.invert();
        buffer.apply(&inverse);
        assert_eq!(buffer.to_string(), original);

        let overlapping = vec![LspTextEdit {
            start_line: 2,
            start_character: 16,
            end_line: 2,
            end_character: 20,
            new_text: "bad".into(),
        }];
        assert!(build_completion_transaction(
            &buffer,
            prefix_start,
            cursor_offset,
            "demo()",
            &overlapping
        )
        .is_err());
    }

    #[test]
    fn workspace_edit_updates_active_and_other_files() {
        let root =
            std::env::temp_dir().join(format!("rc-gui-workspace-edit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).unwrap();
        let active = root.join("src/a.rs");
        let other = root.join("src/b.rs");
        std::fs::write(&active, "let old = 1;\n").unwrap();
        std::fs::write(&other, "fn f() { let old = 2; }\n").unwrap();

        let mut app = EditorApp::new(active.clone());
        let mut changes = BTreeMap::new();
        changes.insert(
            active.clone(),
            vec![LspTextEdit {
                start_line: 0,
                start_character: 4,
                end_line: 0,
                end_character: 7,
                new_text: "new".into(),
            }],
        );
        changes.insert(
            other.clone(),
            vec![LspTextEdit {
                start_line: 0,
                start_character: 13,
                end_line: 0,
                end_character: 16,
                new_text: "new".into(),
            }],
        );
        app.apply_workspace_edit(changes, "重命名符号");
        assert_eq!(app.document.buffer.to_string(), "let new = 1;\n");
        assert!(app.document.dirty);
        assert_eq!(
            std::fs::read_to_string(&other).unwrap(),
            "fn f() { let new = 2; }\n"
        );
        assert!(app.status.contains("2"), "status={}", app.status);

        let undo = app.document.history.undo(&mut app.document.buffer).unwrap();
        assert!(!undo.is_empty());
        assert_eq!(app.document.buffer.to_string(), "let old = 1;\n");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn workspace_edit_aborts_when_another_tab_is_dirty() {
        let root =
            std::env::temp_dir().join(format!("rc-gui-workspace-dirty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let first = root.join("first.rs");
        let second = root.join("second.rs");
        std::fs::write(&first, "let old = 1;\n").unwrap();
        std::fs::write(&second, "fn dirty() {}\n").unwrap();

        let mut app = EditorApp::new(first.clone());
        app.open_path(second.clone());
        app.insert_text("// dirty\n");
        assert!(app.document.dirty);
        app.activate_tab(0);
        assert!(!app.document.dirty);
        let mut changes = BTreeMap::new();
        changes.insert(
            second.clone(),
            vec![LspTextEdit {
                start_line: 0,
                start_character: 0,
                end_line: 0,
                end_character: 0,
                new_text: "// server edit\n".into(),
            }],
        );
        app.apply_workspace_edit(changes, "重命名符号");
        assert!(app.status.contains("取消"), "status={}", app.status);
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "fn dirty() {}\n");
        assert_eq!(app.document.buffer.to_string(), "let old = 1;\n");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn format_on_save_applies_lsp_edits_then_writes_disk_and_falls_back_on_error() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-format-save-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("main.rs");
        std::fs::write(&path, "fn main(){let x=1+2;}\n").unwrap();
        let mut app = EditorApp::new(path);
        app.insert_text(" ");
        assert!(app.document.dirty);
        let path = app.document.path.clone();
        let formatted = "fn main() {\n    let x = 1 + 2;\n}\n";
        let mut changes = BTreeMap::new();
        changes.insert(
            path.clone(),
            vec![LspTextEdit {
                start_line: 0,
                start_character: 0,
                end_line: 1,
                end_character: 0,
                new_text: formatted.into(),
            }],
        );
        app.format_on_save_pending = Some(path.clone());
        app.handle_lsp_action(LspAction::FormattingForSave {
            path: path.clone(),
            changes,
            error: None,
        });
        assert_eq!(std::fs::read_to_string(&path).unwrap(), formatted);
        assert!(!app.document.dirty);
        assert!(app.format_on_save_pending.is_none());

        app.insert_text("// tail\n");
        let fallback_text = app.document.buffer.to_string();
        assert!(app.document.dirty);
        app.format_on_save_pending = Some(path.clone());
        app.handle_lsp_action(LspAction::FormattingForSave {
            path: path.clone(),
            changes: BTreeMap::new(),
            error: Some("formatter crashed".into()),
        });
        assert_eq!(std::fs::read_to_string(&path).unwrap(), fallback_text);
        assert!(!app.document.dirty);
        assert!(app.status.contains("保存前格式化失败"));
        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn format_on_save_cancels_on_edit_and_saves_without_formatter() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-format-save-cancel-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("notes.rs");
        std::fs::write(&path, "let x = 1;\n").unwrap();
        let mut app = EditorApp::new(path);
        app.settings.editor.format_on_save = Some(true);
        app.insert_text(" ");
        let path = app.document.path.clone();
        app.format_on_save_pending = Some(path.clone());
        app.insert_text("x");
        assert!(app.format_on_save_pending.is_none());
        let before_stale_action = app.document.buffer.to_string();
        let mut stale_changes = BTreeMap::new();
        stale_changes.insert(
            path.clone(),
            vec![LspTextEdit {
                start_line: 0,
                start_character: 0,
                end_line: 0,
                end_character: 0,
                new_text: "stale".into(),
            }],
        );
        app.handle_lsp_action(LspAction::FormattingForSave {
            path: path.clone(),
            changes: stale_changes,
            error: None,
        });
        assert_eq!(app.document.buffer.to_string(), before_stale_action);

        let expected = app.document.buffer.to_string();
        app.save();
        assert!(app.format_on_save_pending.is_none());
        assert!(!app.document.dirty);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);

        app.insert_text("y");
        let fallback = app.document.buffer.to_string();
        app.format_on_save_pending = Some(path.clone());
        app.poll_lsp();
        assert!(app.format_on_save_pending.is_none());
        assert!(!app.document.dirty);
        assert!(app.status.contains("服务不可用"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), fallback);
        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn format_selection_range_handles_selection_current_line_and_unicode() {
        let buffer = TextBuffer::from_str("😀 fn alpha() {}\n    beta gamma\n");
        let start = buffer.point_to_char(Point::new(1, 4));
        let end = buffer.point_to_char(Point::new(1, 14));
        let selected = format_selection_range(&buffer, Some((start, end)), Point::new(1, 7));
        assert_eq!(
            selected,
            LspPositionRange {
                start_line: 1,
                start_character: 4,
                end_line: 1,
                end_character: 14,
            }
        );

        let start = buffer.point_to_char(Point::new(0, 1));
        let end = buffer.point_to_char(Point::new(1, 4));
        let spanning = format_selection_range(&buffer, Some((start, end)), Point::new(0, 1));
        assert_eq!(spanning.start_line, 0);
        assert_eq!(spanning.start_character, 2);
        assert_eq!(spanning.end_line, 1);
        assert_eq!(spanning.end_character, 4);

        let line0 = buffer.line_text(0);
        let expected_end = utf16_column(&line0, line0.chars().count());
        let current_line = format_selection_range(&buffer, None, Point::new(0, 5));
        assert_eq!(
            current_line,
            LspPositionRange {
                start_line: 0,
                start_character: 0,
                end_line: 0,
                end_character: expected_end,
            }
        );
    }

    #[test]
    fn dirty_tab_close_prompts_then_saves_or_cancels() {
        let root = std::env::temp_dir().join(format!("rc-gui-close-prompt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let first = root.join("first.txt");
        let second = root.join("second.txt");
        std::fs::write(&first, "first\n").unwrap();
        std::fs::write(&second, "second\n").unwrap();

        let mut app = EditorApp::new(first.clone());
        app.open_path(second.clone());
        app.activate_tab(0);
        app.insert_text("// dirty\n");
        assert!(app.document.dirty);
        app.close_tab(0);
        assert_eq!(app.close_tab_prompt, Some(0));
        app.resolve_close_tab_prompt(CloseTabDecision::Cancel);
        assert_eq!(app.close_tab_prompt, None);
        assert_eq!(app.tabs.len(), 2);
        assert!(app.document.dirty);

        app.close_tab(0);
        app.resolve_close_tab_prompt(CloseTabDecision::Save);
        assert_eq!(app.close_tab_prompt, None);
        assert_eq!(app.tabs.len(), 1);
        assert_eq!(app.document.path, std::fs::canonicalize(&second).unwrap());
        assert_eq!(
            std::fs::read_to_string(&first).unwrap(),
            "// dirty\nfirst\n"
        );

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn preview_tab_replaces_clean_preview_and_editing_pins_it() {
        let root = std::env::temp_dir().join(format!("rc-gui-preview-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let first = root.join("first.txt");
        let second = root.join("second.txt");
        let third = root.join("third.txt");
        std::fs::write(&first, "first\n").unwrap();
        std::fs::write(&second, "second\n").unwrap();
        std::fs::write(&third, "third\n").unwrap();

        let mut app = EditorApp::new(first.clone());
        app.preview_path(second.clone());
        assert_eq!(app.tabs.len(), 2);
        assert!(app.tabs.is_preview(app.tabs.active_index()));
        assert_eq!(app.document.path, std::fs::canonicalize(&second).unwrap());

        app.preview_path(third.clone());
        assert_eq!(app.tabs.len(), 2, "clean preview tab should be replaced");
        assert!(app.tabs.is_preview(app.tabs.active_index()));
        assert_eq!(app.document.path, std::fs::canonicalize(&third).unwrap());

        let ctx = egui::Context::default();
        super::shell::configure_style(&ctx);
        let frame = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 800.0),
            )),
            ..Default::default()
        };
        let mut rendered = ctx.run_ui(frame(), |ui| {
            super::shell::render_workbench(&mut app, ui);
        });
        rendered.textures_delta.clear();
        app.tab_drag = Some(0);
        let mut rendered = ctx.run_ui(frame(), |ui| {
            super::shell::render_workbench(&mut app, ui);
        });
        rendered.textures_delta.clear();
        assert_eq!(app.tab_drag, Some(0), "drag state must survive idle frames");
        app.tab_drag = None;

        app.insert_text("edited ");
        assert!(app.document.dirty);
        assert!(
            !app.tabs.is_preview(app.tabs.active_index()),
            "editing a preview tab must pin it"
        );

        app.preview_path(second.clone());
        assert_eq!(app.tabs.len(), 3, "pinned tab must not be replaced");
        assert!(app.tabs.is_preview(app.tabs.active_index()));
        assert_eq!(app.document.path, std::fs::canonicalize(&second).unwrap());

        app.open_path(third.clone());
        assert_eq!(app.tabs.len(), 3);
        assert!(!app.tabs.is_preview(app.tabs.active_index()));
        assert_eq!(app.document.path, std::fs::canonicalize(&third).unwrap());

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn terminal_key_mapping_emits_xterm_sequences_and_control_bytes() {
        assert_eq!(terminal_key_sequence(egui::Key::Enter), Some(&b"\r"[..]));
        assert_eq!(
            terminal_key_sequence(egui::Key::Backspace),
            Some(&b"\x7f"[..])
        );
        assert_eq!(
            terminal_key_sequence(egui::Key::ArrowUp),
            Some(&b"\x1b[A"[..])
        );
        assert_eq!(
            terminal_key_sequence(egui::Key::Delete),
            Some(&b"\x1b[3~"[..])
        );
        assert_eq!(terminal_ctrl_byte(egui::Key::C), Some(0x03));
        assert_eq!(terminal_ctrl_byte(egui::Key::D), Some(0x04));
        assert_eq!(terminal_ctrl_byte(egui::Key::L), Some(0x0c));
        assert_eq!(terminal_ctrl_byte(egui::Key::Z), Some(0x1a));
    }

    #[test]
    fn goto_line_parser_accepts_line_and_column() {
        assert_eq!(parse_goto_line("42", 100), Some((42, 1)));
        assert_eq!(parse_goto_line(" 42:8 ", 100), Some((42, 8)));
        assert_eq!(parse_goto_line("1:", 100), None);
        assert_eq!(parse_goto_line("0", 100), None);
        assert_eq!(parse_goto_line("101", 100), None);
        assert_eq!(parse_goto_line("2:0", 100), None);
        assert_eq!(parse_goto_line("abc", 100), None);
    }

    #[test]
    fn outline_refresh_debounces_edits_and_flushes_when_due_or_requested() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-outline-debounce-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("lib.rs");
        std::fs::write(&path, "fn first() {}\n").unwrap();
        let mut app = EditorApp::new(path);
        assert!(app.outline_refresh_due.is_none());
        assert!(app
            .outline_symbols
            .iter()
            .any(|symbol| symbol.name == "first"));
        app.document.cursor = Point::new(1, 0);
        app.document.anchor = app.document.cursor;
        app.document.view.set_cursor(app.document.cursor);

        app.insert_text("fn second() {}\n");
        assert!(app.outline_refresh_due.is_some());
        assert!(
            !app.outline_symbols
                .iter()
                .any(|symbol| symbol.name == "second"),
            "edit path must not synchronously rescan the whole outline"
        );

        app.open_symbol_palette();
        assert!(app.outline_refresh_due.is_none());
        assert!(app
            .outline_symbols
            .iter()
            .any(|symbol| symbol.name == "second"));
        assert!(app
            .palette_symbols
            .iter()
            .any(|symbol| symbol.name == "second"));
        app.palette_open = false;

        app.insert_text("fn third() {}\n");
        assert!(!app
            .outline_symbols
            .iter()
            .any(|symbol| symbol.name == "third"));
        app.outline_refresh_due = Some(Instant::now() - Duration::from_millis(1));
        app.flush_outline_refresh_if_due();
        assert!(
            app.outline_worker_active(),
            "due refresh should dispatch to the background worker"
        );
        assert!(!app
            .outline_symbols
            .iter()
            .any(|symbol| symbol.name == "third"));

        // Mutate while the old worker may still be scanning; its result must be discarded.
        app.insert_text("fn fourth() {}\n");
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            app.poll_outline_worker();
            app.flush_outline_refresh_if_due();
            if !app.outline_worker_active()
                && app.outline_refresh_due.is_none()
                && app.outline_applied_generation == app.outline_generation
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "background outline refresh timed out"
            );
            std::thread::sleep(Duration::from_micros(200));
        }
        assert!(app
            .outline_symbols
            .iter()
            .any(|symbol| symbol.name == "third"));
        assert!(app
            .outline_symbols
            .iter()
            .any(|symbol| symbol.name == "fourth"));

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn outline_workspace_symbols_goto_line_and_explorer_render_headlessly() {
        let root = std::env::temp_dir().join(format!("rc-gui-outline-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        let path = root.join("src/lib.rs");
        std::fs::write(&path, "fn alpha() {}\nstruct Beta;\n").unwrap();

        let mut app = EditorApp::new(path);
        assert!(app
            .outline_symbols
            .iter()
            .any(|symbol| symbol.name == "alpha"));
        assert!(app
            .outline_symbols
            .iter()
            .any(|symbol| symbol.name == "Beta"));

        app.open_workspace_symbol_palette();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
        while app.workspace_symbols.loading && std::time::Instant::now() < deadline {
            app.poll_workspace_symbols();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!app.workspace_symbols.loading);
        assert!(app.workspace_symbols.error.is_none());
        assert!(app
            .workspace_symbols
            .entries
            .iter()
            .any(|entry| entry.name == "Beta"));
        app.palette_query = "beta".into();
        assert_eq!(app.workspace_symbol_indices().len(), 1);

        let ctx = egui::Context::default();
        super::shell::configure_style(&ctx);
        let frame = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1440.0, 900.0),
            )),
            ..Default::default()
        };
        let mut rendered = ctx.run_ui(frame(), |ui| super::shell::render_workbench(&mut app, ui));
        rendered.textures_delta.clear();

        app.palette_open = false;
        app.open_goto_line();
        app.palette_query = "2:3".into();
        app.submit_goto_line();
        assert_eq!(app.document.cursor, Point::new(1, 2));
        assert!(!app.palette_open);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn lsp_document_symbols_drive_outline_and_symbol_palette_with_utf16_ranges() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-lsp-outline-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("main.rs");
        std::fs::write(&path, "😀 fn server_symbol() {}\n    fn child() {}\n").unwrap();
        let mut app = EditorApp::new(path);
        let path = app.document.path.clone();
        app.lsp.set_document_symbols_for_test(
            &path,
            vec![LspDocumentSymbol {
                name: "server_symbol".into(),
                detail: Some("fn server_symbol()".into()),
                kind: rc_syntax::SymbolKind::Function,
                range: LspPositionRange {
                    start_line: 0,
                    start_character: 0,
                    end_line: 0,
                    end_character: 24,
                },
                selection_range: LspPositionRange {
                    start_line: 0,
                    start_character: 6,
                    end_line: 0,
                    end_character: 19,
                },
                children: vec![LspDocumentSymbol {
                    name: "child".into(),
                    detail: None,
                    kind: rc_syntax::SymbolKind::Method,
                    range: LspPositionRange {
                        start_line: 1,
                        start_character: 0,
                        end_line: 1,
                        end_character: 16,
                    },
                    selection_range: LspPositionRange {
                        start_line: 1,
                        start_character: 7,
                        end_line: 1,
                        end_character: 12,
                    },
                    children: Vec::new(),
                }],
            }],
        );

        app.poll_lsp();
        assert_eq!(app.outline_symbols.len(), 1);
        assert_eq!(app.outline_symbols[0].name, "server_symbol");
        assert_eq!(
            app.document
                .buffer
                .text_range(app.outline_symbols[0].selection_range.clone()),
            "server_symbol"
        );
        assert_eq!(app.outline_symbols[0].children.len(), 1);
        assert_eq!(
            app.document
                .buffer
                .text_range(app.outline_symbols[0].children[0].selection_range.clone()),
            "child"
        );

        app.open_symbol_palette();
        let names: Vec<&str> = app
            .palette_symbols
            .iter()
            .map(|symbol| symbol.name.as_str())
            .collect();
        assert_eq!(names, vec!["server_symbol", "child"]);
        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn lsp_workspace_symbol_utf16_column_navigates_after_emoji() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-lsp-workspace-symbol-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("main.rs");
        std::fs::write(&path, "😀 fn target() {}\n").unwrap();
        let mut app = EditorApp::new(path);
        let path = app.document.path.clone();
        app.workspace_symbols.entries = vec![WorkspaceSymbolEntry {
            name: "target".into(),
            kind: rc_syntax::SymbolKind::Function,
            path: path.clone(),
            offset: 0,
            line: 0,
            utf16_column: Some(6),
            needs_resolve: false,
            lsp_index: None,
        }];
        app.activate_workspace_symbol(0);
        let offset = app.document.buffer.point_to_char(app.document.cursor);
        assert_eq!(offset, 5);
        assert_eq!(app.document.buffer.text_range(offset..offset + 6), "target");
        assert_eq!(app.selection_offsets(), None);
        assert_eq!(app.document.path, path);
        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn terminal_file_link_opens_editor_at_line_and_column() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-terminal-link-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("linked.rs");
        std::fs::write(&file, "fn one() {}\nfn two() {}\n").unwrap();
        let mut app = EditorApp::new(file);
        let path = app.document.path.clone();
        let link = crate::terminals::TerminalLink {
            segments: vec![crate::terminals::TerminalLinkSegment {
                row: 0,
                start_col: 0,
                end_col: 3,
            }],
            target: crate::terminals::TerminalLinkTarget::File {
                path,
                line: Some(1),
                column: Some(3),
            },
        };
        app.open_terminal_link(&link, &egui::Context::default());
        assert_eq!(app.document.cursor, Point::new(1, 3));
        assert_eq!(app.status, "已打开终端链接");
        assert!(crate::terminals::open_external_url("file:///not-allowed").is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn terminal_raw_text_and_enter_reach_real_pty() {
        let root = std::env::temp_dir().join(format!("rc-gui-terminal-raw-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("main.rs");
        std::fs::write(&file, "fn main() {}\n").unwrap();

        let mut app = EditorApp::new(file);
        app.bottom_panel = Some(BottomPanelTab::Terminal);
        app.ensure_terminal();
        assert!(
            app.terminals
                .active()
                .is_some_and(|instance| instance.is_connected()),
            "terminal error: {:?}",
            app.terminals.active().and_then(|instance| instance.error())
        );
        let events = vec![
            egui::Event::Text("echo raw-terminal-ok".into()),
            egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            },
        ];
        app.handle_terminal_input(&events, &egui::Context::default());

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(12);
        let mut output = String::new();
        while std::time::Instant::now() < deadline {
            app.poll_terminal();
            output = app
                .terminals
                .active()
                .expect("active terminal")
                .emulator
                .screen_lines_text()
                .join("\n");
            if output.contains("raw-terminal-ok") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            output.contains("raw-terminal-ok"),
            "terminal output did not contain command result: {output:?}, error={:?}",
            app.terminals.active().and_then(|instance| instance.error())
        );
        drop(app);
        std::thread::sleep(std::time::Duration::from_millis(120));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn multiple_terminal_tabs_run_commands_and_close_independently() {
        let root =
            std::env::temp_dir().join(format!("rc-gui-terminal-tabs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("main.rs");
        std::fs::write(&file, "fn main() {}\n").unwrap();

        let mut app = EditorApp::new(file);
        app.new_terminal();
        app.new_terminal();
        assert_eq!(app.terminals.len(), 2);
        assert_ne!(
            app.terminals.instances()[0].label,
            app.terminals.instances()[1].label
        );
        assert_eq!(app.terminals.active_index(), 1);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(14);
        app.write_terminal(b"echo second-tab-ok\r");
        loop {
            app.poll_terminal();
            let output = app
                .terminals
                .active()
                .unwrap()
                .emulator
                .screen_lines_text()
                .join("\n");
            if output.contains("second-tab-ok") {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "second tab output timed out: {output:?}"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }

        app.activate_terminal(0);
        app.write_terminal(b"echo first-tab-ok\r");
        loop {
            app.poll_terminal();
            let output = app
                .terminals
                .active()
                .unwrap()
                .emulator
                .screen_lines_text()
                .join("\n");
            if output.contains("first-tab-ok") {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "first tab output timed out: {output:?}"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(app.terminals.instances()[1]
            .emulator
            .screen_lines_text()
            .join("\n")
            .contains("second-tab-ok"));

        app.close_terminal(1);
        assert_eq!(app.terminals.len(), 1);
        assert_eq!(app.terminals.active_index(), 0);
        app.close_terminal(0);
        assert!(app.terminals.is_empty());
        assert_eq!(app.bottom_panel, None);
        drop(app);
        std::thread::sleep(std::time::Duration::from_millis(120));
        let _ = std::fs::remove_dir_all(root);
    }

    fn wait_for_external_prompt(app: &mut EditorApp, timeout: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            app.poll_external_changes();
            if app.external_change_prompt.is_some() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        false
    }

    #[test]
    fn clean_file_auto_reloads_after_external_modification() {
        let root = std::env::temp_dir().join(format!("rc-gui-ext-clean-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("clean.txt");
        std::fs::write(&file, "initial").unwrap();

        let mut app = EditorApp::new(file.clone());
        std::thread::sleep(std::time::Duration::from_millis(100));
        std::fs::write(&file, "externally-updated-content").unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
        while std::time::Instant::now() < deadline {
            app.poll_external_changes();
            if app.document.buffer.to_string() == "externally-updated-content" {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(
            app.document.buffer.to_string(),
            "externally-updated-content"
        );
        assert!(!app.document.dirty);
        assert!(app.external_change_prompt.is_none());
        assert!(app.status.contains("重新加载"), "status={}", app.status);
        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn dirty_external_change_prompt_supports_overwrite_reload_dismiss_and_recreate() {
        let root = std::env::temp_dir().join(format!("rc-gui-ext-dirty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("dirty.txt");
        std::fs::write(&file, "base").unwrap();

        let mut app = EditorApp::new(file.clone());
        std::thread::sleep(std::time::Duration::from_millis(100));
        app.insert_text("// local\n");
        assert!(app.document.dirty);
        std::fs::write(&file, "disk-change-one").unwrap();
        assert!(
            wait_for_external_prompt(&mut app, std::time::Duration::from_secs(4)),
            "dirty file did not prompt"
        );
        assert_eq!(app.document.buffer.to_string(), "// local\nbase");
        app.resolve_external_change_prompt(ExternalChangeDecision::OverwriteDisk);
        assert!(!app.document.dirty);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "// local\nbase");
        assert!(app.external_change_prompt.is_none());

        app.insert_text("// dirty-two\n");
        std::fs::write(&file, "disk-change-two-longer").unwrap();
        assert!(wait_for_external_prompt(
            &mut app,
            std::time::Duration::from_secs(4)
        ));
        app.resolve_external_change_prompt(ExternalChangeDecision::ReloadFromDisk);
        assert_eq!(app.document.buffer.to_string(), "disk-change-two-longer");
        assert!(!app.document.dirty);

        app.insert_text("// keep\n");
        std::fs::write(&file, "disk-change-three-even-longer").unwrap();
        assert!(wait_for_external_prompt(
            &mut app,
            std::time::Duration::from_secs(4)
        ));
        app.resolve_external_change_prompt(ExternalChangeDecision::Dismiss);
        assert!(app.document.dirty);
        assert_eq!(
            app.document.buffer.to_string(),
            "// keep\ndisk-change-two-longer"
        );
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "disk-change-three-even-longer"
        );
        std::thread::sleep(std::time::Duration::from_millis(650));
        app.poll_external_changes();
        assert!(app.external_change_prompt.is_none());

        std::fs::remove_file(&file).unwrap();
        assert!(wait_for_external_prompt(
            &mut app,
            std::time::Duration::from_secs(4)
        ));
        assert!(app
            .external_change_prompt
            .as_ref()
            .is_some_and(|prompt| prompt.observed_stamp.is_none()));
        app.resolve_external_change_prompt(ExternalChangeDecision::OverwriteDisk);
        assert!(file.is_file());
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "// keep\ndisk-change-two-longer"
        );
        assert!(!app.document.dirty);
        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn git_fetch_pull_and_sync_status_reload_open_files_and_guard_dirty_tabs() {
        let root = std::env::temp_dir().join(format!("rc-gui-git-remote-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let run_git = |cwd: &Path, args: &[&str]| {
            let output = std::process::Command::new("git")
                .args(args)
                .current_dir(cwd)
                .output()
                .expect("run git");
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        let bare = root.join("remote.git");
        let repo = root.join("repo");
        let peer = root.join("peer");
        run_git(&root, &["init", "--bare", bare.to_str().unwrap()]);
        run_git(&bare, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        run_git(&root, &["init", repo.to_str().unwrap()]);
        run_git(&repo, &["checkout", "-b", "main"]);
        run_git(&repo, &["config", "user.name", "RustCode Test"]);
        run_git(&repo, &["config", "user.email", "test@example.com"]);
        let repo_file = repo.join("data.txt");
        std::fs::write(&repo_file, "initial\n").unwrap();
        run_git(&repo, &["add", "data.txt"]);
        run_git(&repo, &["commit", "-m", "initial"]);
        run_git(&repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
        run_git(&repo, &["push", "-u", "origin", "main"]);
        run_git(
            &root,
            &["clone", bare.to_str().unwrap(), peer.to_str().unwrap()],
        );
        run_git(&peer, &["config", "user.name", "Peer Test"]);
        run_git(&peer, &["config", "user.email", "peer@example.com"]);

        let mut app = EditorApp::new(repo_file.clone());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while app.git.loading && std::time::Instant::now() < deadline {
            app.git.poll();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(app.git.status.sync.upstream.as_deref(), Some("origin/main"));

        std::fs::write(peer.join("data.txt"), "pulled-from-peer-longer\n").unwrap();
        run_git(&peer, &["add", "data.txt"]);
        run_git(&peer, &["commit", "-m", "peer update"]);
        run_git(&peer, &["push", "origin", "main"]);

        app.run_git_remote_action(rc_git::GitRemoteAction::Fetch);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        loop {
            app.poll_git_actions();
            if !app.git.action_loading && app.pending_git_action.is_none() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "fetch timed out: {}",
                app.status
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            app.git.poll();
            if !app.git.loading {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "status refresh timed out"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(
            (app.git.status.sync.ahead, app.git.status.sync.behind),
            (0, 1)
        );

        app.run_git_remote_action(rc_git::GitRemoteAction::Pull);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        loop {
            app.poll_git_actions();
            if !app.git.action_loading && app.pending_git_action.is_none() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "pull timed out: {}",
                app.status
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(
            app.document.buffer.to_string().trim(),
            "pulled-from-peer-longer"
        );
        assert!(!app.document.dirty);
        assert!(app.status.contains("完成"), "status={}", app.status);

        app.insert_text("// dirty\n");
        app.run_git_remote_action(rc_git::GitRemoteAction::Pull);
        assert!(app.status.contains("取消"), "status={}", app.status);
        assert!(!app.git.action_loading);
        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn stash_prompt_creates_stash_and_palette_pops_it_back() {
        let root = std::env::temp_dir().join(format!("rc-gui-git-stash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let run_git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .args(args)
                .current_dir(&root)
                .output()
                .expect("run git");
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        run_git(&["init"]);
        run_git(&["checkout", "-b", "main"]);
        run_git(&["config", "user.name", "RustCode Test"]);
        run_git(&["config", "user.email", "test@example.com"]);
        let tracked = root.join("tracked.txt");
        let untracked = root.join("untracked.txt");
        std::fs::write(&tracked, "base\n").unwrap();
        run_git(&["add", "tracked.txt"]);
        run_git(&["commit", "-m", "initial"]);

        let mut app = EditorApp::new(tracked.clone());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while app.git.loading && std::time::Instant::now() < deadline {
            app.git.poll();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(app.git.status.is_repo);
        std::thread::sleep(std::time::Duration::from_millis(100));
        std::fs::write(&tracked, "modified-for-stash\n").unwrap();
        std::fs::write(&untracked, "new-untracked\n").unwrap();

        app.open_git_stash_prompt();
        let prompt = app.git_stash_prompt.as_mut().expect("stash prompt");
        prompt.message = "WIP UI test".into();
        prompt.include_untracked = true;
        app.submit_git_stash_prompt();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        loop {
            app.poll_git_actions();
            app.poll_external_changes();
            if !app.git.action_loading && app.pending_git_action.is_none() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "stash push timed out: {}",
                app.status
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(std::fs::read_to_string(&tracked).unwrap().trim(), "base");
        assert!(!untracked.exists());
        let stashes = rc_git::list_stashes(&root).unwrap();
        assert_eq!(stashes.len(), 1);
        assert_eq!(stashes[0].message, "WIP UI test");
        assert_eq!(app.document.buffer.to_string().trim(), "base");
        assert!(!app.document.dirty);

        app.open_stash_palette();
        assert_eq!(app.palette_stashes.len(), 1);
        assert_eq!(app.stash_indices(), vec![0]);
        app.apply_stash_at(0, true);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        loop {
            app.poll_git_actions();
            app.poll_external_changes();
            if !app.git.action_loading && app.pending_git_action.is_none() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "stash pop timed out: {}",
                app.status
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(
            std::fs::read_to_string(&tracked).unwrap().trim(),
            "modified-for-stash"
        );
        assert!(untracked.exists());
        assert!(rc_git::list_stashes(&root).unwrap().is_empty());
        assert_eq!(app.document.buffer.to_string().trim(), "modified-for-stash");
        assert!(!app.document.dirty);
        assert!(app.external_change_prompt.is_none());
        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn branch_palette_switches_clean_workspace_and_blocks_dirty_tabs() {
        let root = std::env::temp_dir().join(format!("rc-gui-branches-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .args(args)
                .current_dir(&root)
                .output()
                .expect("run git");
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init"]);
        git(&["config", "user.name", "RustCode Test"]);
        git(&["config", "user.email", "test@example.com"]);
        let file = root.join("main.rs");
        std::fs::write(&file, "fn main() {}\n").unwrap();
        git(&["add", "main.rs"]);
        git(&["commit", "-m", "initial"]);
        let initial = rc_git::status(&root).unwrap().branch.unwrap();
        git(&["checkout", "-b", "feature"]);
        git(&["checkout", &initial]);

        let mut app = EditorApp::new(file);
        app.open_branch_palette();
        let feature_index = app
            .palette_branches
            .iter()
            .position(|branch| branch.name == "feature")
            .expect("feature branch in palette");
        assert!(app.branch_indices().contains(&feature_index));
        app.activate_branch(feature_index);
        assert_eq!(
            rc_git::status(&root).unwrap().branch.as_deref(),
            Some("feature")
        );
        assert!(app.status.contains("feature"), "status={}", app.status);

        app.insert_text("// dirty\n");
        assert!(app.document.dirty);
        app.open_branch_palette();
        let initial_index = app
            .palette_branches
            .iter()
            .position(|branch| branch.name == initial)
            .expect("initial branch in palette");
        app.activate_branch(initial_index);
        assert!(app.status.contains("未保存"), "status={}", app.status);
        assert_eq!(
            rc_git::status(&root).unwrap().branch.as_deref(),
            Some("feature")
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn comment_prefix_follows_language() {
        assert_eq!(comment_prefix_for_path(Path::new("a.rs")), Some("//"));
        assert_eq!(comment_prefix_for_path(Path::new("a.py")), Some("#"));
        assert_eq!(comment_prefix_for_path(Path::new("README.md")), None);
    }

    #[test]
    fn ctrl_d_multiedit_and_undo() {
        let dir = std::env::temp_dir().join(format!("rc-gui-multi-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("multi.txt");
        std::fs::write(&path, "cat dog cat\n").unwrap();

        let mut app = EditorApp::new(path);
        app.add_selection_to_next_match();
        assert_eq!(app.document.anchor, Point::new(0, 0));
        assert_eq!(app.document.cursor, Point::new(0, 3));
        assert!(app.document.extra_selections.is_empty());

        app.add_selection_to_next_match();
        assert_eq!(app.document.cursor, Point::new(0, 11));
        assert_eq!(app.document.extra_selections, vec![(0, 3)]);
        assert_eq!(app.all_selection_columns_for_line(0), vec![(0, 3), (8, 11)]);

        app.insert_text("fox");
        assert_eq!(app.document.buffer.to_string(), "fox dog fox\n");
        assert_eq!(app.document.extra_selections, vec![(3, 3)]);
        assert_eq!(app.document.cursor, Point::new(0, 11));
        assert!(app.document.history.can_undo());

        let ctx = egui::Context::default();
        app.execute_command("edit.undo", &ctx);
        assert_eq!(app.document.buffer.to_string(), "cat dog cat\n");
        assert!(app.document.extra_selections.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn interactive_benchmark_verifies_typing_and_scrolling_samples() {
        let report = run_interactive_benchmarks(4).expect("interactive benchmark");
        assert_eq!(report["schemaVersion"], 1);
        assert_eq!(report["syntaxEngine"], "tree-sitter");
        assert_eq!(report["syntaxMode"], "incremental-edit");
        assert_eq!(report["scenarios"]["typingInsertedChars"], 4);
        assert_eq!(report["scenarios"]["rustTypingInsertedChars"], 4);
        assert_eq!(report["scenarios"]["rustTypingIncrementalReparses"], 8);
        assert!(
            report["scenarios"]["rustTypingOutlineFlushMs"]
                .as_f64()
                .unwrap()
                > 0.0
        );
        assert!(
            report["scenarios"]["rustTypingOutlineWorkerMs"]
                .as_f64()
                .unwrap()
                > 0.0
        );
        assert_eq!(
            report["scenarios"]["rustTypingOutlineSymbolsAfterFlush"],
            2_000
        );
        assert!(report["scenarios"]["scrollMaxOffsetPx"].as_f64().unwrap() > 0.5);
        let results = report["results"].as_array().unwrap();
        assert_eq!(results.len(), 3);
        for result in results {
            assert_eq!(result["iterations"], 4);
            let p50 = result["p50Ms"].as_f64().unwrap();
            let p99 = result["p99Ms"].as_f64().unwrap();
            assert!(p50 > 0.0, "{result}");
            assert!(p99 >= p50, "{result}");
        }

        let baseline = run_interactive_benchmarks_with_mode(2, false)
            .expect("full-reparse benchmark baseline");
        assert_eq!(baseline["syntaxEngine"], "tree-sitter");
        assert_eq!(baseline["syntaxMode"], "full-reparse-baseline");
        assert_eq!(baseline["scenarios"]["rustTypingIncrementalReparses"], 0);
        assert_eq!(baseline["scenarios"]["rustTypingInsertedChars"], 2);
    }

    #[test]
    fn command_palette_filters_by_id_or_title() {
        assert_eq!(filtered_commands("").len(), COMMANDS.len());
        let by_id = filtered_commands("togglecomment");
        assert_eq!(by_id.len(), 1);
        assert_eq!(by_id[0].0, "edit.toggleComment");
        let by_title = filtered_commands("保存");
        assert_eq!(by_title[0].0, "workbench.action.save");
        assert!(filtered_commands("不存在的命令").is_empty());
    }

    #[test]
    fn workspace_wasm_extension_is_listed_filtered_and_executed() {
        let root = std::env::temp_dir().join(format!("rc-gui-wasm-ext-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let extensions = root.join(".rustcode").join("extensions");
        let demo = extensions.join("demo");
        let broken = extensions.join("broken");
        std::fs::create_dir_all(&demo).unwrap();
        std::fs::create_dir_all(&broken).unwrap();
        std::fs::write(root.join("sample.txt"), "hello\n").unwrap();
        std::fs::write(broken.join("package.json"), "{ broken json").unwrap();

        let response = r#"{"ok":true,"result":{"message":"hello"}}"#;
        let log_message = "guest ready";
        let wat_escape =
            |bytes: &[u8]| -> String { bytes.iter().map(|byte| format!("\\{byte:02x}")).collect() };
        let response_escaped = wat_escape(response.as_bytes());
        let log_escaped = wat_escape(log_message.as_bytes());
        let wat_source = format!(
            r#"(module
              (import "rustcode" "log" (func $log (param i32 i32 i32) (result i32)))
              (memory (export "memory") 1)
              (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0)
              (func (export "rustcode_dispatch") (param i32 i32) (result i64)
                (drop (call $log (i32.const 2) (i32.const 768) (i32.const {})))
                i64.const 256
                i64.const 32
                i64.shl
                i64.const {}
                i64.or)
              (data (i32.const 256) "{}")
              (data (i32.const 768) "{}"))"#,
            log_message.len(),
            response.len(),
            response_escaped,
            log_escaped
        );
        std::fs::write(demo.join("demo.wasm"), wat::parse_str(&wat_source).unwrap()).unwrap();
        std::fs::write(
            demo.join("package.json"),
            r#"{
              "name": "demo",
              "displayName": "Demo Extension",
              "version": "0.1.0",
              "engines": { "rustcode": "^0.1" },
              "activationEvents": ["onCommand:demo.greet"],
              "contributes": {
                "commands": [
                  { "command": "demo.greet", "title": "Greet", "category": "WasmDemo" }
                ]
              },
              "main": "./demo.wasm",
              "permissions": []
            }"#,
        )
        .unwrap();

        let mut app = EditorApp::new(root.join("sample.txt"));
        assert_eq!(app.extension_load_failures.len(), 1);
        assert!(app.extension_load_failures[0].contains("broken"));

        let all = app.command_palette_entries();
        assert!(all
            .iter()
            .any(|(id, title)| id == "demo.greet" && title == "WasmDemo: Greet"));
        app.palette_query = "greet".into();
        let filtered = app.command_palette_entries();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].0, "demo.greet");
        app.palette_query = "保存".into();
        let filtered = app.command_palette_entries();
        assert!(filtered.iter().any(|(id, _)| id == "workbench.action.save"));
        assert!(!filtered.iter().any(|(id, _)| id == "demo.greet"));
        app.palette_query.clear();

        let ctx = egui::Context::default();
        app.execute_command("demo.greet", &ctx);
        assert!(app.status.contains("扩展命令完成"), "{}", app.status);
        assert_eq!(app.bottom_panel, Some(BottomPanelTab::Output));
        let channel = app.active_output_channel.clone().unwrap();
        assert_eq!(channel, "扩展: Demo Extension");
        let output = &app.task_outputs[&channel];
        assert!(output.text.contains("guest ready"), "{}", output.text);
        assert!(output.text.contains("hello"), "{}", output.text);
        assert_eq!(output.exit_code, Some(0));
        assert!(!output.running);
        assert!(app.extensions.drain_logs().is_empty());

        drop(app);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn selection_replacement_uses_single_transaction() {
        let dir = std::env::temp_dir().join(format!("rc-gui-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sample.txt");
        std::fs::write(&path, "abc\ndef\n").unwrap();

        let mut app = EditorApp::new(path.clone());
        app.document.anchor = Point::new(0, 0);
        app.document.cursor = Point::new(0, 3);
        assert_eq!(app.all_selection_columns_for_line(0), vec![(0, 3)]);
        assert!(app.all_selection_columns_for_line(1).is_empty());

        app.insert_text("xyz");
        assert_eq!(app.document.buffer.to_string(), "xyz\ndef\n");
        assert!(!app.has_selection());

        // 单事务撤销应同时还原「删除选区 + 插入」两步
        app.document.history.undo(&mut app.document.buffer);
        assert_eq!(app.document.buffer.to_string(), "abc\ndef\n");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preedit_job_inserts_composition_text() {
        let line = rc_ui::Line {
            number: 1,
            spans: vec![rc_ui::StyledSpan::new("ab", rc_ui::Style::default())],
            is_cursor_line: true,
        };
        let job = build_preedit_job(
            &line,
            "中文",
            Point::new(0, 1),
            &Theme::dark_default(),
            DEFAULT_FONT_SIZE,
        );
        assert_eq!(job.text, "a中文b");
    }

    fn run_git_fixture(root: &Path, args: &[&str]) -> std::process::Output {
        std::process::Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .expect("run git")
    }

    fn git_ok(root: &Path, args: &[&str]) {
        let output = run_git_fixture(root, args);
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn create_merge_conflict_fixture(name: &str) -> (PathBuf, PathBuf, String) {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-conflict-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        git_ok(&root, &["init"]);
        git_ok(&root, &["checkout", "-b", "main"]);
        git_ok(&root, &["config", "user.name", "RustCode Test"]);
        git_ok(&root, &["config", "user.email", "test@example.com"]);
        git_ok(&root, &["config", "core.autocrlf", "false"]);
        git_ok(&root, &["config", "merge.conflictStyle", "merge"]);
        git_ok(&root, &["config", "rerere.enabled", "false"]);

        let file = root.join("merge.txt");
        let base = "top\nbase-one\na\nb\nc\nd\ne\nf\nbase-two\nbottom\n";
        let current = "top\ncurrent-one\na\nb\nc\nd\ne\nf\ncurrent-two\nbottom\n";
        let incoming = "top\nincoming-one\na\nb\nc\nd\ne\nf\nincoming-two\nbottom\n";
        std::fs::write(&file, base).unwrap();
        git_ok(&root, &["add", "merge.txt"]);
        git_ok(&root, &["commit", "-m", "base"]);
        git_ok(&root, &["checkout", "-b", "feature"]);
        std::fs::write(&file, incoming).unwrap();
        git_ok(&root, &["commit", "-am", "incoming changes"]);
        git_ok(&root, &["checkout", "main"]);
        std::fs::write(&file, current).unwrap();
        git_ok(&root, &["commit", "-am", "current changes"]);

        let merge = run_git_fixture(&root, &["merge", "feature"]);
        assert!(
            !merge.status.success(),
            "merge unexpectedly succeeded: {}",
            String::from_utf8_lossy(&merge.stdout)
        );
        let conflicted = std::fs::read_to_string(&file).unwrap();
        assert!(conflicted.contains("<<<<<<< HEAD"), "merge markers missing");
        let canonical_root = std::fs::canonicalize(&root).unwrap();
        let canonical_file = std::fs::canonicalize(&file).unwrap();
        (canonical_root, canonical_file, conflicted)
    }

    fn wait_for_git_idle(app: &mut EditorApp) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(6);
        loop {
            app.git.poll();
            if !app.git.loading {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "git status timed out: {:?}",
                app.git.error
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    fn wait_for_blame_idle(app: &mut EditorApp) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        loop {
            app.git_blame.poll();
            if !app.git_blame.loading {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "git blame timed out: {:?}",
                app.git_blame.error
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    fn wait_for_git_commit_view(app: &mut EditorApp) {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            app.poll_git_commit();
            if app
                .git_commit_view
                .as_ref()
                .is_some_and(|view| !view.loading)
            {
                break;
            }
            assert!(Instant::now() < deadline, "git commit view timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn wait_for_quick_diff_idle(app: &mut EditorApp) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        loop {
            app.quick_diff.poll();
            if !app.quick_diff.loading {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "git quick diff timed out: {:?}",
                app.quick_diff.error
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    fn shape_has_fill(shape: &egui::Shape, color: Color32) -> bool {
        match shape {
            egui::Shape::Rect(rect) => rect.fill == color,
            egui::Shape::Path(path) => path.fill == color,
            egui::Shape::Vec(shapes) => shapes.iter().any(|shape| shape_has_fill(shape, color)),
            _ => false,
        }
    }

    #[test]
    fn merge_conflict_workflow_resolves_navigates_undoes_and_stages_real_merge() {
        let (root, file, conflicted) = create_merge_conflict_fixture("workflow");
        let mut app = EditorApp::new(file.clone());
        wait_for_git_idle(&mut app);
        assert!(app.git.status.changes.iter().any(|change| {
            change.kind == rc_git::GitChangeKind::Conflict && same_file_path(&change.path, &file)
        }));
        let conflicts = app.active_file_conflicts();
        assert_eq!(
            conflicts.len(),
            2,
            "expected two real merge conflict blocks"
        );
        assert_eq!(app.document.buffer.to_string(), conflicted);

        let ctx = egui::Context::default();
        super::shell::configure_style(&ctx);
        let frame = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1440.0, 900.0),
            )),
            ..Default::default()
        };
        // egui measures floating Areas on their first pass and paints them on the next.
        for _ in 0..2 {
            let mut pass = ctx.run_ui(frame(), |ui| {
                super::shell::render_conflict_bar(&mut app, ui.max_rect(), &ctx)
            });
            pass.textures_delta.clear();
        }
        let mut output = ctx.run_ui(frame(), |ui| {
            super::shell::render_conflict_bar(&mut app, ui.max_rect(), &ctx)
        });
        output.textures_delta.clear();
        let bar_debug = format!("{:?}", output.shapes);
        assert!(
            bar_debug.contains("Git 冲突"),
            "conflict bar was not rendered: {bar_debug}"
        );

        assert!(app.goto_next_conflict());
        assert_eq!(
            app.document.buffer.point_to_char(app.document.cursor),
            conflicts[0].start
        );
        assert!(app.goto_next_conflict());
        assert_eq!(
            app.document.buffer.point_to_char(app.document.cursor),
            conflicts[1].start
        );
        assert!(app.goto_next_conflict());
        assert_eq!(
            app.document.buffer.point_to_char(app.document.cursor),
            conflicts[0].start
        );
        assert!(app.goto_previous_conflict());
        assert_eq!(
            app.document.buffer.point_to_char(app.document.cursor),
            conflicts[1].start
        );

        // Cursor on a separator marker must not guess which side to accept.
        let separator = app
            .document
            .buffer
            .char_to_point(conflicts[1].separator_start);
        app.document.cursor = separator;
        app.document.anchor = separator;
        assert!(!app.accept_conflict_selection());
        assert!(app.status.contains("分隔标记"), "status={}", app.status);
        assert_eq!(app.document.buffer.to_string(), conflicted);

        // Accept Selection uses the cursor side and is one undoable edit.
        let ours_two = app.document.buffer.char_to_point(conflicts[1].ours_start);
        app.document.cursor = ours_two;
        app.document.anchor = ours_two;
        assert!(app.accept_conflict_selection());
        let after_selection = app.document.buffer.to_string();
        assert!(after_selection.contains("current-two"));
        assert!(!after_selection.contains("incoming-two"));
        assert!(after_selection.contains("incoming-one"));
        assert_eq!(find_conflicts(&after_selection).len(), 1);
        assert!(app.goto_next_conflict());
        let remaining_after_selection = app.active_file_conflicts();
        assert_eq!(
            app.document.buffer.point_to_char(app.document.cursor),
            remaining_after_selection[0].start
        );
        assert!(!app.goto_next_conflict());
        assert!(
            app.status.contains("没有其他合并冲突"),
            "status={}",
            app.status
        );

        app.execute_command("edit.undo", &ctx);
        assert_eq!(app.document.buffer.to_string(), conflicted);
        assert_eq!(find_conflicts(&app.document.buffer.to_string()).len(), 2);

        // Staging while dirty must never mark stale on-disk markers as resolved.
        app.toggle_git_stage(file.clone(), false);
        assert!(app.status.contains("请先保存"), "status={}", app.status);
        assert!(rc_git::status(&root).unwrap().changes.iter().any(|change| {
            change.kind == rc_git::GitChangeKind::Conflict && same_file_path(&change.path, &file)
        }));

        app.execute_command("merge-conflict.accept.all-incoming", &ctx);
        let incoming_text = app.document.buffer.to_string();
        let expected_incoming = "top\nincoming-one\na\nb\nc\nd\ne\nf\nincoming-two\nbottom\n";
        assert_eq!(incoming_text, expected_incoming);
        assert!(
            app.status.contains("全部 2 处冲突"),
            "status={}",
            app.status
        );
        app.execute_command("edit.undo", &ctx);
        assert_eq!(app.document.buffer.to_string(), conflicted);

        app.execute_command("merge-conflict.accept.all-both", &ctx);
        let both_text = app.document.buffer.to_string();
        assert!(find_conflicts(&both_text).is_empty());
        let cur_one = both_text.find("current-one").unwrap();
        let inc_one = both_text.find("incoming-one").unwrap();
        let cur_two = both_text.find("current-two").unwrap();
        let inc_two = both_text.find("incoming-two").unwrap();
        assert!(cur_one < inc_one && inc_one < cur_two && cur_two < inc_two);
        app.execute_command("edit.undo", &ctx);
        assert_eq!(app.document.buffer.to_string(), conflicted);

        app.execute_command("merge-conflict.accept.all-current", &ctx);
        let expected_current = "top\ncurrent-one\na\nb\nc\nd\ne\nf\ncurrent-two\nbottom\n";
        assert_eq!(app.document.buffer.to_string(), expected_current);
        assert!(find_conflicts(expected_current).is_empty());
        assert!(app.document.dirty);
        app.save();
        assert!(!app.document.dirty);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), expected_current);

        app.toggle_git_stage(file.clone(), false);
        assert!(app.status.contains("标记为已解决"), "status={}", app.status);
        wait_for_git_idle(&mut app);
        let resolved_status = rc_git::status(&root).unwrap();
        assert!(resolved_status
            .changes
            .iter()
            .all(|change| change.kind != rc_git::GitChangeKind::Conflict));
        // Accepting all current changes yields a tree identical to HEAD, so
        // status is clean even though the merge is still in progress.
        let unmerged = run_git_fixture(&root, &["ls-files", "-u"]);
        assert!(unmerged.status.success());
        assert!(
            unmerged.stdout.is_empty(),
            "index still has unresolved entries: {}",
            String::from_utf8_lossy(&unmerged.stdout)
        );
        assert!(root.join(".git").join("MERGE_HEAD").is_file());
        assert!(app.active_file_conflicts().is_empty());
        git_ok(&root, &["commit", "--no-edit"]);
        let parents = run_git_fixture(&root, &["rev-list", "--parents", "-n", "1", "HEAD"]);
        assert!(parents.status.success());
        assert_eq!(
            String::from_utf8_lossy(&parents.stdout)
                .split_whitespace()
                .count(),
            3,
            "merge commit should have two parents"
        );

        output = ctx.run_ui(frame(), |ui| {
            super::shell::render_conflict_bar(&mut app, ui.max_rect(), &ctx)
        });
        output.textures_delta.clear();
        assert!(!format!("{:?}", output.shapes).contains("Git 冲突"));

        assert!(COMMANDS
            .iter()
            .any(|(id, _)| *id == "merge-conflict.accept.all-current"));
        assert!(COMMANDS
            .iter()
            .any(|(id, _)| *id == "merge-conflict.previous"));
        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn merge_conflict_auto_navigate_setting_moves_to_next_block() {
        let (root, file, _) = create_merge_conflict_fixture("auto-nav");
        let mut app = EditorApp::new(file);
        wait_for_git_idle(&mut app);
        app.settings.extra =
            serde_json::json!({"merge-conflict.autoNavigateNextConflict.enabled": true});
        let conflicts = app.active_file_conflicts();
        assert_eq!(conflicts.len(), 2);
        let first_start = app.document.buffer.char_to_point(conflicts[0].start);
        app.document.cursor = first_start;
        app.document.anchor = first_start;
        assert!(app.resolve_git_conflict(ConflictChoice::Current));
        let remaining = app.active_file_conflicts();
        assert_eq!(remaining.len(), 1);
        assert_eq!(
            app.document.buffer.point_to_char(app.document.cursor),
            remaining[0].start
        );
        assert!(
            app.status.contains("已转到第 1 / 1 处冲突"),
            "status={}",
            app.status
        );
        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn git_blame_status_editor_decoration_toggles_and_refresh_after_save() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-blame-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        git_ok(&root, &["init"]);
        git_ok(&root, &["checkout", "-b", "main"]);
        git_ok(&root, &["config", "user.name", "RustCode Test"]);
        git_ok(&root, &["config", "user.email", "test@example.com"]);
        git_ok(&root, &["config", "core.autocrlf", "false"]);
        let file = root.join("blame.txt");
        std::fs::write(&file, "alpha\nbeta\n").unwrap();
        git_ok(&root, &["add", "blame.txt"]);
        git_ok(&root, &["commit", "-m", "initial blame subject"]);
        std::fs::write(&file, "alpha\nbeta changed\n").unwrap();
        git_ok(&root, &["commit", "-am", "second blame subject"]);
        std::fs::create_dir_all(root.join(".rustcode")).unwrap();
        std::fs::write(
            root.join(".rustcode/settings.json"),
            r#"{
                "git.blame.editorDecoration.enabled": true,
                "git.blame.editorDecoration.template": "${hashShort} ${subject}, ${authorName}",
                "git.blame.statusBarItem.enabled": true,
                "git.blame.statusBarItem.template": "${authorName}: ${subject}",
                "git.commitShortHashLength": 8
            }"#,
        )
        .unwrap();
        let canonical_root = std::fs::canonicalize(&root).unwrap();
        let canonical_file = std::fs::canonicalize(&file).unwrap();

        let mut app = EditorApp::new(canonical_file);
        wait_for_blame_idle(&mut app);
        assert!(app.git_blame.error.is_none(), "{:?}", app.git_blame.error);
        let now = crate::blame::unix_now();
        let first = app.git_blame.line_info(1).expect("line 1 blame").clone();
        assert_eq!(first.author, "RustCode Test");
        assert_eq!(first.summary, "initial blame subject");
        let second = app.git_blame.line_info(2).expect("line 2 blame").clone();
        assert_eq!(second.summary, "second blame subject");
        let expected_status = "RustCode Test: initial blame subject";
        let expected_editor = format!(
            "{} initial blame subject, RustCode Test",
            &first.commit[..8]
        );
        assert_eq!(
            app.git_blame.status_label(1, now).as_deref(),
            Some(expected_status)
        );
        assert_eq!(
            app.git_blame.editor_label(1, now).as_deref(),
            Some(expected_editor.as_str())
        );

        let ctx = egui::Context::default();
        super::shell::configure_style(&ctx);
        let frame = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1440.0, 900.0),
            )),
            ..Default::default()
        };

        app.execute_command("git.viewCommit", &ctx);
        assert!(app
            .git_commit_view
            .as_ref()
            .is_some_and(|view| view.loading));
        wait_for_git_commit_view(&mut app);
        let view = app.git_commit_view.as_ref().expect("commit view");
        assert!(view.error.is_none(), "{:?}", view.error);
        let details = view.details.as_ref().expect("commit details");
        assert_eq!(details.subject, "initial blame subject");
        assert_eq!(details.author, "RustCode Test");
        assert!(details.diff.contains("blame.txt"));
        assert!(details.diff.contains("+alpha"));
        assert_eq!(details.parents.len(), 0);
        let mut warmup = ctx.run_ui(frame(), |ui| super::shell::render_workbench(&mut app, ui));
        warmup.textures_delta.clear();
        let mut output = ctx.run_ui(frame(), |ui| super::shell::render_workbench(&mut app, ui));
        output.textures_delta.clear();
        let debug = format!("{:?}", output.shapes);
        assert!(
            debug.contains("initial blame subject"),
            "commit subject missing: {debug}"
        );
        assert!(
            debug.contains("RustCode Test <test@example.com>"),
            "commit metadata missing: {debug}"
        );
        assert!(
            debug.contains("变更统计与补丁") || debug.contains("+alpha"),
            "commit patch missing: {debug}"
        );
        assert!(
            debug.contains(expected_status),
            "status bar blame missing: {debug}"
        );
        assert!(
            debug.contains(&expected_editor),
            "editor blame decoration missing: {debug}"
        );
        app.execute_command("git.closeCommit", &ctx);
        assert!(app.git_commit_view.is_none());

        app.execute_command("git.blame.toggleStatusBarItem", &ctx);
        assert!(app.git_blame.status_label(1, now).is_none());
        assert!(app.git_blame.editor_label(1, now).is_some());
        assert!(app.status.contains("已隐藏 Git Blame 状态栏项"));
        app.execute_command("git.blame.toggleEditorDecoration", &ctx);
        assert!(app.git_blame.editor_label(1, now).is_none());
        assert!(app.status.contains("已隐藏 Git Blame 编辑器装饰"));
        app.execute_command("git.blame.toggleStatusBarItem", &ctx);
        wait_for_blame_idle(&mut app);
        assert!(app.git_blame.status_label(1, now).is_some());

        app.insert_text("edited ");
        assert!(app.document.dirty);
        app.execute_command("git.viewCommit", &ctx);
        assert!(app.git_commit_view.is_none());
        assert!(app.status.contains("尚未提交"), "{}", app.status);
        assert_eq!(
            app.git_blame.status_label(1, now).as_deref(),
            Some("未提交更改")
        );
        app.save();
        assert!(!app.document.dirty);
        wait_for_blame_idle(&mut app);
        assert!(app.git_blame.error.is_none(), "{:?}", app.git_blame.error);
        assert_eq!(
            app.git_blame.status_label(1, now).as_deref(),
            Some("未提交更改")
        );
        let line_two = app
            .document
            .buffer
            .char_to_point(app.document.buffer.line_to_char(1));
        app.document.cursor = line_two;
        app.document.anchor = line_two;
        assert_eq!(
            app.git_blame.status_label(2, now).as_deref(),
            Some("RustCode Test: second blame subject")
        );
        assert!(app
            .git_blame
            .tooltip(2)
            .unwrap()
            .contains("second blame subject"));

        drop(app);
        let _ = std::fs::remove_dir_all(canonical_root);
    }

    fn shape_tree_contains_fill(shape: &egui::Shape, target: egui::Color32) -> bool {
        match shape {
            egui::Shape::Rect(rect) => rect.fill == target,
            egui::Shape::Vec(shapes) => shapes
                .iter()
                .any(|shape| shape_tree_contains_fill(shape, target)),
            _ => false,
        }
    }

    #[test]
    fn side_by_side_diff_rows_align_context_modifications_and_removals() {
        let hunk = rc_git::DiffHunk {
            old_start: 10,
            old_lines: 4,
            new_start: 20,
            new_lines: 3,
            lines: vec![
                rc_git::DiffLine {
                    kind: rc_git::DiffLineKind::Context,
                    text: "keep".into(),
                },
                rc_git::DiffLine {
                    kind: rc_git::DiffLineKind::Removed,
                    text: "old-one".into(),
                },
                rc_git::DiffLine {
                    kind: rc_git::DiffLineKind::Removed,
                    text: "old-two".into(),
                },
                rc_git::DiffLine {
                    kind: rc_git::DiffLineKind::Added,
                    text: "new-one".into(),
                },
                rc_git::DiffLine {
                    kind: rc_git::DiffLineKind::Context,
                    text: "tail".into(),
                },
            ],
        };
        let rows = side_by_side_diff_rows(&hunk);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].kind, SideBySideDiffKind::Context);
        assert_eq!((rows[0].old_line, rows[0].new_line), (Some(10), Some(20)));
        assert_eq!(rows[1].kind, SideBySideDiffKind::Modified);
        assert_eq!(rows[1].old_text, Some("old-one"));
        assert_eq!(rows[1].new_text, Some("new-one"));
        assert_eq!((rows[1].old_line, rows[1].new_line), (Some(11), Some(21)));
        assert_eq!(rows[2].kind, SideBySideDiffKind::Removed);
        assert_eq!(rows[2].old_text, Some("old-two"));
        assert_eq!(rows[2].new_text, None);
        assert_eq!((rows[2].old_line, rows[2].new_line), (Some(12), None));
        assert_eq!(rows[3].kind, SideBySideDiffKind::Context);
        assert_eq!((rows[3].old_line, rows[3].new_line), (Some(13), Some(22)));

        let insertion = rc_git::DiffHunk {
            old_start: 5,
            old_lines: 0,
            new_start: 6,
            new_lines: 1,
            lines: vec![rc_git::DiffLine {
                kind: rc_git::DiffLineKind::Added,
                text: "inserted".into(),
            }],
        };
        let rows = side_by_side_diff_rows(&insertion);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, SideBySideDiffKind::Added);
        assert_eq!((rows[0].old_line, rows[0].new_line), (None, Some(6)));
        assert_eq!(rows[0].old_text, None);
        assert_eq!(rows[0].new_text, Some("inserted"));
    }

    #[test]
    fn inline_diff_cache_maps_side_by_side_rows_and_unified_lines() {
        let hunk = rc_git::DiffHunk {
            old_start: 1,
            old_lines: 3,
            new_start: 1,
            new_lines: 1,
            lines: vec![
                rc_git::DiffLine {
                    kind: rc_git::DiffLineKind::Removed,
                    text: "let x = 1;".into(),
                },
                rc_git::DiffLine {
                    kind: rc_git::DiffLineKind::Added,
                    text: "let y = 2;".into(),
                },
                rc_git::DiffLine {
                    kind: rc_git::DiffLineKind::Removed,
                    text: "only-old".into(),
                },
                rc_git::DiffLine {
                    kind: rc_git::DiffLineKind::Context,
                    text: "keep".into(),
                },
            ],
        };
        let rows = side_by_side_diff_rows(&hunk);
        let cache = build_inline_diff_hunk(&hunk);
        assert_eq!(cache.rows.len(), rows.len());
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].kind, SideBySideDiffKind::Modified);
        assert_eq!(cache.rows[0].old_ranges, vec![4..5, 8..9]);
        assert_eq!(cache.rows[0].new_ranges, vec![4..5, 8..9]);
        assert_eq!(rows[1].kind, SideBySideDiffKind::Removed);
        assert!(cache.rows[1].old_ranges.is_empty());
        assert!(cache.rows[1].new_ranges.is_empty());
        assert_eq!(rows[2].kind, SideBySideDiffKind::Context);
        assert!(cache.rows[2].old_ranges.is_empty());

        // Unified lines keep their own side's ranges; unpaired and context
        // lines rely on whole-line backgrounds only.
        assert_eq!(cache.unified.len(), hunk.lines.len());
        assert_eq!(cache.unified[0], Some(vec![4..5, 8..9]));
        assert_eq!(cache.unified[1], Some(vec![4..5, 8..9]));
        assert_eq!(cache.unified[2], None);
        assert_eq!(cache.unified[3], None);

        // The per-file cache stays parallel to FileDiff::hunks.
        let file = rc_git::FileDiff {
            path: PathBuf::from("demo.rs"),
            old_path: None,
            hunks: vec![hunk],
            binary: false,
        };
        let cache = build_inline_diff_cache(std::slice::from_ref(&file));
        assert_eq!(cache.len(), 1);
        assert_eq!(cache[0].len(), 1);
    }

    #[test]
    fn git_diff_window_renders_side_by_side_and_unified_modes() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-git-diff-modes-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("main.txt");
        std::fs::write(&path, "keep\nnew-one\ntail\n").unwrap();
        let mut app = EditorApp::new(path);
        let path = app.document.path.clone();
        let hunk = rc_git::DiffHunk {
            old_start: 1,
            old_lines: 3,
            new_start: 1,
            new_lines: 3,
            lines: vec![
                rc_git::DiffLine {
                    kind: rc_git::DiffLineKind::Context,
                    text: "keep".into(),
                },
                rc_git::DiffLine {
                    kind: rc_git::DiffLineKind::Removed,
                    text: "old-one".into(),
                },
                rc_git::DiffLine {
                    kind: rc_git::DiffLineKind::Added,
                    text: "new-one".into(),
                },
                rc_git::DiffLine {
                    kind: rc_git::DiffLineKind::Context,
                    text: "tail".into(),
                },
            ],
        };
        app.git_diff = Some(GitDiffView::new(
            path.clone(),
            false,
            vec![rc_git::FileDiff {
                path,
                old_path: None,
                hunks: vec![hunk],
                binary: false,
            }],
            true,
        ));
        let ctx = egui::Context::default();
        super::shell::configure_style(&ctx);
        let frame = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1400.0, 900.0),
            )),
            ..Default::default()
        };
        for _ in 0..40 {
            let mut warmup = ctx.run_ui(frame(), |ui| super::shell::render_workbench(&mut app, ui));
            warmup.textures_delta.clear();
        }
        let mut rendered = ctx.run_ui(frame(), |ui| super::shell::render_workbench(&mut app, ui));
        rendered.textures_delta.clear();
        let side_by_side = format!("{:?}", rendered.shapes);
        assert!(
            side_by_side.contains("并排"),
            "side-by-side control missing"
        );
        assert!(side_by_side.contains("统一"), "unified control missing");
        assert!(side_by_side.contains("old-one"));
        assert!(side_by_side.contains("new-one"));
        assert!(side_by_side.contains("keep"));
        let removed_inline = egui::Color32::from_rgb(0x7a, 0x2b, 0x2b);
        let added_inline = egui::Color32::from_rgb(0x2d, 0x5d, 0x35);
        assert!(
            rendered
                .shapes
                .iter()
                .any(|clipped| shape_tree_contains_fill(&clipped.shape, removed_inline)),
            "side-by-side view must paint a character-level removed highlight"
        );
        assert!(
            rendered
                .shapes
                .iter()
                .any(|clipped| shape_tree_contains_fill(&clipped.shape, added_inline)),
            "side-by-side view must paint a character-level added highlight"
        );

        app.git_diff.as_mut().unwrap().side_by_side = false;
        // Newly opened egui windows fade in, so advance enough frames for the
        // overlay opacity to settle before matching exact highlight colors.
        for _ in 0..40 {
            let mut warmup = ctx.run_ui(frame(), |ui| super::shell::render_workbench(&mut app, ui));
            warmup.textures_delta.clear();
        }
        let mut rendered = ctx.run_ui(frame(), |ui| super::shell::render_workbench(&mut app, ui));
        rendered.textures_delta.clear();
        let unified = format!("{:?}", rendered.shapes);
        assert!(unified.contains("-old-one"), "unified removed line missing");
        assert!(unified.contains("+new-one"), "unified added line missing");
        assert!(
            rendered
                .shapes
                .iter()
                .any(|clipped| shape_tree_contains_fill(&clipped.shape, removed_inline)),
            "unified view must paint a character-level removed highlight"
        );
        assert!(
            rendered
                .shapes
                .iter()
                .any(|clipped| shape_tree_contains_fill(&clipped.shape, added_inline)),
            "unified view must paint a character-level added highlight"
        );
        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn git_quick_diff_renders_gutter_marks_refreshes_and_stages() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-quick-diff-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        git_ok(&root, &["init"]);
        git_ok(&root, &["checkout", "-b", "main"]);
        git_ok(&root, &["config", "user.name", "RustCode Test"]);
        git_ok(&root, &["config", "user.email", "test@example.com"]);
        git_ok(&root, &["config", "core.autocrlf", "false"]);
        let file = root.join("quick.txt");
        std::fs::write(&file, "one\ntwo\nthree\nfour\nfive\n").unwrap();
        git_ok(&root, &["add", "quick.txt"]);
        git_ok(&root, &["commit", "-m", "initial"]);
        std::fs::write(&file, "one\nTWO\nthree\nfive\nextra-a\nextra-b\n").unwrap();
        std::fs::create_dir_all(root.join(".rustcode")).unwrap();
        std::fs::write(
            root.join(".rustcode/settings.json"),
            r#"{
                "scm.diffDecorations": "gutter",
                "scm.diffDecorationsGutterWidth": 5,
                "scm.diffDecorationsGutterVisibility": "always",
                "scm.diffDecorationsGutterAction": "diff"
            }"#,
        )
        .unwrap();
        let canonical_root = std::fs::canonicalize(&root).unwrap();
        let canonical_file = std::fs::canonicalize(&file).unwrap();

        let mut app = EditorApp::new(canonical_file.clone());
        wait_for_quick_diff_idle(&mut app);
        assert!(app.quick_diff.error.is_none(), "{:?}", app.quick_diff.error);
        assert_eq!(app.quick_diff.gutter_width(), 5.0);
        assert!(app.quick_diff.open_diff_on_click());
        assert!(app.quick_diff.gutter_visible(false));
        assert!(app
            .quick_diff
            .kinds_on_line(2)
            .contains(&rc_git::QuickDiffKind::Modified));
        assert!(app
            .quick_diff
            .kinds_on_line(3)
            .contains(&rc_git::QuickDiffKind::Deleted));
        assert!(app
            .quick_diff
            .kinds_on_line(5)
            .contains(&rc_git::QuickDiffKind::Added));
        assert!(app
            .quick_diff
            .kinds_on_line(6)
            .contains(&rc_git::QuickDiffKind::Added));

        let ctx = egui::Context::default();
        super::shell::configure_style(&ctx);
        let frame = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1200.0, 760.0),
            )),
            ..Default::default()
        };
        let mut output = ctx.run_ui(frame(), |ui| super::shell::render_workbench(&mut app, ui));
        output.textures_delta.clear();
        let modified_color = Color32::from_rgb(0x1b, 0x81, 0xa8);
        let deleted_color = Color32::from_rgb(0xf4, 0x87, 0x71);
        let added_color = Color32::from_rgb(0x48, 0x7e, 0x02);
        assert!(output
            .shapes
            .iter()
            .any(|clipped| shape_has_fill(&clipped.shape, modified_color)));
        assert!(output
            .shapes
            .iter()
            .any(|clipped| shape_has_fill(&clipped.shape, deleted_color)));
        assert!(output
            .shapes
            .iter()
            .any(|clipped| shape_has_fill(&clipped.shape, added_color)));
        assert!(app.quick_diff.hunk_actions_supported());
        let hunk_index = app
            .quick_diff
            .hunk_for_line(2)
            .expect("modified line maps to a quick-diff hunk");
        assert!(app.open_git_inline_peek(canonical_file.clone(), 2, 360.0, 120.0));
        assert_eq!(
            app.git_inline_peek.as_ref().map(|peek| peek.hunk_index),
            Some(hunk_index)
        );
        let mut peek_warmup =
            ctx.run_ui(frame(), |ui| super::shell::render_workbench(&mut app, ui));
        peek_warmup.textures_delta.clear();
        let mut peek_output =
            ctx.run_ui(frame(), |ui| super::shell::render_workbench(&mut app, ui));
        peek_output.textures_delta.clear();
        let peek_shapes = format!("{:?}", peek_output.shapes);
        assert!(
            peek_shapes.contains("行内差异"),
            "inline peek title missing"
        );
        assert!(
            peek_shapes.contains("暂存此块"),
            "stage-hunk action missing"
        );
        assert!(
            peek_shapes.contains("还原此块"),
            "revert-hunk action missing"
        );
        assert!(peek_shapes.contains("-two"), "removed hunk line missing");
        assert!(peek_shapes.contains("+TWO"), "added hunk line missing");
        app.git_inline_peek = None;

        app.open_git_diff(canonical_file.clone(), false);
        let diff_view = app
            .git_diff
            .as_ref()
            .expect("quick diff gutter opens Git diff");
        assert!(!diff_view.files.is_empty());
        assert!(diff_view.side_by_side);
        app.git_diff = None;

        app.settings.extra = serde_json::json!({"diffEditor.renderSideBySide": false});
        app.open_git_diff(canonical_file.clone(), false);
        assert!(!app.git_diff.as_ref().unwrap().side_by_side);
        app.git_diff = None;

        app.insert_text("// edited\n");
        assert!(app.quick_diff.kinds_on_line(2).is_empty());
        assert!(app.quick_diff.kinds_on_line(6).is_empty());
        app.save();
        wait_for_quick_diff_idle(&mut app);
        assert!(app
            .quick_diff
            .kinds_on_line(1)
            .contains(&rc_git::QuickDiffKind::Added));
        assert!(app
            .quick_diff
            .kinds_on_line(3)
            .contains(&rc_git::QuickDiffKind::Modified));

        app.toggle_git_stage(canonical_file, false);
        wait_for_quick_diff_idle(&mut app);
        assert!(app.quick_diff.kinds_on_line(1).is_empty());
        assert!(app.quick_diff.kinds_on_line(3).is_empty());
        assert!(!app.quick_diff.gutter_visible(true));

        drop(app);
        let _ = std::fs::remove_dir_all(canonical_root);
    }

    #[test]
    fn quick_diff_navigation_cycles_inline_peeks_and_moves_cursor() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-quick-diff-nav-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        git_ok(&root, &["init"]);
        git_ok(&root, &["checkout", "-b", "main"]);
        git_ok(&root, &["config", "user.name", "RustCode Test"]);
        git_ok(&root, &["config", "user.email", "test@example.com"]);
        git_ok(&root, &["config", "core.autocrlf", "false"]);
        let file = root.join("nav.txt");
        std::fs::write(&file, "one\ntwo\nthree\nfour\nfive\nsix\nseven\n").unwrap();
        git_ok(&root, &["add", "nav.txt"]);
        git_ok(&root, &["commit", "-m", "initial"]);
        std::fs::write(&file, "one\nTWO\nthree\nfour\nfive\nsix\nSEVEN\n").unwrap();
        let file = std::fs::canonicalize(file).unwrap();
        let mut app = EditorApp::new(file);
        wait_for_quick_diff_idle(&mut app);
        assert_eq!(app.quick_diff.hunks().len(), 2);
        let ctx = egui::Context::default();

        app.execute_command("editor.action.dirtydiff.next", &ctx);
        assert_eq!(
            app.git_inline_peek.as_ref().map(|peek| peek.hunk_index),
            Some(0)
        );
        app.execute_command("editor.action.dirtydiff.next", &ctx);
        assert_eq!(
            app.git_inline_peek.as_ref().map(|peek| peek.hunk_index),
            Some(1)
        );
        app.execute_command("editor.action.dirtydiff.previous", &ctx);
        assert_eq!(
            app.git_inline_peek.as_ref().map(|peek| peek.hunk_index),
            Some(0)
        );
        app.git_inline_peek = None;

        app.document.cursor = Point::new(0, 0);
        app.document.anchor = app.document.cursor;
        app.execute_command("workbench.action.editor.nextChange", &ctx);
        assert_eq!(app.document.cursor, Point::new(1, 0));
        assert!(app.git_inline_peek.is_none());
        app.execute_command("workbench.action.editor.nextChange", &ctx);
        assert_eq!(app.document.cursor, Point::new(6, 0));
        app.execute_command("workbench.action.editor.nextChange", &ctx);
        assert_eq!(app.document.cursor, Point::new(1, 0));
        app.execute_command("workbench.action.editor.previousChange", &ctx);
        assert_eq!(app.document.cursor, Point::new(6, 0));

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn conflict_compare_builds_aligned_lcs_rows_and_large_fallback() {
        let rows = build_conflict_diff_rows("same\nold\nkeep\n", "same\nnew\nkeep\n");
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].kind, ConflictDiffKind::Equal);
        assert_eq!(rows[1].kind, ConflictDiffKind::Removed);
        assert_eq!(rows[1].left.as_ref().unwrap().1, "old");
        assert!(rows[1].right.is_none());
        assert_eq!(rows[2].kind, ConflictDiffKind::Added);
        assert_eq!(rows[2].right.as_ref().unwrap().1, "new");
        assert_eq!(rows[3].kind, ConflictDiffKind::Equal);

        let many_left = vec!["a"; 600].join("\n");
        let many_right = vec!["b"; 600].join("\n");
        let fallback = build_conflict_diff_rows(&many_left, &many_right);
        assert_eq!(fallback.len(), 1200);
        assert!(fallback
            .iter()
            .any(|row| row.kind == ConflictDiffKind::Removed));
        assert!(fallback
            .iter()
            .any(|row| row.kind == ConflictDiffKind::Added));
    }

    #[test]
    fn merge_conflict_compare_opens_per_block_and_renders_headlessly() {
        let (root, file, _) = create_merge_conflict_fixture("compare");
        let mut app = EditorApp::new(file);
        wait_for_git_idle(&mut app);
        let conflicts = app.active_file_conflicts();
        assert_eq!(conflicts.len(), 2);
        let ctx = egui::Context::default();
        super::shell::configure_style(&ctx);

        app.execute_command("merge-conflict.compare", &ctx);
        assert!(app.conflict_compare.is_none());
        assert!(app.status.contains("光标不在合并冲突内"), "{}", app.status);

        let first = app.document.buffer.char_to_point(conflicts[0].ours_start);
        app.document.cursor = first;
        app.document.anchor = first;
        app.execute_command("merge-conflict.compare", &ctx);
        let view = app.conflict_compare.as_ref().expect("compare view");
        assert_eq!((view.index, view.total), (0, 2));
        assert_eq!(view.current_label, "HEAD");
        assert_eq!(view.incoming_label, "feature");
        assert_eq!(view.rows.len(), 2);
        assert_eq!(view.rows[0].kind, ConflictDiffKind::Removed);
        assert_eq!(view.rows[0].left.as_ref().unwrap().1, "current-one");
        assert_eq!(view.rows[1].kind, ConflictDiffKind::Added);
        assert_eq!(view.rows[1].right.as_ref().unwrap().1, "incoming-one");

        let frame = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1440.0, 900.0),
            )),
            ..Default::default()
        };
        for _ in 0..2 {
            let mut pass = ctx.run_ui(frame(), |ui| super::shell::render_workbench(&mut app, ui));
            pass.textures_delta.clear();
        }
        let mut output = ctx.run_ui(frame(), |ui| super::shell::render_workbench(&mut app, ui));
        output.textures_delta.clear();
        let debug = format!("{:?}", output.shapes);
        assert!(debug.contains("当前更改"), "compare title missing");
        assert!(debug.contains("传入更改"), "compare title missing");
        assert!(debug.contains("current-one"), "current side missing");
        assert!(debug.contains("incoming-one"), "incoming side missing");

        assert!(app.open_conflict_compare_at(1));
        let second_view = app.conflict_compare.as_ref().unwrap();
        assert_eq!((second_view.index, second_view.total), (1, 2));
        let text: Vec<&str> = second_view
            .rows
            .iter()
            .flat_map(|row| {
                [
                    row.left.as_ref().map(|(_, text)| text.as_str()),
                    row.right.as_ref().map(|(_, text)| text.as_str()),
                ]
            })
            .flatten()
            .collect();
        assert!(text.contains(&"current-two"));
        assert!(text.contains(&"incoming-two"));

        let fresh = app.active_file_conflicts();
        let second_ours = app.document.buffer.char_to_point(fresh[1].ours_start);
        app.document.cursor = second_ours;
        app.document.anchor = second_ours;
        assert!(app.resolve_git_conflict(ConflictChoice::Current));
        assert!(app.conflict_compare.is_none());

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn task_inputs_prompt_string_and_pick_string_resolve_and_cancel() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-task-inputs-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".rustcode")).unwrap();
        let (command, args) = if cfg!(windows) {
            (
                "cmd.exe",
                r#""/D", "/C", "echo ${input:target}:${input:mode}""#,
            )
        } else {
            ("echo", r#""${input:target}:${input:mode}""#)
        };
        let tasks_json = format!(
            r#"{{
                "version": "2.0.0",
                "inputs": [
                    {{
                        "id": "target",
                        "type": "promptString",
                        "description": "Task target",
                        "default": "release"
                    }},
                    {{
                        "id": "mode",
                        "type": "pickString",
                        "description": "Task mode",
                        "options": [
                            {{"label": "Check", "value": "check"}},
                            {{"label": "Build", "value": "build"}}
                        ],
                        "default": "build"
                    }}
                ],
                "tasks": [{{
                    "label": "input-task",
                    "type": "process",
                    "command": "{command}",
                    "args": [{args}],
                    "presentation": {{ "echo": true, "clear": true }}
                }}]
            }}"#
        );
        std::fs::write(root.join(".rustcode/tasks.json"), tasks_json).unwrap();
        let file = root.join("main.txt");
        std::fs::write(&file, "demo\n").unwrap();

        let mut app = EditorApp::new(file);
        assert_eq!(app.workspace_tasks.len(), 1);
        app.run_task(app.workspace_tasks[0].clone());
        let prompt = app.task_input_prompt.as_ref().expect("task input prompt");
        assert_eq!(prompt.total, 2);
        assert_eq!(prompt.current.id, "target");
        assert_eq!(prompt.value, "release");
        assert!(app.running_tasks.is_empty());

        let ctx = egui::Context::default();
        super::shell::configure_style(&ctx);
        let frame = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 800.0),
            )),
            ..Default::default()
        };
        for _ in 0..2 {
            let mut pass = ctx.run_ui(frame(), |ui| super::shell::render_workbench(&mut app, ui));
            pass.textures_delta.clear();
        }
        let mut output = ctx.run_ui(frame(), |ui| super::shell::render_workbench(&mut app, ui));
        output.textures_delta.clear();
        let debug = format!("{:?}", output.shapes);
        assert!(debug.contains("任务输入"), "task input window missing");
        assert!(debug.contains("Task target"), "input description missing");

        app.task_input_prompt.as_mut().unwrap().value = "debug-value".into();
        app.submit_task_input_prompt();
        let second = app.task_input_prompt.as_ref().expect("pickString prompt");
        assert_eq!(second.current.id, "mode");
        assert_eq!(second.value, "build");
        assert_eq!(second.selected, 1);
        app.task_input_prompt.as_mut().unwrap().selected = 0;
        app.submit_task_input_prompt();
        assert!(app.task_input_prompt.is_none());

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            app.poll_tasks();
            if app.running_tasks.is_empty() && app.task_plan.is_none() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "task input job timed out: {}",
                app.status
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let output = &app.task_outputs["input-task"].text;
        assert!(
            output.contains("debug-value:check"),
            "resolved task output: {output:?}"
        );
        assert!(!output.contains("${input:"), "unresolved input: {output:?}");

        app.run_task(app.workspace_tasks[0].clone());
        assert!(app.task_input_prompt.is_some());
        app.cancel_task_input_prompt();
        assert!(app.task_input_prompt.is_none());
        assert!(app.running_tasks.is_empty());
        assert!(app.status.contains("已取消任务输入"));

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn command_task_inputs_execute_extension_commands_and_validate_results() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-command-inputs-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".rustcode/extensions")).unwrap();

        let write_extension = |folder: &str,
                               display: &str,
                               command: &str,
                               result: serde_json::Value| {
            let dir = root.join(".rustcode/extensions").join(folder);
            std::fs::create_dir_all(&dir).unwrap();
            let response = serde_json::to_string(&serde_json::json!({
                "ok": true,
                "result": result
            }))
            .unwrap();
            let escaped: String = response
                .as_bytes()
                .iter()
                .map(|byte| format!("\\{byte:02x}"))
                .collect();
            let wat = format!(
                r#"(module
                  (memory (export "memory") 1)
                  (func (export "rustcode_alloc") (param i32) (result i32) i32.const 1024)
                  (func (export "rustcode_dispatch") (param i32 i32) (result i64)
                    i64.const 256
                    i64.const 32
                    i64.shl
                    i64.const {}
                    i64.or)
                  (data (i32.const 256) "{}"))"#,
                response.len(),
                escaped
            );
            std::fs::write(dir.join("demo.wasm"), wat::parse_str(&wat).unwrap()).unwrap();
            let manifest = serde_json::json!({
                "name": folder,
                "displayName": display,
                "version": "0.1.0",
                "engines": { "rustcode": "^0.1" },
                "activationEvents": [format!("onCommand:{command}")],
                "contributes": {
                    "commands": [{ "command": command, "title": "Task Input", "category": "Demo" }]
                },
                "main": "./demo.wasm",
                "permissions": []
            });
            std::fs::write(
                dir.join("package.json"),
                serde_json::to_vec_pretty(&manifest).unwrap(),
            )
            .unwrap();
        };
        write_extension(
            "auto",
            "Auto Input",
            "demo.auto",
            serde_json::json!("release"),
        );
        write_extension(
            "after",
            "After Input",
            "demo.after",
            serde_json::json!("done"),
        );
        write_extension(
            "cancel",
            "Cancel Input",
            "demo.cancel",
            serde_json::Value::Null,
        );
        write_extension(
            "bad",
            "Bad Input",
            "demo.bad",
            serde_json::json!(["release", "debug"]),
        );

        let make_task = |label: &str, input_refs: &[&str]| {
            let expression = input_refs
                .iter()
                .map(|name| format!("{name}=${{input:{name}}}"))
                .collect::<Vec<_>>()
                .join(" ");
            let (command, args) = if cfg!(windows) {
                (
                    "cmd.exe",
                    serde_json::json!(["/D", "/C", format!("echo {expression}")]),
                )
            } else {
                (
                    "/bin/sh",
                    serde_json::json!(["-c", format!("echo {expression}")]),
                )
            };
            serde_json::json!({
                "label": label,
                "type": "process",
                "command": command,
                "args": args
            })
        };
        let tasks = serde_json::json!({
            "version": "2.0.0",
            "inputs": [
                {
                    "id": "auto",
                    "type": "command",
                    "command": "demo.auto",
                    "args": { "flavor": "fast" }
                },
                {
                    "id": "manual",
                    "type": "promptString",
                    "description": "Task label",
                    "default": "default"
                },
                {
                    "id": "after",
                    "type": "command",
                    "command": "demo.after",
                    "args": ["tail"]
                },
                { "id": "cancel", "type": "command", "command": "demo.cancel" },
                { "id": "bad", "type": "command", "command": "demo.bad" },
                { "id": "unknown", "type": "command", "command": "demo.missing" }
            ],
            "tasks": [
                make_task("command-input-task", &["auto", "manual", "after"]),
                make_task("cancel-input-task", &["cancel"]),
                make_task("bad-input-task", &["bad"]),
                make_task("unknown-input-task", &["unknown"])
            ]
        });
        std::fs::write(
            root.join(".rustcode/tasks.json"),
            serde_json::to_vec_pretty(&tasks).unwrap(),
        )
        .unwrap();
        let file = root.join("main.txt");
        std::fs::write(&file, "demo\n").unwrap();

        let mut app = EditorApp::new(file);
        assert!(app.extension_load_failures.is_empty());
        assert_eq!(app.extensions.extensions().len(), 4);
        assert_eq!(app.workspace_tasks.len(), 4);

        let command_task = app
            .workspace_tasks
            .iter()
            .find(|task| task.label == "command-input-task")
            .cloned()
            .unwrap();
        let cancel_task = app
            .workspace_tasks
            .iter()
            .find(|task| task.label == "cancel-input-task")
            .cloned()
            .unwrap();
        let bad_task = app
            .workspace_tasks
            .iter()
            .find(|task| task.label == "bad-input-task")
            .cloned()
            .unwrap();
        let unknown_task = app
            .workspace_tasks
            .iter()
            .find(|task| task.label == "unknown-input-task")
            .cloned()
            .unwrap();
        app.run_task(command_task);
        let prompt = app.task_input_prompt.as_ref().expect("promptString step");
        assert_eq!(prompt.current.id, "manual");
        assert_eq!(
            prompt.answers.get("auto").map(String::as_str),
            Some("release")
        );
        assert!(app.running_tasks.is_empty());

        app.task_input_prompt.as_mut().unwrap().value = "chosen".into();
        app.submit_task_input_prompt();
        assert!(app.task_input_prompt.is_none());
        assert_eq!(
            app.task_input_values.get("auto").map(String::as_str),
            Some("release")
        );
        assert_eq!(
            app.task_input_values.get("manual").map(String::as_str),
            Some("chosen")
        );
        assert_eq!(
            app.task_input_values.get("after").map(String::as_str),
            Some("done")
        );

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            app.poll_tasks();
            if app.running_tasks.is_empty() && app.task_plan.is_none() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "command-input task timed out: {}",
                app.status
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let output = &app.task_outputs["command-input-task"].text;
        assert!(
            output.contains("auto=release manual=chosen after=done"),
            "resolved output: {output:?}"
        );
        assert!(!output.contains("${input:"), "unresolved input: {output:?}");

        app.run_task(cancel_task);
        assert!(app.task_input_prompt.is_none());
        assert!(app.running_tasks.is_empty());
        assert!(app.task_plan.is_none());
        assert!(app.status.contains("已取消任务输入"), "{}", app.status);

        app.run_task(bad_task);
        assert!(app.task_input_prompt.is_none());
        assert!(app.running_tasks.is_empty());
        assert!(
            app.status.contains("必须返回 string 或 null"),
            "{}",
            app.status
        );
        assert!(app.status.contains("array"), "{}", app.status);

        app.run_task(unknown_task);
        assert!(app.task_input_prompt.is_none());
        assert!(app.running_tasks.is_empty());
        assert!(
            app.status.contains("未找到提供返回值的扩展命令"),
            "{}",
            app.status
        );

        drop(app);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn exception_condition_editor_renders_headlessly_with_adapter_hint() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-exception-condition-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("main.py");
        std::fs::write(&file, "x = 1\n").unwrap();
        let mut app = EditorApp::new(file);
        app.debug.exception_condition_editor = Some(crate::debug::ExceptionConditionEditor {
            filter: "uncaught".into(),
            label: "Uncaught Exceptions".into(),
            description: Some("Break on uncaught exceptions".into()),
            condition_description: Some("Python exception expression".into()),
            condition: String::new(),
            focus: true,
        });

        let ctx = egui::Context::default();
        super::shell::configure_style(&ctx);
        let frame = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 800.0),
            )),
            ..Default::default()
        };
        for _ in 0..2 {
            let mut pass = ctx.run_ui(frame(), |ui| {
                super::shell::render_workbench(&mut app, ui);
            });
            pass.textures_delta.clear();
        }
        let mut rendered = ctx.run_ui(frame(), |ui| {
            super::shell::render_workbench(&mut app, ui);
        });
        rendered.textures_delta.clear();
        let shapes = format!("{:?}", rendered.shapes);
        assert!(shapes.contains("异常断点条件"), "{shapes}");
        assert!(shapes.contains("Uncaught Exceptions"), "{shapes}");
        assert!(shapes.contains("Break on uncaught exceptions"), "{shapes}");
        assert!(shapes.contains("Python exception expression"), "{shapes}");
        assert!(app.debug.exception_condition_editor.is_some());

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn task_secret_values_are_redacted_from_echo_header_longest_first() {
        assert_eq!(
            redact_secrets(
                "tool --token hunter2 --short hunter",
                &["hunter".into(), "hunter2".into()],
            ),
            "tool --token ****** --short ******"
        );
        assert_eq!(redact_secrets("echo ok", &[]), "echo ok");
    }

    #[test]
    fn compound_and_background_tasks_do_not_block_following_tasks() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-task-bg-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".rustcode")).unwrap();
        let (bg_command, bg_args, quick_command, quick_args) = if cfg!(windows) {
            (
                "powershell.exe",
                vec![
                    "-NoLogo",
                    "-NoProfile",
                    "-Command",
                    "Start-Sleep -Seconds 30",
                ],
                "cmd.exe",
                vec!["/D", "/C", "echo after-bg-ok"],
            )
        } else {
            (
                "/bin/sh",
                vec!["-c", "sleep 30"],
                "echo",
                vec!["after-bg-ok"],
            )
        };
        let tasks = serde_json::json!({
            "version": "2.0.0",
            "tasks": [
                {
                    "label": "watch-bg",
                    "type": "process",
                    "command": bg_command,
                    "args": bg_args,
                    "isBackground": true,
                    "presentation": {"echo": true, "clear": true}
                },
                {
                    "label": "after-bg",
                    "type": "process",
                    "command": quick_command,
                    "args": quick_args,
                    "dependsOn": ["watch-bg"],
                    "presentation": {"echo": true, "clear": true}
                },
                {
                    "label": "all",
                    "dependsOn": ["after-bg"]
                },
                {
                    "label": "quick-2",
                    "type": "process",
                    "command": quick_command,
                    "args": ["/D", "/C", "echo second-ok"]
                }
            ]
        });
        // Replace the Windows-oriented quick-2 args on non-Windows.
        #[cfg(not(windows))]
        let tasks = {
            let mut tasks = tasks;
            tasks["tasks"][3]["args"] = serde_json::json!(["second-ok"]);
            tasks
        };
        std::fs::write(
            root.join(".rustcode/tasks.json"),
            serde_json::to_string_pretty(&tasks).unwrap(),
        )
        .unwrap();
        let file = root.join("main.txt");
        std::fs::write(&file, "demo\n").unwrap();

        let mut app = EditorApp::new(file);
        let all = app
            .workspace_tasks
            .iter()
            .find(|task| task.label == "all")
            .cloned()
            .expect("compound task");
        assert_eq!(all.command, "");
        app.run_task(all);
        assert!(app.task_plan.is_some());

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            app.poll_tasks();
            let compound_done = app
                .task_outputs
                .get("after-bg")
                .is_some_and(|output| !output.running && output.exit_code == Some(0));
            if compound_done && app.task_plan.is_none() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "compound/background plan timed out: {} output={:?}",
                app.status,
                app.task_outputs.get("after-bg").map(|o| &o.text)
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(app
            .task_outputs
            .get("after-bg")
            .is_some_and(|output| output.text.contains("after-bg-ok")));
        assert!(app
            .task_outputs
            .get("watch-bg")
            .is_some_and(|output| output.running));
        assert!(app
            .running_tasks
            .iter()
            .any(|run| run.label() == "watch-bg" && run.is_background()));

        // A foreground task must still be startable while only background tasks run.
        let quick = app
            .workspace_tasks
            .iter()
            .find(|task| task.label == "quick-2")
            .cloned()
            .unwrap();
        app.run_task(quick);
        assert_ne!(
            app.status, "已有前台任务正在运行；请等待完成或先终止当前任务",
            "background task should not block foreground work"
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            app.poll_tasks();
            let quick_done = app
                .task_outputs
                .get("quick-2")
                .is_some_and(|output| !output.running && output.exit_code == Some(0));
            if quick_done && app.task_plan.is_none() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "foreground task timed out while background task ran: {}",
                app.status
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(app.task_outputs["quick-2"].text.contains("second-ok"));
        assert!(app
            .running_tasks
            .iter()
            .any(|run| run.label() == "watch-bg"));

        assert!(
            app.task_plan.is_none(),
            "background task should not pin a plan"
        );
        app.active_output_channel = Some("watch-bg".into());
        app.terminate_active_task();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(6);
        loop {
            app.poll_tasks();
            if app.running_tasks.is_empty() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "background task did not terminate: {}",
                app.status
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(app.running_tasks.is_empty());

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn background_problem_cleanup_removes_only_matching_owner_and_path() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-task-cleanup-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let main = root.join("main.txt");
        std::fs::write(&main, "demo\n").unwrap();
        let mut app = EditorApp::new(main);
        let a = root.join("a.rs");
        let b = root.join("b.rs");
        let diagnostic = |path: &Path, owner: &str, message: &str| TaskDiagnostic {
            path: path.to_path_buf(),
            line: 0,
            column: 0,
            severity: rc_tasks::TaskDiagnosticSeverity::Error,
            message: message.into(),
            code: None,
            source: Some(owner.into()),
            owner: owner.into(),
        };
        for item in [
            diagnostic(&a, "watch", "old a"),
            diagnostic(&a, "watch", "old a 2"),
            diagnostic(&b, "watch", "keep b"),
            diagnostic(&a, "lint", "keep lint"),
        ] {
            app.apply_task_problem_update("watch-task", TaskProblemUpdate::Diagnostic(item));
        }
        assert_eq!(app.task_problems["watch-task"].len(), 4);

        app.apply_task_problem_update(
            "watch-task",
            TaskProblemUpdate::Cleanup(TaskProblemCleanup {
                owner: "watch".into(),
                path: Some(a.clone()),
            }),
        );
        let entries = &app.task_problems["watch-task"];
        assert_eq!(entries.len(), 2);
        assert!(entries
            .iter()
            .any(|entry| entry.owner == "watch" && same_file_path(&entry.path, &b)));
        assert!(entries
            .iter()
            .any(|entry| entry.owner == "lint" && same_file_path(&entry.path, &a)));
        assert!(!entries
            .iter()
            .any(|entry| entry.owner == "watch" && same_file_path(&entry.path, &a)));

        app.apply_task_problem_update(
            "watch-task",
            TaskProblemUpdate::Cleanup(TaskProblemCleanup {
                owner: "watch".into(),
                path: None,
            }),
        );
        let entries = &app.task_problems["watch-task"];
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].owner, "lint");

        app.apply_task_problem_update(
            "watch-task",
            TaskProblemUpdate::Cleanup(TaskProblemCleanup {
                owner: "lint".into(),
                path: None,
            }),
        );
        assert!(!app.task_problems.contains_key("watch-task"));

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn close_request_prompts_for_prompted_tasks_and_terminates_on_confirm() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-task-close-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join(".rustcode")).unwrap();
        let (command, args) = if cfg!(windows) {
            (
                "powershell.exe",
                vec![
                    "-NoLogo",
                    "-NoProfile",
                    "-Command",
                    "Start-Sleep -Seconds 30",
                ],
            )
        } else {
            ("/bin/sh", vec!["-c", "sleep 30"])
        };
        let tasks = serde_json::json!({
            "version": "2.0.0",
            "tasks": [
                {
                    "label": "prompt-on-close",
                    "type": "process",
                    "command": command,
                    "args": args.clone(),
                    "isBackground": true,
                    "promptOnClose": true,
                    "presentation": {"echo": false}
                },
                {
                    "label": "silent-background",
                    "type": "process",
                    "command": command,
                    "args": args,
                    "isBackground": true,
                    "presentation": {"echo": false}
                }
            ]
        });
        std::fs::write(
            root.join(".rustcode/tasks.json"),
            serde_json::to_string_pretty(&tasks).unwrap(),
        )
        .unwrap();
        let file = root.join("main.txt");
        std::fs::write(&file, "demo\n").unwrap();
        let mut app = EditorApp::new(file);
        let first = app
            .workspace_tasks
            .iter()
            .find(|task| task.label == "prompt-on-close")
            .cloned()
            .unwrap();
        app.run_task(first);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        loop {
            app.poll_tasks();
            if app
                .running_tasks
                .iter()
                .any(|run| run.label() == "prompt-on-close")
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "first task did not start"
            );
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        let second = app
            .workspace_tasks
            .iter()
            .find(|task| task.label == "silent-background")
            .cloned()
            .unwrap();
        app.run_task(second);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        loop {
            app.poll_tasks();
            if app
                .running_tasks
                .iter()
                .any(|run| run.label() == "silent-background")
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "second task did not start"
            );
            std::thread::sleep(std::time::Duration::from_millis(15));
        }

        let ctx = egui::Context::default();
        shell::configure_style(&ctx);
        app.handle_close_request(&ctx);
        let prompt = app.task_close_prompt.as_ref().expect("close prompt");
        assert_eq!(prompt.labels, vec!["prompt-on-close"]);
        assert!(!app.allow_close);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1440.0, 900.0),
            )),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| shell::render_workbench(&mut app, ui));
        output.textures_delta.clear();
        let shapes = format!("{:?}", output.shapes);
        assert!(
            shapes.contains("任务正在运行"),
            "close modal missing: {shapes}"
        );
        assert!(
            shapes.contains("prompt-on-close"),
            "task label missing: {shapes}"
        );

        app.cancel_close_with_tasks();
        assert!(app.task_close_prompt.is_none());
        assert_eq!(app.running_tasks.len(), 2);
        assert!(app.running_tasks.iter().all(|run| !run.is_finished()));

        app.handle_close_request(&ctx);
        assert!(app.task_close_prompt.is_some());
        app.confirm_close_with_tasks(&ctx);
        assert!(app.allow_close);
        assert!(app.task_close_prompt.is_none());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        loop {
            app.poll_tasks();
            let outputs_stopped = ["prompt-on-close", "silent-background"]
                .iter()
                .all(|label| {
                    app.task_outputs
                        .get(*label)
                        .is_some_and(|output| !output.running)
                });
            if app.running_tasks.is_empty() && outputs_stopped {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "tasks did not terminate after confirming close: running={:?} outputs={:?}",
                app.running_tasks
                    .iter()
                    .map(|run| (run.label().to_string(), run.is_finished()))
                    .collect::<Vec<_>>(),
                app.task_outputs
                    .iter()
                    .map(|(label, output)| (label.clone(), output.running, output.status.clone()))
                    .collect::<Vec<_>>()
            );
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        for label in ["prompt-on-close", "silent-background"] {
            let status = app.task_outputs[label].status.as_str();
            assert!(
                matches!(status, "已终止" | "已结束"),
                "unexpected terminal status for {label}: {status}"
            );
        }

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn background_problem_matcher_gates_dependent_until_ready() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-task-bg-ready-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".rustcode")).unwrap();
        let (watch_command, watch_args, quick_command, quick_args) = if cfg!(windows) {
            (
                "powershell.exe",
                vec![
                    "-NoLogo",
                    "-NoProfile",
                    "-Command",
                    "Write-Output watch-start; Start-Sleep -Milliseconds 250; Write-Output watch-ready; Start-Sleep -Seconds 30",
                ],
                "cmd.exe",
                vec!["/D", "/C", "echo dependent-ok"],
            )
        } else {
            (
                "/bin/sh",
                vec![
                    "-c",
                    "echo watch-start; sleep 0.25; echo watch-ready; sleep 30",
                ],
                "echo",
                vec!["dependent-ok"],
            )
        };
        let tasks = serde_json::json!({
            "version": "2.0.0",
            "tasks": [
                {
                    "label": "watch-gated",
                    "type": "process",
                    "command": watch_command,
                    "args": watch_args,
                    "isBackground": true,
                    "problemMatcher": {
                        "owner": "watch",
                        "pattern": {
                            "regexp": "^(\\S+):(\\d+): (.*)$",
                            "file": 1,
                            "line": 2,
                            "message": 3
                        },
                        "background": {
                            "activeOnStart": false,
                            "beginsPattern": "watch-start",
                            "endsPattern": "watch-ready"
                        }
                    },
                    "presentation": {"echo": true, "clear": true}
                },
                {
                    "label": "after-gated",
                    "type": "process",
                    "command": quick_command,
                    "args": quick_args,
                    "dependsOn": ["watch-gated"],
                    "presentation": {"echo": true, "clear": true}
                }
            ]
        });
        std::fs::write(
            root.join(".rustcode/tasks.json"),
            serde_json::to_string_pretty(&tasks).unwrap(),
        )
        .unwrap();
        let file = root.join("main.txt");
        std::fs::write(&file, "demo\n").unwrap();

        let mut app = EditorApp::new(file);
        let target = app
            .workspace_tasks
            .iter()
            .find(|task| task.label == "after-gated")
            .cloned()
            .unwrap();
        app.run_task(target);
        assert!(app.task_plan.is_some());
        assert!(!app.task_outputs.contains_key("after-gated"));

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            app.poll_tasks();
            let watch_text = app
                .task_outputs
                .get("watch-gated")
                .map(|output| output.text.as_str())
                .unwrap_or("");
            let watch_ready = watch_text.contains("watch-ready");
            let dependent_started = app.task_outputs.contains_key("after-gated");
            if dependent_started {
                assert!(
                    watch_ready,
                    "dependent task started before background ready marker"
                );
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "gated background task did not become ready: {}",
                app.status
            );
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        assert!(app.task_plan.is_some());

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            app.poll_tasks();
            let dependent_done = app
                .task_outputs
                .get("after-gated")
                .is_some_and(|output| !output.running && output.exit_code == Some(0));
            if dependent_done && app.task_plan.is_none() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "dependent after background-ready timed out: {}",
                app.status
            );
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        assert!(app.task_outputs["after-gated"]
            .text
            .contains("dependent-ok"));
        assert!(app
            .running_tasks
            .iter()
            .any(|run| run.label() == "watch-gated" && run.background_ready()));

        app.active_output_channel = Some("watch-gated".into());
        app.terminate_active_task();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(6);
        loop {
            app.poll_tasks();
            if app.running_tasks.is_empty() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "gated background task did not terminate: {}",
                app.status
            );
            std::thread::sleep(std::time::Duration::from_millis(15));
        }

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn minimap_renders_cached_samples_and_click_navigation_scrolls_editor() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-minimap-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("main.rs");
        let source = (0..360)
            .map(|index| format!("fn generated_{index}() -> usize {{ {index} + 1 }}\n"))
            .collect::<String>();
        std::fs::write(&file, source).unwrap();

        let mut app = EditorApp::new(file);
        let ctx = egui::Context::default();
        super::shell::configure_style(&ctx);
        let frame = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1440.0, 900.0),
            )),
            ..Default::default()
        };
        for _ in 0..2 {
            let mut output = ctx.run_ui(frame(), |ui| super::shell::render_workbench(&mut app, ui));
            output.textures_delta.clear();
        }
        let minimap_rect = app.minimap.last_rect.expect("minimap rectangle");
        assert!((minimap_rect.width() - crate::minimap::MINIMAP_WIDTH).abs() < 0.5);
        assert!(app.minimap.cache_len() > 100);
        assert!(app.minimap.last_rendered_samples > 100);
        let line_count = app.document.view.line_count();
        assert_eq!(app.minimap.cached_line_count(), line_count);

        let click_pos = egui::pos2(
            minimap_rect.center().x,
            minimap_rect.top() + minimap_rect.height() * 0.5,
        );
        let pointer_button = |pressed| egui::Event::PointerButton {
            pos: click_pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let mut press_input = frame();
        press_input.events = vec![egui::Event::PointerMoved(click_pos), pointer_button(true)];
        let mut output = ctx.run_ui(press_input, |ui| {
            super::shell::render_workbench(&mut app, ui)
        });
        output.textures_delta.clear();
        let mut release_input = frame();
        release_input.events = vec![pointer_button(false)];
        let mut output = ctx.run_ui(release_input, |ui| {
            super::shell::render_workbench(&mut app, ui)
        });
        output.textures_delta.clear();
        let expected_line = (line_count.saturating_sub(1) as f32 * 0.5).round() as u32;
        assert_eq!(app.document.cursor.line, expected_line);
        assert!(app.pending_editor_scroll.is_some());
        let mut output = ctx.run_ui(frame(), |ui| super::shell::render_workbench(&mut app, ui));
        output.textures_delta.clear();
        assert!(
            app.editor_scroll_offset > 1_000.0,
            "minimap click should apply a centered scroll offset, got {}",
            app.editor_scroll_offset
        );
        assert!(app.pending_editor_scroll.is_none());

        app.execute_command("editor.action.toggleMinimap", &ctx);
        assert!(!super::MinimapConfig::from_settings(&app.settings).enabled);
        let mut output = ctx.run_ui(frame(), |ui| super::shell::render_workbench(&mut app, ui));
        output.textures_delta.clear();
        let ruler_rect = app.minimap.last_rect.expect("overview ruler rectangle");
        assert!((ruler_rect.width() - crate::minimap::OVERVIEW_RULER_WIDTH).abs() < 0.5);
        assert_eq!(app.minimap.last_rendered_samples, 0);
        assert!(app.status.contains("隐藏缩略图"));

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn inline_diff_layout_maps_removed_lines_before_modifications_and_after_deletions() {
        let hunk = |old_start, old_lines, new_start, new_lines, lines| rc_git::DiffHunk {
            old_start,
            old_lines,
            new_start,
            new_lines,
            lines,
        };
        let line = |kind, text: &str| rc_git::DiffLine {
            kind,
            text: text.to_string(),
        };
        let hunks = vec![
            hunk(
                2,
                2,
                2,
                1,
                vec![
                    line(rc_git::DiffLineKind::Removed, "old-a"),
                    line(rc_git::DiffLineKind::Removed, "old-b"),
                    line(rc_git::DiffLineKind::Added, "new"),
                ],
            ),
            hunk(
                8,
                2,
                7,
                0,
                vec![
                    line(rc_git::DiffLineKind::Removed, "gone-a"),
                    line(rc_git::DiffLineKind::Removed, "gone-b"),
                ],
            ),
            hunk(1, 1, 0, 0, vec![line(rc_git::DiffLineKind::Removed, "top")]),
        ];
        let layout = InlineDiffLayout::build(7, 9, &hunks);
        assert_eq!(layout.total_rows, 14);
        assert_eq!(
            layout.row(0),
            Some(EditorDisplayRow::RemovedLine {
                hunk_index: 2,
                old_line: 1,
                anchor_line: 0,
                text: "top".into(),
            })
        );
        assert_eq!(layout.row(1), Some(EditorDisplayRow::BufferLine(0)));
        assert_eq!(
            layout.row(2),
            Some(EditorDisplayRow::RemovedLine {
                hunk_index: 0,
                old_line: 2,
                anchor_line: 1,
                text: "old-a".into(),
            })
        );
        assert_eq!(
            layout.row(3),
            Some(EditorDisplayRow::RemovedLine {
                hunk_index: 0,
                old_line: 3,
                anchor_line: 1,
                text: "old-b".into(),
            })
        );
        assert_eq!(layout.row(4), Some(EditorDisplayRow::BufferLine(1)));
        assert_eq!(
            layout.row(10),
            Some(EditorDisplayRow::RemovedLine {
                hunk_index: 1,
                old_line: 8,
                anchor_line: 7,
                text: "gone-a".into(),
            })
        );
        assert_eq!(
            layout.row(11),
            Some(EditorDisplayRow::RemovedLine {
                hunk_index: 1,
                old_line: 9,
                anchor_line: 7,
                text: "gone-b".into(),
            })
        );
        assert_eq!(layout.row(12), Some(EditorDisplayRow::BufferLine(7)));
        assert_eq!(layout.row(13), Some(EditorDisplayRow::BufferLine(8)));
        assert_eq!(layout.visible_buffer_range(4..6), 1..3);
        assert_eq!(layout.visible_buffer_range(1..2), 0..1);

        // The first hunk pairs "old-a" with the new line "new" (dissimilar =>
        // whole middle) and leaves "old-b" as a pure deletion.
        assert_eq!(
            layout.modified_ranges(1),
            &[std::ops::Range { start: 0, end: 3 }]
        );
        assert!(layout.added_lines.is_empty());
    }

    #[test]
    fn inline_diff_layout_marks_modified_character_ranges_and_added_lines() {
        let hunk = rc_git::DiffHunk {
            old_start: 2,
            old_lines: 2,
            new_start: 2,
            new_lines: 4,
            lines: vec![
                rc_git::DiffLine {
                    kind: rc_git::DiffLineKind::Removed,
                    text: "let x = 1;".into(),
                },
                rc_git::DiffLine {
                    kind: rc_git::DiffLineKind::Added,
                    text: "let y = 2;".into(),
                },
                rc_git::DiffLine {
                    kind: rc_git::DiffLineKind::Added,
                    text: "brand-new".into(),
                },
                rc_git::DiffLine {
                    kind: rc_git::DiffLineKind::Context,
                    text: "tail".into(),
                },
                rc_git::DiffLine {
                    kind: rc_git::DiffLineKind::Added,
                    text: "appended".into(),
                },
            ],
        };
        let beyond_document = rc_git::DiffHunk {
            old_start: 9,
            old_lines: 1,
            new_start: 20,
            new_lines: 1,
            lines: vec![rc_git::DiffLine {
                kind: rc_git::DiffLineKind::Added,
                text: "beyond".into(),
            }],
        };
        let hunks = vec![hunk, beyond_document];
        let layout = InlineDiffLayout::build(11, 6, &hunks);
        // New line 2 (index 1) is modified; new lines 3 and 5 (indices 2 and 4)
        // are unpaired additions; the out-of-range hunk at line 20 is ignored.
        assert_eq!(layout.modified_ranges(1), &[4..5, 8..9]);
        assert!(layout.modified_ranges(0).is_empty());
        assert!(layout.is_added_line(2));
        assert!(layout.is_added_line(4));
        assert!(!layout.is_added_line(1));
        assert!(!layout.is_added_line(5));
        assert_eq!(layout.added_lines, BTreeSet::from([2, 4]));
        // The paired removed line still contributes one red virtual row.
        assert_eq!(layout.virtual_rows.len(), 1);
        assert_eq!(layout.total_rows, 7);
    }

    #[test]
    fn inline_diff_renders_virtual_removed_lines_and_clears_on_dirty_edit() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-inline-diff-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        git_ok(&root, &["init"]);
        git_ok(&root, &["checkout", "-b", "main"]);
        git_ok(&root, &["config", "user.name", "RustCode Test"]);
        git_ok(&root, &["config", "user.email", "test@example.com"]);
        git_ok(&root, &["config", "core.autocrlf", "false"]);
        let file = root.join("inline.txt");
        std::fs::write(&file, "one\ntwo\nthree\nfour\nfive\n").unwrap();
        git_ok(&root, &["add", "inline.txt"]);
        git_ok(&root, &["commit", "-m", "initial"]);
        std::fs::write(&file, "one\nTWO\nthree\nfive\nextra-a\nextra-b\n").unwrap();
        std::fs::create_dir_all(root.join(".rustcode")).unwrap();
        std::fs::write(
            root.join(".rustcode/settings.json"),
            r#"{"scm.diffDecorations":"all"}"#,
        )
        .unwrap();
        let file = std::fs::canonicalize(file).unwrap();

        let mut app = EditorApp::new(file);
        wait_for_quick_diff_idle(&mut app);
        assert!(app.quick_diff.inline_deletions_visible());
        app.ensure_inline_diff_layout();
        let buffer_lines = app.document.view.line_count();
        assert_eq!(app.editor_row_count(), buffer_lines + 2);
        let removed_rows = app
            .inline_diff_layout
            .as_ref()
            .unwrap()
            .virtual_rows
            .iter()
            .map(|row| (row.text.as_str(), row.old_line))
            .collect::<Vec<_>>();
        assert_eq!(removed_rows, vec![("two", 2), ("four", 4)]);

        let ctx = egui::Context::default();
        super::shell::configure_style(&ctx);
        let frame = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1200.0, 760.0),
            )),
            ..Default::default()
        };
        let mut output = ctx.run_ui(frame(), |ui| super::shell::render_workbench(&mut app, ui));
        output.textures_delta.clear();
        let shapes = format!("{:?}", output.shapes);
        assert!(
            shapes.contains("- two"),
            "virtual removed 'two' row missing"
        );
        assert!(
            shapes.contains("- four"),
            "virtual removed 'four' row missing"
        );
        assert!(output
            .shapes
            .iter()
            .any(|clipped| shape_has_fill(&clipped.shape, Color32::from_rgb(0x3b, 0x22, 0x22))));
        {
            let layout = app.inline_diff_layout.as_ref().unwrap();
            assert_eq!(
                layout.modified_ranges(1),
                &[std::ops::Range { start: 0, end: 3 }],
                "two -> TWO differs in all three case-sensitive characters"
            );
            assert!(layout.is_added_line(4));
            assert!(layout.is_added_line(5));
            assert!(!layout.is_added_line(0));
            assert!(!layout.is_added_line(1));
        }
        let added_line_bg = Color32::from_rgba_unmultiplied(0x9b, 0xb9, 0x55, 34);
        let modified_char_bg = Color32::from_rgba_unmultiplied(0x9b, 0xb9, 0x55, 72);
        assert!(
            output
                .shapes
                .iter()
                .any(|clipped| shape_has_fill(&clipped.shape, added_line_bg)),
            "added lines must paint a full-line inserted background"
        );
        assert!(
            output
                .shapes
                .iter()
                .any(|clipped| shape_has_fill(&clipped.shape, modified_char_bg)),
            "modified lines must paint character-level inserted-text highlights"
        );

        assert!(app.open_git_inline_peek_by_index(app.document.path.clone(), 0, 300.0, 100.0));
        assert_eq!(
            app.git_inline_peek.as_ref().map(|peek| peek.hunk_index),
            Some(0)
        );
        app.git_inline_peek = None;

        app.insert_text("// edited\n");
        assert!(!app.quick_diff.inline_deletions_visible());
        app.ensure_inline_diff_layout();
        assert_eq!(app.editor_row_count(), app.document.view.line_count());
        {
            let layout = app.inline_diff_layout.as_ref().unwrap();
            assert!(layout.modified_ranges(1).is_empty());
            assert!(!layout.is_added_line(4));
        }
        let mut output = ctx.run_ui(frame(), |ui| super::shell::render_workbench(&mut app, ui));
        output.textures_delta.clear();
        assert!(!format!("{:?}", output.shapes).contains("- two"));
        assert!(!output
            .shapes
            .iter()
            .any(|clipped| shape_has_fill(&clipped.shape, added_line_bg)));

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn split_editor_groups_sync_duplicate_documents_and_preserve_focus_state() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-split-state-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let a = root.join("a.txt");
        let b = root.join("b.txt");
        std::fs::write(&a, "alpha\n").unwrap();
        std::fs::write(&b, "beta\n").unwrap();
        let a = std::fs::canonicalize(a).unwrap();
        let b = std::fs::canonicalize(b).unwrap();

        let mut app = EditorApp::new(a.clone());
        app.document.cursor = Point::new(0, 5);
        app.document.anchor = app.document.cursor;
        app.insert_text("!");
        assert_eq!(app.document.buffer.to_string(), "alpha!\n");

        app.split_editor();
        assert!(app.has_split_editor());
        assert_eq!(app.active_editor_group, EditorGroupSide::Left);
        let inactive = app.inactive_document.as_ref().unwrap();
        assert_eq!(inactive.path, a);
        assert_eq!(inactive.buffer.to_string(), "alpha!\n");
        assert_eq!(
            inactive.history.undo_len(),
            app.document.history.undo_len(),
            "split duplicate must preserve undo history"
        );

        app.focus_editor_group(EditorGroupSide::Right, Some(Point::new(0, 0)), Some(48.0));
        assert_eq!(app.active_editor_group, EditorGroupSide::Right);
        assert_eq!(app.pending_editor_scroll, Some(48.0));
        assert_eq!(
            app.inactive_document.as_ref().unwrap().cursor,
            Point::new(0, 6)
        );
        app.open_path(b.clone());
        app.document.cursor = Point::new(0, 0);
        app.document.anchor = app.document.cursor;
        app.insert_text("B ");
        assert_eq!(app.document.buffer.to_string(), "B beta\n");
        assert_eq!(
            app.inactive_document.as_ref().unwrap().buffer.to_string(),
            "alpha!\n",
            "editing B must not touch the other group's A document"
        );

        app.focus_editor_group(EditorGroupSide::Left, Some(Point::new(0, 1)), Some(12.0));
        assert_eq!(app.active_editor_group, EditorGroupSide::Left);
        assert_eq!(app.document.path, a);
        assert_eq!(app.document.cursor, Point::new(0, 1));
        assert_eq!(app.document.buffer.to_string(), "alpha!\n");
        let inactive = app.inactive_document.as_ref().unwrap();
        assert_eq!(inactive.path, b);
        assert_eq!(inactive.buffer.to_string(), "B beta\n");
        assert_eq!(app.inactive_scroll_offset, 48.0);
        app.insert_text("L");
        assert_eq!(app.document.buffer.to_string(), "aLlpha!\n");
        assert_eq!(
            app.inactive_document.as_ref().unwrap().buffer.to_string(),
            "B beta\n"
        );
        assert!(app.any_dirty_all_groups());
        let dirty = app.dirty_paths_all_groups();
        assert!(dirty.contains(&a));
        assert!(dirty.contains(&b));

        app.focus_editor_group(EditorGroupSide::Right, None, None);
        app.join_all_editor_groups();
        assert!(!app.has_split_editor());
        assert_eq!(app.active_editor_group, EditorGroupSide::Left);
        assert_eq!(app.document.path, b);
        let paths = app.tabs.paths();
        assert_eq!(paths.len(), 2, "joining groups must deduplicate path A");
        assert!(paths.contains(&a));
        assert!(paths.contains(&b));
        assert!(app.any_dirty_all_groups());

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn split_duplicate_history_tracks_undo_and_redo_across_focus_swap() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-split-history-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("history.txt");
        std::fs::write(&file, "abc\n").unwrap();
        let file = std::fs::canonicalize(file).unwrap();
        let mut app = EditorApp::new(file);
        app.split_editor();
        app.document.cursor = Point::new(0, 0);
        app.document.anchor = app.document.cursor;
        app.insert_text("X");
        assert_eq!(app.document.buffer.to_string(), "Xabc\n");
        assert_eq!(
            app.inactive_document.as_ref().unwrap().buffer.to_string(),
            "Xabc\n"
        );

        app.focus_editor_group(EditorGroupSide::Right, None, None);
        let ctx = egui::Context::default();
        app.execute_command("edit.undo", &ctx);
        assert_eq!(app.document.buffer.to_string(), "abc\n");
        assert_eq!(
            app.inactive_document.as_ref().unwrap().buffer.to_string(),
            "abc\n"
        );
        assert_eq!(
            app.document.history.undo_len(),
            app.inactive_document.as_ref().unwrap().history.undo_len()
        );
        app.execute_command("edit.redo", &ctx);
        assert_eq!(app.document.buffer.to_string(), "Xabc\n");
        assert_eq!(
            app.inactive_document.as_ref().unwrap().buffer.to_string(),
            "Xabc\n"
        );

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn split_editor_renders_both_panes_and_pointer_click_refocuses_left_group() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-split-render-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let a = root.join("left.txt");
        let b = root.join("right.txt");
        std::fs::write(&a, "alpha pane unique\n").unwrap();
        std::fs::write(&b, "beta pane unique\n").unwrap();
        let a = std::fs::canonicalize(a).unwrap();
        let b = std::fs::canonicalize(b).unwrap();

        let mut app = EditorApp::new(a.clone());
        app.split_editor();
        app.focus_editor_group(EditorGroupSide::Right, None, None);
        app.open_path(b.clone());
        let ctx = egui::Context::default();
        super::shell::configure_style(&ctx);
        let frame = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1440.0, 900.0),
            )),
            ..Default::default()
        };
        for _ in 0..2 {
            let mut output = ctx.run_ui(frame(), |ui| super::shell::render_workbench(&mut app, ui));
            output.textures_delta.clear();
        }
        let (left_rect, right_rect) = app.last_editor_pane_rects.expect("split pane rects");
        assert!(left_rect.width() > 300.0);
        assert!(right_rect.width() > 300.0);
        assert!(right_rect.left() > left_rect.right());
        let mut output = ctx.run_ui(frame(), |ui| super::shell::render_workbench(&mut app, ui));
        output.textures_delta.clear();
        let shapes = format!("{:?}", output.shapes);
        assert!(
            shapes.contains("alpha pane unique"),
            "left pane text missing"
        );
        assert!(
            shapes.contains("beta pane unique"),
            "right pane text missing"
        );

        let click_pos = egui::pos2(left_rect.left() + 180.0, left_rect.top() + 24.0);
        let pointer_button = |pressed| egui::Event::PointerButton {
            pos: click_pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let mut press = frame();
        press.events = vec![egui::Event::PointerMoved(click_pos), pointer_button(true)];
        let mut output = ctx.run_ui(press, |ui| super::shell::render_workbench(&mut app, ui));
        output.textures_delta.clear();
        let mut release = frame();
        release.events = vec![pointer_button(false)];
        let mut output = ctx.run_ui(release, |ui| super::shell::render_workbench(&mut app, ui));
        output.textures_delta.clear();
        assert_eq!(app.active_editor_group, EditorGroupSide::Left);
        assert_eq!(app.document.path, a);
        assert_eq!(app.inactive_document.as_ref().unwrap().path, b);

        let mut output = ctx.run_ui(frame(), |ui| super::shell::render_workbench(&mut app, ui));
        output.textures_delta.clear();
        let shapes = format!("{:?}", output.shapes);
        assert!(shapes.contains("alpha pane unique"));
        assert!(shapes.contains("beta pane unique"));

        let before_ratio = app.editor_split_ratio;
        let separator = egui::pos2(
            (left_rect.right() + right_rect.left()) * 0.5,
            left_rect.center().y,
        );
        let drag_to = egui::pos2(separator.x + 80.0, separator.y);
        let mut press = frame();
        press.events = vec![
            egui::Event::PointerMoved(separator),
            egui::Event::PointerButton {
                pos: separator,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
        ];
        let mut output = ctx.run_ui(press, |ui| super::shell::render_workbench(&mut app, ui));
        output.textures_delta.clear();
        let mut drag = frame();
        drag.events = vec![egui::Event::PointerMoved(drag_to)];
        let mut output = ctx.run_ui(drag, |ui| super::shell::render_workbench(&mut app, ui));
        output.textures_delta.clear();
        let mut release = frame();
        release.events = vec![egui::Event::PointerButton {
            pos: drag_to,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        }];
        let mut output = ctx.run_ui(release, |ui| super::shell::render_workbench(&mut app, ui));
        output.textures_delta.clear();
        assert!(
            app.editor_split_ratio > before_ratio + 0.03,
            "dragging splitter should widen the left group: {} -> {}",
            before_ratio,
            app.editor_split_ratio
        );

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn prepared_rename_uses_server_utf16_range_and_placeholder_with_local_fallback() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-prepare-rename-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("rename.rs");
        std::fs::write(&file, "// 😀\nfn old_name() {}\n").unwrap();
        let file = std::fs::canonicalize(file).unwrap();
        let mut app = EditorApp::new(file.clone());
        app.open_prepared_rename(
            file.clone(),
            Some(LspPositionRange {
                start_line: 1,
                start_character: 3,
                end_line: 1,
                end_character: 11,
            }),
            Some("server_name".into()),
        );
        let prompt = app.rename_prompt.as_ref().expect("prepared rename prompt");
        assert_eq!(prompt.path, file);
        assert_eq!(prompt.line, 1);
        assert_eq!(prompt.utf16_column, 3);
        assert_eq!(prompt.old_name, "server_name");
        assert_eq!(prompt.new_name, "server_name");
        assert!(app.status.contains("prepareRename"));

        app.rename_prompt = None;
        app.document.cursor = Point::new(1, 5);
        app.document.anchor = app.document.cursor;
        app.open_prepared_rename(file, None, None);
        let prompt = app.rename_prompt.as_ref().expect("local fallback prompt");
        assert_eq!(prompt.line, 1);
        assert_eq!(prompt.old_name, "old_name");

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn move_tab_between_groups_preserves_document_state_and_activates_target() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-move-tab-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let a = root.join("a.txt");
        let b = root.join("b.txt");
        let c = root.join("c.txt");
        std::fs::write(&a, "alpha\n").unwrap();
        std::fs::write(&b, "beta\n").unwrap();
        std::fs::write(&c, "gamma\n").unwrap();
        let a = std::fs::canonicalize(a).unwrap();
        let b = std::fs::canonicalize(b).unwrap();
        let c = std::fs::canonicalize(c).unwrap();

        let mut app = EditorApp::new(a.clone());
        app.open_path(b.clone());
        app.document.cursor = Point::new(0, 4);
        app.document.anchor = app.document.cursor;
        app.insert_text("!");
        assert_eq!(app.document.buffer.to_string(), "beta!\n");
        app.open_path(c.clone());
        app.split_editor();
        app.focus_editor_group(EditorGroupSide::Left, None, None);
        assert_eq!(app.tabs.paths(), vec![a.clone(), b.clone(), c.clone()]);

        assert!(app.move_tab_between_groups(EditorGroupSide::Left, 1, EditorGroupSide::Right, 0));
        assert_eq!(app.active_editor_group, EditorGroupSide::Right);
        assert_eq!(app.document.path, b);
        assert_eq!(app.document.buffer.to_string(), "beta!\n");
        assert_eq!(app.document.cursor, Point::new(0, 5));
        assert!(app.document.dirty);
        assert!(app.document.history.can_undo());
        let inactive_tabs = app.inactive_tabs.as_ref().unwrap();
        assert_eq!(inactive_tabs.paths(), vec![a, c.clone()]);
        assert_eq!(
            app.tabs.paths(),
            vec![b, c],
            "target group should contain moved B first and its previous tab"
        );
        assert_eq!(app.tabs.active_index(), 0);

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn moving_single_tab_collapses_source_group_without_duplicates() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-collapse-tab-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let a = root.join("a.txt");
        let b = root.join("b.txt");
        std::fs::write(&a, "alpha\n").unwrap();
        std::fs::write(&b, "beta\n").unwrap();
        let a = std::fs::canonicalize(a).unwrap();
        let b = std::fs::canonicalize(b).unwrap();

        let mut app = EditorApp::new(a.clone());
        app.split_editor();
        app.focus_editor_group(EditorGroupSide::Right, None, None);
        app.open_path(b.clone());
        app.focus_editor_group(EditorGroupSide::Left, None, None);
        assert_eq!(app.tabs.len(), 1);
        assert!(app.move_tab_between_groups(EditorGroupSide::Left, 0, EditorGroupSide::Right, 0));
        assert!(!app.has_split_editor());
        assert_eq!(app.active_editor_group, EditorGroupSide::Left);
        assert_eq!(app.document.path, a);
        let paths = app.tabs.paths();
        assert_eq!(paths.len(), 2);
        assert!(paths.contains(&a));
        assert!(paths.contains(&b));
        assert!(app.status.contains("收起空编辑器组"));

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn cross_group_tab_drag_headless_moves_tab_and_focuses_target() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-drag-tab-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let a = root.join("a.txt");
        let b = root.join("b.txt");
        let c = root.join("c.txt");
        std::fs::write(&a, "alpha\n").unwrap();
        std::fs::write(&b, "beta\n").unwrap();
        std::fs::write(&c, "gamma\n").unwrap();
        let a = std::fs::canonicalize(a).unwrap();
        let b = std::fs::canonicalize(b).unwrap();
        let c = std::fs::canonicalize(c).unwrap();

        let mut app = EditorApp::new(a.clone());
        app.open_path(b.clone());
        app.open_path(c.clone());
        app.split_editor();
        app.focus_editor_group(EditorGroupSide::Left, None, None);
        let ctx = egui::Context::default();
        super::shell::configure_style(&ctx);
        let frame = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1440.0, 900.0),
            )),
            ..Default::default()
        };
        for _ in 0..2 {
            let mut output = ctx.run_ui(frame(), |ui| super::shell::render_workbench(&mut app, ui));
            output.textures_delta.clear();
        }
        let (left_strip, right_strip) = app.last_tab_pane_rects.expect("tab strip rects");
        let drag_from = egui::pos2(left_strip.left() + 38.0, left_strip.center().y);
        let drag_to = egui::pos2(right_strip.right() - 36.0, right_strip.center().y);
        let pointer_button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let mut press = frame();
        press.events = vec![
            egui::Event::PointerMoved(drag_from),
            pointer_button(drag_from, true),
        ];
        let mut output = ctx.run_ui(press, |ui| super::shell::render_workbench(&mut app, ui));
        output.textures_delta.clear();
        let mut drag = frame();
        drag.events = vec![egui::Event::PointerMoved(drag_to)];
        let mut output = ctx.run_ui(drag, |ui| super::shell::render_workbench(&mut app, ui));
        output.textures_delta.clear();
        assert_eq!(app.tab_drag, Some(0));
        assert_eq!(app.tab_drag_group, EditorGroupSide::Left);
        let mut release = frame();
        release.events = vec![pointer_button(drag_to, false)];
        let mut output = ctx.run_ui(release, |ui| super::shell::render_workbench(&mut app, ui));
        output.textures_delta.clear();

        assert_eq!(app.active_editor_group, EditorGroupSide::Right);
        assert_eq!(app.document.path, a);
        assert_eq!(app.tab_drag, None);
        let left_paths = app.inactive_tabs.as_ref().unwrap().paths();
        assert_eq!(left_paths, vec![b, c]);
        let right_paths = app.tabs.paths();
        assert_eq!(right_paths.len(), 2);
        assert_eq!(right_paths[1], a);
        assert_eq!(app.tabs.active_index(), 1);

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn code_action_palette_selects_preferred_action_and_renders_headlessly() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-preferred-action-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("main.rs");
        std::fs::write(&file, "fn main() {}\n").unwrap();
        let mut app = EditorApp::new(file);
        app.open_code_action_palette(vec![CodeActionItem {
            title: "Apply preferred fix".into(),
            kind: Some("quickfix".into()),
            is_preferred: true,
            edit: None,
            command: Some(crate::lsp_client::LspCommand {
                title: "Apply preferred fix".into(),
                command: "test.preferred".into(),
                arguments: Vec::new(),
            }),
        }]);
        assert!(app.palette_open);
        assert_eq!(app.palette_mode, PaletteMode::CodeActions);
        assert_eq!(app.code_action_indices(), vec![0]);
        assert!(app.palette_code_actions[0].is_preferred);
        let ctx = egui::Context::default();
        super::shell::configure_style(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1200.0, 760.0),
            )),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| super::shell::render_workbench(&mut app, ui));
        output.textures_delta.clear();
        assert_eq!(app.palette_code_actions.len(), 1);

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn workspace_symbol_resolve_action_updates_state_and_navigates() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-workspace-resolve-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("symbols.rs");
        std::fs::write(&file, "// header\nfn other() {}\nfn target() {}\n").unwrap();
        let file = std::fs::canonicalize(file).unwrap();
        let mut app = EditorApp::new(file.clone());
        app.workspace_symbols.schedule_lsp_query("deferred");
        let unresolved = WorkspaceSymbolEntry {
            name: "target".into(),
            kind: rc_syntax::SymbolKind::Function,
            path: file.clone(),
            offset: 0,
            line: 0,
            utf16_column: Some(0),
            needs_resolve: true,
            lsp_index: Some(0),
        };
        assert!(app
            .workspace_symbols
            .apply_lsp_results("deferred", vec![unresolved], None));
        assert!(app.workspace_symbols.entries[0].needs_resolve);
        app.palette_open = true;
        app.palette_mode = PaletteMode::WorkspaceSymbols;
        app.palette_query = "target".into();
        app.palette_selected = 0;

        app.handle_lsp_action(LspAction::WorkspaceSymbolResolved {
            query: "deferred".into(),
            index: 0,
            result: Ok(crate::lsp_client::LspWorkspaceSymbol {
                name: "target".into(),
                kind: rc_syntax::SymbolKind::Function,
                path: file.clone(),
                line: 2,
                utf16_column: 3,
                resolved: true,
            }),
        });
        assert!(!app.palette_open);
        assert_eq!(app.document.path, file);
        assert_eq!(app.document.cursor, Point::new(2, 3));
        assert!(!app.workspace_symbols.lsp_entries[0].needs_resolve);
        assert_eq!(app.workspace_symbols.lsp_entries[0].line, 2);
        assert!(app.status.contains("已转到 target"));

        app.workspace_symbols.schedule_lsp_query("deferred");
        let unresolved = WorkspaceSymbolEntry {
            name: "target".into(),
            kind: rc_syntax::SymbolKind::Function,
            path: app.document.path.clone(),
            offset: 0,
            line: 0,
            utf16_column: Some(0),
            needs_resolve: true,
            lsp_index: Some(0),
        };
        assert!(app
            .workspace_symbols
            .apply_lsp_results("deferred", vec![unresolved], None));
        app.palette_open = true;
        app.palette_mode = PaletteMode::WorkspaceSymbols;
        app.palette_query = "target".into();
        app.handle_lsp_action(LspAction::WorkspaceSymbolResolved {
            query: "deferred".into(),
            index: 0,
            result: Err("no location".into()),
        });
        assert!(app.status.contains("解析工作区符号失败: no location"));
        assert!(app.workspace_symbols.resolving.is_none());

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn root_markers_select_nearest_lsp_root_and_scope_pool_key() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-lsp-root-marker-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let project = root.join("service");
        std::fs::create_dir_all(project.join("src")).unwrap();
        std::fs::write(
            project.join("pyproject.toml"),
            "[project]\nname='service'\n",
        )
        .unwrap();
        let nested = project.join("src/main.py");
        let outside = root.join("top.py");
        std::fs::write(&nested, "print('nested')\n").unwrap();
        std::fs::write(&outside, "print('top')\n").unwrap();
        let registry = test_lsp_registry(
            r#"{"servers":{"pyright":{"command":"pyright-langserver","languageIds":["python"],"rootMarkers":["pyproject.toml"]}}}"#,
        );

        let nested_selection = resolve_lsp_selection(&root, &nested, &registry).unwrap();
        let project_root = std::fs::canonicalize(&project).unwrap();
        let workspace_root = std::fs::canonicalize(&root).unwrap();
        assert_eq!(nested_selection.root, project_root);
        assert_eq!(
            nested_selection.cache_key,
            format!("config:pyright@{}", project_root.display())
        );
        let outside_selection = resolve_lsp_selection(&root, &outside, &registry).unwrap();
        assert_eq!(outside_selection.root, workspace_root);
        assert_eq!(outside_selection.cache_key, "config:pyright");

        drop(registry);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn reload_lsp_registry_clears_pool_and_applies_new_root_selection() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-lsp-reload-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let project = root.join("project");
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("pyproject.toml"), "[project]\n").unwrap();
        let file = project.join("main.py");
        std::fs::write(&file, "print('reload')\n").unwrap();
        let file = std::fs::canonicalize(file).unwrap();
        let project = std::fs::canonicalize(project).unwrap();

        let old_registry = test_lsp_registry(
            r#"{"servers":{"old-python":{"command":"definitely-missing-old-lsp","languageIds":["python"]}}}"#,
        );
        let mut app = EditorApp::new_with_lsp_registry(file, old_registry);
        assert_eq!(app.lsp_active_key.as_deref(), Some("config:old-python"));
        app.lsp_inactive
            .insert("stale-python".into(), LspManager::disabled("stale"));

        let new_registry = test_lsp_registry(
            r#"{"servers":{"new-python":{"command":"definitely-missing-new-lsp","languageIds":["python"],"rootMarkers":["pyproject.toml"],"env":{"RELOAD_TEST":"1"},"initializationOptions":{"reloaded":true}}}}"#,
        );
        app.apply_lsp_registry(new_registry);
        assert!(
            app.lsp_inactive.is_empty(),
            "old pool entries must be dropped"
        );
        let key = app.lsp_active_key.as_deref().expect("new LSP selection");
        assert!(key.starts_with("config:new-python@"), "key={key}");
        assert!(key.contains(&project.display().to_string()), "key={key}");
        assert!(app.lsp.status.contains("启动") || app.lsp.status.contains("失败"));

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    fn wait_for_lsp_config(
        app: &mut EditorApp,
        timeout: Duration,
        mut done: impl FnMut(&EditorApp) -> bool,
    ) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            app.poll_lsp_config_changes();
            if done(app) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    #[test]
    fn lsp_config_file_changes_hot_reload_without_manual_command() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-lsp-autoreload-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join("user-config")).unwrap();
        std::fs::create_dir_all(root.join(".rustcode")).unwrap();
        let file = root.join("main.py");
        std::fs::write(
            &file,
            "print('autoreload')
",
        )
        .unwrap();
        let file = std::fs::canonicalize(file).unwrap();
        let user_config = root.join("user-config").join("lsp.json");
        let workspace_config = root.join(".rustcode").join("lsp.json");
        let alpha = r#"{"allowWorkspaceServers":false,"servers":{"alpha":{"command":"definitely-missing-alpha-ls","languageIds":["python"]}}}"#;
        std::fs::write(&user_config, alpha).unwrap();

        let mut app =
            EditorApp::new_with_lsp_config(file, user_config.clone(), workspace_config.clone());
        assert_eq!(app.lsp_active_key.as_deref(), Some("config:alpha"));

        // Saving a different effective config hot-swaps the registry and clears
        // the old server pool without requiring `rustcode.reloadConfig`.
        let beta = r#"{"allowWorkspaceServers":false,"servers":{"beta-expanded":{"command":"definitely-missing-beta-language-server","args":["--stdio"],"languageIds":["python"]}}}"#;
        std::fs::write(&user_config, beta).unwrap();
        assert!(
            wait_for_lsp_config(&mut app, Duration::from_secs(6), |app| {
                app.lsp_active_key.as_deref() == Some("config:beta-expanded")
            }),
            "new server key was not applied; status={}",
            app.status
        );
        assert!(app.lsp_inactive.is_empty());
        assert!(app.status.contains("自动重载"), "status={}", app.status);

        // A broken in-progress save must keep the previous server alive and
        // surface the parse error instead of tearing down working features.
        std::fs::write(&user_config, r#"{"servers": ["#).unwrap();
        assert!(
            wait_for_lsp_config(&mut app, Duration::from_secs(6), |app| {
                app.status.contains("自动重载失败")
            }),
            "invalid config was not reported; status={}",
            app.status
        );
        assert_eq!(app.lsp_active_key.as_deref(), Some("config:beta-expanded"));

        // Fixing the file changes its stamp again: recovery needs no command.
        let gamma = r#"{"allowWorkspaceServers":true,"servers":{}}"#;
        std::fs::write(&user_config, gamma).unwrap();
        let workspace_delta = r#"{"servers":{"delta":{"command":"definitely-missing-delta-ls","languageIds":["python"]}}}"#;
        std::fs::write(&workspace_config, workspace_delta).unwrap();
        assert!(
            wait_for_lsp_config(&mut app, Duration::from_secs(6), |app| {
                app.lsp_active_key.as_deref() == Some("config:delta")
            }),
            "trusted workspace layer was not applied; status={}",
            app.status
        );

        // Trust gate: revoking user consent ignores workspace servers and
        // falls back to the user-level definition.
        let user_only = r#"{"allowWorkspaceServers":false,"servers":{"epsilon":{"command":"definitely-missing-epsilon-ls","languageIds":["python"]}}}"#;
        std::fs::write(&user_config, user_only).unwrap();
        assert!(
            wait_for_lsp_config(&mut app, Duration::from_secs(6), |app| {
                app.lsp_active_key.as_deref() == Some("config:epsilon")
            }),
            "revoking workspace trust did not fall back to user config; status={}",
            app.status
        );

        // Formatting-only edits keep the same effective registry: reload must
        // report "unchanged" so running servers are not restarted.
        app.status = "sentinel".into();
        let pretty = format!(
            "{}

// trailing comment changes bytes only
",
            user_only
        );
        std::fs::write(&user_config, &pretty).unwrap();
        app.lsp_config_monitor
            .acknowledge(&user_config, file_stamp(&user_config));
        let changed = app.reload_lsp_configuration().unwrap();
        assert!(!changed, "equivalent registry must not restart servers");
        assert_eq!(app.status, "sentinel");

        // Deleting the config clears the registry and stops the selection.
        std::fs::remove_file(&user_config).unwrap();
        std::fs::remove_file(&workspace_config).unwrap();
        assert!(
            wait_for_lsp_config(&mut app, Duration::from_secs(6), |app| {
                app.lsp_active_key.is_none()
            }),
            "deleted config did not clear the active server; status={}",
            app.status
        );

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    fn wait_for_config_change(
        app: &mut EditorApp,
        timeout: Duration,
        mut done: impl FnMut(&EditorApp) -> bool,
    ) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            app.poll_config_changes();
            if done(app) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    #[test]
    fn settings_and_keybindings_file_changes_hot_reload_without_manual_command() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-config-autoreload-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join(".git")).unwrap();
        let file = root.join("main.rs");
        std::fs::write(&file, "fn main() {}\n").unwrap();
        let file = std::fs::canonicalize(file).unwrap();
        let settings_path = root.join("user-settings.json");
        let keybindings_path = root.join("user-keybindings.json");
        std::fs::write(
            &settings_path,
            r#"{"editor":{"fontSize":15.0,"lineNumbers":false},"scm.diffDecorations":"gutter"}"#,
        )
        .unwrap();
        std::fs::write(
            &keybindings_path,
            r#"[{"key":"ctrl+alt+t","command":"workbench.action.toggleSidebar"}]"#,
        )
        .unwrap();

        let mut app = EditorApp::new_with_config_paths(
            file,
            vec![settings_path.clone()],
            vec![keybindings_path.clone()],
        );
        let ctx = ConditionContext::new();
        assert_eq!(app.settings.editor.font_size, Some(15.0));
        assert!(!app.show_line_numbers);
        assert_eq!(
            app.keymap.resolve_best("ctrl+alt+t", &ctx).unwrap().command,
            "workbench.action.toggleSidebar"
        );

        // Saving settings updates the active configuration and derived UI state.
        std::fs::write(
            &settings_path,
            r#"{"editor":{"fontSize":18.5,"lineNumbers":true},"scm.diffDecorations":"all"}"#,
        )
        .unwrap();
        assert!(
            wait_for_config_change(&mut app, Duration::from_secs(6), |app| {
                app.settings.editor.font_size == Some(18.5)
            }),
            "settings were not reloaded; status={}",
            app.status
        );
        assert!(app.show_line_numbers);
        assert_eq!(
            app.settings.extra["scm.diffDecorations"],
            serde_json::Value::String("all".into())
        );
        assert!(app.status.contains("自动重载"), "status={}", app.status);

        // Invalid settings keep the last known-good values.
        std::fs::write(&settings_path, r#"{"editor":{"fontSize":"#).unwrap();
        assert!(
            wait_for_config_change(&mut app, Duration::from_secs(6), |app| {
                app.status.contains("自动重载失败")
            }),
            "invalid settings were not reported; status={}",
            app.status
        );
        assert_eq!(app.settings.editor.font_size, Some(18.5));
        assert!(app.show_line_numbers);
        assert!(
            app.status.contains("user-settings.json"),
            "status={}",
            app.status
        );

        // Fixing settings and editing keybindings applies both layers.
        std::fs::write(
            &settings_path,
            r#"{"editor":{"fontSize":17.0,"lineNumbers":true},"scm.diffDecorations":"all"}"#,
        )
        .unwrap();
        std::fs::write(
            &keybindings_path,
            r#"[{"key":"ctrl+alt+t","command":"workbench.action.toggleSidebar"},{"key":"ctrl+alt+g","command":"git.refresh"}]"#,
        )
        .unwrap();
        assert!(
            wait_for_config_change(&mut app, Duration::from_secs(6), |app| {
                app.settings.editor.font_size == Some(17.0)
                    && app
                        .keymap
                        .resolve_best("ctrl+alt+g", &ctx)
                        .is_some_and(|binding| binding.command == "git.refresh")
            }),
            "fixed settings or keybindings were not applied; status={}",
            app.status
        );

        // Invalid keybindings keep the previous keymap while valid settings still apply.
        std::fs::write(&keybindings_path, r#"[{"key":"#).unwrap();
        std::fs::write(
            &settings_path,
            r#"{"editor":{"fontSize":16.0,"lineNumbers":true},"scm.diffDecorations":"all"}"#,
        )
        .unwrap();
        assert!(
            wait_for_config_change(&mut app, Duration::from_secs(6), |app| {
                app.status.contains("自动重载失败") && app.settings.editor.font_size == Some(16.0)
            }),
            "invalid keybindings or valid settings were not handled; status={}",
            app.status
        );
        assert_eq!(
            app.keymap.resolve_best("ctrl+alt+g", &ctx).unwrap().command,
            "git.refresh"
        );

        // Deleting both layers falls back to built-in defaults and default keymap.
        std::fs::remove_file(&settings_path).unwrap();
        std::fs::remove_file(&keybindings_path).unwrap();
        assert!(
            wait_for_config_change(&mut app, Duration::from_secs(6), |app| {
                app.settings.editor.font_size == Some(14.0)
                    && app
                        .keymap
                        .resolve_best("ctrl+alt+g", &ctx)
                        .is_none_or(|binding| binding.command != "git.refresh")
            }),
            "deleted config files did not restore defaults; status={}",
            app.status
        );

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn multi_chord_keybindings_dispatch_fallback_and_cancel() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-key-chords-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("main.rs");
        std::fs::write(&path, "fn main() {}\n").unwrap();
        let mut app = EditorApp::new(path);
        let mut keymap = Keymap::default_keymap();
        keymap.bindings.extend(
            Keymap::from_jsonc(
                r#"[{"key":"ctrl+k ctrl+b","command":"workbench.action.toggleSidebar"}]"#,
            )
            .unwrap()
            .bindings,
        );
        app.keymap = keymap;
        assert!(app.explorer_open);

        let ctx = egui::Context::default();
        super::shell::configure_style(&ctx);
        let frame = |events| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 800.0),
            )),
            events,
            ..Default::default()
        };
        let ctrl = egui::Modifiers {
            ctrl: true,
            ..Default::default()
        };
        let press = |key, modifiers| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };

        // Ctrl+K starts the chord: it is consumed (not typed) and shown as pending.
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut output = ctx.run_ui(frame(vec![press(egui::Key::K, ctrl)]), |ui| {
            super::shell::render_workbench(&mut app, ui)
        });
        output.textures_delta.clear();
        assert!(app.explorer_open);
        assert_eq!(app.pending_chord.len(), 1);
        assert!(app.status.contains("等待下一键"), "status={}", app.status);
        assert_eq!(app.document.buffer.to_string(), "fn main() {}\n");

        // Ctrl+B completes ctrl+k ctrl+b and toggles the sidebar.
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut output = ctx.run_ui(frame(vec![press(egui::Key::B, ctrl)]), |ui| {
            super::shell::render_workbench(&mut app, ui)
        });
        output.textures_delta.clear();
        assert!(!app.explorer_open, "chord command must execute");
        assert!(app.pending_chord.is_empty());

        // An unbound second chord falls back to the key's own single binding:
        // Ctrl+K then Ctrl+P opens Quick Open.
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut output = ctx.run_ui(frame(vec![press(egui::Key::K, ctrl)]), |ui| {
            super::shell::render_workbench(&mut app, ui)
        });
        output.textures_delta.clear();
        assert_eq!(app.pending_chord.len(), 1);
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut output = ctx.run_ui(frame(vec![press(egui::Key::P, ctrl)]), |ui| {
            super::shell::render_workbench(&mut app, ui)
        });
        output.textures_delta.clear();
        assert!(
            app.palette_open,
            "mismatched chord must fall back to Ctrl+P"
        );
        assert!(app.pending_chord.is_empty());

        // Escape cancels a pending chord without typing or executing anything.
        app.palette_open = false;
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut output = ctx.run_ui(frame(vec![press(egui::Key::K, ctrl)]), |ui| {
            super::shell::render_workbench(&mut app, ui)
        });
        output.textures_delta.clear();
        assert_eq!(app.pending_chord.len(), 1);
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut output = ctx.run_ui(
            frame(vec![press(egui::Key::Escape, egui::Modifiers::NONE)]),
            |ui| super::shell::render_workbench(&mut app, ui),
        );
        output.textures_delta.clear();
        assert!(app.pending_chord.is_empty());
        assert!(!app.explorer_open);
        assert_eq!(app.document.buffer.to_string(), "fn main() {}\n");

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn default_config_shortcuts_open_user_files_and_feed_hot_reload() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-config-shortcuts-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join(".git")).unwrap();
        let file = root.join("main.rs");
        std::fs::write(&file, "fn main() {}\n").unwrap();
        let file = std::fs::canonicalize(file).unwrap();
        let config_dir = root.join("user-config");
        let settings_path = config_dir.join("settings.json");
        let keybindings_path = config_dir.join("keybindings.json");
        let mut app = EditorApp::new_with_config_paths(
            file,
            vec![settings_path.clone()],
            vec![keybindings_path.clone()],
        );
        app.keymap = Keymap::default_keymap();
        assert!(!settings_path.exists());
        assert!(!keybindings_path.exists());

        let ctx = egui::Context::default();
        super::shell::configure_style(&ctx);
        let frame = |events| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 800.0),
            )),
            events,
            ..Default::default()
        };
        let ctrl = egui::Modifiers {
            ctrl: true,
            ..Default::default()
        };
        let press = |key, modifiers| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };

        // Ctrl+, opens the interactive Settings window without creating a file.
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut output = ctx.run_ui(frame(vec![press(egui::Key::Comma, ctrl)]), |ui| {
            super::shell::render_workbench(&mut app, ui)
        });
        output.textures_delta.clear();
        assert!(
            app.settings_ui.is_some(),
            "Ctrl+, must open the Settings UI"
        );
        assert!(
            !settings_path.exists(),
            "opening the Settings UI must not create settings.json yet"
        );
        app.settings_ui = None;

        // The JSON command still creates and opens the user settings file.
        app.execute_command("workbench.action.openSettingsJson", &ctx);
        assert_eq!(std::fs::read_to_string(&settings_path).unwrap(), "{}\n");
        assert_eq!(
            app.document.path,
            std::fs::canonicalize(&settings_path).unwrap()
        );
        assert!(
            app.status.contains("settings.json"),
            "status={}",
            app.status
        );

        // Editing and saving the opened JSON feeds the config hot reload.
        std::fs::write(
            &settings_path,
            r#"{"editor":{"fontSize":17.5,"lineNumbers":false}}"#,
        )
        .unwrap();
        assert!(
            wait_for_config_change(&mut app, Duration::from_secs(6), |app| {
                app.settings.editor.font_size == Some(17.5) && !app.show_line_numbers
            }),
            "opened settings file was not hot-reloaded; status={}",
            app.status
        );

        // Ctrl+K Ctrl+S creates and opens the user keybindings JSON.
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut output = ctx.run_ui(frame(vec![press(egui::Key::K, ctrl)]), |ui| {
            super::shell::render_workbench(&mut app, ui)
        });
        output.textures_delta.clear();
        assert_eq!(app.pending_chord.len(), 1);
        assert!(app.status.contains("等待下一键"), "status={}", app.status);
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut output = ctx.run_ui(frame(vec![press(egui::Key::S, ctrl)]), |ui| {
            super::shell::render_workbench(&mut app, ui)
        });
        output.textures_delta.clear();
        assert_eq!(std::fs::read_to_string(&keybindings_path).unwrap(), "[]\n");
        assert_eq!(
            app.document.path,
            std::fs::canonicalize(&keybindings_path).unwrap()
        );
        assert!(
            app.status.contains("keybindings.json"),
            "status={}",
            app.status
        );
        assert!(app.pending_chord.is_empty());

        // Saving the chord binding into the opened file enables it live.
        std::fs::write(
            &keybindings_path,
            r#"[{"key":"ctrl+alt+j","command":"workbench.action.toggleSidebar"}]"#,
        )
        .unwrap();
        let context = ConditionContext::new();
        assert!(
            wait_for_config_change(&mut app, Duration::from_secs(6), |app| {
                app.keymap
                    .resolve_best("ctrl+alt+j", &context)
                    .is_some_and(|binding| binding.command == "workbench.action.toggleSidebar")
            }),
            "opened keybindings file was not hot-reloaded; status={}",
            app.status
        );

        // Both commands are discoverable from the command palette.
        let palette_ids: Vec<String> = app
            .command_palette_entries()
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert!(palette_ids
            .iter()
            .any(|id| id == "workbench.action.openSettings"));
        assert!(palette_ids
            .iter()
            .any(|id| id == "workbench.action.openSettingsJson"));
        assert!(palette_ids
            .iter()
            .any(|id| id == "workbench.action.openGlobalKeybindings"));

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn workspace_layout_persists_and_restores_split_tabs_ratio_and_focus() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-layout-restore-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join(".git")).unwrap();
        let a = root.join("a.rs");
        let b = root.join("b.rs");
        let c = root.join("c.rs");
        std::fs::write(&a, "fn a() {}\n").unwrap();
        std::fs::write(&b, "fn b() {}\n").unwrap();
        std::fs::write(&c, "fn c() {}\n").unwrap();
        let a = std::fs::canonicalize(a).unwrap();
        let b = std::fs::canonicalize(b).unwrap();
        let c = std::fs::canonicalize(c).unwrap();
        let state_path = root.join("state/workspace-state.json");

        let mut app = EditorApp::new(a.clone());
        app.workspace_state_path = Some(state_path.clone());
        assert!(!app.restore_workspace_layout(), "no saved state exists yet");
        app.open_path(b.clone());
        app.split_editor();
        app.open_path(c.clone());
        let c_index = app.tabs.index_of(&c).expect("c tab is open");
        assert!(app.move_tab_between_groups(
            EditorGroupSide::Left,
            c_index,
            EditorGroupSide::Right,
            usize::MAX
        ));
        app.editor_split_ratio = 0.62;
        assert_eq!(app.active_editor_group, EditorGroupSide::Right);
        assert_eq!(app.document.path, c);
        app.save_workspace_layout();

        let mut restored = EditorApp::new(b.clone());
        restored.workspace_state_path = Some(state_path.clone());
        assert!(restored.restore_workspace_layout());
        assert_eq!(restored.active_editor_group, EditorGroupSide::Right);
        assert_eq!(restored.document.path, c);
        assert_eq!(restored.tabs.paths(), vec![b.clone(), c.clone()]);
        assert_eq!(restored.tabs.active_index(), 1);
        let left_tabs = restored.inactive_tabs.as_ref().unwrap();
        assert_eq!(left_tabs.paths(), vec![a.clone(), b.clone()]);
        assert_eq!(left_tabs.active_index(), 1);
        assert_eq!(restored.inactive_document.as_ref().unwrap().path, b);
        assert!((restored.editor_split_ratio - 0.62).abs() < 0.001);
        assert!(
            restored.status.contains("恢复"),
            "status={}",
            restored.status
        );

        // A split whose secondary group lost every file collapses into a
        // single group while the requested file is appended and focused.
        let missing = root.join("gone.rs");
        let collapsed_layout = crate::layout::WorkspaceLayout {
            split: true,
            split_ratio: 0.6,
            active_group: "right".into(),
            left: crate::layout::GroupLayout {
                paths: vec![b.clone()],
                active: 0,
            },
            right: crate::layout::GroupLayout {
                paths: vec![missing],
                active: 0,
            },
        };
        crate::layout::store_workspace_layout(&state_path, &root, &collapsed_layout).unwrap();
        let d = root.join("d.rs");
        std::fs::write(&d, "fn d() {}\n").unwrap();
        let d = std::fs::canonicalize(d).unwrap();
        let mut collapsed = EditorApp::new(d.clone());
        collapsed.workspace_state_path = Some(state_path.clone());
        assert!(collapsed.restore_workspace_layout());
        assert!(!collapsed.has_split_editor());
        assert_eq!(collapsed.tabs.paths(), vec![b.clone(), d.clone()]);
        assert_eq!(collapsed.document.path, d);
        assert_eq!(collapsed.tabs.active_index(), 1);

        drop(app);
        drop(restored);
        drop(collapsed);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn layout_persistence_debounces_changes_until_due() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-layout-debounce-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join(".git")).unwrap();
        let file = root.join("main.rs");
        std::fs::write(&file, "fn main() {}\n").unwrap();
        let state_path = root.join("workspace-state.json");
        let mut app = EditorApp::new(file);
        app.workspace_state_path = Some(state_path.clone());
        app.layout_fingerprint = None;
        let ctx = egui::Context::default();
        app.poll_layout_persistence(&ctx);
        assert!(
            app.layout_save_due.is_some(),
            "a layout change must schedule a debounced write"
        );
        assert!(
            !state_path.exists(),
            "the debounced write must not run synchronously"
        );
        // Once the deadline is cleared by a write, the session file exists and
        // contains the active document for this workspace.
        app.layout_save_due = None;
        app.save_workspace_layout();
        let saved = crate::layout::load_workspace_layout(&state_path, &root)
            .expect("session file must hold this workspace");
        assert_eq!(saved.left.paths, app.tabs.paths());
        assert!(!saved.split);

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn enable_workspace_persistence_schedules_initial_save_but_not_after_restore() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-layout-enable-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join(".git")).unwrap();
        let a = root.join("a.rs");
        let b = root.join("b.rs");
        std::fs::write(&a, "fn a() {}\n").unwrap();
        std::fs::write(&b, "fn b() {}\n").unwrap();
        let a = std::fs::canonicalize(a).unwrap();
        let b = std::fs::canonicalize(b).unwrap();
        let state_path = root.join("state/workspace-state.json");
        let ctx = egui::Context::default();

        // Fresh workspace: the first frame schedules an initial save so the
        // session file is created even before the user changes the layout.
        let mut fresh = EditorApp::new(a.clone());
        fresh.enable_workspace_state_persistence_at(state_path.clone());
        assert!(fresh.layout_fingerprint.is_none());
        fresh.poll_layout_persistence(&ctx);
        assert!(fresh.layout_save_due.is_some());
        fresh.save_workspace_layout();

        // Restored workspace: the baseline matches the restored layout, so
        // polling must not schedule a redundant rewrite.
        let mut restored = EditorApp::new(b.clone());
        restored.enable_workspace_state_persistence_at(state_path.clone());
        assert!(restored.layout_fingerprint.is_some());
        assert_eq!(restored.tabs.paths(), vec![a.clone(), b.clone()]);
        assert_eq!(restored.document.path, b);
        restored.poll_layout_persistence(&ctx);
        assert!(
            restored.layout_save_due.is_none(),
            "restored layout must not be marked dirty immediately"
        );

        drop(fresh);
        drop(restored);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn settings_ui_renders_edits_flat_user_settings_and_closes_on_escape() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-settings-ui-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join(".git")).unwrap();
        let file = root.join("main.rs");
        std::fs::write(&file, "fn main() {}\n").unwrap();
        let file = std::fs::canonicalize(file).unwrap();
        let config_dir = root.join("user-config");
        let settings_path = config_dir.join("settings.json");
        let keybindings_path = config_dir.join("keybindings.json");
        let mut app = EditorApp::new_with_config_paths(
            file,
            vec![settings_path.clone()],
            vec![keybindings_path],
        );
        app.keymap = Keymap::default_keymap();
        app.execute_command("workbench.action.openSettings", &egui::Context::default());
        assert!(app
            .settings_ui
            .as_ref()
            .is_some_and(|state| state.focus_search));
        assert!(!settings_path.exists());

        let ctx = egui::Context::default();
        super::shell::configure_style(&ctx);
        let frame = |events| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 800.0),
            )),
            events,
            ..Default::default()
        };
        // The first frame sizes the window and focuses the search box; inspect
        // the settled second frame.
        let mut warmup = ctx.run_ui(frame(vec![]), |ui| {
            super::shell::render_workbench(&mut app, ui)
        });
        warmup.textures_delta.clear();
        let mut output = ctx.run_ui(frame(vec![]), |ui| {
            super::shell::render_workbench(&mut app, ui)
        });
        output.textures_delta.clear();
        let shapes = format!("{:?}", output.shapes);
        assert!(shapes.contains("设置"), "Settings window title missing");
        assert!(shapes.contains("字号"), "font-size row missing");
        assert!(shapes.contains("显示缩略图"), "minimap row missing");
        assert!(app.settings_ui.is_some());

        // Typing a query filters the list: "gutter" surfaces the diff-decoration
        // row from the Git group that lies below the fold when unfiltered.
        app.settings_ui.as_mut().unwrap().query = "gutter".into();
        let mut warmup = ctx.run_ui(frame(vec![]), |ui| {
            super::shell::render_workbench(&mut app, ui)
        });
        warmup.textures_delta.clear();
        let mut output = ctx.run_ui(frame(vec![]), |ui| {
            super::shell::render_workbench(&mut app, ui)
        });
        output.textures_delta.clear();
        let filtered = format!("{:?}", output.shapes);
        assert!(
            filtered.contains("源代码管理差异装饰"),
            "filtered diff decoration row missing"
        );
        assert!(
            !filtered.contains("字号"),
            "unrelated rows should be filtered out"
        );
        app.settings_ui.as_mut().unwrap().query.clear();

        // The same helper used by the controls writes flat VS Code-style keys
        // and applies them immediately.
        app.write_user_setting("editor.fontSize", serde_json::json!(19.5))
            .unwrap();
        app.write_user_setting("editor.lineNumbers", serde_json::json!(false))
            .unwrap();
        app.write_user_setting("scm.diffDecorations", serde_json::json!("gutter"))
            .unwrap();
        assert_eq!(app.settings.editor.font_size, Some(19.5));
        assert!(!app.show_line_numbers);
        assert_eq!(app.settings.extra["scm.diffDecorations"], "gutter");
        let written: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&settings_path).unwrap()).unwrap();
        assert_eq!(written["editor.fontSize"], 19.5);
        assert_eq!(written["editor.lineNumbers"], false);
        assert_eq!(written["scm.diffDecorations"], "gutter");
        assert_eq!(app.settings.extra["editor.fontSize"], 19.5);

        // The rendered controls reflect the persisted values on the next frame.
        let mut warmup = ctx.run_ui(frame(vec![]), |ui| {
            super::shell::render_workbench(&mut app, ui)
        });
        warmup.textures_delta.clear();
        let mut output = ctx.run_ui(frame(vec![]), |ui| {
            super::shell::render_workbench(&mut app, ui)
        });
        output.textures_delta.clear();
        let shapes = format!("{:?}", output.shapes);
        assert!(shapes.contains("19.5"), "updated font size missing from UI");
        app.settings_ui.as_mut().unwrap().query = "scm.diff".into();
        let mut warmup = ctx.run_ui(frame(vec![]), |ui| {
            super::shell::render_workbench(&mut app, ui)
        });
        warmup.textures_delta.clear();
        let mut output = ctx.run_ui(frame(vec![]), |ui| {
            super::shell::render_workbench(&mut app, ui)
        });
        output.textures_delta.clear();
        let filtered = format!("{:?}", output.shapes);
        assert!(
            filtered.contains("gutter"),
            "updated diff decoration choice missing from UI"
        );
        app.settings_ui.as_mut().unwrap().query.clear();

        // Invalid existing JSON is never overwritten; the effective settings
        // stay at the last known-good values.
        std::fs::write(&settings_path, "{ invalid json").unwrap();
        let error = app
            .write_user_setting("editor.fontSize", serde_json::json!(22.0))
            .unwrap_err();
        assert!(!error.is_empty());
        assert_eq!(
            std::fs::read_to_string(&settings_path).unwrap(),
            "{ invalid json"
        );
        assert_eq!(app.settings.editor.font_size, Some(19.5));

        // Escape closes the window and editor focus is restored next frame.
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut output = ctx.run_ui(
            frame(vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }]),
            |ui| super::shell::render_workbench(&mut app, ui),
        );
        output.textures_delta.clear();
        assert!(
            app.settings_ui.is_none(),
            "Escape must close the Settings window"
        );

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn move_and_copy_lines_handle_boundaries_selections_and_newlines() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-line-ops-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let ctx = egui::Context::default();
        let write = |name: &str, text: &str| {
            let path = root.join(name);
            std::fs::write(&path, text).unwrap();
            path
        };

        // Move up/down a collapsed cursor, no-op at the first line, and undo.
        let path = write("a.rs", "one\ntwo\nthree\n");
        let mut app = EditorApp::new(path);
        app.document.cursor = Point::new(1, 2);
        app.document.anchor = app.document.cursor;
        app.execute_command("editor.action.moveLinesUpAction", &ctx);
        assert_eq!(app.document.buffer.to_string(), "two\none\nthree\n");
        assert_eq!(
            (app.document.cursor.line, app.document.cursor.column),
            (0, 2)
        );
        assert!(app.status.contains("向上移动"));
        app.execute_command("editor.action.moveLinesUpAction", &ctx);
        assert_eq!(
            app.document.buffer.to_string(),
            "two\none\nthree\n",
            "moving the first line up is a no-op"
        );
        app.execute_command("editor.action.moveLinesDownAction", &ctx);
        assert_eq!(app.document.buffer.to_string(), "one\ntwo\nthree\n");
        assert_eq!(
            (app.document.cursor.line, app.document.cursor.column),
            (1, 2)
        );
        app.execute_command("edit.undo", &ctx);
        assert_eq!(app.document.buffer.to_string(), "two\none\nthree\n");

        // Full-line selection ending at column 0 on the next line excludes that
        // line; moving down keeps the selection on the moved block.
        let path = write("b.rs", "one\ntwo\nthree\n");
        let mut app = EditorApp::new(path);
        app.document.anchor = Point::new(0, 1);
        app.document.cursor = Point::new(2, 0);
        app.execute_command("editor.action.moveLinesDownAction", &ctx);
        assert_eq!(app.document.buffer.to_string(), "three\none\ntwo\n");
        assert_eq!(app.document.anchor, Point::new(1, 1));
        assert_eq!(app.document.cursor, Point::new(3, 0));
        assert_eq!(app.selection_offsets(), Some((7, 14)));
        app.execute_command("edit.undo", &ctx);
        assert_eq!(app.document.buffer.to_string(), "one\ntwo\nthree\n");

        // Copy down duplicates the block below and follows the copy.
        let path = write("c.rs", "alpha\nbeta\ngamma\n");
        let mut app = EditorApp::new(path);
        app.document.cursor = Point::new(1, 2);
        app.document.anchor = app.document.cursor;
        app.execute_command("editor.action.copyLinesDownAction", &ctx);
        assert_eq!(
            app.document.buffer.to_string(),
            "alpha\nbeta\nbeta\ngamma\n"
        );
        assert_eq!(
            (app.document.cursor.line, app.document.cursor.column),
            (2, 2)
        );
        assert!(app.status.contains("向下复制"));
        // Copy up keeps the cursor on the newly inserted copy above.
        let path = write("d.rs", "alpha\nbeta\n");
        let mut app = EditorApp::new(path);
        app.document.cursor = Point::new(0, 3);
        app.document.anchor = app.document.cursor;
        app.execute_command("editor.action.copyLinesUpAction", &ctx);
        assert_eq!(app.document.buffer.to_string(), "alpha\nalpha\nbeta\n");
        assert_eq!(
            (app.document.cursor.line, app.document.cursor.column),
            (0, 3)
        );

        // Last line without a trailing newline: copy down inserts a newline and
        // the copy stays unterminated; move up swaps newline placement safely.
        let path = write("e.rs", "alpha\nbeta");
        let mut app = EditorApp::new(path);
        app.document.cursor = Point::new(1, 1);
        app.document.anchor = app.document.cursor;
        app.execute_command("editor.action.copyLinesDownAction", &ctx);
        assert_eq!(app.document.buffer.to_string(), "alpha\nbeta\nbeta");
        assert_eq!(
            (app.document.cursor.line, app.document.cursor.column),
            (2, 1)
        );
        app.execute_command("edit.undo", &ctx);
        assert_eq!(app.document.buffer.to_string(), "alpha\nbeta");
        app.document.cursor = Point::new(1, 1);
        app.document.anchor = app.document.cursor;
        app.execute_command("editor.action.moveLinesUpAction", &ctx);
        assert_eq!(app.document.buffer.to_string(), "beta\nalpha");
        // The cursor followed the moved line up to line 0, so moving it down
        // again restores the original order; moving the true last line down is
        // a no-op.
        app.execute_command("editor.action.moveLinesDownAction", &ctx);
        assert_eq!(app.document.buffer.to_string(), "alpha\nbeta");
        app.document.cursor = Point::new(1, 1);
        app.document.anchor = app.document.cursor;
        app.execute_command("editor.action.moveLinesDownAction", &ctx);
        assert_eq!(app.document.buffer.to_string(), "alpha\nbeta");

        // CRLF documents keep their newline style.
        let path = write("f.rs", "a\r\nb\r\n");
        let mut app = EditorApp::new(path);
        app.document.cursor = Point::new(1, 0);
        app.document.anchor = app.document.cursor;
        app.execute_command("editor.action.moveLinesUpAction", &ctx);
        assert_eq!(app.document.buffer.to_string(), "b\r\na\r\n");

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn closing_last_tab_of_split_group_collapses_group_and_handles_dirty_prompt() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-close-group-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let a = root.join("a.rs");
        let b = root.join("b.rs");
        std::fs::write(&a, "fn a() {}\n").unwrap();
        std::fs::write(&b, "fn b() {}\n").unwrap();
        let a = std::fs::canonicalize(a).unwrap();
        let b = std::fs::canonicalize(b).unwrap();

        // Clean last tab in the focused split group: closing it collapses the
        // group and focuses the surviving group without a prompt.
        let mut app = EditorApp::new(a.clone());
        app.open_path(b.clone());
        app.split_editor();
        app.focus_editor_group(EditorGroupSide::Right, None, None);
        assert_eq!(app.active_editor_group, EditorGroupSide::Right);
        assert_eq!(app.tabs.len(), 1);
        assert_eq!(app.document.path, b);
        app.close_tab(0);
        assert!(app.close_tab_prompt.is_none());
        assert!(!app.has_split_editor());
        assert!(app.inactive_tabs.is_none() && app.inactive_document.is_none());
        assert_eq!(app.active_editor_group, EditorGroupSide::Left);
        assert_eq!(app.document.path, b);
        assert_eq!(app.tabs.paths(), vec![a.clone(), b.clone()]);
        assert!(app.status.contains("收起"), "status={}", app.status);

        // A dirty last tab prompts first: Cancel keeps the split, Discard
        // collapses it and focuses the clean surviving group. The right group
        // holds only c.rs while the left group keeps the clean a.rs.
        let c = root.join("c.rs");
        std::fs::write(&c, "fn c() {}\n").unwrap();
        let c = std::fs::canonicalize(c).unwrap();
        let mut app = EditorApp::new(a.clone());
        app.split_editor();
        app.focus_editor_group(EditorGroupSide::Right, None, None);
        app.open_path(c.clone());
        app.activate_tab(0);
        app.close_tab(0);
        assert_eq!(app.tabs.len(), 1);
        assert_eq!(app.document.path, c);
        app.insert_text("// dirty\n");
        assert!(app.document.dirty);
        app.close_tab(0);
        assert_eq!(app.close_tab_prompt, Some(0));
        assert!(app.has_split_editor());
        app.resolve_close_tab_prompt(CloseTabDecision::Cancel);
        assert!(app.has_split_editor());
        app.close_tab(0);
        app.resolve_close_tab_prompt(CloseTabDecision::Discard);
        assert!(!app.has_split_editor());
        assert_eq!(app.active_editor_group, EditorGroupSide::Left);
        assert_eq!(app.document.path, a);
        assert_eq!(app.tabs.paths(), vec![a.clone()]);
        assert!(!app.document.dirty);

        // Without a split the final tab is still protected.
        let mut single = EditorApp::new(a.clone());
        single.close_tab(0);
        assert_eq!(single.tabs.len(), 1);
        assert!(single.status.contains("至少保留一个标签页"));

        drop(app);
        drop(single);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn tab_shift_tab_and_indent_commands_indent_lines_and_respect_selection_kinds() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-indent-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("main.rs");
        let original = "fn a() {\nlet x = 1;\nlet y = 2;\n}\n";
        std::fs::write(&path, original).unwrap();
        let mut app = EditorApp::new(path);
        let ctx = egui::Context::default();
        super::shell::configure_style(&ctx);
        let frame = |events| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 800.0),
            )),
            events,
            ..Default::default()
        };
        let press_tab = |shift| egui::Event::Key {
            key: egui::Key::Tab,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers {
                shift,
                ..Default::default()
            },
        };
        let send_tab = |app: &mut EditorApp, shift: bool| {
            ctx.memory_mut(|memory| memory.request_focus(editor_id()));
            let mut output = ctx.run_ui(frame(vec![press_tab(shift)]), |ui| {
                super::shell::render_workbench(app, ui)
            });
            output.textures_delta.clear();
        };

        // `editor.action.indentLines` indents all selected lines (a selection
        // ending at column 0 excludes that boundary line) in one transaction.
        app.document.anchor = Point::new(1, 0);
        app.document.cursor = Point::new(3, 0);
        assert!(app.selection_wants_line_indent());
        app.execute_command("editor.action.indentLines", &ctx);
        assert_eq!(
            app.document.buffer.to_string(),
            "fn a() {\n    let x = 1;\n    let y = 2;\n}\n"
        );
        assert_eq!(app.document.anchor, Point::new(1, 0));
        assert_eq!(app.document.cursor, Point::new(3, 0));
        app.execute_command("edit.undo", &ctx);
        assert_eq!(app.document.buffer.to_string(), original);

        // Tab on a multi-line selection indents every covered line; Shift+Tab
        // then outdents the same lines and shifts columns back.
        let line1_len = app.document.buffer.line_text(1).chars().count() as u32;
        let line2_len = app.document.buffer.line_text(2).chars().count() as u32;
        app.document.anchor = Point::new(1, 0);
        app.document.cursor = Point::new(2, line2_len);
        send_tab(&mut app, false);
        assert_eq!(
            app.document.buffer.to_string(),
            "fn a() {\n    let x = 1;\n    let y = 2;\n}\n"
        );
        assert_eq!(app.document.anchor, Point::new(1, 0));
        assert_eq!(app.document.cursor, Point::new(2, line2_len + 4));
        send_tab(&mut app, true);
        assert_eq!(app.document.buffer.to_string(), original);
        assert_eq!(app.document.cursor, Point::new(2, line2_len));
        assert!(app.status.contains("减少行缩进"), "status={}", app.status);

        // A whole single-line selection also indents that line with Tab.
        app.document.anchor = Point::new(1, 0);
        app.document.cursor = Point::new(1, line1_len);
        assert!(app.selection_wants_line_indent());
        send_tab(&mut app, false);
        assert_eq!(
            app.document.buffer.to_string(),
            "fn a() {\n    let x = 1;\nlet y = 2;\n}\n"
        );

        // A partial single-line selection keeps VS Code's replace-with-indent
        // behavior instead of indenting the whole line.
        app.execute_command("edit.undo", &ctx);
        app.document.anchor = Point::new(1, 4);
        app.document.cursor = Point::new(1, 5);
        assert!(!app.selection_wants_line_indent());
        send_tab(&mut app, false);
        assert_eq!(
            app.document.buffer.to_string(),
            format!("fn a() {{\nlet{} = 1;\nlet y = 2;\n}}\n", " ".repeat(5))
        );

        // Shift+Tab with a collapsed caret outdents the current line and moves
        // the caret left by the removed indentation.
        app.execute_command("edit.undo", &ctx);
        app.document.anchor = Point::new(1, 0);
        app.document.cursor = Point::new(1, line1_len);
        app.indent_selection_lines(false);
        app.document.anchor = Point::new(1, 6);
        app.document.cursor = Point::new(1, 6);
        send_tab(&mut app, true);
        assert_eq!(app.document.buffer.to_string(), original);
        assert_eq!(
            (app.document.cursor.line, app.document.cursor.column),
            (1, 2)
        );

        // Tab size and insertSpaces are honored, including tab characters.
        let tabs_path = root.join("tabs.rs");
        std::fs::write(&tabs_path, "a\nb\n").unwrap();
        let mut tabs = EditorApp::new(tabs_path);
        tabs.settings.editor.tab_size = Some(2);
        tabs.settings.editor.insert_spaces = Some(false);
        tabs.document.anchor = Point::new(0, 0);
        tabs.document.cursor = Point::new(1, 1);
        assert!(tabs.indent_selection_lines(false));
        assert_eq!(tabs.document.buffer.to_string(), "\ta\n\tb\n");
        assert!(tabs.indent_selection_lines(true));
        assert_eq!(tabs.document.buffer.to_string(), "a\nb\n");

        // Outdent removes one leading tab or up to tabSize leading spaces per
        // line via the command, leaving other lines untouched.
        let mixed_path = root.join("mixed.rs");
        std::fs::write(&mixed_path, "\t  x\n   y\n z\n").unwrap();
        let mut mixed = EditorApp::new(mixed_path);
        mixed.settings.editor.tab_size = Some(2);
        mixed.settings.editor.insert_spaces = Some(true);
        mixed.document.anchor = Point::new(0, 0);
        mixed.document.cursor = Point::new(2, 2);
        mixed.execute_command("editor.action.outdentLines", &ctx);
        assert_eq!(mixed.document.buffer.to_string(), "  x\n y\nz\n");

        drop(app);
        drop(tabs);
        drop(mixed);
        let _ = std::fs::remove_dir_all(root);
    }

    fn new_bracket_test_app(name: &str, extension: &str, source: &str) -> (EditorApp, PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-bracket-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join(format!("sample.{extension}"));
        std::fs::write(&path, source).unwrap();
        let mut app = EditorApp::new_with_lsp_registry(path, Default::default());
        if !app.settings.extra.is_object() {
            app.settings.extra = serde_json::json!({});
        }
        if let Some(extra) = app.settings.extra.as_object_mut() {
            extra.remove("editor.matchBrackets");
        }
        (app, root)
    }

    fn set_bracket_test_cursor(app: &mut EditorApp, offset: usize) {
        let point = app.document.buffer.char_to_point(offset);
        app.document.cursor = point;
        app.document.anchor = point;
        app.document.extra_selections.clear();
        app.document.view.set_cursor(point);
        app.ensure_cursor_visible = false;
    }

    #[test]
    fn jump_to_bracket_matches_vscode_direct_enclosing_and_next_cases() {
        let source = "var x = (3 + (5-7)); y();\n";
        let (mut app, root) = new_bracket_test_app("jump", "txt", source);
        let ctx = egui::Context::default();

        // Cursor on a closing bracket (or immediately after it) jumps to opener.
        for start in [18, 19] {
            set_bracket_test_cursor(&mut app, start);
            app.execute_command("editor.action.jumpToBracket", &ctx);
            assert_eq!(app.document.cursor, app.document.buffer.char_to_point(8));
        }
        // Cursor on an opener jumps to the matching closer.
        set_bracket_test_cursor(&mut app, 8);
        app.execute_command("editor.action.jumpToBracket", &ctx);
        assert_eq!(app.document.cursor, app.document.buffer.char_to_point(18));

        // Between brackets: jump to the enclosing pair's closing bracket.
        set_bracket_test_cursor(&mut app, 15);
        app.execute_command("editor.action.jumpToBracket", &ctx);
        assert_eq!(app.document.cursor, app.document.buffer.char_to_point(17));

        // Outside all pairs: jump to the first following bracket.
        set_bracket_test_cursor(&mut app, 20);
        app.execute_command("editor.action.jumpToBracket", &ctx);
        assert_eq!(app.document.cursor, app.document.buffer.char_to_point(22));

        // No bracket remains: cursor and selections stay unchanged.
        set_bracket_test_cursor(&mut app, source.chars().count() - 1);
        let before = app.document.cursor;
        app.execute_command("editor.action.jumpToBracket", &ctx);
        assert_eq!(app.document.cursor, before);
        assert!(app.document.extra_selections.is_empty());

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn select_to_bracket_handles_direction_enclosing_and_multicursor() {
        let source = "{  }   {   }   { }";
        let (mut app, root) = new_bracket_test_app("select", "txt", source);
        let ctx = egui::Context::default();

        // Three collapsed cursors inside three pairs become three selections.
        app.document.extra_selections = vec![(2, 2), (9, 9)];
        set_bracket_test_cursor(&mut app, 16);
        app.document.extra_selections = vec![(2, 2), (9, 9)];
        app.execute_command("editor.action.selectToBracket", &ctx);
        assert_eq!(app.all_selection_offsets(), vec![(0, 4), (7, 12), (15, 18)]);
        assert_eq!(app.document.anchor, app.document.buffer.char_to_point(15));
        assert_eq!(app.document.cursor, app.document.buffer.char_to_point(18));

        // Starting on a closing bracket selects backwards just like VS Code.
        set_bracket_test_cursor(&mut app, 17);
        app.execute_command("editor.action.selectToBracket", &ctx);
        assert_eq!(app.document.anchor, app.document.buffer.char_to_point(18));
        assert_eq!(app.document.cursor, app.document.buffer.char_to_point(15));
        assert_eq!(app.selection_offsets(), Some((15, 18)));

        // Starting immediately after a closing bracket keeps reverse direction.
        set_bracket_test_cursor(&mut app, 4);
        app.execute_command("editor.action.selectToBracket", &ctx);
        assert_eq!(app.document.anchor, app.document.buffer.char_to_point(4));
        assert_eq!(app.document.cursor, app.document.buffer.char_to_point(0));

        // Outside any pair, select the next matched pair.
        let (mut outside, outside_root) = new_bracket_test_app("select-next", "txt", "x {value}");
        set_bracket_test_cursor(&mut outside, 0);
        outside.execute_command("editor.action.selectToBracket", &ctx);
        assert_eq!(outside.selection_offsets(), Some((2, 9)));
        assert_eq!(
            outside.document.anchor,
            outside.document.buffer.char_to_point(2)
        );
        assert_eq!(
            outside.document.cursor,
            outside.document.buffer.char_to_point(9)
        );

        drop(app);
        drop(outside);
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(outside_root);
    }

    #[test]
    fn remove_brackets_is_atomic_undoable_and_multicursor_aware() {
        let source = "fn f() { let x = [1, 2]; }\n";
        let (mut app, root) = new_bracket_test_app("remove", "rs", source);
        let ctx = egui::Context::default();
        set_bracket_test_cursor(&mut app, 18);
        app.execute_command("editor.action.removeBrackets", &ctx);
        assert_eq!(
            app.document.buffer.to_string(),
            "fn f() { let x = 1, 2; }\n"
        );
        assert_eq!(app.document.cursor, app.document.buffer.char_to_point(17));
        assert!(app.document.dirty);
        app.execute_command("edit.undo", &ctx);
        assert_eq!(app.document.buffer.to_string(), source);

        let multi_source = "a() b[] c{}\n";
        let (mut multi, multi_root) = new_bracket_test_app("remove-multi", "txt", multi_source);
        multi.document.extra_selections = vec![(2, 2), (6, 6)];
        set_bracket_test_cursor(&mut multi, 10);
        multi.document.extra_selections = vec![(2, 2), (6, 6)];
        multi.execute_command("editor.action.removeBrackets", &ctx);
        assert_eq!(multi.document.buffer.to_string(), "a b c\n");
        assert_eq!(multi.all_selection_offsets(), vec![(1, 1), (3, 3), (5, 5)]);
        assert_eq!(
            multi.document.cursor,
            multi.document.buffer.char_to_point(5)
        );
        multi.execute_command("edit.undo", &ctx);
        assert_eq!(multi.document.buffer.to_string(), multi_source);
        assert_eq!(multi.document.cursor, Point::new(0, 10));
        assert_eq!(multi.document.extra_selections, vec![(2, 2), (6, 6)]);
        multi.execute_command("edit.redo", &ctx);
        assert_eq!(multi.document.buffer.to_string(), "a b c\n");
        assert_eq!(multi.document.cursor, Point::new(0, 5));
        assert_eq!(multi.document.extra_selections, vec![(1, 1), (3, 3)]);

        drop(app);
        drop(multi);
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(multi_root);
    }

    #[test]
    fn bracket_matching_honors_tree_sitter_string_and_comment_highlights() {
        let source = "fn main() { let s = \"( not a bracket )\"; /* [ ] */ let x = (1); }\n";
        let (mut app, root) = new_bracket_test_app("syntax", "rs", source);
        app.settings.editor.font_size = Some(15.0);

        // Parenthesis inside a string literal is not a bracket token.
        set_bracket_test_cursor(&mut app, 21);
        assert!(app.match_bracket_near_cursor(21).is_none());
        let columns = app.bracket_columns_for_line(0);
        assert!(!columns.contains(&21));
        assert!(!columns.contains(&37));
        // Default `always` still highlights the enclosing function braces.
        assert!(columns.contains(&10));
        assert!(columns.contains(&64));

        // Comment brackets are likewise ignored.
        set_bracket_test_cursor(&mut app, 43);
        assert!(app.match_bracket_near_cursor(44).is_none());
        let columns = app.bracket_columns_for_line(0);
        assert!(!columns.contains(&44));
        assert!(!columns.contains(&46));

        // Real code brackets still match and highlight after syntax filtering.
        set_bracket_test_cursor(&mut app, 59);
        assert_eq!(
            app.match_bracket_near_cursor(59),
            Some(BracketPair {
                open: 59,
                close: 61
            })
        );
        assert_eq!(app.bracket_columns_for_line(0), vec![59, 61]);

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn bracket_highlight_modes_and_edit_invalidation_follow_settings() {
        let source = "fn main() { let x = (1 + 2); }\n";
        let (mut app, root) = new_bracket_test_app("modes", "rs", source);
        // Cursor on `1` inside the inner parentheses.
        set_bracket_test_cursor(&mut app, 22);
        assert_eq!(app.bracket_columns_for_line(0), vec![20, 26]);

        app.settings.extra.as_object_mut().unwrap().insert(
            "editor.matchBrackets".into(),
            serde_json::Value::String("near".into()),
        );
        assert!(app.bracket_columns_for_line(0).is_empty());

        // `near` still highlights when the caret directly touches a bracket.
        set_bracket_test_cursor(&mut app, 20);
        assert_eq!(app.bracket_columns_for_line(0), vec![20, 26]);

        app.settings.extra.as_object_mut().unwrap().insert(
            "editor.matchBrackets".into(),
            serde_json::Value::String("never".into()),
        );
        assert!(app.bracket_columns_for_line(0).is_empty());

        app.settings.extra.as_object_mut().unwrap().insert(
            "editor.matchBrackets".into(),
            serde_json::Value::String("always".into()),
        );
        set_bracket_test_cursor(&mut app, 22);
        assert_eq!(app.bracket_columns_for_line(0), vec![20, 26]);

        // Editing under an unchanged cursor invalidates the cached offsets.
        let point = app.document.cursor;
        let transaction =
            Transaction::from_edits(vec![Edit::insert(20, "["), Edit::insert(27, "]")]);
        app.document.buffer.apply(&transaction);
        app.document.history.push(transaction.clone(), Merge::None);
        app.document.dirty = true;
        app.refresh_view_with_transaction(&transaction);
        app.document.cursor = point;
        app.document.anchor = point;
        app.document.view.set_cursor(point);
        // After wrapping in `[]`, the same character column now touches `(`,
        // so the stale [20, 26] cache must be replaced with the inner pair.
        assert_eq!(app.bracket_columns_for_line(0), vec![21, 27]);

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn default_jump_shortcut_dispatches_and_bracket_box_paints_headlessly() {
        let source = "fn main() { let x = (1 + 2); }\n";
        let (mut app, root) = new_bracket_test_app("gui", "rs", source);
        app.keymap = Keymap::default_keymap();
        app.settings.editor.minimap_enabled = Some(false);
        app.settings.extra.as_object_mut().unwrap().insert(
            "editor.minimap.enabled".into(),
            serde_json::Value::Bool(false),
        );
        set_bracket_test_cursor(&mut app, 26);

        let ctx = egui::Context::default();
        shell::configure_style(&ctx);
        let frame = |events| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 800.0),
            )),
            events,
            ..Default::default()
        };
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut warmup = ctx.run_ui(frame(Vec::new()), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        warmup.textures_delta.clear();
        let mut output = ctx.run_ui(frame(Vec::new()), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        output.textures_delta.clear();
        let bracket_fill = Color32::from_rgba_unmultiplied(0, 100, 0, 26);
        assert!(
            output
                .shapes
                .iter()
                .any(|clipped| shape_tree_contains_fill(&clipped.shape, bracket_fill)),
            "matched bracket background boxes must be painted"
        );

        // Ctrl+Shift+\ is the default jumpToBracket binding.
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut output = ctx.run_ui(
            frame(vec![egui::Event::Key {
                key: egui::Key::Backslash,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers {
                    ctrl: true,
                    shift: true,
                    ..Default::default()
                },
            }]),
            |ui| shell::render_workbench(&mut app, ui),
        );
        output.textures_delta.clear();
        assert_eq!(app.document.cursor, app.document.buffer.char_to_point(20));

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn multi_cursor_line_move_copy_and_indent_commit_as_single_transactions() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-multi-line-ops-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let ctx = egui::Context::default();
        let write = |name: &str, text: &str| {
            let path = root.join(name);
            std::fs::write(&path, text).unwrap();
            path
        };

        // Two disjoint cursors move their own lines in one transaction.
        let path = write("move.rs", "a\nb\nc\nd\ne\n");
        let mut app = EditorApp::new(path);
        app.document.cursor = Point::new(3, 0);
        app.document.anchor = app.document.cursor;
        app.document.extra_selections = vec![(2, 2)];
        app.execute_command("editor.action.moveLinesUpAction", &ctx);
        assert_eq!(app.document.buffer.to_string(), "b\na\nd\nc\ne\n");
        assert_eq!(app.document.cursor, Point::new(2, 0));
        assert_eq!(app.document.extra_selections, vec![(0, 0)]);
        assert_eq!(app.all_selection_offsets(), vec![(0, 0), (4, 4)]);
        assert_eq!(app.document.history.undo_len(), 1);
        assert!(app.document.dirty);
        app.execute_command("edit.undo", &ctx);
        assert_eq!(app.document.buffer.to_string(), "a\nb\nc\nd\ne\n");

        // Copy-down maps the primary and extra cursors to their own lower
        // copies, even though the lower copy's line number depends on earlier
        // insertions in the same transaction.
        let path = write("copy.rs", "a\nb\nc\nd\n");
        let mut app = EditorApp::new(path);
        app.document.cursor = Point::new(2, 0);
        app.document.anchor = app.document.cursor;
        app.document.extra_selections = vec![(0, 0)];
        app.execute_command("editor.action.copyLinesDownAction", &ctx);
        assert_eq!(app.document.buffer.to_string(), "a\na\nb\nc\nc\nd\n");
        assert_eq!(app.document.cursor, Point::new(4, 0));
        assert_eq!(app.document.extra_selections, vec![(2, 2)]);
        assert_eq!(app.all_selection_offsets(), vec![(2, 2), (8, 8)]);
        assert_eq!(app.document.history.undo_len(), 1);
        app.execute_command("edit.undo", &ctx);
        assert_eq!(app.document.buffer.to_string(), "a\nb\nc\nd\n");
        assert_eq!(app.document.cursor, Point::new(2, 0));
        assert_eq!(app.document.extra_selections, vec![(0, 0)]);
        app.execute_command("edit.redo", &ctx);
        assert_eq!(app.document.buffer.to_string(), "a\na\nb\nc\nc\nd\n");
        assert_eq!(app.document.cursor, Point::new(4, 0));
        assert_eq!(app.document.extra_selections, vec![(2, 2)]);

        // Reverse selections keep their direction while following the block.
        let path = write("reverse.rs", "one\ntwo\nthree\n");
        let mut app = EditorApp::new(path);
        app.document.anchor = Point::new(1, 2);
        app.document.cursor = Point::new(0, 1);
        app.execute_command("editor.action.moveLinesDownAction", &ctx);
        assert_eq!(app.document.buffer.to_string(), "three\none\ntwo\n");
        assert_eq!(app.document.anchor, Point::new(2, 2));
        assert_eq!(app.document.cursor, Point::new(1, 1));
        app.execute_command("edit.undo", &ctx);
        assert_eq!(app.document.buffer.to_string(), "one\ntwo\nthree\n");
        assert_eq!(app.document.anchor, Point::new(1, 2));
        assert_eq!(app.document.cursor, Point::new(0, 1));
        app.execute_command("edit.redo", &ctx);
        assert_eq!(app.document.buffer.to_string(), "three\none\ntwo\n");
        assert_eq!(app.document.anchor, Point::new(2, 2));
        assert_eq!(app.document.cursor, Point::new(1, 1));

        // A multi-line full-line selection copied down follows the whole lower
        // copy instead of drifting into the source block.
        let path = write("copy-multiline.rs", "a\nb\nc\nd\n");
        let mut app = EditorApp::new(path);
        app.document.anchor = Point::new(0, 0);
        app.document.cursor = Point::new(2, 0);
        app.execute_command("editor.action.copyLinesDownAction", &ctx);
        assert_eq!(app.document.buffer.to_string(), "a\nb\na\nb\nc\nd\n");
        assert_eq!(app.document.anchor, Point::new(2, 0));
        assert_eq!(app.document.cursor, Point::new(4, 0));
        assert_eq!(app.selection_offsets(), Some((4, 8)));

        // Shared split panes receive the same atomic transaction and undo.
        let path = write("split.rs", "a\nb\nc\nd\n");
        let mut app = EditorApp::new(path);
        app.split_editor();
        app.document.cursor = Point::new(2, 0);
        app.document.anchor = app.document.cursor;
        app.document.extra_selections = vec![(0, 0)];
        app.execute_command("editor.action.copyLinesDownAction", &ctx);
        let copied = "a\na\nb\nc\nc\nd\n";
        assert_eq!(app.document.buffer.to_string(), copied);
        assert_eq!(
            app.inactive_document.as_ref().unwrap().buffer.to_string(),
            copied
        );
        app.execute_command("edit.undo", &ctx);
        assert_eq!(app.document.buffer.to_string(), "a\nb\nc\nd\n");
        assert_eq!(
            app.inactive_document.as_ref().unwrap().buffer.to_string(),
            "a\nb\nc\nd\n"
        );

        // Three carets on two lines: shared line gets one indentation edit.
        let path = write("indent.rs", "alpha\nbeta\ngamma\n");
        let mut app = EditorApp::new(path);
        app.settings.editor.tab_size = Some(2);
        app.settings.editor.insert_spaces = Some(true);
        app.document.cursor = Point::new(0, 1);
        app.document.anchor = app.document.cursor;
        app.document.extra_selections = vec![(0, 0), (11, 11)];
        app.execute_command("editor.action.indentLines", &ctx);
        assert_eq!(app.document.buffer.to_string(), "  alpha\nbeta\n  gamma\n");
        assert_eq!(app.document.cursor, Point::new(0, 3));
        assert_eq!(app.document.extra_selections, vec![(2, 2), (15, 15)]);
        app.execute_command("editor.action.outdentLines", &ctx);
        assert_eq!(app.document.buffer.to_string(), "alpha\nbeta\ngamma\n");
        assert_eq!(app.document.cursor, Point::new(0, 1));
        assert_eq!(app.document.extra_selections, vec![(0, 0), (11, 11)]);

        // Outdent removes a tab or up to tabSize spaces per touched line.
        let path = write("outdent.rs", "\tfoo\n    bar\n  baz\n");
        let mut app = EditorApp::new(path);
        app.settings.editor.tab_size = Some(4);
        app.settings.editor.insert_spaces = Some(true);
        app.document.cursor = Point::new(2, 0);
        app.document.anchor = app.document.cursor;
        app.document.extra_selections = vec![(0, 0), (6, 6)];
        app.execute_command("editor.action.outdentLines", &ctx);
        assert_eq!(app.document.buffer.to_string(), "foo\nbar\nbaz\n");
        assert_eq!(app.document.cursor, Point::new(2, 0));
        assert_eq!(app.document.extra_selections, vec![(0, 0), (4, 4)]);

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn multi_cursor_line_conflicts_and_noops_follow_primary_priority() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-line-conflict-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let ctx = egui::Context::default();

        // Primary c moves up over b; secondary b conflicts and is dropped.
        let path = root.join("conflict.txt");
        std::fs::write(&path, "a\nb\nc\n").unwrap();
        let mut app = EditorApp::new(path);
        app.document.cursor = Point::new(2, 0);
        app.document.anchor = app.document.cursor;
        app.document.extra_selections = vec![(2, 2)];
        app.execute_command("editor.action.moveLinesUpAction", &ctx);
        assert_eq!(app.document.buffer.to_string(), "a\nc\nb\n");
        assert_eq!(app.document.cursor, Point::new(1, 0));
        assert!(app.document.extra_selections.is_empty());
        assert_eq!(app.all_selection_offsets(), vec![(2, 2)]);
        assert_eq!(app.document.history.undo_len(), 1);

        // Every selection on the first line is a boundary no-op: no dirty bit,
        // no transaction, and both carets stay intact.
        let path = root.join("noop.txt");
        std::fs::write(&path, "a\nb\n").unwrap();
        let mut app = EditorApp::new(path);
        app.document.cursor = Point::new(0, 0);
        app.document.anchor = app.document.cursor;
        app.document.extra_selections = vec![(1, 1)];
        app.execute_command("editor.action.moveLinesUpAction", &ctx);
        assert_eq!(app.document.buffer.to_string(), "a\nb\n");
        assert!(!app.document.dirty);
        assert_eq!(app.document.history.undo_len(), 0);
        assert_eq!(app.document.cursor, Point::new(0, 0));
        assert_eq!(app.document.extra_selections, vec![(1, 1)]);

        // Swapping two identical empty lines only moves the caret; it does not
        // dirty the buffer or push a no-op undo entry.
        let path = root.join("empty-move.txt");
        std::fs::write(&path, "a\n\n\n").unwrap();
        let mut app = EditorApp::new(path);
        app.document.cursor = Point::new(2, 0);
        app.document.anchor = app.document.cursor;
        app.execute_command("editor.action.moveLinesUpAction", &ctx);
        assert_eq!(app.document.buffer.to_string(), "a\n\n\n");
        assert_eq!(app.document.cursor, Point::new(1, 0));
        assert!(!app.document.dirty);
        assert_eq!(app.document.history.undo_len(), 0);
        assert_eq!(app.status, "已向上移动行");

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn multi_cursor_copy_lines_shortcut_dispatches_through_headless_workbench() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-line-shortcut-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("shortcut.txt");
        std::fs::write(&path, "a\nb\nc\nd\n").unwrap();
        let mut app = EditorApp::new(path);
        app.keymap = Keymap::default_keymap();
        app.document.cursor = Point::new(2, 0);
        app.document.anchor = app.document.cursor;
        app.document.extra_selections = vec![(0, 0)];

        let ctx = egui::Context::default();
        let frame = |events| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 800.0),
            )),
            events,
            ..Default::default()
        };
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut warmup = ctx.run_ui(frame(Vec::new()), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        warmup.textures_delta.clear();

        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut output = ctx.run_ui(
            frame(vec![egui::Event::Key {
                key: egui::Key::ArrowUp,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers {
                    alt: true,
                    shift: true,
                    ..Default::default()
                },
            }]),
            |ui| shell::render_workbench(&mut app, ui),
        );
        output.textures_delta.clear();
        assert_eq!(app.document.buffer.to_string(), "a\na\nb\nc\nc\nd\n");
        assert_eq!(app.document.cursor, Point::new(3, 0));
        assert_eq!(app.document.extra_selections, vec![(0, 0)]);
        assert_eq!(app.all_selection_offsets(), vec![(0, 0), (6, 6)]);
        assert!(app.status.contains("向上复制"));

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn word_navigation_commands_preserve_direction_and_move_all_cursors() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-word-nav-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let ctx = egui::Context::default();
        let source = "let alpha = beta + gamma;\nnext line\n";
        let path = root.join("words.txt");
        std::fs::write(&path, source).unwrap();
        let gamma_start = source.find("gamma").unwrap();
        let gamma_end = gamma_start + "gamma".len();
        let mut app = EditorApp::new(path);

        // Ctrl+Left lands at the start of the current word.
        app.document.cursor = app.document.buffer.char_to_point(gamma_end);
        app.document.anchor = app.document.cursor;
        app.execute_command("cursorWordLeft", &ctx);
        assert_eq!(
            app.document.cursor,
            app.document.buffer.char_to_point(gamma_start)
        );
        assert_eq!(app.document.anchor, app.document.cursor);

        // Ctrl+Shift+Left extends backwards from the active end and preserves
        // an active cursor at the selection start.
        app.document.cursor = app.document.buffer.char_to_point(gamma_end);
        app.document.anchor = app.document.cursor;
        app.execute_command("cursorWordLeftSelect", &ctx);
        assert_eq!(
            app.document.anchor,
            app.document.buffer.char_to_point(gamma_end)
        );
        assert_eq!(
            app.document.cursor,
            app.document.buffer.char_to_point(gamma_start)
        );

        // Ctrl+Right acts from the active cursor (the start of the reverse
        // selection), moves to the word end, and collapses the selection.
        app.execute_command("cursorWordRight", &ctx);
        assert_eq!(
            app.document.cursor,
            app.document.buffer.char_to_point(gamma_end)
        );
        assert_eq!(app.document.anchor, app.document.cursor);

        // Ctrl+Shift+Right selects forward from a collapsed caret.
        app.execute_command("cursorWordRightSelect", &ctx);
        assert_eq!(
            app.document.anchor,
            app.document.buffer.char_to_point(gamma_end)
        );
        let semicolon = source.find(';').unwrap();
        assert_eq!(
            app.document.cursor,
            app.document.buffer.char_to_point(semicolon + 1)
        );

        // Multiple carets move by word independently in one command.
        let multi_source = "alpha beta\ngamma delta\n";
        let path = root.join("multi.txt");
        std::fs::write(&path, multi_source).unwrap();
        let mut multi = EditorApp::new(path);
        let beta_end = multi_source.find("beta").unwrap() + 4;
        let delta_end = multi_source.find("delta").unwrap() + 5;
        multi.document.cursor = multi.document.buffer.char_to_point(delta_end);
        multi.document.anchor = multi.document.cursor;
        multi.document.extra_selections = vec![(beta_end, beta_end)];
        multi.execute_command("cursorWordLeft", &ctx);
        assert_eq!(
            multi.document.cursor,
            multi.document.buffer.char_to_point(delta_end - 5)
        );
        assert_eq!(
            multi.document.extra_selections,
            vec![(beta_end - 4, beta_end - 4)]
        );

        drop(app);
        drop(multi);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn delete_word_commands_cover_multicursor_crlf_and_single_step_undo() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-delete-word-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let ctx = egui::Context::default();

        // Delete left removes the previous word and its trailing space, then
        // the preceding word on the next invocation.
        let source = "alpha beta gamma\n";
        let path = root.join("left.txt");
        std::fs::write(&path, source).unwrap();
        let gamma_start = source.find("gamma").unwrap();
        let mut app = EditorApp::new(path);
        app.document.cursor = app.document.buffer.char_to_point(gamma_start + 5);
        app.document.anchor = app.document.cursor;
        app.execute_command("deleteWordLeft", &ctx);
        assert_eq!(app.document.buffer.to_string(), "alpha beta \n");
        assert_eq!(
            app.document.cursor,
            app.document.buffer.char_to_point(gamma_start)
        );
        app.execute_command("deleteWordLeft", &ctx);
        assert_eq!(app.document.buffer.to_string(), "alpha \n");
        assert_eq!(app.document.cursor, app.document.buffer.char_to_point(6));

        // Delete right removes a word, and a following invocation removes the
        // whitespace run before the next word without touching the word.
        let path = root.join("right.txt");
        std::fs::write(&path, "alpha beta gamma").unwrap();
        let mut app = EditorApp::new(path);
        app.document.cursor = Point::new(0, 0);
        app.document.anchor = app.document.cursor;
        app.execute_command("deleteWordRight", &ctx);
        assert_eq!(app.document.buffer.to_string(), " beta gamma");
        app.execute_command("deleteWordRight", &ctx);
        assert_eq!(app.document.buffer.to_string(), "beta gamma");
        assert_eq!(app.document.cursor, Point::new(0, 0));

        // Non-empty selections are deleted as a whole by either command.
        let source = "alpha beta";
        let path = root.join("selection.txt");
        std::fs::write(&path, source).unwrap();
        let mut app = EditorApp::new(path);
        app.document.anchor = Point::new(0, 0);
        app.document.cursor = Point::new(0, 5);
        app.execute_command("deleteWordLeft", &ctx);
        assert_eq!(app.document.buffer.to_string(), " beta");
        assert_eq!(app.document.cursor, Point::new(0, 0));
        app.execute_command("edit.undo", &ctx);
        assert_eq!(app.document.buffer.to_string(), source);
        app.document.anchor = Point::new(0, 5);
        app.document.cursor = Point::new(0, 0);
        app.execute_command("deleteWordRight", &ctx);
        assert_eq!(app.document.buffer.to_string(), " beta");
        assert_eq!(app.document.cursor, Point::new(0, 0));

        // Two cursors delete words in one transaction, preserving CRLF and
        // restoring both text and newlines with a single undo.
        let source = "one two\r\n    three four\r\n";
        let path = root.join("multi-crlf.txt");
        std::fs::write(&path, source).unwrap();
        let line1_indent_end = source.find("three").unwrap();
        let mut app = EditorApp::new(path);
        app.document.cursor = Point::new(0, 0);
        app.document.anchor = app.document.cursor;
        app.document.extra_selections = vec![(line1_indent_end, line1_indent_end)];
        app.execute_command("deleteWordRight", &ctx);
        assert_eq!(app.document.buffer.to_string(), " two\r\n     four\r\n");
        assert_eq!(app.document.cursor, Point::new(0, 0));
        assert_eq!(app.document.extra_selections, vec![(10, 10)]);
        assert_eq!(app.document.history.undo_len(), 1);
        app.execute_command("edit.undo", &ctx);
        assert_eq!(app.document.buffer.to_string(), source);
        assert_eq!(app.document.cursor, Point::new(0, 0));
        assert_eq!(
            app.document.extra_selections,
            vec![(line1_indent_end, line1_indent_end)]
        );
        app.execute_command("edit.redo", &ctx);
        assert_eq!(app.document.buffer.to_string(), " two\r\n     four\r\n");
        assert_eq!(app.document.extra_selections, vec![(10, 10)]);

        // At line start Delete Word Left removes CRLF first; after indentation
        // it removes only that indentation.
        let source = "foo\r\n    bar\r\n";
        let path = root.join("crlf-left.txt");
        std::fs::write(&path, source).unwrap();
        let mut app = EditorApp::new(path);
        app.document.cursor = Point::new(1, 4);
        app.document.anchor = app.document.cursor;
        app.execute_command("deleteWordLeft", &ctx);
        assert_eq!(app.document.buffer.to_string(), "foo\r\nbar\r\n");
        assert_eq!(app.document.cursor, Point::new(1, 0));
        app.execute_command("deleteWordLeft", &ctx);
        assert_eq!(app.document.buffer.to_string(), "foobar\r\n");
        assert_eq!(app.document.cursor, Point::new(0, 3));

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn word_shortcuts_dispatch_through_headless_workbench() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-word-shortcut-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("shortcut.txt");
        std::fs::write(&path, "alpha beta gamma").unwrap();
        let mut app = EditorApp::new(path);
        app.keymap = Keymap::default_keymap();
        app.document.cursor = Point::new(0, 16);
        app.document.anchor = app.document.cursor;

        let ctx = egui::Context::default();
        let frame = |events| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 800.0),
            )),
            events,
            ..Default::default()
        };
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut warmup = ctx.run_ui(frame(Vec::new()), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        warmup.textures_delta.clear();
        let press = |app: &mut EditorApp, key: egui::Key, modifiers: egui::Modifiers| {
            ctx.memory_mut(|memory| memory.request_focus(editor_id()));
            let mut output = ctx.run_ui(
                frame(vec![egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers,
                }]),
                |ui| shell::render_workbench(app, ui),
            );
            output.textures_delta.clear();
        };

        // Ctrl+Backspace deletes gamma.
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut output = ctx.run_ui(
            frame(vec![egui::Event::Key {
                key: egui::Key::Backspace,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers {
                    ctrl: true,
                    ..Default::default()
                },
            }]),
            |ui| shell::render_workbench(&mut app, ui),
        );
        output.textures_delta.clear();
        assert_eq!(app.document.buffer.to_string(), "alpha beta ");
        assert_eq!(app.document.cursor, Point::new(0, 11));

        // Ctrl+Left moves to the start of beta.
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut output = ctx.run_ui(
            frame(vec![egui::Event::Key {
                key: egui::Key::ArrowLeft,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers {
                    ctrl: true,
                    ..Default::default()
                },
            }]),
            |ui| shell::render_workbench(&mut app, ui),
        );
        output.textures_delta.clear();
        assert_eq!(app.document.cursor, Point::new(0, 6));

        // Ctrl+Shift+Right selects the whole word beta.
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut output = ctx.run_ui(
            frame(vec![egui::Event::Key {
                key: egui::Key::ArrowRight,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers {
                    ctrl: true,
                    shift: true,
                    ..Default::default()
                },
            }]),
            |ui| shell::render_workbench(&mut app, ui),
        );
        output.textures_delta.clear();
        assert_eq!(app.document.anchor, Point::new(0, 6));
        assert_eq!(app.document.cursor, Point::new(0, 10));
        assert_eq!(app.selection_offsets(), Some((6, 10)));

        let ctrl = egui::Modifiers {
            ctrl: true,
            ..Default::default()
        };
        press(&mut app, egui::Key::Delete, ctrl);
        assert_eq!(app.document.buffer.to_string(), "alpha  ");
        assert_eq!(app.document.cursor, Point::new(0, 6));
        press(&mut app, egui::Key::Z, ctrl);
        assert_eq!(app.document.buffer.to_string(), "alpha beta ");
        assert_eq!(app.document.anchor, Point::new(0, 6));
        assert_eq!(app.document.cursor, Point::new(0, 10));
        press(&mut app, egui::Key::Y, ctrl);
        assert_eq!(app.document.buffer.to_string(), "alpha  ");
        assert_eq!(app.document.cursor, Point::new(0, 6));
        assert_eq!(app.selection_offsets(), None);

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn multi_cursor_vertical_commands_clone_carets_and_selections() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-add-cursor-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let ctx = egui::Context::default();

        let path = root.join("lines.txt");
        std::fs::write(&path, "alpha\nbeta\ngamma\n").unwrap();
        let mut app = EditorApp::new(path);
        app.document.cursor = Point::new(0, 2);
        app.document.anchor = app.document.cursor;
        app.execute_command("editor.action.insertCursorBelow", &ctx);
        assert_eq!(app.document.cursor, Point::new(0, 2));
        assert_eq!(app.document.extra_selections, vec![(8, 8)]);
        assert_eq!(app.all_selection_offsets(), vec![(2, 2), (8, 8)]);
        assert!(app.status.contains("已添加 1 个光标"));

        // Running again translates both existing cursors, yielding a three-line
        // column while deduplicating the overlapping middle position.
        app.execute_command("editor.action.insertCursorBelow", &ctx);
        assert_eq!(app.all_selection_offsets(), vec![(2, 2), (8, 8), (13, 13)]);
        assert_eq!(app.document.cursor, Point::new(0, 2));
        app.execute_command("editor.action.insertCursorAbove", &ctx);
        assert_eq!(app.all_selection_offsets(), vec![(2, 2), (8, 8), (13, 13)]);
        assert!(app.status.contains("已到达行边界"));
        app.escape_editor();
        assert!(app.document.extra_selections.is_empty());
        assert_eq!(app.document.cursor, Point::new(0, 2));

        // A selection translated down becomes a second selection below.
        let path = root.join("selection.txt");
        std::fs::write(&path, "abc\ndef\nghi\n").unwrap();
        let mut app = EditorApp::new(path);
        app.document.anchor = Point::new(0, 0);
        app.document.cursor = Point::new(0, 3);
        app.execute_command("editor.action.insertCursorBelow", &ctx);
        assert_eq!(app.document.anchor, Point::new(0, 0));
        assert_eq!(app.document.cursor, Point::new(0, 3));
        assert_eq!(app.document.extra_selections, vec![(4, 7)]);
        assert_eq!(app.all_selection_offsets(), vec![(0, 3), (4, 7)]);

        // Shorter target lines clamp the copied column.
        let path = root.join("clamp.txt");
        std::fs::write(&path, "longline\nx\nmedium\n").unwrap();
        let mut app = EditorApp::new(path);
        app.document.cursor = Point::new(2, 6);
        app.document.anchor = app.document.cursor;
        app.execute_command("editor.action.insertCursorAbove", &ctx);
        assert_eq!(app.document.cursor, Point::new(2, 6));
        assert_eq!(app.document.extra_selections, vec![(10, 10)]);

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn multi_cursor_arrows_home_end_and_direct_alt_click_update_all_cursors() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-move-multi-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("movement.txt");
        std::fs::write(&path, "abcd\nefgh\n").unwrap();
        let mut app = EditorApp::new(path);
        app.document.cursor = Point::new(0, 2);
        app.document.anchor = app.document.cursor;
        app.document.extra_selections = vec![(8, 8)];

        app.move_cursor(1, 0, false);
        assert_eq!(app.document.cursor, Point::new(0, 3));
        assert_eq!(app.document.extra_selections, vec![(9, 9)]);
        app.move_cursor(0, 1, false);
        assert_eq!(app.document.cursor, Point::new(1, 3));
        assert_eq!(app.document.extra_selections, vec![(10, 10)]);

        // Shift+Home extends every selection from its active end; End without
        // Shift collapses every cursor at its line end.
        let path = root.join("edges.txt");
        std::fs::write(&path, "abcd\nefgh\n").unwrap();
        let mut app = EditorApp::new(path);
        app.document.cursor = Point::new(0, 4);
        app.document.anchor = app.document.cursor;
        app.document.extra_selections = vec![(8, 8)];
        app.move_to_line_edge(false, true);
        assert_eq!(app.document.anchor, Point::new(0, 4));
        assert_eq!(app.document.cursor, Point::new(0, 0));
        assert_eq!(app.document.extra_selections, vec![(5, 8)]);
        assert_eq!(app.all_selection_offsets(), vec![(0, 4), (5, 8)]);
        app.move_to_line_edge(true, false);
        assert_eq!(app.document.anchor, Point::new(0, 4));
        assert_eq!(app.document.cursor, Point::new(0, 4));
        assert_eq!(app.document.extra_selections, vec![(9, 9)]);

        // Alt+click insertion helper adds a caret independently of main state.
        app.add_cursor_at_point(Point::new(1, 1));
        assert_eq!(app.document.cursor, Point::new(0, 4));
        assert_eq!(app.document.extra_selections, vec![(6, 6), (9, 9)]);
        assert!(app.status.contains("已添加光标"));
        app.escape_editor();
        assert!(app.document.extra_selections.is_empty());

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn add_cursor_shortcuts_escape_and_alt_click_render_headlessly() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-add-cursor-ui-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("ui.txt");
        std::fs::write(&path, "alpha\nbeta\ngamma\n").unwrap();
        let mut app = EditorApp::new(path);
        app.keymap = Keymap::default_keymap();
        app.document.cursor = Point::new(0, 2);
        app.document.anchor = app.document.cursor;

        let ctx = egui::Context::default();
        let frame = |events| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 800.0),
            )),
            events,
            ..Default::default()
        };
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut warmup = ctx.run_ui(frame(Vec::new()), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        warmup.textures_delta.clear();
        let mut settled = ctx.run_ui(frame(Vec::new()), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        settled.textures_delta.clear();

        // Ctrl+Alt+Down adds a cursor one line below at the same column.
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut output = ctx.run_ui(
            frame(vec![egui::Event::Key {
                key: egui::Key::ArrowDown,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers {
                    ctrl: true,
                    alt: true,
                    ..Default::default()
                },
            }]),
            |ui| shell::render_workbench(&mut app, ui),
        );
        output.textures_delta.clear();
        assert_eq!(app.document.extra_selections, vec![(8, 8)]);

        // Escape clears secondary cursors while preserving the primary.
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut output = ctx.run_ui(
            frame(vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }]),
            |ui| shell::render_workbench(&mut app, ui),
        );
        output.textures_delta.clear();
        assert!(app.document.extra_selections.is_empty());
        assert_eq!(app.document.cursor, Point::new(0, 2));

        // Alt+click on the primary line adds a caret at the clicked column.
        let rect = app.last_cursor_rect.expect("editor line rect");
        let click_pos = egui::pos2(rect.left() + app.text_x_offset() + 70.0, rect.center().y);
        let alt = egui::Modifiers {
            alt: true,
            ..Default::default()
        };
        let press = frame(vec![
            egui::Event::ModifiersChanged(alt),
            egui::Event::PointerMoved(click_pos),
            egui::Event::PointerButton {
                pos: click_pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: alt,
            },
        ]);
        let mut output = ctx.run_ui(press, |ui| {
            shell::render_workbench(&mut app, ui);
        });
        output.textures_delta.clear();
        let release = frame(vec![
            egui::Event::ModifiersChanged(alt),
            egui::Event::PointerButton {
                pos: click_pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: alt,
            },
        ]);
        let mut output = ctx.run_ui(release, |ui| {
            shell::render_workbench(&mut app, ui);
        });
        output.textures_delta.clear();
        assert_eq!(app.document.extra_selections, vec![(5, 5)]);
        assert_eq!(app.document.cursor, Point::new(0, 2));

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn folding_commands_collapse_map_cursors_and_unfold_all() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-folding-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("folding.rs");
        let source = "fn main() {\n    let x = 1;\n    if x > 0 {\n        work();\n    }\n}\n\nfn other() {\n    other_work();\n}";
        std::fs::write(&path, source).unwrap();
        let mut app = EditorApp::new(path);
        let ctx = egui::Context::default();
        assert_eq!(app.document.folding.ranges().len(), 3);
        app.ensure_inline_diff_layout();
        assert_eq!(app.editor_row_count(), 10);

        // Folding from a hidden body line selects the innermost containing block
        // and moves the cursor to its visible header.
        app.document.cursor = Point::new(1, 6);
        app.document.anchor = app.document.cursor;
        app.execute_command("editor.fold", &ctx);
        assert!(app.document.folding.is_collapsed_start(0));
        assert_eq!(app.document.cursor, Point::new(0, 6));
        app.ensure_inline_diff_layout();
        // Tree-sitter folds the closing brace into the range, matching
        // rust-analyzer's inclusive `textDocument/foldingRange` convention.
        assert_eq!(app.editor_row_count(), 5);
        assert_eq!(app.visible_buffer_lines_for_rows(1..2), 6..7);
        assert_eq!(app.visible_buffer_lines_for_rows(0..1), 0..1);
        assert_eq!(app.visible_buffer_lines_for_rows(4..5), 9..10);

        // Unfold at the header restores the body and keeps the caret there.
        app.execute_command("editor.unfold", &ctx);
        assert!(!app.document.folding.is_collapsed_start(0));
        app.ensure_inline_diff_layout();
        assert_eq!(app.editor_row_count(), 10);
        assert_eq!(app.document.cursor, Point::new(0, 6));

        // Gutter toggling collapses and expands the secondary function.
        app.toggle_fold_at_line(7);
        assert!(app.document.folding.is_collapsed_start(7));
        assert!(app.status.contains("已折叠 2 行"));
        app.ensure_inline_diff_layout();
        assert_eq!(app.editor_row_count(), 8);
        app.toggle_fold_at_line(7);
        assert!(!app.document.folding.is_collapsed_start(7));
        assert!(app.status.contains("已展开"));

        // Fold All collapses both top-level blocks and maps multi-cursors to
        // their visible fold headers; Unfold All restores the full row count.
        app.document.cursor = Point::new(3, 7);
        app.document.anchor = app.document.cursor;
        app.document.extra_selections = vec![(
            app.document.buffer.line_to_char(8) + 3,
            app.document.buffer.line_to_char(8) + 3,
        )];
        app.execute_command("editor.foldAll", &ctx);
        app.ensure_inline_diff_layout();
        assert_eq!(app.document.folding.collapsed_ranges().len(), 2);
        assert_eq!(app.editor_row_count(), 3);
        assert_eq!(app.document.cursor, Point::new(0, 7));
        assert_eq!(
            app.document.extra_selections,
            vec![(
                app.document.buffer.line_to_char(7) + 3,
                app.document.buffer.line_to_char(7) + 3
            )]
        );
        app.execute_command("editor.unfoldAll", &ctx);
        app.ensure_inline_diff_layout();
        assert_eq!(app.editor_row_count(), 10);
        assert!(app.document.folding.collapsed_ranges().is_empty());

        // Disabling folding removes candidates and rejects fold commands.
        app.settings.extra = serde_json::json!({"editor.folding": false});
        app.rebuild_folding_now();
        assert!(app.document.folding.ranges().is_empty());
        app.execute_command("editor.fold", &ctx);
        assert!(app.status.contains("禁用"));
        app.ensure_inline_diff_layout();
        assert_eq!(app.editor_row_count(), 10);

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn fold_display_layout_hides_virtual_diff_rows_with_folded_lines() {
        let removed = |text: &str| rc_git::DiffLine {
            kind: rc_git::DiffLineKind::Removed,
            text: text.into(),
        };
        let hunks = vec![
            rc_git::DiffHunk {
                old_start: 2,
                old_lines: 1,
                new_start: 2,
                new_lines: 1,
                lines: vec![removed("old-1")],
            },
            rc_git::DiffHunk {
                old_start: 5,
                old_lines: 1,
                new_start: 5,
                new_lines: 1,
                lines: vec![removed("old-4")],
            },
        ];
        let inline = InlineDiffLayout::build(3, 9, &hunks);
        assert_eq!(inline.total_rows, 11);
        let folded = FoldDisplayLayout::build(&inline, &[FoldRange { start: 0, end: 4 }], 9);
        assert_eq!(folded.total_rows, 5);
        assert_eq!(folded.map_row(0), 0);
        // Underlying row 1 is a virtual deletion anchored to line 1; rows for
        // lines 1..=4 (plus the deletion anchored at 4) are all skipped.
        assert_eq!(folded.map_row(1), 7);
        assert_eq!(inline.buffer_line_for_row(folded.map_row(1)), 5);
        assert_eq!(folded.map_row(4), 10);
        assert_eq!(inline.buffer_line_for_row(folded.map_row(4)), 8);
    }

    #[test]
    fn folding_chord_toggle_placeholder_and_gutter_click_render_headlessly() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-folding-ui-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("fold-ui.rs");
        std::fs::write(&path, "fn main() {\n    hidden_body_marker();\n}\n").unwrap();
        let mut app = EditorApp::new(path);
        app.keymap = Keymap::default_keymap();
        app.settings.editor.minimap_enabled = Some(false);
        app.settings.extra = serde_json::json!({"editor.minimap.enabled": false});
        app.document.cursor = Point::new(1, 4);
        app.document.anchor = app.document.cursor;

        let ctx = egui::Context::default();
        let frame = |events| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 800.0),
            )),
            events,
            ..Default::default()
        };
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut warmup = ctx.run_ui(frame(Vec::new()), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        warmup.textures_delta.clear();
        let mut settled = ctx.run_ui(frame(Vec::new()), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        settled.textures_delta.clear();

        // Ctrl+K Ctrl+L toggles the fold containing the cursor.
        for key in [egui::Key::K, egui::Key::L] {
            ctx.memory_mut(|memory| memory.request_focus(editor_id()));
            let ctrl = egui::Modifiers {
                ctrl: true,
                ..Default::default()
            };
            let mut output = ctx.run_ui(
                frame(vec![egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: ctrl,
                }]),
                |ui| shell::render_workbench(&mut app, ui),
            );
            output.textures_delta.clear();
        }
        assert!(app.document.folding.is_collapsed_start(0));
        assert_eq!(app.document.cursor, Point::new(0, 4));
        let mut output = ctx.run_ui(frame(Vec::new()), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        output.textures_delta.clear();
        let shapes = format!("{:?}", output.shapes);
        assert!(shapes.contains("..."), "fold placeholder missing: {shapes}");
        assert!(
            !shapes.contains("hidden_body_marker"),
            "hidden body must not render while folded"
        );

        // Clicking the fold gutter chevron unfolds without moving through text.
        let rect = app.last_cursor_rect.expect("fold header rect");
        let click_pos = egui::pos2(rect.left() + app.gutter_width() - 8.0, rect.center().y);
        let press = frame(vec![
            egui::Event::PointerMoved(click_pos),
            egui::Event::PointerButton {
                pos: click_pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
        ]);
        let mut output = ctx.run_ui(press, |ui| {
            shell::render_workbench(&mut app, ui);
        });
        output.textures_delta.clear();
        let release = frame(vec![egui::Event::PointerButton {
            pos: click_pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        }]);
        let mut output = ctx.run_ui(release, |ui| {
            shell::render_workbench(&mut app, ui);
        });
        output.textures_delta.clear();
        assert!(!app.document.folding.is_collapsed_start(0));
        let mut output = ctx.run_ui(frame(Vec::new()), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        output.textures_delta.clear();
        let shapes = format!("{:?}", output.shapes);
        assert!(shapes.contains("hidden_body_marker"));

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn folding_refresh_debounces_and_reveals_hidden_navigation_targets() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-folding-refresh-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("refresh.rs");
        std::fs::write(&path, "root\n  child\n  more\n").unwrap();
        let mut app = EditorApp::new(path);
        let ctx = egui::Context::default();
        assert_eq!(app.document.folding.ranges().len(), 1);
        app.document.cursor = Point::new(0, 0);
        app.document.anchor = app.document.cursor;
        app.execute_command("editor.toggleFold", &ctx);
        assert!(app.document.folding.is_collapsed_start(0));
        app.ensure_inline_diff_layout();
        assert_eq!(app.editor_row_count(), 2);

        // Editing invalidates candidate ranges but keeps the fold structure
        // until the 200 ms debounce deadline is flushed.
        app.document.cursor = Point::new(2, 0);
        app.document.anchor = app.document.cursor;
        app.document.extra_selections.clear();
        app.insert_text("    deeper\n");
        assert!(app.document.folding.is_dirty());
        assert!(app.fold_refresh_due.is_some());
        app.flush_folding_refresh_if_due();
        assert!(app.document.folding.is_dirty());
        app.fold_refresh_due = Some(Instant::now() - Duration::from_millis(1));
        app.flush_folding_refresh_if_due();
        assert!(!app.document.folding.is_dirty());
        assert!(app.fold_refresh_due.is_none());

        // Navigation into a hidden line unfolds the covering block on ensure.
        assert!(app.document.folding.is_collapsed_start(0));
        let hidden_line = 1;
        let point = Point::new(hidden_line, 0);
        app.document.cursor = point;
        app.document.anchor = point;
        app.ensure_inline_diff_layout();
        assert!(!app.document.folding.is_collapsed_start(0));
        assert!(app.editor_row_count() >= 4);

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    fn column_test_app(label: &str, text: &str) -> (EditorApp, PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("case.txt");
        std::fs::write(&path, text).unwrap();
        (EditorApp::new(path), root)
    }

    #[test]
    fn visible_column_conversion_matches_tabs_and_full_width_characters() {
        assert_eq!(visible_column_from_char_column("\tab", 1, 4), 4);
        assert_eq!(char_column_from_visible_column("x\tz", 4, 4), 2);
        assert_eq!(visible_column_from_char_column("a中b", 2, 4), 3);
        // VS Code rounds visible columns to the nearest character boundary and
        // prefers the earlier boundary on an exact tie.
        assert_eq!(char_column_from_visible_column("a中b", 2, 4), 1);
        assert_eq!(char_column_from_visible_column("a中b", 3, 4), 2);
        assert_eq!(visible_column_from_char_column("ab", 99, 4), 2);
    }

    #[test]
    fn column_selection_commands_build_rectangles_skip_short_lines_and_fallback() {
        let (mut app, root) = column_test_app("column-band", "abcdef\nabcd\nabcdef\n");
        app.document.cursor = Point::new(0, 1);
        app.document.anchor = app.document.cursor;
        app.run_column_selection_command(1, 0);
        assert_eq!(
            app.column_selection,
            Some(ColumnSelectionBand {
                anchor_line: 0,
                anchor_visible_column: 1,
                active_line: 1,
                active_visible_column: 1,
            })
        );
        app.run_column_selection_command(1, 0);
        assert_eq!(app.document.cursor, Point::new(2, 1));
        assert_eq!(app.document.extra_selections, vec![(1, 1), (8, 8)]);
        assert_eq!(app.all_selection_offsets(), vec![(1, 1), (8, 8), (13, 13)]);

        app.run_column_selection_command(0, 1);
        app.run_column_selection_command(0, 1);
        assert_eq!(
            app.column_selection,
            Some(ColumnSelectionBand {
                anchor_line: 0,
                anchor_visible_column: 1,
                active_line: 2,
                active_visible_column: 3,
            })
        );
        assert_eq!(app.document.anchor, Point::new(2, 1));
        assert_eq!(app.document.cursor, Point::new(2, 3));
        assert_eq!(app.document.extra_selections, vec![(1, 3), (8, 10)]);
        assert_eq!(app.all_selection_offsets(), vec![(1, 3), (8, 10), (13, 15)]);

        // Moving the active visible column left of the anchor reverses the
        // primary selection while every secondary range stays normalized.
        for _ in 0..3 {
            app.run_column_selection_command(0, -1);
        }
        assert_eq!(app.document.anchor, Point::new(2, 1));
        assert_eq!(app.document.cursor, Point::new(2, 0));
        assert_eq!(app.document.extra_selections, vec![(0, 1), (7, 8)]);
        assert_eq!(app.all_selection_offsets(), vec![(0, 1), (7, 8), (12, 13)]);
        assert_eq!(app.extra_caret_columns_for_line(0), vec![0]);
        drop(app);
        let _ = std::fs::remove_dir_all(root);

        // Lines that cannot reach the requested visible span are skipped when a
        // non-empty overlap exists elsewhere.
        let (mut app, root) = column_test_app("column-short", "0123456789\nx\ny\n0123456789\n");
        app.document.cursor = Point::new(0, 2);
        app.document.anchor = app.document.cursor;
        for _ in 0..3 {
            app.run_column_selection_command(1, 0);
        }
        assert_eq!(
            app.all_selection_offsets(),
            vec![(2, 2), (12, 12), (14, 14), (17, 17)]
        );
        app.run_column_selection_command(0, 1);
        assert_eq!(
            app.column_selection,
            Some(ColumnSelectionBand {
                anchor_line: 0,
                anchor_visible_column: 2,
                active_line: 3,
                active_visible_column: 3,
            })
        );
        assert_eq!(app.document.extra_selections, vec![(2, 3)]);
        assert_eq!(app.all_selection_offsets(), vec![(2, 3), (17, 18)]);
        assert_eq!(app.document.anchor, Point::new(3, 2));
        assert_eq!(app.document.cursor, Point::new(3, 3));
        drop(app);
        let _ = std::fs::remove_dir_all(root);

        // If no line intersects the band, VS Code falls back to one caret at
        // the end of every line in the requested line span.
        let (mut app, root) = column_test_app("column-fallback", "0123456789\nx\ny\n0123456789\n");
        app.column_selection = Some(ColumnSelectionBand {
            anchor_line: 1,
            anchor_visible_column: 5,
            active_line: 2,
            active_visible_column: 7,
        });
        app.apply_column_selection_band();
        assert_eq!(app.document.extra_selections, vec![(12, 12)]);
        assert_eq!(app.all_selection_offsets(), vec![(12, 12), (14, 14)]);
        assert_eq!(app.document.cursor, Point::new(2, 1));
        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn column_selection_uses_visible_tab_stops_and_wide_glyphs() {
        let (mut app, root) = column_test_app("column-tabs", "\tab\nx\tz\n");
        app.document.cursor = Point::new(0, 1);
        app.document.anchor = app.document.cursor;
        app.run_column_selection_command(1, 0);
        assert_eq!(
            app.column_selection,
            Some(ColumnSelectionBand {
                anchor_line: 0,
                anchor_visible_column: 4,
                active_line: 1,
                active_visible_column: 4,
            })
        );
        // The caret after the leading Tab on line 0 maps to the character
        // boundary after the Tab on line 1, not the raw character column 1.
        assert_eq!(app.document.cursor, Point::new(1, 2));
        assert_eq!(app.all_selection_offsets(), vec![(1, 1), (6, 6)]);
        app.run_column_selection_command(0, 1);
        assert_eq!(app.document.anchor, Point::new(1, 2));
        assert_eq!(app.document.cursor, Point::new(1, 3));
        assert_eq!(app.all_selection_offsets(), vec![(1, 2), (6, 7)]);
        drop(app);
        let _ = std::fs::remove_dir_all(root);

        let (mut app, root) = column_test_app("column-wide", "a中b\nx中y\n");
        app.document.cursor = Point::new(0, 1);
        app.document.anchor = app.document.cursor;
        app.run_column_selection_command(1, 0);
        assert_eq!(app.document.cursor, Point::new(1, 1));
        app.run_column_selection_command(0, 1);
        assert_eq!(app.document.cursor, Point::new(1, 1));
        assert_eq!(app.all_selection_offsets(), vec![(1, 1), (5, 5)]);
        app.run_column_selection_command(0, 1);
        assert_eq!(app.document.anchor, Point::new(1, 1));
        assert_eq!(app.document.cursor, Point::new(1, 2));
        assert_eq!(app.all_selection_offsets(), vec![(1, 2), (5, 6)]);
        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn column_selection_edits_are_atomic_undoable_and_clear_on_escape_or_navigation() {
        let source = "abcd\nabcd\nabcd\n";
        let ctx = egui::Context::default();
        let (mut app, root) = column_test_app("column-edit", source);
        let configure = |app: &mut EditorApp| {
            app.document.cursor = Point::new(0, 1);
            app.document.anchor = app.document.cursor;
            app.document.extra_selections.clear();
            app.column_selection = None;
            app.column_drag_origin = None;
            app.run_column_selection_command(1, 0);
            app.run_column_selection_command(1, 0);
            app.run_column_selection_command(0, 1);
            app.run_column_selection_command(0, 1);
        };

        configure(&mut app);
        app.insert_text("XY");
        assert_eq!(app.document.buffer.to_string(), "aXYd\naXYd\naXYd\n");
        assert_eq!(app.document.history.undo_len(), 1);
        assert!(app.column_selection.is_none());
        assert_eq!(app.document.extra_selections, vec![(3, 3), (8, 8)]);
        assert_eq!(app.document.cursor, Point::new(2, 3));
        app.execute_command("edit.undo", &ctx);
        assert_eq!(app.document.buffer.to_string(), source);

        configure(&mut app);
        app.backspace();
        assert_eq!(app.document.buffer.to_string(), "ad\nad\nad\n");
        assert_eq!(app.document.history.undo_len(), 1);
        app.execute_command("edit.undo", &ctx);
        assert_eq!(app.document.buffer.to_string(), source);

        configure(&mut app);
        app.delete_forward();
        assert_eq!(app.document.buffer.to_string(), "ad\nad\nad\n");
        assert_eq!(app.document.history.undo_len(), 1);
        app.execute_command("edit.undo", &ctx);
        assert_eq!(app.document.buffer.to_string(), source);

        configure(&mut app);
        let active_cursor = app.document.cursor;
        app.escape_editor();
        assert!(app.column_selection.is_none());
        assert!(app.column_drag_origin.is_none());
        assert!(app.document.extra_selections.is_empty());
        assert_eq!(app.document.cursor, active_cursor);

        configure(&mut app);
        app.move_cursor(1, 0, false);
        assert!(app.column_selection.is_none());
        assert!(app.column_drag_origin.is_none());

        configure(&mut app);
        app.move_by_word(false, false);
        assert!(app.column_selection.is_none());
        assert!(app.column_drag_origin.is_none());

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn column_selection_shortcuts_dispatch_through_headless_workbench() {
        let (mut app, root) = column_test_app("column-keys", "abcdef\nabcdef\nabcdef\n");
        app.keymap = Keymap::default_keymap();
        app.document.cursor = Point::new(0, 1);
        app.document.anchor = app.document.cursor;
        let ctx = egui::Context::default();
        let frame = |events| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 800.0),
            )),
            events,
            ..Default::default()
        };
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut output = ctx.run_ui(frame(Vec::new()), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        output.textures_delta.clear();
        let mut output = ctx.run_ui(frame(Vec::new()), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        output.textures_delta.clear();

        let press = |app: &mut EditorApp, key: egui::Key, modifiers: egui::Modifiers| {
            ctx.memory_mut(|memory| memory.request_focus(editor_id()));
            let mut output = ctx.run_ui(
                frame(vec![egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers,
                }]),
                |ui| shell::render_workbench(app, ui),
            );
            output.textures_delta.clear();
        };
        let shortcut = egui::Modifiers {
            ctrl: true,
            shift: true,
            alt: true,
            ..Default::default()
        };
        press(&mut app, egui::Key::ArrowDown, shortcut);
        press(&mut app, egui::Key::ArrowDown, shortcut);
        press(&mut app, egui::Key::ArrowRight, shortcut);
        press(&mut app, egui::Key::ArrowRight, shortcut);
        assert_eq!(
            app.column_selection,
            Some(ColumnSelectionBand {
                anchor_line: 0,
                anchor_visible_column: 1,
                active_line: 2,
                active_visible_column: 3,
            })
        );
        assert_eq!(app.document.anchor, Point::new(2, 1));
        assert_eq!(app.document.cursor, Point::new(2, 3));
        assert_eq!(app.document.extra_selections, vec![(1, 3), (8, 10)]);

        press(&mut app, egui::Key::Escape, egui::Modifiers::NONE);
        assert!(app.column_selection.is_none());
        assert!(app.document.extra_selections.is_empty());
        assert_eq!(app.document.cursor, Point::new(2, 3));
        drop(app);
        let _ = std::fs::remove_dir_all(root);

        let (mut app, root) = column_test_app(
            "column-pages",
            &(0..40).map(|i| format!("line{i:02}\n")).collect::<String>(),
        );
        app.document.cursor = Point::new(25, 4);
        app.document.anchor = app.document.cursor;
        let ctx = egui::Context::default();
        app.execute_command("cursorColumnSelectPageUp", &ctx);
        assert_eq!(app.column_selection.unwrap().active_line, 5);
        app.execute_command("cursorColumnSelectPageDown", &ctx);
        assert_eq!(app.column_selection.unwrap().active_line, 25);
        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn alt_drag_builds_column_selection_across_rows_without_breaking_alt_click() {
        let (mut app, root) = column_test_app("column-drag", "abcdef\nabcdef\nabcdef\n");
        app.keymap = Keymap::default_keymap();
        app.document.cursor = Point::new(0, 0);
        app.document.anchor = app.document.cursor;
        let ctx = egui::Context::default();
        let frame = |events| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 800.0),
            )),
            events,
            ..Default::default()
        };
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut output = ctx.run_ui(frame(Vec::new()), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        output.textures_delta.clear();
        let mut output = ctx.run_ui(frame(Vec::new()), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        output.textures_delta.clear();

        let first_row = app.last_cursor_rect.expect("first editor row rect");
        let text_left = first_row.left() + app.text_x_offset();
        let start_pos = egui::pos2(text_left + 1.0, first_row.center().y);
        let end_pos = egui::pos2(
            text_left + 500.0,
            first_row.center().y + 2.0 * app.line_height(),
        );
        let alt = egui::Modifiers {
            alt: true,
            ..Default::default()
        };
        let mut output = ctx.run_ui(
            frame(vec![
                egui::Event::ModifiersChanged(alt),
                egui::Event::PointerMoved(start_pos),
                egui::Event::PointerButton {
                    pos: start_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: alt,
                },
            ]),
            |ui| shell::render_workbench(&mut app, ui),
        );
        output.textures_delta.clear();
        assert_eq!(app.column_drag_origin, Some((0, 0)));
        assert!(app.column_selection.is_none());

        let mut output = ctx.run_ui(
            frame(vec![
                egui::Event::ModifiersChanged(alt),
                egui::Event::PointerMoved(end_pos),
            ]),
            |ui| shell::render_workbench(&mut app, ui),
        );
        output.textures_delta.clear();
        assert_eq!(
            app.column_selection,
            Some(ColumnSelectionBand {
                anchor_line: 0,
                anchor_visible_column: 0,
                active_line: 2,
                active_visible_column: 6,
            })
        );
        assert_eq!(app.document.anchor, Point::new(2, 0));
        assert_eq!(app.document.cursor, Point::new(2, 6));
        assert_eq!(app.document.extra_selections, vec![(0, 6), (7, 13)]);
        assert_eq!(app.all_selection_offsets(), vec![(0, 6), (7, 13), (14, 20)]);
        assert_eq!(app.extra_caret_columns_for_line(0), vec![6]);
        assert_eq!(app.extra_caret_columns_for_line(1), vec![6]);

        let mut output = ctx.run_ui(
            frame(vec![
                egui::Event::ModifiersChanged(alt),
                egui::Event::PointerButton {
                    pos: end_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: alt,
                },
            ]),
            |ui| shell::render_workbench(&mut app, ui),
        );
        output.textures_delta.clear();
        assert!(app.column_drag_origin.is_none());
        assert!(app.column_selection.is_some());

        // A plain click collapses the band and restores ordinary caret behavior.
        app.escape_editor();
        let mut output = ctx.run_ui(frame(Vec::new()), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        output.textures_delta.clear();
        let row = app.last_cursor_rect.expect("active editor row rect");
        let click_pos = egui::pos2(row.left() + app.text_x_offset() + 12.0, row.center().y);
        let mut output = ctx.run_ui(
            frame(vec![
                egui::Event::PointerMoved(click_pos),
                egui::Event::PointerButton {
                    pos: click_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ]),
            |ui| shell::render_workbench(&mut app, ui),
        );
        output.textures_delta.clear();
        let mut output = ctx.run_ui(
            frame(vec![egui::Event::PointerButton {
                pos: click_pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }]),
            |ui| shell::render_workbench(&mut app, ui),
        );
        output.textures_delta.clear();
        assert!(app.column_selection.is_none());
        assert!(app.document.extra_selections.is_empty());

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn column_pointer_mapping_uses_folding_quick_diff_and_scroll_offsets() {
        let (mut app, root) =
            column_test_app("column-fold-map", "root\n  hidden_one\n  hidden_two\nafter");
        let ctx = egui::Context::default();
        app.document.cursor = Point::new(0, 0);
        app.document.anchor = app.document.cursor;
        app.execute_command("editor.toggleFold", &ctx);
        app.ensure_inline_diff_layout();
        assert_eq!(app.editor_row_count(), 2);
        assert_eq!(app.buffer_line_for_display_row(0), 0);
        assert_eq!(app.buffer_line_for_display_row(1), 3);

        let frame = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 400.0),
            )),
            ..Default::default()
        };
        let content_rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 400.0));
        let mut folded_hit = None;
        let mut output = ctx.run_ui(frame.clone(), |ui| {
            folded_hit = app.column_pointer_hit(
                ui,
                content_rect,
                egui::pos2(100.0, app.line_height() * 1.5),
            );
        });
        output.textures_delta.clear();
        assert_eq!(folded_hit.unwrap().0, 3);

        // Virtual removed rows resolve to their anchor buffer line, while the
        // following real row still maps to the next buffer line.
        app.fold_display_layout = None;
        app.fold_display_key = None;
        app.inline_diff_layout = Some(InlineDiffLayout {
            revision: 0,
            line_count: 3,
            total_rows: 4,
            virtual_rows: vec![VirtualRemovedRow {
                row_index: 1,
                hunk_index: 0,
                old_line: 2,
                anchor_line: 1,
                text: "removed".into(),
            }],
            modified_ranges: BTreeMap::new(),
            added_lines: BTreeSet::new(),
        });
        assert_eq!(app.buffer_line_for_display_row(0), 0);
        assert_eq!(app.buffer_line_for_display_row(1), 1);
        assert_eq!(app.buffer_line_for_display_row(2), 1);
        assert_eq!(app.buffer_line_for_display_row(3), 2);

        app.editor_scroll_offset = app.line_height();
        let mut scrolled_hit = None;
        let mut output = ctx.run_ui(frame, |ui| {
            scrolled_hit = app.column_pointer_hit(
                ui,
                content_rect,
                egui::pos2(100.0, app.line_height() * 0.5),
            );
        });
        output.textures_delta.clear();
        assert_eq!(scrolled_hit.unwrap().0, 1);

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn rust_tree_sitter_folding_provider_covers_items_arrays_and_updates_incrementally() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-syntax-folding-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("syntax.rs");
        let source = "fn outer() {\n    let values = [\n        1,\n        2,\n    ];\n    if true {\n        work();\n    }\n}\n\nstruct Demo {\n    first: i32,\n    second: i32,\n}\n";
        std::fs::write(&path, source).unwrap();
        let mut app = EditorApp::new(path);
        assert!(
            !app.lsp.ready,
            "local tree-sitter provider must work without LSP"
        );
        assert_eq!(
            app.document.folding.ranges(),
            &[
                FoldRange { start: 0, end: 8 },
                FoldRange { start: 1, end: 4 },
                FoldRange { start: 5, end: 7 },
                FoldRange { start: 10, end: 13 },
            ]
        );
        let full_rows = app.editor_row_count();
        app.toggle_fold_at_line(0);
        app.ensure_inline_diff_layout();
        assert!(app.document.folding.is_collapsed_start(0));
        assert_eq!(app.editor_row_count(), full_rows - 8);
        assert_eq!(app.visible_buffer_lines_for_rows(1..2), 9..10);
        app.toggle_fold_at_line(0);

        // The persistent tree-sitter engine is updated by the single edit and
        // the debounced folding refresh sees the shifted item/array ranges.
        app.document.cursor = Point::new(3, 10);
        app.document.anchor = app.document.cursor;
        app.insert_text("\n        3,");
        assert!(app.document.folding.is_dirty());
        app.fold_refresh_due = Some(Instant::now() - Duration::from_millis(1));
        app.flush_folding_refresh_if_due();
        assert!(!app.document.folding.is_dirty());
        assert_eq!(
            app.document.folding.range_starting_at(0),
            Some(FoldRange { start: 0, end: 9 })
        );
        assert_eq!(
            app.document.folding.range_starting_at(1),
            Some(FoldRange { start: 1, end: 5 })
        );
        assert_eq!(
            app.document.folding.range_starting_at(11),
            Some(FoldRange { start: 11, end: 14 })
        );
        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn lsp_folding_ranges_merge_with_regions_and_rebuild_on_manager_generation() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-lsp-folding-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("script.py");
        std::fs::write(
            &path,
            "# region sample\nalpha = 1\nbeta = 2\n# endregion\n\ndef run():\n    return 1\n",
        )
        .unwrap();
        let mut app = EditorApp::new(path);
        let document_path = app.document.path.clone();
        assert_eq!(
            app.document.folding.ranges(),
            &[
                FoldRange { start: 0, end: 3 },
                FoldRange { start: 5, end: 6 },
            ]
        );
        let provider_ranges = vec![crate::lsp_client::LspFoldingRange {
            start_line: 1,
            end_line: 2,
            kind: Some("region".into()),
            collapsed_text: None,
        }];
        app.lsp
            .set_folding_ranges_for_test(&document_path, provider_ranges.clone());
        let generation = app.lsp.folding_ranges_generation();
        assert_ne!(generation, app.lsp_folding_generation);
        app.poll_lsp();
        assert_eq!(app.lsp_folding_generation, generation);
        assert_eq!(
            app.document.folding.range_starting_at(1),
            Some(FoldRange { start: 1, end: 2 })
        );
        assert_eq!(
            app.document.folding.range_starting_at(0),
            Some(FoldRange { start: 0, end: 3 })
        );

        app.settings.extra = serde_json::json!({"editor.folding": false});
        app.rebuild_folding_now();
        assert!(app.document.folding.ranges().is_empty());
        app.settings.extra = serde_json::json!({"editor.folding": true});
        app.rebuild_folding_now();
        assert_eq!(
            app.document.folding.range_starting_at(1),
            Some(FoldRange { start: 1, end: 2 })
        );
        assert_eq!(
            app.document.folding.range_starting_at(0),
            Some(FoldRange { start: 0, end: 3 })
        );

        // An empty provider response still advances the generation and falls
        // back to region/indentation ranges without retaining stale LSP folds.
        app.lsp
            .set_folding_ranges_for_test(&document_path, Vec::new());
        app.poll_lsp();
        assert!(app.document.folding.range_starting_at(1).is_none());
        assert_eq!(
            app.document.folding.range_starting_at(0),
            Some(FoldRange { start: 0, end: 3 })
        );
        assert_eq!(
            app.document.folding.range_starting_at(5),
            Some(FoldRange { start: 5, end: 6 })
        );
        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    fn clipboard_copy_command(ctx: &egui::Context, app: &mut EditorApp, cut: bool) -> String {
        let frame = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 800.0),
            )),
            ..Default::default()
        };
        let mut copied = String::new();
        let mut output = ctx.run_ui(frame, |ui| {
            app.copy_selection(ui.ctx(), cut);
            copied = ui.ctx().output(|output| {
                output
                    .commands
                    .iter()
                    .rev()
                    .find_map(|command| match command {
                        egui::OutputCommand::CopyText(text) => Some(text.clone()),
                        _ => None,
                    })
                    .unwrap_or_default()
            });
        });
        output.textures_delta.clear();
        copied
    }

    #[test]
    fn editor_clipboard_copies_selections_whole_lines_and_rectangular_blocks() {
        let source = "one two\nthree four\nfive six\n";
        let (mut app, root) = column_test_app("clipboard-copy", source);
        let ctx = egui::Context::default();

        app.document.anchor = Point::new(0, 4);
        app.document.cursor = Point::new(0, 7);
        app.document.view.set_cursor(app.document.cursor);
        assert_eq!(clipboard_copy_command(&ctx, &mut app, false), "two");
        let metadata = app.clipboard_metadata.as_ref().unwrap();
        assert_eq!(metadata.text, "two");
        assert!(!metadata.is_block);
        assert!(metadata.multicursor_text.is_none());

        app.document.anchor = Point::new(1, 2);
        app.document.cursor = Point::new(1, 2);
        app.document.extra_selections.clear();
        assert_eq!(
            clipboard_copy_command(&ctx, &mut app, false),
            "three four\n"
        );
        assert_eq!(app.status, "已复制当前行");

        app.document.anchor = Point::new(0, 0);
        app.document.cursor = Point::new(0, 0);
        app.document.extra_selections.clear();
        app.column_selection = None;
        app.run_column_selection_command(1, 0);
        app.run_column_selection_command(0, 1);
        app.run_column_selection_command(0, 1);
        app.run_column_selection_command(0, 1);
        let copied = clipboard_copy_command(&ctx, &mut app, false);
        assert_eq!(copied, "one\nthr");
        let metadata = app.clipboard_metadata.as_ref().unwrap();
        assert!(metadata.is_block);
        assert_eq!(
            metadata.multicursor_text.as_deref(),
            Some(&["one".to_string(), "thr".to_string()][..])
        );

        // Column cut copies the same block and deletes every column selection
        // in one undoable transaction.
        let cut = clipboard_copy_command(&ctx, &mut app, true);
        assert_eq!(cut, "one\nthr");
        assert_eq!(app.document.buffer.to_string(), " two\nee four\nfive six\n");
        assert_eq!(app.document.history.undo_len(), 1);
        app.execute_command("edit.undo", &ctx);
        assert_eq!(app.document.buffer.to_string(), source);
        app.execute_command("edit.redo", &ctx);
        assert_eq!(app.document.buffer.to_string(), " two\nee four\nfive six\n");
        app.execute_command("edit.undo", &ctx);
        assert_eq!(app.document.buffer.to_string(), source);

        // A zero-width column selection keeps whole-line copy semantics but
        // still records rectangular clipboard identity.
        app.document.cursor = Point::new(0, 1);
        app.document.anchor = app.document.cursor;
        app.document.extra_selections.clear();
        app.column_selection = None;
        app.run_column_selection_command(1, 0);
        let whole_lines = clipboard_copy_command(&ctx, &mut app, false);
        assert_eq!(whole_lines, "one two\nthree four\n");
        let metadata = app.clipboard_metadata.as_ref().unwrap();
        assert!(metadata.is_block);
        assert_eq!(
            metadata.multicursor_text.as_deref(),
            Some(&["one two\n".to_string(), "three four\n".to_string()][..])
        );
        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn editor_clipboard_pastes_matrix_blocks_and_distributed_cursor_lines() {
        let (mut app, root) = column_test_app("clipboard-paste-block", "abcdef\nabcdef\nabcdef\n");
        let ctx = egui::Context::default();
        app.document.cursor = Point::new(0, 1);
        app.document.anchor = app.document.cursor;
        app.run_column_selection_command(1, 0);
        app.run_column_selection_command(1, 0);
        app.run_column_selection_command(0, 1);
        app.run_column_selection_command(0, 1);
        app.paste_text("11\n22\n33");
        assert_eq!(app.document.buffer.to_string(), "a11def\na22def\na33def\n");
        assert_eq!(app.document.history.undo_len(), 1);
        assert!(app.column_selection.is_none());
        assert!(app.document.extra_selections.is_empty());
        assert_eq!(app.document.cursor, Point::new(2, 3));
        app.execute_command("edit.undo", &ctx);
        assert_eq!(app.document.buffer.to_string(), "abcdef\nabcdef\nabcdef\n");

        // Copy a block, leave column mode, and paste the same clipboard shape at
        // a single caret: rows are inserted at the captured visible column.
        app.document.cursor = Point::new(0, 1);
        app.document.anchor = app.document.cursor;
        app.run_column_selection_command(1, 0);
        app.run_column_selection_command(1, 0);
        app.run_column_selection_command(0, 1);
        app.run_column_selection_command(0, 1);
        let block = clipboard_copy_command(&ctx, &mut app, false);
        assert_eq!(block, "bc\nbc\nbc");
        app.escape_editor();
        app.document.cursor = Point::new(0, 0);
        app.document.anchor = app.document.cursor;
        app.document.extra_selections.clear();
        app.paste_text(&block);
        assert_eq!(
            app.document.buffer.to_string(),
            "bcabcdef\nbcabcdef\nbcabcdef\n"
        );
        assert_eq!(app.document.cursor, Point::new(2, 2));
        drop(app);
        let _ = std::fs::remove_dir_all(root);

        let (mut app, root) = column_test_app("clipboard-paste-spread", "a\nb\nc\n");
        app.document.cursor = Point::new(0, 0);
        app.document.anchor = app.document.cursor;
        app.document.extra_selections = vec![
            (
                app.document.buffer.line_to_char(1),
                app.document.buffer.line_to_char(1),
            ),
            (
                app.document.buffer.line_to_char(2),
                app.document.buffer.line_to_char(2),
            ),
        ];
        app.paste_text("X\nY\nZ");
        assert_eq!(app.document.buffer.to_string(), "Xa\nYb\nZc\n");
        assert_eq!(app.document.history.undo_len(), 1);
        assert_eq!(app.document.extra_selections.len(), 2);
        drop(app);
        let _ = std::fs::remove_dir_all(root);

        let (mut app, root) = column_test_app("clipboard-paste-crlf", "a\r\nb\r\n");
        app.document.cursor = Point::new(0, 1);
        app.document.anchor = app.document.cursor;
        app.paste_text("X\r\nY");
        assert_eq!(app.document.buffer.to_string(), "aX\r\nY\r\nb\r\n");
        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn editor_clipboard_events_dispatch_through_headless_workbench() {
        let (mut app, root) = column_test_app("clipboard-events", "alpha\nbeta\n");
        app.keymap = Keymap::default_keymap();
        app.document.anchor = Point::new(0, 0);
        app.document.cursor = Point::new(0, 3);
        app.document.view.set_cursor(app.document.cursor);
        let ctx = egui::Context::default();
        let frame = |events| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 800.0),
            )),
            events,
            ..Default::default()
        };
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut output = ctx.run_ui(frame(Vec::new()), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        output.textures_delta.clear();

        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut output = ctx.run_ui(frame(vec![egui::Event::Copy]), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        output.textures_delta.clear();
        assert!(output.platform_output.commands.iter().any(|command| {
            matches!(command, egui::OutputCommand::CopyText(text) if text == "alp")
        }));

        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut output = ctx.run_ui(frame(vec![egui::Event::Paste("ZZ".into())]), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        output.textures_delta.clear();
        assert_eq!(app.document.buffer.to_string(), "ZZha\nbeta\n");

        app.document.anchor = Point::new(0, 0);
        app.document.cursor = Point::new(0, 2);
        app.document.view.set_cursor(app.document.cursor);
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut output = ctx.run_ui(frame(vec![egui::Event::Cut]), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        output.textures_delta.clear();
        assert!(output.platform_output.commands.iter().any(|command| {
            matches!(command, egui::OutputCommand::CopyText(text) if text == "ZZ")
        }));
        assert_eq!(app.document.buffer.to_string(), "ha\nbeta\n");
        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn ordinary_mouse_drag_and_shift_click_select_text_across_rows() {
        let (mut app, root) = column_test_app("pointer-text-selection", "abcdef\nghijkl\nmnopqr\n");
        app.keymap = Keymap::default_keymap();
        app.document.cursor = Point::new(0, 0);
        app.document.anchor = app.document.cursor;
        let ctx = egui::Context::default();
        let frame = |events| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 800.0),
            )),
            events,
            ..Default::default()
        };
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut output = ctx.run_ui(frame(Vec::new()), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        output.textures_delta.clear();
        let mut output = ctx.run_ui(frame(Vec::new()), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        output.textures_delta.clear();
        let content = app.last_editor_content_rect.expect("editor content rect");
        let line_height = app.line_height();
        let text_left = content.left() + app.text_x_offset();
        let start = egui::pos2(text_left + 1.0, content.top() + line_height * 0.5);
        let end = egui::pos2(text_left + 500.0, content.top() + line_height * 1.5);
        let mut output = ctx.run_ui(
            frame(vec![
                egui::Event::PointerMoved(start),
                egui::Event::PointerButton {
                    pos: start,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ]),
            |ui| shell::render_workbench(&mut app, ui),
        );
        output.textures_delta.clear();
        let mut output = ctx.run_ui(frame(vec![egui::Event::PointerMoved(end)]), |ui| {
            shell::render_workbench(&mut app, ui)
        });
        output.textures_delta.clear();
        let mut output = ctx.run_ui(
            frame(vec![egui::Event::PointerButton {
                pos: end,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }]),
            |ui| shell::render_workbench(&mut app, ui),
        );
        output.textures_delta.clear();
        assert!(app.column_selection.is_none());
        assert_eq!(app.document.anchor, Point::new(0, 0));
        assert_eq!(app.document.cursor, Point::new(1, 6));
        assert!(app.selection_offsets().is_some());
        assert!(app.status.contains("已选择至"));

        // Let egui finish the previous drag gesture before starting a fresh
        // Shift+click, matching real frame-separated pointer input.
        let mut output = ctx.run_ui(frame(Vec::new()), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        output.textures_delta.clear();

        // Shift+click extends from the existing anchor and moves the caret to
        // the clicked column on the third line.
        let shift = egui::Modifiers {
            shift: true,
            ..Default::default()
        };
        let click = egui::pos2(text_left + 1.0, content.top() + line_height * 2.5);
        let mut output = ctx.run_ui(frame(vec![egui::Event::PointerMoved(click)]), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        output.textures_delta.clear();
        let mut output = ctx.run_ui(
            frame(vec![
                egui::Event::ModifiersChanged(shift),
                egui::Event::PointerButton {
                    pos: click,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: shift,
                },
            ]),
            |ui| shell::render_workbench(&mut app, ui),
        );
        output.textures_delta.clear();
        let mut output = ctx.run_ui(
            frame(vec![
                egui::Event::ModifiersChanged(shift),
                egui::Event::PointerButton {
                    pos: click,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: shift,
                },
            ]),
            |ui| shell::render_workbench(&mut app, ui),
        );
        output.textures_delta.clear();
        assert_eq!(app.document.anchor, Point::new(0, 0));
        assert_eq!(app.document.cursor, Point::new(2, 0));
        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn column_selection_setting_enables_plain_drag_shift_arrows_and_toggle_command() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-column-mode-setting-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("mode.txt");
        let settings_path = root.join("settings.json");
        std::fs::write(&path, "abcdef\nabcdef\nabcdef\n").unwrap();
        std::fs::write(&settings_path, "{\n  \"editor.columnSelection\": true\n}\n").unwrap();
        let mut app =
            EditorApp::new_with_config_paths(path, vec![settings_path.clone()], Vec::new());
        assert!(app.column_selection_mode_enabled());
        app.keymap = Keymap::default_keymap();
        app.document.cursor = Point::new(0, 0);
        app.document.anchor = app.document.cursor;
        let ctx = egui::Context::default();
        let frame = |events| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 800.0),
            )),
            events,
            ..Default::default()
        };
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut output = ctx.run_ui(frame(Vec::new()), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        output.textures_delta.clear();
        let mut output = ctx.run_ui(frame(Vec::new()), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        let shapes = format!("{:?}", output.shapes);
        assert!(
            shapes.contains("列选择模式"),
            "status indicator missing: {shapes}"
        );
        output.textures_delta.clear();
        let content = app.last_editor_content_rect.expect("editor content rect");
        let line_height = app.line_height();
        let text_left = content.left() + app.text_x_offset();
        let start = egui::pos2(text_left + 1.0, content.top() + line_height * 0.5);
        let end = egui::pos2(text_left + 500.0, content.top() + line_height * 2.5);
        let mut output = ctx.run_ui(
            frame(vec![
                egui::Event::PointerMoved(start),
                egui::Event::PointerButton {
                    pos: start,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ]),
            |ui| shell::render_workbench(&mut app, ui),
        );
        output.textures_delta.clear();
        let mut output = ctx.run_ui(frame(vec![egui::Event::PointerMoved(end)]), |ui| {
            shell::render_workbench(&mut app, ui)
        });
        output.textures_delta.clear();
        let mut output = ctx.run_ui(
            frame(vec![egui::Event::PointerButton {
                pos: end,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }]),
            |ui| shell::render_workbench(&mut app, ui),
        );
        output.textures_delta.clear();
        assert_eq!(
            app.column_selection,
            Some(ColumnSelectionBand {
                anchor_line: 0,
                anchor_visible_column: 0,
                active_line: 2,
                active_visible_column: 6,
            })
        );
        assert_eq!(app.document.cursor, Point::new(2, 6));

        // Escape, then Shift+ArrowDown/Right use the registered column-select
        // commands while the setting is enabled.
        app.escape_editor();
        app.document.cursor = Point::new(0, 1);
        app.document.anchor = app.document.cursor;
        app.document.extra_selections.clear();
        let press_key = |app: &mut EditorApp, key: egui::Key, modifiers: egui::Modifiers| {
            ctx.memory_mut(|memory| memory.request_focus(editor_id()));
            let mut output = ctx.run_ui(
                frame(vec![egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers,
                }]),
                |ui| shell::render_workbench(app, ui),
            );
            output.textures_delta.clear();
        };
        let shift = egui::Modifiers {
            shift: true,
            ..Default::default()
        };
        press_key(&mut app, egui::Key::ArrowDown, shift);
        press_key(&mut app, egui::Key::ArrowDown, shift);
        press_key(&mut app, egui::Key::ArrowRight, shift);
        assert_eq!(
            app.column_selection,
            Some(ColumnSelectionBand {
                anchor_line: 0,
                anchor_visible_column: 1,
                active_line: 2,
                active_visible_column: 2,
            })
        );
        assert_eq!(app.document.cursor, Point::new(2, 2));

        app.execute_command("editor.action.toggleColumnSelection", &ctx);
        assert!(!app.column_selection_mode_enabled());
        let stored = std::fs::read_to_string(&settings_path).unwrap();
        assert!(stored.contains("\"editor.columnSelection\": false"));
        assert!(app.status.contains("已停用列选择模式"));
        app.execute_command("editor.action.toggleColumnSelection", &ctx);
        assert!(app.column_selection_mode_enabled());
        assert!(app.status.contains("已启用列选择模式"));
        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn mouse_drag_auto_scrolls_and_extends_normal_and_column_selections() {
        let source = (0..70).map(|_| "abcdef\n").collect::<String>();
        let (mut app, root) = column_test_app("pointer-drag-autoscroll", &source);
        app.keymap = Keymap::default_keymap();
        app.document.cursor = Point::new(0, 0);
        app.document.anchor = app.document.cursor;
        let ctx = egui::Context::default();
        let frame = |events| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 800.0),
            )),
            events,
            ..Default::default()
        };
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
        let mut output = ctx.run_ui(frame(Vec::new()), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        output.textures_delta.clear();
        let mut output = ctx.run_ui(frame(Vec::new()), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        output.textures_delta.clear();
        let content = app.last_editor_content_rect.expect("editor content rect");
        let line_height = app.line_height();
        let text_left = content.left() + app.text_x_offset();
        let start = egui::pos2(text_left + 1.0, content.top() + line_height * 0.5);
        let bottom_edge = egui::pos2(text_left + 500.0, content.bottom() - 2.0);
        let mut output = ctx.run_ui(
            frame(vec![
                egui::Event::PointerMoved(start),
                egui::Event::PointerButton {
                    pos: start,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ]),
            |ui| shell::render_workbench(&mut app, ui),
        );
        output.textures_delta.clear();
        let mut output = ctx.run_ui(frame(vec![egui::Event::PointerMoved(bottom_edge)]), |ui| {
            shell::render_workbench(&mut app, ui)
        });
        output.textures_delta.clear();
        for _ in 0..10 {
            let mut output = ctx.run_ui(frame(Vec::new()), |ui| {
                shell::render_workbench(&mut app, ui);
            });
            output.textures_delta.clear();
        }
        assert!(
            app.editor_scroll_offset > line_height * 2.0,
            "expected drag auto-scroll, offset={}",
            app.editor_scroll_offset
        );
        let mut output = ctx.run_ui(
            frame(vec![egui::Event::PointerButton {
                pos: bottom_edge,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }]),
            |ui| shell::render_workbench(&mut app, ui),
        );
        output.textures_delta.clear();
        assert!(app.column_selection.is_none());
        assert_eq!(app.document.anchor, Point::new(0, 0));
        assert!(
            app.document.cursor.line >= 5,
            "expected off-screen selection target, cursor={:?}",
            app.document.cursor
        );

        // The same auto-scroll path drives rectangular mouse selections when
        // editor.columnSelection is enabled.
        app.settings.extra = serde_json::json!({"editor.columnSelection": true});
        app.document.cursor = Point::new(0, 0);
        app.document.anchor = app.document.cursor;
        app.document.extra_selections.clear();
        app.column_selection = None;
        app.editor_scroll_offset = 0.0;
        app.pending_editor_scroll = Some(0.0);
        let mut output = ctx.run_ui(frame(Vec::new()), |ui| {
            shell::render_workbench(&mut app, ui);
        });
        output.textures_delta.clear();
        let content = app.last_editor_content_rect.expect("editor content rect");
        let start = egui::pos2(text_left + 1.0, content.top() + line_height * 0.5);
        let bottom_edge = egui::pos2(text_left + 500.0, content.bottom() - 2.0);
        let mut output = ctx.run_ui(
            frame(vec![
                egui::Event::PointerMoved(start),
                egui::Event::PointerButton {
                    pos: start,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ]),
            |ui| shell::render_workbench(&mut app, ui),
        );
        output.textures_delta.clear();
        let mut output = ctx.run_ui(frame(vec![egui::Event::PointerMoved(bottom_edge)]), |ui| {
            shell::render_workbench(&mut app, ui)
        });
        output.textures_delta.clear();
        for _ in 0..10 {
            let mut output = ctx.run_ui(frame(Vec::new()), |ui| {
                shell::render_workbench(&mut app, ui);
            });
            output.textures_delta.clear();
        }
        let mut output = ctx.run_ui(
            frame(vec![egui::Event::PointerButton {
                pos: bottom_edge,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }]),
            |ui| shell::render_workbench(&mut app, ui),
        );
        output.textures_delta.clear();
        let band = app.column_selection.expect("column drag selection");
        assert_eq!(band.anchor_line, 0);
        assert!(band.active_line >= 5, "band={band:?}");
        assert_eq!(app.document.cursor.line, band.active_line);
        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }
    #[test]
    fn explorer_multi_selection_keyboard_navigation_rename_and_delete() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-explorer-multi-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join("empty_dir")).unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        let a = root.join("a.txt");
        let b = root.join("b.txt");
        let c = root.join("c.txt");
        let dir = root.join("empty_dir");
        std::fs::write(&a, "alpha\n").unwrap();
        std::fs::write(&b, "bravo\n").unwrap();
        std::fs::write(&c, "charlie\n").unwrap();

        let mut app = EditorApp::new(a.clone());
        let ctx = egui::Context::default();
        shell::configure_style(&ctx);

        fn raw_input(events: Vec<egui::Event>) -> egui::RawInput {
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1440.0, 900.0),
                )),
                events,
                ..Default::default()
            }
        }
        fn render(
            ctx: &egui::Context,
            app: &mut EditorApp,
            events: Vec<egui::Event>,
            _modifiers: egui::Modifiers,
        ) {
            let mut output = ctx.run_ui(raw_input(events), |ui| {
                shell::render_workbench(app, ui);
            });
            output.textures_delta.clear();
        }
        fn click(
            ctx: &egui::Context,
            app: &mut EditorApp,
            pos: egui::Pos2,
            modifiers: egui::Modifiers,
        ) {
            render(
                ctx,
                app,
                vec![
                    egui::Event::ModifiersChanged(modifiers),
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers,
                    },
                ],
                modifiers,
            );
            render(
                ctx,
                app,
                vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers,
                }],
                modifiers,
            );
        }
        fn press_key(
            ctx: &egui::Context,
            app: &mut EditorApp,
            key: egui::Key,
            modifiers: egui::Modifiers,
        ) {
            render(
                ctx,
                app,
                vec![egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers,
                }],
                modifiers,
            );
        }
        fn row_rect(app: &EditorApp, path: &Path) -> egui::Rect {
            app.last_explorer_entry_rects
                .iter()
                .find(|(entry, _)| entry == path)
                .map(|(_, rect)| *rect)
                .unwrap_or_else(|| panic!("missing Explorer row for {}", path.display()))
        }

        render(&ctx, &mut app, Vec::new(), egui::Modifiers::NONE);
        render(&ctx, &mut app, Vec::new(), egui::Modifiers::NONE);
        assert!(
            app.last_explorer_entry_rects
                .iter()
                .any(|(path, _)| path == &dir),
            "entries={:?} rects={:?} root={}",
            app.explorer.entries(),
            app.last_explorer_entry_rects,
            app.workspace_root.display()
        );
        assert!(app
            .last_explorer_entry_rects
            .iter()
            .any(|(path, _)| path == &a));

        let ctrl = egui::Modifiers {
            ctrl: true,
            command: true,
            ..Default::default()
        };
        let shift = egui::Modifiers {
            shift: true,
            ..Default::default()
        };

        // Plain click previews a file and selects only that row.
        let b_click = row_rect(&app, &b).center();
        click(&ctx, &mut app, b_click, egui::Modifiers::NONE);
        assert_eq!(app.explorer_selection.paths(), vec![b.clone()]);
        assert_eq!(app.document.path, b);
        assert!(app.explorer_keyboard_active);

        // Ctrl+click toggles a second row without opening it or moving the anchor.
        let c_click = row_rect(&app, &c).center();
        click(&ctx, &mut app, c_click, ctrl);
        assert_eq!(
            app.explorer_selection
                .paths_in_order(&app.explorer_visible_paths()),
            vec![b.clone(), c.clone()]
        );
        assert_eq!(app.explorer_selection.active(), Some(c.as_path()));
        assert_eq!(app.explorer_selection.anchor(), Some(b.as_path()));
        assert_eq!(app.document.path, b, "Ctrl+click must not preview the file");

        // Shift+click calculates a range from the stationary plain-click anchor.
        let a_click = row_rect(&app, &a).center();
        click(&ctx, &mut app, a_click, shift);
        assert_eq!(
            app.explorer_selection
                .paths_in_order(&app.explorer_visible_paths()),
            vec![a.clone(), b.clone()]
        );
        assert_eq!(app.explorer_selection.active(), Some(a.as_path()));

        // Ctrl+A is owned by the Explorer while it has logical focus and must
        // not replace the editor's text selection.
        app.document.anchor = Point::new(0, 1);
        press_key(&ctx, &mut app, egui::Key::A, ctrl);
        assert_eq!(app.explorer_selection.len(), 4);
        assert_eq!(app.document.anchor, Point::new(0, 1));
        assert!(app.status.contains("已选择资源管理器中的 4 项"));

        // Global shortcuts still reach the normal workbench pipeline.
        press_key(&ctx, &mut app, egui::Key::P, ctrl);
        assert!(app.palette_open);
        press_key(&ctx, &mut app, egui::Key::Escape, egui::Modifiers::NONE);
        assert!(!app.palette_open);
        assert!(!app.explorer_keyboard_active);

        // Arrow navigation previews files, and F2 renames the single focused row.
        let a_click = row_rect(&app, &a).center();
        click(&ctx, &mut app, a_click, egui::Modifiers::NONE);
        press_key(&ctx, &mut app, egui::Key::ArrowDown, egui::Modifiers::NONE);
        assert_eq!(app.explorer_selection.paths(), vec![b.clone()]);
        assert_eq!(app.explorer_selection.active(), Some(b.as_path()));
        assert_eq!(app.document.path, b);
        press_key(&ctx, &mut app, egui::Key::F2, egui::Modifiers::NONE);
        let prompt = app.file_prompt.as_mut().expect("F2 rename prompt");
        assert!(matches!(prompt.kind, FilePromptKind::Rename(_)));
        prompt.input = "b_renamed.txt".into();
        app.submit_file_prompt(true);
        let b_renamed = root.join("b_renamed.txt");
        assert!(!b.exists());
        assert_eq!(std::fs::read_to_string(&b_renamed).unwrap(), "bravo\n");
        assert_eq!(app.explorer_selection.paths(), vec![b_renamed.clone()]);
        assert_eq!(app.document.path, b_renamed);
        assert_eq!(app.status, "已重命名");

        // Refresh the row rectangles after the rename, then select files/dirs
        // with Ctrl+click and delete the whole multi-selection with Delete.
        render(&ctx, &mut app, Vec::new(), egui::Modifiers::NONE);
        let c_rect = row_rect(&app, &c);
        let dir_rect = row_rect(&app, &dir);
        let a_rect = row_rect(&app, &a);
        click(&ctx, &mut app, c_rect.center(), egui::Modifiers::NONE);
        click(&ctx, &mut app, dir_rect.center(), ctrl);
        click(&ctx, &mut app, a_rect.center(), ctrl);
        assert_eq!(app.explorer_selection.len(), 3);
        press_key(&ctx, &mut app, egui::Key::Delete, egui::Modifiers::NONE);
        match app.file_prompt.as_ref().map(|prompt| &prompt.kind) {
            Some(FilePromptKind::Delete(paths)) => assert_eq!(paths.len(), 3),
            other => panic!("expected multi-delete prompt, got {other:?}"),
        }
        app.submit_file_prompt(true);
        assert!(!a.exists());
        assert!(!c.exists());
        assert!(!dir.exists());
        assert!(b_renamed.exists());
        assert!(app.explorer_selection.is_empty());
        assert_eq!(app.status, "已删除 3 项");

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }
    #[test]
    fn explorer_drag_move_batches_files_rewrites_tabs_and_rejects_conflicts() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-explorer-drag-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("dest")).unwrap();
        std::fs::create_dir_all(root.join("archive")).unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        let src = root.join("src");
        let dest = root.join("dest");
        let archive = root.join("archive");
        let a = src.join("a.txt");
        let b = src.join("b.txt");
        std::fs::write(&a, "alpha\n").unwrap();
        std::fs::write(&b, "bravo\n").unwrap();

        let mut app = EditorApp::new(a.clone());
        app.open_path(b.clone());
        app.open_path(a.clone());
        app.explorer.expand(&src);
        let ctx = egui::Context::default();
        shell::configure_style(&ctx);

        fn raw_input(events: Vec<egui::Event>) -> egui::RawInput {
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1440.0, 900.0),
                )),
                events,
                ..Default::default()
            }
        }
        fn render(ctx: &egui::Context, app: &mut EditorApp, events: Vec<egui::Event>) {
            let mut output = ctx.run_ui(raw_input(events), |ui| {
                shell::render_workbench(app, ui);
            });
            output.textures_delta.clear();
        }
        fn click(
            ctx: &egui::Context,
            app: &mut EditorApp,
            pos: egui::Pos2,
            modifiers: egui::Modifiers,
        ) {
            render(
                ctx,
                app,
                vec![
                    egui::Event::ModifiersChanged(modifiers),
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers,
                    },
                ],
            );
            render(
                ctx,
                app,
                vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers,
                }],
            );
        }
        fn row_rect(app: &EditorApp, path: &Path) -> egui::Rect {
            app.last_explorer_entry_rects
                .iter()
                .find(|(entry, _)| entry == path)
                .map(|(_, rect)| *rect)
                .unwrap_or_else(|| panic!("missing Explorer row for {}", path.display()))
        }

        render(&ctx, &mut app, Vec::new());
        render(&ctx, &mut app, Vec::new());
        let a_click = row_rect(&app, &a).center();
        click(&ctx, &mut app, a_click, egui::Modifiers::NONE);
        let ctrl = egui::Modifiers {
            ctrl: true,
            command: true,
            ..Default::default()
        };
        let b_click = row_rect(&app, &b).center();
        click(&ctx, &mut app, b_click, ctrl);
        assert_eq!(app.explorer_selection.len(), 2);
        assert_eq!(app.document.path, a);
        assert_eq!(app.tabs.paths(), vec![a.clone(), b.clone()]);

        // Press on one selected row, drag to the destination folder, then drop.
        let drag_from = row_rect(&app, &a).center();
        let drag_to = row_rect(&app, &dest).center();
        render(
            &ctx,
            &mut app,
            vec![
                egui::Event::ModifiersChanged(egui::Modifiers::NONE),
                egui::Event::PointerMoved(drag_from),
                egui::Event::PointerButton {
                    pos: drag_from,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        render(&ctx, &mut app, vec![egui::Event::PointerMoved(drag_to)]);
        assert_eq!(app.explorer_drag_paths, Some(vec![a.clone(), b.clone()]));
        assert_eq!(app.explorer_drop_target, Some(dest.clone()));
        render(
            &ctx,
            &mut app,
            vec![egui::Event::PointerButton {
                pos: drag_to,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );

        let moved_a = dest.join("a.txt");
        let moved_b = dest.join("b.txt");
        assert!(!a.exists());
        assert!(!b.exists());
        assert_eq!(std::fs::read_to_string(&moved_a).unwrap(), "alpha\n");
        assert_eq!(std::fs::read_to_string(&moved_b).unwrap(), "bravo\n");
        assert!(app.explorer_drag_paths.is_none());
        assert!(app.explorer_drop_target.is_none());
        assert_eq!(app.document.path, moved_a);
        assert_eq!(app.tabs.paths(), vec![moved_a.clone(), moved_b.clone()]);
        assert_eq!(
            app.explorer_selection
                .paths_in_order(&app.explorer_visible_paths()),
            vec![moved_a.clone(), moved_b.clone()]
        );
        assert!(app.workspace_files.contains(&moved_a));
        assert!(app.workspace_files.contains(&moved_b));
        assert_eq!(app.status, "已移动 2 项");

        // Moving the containing folder remaps open tabs for descendants as well.
        assert!(app.move_explorer_paths(std::slice::from_ref(&dest), &archive));
        let nested_a = archive.join("dest/a.txt");
        let nested_b = archive.join("dest/b.txt");
        assert_eq!(app.document.path, nested_a);
        assert_eq!(app.tabs.paths(), vec![nested_a.clone(), nested_b.clone()]);
        assert!(nested_a.exists());
        assert!(nested_b.exists());
        assert_eq!(app.status, "已移动 1 项");

        // A conflicting target rejects the whole batch and never overwrites.
        let z = src.join("z.txt");
        std::fs::write(&z, "source\n").unwrap();
        std::fs::write(archive.join("z.txt"), "existing\n").unwrap();
        assert!(!app.move_explorer_paths(std::slice::from_ref(&z), &archive));
        assert!(z.exists());
        assert_eq!(
            std::fs::read_to_string(archive.join("z.txt")).unwrap(),
            "existing\n"
        );
        assert!(app.status.contains("未覆盖任何现有文件"));

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }
    #[test]
    fn reveal_active_file_command_and_shortcut_expand_select_and_scroll_tree() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-reveal-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join("src/nested")).unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        let src = root.join("src");
        let a = src.join("nested/a.txt");
        std::fs::write(&a, "alpha\n").unwrap();
        let outside =
            std::env::temp_dir().join(format!("rc-gui-reveal-outside-{}.txt", std::process::id()));
        std::fs::write(&outside, "outside\n").unwrap();

        let mut app = EditorApp::new(a.clone());
        assert!(!app.explorer.entries().iter().any(|entry| entry.path == a));
        assert!(COMMANDS
            .iter()
            .any(|(id, _)| *id == "workbench.files.action.showActiveFileInExplorer"));

        let ctx = egui::Context::default();
        shell::configure_style(&ctx);
        let modifiers = egui::Modifiers {
            alt: true,
            shift: true,
            ..Default::default()
        };
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1440.0, 900.0),
            )),
            events: vec![egui::Event::Key {
                key: egui::Key::R,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers,
            }],
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| shell::render_workbench(&mut app, ui));
        output.textures_delta.clear();

        assert!(app.explorer_open);
        assert_eq!(app.sidebar_view, SidebarView::Explorer);
        assert_eq!(app.explorer_selection.active(), Some(a.as_path()));
        assert!(app.explorer_selection.contains(&a));
        assert!(app.explorer_keyboard_active);
        assert!(app.status.contains("已在资源管理器中显示"));
        assert!(app
            .last_explorer_entry_rects
            .iter()
            .any(|(path, _)| path == &a));
        assert!(app.pending_explorer_reveal.is_none());

        // Collapsing the ancestor hides the row; the command expands it again.
        app.explorer.toggle(&src);
        assert!(!app.explorer.entries().iter().any(|entry| entry.path == a));
        app.execute_command("workbench.files.action.showActiveFileInExplorer", &ctx);
        assert!(app.explorer.entries().iter().any(|entry| entry.path == a));
        assert_eq!(app.explorer_selection.active(), Some(a.as_path()));
        assert!(app.pending_explorer_reveal.is_some());

        // Files outside the workspace are rejected with an explicit status.
        app.open_path(outside.clone());
        app.explorer_open = false;
        app.execute_command("workbench.files.action.showActiveFileInExplorer", &ctx);
        assert!(!app.explorer_open);
        assert!(app.status.contains("不在当前工作区内"));

        drop(app);
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_file(outside);
    }
    #[test]
    fn external_change_compare_renders_both_versions_and_resolves_actions() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-external-compare-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("notes.txt");
        std::fs::write(&file, "base\n").unwrap();
        let file = std::fs::canonicalize(&file).unwrap();
        let mut app = EditorApp::new(file.clone());
        app.select_all();
        app.insert_text("editor-one\nshared\neditor-three\n");
        assert!(app.document.dirty);
        std::fs::write(&file, "disk-one\nshared\ndisk-three\n").unwrap();
        app.external_change_prompt = Some(ExternalChangePrompt {
            path: file.clone(),
            observed_stamp: file_stamp(&file),
        });

        let ctx = egui::Context::default();
        shell::configure_style(&ctx);
        let frame = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1440.0, 900.0),
            )),
            ..Default::default()
        };
        for _ in 0..2 {
            let mut warmup = ctx.run_ui(frame(), |ui| shell::render_workbench(&mut app, ui));
            warmup.textures_delta.clear();
        }
        let mut prompt_output = ctx.run_ui(frame(), |ui| shell::render_workbench(&mut app, ui));
        prompt_output.textures_delta.clear();
        let prompt_shapes = format!("{:?}", prompt_output.shapes);
        assert!(prompt_shapes.contains("比较差异"), "compare button missing");

        assert!(app.open_external_compare());
        assert!(app.external_change_prompt.is_none());
        let view = app
            .external_compare
            .as_ref()
            .expect("external compare view");
        assert_eq!(view.prompt.path, file);
        let kinds: Vec<_> = view.rows.iter().map(|row| row.kind).collect();
        assert_eq!(
            kinds,
            vec![
                ConflictDiffKind::Removed,
                ConflictDiffKind::Added,
                ConflictDiffKind::Equal,
                ConflictDiffKind::Removed,
                ConflictDiffKind::Added,
            ]
        );
        assert_eq!(view.rows[0].left.as_ref().unwrap().1, "editor-one");
        assert_eq!(view.rows[1].right.as_ref().unwrap().1, "disk-one");
        assert_eq!(view.rows[2].left.as_ref().unwrap().1, "shared");
        assert_eq!(view.rows[3].left.as_ref().unwrap().1, "editor-three");
        assert_eq!(view.rows[4].right.as_ref().unwrap().1, "disk-three");

        for _ in 0..2 {
            let mut warmup = ctx.run_ui(frame(), |ui| shell::render_workbench(&mut app, ui));
            warmup.textures_delta.clear();
        }
        let mut compare_output = ctx.run_ui(frame(), |ui| shell::render_workbench(&mut app, ui));
        compare_output.textures_delta.clear();
        let compare_shapes = format!("{:?}", compare_output.shapes);
        for expected in [
            "编辑器（未保存）",
            "磁盘（已更改）",
            "editor-one",
            "disk-one",
            "从磁盘重新加载",
            "用编辑器内容覆盖磁盘",
        ] {
            assert!(
                compare_shapes.contains(expected),
                "missing compare UI text {expected:?}"
            );
        }

        // Closing restores the original prompt without touching either version.
        app.resolve_external_compare(None);
        assert!(app.external_compare.is_none());
        assert!(app.external_change_prompt.is_some());
        assert_eq!(
            app.document.buffer.to_string(),
            "editor-one\nshared\neditor-three\n"
        );
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "disk-one\nshared\ndisk-three\n"
        );

        // Overwrite writes the editor buffer and clears the dirty state.
        assert!(app.open_external_compare());
        app.resolve_external_compare(Some(ExternalChangeDecision::OverwriteDisk));
        assert!(app.external_change_prompt.is_none());
        assert!(app.external_compare.is_none());
        assert!(!app.document.dirty);
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "editor-one\nshared\neditor-three\n"
        );

        // Reload replaces the buffer with a newer disk revision.
        app.select_all();
        app.insert_text("local-draft\n");
        std::fs::write(&file, "disk-new\n").unwrap();
        app.external_change_prompt = Some(ExternalChangePrompt {
            path: file.clone(),
            observed_stamp: file_stamp(&file),
        });
        assert!(app.open_external_compare());
        app.resolve_external_compare(Some(ExternalChangeDecision::ReloadFromDisk));
        assert_eq!(app.document.buffer.to_string(), "disk-new\n");
        assert!(!app.document.dirty);
        assert!(app.external_change_prompt.is_none());

        // Deleted files cannot be compared and keep their prompt open.
        std::fs::remove_file(&file).unwrap();
        app.external_change_prompt = Some(ExternalChangePrompt {
            path: file.clone(),
            observed_stamp: None,
        });
        assert!(!app.open_external_compare());
        assert!(app.external_change_prompt.is_some());
        assert!(app.status.contains("没有可比较的磁盘内容"));

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }
    #[test]
    fn terminal_uri_policy_prompts_persists_and_reloads_allowed_schemes() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-terminal-scheme-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".git")).unwrap();
        let file = root.join("main.rs");
        std::fs::write(&file, "fn main() {}\n").unwrap();
        let settings_path = root.join("config/settings.json");
        std::fs::create_dir_all(settings_path.parent().unwrap()).unwrap();
        std::fs::write(
            &settings_path,
            r#"{"editor.fontSize": 15, "terminal.integrated.allowedLinkSchemes": ["https"]}"#,
        )
        .unwrap();
        let keybindings_path = root.join("config/keybindings.json");
        let file = std::fs::canonicalize(&file).unwrap();
        let mut app = EditorApp::new_with_config_paths(
            file,
            vec![settings_path.clone()],
            vec![keybindings_path],
        );
        assert_eq!(app.terminal_link_policy.schemes(), ["https"]);

        let link = crate::terminals::TerminalLink {
            segments: vec![crate::terminals::TerminalLinkSegment {
                row: 0,
                start_col: 0,
                end_col: 6,
            }],
            target: crate::terminals::TerminalLinkTarget::Url(
                "ftp://example.com/archive.zip".into(),
            ),
        };
        let ctx = egui::Context::default();
        shell::configure_style(&ctx);
        app.open_terminal_link(&link, &ctx);
        let prompt = app.terminal_scheme_prompt.as_ref().expect("scheme prompt");
        assert_eq!(prompt.scheme, "ftp");
        assert_eq!(prompt.uri, "ftp://example.com/archive.zip");
        assert!(app.status.contains("等待确认"));

        let frame = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1440.0, 900.0),
            )),
            ..Default::default()
        };
        for _ in 0..2 {
            let mut warmup = ctx.run_ui(frame(), |ui| shell::render_workbench(&mut app, ui));
            warmup.textures_delta.clear();
        }
        let mut rendered = ctx.run_ui(frame(), |ui| shell::render_workbench(&mut app, ui));
        rendered.textures_delta.clear();
        let shapes = format!("{:?}", rendered.shapes);
        for expected in [
            "允许终端打开外部协议",
            "ftp://example.com/archive.zip",
            "允许 ftp 并打开",
            "安全风险",
        ] {
            assert!(
                shapes.contains(expected),
                "missing terminal scheme prompt text {expected:?}"
            );
        }

        app.resolve_terminal_scheme_prompt(false);
        assert!(app.terminal_scheme_prompt.is_none());
        assert!(app.status.contains("已取消"));
        assert_eq!(app.terminal_link_policy.schemes(), ["https"]);

        assert!(app.allow_terminal_link_scheme("javascript").is_err());
        assert!(app.allow_terminal_link_scheme("data").is_err());
        assert!(!app.terminal_link_policy.allows("javascript"));

        app.open_terminal_link(&link, &ctx);
        assert!(app.terminal_scheme_prompt.is_some());
        // Persist the explicit consent without invoking an OS protocol handler.
        assert!(app.allow_terminal_link_scheme("ftp").is_ok());
        app.terminal_scheme_prompt = None;
        assert!(app.terminal_link_policy.allows("ftp"));
        let saved: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&settings_path).unwrap()).unwrap();
        assert_eq!(
            saved["terminal.integrated.allowedLinkSchemes"],
            serde_json::json!(["ftp", "https"])
        );
        assert_eq!(saved["editor.fontSize"], 15);
        assert!(crate::terminals::terminal_url_scheme_allowed(
            "ftp://example.com/archive.zip",
            &app.terminal_link_policy
        )
        .is_ok());

        // Settings hot reload replaces the policy, including nested objects.
        let updated = Settings::from_jsonc(
            r#"{"terminal":{"integrated":{"allowedLinkSchemes":["ssh","tel"]}}}"#,
        )
        .unwrap();
        app.apply_loaded_settings(updated);
        assert_eq!(app.terminal_link_policy.schemes(), ["ssh", "tel"]);
        assert!(app.terminal_link_policy.allows("ssh"));
        assert!(app.terminal_link_policy.allows("tel:"));
        assert!(!app.terminal_link_policy.allows("ftp"));

        // Dangerous schemes are rejected before a prompt can appear.
        let dangerous = crate::terminals::TerminalLink {
            segments: vec![crate::terminals::TerminalLinkSegment {
                row: 0,
                start_col: 0,
                end_col: 3,
            }],
            target: crate::terminals::TerminalLinkTarget::Url("javascript:alert(1)".into()),
        };
        app.open_terminal_link(&dangerous, &ctx);
        assert!(app.terminal_scheme_prompt.is_none());
        assert!(app.status.contains("禁止外部打开"));

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }
    #[test]
    fn explorer_context_menu_path_clipboard_and_auto_reveal_setting() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-explorer-context-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join("src/nested")).unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        let src = root.join("src");
        let a = root.join("a.txt");
        let b = root.join("b.txt");
        let nested = src.join("nested/c.txt");
        let hidden = src.join("nested/d.txt");
        std::fs::write(&a, "alpha\n").unwrap();
        std::fs::write(&b, "bravo\n").unwrap();
        std::fs::write(&nested, "nested\n").unwrap();
        std::fs::write(&hidden, "hidden\n").unwrap();

        let mut app = EditorApp::new(a.clone());
        let ctx = egui::Context::default();
        shell::configure_style(&ctx);
        fn raw_input(events: Vec<egui::Event>) -> egui::RawInput {
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1440.0, 900.0),
                )),
                events,
                ..Default::default()
            }
        }
        fn render(
            ctx: &egui::Context,
            app: &mut EditorApp,
            events: Vec<egui::Event>,
        ) -> egui::FullOutput {
            let mut output = ctx.run_ui(raw_input(events), |ui| shell::render_workbench(app, ui));
            output.textures_delta.clear();
            output
        }
        fn row_rect(app: &EditorApp, path: &Path) -> egui::Rect {
            app.last_explorer_entry_rects
                .iter()
                .find(|(entry, _)| entry == path)
                .map(|(_, rect)| *rect)
                .unwrap_or_else(|| panic!("missing Explorer row for {}", path.display()))
        }
        fn secondary_click(ctx: &egui::Context, app: &mut EditorApp, pos: egui::Pos2) {
            render(
                ctx,
                app,
                vec![
                    egui::Event::ModifiersChanged(egui::Modifiers::NONE),
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Secondary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
            render(
                ctx,
                app,
                vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Secondary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
        }
        fn capture_menu_shapes(ctx: &egui::Context, app: &mut EditorApp) -> String {
            for _ in 0..2 {
                render(ctx, app, Vec::new());
            }
            let output = render(ctx, app, Vec::new());
            format!("{:?}", output.shapes)
        }
        fn press_escape(ctx: &egui::Context, app: &mut EditorApp) {
            render(
                ctx,
                app,
                vec![egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
            for _ in 0..2 {
                render(ctx, app, Vec::new());
            }
        }

        render(&ctx, &mut app, Vec::new());
        render(&ctx, &mut app, Vec::new());

        // Right-clicking an unselected row makes it the sole selection without
        // opening it, then shows VS Code-style path/edit actions.
        let b_pos = row_rect(&app, &b).center();
        secondary_click(&ctx, &mut app, b_pos);
        let shapes = capture_menu_shapes(&ctx, &mut app);
        assert_eq!(app.explorer_selection.paths(), vec![b.clone()]);
        assert_eq!(app.document.path, a, "right-click must not open the file");
        for expected in ["复制路径", "复制相对路径", "重命名 (F2)", "删除 (Delete)"]
        {
            assert!(
                shapes.contains(expected),
                "missing row menu item {expected:?}"
            );
        }
        press_escape(&ctx, &mut app);

        // The workspace root header has its own creation/reveal/copy menu.
        let root_pos = app.last_explorer_root_rect.expect("root row rect").center();
        secondary_click(&ctx, &mut app, root_pos);
        let root_shapes = capture_menu_shapes(&ctx, &mut app);
        for expected in [
            "新建文件",
            "新建文件夹",
            "在资源管理器中显示活动文件",
            "复制工作区路径",
        ] {
            assert!(
                root_shapes.contains(expected),
                "missing root menu item {expected:?}"
            );
        }
        press_escape(&ctx, &mut app);

        // Copy actions normalize the Windows verbatim prefix and use forward
        // slash relative paths.
        let mut copied = String::new();
        let mut output = ctx.run_ui(raw_input(Vec::new()), |ui| {
            app.copy_explorer_path(&nested, false, ui.ctx());
            copied = ui.ctx().output(|output| {
                output
                    .commands
                    .iter()
                    .rev()
                    .find_map(|command| match command {
                        egui::OutputCommand::CopyText(text) => Some(text.clone()),
                        _ => None,
                    })
                    .unwrap_or_default()
            });
        });
        output.textures_delta.clear();
        assert_eq!(copied, clean_path_for_clipboard(&nested));
        assert!(!copied.contains("\\?\\"));
        assert!(app.status.contains("已复制路径"));
        let mut relative_copied = String::new();
        let mut output = ctx.run_ui(raw_input(Vec::new()), |ui| {
            app.copy_explorer_path(&nested, true, ui.ctx());
            relative_copied = ui.ctx().output(|output| {
                output
                    .commands
                    .iter()
                    .rev()
                    .find_map(|command| match command {
                        egui::OutputCommand::CopyText(text) => Some(text.clone()),
                        _ => None,
                    })
                    .unwrap_or_default()
            });
        });
        output.textures_delta.clear();
        assert_eq!(relative_copied, "src/nested/c.txt");
        assert!(app.status.contains("已复制相对路径"));

        // autoReveal defaults to true: opening a hidden nested file expands its
        // ancestors, selects it and queues scroll-to-row.
        assert!(app.explorer_auto_reveal_enabled());
        app.pending_explorer_reveal = None;
        app.open_path(nested.clone());
        assert!(app
            .explorer
            .entries()
            .iter()
            .any(|entry| entry.path == nested));
        assert_eq!(app.explorer_selection.active(), Some(nested.as_path()));
        assert_eq!(app.pending_explorer_reveal, Some(nested.clone()));

        // Flat and nested false values disable automatic expansion.
        app.apply_loaded_settings(
            Settings::from_jsonc(r#"{"explorer.autoReveal":false}"#).unwrap(),
        );
        assert!(!app.explorer_auto_reveal_enabled());
        app.explorer.toggle(&src);
        assert!(!app
            .explorer
            .entries()
            .iter()
            .any(|entry| entry.path == hidden));
        app.pending_explorer_reveal = None;
        app.open_path(hidden.clone());
        assert!(!app
            .explorer
            .entries()
            .iter()
            .any(|entry| entry.path == hidden));
        assert!(app.pending_explorer_reveal.is_none());
        assert_eq!(app.explorer_selection.active(), Some(hidden.as_path()));

        app.apply_loaded_settings(
            Settings::from_jsonc(r#"{"explorer":{"autoReveal":false}}"#).unwrap(),
        );
        assert!(!app.explorer_auto_reveal_enabled());
        app.apply_loaded_settings(Settings::from_jsonc(r#"{"explorer.autoReveal":true}"#).unwrap());
        assert!(app.explorer_auto_reveal_enabled());
        app.pending_explorer_reveal = None;
        app.open_path(nested.clone());
        assert!(app
            .explorer
            .entries()
            .iter()
            .any(|entry| entry.path == nested));
        assert_eq!(app.pending_explorer_reveal, Some(nested.clone()));

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }
    #[test]
    fn merge_editor_supports_three_way_choices_editing_validation_and_atomic_apply() {
        let root = std::env::temp_dir().join(format!(
            "rc-gui-merge-editor-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".git")).unwrap();
        let source = "top\n<<<<<<< HEAD\ncurrent-one\n||||||| base\nbase-one\n=======\nincoming-one\n>>>>>>> feature\nmiddle\n<<<<<<< HEAD\ncurrent-two\n||||||| base\nbase-two\n=======\nincoming-two\n>>>>>>> feature\nbottom\n";
        let file = root.join("merge.txt");
        std::fs::write(&file, source).unwrap();
        let file = std::fs::canonicalize(&file).unwrap();
        let mut app = EditorApp::new(file.clone());
        assert_eq!(find_conflicts(&app.document.buffer.to_string()).len(), 2);

        let ctx = egui::Context::default();
        shell::configure_style(&ctx);
        app.execute_command("merge-conflict.openMergeEditor", &ctx);
        let state = app.merge_editor.as_ref().expect("merge editor state");
        assert_eq!(state.conflicts.len(), 2);
        assert_eq!(state.conflicts[0].current_label, "HEAD");
        assert_eq!(state.conflicts[0].incoming_label, "feature");
        assert_eq!(state.conflicts[0].current, "current-one\n");
        assert_eq!(state.conflicts[0].base.as_deref(), Some("base-one\n"));
        assert_eq!(state.conflicts[0].incoming, "incoming-one\n");
        assert_eq!(state.conflicts[1].base.as_deref(), Some("base-two\n"));
        assert_eq!(state.result, source);
        assert!(state.focus_result);

        // Headless rendering shows all three read-only sides and the result.
        let frame = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1440.0, 900.0),
            )),
            ..Default::default()
        };
        for _ in 0..2 {
            let mut warmup = ctx.run_ui(frame(), |ui| shell::render_workbench(&mut app, ui));
            warmup.textures_delta.clear();
        }
        let mut rendered = ctx.run_ui(frame(), |ui| shell::render_workbench(&mut app, ui));
        rendered.textures_delta.clear();
        let shapes = format!("{:?}", rendered.shapes);
        for expected in [
            "三路合并",
            "当前 · HEAD",
            "共同基线",
            "传入 · feature",
            "current-one",
            "base-one",
            "incoming-one",
            "合并结果（可编辑）",
            "应用合并结果",
            "采用基线",
        ] {
            assert!(
                shapes.contains(expected),
                "missing merge editor text {expected:?}"
            );
        }

        // Choosing a side rebuilds only that conflict from the pristine source.
        assert!(app.set_merge_editor_choice(Some(MergeEditorChoice::Current)));
        let partial = app.merge_editor.as_ref().unwrap().result.clone();
        assert!(partial.starts_with("top\ncurrent-one\nmiddle\n"));
        assert_eq!(
            find_conflicts(&partial).len(),
            1,
            "second conflict stays unresolved"
        );

        assert!(app.select_merge_conflict(true));
        assert_eq!(app.merge_editor.as_ref().unwrap().selected, 1);
        assert!(app.set_merge_editor_choice(Some(MergeEditorChoice::Incoming)));
        let resolved = app.merge_editor.as_ref().unwrap().result.clone();
        assert!(!merge_result_has_markers(&resolved));
        assert_eq!(resolved, "top\ncurrent-one\nmiddle\nincoming-two\nbottom\n");

        // Base and Both use the preserved diff3 baseline/current+incoming text.
        assert!(app.select_merge_conflict(false));
        assert!(app.set_merge_editor_choice(Some(MergeEditorChoice::Both)));
        let both = app.merge_editor.as_ref().unwrap().result.clone();
        assert!(both.contains("current-one\nincoming-one\nmiddle\n"));
        assert!(app.select_merge_conflict(true));
        assert!(app.set_merge_editor_choice(Some(MergeEditorChoice::Base)));
        assert!(app.select_merge_conflict(false));
        assert!(app.set_merge_editor_choice(Some(MergeEditorChoice::Base)));
        let base = app.merge_editor.as_ref().unwrap().result.clone();
        assert_eq!(base, "top\nbase-one\nmiddle\nbase-two\nbottom\n");

        // Manual Result edits are preserved and lock quick choices until reset.
        {
            let state = app.merge_editor.as_mut().unwrap();
            state.result = state.result.replace("middle", "middle-manual");
            state.result_edited = true;
        }
        assert!(!app.set_merge_editor_choice(None));
        assert!(app.status.contains("请先重置结果"));
        assert!(app
            .merge_editor
            .as_ref()
            .unwrap()
            .result
            .contains("middle-manual"));
        app.reset_merge_editor_result();
        let state = app.merge_editor.as_ref().unwrap();
        assert_eq!(state.result, source);
        assert!(state.choices.iter().all(Option::is_none));
        assert!(!state.result_edited);

        // Incomplete or even stray conflict markers are rejected atomically.
        for candidate in [
            "top\n<<<<<<< HEAD\nx\n=======\ny\n>>>>>>> feature\n",
            "top\n=======\nleftover-marker\n",
        ] {
            app.merge_editor.as_mut().unwrap().result = candidate.into();
            assert!(!app.apply_merge_editor_result());
            assert!(app.merge_editor.is_some());
            assert!(app.status.contains("未解决的冲突标记"));
            assert_eq!(app.document.buffer.to_string(), source);
            assert!(!app.document.dirty);
        }

        // Resolve one block as Current and the other as Incoming, then apply.
        app.reset_merge_editor_result();
        assert!(app.set_merge_editor_choice(Some(MergeEditorChoice::Current)));
        assert!(app.select_merge_conflict(true));
        assert!(app.set_merge_editor_choice(Some(MergeEditorChoice::Incoming)));
        assert!(app.apply_merge_editor_result());
        assert!(app.merge_editor.is_none());
        let expected = "top\ncurrent-one\nmiddle\nincoming-two\nbottom\n";
        assert_eq!(app.document.buffer.to_string(), expected);
        assert!(app.document.dirty);
        assert!(find_conflicts(&app.document.buffer.to_string()).is_empty());
        assert!(app.status.contains("已应用合并编辑器结果"));

        // The entire result is one undoable transaction.
        app.undo_once();
        assert_eq!(app.document.buffer.to_string(), source);
        assert_eq!(find_conflicts(&app.document.buffer.to_string()).len(), 2);

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }
}
