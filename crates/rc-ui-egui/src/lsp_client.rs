//! GUI 侧 LSP 管理器：工作线程事件归并、诊断索引、悬停/补全/定义请求。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rc_lsp::{path_to_uri, rust_analyzer_command, uri_to_path, LspService, ServiceEvent};
use serde_json::{json, Value};

/// 一条 LSP 诊断（0-based 行列，UTF-16 列）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub start_line: u32,
    pub start_character: u32,
    pub end_line: u32,
    pub end_character: u32,
    pub severity: i64,
    pub message: String,
}

/// 补全列表中的一项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionItem {
    pub label: String,
    pub detail: String,
    pub insert_text: String,
    pub kind: i64,
}

/// 当前补全弹窗状态。
#[derive(Debug, Clone)]
pub struct CompletionState {
    pub items: Vec<CompletionItem>,
    pub selected: usize,
    /// 光标前已被替换的单词前缀长度（字符数）。
    pub prefix_chars: usize,
}

/// LSP 事件处理后需要编辑器执行的动作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LspAction {
    /// 初始化完成，需要重新同步当前文档。
    SyncActive,
    /// 跳转到定义位置（UTF-16 列）。
    GotoDefinition {
        path: PathBuf,
        line: u32,
        utf16_column: u32,
    },
}

#[derive(Debug, Clone)]
enum PendingKind {
    Hover,
    Completion { prefix_chars: usize },
    Definition,
}

/// 编辑器持有的 LSP 状态。
pub struct LspManager {
    service: Option<LspService>,
    next_id: u64,
    pending: HashMap<u64, PendingKind>,
    versions: HashMap<PathBuf, i32>,
    opened: HashSet<PathBuf>,
    pub ready: bool,
    pub status: String,
    pub diagnostics: HashMap<PathBuf, Vec<Diagnostic>>,
    pub hover: Option<String>,
    pub completions: Option<CompletionState>,
}

impl std::fmt::Debug for LspManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LspManager")
            .field("ready", &self.ready)
            .field("pending", &self.pending.len())
            .field("diagnostics_files", &self.diagnostics.len())
            .finish_non_exhaustive()
    }
}

impl LspManager {
    fn disabled(status: impl Into<String>) -> Self {
        Self {
            service: None,
            next_id: 1,
            pending: HashMap::new(),
            versions: HashMap::new(),
            opened: HashSet::new(),
            ready: false,
            status: status.into(),
            diagnostics: HashMap::new(),
            hover: None,
            completions: None,
        }
    }

    /// 为 Rust 工作区启动 rust-analyzer（后台线程，不阻塞 UI）。
    pub fn start(root: &Path, _active_path: &Path) -> Self {
        if std::env::var_os("RUSTCODE_NO_LSP").is_some() {
            return Self::disabled("LSP 已禁用");
        }
        // 目前只为 Cargo 工作区自动启动 rust-analyzer；独立文件与其它语言后续走配置映射。
        if !root.join("Cargo.toml").is_file() {
            return Self::disabled("当前工作区没有已配置的语言服务器");
        }

        match LspService::spawn(rust_analyzer_command(), &[], Some(root), root) {
            Ok(service) => Self {
                service: Some(service),
                ready: false,
                status: "rust-analyzer 启动中…".into(),
                ..Self::disabled("")
            },
            Err(error) => Self::disabled(format!("rust-analyzer 启动失败: {error}")),
        }
    }

    pub fn busy(&self) -> bool {
        // 没有服务时绝不请求重绘；有服务时等待初始化或待响应请求。
        self.service.is_some() && (!self.ready || !self.pending.is_empty())
    }

    pub fn service_name(&self) -> Option<String> {
        self.service
            .as_ref()
            .map(|service| service.server_name.clone())
    }

    /// 通知服务器打开文档（已打开则忽略）。
    pub fn did_open(&mut self, path: &Path, language_id: &str, text: &str) {
        if !self.ready || self.service.is_none() {
            return;
        }
        if !self.opened.insert(path.to_path_buf()) {
            return;
        }
        let version = 1;
        self.versions.insert(path.to_path_buf(), version);
        if let Some(service) = &self.service {
            service.notify(
                "textDocument/didOpen",
                json!({
                    "textDocument": {
                        "uri": path_to_uri(path),
                        "languageId": language_id,
                        "version": version,
                        "text": text,
                    }
                }),
            );
        }
    }

    /// 同步文档全文变化；尚未打开时自动 didOpen。
    pub fn did_change(&mut self, path: &Path, language_id: &str, text: &str) {
        if !self.ready || self.service.is_none() {
            return;
        }
        if !self.opened.contains(path) {
            self.did_open(path, language_id, text);
            return;
        }
        let version = self.versions.entry(path.to_path_buf()).or_insert(0);
        *version += 1;
        if let Some(service) = &self.service {
            service.notify(
                "textDocument/didChange",
                json!({
                    "textDocument": { "uri": path_to_uri(path), "version": *version },
                    "contentChanges": [{ "text": text }],
                }),
            );
        }
    }

    fn send_request(&mut self, method: &str, params: Value, kind: PendingKind) -> bool {
        let Some(service) = &self.service else {
            return false;
        };
        if !self.ready {
            return false;
        }
        let id = self.next_id;
        self.next_id += 1;
        self.pending.insert(id, kind);
        service.request(id, method, params)
    }

    pub fn request_hover(&mut self, path: &Path, line: u32, utf16_character: u32) -> bool {
        self.hover = None;
        self.send_request(
            "textDocument/hover",
            json!({
                "textDocument": { "uri": path_to_uri(path) },
                "position": { "line": line, "character": utf16_character },
            }),
            PendingKind::Hover,
        )
    }

    pub fn request_definition(&mut self, path: &Path, line: u32, utf16_character: u32) -> bool {
        self.send_request(
            "textDocument/definition",
            json!({
                "textDocument": { "uri": path_to_uri(path) },
                "position": { "line": line, "character": utf16_character },
            }),
            PendingKind::Definition,
        )
    }

    pub fn request_completion(
        &mut self,
        path: &Path,
        line: u32,
        utf16_character: u32,
        prefix_chars: usize,
    ) -> bool {
        self.send_request(
            "textDocument/completion",
            json!({
                "textDocument": { "uri": path_to_uri(path) },
                "position": { "line": line, "character": utf16_character },
                "context": { "triggerKind": 1 },
            }),
            PendingKind::Completion { prefix_chars },
        )
    }

    /// 处理服务器事件，返回 UI 需要执行的动作。
    pub fn handle_event(&mut self, event: ServiceEvent) -> Option<LspAction> {
        match event {
            ServiceEvent::Initialized(Ok(_)) => {
                self.ready = true;
                self.status = "rust-analyzer 就绪".into();
                Some(LspAction::SyncActive)
            }
            ServiceEvent::Initialized(Err(error)) => {
                self.status = format!("LSP 初始化失败: {error}");
                None
            }
            ServiceEvent::Diagnostics { uri, diagnostics } => {
                if let Some(path) = uri_to_path(&uri) {
                    let path = std::fs::canonicalize(&path).unwrap_or(path);
                    let parsed = diagnostics.iter().filter_map(parse_diagnostic).collect();
                    self.diagnostics.insert(path, parsed);
                }
                None
            }
            ServiceEvent::Response { id, result } => match self.pending.remove(&id) {
                Some(PendingKind::Hover) => {
                    match result.ok().and_then(|value| parse_hover(&value)) {
                        Some(text) => {
                            self.hover = Some(text);
                            self.status = "悬停信息已返回".into();
                        }
                        None => self.status = "该位置没有悬停信息".into(),
                    }
                    None
                }
                Some(PendingKind::Completion { prefix_chars }) => {
                    match result.ok().map(|value| parse_completions(&value)) {
                        Some(items) if !items.is_empty() => {
                            self.status = format!("{} 个补全项", items.len());
                            self.completions = Some(CompletionState {
                                items,
                                selected: 0,
                                prefix_chars,
                            });
                        }
                        _ => self.status = "没有补全建议".into(),
                    }
                    None
                }
                Some(PendingKind::Definition) => {
                    let location = result.ok().and_then(|value| parse_definition(&value));
                    match location {
                        Some((path, line, utf16_column)) => Some(LspAction::GotoDefinition {
                            path,
                            line,
                            utf16_column,
                        }),
                        None => {
                            self.status = "没有找到定义".into();
                            None
                        }
                    }
                }
                None => None,
            },
            ServiceEvent::Notification { method, .. } => {
                if method == "window/showMessage" {
                    self.status = "语言服务器发送了消息".into();
                }
                None
            }
            ServiceEvent::Error(error) => {
                self.status = format!("LSP 错误: {error}");
                None
            }
        }
    }

    /// 非阻塞轮询所有事件；返回需要编辑器处理的动作。
    pub fn poll(&mut self) -> (Vec<LspAction>, bool) {
        let mut actions = Vec::new();
        let mut had_events = false;
        while let Some(event) = self.service.as_ref().and_then(|service| service.try_recv()) {
            had_events = true;
            if let Some(action) = self.handle_event(event) {
                actions.push(action);
            }
        }
        (actions, had_events)
    }

    /// 阻塞等待一个事件（集成测试用）。
    pub fn recv_timeout(&mut self, timeout: Duration) -> Option<LspAction> {
        let event = self.service.as_ref()?.recv_timeout(timeout)?;
        self.handle_event(event)
    }
}

fn position(value: &Value) -> Option<(u32, u32)> {
    Some((
        value.get("line")?.as_u64()? as u32,
        value.get("character")?.as_u64()? as u32,
    ))
}

fn parse_diagnostic(value: &Value) -> Option<Diagnostic> {
    let (start_line, start_character) = position(value.pointer("/range/start")?)?;
    let (end_line, end_character) = position(value.pointer("/range/end")?)?;
    Some(Diagnostic {
        start_line,
        start_character,
        end_line,
        end_character,
        severity: value.get("severity").and_then(Value::as_i64).unwrap_or(3),
        message: value.get("message")?.as_str()?.to_string(),
    })
}

fn parse_hover(value: &Value) -> Option<String> {
    let contents = value.get("contents")?;
    let mut pieces = Vec::new();
    collect_hover_pieces(contents, &mut pieces);
    let text = pieces.join("\n");
    (!text.trim().is_empty()).then_some(text)
}

fn collect_hover_pieces(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(text) => out.push(text.clone()),
        Value::Array(items) => {
            for item in items {
                collect_hover_pieces(item, out);
            }
        }
        Value::Object(map) => {
            if let Some(text) = map.get("value").and_then(Value::as_str) {
                out.push(text.to_string());
            }
        }
        _ => {}
    }
}

fn parse_completions(value: &Value) -> Vec<CompletionItem> {
    let items = value
        .get("items")
        .and_then(Value::as_array)
        .or_else(|| value.as_array());
    let Some(items) = items else {
        return Vec::new();
    };

    items
        .iter()
        .filter_map(|item| {
            let label = item.get("label")?.as_str()?.to_string();
            let insert_text = item
                .pointer("/textEdit/newText")
                .and_then(Value::as_str)
                .or_else(|| item.get("insertText").and_then(Value::as_str))
                .unwrap_or(&label)
                .to_string();
            Some(CompletionItem {
                label,
                detail: item
                    .get("detail")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                insert_text,
                kind: item.get("kind").and_then(Value::as_i64).unwrap_or(1),
            })
        })
        .collect()
}

fn parse_definition(value: &Value) -> Option<(PathBuf, u32, u32)> {
    let first = value
        .as_array()
        .and_then(|items| items.first())
        .unwrap_or(value);
    let uri = first
        .get("uri")
        .or_else(|| first.get("targetUri"))?
        .as_str()?;
    let path = uri_to_path(uri)?;
    let path = std::fs::canonicalize(&path).unwrap_or(path);
    let start = first
        .pointer("/range/start")
        .or_else(|| first.pointer("/targetSelectionRange/start"))
        .or_else(|| first.pointer("/targetRange/start"))?;
    let (line, character) = position(start)?;
    Some((path, line, character))
}

/// 字符列转换为 LSP 的 UTF-16 列。
pub fn utf16_column(line: &str, char_column: usize) -> u32 {
    line.chars()
        .take(char_column)
        .map(|ch| ch.len_utf16() as u32)
        .sum()
}

/// LSP 的 UTF-16 列转换为编辑器字符列。
pub fn char_column_from_utf16(line: &str, utf16: u32) -> u32 {
    let mut units = 0u32;
    for (index, ch) in line.chars().enumerate() {
        if units >= utf16 {
            return index as u32;
        }
        units += ch.len_utf16() as u32;
    }
    line.chars().count() as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_columns_round_trip_with_cjk_and_emoji() {
        let line = "a中😀b";
        // a=1, 中=1, 😀=2 UTF-16 units, b=1
        assert_eq!(utf16_column(line, 0), 0);
        assert_eq!(utf16_column(line, 2), 2);
        assert_eq!(utf16_column(line, 3), 4);
        assert_eq!(utf16_column(line, 4), 5);
        assert_eq!(char_column_from_utf16(line, 4), 3);
        assert_eq!(char_column_from_utf16(line, 2), 2);
    }

    #[test]
    fn parses_diagnostics_and_hover() {
        let diagnostic = json!({
            "range": {"start": {"line": 2, "character": 4}, "end": {"line": 2, "character": 7}},
            "severity": 1,
            "message": "cannot find value"
        });
        let parsed = parse_diagnostic(&diagnostic).unwrap();
        assert_eq!(parsed.start_line, 2);
        assert_eq!(parsed.severity, 1);
        assert_eq!(parsed.message, "cannot find value");

        let hover = json!({"contents": {"kind": "markdown", "value": "fn main()"}});
        assert_eq!(parse_hover(&hover).as_deref(), Some("fn main()"));
        let marked = json!({"contents": [{"language": "rust", "value": "let x: i32"}, "docs"]});
        assert_eq!(parse_hover(&marked).as_deref(), Some("let x: i32\ndocs"));
    }

    #[test]
    fn parses_completion_items_and_definition() {
        let completion = json!({"items": [
            {"label": "println!", "kind": 15, "insertText": "println!($0)"},
            {"label": "push", "detail": "Vec::push", "textEdit": {"newText": "push"}}
        ]});
        let items = parse_completions(&completion);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].insert_text, "println!($0)");
        assert_eq!(items[1].detail, "Vec::push");

        let location = json!({
            "uri": "file:///D:/work/demo/src/main.rs",
            "range": {"start": {"line": 10, "character": 2}, "end": {"line": 10, "character": 6}}
        });
        let (path, line, column) = parse_definition(&location).unwrap();
        assert_eq!(path, PathBuf::from("D:/work/demo/src/main.rs"));
        assert_eq!((line, column), (10, 2));
    }
}
