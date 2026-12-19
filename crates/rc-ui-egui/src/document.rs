//! 单个文档的完整编辑状态。
//!
//! 文档状态与窗口/输入设备无关，可以被标签页切换、后台解析和测试复用。

use std::path::PathBuf;

use rc_core::{History, Point, TextBuffer};
use rc_ui::EditorView;

/// 一个打开文档的全部可恢复状态。
#[derive(Debug)]
pub struct DocumentState {
    pub path: PathBuf,
    pub buffer: TextBuffer,
    pub history: History,
    pub view: EditorView,
    pub cursor: Point,
    pub anchor: Point,
    /// 主选区之外的额外选区（字符偏移，含零长度光标）。
    pub extra_selections: Vec<(usize, usize)>,
    pub dirty: bool,
    /// 文件读取失败时保留错误，禁止空缓冲覆盖原文件。
    pub load_error: Option<String>,
}

impl DocumentState {
    /// 打开文档，返回文档状态和初始状态栏文本。
    pub fn open(path: PathBuf) -> (Self, String) {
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
        let view = crate::app::build_view(&buffer, &path);

        (
            Self {
                path,
                buffer,
                history: History::new(),
                view,
                cursor: Point::ZERO,
                anchor: Point::ZERO,
                extra_selections: Vec::new(),
                dirty: false,
                load_error,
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
