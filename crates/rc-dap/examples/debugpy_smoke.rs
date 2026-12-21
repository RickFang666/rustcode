//! Real DAP smoke test using debugpy.
//! Usage: cargo run -p rc-dap --example debugpy_smoke -- <python> <debugpy_site_packages>

use std::time::{Duration, Instant};

use rc_dap::{
    parse_launch_configurations, Breakpoint, BreakpointMap, DebugSession, DebugState,
    LaunchConfiguration,
};
use serde_json::json;

fn wait_for<F>(
    session: &mut DebugSession,
    timeout: Duration,
    label: &str,
    mut predicate: F,
) -> Result<(), String>
where
    F: FnMut(&DebugSession) -> bool,
{
    let deadline = Instant::now() + timeout;
    loop {
        session.poll();
        if predicate(session) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "timed out waiting for {label}; state={:?}; frames={:?}; scopes={:?}; vars={:?}; watches={:?}; console={:?}; error={:?}",
                session.state(),
                session.stack_frames(),
                session.scopes(),
                session.variables(),
                session.watches(),
                session.console(),
                session.last_error(),
            ));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn variable_value(session: &DebugSession, name: &str) -> Option<String> {
    session
        .variables()
        .values()
        .flatten()
        .find(|variable| variable.name == name)
        .map(|variable| variable.value.clone())
}

fn main() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let python = args
        .next()
        .or_else(|| std::env::var("RUSTCODE_PYTHON").ok())
        .unwrap_or_else(|| "python".into());
    let site_packages = args
        .next()
        .or_else(|| std::env::var("DEBUGPY_PYTHONPATH").ok());

    let unique = format!(
        "rustcode-debugpy-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|error| error.to_string())?
            .as_nanos()
    );
    let root = std::env::temp_dir().join(unique);
    std::fs::create_dir_all(&root).map_err(|error| error.to_string())?;
    let source = root.join("main.py");
    std::fs::write(
        &source,
        "def add(a, b):\n    total = a + b\n    return total\n\nresult = add(2, 3)\nprint(result)\n",
    )
    .map_err(|error| error.to_string())?;

    let mut adapter = json!({
        "command": python,
        "args": ["-m", "debugpy.adapter"],
    });
    if let Some(site_packages) = &site_packages {
        adapter["env"] = json!({ "PYTHONPATH": site_packages });
    }
    let launch = json!({
        "version": "0.2.0",
        "debugAdapters": { "debugpy": adapter },
        "configurations": [{
            "name": "Debug Python",
            "type": "debugpy",
            "request": "launch",
            "program": "${file}",
            "cwd": "${workspaceFolder}",
            "console": "internalConsole",
            "justMyCode": true
        }]
    });
    let configurations: Vec<LaunchConfiguration> = parse_launch_configurations(
        &launch.to_string(),
        &root.join("launch.json"),
        &root,
        Some(&source),
    )
    .map_err(|error| error.to_string())?;
    let config = configurations
        .into_iter()
        .next()
        .ok_or_else(|| "launch config missing".to_string())?;

    let mut breakpoints = BreakpointMap::new();
    breakpoints.insert(source.clone(), vec![Breakpoint::new(2)]);
    let mut session = DebugSession::spawn(config, breakpoints, Duration::from_secs(15))?;
    session.add_watch("a + b");

    wait_for(
        &mut session,
        Duration::from_secs(20),
        "breakpoint stop with locals and watch",
        |session| {
            matches!(session.state(), DebugState::Stopped { .. })
                && variable_value(session, "a").as_deref() == Some("2")
                && variable_value(session, "b").as_deref() == Some("3")
                && session
                    .watches()
                    .first()
                    .is_some_and(|watch| watch.value.as_deref() == Some("5"))
        },
    )?;

    let frame = session
        .stack_frames()
        .first()
        .ok_or_else(|| "debugpy returned no stack frames".to_string())?;
    if !frame
        .source_path
        .as_deref()
        .is_some_and(|path| path.file_name() == source.file_name())
    {
        return Err(format!("unexpected stop source: {frame:?}"));
    }
    if !session.breakpoints()[&source]
        .iter()
        .any(|breakpoint| breakpoint.verified == Some(true))
    {
        return Err(format!(
            "breakpoint was not verified: {:?}",
            session.breakpoints()
        ));
    }

    if !session.evaluate_repl("a * 10") {
        return Err("failed to send REPL evaluate".into());
    }
    wait_for(
        &mut session,
        Duration::from_secs(8),
        "REPL result 20",
        |session| {
            session
                .console()
                .iter()
                .any(|line| line.text.trim_end() == "20")
        },
    )?;

    if !session.step_over() {
        return Err("failed to request stepOver".into());
    }
    wait_for(
        &mut session,
        Duration::from_secs(12),
        "step over updates local total",
        |session| {
            matches!(session.state(), DebugState::Stopped { .. })
                && variable_value(session, "total").as_deref() == Some("5")
        },
    )?;

    if !session.continue_debug() {
        return Err("failed to request continue".into());
    }
    wait_for(
        &mut session,
        Duration::from_secs(12),
        "program exits or reports output",
        |session| {
            !session.is_active()
                && session
                    .console()
                    .iter()
                    .any(|line| line.text.trim_end() == "5")
        },
    )?;
    session.poll();
    if let DebugState::Failed(error) = session.state() {
        return Err(format!("debugpy session failed: {error}"));
    }

    let output: String = session
        .console()
        .iter()
        .map(|line| line.text.as_str())
        .collect();
    println!(
        "debugpy smoke ok: Python breakpoint verified, a=2 b=3, watch=5, REPL=20, step-over total=5, exit code={:?}",
        match session.state() {
            DebugState::Terminated { exit_code } => *exit_code,
            _ => None,
        }
    );
    println!("debug console tail:\n{}", output.trim_end());
    drop(session);
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}
