//! End-to-end smoke for user/workspace `lsp.json` discovery and a configured
//! external stdio language server. The same executable doubles as a minimal
//! fake LSP server when spawned with `--fake-lsp`.

use std::io::{self, BufRead, BufReader, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use rc_ui_egui::lsp_client::{LspAction, LspManager};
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

fn run_fake_server() {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = stdout.lock();
    while let Some(message) = read_message(&mut reader).expect("read LSP message") {
        let id = message.get("id").cloned();
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        match method {
            "initialize" => {
                write_message(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "capabilities": {
                                "completionProvider": { "resolveProvider": true },
                                "documentRangeFormattingProvider": true,
                                "textDocumentSync": 1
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
                    .unwrap_or_default();
                let text = params
                    .pointer("/textDocument/text")
                    .or_else(|| params.pointer("/contentChanges/0/text"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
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
                                "message": format!("{DIAGNOSTIC_MARKER} ({} bytes)", text.len())
                            }]
                        }
                    }),
                )
                .expect("write diagnostics");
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
                "languageIds": ["python"]
            }
        }
    });
    std::fs::write(
        root.join(".rustcode/lsp.json"),
        serde_json::to_string_pretty(&config).unwrap(),
    )
    .unwrap();
    let sample = root.join("sample.py");
    let source = "print('configured lsp')\n";
    std::fs::write(&sample, source).unwrap();
    let sample = std::fs::canonicalize(sample).unwrap();

    let registry = LanguageServerRegistry::load_for_workspace(&root).expect("load lsp.json");
    let server = registry
        .for_language("python")
        .expect("configured python server");
    assert_eq!(server.name, "configured-fake");
    let mut manager = LspManager::start_command(
        &root,
        server.name.clone(),
        server.command.clone(),
        server.args.clone(),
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

    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if manager.diagnostics.get(&sample).is_some_and(|diagnostics| {
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.message.contains(DIAGNOSTIC_MARKER))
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
    println!(
        "configured LSP smoke OK: lsp.json routed python -> configured-fake, external stdio process initialized, published diagnostics and returned range formatting edits"
    );
    drop(manager);
    std::thread::sleep(Duration::from_millis(250));
    let _ = std::fs::remove_dir_all(root);
}
