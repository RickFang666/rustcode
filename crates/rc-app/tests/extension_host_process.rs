//! Verify the production binary exposes the internal extension-host server.
#![cfg(feature = "gui")]

use std::io::Write;
use std::process::{Command, Stdio};

use serde_json::{json, Value};

#[test]
fn rustcode_extension_host_subcommand_serves_bounded_json_protocol() {
    let root = std::env::temp_dir().join(format!(
        "rustcode-ext-host-cli-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let init = json!({
        "workspace_root": root,
        "extension_dirs": [],
        "state_dir": Value::Null,
        "configuration": {},
        "current_version": "0.1.0"
    });
    let payload = [
        init.to_string(),
        json!({"id": 1, "method": "ping", "params": null}).to_string(),
        json!({"id": 2, "method": "shutdown", "params": null}).to_string(),
    ]
    .join("\n")
        + "\n";
    let mut child = Command::new(env!("CARGO_BIN_EXE_rustcode"))
        .arg("extension-host")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn rustcode extension-host");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "worker failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let responses: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(responses.len(), 2);
    assert_eq!(responses[0]["id"], 1);
    assert!(responses[0]["result"]["pid"]
        .as_u64()
        .is_some_and(|pid| pid > 0));
    assert_eq!(responses[1]["id"], 2);
    assert!(responses[1].get("error").is_none());
    let _ = std::fs::remove_dir_all(root);
}
