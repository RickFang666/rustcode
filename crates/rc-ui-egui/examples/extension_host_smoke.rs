//! Real cross-process extension-host smoke test.
//!
//! Normal mode creates WAT extensions, enables the out-of-process backend on
//! `ExtensionHost`, and verifies process identity, persistent guest state,
//! configuration, status bar/log propagation, wall-clock timeout and hard
//! cancellation with automatic worker restart. `--extension-host-worker`
//! switches the same executable into the hidden worker mode.

use std::path::Path;
use std::time::{Duration, Instant};

use rc_ext::ExtensionHost;
use serde_json::{json, Value};

fn wat_data(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("\\{byte:02x}")).collect()
}

fn write_extension(root: &Path, name: &str, command: &str, wat_source: &str, permissions: &[&str]) {
    let dir = root.join(".rustcode").join("extensions").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = json!({
        "name": name,
        "version": "0.1.0",
        "engines": { "rustcode": "^0.1" },
        "main": "./demo.wasm",
        "activationEvents": [],
        "permissions": permissions,
        "contributes": {
            "commands": [{ "command": command, "title": format!("Run {name}") }]
        }
    });
    std::fs::write(
        dir.join("package.json"),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();
    let bytes = wat::parse_str(wat_source).expect("compile smoke WAT");
    std::fs::write(dir.join("demo.wasm"), bytes).unwrap();
}

fn persistent_wat() -> String {
    let first = r#"{"ok":true,"result":{"count":1}}"#;
    let second = r#"{"ok":false,"error":"transient guest error"}"#;
    let third = r#"{"ok":true,"result":{"count":3}}"#;
    format!(
        r#"(module
          (memory (export "memory") 1)
          (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0)
          (func (export "rustcode_dispatch") (param i32 i32) (result i64)
            (local $n i32)
            (local.set $n (i32.load (i32.const 9000)))
            (i32.store (i32.const 9000) (i32.add (local.get $n) (i32.const 1)))
            (if (result i64) (i32.eq (local.get $n) (i32.const 0))
              (then (i64.or (i64.shl (i64.const 256) (i64.const 32)) (i64.const {})))
              (else
                (if (result i64) (i32.eq (local.get $n) (i32.const 1))
                  (then (i64.or (i64.shl (i64.const 512) (i64.const 32)) (i64.const {})))
                  (else (i64.or (i64.shl (i64.const 768) (i64.const 32)) (i64.const {})))))))
          (data (i32.const 256) "{}")
          (data (i32.const 512) "{}")
          (data (i32.const 768) "{}"))"#,
        first.len(),
        second.len(),
        third.len(),
        wat_data(first.as_bytes()),
        wat_data(second.as_bytes()),
        wat_data(third.as_bytes()),
    )
}

fn config_wat() -> String {
    let response = r#"{"ok":true,"result":{"configured":true}}"#;
    format!(
        r#"(module
          (import "rustcode" "config_get" (func $config_get (param i32 i32 i32 i32) (result i32)))
          (memory (export "memory") 1)
          (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0)
          (func (export "rustcode_dispatch") (param i32 i32) (result i64)
            (local $status i32)
            (local.set $status (call $config_get (i32.const 1024) (i32.const 13) (i32.const 2048) (i32.const 64)))
            (if (i32.eqz (i32.or (i32.eq (local.get $status) (i32.const 4)) (i32.eq (local.get $status) (i32.const 5)))) (then unreachable))
            (if (i32.ne (i32.load8_u (i32.const 2048)) (i32.const 34)) (then unreachable))
            (if (i32.eqz (i32.or
                  (i32.eq (i32.load8_u (i32.const 2049)) (i32.const 104))
                  (i32.eq (i32.load8_u (i32.const 2049)) (i32.const 98)))) (then unreachable))
            (if (i32.eqz (i32.or
                  (i32.eq (i32.load8_u (i32.const 2050)) (i32.const 105))
                  (i32.eq (i32.load8_u (i32.const 2050)) (i32.const 121)))) (then unreachable))
            i64.const 256
            i64.const 32
            i64.shl
            i64.const {}
            i64.or)
          (data (i32.const 256) "{}")
          (data (i32.const 1024) "demo.greeting"))"#,
        response.len(),
        wat_data(response.as_bytes()),
    )
}

fn status_wat() -> String {
    let payload = r#"{"id":"worker.ready","text":"Worker ready","tooltip":"From worker","command":"persistent.run","alignment":"right","priority":9}"#;
    let response = r#"{"ok":true,"result":{"shown":true}}"#;
    format!(
        r#"(module
          (import "rustcode" "status_bar_set" (func $status_set (param i32 i32) (result i32)))
          (memory (export "memory") 1)
          (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0)
          (func (export "rustcode_dispatch") (param i32 i32) (result i64)
            (if (i32.ne (call $status_set (i32.const 1024) (i32.const {})) (i32.const 0)) (then unreachable))
            i64.const 256
            i64.const 32
            i64.shl
            i64.const {}
            i64.or)
          (data (i32.const 256) "{}")
          (data (i32.const 1024) "{}"))"#,
        payload.len(),
        response.len(),
        wat_data(response.as_bytes()),
        wat_data(payload.as_bytes()),
    )
}

fn log_wat() -> String {
    let message = "worker log";
    let response = r#"{"ok":true,"result":"logged"}"#;
    format!(
        r#"(module
          (import "rustcode" "log" (func $log (param i32 i32 i32) (result i32)))
          (memory (export "memory") 1)
          (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0)
          (func (export "rustcode_dispatch") (param i32 i32) (result i64)
            (drop (call $log (i32.const 2) (i32.const 1024) (i32.const {})))
            i64.const 256
            i64.const 32
            i64.shl
            i64.const {}
            i64.or)
          (data (i32.const 256) "{}")
          (data (i32.const 1024) "{}"))"#,
        message.len(),
        response.len(),
        wat_data(response.as_bytes()),
        wat_data(message.as_bytes()),
    )
}

fn loop_wat() -> &'static str {
    r#"(module
      (memory (export "memory") 1)
      (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0)
      (func (export "rustcode_dispatch") (param i32 i32) (result i64)
        (loop $forever
          br $forever)
        i64.const 0))"#
}

fn main() {
    if std::env::args().any(|arg| arg == "--extension-host-worker") {
        if let Err(error) = rc_ext::run_extension_host_stdio() {
            eprintln!("extension host worker error: {error}");
            std::process::exit(1);
        }
        return;
    }
    run_smoke().unwrap_or_else(|error| {
        eprintln!("extension host smoke failed: {error}");
        std::process::exit(1);
    });
}

fn run_smoke() -> Result<(), String> {
    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    let root = std::env::temp_dir().join(format!(
        "rustcode-extension-host-smoke-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(root.join(".rustcode").join("extensions"))
        .map_err(|error| error.to_string())?;
    write_extension(
        &root,
        "persistent",
        "persistent.run",
        &persistent_wat(),
        &[],
    );
    write_extension(&root, "config", "config.read", &config_wat(), &[]);
    write_extension(&root, "status", "status.show", &status_wat(), &[]);
    write_extension(&root, "logger", "logger.run", &log_wat(), &[]);
    write_extension(&root, "loop", "loop.run", loop_wat(), &[]);
    let extensions = root.join(".rustcode").join("extensions");
    let state_dir = root.join("state");

    let mut host = ExtensionHost::new();
    host.set_state_dir(state_dir.clone());
    let report = host.load_extensions_dir(&extensions, &root, "0.1.0");
    if report.loaded != 5 || !report.failures.is_empty() {
        return Err(format!("failed to load smoke extensions: {report:?}"));
    }
    host.set_configuration(json!({ "demo.greeting": "hi" }));
    host.enable_process_host_with_timeout(
        &executable,
        &["--extension-host-worker".into()],
        &root,
        vec![extensions.clone()],
        "0.1.0",
        Duration::from_secs(5),
    )
    .map_err(|error| error.to_string())?;

    let configured = host
        .execute("config.read", Value::Null)
        .map_err(|error| error.to_string())?;
    if configured != json!({ "configured": true }) {
        return Err(format!("config_get smoke mismatch: {configured}"));
    }
    let first_pid = host
        .process_host_pid()
        .ok_or_else(|| "worker PID missing after first command".to_string())?;
    if first_pid == std::process::id() {
        return Err("extension command executed in the UI process".into());
    }
    host.set_configuration(json!({ "demo.greeting": "bye" }));
    if host
        .execute("config.read", Value::Null)
        .map_err(|error| error.to_string())?
        != json!({ "configured": true })
    {
        return Err("live configuration update did not reach worker".into());
    }
    if host.process_host_pid() != Some(first_pid) {
        return Err("configuration update unexpectedly restarted worker".into());
    }
    if host
        .execute("persistent.run", json!({ "call": 1 }))
        .map_err(|error| error.to_string())?
        != json!({ "count": 1 })
    {
        return Err("persistent first result mismatch".into());
    }
    let error = host
        .execute("persistent.run", json!({ "call": 2 }))
        .expect_err("second call should return guest business error")
        .to_string();
    if !error.contains("transient guest error") {
        return Err(format!("unexpected persistent error: {error}"));
    }
    if host
        .execute("persistent.run", json!({ "call": 3 }))
        .map_err(|error| error.to_string())?
        != json!({ "count": 3 })
    {
        return Err("guest state was not retained across business error".into());
    }
    if host.process_host_pid() != Some(first_pid) {
        return Err("worker restarted after business error".into());
    }
    if host
        .execute("status.show", Value::Null)
        .map_err(|error| error.to_string())?
        != json!({ "shown": true })
    {
        return Err("status command result mismatch".into());
    }
    let status = host.status_bar_items();
    if status.len() != 1 || status[0].id != "worker.ready" || status[0].priority != 9 {
        return Err(format!(
            "status bar snapshot was not propagated: {status:?}"
        ));
    }
    let logged = host
        .execute_captured("logger.run", Value::Null)
        .map_err(|error| error.to_string())?;
    if logged.logs.len() != 1
        || logged.logs[0].message != "worker log"
        || logged.logs[0].extension != "logger"
    {
        return Err(format!("log capture mismatch: {:?}", logged.logs));
    }

    // Wall-clock timeout must kill the worker and leave the host restartable.
    let mut timeout_host = ExtensionHost::new();
    timeout_host.load_extensions_dir(&extensions, &root, "0.1.0");
    timeout_host.set_configuration(json!({ "demo.greeting": "hi" }));
    timeout_host
        .enable_process_host_with_timeout(
            &executable,
            &["--extension-host-worker".into()],
            &root,
            vec![extensions.clone()],
            "0.1.0",
            Duration::from_millis(250),
        )
        .map_err(|error| error.to_string())?;
    let started = Instant::now();
    let timeout_error = timeout_host
        .execute("loop.run", Value::Null)
        .expect_err("infinite guest loop should hit wall-clock timeout")
        .to_string();
    if !timeout_error.contains("timed out") {
        return Err(format!("unexpected timeout error: {timeout_error}"));
    }
    if started.elapsed() > Duration::from_secs(3) {
        return Err("timeout took too long".into());
    }
    if timeout_host.process_host_pid().is_some() {
        return Err("timed-out worker was not terminated".into());
    }
    if timeout_host
        .execute("config.read", Value::Null)
        .map_err(|error| error.to_string())?
        != json!({ "configured": true })
    {
        return Err("host did not restart after timeout".into());
    }
    if timeout_host.process_host_pid().is_none() {
        return Err("restarted worker PID missing after timeout".into());
    }

    // Hard cancellation of an in-flight guest must also kill and restart.
    let running = host
        .spawn_execute("loop.run", Value::Null)
        .map_err(|error| error.to_string())?;
    std::thread::sleep(Duration::from_millis(40));
    running.request_cancel();
    let cancelled = running.wait()?;
    if !cancelled.cancelled || !cancelled.result.is_err() {
        return Err(format!("hard cancel outcome mismatch: {cancelled:?}"));
    }
    if host.process_host_pid().is_some() {
        return Err("cancelled worker still alive".into());
    }
    if host
        .execute("config.read", Value::Null)
        .map_err(|error| error.to_string())?
        != json!({ "configured": true })
    {
        return Err("host did not restart after hard cancellation".into());
    }
    let restarted_pid = host
        .process_host_pid()
        .ok_or_else(|| "restarted worker PID missing after cancellation".to_string())?;
    if restarted_pid == first_pid {
        return Err("hard cancellation reused the killed worker PID".into());
    }

    let _ = std::fs::remove_dir_all(&root);
    println!(
        "extension host smoke OK: isolated worker pid={first_pid} (ui={}), config update/state/status/log propagation, 250ms wall-clock timeout, hard cancel and restart verified",
        std::process::id()
    );
    Ok(())
}
