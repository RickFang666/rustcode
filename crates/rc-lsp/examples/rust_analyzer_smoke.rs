//! 用真实 rust-analyzer 验证 initialize、文档同步与 hover 请求。

use std::time::{Duration, Instant};

use rc_lsp::{path_to_uri, rust_analyzer_command, LspService, ServiceEvent};
use serde_json::json;

fn main() {
    let root = std::env::current_dir()
        .expect("current dir")
        .canonicalize()
        .expect("canonical workspace root");
    let file =
        std::fs::canonicalize(root.join("crates/rc-core/src/multi.rs")).expect("canonical file");
    let text = std::fs::read_to_string(&file).expect("read smoke source");
    let (line, column) = text
        .lines()
        .enumerate()
        .find_map(|(line, value)| {
            value
                .find("pub fn replace_selections")
                .map(|column| (line as u32, (column + 8) as u32))
        })
        .expect("replace_selections not found");

    let service = LspService::spawn(rust_analyzer_command(), &[], Some(&root), &root)
        .expect("spawn rust-analyzer");
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut initialized = false;
    while Instant::now() < deadline && !initialized {
        match service.recv_timeout(Duration::from_millis(500)) {
            Some(ServiceEvent::Initialized(Ok(_))) => initialized = true,
            Some(ServiceEvent::Initialized(Err(error))) => panic!("initialize failed: {error}"),
            _ => {}
        }
    }
    assert!(initialized, "rust-analyzer did not initialize in time");
    println!("initialized rust-analyzer");

    let uri = path_to_uri(&file);
    service.notify(
        "textDocument/didOpen",
        json!({"textDocument": {"uri": uri, "languageId": "rust", "version": 1, "text": text}}),
    );
    // Workspace loading is asynchronous. Retry hover until analysis returns a result.
    let mut hover: Option<serde_json::Value> = None;
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut id = 1u64;
    while Instant::now() < deadline && hover.is_none() {
        assert!(service.request(
            id,
            "textDocument/hover",
            json!({
                "textDocument": {"uri": uri},
                "position": {"line": line, "character": column}
            })
        ));
        let wait_until = Instant::now() + Duration::from_secs(2);
        while Instant::now() < wait_until {
            match service.recv_timeout(Duration::from_millis(200)) {
                Some(ServiceEvent::Response {
                    id: response_id,
                    result,
                }) if response_id == id => {
                    match result {
                        Ok(value) => {
                            if value
                                .get("contents")
                                .is_some_and(|contents| !contents.is_null())
                            {
                                hover = Some(value);
                            }
                        }
                        Err(error) => eprintln!("hover request error: {error}"),
                    }
                    break;
                }
                Some(ServiceEvent::Diagnostics { uri, diagnostics }) => {
                    println!("diagnostics for {uri}: {}", diagnostics.len());
                }
                _ => {}
            }
        }
        if hover.is_none() {
            std::thread::sleep(Duration::from_millis(500));
            id += 1;
        }
    }
    let hover = hover.expect("rust-analyzer did not return hover within 60s");
    let preview: String = hover.to_string().chars().take(240).collect();
    println!("hover response: {preview}");
    service.shutdown();
    println!("rust-analyzer smoke passed");
}
