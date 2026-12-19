//! 轻量 LSP 客户端。
//!
//! 目标不是实现完整 LSP SDK，而是把「进程生命周期 + JSON-RPC 分帧 + 请求/通知调度」
//! 这条最容易出问题的链路做扎实：
//!
//! - 独立读取线程解析 `Content-Length` 帧，UI/调用方永远不阻塞在 IO 上；
//! - `request()` 支持**超时**与**通知旁路**（服务器推送的诊断不会打断等待）；
//! - 传输可替换：子进程 stdio、socket、内存管道（测试）都走同一套逻辑；
//! - 崩溃后可重新 `spawn`，由上层 `LanguageServerManager` 做退避重启（M2）。
//!
//! ```no_run
//! use rc_lsp::LspClient;
//! let mut client = LspClient::spawn("rust-analyzer", &[]).unwrap();
//! client.initialize(std::path::Path::new(".")).unwrap();
//! ```

pub mod service;

pub use service::{LspService, ServiceCommand, ServiceEvent};

use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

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

/// 与一个语言服务器的连接。
///
/// 通常通过 [`LspClient::spawn`] 连接子进程；测试或自定义传输
/// （socket、内存管道）可以用 [`LspClient::from_streams`]。
pub struct LspClient {
    child: Option<Child>,
    writer: Box<dyn Write + Send>,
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
            .field("pid", &self.child.as_ref().map(Child::id))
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

        let mut client = Self::from_streams(stdout, stdin);
        client.child = Some(child);
        Ok(client)
    }

    /// 用自定义读写流创建客户端（测试、socket、内存管道）。
    pub fn from_streams<R, W>(reader: R, writer: W) -> Self
    where
        R: Read + Send + 'static,
        W: Write + Send + 'static,
    {
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("lsp-reader".into())
            .spawn(move || {
                let mut reader = BufReader::new(reader);
                // EOF 或帧错误时退出线程，request 会得到 Disconnected
                while let Ok(msg) = rc_proto::read_message(&mut reader) {
                    if tx.send(msg).is_err() {
                        break;
                    }
                }
            })
            .expect("failed to spawn lsp reader thread");

        Self {
            child: None,
            writer: Box::new(writer),
            inbox: rx,
            notifications: Vec::new(),
            next_id: 1,
            server_capabilities: Value::Null,
            request_timeout: Duration::from_secs(10),
        }
    }

    /// 发送 `initialize` 并返回服务器能力。
    pub fn initialize(&mut self, root: &Path) -> Result<Value, LspError> {
        let absolute_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let root_path = absolute_root.to_string_lossy().to_string();
        let root_uri = path_to_uri(&absolute_root);
        let params = json!({
            "processId": std::process::id(),
            "clientInfo": { "name": "rustcode", "version": env!("CARGO_PKG_VERSION") },
            "rootPath": root_path,
            "rootUri": root_uri,
            "workspaceFolders": [
                { "uri": root_uri, "name": absolute_root.file_name().map(|n| n.to_string_lossy()).unwrap_or_default() }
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
        rc_proto::write_message(&mut self.writer, &msg)
            .map_err(|e| LspError::Protocol(e.to_string()))
    }

    /// 发送请求并等待匹配 id 的响应。
    ///
    /// 等待期间收到的通知会缓存在 [`LspClient::take_notifications`] 中。
    pub fn request(&mut self, method: &str, params: Value) -> Result<Value, LspError> {
        let id = self.next_id;
        self.next_id += 1;

        let msg = Message::Request(Request::new(id, method, params));
        rc_proto::write_message(&mut self.writer, &msg)
            .map_err(|e| LspError::Protocol(e.to_string()))?;

        let deadline = Instant::now() + self.request_timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(LspError::Timeout(method.to_string()));
            }
            match self.inbox.recv_timeout(remaining) {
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

    /// 非阻塞（可带短超时）读取服务器主动推送的通知。
    pub fn poll_notification(&mut self, timeout: Duration) -> Option<Notification> {
        match self.inbox.recv_timeout(timeout) {
            Ok(Message::Notification(notification)) => Some(notification),
            _ => None,
        }
    }

    /// 按协议顺序关闭：`shutdown` 请求 + `exit` 通知。
    pub fn shutdown(&mut self) -> Result<(), LspError> {
        let _ = self.request("shutdown", Value::Null);
        let _ = self.notify("exit", Value::Null);
        Ok(())
    }

    /// 子进程 PID（自定义传输时为 `None`）。
    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    /// 强制结束进程（自定义传输时无操作）。
    pub fn kill(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for LspClient {
    fn drop(&mut self) {
        // 优先礼貌关闭，超时则强杀，避免残留进程
        let _ = self.notify("exit", Value::Null);
        let _ = self.writer.flush();
        if let Some(child) = self.child.as_mut() {
            if child.try_wait().ok().flatten().is_none() {
                let _ = child.kill();
                let _ = child.wait();
            }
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

/// 把本地路径转换为符合 RFC 8089 的 file URI。
pub fn path_to_uri(path: &Path) -> String {
    let path_str = path.to_string_lossy().replace('\\', "/");
    let mut out = String::from("file://");
    if !path_str.starts_with('/') {
        out.push('/');
    }

    for &byte in path_str.as_bytes() {
        // path 中保留 unreserved、分隔符和 Windows 盘符冒号；
        // 空格、#、?、% 与非 ASCII UTF-8 字节必须百分号编码。
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/' | b':') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// 把 file URI 转回本地路径，支持 UTF-8 百分号解码。
pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let bytes = rest.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] == b'%' {
            let high = char::from(*bytes.get(i + 1)?).to_digit(16)?;
            let low = char::from(*bytes.get(i + 2)?).to_digit(16)?;
            decoded.push(((high << 4) | low) as u8);
            i += 3;
        } else {
            decoded.push(bytes[i]);
            i += 1;
        }
    }

    let mut path = String::from_utf8(decoded).ok()?;
    // Windows 的 file:///D:/x 需要去掉盘符前的斜杠；Unix 的 /tmp/x 必须保留。
    #[cfg(windows)]
    if path.starts_with('/')
        && path.as_bytes().get(1).is_some_and(u8::is_ascii_alphabetic)
        && path.as_bytes().get(2) == Some(&b':')
    {
        path.remove(0);
    }
    Some(PathBuf::from(path))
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
    fn uri_encoding_and_unix_absolute_paths() {
        assert_eq!(
            path_to_uri(Path::new("/tmp/a b/中.rs")),
            "file:///tmp/a%20b/%E4%B8%AD.rs"
        );
        assert_eq!(
            uri_to_path("file:///tmp/a%20b/%E4%B8%AD.rs").unwrap(),
            PathBuf::from("/tmp/a b/中.rs")
        );

        let win = Path::new("D:/a b/#x.rs");
        assert_eq!(path_to_uri(win), "file:///D:/a%20b/%23x.rs");
        assert_eq!(
            uri_to_path(&path_to_uri(win)).unwrap(),
            PathBuf::from("D:/a b/#x.rs")
        );
    }

    #[test]
    fn spawn_reports_missing_binary() {
        let err = LspClient::spawn("definitely-not-a-real-lsp-binary-xyz", &[]);
        assert!(err.is_err());
    }
}
