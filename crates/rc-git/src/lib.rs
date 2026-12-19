//! Git 集成：调用本机 git 获取分支与工作区变更，并提供后台刷新状态。

use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};

/// 单个文件的变更类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitChangeKind {
    Modified,
    Added,
    Deleted,
    Renamed,
    Copied,
    Untracked,
    Conflict,
    Other(char),
}

impl GitChangeKind {
    pub fn badge(self) -> char {
        match self {
            Self::Modified => 'M',
            Self::Added => 'A',
            Self::Deleted => 'D',
            Self::Renamed => 'R',
            Self::Copied => 'C',
            Self::Untracked => 'U',
            Self::Conflict => '!',
            Self::Other(ch) => ch,
        }
    }
}

/// 一条工作区变更。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitChange {
    pub path: PathBuf,
    pub original_path: Option<PathBuf>,
    pub staged: bool,
    pub unstaged: bool,
    pub kind: GitChangeKind,
}

/// git status 的结构化结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitStatus {
    pub branch: Option<String>,
    pub changes: Vec<GitChange>,
    pub is_repo: bool,
}

impl GitStatus {
    pub fn staged_count(&self) -> usize {
        self.changes.iter().filter(|change| change.staged).count()
    }

    pub fn unstaged_count(&self) -> usize {
        self.changes.iter().filter(|change| !change.staged).count()
    }
}

/// Git 操作错误。
#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error("not a git repository")]
    NotRepository,
    #[error("failed to run git: {0}")]
    Io(#[from] io::Error),
    #[error("git command failed: {0}")]
    Command(String),
}

fn run_git(root: &Path, args: &[&str]) -> Result<String, GitError> {
    let output = Command::new("git").args(args).current_dir(root).output()?;
    if !output.status.success() {
        return Err(GitError::Command(
            String::from_utf8_lossy(&output.stderr).trim().to_string(),
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// 查找包含指定目录的 Git 仓库根目录。
pub fn discover_repo(start: &Path) -> Option<PathBuf> {
    let output = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(start)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!path.is_empty()).then(|| PathBuf::from(path))
}

/// 读取当前分支与工作区变更。
pub fn status(repo_root: &Path) -> Result<GitStatus, GitError> {
    let porcelain = run_git(
        repo_root,
        &[
            "-c",
            "core.quotepath=false",
            "status",
            "--porcelain=v1",
            "-z",
        ],
    )?;
    let branch = run_git(repo_root, &["rev-parse", "--abbrev-ref", "HEAD"])
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());

    Ok(GitStatus {
        branch,
        changes: parse_porcelain(&porcelain, repo_root),
        is_repo: true,
    })
}

fn parse_porcelain(output: &str, root: &Path) -> Vec<GitChange> {
    let mut changes = Vec::new();
    let mut records = output.split('\0').peekable();
    while let Some(record) = records.next() {
        if record.len() < 3 {
            continue;
        }
        let mut chars = record.chars();
        let x = chars.next().unwrap_or(' ');
        let y = chars.next().unwrap_or(' ');
        let path_text = record[3..].trim_start();
        if path_text.is_empty() {
            continue;
        }
        let path = root.join(path_text);

        let (staged, unstaged, kind) = if x == '?' && y == '?' {
            (false, true, GitChangeKind::Untracked)
        } else if x == '!' && y == '!' {
            continue;
        } else if x == 'U' || y == 'U' || matches!((x, y), ('A', 'A') | ('D', 'D')) {
            (x != ' ', y != ' ', GitChangeKind::Conflict)
        } else {
            let primary = if x != ' ' { x } else { y };
            let kind = match primary {
                'M' => GitChangeKind::Modified,
                'A' => GitChangeKind::Added,
                'D' => GitChangeKind::Deleted,
                'R' => GitChangeKind::Renamed,
                'C' => GitChangeKind::Copied,
                other => GitChangeKind::Other(other),
            };
            (x != ' ', y != ' ', kind)
        };

        let original_path = if matches!(kind, GitChangeKind::Renamed | GitChangeKind::Copied) {
            records.next().map(|original| root.join(original.trim()))
        } else {
            None
        };

        changes.push(GitChange {
            path,
            original_path,
            staged,
            unstaged,
            kind,
        });
    }
    changes
}

/// 后台 Git 状态刷新器。
pub struct GitState {
    pub status: GitStatus,
    pub loading: bool,
    pub error: Option<String>,
    pub workspace: PathBuf,
    generation: u64,
    sender: Sender<(u64, Result<GitStatus, String>)>,
    receiver: Receiver<(u64, Result<GitStatus, String>)>,
}

impl Default for GitState {
    fn default() -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            status: GitStatus::default(),
            loading: false,
            error: None,
            workspace: PathBuf::new(),
            generation: 0,
            sender,
            receiver,
        }
    }
}

impl GitState {
    pub fn set_workspace(&mut self, workspace: PathBuf) {
        self.workspace = workspace;
        self.refresh();
    }

    /// 后台刷新，不阻塞 UI。
    pub fn refresh(&mut self) {
        self.generation += 1;
        let generation = self.generation;
        let workspace = self.workspace.clone();
        let sender = self.sender.clone();
        self.loading = true;
        self.error = None;
        std::thread::spawn(move || {
            let result = match discover_repo(&workspace) {
                Some(repo) => status(&repo).map_err(|error| error.to_string()),
                None => Ok(GitStatus::default()),
            };
            let _ = sender.send((generation, result));
        });
    }

    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Ok((generation, result)) = self.receiver.try_recv() {
            if generation != self.generation {
                continue;
            }
            self.loading = false;
            changed = true;
            match result {
                Ok(status) => {
                    self.status = status;
                    self.error = None;
                }
                Err(error) => self.error = Some(error),
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_modified_untracked_and_renamed() {
        let output = " M src/main.rs\0?? new file.txt\0R  src/new.rs\0src/old.rs\0M  staged.rs\0";
        let changes = parse_porcelain(output, Path::new("/repo"));
        assert_eq!(changes.len(), 4);
        assert_eq!(changes[0].path, PathBuf::from("/repo/src/main.rs"));
        assert!(!changes[0].staged && changes[0].unstaged);
        assert_eq!(changes[0].kind, GitChangeKind::Modified);
        assert_eq!(changes[1].path, PathBuf::from("/repo/new file.txt"));
        assert_eq!(changes[1].kind, GitChangeKind::Untracked);
        assert_eq!(changes[2].kind, GitChangeKind::Renamed);
        assert_eq!(
            changes[2].original_path,
            Some(PathBuf::from("/repo/src/old.rs"))
        );
        assert!(changes[3].staged && !changes[3].unstaged);
    }

    #[test]
    fn detects_conflicts_and_ignored_entries() {
        let changes = parse_porcelain("UU conflict.rs\0!! ignored.rs\0", Path::new("/repo"));
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].kind, GitChangeKind::Conflict);
    }

    #[test]
    fn reads_status_from_this_repository() {
        let root = std::env::current_dir().unwrap();
        if let Some(repo) = discover_repo(&root) {
            let status = status(&repo).unwrap();
            assert!(status.is_repo);
            assert!(status.branch.is_some());
        }
    }
}
