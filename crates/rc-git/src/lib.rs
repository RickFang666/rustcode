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
    (!path.is_empty()).then(|| {
        let raw = PathBuf::from(path);
        std::fs::canonicalize(&raw).unwrap_or(raw)
    })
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

/// 一条 diff 行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffLineKind {
    Context,
    Added,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffHunk {
    pub old_start: u32,
    pub old_lines: u32,
    pub new_start: u32,
    pub new_lines: u32,
    pub lines: Vec<DiffLine>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDiff {
    pub path: PathBuf,
    pub old_path: Option<PathBuf>,
    pub hunks: Vec<DiffHunk>,
    pub binary: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Branch {
    pub name: String,
    pub current: bool,
    pub remote: bool,
}

/// 读取未暂存或已暂存的统一 diff。
pub fn diff(repo_root: &Path, staged: bool) -> Result<Vec<FileDiff>, GitError> {
    let mut args: Vec<&str> = vec![
        "-c",
        "core.quotepath=false",
        "diff",
        "--no-ext-diff",
        "--unified=3",
    ];
    if staged {
        args.push("--cached");
    }
    let output = run_git(repo_root, &args)?;
    Ok(parse_unified_diff(&output, repo_root))
}

fn parse_unified_diff(output: &str, root: &Path) -> Vec<FileDiff> {
    let mut files = Vec::new();
    let mut old_path: Option<PathBuf> = None;
    let mut new_path: Option<PathBuf> = None;
    let mut hunks: Vec<DiffHunk> = Vec::new();
    let mut current_hunk: Option<DiffHunk> = None;
    let mut binary = false;
    let mut saw_file = false;

    let flush = |files: &mut Vec<FileDiff>,
                 old_path: &mut Option<PathBuf>,
                 new_path: &mut Option<PathBuf>,
                 hunks: &mut Vec<DiffHunk>,
                 current_hunk: &mut Option<DiffHunk>,
                 binary: &mut bool,
                 saw_file: bool| {
        if !saw_file {
            return;
        }
        if let Some(hunk) = current_hunk.take() {
            hunks.push(hunk);
        }
        if let Some(path) = new_path.clone().or_else(|| old_path.clone()) {
            let renamed_from = match (&old_path, &new_path) {
                (Some(old), Some(new)) if old != new => Some(old.clone()),
                _ => None,
            };
            files.push(FileDiff {
                path,
                old_path: renamed_from,
                hunks: std::mem::take(hunks),
                binary: *binary,
            });
        }
        *old_path = None;
        *new_path = None;
        *binary = false;
    };

    for line in output.lines() {
        if line.starts_with("diff --git ") {
            flush(
                &mut files,
                &mut old_path,
                &mut new_path,
                &mut hunks,
                &mut current_hunk,
                &mut binary,
                saw_file,
            );
            saw_file = true;
            if let Some((a, b)) = line
                .strip_prefix("diff --git ")
                .and_then(|rest| rest.rsplit_once(' '))
            {
                old_path = parse_patch_path(a, root);
                new_path = parse_patch_path(b, root);
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("--- ") {
            old_path = parse_patch_path(rest, root);
            continue;
        }
        if let Some(rest) = line.strip_prefix("+++ ") {
            new_path = parse_patch_path(rest, root);
            continue;
        }
        if let Some(path) = line.strip_prefix("rename from ") {
            old_path = Some(root.join(path.trim()));
            continue;
        }
        if let Some(path) = line.strip_prefix("rename to ") {
            new_path = Some(root.join(path.trim()));
            continue;
        }
        if line.starts_with("Binary files ") || line == "GIT binary patch" {
            binary = true;
            continue;
        }
        if line.starts_with("@@ ") {
            if let Some(hunk) = current_hunk.take() {
                hunks.push(hunk);
            }
            current_hunk = parse_hunk_header(line);
            continue;
        }
        if let Some(hunk) = current_hunk.as_mut() {
            let (kind, text) = if let Some(rest) = line.strip_prefix('+') {
                (DiffLineKind::Added, rest)
            } else if let Some(rest) = line.strip_prefix('-') {
                (DiffLineKind::Removed, rest)
            } else if let Some(rest) = line.strip_prefix(' ') {
                (DiffLineKind::Context, rest)
            } else {
                continue;
            };
            hunk.lines.push(DiffLine {
                kind,
                text: text.to_string(),
            });
        }
    }
    flush(
        &mut files,
        &mut old_path,
        &mut new_path,
        &mut hunks,
        &mut current_hunk,
        &mut binary,
        saw_file,
    );
    files
}

fn parse_patch_path(raw: &str, root: &Path) -> Option<PathBuf> {
    let raw = raw.split('\t').next().unwrap_or(raw).trim();
    if raw == "/dev/null" {
        return None;
    }
    let raw = raw.trim_matches('"');
    let raw = raw
        .strip_prefix("a/")
        .or_else(|| raw.strip_prefix("b/"))
        .unwrap_or(raw);
    Some(root.join(raw))
}

fn parse_hunk_header(line: &str) -> Option<DiffHunk> {
    let mut parts = line.split_whitespace();
    let _at = parts.next()?;
    let old = parts.next()?.strip_prefix('-')?;
    let new = parts.next()?.strip_prefix('+')?;
    let (old_start, old_lines) = parse_range(old)?;
    let (new_start, new_lines) = parse_range(new)?;
    Some(DiffHunk {
        old_start,
        old_lines,
        new_start,
        new_lines,
        lines: Vec::new(),
    })
}

fn parse_range(value: &str) -> Option<(u32, u32)> {
    match value.split_once(',') {
        Some((start, count)) => Some((start.parse().ok()?, count.parse().ok()?)),
        None => Some((value.parse().ok()?, 1)),
    }
}

fn validate_relative_path(path: &Path) -> Result<(), GitError> {
    use std::path::Component;
    if path.as_os_str().is_empty()
        || path.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(GitError::Command(format!(
            "unsafe repository path: {}",
            path.display()
        )));
    }
    Ok(())
}

fn run_git_os(root: &Path, args: &[&std::ffi::OsStr]) -> Result<String, GitError> {
    let output = Command::new("git").args(args).current_dir(root).output()?;
    if !output.status.success() {
        return Err(GitError::Command(
            String::from_utf8_lossy(&output.stderr).trim().to_string(),
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// 暂存指定文件。
pub fn stage_paths(repo_root: &Path, paths: &[PathBuf]) -> Result<(), GitError> {
    if paths.is_empty() {
        return Ok(());
    }
    for path in paths {
        validate_relative_path(path)?;
    }
    let mut args: Vec<&std::ffi::OsStr> =
        vec![std::ffi::OsStr::new("add"), std::ffi::OsStr::new("--")];
    args.extend(paths.iter().map(|path| path.as_os_str()));
    run_git_os(repo_root, &args).map(|_| ())
}

/// 取消暂存指定文件。
pub fn unstage_paths(repo_root: &Path, paths: &[PathBuf]) -> Result<(), GitError> {
    if paths.is_empty() {
        return Ok(());
    }
    for path in paths {
        validate_relative_path(path)?;
    }
    let mut args: Vec<&std::ffi::OsStr> = vec![
        std::ffi::OsStr::new("reset"),
        std::ffi::OsStr::new("-q"),
        std::ffi::OsStr::new("HEAD"),
        std::ffi::OsStr::new("--"),
    ];
    args.extend(paths.iter().map(|path| path.as_os_str()));
    if run_git_os(repo_root, &args).is_ok() {
        return Ok(());
    }
    let mut fallback: Vec<&std::ffi::OsStr> = vec![
        std::ffi::OsStr::new("rm"),
        std::ffi::OsStr::new("--cached"),
        std::ffi::OsStr::new("-q"),
        std::ffi::OsStr::new("--ignore-unmatch"),
        std::ffi::OsStr::new("--"),
    ];
    fallback.extend(paths.iter().map(|path| path.as_os_str()));
    run_git_os(repo_root, &fallback).map(|_| ())
}

/// 提交已暂存内容。
pub fn commit(repo_root: &Path, message: &str) -> Result<(), GitError> {
    let message = message.trim();
    if message.is_empty() {
        return Err(GitError::Command("commit message must not be empty".into()));
    }
    run_git(repo_root, &["commit", "-m", message]).map(|_| ())
}

/// 列出本地与远程分支。
pub fn branches(repo_root: &Path) -> Result<Vec<Branch>, GitError> {
    let output = run_git(
        repo_root,
        &[
            "for-each-ref",
            "--format=%(HEAD)%00%(refname:short)%00%(refname)",
            "refs/heads",
            "refs/remotes",
        ],
    )?;
    let mut result = Vec::new();
    for line in output.lines() {
        let mut parts = line.split('\0');
        let head = parts.next().unwrap_or("");
        let short = parts.next().unwrap_or("");
        let full = parts.next().unwrap_or("");
        if short.is_empty() || short.ends_with("/HEAD") {
            continue;
        }
        result.push(Branch {
            name: short.to_string(),
            current: head.trim() == "*",
            remote: full.starts_with("refs/remotes/"),
        });
    }
    result.sort_by(|a, b| {
        b.current
            .cmp(&a.current)
            .then_with(|| a.remote.cmp(&b.remote))
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(result)
}

fn validate_branch_name(name: &str) -> Result<(), GitError> {
    let invalid = name.is_empty()
        || name.starts_with('-')
        || name.contains("..")
        || name.contains("@{")
        || name.chars().any(|ch| {
            ch.is_control()
                || ch.is_whitespace()
                || matches!(ch, '~' | '^' | ':' | '?' | '*' | '[' | '\\')
        });
    if invalid {
        return Err(GitError::Command(format!("unsafe branch name: {name}")));
    }
    Ok(())
}

/// 切换分支。
pub fn checkout(repo_root: &Path, branch: &str) -> Result<(), GitError> {
    validate_branch_name(branch)?;
    run_git(repo_root, &["checkout", branch]).map(|_| ())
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
    #[test]
    fn parses_unified_diff_hunks_and_lines() {
        let patch = "diff --git a/src/main.rs b/src/main.rs\nindex 1..2 100644\n--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1,3 +1,4 @@ fn main()\n fn main() {\n-    old();\n+    new();\n+    more();\n }\n";
        let files = parse_unified_diff(patch, Path::new("/repo"));
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, PathBuf::from("/repo/src/main.rs"));
        assert!(!files[0].binary);
        assert_eq!(files[0].hunks.len(), 1);
        let hunk = &files[0].hunks[0];
        assert_eq!(
            (
                hunk.old_start,
                hunk.old_lines,
                hunk.new_start,
                hunk.new_lines
            ),
            (1, 3, 1, 4)
        );
        assert_eq!(
            hunk.lines
                .iter()
                .filter(|line| line.kind == DiffLineKind::Added)
                .count(),
            2
        );
        assert_eq!(
            hunk.lines
                .iter()
                .filter(|line| line.kind == DiffLineKind::Removed)
                .count(),
            1
        );
    }

    #[test]
    fn parses_rename_and_binary_diff() {
        let rename = "diff --git a/old.rs b/new.rs\nsimilarity index 100%\nrename from old.rs\nrename to new.rs\n";
        let files = parse_unified_diff(rename, Path::new("/repo"));
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, PathBuf::from("/repo/new.rs"));
        assert_eq!(files[0].old_path, Some(PathBuf::from("/repo/old.rs")));

        let binary = "diff --git a/a.bin b/a.bin\nBinary files a/a.bin and b/a.bin differ\n";
        let files = parse_unified_diff(binary, Path::new("/repo"));
        assert_eq!(files.len(), 1);
        assert!(files[0].binary);
    }

    #[test]
    fn rejects_unsafe_paths_and_branch_names() {
        assert!(validate_relative_path(Path::new("../outside")).is_err());
        assert!(validate_relative_path(Path::new("src/main.rs")).is_ok());
        assert!(validate_branch_name("feature/ok").is_ok());
        assert!(validate_branch_name("--upload-pack=x").is_err());
        assert!(validate_branch_name("a..b").is_err());
    }
}
