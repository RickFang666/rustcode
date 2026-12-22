use std::collections::VecDeque;
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use rc_dap::{
    read_frame, write_frame, Breakpoint, BreakpointMap, DapService, DebugAdapterSpec, DebugSession,
    DebugState, LaunchConfiguration,
};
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

fn error_response(seq: &mut u64, request_seq: u64, command: &str, message: &str) -> Value {
    outgoing(
        seq,
        "response",
        json!({
            "request_seq": request_seq,
            "success": false,
            "command": command,
            "message": message,
        }),
    )
}

#[allow(clippy::collapsible_match)]
fn spawn_fake_adapter(input: Pipe, output: Pipe) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut reader = BufReader::new(input);
        let mut writer = output;
        let mut seq = 1u64;
        let mut reverse_answered = false;
        let mut pause_count = 0u32;
        while let Some(message) = read_frame(&mut reader).expect("read DAP frame") {
            let kind = message
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default();
            match kind {
                "request" => {
                    let request_seq = message["seq"].as_u64().unwrap();
                    let command = message["command"].as_str().unwrap_or_default();
                    let arguments = message.get("arguments").cloned().unwrap_or(Value::Null);
                    match command {
                        "initialize" => {
                            assert_eq!(arguments["supportsInlineValues"], json!(true));
                            let msg = response(
                                &mut seq,
                                request_seq,
                                command,
                                json!({
                                    "supportsConfigurationDoneRequest": true,
                                    "supportsTerminateRequest": true,
                                    "supportsConditionalBreakpoints": true,
                                    "supportsHitConditionalBreakpoints": true,
                                    "supportsLogPoints": true,
                                    "supportsPauseRequest": true,
                                    "supportsExceptionFilterOptions": true,
                                    "exceptionBreakpointFilters": [
                                        {"filter": "raised", "label": "Raised Exceptions", "default": true},
                                        {"filter": "uncaught", "label": "Uncaught Exceptions", "description": "Break on uncaught exceptions", "conditionDescription": "Python exception expression", "default": false, "supportsCondition": true}
                                    ],
                                }),
                            );
                            write_frame(&mut writer, &msg).unwrap();
                        }
                        "launch" => {
                            assert_eq!(arguments["program"], json!("demo"));
                            assert_eq!(arguments["cwd"], json!("D:/work"));
                            let initialized = outgoing(
                                &mut seq,
                                "event",
                                json!({"event": "initialized", "body": {}}),
                            );
                            write_frame(&mut writer, &initialized).unwrap();
                            let msg = response(&mut seq, request_seq, command, Value::Null);
                            write_frame(&mut writer, &msg).unwrap();
                        }
                        "setExceptionBreakpoints" => {
                            let names = if let Some(options) =
                                arguments.get("filterOptions").and_then(Value::as_array)
                            {
                                options
                                    .iter()
                                    .filter_map(|option| {
                                        let filter =
                                            option.get("filterId").and_then(Value::as_str)?;
                                        Some(
                                            match option.get("condition").and_then(Value::as_str) {
                                                Some(condition) if !condition.is_empty() => {
                                                    format!("{filter}?{condition}")
                                                }
                                                _ => filter.to_string(),
                                            },
                                        )
                                    })
                                    .collect::<Vec<_>>()
                                    .join(",")
                            } else {
                                arguments["filters"]
                                    .as_array()
                                    .map(|filters| {
                                        filters
                                            .iter()
                                            .filter_map(Value::as_str)
                                            .collect::<Vec<_>>()
                                            .join(",")
                                    })
                                    .unwrap_or_default()
                            };
                            let msg = response(&mut seq, request_seq, command, Value::Null);
                            write_frame(&mut writer, &msg).unwrap();
                            let output = outgoing(
                                &mut seq,
                                "event",
                                json!({
                                    "event": "output",
                                    "body": {
                                        "category": "console",
                                        "output": format!("exception filters: {names}\n")
                                    }
                                }),
                            );
                            write_frame(&mut writer, &output).unwrap();
                        }
                        "inlineValues" => {
                            assert_eq!(arguments["frameId"], json!(70));
                            let msg = response(
                                &mut seq,
                                request_seq,
                                command,
                                json!({
                                    "inlineValues": [
                                        {
                                            "value": "42",
                                            "type": "i32",
                                            "variableName": "answer",
                                            "line": 12,
                                            "column": 9
                                        },
                                        {
                                            "value": "Obj { field: 99 }",
                                            "expression": "obj",
                                            "line": 12,
                                            "column": 15
                                        }
                                    ]
                                }),
                            );
                            write_frame(&mut writer, &msg).unwrap();
                        }
                        "exceptionInfo" => {
                            assert_eq!(arguments["threadId"], json!(7));
                            let msg = response(
                                &mut seq,
                                request_seq,
                                command,
                                json!({
                                    "exceptionId": "ZeroDivisionError",
                                    "description": "division by zero",
                                    "breakMode": "always",
                                    "details": {
                                        "message": "division by zero",
                                        "typeName": "ZeroDivisionError",
                                        "fullTypeName": "builtins.ZeroDivisionError",
                                        "stackTrace": "Traceback (most recent call last): ..."
                                    }
                                }),
                            );
                            write_frame(&mut writer, &msg).unwrap();
                        }
                        "setBreakpoints" => {
                            let requested = arguments["breakpoints"]
                                .as_array()
                                .cloned()
                                .unwrap_or_default();
                            if let Some(first) = requested.first() {
                                if first["line"] == json!(12) {
                                    assert_eq!(first["condition"], json!("x > 10"));
                                    assert_eq!(first["hitCondition"], json!("2"));
                                    assert_eq!(first["logMessage"], json!("x = {x}"));
                                }
                            }
                            let breakpoints: Vec<Value> = requested
                                .iter()
                                .enumerate()
                                .map(|(index, item)| {
                                    json!({
                                        "id": 100 + index as u64,
                                        "verified": true,
                                        "line": item["line"],
                                    })
                                })
                                .collect();
                            let msg = response(
                                &mut seq,
                                request_seq,
                                command,
                                json!({"breakpoints": breakpoints}),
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
                                    "arguments": {
                                        "kind": "integrated",
                                        "cwd": "D:/work",
                                        "args": ["echo", "debug"],
                                        "env": {"RUSTCODE_DEBUG": "1"}
                                    }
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
                            let reference = arguments["variablesReference"].as_u64().unwrap_or(0);
                            let variables = match reference {
                                700 => json!([
                                    {"name": "answer", "value": "42", "type": "i32", "variablesReference": 0},
                                    {"name": "obj", "value": "Obj { field: 99 }", "type": "Obj", "variablesReference": 701}
                                ]),
                                701 => json!([
                                    {"name": "field", "value": "99", "type": "i32", "variablesReference": 0}
                                ]),
                                _ => json!([]),
                            };
                            let msg = response(
                                &mut seq,
                                request_seq,
                                command,
                                json!({"variables": variables}),
                            );
                            write_frame(&mut writer, &msg).unwrap();
                        }
                        "evaluate" => {
                            let expression = arguments["expression"].as_str().unwrap_or_default();
                            let result = if expression == "1 + 2" { "3" } else { "42" };
                            let msg = response(
                                &mut seq,
                                request_seq,
                                command,
                                json!({"result": result, "type": "i32", "variablesReference": 0}),
                            );
                            write_frame(&mut writer, &msg).unwrap();
                        }
                        "continue" => {
                            let msg = response(
                                &mut seq,
                                request_seq,
                                command,
                                json!({"allThreadsContinued": true}),
                            );
                            write_frame(&mut writer, &msg).unwrap();
                            let continued = outgoing(
                                &mut seq,
                                "event",
                                json!({"event": "continued", "body": {"threadId": 7}}),
                            );
                            write_frame(&mut writer, &continued).unwrap();
                        }
                        "pause" => {
                            pause_count += 1;
                            let msg = response(&mut seq, request_seq, command, Value::Null);
                            write_frame(&mut writer, &msg).unwrap();
                            let body = if pause_count == 1 {
                                json!({
                                    "reason": "pause",
                                    "threadId": 7,
                                    "description": "Paused by user"
                                })
                            } else {
                                json!({
                                    "reason": "exception",
                                    "threadId": 7,
                                    "description": "ZeroDivisionError: division by zero",
                                    "text": "Uncaught exception"
                                })
                            };
                            let stopped = outgoing(
                                &mut seq,
                                "event",
                                json!({"event": "stopped", "body": body}),
                            );
                            write_frame(&mut writer, &stopped).unwrap();
                        }
                        "next" | "stepIn" | "stepOut" => {
                            let msg = response(&mut seq, request_seq, command, Value::Null);
                            write_frame(&mut writer, &msg).unwrap();
                        }
                        "terminate" => {
                            let msg = response(&mut seq, request_seq, command, Value::Null);
                            write_frame(&mut writer, &msg).unwrap();
                        }
                        "disconnect" => {
                            let msg = response(&mut seq, request_seq, command, Value::Null);
                            write_frame(&mut writer, &msg).unwrap();
                            break;
                        }
                        _ => {
                            let msg = error_response(&mut seq, request_seq, command, "unsupported");
                            write_frame(&mut writer, &msg).unwrap();
                        }
                    }
                }
                "response" => {
                    if message["request_seq"] == json!(900) {
                        assert_eq!(message["command"], json!("runInTerminal"));
                        assert_eq!(message["success"], json!(true));
                        reverse_answered = true;
                        let output = outgoing(
                            &mut seq,
                            "event",
                            json!({"event": "output", "body": {
                                "category": "console", "output": "你好 DAP\n"
                            }}),
                        );
                        write_frame(&mut writer, &output).unwrap();
                        let stopped = outgoing(
                            &mut seq,
                            "event",
                            json!({"event": "stopped", "body": {
                                "reason": "breakpoint", "threadId": 7, "description": "Breakpoint hit"
                            }}),
                        );
                        write_frame(&mut writer, &stopped).unwrap();
                    }
                }
                _ => {}
            }
        }
        assert!(
            reverse_answered,
            "runInTerminal reverse response was not received"
        );
    })
}

fn wait_for<F>(session: &mut DebugSession, timeout: Duration, label: &str, mut predicate: F)
where
    F: FnMut(&DebugSession) -> bool,
{
    let deadline = Instant::now() + timeout;
    loop {
        session.poll();
        if predicate(session) {
            return;
        }
        if Instant::now() >= deadline {
            panic!(
                "timed out waiting for {label}; state={:?}; breakpoints={:?}; threads={:?}; frames={:?}; scopes={:?}; vars={:?}; watches={:?}; console={:?}",
                session.state(),
                session.breakpoints(),
                session.threads(),
                session.stack_frames(),
                session.scopes(),
                session.variables(),
                session.watches(),
                session.console(),
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn debug_session_completes_handshake_inspection_watch_repl_stepping_and_shutdown() {
    let path = PathBuf::from("D:/work/main.rs");
    let mut breakpoints = BreakpointMap::new();
    let mut initial_breakpoint = Breakpoint::new(12);
    initial_breakpoint.condition = Some("x > 10".into());
    initial_breakpoint.hit_condition = Some("2".into());
    initial_breakpoint.log_message = Some("x = {x}".into());
    breakpoints.insert(path.clone(), vec![initial_breakpoint]);
    let config = LaunchConfiguration {
        name: "Debug demo".into(),
        kind: "fake".into(),
        request: "launch".into(),
        adapter: DebugAdapterSpec::new("fake-dap"),
        arguments: json!({"program": "demo", "cwd": "D:/work", "stopOnEntry": false}),
        stop_on_entry: false,
        pre_launch_task: None,
        post_debug_task: None,
        source: PathBuf::from("D:/work/.vscode/launch.json"),
        compound_members: Vec::new(),
        stop_all: false,
    };
    let to_adapter = Pipe::new();
    let to_client = Pipe::new();
    let adapter = spawn_fake_adapter(to_adapter.clone(), to_client.clone());
    let service =
        DapService::from_streams(to_client, to_adapter, "fake-dap", Duration::from_secs(2));
    let mut session = DebugSession::from_service(service, config, breakpoints);
    assert!(session.add_watch("answer + 1"));

    wait_for(
        &mut session,
        Duration::from_secs(3),
        "initial stop and automatic inspection",
        |session| {
            matches!(
                session.state(),
                DebugState::Stopped { thread_id: 7, reason, description: Some(_) }
                    if reason == "breakpoint"
            ) && session.threads().len() == 1
                && session.stack_frames().len() == 1
                && session.scopes().len() == 1
                && session.variables().contains_key(&700)
                && session
                    .watches()
                    .first()
                    .is_some_and(|watch| watch.value.as_deref() == Some("42"))
                && session.inline_values().len() == 2
                && session
                    .console()
                    .iter()
                    .any(|line| line.text.contains("你好 DAP"))
        },
    );

    assert_eq!(session.stop_generation(), 1);
    assert!(session.capabilities().exception_breakpoint_filters.len() == 2);
    assert!(session.exception_filters().contains("raised"));
    assert!(!session.exception_filters().contains("uncaught"));
    assert_eq!(
        session.exception_breakpoint_filters()[1].label,
        "Uncaught Exceptions"
    );
    assert!(session.capabilities().supports_exception_filter_options);
    assert!(session.exception_breakpoint_filters()[1].supports_condition);
    assert_eq!(
        session.exception_breakpoint_filters()[1]
            .description
            .as_deref(),
        Some("Break on uncaught exceptions")
    );
    assert_eq!(
        session.exception_breakpoint_filters()[1]
            .condition_description
            .as_deref(),
        Some("Python exception expression")
    );
    wait_for(
        &mut session,
        Duration::from_secs(2),
        "default exception filters synced",
        |session| {
            session
                .console()
                .iter()
                .any(|line| line.text == "exception filters: raised\n")
        },
    );
    assert!(session.toggle_exception_filter("uncaught"));
    wait_for(
        &mut session,
        Duration::from_secs(2),
        "updated exception filters synced",
        |session| {
            session
                .console()
                .iter()
                .any(|line| line.text == "exception filters: raised,uncaught\n")
        },
    );
    assert!(session.exception_filters().contains("uncaught"));
    assert!(!session.toggle_exception_filter("does-not-exist"));

    assert_eq!(session.exception_filter_condition("uncaught"), None);
    assert!(session.set_exception_filter_condition("uncaught", Some("exc is not None".into())));
    assert_eq!(
        session.exception_filter_condition("uncaught"),
        Some("exc is not None")
    );
    wait_for(
        &mut session,
        Duration::from_secs(2),
        "exception condition synced through filterOptions",
        |session| {
            session
                .console()
                .iter()
                .rev()
                .find(|line| line.text.starts_with("exception filters:"))
                .is_some_and(|line| {
                    line.text == "exception filters: raised,uncaught?exc is not None\n"
                })
        },
    );
    assert!(!session.set_exception_filter_condition("raised", Some("x > 1".into())));
    assert_eq!(session.exception_filter_condition("raised"), None);
    assert!(session.set_exception_filter_condition("uncaught", None));
    assert_eq!(session.exception_filter_condition("uncaught"), None);
    wait_for(
        &mut session,
        Duration::from_secs(2),
        "cleared exception condition synced",
        |session| {
            session
                .console()
                .iter()
                .rev()
                .find(|line| line.text.starts_with("exception filters:"))
                .is_some_and(|line| line.text == "exception filters: raised,uncaught\n")
        },
    );

    assert_eq!(session.inline_values()[0].line, 12);
    assert_eq!(session.inline_values()[0].display_text(), "answer = 42");
    assert_eq!(
        session.inline_values()[1].display_text(),
        "obj = Obj { field: 99 }"
    );
    assert_eq!(session.inline_values()[1].type_name, None);

    assert_eq!(session.threads()[0].name, "main");
    assert_eq!(session.stack_frames()[0].name, "main");
    assert_eq!(
        session.stack_frames()[0].source_path.as_deref(),
        Some(Path::new("D:/work/main.rs"))
    );
    assert_eq!(session.scopes()[0].name, "Locals");
    assert_eq!(session.variables()[&700][0].name, "answer");
    assert_eq!(session.variables()[&700][0].value, "42");
    assert_eq!(session.watches()[0].type_name.as_deref(), Some("i32"));
    assert!(session.capabilities().supports_configuration_done_request);
    assert!(session.capabilities().supports_terminate_request);
    assert_eq!(
        session.breakpoints()[&path][0].verified,
        Some(true),
        "breakpoint response must be matched back to the source line"
    );
    assert_eq!(session.breakpoints()[&path][0].id, Some(100));

    let terminal_requests = session.take_terminal_requests();
    assert_eq!(terminal_requests.len(), 1);
    assert_eq!(terminal_requests[0].args, vec!["echo", "debug"]);
    assert_eq!(
        terminal_requests[0]
            .env
            .get("RUSTCODE_DEBUG")
            .map(String::as_str),
        Some("1")
    );
    assert!(session.take_terminal_requests().is_empty());

    assert!(session.request_variables(701));
    wait_for(
        &mut session,
        Duration::from_secs(2),
        "nested variable expansion",
        |session| session.variables().get(&701).is_some(),
    );
    assert_eq!(session.variables()[&701][0].name, "field");
    assert_eq!(session.variables()[&701][0].value, "99");

    assert!(session.evaluate_repl("1 + 2"));
    wait_for(
        &mut session,
        Duration::from_secs(2),
        "REPL result",
        |session| {
            session
                .console()
                .iter()
                .any(|line| line.category == rc_dap::ConsoleCategory::Console && line.text == "3\n")
        },
    );

    assert!(session.continue_debug());
    wait_for(
        &mut session,
        Duration::from_secs(2),
        "continue running",
        |session| {
            matches!(session.state(), DebugState::Running) && session.inline_values().is_empty()
        },
    );
    assert_eq!(
        session.stop_generation(),
        1,
        "continuing must not count as a new stop"
    );

    assert!(session.pause());
    wait_for(
        &mut session,
        Duration::from_secs(2),
        "pause stop",
        |session| {
            matches!(
                session.state(),
                DebugState::Stopped { reason, .. } if reason == "pause"
            ) && session.variables().contains_key(&700)
        },
    );
    assert_eq!(session.stop_generation(), 2);

    assert!(session.step_over());
    wait_for(
        &mut session,
        Duration::from_secs(2),
        "step over running",
        |session| matches!(session.state(), DebugState::Running),
    );

    assert!(session.pause());
    wait_for(
        &mut session,
        Duration::from_secs(2),
        "exception stop with exceptionInfo",
        |session| {
            matches!(
                session.state(),
                DebugState::Stopped { reason, .. } if reason == "exception"
            ) && session.exception_info().is_some()
        },
    );
    assert_eq!(session.stop_generation(), 3);
    let exception = session.exception_info().unwrap();
    assert_eq!(exception.exception_id, "ZeroDivisionError");
    assert_eq!(exception.break_mode.as_deref(), Some("always"));
    assert_eq!(
        exception.full_type_name.as_deref(),
        Some("builtins.ZeroDivisionError")
    );
    assert_eq!(exception.summary(), "ZeroDivisionError: division by zero");

    assert!(!session.toggle_breakpoint(&path, 12));
    wait_for(
        &mut session,
        Duration::from_secs(2),
        "live breakpoint removal",
        |session| session.breakpoints()[&path].is_empty(),
    );
    assert!(session.toggle_breakpoint(&path, 14));
    wait_for(
        &mut session,
        Duration::from_secs(2),
        "live breakpoint add",
        |session| {
            session.breakpoints()[&path]
                .first()
                .is_some_and(|bp| bp.line == 14 && bp.verified == Some(true))
        },
    );
    assert!(!session.toggle_breakpoint(&path, 14));
    wait_for(
        &mut session,
        Duration::from_secs(2),
        "live breakpoint clear",
        |session| session.breakpoints()[&path].is_empty(),
    );

    session.stop();
    assert!(matches!(session.state(), DebugState::Terminated { .. }));
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        session.poll();
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(session);
    adapter.join().expect("fake adapter thread");
}
