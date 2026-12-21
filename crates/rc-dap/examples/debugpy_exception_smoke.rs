//! Real DAP smoke for debugpy exception filters and `exceptionInfo`.
//! Usage: cargo run -p rc-dap --example debugpy_exception_smoke -- <python> <debugpy_site_packages>

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use rc_dap::{
    parse_launch_configurations, BreakpointMap, DebugSession, DebugState, LaunchConfiguration,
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
                "timed out waiting for {label}; state={:?}; exception={:?}; console={:?}; error={:?}",
                session.state(),
                session.exception_info(),
                session.console(),
                session.last_error()
            ));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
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
        "rustcode-debugpy-exception-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|error| error.to_string())?
            .as_nanos()
    );
    let root = std::env::temp_dir().join(unique);
    std::fs::create_dir_all(&root).map_err(|error| error.to_string())?;
    let source = root.join("crash.py");
    std::fs::write(
        &source,
        "def crash():\n    return 1 / 0\n\nprint('before crash')\ncrash()\n",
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
            "name": "Debug uncaught Python exception",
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

    let mut session = DebugSession::spawn(config, BreakpointMap::new(), Duration::from_secs(15))?;
    let mut available_filters = Vec::new();
    wait_for(
        &mut session,
        Duration::from_secs(15),
        "debugpy exception filter capabilities",
        |session| {
            available_filters = session
                .exception_breakpoint_filters()
                .iter()
                .map(|filter| filter.filter.clone())
                .collect();
            !available_filters.is_empty()
        },
    )?;
    let filter = if available_filters.iter().any(|value| value == "uncaught") {
        "uncaught"
    } else {
        return Err(format!(
            "debugpy did not advertise an `uncaught` filter: {available_filters:?}"
        ));
    };
    session.set_exception_filters(BTreeSet::from([filter.to_string()]));

    wait_for(
        &mut session,
        Duration::from_secs(20),
        "uncaught exception stop with exceptionInfo",
        |session| {
            matches!(
                session.state(),
                DebugState::Stopped { reason, .. } if reason == "exception"
            ) && session.exception_info().is_some()
        },
    )?;
    let exception = session
        .exception_info()
        .cloned()
        .ok_or_else(|| "missing exceptionInfo".to_string())?;
    let summary = exception.summary();
    if !exception.exception_id.contains("ZeroDivisionError")
        && !summary.contains("ZeroDivisionError")
        && !summary.contains("division by zero")
    {
        return Err(format!("unexpected exception info: {exception:?}"));
    }

    if !session.continue_debug() {
        return Err("failed to continue after exception stop".into());
    }
    wait_for(
        &mut session,
        Duration::from_secs(15),
        "process termination after exception",
        |session| !session.is_active(),
    )?;
    session.poll();
    if let DebugState::Failed(error) = session.state() {
        return Err(format!("debugpy session failed: {error}"));
    }

    println!(
        "debugpy exception smoke ok: filters={available_filters:?}, selected={filter}, exception={}, breakMode={:?}",
        summary,
        exception.break_mode
    );
    drop(session);
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}
