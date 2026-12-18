//! 文件监视：默认使用**轮询**实现（零平台依赖、跨平台行为一致）。
//!
//! M1 会在 Windows 上替换为 ReadDirectoryChangesW、macOS 上用 FSEvents、
//! Linux 上用 inotify，并以特性开关保留轮询作为兜底。
//!
//! ```no_run
//! use rc_workspace::Watcher;
//! let watcher = Watcher::new(".").unwrap();
//! // loop { watcher.recv() }  // 或把 receiver 交给 UI 事件循环
//! ```

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, SystemTime};

/// 轮询间隔。
pub const POLL_INTERVAL: Duration = Duration::from_millis(250);

/// 文件系统事件（已归一化，屏蔽平台差异）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileEvent {
    Created(PathBuf),
    Changed(PathBuf),
    Removed(PathBuf),
    Renamed { from: PathBuf, to: PathBuf },
}

/// 文件监视器。保持存活期间持续推送事件，`Drop` 时停止线程。
pub struct Watcher {
    stop: Option<Sender<()>>,
    rx: Receiver<FileEvent>,
}

impl std::fmt::Debug for Watcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Watcher").finish_non_exhaustive()
    }
}

/// 监视错误。
#[derive(Debug, thiserror::Error)]
pub enum WatcherError {
    #[error("failed to spawn watcher thread: {0}")]
    Thread(std::io::Error),
}

/// 文件状态快照：修改时间 + 大小。
type Snapshot = HashMap<PathBuf, (SystemTime, u64)>;

impl Watcher {
    /// 递归监视一个目录。
    pub fn new(root: impl AsRef<Path>) -> Result<Self, WatcherError> {
        let (tx, rx) = mpsc::channel();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let root = root.as_ref().to_path_buf();

        std::thread::Builder::new()
            .name("fs-watcher".into())
            .spawn(move || {
                let mut previous = scan(&root);
                loop {
                    match stop_rx.recv_timeout(POLL_INTERVAL) {
                        Ok(_) | Err(RecvTimeoutError::Disconnected) => break,
                        Err(RecvTimeoutError::Timeout) => {}
                    }

                    let current = scan(&root);
                    if diff(&previous, &current, &tx) {
                        break; // 接收端已关闭
                    }
                    previous = current;
                }
            })
            .map_err(WatcherError::Thread)?;

        Ok(Self {
            stop: Some(stop_tx),
            rx,
        })
    }

    /// 阻塞等待下一条事件。
    pub fn recv(&self) -> Option<FileEvent> {
        self.rx.recv().ok()
    }

    /// 带超时地等待事件。
    pub fn recv_timeout(&self, timeout: Duration) -> Option<FileEvent> {
        self.rx.recv_timeout(timeout).ok()
    }

    /// 事件接收端，可移动到 UI 事件循环。
    pub fn receiver(&self) -> &Receiver<FileEvent> {
        &self.rx
    }

    /// 停止监视。
    pub fn stop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 扫描目录，记录文件状态。
fn scan(root: &Path) -> Snapshot {
    let mut map = Snapshot::new();
    let mut stack = vec![root.to_path_buf()];

    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                if entry.file_name() != ".git" {
                    stack.push(path);
                }
            } else if file_type.is_file() {
                if let Ok(meta) = entry.metadata() {
                    let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                    map.insert(path, (mtime, meta.len()));
                }
            }
        }
    }

    map
}

/// 比较两次快照并发送事件。返回 `true` 表示接收端已关闭。
fn diff(previous: &Snapshot, current: &Snapshot, tx: &Sender<FileEvent>) -> bool {
    let mut closed = false;

    for (path, state) in current {
        match previous.get(path) {
            None => closed |= tx.send(FileEvent::Created(path.clone())).is_err(),
            Some(old) if old != state => {
                closed |= tx.send(FileEvent::Changed(path.clone())).is_err()
            }
            _ => {}
        }
    }

    for path in previous.keys() {
        if !current.contains_key(path) {
            closed |= tx.send(FileEvent::Removed(path.clone())).is_err();
        }
    }

    closed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delivers_change_events() {
        let dir = std::env::temp_dir().join(format!("rc-watch-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("watched.txt");
        fs::write(&file, "one").unwrap();

        let watcher = Watcher::new(&dir).unwrap();
        // 确保第一次扫描已完成
        std::thread::sleep(Duration::from_millis(400));
        fs::write(&file, "two and more").unwrap();

        let mut got = false;
        for _ in 0..20 {
            if let Some(evt) = watcher.recv_timeout(Duration::from_millis(200)) {
                match evt {
                    FileEvent::Changed(p) if p == file => {
                        got = true;
                        break;
                    }
                    _ => {}
                }
            }
        }
        let _ = fs::remove_dir_all(&dir);
        assert!(got, "expected a change event for {file:?}");
    }

    #[test]
    fn reports_created_and_removed_files() {
        let dir = std::env::temp_dir().join(format!("rc-watch-cr-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let watcher = Watcher::new(&dir).unwrap();
        std::thread::sleep(Duration::from_millis(400));

        let file = dir.join("new.txt");
        fs::write(&file, "hi").unwrap();

        let mut created = false;
        for _ in 0..15 {
            if let Some(FileEvent::Created(p)) = watcher.recv_timeout(Duration::from_millis(200)) {
                if p == file {
                    created = true;
                    break;
                }
            }
        }

        fs::remove_file(&file).unwrap();
        let mut removed = false;
        for _ in 0..15 {
            if let Some(FileEvent::Removed(p)) = watcher.recv_timeout(Duration::from_millis(200)) {
                if p == file {
                    removed = true;
                    break;
                }
            }
        }

        let _ = fs::remove_dir_all(&dir);
        assert!(created && removed);
    }
}
