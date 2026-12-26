//! Multi-instance integrated terminal state (PTY + VT emulator per tab).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use rc_terminal::{Cell, Pty, PtySession, TerminalConfig, TerminalEmulator, TerminalSize};
use serde_json::Value;

const TERMINAL_ROWS: usize = 14;
const TERMINAL_COLS: usize = 120;
const TERMINAL_HISTORY_RENDER_LIMIT: usize = 2_000;
/// VS Code-compatible safe defaults for `terminal.integrated.allowedLinkSchemes`.
pub const DEFAULT_TERMINAL_LINK_SCHEMES: &[&str] = &["file", "http", "https", "mailto"];
const MAX_TERMINAL_URI_BYTES: usize = 2048;

/// Configured external URI schemes for terminal links. Detection still
/// recognizes other safe schemes so clicking one can show the explicit
/// allow-scheme confirmation instead of silently dropping it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalLinkPolicy {
    schemes: Vec<String>,
}

impl Default for TerminalLinkPolicy {
    fn default() -> Self {
        Self {
            schemes: DEFAULT_TERMINAL_LINK_SCHEMES
                .iter()
                .map(|scheme| (*scheme).to_string())
                .collect(),
        }
    }
}

impl TerminalLinkPolicy {
    /// Parse `terminal.integrated.allowedLinkSchemes` from either the flat
    /// VS Code dotted key or a nested `terminal.integrated` settings object.
    pub fn from_settings(extra: &Value) -> Self {
        let raw = extra
            .get("terminal.integrated.allowedLinkSchemes")
            .or_else(|| extra.pointer("/terminal/integrated/allowedLinkSchemes"));
        let Some(values) = raw.and_then(Value::as_array) else {
            return Self::default();
        };
        let mut unique = BTreeSet::new();
        for value in values {
            if let Some(scheme) = value.as_str().and_then(normalize_terminal_scheme) {
                if !is_forbidden_external_scheme(&scheme) {
                    unique.insert(scheme);
                }
            }
        }
        Self {
            schemes: unique.into_iter().collect(),
        }
    }

    pub fn schemes(&self) -> &[String] {
        &self.schemes
    }

    pub fn allows(&self, scheme: &str) -> bool {
        normalize_terminal_scheme(scheme).is_some_and(|scheme| self.schemes.contains(&scheme))
    }

    pub fn with_scheme(&self, scheme: &str) -> Option<Self> {
        let scheme = normalize_terminal_scheme(scheme)?;
        if is_forbidden_external_scheme(&scheme) {
            return None;
        }
        let mut next = self.clone();
        if !next.schemes.contains(&scheme) {
            next.schemes.push(scheme);
            next.schemes.sort();
        }
        Some(next)
    }

    pub fn as_json_value(&self) -> Value {
        Value::Array(
            self.schemes
                .iter()
                .map(|scheme| Value::String(scheme.clone()))
                .collect(),
        )
    }
}

/// Normalize a URI scheme to lowercase and validate RFC-3986 scheme syntax.
pub fn normalize_terminal_scheme(raw: &str) -> Option<String> {
    let scheme = raw.trim().trim_end_matches(':').to_ascii_lowercase();
    let mut chars = scheme.chars();
    let first = chars.next()?;
    if !(2..=32).contains(&scheme.len())
        || !first.is_ascii_alphabetic()
        || !chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.'))
    {
        return None;
    }
    Some(scheme)
}

/// Extract and normalize the scheme from a URI string.
pub fn terminal_uri_scheme(uri: &str) -> Option<String> {
    let (scheme, _) = uri.trim().split_once(':')?;
    normalize_terminal_scheme(scheme)
}

/// A point in the terminal's combined rendered rows (bounded scrollback + screen).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct TerminalPoint {
    pub row: usize,
    /// Cell column boundary, 0..=cols.
    pub col: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalSelection {
    pub anchor: TerminalPoint,
    pub focus: TerminalPoint,
    pub dragging: bool,
}

impl TerminalSelection {
    pub fn normalized(&self, cols: usize) -> (TerminalPoint, TerminalPoint) {
        let max_col = cols;
        let clamp = |point: TerminalPoint| TerminalPoint {
            row: point.row,
            col: point.col.min(max_col),
        };
        let a = clamp(self.anchor);
        let b = clamp(self.focus);
        if a <= b {
            (a, b)
        } else {
            (b, a)
        }
    }

    pub fn range_for_row(&self, row: usize, cols: usize) -> Option<(usize, usize)> {
        let (start, end) = self.normalized(cols);
        if start == end || row < start.row || row > end.row {
            return None;
        }
        let start_col = if row == start.row { start.col } else { 0 };
        let end_col = if row == end.row { end.col } else { cols };
        (start_col < end_col).then_some((start_col, end_col))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalMatch {
    pub row: usize,
    pub start_col: usize,
    pub end_col: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TerminalSearchState {
    pub visible: bool,
    pub focus: bool,
    pub query: String,
    pub matches: Vec<TerminalMatch>,
    pub selected: usize,
    pub scroll_to_selected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalLinkTarget {
    Url(String),
    File {
        path: PathBuf,
        /// 0-based line.
        line: Option<u32>,
        /// 0-based UTF-16 column.
        column: Option<u32>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalLinkSegment {
    pub row: usize,
    pub start_col: usize,
    pub end_col: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalLink {
    pub segments: Vec<TerminalLinkSegment>,
    pub target: TerminalLinkTarget,
}

impl TerminalLink {
    pub fn contains(&self, row: usize, column: usize) -> bool {
        self.segments.iter().any(|segment| {
            segment.row == row && column >= segment.start_col && column < segment.end_col
        })
    }

    pub fn touches_row(&self, row: usize) -> bool {
        self.segments.iter().any(|segment| segment.row == row)
    }
}
impl TerminalSearchState {
    pub fn current_match(&self) -> Option<&TerminalMatch> {
        self.matches.get(self.selected)
    }
}
/// One terminal tab: its PTY, VT screen and process state.
#[derive(Debug)]
pub struct TerminalInstance {
    pub id: u64,
    pub label: String,
    session: Option<PtySession>,
    pub emulator: TerminalEmulator,
    pub error: Option<String>,
    pub exited: bool,
    pub exit_code: Option<u32>,
    pub cwd: Option<PathBuf>,
    probe_tail: Vec<u8>,
    pub selection: Option<TerminalSelection>,
    pub search: TerminalSearchState,
}

impl TerminalInstance {
    pub fn is_connected(&self) -> bool {
        self.session.is_some() && !self.exited
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Number of rows rendered by the workbench (last N scrollback rows + screen).
    pub fn rendered_row_count(&self) -> usize {
        self.rendered_scrollback_len() + self.emulator.screen().len()
    }

    fn rendered_scrollback_len(&self) -> usize {
        self.emulator
            .scrollback()
            .len()
            .min(TERMINAL_HISTORY_RENDER_LIMIT)
    }

    fn history_skip(&self) -> usize {
        self.emulator
            .scrollback()
            .len()
            .saturating_sub(TERMINAL_HISTORY_RENDER_LIMIT)
    }

    fn row_wrapped(&self, row: usize) -> bool {
        let rendered_scrollback = self.rendered_scrollback_len();
        if row < rendered_scrollback {
            self.emulator
                .scrollback_row_wrapped(self.history_skip() + row)
        } else {
            self.emulator.screen_row_wrapped(row - rendered_scrollback)
        }
    }

    fn wrapped_row_range(&self, row: usize) -> (usize, usize) {
        let total = self.rendered_row_count();
        if total == 0 {
            return (0, 0);
        }
        let mut start = row.min(total - 1);
        while start > 0 && self.row_wrapped(start - 1) {
            start -= 1;
        }
        let mut end = start.max(row.min(total - 1));
        if row >= total {
            end = total - 1;
        }
        while end + 1 < total && self.row_wrapped(end) {
            end += 1;
        }
        (start, end)
    }

    fn row_cells(&self, row: usize) -> Option<&[Cell]> {
        let rendered_scrollback = self.rendered_scrollback_len();
        if row < rendered_scrollback {
            self.emulator
                .scrollback()
                .get(self.history_skip() + row)
                .map(Vec::as_slice)
        } else {
            self.emulator
                .screen()
                .get(row - rendered_scrollback)
                .map(Vec::as_slice)
        }
    }

    pub fn selection_range_for_row(&self, row: usize) -> Option<(usize, usize)> {
        self.selection?.range_for_row(row, self.emulator.cols())
    }

    /// Convert a rendered row (scrollback prefix + live screen) into live
    /// screen coordinates for terminal mouse reporting. Scrollback rows are not
    /// addressable by xterm mouse modes.
    pub fn mouse_screen_coordinates(
        &self,
        rendered_row: usize,
        col: usize,
    ) -> Option<(usize, usize)> {
        let scrollback_rows = self.rendered_scrollback_len();
        if rendered_row < scrollback_rows {
            return None;
        }
        let row = rendered_row - scrollback_rows;
        if row >= self.emulator.screen().len() {
            return None;
        }
        Some((row, col.min(self.emulator.cols().saturating_sub(1))))
    }

    /// Copy selected cells into plain text, preserving row breaks and trimming
    /// trailing blank cells. Wide-glyph continuation cells are skipped.
    pub fn selection_text(&self) -> Option<String> {
        let selection = self.selection?;
        let cols = self.emulator.cols();
        let total_rows = self.rendered_row_count();
        if total_rows == 0 {
            return None;
        }
        let (start, end) = selection.normalized(cols);
        let start_row = start.row.min(total_rows - 1);
        let end_row = end.row.min(total_rows - 1);
        let mut lines = Vec::with_capacity(end_row.saturating_sub(start_row) + 1);
        for row in start_row..=end_row {
            let Some(cells) = self.row_cells(row) else {
                continue;
            };
            let start_col = if row == start_row {
                start.col.min(cols)
            } else {
                0
            };
            let end_col = if row == end_row {
                end.col.min(cols)
            } else {
                cols
            };
            let mut line = String::new();
            for (column, cell) in cells.iter().enumerate().take(end_col) {
                if column < start_col || cell.width == 0 {
                    continue;
                }
                line.push(cell.ch);
            }
            lines.push(line.trim_end_matches(' ').to_string());
        }
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        let text = lines.join("\n");
        (!text.is_empty()).then_some(text)
    }

    pub fn find_matches(&self, query: &str) -> Vec<TerminalMatch> {
        let needle: Vec<char> = query.trim().chars().flat_map(char::to_lowercase).collect();
        if needle.is_empty() {
            return Vec::new();
        }
        let cols = self.emulator.cols();
        let mut matches = Vec::new();
        for row in 0..self.rendered_row_count() {
            let Some(cells) = self.row_cells(row) else {
                continue;
            };
            let mut haystack: Vec<(char, usize, usize)> = Vec::new();
            for (column, cell) in cells.iter().enumerate().take(cols) {
                if cell.width == 0 {
                    continue;
                }
                for lower in cell.ch.to_lowercase() {
                    haystack.push((lower, column, usize::from(cell.width.max(1))));
                }
            }
            if haystack.len() < needle.len() {
                continue;
            }
            let mut index = 0;
            while index + needle.len() <= haystack.len() {
                let matched = haystack[index..index + needle.len()]
                    .iter()
                    .zip(&needle)
                    .all(|((ch, _, _), expected)| ch == expected);
                if matched {
                    let start_col = haystack[index].1;
                    let last = &haystack[index + needle.len() - 1];
                    let end_col = (last.1 + last.2).min(cols);
                    matches.push(TerminalMatch {
                        row,
                        start_col,
                        end_col,
                    });
                    index += needle.len();
                } else {
                    index += 1;
                }
            }
        }
        matches
    }

    pub fn refresh_search(&mut self, scroll_to_selected: bool) {
        if self.search.query.trim().is_empty() {
            self.search.matches.clear();
            self.search.selected = 0;
            self.search.scroll_to_selected = false;
            return;
        }
        self.search.matches = self.find_matches(&self.search.query);
        self.search.selected = self
            .search
            .selected
            .min(self.search.matches.len().saturating_sub(1));
        if scroll_to_selected && !self.search.matches.is_empty() {
            self.search.scroll_to_selected = true;
        }
    }

    pub fn search_ranges_for_row(&self, row: usize) -> Vec<(usize, usize, bool)> {
        if !self.search.visible || self.search.query.trim().is_empty() {
            return Vec::new();
        }
        self.search
            .matches
            .iter()
            .enumerate()
            .filter_map(|(index, item)| {
                (item.row == row && item.start_col < item.end_col).then_some((
                    item.start_col,
                    item.end_col,
                    index == self.search.selected,
                ))
            })
            .collect()
    }

    pub fn search_step(&mut self, forward: bool) -> bool {
        if self.search.matches.is_empty() {
            return false;
        }
        let len = self.search.matches.len();
        self.search.selected = if forward {
            (self.search.selected + 1) % len
        } else {
            (self.search.selected + len - 1) % len
        };
        self.search.scroll_to_selected = true;
        true
    }
    /// Detect URL and file links in a rendered row, joining terminal soft-wrapped
    /// rows into one logical link when a token/OSC 8 run continues across the wrap.
    pub fn links_in_row(&self, row: usize) -> Vec<TerminalLink> {
        if row >= self.rendered_row_count() {
            return Vec::new();
        }
        let (start, end) = self.wrapped_row_range(row);
        let mut rows = Vec::with_capacity(end.saturating_sub(start) + 1);
        for current in start..=end {
            if let Some(cells) = self.row_cells(current) {
                rows.push((current, cells));
            }
        }
        detect_links_in_rows(&rows, self.cwd.as_deref(), &self.emulator)
            .into_iter()
            .filter(|link| link.touches_row(row))
            .collect()
    }

    pub fn link_at(&self, row: usize, column: usize) -> Option<TerminalLink> {
        self.links_in_row(row)
            .into_iter()
            .find(|link| link.contains(row, column))
    }
    fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        if self.exited {
            return Err("The terminal process has exited".into());
        }
        let Some(session) = self.session.as_mut() else {
            return Err(self
                .error
                .clone()
                .unwrap_or_else(|| "The terminal has not started yet".into()));
        };
        session.write(bytes).map_err(|error| error.to_string())
    }

    fn poll(&mut self) -> bool {
        let mut changed = false;
        let mut refresh_search = false;
        let Some(session) = self.session.as_mut() else {
            return false;
        };
        let mut bytes = Vec::new();
        session.read_available(&mut bytes);
        if !bytes.is_empty() {
            changed = true;
            self.selection = None;
            // ConPTY asks for cursor position during startup. Keep a small tail
            // because the ESC[6n sequence may be split across reads.
            self.probe_tail.extend_from_slice(&bytes);
            if self
                .probe_tail
                .windows(4)
                .any(|window| window == b"\x1b[6n")
            {
                let _ = session.write(b"\x1b[1;1R");
                self.probe_tail.clear();
            } else if self.probe_tail.len() > 32 {
                let cut = self.probe_tail.len() - 2;
                self.probe_tail.drain(..cut);
            }
            self.emulator.process(&bytes);
            refresh_search = true;
        }
        if !self.exited {
            if let Some(code) = session.try_exit() {
                self.exited = true;
                self.exit_code = code;
                self.selection = None;
                changed = true;
            }
        }
        if refresh_search && self.search.visible {
            self.refresh_search(false);
        }
        changed
    }
}

/// Ordered collection of integrated terminals and the active tab index.
#[derive(Debug, Default)]
pub struct TerminalManager {
    instances: Vec<TerminalInstance>,
    active: usize,
    next_id: u64,
}

impl TerminalManager {
    pub fn new() -> Self {
        Self {
            instances: Vec::new(),
            active: 0,
            next_id: 1,
        }
    }

    pub fn len(&self) -> usize {
        self.instances.len()
    }

    pub fn is_empty(&self) -> bool {
        self.instances.is_empty()
    }

    pub fn active_index(&self) -> usize {
        self.active
    }

    pub fn instances(&self) -> &[TerminalInstance] {
        &self.instances
    }

    pub fn active(&self) -> Option<&TerminalInstance> {
        self.instances.get(self.active)
    }

    pub fn active_id(&self) -> Option<u64> {
        self.active().map(|instance| instance.id)
    }

    pub fn active_application_cursor_keys(&self) -> bool {
        self.active()
            .is_some_and(|instance| instance.emulator.application_cursor_keys())
    }

    pub fn active_mouse_reporting_mode(&self) -> u16 {
        self.active()
            .map(|instance| instance.emulator.mouse_reporting_mode())
            .unwrap_or(0)
    }

    pub fn active_mouse_sgr_extended(&self) -> bool {
        self.active()
            .is_some_and(|instance| instance.emulator.mouse_sgr_extended())
    }

    pub fn active_mut(&mut self) -> Option<&mut TerminalInstance> {
        self.instances.get_mut(self.active)
    }

    pub fn activate(&mut self, index: usize) -> bool {
        if index < self.instances.len() {
            self.active = index;
            true
        } else {
            false
        }
    }

    /// Spawn a new terminal tab. A failed spawn still creates a visible tab
    /// carrying the error so it can be inspected and closed.
    pub fn spawn(&mut self, cwd: Option<&Path>) -> (usize, Result<(), String>) {
        let config = TerminalConfig {
            cwd: cwd.map(Path::to_path_buf),
            size: TerminalSize {
                rows: TERMINAL_ROWS as u16,
                cols: TERMINAL_COLS as u16,
            },
            ..Default::default()
        };
        self.spawn_config(
            config,
            None,
            "RustCode integrated terminal (ConPTY / portable-pty)\r\n",
        )
    }

    /// Spawn a direct process in a PTY, used for DAP `runInTerminal` requests.
    pub fn spawn_command(
        &mut self,
        label: Option<&str>,
        cwd: Option<&Path>,
        command: &str,
        args: &[String],
        env: &std::collections::BTreeMap<String, String>,
    ) -> (usize, Result<(), String>) {
        if command.trim().is_empty() {
            return (
                self.active,
                Err("The debug terminal is missing an executable command".into()),
            );
        }
        let config = TerminalConfig {
            shell: Some(PathBuf::from(command)),
            args: args.to_vec(),
            cwd: cwd.map(Path::to_path_buf),
            env: env
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
            size: TerminalSize {
                rows: TERMINAL_ROWS as u16,
                cols: TERMINAL_COLS as u16,
            },
            ..Default::default()
        };
        self.spawn_config(
            config,
            label,
            "RustCode debug terminal (DAP runInTerminal / ConPTY)\r\n",
        )
    }

    fn spawn_config(
        &mut self,
        config: TerminalConfig,
        label_override: Option<&str>,
        banner: &str,
    ) -> (usize, Result<(), String>) {
        let shell = config
            .shell
            .clone()
            .unwrap_or_else(TerminalConfig::default_shell);
        let shell_name = shell
            .file_stem()
            .map(|name| name.to_string_lossy().to_lowercase())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "terminal".into());
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let explicit = label_override
            .map(str::trim)
            .filter(|label| !label.is_empty());
        let label = if let Some(label) = explicit {
            label.to_string()
        } else if id == 1 {
            shell_name
        } else {
            format!("{shell_name} ({id})")
        };
        let mut emulator = TerminalEmulator::new(TERMINAL_ROWS, TERMINAL_COLS);
        let instance_cwd = config.cwd.clone();
        let (session, error) = match PtySession::spawn(&config) {
            Ok(session) => {
                emulator.process_text(banner);
                (Some(session), None)
            }
            Err(error) => (None, Some(error.to_string())),
        };
        let result = error.clone().map_or(Ok(()), Err);
        self.instances.push(TerminalInstance {
            id,
            label,
            session,
            emulator,
            error,
            exited: false,
            exit_code: None,
            cwd: instance_cwd,
            probe_tail: Vec::new(),
            selection: None,
            search: TerminalSearchState::default(),
        });
        self.active = self.instances.len() - 1;
        (self.active, result)
    }

    pub fn close(&mut self, index: usize) -> bool {
        if index >= self.instances.len() {
            return false;
        }
        let mut removed = self.instances.remove(index);
        if let Some(mut session) = removed.session.take() {
            let _ = session.terminate();
        }
        if self.instances.is_empty() {
            self.active = 0;
        } else if index < self.active {
            self.active -= 1;
        } else if self.active >= self.instances.len() {
            self.active = self.instances.len() - 1;
        }
        true
    }

    pub fn write_active(&mut self, bytes: &[u8]) -> Result<(), String> {
        let Some(instance) = self.active_mut() else {
            return Err("The terminal has not started yet".into());
        };
        let result = instance.write(bytes);
        if let Err(error) = &result {
            instance.error = Some(error.clone());
        }
        result
    }

    /// Paste into the active terminal, enabling xterm bracketed-paste mode 2004
    /// when the foreground application requested it.
    pub fn paste_active(&mut self, text: &str) -> Result<(), String> {
        if text.is_empty() {
            return Ok(());
        }
        let bracketed = self
            .active()
            .is_some_and(|instance| instance.emulator.bracketed_paste_enabled());
        let payload = terminal_paste_payload(text, bracketed);
        self.write_active(&payload)
    }

    /// Encode and write one mouse event for the active terminal. Returns true
    /// when the active emulator's tracking mode accepted and wrote the event.
    pub fn report_mouse_event(
        &mut self,
        rendered_row: usize,
        col: usize,
        button: u8,
        motion: bool,
        pressed: bool,
        modifiers: u8,
    ) -> bool {
        let Some(instance) = self.active_mut() else {
            return false;
        };
        let Some((screen_row, screen_col)) = instance.mouse_screen_coordinates(rendered_row, col)
        else {
            return false;
        };
        let Some(report) = instance
            .emulator
            .encode_mouse_report(button, motion, pressed, modifiers, screen_col, screen_row)
        else {
            return false;
        };
        if let Err(error) = instance.write(&report) {
            instance.error = Some(error);
            return false;
        }
        true
    }

    /// Deliver DEC mode 1004 focus-in/out to a specific terminal if it opted in.
    /// Returns true only when a report was actually written.
    pub fn send_focus_report(&mut self, id: u64, focused: bool) -> bool {
        let Some(instance) = self.instances.iter_mut().find(|instance| instance.id == id) else {
            return false;
        };
        if !instance.emulator.focus_reporting_enabled() || !instance.is_connected() {
            return false;
        }
        let report: &[u8] = if focused { b"\x1b[I" } else { b"\x1b[O" };
        if let Err(error) = instance.write(report) {
            instance.error = Some(error);
        }
        true
    }

    pub fn clear_active(&mut self) {
        if let Some(instance) = self.active_mut() {
            instance.emulator.clear();
            instance.selection = None;
            instance.refresh_search(false);
        }
    }

    pub fn selection_text(&self) -> Option<String> {
        self.active()?.selection_text()
    }

    pub fn clear_selection_active(&mut self) {
        if let Some(instance) = self.active_mut() {
            instance.selection = None;
        }
    }

    pub fn open_search_active(&mut self) {
        if let Some(instance) = self.active_mut() {
            instance.search.visible = true;
            instance.search.focus = true;
            instance.refresh_search(false);
            instance.search.scroll_to_selected = !instance.search.matches.is_empty();
        }
    }

    pub fn close_search_active(&mut self) {
        if let Some(instance) = self.active_mut() {
            instance.search.visible = false;
            instance.search.focus = false;
            instance.search.scroll_to_selected = false;
        }
    }

    pub fn refresh_search_active(&mut self, scroll_to_selected: bool) {
        if let Some(instance) = self.active_mut() {
            instance.refresh_search(scroll_to_selected);
        }
    }

    pub fn search_step_active(&mut self, forward: bool) -> bool {
        self.active_mut()
            .is_some_and(|instance| instance.search_step(forward))
    }

    pub fn clear_search_scroll_flag(&mut self) {
        if let Some(instance) = self.active_mut() {
            instance.search.scroll_to_selected = false;
        }
    }

    /// Drain every terminal's PTY so inactive tabs keep receiving output.
    pub fn poll_all(&mut self) -> bool {
        let mut changed = false;
        for instance in &mut self.instances {
            changed |= instance.poll();
        }
        changed
    }

    #[cfg(test)]
    pub fn push_emulator_for_test(&mut self, label: &str, emulator: TerminalEmulator) {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        self.instances.push(TerminalInstance {
            id,
            label: label.into(),
            session: None,
            emulator,
            error: None,
            exited: false,
            exit_code: None,
            cwd: None,
            probe_tail: Vec::new(),
            selection: None,
            search: TerminalSearchState::default(),
        });
        self.active = self.instances.len() - 1;
    }
}

#[derive(Debug, Clone, Copy)]
struct LogicalCell {
    row: usize,
    start_col: usize,
    end_col: usize,
    ch: char,
    hyperlink: u16,
}

fn logical_link_segments(cells: &[LogicalCell]) -> Vec<TerminalLinkSegment> {
    let mut segments: Vec<TerminalLinkSegment> = Vec::new();
    for cell in cells {
        if let Some(last) = segments.last_mut() {
            if last.row == cell.row && cell.start_col == last.end_col {
                last.end_col = cell.end_col;
                continue;
            }
        }
        segments.push(TerminalLinkSegment {
            row: cell.row,
            start_col: cell.start_col,
            end_col: cell.end_col,
        });
    }
    segments
}

fn detect_links_in_rows(
    rows: &[(usize, &[Cell])],
    cwd: Option<&Path>,
    emulator: &TerminalEmulator,
) -> Vec<TerminalLink> {
    let mut logical = Vec::new();
    for &(row, cells) in rows {
        for (column, cell) in cells.iter().enumerate() {
            if cell.width == 0 {
                continue;
            }
            let width = usize::from(cell.width.max(1));
            logical.push(LogicalCell {
                row,
                start_col: column,
                end_col: column + width,
                ch: cell.ch,
                hyperlink: cell.hyperlink,
            });
        }
    }
    if logical.is_empty() {
        return Vec::new();
    }

    let mut links = Vec::new();
    let mut explicit_ranges: Vec<(usize, usize)> = Vec::new();
    let mut index = 0usize;
    while index < logical.len() {
        let hyperlink_id = logical[index].hyperlink;
        if hyperlink_id == 0 {
            index += 1;
            continue;
        }
        let start = index;
        while index < logical.len() && logical[index].hyperlink == hyperlink_id {
            index += 1;
        }
        explicit_ranges.push((start, index));
        if let Some(uri) = emulator.hyperlink_uri(hyperlink_id) {
            if let Some(target) = terminal_hyperlink_target(uri) {
                let segments = logical_link_segments(&logical[start..index]);
                if !segments.is_empty() {
                    links.push(TerminalLink { segments, target });
                }
            }
        }
    }

    let text: String = logical.iter().map(|cell| cell.ch).collect();
    let lower = text.to_ascii_lowercase();
    let mut url_ranges: Vec<(usize, usize)> = Vec::new();
    let mut record_plain_link = |start: usize, end: usize, target: TerminalLinkTarget| {
        if end <= start {
            return;
        }
        let char_start = text[..start].chars().count();
        let char_end = text[..end].chars().count();
        if char_end <= char_start {
            return;
        }
        let overlaps_explicit = explicit_ranges
            .iter()
            .any(|(range_start, range_end)| char_start < *range_end && char_end > *range_start);
        let overlaps_url = url_ranges
            .iter()
            .any(|(range_start, range_end)| char_start < *range_end && char_end > *range_start);
        if overlaps_explicit || overlaps_url {
            return;
        }
        let segments = logical_link_segments(&logical[char_start..char_end]);
        if !segments.is_empty() {
            url_ranges.push((char_start, char_end));
            links.push(TerminalLink { segments, target });
        }
    };

    for scheme in ["http://", "https://", "mailto:", "tel:", "file://"] {
        let mut from = 0usize;
        while from < lower.len() {
            let Some(relative) = lower[from..].find(scheme) else {
                break;
            };
            let start = from + relative;
            let previous = text[..start].chars().next_back();
            if previous.is_some_and(|ch| ch.is_alphanumeric() || ch == '_') {
                from = start + scheme.len();
                continue;
            }
            let end = scan_terminal_uri_end(&text, start + scheme.len());
            if let Some(target) = terminal_hyperlink_target(&text[start..end]) {
                record_plain_link(start, end, target);
            }
            from = end.max(start + scheme.len());
        }
    }

    // Generic scheme:// links are detected too; the configured policy is
    // checked on activation so unknown schemes can trigger an explicit
    // allow-scheme confirmation instead of being silently invisible.
    let mut generic_from = 0usize;
    while let Some(relative) = lower[generic_from..].find("://") {
        let colon = generic_from + relative;
        let mut scheme_start = colon;
        while scheme_start > 0 {
            let byte = lower.as_bytes()[scheme_start - 1];
            if byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.') {
                scheme_start -= 1;
            } else {
                break;
            }
        }
        let previous = text[..scheme_start].chars().next_back();
        let scheme = &lower[scheme_start..colon];
        let known = matches!(scheme, "http" | "https" | "file");
        if !known
            && !previous.is_some_and(|ch| ch.is_alphanumeric() || ch == '_')
            && normalize_terminal_scheme(scheme).is_some()
        {
            let end = scan_terminal_uri_end(&text, colon + 3);
            if let Some(target) = terminal_hyperlink_target(&text[scheme_start..end]) {
                record_plain_link(scheme_start, end, target);
            }
        }
        generic_from = colon + 3;
    }

    let chars: Vec<char> = text.chars().collect();
    let mut index = 0usize;
    while index < chars.len() {
        while index < chars.len() && chars[index].is_whitespace() {
            index += 1;
        }
        let start = index;
        while index < chars.len() && !chars[index].is_whitespace() {
            index += 1;
        }
        let end = index;
        if end <= start
            || url_ranges
                .iter()
                .any(|(url_start, url_end)| start < *url_end && end > *url_start)
            || explicit_ranges
                .iter()
                .any(|(range_start, range_end)| start < *range_end && end > *range_start)
        {
            continue;
        }
        let raw: String = chars[start..end].iter().collect();
        let Some((target, leading_trim, trailing_trim)) = parse_file_link_token(&raw, cwd) else {
            continue;
        };
        let char_start = start + leading_trim;
        let char_end = end.saturating_sub(trailing_trim);
        if char_end <= char_start {
            continue;
        }
        let segments = logical_link_segments(&logical[char_start..char_end]);
        if !segments.is_empty() {
            links.push(TerminalLink { segments, target });
        }
    }
    links.sort_by_key(|link| {
        link.segments
            .first()
            .map(|segment| (segment.row, segment.start_col))
            .unwrap_or((usize::MAX, usize::MAX))
    });
    links
}

/// Scan a URI token starting at `end`, stopping at whitespace/quote-like
/// delimiters and trimming sentence punctuation from the right edge.
fn scan_terminal_uri_end(text: &str, mut end: usize) -> usize {
    for ch in text[end..].chars() {
        if ch.is_whitespace() || matches!(ch, '<' | '>' | '"' | '\'' | '`') {
            break;
        }
        end += ch.len_utf8();
    }
    while end > 0 {
        let Some(last) = text[..end].chars().next_back() else {
            break;
        };
        if matches!(last, '.' | ',' | ';' | ':' | '!' | '?' | ')' | ']' | '}') {
            end -= last.len_utf8();
        } else {
            break;
        }
    }
    end
}

fn is_forbidden_external_scheme(scheme: &str) -> bool {
    matches!(scheme, "javascript" | "data" | "vbscript" | "blob")
}

/// Validate an external terminal URI and return its normalized scheme.
pub fn terminal_external_uri_scheme(uri: &str) -> Result<String, String> {
    validate_external_uri(uri)
}

/// Validate an external URI's syntax independently of the configured allowlist.
/// Dangerous script/data schemes and `file:` (handled internally) are rejected.
fn validate_external_uri(uri: &str) -> Result<String, String> {
    let trimmed = uri.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_TERMINAL_URI_BYTES
        || trimmed
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err("The terminal link URI is empty, too long, or contains invalid whitespace or control characters".into());
    }
    let scheme = terminal_uri_scheme(trimmed)
        .ok_or_else(|| "The terminal link URI has an invalid scheme".to_string())?;
    if is_forbidden_external_scheme(&scheme) || scheme == "file" {
        return Err(format!(
            "Opening {scheme}: URIs externally is blocked for security reasons"
        ));
    }
    let rest = trimmed
        .split_once(':')
        .map(|(_, rest)| rest)
        .unwrap_or_default();
    let valid = match scheme.as_str() {
        "http" | "https" => rest.starts_with("//") && rest.len() > 2,
        "mailto" => {
            let address = rest.split('?').next().unwrap_or("");
            !address.is_empty() && address.contains('@') && !address.contains('/')
        }
        "tel" => {
            !rest.is_empty()
                && rest.chars().all(|ch| {
                    ch.is_ascii_digit() || matches!(ch, '+' | '-' | '.' | '(' | ')' | ';')
                })
        }
        _ => !rest.is_empty(),
    };
    if !valid {
        return Err(format!(
            "The terminal link URI does not match the {scheme}: scheme format"
        ));
    }
    Ok(scheme)
}

fn terminal_hyperlink_target(uri: &str) -> Option<TerminalLinkTarget> {
    let uri = uri.trim();
    let scheme = terminal_uri_scheme(uri)?;
    if scheme == "file" {
        if uri.len() > MAX_TERMINAL_URI_BYTES || uri.chars().any(char::is_control) {
            return None;
        }
        return file_uri_to_path(uri).map(|path| TerminalLinkTarget::File {
            path,
            line: None,
            column: None,
        });
    }
    validate_external_uri(uri)
        .ok()
        .map(|_| TerminalLinkTarget::Url(uri.to_string()))
}

fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri
        .strip_prefix("file://")
        .or_else(|| uri.strip_prefix("file:"))?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    let path_part = rest.split(['?', '#']).next().unwrap_or(rest);
    let decoded = percent_decode(path_part)?;
    if decoded.is_empty() {
        return None;
    }
    #[cfg(windows)]
    {
        let normalized = decoded
            .strip_prefix('/')
            .filter(|value| value.as_bytes().get(1) == Some(&b':'))
            .unwrap_or(&decoded);
        Some(PathBuf::from(normalized))
    }
    #[cfg(not(windows))]
    {
        Some(PathBuf::from(decoded))
    }
}

fn percent_decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return None;
            }
            let high = hex_value(bytes[index + 1])?;
            let low = hex_value(bytes[index + 2])?;
            decoded.push((high << 4) | low);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn parse_file_link_token(
    raw: &str,
    cwd: Option<&Path>,
) -> Option<(TerminalLinkTarget, usize, usize)> {
    let raw_chars: Vec<char> = raw.chars().collect();
    if raw_chars.is_empty() {
        return None;
    }
    let mut start = 0usize;
    while start < raw_chars.len()
        && matches!(raw_chars[start], '(' | '[' | '{' | '<' | '"' | '\'' | '`')
    {
        start += 1;
    }
    let mut end = raw_chars.len();
    while end > start
        && matches!(
            raw_chars[end - 1],
            '.' | ',' | ';' | ':' | '!' | '?' | ')' | ']' | '}' | '>' | '"' | '\'' | '`'
        )
    {
        end -= 1;
    }
    if end <= start {
        return None;
    }
    let token: String = raw_chars[start..end].iter().collect();
    if token.contains("://") || token.starts_with("--") {
        return None;
    }
    let mut base = token.as_str();
    let mut line = None;
    let mut column = None;
    let mut pieces = token.rsplitn(3, ':');
    if let (Some(last), Some(second), Some(rest)) = (pieces.next(), pieces.next(), pieces.next()) {
        if let (Ok(column_number), Ok(line_number)) = (last.parse::<u32>(), second.parse::<u32>()) {
            base = rest;
            line = Some(line_number.saturating_sub(1));
            column = Some(column_number.saturating_sub(1));
        }
    }
    if line.is_none() {
        if let Some((left, right)) = token.rsplit_once(':') {
            if let Ok(line_number) = right.parse::<u32>() {
                base = left;
                line = Some(line_number.saturating_sub(1));
            }
        }
    }
    let base = base.trim_end_matches(':');
    if base.is_empty() || base.starts_with("--") {
        return None;
    }
    let base_path = PathBuf::from(base);
    let resolved = if base_path.is_absolute() {
        base_path.clone()
    } else if let Some(cwd) = cwd {
        cwd.join(&base_path)
    } else {
        base_path.clone()
    };
    let has_path_separator = base.contains('/') || base.contains('\\');
    let has_file_extension = base_path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            (1..=10).contains(&extension.len())
                && extension.chars().all(|ch| ch.is_ascii_alphanumeric())
                && base.chars().any(|ch| ch.is_alphabetic())
        });
    if !(has_path_separator || has_file_extension || resolved.is_file()) {
        return None;
    }
    Some((
        TerminalLinkTarget::File {
            path: resolved,
            line,
            column,
        },
        start,
        raw_chars.len() - end,
    ))
}

/// Validate an external terminal URI and require its scheme to be present in
/// `terminal.integrated.allowedLinkSchemes`.
pub fn terminal_url_scheme_allowed(
    url: &str,
    policy: &TerminalLinkPolicy,
) -> Result<String, String> {
    let scheme = validate_external_uri(url)?;
    if !policy.allows(&scheme) {
        return Err(format!(
            "The terminal link scheme {scheme} is not allowed by terminal.integrated.allowedLinkSchemes"
        ));
    }
    Ok(scheme)
}

/// Open a URL with the platform's default protocol handler without a shell,
/// using the VS Code-compatible default terminal link scheme allowlist.
pub fn open_external_url(url: &str) -> Result<(), String> {
    open_external_url_with_policy(url, &TerminalLinkPolicy::default())
}

/// Open an allowlisted external URI with the platform protocol handler.
pub fn open_external_url_with_policy(url: &str, policy: &TerminalLinkPolicy) -> Result<(), String> {
    terminal_url_scheme_allowed(url, policy)?;
    let (command, args) = external_open_command(url);
    let mut child = std::process::Command::new(command)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|error| format!("Unable to start the system link handler: {error}"))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn external_open_command(target: &str) -> (&'static str, Vec<String>) {
    #[cfg(windows)]
    {
        (
            "rundll32.exe",
            vec!["url.dll,FileProtocolHandler".into(), target.to_string()],
        )
    }
    #[cfg(target_os = "macos")]
    {
        ("open", vec![target.to_string()])
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        ("xdg-open", vec![target.to_string()])
    }
}
/// Resolve a terminal working directory for a workspace root.
pub fn terminal_cwd(workspace_root: &Path) -> PathBuf {
    workspace_root.to_path_buf()
}

/// Encode pasted text for the PTY. In bracketed mode, strip any embedded end
/// marker so clipboard contents cannot terminate the paste early.
pub(super) fn terminal_paste_payload(text: &str, bracketed: bool) -> Vec<u8> {
    if !bracketed {
        return text.as_bytes().to_vec();
    }
    let mut sanitized = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(index) = rest.find("\x1b[201~") {
        sanitized.push_str(&rest[..index]);
        rest = &rest[index + "\x1b[201~".len()..];
    }
    sanitized.push_str(rest);
    let mut payload = Vec::with_capacity(sanitized.len() + 12);
    payload.extend_from_slice(b"\x1b[200~");
    payload.extend_from_slice(sanitized.as_bytes());
    payload.extend_from_slice(b"\x1b[201~");
    payload
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiple_terminals_keep_unique_labels_and_active_index() {
        let root = std::env::temp_dir();
        let mut manager = TerminalManager::new();
        let (first, first_result) = manager.spawn(Some(&root));
        assert_eq!(first, 0);
        assert!(first_result.is_ok(), "spawn error: {first_result:?}");
        let (second, second_result) = manager.spawn(Some(&root));
        assert_eq!(second, 1);
        assert!(second_result.is_ok(), "spawn error: {second_result:?}");
        assert_eq!(manager.len(), 2);
        assert_ne!(manager.instances()[0].label, manager.instances()[1].label);
        assert_eq!(manager.active_index(), 1);
        assert!(manager.activate(0));
        assert_eq!(manager.active_index(), 0);
        assert!(manager.close(1));
        assert_eq!(manager.len(), 1);
        assert_eq!(manager.active_index(), 0);
        assert!(manager.close(0));
        assert!(manager.is_empty());
    }

    #[test]
    fn inactive_terminal_is_still_polled() {
        let mut manager = TerminalManager::new();
        manager.push_emulator_for_test("one", TerminalEmulator::new(4, 20));
        manager.push_emulator_for_test("two", TerminalEmulator::new(4, 20));
        assert!(manager.activate(0));
        manager.active_mut().unwrap().emulator.process_text("first");
        assert!(manager.activate(1));
        assert_eq!(
            manager.instances()[0].emulator.screen_lines_text()[0],
            "first"
        );
    }
    #[test]
    fn detects_url_and_file_links_with_locations_and_trims_punctuation() {
        let mut manager = TerminalManager::new();
        manager.push_emulator_for_test("links", TerminalEmulator::new(3, 100));
        manager.active_mut().unwrap().cwd = Some(PathBuf::from("/repo"));
        manager
            .active_mut()
            .unwrap()
            .emulator
            .process_text("see (https://example.com/a?b=1) and src/main.rs:12:3.");
        let instance = manager.active().unwrap();
        let links = instance.links_in_row(0);
        assert_eq!(links.len(), 2, "links={links:?}");
        assert_eq!(
            links[0].target,
            TerminalLinkTarget::Url("https://example.com/a?b=1".into())
        );
        assert_eq!(
            links[1].target,
            TerminalLinkTarget::File {
                path: PathBuf::from("/repo").join("src").join("main.rs"),
                line: Some(11),
                column: Some(2),
            }
        );
        let first = &links[0].segments[0];
        let second = &links[1].segments[0];
        assert_eq!(
            instance.link_at(0, first.start_col).unwrap().target,
            links[0].target
        );
        assert_eq!(
            instance.link_at(0, second.end_col - 1).unwrap().target,
            links[1].target
        );
        let (command, args) = external_open_command("https://example.com");
        assert!(!command.is_empty());
        assert!(args.iter().any(|arg| arg == "https://example.com"));
    }

    #[test]
    fn detects_osc8_links_and_prefers_metadata_over_visible_text() {
        let mut manager = TerminalManager::new();
        manager.push_emulator_for_test("osc8", TerminalEmulator::new(4, 120));
        manager.active_mut().unwrap().emulator.process_text(
            "\x1b]8;id=docs;https://real.example/secret\x1b\\click here\x1b]8;;\x1b\\ and \x1b]8;;https://visible.example\x07https://shown.example\x1b]8;;\x07",
        );
        let instance = manager.active().unwrap();
        let links = instance.links_in_row(0);
        assert_eq!(links.len(), 2, "links={links:?}");
        assert_eq!(
            links[0].target,
            TerminalLinkTarget::Url("https://real.example/secret".into())
        );
        let first = &links[0].segments[0];
        assert_eq!((first.start_col, first.end_col), (0, 10));
        assert_eq!(
            links[1].target,
            TerminalLinkTarget::Url("https://visible.example".into())
        );
        assert!(links[1].segments[0].start_col >= 15);
        assert_eq!(
            instance.link_at(0, first.start_col).unwrap().target,
            links[0].target
        );
    }

    #[test]
    fn osc8_file_uri_opens_as_file_target() {
        let mut manager = TerminalManager::new();
        manager.push_emulator_for_test("osc8-file", TerminalEmulator::new(3, 100));
        let uri = if cfg!(windows) {
            "file:///C:/repo/My%20File.rs"
        } else {
            "file:///repo/My%20File.rs"
        };
        manager
            .active_mut()
            .unwrap()
            .emulator
            .process_text(&format!("\x1b]8;;{uri}\x1b\\file target\x1b]8;;\x1b\\"));
        let links = manager.active().unwrap().links_in_row(0);
        assert_eq!(links.len(), 1, "links={links:?}");
        match &links[0].target {
            TerminalLinkTarget::File { path, line, column } => {
                assert_eq!(
                    path.file_name().and_then(|name| name.to_str()),
                    Some("My File.rs")
                );
                assert_eq!(*line, None);
                assert_eq!(*column, None);
            }
            other => panic!("expected file target, got {other:?}"),
        }
    }

    #[test]
    fn osc8_unsupported_scheme_is_not_clickable_and_keeps_plain_text_links() {
        let mut manager = TerminalManager::new();
        manager.push_emulator_for_test("osc8-unsupported", TerminalEmulator::new(3, 120));
        manager.active_mut().unwrap().emulator.process_text(
            "\x1b]8;;javascript:alert(1)\x07click\x1b]8;;\x07 https://plain.example/path",
        );
        let instance = manager.active().unwrap();
        let links = instance.links_in_row(0);
        assert_eq!(links.len(), 1, "links={links:?}");
        assert_eq!(
            links[0].target,
            TerminalLinkTarget::Url("https://plain.example/path".into())
        );
    }

    #[test]
    fn mailto_links_support_osc8_and_plain_urls_with_address_validation() {
        let mut manager = TerminalManager::new();
        manager.push_emulator_for_test("mailto", TerminalEmulator::new(3, 140));
        manager.active_mut().unwrap().emulator.process_text(
            "\x1b]8;;mailto:support@example.com?subject=Hi\x07mail\x1b]8;;\x07 mailto:plain@example.com mailto:not-an-address",
        );
        let instance = manager.active().unwrap();
        let links = instance.links_in_row(0);
        assert_eq!(links.len(), 2, "links={links:?}");
        assert_eq!(
            links[0].target,
            TerminalLinkTarget::Url("mailto:support@example.com?subject=Hi".into())
        );
        assert_eq!(
            links[1].target,
            TerminalLinkTarget::Url("mailto:plain@example.com".into())
        );
        let (_, args) = external_open_command("mailto:plain@example.com");
        assert!(args.iter().any(|arg| arg == "mailto:plain@example.com"));
        assert!(open_external_url("javascript:alert(1)").is_err());
        assert!(open_external_url("ftp://example.com/file").is_err());
    }

    #[test]
    fn links_join_across_soft_wrapped_rows_and_respect_explicit_line_breaks() {
        let mut manager = TerminalManager::new();
        manager.push_emulator_for_test("wrap-explicit", TerminalEmulator::new(4, 8));
        manager
            .active_mut()
            .unwrap()
            .emulator
            .process_text("\x1b]8;;https://example.com/wrapped\x07abcdefghijklmnopq\x1b]8;;\x07");
        let instance = manager.active().unwrap();
        assert!(instance.row_wrapped(0));
        assert!(instance.row_wrapped(1));
        let left = instance.links_in_row(0);
        let middle = instance.links_in_row(1);
        let right = instance.links_in_row(2);
        assert_eq!(left.len(), 1, "left={left:?}");
        assert_eq!(middle, left);
        assert_eq!(right, left);
        assert_eq!(
            left[0]
                .segments
                .iter()
                .map(|segment| (segment.row, segment.start_col, segment.end_col))
                .collect::<Vec<_>>(),
            vec![(0, 0, 8), (1, 0, 8), (2, 0, 1)]
        );
        let target = left[0].target.clone();
        assert_eq!(instance.link_at(0, 7).unwrap().target, target);
        assert_eq!(instance.link_at(1, 0).unwrap().target, target);
        assert_eq!(instance.link_at(2, 0).unwrap().target, target);

        manager.push_emulator_for_test("wrap-url", TerminalEmulator::new(4, 8));
        manager
            .active_mut()
            .unwrap()
            .emulator
            .process_text("http://abcdefghijk");
        let instance = manager.active().unwrap();
        let links = instance.links_in_row(1);
        assert_eq!(links.len(), 1, "links={links:?}");
        assert_eq!(
            links[0].target,
            TerminalLinkTarget::Url("http://abcdefghijk".into())
        );
        assert_eq!(
            links[0]
                .segments
                .iter()
                .map(|segment| (segment.row, segment.start_col, segment.end_col))
                .collect::<Vec<_>>(),
            vec![(0, 0, 8), (1, 0, 8), (2, 0, 2)]
        );

        manager.push_emulator_for_test("non-wrapped", TerminalEmulator::new(4, 24));
        manager
            .active_mut()
            .unwrap()
            .emulator
            .process_text("https://a.test\r\nhttps://b.test");
        let instance = manager.active().unwrap();
        assert!(!instance.row_wrapped(0));
        assert_eq!(
            instance.links_in_row(0)[0].target,
            TerminalLinkTarget::Url("https://a.test".into())
        );
        assert_eq!(
            instance.links_in_row(1)[0].target,
            TerminalLinkTarget::Url("https://b.test".into())
        );
    }

    #[test]
    fn file_links_join_across_soft_wrap_and_keep_source_location() {
        let mut manager = TerminalManager::new();
        manager.push_emulator_for_test("wrap-file", TerminalEmulator::new(3, 8));
        manager.active_mut().unwrap().cwd = Some(PathBuf::from("/repo"));
        manager
            .active_mut()
            .unwrap()
            .emulator
            .process_text("src/main.rs:12:3");
        let instance = manager.active().unwrap();
        let links = instance.links_in_row(0);
        assert_eq!(links.len(), 1, "links={links:?}");
        assert_eq!(
            links[0].target,
            TerminalLinkTarget::File {
                path: PathBuf::from("/repo").join("src").join("main.rs"),
                line: Some(11),
                column: Some(2),
            }
        );
        assert_eq!(links[0].segments.len(), 2);
        assert_eq!(links[0].segments[0].row, 0);
        assert_eq!(links[0].segments[1].row, 1);
    }

    #[test]
    fn selection_copies_unicode_text_across_rows_and_clears_with_output_model() {
        let mut manager = TerminalManager::new();
        manager.push_emulator_for_test("select", TerminalEmulator::new(4, 20));
        manager
            .active_mut()
            .unwrap()
            .emulator
            .process_text("alpha beta\r\n中文 ok\r\ngamma\r\ndelta\r\n");
        manager.active_mut().unwrap().selection = Some(TerminalSelection {
            anchor: TerminalPoint { row: 0, col: 6 },
            focus: TerminalPoint { row: 1, col: 5 },
            dragging: false,
        });
        assert_eq!(manager.selection_text().as_deref(), Some("beta\n中文"));
        let instance = manager.active().unwrap();
        assert_eq!(instance.selection_range_for_row(0), Some((6, 20)));
        assert_eq!(instance.selection_range_for_row(1), Some((0, 5)));
        assert_eq!(instance.selection_range_for_row(2), None);

        // Reverse drag direction normalizes to the same text.
        manager.active_mut().unwrap().selection = Some(TerminalSelection {
            anchor: TerminalPoint { row: 1, col: 5 },
            focus: TerminalPoint { row: 0, col: 6 },
            dragging: false,
        });
        assert_eq!(manager.selection_text().as_deref(), Some("beta\n中文"));

        manager.clear_active();
        assert!(manager.selection_text().is_none());
        assert!(manager.active().unwrap().emulator.screen_lines_text()[0]
            .trim()
            .is_empty());
    }

    #[test]
    fn search_finds_case_insensitive_matches_in_scrollback_and_screen() {
        let mut manager = TerminalManager::new();
        manager.push_emulator_for_test("search", TerminalEmulator::new(3, 32));
        for index in 0..8 {
            manager
                .active_mut()
                .unwrap()
                .emulator
                .process_text(&format!("Line {index} Needle\r\n"));
        }
        manager.open_search_active();
        manager.active_mut().unwrap().search.query = "needle".into();
        manager.refresh_search_active(true);
        let instance = manager.active().unwrap();
        assert_eq!(instance.search.matches.len(), 8);
        assert_eq!(instance.search.current_match().unwrap().row, 0);
        assert!(instance.search.scroll_to_selected);
        let last_row = instance.rendered_row_count() - 1;
        assert!(instance.search.matches.iter().any(|item| item.row == 0));
        assert!(instance
            .search
            .matches
            .iter()
            .any(|item| item.row > instance.emulator.screen().len()));
        manager.active_mut().unwrap().selection = Some(TerminalSelection {
            anchor: TerminalPoint { row: 0, col: 0 },
            focus: TerminalPoint {
                row: last_row,
                col: 20,
            },
            dragging: false,
        });
        let copied = manager.selection_text().unwrap();
        assert!(copied.contains("Line 0 Needle"), "copied={copied:?}");
        assert!(copied.contains("Line 7 Needle"), "copied={copied:?}");

        assert!(manager.search_step_active(true));
        assert_eq!(manager.active().unwrap().search.selected, 1);
        assert!(manager.search_step_active(false));
        assert_eq!(manager.active().unwrap().search.selected, 0);
        manager.clear_search_scroll_flag();
        assert!(!manager.active().unwrap().search.scroll_to_selected);
        manager.close_search_active();
        assert!(!manager.active().unwrap().search.visible);
    }

    #[test]
    fn spawn_command_runs_debug_target_with_label_and_environment() {
        let mut manager = TerminalManager::new();
        let cwd = std::env::temp_dir();
        let mut env = std::collections::BTreeMap::new();
        env.insert("RUSTCODE_DAP_TEST".into(), "42".into());
        #[cfg(windows)]
        let (command, args) = (
            "cmd.exe",
            vec![
                "/C".to_string(),
                "echo debug-run-in-terminal-ok %RUSTCODE_DAP_TEST%".to_string(),
            ],
        );
        #[cfg(not(windows))]
        let (command, args) = (
            "/bin/sh",
            vec![
                "-c".to_string(),
                "echo debug-run-in-terminal-ok $RUSTCODE_DAP_TEST".to_string(),
            ],
        );
        let (_, result) =
            manager.spawn_command(Some("Debug target"), Some(&cwd), command, &args, &env);
        assert!(result.is_ok(), "spawn_command failed: {result:?}");
        assert_eq!(manager.active().unwrap().label, "Debug target");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        let mut output = String::new();
        while std::time::Instant::now() < deadline {
            manager.poll_all();
            output = manager
                .active()
                .unwrap()
                .emulator
                .screen_lines_text()
                .join("\n");
            if output.contains("debug-run-in-terminal-ok 42") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            output.contains("debug-run-in-terminal-ok 42"),
            "terminal output={output:?}"
        );
        manager.close(0);
    }
    #[test]
    fn terminal_link_policy_parses_defaults_nested_flat_and_validates_schemes() {
        let defaults = TerminalLinkPolicy::from_settings(&serde_json::json!({}));
        assert_eq!(defaults.schemes(), ["file", "http", "https", "mailto"]);
        assert!(defaults.allows("http"));
        assert!(defaults.allows("MAILTO:"));
        assert!(!defaults.allows("ftp"));
        assert!(!defaults.allows("javascript"));

        let flat = TerminalLinkPolicy::from_settings(&serde_json::json!({
            "terminal.integrated.allowedLinkSchemes": ["FTP:", " ssh ", "bad scheme", "http", "ftp"]
        }));
        assert_eq!(flat.schemes(), ["ftp", "http", "ssh"]);
        let nested = TerminalLinkPolicy::from_settings(&serde_json::json!({
            "terminal": { "integrated": { "allowedLinkSchemes": ["tel", "vscode-insiders"] } }
        }));
        assert_eq!(nested.schemes(), ["tel", "vscode-insiders"]);

        assert_eq!(
            normalize_terminal_scheme("vscode-insiders:").as_deref(),
            Some("vscode-insiders")
        );
        assert_eq!(
            normalize_terminal_scheme("a+b.c"),
            Some("a+b.c".to_string())
        );
        assert_eq!(normalize_terminal_scheme("1bad"), None);
        assert_eq!(normalize_terminal_scheme(""), None);
        assert_eq!(
            terminal_uri_scheme("CUSTOM://Service/Open"),
            Some("custom".into())
        );
    }

    #[test]
    fn generic_uri_schemes_are_detected_and_gated_by_policy() {
        let mut manager = TerminalManager::new();
        manager.push_emulator_for_test("uri-policy", TerminalEmulator::new(4, 260));
        manager.active_mut().unwrap().emulator.process_text(
            "\x1b]8;;ssh://host/path\x07remote\x1b]8;;\x07 ftp://example.com/a custom://service/open tel:+1-555-0100 mailto:a@b.test file:///tmp/demo \x1b]8;;javascript:alert(1)\x07bad\x1b]8;;\x07",
        );
        let links = manager.active().unwrap().links_in_row(0);
        let targets: Vec<_> = links.iter().map(|link| &link.target).collect();
        assert!(targets.contains(&&TerminalLinkTarget::Url("ssh://host/path".into())));
        assert!(targets.contains(&&TerminalLinkTarget::Url("ftp://example.com/a".into())));
        assert!(targets.contains(&&TerminalLinkTarget::Url("custom://service/open".into())));
        assert!(targets.contains(&&TerminalLinkTarget::Url("tel:+1-555-0100".into())));
        assert!(targets.contains(&&TerminalLinkTarget::Url("mailto:a@b.test".into())));
        assert!(targets.iter().any(|target| matches!(target, TerminalLinkTarget::File { path, .. } if path.ends_with("demo"))));
        assert!(!targets.iter().any(|target| matches!(target, TerminalLinkTarget::Url(url) if url.starts_with("javascript:"))));

        let defaults = TerminalLinkPolicy::default();
        assert_eq!(
            terminal_url_scheme_allowed("https://example.com/x", &defaults).unwrap(),
            "https"
        );
        assert!(terminal_url_scheme_allowed("ftp://example.com/a", &defaults).is_err());
        assert!(terminal_url_scheme_allowed("ssh://host/path", &defaults).is_err());
        let with_ftp = defaults.with_scheme("ftp").unwrap();
        assert_eq!(
            terminal_url_scheme_allowed("ftp://example.com/a", &with_ftp).unwrap(),
            "ftp"
        );
        assert!(terminal_url_scheme_allowed("ssh://host/path", &with_ftp).is_err());
        for blocked in [
            "javascript:alert(1)",
            "data:text/plain,hello",
            "file:///tmp/x",
            "https://example.com/space here",
        ] {
            assert!(
                terminal_url_scheme_allowed(blocked, &defaults).is_err(),
                "{blocked} must be rejected"
            );
        }
    }
    #[test]
    fn terminal_paste_encodes_bracketed_mode_and_neutralizes_embedded_terminator() {
        assert_eq!(terminal_paste_payload("echo hi\r", false), b"echo hi\r");
        assert_eq!(
            terminal_paste_payload("echo hi\r", true),
            b"\x1b[200~echo hi\r\x1b[201~"
        );
        let malicious = "a\x1b[201~b\x1b[201~c";
        let payload = terminal_paste_payload(malicious, true);
        assert_eq!(payload, b"\x1b[200~abc\x1b[201~");
        assert_eq!(
            payload
                .windows(b"\x1b[201~".len())
                .filter(|window| *window == b"\x1b[201~")
                .count(),
            1
        );
    }

    #[test]
    fn terminal_manager_tracks_application_cursor_and_focus_modes() {
        let mut manager = TerminalManager {
            instances: vec![TerminalInstance {
                id: 7,
                label: "test".into(),
                session: None,
                emulator: rc_terminal::TerminalEmulator::new(4, 30),
                error: None,
                exited: false,
                exit_code: None,
                cwd: None,
                probe_tail: Vec::new(),
                selection: None,
                search: TerminalSearchState::default(),
            }],
            active: 0,
            ..Default::default()
        };
        assert_eq!(manager.active_id(), Some(7));
        assert!(!manager.active_application_cursor_keys());
        manager.instances[0]
            .emulator
            .process(b"\x1b[?1h\x1b[?1004h");
        assert!(manager.active_application_cursor_keys());
        assert_eq!(manager.active_mouse_reporting_mode(), 0);
        assert_eq!(
            manager.active().unwrap().mouse_screen_coordinates(0, 4),
            Some((0, 4))
        );
        assert_eq!(
            manager.active().unwrap().mouse_screen_coordinates(4, 4),
            None
        );
        assert!(!manager.report_mouse_event(0, 0, 0, false, true, 0));
        assert!(!manager.send_focus_report(7, true));
    }
}
