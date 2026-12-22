//! End-to-end smoke for user/workspace `lsp.json` discovery and a configured
//! external stdio language server. The same executable doubles as a minimal
//! fake LSP server when spawned with `--fake-lsp`.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use rc_ui_egui::lsp_client::{DocumentHighlightKind, LspAction, LspManager};
use rc_workspace::LanguageServerRegistry;
use serde_json::{json, Value};

const DIAGNOSTIC_MARKER: &str = "configured language server received the document";

fn read_message<R: BufRead>(reader: &mut R) -> io::Result<Option<Value>> {
    let mut content_length = None;
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line)?;
        if read == 0 {
            return Ok(None);
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("Content-Length") {
                content_length = value.trim().parse::<usize>().ok();
            }
        }
    }
    let length = content_length
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing Content-Length"))?;
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body)?;
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn write_message<W: Write>(writer: &mut W, message: &Value) -> io::Result<()> {
    let body = serde_json::to_vec(message).expect("serialize LSP message");
    write!(writer, "Content-Length: {}\r\n\r\n", body.len())?;
    writer.write_all(&body)?;
    writer.flush()
}

fn position_to_byte(text: &str, target_line: u32, target_character: u32) -> usize {
    let mut line = 0u32;
    let mut character = 0u32;
    for (byte, ch) in text.char_indices() {
        if line == target_line && character >= target_character {
            return byte;
        }
        if ch == '\n' {
            if line == target_line {
                return byte;
            }
            line = line.saturating_add(1);
            character = 0;
        } else {
            character = character.saturating_add(ch.len_utf16() as u32);
        }
    }
    text.len()
}

fn apply_content_changes(document: &mut String, params: &Value) -> (usize, usize) {
    let mut incremental = 0usize;
    let mut full = 0usize;
    for change in params
        .get("contentChanges")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let new_text = change.get("text").and_then(Value::as_str).unwrap_or("");
        if let Some(range) = change.get("range") {
            let start_line = range
                .pointer("/start/line")
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32;
            let start_character = range
                .pointer("/start/character")
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32;
            let end_line = range
                .pointer("/end/line")
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32;
            let end_character = range
                .pointer("/end/character")
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32;
            let start = position_to_byte(document, start_line, start_character);
            let end = position_to_byte(document, end_line, end_character).max(start);
            document.replace_range(start..end, new_text);
            incremental += 1;
        } else {
            *document = new_text.to_string();
            full += 1;
        }
    }
    (incremental, full)
}

fn run_fake_server() {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = stdout.lock();
    let mut documents: HashMap<String, String> = HashMap::new();
    let mut incremental_updates = 0usize;
    let mut full_updates = 0usize;
    while let Some(message) = read_message(&mut reader).expect("read LSP message") {
        let id = message.get("id").cloned();
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        match method {
            "initialize" => {
                assert!(
                    std::env::current_dir()
                        .expect("server cwd")
                        .join("pyproject.toml")
                        .is_file(),
                    "rootMarkers should select the nested project as server cwd"
                );
                assert_eq!(
                    std::env::var("RUSTCODE_FAKE_ENV").as_deref(),
                    Ok("configured-env"),
                    "lsp.json env must reach the child process"
                );
                assert_eq!(
                    message.pointer("/params/initializationOptions/smoke/enabled"),
                    Some(&json!(true)),
                    "initialize must include initializationOptions"
                );
                assert_eq!(
                    message.pointer("/params/initializationOptions/count"),
                    Some(&json!(7))
                );
                write_message(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "capabilities": {
                                "completionProvider": { "resolveProvider": true, "triggerCharacters": [".", ":"] },
                                "documentRangeFormattingProvider": true,
                                "codeActionProvider": true,
                                "workspaceSymbolProvider": { "resolveProvider": true },
                                "foldingRangeProvider": true,
                                "documentHighlightProvider": true,
                                "selectionRangeProvider": true,
                                "documentLinkProvider": { "resolveProvider": true },
                                "callHierarchyProvider": true,
                                "renameProvider": { "prepareProvider": true },
                                "textDocumentSync": { "openClose": true, "change": 2 }
                            }
                        }
                    }),
                )
                .expect("write initialize response");
            }
            "initialized" => {}
            "textDocument/didOpen" | "textDocument/didChange" => {
                let params = message.get("params").cloned().unwrap_or(Value::Null);
                let uri = params
                    .pointer("/textDocument/uri")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if method == "textDocument/didOpen" {
                    let text = params
                        .pointer("/textDocument/text")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    documents.insert(uri.clone(), text.to_string());
                } else {
                    let document = documents.entry(uri.clone()).or_default();
                    let (incremental, full) = apply_content_changes(document, &params);
                    if incremental > 0 {
                        incremental_updates += 1;
                    }
                    if full > 0 {
                        full_updates += 1;
                    }
                }
                let text = documents.get(&uri).map(String::as_str).unwrap_or_default();
                let first_line = text.lines().next().unwrap_or_default();
                let end_character = first_line.encode_utf16().count() as u64;
                write_message(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "method": "textDocument/publishDiagnostics",
                        "params": {
                            "uri": uri,
                            "diagnostics": [{
                                "range": {
                                    "start": {"line": 0, "character": 0},
                                    "end": {"line": 0, "character": end_character}
                                },
                                "severity": 2,
                                "source": "configured-lsp-smoke",
                                "message": format!(
                                    "{DIAGNOSTIC_MARKER} ({} bytes, incremental={incremental_updates}, full={full_updates}, text={text:?})",
                                    text.len()
                                )
                            }]
                        }
                    }),
                )
                .expect("write diagnostics");
            }
            "textDocument/documentHighlight" => {
                assert_eq!(
                    message
                        .pointer("/params/position/line")
                        .and_then(Value::as_u64),
                    Some(0)
                );
                assert_eq!(
                    message
                        .pointer("/params/position/character")
                        .and_then(Value::as_u64),
                    Some(7)
                );
                write_message(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": [
                            {
                                "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 5}},
                                "kind": 2
                            },
                            {
                                "range": {"start": {"line": 0, "character": 6}, "end": {"line": 0, "character": 13}},
                                "kind": 3
                            },
                            {
                                "range": {"start": {"line": 0, "character": 14}, "end": {"line": 0, "character": 18}},
                                "kind": 1
                            }
                        ]
                    }),
                )
                .expect("write documentHighlight response");
            }
            "textDocument/prepareCallHierarchy" => {
                let uri = message
                    .pointer("/params/textDocument/uri")
                    .cloned()
                    .expect("prepareCallHierarchy uri");
                assert_eq!(
                    message
                        .pointer("/params/position/line")
                        .and_then(Value::as_u64),
                    Some(0)
                );
                assert_eq!(
                    message
                        .pointer("/params/position/character")
                        .and_then(Value::as_u64),
                    Some(7)
                );
                write_message(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": [{
                            "name": "configured",
                            "kind": 12,
                            "detail": "def configured",
                            "uri": uri,
                            "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 18}},
                            "selectionRange": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 10}},
                            "data": {"id": "root"}
                        }]
                    }),
                )
                .expect("write prepareCallHierarchy response");
            }
            "callHierarchy/outgoingCalls" => {
                assert_eq!(
                    message
                        .pointer("/params/item/data/id")
                        .and_then(Value::as_str),
                    Some("root")
                );
                let uri = message
                    .pointer("/params/item/uri")
                    .cloned()
                    .expect("call hierarchy item uri");
                write_message(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": [{
                            "to": {
                                "name": "formatted_helper",
                                "kind": 12,
                                "uri": uri,
                                "range": {"start": {"line": 0, "character": 12}, "end": {"line": 0, "character": 18}},
                                "selectionRange": {"start": {"line": 0, "character": 12}, "end": {"line": 0, "character": 18}},
                                "data": {"id": "callee"}
                            },
                            "fromRanges": [
                                {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 10}}
                            ]
                        }]
                    }),
                )
                .expect("write outgoingCalls response");
            }
            "callHierarchy/incomingCalls" => {
                assert_eq!(
                    message
                        .pointer("/params/item/data/id")
                        .and_then(Value::as_str),
                    Some("root")
                );
                let uri = message
                    .pointer("/params/item/uri")
                    .cloned()
                    .expect("call hierarchy item uri");
                write_message(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": [{
                            "from": {
                                "name": "caller_helper",
                                "kind": 12,
                                "uri": uri,
                                "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 5}},
                                "selectionRange": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 6}},
                                "data": {"id": "caller"}
                            },
                            "fromRanges": [
                                {"start": {"line": 0, "character": 6}, "end": {"line": 0, "character": 12}}
                            ]
                        }]
                    }),
                )
                .expect("write incomingCalls response");
            }
            "textDocument/documentLink" => {
                write_message(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": [
                            {
                                "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 5}},
                                "target": "https://example.com/configured",
                                "tooltip": "Configured docs"
                            },
                            {
                                "range": {"start": {"line": 0, "character": 6}, "end": {"line": 0, "character": 12}},
                                "tooltip": "Resolve this link",
                                "data": {"kind": "lazy", "row": 3}
                            }
                        ]
                    }),
                )
                .expect("write documentLink response");
            }
            "documentLink/resolve" => {
                assert_eq!(
                    message.pointer("/params/data/kind").and_then(Value::as_str),
                    Some("lazy")
                );
                assert_eq!(
                    message.pointer("/params/data/row").and_then(Value::as_u64),
                    Some(3)
                );
                let range = message
                    .pointer("/params/range")
                    .cloned()
                    .expect("resolved link preserves original range");
                write_message(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "range": range,
                            "target": "file:///resolved/target.rs#L3,2",
                            "tooltip": "Resolved document link",
                            "data": message.pointer("/params/data").cloned().unwrap_or(Value::Null)
                        }
                    }),
                )
                .expect("write documentLink resolve response");
            }
            "textDocument/selectionRange" => {
                let positions = message
                    .pointer("/params/positions")
                    .and_then(Value::as_array)
                    .expect("selectionRange positions array");
                assert_eq!(positions.len(), 2);
                assert_eq!(positions[0]["line"], 0);
                assert_eq!(positions[0]["character"], 7);
                assert_eq!(positions[1]["line"], 1);
                assert_eq!(positions[1]["character"], 2);
                write_message(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": [
                            {
                                "range": {"start": {"line": 0, "character": 7}, "end": {"line": 0, "character": 12}},
                                "parent": {
                                    "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 30}},
                                    "parent": {
                                        "range": {"start": {"line": 0, "character": 0}, "end": {"line": 1, "character": 14}}
                                    }
                                }
                            },
                            {
                                "range": {"start": {"line": 1, "character": 2}, "end": {"line": 1, "character": 8}},
                                "parent": {"range": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 14}}}
                            }
                        ]
                    }),
                )
                .expect("write selectionRange response");
            }
            "textDocument/completion" => {
                let context = message
                    .get("params")
                    .and_then(|params| params.get("context"));
                let label = if context
                    .and_then(|context| context.get("triggerKind"))
                    .and_then(Value::as_u64)
                    == Some(2)
                    && context
                        .and_then(|context| context.get("triggerCharacter"))
                        .and_then(Value::as_str)
                        == Some(".")
                {
                    "auto-triggered"
                } else if context
                    .and_then(|context| context.get("triggerKind"))
                    .and_then(Value::as_u64)
                    == Some(1)
                {
                    "manual-invoke"
                } else {
                    "wrong-context"
                };
                write_message(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "isIncomplete": false,
                            "items": [{
                                "label": label,
                                "kind": 3,
                                "insertText": label
                            }]
                        }
                    }),
                )
                .expect("write completion response");
            }
            "textDocument/foldingRange" => {
                write_message(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": [
                            {"startLine": 0, "endLine": 1, "kind": "region"},
                            {"startLine": 1, "endLine": 3, "kind": "comment", "collapsedText": "..."}
                        ]
                    }),
                )
                .expect("write foldingRange response");
            }
            "workspace/symbol" => {
                let uri = documents
                    .keys()
                    .next()
                    .cloned()
                    .unwrap_or_else(|| "file:///workspace/deferred.py".into());
                write_message(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": [{
                            "name": "deferred_symbol",
                            "kind": 12,
                            "location": { "uri": uri },
                            "data": { "resolveId": 7 }
                        }]
                    }),
                )
                .expect("write unresolved workspace symbol");
            }
            "workspaceSymbol/resolve" => {
                assert_eq!(
                    message
                        .pointer("/params/data/resolveId")
                        .and_then(Value::as_u64),
                    Some(7),
                    "workspaceSymbol/resolve must echo original data"
                );
                let uri = message
                    .pointer("/params/location/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("file:///workspace/deferred.py");
                write_message(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "name": "deferred_symbol",
                            "kind": 12,
                            "location": {
                                "uri": uri,
                                "range": {
                                    "start": {"line": 3, "character": 4},
                                    "end": {"line": 3, "character": 12}
                                }
                            },
                            "data": { "resolveId": 7 }
                        }
                    }),
                )
                .expect("write resolved workspace symbol");
            }
            "textDocument/codeAction" => {
                write_message(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": [
                            {
                                "title": "Non-preferred action",
                                "kind": "quickfix",
                                "command": {
                                    "title": "Non-preferred action",
                                    "command": "fake.nonPreferred"
                                }
                            },
                            {
                                "title": "Disabled action",
                                "kind": "quickfix",
                                "disabled": {"reason": "unavailable"},
                                "command": {
                                    "title": "Disabled action",
                                    "command": "fake.disabled"
                                }
                            },
                            {
                                "title": "Preferred action",
                                "kind": "quickfix",
                                "isPreferred": true,
                                "command": {
                                    "title": "Preferred action",
                                    "command": "fake.preferred"
                                }
                            }
                        ]
                    }),
                )
                .expect("write codeAction response");
            }
            "textDocument/prepareRename" => {
                write_message(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "range": {
                                "start": {"line": 0, "character": 6},
                                "end": {"line": 0, "character": 12}
                            },
                            "placeholder": "configured"
                        }
                    }),
                )
                .expect("write prepareRename response");
            }
            "textDocument/rangeFormatting" => {
                let range = message
                    .pointer("/params/range")
                    .cloned()
                    .unwrap_or_else(|| {
                        json!({
                            "start": {"line": 0, "character": 0},
                            "end": {"line": 0, "character": 25}
                        })
                    });
                write_message(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": [{
                            "range": range,
                            "newText": "print('formatted by fake lsp')"
                        }]
                    }),
                )
                .expect("write range formatting response");
            }
            "shutdown" => {
                write_message(
                    &mut writer,
                    &json!({"jsonrpc": "2.0", "id": id, "result": null}),
                )
                .expect("write shutdown response");
            }
            "exit" => break,
            _ => {
                if let Some(id) = id {
                    write_message(
                        &mut writer,
                        &json!({"jsonrpc": "2.0", "id": id, "result": null}),
                    )
                    .expect("write generic response");
                }
            }
        }
    }
}

fn workspace_root() -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "rustcode-configured-lsp-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(root.join(".rustcode")).unwrap();
    root
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--fake-lsp") {
        run_fake_server();
        return;
    }

    let root = workspace_root();
    let config_dir = root.join("user-config");
    std::fs::create_dir_all(&config_dir).unwrap();
    // Isolate this smoke from any real user lsp.json on the host and opt in
    // to the temporary workspace config from the trusted user-level layer.
    std::env::set_var("RUSTCODE_CONFIG_DIR", &config_dir);
    std::fs::write(
        config_dir.join("lsp.json"),
        r#"{"allowWorkspaceServers":true,"servers":{}}"#,
    )
    .unwrap();
    let executable = std::env::current_exe().expect("current example executable");
    let config = json!({
        "servers": {
            "configured-fake": {
                "command": executable.to_string_lossy(),
                "args": ["--fake-lsp"],
                "languageIds": ["python"],
                "env": { "RUSTCODE_FAKE_ENV": "configured-env" },
                "initializationOptions": { "smoke": { "enabled": true }, "count": 7 },
                "rootMarkers": ["pyproject.toml"]
            }
        }
    });
    std::fs::write(
        root.join(".rustcode/lsp.json"),
        serde_json::to_string_pretty(&config).unwrap(),
    )
    .unwrap();
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("pyproject.toml"),
        "[project]\nname='configured'\n",
    )
    .unwrap();
    let sample = project.join("sample.py");
    let source = "print('configured lsp')\n";
    std::fs::write(&sample, source).unwrap();
    let sample = std::fs::canonicalize(sample).unwrap();

    let registry = LanguageServerRegistry::load_for_workspace(&root).expect("load lsp.json");
    let server = registry
        .for_language("python")
        .expect("configured python server");
    assert_eq!(server.name, "configured-fake");
    let server_root = server.root_for_path(&root, &sample);
    assert_eq!(server_root, std::fs::canonicalize(&project).unwrap());
    let mut manager = LspManager::start_command_with_options(
        &server_root,
        server.name.clone(),
        server.command.clone(),
        server.args.clone(),
        server.env.clone(),
        server.initialization_options.clone(),
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    while !manager.ready && Instant::now() < deadline {
        let _ = manager.recv_timeout(Duration::from_millis(200));
    }
    assert!(
        manager.ready,
        "configured server did not initialize: {}",
        manager.status
    );
    manager.did_change(&sample, "python", source);

    assert!(manager.supports_incremental_sync());
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if manager.diagnostics.get(&sample).is_some_and(|diagnostics| {
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.message.contains("incremental=0, full=0"))
        }) {
            break;
        }
        let _ = manager.recv_timeout(Duration::from_millis(200));
        assert!(
            Instant::now() < deadline,
            "configured server diagnostics timed out: {}",
            manager.status
        );
    }
    let updated_source = "print('configured incremental sync')\n# second line\n";
    manager.did_change(&sample, "python", updated_source);
    let expected_marker = format!(
        "({} bytes, incremental=1, full=0, text={updated_source:?})",
        updated_source.len()
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if manager.diagnostics.get(&sample).is_some_and(|diagnostics| {
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.message.contains(&expected_marker))
        }) {
            break;
        }
        let _ = manager.recv_timeout(Duration::from_millis(200));
        assert!(
            Instant::now() < deadline,
            "configured server did not reconstruct incremental document: {:?}; status={}",
            manager.diagnostics.get(&sample),
            manager.status
        );
    }
    assert_eq!(manager.incremental_changes_sent(), 1);
    assert_eq!(manager.full_changes_sent(), 0);
    assert!(manager.supports_folding_ranges());
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(ranges) = manager.folding_ranges_for(&sample) {
            assert_eq!(ranges.len(), 2);
            assert_eq!((ranges[0].start_line, ranges[0].end_line), (0, 1));
            assert_eq!(ranges[0].kind.as_deref(), Some("region"));
            assert_eq!((ranges[1].start_line, ranges[1].end_line), (1, 3));
            assert_eq!(ranges[1].kind.as_deref(), Some("comment"));
            break;
        }
        let _ = manager.recv_timeout(Duration::from_millis(200));
        assert!(
            Instant::now() < deadline,
            "configured server foldingRange timed out: {}",
            manager.status
        );
    }
    assert!(manager.supports_document_highlights());
    assert!(manager.request_document_highlights(&sample, 0, 7));
    let deadline = Instant::now() + Duration::from_secs(10);
    while manager.document_highlights_for(&sample).is_none() && Instant::now() < deadline {
        let _ = manager.recv_timeout(Duration::from_millis(200));
    }
    let highlights = manager
        .document_highlights_for(&sample)
        .expect("configured server documentHighlight timed out");
    assert_eq!(highlights.len(), 3);
    assert_eq!(highlights[0].kind, DocumentHighlightKind::Read);
    assert_eq!(
        (highlights[0].start_character, highlights[0].end_character),
        (0, 5)
    );
    assert_eq!(highlights[1].kind, DocumentHighlightKind::Write);
    assert_eq!(
        (highlights[1].start_character, highlights[1].end_character),
        (6, 13)
    );
    assert_eq!(highlights[2].kind, DocumentHighlightKind::Text);
    manager.clear_document_highlights();
    assert!(manager.document_highlights_for(&sample).is_none());

    assert!(manager.supports_document_links());
    assert!(manager.supports_document_link_resolve());
    let deadline = Instant::now() + Duration::from_secs(10);
    while !manager
        .document_links_for(&sample)
        .is_some_and(|links| links.len() == 2)
        && Instant::now() < deadline
    {
        let _ = manager.recv_timeout(Duration::from_millis(200));
    }
    let links = manager
        .document_links_for(&sample)
        .expect("configured server documentLink timed out");
    assert_eq!(links.len(), 2);
    assert_eq!(
        links[0].target.as_deref(),
        Some("https://example.com/configured")
    );
    assert_eq!(links[0].tooltip.as_deref(), Some("Configured docs"));
    assert!(links[1].target.is_none());
    assert_eq!(links[1].tooltip.as_deref(), Some("Resolve this link"));
    assert!(manager.request_document_link_resolve(&sample, 1));
    let deadline = Instant::now() + Duration::from_secs(10);
    let resolved_action = loop {
        if let Some(action @ LspAction::DocumentLinkResolved { .. }) =
            manager.recv_timeout(Duration::from_millis(200))
        {
            break action;
        }
        assert!(
            Instant::now() < deadline,
            "configured server documentLink/resolve timed out: {}",
            manager.status
        );
    };
    let LspAction::DocumentLinkResolved {
        index,
        target,
        error,
        ..
    } = resolved_action
    else {
        unreachable!();
    };
    assert_eq!(index, 1);
    assert!(error.is_none());
    assert_eq!(target.as_deref(), Some("file:///resolved/target.rs#L3,2"));
    let link = &manager.document_links_for(&sample).unwrap()[1];
    assert_eq!(link.tooltip.as_deref(), Some("Resolved document link"));
    assert_eq!((link.range.start_line, link.range.end_line), (0, 0));

    assert!(manager.supports_call_hierarchy());
    assert!(manager.request_prepare_call_hierarchy(&sample, 0, 7));
    let deadline = Instant::now() + Duration::from_secs(10);
    let prepared_action = loop {
        if let Some(action @ LspAction::ShowCallHierarchy { .. }) =
            manager.recv_timeout(Duration::from_millis(200))
        {
            break action;
        }
        assert!(
            Instant::now() < deadline,
            "configured server prepareCallHierarchy timed out: {}",
            manager.status
        );
    };
    let LspAction::ShowCallHierarchy { items, error, .. } = prepared_action else {
        unreachable!();
    };
    assert!(error.is_none());
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].name, "configured");
    let call_root = items[0].clone();
    assert!(manager.request_call_hierarchy_calls(&sample, &call_root, false));
    let deadline = Instant::now() + Duration::from_secs(10);
    let outgoing_action = loop {
        if let Some(
            action @ LspAction::ShowCallHierarchyCalls {
                incoming: false, ..
            },
        ) = manager.recv_timeout(Duration::from_millis(200))
        {
            break action;
        }
        assert!(
            Instant::now() < deadline,
            "configured server outgoingCalls timed out: {}",
            manager.status
        );
    };
    let LspAction::ShowCallHierarchyCalls { calls, error, .. } = outgoing_action else {
        unreachable!();
    };
    assert!(error.is_none());
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].item.name, "formatted_helper");
    assert_eq!(calls[0].from_ranges.len(), 1);
    assert!(manager.request_call_hierarchy_calls(&sample, &call_root, true));
    let deadline = Instant::now() + Duration::from_secs(10);
    let incoming_action = loop {
        if let Some(action @ LspAction::ShowCallHierarchyCalls { incoming: true, .. }) =
            manager.recv_timeout(Duration::from_millis(200))
        {
            break action;
        }
        assert!(
            Instant::now() < deadline,
            "configured server incomingCalls timed out: {}",
            manager.status
        );
    };
    let LspAction::ShowCallHierarchyCalls { calls, error, .. } = incoming_action else {
        unreachable!();
    };
    assert!(error.is_none());
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].item.name, "caller_helper");

    assert!(manager.supports_selection_ranges());
    let requested_positions = vec![(0, 7), (1, 2)];
    assert!(manager.request_selection_ranges(&sample, &requested_positions));
    let deadline = Instant::now() + Duration::from_secs(10);
    let selection_action = loop {
        if let Some(action @ LspAction::SelectionRanges { .. }) =
            manager.recv_timeout(Duration::from_millis(200))
        {
            break action;
        }
        assert!(
            Instant::now() < deadline,
            "configured server selectionRange timed out: {}",
            manager.status
        );
    };
    let LspAction::SelectionRanges {
        version,
        positions,
        chains,
        error,
        ..
    } = selection_action
    else {
        unreachable!();
    };
    assert_eq!(version, 2);
    assert_eq!(positions, requested_positions);
    assert!(error.is_none());
    assert_eq!(chains.len(), 2);
    assert_eq!(chains[0].len(), 3);
    assert_eq!(chains[1].len(), 2);
    assert_eq!(
        (
            chains[0][2].start_line,
            chains[0][2].start_character,
            chains[0][2].end_line,
            chains[0][2].end_character
        ),
        (0, 0, 1, 14)
    );

    assert!(manager.supports_prepare_rename());
    assert!(manager.request_prepare_rename(&sample, 0, 7));
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut prepared = false;
    while Instant::now() < deadline {
        if let Some(LspAction::PrepareRename {
            range: Some(range),
            placeholder,
            ..
        }) = manager.recv_timeout(Duration::from_millis(200))
        {
            assert_eq!((range.start_line, range.start_character), (0, 6));
            assert_eq!((range.end_line, range.end_character), (0, 12));
            assert_eq!(placeholder.as_deref(), Some("configured"));
            prepared = true;
            break;
        }
    }
    assert!(prepared, "configured server prepareRename timed out");
    assert!(manager.request_code_actions(&sample, (0, 0), (0, 12)));
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut ranked_actions = false;
    while Instant::now() < deadline {
        if let Some(LspAction::ShowCodeActions { actions }) =
            manager.recv_timeout(Duration::from_millis(200))
        {
            assert_eq!(actions.len(), 2);
            assert!(actions[0].is_preferred);
            assert_eq!(actions[0].title, "Preferred action");
            assert_eq!(actions[1].title, "Non-preferred action");
            assert!(actions
                .iter()
                .all(|action| action.title != "Disabled action"));
            ranked_actions = true;
            break;
        }
    }
    assert!(
        ranked_actions,
        "configured server codeAction ranking timed out"
    );
    assert!(manager.supports_workspace_symbol_resolve());
    assert!(manager.request_workspace_symbol("deferred_symbol"));
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut unresolved = false;
    while Instant::now() < deadline {
        if let Some(LspAction::ShowWorkspaceSymbols { query, symbols, .. }) =
            manager.recv_timeout(Duration::from_millis(200))
        {
            if query == "deferred_symbol" {
                assert_eq!(symbols.len(), 1);
                assert_eq!(symbols[0].name, "deferred_symbol");
                assert_eq!(symbols[0].path, sample);
                assert!(!symbols[0].resolved);
                unresolved = true;
                break;
            }
        }
    }
    assert!(
        unresolved,
        "configured server unresolved workspace symbol timed out"
    );
    assert!(manager.request_workspace_symbol_resolve(0));
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut resolved = false;
    while Instant::now() < deadline {
        if let Some(LspAction::WorkspaceSymbolResolved {
            query,
            index,
            result: Ok(symbol),
        }) = manager.recv_timeout(Duration::from_millis(200))
        {
            assert_eq!(query, "deferred_symbol");
            assert_eq!(index, 0);
            assert!(symbol.resolved);
            assert_eq!(symbol.path, sample);
            assert_eq!((symbol.line, symbol.utf16_column), (3, 4));
            resolved = true;
            break;
        }
    }
    assert!(
        resolved,
        "configured server workspaceSymbol/resolve timed out"
    );
    assert!(manager.supports_range_formatting());
    let end_character = source.trim_end().chars().count() as u32;
    assert!(manager.request_range_formatting(&sample, 0, 0, 0, end_character, 4, true));
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut formatted = false;
    while Instant::now() < deadline {
        if let Some(LspAction::ApplyWorkspaceEdit { changes, label }) =
            manager.recv_timeout(Duration::from_millis(200))
        {
            if label == "格式化选区" {
                assert_eq!(
                    changes[&sample][0].new_text,
                    "print('formatted by fake lsp')"
                );
                formatted = true;
                break;
            }
        }
    }
    assert!(
        formatted,
        "configured server range formatting timed out: {}",
        manager.status
    );
    assert!(manager.supports_completion());
    assert!(manager.is_completion_trigger_character('.'));
    assert!(!manager.is_completion_trigger_character('@'));
    assert!(manager.request_completion_with_context(&sample, 0, 10, 3, Some("."), 2,));
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut auto_triggered = false;
    while Instant::now() < deadline {
        let _ = manager.recv_timeout(Duration::from_millis(200));
        if manager.completions.as_ref().is_some_and(|state| {
            state
                .items
                .iter()
                .any(|item| item.label == "auto-triggered")
        }) {
            auto_triggered = true;
            break;
        }
    }
    assert!(
        auto_triggered,
        "configured server auto completion context timed out: {}",
        manager.status
    );

    assert!(manager.request_completion(&sample, 0, 10, 3));
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut manual_invoke = false;
    while Instant::now() < deadline {
        let _ = manager.recv_timeout(Duration::from_millis(200));
        if manager
            .completions
            .as_ref()
            .is_some_and(|state| state.items.iter().any(|item| item.label == "manual-invoke"))
        {
            manual_invoke = true;
            break;
        }
    }
    assert!(
        manual_invoke,
        "configured server manual completion context timed out: {}",
        manager.status
    );

    // A debounced didChange sync must preserve the local snippet popup opened
    // after the edit while canceling pending remote completion requests.
    let mut local = manager.completions.as_ref().unwrap().items[0].clone();
    local.label = "local-snippet".into();
    local.insert_text = "local()".into();
    local.insert_text_format = 1;
    manager.set_local_completions(&sample, vec![local], 3);
    let after_edit = format!("{updated_source}# local edit\n");
    manager.did_change(&sample, "python", &after_edit);
    assert_eq!(manager.local_completion_count(), 1);
    assert!(manager
        .completions
        .as_ref()
        .is_some_and(|state| { state.items.iter().any(|item| item.label == "local-snippet") }));

    println!(
        "configured LSP smoke OK: lsp.json routed python -> configured-fake, external stdio process initialized with rootMarkers/env/initializationOptions, reconstructed an incremental didChange, handled documentHighlight read/write/text ranges, lazily resolved documentLink entries, prepared callHierarchy and resolved incoming/outgoing calls, returned multi-position selectionRange chains, prepareRename, ranked preferred code actions, lazily resolved workspaceSymbol, returned foldingRange kinds, auto/manual completion trigger contexts, preserved local snippets across didChange, and returned range formatting edits"
    );
    drop(manager);
    std::thread::sleep(Duration::from_millis(250));
    let _ = std::fs::remove_dir_all(root);
}
