//! 后台 LSP 服务工作线程。
//!
//! GUI 线程只发送命令、轮询事件；initialize、文档同步、请求等待都在本线程完成。

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rc_proto::Message;
use serde_json::{json, Value};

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
    Cancel {
        id: u64,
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
    /// OS process id of the spawned language server, when available.
    pub pid: Option<u32>,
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
        Self::spawn_with_options(command, args, cwd, root, &BTreeMap::new(), None)
    }

    /// Spawn with per-server environment overrides and `initializationOptions`.
    pub fn spawn_with_options(
        command: impl AsRef<Path>,
        args: &[String],
        cwd: Option<&Path>,
        root: &Path,
        env: &BTreeMap<String, String>,
        initialization_options: Option<&Value>,
    ) -> Result<Self, String> {
        let server_name = command.as_ref().to_string_lossy().into_owned();
        let mut client =
            LspClient::spawn_with_env(command, args, cwd, env).map_err(|e| e.to_string())?;
        client.request_timeout = Duration::from_secs(8);
        Ok(Self::from_client_with_options(
            client,
            root,
            server_name,
            initialization_options.cloned(),
        ))
    }

    /// 用已建立的客户端启动工作线程（便于内存传输测试）。
    pub fn from_client(client: LspClient, root: &Path, server_name: String) -> Self {
        Self::from_client_with_options(client, root, server_name, None)
    }

    pub fn from_client_with_options(
        mut client: LspClient,
        root: &Path,
        server_name: String,
        initialization_options: Option<Value>,
    ) -> Self {
        let pid = client.pid();
        let (command_tx, command_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        let root = root.to_path_buf();

        let worker = std::thread::Builder::new()
            .name("rc-lsp-service".into())
            .spawn(move || {
                run_worker(
                    &mut client,
                    &root,
                    &command_rx,
                    &event_tx,
                    initialization_options.as_ref(),
                );
            })
            .expect("failed to spawn LSP worker");

        Self {
            commands: command_tx,
            events: event_rx,
            worker: Some(worker),
            server_name,
            pid,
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

    /// 取消仍在等待响应的请求；服务器随后返回的陈旧响应会被丢弃。
    pub fn cancel_request(&self, id: u64) -> bool {
        self.commands.send(ServiceCommand::Cancel { id }).is_ok()
    }

    /// 后台工作线程是否已经退出（用于上层检测崩溃并退避重启）。
    pub fn is_finished(&self) -> bool {
        self.worker
            .as_ref()
            .is_some_and(std::thread::JoinHandle::is_finished)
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

const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Debug)]
struct PendingRequest {
    method: String,
    deadline: Instant,
}

fn run_worker(
    client: &mut LspClient,
    root: &Path,
    commands: &Receiver<ServiceCommand>,
    events: &Sender<ServiceEvent>,
    initialization_options: Option<&Value>,
) {
    match client.initialize_with_options(root, initialization_options) {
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

    let mut pending: HashMap<u64, PendingRequest> = HashMap::new();
    loop {
        let mut stop = false;
        // Drain a bounded batch so a continuously busy client cannot starve
        // incoming server notifications and responses.
        for _ in 0..64 {
            match commands.try_recv() {
                Ok(command) => {
                    if handle_command(client, events, &mut pending, command) {
                        stop = true;
                        break;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    stop = true;
                    break;
                }
            }
        }
        if stop {
            break;
        }

        match client.next_message(Duration::from_millis(4)) {
            Ok(Some(message)) => {
                handle_server_message(client, events, &mut pending, message);
            }
            Ok(None) => {}
            Err(error) => {
                fail_all_pending(
                    events,
                    &mut pending,
                    &format!("language server disconnected: {error}"),
                );
                let _ = events.send(ServiceEvent::Error(error.to_string()));
                break;
            }
        }
        expire_pending(client, events, &mut pending);
    }

    let _ = client.shutdown();
}

fn handle_command(
    client: &mut LspClient,
    events: &Sender<ServiceEvent>,
    pending: &mut HashMap<u64, PendingRequest>,
    command: ServiceCommand,
) -> bool {
    match command {
        ServiceCommand::Notify { method, params } => {
            if let Err(error) = client.notify(&method, params) {
                let _ = events.send(ServiceEvent::Error(error.to_string()));
            }
        }
        ServiceCommand::Request { id, method, params } => {
            pending.insert(
                id,
                PendingRequest {
                    method: method.clone(),
                    deadline: Instant::now() + REQUEST_TIMEOUT,
                },
            );
            if let Err(error) = client.send_request_with_id(id, &method, params) {
                pending.remove(&id);
                let _ = events.send(ServiceEvent::Response {
                    id,
                    result: Err(error.to_string()),
                });
            }
        }
        ServiceCommand::Cancel { id } => {
            if pending.remove(&id).is_some() {
                let _ = client.notify("$/cancelRequest", json!({ "id": id }));
            }
        }
        ServiceCommand::Stop => return true,
    }
    false
}

fn handle_server_message(
    client: &mut LspClient,
    events: &Sender<ServiceEvent>,
    pending: &mut HashMap<u64, PendingRequest>,
    message: Message,
) {
    match message {
        Message::Response(response) => {
            // Cancelled or timed-out responses are stale and intentionally dropped.
            if pending.remove(&response.id).is_none() {
                return;
            }
            let result = match response.error {
                Some(error) => Err(format!(
                    "server returned error {}: {}",
                    error.code, error.message
                )),
                None => Ok(response.result.unwrap_or(Value::Null)),
            };
            let _ = events.send(ServiceEvent::Response {
                id: response.id,
                result,
            });
        }
        Message::Notification(notification) => {
            let _ = events.send(notification_to_event(notification));
        }
        Message::Request(request) => {
            if let Err(error) = client.respond_to_server_request(request) {
                let _ = events.send(ServiceEvent::Error(error.to_string()));
            }
        }
    }
}

fn expire_pending(
    client: &mut LspClient,
    events: &Sender<ServiceEvent>,
    pending: &mut HashMap<u64, PendingRequest>,
) {
    let now = Instant::now();
    let mut expired: Vec<(u64, String)> = pending
        .iter()
        .filter(|(_, request)| request.deadline <= now)
        .map(|(id, request)| (*id, request.method.clone()))
        .collect();
    expired.sort_by_key(|(id, _)| *id);
    for (id, method) in expired {
        pending.remove(&id);
        let _ = client.notify("$/cancelRequest", json!({ "id": id }));
        let _ = events.send(ServiceEvent::Response {
            id,
            result: Err(format!("timed out waiting for response to `{method}`")),
        });
    }
}

fn fail_all_pending(
    events: &Sender<ServiceEvent>,
    pending: &mut HashMap<u64, PendingRequest>,
    message: &str,
) {
    let mut ids: Vec<u64> = pending.keys().copied().collect();
    ids.sort_unstable();
    pending.clear();
    for id in ids {
        let _ = events.send(ServiceEvent::Response {
            id,
            result: Err(message.to_string()),
        });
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
