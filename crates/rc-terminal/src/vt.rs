//! Stateful VT/ANSI terminal emulator for the integrated terminal.
//!
//! The emulator owns a fixed-size visible screen, scrollback history, cursor,
//! SGR style state and a streaming UTF-8 decoder. It focuses on the sequences
//! emitted by shells, Cargo, Git and ConPTY: C0 controls, CSI cursor/erase/
//! scroll commands, SGR 16/256/truecolor, OSC window titles, alternate screen.

use std::collections::{HashMap, VecDeque};

const MAX_HYPERLINKS: usize = 1024;

/// ANSI terminal color.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalColor {
    Indexed(u8),
    Rgb(u8, u8, u8),
}

/// Graphic rendition attached to cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CellStyle {
    pub fg: Option<TerminalColor>,
    pub bg: Option<TerminalColor>,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub inverse: bool,
}

/// One terminal grid cell. Continuation cells for wide glyphs have width 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cell {
    pub ch: char,
    pub style: CellStyle,
    pub width: u8,
    /// Interned OSC 8 hyperlink id, or zero for a plain cell.
    pub hyperlink: u16,
}

impl Default for Cell {
    fn default() -> Self {
        Self::blank()
    }
}

impl Cell {
    pub fn blank() -> Self {
        Self {
            ch: ' ',
            style: CellStyle::default(),
            width: 1,
            hyperlink: 0,
        }
    }

    pub fn blank_with_style(style: CellStyle) -> Self {
        Self {
            ch: ' ',
            style,
            width: 1,
            hyperlink: 0,
        }
    }

    fn has_content(&self) -> bool {
        self.width > 0 && !self.ch.is_whitespace()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParserState {
    Ground,
    Escape,
    Csi,
    Osc,
    OscEscape,
    Charset,
}

#[derive(Debug, Clone)]
struct SavedMainScreen {
    screen: Vec<Vec<Cell>>,
    wrapped: Vec<bool>,
    cursor: (usize, usize),
}

#[derive(Debug, Clone)]
struct HyperlinkEntry {
    uri: String,
}

/// VT screen and parser state.
#[derive(Debug, Clone)]
pub struct TerminalEmulator {
    rows: usize,
    cols: usize,
    scrollback_limit: usize,
    scrollback: VecDeque<Vec<Cell>>,
    scrollback_wrapped: VecDeque<bool>,
    screen: Vec<Vec<Cell>>,
    screen_wrapped: Vec<bool>,
    saved_main: Option<SavedMainScreen>,
    cursor_row: usize,
    cursor_col: usize,
    saved_cursor: Option<(usize, usize)>,
    style: CellStyle,
    insert_mode: bool,
    application_cursor_keys: bool,
    bracketed_paste: bool,
    focus_reporting: bool,
    mouse_x10: bool,
    mouse_normal: bool,
    mouse_button: bool,
    mouse_any: bool,
    mouse_sgr: bool,
    auto_wrap: bool,
    wrap_pending: bool,
    cursor_visible: bool,
    title: Option<String>,
    scroll_top: usize,
    scroll_bottom: usize,
    state: ParserState,
    csi_params: String,
    csi_private: Option<char>,
    osc_buffer: String,
    osc_overflow: bool,
    utf8_pending: Vec<u8>,
    active_hyperlink: u16,
    hyperlinks: Vec<HyperlinkEntry>,
    hyperlink_ids: HashMap<(String, String), u16>,
}

impl TerminalEmulator {
    pub fn new(rows: usize, cols: usize) -> Self {
        let rows = rows.max(1);
        let cols = cols.max(1);
        Self {
            rows,
            cols,
            scrollback_limit: 10_000,
            scrollback: VecDeque::new(),
            scrollback_wrapped: VecDeque::new(),
            screen: vec![blank_line(cols); rows],
            screen_wrapped: vec![false; rows],
            saved_main: None,
            cursor_row: 0,
            cursor_col: 0,
            saved_cursor: None,
            style: CellStyle::default(),
            insert_mode: false,
            application_cursor_keys: false,
            bracketed_paste: false,
            focus_reporting: false,
            mouse_x10: false,
            mouse_normal: false,
            mouse_button: false,
            mouse_any: false,
            mouse_sgr: false,
            auto_wrap: true,
            wrap_pending: false,
            cursor_visible: true,
            title: None,
            scroll_top: 0,
            scroll_bottom: rows - 1,
            state: ParserState::Ground,
            csi_params: String::new(),
            csi_private: None,
            osc_buffer: String::new(),
            osc_overflow: false,
            utf8_pending: Vec::new(),
            active_hyperlink: 0,
            hyperlinks: Vec::new(),
            hyperlink_ids: HashMap::new(),
        }
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    pub fn cols(&self) -> usize {
        self.cols
    }

    pub fn cursor(&self) -> (usize, usize) {
        (
            self.cursor_row,
            self.cursor_col.min(self.cols.saturating_sub(1)),
        )
    }

    pub fn cursor_visible(&self) -> bool {
        self.cursor_visible
    }

    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    pub fn is_alternate_screen(&self) -> bool {
        self.saved_main.is_some()
    }

    /// DECCKM (`CSI ? 1 h`): cursor keys emit SS3 (`ESC O A`-style) sequences.
    pub fn application_cursor_keys(&self) -> bool {
        self.application_cursor_keys
    }

    /// DEC private mode 2004: pasted text should be wrapped in `ESC[200~` /
    /// `ESC[201~` so shells and TUI editors can distinguish paste from typing.
    pub fn bracketed_paste_enabled(&self) -> bool {
        self.bracketed_paste
    }

    /// DEC private mode 1004: the application receives `ESC[I` / `ESC[O`
    /// when the terminal gains or loses focus.
    pub fn focus_reporting_enabled(&self) -> bool {
        self.focus_reporting
    }

    /// Highest-priority active mouse tracking mode: 0 (off), 9 (X10),
    /// 1000 (button press/release), 1002 (button-event drag) or 1003 (any motion).
    pub fn mouse_reporting_mode(&self) -> u16 {
        if self.mouse_any {
            1003
        } else if self.mouse_button {
            1002
        } else if self.mouse_normal {
            1000
        } else if self.mouse_x10 {
            9
        } else {
            0
        }
    }

    /// Whether SGR extended mouse coordinates (`CSI ? 1006 h`) are enabled.
    pub fn mouse_sgr_extended(&self) -> bool {
        self.mouse_sgr
    }

    /// Encode a cell-coordinate mouse event for the active tracking mode.
    ///
    /// `button` is 0/1/2 for left/middle/right, 3 for motion with no button,
    /// and 64..=67 for wheel up/down/left/right. `modifiers` is the xterm
    /// bitmask (4 Shift, 8 Alt, 16 Ctrl). Coordinates are zero-based cells.
    pub fn encode_mouse_report(
        &self,
        button: u8,
        motion: bool,
        pressed: bool,
        modifiers: u8,
        col: usize,
        row: usize,
    ) -> Option<Vec<u8>> {
        let mode = self.mouse_reporting_mode();
        if mode == 0 || modifiers & !0x1c != 0 {
            return None;
        }
        let wheel = matches!(button, 64..=67);
        if wheel {
            if motion || mode == 9 {
                return None;
            }
        } else {
            if button > 3 {
                return None;
            }
            if motion {
                let allowed = mode == 1003 || (mode == 1002 && pressed && button <= 2);
                if !allowed {
                    return None;
                }
            } else if !pressed && mode == 9 {
                return None;
            }
        }
        let modifiers = modifiers & 0x1c;
        let code = if motion {
            32u16 + u16::from(if button <= 2 { button } else { 3 }) + u16::from(modifiers)
        } else if !pressed && !self.mouse_sgr {
            3u16 + u16::from(modifiers)
        } else {
            u16::from(button) + u16::from(modifiers)
        };
        if self.mouse_sgr {
            let final_byte = if pressed || wheel || motion { 'M' } else { 'm' };
            return Some(
                format!(
                    "\x1b[<{code};{};{}{final_byte}",
                    col.saturating_add(1),
                    row.saturating_add(1)
                )
                .into_bytes(),
            );
        }
        // Legacy X10-compatible reports store coordinates in one byte (1..=223).
        if col >= 223 || row >= 223 {
            return None;
        }
        Some(vec![
            0x1b,
            b'[',
            b'M',
            (code.saturating_add(32)).min(255) as u8,
            (col.saturating_add(33)).min(255) as u8,
            (row.saturating_add(33)).min(255) as u8,
        ])
    }

    pub fn screen(&self) -> &[Vec<Cell>] {
        &self.screen
    }

    pub fn scrollback(&self) -> &VecDeque<Vec<Cell>> {
        &self.scrollback
    }

    /// Whether the visible screen row soft-wrapped into the next row.
    pub fn screen_row_wrapped(&self, row: usize) -> bool {
        self.screen_wrapped.get(row).copied().unwrap_or(false)
    }

    /// Whether a scrollback row soft-wrapped into the following row.
    pub fn scrollback_row_wrapped(&self, index: usize) -> bool {
        self.scrollback_wrapped.get(index).copied().unwrap_or(false)
    }

    /// Resolve an OSC 8 hyperlink id stored on cells.
    pub fn hyperlink_uri(&self, id: u16) -> Option<&str> {
        if id == 0 {
            return None;
        }
        self.hyperlinks
            .get(usize::from(id - 1))
            .map(|entry| entry.uri.as_str())
    }

    pub fn active_hyperlink(&self) -> u16 {
        self.active_hyperlink
    }

    pub fn set_scrollback_limit(&mut self, limit: usize) {
        self.scrollback_limit = limit;
        while self.scrollback.len() > limit {
            self.scrollback.pop_front();
            self.scrollback_wrapped.pop_front();
        }
    }

    pub fn screen_lines_text(&self) -> Vec<String> {
        self.screen.iter().map(|line| line_text(line)).collect()
    }

    pub fn scrollback_lines_text(&self) -> Vec<String> {
        self.scrollback.iter().map(|line| line_text(line)).collect()
    }

    /// Resize the visible screen. Existing cells are clipped/padded without reflow.
    pub fn resize(&mut self, rows: usize, cols: usize) {
        let rows = rows.max(1);
        let cols = cols.max(1);
        self.rows = rows;
        self.cols = cols;
        self.screen.resize_with(rows, || blank_line(cols));
        self.screen.truncate(rows);
        self.screen_wrapped.resize(rows, false);
        self.screen_wrapped.truncate(rows);
        for line in &mut self.screen {
            line.resize(cols, Cell::blank());
            line.truncate(cols);
        }
        for line in &mut self.scrollback {
            line.resize(cols, Cell::blank());
            line.truncate(cols);
        }
        self.cursor_row = self.cursor_row.min(rows - 1);
        self.cursor_col = self.cursor_col.min(cols - 1);
        self.scroll_top = 0;
        self.scroll_bottom = rows - 1;
        self.wrap_pending = false;
        self.saved_cursor = None;
    }

    /// Clear visible screen, scrollback and cursor state while preserving size.
    pub fn clear(&mut self) {
        self.screen = vec![blank_line(self.cols); self.rows];
        self.screen_wrapped = vec![false; self.rows];
        self.scrollback.clear();
        self.scrollback_wrapped.clear();
        self.saved_main = None;
        self.cursor_row = 0;
        self.cursor_col = 0;
        self.saved_cursor = None;
        self.style = CellStyle::default();
        self.insert_mode = false;
        self.application_cursor_keys = false;
        self.bracketed_paste = false;
        self.focus_reporting = false;
        self.mouse_x10 = false;
        self.mouse_normal = false;
        self.mouse_button = false;
        self.mouse_any = false;
        self.mouse_sgr = false;
        self.auto_wrap = true;
        self.wrap_pending = false;
        self.cursor_visible = true;
        self.scroll_top = 0;
        self.scroll_bottom = self.rows - 1;
        self.state = ParserState::Ground;
        self.csi_params.clear();
        self.csi_private = None;
        self.osc_buffer.clear();
        self.osc_overflow = false;
        self.utf8_pending.clear();
        self.active_hyperlink = 0;
        self.hyperlinks.clear();
        self.hyperlink_ids.clear();
    }

    pub fn reset(&mut self) {
        self.clear();
        self.title = None;
    }

    /// Feed an arbitrary byte chunk (UTF-8 may split across calls).
    pub fn process(&mut self, bytes: &[u8]) {
        self.utf8_pending.extend_from_slice(bytes);
        loop {
            let result = std::str::from_utf8(&self.utf8_pending);
            match result {
                Ok(text) => {
                    let owned = text.to_string();
                    self.utf8_pending.clear();
                    for ch in owned.chars() {
                        self.feed(ch);
                    }
                    break;
                }
                Err(error) => {
                    let valid = error.valid_up_to();
                    let error_len = error.error_len();
                    if valid > 0 {
                        let owned = String::from_utf8(self.utf8_pending[..valid].to_vec())
                            .expect("valid UTF-8 prefix");
                        self.utf8_pending.drain(..valid);
                        for ch in owned.chars() {
                            self.feed(ch);
                        }
                        continue;
                    }
                    match error_len {
                        None => break,
                        Some(length) => {
                            let skip = length.min(self.utf8_pending.len()).max(1);
                            self.utf8_pending.drain(..skip);
                            self.feed(char::REPLACEMENT_CHARACTER);
                        }
                    }
                }
            }
        }
    }

    pub fn process_text(&mut self, text: &str) {
        self.process(text.as_bytes());
    }

    fn feed(&mut self, ch: char) {
        match self.state {
            ParserState::Ground => self.feed_ground(ch),
            ParserState::Escape => self.feed_escape(ch),
            ParserState::Charset => {
                self.state = ParserState::Ground;
            }
            ParserState::Csi => self.feed_csi(ch),
            ParserState::Osc => self.feed_osc(ch),
            ParserState::OscEscape => {
                if ch == '\\' {
                    self.finish_osc();
                }
                self.state = ParserState::Ground;
            }
        }
    }

    fn feed_ground(&mut self, ch: char) {
        match ch {
            '\u{1b}' => self.state = ParserState::Escape,
            '\u{7}' | '\0' => {}
            '\u{8}' => {
                self.cursor_col = self.cursor_col.saturating_sub(1);
                self.wrap_pending = false;
            }
            '\t' => {
                let next = (self.cursor_col / 8 + 1) * 8;
                self.cursor_col = next.min(self.cols.saturating_sub(1));
                self.wrap_pending = false;
            }
            '\n' | '\u{b}' | '\u{c}' => self.line_feed(),
            '\r' => {
                self.cursor_col = 0;
                self.wrap_pending = false;
            }
            control if control < ' ' => {}
            printable => self.print_char(printable),
        }
    }

    fn feed_escape(&mut self, ch: char) {
        self.state = ParserState::Ground;
        match ch {
            '[' => {
                self.csi_params.clear();
                self.csi_private = None;
                self.state = ParserState::Csi;
            }
            ']' => {
                self.osc_buffer.clear();
                self.osc_overflow = false;
                self.state = ParserState::Osc;
            }
            '7' => self.save_cursor(),
            '8' => self.restore_cursor(),
            'D' => self.line_feed(),
            'E' => {
                self.cursor_col = 0;
                self.wrap_pending = false;
                self.line_feed();
            }
            'M' => self.reverse_index(),
            'c' => self.reset(),
            '(' | ')' | '*' | '+' => self.state = ParserState::Charset,
            _ => {}
        }
    }

    fn feed_csi(&mut self, ch: char) {
        if ('@'..='~').contains(&ch) {
            let params = std::mem::take(&mut self.csi_params);
            let private = self.csi_private.take();
            self.state = ParserState::Ground;
            self.handle_csi(private, &params, ch);
            return;
        }
        if ch == '\u{1b}' {
            self.state = ParserState::Escape;
            return;
        }
        if ch.is_ascii_digit() || matches!(ch, ';' | ':') {
            if self.csi_params.len() < 256 {
                self.csi_params.push(ch);
            }
        } else if self.csi_private.is_none() && matches!(ch, '?' | '>' | '<' | '!') {
            self.csi_private = Some(ch);
        }
        // Intermediates (space, quotes, etc.) are ignored; the final byte still fires.
    }

    fn feed_osc(&mut self, ch: char) {
        match ch {
            '\u{7}' => {
                self.finish_osc();
                self.state = ParserState::Ground;
            }
            '\u{1b}' => self.state = ParserState::OscEscape,
            _ => {
                if self.osc_buffer.len() + ch.len_utf8() <= 4096 {
                    self.osc_buffer.push(ch);
                } else {
                    self.osc_overflow = true;
                }
            }
        }
    }

    fn finish_osc(&mut self) {
        let raw = std::mem::take(&mut self.osc_buffer);
        let overflow = std::mem::take(&mut self.osc_overflow);
        if overflow {
            return;
        }
        if let Some((code, value)) = raw.split_once(';') {
            match code {
                "0" | "2" => {
                    let title: String = value.chars().take(256).collect();
                    self.title = Some(title);
                }
                "8" => self.handle_osc8(value),
                _ => {}
            }
        }
    }

    fn handle_osc8(&mut self, value: &str) {
        let Some((params, uri)) = value.split_once(';') else {
            self.active_hyperlink = 0;
            return;
        };
        if uri.is_empty() {
            self.active_hyperlink = 0;
            return;
        }
        let link_id = params
            .split(':')
            .find_map(|parameter| parameter.strip_prefix("id="))
            .unwrap_or("")
            .to_string();
        self.active_hyperlink = self.intern_hyperlink(link_id, uri);
    }

    fn intern_hyperlink(&mut self, id: String, uri: &str) -> u16 {
        let key = (id, uri.to_string());
        if let Some(existing) = self.hyperlink_ids.get(&key) {
            return *existing;
        }
        if self.hyperlinks.len() >= MAX_HYPERLINKS {
            return 0;
        }
        let next_id = (self.hyperlinks.len() + 1) as u16;
        self.hyperlinks.push(HyperlinkEntry { uri: key.1.clone() });
        self.hyperlink_ids.insert(key, next_id);
        next_id
    }

    fn print_char(&mut self, ch: char) {
        let width = char_width(ch);
        if width == 0 {
            return;
        }
        if self.wrap_pending && self.auto_wrap {
            self.mark_current_row_wrapped();
            self.cursor_col = 0;
            self.wrap_pending = false;
            self.line_feed();
        }
        if self.auto_wrap && self.cursor_col + width > self.cols {
            self.mark_current_row_wrapped();
            self.cursor_col = 0;
            self.wrap_pending = false;
            self.line_feed();
        }
        if self.cursor_row >= self.rows {
            self.cursor_row = self.rows - 1;
        }
        let col = self.cursor_col.min(self.cols - 1);
        let width = if width == 2 && col + 1 >= self.cols {
            1
        } else {
            width
        };
        if self.insert_mode {
            self.insert_chars(width);
        }
        self.clear_wide_conflicts(col, width);
        self.screen[self.cursor_row][col] = Cell {
            ch,
            style: self.style,
            width: width as u8,
            hyperlink: self.active_hyperlink,
        };
        if width == 2 && col + 1 < self.cols {
            self.screen[self.cursor_row][col + 1] = Cell {
                ch: ' ',
                style: self.style,
                width: 0,
                hyperlink: self.active_hyperlink,
            };
        }
        self.cursor_col += width;
        if self.cursor_col >= self.cols {
            self.cursor_col = self.cols;
            self.wrap_pending = self.auto_wrap;
        }
    }

    fn clear_wide_conflicts(&mut self, col: usize, width: usize) {
        let row = self.cursor_row;
        if let Some(cell) = self.screen[row].get(col).copied() {
            if cell.width == 0 && col > 0 {
                self.screen[row][col - 1] = Cell::blank();
            } else if cell.width == 2 && col + 1 < self.cols {
                self.screen[row][col + 1] = Cell::blank();
            }
        }
        if width == 2 && col + 1 < self.cols {
            if let Some(cell) = self.screen[row].get(col + 1).copied() {
                if cell.width == 2 && col + 2 < self.cols {
                    self.screen[row][col + 2] = Cell::blank();
                }
            }
        }
    }

    fn mark_current_row_wrapped(&mut self) {
        let row = self.cursor_row.min(self.rows - 1);
        if let Some(wrapped) = self.screen_wrapped.get_mut(row) {
            *wrapped = true;
        }
    }

    fn line_feed(&mut self) {
        self.wrap_pending = false;
        if self.cursor_row == self.scroll_bottom {
            self.scroll_up_region(1, true);
        } else if self.cursor_row + 1 < self.rows {
            self.cursor_row += 1;
        }
    }

    fn reverse_index(&mut self) {
        self.wrap_pending = false;
        if self.cursor_row == self.scroll_top {
            self.scroll_down_region(1);
        } else {
            self.cursor_row = self.cursor_row.saturating_sub(1);
        }
    }

    fn scroll_up_region(&mut self, count: usize, allow_scrollback: bool) {
        let top = self.scroll_top.min(self.rows - 1);
        let bottom = self.scroll_bottom.min(self.rows - 1).max(top);
        let count = count.max(1).min(bottom - top + 1);
        let full_screen = top == 0 && bottom + 1 == self.rows;
        for _ in 0..count {
            let removed = self.screen.remove(top);
            let removed_wrapped = if top < self.screen_wrapped.len() {
                self.screen_wrapped.remove(top)
            } else {
                false
            };
            if allow_scrollback && full_screen && self.saved_main.is_none() {
                self.push_scrollback(removed, removed_wrapped);
            }
            self.screen.insert(bottom, blank_line(self.cols));
            self.screen_wrapped
                .insert(bottom.min(self.screen_wrapped.len()), false);
        }
    }

    fn scroll_down_region(&mut self, count: usize) {
        let top = self.scroll_top.min(self.rows - 1);
        let bottom = self.scroll_bottom.min(self.rows - 1).max(top);
        let count = count.max(1).min(bottom - top + 1);
        for _ in 0..count {
            self.screen.remove(bottom);
            if bottom < self.screen_wrapped.len() {
                self.screen_wrapped.remove(bottom);
            }
            self.screen.insert(top, blank_line(self.cols));
            self.screen_wrapped
                .insert(top.min(self.screen_wrapped.len()), false);
        }
    }

    fn push_scrollback(&mut self, line: Vec<Cell>, wrapped: bool) {
        if self.scrollback_limit == 0 {
            return;
        }
        if !line.iter().any(Cell::has_content) && !self.scrollback.is_empty() {
            // Keep meaningful blank spacer lines, but avoid an unbounded tail
            // of blank lines produced by clearing the screen.
            if self
                .scrollback
                .back()
                .is_some_and(|last| !last.iter().any(Cell::has_content))
            {
                return;
            }
        }
        while self.scrollback.len() >= self.scrollback_limit {
            self.scrollback.pop_front();
            self.scrollback_wrapped.pop_front();
        }
        self.scrollback.push_back(line);
        self.scrollback_wrapped.push_back(wrapped);
    }

    fn save_cursor(&mut self) {
        self.saved_cursor = Some((self.cursor_row, self.cursor_col));
    }

    fn restore_cursor(&mut self) {
        if let Some((row, col)) = self.saved_cursor {
            self.cursor_row = row.min(self.rows - 1);
            self.cursor_col = col.min(self.cols);
            self.wrap_pending = false;
        }
    }
}

fn blank_line(cols: usize) -> Vec<Cell> {
    vec![Cell::blank(); cols]
}
impl TerminalEmulator {
    fn handle_csi(&mut self, private: Option<char>, params_text: &str, final_ch: char) {
        let params = parse_params(params_text);
        if private == Some('?') {
            for mode in &params {
                match mode {
                    1 => self.application_cursor_keys = final_ch == 'h',
                    7 => self.auto_wrap = final_ch == 'h',
                    9 => self.mouse_x10 = final_ch == 'h',
                    25 => self.cursor_visible = final_ch == 'h',
                    1000 => self.mouse_normal = final_ch == 'h',
                    1002 => self.mouse_button = final_ch == 'h',
                    1003 => self.mouse_any = final_ch == 'h',
                    1004 => self.focus_reporting = final_ch == 'h',
                    1006 => self.mouse_sgr = final_ch == 'h',
                    1048 => {
                        if final_ch == 'h' {
                            self.save_cursor();
                        } else if final_ch == 'l' {
                            self.restore_cursor();
                        }
                    }
                    2004 => self.bracketed_paste = final_ch == 'h',
                    47 | 1047 | 1049 => {
                        if final_ch == 'h' {
                            self.enter_alternate_screen();
                        } else if final_ch == 'l' {
                            self.leave_alternate_screen();
                        }
                    }
                    _ => {}
                }
            }
            return;
        }
        if private.is_some() {
            return;
        }
        let count = parameter(&params, 0, 1).max(1);
        match final_ch {
            'A' | 'k' => {
                self.cursor_row = self.cursor_row.saturating_sub(count);
                self.wrap_pending = false;
            }
            'B' | 'e' => {
                self.cursor_row = (self.cursor_row + count).min(self.rows - 1);
                self.wrap_pending = false;
            }
            'C' | 'a' => {
                self.cursor_col = (self.cursor_col + count).min(self.cols - 1);
                self.wrap_pending = false;
            }
            'D' => {
                self.cursor_col = self.cursor_col.saturating_sub(count);
                self.wrap_pending = false;
            }
            'E' => {
                self.cursor_row = (self.cursor_row + count).min(self.rows - 1);
                self.cursor_col = 0;
                self.wrap_pending = false;
            }
            'F' => {
                self.cursor_row = self.cursor_row.saturating_sub(count);
                self.cursor_col = 0;
                self.wrap_pending = false;
            }
            'G' | '`' => {
                self.cursor_col = parameter(&params, 0, 1)
                    .saturating_sub(1)
                    .min(self.cols - 1);
                self.wrap_pending = false;
            }
            'H' | 'f' => {
                self.cursor_row = parameter(&params, 0, 1)
                    .saturating_sub(1)
                    .min(self.rows - 1);
                self.cursor_col = parameter(&params, 1, 1)
                    .saturating_sub(1)
                    .min(self.cols - 1);
                self.wrap_pending = false;
            }
            'd' => {
                self.cursor_row = parameter(&params, 0, 1)
                    .saturating_sub(1)
                    .min(self.rows - 1);
                self.wrap_pending = false;
            }
            'J' => self.erase_display(params.first().copied().unwrap_or(0)),
            'K' => self.erase_line(params.first().copied().unwrap_or(0)),
            'm' => {
                if params.is_empty() {
                    self.style = CellStyle::default();
                } else {
                    self.apply_sgr(&params);
                }
            }
            's' => self.save_cursor(),
            'u' => self.restore_cursor(),
            'r' => {
                let top = parameter(&params, 0, 1)
                    .saturating_sub(1)
                    .min(self.rows - 1);
                let bottom = parameter(&params, 1, self.rows)
                    .saturating_sub(1)
                    .min(self.rows - 1);
                if top < bottom {
                    self.scroll_top = top;
                    self.scroll_bottom = bottom;
                    self.cursor_row = 0;
                    self.cursor_col = 0;
                    self.wrap_pending = false;
                }
            }
            '@' => self.insert_chars(count),
            'P' => self.delete_chars(count),
            'X' => self.erase_chars(count),
            'L' => self.insert_lines(count),
            'M' => self.delete_lines(count),
            'S' => self.scroll_up_region(count, false),
            'T' => self.scroll_down_region(count),
            'h' => {
                if params.contains(&4) {
                    self.insert_mode = true;
                }
            }
            'l' => {
                if params.contains(&4) {
                    self.insert_mode = false;
                }
            }
            'Z' => {
                for _ in 0..count {
                    if self.cursor_col == 0 {
                        break;
                    }
                    let col = self.cursor_col.min(self.cols - 1);
                    self.cursor_col = if col == 0 { 0 } else { ((col - 1) / 8) * 8 };
                }
                self.wrap_pending = false;
            }
            _ => {}
        }
    }

    fn enter_alternate_screen(&mut self) {
        if self.saved_main.is_some() {
            return;
        }
        let saved_screen =
            std::mem::replace(&mut self.screen, vec![blank_line(self.cols); self.rows]);
        let saved_wrapped = std::mem::replace(&mut self.screen_wrapped, vec![false; self.rows]);
        self.saved_main = Some(SavedMainScreen {
            screen: saved_screen,
            wrapped: saved_wrapped,
            cursor: (self.cursor_row, self.cursor_col),
        });
        self.cursor_row = 0;
        self.cursor_col = 0;
        self.active_hyperlink = 0;
        self.wrap_pending = false;
        self.scroll_top = 0;
        self.scroll_bottom = self.rows - 1;
    }

    fn leave_alternate_screen(&mut self) {
        let Some(saved) = self.saved_main.take() else {
            return;
        };
        self.screen = saved.screen;
        self.screen_wrapped = saved.wrapped;
        let (row, col) = saved.cursor;
        self.cursor_row = row.min(self.rows - 1);
        self.cursor_col = col.min(self.cols - 1);
        self.active_hyperlink = 0;
        self.wrap_pending = false;
        self.scroll_top = 0;
        self.scroll_bottom = self.rows - 1;
    }

    fn erase_cell(&self) -> Cell {
        Cell::blank_with_style(CellStyle {
            bg: self.style.bg,
            ..CellStyle::default()
        })
    }

    fn erase_display(&mut self, mode: usize) {
        self.wrap_pending = false;
        let blank = self.erase_cell();
        match mode {
            0 => {
                self.erase_line(0);
                for row in self.cursor_row + 1..self.rows {
                    self.screen[row].fill(blank);
                    self.screen_wrapped[row] = false;
                }
            }
            1 => {
                self.erase_line(1);
                for row in 0..self.cursor_row {
                    self.screen[row].fill(blank);
                    self.screen_wrapped[row] = false;
                }
            }
            2 => {
                for row in &mut self.screen {
                    row.fill(blank);
                }
                self.screen_wrapped.fill(false);
            }
            3 => {
                self.scrollback.clear();
                self.scrollback_wrapped.clear();
                for row in &mut self.screen {
                    row.fill(blank);
                }
                self.screen_wrapped.fill(false);
            }
            _ => {}
        }
    }

    fn erase_line(&mut self, mode: usize) {
        self.wrap_pending = false;
        let row = self.cursor_row;
        let col = self.cursor_col.min(self.cols - 1);
        let blank = self.erase_cell();
        match mode {
            0 => self.screen[row][col..].fill(blank),
            1 => self.screen[row][..=col].fill(blank),
            2 => self.screen[row].fill(blank),
            _ => {}
        }
        if mode <= 2 {
            self.screen_wrapped[row] = false;
        }
    }

    fn insert_chars(&mut self, count: usize) {
        self.wrap_pending = false;
        let row = self.cursor_row;
        let col = self.cursor_col.min(self.cols - 1);
        let count = count.max(1).min(self.cols - col);
        for index in (col + count..self.cols).rev() {
            self.screen[row][index] = self.screen[row][index - count];
        }
        let blank = self.erase_cell();
        for cell in &mut self.screen[row][col..col + count] {
            *cell = blank;
        }
    }

    fn delete_chars(&mut self, count: usize) {
        self.wrap_pending = false;
        let row = self.cursor_row;
        let col = self.cursor_col.min(self.cols - 1);
        let count = count.max(1).min(self.cols - col);
        let blank = self.erase_cell();
        for index in col..self.cols {
            self.screen[row][index] = if index + count < self.cols {
                self.screen[row][index + count]
            } else {
                blank
            };
        }
    }

    fn erase_chars(&mut self, count: usize) {
        self.wrap_pending = false;
        let row = self.cursor_row;
        let col = self.cursor_col.min(self.cols - 1);
        let count = count.max(1).min(self.cols - col);
        let blank = self.erase_cell();
        self.screen[row][col..col + count].fill(blank);
    }

    fn insert_lines(&mut self, count: usize) {
        self.wrap_pending = false;
        if self.cursor_row < self.scroll_top || self.cursor_row > self.scroll_bottom {
            return;
        }
        let count = count.max(1).min(self.scroll_bottom - self.cursor_row + 1);
        for _ in 0..count {
            self.screen.remove(self.scroll_bottom);
            if self.scroll_bottom < self.screen_wrapped.len() {
                self.screen_wrapped.remove(self.scroll_bottom);
            }
            self.screen.insert(self.cursor_row, blank_line(self.cols));
            self.screen_wrapped
                .insert(self.cursor_row.min(self.screen_wrapped.len()), false);
        }
    }

    fn delete_lines(&mut self, count: usize) {
        self.wrap_pending = false;
        if self.cursor_row < self.scroll_top || self.cursor_row > self.scroll_bottom {
            return;
        }
        let count = count.max(1).min(self.scroll_bottom - self.cursor_row + 1);
        for _ in 0..count {
            self.screen.remove(self.cursor_row);
            if self.cursor_row < self.screen_wrapped.len() {
                self.screen_wrapped.remove(self.cursor_row);
            }
            self.screen
                .insert(self.scroll_bottom, blank_line(self.cols));
            self.screen_wrapped
                .insert(self.scroll_bottom.min(self.screen_wrapped.len()), false);
        }
    }

    fn apply_sgr(&mut self, params: &[usize]) {
        let mut index = 0usize;
        while index < params.len() {
            match params[index] {
                0 => self.style = CellStyle::default(),
                1 => self.style.bold = true,
                2 => self.style.dim = true,
                3 => self.style.italic = true,
                4 => self.style.underline = true,
                7 => self.style.inverse = true,
                22 => {
                    self.style.bold = false;
                    self.style.dim = false;
                }
                23 => self.style.italic = false,
                24 => self.style.underline = false,
                27 => self.style.inverse = false,
                30..=37 => self.style.fg = Some(TerminalColor::Indexed((params[index] - 30) as u8)),
                38 => {
                    if let Some((color, last)) = extended_color(params, index + 1) {
                        self.style.fg = Some(color);
                        index = last + 1;
                        continue;
                    }
                }
                39 => self.style.fg = None,
                40..=47 => self.style.bg = Some(TerminalColor::Indexed((params[index] - 40) as u8)),
                48 => {
                    if let Some((color, last)) = extended_color(params, index + 1) {
                        self.style.bg = Some(color);
                        index = last + 1;
                        continue;
                    }
                }
                49 => self.style.bg = None,
                90..=97 => {
                    self.style.fg = Some(TerminalColor::Indexed((params[index] - 90 + 8) as u8))
                }
                100..=107 => {
                    self.style.bg = Some(TerminalColor::Indexed((params[index] - 100 + 8) as u8))
                }
                _ => {}
            }
            index += 1;
        }
    }
}

fn parse_params(text: &str) -> Vec<usize> {
    if text.is_empty() {
        return Vec::new();
    }
    text.split(';')
        .map(|part| part.parse::<usize>().unwrap_or(0))
        .collect()
}

fn parameter(params: &[usize], index: usize, default: usize) -> usize {
    match params.get(index).copied() {
        Some(0) | None => default,
        Some(value) => value,
    }
}

fn extended_color(params: &[usize], start: usize) -> Option<(TerminalColor, usize)> {
    let mode = *params.get(start)?;
    match mode {
        5 => {
            let value = (*params.get(start + 1)?).min(255) as u8;
            Some((TerminalColor::Indexed(value), start + 1))
        }
        2 => {
            let r = (*params.get(start + 1)?).min(255) as u8;
            let g = (*params.get(start + 2)?).min(255) as u8;
            let b = (*params.get(start + 3)?).min(255) as u8;
            Some((TerminalColor::Rgb(r, g, b), start + 3))
        }
        _ => None,
    }
}

/// Display width (0 combining, 2 wide CJK/emoji).
pub fn char_width(ch: char) -> usize {
    let value = ch as u32;
    if value == 0 || ch.is_control() {
        return 0;
    }
    if matches!(
        value,
        0x0300..=0x036F
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x20D0..=0x20FF
            | 0xFE00..=0xFE0F
            | 0xFE20..=0xFE2F
    ) {
        return 0;
    }
    if matches!(
        value,
        0x1100..=0x115F
            | 0x2329..=0x232A
            | 0x2E80..=0x303E
            | 0x3040..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F300..=0x1FAFF
            | 0x20000..=0x3FFFD
    ) {
        2
    } else {
        1
    }
}

/// Snapshot one cell row as trimmed plain text.
pub fn line_text(line: &[Cell]) -> String {
    let mut text = String::with_capacity(line.len());
    for cell in line {
        if cell.width > 0 {
            text.push(cell.ch);
        }
    }
    while text.ends_with(' ') {
        text.pop();
    }
    text
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_crlf_and_cursor_position() {
        let mut term = TerminalEmulator::new(3, 10);
        term.process(b"hello\r\nworld");
        let lines = term.screen_lines_text();
        assert_eq!(lines[0], "hello");
        assert_eq!(lines[1], "world");
        assert_eq!(lines[2], "");
        assert_eq!(term.cursor(), (1, 5));
    }

    #[test]
    fn streaming_utf8_and_wide_glyphs_respect_cell_width() {
        let mut term = TerminalEmulator::new(2, 5);
        term.process(&[0xE4, 0xB8]);
        term.process(&[0xAD]);
        assert_eq!(term.screen()[0][0].ch, '中');
        assert_eq!(term.screen()[0][0].width, 2);
        assert_eq!(term.screen()[0][1].width, 0);
        assert_eq!(term.cursor(), (0, 2));
        term.process_text("中中");
        let lines = term.screen_lines_text();
        assert_eq!(lines[0], "中中");
        assert_eq!(lines[1], "中");
    }

    #[test]
    fn sgr_supports_bold_ansi256_truecolor_and_reset() {
        let mut term = TerminalEmulator::new(2, 20);
        term.process_text("\x1b[1;31mred\x1b[38;5;196mX\x1b[48;2;1;2;3mY\x1b[0mZ");
        let row = &term.screen()[0];
        assert_eq!(row[0].style.fg, Some(TerminalColor::Indexed(1)));
        assert!(row[0].style.bold);
        assert_eq!(row[3].style.fg, Some(TerminalColor::Indexed(196)));
        assert_eq!(row[4].style.bg, Some(TerminalColor::Rgb(1, 2, 3)));
        assert_eq!(row[5].style, CellStyle::default());
    }

    #[test]
    fn cursor_position_erase_and_osc_title() {
        let mut term = TerminalEmulator::new(3, 12);
        term.process_text("\x1b]2;cargo run\x07abcde\r\n12345\x1b[1;2HX\x1b[K");
        assert_eq!(term.title(), Some("cargo run"));
        assert_eq!(term.screen_lines_text()[0], "aX");
        assert_eq!(term.screen_lines_text()[1], "12345");
        term.process_text("\x1b[2J\x1b[Hok");
        assert_eq!(term.screen_lines_text()[0], "ok");
    }

    #[test]
    fn scrolling_moves_top_lines_into_scrollback() {
        let mut term = TerminalEmulator::new(2, 8);
        term.process_text("one\r\ntwo\r\nthree\r\nfour");
        assert_eq!(term.scrollback_lines_text(), vec!["one", "two"]);
        assert_eq!(term.screen_lines_text(), vec!["three", "four"]);
    }

    #[test]
    fn alternate_screen_restores_primary_content() {
        let mut term = TerminalEmulator::new(3, 16);
        term.process_text("main\r\nprompt");
        term.process_text("\x1b[?1049h\x1b[2J\x1b[Halt screen");
        assert!(term.is_alternate_screen());
        assert_eq!(term.screen_lines_text()[0], "alt screen");
        term.process_text("\x1b[?1049l");
        assert!(!term.is_alternate_screen());
        assert_eq!(term.screen_lines_text()[0], "main");
        assert_eq!(term.screen_lines_text()[1], "prompt");
    }

    #[test]
    fn insert_delete_chars_and_lines_follow_vt_semantics() {
        let mut term = TerminalEmulator::new(3, 8);
        term.process_text("abcdef\x1b[1;2H\x1b[2@");
        assert_eq!(term.screen_lines_text()[0], "a  bcdef");
        term.process_text("\x1b[2P");
        assert_eq!(term.screen_lines_text()[0], "abcdef");
        term.process_text("\x1b[1;2H\x1b[2X");
        assert_eq!(term.screen_lines_text()[0], "a  def");
        term.process_text("\r\nsecond\x1b[1;1H\x1b[L");
        let lines = term.screen_lines_text();
        assert_eq!(lines[0], "");
        assert_eq!(lines[1], "a  def");
        assert_eq!(lines[2], "second");
    }

    #[test]
    fn splits_multibyte_characters_without_replacement() {
        let mut term = TerminalEmulator::new(1, 8);
        let bytes = "中文".as_bytes();
        for chunk in bytes.chunks(2) {
            term.process(chunk);
        }
        assert_eq!(term.screen_lines_text()[0], "中文");
    }

    #[test]
    fn osc8_attaches_hyperlinks_and_closes_with_bel_or_st() {
        let mut term = TerminalEmulator::new(2, 40);
        term.process_text(
            "\x1b]8;id=docs;https://example.com/docs\x1b\\Docs\x1b]8;;\x1b\\ \x1b]8;;https://rust-lang.org\x07Rust\x1b]8;;\x07!",
        );
        let row = &term.screen()[0];
        let docs_id = row[0].hyperlink;
        assert_ne!(docs_id, 0);
        assert_eq!(
            term.hyperlink_uri(docs_id),
            Some("https://example.com/docs")
        );
        assert!(row[..4].iter().all(|cell| cell.hyperlink == docs_id));
        assert_eq!(row[4].hyperlink, 0);
        let rust_id = row[5].hyperlink;
        assert_ne!(rust_id, 0);
        assert_ne!(rust_id, docs_id);
        assert_eq!(term.hyperlink_uri(rust_id), Some("https://rust-lang.org"));
        assert_eq!(row[9].hyperlink, 0);
        assert_eq!(term.active_hyperlink(), 0);
    }

    #[test]
    fn osc8_reuses_ids_across_lines_and_survives_scrollback() {
        let mut term = TerminalEmulator::new(2, 20);
        term.process_text(
            "\x1b]8;id=same;https://example.com\x07one\x1b]8;;\x07\r\n\x1b]8;id=same;https://example.com\x07two\x1b]8;;\x07\r\nthree\r\nfour",
        );
        assert_eq!(term.scrollback_lines_text(), vec!["one", "two"]);
        let first = term.scrollback()[0][0].hyperlink;
        let second = term.scrollback()[1][0].hyperlink;
        assert_ne!(first, 0);
        assert_eq!(first, second, "matching OSC 8 id/URI reuses interned link");
        assert_eq!(term.hyperlink_uri(first), Some("https://example.com"));
        assert_eq!(term.screen()[0][0].hyperlink, 0);
        assert_eq!(term.active_hyperlink(), 0);
    }

    #[test]
    fn osc8_wide_glyphs_share_link_and_oversized_sequence_is_ignored() {
        let mut term = TerminalEmulator::new(2, 20);
        term.process_text("\x1b]8;;https://example.com\x07中\x1b]8;;\x07");
        let id = term.screen()[0][0].hyperlink;
        assert_ne!(id, 0);
        assert_eq!(term.screen()[0][1].hyperlink, id);
        assert_eq!(term.screen()[0][1].width, 0);
        term.process_text("\r\n\x1b]8;;");
        let huge = "x".repeat(5000);
        term.process_text(&huge);
        term.process_text("\x07after");
        assert_eq!(term.screen()[1][0].hyperlink, 0);
        assert_eq!(term.screen_lines_text()[1], "after");
        assert_eq!(term.active_hyperlink(), 0);
    }

    #[test]
    fn soft_wrap_flags_follow_scrollback_alternate_screen_and_explicit_newlines() {
        let mut term = TerminalEmulator::new(3, 5);
        term.process_text("abcdefghijklmnop");
        assert_eq!(term.scrollback_lines_text(), vec!["abcde"]);
        assert_eq!(term.screen_lines_text(), vec!["fghij", "klmno", "p"]);
        assert!(term.scrollback_row_wrapped(0));
        assert!(term.screen_row_wrapped(0));
        assert!(term.screen_row_wrapped(1));
        assert!(!term.screen_row_wrapped(2));

        term.process_text("\x1b[?1049h");
        assert!(!term.screen_row_wrapped(0));
        term.process_text("\x1b[?1049l");
        assert!(term.screen_row_wrapped(0));

        term.process_text("\x1b[2J");
        assert!(!term.screen_row_wrapped(0));
        assert!(!term.screen_row_wrapped(1));

        let mut term = TerminalEmulator::new(2, 8);
        term.process_text("abc\r\ndef");
        assert!(!term.screen_row_wrapped(0));
        assert!(!term.screen_row_wrapped(1));
    }
    #[test]
    fn terminal_input_modes_follow_private_csi_sequences() {
        let mut terminal = TerminalEmulator::new(4, 40);
        assert!(!terminal.application_cursor_keys());
        assert!(!terminal.bracketed_paste_enabled());
        assert!(!terminal.focus_reporting_enabled());

        terminal.process(b"\x1b[?1;1004;2004h");
        assert!(terminal.application_cursor_keys());
        assert!(terminal.bracketed_paste_enabled());
        assert!(terminal.focus_reporting_enabled());

        terminal.process(b"\x1b[?2004l\x1b[?1l\x1b[?1004l");
        assert!(!terminal.application_cursor_keys());
        assert!(!terminal.bracketed_paste_enabled());
        assert!(!terminal.focus_reporting_enabled());

        terminal.process(b"\x1b[?1h\x1b[?1004h\x1b[?2004h");
        terminal.clear();
        assert!(!terminal.application_cursor_keys());
        assert!(!terminal.bracketed_paste_enabled());
        assert!(!terminal.focus_reporting_enabled());
    }
    #[test]
    fn mouse_reporting_encodes_sgr_legacy_motion_wheel_and_resets() {
        let mut terminal = TerminalEmulator::new(4, 40);
        assert_eq!(terminal.mouse_reporting_mode(), 0);
        assert_eq!(terminal.encode_mouse_report(0, false, true, 0, 0, 0), None);

        terminal.process(b"\x1b[?1000h");
        assert_eq!(terminal.mouse_reporting_mode(), 1000);
        assert_eq!(
            terminal.encode_mouse_report(0, false, true, 0, 0, 0),
            Some(b"\x1b[M\x20\x21\x21".to_vec())
        );
        assert_eq!(
            terminal.encode_mouse_report(0, false, false, 0, 0, 0),
            Some(b"\x1b[M\x23\x21\x21".to_vec())
        );
        assert_eq!(terminal.encode_mouse_report(0, true, true, 0, 0, 0), None);
        assert_eq!(
            terminal.encode_mouse_report(64, false, true, 0, 2, 1),
            Some(b"\x1b[M\x60\x23\x22".to_vec())
        );
        assert_eq!(
            terminal.encode_mouse_report(0, false, true, 0, 223, 0),
            None
        );

        terminal.process(b"\x1b[?1006h");
        assert!(terminal.mouse_sgr_extended());
        assert_eq!(
            terminal.encode_mouse_report(0, false, true, 16, 4, 2),
            Some(b"\x1b[<16;5;3M".to_vec())
        );
        assert_eq!(
            terminal.encode_mouse_report(0, false, false, 16, 4, 2),
            Some(b"\x1b[<16;5;3m".to_vec())
        );
        assert_eq!(
            terminal.encode_mouse_report(64, false, true, 0, 199, 99),
            Some(b"\x1b[<64;200;100M".to_vec())
        );

        terminal.process(b"\x1b[?1002h");
        assert_eq!(terminal.mouse_reporting_mode(), 1002);
        assert_eq!(
            terminal.encode_mouse_report(0, true, true, 0, 2, 1),
            Some(b"\x1b[<32;3;2M".to_vec())
        );
        assert_eq!(terminal.encode_mouse_report(0, true, false, 0, 2, 1), None);
        assert_eq!(terminal.encode_mouse_report(3, true, true, 0, 2, 1), None);

        terminal.process(b"\x1b[?1003h");
        assert_eq!(terminal.mouse_reporting_mode(), 1003);
        assert_eq!(
            terminal.encode_mouse_report(3, true, true, 4, 1, 0),
            Some(b"\x1b[<39;2;1M".to_vec())
        );

        terminal.process(b"\x1b[?1006l\x1b[?1003l\x1b[?1002l\x1b[?1000l\x1b[?9h");
        assert_eq!(terminal.mouse_reporting_mode(), 9);
        assert_eq!(
            terminal.encode_mouse_report(0, false, true, 0, 0, 0),
            Some(b"\x1b[M\x20\x21\x21".to_vec())
        );
        assert_eq!(terminal.encode_mouse_report(0, false, false, 0, 0, 0), None);
        terminal.clear();
        assert_eq!(terminal.mouse_reporting_mode(), 0);
        assert!(!terminal.mouse_sgr_extended());
    }
}
