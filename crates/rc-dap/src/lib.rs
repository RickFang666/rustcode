//! Minimal Debug Adapter Protocol (DAP) transport and background service.
//!
//! The worker owns the adapter pipes, multiplexes client requests, matches
//! responses by `request_seq`, forwards events/reverse requests, and drops
//! late responses after timeouts.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

pub mod launch;
pub mod session;
pub use launch::{
    expand_variables, load_launch_configurations, parse_launch_configurations, DebugAdapterSpec,
    LaunchConfiguration, LaunchError,
};
pub use session::{
    has_breakpoint, toggle_breakpoint, Breakpoint, BreakpointMap, ConsoleCategory, ConsoleLine,
    DebugCapabilities, DebugSession, DebugState, ExceptionBreakpointFilter, ExceptionInfo,
    InlineValue, Scope, StackFrame, TerminalLaunchRequest, Thread, Variable, WatchEntry,
    DEBUG_OUTPUT_LIMIT_BYTES,
};

/// Write one DAP JSON message with a `Content-Length` header.
pub fn write_frame(writer: &mut impl Write, message: &Value) -> io::Result<()> {
    let body = serde_json::to_vec(message).map_err(io::Error::other)?;
    write!(writer, "Content-Length: {}\r\n\r\n", body.len())?;
    writer.write_all(&body)?;
    writer.flush()
}

/// Read one DAP JSON message; returns `Ok(None)` on clean EOF.
pub fn read_frame(reader: &mut impl BufRead) -> io::Result<Option<Value>> {
    let mut content_length = None;
    let mut line = String::new();
    loop {
        line.clear();
        let count = reader.read_line(&mut line)?;
        if count == 0 {
            return Ok(None);
        }
        let header = line.trim_end_matches(['\r', '\n']);
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse::<usize>().ok();
            }
        }
    }
    let length = content_length.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "missing or invalid Content-Length header",
        )
    })?;
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body)?;
    let message = serde_json::from_slice(&body).map_err(io::Error::other)?;
    Ok(Some(message))
}

/// Commands accepted by a [`DapService`] worker.
#[derive(Debug, Clone)]
pub enum DapCommand {
    Request {
        id: u64,
        command: String,
        arguments: Value,
    },
    Respond {
        request_seq: u64,
        command: String,
        success: bool,
        body: Option<Value>,
        message: Option<String>,
    },
    Stop,
}

/// Events emitted by a [`DapService`] worker.
#[derive(Debug, Clone)]
pub enum DapEvent {
    Response {
        id: u64,
        command: String,
        result: Result<Value, String>,
    },
    Event {
        event: String,
        body: Value,
    },
    ReverseRequest {
        seq: u64,
        command: String,
        arguments: Value,
    },
    Error(String),
    Closed,
}

enum Incoming {
    Message(Value),
    Closed(Option<String>),
}

struct PendingRequest {
    id: u64,
    command: String,
    deadline: Instant,
}

/// Background debug-adapter service. The UI thread only sends commands and
/// polls events; all framing and blocking IO happen on the worker thread.
pub struct DapService {
    commands: Sender<DapCommand>,
    events: Receiver<DapEvent>,
    worker: Option<JoinHandle<()>>,
    pub server_name: String,
}

impl std::fmt::Debug for DapService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DapService")
            .field("server_name", &self.server_name)
            .finish_non_exhaustive()
    }
}

impl DapService {
    /// Spawn a debug adapter process and start its worker thread.
    pub fn spawn(
        command: impl AsRef<Path>,
        args: &[String],
        cwd: Option<&Path>,
    ) -> Result<Self, String> {
        Self::spawn_with_timeout(command, args, cwd, Duration::from_secs(10))
    }

    pub fn spawn_with_timeout(
        command: impl AsRef<Path>,
        args: &[String],
        cwd: Option<&Path>,
        request_timeout: Duration,
    ) -> Result<Self, String> {
        Self::spawn_with_timeout_and_env(
            command,
            args,
            cwd,
            &std::collections::BTreeMap::new(),
            request_timeout,
        )
    }

    /// Spawn an adapter with extra environment variables and a request timeout.
    pub fn spawn_with_timeout_and_env(
        command: impl AsRef<Path>,
        args: &[String],
        cwd: Option<&Path>,
        env: &std::collections::BTreeMap<String, String>,
        request_timeout: Duration,
    ) -> Result<Self, String> {
        let server_name = command.as_ref().to_string_lossy().into_owned();
        let mut process = Command::new(command.as_ref());
        process
            .args(args)
            .envs(env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Some(dir) = cwd {
            process.current_dir(dir);
        }
        let mut child = process.spawn().map_err(|error| error.to_string())?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "debug adapter stdin unavailable".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "debug adapter stdout unavailable".to_string())?;
        Ok(Self::create(
            stdout,
            stdin,
            Some(child),
            server_name,
            request_timeout,
        ))
    }

    /// Create a service over arbitrary streams (used by tests and embedders).
    pub fn from_streams<R, W>(
        reader: R,
        writer: W,
        server_name: impl Into<String>,
        request_timeout: Duration,
    ) -> Self
    where
        R: Read + Send + 'static,
        W: Write + Send + 'static,
    {
        Self::create(reader, writer, None, server_name.into(), request_timeout)
    }

    fn create<R, W>(
        reader: R,
        writer: W,
        child: Option<Child>,
        server_name: String,
        request_timeout: Duration,
    ) -> Self
    where
        R: Read + Send + 'static,
        W: Write + Send + 'static,
    {
        let (command_tx, command_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        let (incoming_tx, incoming_rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("rc-dap-reader".into())
            .spawn(move || {
                let mut reader = BufReader::new(reader);
                loop {
                    match read_frame(&mut reader) {
                        Ok(Some(message)) => {
                            if incoming_tx.send(Incoming::Message(message)).is_err() {
                                break;
                            }
                        }
                        Ok(None) => {
                            let _ = incoming_tx.send(Incoming::Closed(None));
                            break;
                        }
                        Err(error) => {
                            let _ = incoming_tx.send(Incoming::Closed(Some(error.to_string())));
                            break;
                        }
                    }
                }
            })
            .expect("failed to spawn DAP reader thread");

        let worker = std::thread::Builder::new()
            .name("rc-dap-service".into())
            .spawn(move || {
                run_worker(
                    Box::new(writer),
                    incoming_rx,
                    command_rx,
                    event_tx,
                    child,
                    request_timeout,
                );
            })
            .ok();

        Self {
            commands: command_tx,
            events: event_rx,
            worker,
            server_name,
        }
    }

    /// Send a client request; `id` is echoed in the resulting response event.
    pub fn request(&self, id: u64, command: impl Into<String>, arguments: Value) -> bool {
        self.commands
            .send(DapCommand::Request {
                id,
                command: command.into(),
                arguments,
            })
            .is_ok()
    }

    /// Respond to a reverse request issued by the debug adapter.
    pub fn respond(
        &self,
        request_seq: u64,
        command: impl Into<String>,
        success: bool,
        body: Option<Value>,
        message: Option<String>,
    ) -> bool {
        self.commands
            .send(DapCommand::Respond {
                request_seq,
                command: command.into(),
                success,
                body,
                message,
            })
            .is_ok()
    }

    pub fn try_recv(&self) -> Option<DapEvent> {
        self.events.try_recv().ok()
    }

    pub fn recv_timeout(&self, timeout: Duration) -> Option<DapEvent> {
        self.events.recv_timeout(timeout).ok()
    }

    pub fn shutdown(mut self) {
        let _ = self.commands.send(DapCommand::Stop);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for DapService {
    fn drop(&mut self) {
        let _ = self.commands.send(DapCommand::Stop);
    }
}

fn run_worker(
    mut writer: Box<dyn Write + Send>,
    incoming: Receiver<Incoming>,
    commands: Receiver<DapCommand>,
    events: Sender<DapEvent>,
    mut child: Option<Child>,
    request_timeout: Duration,
) {
    let mut next_seq = 1u64;
    let mut pending: HashMap<u64, PendingRequest> = HashMap::new();
    'outer: loop {
        let mut stop = false;
        for _ in 0..64 {
            match commands.try_recv() {
                Ok(DapCommand::Request {
                    id,
                    command,
                    arguments,
                }) => {
                    let seq = next_seq;
                    next_seq = next_seq.saturating_add(1);
                    let mut message = json!({
                        "seq": seq,
                        "type": "request",
                        "command": command,
                    });
                    if !arguments.is_null() {
                        message["arguments"] = arguments;
                    }
                    pending.insert(
                        seq,
                        PendingRequest {
                            id,
                            command: command.clone(),
                            deadline: Instant::now() + request_timeout,
                        },
                    );
                    if let Err(error) = write_frame(&mut writer, &message) {
                        pending.remove(&seq);
                        let _ = events.send(DapEvent::Response {
                            id,
                            command,
                            result: Err(error.to_string()),
                        });
                    }
                }
                Ok(DapCommand::Respond {
                    request_seq,
                    command,
                    success,
                    body,
                    message,
                }) => {
                    let seq = next_seq;
                    next_seq = next_seq.saturating_add(1);
                    let mut response = json!({
                        "seq": seq,
                        "type": "response",
                        "request_seq": request_seq,
                        "success": success,
                        "command": command,
                    });
                    if let Some(message) = message {
                        response["message"] = Value::String(message);
                    }
                    if let Some(body) = body {
                        response["body"] = body;
                    }
                    if write_frame(&mut writer, &response).is_err() {
                        break 'outer;
                    }
                }
                Ok(DapCommand::Stop) | Err(mpsc::TryRecvError::Disconnected) => {
                    stop = true;
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        if stop {
            break;
        }

        match incoming.recv_timeout(Duration::from_millis(4)) {
            Ok(Incoming::Message(value)) => {
                handle_adapter_message(&value, &mut pending, &events);
            }
            Ok(Incoming::Closed(error)) => {
                fail_pending(&mut pending, &events, "debug adapter disconnected");
                if let Some(error) = error {
                    let _ = events.send(DapEvent::Error(error));
                }
                let _ = events.send(DapEvent::Closed);
                break;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }

        let now = Instant::now();
        let expired: Vec<u64> = pending
            .iter()
            .filter(|(_, request)| request.deadline <= now)
            .map(|(seq, _)| *seq)
            .collect();
        for seq in expired {
            if let Some(request) = pending.remove(&seq) {
                let _ = events.send(DapEvent::Response {
                    id: request.id,
                    command: request.command.clone(),
                    result: Err(format!(
                        "timed out waiting for DAP response to `{}`",
                        request.command
                    )),
                });
            }
        }
    }

    if let Some(child) = &mut child {
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn handle_adapter_message(
    value: &Value,
    pending: &mut HashMap<u64, PendingRequest>,
    events: &Sender<DapEvent>,
) {
    match value
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
    {
        "response" => {
            let request_seq = value
                .get("request_seq")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let Some(request) = pending.remove(&request_seq) else {
                return;
            };
            let success = value
                .get("success")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let result = if success {
                Ok(value.get("body").cloned().unwrap_or(Value::Null))
            } else {
                Err(value
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("DAP request failed")
                    .to_string())
            };
            let _ = events.send(DapEvent::Response {
                id: request.id,
                command: request.command.clone(),
                result,
            });
        }
        "event" => {
            let event = value
                .get("event")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let body = value.get("body").cloned().unwrap_or(Value::Null);
            let _ = events.send(DapEvent::Event { event, body });
        }
        "request" => {
            let _ = events.send(DapEvent::ReverseRequest {
                seq: value.get("seq").and_then(Value::as_u64).unwrap_or(0),
                command: value
                    .get("command")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                arguments: value.get("arguments").cloned().unwrap_or(Value::Null),
            });
        }
        _ => {}
    }
}

fn fail_pending(
    pending: &mut HashMap<u64, PendingRequest>,
    events: &Sender<DapEvent>,
    message: &str,
) {
    let mut requests: Vec<PendingRequest> = pending.drain().map(|(_, request)| request).collect();
    requests.sort_by_key(|request| request.id);
    for request in requests {
        let _ = events.send(DapEvent::Response {
            id: request.id,
            command: request.command,
            result: Err(message.to_string()),
        });
    }
}
