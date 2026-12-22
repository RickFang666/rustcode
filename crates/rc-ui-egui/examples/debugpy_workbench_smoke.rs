//! Real debugpy smoke test for the GUI-side Run and Debug controller.
//! Usage: cargo run -p rc-ui-egui --features gui --example debugpy_workbench_smoke -- <python> <debugpy_site_packages>

use std::time::{Duration, Instant};

use rc_ui_egui::debug::DebugManager;
use serde_json::json;

fn variable_value(manager: &DebugManager, name: &str) -> Option<String> {
    manager
        .session()?
        .variables()
        .values()
        .flatten()
        .find(|variable| variable.name == name)
        .map(|variable| variable.value.clone())
}

fn wait_for<F>(
    manager: &mut DebugManager,
    timeout: Duration,
    label: &str,
    mut predicate: F,
) -> Result<(), String>
where
    F: FnMut(&DebugManager) -> bool,
{
    let deadline = Instant::now() + timeout;
    loop {
        manager.poll();
        if predicate(manager) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "timed out waiting for {label}; state={:?}; status={}; frames={:?}; vars={:?}; errors={:?}",
                manager.state(),
                manager.status,
                manager.session().map(|session| session.stack_frames()),
                manager.session().map(|session| session.variables()),
                manager.session().map(|session| session.console()),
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
        "rustcode-gui-debugpy-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|error| error.to_string())?
            .as_nanos()
    );
    let root = std::env::temp_dir().join(unique);
    std::fs::create_dir_all(root.join(".vscode")).map_err(|error| error.to_string())?;
    let source = root.join("main.py");
    std::fs::write(
        &source,
        "def add(a, b):\n    total = a + b\n    return total\n\nresult = add(2, 3)\nprint(result)\n",
    )
    .map_err(|error| error.to_string())?;
    let mut adapter = json!({ "command": python, "args": ["-m", "debugpy.adapter"] });
    if let Some(site_packages) = &site_packages {
        adapter["env"] = json!({ "PYTHONPATH": site_packages });
    }
    let launch = json!({
        "version": "0.2.0",
        "debugAdapters": { "debugpy": adapter },
        "configurations": [
            {
                "name": "Debug Python",
                "type": "debugpy",
                "request": "launch",
                "program": "${file}",
                "cwd": "${workspaceFolder}",
                "console": "internalConsole",
                "justMyCode": true
            },
            {
                "name": "Debug Python 2",
                "type": "debugpy",
                "request": "launch",
                "program": "${file}",
                "cwd": "${workspaceFolder}",
                "console": "internalConsole",
                "justMyCode": true
            }
        ],
        "compounds": [{
            "name": "Python Pair",
            "configurations": ["Debug Python", "Debug Python 2"],
            "stopAll": true
        }]
    });
    std::fs::write(
        root.join(".vscode/launch.json"),
        serde_json::to_string_pretty(&launch).map_err(|error| error.to_string())?,
    )
    .map_err(|error| error.to_string())?;

    let mut manager = DebugManager::new(root.clone());
    manager.reload(Some(&source));
    if manager.load_error.is_some() || manager.configurations.len() != 3 {
        return Err(format!(
            "launch config failed to load: error={:?}, configs={}",
            manager.load_error,
            manager.configurations.len()
        ));
    }
    assert!(manager.toggle_breakpoint(&source, 2));
    assert!(manager.open_breakpoint_editor(&source, 2));
    manager.breakpoint_editor.as_mut().unwrap().condition = "a == 2".into();
    assert!(manager.save_breakpoint_editor());
    assert_eq!(
        manager
            .breakpoint(&source, 2)
            .and_then(|breakpoint| breakpoint.condition.as_deref()),
        Some("a == 2")
    );
    manager.start(Some(&source))?;
    manager.add_watch("a + b");

    wait_for(
        &mut manager,
        Duration::from_secs(20),
        "breakpoint locals and watch",
        |manager| {
            manager.is_stopped()
                && variable_value(manager, "a").as_deref() == Some("2")
                && variable_value(manager, "b").as_deref() == Some("3")
                && manager
                    .watch_result("a + b")
                    .is_some_and(|watch| watch.value.as_deref() == Some("5"))
        },
    )?;
    let stop = manager
        .take_open_location()
        .ok_or_else(|| "DebugManager did not publish breakpoint stop location".to_string())?;
    if stop.line != 2 {
        return Err(format!("expected stop line 2, got {stop:?}"));
    }

    manager.console_input = "a * 10".into();
    if !manager.submit_console_input() {
        return Err("failed to submit debug console expression".into());
    }
    wait_for(
        &mut manager,
        Duration::from_secs(8),
        "debug console result",
        |manager| {
            manager.session().is_some_and(|session| {
                session
                    .console()
                    .iter()
                    .any(|line| line.text.trim() == "20")
            })
        },
    )?;

    if !manager.step_over() {
        return Err("failed to step over".into());
    }
    wait_for(
        &mut manager,
        Duration::from_secs(12),
        "step-over local value",
        |manager| manager.is_stopped() && variable_value(manager, "total").as_deref() == Some("5"),
    )?;

    manager.restart(Some(&source))?;
    wait_for(
        &mut manager,
        Duration::from_secs(20),
        "restarted session hits breakpoint again",
        |manager| {
            manager.is_stopped()
                && variable_value(manager, "a").as_deref() == Some("2")
                && manager
                    .watch_result("a + b")
                    .is_some_and(|watch| watch.value.as_deref() == Some("5"))
        },
    )?;
    let restarted_stop = manager
        .take_open_location()
        .ok_or_else(|| "restarted session did not publish stop location".to_string())?;
    if restarted_stop.line != 2 {
        return Err(format!(
            "expected restarted stop line 2, got {restarted_stop:?}"
        ));
    }

    manager.continue_or_start(Some(&source))?;
    wait_for(
        &mut manager,
        Duration::from_secs(12),
        "debuggee exit",
        |manager| {
            !manager.is_active()
                && manager.session().is_some_and(|session| {
                    session.console().iter().any(|line| line.text.trim() == "5")
                })
        },
    )?;
    manager.poll();
    if let Some(rc_dap::DebugState::Failed(error)) = manager.state() {
        return Err(format!("debug session failed: {error}"));
    }

    // Launch two real debugpy processes through a VS Code compound entry. Both
    // stop independently, the active session can be switched, and stopAll tears
    // down both adapters/debuggees.
    manager.reload(Some(&source));
    let compound_index = manager
        .configurations
        .iter()
        .position(|config| config.is_compound() && config.name == "Python Pair")
        .ok_or_else(|| "compound configuration missing".to_string())?;
    assert!(manager.select_configuration(compound_index));
    manager.start(Some(&source))?;
    wait_for(
        &mut manager,
        Duration::from_secs(20),
        "compound first session hits breakpoint",
        |manager| {
            manager.is_compound()
                && manager.session_count() == 2
                && manager.is_stopped()
                && variable_value(manager, "a").as_deref() == Some("2")
        },
    )?;
    assert_eq!(manager.compound_name(), Some("Python Pair"));
    let first_names = manager.session_names();
    assert_eq!(first_names.len(), 2);
    assert!(manager.select_session(1));
    let selected = manager
        .active_session_name()
        .ok_or_else(|| "selected session has no name".to_string())?
        .to_string();
    assert_eq!(first_names[1], selected);
    wait_for(
        &mut manager,
        Duration::from_secs(20),
        "explicitly selected session stops at breakpoint",
        |manager| {
            manager.active_session_name() == Some(selected.as_str())
                && manager.is_stopped()
                && variable_value(manager, "a").as_deref() == Some("2")
                && variable_value(manager, "b").as_deref() == Some("3")
        },
    )?;
    // An already stopped sibling must not steal focus back while the selected
    // session is still running; once it stops it stays the active session.
    assert_eq!(manager.active_session_name(), Some(selected.as_str()));
    let second_names = manager.session_names();
    assert_eq!(second_names.len(), 2);
    assert_eq!(second_names[0], selected);
    assert_ne!(first_names, second_names);
    manager.stop();
    wait_for(
        &mut manager,
        Duration::from_secs(15),
        "compound stopAll terminates both sessions",
        |manager| !manager.is_active(),
    )?;
    assert_eq!(manager.session_count(), 2);
    manager.poll();
    if let Some(rc_dap::DebugState::Failed(error)) = manager.state() {
        return Err(format!("compound debug session failed: {error}"));
    }

    println!(
        "GUI debug controller smoke ok: verified breakpoint, stop navigation, watch=5, REPL=20, step-over total=5, restart re-hit, debuggee output=5, compound debugpy pair stopped with stopAll"
    );
    drop(manager);
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}
