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
        if let Some(ServiceEvent::Diagnostics { uri, diagnostics }) =
            service.recv_timeout(Duration::from_millis(200))
        {
            assert_eq!(uri, "file:///tmp/main.rs");
            assert_eq!(diagnostics.len(), 1);
            assert_eq!(diagnostics[0]["message"], json!("测试诊断"));
            saw_diagnostic = true;
            break;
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

fn spawn_multiplex_server(input: Pipe, output: Pipe) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut reader = BufReader::new(input);
        let mut writer = output;
        let mut slow_request: Option<rc_proto::Request> = None;
        while let Ok(message) = read_message(&mut reader) {
            match message {
                Message::Request(request) => match request.method.as_str() {
                    "initialize" => {
                        let _ = write_message(
                            &mut writer,
                            &Message::Response(Response::ok(
                                request.id,
                                json!({"capabilities": {}}),
                            )),
                        );
                    }
                    "test/slow" => {
                        slow_request = Some(request);
                    }
                    "test/fast" => {
                        // Reply to the second request first, then the first one.
                        let _ = write_message(
                            &mut writer,
                            &Message::Response(Response::ok(request.id, json!("fast"))),
                        );
                        if let Some(slow) = slow_request.take() {
                            let _ = write_message(
                                &mut writer,
                                &Message::Response(Response::ok(slow.id, json!("slow"))),
                            );
                        }
                    }
                    "shutdown" => {
                        let _ = write_message(
                            &mut writer,
                            &Message::Response(Response::ok(request.id, Value::Null)),
                        );
                    }
                    other => {
                        let _ = write_message(
                            &mut writer,
                            &Message::Response(Response::err(
                                request.id,
                                RpcError::new(-32601, format!("not found: {other}")),
                            )),
                        );
                    }
                },
                Message::Notification(notification) if notification.method == "exit" => break,
                _ => {}
            }
        }
    })
}

#[test]
fn service_multiplexes_requests_and_accepts_out_of_order_responses() {
    let to_server = Pipe::new();
    let to_client = Pipe::new();
    let server = spawn_multiplex_server(to_server.clone(), to_client.clone());
    let client = LspClient::from_streams(to_client, to_server);
    let service = LspService::from_client(client, Path::new("."), "multiplex-lsp".into());

    assert!(matches!(
        service.recv_timeout(Duration::from_secs(3)),
        Some(ServiceEvent::Initialized(Ok(_)))
    ));
    assert!(service.request(10, "test/slow", json!({})));
    assert!(service.request(11, "test/fast", json!({})));

    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let mut responses = std::collections::HashMap::new();
    while responses.len() < 2 && std::time::Instant::now() < deadline {
        if let Some(ServiceEvent::Response { id, result }) =
            service.recv_timeout(Duration::from_millis(200))
        {
            responses.insert(id, result.unwrap());
        }
    }
    assert_eq!(responses.get(&10), Some(&json!("slow")));
    assert_eq!(responses.get(&11), Some(&json!("fast")));

    service.shutdown();
    server.join().unwrap();
}

fn spawn_cancel_server(input: Pipe, output: Pipe) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut reader = BufReader::new(input);
        let mut writer = output;
        let mut slow_id = None;
        while let Ok(message) = read_message(&mut reader) {
            match message {
                Message::Request(request) => match request.method.as_str() {
                    "initialize" => {
                        let _ = write_message(
                            &mut writer,
                            &Message::Response(Response::ok(
                                request.id,
                                json!({"capabilities": {}}),
                            )),
                        );
                    }
                    "test/slow" => slow_id = Some(request.id),
                    "test/next" => {
                        let _ = write_message(
                            &mut writer,
                            &Message::Response(Response::ok(request.id, json!("next-ok"))),
                        );
                    }
                    "shutdown" => {
                        let _ = write_message(
                            &mut writer,
                            &Message::Response(Response::ok(request.id, Value::Null)),
                        );
                    }
                    other => {
                        let _ = write_message(
                            &mut writer,
                            &Message::Response(Response::err(
                                request.id,
                                RpcError::new(-32601, format!("not found: {other}")),
                            )),
                        );
                    }
                },
                Message::Notification(notification) => {
                    if notification.method == "$/cancelRequest" {
                        let id = notification.params["id"].as_u64().unwrap();
                        slow_id = None;
                        // Deliberately race: send a late response after cancellation.
                        let _ = write_message(
                            &mut writer,
                            &Message::Response(Response::ok(id, json!("stale"))),
                        );
                        let _ = write_message(
                            &mut writer,
                            &Message::Notification(Notification::new(
                                "test/cancelled",
                                json!({"id": id}),
                            )),
                        );
                    } else if notification.method == "exit" {
                        break;
                    }
                }
                _ => {}
            }
        }
        assert!(slow_id.is_none(), "slow request was not cancelled");
    })
}

#[test]
fn service_cancels_inflight_request_and_drops_stale_response() {
    let to_server = Pipe::new();
    let to_client = Pipe::new();
    let server = spawn_cancel_server(to_server.clone(), to_client.clone());
    let client = LspClient::from_streams(to_client, to_server);
    let service = LspService::from_client(client, Path::new("."), "cancel-lsp".into());

    assert!(matches!(
        service.recv_timeout(Duration::from_secs(3)),
        Some(ServiceEvent::Initialized(Ok(_)))
    ));
    assert!(service.request(20, "test/slow", json!({})));
    assert!(service.cancel_request(20));
    assert!(service.request(21, "test/next", json!({})));

    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let mut saw_next = false;
    let mut saw_cancelled_notification = false;
    let mut saw_stale_response = false;
    while !(saw_next && saw_cancelled_notification) && std::time::Instant::now() < deadline {
        match service.recv_timeout(Duration::from_millis(200)) {
            Some(ServiceEvent::Response { id: 21, result }) => {
                assert_eq!(result.unwrap(), json!("next-ok"));
                saw_next = true;
            }
            Some(ServiceEvent::Response { id: 20, .. }) => saw_stale_response = true,
            Some(ServiceEvent::Notification { method, .. }) if method == "test/cancelled" => {
                saw_cancelled_notification = true;
            }
            Some(_) | None => {}
        }
    }
    assert!(saw_next, "expected response for request 21");
    assert!(
        saw_cancelled_notification,
        "expected server to observe $/cancelRequest"
    );
    assert!(
        !saw_stale_response,
        "stale response for cancelled request leaked"
    );

    service.shutdown();
    server.join().unwrap();
}

#[test]
fn service_reports_when_initialize_worker_exits() {
    let to_server = Pipe::new();
    let to_client = Pipe::new();
    let server = {
        let input = to_server.clone();
        let mut output = to_client.clone();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(input);
            if let Ok(Message::Request(request)) = read_message(&mut reader) {
                if request.method == "initialize" {
                    let _ = write_message(
                        &mut output,
                        &Message::Response(Response::err(
                            request.id,
                            RpcError::new(-32000, "simulated initialize failure"),
                        )),
                    );
                }
            }
        })
    };
    let client = LspClient::from_streams(to_client, to_server);
    let service = LspService::from_client(client, Path::new("."), "failed-lsp".into());
    match service.recv_timeout(Duration::from_secs(3)) {
        Some(ServiceEvent::Initialized(Err(message))) => {
            assert!(
                message.contains("simulated initialize failure"),
                "{message}"
            );
        }
        other => panic!("expected initialize error, got {other:?}"),
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while !service.is_finished() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        service.is_finished(),
        "worker should finish after initialize failure"
    );
    server.join().unwrap();
}
