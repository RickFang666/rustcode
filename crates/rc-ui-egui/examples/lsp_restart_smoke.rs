//! Real rust-analyzer crash/restart smoke test.
//!
//! Run from the RustCode workspace:
//! `cargo run -p rc-ui-egui --features gui --example lsp_restart_smoke`

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use rc_ui_egui::lsp_client::{LspAction, LspManager};

fn workspace_root() -> PathBuf {
    let cwd = std::env::current_dir().expect("current dir");
    for dir in cwd.ancestors() {
        if dir.join("crates/rc-core/src/multi.rs").is_file() {
            return dir.to_path_buf();
        }
    }
    panic!("run this example from the RustCode workspace");
}

fn wait_for_hover(
    lsp: &mut LspManager,
    path: &std::path::Path,
    line: u32,
    column: u32,
    timeout: Duration,
) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        assert!(
            lsp.request_hover(path, line, column),
            "hover request should be sent; status={}",
            lsp.status
        );
        let step = Instant::now() + Duration::from_secs(2);
        while Instant::now() < step {
            let _ = lsp.poll();
            if lsp.hover.is_some() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn kill_process(pid: u32) {
    #[cfg(windows)]
    let status = Command::new("taskkill.exe")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("run taskkill");
    #[cfg(not(windows))]
    let status = Command::new("kill")
        .args(["-9", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("run kill");
    assert!(
        status.success(),
        "failed to terminate language server pid {pid}"
    );
}

fn main() {
    let root = workspace_root();
    let main_rs = std::fs::canonicalize(root.join("crates/rc-core/src/multi.rs"))
        .expect("canonical multi.rs");
    let source = std::fs::read_to_string(&main_rs).expect("read multi.rs");
    let (line, column) = source
        .lines()
        .enumerate()
        .find_map(|(line, text)| {
            text.find("pub fn replace_selections")
                .map(|column| (line as u32, (column + 8) as u32))
        })
        .expect("replace_selections not found");

    let mut lsp = LspManager::start(&root, &main_rs);
    let deadline = Instant::now() + Duration::from_secs(45);
    while !lsp.ready && Instant::now() < deadline {
        let _ = lsp.poll();
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        lsp.ready,
        "initial rust-analyzer did not become ready: {}",
        lsp.status
    );
    lsp.did_open(&main_rs, "rust", &source);
    assert!(
        wait_for_hover(&mut lsp, &main_rs, line, column, Duration::from_secs(45)),
        "initial hover failed: {}",
        lsp.status
    );

    let first_pid = lsp.service_pid().expect("rust-analyzer pid");
    let restarts_before = lsp.restart_count();
    kill_process(first_pid);

    let restart_deadline = Instant::now() + Duration::from_secs(45);
    let mut reopened = false;
    while Instant::now() < restart_deadline {
        let (actions, _) = lsp.poll();
        for action in actions {
            if matches!(action, LspAction::SyncActive) {
                lsp.did_open(&main_rs, "rust", &source);
                reopened = true;
            }
        }
        if lsp.restart_count() > restarts_before && lsp.ready && reopened {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        lsp.restart_count() > restarts_before,
        "language server was not restarted; status={}",
        lsp.status
    );
    assert!(
        lsp.ready,
        "restarted language server never became ready: {}",
        lsp.status
    );
    assert!(
        reopened,
        "restarted server did not request document resynchronization"
    );
    let second_pid = lsp.service_pid().expect("restarted rust-analyzer pid");
    assert_ne!(first_pid, second_pid, "restart reused the old pid");
    assert!(
        wait_for_hover(&mut lsp, &main_rs, line, column, Duration::from_secs(45)),
        "hover after restart failed: {}",
        lsp.status
    );

    println!(
        "LSP restart smoke OK: pid {} killed, restarted as pid {} (restart #{})",
        first_pid,
        second_pid,
        lsp.restart_count()
    );
}
