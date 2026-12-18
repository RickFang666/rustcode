//! 轻量 LSP 客户端。
//!
//! 目标不是实现完整 LSP SDK，而是把「进程生命周期 + JSON-RPC 分帧 + 请求/通知调度」
//! 这条最容易出问题的链路做扎实：
//!
//! - 独立读取线程解析 `Content-Length` 帧，UI/调用方永远不阻塞在 IO 上；
//! - `request()` 支持**超时**与**通知旁路**（服务器推送的诊断不会打断等待）；
//! - 崩溃后可重新 `spawn`，由上层 `LanguageServerManager` 做退避重启（M2）。
//!
//! ```no_run
//! use rc_lsp::LspClient;
//! let mut client = LspClient::spawn("rust-analyzer", &[]).unwrap();
//! client.initialize(std::path::Path::new(".")).unwrap();
//! ```

use std::io::{self, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::Duration;

use rc_proto::{Message, Notification, Request};
use serde_json::{json, Value};

/// LSP 客户端错误。
#[derive(Debug, thiserror::Error)]
pub enum LspError {
    #[error("spawn/io failed: {0}")]
    Io(#[from] io::Error),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("server returned error {code}: {message}")]
    Rpc { code: i64, message: String },
    #[error("timed out waiting for response to `{0}`")]
    Timeout(String),
    #[error("server closed the connection")]
    Disconnected,
}

/// 与一个语言服务器进程的连接。
pub struct LspClient {
    child: Child,
    stdin: ChildStdin,
    inbox: Receiver<Message>,
    /// 请求过程中收到的通知（诊断、进度等），由调用方按需取走。
    notifications: Vec<Notification>,
    next_id: u64,
    /// `initialize` 返回的能力对象。
    pub server_capabilities: Value,
    /// 默认请求超时。
    pub request_timeout: Duration,
}

impl std::fmt::Debug for LspClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LspClient")
            .field("pid", &self.child.id())
            .field("next_id", &self.next_id)
            .finish_non_exhaustive()
    }
}

impl LspClient {
    /// 启动语言服务器子进程。
    pub fn spawn(command: impl AsRef<Path>, args: &[String]) -> Result<Self, LspError> {
        Self::spawn_with_cwd(command, args, None)
    }

    /// 在指定工作目录下启动语言服务器。
    pub fn spawn_with_cwd(
        command: impl AsRef<Path>,
        args: &[String],
        cwd: Option<&Path>,
    ) -> Result<Self, LspError> {
        let mut cmd = Command::new(command.as_ref());
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }

        let mut child = cmd.spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| LspError::Protocol("no stdin pipe".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| LspError::Protocol("no stdout pipe".into()))?;

        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("lsp-reader".into())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                // EOF 或帧错误时退出线程，request 会得到 Disconnected
                while let Ok(msg) = rc_proto::read_message(&mut reader) {
                    if tx.send(msg).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| LspError::Protocol(format!("failed to spawn reader thread: {e}")))?;

        Ok(Self {
            child,
            stdin,
            inbox: rx,
            notifications: Vec::new(),
            next_id: 1,
            server_capabilities: Value::Null,
            request_timeout: Duration::from_secs(10),
        })
    }

    /// 发送 `initialize` 并返回服务器能力。
    pub fn initialize(&mut self, root: &Path) -> Result<Value, LspError> {
        let root_path = root.to_string_lossy().to_string();
        let root_uri = path_to_uri(root);
        let params = json!({
            "processId": std::process::id(),
            "clientInfo": { "name": "rustcode", "version": env!("CARGO_PKG_VERSION") },
            "rootPath": root_path,
            "rootUri": root_uri,
            "workspaceFolders": [
                { "uri": root_uri, "name": root.file_name().map(|n| n.to_string_lossy()).unwrap_or_default() }
            ],
            "capabilities": client_capabilities(),
        });

        let result = self.request("initialize", params)?;
        self.server_capabilities = result.get("capabilities").cloned().unwrap_or(Value::Null);
        // 按协议要求，initialize 之后必须发送 initialized 通知
        self.notify("initialized", json!({}))?;
        Ok(self.server_capabilities.clone())
    }

    /// 发送 `textDocument/didOpen`。
    pub fn did_open(
        &mut self,
        path: &Path,
        language_id: &str,
        version: i32,
        text: &str,
    ) -> Result<(), LspError> {
        let params = json!({
            "textDocument": {
                "uri": path_to_uri(path),
                "languageId": language_id,
                "version": version,
                "text": text,
            }
        });
        self.notify("textDocument/didOpen", params)
    }

    /// 发送 `textDocument/didChange`（整篇同步，M2 改为增量）。
    pub fn did_change_full(
        &mut self,
        path: &Path,
        version: i32,
        text: &str,
    ) -> Result<(), LspError> {
        let params = json!({
            "textDocument": { "uri": path_to_uri(path), "version": version },
            "contentChanges": [{ "text": text }],
        });
        self.notify("textDocument/didChange", params)
    }

    /// 发送 `textDocument/didClose`。
    pub fn did_close(&mut self, path: &Path) -> Result<(), LspError> {
        self.notify(
            "textDocument/didClose",
            json!({ "textDocument": { "uri": path_to_uri(path) } }),
        )
    }

    /// 发送通知（不等待回复）。
    pub fn notify(&mut self, method: &str, params: Value) -> Result<(), LspError> {
        let msg = Message::Notification(Notification::new(method, params));
        rc_proto::write_message(&mut self.stdin, &msg)
            .map_err(|e| LspError::Protocol(e.to_string()))
    }

    /// 发送请求并等待匹配 id 的响应。
    ///
    /// 等待期间收到的通知会缓存在 [`LspClient::take_notifications`] 中。
    pub fn request(&mut self, method: &str, params: Value) -> Result<Value, LspError> {
        let id = self.next_id;
        self.next_id += 1;

        let msg = Message::Request(Request::new(id, method, params));
        rc_proto::write_message(&mut self.stdin, &msg)
            .map_err(|e| LspError::Protocol(e.to_string()))?;

        let deadline = self.request_timeout;
        loop {
            match self.inbox.recv_timeout(deadline) {
                Ok(Message::Response(resp)) => {
                    if resp.id != id {
                        continue; // 其他请求的响应，忽略
                    }
                    if let Some(err) = resp.error {
                        return Err(LspError::Rpc {
                            code: err.code,
                            message: err.message,
                        });
                    }
                    return Ok(resp.result.unwrap_or(Value::Null));
                }
                Ok(Message::Notification(n)) => {
                    self.notifications.push(n);
                }
                Ok(Message::Request(_)) => {
                    // 服务器反向请求（workspace/configuration 等），M2 再实现
                }
                Err(RecvTimeoutError::Timeout) => {
                    return Err(LspError::Timeout(method.to_string()))
                }
                Err(RecvTimeoutError::Disconnected) => return Err(LspError::Disconnected),
            }
        }
    }

    /// 取走等待期间积累的通知。
    pub fn take_notifications(&mut self) -> Vec<Notification> {
        std::mem::take(&mut self.notifications)
    }

    /// 按协议顺序关闭：`shutdown` 请求 + `exit` 通知。
    pub fn shutdown(&mut self) -> Result<(), LspError> {
        let _ = self.request("shutdown", Value::Null);
        let _ = self.notify("exit", Value::Null);
        Ok(())
    }

    /// 子进程 PID。
    pub fn pid(&self) -> Option<u32> {
        Some(self.child.id())
    }

    /// 强制结束进程。
    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for LspClient {
    fn drop(&mut self) {
        // 优先礼貌关闭，超时则强杀，避免残留进程
        let _ = self.notify("exit", Value::Null);
        let _ = self.stdin.flush();
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// 声明客户端能力。
fn client_capabilities() -> Value {
    json!({
        "textDocument": {
            "synchronization": { "dynamicRegistration": false, "didSave": true },
            "hover": { "contentFormat": ["markdown", "plaintext"] },
            "completion": { "completionItem": { "snippetSupport": true } },
            "signatureHelp": {},
            "definition": { "linkSupport": true },
            "typeDefinition": {},
            "implementation": {},
            "references": {},
            "documentSymbol": {},
            "rename": {},
            "codeAction": {},
            "formatting": {},
            "rangeFormatting": {},
            "publishDiagnostics": { "relatedInformation": true },
        },
        "workspace": {
            "applyEdit": true,
            "workspaceFolders": true,
            "configuration": true,
        },
        "window": { "showMessage": {}, "showDocument": {} },
    })
}

/// 把本地路径转换为 `file://` URI。
pub fn path_to_uri(path: &Path) -> String {
    let mut out = String::from("file://");
    let path_str = path.to_string_lossy().replace('\\', "/");
    // Windows: file:///D:/x
    if path_str.starts_with('/') {
        out.push_str(&path_str);
    } else {
        out.push('/');
        out.push_str(&path_str);
    }
    out
}

/// 把 `file://` URI 转回本地路径（仅处理常见形式）。
pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let rest = rest.strip_prefix('/').unwrap_or(rest);
    Some(PathBuf::from(rest.replace("%20", " ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_round_trip() {
        let path = Path::new("D:/work/demo/src/main.rs");
        let uri = path_to_uri(path);
        assert_eq!(uri, "file:///D:/work/demo/src/main.rs");
        assert_eq!(
            uri_to_path(&uri).unwrap(),
            PathBuf::from("D:/work/demo/src/main.rs")
        );
    }

    #[test]
    fn windows_drive_uri() {
        let path = Path::new(r"D:\work\demo");
        assert_eq!(path_to_uri(path), "file:///D:/work/demo");
    }

    #[test]
    fn spawn_reports_missing_binary() {
        let err = LspClient::spawn("definitely-not-a-real-lsp-binary-xyz", &[]);
        assert!(err.is_err());
    }
}
