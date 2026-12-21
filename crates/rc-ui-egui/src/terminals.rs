//! Multi-instance integrated terminal state (PTY + VT emulator per tab).

use std::path::{Path, PathBuf};

use rc_terminal::{Pty, PtySession, TerminalConfig, TerminalEmulator, TerminalSize};

const TERMINAL_ROWS: usize = 14;
const TERMINAL_COLS: usize = 120;

/// One terminal tab: its PTY, VT screen and process state.
#[derive(Debug)]
pub struct TerminalInstance {
    pub id: u64,
    pub label: String,
    session: Option<PtySession>,
    pub emulator: TerminalEmulator,
    pub error: Option<String>,
    pub exited: bool,
    pub exit_code: Option<u32>,
    probe_tail: Vec<u8>,
}

impl TerminalInstance {
    pub fn is_connected(&self) -> bool {
        self.session.is_some() && !self.exited
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        if self.exited {
            return Err("终端进程已退出".into());
        }
        let Some(session) = self.session.as_mut() else {
            return Err(self.error.clone().unwrap_or_else(|| "终端尚未启动".into()));
        };
        session.write(bytes).map_err(|error| error.to_string())
    }

    fn poll(&mut self) -> bool {
        let mut changed = false;
        let Some(session) = self.session.as_mut() else {
            return false;
        };
        let mut bytes = Vec::new();
        session.read_available(&mut bytes);
        if !bytes.is_empty() {
            changed = true;
            // ConPTY asks for cursor position during startup. Keep a small tail
            // because the ESC[6n sequence may be split across reads.
            self.probe_tail.extend_from_slice(&bytes);
            if self
                .probe_tail
                .windows(4)
                .any(|window| window == b"\x1b[6n")
            {
                let _ = session.write(b"\x1b[1;1R");
                self.probe_tail.clear();
            } else if self.probe_tail.len() > 32 {
                let cut = self.probe_tail.len() - 2;
                self.probe_tail.drain(..cut);
            }
            self.emulator.process(&bytes);
        }
        if !self.exited {
            if let Some(code) = session.try_exit() {
                self.exited = true;
                self.exit_code = code;
                changed = true;
            }
        }
        changed
    }
}

/// Ordered collection of integrated terminals and the active tab index.
#[derive(Debug, Default)]
pub struct TerminalManager {
    instances: Vec<TerminalInstance>,
    active: usize,
    next_id: u64,
}

impl TerminalManager {
    pub fn new() -> Self {
        Self {
            instances: Vec::new(),
            active: 0,
            next_id: 1,
        }
    }

    pub fn len(&self) -> usize {
        self.instances.len()
    }

    pub fn is_empty(&self) -> bool {
        self.instances.is_empty()
    }

    pub fn active_index(&self) -> usize {
        self.active
    }

    pub fn instances(&self) -> &[TerminalInstance] {
        &self.instances
    }

    pub fn active(&self) -> Option<&TerminalInstance> {
        self.instances.get(self.active)
    }

    pub fn active_mut(&mut self) -> Option<&mut TerminalInstance> {
        self.instances.get_mut(self.active)
    }

    pub fn activate(&mut self, index: usize) -> bool {
        if index < self.instances.len() {
            self.active = index;
            true
        } else {
            false
        }
    }

    /// Spawn a new terminal tab. A failed spawn still creates a visible tab
    /// carrying the error so it can be inspected and closed.
    pub fn spawn(&mut self, cwd: Option<&Path>) -> (usize, Result<(), String>) {
        let config = TerminalConfig {
            cwd: cwd.map(Path::to_path_buf),
            size: TerminalSize {
                rows: TERMINAL_ROWS as u16,
                cols: TERMINAL_COLS as u16,
            },
            ..Default::default()
        };
        self.spawn_config(
            config,
            None,
            "RustCode 集成终端（ConPTY / portable-pty）\r\n",
        )
    }

    /// Spawn a direct process in a PTY, used for DAP `runInTerminal` requests.
    pub fn spawn_command(
        &mut self,
        label: Option<&str>,
        cwd: Option<&Path>,
        command: &str,
        args: &[String],
        env: &std::collections::BTreeMap<String, String>,
    ) -> (usize, Result<(), String>) {
        if command.trim().is_empty() {
            return (self.active, Err("调试终端缺少可执行命令".into()));
        }
        let config = TerminalConfig {
            shell: Some(PathBuf::from(command)),
            args: args.to_vec(),
            cwd: cwd.map(Path::to_path_buf),
            env: env
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
            size: TerminalSize {
                rows: TERMINAL_ROWS as u16,
                cols: TERMINAL_COLS as u16,
            },
            ..Default::default()
        };
        self.spawn_config(
            config,
            label,
            "RustCode 调试终端（DAP runInTerminal / ConPTY）\r\n",
        )
    }

    fn spawn_config(
        &mut self,
        config: TerminalConfig,
        label_override: Option<&str>,
        banner: &str,
    ) -> (usize, Result<(), String>) {
        let shell = config
            .shell
            .clone()
            .unwrap_or_else(TerminalConfig::default_shell);
        let shell_name = shell
            .file_stem()
            .map(|name| name.to_string_lossy().to_lowercase())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "terminal".into());
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let explicit = label_override
            .map(str::trim)
            .filter(|label| !label.is_empty());
        let label = if let Some(label) = explicit {
            label.to_string()
        } else if id == 1 {
            shell_name
        } else {
            format!("{shell_name} ({id})")
        };
        let mut emulator = TerminalEmulator::new(TERMINAL_ROWS, TERMINAL_COLS);
        let (session, error) = match PtySession::spawn(&config) {
            Ok(session) => {
                emulator.process_text(banner);
                (Some(session), None)
            }
            Err(error) => (None, Some(error.to_string())),
        };
        let result = error.clone().map_or(Ok(()), Err);
        self.instances.push(TerminalInstance {
            id,
            label,
            session,
            emulator,
            error,
            exited: false,
            exit_code: None,
            probe_tail: Vec::new(),
        });
        self.active = self.instances.len() - 1;
        (self.active, result)
    }

    pub fn close(&mut self, index: usize) -> bool {
        if index >= self.instances.len() {
            return false;
        }
        let mut removed = self.instances.remove(index);
        if let Some(mut session) = removed.session.take() {
            let _ = session.terminate();
        }
        if self.instances.is_empty() {
            self.active = 0;
        } else if index < self.active {
            self.active -= 1;
        } else if self.active >= self.instances.len() {
            self.active = self.instances.len() - 1;
        }
        true
    }

    pub fn write_active(&mut self, bytes: &[u8]) -> Result<(), String> {
        let Some(instance) = self.active_mut() else {
            return Err("终端尚未启动".into());
        };
        let result = instance.write(bytes);
        if let Err(error) = &result {
            instance.error = Some(error.clone());
        }
        result
    }

    pub fn clear_active(&mut self) {
        if let Some(instance) = self.active_mut() {
            instance.emulator.clear();
        }
    }

    /// Drain every terminal's PTY so inactive tabs keep receiving output.
    pub fn poll_all(&mut self) -> bool {
        let mut changed = false;
        for instance in &mut self.instances {
            changed |= instance.poll();
        }
        changed
    }

    #[cfg(test)]
    pub fn push_emulator_for_test(&mut self, label: &str, emulator: TerminalEmulator) {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        self.instances.push(TerminalInstance {
            id,
            label: label.into(),
            session: None,
            emulator,
            error: None,
            exited: false,
            exit_code: None,
            probe_tail: Vec::new(),
        });
        self.active = self.instances.len() - 1;
    }
}

/// Resolve a terminal working directory for a workspace root.
pub fn terminal_cwd(workspace_root: &Path) -> PathBuf {
    workspace_root.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiple_terminals_keep_unique_labels_and_active_index() {
        let root = std::env::temp_dir();
        let mut manager = TerminalManager::new();
        let (first, first_result) = manager.spawn(Some(&root));
        assert_eq!(first, 0);
        assert!(first_result.is_ok(), "spawn error: {first_result:?}");
        let (second, second_result) = manager.spawn(Some(&root));
        assert_eq!(second, 1);
        assert!(second_result.is_ok(), "spawn error: {second_result:?}");
        assert_eq!(manager.len(), 2);
        assert_ne!(manager.instances()[0].label, manager.instances()[1].label);
        assert_eq!(manager.active_index(), 1);
        assert!(manager.activate(0));
        assert_eq!(manager.active_index(), 0);
        assert!(manager.close(1));
        assert_eq!(manager.len(), 1);
        assert_eq!(manager.active_index(), 0);
        assert!(manager.close(0));
        assert!(manager.is_empty());
    }

    #[test]
    fn inactive_terminal_is_still_polled() {
        let mut manager = TerminalManager::new();
        manager.push_emulator_for_test("one", TerminalEmulator::new(4, 20));
        manager.push_emulator_for_test("two", TerminalEmulator::new(4, 20));
        assert!(manager.activate(0));
        manager.active_mut().unwrap().emulator.process_text("first");
        assert!(manager.activate(1));
        assert_eq!(
            manager.instances()[0].emulator.screen_lines_text()[0],
            "first"
        );
    }
    #[test]
    fn spawn_command_runs_debug_target_with_label_and_environment() {
        let mut manager = TerminalManager::new();
        let cwd = std::env::temp_dir();
        let mut env = std::collections::BTreeMap::new();
        env.insert("RUSTCODE_DAP_TEST".into(), "42".into());
        #[cfg(windows)]
        let (command, args) = (
            "cmd.exe",
            vec![
                "/C".to_string(),
                "echo debug-run-in-terminal-ok %RUSTCODE_DAP_TEST%".to_string(),
            ],
        );
        #[cfg(not(windows))]
        let (command, args) = (
            "/bin/sh",
            vec![
                "-c".to_string(),
                "echo debug-run-in-terminal-ok $RUSTCODE_DAP_TEST".to_string(),
            ],
        );
        let (_, result) =
            manager.spawn_command(Some("Debug target"), Some(&cwd), command, &args, &env);
        assert!(result.is_ok(), "spawn_command failed: {result:?}");
        assert_eq!(manager.active().unwrap().label, "Debug target");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        let mut output = String::new();
        while std::time::Instant::now() < deadline {
            manager.poll_all();
            output = manager
                .active()
                .unwrap()
                .emulator
                .screen_lines_text()
                .join("\n");
            if output.contains("debug-run-in-terminal-ok 42") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            output.contains("debug-run-in-terminal-ok 42"),
            "terminal output={output:?}"
        );
        manager.close(0);
    }
}
