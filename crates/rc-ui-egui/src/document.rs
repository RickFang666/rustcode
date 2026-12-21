//! 单个文档的完整编辑状态。
//!
//! 文档状态与窗口/输入设备无关，可以被标签页切换、后台解析和测试复用。

use std::path::{Path, PathBuf};

use rc_core::{History, Point, TextBuffer, Transaction};
use rc_syntax::{
    engine_for, language_for_path, ParsedDocument, PlainEngine, SourceEdit, SyntaxEngine,
};
use rc_ui::EditorView;

use crate::file_monitor::{file_stamp, FileStamp};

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
}

/// 一个打开文档的全部可恢复状态。
#[derive(Debug)]
pub struct DocumentState {
    pub path: PathBuf,
    pub buffer: TextBuffer,
    pub history: History,
    pub view: EditorView,
    pub(crate) syntax: SyntaxSession,
    pub cursor: Point,
    pub anchor: Point,
    /// 主选区之外的额外选区（字符偏移，含零长度光标）。
    pub extra_selections: Vec<(usize, usize)>,
    pub dirty: bool,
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
            Ok(buffer) => (buffer, None, String::from("就绪")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                (TextBuffer::from_str(""), None, String::from("新文件"))
            }
            Err(e) => (
                TextBuffer::from_str(""),
                Some(e.to_string()),
                format!("文件读取失败: {e}"),
            ),
        };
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
                cursor: Point::ZERO,
                anchor: Point::ZERO,
                extra_selections: Vec::new(),
                dirty: false,
                load_error,
                disk_stamp,
            },
            status,
        )
    }

    /// 用于标签页的短标题。
    pub fn title(&self) -> String {
        self.path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.path.display().to_string())
    }
}
