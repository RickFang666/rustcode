//! GUI-side LSP manager: diagnostics index, debounced document versions,
//! stale-response filtering, and hover/completion/definition/references,
//! formatting, rename and code-action requests.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rc_lsp::{path_to_uri, rust_analyzer_command, uri_to_path, LspService, ServiceEvent};
use serde_json::{json, Value};

/// One LSP diagnostic (0-based line/character, UTF-16 columns).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub start_line: u32,
    pub start_character: u32,
    pub end_line: u32,
    pub end_character: u32,
    pub severity: i64,
    pub message: String,
}

/// One completion item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionItem {
    pub label: String,
    pub detail: String,
    pub insert_text: String,
    pub kind: i64,
    /// Documentation included directly on the completion item (string or
    /// MarkupContent). Lazy `completionItem/resolve` remains separate.
    pub documentation: Option<String>,
}

/// Current completion popup state.
#[derive(Debug, Clone)]
pub struct CompletionState {
    pub items: Vec<CompletionItem>,
    pub selected: usize,
    /// Number of characters in the word prefix replaced on acceptance.
    pub prefix_chars: usize,
}

/// One parameter in a signature-help item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignatureParameter {
    pub label: String,
    pub documentation: Option<String>,
    /// Character offsets into the owning signature label for `[start, end]`
    /// parameter labels or a located string label.
    pub highlight: Option<(usize, usize)>,
}

/// One callable signature returned by `textDocument/signatureHelp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignatureItem {
    pub label: String,
    pub documentation: Option<String>,
    pub parameters: Vec<SignatureParameter>,
}

/// Current signature-help popup state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignatureHelpState {
    pub signatures: Vec<SignatureItem>,
    pub active_signature: usize,
    pub active_parameter: usize,
}

/// A text edit using LSP's UTF-16 positions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspTextEdit {
    pub start_line: u32,
    pub start_character: u32,
    pub end_line: u32,
    pub end_character: u32,
    pub new_text: String,
}

/// A workspace edit keyed by canonical local path.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceEdit {
    pub changes: BTreeMap<PathBuf, Vec<LspTextEdit>>,
}

/// A resolved reference location.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct LspLocation {
    pub path: PathBuf,
    pub line: u32,
    pub utf16_column: u32,
}

/// A workspace command returned with a code action.
#[derive(Debug, Clone, PartialEq)]
pub struct LspCommand {
    pub title: String,
    pub command: String,
    pub arguments: Vec<Value>,
}

/// A code action ready for the quick-fix picker.
#[derive(Debug, Clone, PartialEq)]
pub struct CodeActionItem {
    pub title: String,
    pub kind: Option<String>,
    pub is_preferred: bool,
    pub edit: Option<WorkspaceEdit>,
    pub command: Option<LspCommand>,
}

/// Actions the UI must execute after processing an LSP event.
#[derive(Debug, Clone, PartialEq)]
pub enum LspAction {
    /// Initialization completed; synchronize the active document.
    SyncActive,
    /// Jump to a definition (UTF-16 column).
    GotoDefinition {
        path: PathBuf,
        line: u32,
        utf16_column: u32,
    },
    /// Open the references picker.
    ShowReferences { locations: Vec<LspLocation> },
    /// Apply formatting/rename edits to one or more files.
    ApplyWorkspaceEdit {
        changes: BTreeMap<PathBuf, Vec<LspTextEdit>>,
        label: String,
    },
    /// Open the quick-fix picker.
    ShowCodeActions { actions: Vec<CodeActionItem> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequestFamily {
    Hover,
    Completion,
    SignatureHelp,
    Definition,
    References,
    Formatting,
    Rename,
    CodeAction,
    ExecuteCommand,
}

#[derive(Debug, Clone)]
enum PendingKind {
    Hover,
    Completion { prefix_chars: usize },
    SignatureHelp,
    Definition,
    References,
    Formatting,
    Rename,
    CodeActions,
    ExecuteCommand { title: String },
}

impl PendingKind {
    fn family(&self) -> RequestFamily {
        match self {
            PendingKind::Hover => RequestFamily::Hover,
            PendingKind::Completion { .. } => RequestFamily::Completion,
            PendingKind::SignatureHelp => RequestFamily::SignatureHelp,
            PendingKind::Definition => RequestFamily::Definition,
            PendingKind::References => RequestFamily::References,
            PendingKind::Formatting => RequestFamily::Formatting,
            PendingKind::Rename => RequestFamily::Rename,
            PendingKind::CodeActions => RequestFamily::CodeAction,
            PendingKind::ExecuteCommand { .. } => RequestFamily::ExecuteCommand,
        }
    }
}

#[derive(Debug, Clone)]
struct PendingRequest {
    kind: PendingKind,
    path: PathBuf,
    version: i32,
}

#[derive(Debug, Clone)]
struct LspLaunchConfig {
    command: PathBuf,
    args: Vec<String>,
    cwd: PathBuf,
    root: PathBuf,
}

/// Editor-owned LSP state.
pub struct LspManager {
    service: Option<LspService>,
    next_id: u64,
    pending: HashMap<u64, PendingRequest>,
    versions: HashMap<PathBuf, i32>,
    opened: HashSet<PathBuf>,
    pub ready: bool,
    pub status: String,
    pub diagnostics: HashMap<PathBuf, Vec<Diagnostic>>,
    pub hover: Option<String>,
    pub completions: Option<CompletionState>,
    pub signature_help: Option<SignatureHelpState>,
    stale_dropped: usize,
    launch: Option<LspLaunchConfig>,
    restart_attempt: u32,
    next_restart_at: Option<Instant>,
    restart_count: u64,
    probe_until: Option<Instant>,
}

impl std::fmt::Debug for LspManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LspManager")
            .field("ready", &self.ready)
            .field("pending", &self.pending.len())
            .field("diagnostics_files", &self.diagnostics.len())
            .field("stale_dropped", &self.stale_dropped)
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
            signature_help: None,
            stale_dropped: 0,
            launch: None,
            restart_attempt: 0,
            next_restart_at: None,
            restart_count: 0,
            probe_until: None,
        }
    }

    /// Start rust-analyzer for a Cargo workspace (background thread).
    pub fn start(root: &Path, _active_path: &Path) -> Self {
        if std::env::var_os("RUSTCODE_NO_LSP").is_some() {
            return Self::disabled("LSP 已禁用");
        }
        if !root.join("Cargo.toml").is_file() {
            return Self::disabled("当前工作区没有已配置的语言服务器");
        }

        let launch = LspLaunchConfig {
            command: rust_analyzer_command(),
            args: Vec::new(),
            cwd: root.to_path_buf(),
            root: root.to_path_buf(),
        };
        let mut manager = Self::disabled("");
        manager.launch = Some(launch.clone());
        match LspService::spawn(
            &launch.command,
            &launch.args,
            Some(&launch.cwd),
            &launch.root,
        ) {
            Ok(service) => {
                manager.service = Some(service);
                manager.ready = false;
                manager.status = "rust-analyzer 启动中…".into();
            }
            Err(error) => {
                manager.restart_attempt = 1;
                let delay = restart_backoff(1);
                manager.next_restart_at = Some(Instant::now() + delay);
                manager.status = format!(
                    "rust-analyzer 启动失败，{} ms 后重试: {error}",
                    delay.as_millis()
                );
            }
        }
        manager
    }

    pub fn busy(&self) -> bool {
        let service_exited = self.service.as_ref().is_some_and(LspService::is_finished);
        let service_waiting = self.service.as_ref().is_some_and(|service| {
            !service.is_finished() && (!self.ready || !self.pending.is_empty())
        });
        service_exited
            || service_waiting
            || self.next_restart_at.is_some()
            || self.probe_until.is_some()
    }

    pub fn restart_count(&self) -> u64 {
        self.restart_count
    }

    pub fn service_pid(&self) -> Option<u32> {
        self.service.as_ref().and_then(|service| service.pid)
    }

    fn schedule_restart(&mut self, reason: Option<String>) {
        self.ready = false;
        self.pending.clear();
        self.probe_until = None;
        self.restart_attempt = self.restart_attempt.saturating_add(1);
        let delay = restart_backoff(self.restart_attempt);
        self.next_restart_at = Some(Instant::now() + delay);
        self.status = match reason {
            Some(error) => format!("LSP 异常退出: {error}; {} ms 后重启", delay.as_millis()),
            None => format!("LSP 进程已退出，{} ms 后重启…", delay.as_millis()),
        };
    }

    fn maybe_restart(&mut self) {
        if self
            .probe_until
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            self.probe_until = None;
        }
        let Some(deadline) = self.next_restart_at else {
            return;
        };
        if Instant::now() < deadline {
            return;
        }
        self.next_restart_at = None;
        let Some(launch) = self.launch.clone() else {
            return;
        };
        match LspService::spawn(
            &launch.command,
            &launch.args,
            Some(&launch.cwd),
            &launch.root,
        ) {
            Ok(service) => {
                self.restart_count = self.restart_count.saturating_add(1);
                self.status = format!("rust-analyzer 第 {} 次重启中…", self.restart_count);
                self.service = Some(service);
                self.ready = false;
                self.opened.clear();
                self.versions.clear();
                self.pending.clear();
                self.hover = None;
                self.completions = None;
                self.probe_until = None;
            }
            Err(error) => {
                self.restart_attempt = self.restart_attempt.saturating_add(1);
                let delay = restart_backoff(self.restart_attempt);
                self.next_restart_at = Some(Instant::now() + delay);
                self.status = format!(
                    "rust-analyzer 重启失败，{} ms 后重试: {error}",
                    delay.as_millis()
                );
            }
        }
    }

    pub fn stale_responses_dropped(&self) -> usize {
        self.stale_dropped
    }

    pub fn service_name(&self) -> Option<String> {
        self.service
            .as_ref()
            .map(|service| service.server_name.clone())
    }

    /// Notify the server that a document was opened (ignored if already open).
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

    /// Synchronize the full document text; opens the document on first use.
    pub fn did_change(&mut self, path: &Path, language_id: &str, text: &str) {
        if !self.ready || self.service.is_none() {
            return;
        }
        if !self.opened.contains(path) {
            self.did_open(path, language_id, text);
            return;
        }
        self.cancel_pending_for(path);
        self.hover = None;
        self.completions = None;
        self.signature_help = None;
        let version = self.versions.entry(path.to_path_buf()).or_insert(0);
        *version += 1;
        let version = *version;
        if let Some(service) = &self.service {
            service.notify(
                "textDocument/didChange",
                json!({
                    "textDocument": { "uri": path_to_uri(path), "version": version },
                    "contentChanges": [{ "text": text }],
                }),
            );
        }
    }

    /// Record a local edit immediately: bump the expected version and cancel
    /// in-flight requests so a late answer from the edited revision is ignored.
    /// The `didChange` notification is sent later by the debounced sync.
    pub fn invalidate_document(&mut self, path: &Path) {
        if !self.ready || self.service.is_none() || !self.opened.contains(path) {
            return;
        }
        self.cancel_pending_for(path);
        self.hover = None;
        self.completions = None;
        self.signature_help = None;
        let version = self.versions.entry(path.to_path_buf()).or_insert(0);
        *version += 1;
    }

    fn cancel_pending_for(&mut self, path: &Path) {
        let ids: Vec<u64> = self
            .pending
            .iter()
            .filter(|(_, request)| request.path == path)
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.pending.remove(&id);
            if let Some(service) = &self.service {
                service.cancel_request(id);
            }
        }
    }

    fn cancel_family(&mut self, family: RequestFamily) {
        let ids: Vec<u64> = self
            .pending
            .iter()
            .filter(|(_, request)| request.kind.family() == family)
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.pending.remove(&id);
            if let Some(service) = &self.service {
                service.cancel_request(id);
            }
        }
    }

    fn send_request(
        &mut self,
        method: &str,
        params: Value,
        path: &Path,
        kind: PendingKind,
    ) -> bool {
        if !self.ready || self.service.is_none() {
            return false;
        }
        self.cancel_family(kind.family());
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let version = self.versions.get(path).copied().unwrap_or(0);
        self.pending.insert(
            id,
            PendingRequest {
                kind,
                path: path.to_path_buf(),
                version,
            },
        );
        let sent = self
            .service
            .as_ref()
            .is_some_and(|service| service.request(id, method, params));
        if !sent {
            self.pending.remove(&id);
        }
        sent
    }
    pub fn request_hover(&mut self, path: &Path, line: u32, utf16_character: u32) -> bool {
        self.hover = None;
        self.send_request(
            "textDocument/hover",
            json!({
                "textDocument": { "uri": path_to_uri(path) },
                "position": { "line": line, "character": utf16_character },
            }),
            path,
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
            path,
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
            path,
            PendingKind::Completion { prefix_chars },
        )
    }

    pub fn request_signature_help(
        &mut self,
        path: &Path,
        line: u32,
        utf16_character: u32,
        trigger_character: Option<&str>,
    ) -> bool {
        let context = match trigger_character {
            Some(character) => json!({
                "triggerKind": 2,
                "triggerCharacter": character,
                "isRetrigger": false,
            }),
            None => json!({ "triggerKind": 1, "isRetrigger": false }),
        };
        self.send_request(
            "textDocument/signatureHelp",
            json!({
                "textDocument": { "uri": path_to_uri(path) },
                "position": { "line": line, "character": utf16_character },
                "context": context,
            }),
            path,
            PendingKind::SignatureHelp,
        )
    }

    pub fn request_references(&mut self, path: &Path, line: u32, utf16_character: u32) -> bool {
        self.send_request(
            "textDocument/references",
            json!({
                "textDocument": { "uri": path_to_uri(path) },
                "position": { "line": line, "character": utf16_character },
                "context": { "includeDeclaration": true },
            }),
            path,
            PendingKind::References,
        )
    }

    pub fn request_formatting(&mut self, path: &Path, tab_size: u32, insert_spaces: bool) -> bool {
        self.send_request(
            "textDocument/formatting",
            json!({
                "textDocument": { "uri": path_to_uri(path) },
                "options": {
                    "tabSize": tab_size,
                    "insertSpaces": insert_spaces,
                },
            }),
            path,
            PendingKind::Formatting,
        )
    }

    pub fn request_rename(
        &mut self,
        path: &Path,
        line: u32,
        utf16_character: u32,
        new_name: &str,
    ) -> bool {
        self.send_request(
            "textDocument/rename",
            json!({
                "textDocument": { "uri": path_to_uri(path) },
                "position": { "line": line, "character": utf16_character },
                "newName": new_name,
            }),
            path,
            PendingKind::Rename,
        )
    }

    pub fn request_code_actions(
        &mut self,
        path: &Path,
        start: (u32, u32),
        end: (u32, u32),
    ) -> bool {
        let diagnostics: Vec<Value> = self
            .diagnostics
            .get(path)
            .into_iter()
            .flatten()
            .filter(|diagnostic| diagnostic.start_line <= end.0 && diagnostic.end_line >= start.0)
            .map(|diagnostic| {
                json!({
                    "range": {
                        "start": {"line": diagnostic.start_line, "character": diagnostic.start_character},
                        "end": {"line": diagnostic.end_line, "character": diagnostic.end_character},
                    },
                    "severity": diagnostic.severity,
                    "message": diagnostic.message,
                })
            })
            .collect();
        self.send_request(
            "textDocument/codeAction",
            json!({
                "textDocument": { "uri": path_to_uri(path) },
                "range": {
                    "start": {"line": start.0, "character": start.1},
                    "end": {"line": end.0, "character": end.1},
                },
                "context": { "diagnostics": diagnostics, "triggerKind": 1 },
            }),
            path,
            PendingKind::CodeActions,
        )
    }

    /// Apply a direct edit or dispatch its server command.
    pub fn execute_code_action(
        &mut self,
        action: &CodeActionItem,
        path: &Path,
    ) -> Option<LspAction> {
        if let Some(edit) = &action.edit {
            if !edit.changes.is_empty() {
                return Some(LspAction::ApplyWorkspaceEdit {
                    changes: edit.changes.clone(),
                    label: format!("已应用: {}", action.title),
                });
            }
        }
        if let Some(command) = &action.command {
            let sent = self.send_request(
                "workspace/executeCommand",
                json!({
                    "command": command.command,
                    "arguments": command.arguments,
                }),
                path,
                PendingKind::ExecuteCommand {
                    title: action.title.clone(),
                },
            );
            if !sent {
                self.status = "无法向语言服务器发送代码动作".into();
            }
        }
        None
    }

    /// Process one server event and return the UI action it requires.
    pub fn handle_event(&mut self, event: ServiceEvent) -> Option<LspAction> {
        match event {
            ServiceEvent::Initialized(Ok(_)) => {
                self.ready = true;
                self.restart_attempt = 0;
                self.probe_until = None;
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
            ServiceEvent::Response { id, result } => {
                let Some(request) = self.pending.remove(&id) else {
                    self.stale_dropped += 1;
                    return None;
                };
                let current_version = self.versions.get(&request.path).copied().unwrap_or(0);
                if current_version != request.version {
                    self.stale_dropped += 1;
                    return None;
                }
                self.handle_response(request, result)
            }
            ServiceEvent::Notification { method, params } => {
                if method == "window/showMessage" {
                    let message = params
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("语言服务器发送了消息");
                    self.status = format!("LSP: {message}");
                } else if method == "window/logMessage" {
                    let message = params.get("message").and_then(Value::as_str).unwrap_or("");
                    if !message.is_empty() {
                        self.status = format!("LSP: {message}");
                    }
                }
                None
            }
            ServiceEvent::Error(error) => {
                self.status = format!("LSP 错误: {error}");
                // Give an exiting worker a short window in which the UI keeps
                // polling so thread completion is observed promptly.
                self.probe_until = Some(Instant::now() + Duration::from_millis(750));
                None
            }
        }
    }

    fn handle_response(
        &mut self,
        request: PendingRequest,
        result: Result<Value, String>,
    ) -> Option<LspAction> {
        match request.kind {
            PendingKind::Hover => {
                match result.ok().and_then(|value| parse_hover(&value)) {
                    Some(text) => {
                        self.hover = Some(text);
                        self.status = "悬停信息已返回".into();
                    }
                    None => self.status = "该位置没有悬停信息".into(),
                }
                None
            }
            PendingKind::Completion { prefix_chars } => {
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
            PendingKind::SignatureHelp => {
                match result.ok().and_then(|value| parse_signature_help(&value)) {
                    Some(state) => {
                        self.status = format!("{} 个参数提示", state.signatures.len());
                        self.signature_help = Some(state);
                    }
                    None => {
                        self.signature_help = None;
                        self.status = "该位置没有参数提示".into();
                    }
                }
                None
            }
            PendingKind::Definition => {
                let location = result.ok().and_then(|value| parse_definition(&value));
                match location {
                    Some(location) => Some(LspAction::GotoDefinition {
                        path: location.path,
                        line: location.line,
                        utf16_column: location.utf16_column,
                    }),
                    None => {
                        self.status = "没有找到定义".into();
                        None
                    }
                }
            }
            PendingKind::References => match result {
                Err(error) => {
                    self.status = format!("查找引用失败: {error}");
                    None
                }
                Ok(value) => {
                    let locations = parse_locations(&value);
                    if locations.is_empty() {
                        self.status = "没有找到引用".into();
                        None
                    } else {
                        self.status = format!("找到 {} 处引用", locations.len());
                        Some(LspAction::ShowReferences { locations })
                    }
                }
            },
            PendingKind::Formatting => match result {
                Err(error) => {
                    self.status = format!("格式化失败: {error}");
                    None
                }
                Ok(value) => {
                    let edits = parse_text_edit_array(&value);
                    if edits.is_empty() {
                        self.status = "文档已格式化（无变化）".into();
                        None
                    } else {
                        let mut changes = BTreeMap::new();
                        changes.insert(request.path, edits);
                        self.status = "格式化完成".into();
                        Some(LspAction::ApplyWorkspaceEdit {
                            changes,
                            label: "格式化文档".into(),
                        })
                    }
                }
            },
            PendingKind::Rename => match result {
                Err(error) => {
                    self.status = format!("重命名失败: {error}");
                    None
                }
                Ok(value) => match parse_workspace_edit(&value) {
                    Some(edit) if !edit.changes.is_empty() => {
                        self.status = "重命名完成".into();
                        Some(LspAction::ApplyWorkspaceEdit {
                            changes: edit.changes,
                            label: "重命名符号".into(),
                        })
                    }
                    _ => {
                        self.status = "没有可应用的名称修改".into();
                        None
                    }
                },
            },
            PendingKind::CodeActions => match result {
                Err(error) => {
                    self.status = format!("获取代码动作失败: {error}");
                    None
                }
                Ok(value) => {
                    let actions = parse_code_actions(&value);
                    if actions.is_empty() {
                        self.status = "该位置没有代码动作".into();
                        None
                    } else {
                        self.status = format!("{} 个代码动作", actions.len());
                        Some(LspAction::ShowCodeActions { actions })
                    }
                }
            },
            PendingKind::ExecuteCommand { title } => match result {
                Err(error) => {
                    self.status = format!("执行代码动作失败: {error}");
                    None
                }
                Ok(value) => {
                    if let Some(edit) = parse_workspace_edit(&value) {
                        if !edit.changes.is_empty() {
                            self.status = "代码动作已返回编辑".into();
                            return Some(LspAction::ApplyWorkspaceEdit {
                                changes: edit.changes,
                                label: format!("已应用: {title}"),
                            });
                        }
                    }
                    self.status = format!("已执行代码动作: {title}");
                    None
                }
            },
        }
    }
    /// Non-blocking poll for queued events, exit detection and scheduled restarts.
    pub fn poll(&mut self) -> (Vec<LspAction>, bool) {
        self.maybe_restart();
        let mut actions = Vec::new();
        let mut changed = false;
        while let Some(event) = self.service.as_ref().and_then(|service| service.try_recv()) {
            changed = true;
            if let Some(action) = self.handle_event(event) {
                actions.push(action);
            }
        }
        if self.service.as_ref().is_some_and(LspService::is_finished) {
            self.service.take();
            self.schedule_restart(None);
            changed = true;
        }
        self.maybe_restart();
        (actions, changed)
    }

    /// Blocking wait for one event (integration tests and smokes).
    pub fn recv_timeout(&mut self, timeout: Duration) -> Option<LspAction> {
        self.maybe_restart();
        let event = self.service.as_ref()?.recv_timeout(timeout)?;
        let action = self.handle_event(event);
        if self.service.as_ref().is_some_and(LspService::is_finished) {
            self.service.take();
            self.schedule_restart(None);
        }
        action
    }
}

fn restart_backoff(attempt: u32) -> Duration {
    let exponent = attempt.saturating_sub(1).min(4);
    Duration::from_millis(500u64 << exponent)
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

fn documentation_text(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(text) => (!text.trim().is_empty()).then(|| text.clone()),
        Value::Object(map) => map
            .get("value")
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty())
            .map(str::to_string),
        _ => None,
    }
}

fn char_offsets_for_label(signature: &str, parameter: &str) -> Option<(usize, usize)> {
    let byte_start = signature.find(parameter)?;
    let start = signature[..byte_start].chars().count();
    let end = start + parameter.chars().count();
    Some((start, end))
}

fn parse_signature_help(value: &Value) -> Option<SignatureHelpState> {
    let raw_signatures = value.get("signatures")?.as_array()?;
    let mut signatures = Vec::new();
    for raw in raw_signatures {
        let label = raw.get("label")?.as_str()?.to_string();
        let documentation = documentation_text(raw.get("documentation"));
        let label_chars = label.chars().count();
        let mut parameters = Vec::new();
        if let Some(raw_parameters) = raw.get("parameters").and_then(Value::as_array) {
            for parameter in raw_parameters {
                let (parameter_label, mut highlight) = match parameter.get("label")? {
                    Value::String(raw_label) => {
                        let highlight = char_offsets_for_label(&label, raw_label);
                        (raw_label.clone(), highlight)
                    }
                    Value::Array(bounds) if bounds.len() == 2 => {
                        let start = bounds[0].as_u64()? as usize;
                        let end = bounds[1].as_u64()? as usize;
                        let end = end.min(label_chars);
                        let start = start.min(end);
                        let text: String = label.chars().skip(start).take(end - start).collect();
                        (text, Some((start, end)))
                    }
                    _ => continue,
                };
                if highlight.is_none() {
                    highlight = char_offsets_for_label(&label, &parameter_label);
                }
                parameters.push(SignatureParameter {
                    label: parameter_label,
                    documentation: documentation_text(parameter.get("documentation")),
                    highlight,
                });
            }
        }
        signatures.push(SignatureItem {
            label,
            documentation,
            parameters,
        });
    }
    if signatures.is_empty() {
        return None;
    }
    let active_signature = value
        .get("activeSignature")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let active_signature = active_signature.min(signatures.len() - 1);
    let active_parameter = value
        .get("activeParameter")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let active_parameter = if signatures[active_signature].parameters.is_empty() {
        0
    } else {
        active_parameter.min(signatures[active_signature].parameters.len() - 1)
    };
    Some(SignatureHelpState {
        signatures,
        active_signature,
        active_parameter,
    })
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
                documentation: documentation_text(item.get("documentation")),
            })
        })
        .collect()
}

fn parse_location(value: &Value) -> Option<LspLocation> {
    let uri = value
        .get("uri")
        .or_else(|| value.get("targetUri"))?
        .as_str()?;
    let path = uri_to_path(uri)?;
    let path = std::fs::canonicalize(&path).unwrap_or(path);
    let start = value
        .pointer("/range/start")
        .or_else(|| value.pointer("/targetSelectionRange/start"))
        .or_else(|| value.pointer("/targetRange/start"))?;
    let (line, utf16_column) = position(start)?;
    Some(LspLocation {
        path,
        line,
        utf16_column,
    })
}

fn parse_definition(value: &Value) -> Option<LspLocation> {
    let first = value
        .as_array()
        .and_then(|items| items.first())
        .unwrap_or(value);
    parse_location(first)
}

fn parse_locations(value: &Value) -> Vec<LspLocation> {
    let items: Vec<&Value> = match value {
        Value::Array(items) => items.iter().collect(),
        Value::Null => Vec::new(),
        other => vec![other],
    };
    let mut locations: Vec<LspLocation> = items.into_iter().filter_map(parse_location).collect();
    locations.sort();
    locations.dedup();
    locations
}

fn parse_text_edit(value: &Value) -> Option<LspTextEdit> {
    let (start_line, start_character) = position(value.pointer("/range/start")?)?;
    let (end_line, end_character) = position(value.pointer("/range/end")?)?;
    let new_text = value.get("newText")?.as_str()?.to_string();
    Some(LspTextEdit {
        start_line,
        start_character,
        end_line,
        end_character,
        new_text,
    })
}

fn parse_text_edit_array(value: &Value) -> Vec<LspTextEdit> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(parse_text_edit)
        .collect()
}

fn parse_workspace_edit(value: &Value) -> Option<WorkspaceEdit> {
    let mut changes: BTreeMap<PathBuf, Vec<LspTextEdit>> = BTreeMap::new();
    if let Some(entries) = value.get("changes").and_then(Value::as_object) {
        for (uri, edits) in entries {
            let Some(path) = uri_to_path(uri) else {
                continue;
            };
            let path = std::fs::canonicalize(&path).unwrap_or(path);
            let parsed = parse_text_edit_array(edits);
            if !parsed.is_empty() {
                changes.entry(path).or_default().extend(parsed);
            }
        }
    }
    if let Some(document_changes) = value.get("documentChanges").and_then(Value::as_array) {
        for change in document_changes {
            let Some(uri) = change.pointer("/textDocument/uri").and_then(Value::as_str) else {
                continue;
            };
            let Some(path) = uri_to_path(uri) else {
                continue;
            };
            let path = std::fs::canonicalize(&path).unwrap_or(path);
            let Some(edits) = change.get("edits") else {
                continue;
            };
            let parsed = parse_text_edit_array(edits);
            if !parsed.is_empty() {
                changes.entry(path).or_default().extend(parsed);
            }
        }
    }
    Some(WorkspaceEdit { changes })
}

fn parse_command(value: &Value) -> Option<LspCommand> {
    let command = value.get("command")?.as_str()?.to_string();
    Some(LspCommand {
        title: value
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or(&command)
            .to_string(),
        command,
        arguments: value
            .get("arguments")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
    })
}

fn parse_code_actions(value: &Value) -> Vec<CodeActionItem> {
    let Some(items) = value.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let title = item.get("title")?.as_str()?.to_string();
            let edit = item.get("edit").and_then(parse_workspace_edit);
            let command = item.get("command").and_then(|command| {
                if command.is_string() {
                    parse_command(item)
                } else {
                    parse_command(command)
                }
            });
            if edit.is_none() && command.is_none() {
                return None;
            }
            Some(CodeActionItem {
                title,
                kind: item.get("kind").and_then(Value::as_str).map(str::to_string),
                is_preferred: item
                    .get("isPreferred")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                edit,
                command,
            })
        })
        .collect()
}

/// Convert a character column to an LSP UTF-16 column.
pub fn utf16_column(line: &str, char_column: usize) -> u32 {
    line.chars()
        .take(char_column)
        .map(|ch| ch.len_utf16() as u32)
        .sum()
}

/// Convert an LSP UTF-16 column to an editor character column.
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
    fn parses_signature_help_ranges_documentation_and_active_indices() {
        let value = json!({
            "signatures": [
                {
                    "label": "fn demo(x: i32, name: &str) -> i32",
                    "documentation": {"kind": "markdown", "value": "first docs"},
                    "parameters": [
                        {"label": [8, 14], "documentation": {"kind": "markdown", "value": "x docs"}},
                        {"label": "name: &str", "documentation": "name docs"}
                    ]
                },
                {
                    "label": "fn demo(value: Vec<u8>)",
                    "documentation": "second docs",
                    "activeParameter": 0,
                    "parameters": [{"label": [8, 22]}]
                }
            ],
            "activeSignature": 1,
            "activeParameter": 9
        });
        let state = parse_signature_help(&value).expect("signature help");
        assert_eq!(state.active_signature, 1);
        assert_eq!(state.active_parameter, 0);
        assert_eq!(state.signatures.len(), 2);
        assert_eq!(
            state.signatures[0].documentation.as_deref(),
            Some("first docs")
        );
        assert_eq!(state.signatures[0].parameters[0].label, "x: i32");
        assert_eq!(state.signatures[0].parameters[0].highlight, Some((8, 14)));
        assert_eq!(
            state.signatures[0].parameters[0].documentation.as_deref(),
            Some("x docs")
        );
        assert_eq!(state.signatures[0].parameters[1].highlight, Some((16, 26)));
        assert_eq!(state.signatures[1].label, "fn demo(value: Vec<u8>)");
        assert_eq!(state.signatures[1].parameters[0].label, "value: Vec<u8>");
        assert_eq!(
            state.signatures[1].documentation.as_deref(),
            Some("second docs")
        );

        let clamped = parse_signature_help(&json!({
            "signatures": [{"label": "f(a)", "parameters": [{"label": "a"}]}],
            "activeSignature": 99,
            "activeParameter": 99
        }))
        .unwrap();
        assert_eq!(clamped.active_signature, 0);
        assert_eq!(clamped.active_parameter, 0);
        assert!(parse_signature_help(&json!({"signatures": []})).is_none());
    }

    #[test]
    fn parses_completion_items_and_definition() {
        let completion = json!({"items": [
            {"label": "println!", "kind": 15, "insertText": "println!($0)", "documentation": "Print to stdout"},
            {"label": "push", "detail": "Vec::push", "textEdit": {"newText": "push"}, "documentation": {"kind": "markdown", "value": "Appends **value**"}}
        ]});
        let items = parse_completions(&completion);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].insert_text, "println!($0)");
        assert_eq!(items[0].documentation.as_deref(), Some("Print to stdout"));
        assert_eq!(items[1].detail, "Vec::push");
        assert_eq!(items[1].documentation.as_deref(), Some("Appends **value**"));

        let location = json!({
            "uri": "file:///D:/work/demo/src/main.rs",
            "range": {"start": {"line": 10, "character": 2}, "end": {"line": 10, "character": 6}}
        });
        let parsed = parse_definition(&location).unwrap();
        assert_eq!(parsed.path, PathBuf::from("D:/work/demo/src/main.rs"));
        assert_eq!((parsed.line, parsed.utf16_column), (10, 2));
    }

    #[test]
    fn parses_references_location_links_and_deduplicates() {
        let value = json!([
            {"uri": "file:///D:/work/b.rs", "range": {"start": {"line": 4, "character": 1}, "end": {"line": 4, "character": 5}}},
            {"targetUri": "file:///D:/work/a.rs", "targetSelectionRange": {"start": {"line": 1, "character": 2}, "end": {"line": 1, "character": 5}}, "targetRange": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 5}}},
            {"uri": "file:///D:/work/b.rs", "range": {"start": {"line": 4, "character": 1}, "end": {"line": 4, "character": 5}}}
        ]);
        let locations = parse_locations(&value);
        assert_eq!(locations.len(), 2);
        assert_eq!(locations[0].path, PathBuf::from("D:/work/a.rs"));
        assert_eq!(locations[0].line, 1);
        assert_eq!(locations[1].path, PathBuf::from("D:/work/b.rs"));
    }

    #[test]
    fn parses_formatting_and_document_change_workspace_edits() {
        let formatting = json!([
            {"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 3}}, "newText": "fn"}
        ]);
        let edits = parse_text_edit_array(&formatting);
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].new_text, "fn");

        let workspace = json!({
            "documentChanges": [{
                "textDocument": {"uri": "file:///D:/work/src/main.rs", "version": 3},
                "edits": [{"range": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 2}}, "newText": "new_name"}]
            }]
        });
        let edit = parse_workspace_edit(&workspace).unwrap();
        let edits = edit.changes.values().next().unwrap();
        assert_eq!(edits[0].new_text, "new_name");
    }

    #[test]
    fn parses_code_actions_with_edits_and_commands() {
        let value = json!([
            {
                "title": "Import foo",
                "kind": "quickfix",
                "isPreferred": true,
                "edit": {
                    "changes": {
                        "file:///D:/work/src/main.rs": [
                            {"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}, "newText": "use foo::Bar;\n"}
                        ]
                    }
                }
            },
            {
                "title": "Run assist",
                "command": {"title": "Run assist", "command": "rust-analyzer.runAssist", "arguments": [{"id": 1}]}
            },
            {"title": "Unavailable"}
        ]);
        let actions = parse_code_actions(&value);
        assert_eq!(actions.len(), 2);
        assert!(actions[0].is_preferred);
        assert_eq!(actions[0].edit.as_ref().unwrap().changes.len(), 1);
        assert_eq!(
            actions[1].command.as_ref().unwrap().command,
            "rust-analyzer.runAssist"
        );
    }

    #[test]
    fn restart_backoff_is_exponential_and_capped() {
        assert_eq!(restart_backoff(0), Duration::from_millis(500));
        assert_eq!(restart_backoff(1), Duration::from_millis(500));
        assert_eq!(restart_backoff(2), Duration::from_millis(1000));
        assert_eq!(restart_backoff(3), Duration::from_millis(2000));
        assert_eq!(restart_backoff(4), Duration::from_millis(4000));
        assert_eq!(restart_backoff(5), Duration::from_millis(8000));
        assert_eq!(restart_backoff(50), Duration::from_millis(8000));
    }

    #[test]
    fn failed_respawn_schedules_another_backoff() {
        let root = std::env::temp_dir();
        let mut manager = LspManager::disabled("test");
        manager.launch = Some(LspLaunchConfig {
            command: root.join("definitely-missing-rustcode-lsp-binary"),
            args: Vec::new(),
            cwd: root.clone(),
            root,
        });
        manager.restart_attempt = 1;
        manager.next_restart_at = Some(Instant::now() - Duration::from_millis(1));
        manager.maybe_restart();
        assert_eq!(manager.restart_count, 0);
        assert_eq!(manager.restart_attempt, 2);
        assert!(manager
            .next_restart_at
            .is_some_and(|deadline| deadline > Instant::now()));
        assert!(
            manager.status.contains("重启失败"),
            "status={}",
            manager.status
        );
    }

    #[test]
    fn stale_response_is_dropped_after_document_version_changes() {
        let document = std::env::temp_dir().join("rc-lsp-stale-test.rs");
        let mut manager = LspManager::disabled("test");
        manager.ready = true;
        manager.versions.insert(document.clone(), 2);
        manager.pending.insert(
            9,
            PendingRequest {
                kind: PendingKind::Definition,
                path: document,
                version: 1,
            },
        );
        let action = manager.handle_event(ServiceEvent::Response {
            id: 9,
            result: Ok(json!({
                "uri": "file:///D:/work/main.rs",
                "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}}
            })),
        });
        assert!(action.is_none());
        assert_eq!(manager.stale_responses_dropped(), 1);
        assert!(manager.pending.is_empty());
    }
}
