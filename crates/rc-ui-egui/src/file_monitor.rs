//! Background monitoring for open editor files.
//!
//! The worker only stats currently open paths, pausing between scans with a
//! command timeout. External changes are reported once until acknowledged.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime};

/// Cheap disk identity for an open file: modification time + byte length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStamp {
    pub modified: Option<SystemTime>,
    pub len: u64,
}

/// Metadata snapshot for a path, or `None` when the file does not exist.
pub fn file_stamp(path: &Path) -> Option<FileStamp> {
    let metadata = std::fs::metadata(path).ok()?;
    Some(FileStamp {
        modified: metadata.modified().ok(),
        len: metadata.len(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalFileChange {
    pub path: PathBuf,
    /// `None` means the path was removed from disk.
    pub stamp: Option<FileStamp>,
}

enum MonitorCommand {
    Watch(PathBuf, Option<FileStamp>),
    Acknowledge(PathBuf, Option<FileStamp>),
    Unwatch(PathBuf),
    Stop,
}

const POLL_INTERVAL: Duration = Duration::from_millis(400);

/// Background watcher for explicitly registered open files.
pub struct FileMonitor {
    commands: Sender<MonitorCommand>,
    events: Receiver<ExternalFileChange>,
    context: Arc<Mutex<Option<eframe::egui::Context>>>,
    worker: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for FileMonitor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileMonitor").finish_non_exhaustive()
    }
}

impl Default for FileMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl FileMonitor {
    pub fn new() -> Self {
        let (command_tx, command_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        let context = Arc::new(Mutex::new(None));
        let worker_context = Arc::clone(&context);
        let worker = std::thread::Builder::new()
            .name("rc-open-file-monitor".into())
            .spawn(move || monitor_loop(command_rx, event_tx, worker_context))
            .ok();
        Self {
            commands: command_tx,
            events: event_rx,
            context,
            worker,
        }
    }

    /// Attach the egui context once so worker events wake an otherwise idle UI.
    pub fn attach_context(&self, ctx: &eframe::egui::Context) {
        if let Ok(mut slot) = self.context.lock() {
            if slot.is_none() {
                *slot = Some(ctx.clone());
            }
        }
    }

    pub fn watch(&self, path: &Path, stamp: Option<FileStamp>) {
        let _ = self
            .commands
            .send(MonitorCommand::Watch(path.to_path_buf(), stamp));
    }

    /// Update the known disk state after reload/save and allow future reports.
    pub fn acknowledge(&self, path: &Path, stamp: Option<FileStamp>) {
        let _ = self
            .commands
            .send(MonitorCommand::Acknowledge(path.to_path_buf(), stamp));
    }

    pub fn unwatch(&self, path: &Path) {
        let _ = self
            .commands
            .send(MonitorCommand::Unwatch(path.to_path_buf()));
    }

    /// Drain all external-change notifications without blocking.
    pub fn poll_changes(&self) -> Vec<ExternalFileChange> {
        let mut changes = Vec::new();
        while let Ok(change) = self.events.try_recv() {
            changes.push(change);
        }
        changes
    }
}

impl Drop for FileMonitor {
    fn drop(&mut self) {
        let _ = self.commands.send(MonitorCommand::Stop);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn monitor_loop(
    commands: Receiver<MonitorCommand>,
    events: Sender<ExternalFileChange>,
    context: Arc<Mutex<Option<eframe::egui::Context>>>,
) {
    let mut watched: HashMap<PathBuf, Option<FileStamp>> = HashMap::new();
    let mut reported: HashSet<PathBuf> = HashSet::new();

    loop {
        match commands.recv_timeout(POLL_INTERVAL) {
            Ok(command) => {
                if !apply_command(command, &mut watched, &mut reported) {
                    break;
                }
                while let Ok(command) = commands.try_recv() {
                    if !apply_command(command, &mut watched, &mut reported) {
                        return;
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                scan_watched(&watched, &mut reported, &events, &context);
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

fn apply_command(
    command: MonitorCommand,
    watched: &mut HashMap<PathBuf, Option<FileStamp>>,
    reported: &mut HashSet<PathBuf>,
) -> bool {
    match command {
        MonitorCommand::Watch(path, stamp) | MonitorCommand::Acknowledge(path, stamp) => {
            watched.insert(path.clone(), stamp);
            reported.remove(&path);
            true
        }
        MonitorCommand::Unwatch(path) => {
            watched.remove(&path);
            reported.remove(&path);
            true
        }
        MonitorCommand::Stop => false,
    }
}

fn scan_watched(
    watched: &HashMap<PathBuf, Option<FileStamp>>,
    reported: &mut HashSet<PathBuf>,
    events: &Sender<ExternalFileChange>,
    context: &Arc<Mutex<Option<eframe::egui::Context>>>,
) {
    for (path, known) in watched {
        if reported.contains(path) {
            continue;
        }
        let current = file_stamp(path);
        if &current == known {
            continue;
        }
        reported.insert(path.clone());
        if events
            .send(ExternalFileChange {
                path: path.clone(),
                stamp: current,
            })
            .is_err()
        {
            return;
        }
        if let Ok(slot) = context.lock() {
            if let Some(ctx) = slot.as_ref() {
                ctx.request_repaint();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_for_change(monitor: &FileMonitor, timeout: Duration) -> ExternalFileChange {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if let Some(change) = monitor.poll_changes().into_iter().next() {
                return change;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for external change"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn stamp_tracks_size_and_monitor_reports_once_until_acknowledged() {
        let root = std::env::temp_dir().join(format!("rc-file-monitor-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("watched.txt");
        std::fs::write(&file, "a").unwrap();
        let initial = file_stamp(&file).expect("initial stamp");
        let monitor = FileMonitor::new();
        monitor.watch(&file, Some(initial));

        std::fs::write(&file, "changed-content").unwrap();
        let first = wait_for_change(&monitor, Duration::from_secs(3));
        assert_eq!(first.path, file);
        assert_ne!(first.stamp, Some(initial));

        // Without acknowledgement the same change is not spammed repeatedly.
        std::thread::sleep(Duration::from_millis(650));
        assert!(monitor.poll_changes().is_empty());

        monitor.acknowledge(&file, first.stamp);
        std::fs::write(&file, "second-change-with-other-size").unwrap();
        let second = wait_for_change(&monitor, Duration::from_secs(3));
        assert_eq!(second.path, file);
        assert_ne!(second.stamp, first.stamp);

        std::fs::remove_file(&file).unwrap();
        monitor.acknowledge(&file, second.stamp);
        let removed = wait_for_change(&monitor, Duration::from_secs(3));
        assert_eq!(removed.stamp, None);
        drop(monitor);
        let _ = std::fs::remove_dir_all(root);
    }
}
