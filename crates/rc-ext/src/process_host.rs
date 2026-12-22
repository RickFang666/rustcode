//! Out-of-process WASM extension host transport.
//!
//! The UI process keeps manifest/contribution metadata local for fast menus,
//! language configuration and snippets. Actual guest execution is delegated to
//! a long-lived child process (`rustcode extension-host`) over newline-delimited
//! JSON. If the child crashes, times out or is hard-cancelled, the next request
//! starts a fresh worker with the latest configuration and persisted state dir.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::host::{ExtensionCommandOutcome, ExtensionHost, StatusBarItem, WasmLog};

/// Upper bound for one protocol frame. Extension payloads are already bounded
/// by the WASM host-call limits; this protects the reader thread from a broken
/// or hostile child emitting an unbounded line.
pub const MAX_EXTENSION_PROTOCOL_LINE_BYTES: usize = 16 * 1024 * 1024;
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Startup state sent as the first JSON line to the worker process.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtensionHostInit {
    pub workspace_root: PathBuf,
    pub extension_dirs: Vec<PathBuf>,
    pub state_dir: Option<PathBuf>,
    pub configuration: Value,
    pub current_version: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct HostRequest {
    #[serde(default)]
    id: Option<u64>,
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(Debug, Serialize, Deserialize)]
struct HostResponse {
    id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

/// One command result returned by the worker process.
#[derive(Debug, Clone)]
pub(crate) struct ProcessCommandOutcome {
    pub extension: String,
    pub display_name: String,
    pub result: Result<Value, String>,
    pub logs: Vec<WasmLog>,
    pub status_bar: Vec<StatusBarItem>,
    pub cancelled: bool,
}

/// Run the worker side of the protocol over stdin/stdout.
///
/// The first line must be an [`ExtensionHostInit`] JSON object. Command
/// requests follow as newline-delimited JSON; notifications (`id: null`) do
/// not produce a response.
pub fn run_extension_host_stdio() -> Result<(), String> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = stdout.lock();
    let init: ExtensionHostInit = read_bounded_json(&mut reader)?
        .ok_or_else(|| "extension host worker did not receive initialization".to_string())?;
    let mut host = build_worker_host(&init);
    serve_host_loop(&mut host, &mut reader, &mut writer)
}

fn build_worker_host(init: &ExtensionHostInit) -> ExtensionHost {
    let mut host = ExtensionHost::new();
    if let Some(state_dir) = &init.state_dir {
        host.set_state_dir(state_dir.clone());
    }
    for root in &init.extension_dirs {
        let _ = host.load_extensions_dir(root, &init.workspace_root, &init.current_version);
    }
    // Apply configuration after loading so contributed defaults are included.
    host.set_configuration(init.configuration.clone());
    host
}

fn serve_host_loop(
    host: &mut ExtensionHost,
    reader: &mut impl BufRead,
    writer: &mut impl Write,
) -> Result<(), String> {
    while let Some(request) = read_bounded_json::<HostRequest>(reader)? {
        let request_id = request.id;
        let (response, shutdown) = match handle_host_request(host, request) {
            Ok((result, shutdown)) => (
                HostResponse {
                    id: request_id.unwrap_or(0),
                    result: Some(result),
                    error: None,
                },
                shutdown,
            ),
            Err(error) => (
                HostResponse {
                    id: request_id.unwrap_or(0),
                    result: None,
                    error: Some(error),
                },
                false,
            ),
        };
        if request_id.is_some() {
            write_json_line(writer, &response)?;
            writer.flush().map_err(|error| error.to_string())?;
        }
        if shutdown {
            break;
        }
    }
    Ok(())
}

fn handle_host_request(
    host: &mut ExtensionHost,
    request: HostRequest,
) -> Result<(Value, bool), String> {
    match request.method.as_str() {
        "ping" => Ok((json!({ "pid": std::process::id() }), false)),
        "set_configuration" => {
            host.set_configuration(request.params);
            Ok((Value::Null, false))
        }
        "execute" => {
            let id = request
                .params
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| "execute request missing command id".to_string())?;
            let args = request.params.get("args").cloned().unwrap_or(Value::Null);
            let outcome: ExtensionCommandOutcome = host
                .execute_trusted_captured(id, args)
                .map_err(|error| error.to_string())?;
            let status_bar = host.status_bar_items();
            let (ok, value, error) = match outcome.result {
                Ok(value) => (true, value, None),
                Err(error) => (false, Value::Null, Some(error)),
            };
            Ok((
                json!({
                    "extension": outcome.extension,
                    "display_name": outcome.display_name,
                    "ok": ok,
                    "value": value,
                    "error": error,
                    "logs": outcome.logs,
                    "status_bar": status_bar,
                    "cancelled": outcome.cancelled,
                }),
                false,
            ))
        }
        "shutdown" => Ok((Value::Null, true)),
        other => Err(format!("unknown extension host method `{other}`")),
    }
}

fn read_bounded_json<T: DeserializeOwned>(reader: &mut impl BufRead) -> Result<Option<T>, String> {
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = reader
            .by_ref()
            .take((MAX_EXTENSION_PROTOCOL_LINE_BYTES + 1) as u64)
            .read_until(b'\n', &mut line)
            .map_err(|error| format!("failed to read extension host message: {error}"))?;
        if read == 0 {
            return Ok(None);
        }
        if line.len() > MAX_EXTENSION_PROTOCOL_LINE_BYTES {
            return Err(format!(
                "extension host message exceeds {MAX_EXTENSION_PROTOCOL_LINE_BYTES} bytes"
            ));
        }
        while matches!(line.last(), Some(b'\n' | b'\r')) {
            line.pop();
        }
        if line.is_empty() {
            continue;
        }
        let value = serde_json::from_slice(&line)
            .map_err(|error| format!("invalid extension host JSON: {error}"))?;
        return Ok(Some(value));
    }
}

fn write_json_line(writer: &mut impl Write, value: &impl Serialize) -> Result<(), String> {
    let mut bytes = serde_json::to_vec(value).map_err(|error| error.to_string())?;
    if bytes.len() > MAX_EXTENSION_PROTOCOL_LINE_BYTES {
        return Err(format!(
            "extension host message exceeds {MAX_EXTENSION_PROTOCOL_LINE_BYTES} bytes"
        ));
    }
    bytes.push(b'\n');
    writer
        .write_all(&bytes)
        .map_err(|error| format!("failed to write extension host message: {error}"))
}

type PendingMap = Arc<Mutex<HashMap<u64, Sender<Result<Value, String>>>>>;

struct RunningProcess {
    child: Child,
    stdin: ChildStdin,
    pid: u32,
    reader: Option<JoinHandle<()>>,
}

struct ProcessClientInner {
    executable: PathBuf,
    args: Vec<String>,
    init: Mutex<ExtensionHostInit>,
    timeout: Duration,
    next_id: AtomicU64,
    pending: PendingMap,
    process: Mutex<Option<RunningProcess>>,
}

impl Drop for ProcessClientInner {
    fn drop(&mut self) {
        if let Some(process) = self
            .process
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            stop_running_process(process);
        }
        fail_pending(&self.pending, "extension host process stopped");
    }
}

/// Thread-safe client for the long-lived extension host worker.
#[derive(Clone)]
pub(crate) struct ExtensionProcessClient {
    inner: Arc<ProcessClientInner>,
}

impl ExtensionProcessClient {
    pub(crate) fn new(
        executable: PathBuf,
        args: Vec<String>,
        init: ExtensionHostInit,
        timeout: Duration,
    ) -> Self {
        Self {
            inner: Arc::new(ProcessClientInner {
                executable,
                args,
                init: Mutex::new(init),
                timeout,
                next_id: AtomicU64::new(1),
                pending: Arc::new(Mutex::new(HashMap::new())),
                process: Mutex::new(None),
            }),
        }
    }

    pub(crate) fn execute(&self, id: &str, args: Value) -> Result<ProcessCommandOutcome, String> {
        let value = self.request(
            "execute",
            json!({ "id": id, "args": args }),
            self.inner.timeout,
        )?;
        parse_process_outcome(&value)
    }

    pub(crate) fn update_configuration(&self, configuration: Value) {
        self.inner
            .init
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .configuration = configuration.clone();
        let _ = self.notify("set_configuration", configuration);
    }

    pub(crate) fn process_id(&self) -> Option<u32> {
        let mut guard = self
            .inner
            .process
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let process = guard.as_mut()?;
        match process.child.try_wait() {
            Ok(None) => Some(process.pid),
            _ => {
                if let Some(stopped) = guard.take() {
                    stop_running_process(stopped);
                }
                None
            }
        }
    }

    pub(crate) fn kill(&self) {
        self.inner.kill();
    }

    pub(crate) fn shutdown(&self) {
        self.kill();
    }

    fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        let mut guard = self
            .inner
            .process
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(process) = guard.as_mut() else {
            return Ok(());
        };
        if !matches!(process.child.try_wait(), Ok(None)) {
            if let Some(stopped) = guard.take() {
                stop_running_process(stopped);
            }
            return Ok(());
        }
        write_json_line(
            &mut process.stdin,
            &HostRequest {
                id: None,
                method: method.to_string(),
                params,
            },
        )?;
        process
            .stdin
            .flush()
            .map_err(|error| format!("failed to flush extension host notification: {error}"))
    }

    fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let request_id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = mpsc::channel();
        let mut process_guard = self
            .inner
            .process
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        ensure_running_process(&self.inner, &mut process_guard)?;
        self.inner
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(request_id, sender);
        let write_result = write_json_line(
            &mut process_guard
                .as_mut()
                .expect("ensured running process")
                .stdin,
            &HostRequest {
                id: Some(request_id),
                method: method.to_string(),
                params,
            },
        )
        .and_then(|()| {
            process_guard
                .as_mut()
                .expect("ensured running process")
                .stdin
                .flush()
                .map_err(|error| format!("failed to flush extension host request: {error}"))
        });
        if let Err(error) = write_result {
            self.inner
                .pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&request_id);
            if let Some(stopped) = process_guard.take() {
                stop_running_process(stopped);
            }
            return Err(error);
        }
        drop(process_guard);
        match receiver.recv_timeout(timeout) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.inner
                    .pending
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&request_id);
                self.inner.kill();
                Err(format!(
                    "extension host `{method}` timed out after {} ms and was terminated",
                    timeout.as_millis()
                ))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err("extension host response channel disconnected".to_string())
            }
        }
    }
}

impl ProcessClientInner {
    fn kill(&self) {
        let process = self
            .process
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(process) = process {
            stop_running_process(process);
        }
        fail_pending(&self.pending, "extension host process stopped");
    }
}

fn ensure_running_process(
    inner: &ProcessClientInner,
    process: &mut Option<RunningProcess>,
) -> Result<(), String> {
    if let Some(running) = process.as_mut() {
        match running.child.try_wait() {
            Ok(None) => return Ok(()),
            _ => {
                if let Some(stopped) = process.take() {
                    stop_running_process(stopped);
                }
            }
        }
    }
    *process = Some(spawn_worker_process(inner)?);
    Ok(())
}

fn spawn_worker_process(inner: &ProcessClientInner) -> Result<RunningProcess, String> {
    let init = inner
        .init
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let mut command = Command::new(&inner.executable);
    command
        .args(&inner.args)
        .arg("extension-host")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().map_err(|error| {
        format!(
            "failed to spawn extension host `{}`: {error}",
            inner.executable.display()
        )
    })?;
    let pid = child.id();
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "extension host child has no stdin pipe".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "extension host child has no stdout pipe".to_string())?;
    let pending = Arc::clone(&inner.pending);
    let reader = std::thread::Builder::new()
        .name("rc-ext-host-reader".into())
        .spawn(move || {
            let mut reader = BufReader::new(stdout);
            while let Ok(Some(response)) = read_bounded_json::<HostResponse>(&mut reader) {
                let sender = pending
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&response.id);
                if let Some(sender) = sender {
                    let result = if let Some(error) = response.error {
                        Err(error)
                    } else {
                        Ok(response.result.unwrap_or(Value::Null))
                    };
                    let _ = sender.send(result);
                }
            }
            fail_pending(&pending, "extension host process disconnected");
        })
        .map_err(|error| format!("failed to start extension host reader thread: {error}"))?;
    if let Err(error) = write_json_line(&mut stdin, &init).and_then(|()| {
        stdin
            .flush()
            .map_err(|error| format!("failed to flush extension host init: {error}"))
    }) {
        let mut running = RunningProcess {
            child,
            stdin,
            pid,
            reader: Some(reader),
        };
        let _ = running.child.kill();
        let _ = running.child.wait();
        drop(running.stdin);
        if let Some(reader) = running.reader.take() {
            let _ = reader.join();
        }
        return Err(error);
    }
    Ok(RunningProcess {
        child,
        stdin,
        pid,
        reader: Some(reader),
    })
}

fn stop_running_process(mut process: RunningProcess) {
    let _ = process.child.kill();
    let _ = process.child.wait();
    drop(process.stdin);
    if let Some(reader) = process.reader.take() {
        let _ = reader.join();
    }
}

fn fail_pending(pending: &PendingMap, message: &str) {
    let remaining: Vec<Sender<Result<Value, String>>> = pending
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .drain()
        .map(|(_, sender)| sender)
        .collect();
    for sender in remaining {
        let _ = sender.send(Err(message.to_string()));
    }
}

fn parse_process_outcome(value: &Value) -> Result<ProcessCommandOutcome, String> {
    let extension = value
        .get("extension")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let display_name = value
        .get("display_name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let ok = value
        .get("ok")
        .and_then(Value::as_bool)
        .ok_or_else(|| "extension host response missing `ok`".to_string())?;
    let result = if ok {
        Ok(value.get("value").cloned().unwrap_or(Value::Null))
    } else {
        Err(value
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("extension command failed in worker process")
            .to_string())
    };
    let logs: Vec<WasmLog> =
        serde_json::from_value(value.get("logs").cloned().unwrap_or_else(|| json!([])))
            .map_err(|error| format!("invalid extension host logs: {error}"))?;
    let status_bar: Vec<StatusBarItem> = serde_json::from_value(
        value
            .get("status_bar")
            .cloned()
            .unwrap_or_else(|| json!([])),
    )
    .map_err(|error| format!("invalid extension host status bar: {error}"))?;
    let cancelled = value
        .get("cancelled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Ok(ProcessCommandOutcome {
        extension,
        display_name,
        result,
        logs,
        status_bar,
        cancelled,
    })
}

/// Timeout used by [`crate::ExtensionHost::enable_process_host`].
pub(crate) fn default_request_timeout() -> Duration {
    let env_ms = std::env::var("RUSTCODE_EXTENSION_TIMEOUT_MS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok());
    match env_ms {
        Some(ms) => Duration::from_millis(ms.clamp(1, 300_000)),
        None => DEFAULT_REQUEST_TIMEOUT,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn protocol_round_trip_handles_ping_configuration_notification_and_shutdown() {
        let input = [
            json!({"id": 1, "method": "ping", "params": null}).to_string(),
            json!({"id": null, "method": "set_configuration", "params": {"demo.flag": true}})
                .to_string(),
            json!({"id": 2, "method": "ping", "params": null}).to_string(),
            json!({"id": 3, "method": "shutdown", "params": null}).to_string(),
        ]
        .join("\n")
            + "\n";
        let mut reader = Cursor::new(input.into_bytes());
        let mut output = Vec::new();
        let mut host = ExtensionHost::new();
        serve_host_loop(&mut host, &mut reader, &mut output).expect("serve protocol");
        assert_eq!(host.configuration_value("demo.flag"), Some(json!(true)));
        let lines: Vec<HostResponse> = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].id, 1);
        assert_eq!(
            lines[0].result.as_ref().unwrap()["pid"],
            json!(std::process::id())
        );
        assert_eq!(lines[1].id, 2);
        assert_eq!(lines[2].id, 3);
        assert!(lines[2].error.is_none());
        assert!(lines[2].result.as_ref().is_none_or(Value::is_null));
    }

    #[test]
    fn bounded_reader_rejects_oversized_frame() {
        let input = vec![b'x'; MAX_EXTENSION_PROTOCOL_LINE_BYTES + 2];
        let mut reader = Cursor::new(input);
        let error = read_bounded_json::<HostRequest>(&mut reader).unwrap_err();
        assert!(error.contains("exceeds"), "{error}");
    }

    #[test]
    fn host_init_round_trips_paths_and_configuration() {
        let init = ExtensionHostInit {
            workspace_root: PathBuf::from("D:/work"),
            extension_dirs: vec![PathBuf::from("D:/work/.rustcode/extensions")],
            state_dir: Some(PathBuf::from("D:/config/extension-state")),
            configuration: json!({"demo.enabled": true}),
            current_version: "0.1.0".into(),
        };
        let encoded = serde_json::to_string(&init).unwrap();
        assert_eq!(
            serde_json::from_str::<ExtensionHostInit>(&encoded).unwrap(),
            init
        );
    }
}
