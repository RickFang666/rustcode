//! 后台 LSP 服务工作线程集成测试（内存双工传输）。

use std::collections::VecDeque;
use std::io::{self, BufReader, Read, Write};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use rc_lsp::{LspClient, LspService, ServiceEvent};
use rc_proto::{read_message, write_message, Message, Notification, Response, RpcError};
use serde_json::{json, Value};

#[derive(Default)]
struct PipeState {
    buf: VecDeque<u8>,
}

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
        lock.lock().unwrap().buf.extend(buf);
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
                    *slot = state.buf.pop_front().unwrap();
                }
                return Ok(n);
            }
            let (guard, _) = cvar
                .wait_timeout(state, Duration::from_millis(100))
                .unwrap();
            state = guard;
        }
    }
}

fn spawn_server(input: Pipe, output: Pipe) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut reader = BufReader::new(input);
        let mut writer = output;
        while let Ok(message) = read_message(&mut reader) {
            match message {
                Message::Request(request) => {
                    let response = match request.method.as_str() {
                        "initialize" => Response::ok(
                            request.id,
                            json!({ "capabilities": { "hoverProvider": true } }),
                        ),
                        "test/hover" => {
                            Response::ok(request.id, json!({ "contents": "fn main()" }))
                        }
                        "shutdown" => Response::ok(request.id, Value::Null),
                        other => Response::err(
                            request.id,
                            RpcError::new(-32601, format!("not found: {other}")),
                        ),
                    };
                    let _ = write_message(&mut writer, &Message::Response(response));
                }
                Message::Notification(notification) => {
                    if notification.method == "textDocument/didOpen" {
                        let uri = notification.params["textDocument"]["uri"].clone();
                        let _ = write_message(
                            &mut writer,
                            &Message::Notification(Notification::new(
                                "textDocument/publishDiagnostics",
                                json!({
                                    "uri": uri,
                                    "diagnostics": [{
                                        "range": {
                                            "start": {"line": 0, "character": 0},
                                            "end": {"line": 0, "character": 2}
                                        },
                                        "severity": 1,
                                        "message": "测试诊断"
                                    }]
                                }),
                            )),
                        );
                    } else if notification.method == "exit" {
                        break;
                    }
                }
                _ => {}
            }
        }
    })
}

#[test]
fn service_initializes_publishes_diagnostics_and_answers_requests() {
    let to_server = Pipe::new();
    let to_client = Pipe::new();
    let server = spawn_server(to_server.clone(), to_client.clone());
    let client = LspClient::from_streams(to_client, to_server);
    let service = LspService::from_client(client, Path::new("."), "fake-lsp".into());

    match service
        .recv_timeout(Duration::from_secs(3))
        .expect("initialized event")
    {
        ServiceEvent::Initialized(Ok(capabilities)) => {
            assert_eq!(capabilities["hoverProvider"], json!(true));
        }
        other => panic!("unexpected init event: {other:?}"),
    }

    assert!(service.notify(
        "textDocument/didOpen",
        json!({"textDocument": {"uri": "file:///tmp/main.rs", "languageId": "rust", "version": 1, "text": "fn main() {}"}})
    ));

    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let mut saw_diagnostic = false;
    while std::time::Instant::now() < deadline {
        if let Some(event) = service.recv_timeout(Duration::from_millis(200)) {
            if let ServiceEvent::Diagnostics { uri, diagnostics } = event {
                assert_eq!(uri, "file:///tmp/main.rs");
                assert_eq!(diagnostics.len(), 1);
                assert_eq!(diagnostics[0]["message"], json!("测试诊断"));
                saw_diagnostic = true;
                break;
            }
        }
    }
    assert!(saw_diagnostic, "expected publishDiagnostics event");

    assert!(service.request(7, "test/hover", json!({})));
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let mut saw_response = false;
    while std::time::Instant::now() < deadline {
        if let Some(ServiceEvent::Response { id, result }) =
            service.recv_timeout(Duration::from_millis(200))
        {
            assert_eq!(id, 7);
            assert_eq!(result.unwrap()["contents"], json!("fn main()"));
            saw_response = true;
            break;
        }
    }
    assert!(saw_response, "expected request response event");

    service.shutdown();
    server.join().unwrap();
}
