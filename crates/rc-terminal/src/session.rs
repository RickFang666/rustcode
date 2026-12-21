//! 基于 portable-pty 的真实伪终端会话。

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};

use crate::{Pty, PtyEvent, TerminalConfig, TerminalError, TerminalSize};

/// 真实 PTY 会话：Windows 使用 ConPTY，Unix 使用系统 PTY。
pub struct PtySession {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn Child + Send + Sync>,
    output: Receiver<Vec<u8>>,
    pending: VecDeque<u8>,
}

impl std::fmt::Debug for PtySession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PtySession").finish_non_exhaustive()
    }
}

impl PtySession {
    pub fn spawn(config: &TerminalConfig) -> Result<Self, TerminalError> {
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: config.size.rows.max(1),
                cols: config.size.cols.max(1),
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|error| TerminalError::Unsupported(error.to_string()))?;

        let shell = config
            .shell
            .clone()
            .unwrap_or_else(TerminalConfig::default_shell);
        let mut command = CommandBuilder::new(shell);
        for arg in &config.args {
            command.arg(arg);
        }
        if let Some(cwd) = &config.cwd {
            command.cwd(cwd);
        }
        for (key, value) in &config.env {
            command.env(key, value);
        }
        command.env("TERM", "xterm-256color");

        let writer = pair
            .master
            .take_writer()
            .map_err(|error| TerminalError::Unsupported(error.to_string()))?;
        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|error| TerminalError::Unsupported(error.to_string()))?;
        let child = pair
            .slave
            .spawn_command(command)
            .map_err(|error| TerminalError::Unsupported(error.to_string()))?;
        drop(pair.slave);

        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("rc-pty-reader".into())
            .spawn(move || {
                let mut buffer = [0u8; 8192];
                loop {
                    match reader.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(count) => {
                            if tx.send(buffer[..count].to_vec()).is_err() {
                                break;
                            }
                        }
                    }
                }
            })?;

        Ok(Self {
            master: pair.master,
            writer,
            child,
            output: rx,
            pending: VecDeque::new(),
        })
    }

    pub fn read_available(&mut self, buffer: &mut Vec<u8>) {
        while let Ok(chunk) = self.output.try_recv() {
            buffer.extend_from_slice(&chunk);
        }
    }

    /// Non-blocking process exit check for UI polling.
    pub fn try_exit(&mut self) -> Option<Option<u32>> {
        match self.child.try_wait() {
            Ok(Some(status)) => Some(Some(status.exit_code())),
            Ok(None) => None,
            Err(_) => Some(None),
        }
    }

    pub fn wait(&mut self, timeout: Duration) -> Option<Option<u32>> {
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            match self.child.try_wait() {
                Ok(Some(status)) => return Some(Some(status.exit_code())),
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                Err(_) => return Some(None),
            }
        }
        None
    }
}

impl Pty for PtySession {
    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        self.writer.write_all(data)?;
        self.writer.flush()
    }

    fn resize(&mut self, size: TerminalSize) -> io::Result<()> {
        self.master
            .resize(PtySize {
                rows: size.rows.max(1),
                cols: size.cols.max(1),
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|error| io::Error::other(error.to_string()))
    }

    fn try_read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pending.is_empty() {
            match self.output.try_recv() {
                Ok(chunk) => self.pending.extend(chunk),
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => return Ok(0),
            }
        }
        let count = buf.len().min(self.pending.len());
        for slot in buf.iter_mut().take(count) {
            *slot = self.pending.pop_front().unwrap_or(0);
        }
        Ok(count)
    }

    fn terminate(&mut self) -> io::Result<()> {
        self.child
            .kill()
            .map_err(|error| io::Error::other(error.to_string()))
    }
}

impl Drop for PtySession {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn next_event(session: &mut PtySession, timeout: Duration) -> Option<PtyEvent> {
    let deadline = std::time::Instant::now() + timeout;
    let mut bytes = Vec::new();
    while std::time::Instant::now() < deadline {
        session.read_available(&mut bytes);
        if !bytes.is_empty() {
            return Some(PtyEvent::Output(bytes));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spawns_shell_and_reads_output() {
        let mut config = TerminalConfig::default();
        #[cfg(windows)]
        {
            config.shell = Some(std::path::PathBuf::from("cmd.exe"));
            config.args = vec!["/C".into(), "echo hello-from-pty".into()];
        }
        #[cfg(not(windows))]
        {
            config.shell = Some(std::path::PathBuf::from("/bin/sh"));
            config.args = vec!["-c".into(), "echo hello-from-pty".into()];
        }
        let mut session = PtySession::spawn(&config).expect("spawn pty");
        assert!(session
            .resize(TerminalSize {
                rows: 30,
                cols: 100
            })
            .is_ok());
        let deadline = std::time::Instant::now() + Duration::from_secs(8);
        let mut output = String::new();
        let mut answered_cursor_query = false;
        while std::time::Instant::now() < deadline && !output.contains("hello-from-pty") {
            let mut bytes = Vec::new();
            session.read_available(&mut bytes);
            if !bytes.is_empty() {
                output.push_str(&String::from_utf8_lossy(&bytes));
                if !answered_cursor_query && output.contains("\u{1b}[6n") {
                    answered_cursor_query = true;
                    session.write(b"\x1b[1;1R").unwrap();
                }
            } else {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        assert!(
            output.contains("hello-from-pty"),
            "pty output was: {output:?}"
        );
        let _ = session.terminate();
    }
}
