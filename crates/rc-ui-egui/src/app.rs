//! egui 编辑器窗口（M1）：语法着色、虚拟化滚动、选区、撤销、保存与中文输入法。

use std::path::{Path, PathBuf};

use eframe::egui;
use egui::text::LayoutJob;
use egui::{Color32, FontId, RichText, Stroke, TextFormat};

use rc_core::{Edit, History, Merge, Point, TextBuffer, Transaction};
use rc_syntax::{engine_for, language_for_path, PlainEngine, SyntaxEngine};
use rc_ui::{EditorView, Theme};

/// 行高（逻辑像素）。
const LINE_HEIGHT: f32 = 22.0;
/// 字号。
const FONT_SIZE: f32 = 15.0;
/// 等宽字符近似宽度（egui 的 monospace 字体约为 0.6em）。
const CHAR_WIDTH: f32 = FONT_SIZE * 0.6;
/// 行号栏宽度。
const GUTTER_WIDTH: f32 = 56.0;

/// 内置命令表（id 与 VSCode 命名保持一致，便于后续接入扩展命令）。
const COMMANDS: &[(&str, &str)] = &[
    ("workbench.action.save", "保存文件"),
    ("edit.undo", "撤销"),
    ("edit.redo", "重做"),
    ("edit.selectAll", "全选"),
    ("edit.toggleComment", "切换行注释"),
    ("view.toggleLineNumbers", "显示/隐藏行号"),
    ("workbench.action.quit", "退出"),
];

/// 编辑器控件 id（用于焦点与 IME 归属）。
#[allow(deprecated)] // Id::new 仍是稳定来源；egui 0.38 的替代 API 尚在变动
fn editor_id() -> egui::Id {
    egui::Id::new("rustcode-editor")
}

/// 编辑器应用状态。
pub struct EditorApp {
    path: PathBuf,
    buffer: TextBuffer,
    history: History,
    view: EditorView,
    cursor: Point,
    /// 选区锚点（与 cursor 相同时表示无选区）。
    anchor: Point,
    /// 鼠标点击产生的待应用光标位置。
    pending_cursor: Option<Point>,
    /// 输入法组合中的预编辑文本。
    preedit: String,
    /// 光标行最后一次渲染的矩形（用于 IME 候选窗定位）。
    last_cursor_rect: Option<egui::Rect>,
    dirty: bool,
    status: String,
    /// 是否显示命令面板。
    palette_open: bool,
    /// 命令面板的过滤关键字。
    palette_query: String,
    /// 命令面板当前选中项。
    palette_selected: usize,
    /// 是否显示行号。
    show_line_numbers: bool,
}

impl EditorApp {
    /// 打开文件（不存在时创建空缓冲）。
    pub fn new(path: PathBuf) -> Self {
        let buffer = TextBuffer::load(&path).unwrap_or_else(|_| TextBuffer::from_str(""));
        let view = build_view(&buffer, &path);

        Self {
            path,
            buffer,
            history: History::new(),
            view,
            cursor: Point::ZERO,
            anchor: Point::ZERO,
            pending_cursor: None,
            preedit: String::new(),
            last_cursor_rect: None,
            dirty: false,
            status: String::from("就绪"),
            palette_open: false,
            palette_query: String::new(),
            palette_selected: 0,
            show_line_numbers: true,
        }
    }

    /// 当前路径。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 是否有未保存修改。
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// 文本区左侧偏移（行号栏隐藏时为 0）。
    fn text_x_offset(&self) -> f32 {
        if self.show_line_numbers {
            GUTTER_WIDTH
        } else {
            8.0
        }
    }

    /// 是否存在选区。
    fn has_selection(&self) -> bool {
        self.anchor != self.cursor
    }

    /// 选区的字符区间（无选区时返回 `None`）。
    fn selection_offsets(&self) -> Option<(usize, usize)> {
        if !self.has_selection() {
            return None;
        }
        let a = self.buffer.point_to_char(self.anchor);
        let b = self.buffer.point_to_char(self.cursor);
        Some((a.min(b), a.max(b)))
    }

    /// 选区在某一行的列区间 `[start, end)`。
    fn selection_columns_for_line(&self, line: usize) -> Option<(usize, usize)> {
        if !self.has_selection() {
            return None;
        }
        let (start, end) = (self.anchor.min(self.cursor), self.anchor.max(self.cursor));
        let first = start.line as usize;
        let last = end.line as usize;
        if line < first || line > last {
            return None;
        }

        let len = self.buffer.line_text(line).chars().count();
        let start_col = if line == first {
            (start.column as usize).min(len)
        } else {
            0
        };
        let end_col = if line == last {
            (end.column as usize).min(len)
        } else {
            len
        };
        (end_col > start_col).then_some((start_col, end_col))
    }

    /// 重新解析并刷新视图（每次编辑后调用；后续改为增量解析）。
    fn refresh_view(&mut self) {
        let document = parse_document(&self.buffer, &self.path);
        self.view.set_document(self.buffer.snapshot(), document);
    }

    /// 在光标处插入文本；若有选区则先替换选区（单事务，可一次撤销）。
    fn insert_text(&mut self, text: &str) {
        let (start, end) = self.selection_offsets().unwrap_or_else(|| {
            let offset = self.buffer.point_to_char(self.cursor);
            (offset, offset)
        });

        let mut edits = Vec::new();
        // 注意顺序：apply_to 按逆序应用，因此先插入后删除，
        // 实际执行时是「删除选区 → 插入文本」。
        edits.push(Edit::insert(start, text));
        if end > start {
            let old = self.buffer.text_range(start..end);
            edits.push(Edit::delete(start, end, old));
        }

        let tx = Transaction::from_edits(edits);
        self.buffer.apply(&tx);
        self.history.push(tx, Merge::None);

        let point = self.buffer.char_to_point(start + text.chars().count());
        self.cursor = point;
        self.anchor = point;
        self.dirty = true;
        self.view.set_cursor(point);
        self.status = format!("输入 {} 字符", text.chars().count());
        self.refresh_view();
    }

    /// 插入成对括号/引号，并把光标放在中间。
    fn insert_pair(&mut self, open: char, close: char) {
        let text = format!("{open}{close}");
        self.insert_text(&text);
        self.cursor.column = self.cursor.column.saturating_sub(1);
        self.anchor = self.cursor;
        self.view.set_cursor(self.cursor);
        self.status = format!("自动配对 {open}{close}");
    }

    /// 删除选区内容。
    fn delete_selection(&mut self) -> bool {
        let Some((start, end)) = self.selection_offsets() else {
            return false;
        };
        if start == end {
            return false;
        }

        let old = self.buffer.text_range(start..end);
        let tx = Transaction::delete(start, end, old);
        self.buffer.apply(&tx);
        self.history.push(tx, Merge::None);

        let point = self.buffer.char_to_point(start);
        self.cursor = point;
        self.anchor = point;
        self.dirty = true;
        self.view.set_cursor(point);
        self.status = "删除选区".into();
        self.refresh_view();
        true
    }

    /// 退格删除光标前一个字符。
    fn backspace(&mut self) {
        if self.delete_selection() {
            return;
        }
        let offset = self.buffer.point_to_char(self.cursor);
        if offset == 0 {
            return;
        }
        let start = offset - 1;
        let tx = self.buffer.delete(start..offset);
        self.history.push(tx, Merge::None);
        let point = self.buffer.char_to_point(start);
        self.cursor = point;
        self.anchor = point;
        self.dirty = true;
        self.view.set_cursor(point);
        self.status = "删除".into();
        self.refresh_view();
    }

    /// 删除光标处字符。
    fn delete_forward(&mut self) {
        if self.delete_selection() {
            return;
        }
        let offset = self.buffer.point_to_char(self.cursor);
        if offset >= self.buffer.len_chars() {
            return;
        }
        let tx = self.buffer.delete(offset..offset + 1);
        self.history.push(tx, Merge::None);
        self.dirty = true;
        self.status = "删除".into();
        self.refresh_view();
    }

    /// 移动光标；`extend` 为 true 时扩展选区（Shift 组合键）。
    fn move_cursor(&mut self, dc: i32, dl: i32, extend: bool) {
        let last_line = self.buffer.len_lines().saturating_sub(1) as i32;
        let line = ((self.cursor.line as i32) + dl).clamp(0, last_line) as u32;
        let text = self.buffer.line_text(line as usize);
        let max_col = text.chars().count() as i32;

        let col = if dc == 0 {
            self.cursor.column as i32
        } else {
            ((self.cursor.column as i32) + dc).clamp(0, max_col)
        };

        self.cursor = Point::new(line, col.max(0) as u32);
        if !extend {
            self.anchor = self.cursor;
        }
        self.view.set_cursor(self.cursor);
        self.status = format!(
            "光标 {}{}",
            self.cursor,
            if extend { "（选区）" } else { "" }
        );
    }

    /// 全选。
    fn select_all(&mut self) {
        self.anchor = Point::ZERO;
        let last = self.buffer.len_lines().saturating_sub(1);
        self.cursor = Point::new(
            last as u32,
            self.buffer.line_text(last).chars().count() as u32,
        );
        self.view.set_cursor(self.cursor);
        self.status = "全选".into();
    }

    /// 撤销后把光标放到被撤销编辑的起点。
    fn cursor_after_undo(&self, tx: &Transaction) -> Point {
        tx.edits
            .first()
            .map(|e| self.buffer.char_to_point(e.start))
            .unwrap_or(self.cursor)
    }

    /// 重做后把光标放到编辑终点。
    fn cursor_after_redo(&self, tx: &Transaction) -> Point {
        tx.edits
            .last()
            .map(|e| {
                self.buffer
                    .char_to_point(e.start + e.new_text.chars().count())
            })
            .unwrap_or(self.cursor)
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

    /// 执行一条内置命令。
    fn execute_command(&mut self, id: &str, ctx: &egui::Context) {
        match id {
            "workbench.action.save" => self.save(),
            "edit.undo" => {
                if let Some(tx) = self.history.undo(&mut self.buffer) {
                    self.cursor = self.cursor_after_undo(&tx);
                    self.anchor = self.cursor;
                    self.dirty = true;
                    self.refresh_view();
                }
            }
            "edit.redo" => {
                if let Some(tx) = self.history.redo(&mut self.buffer) {
                    self.cursor = self.cursor_after_redo(&tx);
                    self.anchor = self.cursor;
                    self.dirty = true;
                    self.refresh_view();
                }
            }
            "edit.selectAll" => self.select_all(),
            "edit.toggleComment" => {
                let (start, end) = self.selection_offsets().unwrap_or_else(|| {
                    let line = self.cursor.line as usize;
                    (
                        self.buffer.line_to_char(line),
                        self.buffer.line_to_char(line + 1),
                    )
                });
                let tx = self.buffer.toggle_line_comments(start..end, "//");
                self.history.push(tx, Merge::None);
                self.dirty = true;
                self.status = "切换行注释".into();
                self.refresh_view();
            }
            "view.toggleLineNumbers" => self.show_line_numbers = !self.show_line_numbers,
            "workbench.action.quit" => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            other => self.status = format!("未知命令: {other}"),
        }
    }

    /// 处理键盘与输入法事件。
    fn handle_input(&mut self, ctx: &egui::Context) {
        let events = ctx.input(|i| i.events.clone());

        // 命令面板打开时：只处理面板导航，避免按键同时写入缓冲区
        if self.palette_open {
            for event in &events {
                if let egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } = event
                {
                    if modifiers.ctrl || modifiers.command {
                        continue;
                    }
                    match key {
                        egui::Key::Escape => self.palette_open = false,
                        egui::Key::ArrowDown => {
                            self.palette_selected = self.palette_selected.saturating_add(1);
                        }
                        egui::Key::ArrowUp => {
                            self.palette_selected = self.palette_selected.saturating_sub(1);
                        }
                        egui::Key::Enter => {
                            let commands = filtered_commands(&self.palette_query);
                            if let Some((id, _)) = commands.get(self.palette_selected) {
                                let id = *id;
                                self.palette_open = false;
                                self.execute_command(id, ctx);
                            }
                        }
                        _ => {}
                    }
                }
            }
            return;
        }
        for event in events {
            match event {
                egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } => {
                    let shift = modifiers.shift;

                    // 组合键命令
                    if modifiers.ctrl || modifiers.command {
                        match key {
                            egui::Key::S => self.save(),
                            egui::Key::Z => {
                                if let Some(tx) = self.history.undo(&mut self.buffer) {
                                    self.cursor = self.cursor_after_undo(&tx);
                                    self.anchor = self.cursor;
                                    self.dirty = true;
                                    self.refresh_view();
                                }
                            }
                            egui::Key::Y => {
                                if let Some(tx) = self.history.redo(&mut self.buffer) {
                                    self.cursor = self.cursor_after_redo(&tx);
                                    self.anchor = self.cursor;
                                    self.dirty = true;
                                    self.refresh_view();
                                }
                            }
                            egui::Key::A => self.select_all(),
                            egui::Key::P if modifiers.shift => {
                                self.palette_open = true;
                                self.palette_query.clear();
                                self.palette_selected = 0;
                            }
                            egui::Key::Q => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                            _ => {}
                        }
                        continue;
                    }

                    match key {
                        egui::Key::ArrowUp => self.move_cursor(0, -1, shift),
                        egui::Key::ArrowDown => self.move_cursor(0, 1, shift),
                        egui::Key::ArrowLeft => self.move_cursor(-1, 0, shift),
                        egui::Key::ArrowRight => self.move_cursor(1, 0, shift),
                        egui::Key::PageUp => self.move_cursor(0, -20, shift),
                        egui::Key::PageDown => self.move_cursor(0, 20, shift),
                        egui::Key::Home => {
                            self.cursor.column = 0;
                            if !shift {
                                self.anchor = self.cursor;
                            }
                            self.view.set_cursor(self.cursor);
                        }
                        egui::Key::End => {
                            let line = self.cursor.line as usize;
                            self.cursor.column = self.buffer.line_text(line).chars().count() as u32;
                            if !shift {
                                self.anchor = self.cursor;
                            }
                            self.view.set_cursor(self.cursor);
                        }
                        egui::Key::Backspace => self.backspace(),
                        egui::Key::Delete => self.delete_forward(),
                        egui::Key::Enter => {
                            let indent = self
                                .buffer
                                .indent_for_newline(self.cursor.line as usize, "    ");
                            let text = format!("{}{}", self.buffer.newline(), indent);
                            self.insert_text(&text);
                        }
                        egui::Key::Tab => self.insert_text("    "),
                        egui::Key::Space => self.insert_text(" "),
                        _ => {
                            if let Some(ch) = key_to_char(key, shift) {
                                match ch {
                                    '(' => self.insert_pair('(', ')'),
                                    '[' => self.insert_pair('[', ']'),
                                    '{' => self.insert_pair('{', '}'),
                                    '"' => self.insert_pair('"', '"'),
                                    '\'' => self.insert_pair('\'', '\''),
                                    other => {
                                        let mut s = String::new();
                                        s.push(other);
                                        self.insert_text(&s);
                                    }
                                }
                            }
                        }
                    }
                }
                egui::Event::Ime(ime) => self.handle_ime(ime),
                _ => {}
            }
        }
    }

    /// 保存文件。
    fn save(&mut self) {
        match self.buffer.save(&self.path) {
            Ok(()) => {
                self.dirty = false;
                self.status = format!("已保存 {}", self.path.display());
            }
            Err(e) => self.status = format!("保存失败: {e}"),
        }
    }

    /// 渲染单行：选区背景、行号、语法着色文本、光标行高亮。
    #[allow(deprecated)]
    fn render_line(&mut self, ui: &mut egui::Ui, index: usize) {
        let theme = self.view.theme().clone();
        let line = self.view.render_line(index);

        let rect = ui.available_rect_before_wrap();
        if line.is_cursor_line {
            self.last_cursor_rect = Some(rect);
            ui.painter().rect_filled(
                rect,
                egui::CornerRadius::ZERO,
                theme.cursor_line_bg.into_color32(),
            );
        }

        // 选区背景
        if let Some((start_col, end_col)) = self.selection_columns_for_line(index) {
            let x = rect.left() + self.text_x_offset() + start_col as f32 * CHAR_WIDTH;
            let w = (end_col - start_col) as f32 * CHAR_WIDTH;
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

        // 鼠标点击定位：把点击位置换算为字符列
        let response = ui.interact(
            rect,
            egui::Id::new(("editor-line", index)),
            egui::Sense::click(),
        );
        if response.clicked() {
            if let Some(pos) = response.interact_pointer_pos() {
                let text_x = pos.x - rect.left() - self.text_x_offset();
                let max_col = line.text().chars().count() as u32;
                let col = ((text_x / CHAR_WIDTH).max(0.0) as u32).min(max_col);
                self.pending_cursor = Some(Point::new(index as u32, col));
            }
        }

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.set_height(LINE_HEIGHT);

            ui.add_space(8.0);
            if self.show_line_numbers {
                ui.label(
                    RichText::new(format!("{}", line.number))
                        .monospace()
                        .size(FONT_SIZE)
                        .color(theme.gutter_fg.into_color32()),
                );
                ui.add_space(GUTTER_WIDTH - 8.0 - 24.0);
            }

            let job = if !self.preedit.is_empty() && self.cursor.line as usize == index {
                build_preedit_job(&line, &self.preedit, self.cursor, &theme)
            } else {
                build_line_job(&line, &theme)
            };
            ui.label(job);
        });
    }
}

/// 把一行的样式片段拼成一个 `LayoutJob`（单控件渲染，保持等宽对齐）。
fn build_line_job(line: &rc_ui::Line, theme: &Theme) -> LayoutJob {
    let mut job = LayoutJob::default();
    let normal = TextFormat {
        font_id: FontId::monospace(FONT_SIZE),
        color: theme.default_fg.into_color32(),
        ..Default::default()
    };

    for span in &line.spans {
        let color = span.style.fg.unwrap_or(theme.default_fg).into_color32();
        job.append(
            &span.text,
            0.0,
            TextFormat {
                font_id: FontId::monospace(FONT_SIZE),
                color,
                ..Default::default()
            },
        );
    }
    if line.spans.is_empty() {
        job.append(" ", 0.0, normal);
    }
    job
}

/// 构造带输入法预编辑文本的行（组合期显示下划线，不写入缓冲）。
fn build_preedit_job(line: &rc_ui::Line, preedit: &str, cursor: Point, theme: &Theme) -> LayoutJob {
    let text = line.text();
    let col = (cursor.column as usize).min(text.chars().count());
    let prefix: String = text.chars().take(col).collect();
    let suffix: String = text.chars().skip(col).collect();

    let mut job = LayoutJob::default();
    let normal = TextFormat {
        font_id: FontId::monospace(FONT_SIZE),
        color: theme.default_fg.into_color32(),
        ..Default::default()
    };
    let composing = TextFormat {
        font_id: FontId::monospace(FONT_SIZE),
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

        // 没有其他控件持有焦点时，把焦点交给编辑器（IME 归属依赖焦点）。
        if ctx.memory(|m| m.focused().is_none()) {
            ctx.memory_mut(|m| m.request_focus(editor_id()));
        }

        self.handle_input(&ctx);

        let theme = self.view.theme().clone();
        ui.painter().rect_filled(
            ui.max_rect(),
            egui::CornerRadius::ZERO,
            theme.editor_bg.into_color32(),
        );

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show_rows(ui, LINE_HEIGHT, self.view.line_count(), |ui, range| {
                        for index in range {
                            self.render_line(ui, index);
                        }
                    });

                if let Some(cursor) = self.pending_cursor.take() {
                    self.cursor = cursor;
                    self.anchor = cursor;
                    self.view.set_cursor(cursor);
                    self.status = format!("光标 {cursor}");
                }

                // 状态栏
                ui.separator();
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    let selection = if self.has_selection() {
                        "  ·  有选区"
                    } else {
                        ""
                    };
                    ui.label(
                        RichText::new(format!(
                            "{}  ·  行 {}, 列 {}  ·  {}{}",
                            self.path.display(),
                            self.cursor.line + 1,
                            self.cursor.column + 1,
                            if self.dirty { "未保存" } else { "已保存" },
                            selection
                        ))
                        .monospace()
                        .size(12.0)
                        .color(theme.gutter_fg.into_color32()),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(&self.status)
                                .monospace()
                                .size(12.0)
                                .color(theme.gutter_fg.into_color32()),
                        );
                    });
                });
            });

        // 命令面板
        if self.palette_open {
            let selected = self.palette_selected;
            let mut action: Option<&'static str> = None;

            egui::Window::new("命令面板")
                .collapsible(false)
                .resizable(false)
                .default_width(520.0)
                .anchor(egui::Align2::CENTER_TOP, [0.0, 40.0])
                .show(&ctx, |ui| {
                    let response = ui.add(
                        egui::TextEdit::singleline(&mut self.palette_query)
                            .desired_width(f32::INFINITY)
                            .font(egui::FontId::proportional(16.0))
                            .hint_text("输入命令名或 id…"),
                    );
                    response.request_focus();

                    let commands = filtered_commands(&self.palette_query.clone());
                    let current = selected.min(commands.len().saturating_sub(1));
                    egui::ScrollArea::vertical()
                        .max_height(300.0)
                        .show(ui, |ui| {
                            for (index, (id, title)) in commands.iter().enumerate() {
                                let label = format!("{title}    {id}");
                                if ui.selectable_label(index == current, label).clicked() {
                                    action = Some(id);
                                }
                            }
                        });
                    if commands.is_empty() {
                        ui.label("无匹配命令");
                    }
                });

            if let Some(id) = action {
                self.palette_open = false;
                self.execute_command(id, &ctx);
            }
        }

        // 告知系统输入法候选窗的位置（仅当编辑器持有焦点时）
        if ctx.memory(|m| m.has_focus(editor_id())) {
            let area = self.last_cursor_rect.unwrap_or(ui.max_rect());
            let cursor_rect = egui::Rect::from_min_size(
                egui::pos2(
                    area.left() + self.text_x_offset() + self.cursor.column as f32 * CHAR_WIDTH,
                    area.top(),
                ),
                egui::vec2(2.0, LINE_HEIGHT),
            );
            ctx.output_mut(|o| {
                o.ime = Some(egui::output::IMEOutput {
                    purpose: egui::IMEPurpose::Normal,
                    rect: area,
                    cursor_rect,
                    should_interrupt_composition: false,
                });
            });
        }
    }
}

/// 按关键字过滤命令（匹配 id 或中文标题）。
fn filtered_commands(query: &str) -> Vec<(&'static str, &'static str)> {
    let query = query.trim().to_lowercase();
    COMMANDS
        .iter()
        .copied()
        .filter(|(id, title)| {
            query.is_empty()
                || id.to_lowercase().contains(&query)
                || title.to_lowercase().contains(&query)
        })
        .collect()
}

/// 解析文档生成视图所需的语法数据。
fn parse_document(buffer: &TextBuffer, path: &Path) -> rc_syntax::ParsedDocument {
    let text = buffer.to_string();
    let language = language_for_path(path).unwrap_or("plain");
    let mut engine: Box<dyn SyntaxEngine> =
        engine_for(language).unwrap_or_else(|| Box::new(PlainEngine::new(language, &[])));
    engine.parse(&text)
}

/// 用缓冲与语法数据构建视图。
fn build_view(buffer: &TextBuffer, path: &Path) -> EditorView {
    let document = parse_document(buffer, path);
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
            .with_inner_size([1100.0, 720.0])
            .with_min_inner_size([640.0, 400.0])
            .with_title(format!("RustCode — {}", path.display())),
        ..Default::default()
    };

    eframe::run_native(
        "RustCode",
        options,
        Box::new(move |_cc| Ok(Box::new(EditorApp::new(path)))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let job = build_line_job(&line, &Theme::dark_default());
        assert_eq!(job.text, "fn");
    }

    #[test]
    fn bracket_pairs_keep_cursor_in_middle() {
        let dir = std::env::temp_dir().join(format!("rc-gui-pair-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("pair.txt");
        std::fs::write(&path, "abc\n").unwrap();

        let mut app = EditorApp::new(path);
        app.insert_pair('(', ')');
        assert_eq!(app.buffer.to_string(), "()abc\n");
        assert_eq!(app.cursor, Point::new(0, 1));
        assert!(!app.has_selection());

        let _ = std::fs::remove_dir_all(&dir);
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
    fn selection_replacement_uses_single_transaction() {
        let dir = std::env::temp_dir().join(format!("rc-gui-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sample.txt");
        std::fs::write(&path, "abc\ndef\n").unwrap();

        let mut app = EditorApp::new(path.clone());
        app.anchor = Point::new(0, 0);
        app.cursor = Point::new(0, 3);
        assert_eq!(app.selection_columns_for_line(0), Some((0, 3)));
        assert_eq!(app.selection_columns_for_line(1), None);

        app.insert_text("xyz");
        assert_eq!(app.buffer.to_string(), "xyz\ndef\n");
        assert!(!app.has_selection());

        // 单事务撤销应同时还原「删除选区 + 插入」两步
        app.history.undo(&mut app.buffer);
        assert_eq!(app.buffer.to_string(), "abc\ndef\n");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preedit_job_inserts_composition_text() {
        let line = rc_ui::Line {
            number: 1,
            spans: vec![rc_ui::StyledSpan::new("ab", rc_ui::Style::default())],
            is_cursor_line: true,
        };
        let job = build_preedit_job(&line, "中文", Point::new(0, 1), &Theme::dark_default());
        assert_eq!(job.text, "a中文b");
    }
}
