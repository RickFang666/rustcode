//! 单个文档的完整编辑状态。
//!
//! 文档状态与窗口/输入设备无关，可以被标签页切换、后台解析和测试复用。

use std::path::{Path, PathBuf};

use rc_core::{History, Merge, Point, TextBuffer, Transaction};
use rc_syntax::{
    engine_for, language_for_path, ParsedDocument, PlainEngine, SourceEdit, SyntaxEngine,
    SyntaxFoldRange,
};
use rc_ui::EditorView;

use crate::file_monitor::{file_stamp, FileStamp};
use crate::folding::FoldingState;

/// Persistent syntax engine plus the last parsed source kept for incremental edits.
pub(crate) struct SyntaxSession {
    engine: Box<dyn SyntaxEngine>,
    source: String,
}

impl std::fmt::Debug for SyntaxSession {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SyntaxSession")
            .field("language", &self.engine.language())
            .field("engine", &self.engine.engine_name())
            .field("sourceBytes", &self.source.len())
            .finish()
    }
}

impl SyntaxSession {
    pub(crate) fn for_path(path: &Path) -> Self {
        let language = language_for_path(path).unwrap_or("plain");
        let engine: Box<dyn SyntaxEngine> =
            engine_for(language).unwrap_or_else(|| Box::new(PlainEngine::new(language, &[])));
        Self {
            engine,
            source: String::new(),
        }
    }

    /// Full parse from the rope; used on open, reload and multi-edit fallback.
    pub(crate) fn parse(&mut self, buffer: &TextBuffer) -> ParsedDocument {
        self.source.clear();
        if self.source.capacity() < buffer.len_bytes() {
            self.source.reserve(buffer.len_bytes());
        }
        for chunk in buffer.rope().chunks() {
            self.source.push_str(chunk);
        }
        let parsed = self.engine.parse(&self.source);
        debug_assert_eq!(self.source.len(), buffer.len_bytes());
        parsed
    }

    /// Apply a single transaction edit to the cached source and syntax tree.
    /// Multi-edit transactions and stale/mismatched caches fall back to a full parse.
    pub(crate) fn apply_edit(
        &mut self,
        buffer: &TextBuffer,
        transaction: &Transaction,
    ) -> ParsedDocument {
        let Some(source_edit) = SourceEdit::from_transaction(buffer, transaction) else {
            return self.parse(buffer);
        };
        let Some(edit) = transaction.edits.first() else {
            return self.parse(buffer);
        };
        let Some(existing) = self
            .source
            .get(source_edit.start_byte..source_edit.old_end_byte)
        else {
            return self.parse(buffer);
        };
        if existing != edit.old_text {
            return self.parse(buffer);
        }
        self.source.replace_range(
            source_edit.start_byte..source_edit.old_end_byte,
            &edit.new_text,
        );
        if self.source.len() != buffer.len_bytes() {
            return self.parse(buffer);
        }
        let parsed = self.engine.apply_edit(&source_edit, &self.source);
        debug_assert_eq!(self.source.len(), buffer.len_bytes());
        parsed
    }

    pub(crate) fn engine_name(&self) -> &'static str {
        self.engine.engine_name()
    }

    pub(crate) fn incremental_reparses(&self) -> usize {
        self.engine.incremental_reparses()
    }

    pub(crate) fn folding_ranges(&self) -> Vec<SyntaxFoldRange> {
        self.engine.folding_ranges()
    }
}

/// 一个打开文档的全部可恢复状态。
#[derive(Debug)]
pub struct DocumentState {
    pub path: PathBuf,
    pub buffer: TextBuffer,
    pub history: History,
    pub view: EditorView,
    pub(crate) syntax: SyntaxSession,
    pub(crate) folding: FoldingState,
    pub cursor: Point,
    pub anchor: Point,
    /// 主选区之外的额外选区（字符偏移，含零长度光标）。
    pub extra_selections: Vec<(usize, usize)>,
    pub dirty: bool,
    /// 打开/重载时捕获的首行，用于保持 firstLine 语言检测稳定（编辑首行
    /// 不应改变已打开文档的语言）。
    pub initial_first_line: Option<String>,
    /// 文件读取失败时保留错误，禁止空缓冲覆盖原文件。
    pub load_error: Option<String>,
    /// 最近一次与编辑器内容同步时的磁盘元数据（用于外部修改检测）。
    pub disk_stamp: Option<FileStamp>,
}

impl DocumentState {
    /// 打开文档，返回文档状态和初始状态栏文本。
    pub fn open(path: PathBuf) -> (Self, String) {
        let disk_stamp = file_stamp(&path);
        let (buffer, load_error, status) = match TextBuffer::load(&path) {
            Ok(buffer) => (buffer, None, String::from("Ready")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                (TextBuffer::from_str(""), None, String::from("Untitled"))
            }
            Err(e) => (
                TextBuffer::from_str(""),
                Some(e.to_string()),
                format!("Failed to read the file: {e}"),
            ),
        };
        let first_line = buffer.line_text(0);
        let initial_first_line = (!first_line.is_empty()).then_some(first_line);
        let mut syntax = SyntaxSession::for_path(&path);
        let parsed = syntax.parse(&buffer);
        let view = crate::app::build_view_with_document(&buffer, parsed);

        (
            Self {
                path,
                buffer,
                history: History::new(),
                view,
                syntax,
                folding: FoldingState::default(),
                cursor: Point::ZERO,
                anchor: Point::ZERO,
                extra_selections: Vec::new(),
                dirty: false,
                initial_first_line,
                load_error,
                disk_stamp,
            },
            status,
        )
    }

    /// Create an independent cursor/view copy of this document for a split
    /// editor group. Buffers share rope chunks copy-on-write and history is
    /// cloned; a fresh syntax engine parses the snapshot without sharing
    /// mutable parser state.
    pub fn duplicate_for_split(&self) -> Self {
        let mut syntax = SyntaxSession::for_path(&self.path);
        let parsed = syntax.parse(&self.buffer);
        let mut view = crate::app::build_view_with_document(&self.buffer, parsed);
        view.set_theme(self.view.theme().clone());
        view.set_cursor(self.cursor);
        Self {
            path: self.path.clone(),
            buffer: self.buffer.clone(),
            history: self.history.clone(),
            view,
            syntax,
            folding: self.folding.clone(),
            cursor: self.cursor,
            anchor: self.anchor,
            extra_selections: self.extra_selections.clone(),
            dirty: self.dirty,
            initial_first_line: self.initial_first_line.clone(),
            load_error: self.load_error.clone(),
            disk_stamp: self.disk_stamp,
        }
    }

    /// Apply the same already-validated edit to a duplicate open document in
    /// another editor group so both panes stay on the same text and history.
    pub fn apply_shared_transaction(&mut self, transaction: &Transaction) {
        if transaction.is_empty() {
            return;
        }
        self.buffer.apply(transaction);
        let parsed = self.syntax.apply_edit(&self.buffer, transaction);
        self.view.set_document(self.buffer.snapshot(), parsed);
        self.history.push(transaction.clone(), Merge::None);
        self.dirty = true;
        self.folding.invalidate(self.buffer.len_lines());
        self.extra_selections.clear();
        self.cursor = self.clamp_point(self.cursor);
        self.anchor = self.clamp_point(self.anchor);
        self.view.set_cursor(self.cursor);
    }

    fn clamp_point(&self, point: Point) -> Point {
        let last_line = self.buffer.len_lines().saturating_sub(1) as u32;
        let line = point.line.min(last_line);
        let column = point
            .column
            .min(self.buffer.line_text(line as usize).chars().count() as u32);
        Point::new(line, column)
    }

    /// Synchronize dirty/disk metadata after another pane saved this path.
    /// Update the file identity after an Explorer rename/move. Buffer,
    /// history, cursor, view and syntax data stay attached to the same tab.
    pub fn remap_path(&mut self, new_path: PathBuf) {
        self.path = new_path;
        self.disk_stamp = file_stamp(&self.path);
    }

    pub fn mark_saved(&mut self, stamp: Option<FileStamp>) {
        self.dirty = false;
        self.disk_stamp = stamp;
    }

    /// 用于标签页的短标题。
    pub fn title(&self) -> String {
        self.path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.path.display().to_string())
    }
}
