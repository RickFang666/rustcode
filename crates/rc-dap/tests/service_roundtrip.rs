use std::collections::VecDeque;
use std::io::{self, BufReader, Cursor, Read, Write};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use rc_dap::{read_frame, write_frame, DapEvent, DapService};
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
            let (guard, _) = cvar.wait_timeout(state, Duration::from_millis(20)).unwrap();
            state = guard;
        }
    }
}

fn outgoing(seq: &mut u64, kind: &str, extra: Value) -> Value {
    let mut message = json!({
        "seq": *seq,
        "type": kind,
    });
    *seq += 1;
    if let Value::Object(entries) = extra {
        for (key, value) in entries {
            message[key] = value;
        }
    }
    message
}

fn response(seq: &mut u64, request_seq: u64, command: &str, body: Value) -> Value {
    outgoing(
        seq,
        "response",
        json!({
            "request_seq": request_seq,
            "success": true,
            "command": command,
            "body": body,
        }),
    )
}

fn spawn_fake_adapter(input: Pipe, output: Pipe) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut reader = BufReader::new(input);
        let mut writer = output;
        let mut seq = 1u64;
        while let Some(message) = read_frame(&mut reader).expect("read DAP frame") {
            match message
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default()
            {
                "request" => {
                    let request_seq = message["seq"].as_u64().unwrap();
                    let command = message["command"].as_str().unwrap_or_default();
                    match command {
                        "initialize" => {
                            let msg = response(
                                &mut seq,
                                request_seq,
                                command,
                                json!({"supportsConfigurationDoneRequest": true}),
                            );
                            write_frame(&mut writer, &msg).unwrap();
                        }
                        "launch" => {
                            let event = outgoing(
                                &mut seq,
                                "event",
                                json!({"event": "initialized", "body": {}}),
                            );
                            write_frame(&mut writer, &event).unwrap();
                            let msg = response(&mut seq, request_seq, command, Value::Null);
                            write_frame(&mut writer, &msg).unwrap();
                        }
                        "setBreakpoints" => {
                            let msg = response(
                                &mut seq,
                                request_seq,
                                command,
                                json!({"breakpoints": [{"verified": true, "line": 12}]}),
                            );
                            write_frame(&mut writer, &msg).unwrap();
                        }
                        "configurationDone" => {
                            let msg = response(&mut seq, request_seq, command, Value::Null);
                            write_frame(&mut writer, &msg).unwrap();
                            let mut reverse = outgoing(
                                &mut seq,
                                "request",
                                json!({
                                    "command": "runInTerminal",
                                    "arguments": {"kind": "integrated", "args": ["echo debug"]},
                                }),
                            );
                            reverse["seq"] = json!(900);
                            write_frame(&mut writer, &reverse).unwrap();
                        }
                        "threads" => {
                            let msg = response(
                                &mut seq,
                                request_seq,
                                command,
                                json!({"threads": [{"id": 7, "name": "main"}]}),
                            );
                            write_frame(&mut writer, &msg).unwrap();
                        }
                        "stackTrace" => {
                            let msg = response(
                                &mut seq,
                                request_seq,
                                command,
                                json!({"stackFrames": [{
                                    "id": 70,
                                    "name": "main",
                                    "line": 12,
                                    "column": 1,
                                    "source": {"path": "D:/work/main.rs"}
                                }]}),
                            );
                            write_frame(&mut writer, &msg).unwrap();
                        }
                        "scopes" => {
                            let msg = response(
                                &mut seq,
                                request_seq,
                                command,
                                json!({"scopes": [{
                                    "name": "Locals",
                                    "variablesReference": 700,
                                    "expensive": false
                                }]}),
                            );
                            write_frame(&mut writer, &msg).unwrap();
                        }
                        "variables" => {
                            let msg = response(
                                &mut seq,
                                request_seq,
                                command,
                                json!({"variables": [{
                                    "name": "answer",
                                    "value": "42",
                                    "type": "i32",
                                    "variablesReference": 0
                                }]}),
                            );
                            write_frame(&mut writer, &msg).unwrap();
                        }
                        "never" => {}
                        "disconnect" => {
                            let msg = response(&mut seq, request_seq, command, Value::Null);
                            write_frame(&mut writer, &msg).unwrap();
                            break;
                        }
                        _ => {
                            let msg = outgoing(
                                &mut seq,
                                "response",
                                json!({
                                    "request_seq": request_seq,
                                    "success": false,
                                    "command": command,
                                    "message": "unsupported",
                                }),
                            );
                            write_frame(&mut writer, &msg).unwrap();
                        }
                    }
                }
                "response" => {
                    assert_eq!(message["request_seq"], json!(900));
                    assert_eq!(message["command"], json!("runInTerminal"));
                    let output_event = outgoing(
                        &mut seq,
                        "event",
                        json!({"event": "output", "body": {"category": "console", "output": "你好 DAP\n"}}),
                    );
                    write_frame(&mut writer, &output_event).unwrap();
                    let stopped = outgoing(
                        &mut seq,
                        "event",
                        json!({"event": "stopped", "body": {"reason": "breakpoint", "threadId": 7}}),
                    );
                    write_frame(&mut writer, &stopped).unwrap();
                }
                _ => {}
            }
        }
    })
}

fn wait_response(
    service: &DapService,
    id: u64,
    timeout: Duration,
) -> (Result<Value, String>, Vec<DapEvent>) {
    let deadline = Instant::now() + timeout;
    let mut extras = Vec::new();
    loop {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for response {id}"
        );
        let Some(event) = service.recv_timeout(Duration::from_millis(50)) else {
            continue;
        };
        match event {
            DapEvent::Response {
                id: response_id,
                result,
                ..
            } if response_id == id => return (result, extras),
            other => extras.push(other),
        }
    }
}

#[test]
fn framing_round_trips_unicode() {
    let message = json!({
        "seq": 1,
        "type": "event",
        "event": "output",
        "body": {"output": "中文 debugger 🚀\n"}
    });
    let mut bytes = Vec::new();
    write_frame(&mut bytes, &message).unwrap();
    let mut reader = BufReader::new(Cursor::new(bytes));
    assert_eq!(read_frame(&mut reader).unwrap(), Some(message));
    assert_eq!(read_frame(&mut reader).unwrap(), None);
}

#[test]
fn service_handles_debug_flow_reverse_requests_events_and_timeout() {
    let to_adapter = Pipe::new();
    let to_client = Pipe::new();
    let adapter = spawn_fake_adapter(to_adapter.clone(), to_client.clone());
    let service = DapService::from_streams(
        to_client,
        to_adapter,
        "fake-dap",
        Duration::from_millis(250),
    );

    assert!(service.request(1, "initialize", json!({"adapterID": "fake"})));
    let (result, _) = wait_response(&service, 1, Duration::from_secs(2));
    assert_eq!(
        result.unwrap()["supportsConfigurationDoneRequest"],
        json!(true)
    );

    assert!(service.request(2, "launch", json!({"program": "demo"})));
    let (result, extras) = wait_response(&service, 2, Duration::from_secs(2));
    assert!(result.is_ok());
    assert!(extras.iter().any(|event| matches!(
        event,
        DapEvent::Event { event, .. } if event == "initialized"
    )));

    assert!(service.request(
        3,
        "setBreakpoints",
        json!({"source": {"path": "D:/work/main.rs"}, "breakpoints": [{"line": 12}]})
    ));
    let (result, _) = wait_response(&service, 3, Duration::from_secs(2));
    assert_eq!(result.unwrap()["breakpoints"][0]["verified"], json!(true));

    assert!(service.request(4, "configurationDone", Value::Null));
    let (result, mut extras) = wait_response(&service, 4, Duration::from_secs(2));
    assert!(result.is_ok());
    let reverse = loop {
        if let Some(event) = extras.pop() {
            if matches!(event, DapEvent::ReverseRequest { .. }) {
                break event;
            }
            continue;
        }
        let event = service
            .recv_timeout(Duration::from_secs(1))
            .expect("reverse request");
        if matches!(event, DapEvent::ReverseRequest { .. }) {
            break event;
        }
    };
    let DapEvent::ReverseRequest { seq, command, .. } = reverse else {
        panic!("expected reverse request, got {reverse:?}");
    };
    assert_eq!(command, "runInTerminal");
    assert!(service.respond(seq, command, true, Some(json!({"processId": 123})), None));

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut saw_output = false;
    let mut saw_stopped = false;
    while !(saw_output && saw_stopped) && Instant::now() < deadline {
        match service.recv_timeout(Duration::from_millis(100)) {
            Some(DapEvent::Event { event, body }) if event == "output" => {
                assert!(body["output"].as_str().unwrap().contains("你好 DAP"));
                saw_output = true;
            }
            Some(DapEvent::Event { event, body }) if event == "stopped" => {
                assert_eq!(body["threadId"], json!(7));
                saw_stopped = true;
            }
            _ => {}
        }
    }
    assert!(saw_output && saw_stopped);

    assert!(service.request(5, "threads", Value::Null));
    let (threads, _) = wait_response(&service, 5, Duration::from_secs(2));
    assert_eq!(threads.unwrap()["threads"][0]["name"], json!("main"));
    assert!(service.request(6, "stackTrace", json!({"threadId": 7})));
    let (frames, _) = wait_response(&service, 6, Duration::from_secs(2));
    assert_eq!(frames.unwrap()["stackFrames"][0]["id"], json!(70));
    assert!(service.request(7, "scopes", json!({"frameId": 70})));
    let (scopes, _) = wait_response(&service, 7, Duration::from_secs(2));
    assert_eq!(
        scopes.unwrap()["scopes"][0]["variablesReference"],
        json!(700)
    );
    assert!(service.request(8, "variables", json!({"variablesReference": 700})));
    let (variables, _) = wait_response(&service, 8, Duration::from_secs(2));
    assert_eq!(variables.unwrap()["variables"][0]["value"], json!("42"));

    assert!(service.request(9, "never", Value::Null));
    let (timed_out, _) = wait_response(&service, 9, Duration::from_secs(2));
    assert!(timed_out.unwrap_err().contains("timed out"));

    assert!(service.request(10, "disconnect", json!({"terminateDebuggee": true})));
    let (result, _) = wait_response(&service, 10, Duration::from_secs(2));
    assert!(result.is_ok());
    service.shutdown();
    adapter.join().expect("adapter thread");
}
