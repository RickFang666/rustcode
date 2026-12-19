//! egui 编辑器窗口。

use std::path::{Path, PathBuf};

use eframe::egui;
use egui::text::LayoutJob;
use egui::{Color32, FontId, RichText, TextFormat};

use rc_core::{History, Merge, Point, TextBuffer};
use rc_syntax::{engine_for, language_for_path, PlainEngine, SyntaxEngine};
use rc_ui::{EditorView, Theme};

/// 行高（逻辑像素）。
const LINE_HEIGHT: f32 = 22.0;
/// 字号。
const FONT_SIZE: f32 = 15.0;
/// 行号栏宽度。
const GUTTER_WIDTH: f32 = 56.0;

/// 编辑器应用状态。
pub struct EditorApp {
    path: PathBuf,
    buffer: TextBuffer,
    history: History,
    view: EditorView,
    cursor: Point,
    /// 鼠标点击产生的待应用光标位置（渲染阶段写入，渲染结束后应用）。
    pending_cursor: Option<Point>,
    dirty: bool,
    status: String,
}

impl EditorApp {
    /// 打开文件（不存在时创建空缓冲）。
    pub fn new(path: PathBuf) -> Self {
        let buffer = match TextBuffer::load(&path) {
            Ok(buf) => buf,
            Err(_) => TextBuffer::from_str(""),
        };
        let view = build_view(&buffer, &path);

        Self {
            path,
            buffer,
            history: History::new(),
            view,
            cursor: Point::ZERO,
            pending_cursor: None,
            dirty: false,
            status: String::from("就绪"),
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

    /// 重新解析并刷新视图（每次编辑后调用；M1 后续改为增量解析）。
    fn refresh_view(&mut self) {
        let document = parse_document(&self.buffer, &self.path);
        self.view.set_document(self.buffer.snapshot(), document);
    }

    /// 应用编辑事务并更新光标。
    fn apply_edit(&mut self, tx: rc_core::Transaction, new_cursor: Point) {
        self.history.push(tx, Merge::None);
        self.dirty = true;
        self.cursor = new_cursor;
        self.refresh_view();
    }

    /// 处理键盘输入（ASCII 直录 + 编辑命令）。
    fn handle_keys(&mut self, ctx: &egui::Context) {
        let events = ctx.input(|i| i.events.clone());
        for event in events {
            let egui::Event::Key { key, modifiers, .. } = event else {
                continue;
            };

            // 组合键命令
            if modifiers.ctrl || modifiers.command {
                match key {
                    egui::Key::S => self.save(),
                    egui::Key::Z => {
                        if let Some(tx) = self.history.undo(&mut self.buffer) {
                            self.cursor = self.cursor_after_undo(&tx);
                            self.dirty = true;
                            self.refresh_view();
                        }
                    }
                    egui::Key::Y => {
                        if let Some(tx) = self.history.redo(&mut self.buffer) {
                            self.cursor = self.cursor_after_redo(&tx);
                            self.dirty = true;
                            self.refresh_view();
                        }
                    }
                    egui::Key::Q => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                    _ => {}
                }
                continue;
            }

            match key {
                egui::Key::ArrowUp => self.move_cursor(0, -1),
                egui::Key::ArrowDown => self.move_cursor(0, 1),
                egui::Key::ArrowLeft => self.move_cursor(-1, 0),
                egui::Key::ArrowRight => self.move_cursor(1, 0),
                egui::Key::PageUp => self.move_cursor(0, -20),
                egui::Key::PageDown => self.move_cursor(0, 20),
                egui::Key::Home => self.cursor.column = 0,
                egui::Key::End => {
                    let line = self.cursor.line as usize;
                    self.cursor.column = self.buffer.line_text(line).chars().count() as u32;
                }
                egui::Key::Backspace => self.backspace(),
                egui::Key::Delete => self.delete_forward(),
                egui::Key::Enter => self.insert_text(self.buffer.newline()),
                egui::Key::Tab => self.insert_text("    "),
                egui::Key::Space => self.insert_text(" "),
                _ => {
                    if let Some(ch) = key_to_char(key, modifiers.shift) {
                        let mut s = String::new();
                        s.push(ch);
                        self.insert_text(&s);
                    }
                }
            }
        }
    }

    /// 在光标处插入文本。
    fn insert_text(&mut self, text: &str) {
        let offset = self.buffer.point_to_char(self.cursor);
        let tx = self.buffer.insert(offset, text);

        let mut point = self.cursor;
        if text.contains('\n') {
            point.line += text.chars().filter(|c| *c == '\n').count() as u32;
            point.column = 0;
        } else {
            point.column += text.chars().count() as u32;
        }
        self.apply_edit(tx, point);
        self.status = format!("输入 {} 字符", text.chars().count());
    }

    /// 退格删除光标前一个字符。
    fn backspace(&mut self) {
        let offset = self.buffer.point_to_char(self.cursor);
        if offset == 0 {
            return;
        }
        let start = offset - 1;
        let tx = self.buffer.delete(start..offset);
        self.cursor = self.buffer.char_to_point(start);
        self.apply_edit(tx, self.cursor);
        self.status = "删除".into();
    }

    /// 删除光标处字符。
    fn delete_forward(&mut self) {
        let offset = self.buffer.point_to_char(self.cursor);
        if offset >= self.buffer.len_chars() {
            return;
        }
        let tx = self.buffer.delete(offset..offset + 1);
        self.apply_edit(tx, self.cursor);
        self.status = "删除".into();
    }

    /// 相对移动光标（按字符列）。
    fn move_cursor(&mut self, dc: i32, dl: i32) {
        let line = (self.cursor.line as i32 + dl)
            .clamp(0, self.buffer.len_lines().saturating_sub(1) as i32) as u32;
        let text = self.buffer.line_text(line as usize);
        let max_col = text.chars().count() as i32;

        let col = if dc == 0 {
            self.cursor.column as i32
        } else {
            (self.cursor.column as i32 + dc).clamp(0, max_col)
        };
        self.cursor = Point::new(line, col.max(0) as u32);
        self.view.set_cursor(self.cursor);
        self.status = format!("光标 {}", self.cursor);
    }

    /// 撤销后把光标放到被撤销编辑的起点。
    fn cursor_after_undo(&self, tx: &rc_core::Transaction) -> Point {
        tx.edits
            .first()
            .map(|e| self.buffer.char_to_point(e.start))
            .unwrap_or(self.cursor)
    }

    /// 重做后把光标放到编辑终点。
    fn cursor_after_redo(&self, tx: &rc_core::Transaction) -> Point {
        tx.edits
            .last()
            .map(|e| {
                self.buffer
                    .char_to_point(e.start + e.new_text.chars().count())
            })
            .unwrap_or(self.cursor)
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

    /// 渲染单行（行号 + 语法着色文本 + 光标行背景）。
    fn render_line(&mut self, ui: &mut egui::Ui, index: usize) {
        let theme = self.view.theme().clone();
        let line = self.view.render_line(index);

        let rect = ui.available_rect_before_wrap();
        if line.is_cursor_line {
            ui.painter().rect_filled(
                rect,
                egui::CornerRadius::ZERO,
                theme.cursor_line_bg.into_color32(),
            );
        }

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.set_height(LINE_HEIGHT);

            ui.add_space(8.0);
            ui.label(
                RichText::new(format!("{}", line.number))
                    .monospace()
                    .size(FONT_SIZE)
                    .color(theme.gutter_fg.into_color32()),
            );
            ui.add_space(GUTTER_WIDTH - 8.0 - 24.0);

            let job = build_line_job(&line, &theme);
            ui.label(job);
        });
    }
}

/// 把一行的样式片段拼成一个 `LayoutJob`（单控件渲染，保持等宽对齐）。
fn build_line_job(line: &rc_ui::Line, theme: &Theme) -> LayoutJob {
    let mut job = LayoutJob::default();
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
        job.append(
            " ",
            0.0,
            TextFormat {
                font_id: FontId::monospace(FONT_SIZE),
                color: theme.default_fg.into_color32(),
                ..Default::default()
            },
        );
    }
    job
}

impl eframe::App for EditorApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.handle_keys(ui.ctx());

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
                    self.view.set_cursor(cursor);
                    self.status = format!("光标 {}", self.cursor);
                }

                // 状态栏
                ui.separator();
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    ui.label(
                        RichText::new(format!(
                            "{}  ·  行 {}, 列 {}  ·  {}",
                            self.path.display(),
                            self.cursor.line + 1,
                            self.cursor.column + 1,
                            if self.dirty { "未保存" } else { "已保存" }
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
    }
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

/// 把 egui 的 `Key` 映射为字符（仅处理 ASCII 子集，中文输入在 M2 接入 IME）。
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
}
