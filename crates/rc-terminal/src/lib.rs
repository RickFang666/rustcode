//! 集成终端的 PTY 抽象层。
//!
//! M0 只定义接口与数据结构；M2 接入具体实现：
//! - Windows：ConPTY（`CreatePseudoConsole`）
//! - macOS / Linux：`portable-pty` 或 openpty
//!
//! 终端渲染复用 `rc-ui` 的文本布局与 GPU 管线，本 crate 不依赖 UI。

use std::io;
use std::path::PathBuf;

pub mod session;
pub mod vt;
pub use session::PtySession;
pub use vt::{Cell, CellStyle, TerminalColor, TerminalEmulator};

/// 终端窗口尺寸。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalSize {
    pub rows: u16,
    pub cols: u16,
}

impl Default for TerminalSize {
    fn default() -> Self {
        Self { rows: 24, cols: 80 }
    }
}

/// 终端事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PtyEvent {
    /// 终端输出字节流（通常是 UTF-8，也可能含 ANSI 转义序列）。
    Output(Vec<u8>),
    /// 进程退出。
    Exit(Option<i32>),
}

/// 终端启动配置。
#[derive(Debug, Clone)]
pub struct TerminalConfig {
    /// 可执行文件；`None` 表示使用系统默认 shell。
    pub shell: Option<PathBuf>,
    /// 工作目录。
    pub cwd: Option<PathBuf>,
    /// 传给 shell 的参数。
    pub args: Vec<String>,
    /// 额外环境变量。
    pub env: Vec<(String, String)>,
    /// 初始尺寸。
    pub size: TerminalSize,
    /// 回滚缓冲区行数上限。
    pub scrollback_lines: usize,
}

impl Default for TerminalConfig {
    fn default() -> Self {
        Self {
            shell: None,
            cwd: None,
            args: Vec::new(),
            env: Vec::new(),
            size: TerminalSize::default(),
            scrollback_lines: 10_000,
        }
    }
}

impl TerminalConfig {
    /// 系统默认 shell（Windows: PowerShell；Unix: `$SHELL` 或 `/bin/sh`）。
    pub fn default_shell() -> PathBuf {
        #[cfg(windows)]
        {
            if let Ok(pwsh) = which("pwsh.exe") {
                return pwsh;
            }
            PathBuf::from("powershell.exe")
        }
        #[cfg(not(windows))]
        {
            std::env::var_os("SHELL")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/bin/sh"))
        }
    }
}

#[cfg(windows)]
fn which(name: &str) -> io::Result<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err(io::ErrorKind::NotFound.into())
}

/// 伪终端接口。
pub trait Pty: Send {
    /// 向终端写入输入。
    fn write(&mut self, data: &[u8]) -> io::Result<()>;

    /// 调整终端尺寸。
    fn resize(&mut self, size: TerminalSize) -> io::Result<()>;

    /// 非阻塞读取输出；无数据时返回 `Ok(0)`。
    fn try_read(&mut self, buf: &mut [u8]) -> io::Result<usize>;

    /// 结束会话。
    fn terminate(&mut self) -> io::Result<()>;
}

/// 终端错误。
#[derive(Debug, thiserror::Error)]
pub enum TerminalError {
    #[error("io error: {0}")]
    Io(#[from] io::Error),
    #[error("pty backend unavailable on this platform: {0}")]
    Unsupported(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_sane() {
        let cfg = TerminalConfig::default();
        assert_eq!(cfg.size, TerminalSize { rows: 24, cols: 80 });
        assert!(cfg.scrollback_lines >= 1000);
        assert!(!cfg.env.iter().any(|(k, _)| k.is_empty()));
    }

    #[test]
    fn default_shell_exists_or_is_named() {
        let shell = TerminalConfig::default_shell();
        assert!(!shell.as_os_str().is_empty());
    }
}
