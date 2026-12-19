//! 后台 LSP 服务工作线程。
//!
//! GUI 线程只发送命令、轮询事件；initialize、文档同步、请求等待都在本线程完成。

use std::path::Path;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::Value;

use crate::LspClient;

/// 发给语言服务器的命令。
#[derive(Debug, Clone)]
pub enum ServiceCommand {
    Notify {
        method: String,
        params: Value,
    },
    Request {
        id: u64,
        method: String,
        params: Value,
    },
    Stop,
}

/// 语言服务器回传的事件。
#[derive(Debug, Clone)]
pub enum ServiceEvent {
    Initialized(Result<Value, String>),
    Diagnostics {
        uri: String,
        diagnostics: Vec<Value>,
    },
    Response {
        id: u64,
        result: Result<Value, String>,
    },
    Notification {
        method: String,
        params: Value,
    },
    Error(String),
}

/// 后台语言服务器服务句柄。
pub struct LspService {
    commands: Sender<ServiceCommand>,
    events: Receiver<ServiceEvent>,
    worker: Option<JoinHandle<()>>,
    pub server_name: String,
}

impl std::fmt::Debug for LspService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LspService")
            .field("server_name", &self.server_name)
            .finish_non_exhaustive()
    }
}

impl LspService {
    /// 启动语言服务器并在工作线程中完成 initialize。
    pub fn spawn(
        command: impl AsRef<Path>,
        args: &[String],
        cwd: Option<&Path>,
        root: &Path,
    ) -> Result<Self, String> {
        let server_name = command.as_ref().to_string_lossy().into_owned();
        let mut client =
            LspClient::spawn_with_cwd(command, args, cwd).map_err(|e| e.to_string())?;
        client.request_timeout = Duration::from_secs(8);
        Ok(Self::from_client(client, root, server_name))
    }

    /// 用已建立的客户端启动工作线程（便于内存传输测试）。
    pub fn from_client(mut client: LspClient, root: &Path, server_name: String) -> Self {
        let (command_tx, command_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        let root = root.to_path_buf();

        let worker = std::thread::Builder::new()
            .name("rc-lsp-service".into())
            .spawn(move || {
                run_worker(&mut client, &root, &command_rx, &event_tx);
            })
            .expect("failed to spawn LSP worker");

        Self {
            commands: command_tx,
            events: event_rx,
            worker: Some(worker),
            server_name,
        }
    }

    pub fn notify(&self, method: impl Into<String>, params: Value) -> bool {
        self.commands
            .send(ServiceCommand::Notify {
                method: method.into(),
                params,
            })
            .is_ok()
    }

    pub fn request(&self, id: u64, method: impl Into<String>, params: Value) -> bool {
        self.commands
            .send(ServiceCommand::Request {
                id,
                method: method.into(),
                params,
            })
            .is_ok()
    }

    /// 非阻塞取一条事件。
    pub fn try_recv(&self) -> Option<ServiceEvent> {
        self.events.try_recv().ok()
    }

    /// 带超时取一条事件。
    pub fn recv_timeout(&self, timeout: Duration) -> Option<ServiceEvent> {
        self.events.recv_timeout(timeout).ok()
    }

    /// 主动停止并等待线程退出（超时由客户端请求超时决定）。
    pub fn shutdown(mut self) {
        let _ = self.commands.send(ServiceCommand::Stop);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for LspService {
    fn drop(&mut self) {
        let _ = self.commands.send(ServiceCommand::Stop);
    }
}

fn run_worker(
    client: &mut LspClient,
    root: &Path,
    commands: &Receiver<ServiceCommand>,
    events: &Sender<ServiceEvent>,
) {
    match client.initialize(root) {
        Ok(capabilities) => {
            if events
                .send(ServiceEvent::Initialized(Ok(capabilities)))
                .is_err()
            {
                return;
            }
        }
        Err(error) => {
            // stderr 读取线程可能比 EOF 检测稍晚，短暂等待以带回真实错误。
            std::thread::sleep(Duration::from_millis(30));
            let stderr = client.stderr_tail();
            let message = if stderr.is_empty() {
                error.to_string()
            } else {
                format!("{error}; stderr: {stderr}")
            };
            let _ = events.send(ServiceEvent::Initialized(Err(message)));
            return;
        }
    }

    loop {
        match commands.recv_timeout(Duration::from_millis(20)) {
            Ok(ServiceCommand::Notify { method, params }) => {
                if let Err(error) = client.notify(&method, params) {
                    let _ = events.send(ServiceEvent::Error(error.to_string()));
                }
            }
            Ok(ServiceCommand::Request { id, method, params }) => {
                let result = client.request(&method, params).map_err(|e| e.to_string());
                drain_notifications(client, events);
                if events.send(ServiceEvent::Response { id, result }).is_err() {
                    break;
                }
                continue;
            }
            Ok(ServiceCommand::Stop) | Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }

        drain_notifications(client, events);
    }

    let _ = client.shutdown();
}

fn drain_notifications(client: &mut LspClient, events: &Sender<ServiceEvent>) {
    let mut pending = client.take_notifications();
    while let Some(notification) = client.poll_notification(Duration::ZERO) {
        pending.push(notification);
    }
    for notification in pending {
        let _ = events.send(notification_to_event(notification));
    }
}

fn notification_to_event(notification: rc_proto::Notification) -> ServiceEvent {
    if notification.method == "textDocument/publishDiagnostics" {
        let uri = notification
            .params
            .get("uri")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let diagnostics = notification
            .params
            .get("diagnostics")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        ServiceEvent::Diagnostics { uri, diagnostics }
    } else {
        ServiceEvent::Notification {
            method: notification.method,
            params: notification.params,
        }
    }
}

/// 查找 rust-analyzer：优先使用 RUSTUP_HOME 下已安装的真实二进制，
/// 找不到时回退到 PATH 中的 rust-analyzer（rustup 代理）。
pub fn rust_analyzer_command() -> PathBuf {
    let executable = if cfg!(windows) {
        "rust-analyzer.exe"
    } else {
        "rust-analyzer"
    };
    if let Some(home) = std::env::var_os("RUSTUP_HOME") {
        let toolchains = PathBuf::from(home).join("toolchains");
        if let Ok(entries) = std::fs::read_dir(toolchains) {
            let mut candidates: Vec<PathBuf> = entries
                .flatten()
                .map(|entry| entry.path().join("bin").join(executable))
                .filter(|path| path.is_file())
                .collect();
            candidates.sort();
            if let Some(path) = candidates
                .iter()
                .find(|path| path.to_string_lossy().contains("stable"))
                .or_else(|| candidates.first())
            {
                return path.clone();
            }
        }
    }
    PathBuf::from(executable)
}
