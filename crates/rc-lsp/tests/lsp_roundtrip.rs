//! LSP 客户端端到端测试：用内存双工管道模拟一个语言服务器，
//! 验证 initialize 握手、请求/响应、通知旁路与错误传播。

use std::collections::VecDeque;
use std::io::{self, BufReader, Read, Write};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use rc_lsp::{LspClient, LspError};
use rc_proto::{read_message, write_message, Message, Notification, Response, RpcError};
use serde_json::{json, Value};

#[derive(Default)]
struct PipeState {
    buf: VecDeque<u8>,
}

/// 简单的线程安全内存管道（同一进程内双向通信）。
#[derive(Clone)]
struct Pipe {
    shared: Arc<(Mutex<PipeState>, Condvar)>,
}

impl Pipe {
    fn new() -> Self {
        Self {
            shared: Arc::new((Mutex::new(PipeState::default()), Condvar::new())),
        }
    }
}

impl Write for Pipe {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let (lock, cvar) = &*self.shared;
        let mut state = lock.lock().unwrap();
        state.buf.extend(buf);
        cvar.notify_all();
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Read for Pipe {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let (lock, cvar) = &*self.shared;
        let mut state = lock.lock().unwrap();

        loop {
            if !state.buf.is_empty() {
                let n = out.len().min(state.buf.len());
                for slot in out.iter_mut().take(n) {
                    *slot = state.buf.pop_front().expect("non-empty checked above");
                }
                return Ok(n);
            }
            let (guard, _) = cvar
                .wait_timeout(state, Duration::from_millis(200))
                .unwrap();
            state = guard;
        }
    }
}

/// 启动一个假语言服务器线程。
fn spawn_fake_server(input: Pipe, output: Pipe) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut reader = BufReader::new(input);
        let mut writer = output;

        while let Ok(msg) = read_message(&mut reader) {
            match msg {
                Message::Request(req) => {
                    let response = match req.method.as_str() {
                        "initialize" => Response::ok(
                            req.id,
                            json!({ "capabilities": { "textDocumentSync": 1 } }),
                        ),
                        "test/echo" => Response::ok(req.id, req.params),
                        "test/notify" => {
                            // 先推一条通知，再回复请求：验证通知不会打断等待
                            let _ = write_message(
                                &mut writer,
                                &Message::Notification(Notification::new(
                                    "test/push",
                                    json!({ "n": 1 }),
                                )),
                            );
                            Response::ok(req.id, Value::Null)
                        }
                        "shutdown" => Response::ok(req.id, Value::Null),
                        other => Response::err(
                            req.id,
                            RpcError::new(-32601, format!("method not found: {other}")),
                        ),
                    };

                    if write_message(&mut writer, &Message::Response(response)).is_err() {
                        break;
                    }
                }
                Message::Notification(n) if n.method == "exit" => break,
                _ => {}
            }
        }
    })
}

#[test]
fn initialize_request_notification_and_error_paths() {
    let to_server = Pipe::new();
    let to_client = Pipe::new();

    let server = spawn_fake_server(to_server.clone(), to_client.clone());
    let mut client = LspClient::from_streams(to_client, to_server);

    // 1) initialize 握手
    let capabilities = client
        .initialize(Path::new("."))
        .expect("initialize failed");
    assert_eq!(capabilities["textDocumentSync"], json!(1));
    assert_eq!(client.server_capabilities["textDocumentSync"], json!(1));

    // 2) 普通请求
    let echoed = client
        .request("test/echo", json!({ "x": 1 }))
        .expect("echo failed");
    assert_eq!(echoed, json!({ "x": 1 }));

    // 3) 通知旁路：等待响应期间收到的通知被缓存而不是丢弃
    client
        .request("test/notify", Value::Null)
        .expect("notify failed");
    let notifications = client.take_notifications();
    assert!(
        notifications.iter().any(|n| n.method == "test/push"),
        "server notification must be buffered"
    );
    assert!(
        client.take_notifications().is_empty(),
        "notifications are drained"
    );

    // 4) 错误响应转换为 LspError::Rpc
    let err = client.request("does/not/exist", Value::Null).unwrap_err();
    assert!(
        matches!(err, LspError::Rpc { code: -32601, .. }),
        "got {err:?}"
    );

    // 5) 正常关闭
    client.shutdown().expect("shutdown failed");
    server.join().expect("server thread panicked");
}

#[test]
fn did_open_sends_expected_notification() {
    let to_server = Pipe::new();
    let to_client = Pipe::new();

    let server = {
        let input = to_server.clone();
        let output = to_client.clone();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(input);
            let mut writer = output;
            let mut opened = false;

            while let Ok(msg) = read_message(&mut reader) {
                match msg {
                    Message::Request(req) => {
                        let response = Response::ok(req.id, json!({ "capabilities": {} }));
                        if write_message(&mut writer, &Message::Response(response)).is_err() {
                            break;
                        }
                    }
                    Message::Notification(n) => {
                        if n.method == "textDocument/didOpen" {
                            assert_eq!(n.params["textDocument"]["languageId"], json!("rust"));
                            assert!(n.params["textDocument"]["text"]
                                .as_str()
                                .unwrap()
                                .contains("fn main"));
                            opened = true;
                        }
                        if n.method == "exit" {
                            break;
                        }
                    }
                    _ => {}
                }
            }
            assert!(opened, "didOpen notification was not received");
        })
    };

    let mut client = LspClient::from_streams(to_client, to_server);
    client.initialize(Path::new(".")).unwrap();
    client
        .did_open(Path::new("src/main.rs"), "rust", 1, "fn main() {}\n")
        .expect("did_open failed");
    client.shutdown().unwrap();
    server.join().expect("server thread panicked");
}
