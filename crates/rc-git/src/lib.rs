//! Git 集成：调用本机 git 获取分支与工作区变更，并提供后台刷新状态。

pub mod inline;

pub use inline::{inline_diff, InlineDiff};

use std::collections::{HashMap, HashSet};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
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

/// Relationship between the current branch and its upstream.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitSyncStatus {
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
}

/// Background remote operation requested from the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitRemoteAction {
    Fetch,
    Pull,
    Push,
    Sync,
}

impl GitRemoteAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Fetch => "获取远程更新",
            Self::Pull => "拉取",
            Self::Push => "推送",
            Self::Sync => "同步",
        }
    }
}

/// One entry from `git stash list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitStashEntry {
    pub index: u32,
    pub selector: String,
    pub message: String,
    pub branch: Option<String>,
}

/// Background stash operation requested from the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitStashAction {
    Push {
        message: String,
        include_untracked: bool,
    },
    Apply {
        selector: String,
    },
    Pop {
        selector: String,
    },
    Drop {
        selector: String,
    },
}

impl GitStashAction {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Push { .. } => "储藏更改",
            Self::Apply { .. } => "应用储藏",
            Self::Pop { .. } => "弹出储藏",
            Self::Drop { .. } => "删除储藏",
        }
    }
}

/// git status 的结构化结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitStatus {
    pub branch: Option<String>,
    pub changes: Vec<GitChange>,
    pub sync: GitSyncStatus,
    pub stash_count: usize,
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

fn git_command() -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut command = Command::new("git");
        command.creation_flags(CREATE_NO_WINDOW);
        command
    }
    #[cfg(not(windows))]
    {
        Command::new("git")
    }
}

fn run_git(root: &Path, args: &[&str]) -> Result<String, GitError> {
    let output = git_command().args(args).current_dir(root).output()?;
    if !output.status.success() {
        return Err(GitError::Command(
            String::from_utf8_lossy(&output.stderr).trim().to_string(),
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// 查找包含指定目录的 Git 仓库根目录。
pub fn discover_repo(start: &Path) -> Option<PathBuf> {
    let output = git_command()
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
        sync: sync_status(repo_root).unwrap_or_default(),
        stash_count: list_stashes(repo_root)
            .map(|items| items.len())
            .unwrap_or(0),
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
    pub action_loading: bool,
    pub error: Option<String>,
    pub workspace: PathBuf,
    /// Top-level repository resolved by the latest background probe.
    pub repo_root: Option<PathBuf>,
    generation: u64,
    sender: Sender<(u64, Option<PathBuf>, Result<GitStatus, String>)>,
    receiver: Receiver<(u64, Option<PathBuf>, Result<GitStatus, String>)>,
    action_sender: Sender<Result<String, String>>,
    action_receiver: Receiver<Result<String, String>>,
}

impl Default for GitState {
    fn default() -> Self {
        let (sender, receiver) = mpsc::channel();
        let (action_sender, action_receiver) = mpsc::channel();
        Self {
            status: GitStatus::default(),
            loading: false,
            action_loading: false,
            error: None,
            workspace: PathBuf::new(),
            repo_root: None,
            generation: 0,
            sender,
            receiver,
            action_sender,
            action_receiver,
        }
    }
}

impl GitState {
    pub fn set_workspace(&mut self, workspace: PathBuf) {
        self.workspace = workspace;
        self.status = GitStatus::default();
        self.repo_root = None;
        self.refresh();
    }

    /// 后台刷新，不阻塞 UI。
    pub fn refresh(&mut self) {
        self.generation += 1;
        let generation = self.generation;
        self.error = None;
        // A workspace folder may be a subdirectory of a repository; probe
        // ancestor directories before deciding there is no repository. The
        // worker thread below resolves the actual top-level repository.
        let in_repository = self
            .workspace
            .ancestors()
            .any(|ancestor| ancestor.join(".git").exists());
        if !in_repository {
            self.loading = false;
            self.status = GitStatus::default();
            self.repo_root = None;
            return;
        }
        let workspace = self.workspace.clone();
        let sender = self.sender.clone();
        self.loading = true;
        std::thread::spawn(move || {
            let (repo_root, result) = match discover_repo(&workspace) {
                Some(repo) => (
                    Some(repo.clone()),
                    status(&repo).map_err(|error| error.to_string()),
                ),
                None => (None, Ok(GitStatus::default())),
            };
            let _ = sender.send((generation, repo_root, result));
        });
    }

    /// Run a remote operation (fetch/pull/push/sync) in the background.
    pub fn run_action(&mut self, action: GitRemoteAction) -> bool {
        if self.action_loading {
            return false;
        }
        self.action_loading = true;
        let workspace = self.workspace.clone();
        let sender = self.action_sender.clone();
        std::thread::spawn(move || {
            let result = match discover_repo(&workspace) {
                Some(repo) => run_remote_action(&repo, action)
                    .map(|()| format!("{}完成", action.label()))
                    .map_err(|error| error.to_string()),
                None => Err("not a git repository".into()),
            };
            let _ = sender.send(result);
        });
        true
    }

    /// Run a stash operation (push/apply/pop/drop) in the background.
    pub fn run_stash_action(&mut self, action: GitStashAction) -> bool {
        if self.action_loading {
            return false;
        }
        self.action_loading = true;
        let workspace = self.workspace.clone();
        let sender = self.action_sender.clone();
        std::thread::spawn(move || {
            let result = match discover_repo(&workspace) {
                Some(repo) => run_stash_action(&repo, &action),
                None => Err("not a git repository".into()),
            };
            let _ = sender.send(result);
        });
        true
    }

    /// Non-blocking poll for the most recent remote operation result.
    pub fn poll_action(&mut self) -> Option<Result<String, String>> {
        let mut latest = None;
        while let Ok(result) = self.action_receiver.try_recv() {
            self.action_loading = false;
            latest = Some(result);
        }
        latest
    }

    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Ok((generation, repo_root, result)) = self.receiver.try_recv() {
            if generation != self.generation {
                continue;
            }
            self.loading = false;
            self.repo_root = repo_root;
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

/// One workspace repository and its most recently sampled status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitRepositoryState {
    pub root: PathBuf,
    pub status: GitStatus,
    pub error: Option<String>,
}

/// Discover the distinct repository roots represented by workspace folders.
///
/// Folder order is preserved, nested folders sharing an ancestor repository are
/// collapsed, and non-repository folders are ignored.
pub fn discover_repositories(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut repositories = Vec::new();
    let mut seen = HashSet::new();
    for root in roots {
        let Some(repository) = discover_repo(root) else {
            continue;
        };
        if seen.insert(repository.clone()) {
            repositories.push(repository);
        }
    }
    repositories
}

fn repository_status_snapshot(root: PathBuf) -> GitRepositoryState {
    match status(&root) {
        Ok(status) => GitRepositoryState {
            root,
            status,
            error: None,
        },
        Err(error) => GitRepositoryState {
            root,
            status: GitStatus::default(),
            error: Some(error.to_string()),
        },
    }
}

/// Background status aggregator for every repository in a multi-root workspace.
pub struct GitWorkspaceState {
    pub roots: Vec<PathBuf>,
    pub repositories: Vec<GitRepositoryState>,
    pub loading: bool,
    pub error: Option<String>,
    generation: u64,
    sender: Sender<(u64, Vec<GitRepositoryState>)>,
    receiver: Receiver<(u64, Vec<GitRepositoryState>)>,
}

impl Default for GitWorkspaceState {
    fn default() -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            roots: Vec::new(),
            repositories: Vec::new(),
            loading: false,
            error: None,
            generation: 0,
            sender,
            receiver,
        }
    }
}

impl GitWorkspaceState {
    /// Replace the workspace folder set and begin a background refresh.
    pub fn set_roots(&mut self, roots: Vec<PathBuf>) {
        self.roots = roots;
        self.repositories.clear();
        self.error = None;
        self.refresh();
    }

    /// Refresh repository discovery and status without blocking the UI thread.
    pub fn refresh(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.error = None;
        let candidates: Vec<PathBuf> = self
            .roots
            .iter()
            .filter(|root| {
                root.ancestors()
                    .any(|ancestor| ancestor.join(".git").exists())
            })
            .cloned()
            .collect();
        if candidates.is_empty() {
            self.loading = false;
            self.repositories.clear();
            return;
        }
        let sender = self.sender.clone();
        self.loading = true;
        let spawned = std::thread::Builder::new()
            .name("rc-git-workspace".into())
            .spawn(move || {
                let repositories = discover_repositories(&candidates);
                let results = std::thread::scope(|scope| {
                    let handles: Vec<_> = repositories
                        .into_iter()
                        .map(|root| {
                            let fallback_root = root.clone();
                            let handle = scope.spawn(move || repository_status_snapshot(root));
                            (fallback_root, handle)
                        })
                        .collect();
                    handles
                        .into_iter()
                        .map(|(root, handle)| {
                            handle.join().unwrap_or_else(|_| GitRepositoryState {
                                root,
                                status: GitStatus::default(),
                                error: Some("Git repository status worker panicked".into()),
                            })
                        })
                        .collect::<Vec<_>>()
                });
                let _ = sender.send((generation, results));
            });
        if let Err(error) = spawned {
            self.loading = false;
            self.error = Some(format!("failed to start workspace Git worker: {error}"));
        }
    }

    /// Poll for the latest completed generation.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Ok((generation, repositories)) = self.receiver.try_recv() {
            if generation != self.generation {
                continue;
            }
            self.loading = false;
            self.repositories = repositories;
            self.error = None;
            changed = true;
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

/// One line's Git blame attribution.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BlameLine {
    /// One-based line number in the current working file.
    pub line: u32,
    /// One-based line number in the blamed revision.
    pub original_line: u32,
    /// Full commit object id, or all zeroes for an uncommitted line.
    pub commit: String,
    pub author: String,
    pub author_email: String,
    /// Unix timestamp in seconds.
    pub author_time: i64,
    pub author_tz: String,
    pub summary: String,
}

impl BlameLine {
    pub fn is_uncommitted(&self) -> bool {
        !self.commit.is_empty() && self.commit.bytes().all(|byte| byte == b'0')
    }
}

/// Details displayed by the workbench commit viewer opened from Blame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitCommitDetails {
    pub hash: String,
    pub short_hash: String,
    pub author: String,
    pub author_email: String,
    pub author_date: String,
    pub parents: Vec<String>,
    pub subject: String,
    pub body: String,
    pub diff: String,
    pub diff_truncated: bool,
}

/// Maximum commit patch text returned to the UI. Larger commits are truncated
/// on a UTF-8 boundary so one click cannot allocate an unbounded modal buffer.
pub const COMMIT_DIFF_MAX_BYTES: usize = 512 * 1024;

/// Gutter decoration kind for the working-tree quick diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickDiffKind {
    Added,
    Modified,
    Deleted,
}

/// One gutter decoration inside the current working file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickDiffLine {
    /// One-based line number in the current working file.
    pub line: u32,
    pub kind: QuickDiffKind,
}

/// Working-tree decorations relative to the Git index.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuickDiff {
    pub lines: Vec<QuickDiffLine>,
    /// Zero-context hunks from the same `git diff --unified=0` invocation.
    pub hunks: Vec<DiffHunk>,
    /// True for regular tracked modifications whose hunks can be staged/reverted individually.
    pub hunk_actions_supported: bool,
}

/// Per-hunk operation from the inline diff peek.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickDiffHunkAction {
    /// Apply this hunk to the index (`git apply --cached`).
    Stage,
    /// Reverse-apply this hunk in the working tree (`git apply --reverse`).
    Revert,
}

impl QuickDiff {
    pub fn additions(&self) -> usize {
        self.lines
            .iter()
            .filter(|line| line.kind == QuickDiffKind::Added)
            .count()
    }

    pub fn modifications(&self) -> usize {
        self.lines
            .iter()
            .filter(|line| line.kind == QuickDiffKind::Modified)
            .count()
    }

    pub fn deletions(&self) -> usize {
        self.lines
            .iter()
            .filter(|line| line.kind == QuickDiffKind::Deleted)
            .count()
    }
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

/// 读取单个文件相对索引/HEAD 的统一 diff，大仓库中避免扫描整个工作区。
pub fn diff_path(
    repo_root: &Path,
    relative_path: &Path,
    staged: bool,
) -> Result<Option<FileDiff>, GitError> {
    validate_relative_path(relative_path)?;
    let mut args: Vec<&std::ffi::OsStr> = vec![
        std::ffi::OsStr::new("-c"),
        std::ffi::OsStr::new("core.quotepath=false"),
        std::ffi::OsStr::new("diff"),
        std::ffi::OsStr::new("--no-ext-diff"),
        std::ffi::OsStr::new("--unified=3"),
    ];
    if staged {
        args.push(std::ffi::OsStr::new("--cached"));
    }
    args.push(std::ffi::OsStr::new("--"));
    args.push(relative_path.as_os_str());
    let output = run_git_os(repo_root, &args)?;
    Ok(parse_unified_diff(&output, repo_root).into_iter().next())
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

/// Read per-line blame attribution for a repository-relative file.
pub fn blame(
    repo_root: &Path,
    relative_path: &Path,
    ignore_whitespace: bool,
) -> Result<Vec<BlameLine>, GitError> {
    validate_relative_path(relative_path)?;
    let mut args: Vec<&std::ffi::OsStr> = vec![
        std::ffi::OsStr::new("-c"),
        std::ffi::OsStr::new("core.quotepath=false"),
        std::ffi::OsStr::new("blame"),
        std::ffi::OsStr::new("--porcelain"),
    ];
    if ignore_whitespace {
        args.push(std::ffi::OsStr::new("--ignore-whitespace"));
    }
    args.push(std::ffi::OsStr::new("--"));
    args.push(relative_path.as_os_str());
    let output = run_git_os(repo_root, &args)?;
    Ok(parse_blame_porcelain(&output))
}

#[derive(Debug, Clone, Default)]
struct BlameMeta {
    author: String,
    author_email: String,
    author_time: i64,
    author_tz: String,
    summary: String,
}

fn parse_blame_porcelain(output: &str) -> Vec<BlameLine> {
    let mut metadata: HashMap<String, BlameMeta> = HashMap::new();
    let mut current: Option<(String, u32, u32)> = None;
    let mut lines = Vec::new();

    for raw in output.split_inclusive('\n') {
        let raw = raw.strip_suffix('\n').unwrap_or(raw);
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if line.starts_with('\t') {
            if let Some((commit, original_line, final_line)) = current.take() {
                let meta = metadata.get(&commit).cloned().unwrap_or_default();
                lines.push(BlameLine {
                    line: final_line,
                    original_line,
                    commit,
                    author: meta.author,
                    author_email: meta.author_email,
                    author_time: meta.author_time,
                    author_tz: meta.author_tz,
                    summary: meta.summary,
                });
            }
            continue;
        }

        if let Some((commit, original_line, final_line)) = parse_blame_header(line) {
            metadata.entry(commit.clone()).or_default();
            current = Some((commit, original_line, final_line));
            continue;
        }

        let Some((commit, _, _)) = current.as_ref() else {
            continue;
        };
        let Some(meta) = metadata.get_mut(commit) else {
            continue;
        };
        if let Some(value) = line.strip_prefix("author-mail ") {
            meta.author_email = value
                .trim()
                .trim_start_matches('<')
                .trim_end_matches('>')
                .to_string();
        } else if let Some(value) = line.strip_prefix("author-time ") {
            meta.author_time = value.trim().parse().unwrap_or(0);
        } else if let Some(value) = line.strip_prefix("author-tz ") {
            meta.author_tz = value.trim().to_string();
        } else if let Some(value) = line.strip_prefix("author ") {
            meta.author = value.to_string();
        } else if let Some(value) = line.strip_prefix("summary ") {
            meta.summary = value.to_string();
        }
    }

    lines.sort_by_key(|line| line.line);
    lines
}

fn parse_blame_header(line: &str) -> Option<(String, u32, u32)> {
    let mut parts = line.split_whitespace();
    let commit = parts.next()?;
    if !(7..=64).contains(&commit.len()) || !commit.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let original_line = parts.next()?.parse().ok()?;
    let final_line = parts.next()?.parse().ok()?;
    if let Some(count) = parts.next() {
        count.parse::<u32>().ok()?;
    }
    if parts.next().is_some() {
        return None;
    }
    Some((commit.to_string(), original_line, final_line))
}

/// Load commit metadata and a bounded stat+patch view for `revision`.
///
/// `revision` accepts `HEAD` or a 4–64 digit hexadecimal commit id. Option-like
/// input and all-zero uncommitted pseudo-ids are rejected before invoking Git.
pub fn show_commit(repo_root: &Path, revision: &str) -> Result<GitCommitDetails, GitError> {
    let revision = validate_commit_revision(revision)?;
    let metadata = run_git(
        repo_root,
        &[
            "show",
            "-s",
            "--no-color",
            "--format=%H%x1f%h%x1f%an%x1f%ae%x1f%aI%x1f%P%x1f%s%x1f%b",
            revision,
        ],
    )?;
    let metadata = metadata.trim_end_matches(['\r', '\n']);
    let fields: Vec<&str> = metadata.splitn(8, '\x1f').collect();
    if fields.len() != 8 {
        return Err(GitError::Command(
            "unexpected git show metadata output".into(),
        ));
    }
    let full_hash = fields[0].trim();
    if full_hash.is_empty() {
        return Err(GitError::Command(
            "git show returned an empty commit id".into(),
        ));
    }
    // Pin the patch command to the resolved object id so a concurrent checkout
    // cannot mix metadata from one commit with a patch from another.
    let (raw_diff, diff_truncated) = run_git_bounded_stdout(
        repo_root,
        &[
            "-c",
            "core.quotepath=false",
            "show",
            "--no-color",
            "--no-ext-diff",
            "--format=",
            "--stat=100,100",
            "--patch",
            "--unified=3",
            full_hash,
        ],
        COMMIT_DIFF_MAX_BYTES,
    )?;
    let (diff, _) = decode_bounded_utf8(&raw_diff, COMMIT_DIFF_MAX_BYTES);
    let diff = if diff_truncated {
        format!("{diff}\n... commit diff truncated ...\n")
    } else {
        diff
    };
    Ok(GitCommitDetails {
        hash: full_hash.to_string(),
        short_hash: fields[1].trim().to_string(),
        author: fields[2].trim().to_string(),
        author_email: fields[3].trim().to_string(),
        author_date: fields[4].trim().to_string(),
        parents: fields[5]
            .split_whitespace()
            .map(ToOwned::to_owned)
            .collect(),
        subject: fields[6].trim().to_string(),
        body: fields[7].trim().to_string(),
        diff,
        diff_truncated,
    })
}

fn validate_commit_revision(revision: &str) -> Result<&str, GitError> {
    let trimmed = revision.trim();
    let hex = (4..=64).contains(&trimmed.len())
        && trimmed.bytes().all(|byte| byte.is_ascii_hexdigit())
        && !trimmed.bytes().all(|byte| byte == b'0');
    if trimmed == "HEAD" || hex {
        Ok(trimmed)
    } else {
        Err(GitError::Command(format!(
            "invalid commit revision `{revision}`"
        )))
    }
}

/// Run a Git command while keeping at most `limit + 1` stdout bytes in memory.
/// Reaching the cap terminates the child instead of buffering an arbitrarily
/// large patch only to truncate it after allocation.
fn run_git_bounded_stdout(
    root: &Path,
    args: &[&str],
    limit: usize,
) -> Result<(Vec<u8>, bool), GitError> {
    use std::io::Read;
    use std::process::Stdio;

    let mut child = git_command()
        .args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| GitError::Command("missing git stdout pipe".into()))?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| GitError::Command("missing git stderr pipe".into()))?;
    let stderr_reader = std::thread::spawn(move || {
        let mut output = Vec::new();
        let _ = stderr.read_to_end(&mut output);
        output
    });

    let mut bytes = Vec::with_capacity(limit.min(64 * 1024).saturating_add(1));
    let mut chunk = [0u8; 16 * 1024];
    let mut truncated = false;
    loop {
        match stdout.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => {
                let room = limit.saturating_add(1).saturating_sub(bytes.len());
                if room == 0 {
                    truncated = true;
                    break;
                }
                let take = read.min(room);
                bytes.extend_from_slice(&chunk[..take]);
                if bytes.len() > limit {
                    truncated = true;
                    break;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                drop(stdout);
                let _ = stderr_reader.join();
                return Err(error.into());
            }
        }
    }
    drop(stdout);
    if truncated {
        let _ = child.kill();
    }
    let status = child.wait()?;
    let stderr = stderr_reader.join().unwrap_or_default();
    if !truncated && !status.success() {
        return Err(GitError::Command(
            String::from_utf8_lossy(&stderr).trim().to_string(),
        ));
    }
    Ok((bytes, truncated))
}

fn decode_bounded_utf8(bytes: &[u8], limit: usize) -> (String, bool) {
    let truncated = bytes.len() > limit;
    let visible = &bytes[..bytes.len().min(limit)];
    let text = if truncated {
        match std::str::from_utf8(visible) {
            Ok(text) => text.to_string(),
            Err(error) => String::from_utf8_lossy(&visible[..error.valid_up_to()]).into_owned(),
        }
    } else {
        String::from_utf8_lossy(visible).into_owned()
    };
    (text, truncated)
}

/// Read working-tree lines changed relative to the Git index for one file.
/// Untracked and merge-conflict files yield no decorations, matching VS Code's
/// primary Git quick-diff behavior.
pub fn quick_diff(repo_root: &Path, relative_path: &Path) -> Result<QuickDiff, GitError> {
    validate_relative_path(relative_path)?;
    let args: Vec<&std::ffi::OsStr> = vec![
        std::ffi::OsStr::new("-c"),
        std::ffi::OsStr::new("core.quotepath=false"),
        std::ffi::OsStr::new("diff"),
        std::ffi::OsStr::new("--no-ext-diff"),
        std::ffi::OsStr::new("--unified=0"),
        std::ffi::OsStr::new("--"),
        relative_path.as_os_str(),
    ];
    let output = run_git_os(repo_root, &args)?;
    let files = parse_unified_diff(&output, repo_root);
    let mut result = files
        .into_iter()
        .next()
        .map(|file| quick_diff_from_file_diff(&file))
        .unwrap_or_default();
    result.hunk_actions_supported =
        !result.hunks.is_empty() && patch_header_supports_hunks(&output);
    Ok(result)
}

fn patch_header_supports_hunks(patch: &str) -> bool {
    let header_end = patch.find("@@ ").unwrap_or(patch.len());
    let header = &patch[..header_end];
    header.contains("diff --git ")
        && !header.contains("rename from ")
        && !header.contains("rename to ")
        && !header.contains("new file mode ")
        && !header.contains("deleted file mode ")
        && !header.contains("GIT binary patch")
}

fn quick_diff_from_file_diff(file: &FileDiff) -> QuickDiff {
    if file.binary {
        return QuickDiff::default();
    }
    let mut lines = Vec::new();
    for hunk in &file.hunks {
        let mut new_line = i64::from(hunk.new_start);
        let mut index = 0usize;
        while index < hunk.lines.len() {
            if hunk.lines[index].kind == DiffLineKind::Context {
                new_line += 1;
                index += 1;
                continue;
            }
            let run_new_start = new_line;
            let mut added = 0i64;
            let mut removed = 0i64;
            while index < hunk.lines.len() && hunk.lines[index].kind != DiffLineKind::Context {
                match hunk.lines[index].kind {
                    DiffLineKind::Added => {
                        added += 1;
                        new_line += 1;
                    }
                    DiffLineKind::Removed => removed += 1,
                    DiffLineKind::Context => break,
                }
                index += 1;
            }
            let modified = added.min(removed);
            for offset in 0..modified {
                lines.push(QuickDiffLine {
                    line: (run_new_start + offset).max(1) as u32,
                    kind: QuickDiffKind::Modified,
                });
            }
            for offset in modified..added {
                lines.push(QuickDiffLine {
                    line: (run_new_start + offset).max(1) as u32,
                    kind: QuickDiffKind::Added,
                });
            }
            if removed > added {
                let anchor = if added > 0 {
                    (run_new_start + added - 1).max(1)
                } else {
                    run_new_start.max(1)
                };
                lines.push(QuickDiffLine {
                    line: anchor as u32,
                    kind: QuickDiffKind::Deleted,
                });
            }
        }
    }
    lines.sort_by(|a, b| {
        a.line.cmp(&b.line).then_with(|| {
            let rank = |kind| match kind {
                QuickDiffKind::Added => 0,
                QuickDiffKind::Modified => 1,
                QuickDiffKind::Deleted => 2,
            };
            rank(a.kind).cmp(&rank(b.kind))
        })
    });
    lines.dedup();
    QuickDiff {
        lines,
        hunks: file.hunks.clone(),
        hunk_actions_supported: false,
    }
}

fn raw_quick_diff_patch(repo_root: &Path, relative_path: &Path) -> Result<String, GitError> {
    validate_relative_path(relative_path)?;
    let args: Vec<&std::ffi::OsStr> = vec![
        std::ffi::OsStr::new("-c"),
        std::ffi::OsStr::new("core.quotepath=false"),
        std::ffi::OsStr::new("diff"),
        std::ffi::OsStr::new("--no-ext-diff"),
        std::ffi::OsStr::new("--unified=0"),
        std::ffi::OsStr::new("--"),
        relative_path.as_os_str(),
    ];
    run_git_os(repo_root, &args)
}

fn select_patch_hunk(patch: &str, hunk_index: usize) -> Option<String> {
    let mut hunks: Vec<(usize, usize)> = Vec::new();
    let mut current_start = None;
    let mut offset = 0usize;
    for line in patch.split_inclusive('\n') {
        if line.starts_with("@@ ") {
            if let Some(start) = current_start.take() {
                hunks.push((start, offset));
            }
            current_start = Some(offset);
        }
        offset += line.len();
    }
    if let Some(start) = current_start {
        hunks.push((start, patch.len()));
    }
    let header_end = hunks.first()?.0;
    let (start, end) = *hunks.get(hunk_index)?;
    Some(format!("{}{}", &patch[..header_end], &patch[start..end]))
}

fn apply_hunk_patch(repo_root: &Path, args: &[&str], patch: &str) -> Result<(), GitError> {
    let mut child = git_command()
        .args(args)
        .current_dir(repo_root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(patch.as_bytes())?;
    }
    let output = child.wait_with_output()?;
    if !output.status.success() {
        return Err(GitError::Command(
            String::from_utf8_lossy(&output.stderr).trim().to_string(),
        ));
    }
    Ok(())
}

/// Apply or reverse one unstaged quick-diff hunk selected from the raw patch.
pub fn apply_quick_diff_hunk(
    repo_root: &Path,
    relative_path: &Path,
    hunk_index: usize,
    expected: &DiffHunk,
    action: QuickDiffHunkAction,
) -> Result<(), GitError> {
    let patch = raw_quick_diff_patch(repo_root, relative_path)?;
    let selected = select_patch_hunk(&patch, hunk_index)
        .ok_or_else(|| GitError::Command("the selected diff hunk no longer exists".into()))?;
    let header_end = selected.find("@@ ").unwrap_or(0);
    let header = &selected[..header_end];
    if header.contains("rename from ")
        || header.contains("rename to ")
        || header.contains("new file mode ")
        || header.contains("deleted file mode ")
        || header.contains("GIT binary patch")
    {
        return Err(GitError::Command(
            "per-hunk actions are only supported for regular modified files".into(),
        ));
    }
    let actual = selected
        .lines()
        .find(|line| line.starts_with("@@ "))
        .and_then(parse_hunk_header)
        .ok_or_else(|| GitError::Command("invalid selected diff hunk header".into()))?;
    if actual.old_start != expected.old_start
        || actual.old_lines != expected.old_lines
        || actual.new_start != expected.new_start
        || actual.new_lines != expected.new_lines
    {
        return Err(GitError::Command(
            "the selected diff hunk changed; reopen the diff".into(),
        ));
    }
    match action {
        QuickDiffHunkAction::Stage => apply_hunk_patch(
            repo_root,
            &[
                "apply",
                "--cached",
                "--unidiff-zero",
                "--whitespace=nowarn",
                "-",
            ],
            &selected,
        ),
        QuickDiffHunkAction::Revert => apply_hunk_patch(
            repo_root,
            &[
                "apply",
                "--reverse",
                "--unidiff-zero",
                "--whitespace=nowarn",
                "-",
            ],
            &selected,
        ),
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
    let output = git_command().args(args).current_dir(root).output()?;
    if !output.status.success() {
        return Err(GitError::Command(
            String::from_utf8_lossy(&output.stderr).trim().to_string(),
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Compare current HEAD against its upstream branch.
pub fn sync_status(repo_root: &Path) -> Result<GitSyncStatus, GitError> {
    let upstream_output = match run_git(
        repo_root,
        &[
            "rev-parse",
            "--abbrev-ref",
            "--symbolic-full-name",
            "@{upstream}",
        ],
    ) {
        Ok(value) => value,
        Err(_) => return Ok(GitSyncStatus::default()),
    };
    let upstream = upstream_output.trim().to_string();
    if upstream.is_empty() {
        return Ok(GitSyncStatus::default());
    }
    let counts = run_git(
        repo_root,
        &["rev-list", "--left-right", "--count", "@{upstream}...HEAD"],
    )?;
    let (ahead, behind) = parse_ahead_behind(&counts);
    Ok(GitSyncStatus {
        upstream: Some(upstream),
        ahead,
        behind,
    })
}

fn parse_ahead_behind(output: &str) -> (u32, u32) {
    let mut parts = output.split_whitespace();
    let behind = parts
        .next()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let ahead = parts
        .next()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    (ahead, behind)
}

/// Fetch remote refs without changing the working tree.
pub fn fetch(repo_root: &Path) -> Result<(), GitError> {
    run_git(repo_root, &["fetch", "--prune"]).map(|_| ())
}

/// Pull using fast-forward only so conflicts never create surprise merge state.
pub fn pull(repo_root: &Path) -> Result<(), GitError> {
    run_git(repo_root, &["pull", "--ff-only"]).map(|_| ())
}

/// Push the current branch to its configured upstream.
pub fn push(repo_root: &Path) -> Result<(), GitError> {
    run_git(repo_root, &["push"]).map(|_| ())
}

/// Pull fast-forward changes, then push local commits.
pub fn sync(repo_root: &Path) -> Result<(), GitError> {
    pull(repo_root)?;
    push(repo_root)
}

fn run_remote_action(repo_root: &Path, action: GitRemoteAction) -> Result<(), GitError> {
    match action {
        GitRemoteAction::Fetch => fetch(repo_root),
        GitRemoteAction::Pull => pull(repo_root),
        GitRemoteAction::Push => push(repo_root),
        GitRemoteAction::Sync => sync(repo_root),
    }
}

/// List stash entries newest first.
pub fn list_stashes(repo_root: &Path) -> Result<Vec<GitStashEntry>, GitError> {
    let output = run_git(repo_root, &["stash", "list", "--format=%gd%x00%gs"])?;
    Ok(parse_stash_list(&output))
}

fn parse_stash_list(output: &str) -> Vec<GitStashEntry> {
    let mut entries = Vec::new();
    for (fallback, line) in output.lines().enumerate() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        let (selector, raw_message) = match line.split_once('\0') {
            Some((selector, message)) => (selector.trim(), message.trim()),
            None => (line.trim(), ""),
        };
        if validate_stash_selector(selector).is_err() {
            continue;
        }
        let index = selector
            .strip_prefix("stash@{")
            .and_then(|value| value.strip_suffix('}'))
            .and_then(|value| value.parse().ok())
            .unwrap_or(fallback as u32);
        let (branch, message) = parse_stash_message(raw_message);
        entries.push(GitStashEntry {
            index,
            selector: selector.to_string(),
            message,
            branch,
        });
    }
    entries
}

fn parse_stash_message(raw: &str) -> (Option<String>, String) {
    if let Some(rest) = raw.strip_prefix("On ") {
        if let Some((branch, message)) = rest.split_once(": ") {
            if !branch.trim().is_empty() {
                return (Some(branch.trim().to_string()), message.trim().to_string());
            }
        }
    }
    (None, raw.trim().to_string())
}

fn validate_stash_selector(selector: &str) -> Result<(), GitError> {
    let inner = selector
        .strip_prefix("stash@{")
        .and_then(|value| value.strip_suffix('}'));
    if inner.is_some_and(|value| !value.is_empty() && value.chars().all(|ch| ch.is_ascii_digit())) {
        Ok(())
    } else {
        Err(GitError::Command(format!(
            "invalid stash selector: {selector}"
        )))
    }
}

/// Create a stash entry. Returns `false` when the working tree had nothing to stash.
pub fn stash_push(
    repo_root: &Path,
    message: Option<&str>,
    include_untracked: bool,
) -> Result<bool, GitError> {
    let before = list_stashes(repo_root)?.len();
    let mut args = vec!["stash", "push"];
    if include_untracked {
        args.push("--include-untracked");
    }
    if let Some(message) = message.map(str::trim).filter(|value| !value.is_empty()) {
        args.push("-m");
        args.push(message);
    }
    run_git(repo_root, &args)?;
    let after = list_stashes(repo_root)?.len();
    Ok(after > before)
}

pub fn stash_apply(repo_root: &Path, selector: &str) -> Result<(), GitError> {
    validate_stash_selector(selector)?;
    run_git(repo_root, &["stash", "apply", selector]).map(|_| ())
}

pub fn stash_pop(repo_root: &Path, selector: &str) -> Result<(), GitError> {
    validate_stash_selector(selector)?;
    run_git(repo_root, &["stash", "pop", selector]).map(|_| ())
}

pub fn stash_drop(repo_root: &Path, selector: &str) -> Result<(), GitError> {
    validate_stash_selector(selector)?;
    run_git(repo_root, &["stash", "drop", selector]).map(|_| ())
}

fn run_stash_action(repo_root: &Path, action: &GitStashAction) -> Result<String, String> {
    let result = match action {
        GitStashAction::Push {
            message,
            include_untracked,
        } => stash_push(repo_root, Some(message), *include_untracked).map(|created| {
            if created {
                "已储藏更改".to_string()
            } else {
                "没有可储藏的更改".to_string()
            }
        }),
        GitStashAction::Apply { selector } => {
            stash_apply(repo_root, selector).map(|()| "已应用储藏".to_string())
        }
        GitStashAction::Pop { selector } => {
            stash_pop(repo_root, selector).map(|()| "已弹出储藏".to_string())
        }
        GitStashAction::Drop { selector } => {
            stash_drop(repo_root, selector).map(|()| "已删除储藏".to_string())
        }
    };
    result.map_err(|error| format!("{}失败: {error}", action.label()))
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
    fn git_state_skips_background_probe_outside_repository() {
        let root = std::env::temp_dir().join(format!(
            "rc-git-nonrepo-state-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let mut state = GitState::default();
        state.set_workspace(root.clone());
        assert!(!state.loading);
        assert!(!state.status.is_repo);
        assert!(state.error.is_none());
        assert!(!state.poll());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn git_state_discovers_ancestor_repository_for_nested_workspace_folder() {
        let root = std::env::temp_dir().join(format!(
            "rc-git-nested-state-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let folder = root.join("packages/web");
        std::fs::create_dir_all(folder.join("src")).unwrap();
        git_ok(&root, &["init"]);
        git_ok(&root, &["checkout", "-b", "main"]);
        git_ok(&root, &["config", "user.name", "Nested Test"]);
        git_ok(&root, &["config", "user.email", "nested@example.com"]);
        git_ok(&root, &["config", "core.autocrlf", "false"]);
        std::fs::write(folder.join("src/main.txt"), "one\n").unwrap();
        git_ok(&root, &["add", "."]);
        git_ok(&root, &["commit", "-m", "initial"]);
        std::fs::write(folder.join("src/main.txt"), "two\n").unwrap();

        let mut state = GitState::default();
        state.set_workspace(folder);
        assert!(
            state.loading,
            "nested folder inside a repo must start probing"
        );
        wait_state_refresh(&mut state, std::time::Duration::from_secs(15));
        assert!(
            state.status.is_repo,
            "ancestor repository was not discovered"
        );
        assert!(state.error.is_none(), "{:?}", state.error);
        assert_eq!(
            state.repo_root.as_deref(),
            Some(std::fs::canonicalize(&root).unwrap().as_path())
        );
        assert!(state.status.branch.is_some());
        assert!(state
            .status
            .changes
            .iter()
            .any(|change| change.path.ends_with("main.txt")));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn workspace_git_discovers_deduplicates_and_aggregates_repositories() {
        let root = std::env::temp_dir().join(format!(
            "rc-git-workspace-state-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let frontend = root.join("frontend");
        let backend = root.join("backend");
        let nested = frontend.join("packages/web");
        let plain = root.join("plain");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(&backend).unwrap();
        std::fs::create_dir_all(&plain).unwrap();
        for (repo, file, initial, modified) in [
            (&frontend, "packages/web/web.txt", "web one\n", "web two\n"),
            (&backend, "back.txt", "back one\n", "back two\n"),
        ] {
            git_ok(repo, &["init"]);
            git_ok(repo, &["checkout", "-b", "main"]);
            git_ok(repo, &["config", "user.name", "Workspace Test"]);
            git_ok(repo, &["config", "user.email", "workspace@example.com"]);
            git_ok(repo, &["config", "core.autocrlf", "false"]);
            std::fs::write(repo.join(file), initial).unwrap();
            git_ok(repo, &["add", "."]);
            git_ok(repo, &["commit", "-m", "initial"]);
            std::fs::write(repo.join(file), modified).unwrap();
        }
        std::fs::write(plain.join("notes.txt"), "not a repo\n").unwrap();
        let frontend = std::fs::canonicalize(&frontend).unwrap();
        let backend = std::fs::canonicalize(&backend).unwrap();

        let mut state = GitWorkspaceState::default();
        state.set_roots(vec![
            nested,
            backend.clone(),
            frontend.clone(),
            plain.clone(),
            backend.clone(),
        ]);
        assert!(state.loading);
        wait_workspace_refresh(&mut state, std::time::Duration::from_secs(20));
        assert!(state.error.is_none(), "{:?}", state.error);
        let roots: Vec<_> = state
            .repositories
            .iter()
            .map(|repository| repository.root.clone())
            .collect();
        assert_eq!(roots, vec![frontend.clone(), backend.clone()]);
        assert_eq!(state.repositories.len(), 2);
        assert!(state
            .repositories
            .iter()
            .all(|repository| repository.error.is_none()));
        assert_eq!(state.repositories[0].status.branch.as_deref(), Some("main"));
        assert_eq!(state.repositories[1].status.branch.as_deref(), Some("main"));
        assert!(state.repositories[0]
            .status
            .changes
            .iter()
            .any(|change| change.path.ends_with("web.txt")));
        assert!(!state.repositories[0]
            .status
            .changes
            .iter()
            .any(|change| change.path.ends_with("back.txt")));
        assert!(state.repositories[1]
            .status
            .changes
            .iter()
            .any(|change| change.path.ends_with("back.txt")));
        assert!(!state.repositories[1]
            .status
            .changes
            .iter()
            .any(|change| change.path.ends_with("web.txt")));

        // Replacing the workspace root set drops repositories that are no longer
        // represented and skips spawning a worker when no folder is in a repo.
        state.set_roots(vec![plain]);
        assert!(!state.loading);
        assert!(state.repositories.is_empty());
        assert!(state.error.is_none());
        assert!(!state.poll());

        let _ = std::fs::remove_dir_all(root);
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

    fn git_ok(cwd: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(cwd)
            .output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn wait_workspace_refresh(state: &mut GitWorkspaceState, timeout: std::time::Duration) {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            state.poll();
            if !state.loading {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "workspace git status refresh timed out"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    fn wait_state_refresh(state: &mut GitState, timeout: std::time::Duration) {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            state.poll();
            if !state.loading {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "git status refresh timed out"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    fn wait_state_action(
        state: &mut GitState,
        timeout: std::time::Duration,
    ) -> Result<String, String> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if let Some(result) = state.poll_action() {
                return result;
            }
            assert!(std::time::Instant::now() < deadline, "git action timed out");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    #[test]
    fn parses_ahead_behind_counts() {
        assert_eq!(parse_ahead_behind("2\t5\n"), (5, 2));
        assert_eq!(parse_ahead_behind("bad"), (0, 0));
    }

    #[test]
    fn blame_reads_commit_metadata_and_uncommitted_line() {
        let root = std::env::temp_dir().join(format!(
            "rc-git-blame-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        git_ok(&root, &["init"]);
        git_ok(&root, &["checkout", "-b", "main"]);
        git_ok(&root, &["config", "user.name", "Blame Author"]);
        git_ok(&root, &["config", "user.email", "blame@example.com"]);
        git_ok(&root, &["config", "core.autocrlf", "false"]);
        let file = root.join("sample.txt");
        std::fs::write(&file, "first\nsecond\n").unwrap();
        git_ok(&root, &["add", "sample.txt"]);
        git_ok(&root, &["commit", "-m", "initial blame subject"]);
        std::fs::write(&file, "first\nedited\n").unwrap();

        let lines = blame(&root, Path::new("sample.txt"), false).unwrap();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].line, 1);
        assert_eq!(lines[0].original_line, 1);
        assert_eq!(lines[0].author, "Blame Author");
        assert_eq!(lines[0].author_email, "blame@example.com");
        assert_eq!(lines[0].summary, "initial blame subject");
        assert!(!lines[0].is_uncommitted());
        assert!(lines[1].is_uncommitted(), "edited line: {:?}", lines[1]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn quick_diff_maps_added_modified_and_deleted_lines() {
        let file = FileDiff {
            path: PathBuf::from("/repo/sample.txt"),
            old_path: None,
            binary: false,
            hunks: vec![
                DiffHunk {
                    old_start: 2,
                    old_lines: 2,
                    new_start: 2,
                    new_lines: 1,
                    lines: vec![
                        DiffLine {
                            kind: DiffLineKind::Removed,
                            text: "old-a".into(),
                        },
                        DiffLine {
                            kind: DiffLineKind::Removed,
                            text: "old-b".into(),
                        },
                        DiffLine {
                            kind: DiffLineKind::Added,
                            text: "new".into(),
                        },
                    ],
                },
                DiffHunk {
                    old_start: 5,
                    old_lines: 0,
                    new_start: 5,
                    new_lines: 2,
                    lines: vec![
                        DiffLine {
                            kind: DiffLineKind::Added,
                            text: "added-a".into(),
                        },
                        DiffLine {
                            kind: DiffLineKind::Added,
                            text: "added-b".into(),
                        },
                    ],
                },
                DiffHunk {
                    old_start: 8,
                    old_lines: 2,
                    new_start: 7,
                    new_lines: 0,
                    lines: vec![
                        DiffLine {
                            kind: DiffLineKind::Removed,
                            text: "gone-a".into(),
                        },
                        DiffLine {
                            kind: DiffLineKind::Removed,
                            text: "gone-b".into(),
                        },
                    ],
                },
            ],
        };
        let diff = quick_diff_from_file_diff(&file);
        assert_eq!(
            diff.lines,
            vec![
                QuickDiffLine {
                    line: 2,
                    kind: QuickDiffKind::Modified
                },
                QuickDiffLine {
                    line: 2,
                    kind: QuickDiffKind::Deleted
                },
                QuickDiffLine {
                    line: 5,
                    kind: QuickDiffKind::Added
                },
                QuickDiffLine {
                    line: 6,
                    kind: QuickDiffKind::Added
                },
                QuickDiffLine {
                    line: 7,
                    kind: QuickDiffKind::Deleted
                },
            ]
        );
        assert_eq!(diff.additions(), 2);
        assert_eq!(diff.modifications(), 1);
        assert_eq!(diff.deletions(), 2);
    }

    #[test]
    fn quick_diff_reports_working_tree_changes_and_ignores_untracked() {
        let root = std::env::temp_dir().join(format!(
            "rc-git-quick-diff-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        git_ok(&root, &["init"]);
        git_ok(&root, &["checkout", "-b", "main"]);
        git_ok(&root, &["config", "user.name", "Quick Diff Test"]);
        git_ok(&root, &["config", "user.email", "quick@example.com"]);
        git_ok(&root, &["config", "core.autocrlf", "false"]);
        std::fs::write(
            root.join("sample.txt"),
            "one\ntwo\nthree\nfour\nfive\nsix\nseven\n",
        )
        .unwrap();
        git_ok(&root, &["add", "sample.txt"]);
        git_ok(&root, &["commit", "-m", "initial"]);
        std::fs::write(
            root.join("sample.txt"),
            "one\nTWO\nthree\nfour\nfive\nsix\nseven\nextra-a\nextra-b\n",
        )
        .unwrap();
        let diff = quick_diff(&root, Path::new("sample.txt")).unwrap();
        assert!(diff.lines.contains(&QuickDiffLine {
            line: 2,
            kind: QuickDiffKind::Modified
        }));
        assert!(diff.lines.contains(&QuickDiffLine {
            line: 8,
            kind: QuickDiffKind::Added
        }));
        assert!(diff.lines.contains(&QuickDiffLine {
            line: 9,
            kind: QuickDiffKind::Added
        }));
        let full_diff = diff_path(&root, Path::new("sample.txt"), false)
            .unwrap()
            .expect("path-limited diff");
        assert!(!full_diff.hunks.is_empty());
        std::fs::write(root.join("untracked.txt"), "new\n").unwrap();
        assert!(quick_diff(&root, Path::new("untracked.txt"))
            .unwrap()
            .lines
            .is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn stages_and_reverts_individual_quick_diff_hunks() {
        let root = std::env::temp_dir().join(format!(
            "rc-git-hunk-actions-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        git_ok(&root, &["init"]);
        git_ok(&root, &["checkout", "-b", "main"]);
        git_ok(&root, &["config", "user.name", "Hunk Test"]);
        git_ok(&root, &["config", "user.email", "hunk@example.com"]);
        git_ok(&root, &["config", "core.autocrlf", "false"]);
        std::fs::write(
            root.join("sample.txt"),
            "one\ntwo\nthree\nfour\nfive\nsix\nseven\n",
        )
        .unwrap();
        git_ok(&root, &["add", "sample.txt"]);
        git_ok(&root, &["commit", "-m", "initial"]);
        std::fs::write(
            root.join("sample.txt"),
            "one\nTWO\nthree\nfour\nfive\nsix\nSEVEN\n",
        )
        .unwrap();
        let diff = quick_diff(&root, Path::new("sample.txt")).unwrap();
        assert_eq!(diff.hunks.len(), 2);
        assert!(diff.hunk_actions_supported);

        apply_quick_diff_hunk(
            &root,
            Path::new("sample.txt"),
            0,
            &diff.hunks[0],
            QuickDiffHunkAction::Stage,
        )
        .unwrap();
        assert_eq!(
            run_git(&root, &["show", ":sample.txt"]).unwrap(),
            "one\nTWO\nthree\nfour\nfive\nsix\nseven\n"
        );
        let remaining = quick_diff(&root, Path::new("sample.txt")).unwrap();
        assert_eq!(remaining.hunks.len(), 1);
        assert!(remaining.lines.iter().any(|line| line.line == 7));

        apply_quick_diff_hunk(
            &root,
            Path::new("sample.txt"),
            0,
            &remaining.hunks[0],
            QuickDiffHunkAction::Revert,
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("sample.txt")).unwrap(),
            "one\nTWO\nthree\nfour\nfive\nsix\nseven\n"
        );
        assert!(quick_diff(&root, Path::new("sample.txt"))
            .unwrap()
            .hunks
            .is_empty());

        // A stale expected hunk must be rejected rather than applying a different hunk.
        let stale = &diff.hunks[0];
        assert!(apply_quick_diff_hunk(
            &root,
            Path::new("sample.txt"),
            0,
            stale,
            QuickDiffHunkAction::Revert,
        )
        .is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn background_fetch_push_pull_track_upstream_with_local_remote() {
        let root = std::env::temp_dir().join(format!("rc-git-remote-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let bare = root.join("remote.git");
        let repo = root.join("repo");
        let peer = root.join("peer");
        git_ok(&root, &["init", "--bare", bare.to_str().unwrap()]);
        git_ok(&bare, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        git_ok(&root, &["init", repo.to_str().unwrap()]);
        git_ok(&repo, &["checkout", "-b", "main"]);
        git_ok(&repo, &["config", "user.name", "RustCode Test"]);
        git_ok(&repo, &["config", "user.email", "test@example.com"]);
        std::fs::write(repo.join("data.txt"), "one\n").unwrap();
        git_ok(&repo, &["add", "data.txt"]);
        git_ok(&repo, &["commit", "-m", "initial"]);
        git_ok(&repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
        git_ok(&repo, &["push", "-u", "origin", "main"]);

        let mut state = GitState::default();
        state.set_workspace(repo.clone());
        wait_state_refresh(&mut state, std::time::Duration::from_secs(5));
        assert_eq!(state.status.sync.upstream.as_deref(), Some("origin/main"));
        assert_eq!((state.status.sync.ahead, state.status.sync.behind), (0, 0));

        std::fs::write(repo.join("data.txt"), "two\n").unwrap();
        git_ok(&repo, &["add", "data.txt"]);
        git_ok(&repo, &["commit", "-m", "local commit"]);
        state.refresh();
        wait_state_refresh(&mut state, std::time::Duration::from_secs(5));
        assert_eq!((state.status.sync.ahead, state.status.sync.behind), (1, 0));

        assert!(state.run_action(GitRemoteAction::Push));
        wait_state_action(&mut state, std::time::Duration::from_secs(8)).unwrap();
        state.refresh();
        wait_state_refresh(&mut state, std::time::Duration::from_secs(5));
        assert_eq!((state.status.sync.ahead, state.status.sync.behind), (0, 0));

        git_ok(
            &root,
            &["clone", bare.to_str().unwrap(), peer.to_str().unwrap()],
        );
        git_ok(&peer, &["config", "user.name", "Peer Test"]);
        git_ok(&peer, &["config", "user.email", "peer@example.com"]);
        std::fs::write(peer.join("data.txt"), "three\n").unwrap();
        git_ok(&peer, &["add", "data.txt"]);
        git_ok(&peer, &["commit", "-m", "peer commit"]);
        git_ok(&peer, &["push", "origin", "main"]);

        assert!(state.run_action(GitRemoteAction::Fetch));
        wait_state_action(&mut state, std::time::Duration::from_secs(8)).unwrap();
        state.refresh();
        wait_state_refresh(&mut state, std::time::Duration::from_secs(5));
        assert_eq!((state.status.sync.ahead, state.status.sync.behind), (0, 1));

        assert!(state.run_action(GitRemoteAction::Pull));
        wait_state_action(&mut state, std::time::Duration::from_secs(8)).unwrap();
        assert_eq!(
            std::fs::read_to_string(repo.join("data.txt"))
                .unwrap()
                .trim(),
            "three"
        );
        state.refresh();
        wait_state_refresh(&mut state, std::time::Duration::from_secs(5));
        assert_eq!((state.status.sync.ahead, state.status.sync.behind), (0, 0));

        drop(state);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn parses_stash_list_entries_and_rejects_bad_selectors() {
        let entries = parse_stash_list(
            "stash@{0}\0On main: WIP parser\nstash@{1}\0On feature/x: second entry\nbad\0ignored\n",
        );
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].index, 0);
        assert_eq!(entries[0].selector, "stash@{0}");
        assert_eq!(entries[0].branch.as_deref(), Some("main"));
        assert_eq!(entries[0].message, "WIP parser");
        assert_eq!(entries[1].branch.as_deref(), Some("feature/x"));
        assert!(validate_stash_selector("stash@{12}").is_ok());
        assert!(validate_stash_selector("--all").is_err());
        assert!(validate_stash_selector("stash@{x}").is_err());
    }

    #[test]
    fn stash_push_apply_pop_and_drop_round_trip() {
        let root = std::env::temp_dir().join(format!("rc-git-stash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        git_ok(&root, &["init", root.to_str().unwrap()]);
        git_ok(&root, &["checkout", "-b", "main"]);
        git_ok(&root, &["config", "user.name", "RustCode Test"]);
        git_ok(&root, &["config", "user.email", "test@example.com"]);
        let tracked = root.join("tracked.txt");
        let untracked = root.join("untracked.txt");
        std::fs::write(&tracked, "base\n").unwrap();
        git_ok(&root, &["add", "tracked.txt"]);
        git_ok(&root, &["commit", "-m", "initial"]);
        assert!(!stash_push(&root, None, true).unwrap());

        std::fs::write(&tracked, "modified\n").unwrap();
        std::fs::write(&untracked, "new file\n").unwrap();
        assert!(stash_push(&root, Some("WIP stash test"), true).unwrap());
        let entries = list_stashes(&root).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].message, "WIP stash test");
        assert_eq!(std::fs::read_to_string(&tracked).unwrap().trim(), "base");
        assert!(!untracked.exists());
        assert!(status(&root).unwrap().changes.is_empty());

        stash_apply(&root, &entries[0].selector).unwrap();
        assert_eq!(
            std::fs::read_to_string(&tracked).unwrap().trim(),
            "modified"
        );
        assert!(untracked.exists());
        assert_eq!(list_stashes(&root).unwrap().len(), 1);

        git_ok(&root, &["reset", "--hard", "HEAD"]);
        git_ok(&root, &["clean", "-fd"]);
        stash_pop(&root, &entries[0].selector).unwrap();
        assert_eq!(
            std::fs::read_to_string(&tracked).unwrap().trim(),
            "modified"
        );
        assert!(untracked.exists());
        assert!(list_stashes(&root).unwrap().is_empty());

        git_ok(&root, &["reset", "--hard", "HEAD"]);
        git_ok(&root, &["clean", "-fd"]);
        std::fs::write(&tracked, "drop-me\n").unwrap();
        assert!(stash_push(&root, Some("drop"), false).unwrap());
        let selector = list_stashes(&root).unwrap()[0].selector.clone();
        stash_drop(&root, &selector).unwrap();
        assert!(list_stashes(&root).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn shows_commit_metadata_patch_and_rejects_unsafe_revisions() {
        let root = std::env::temp_dir().join(format!(
            "rc-git-show-commit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        git_ok(&root, &["init", root.to_str().unwrap()]);
        git_ok(&root, &["checkout", "-b", "main"]);
        git_ok(&root, &["config", "user.name", "Commit Reader"]);
        git_ok(&root, &["config", "user.email", "reader@example.com"]);
        let file = root.join("sample.txt");
        std::fs::write(&file, "before\n").unwrap();
        git_ok(&root, &["add", "sample.txt"]);
        git_ok(&root, &["commit", "-m", "initial"]);
        std::fs::write(&file, "after\n").unwrap();
        git_ok(&root, &["add", "sample.txt"]);
        git_ok(
            &root,
            &[
                "commit",
                "-m",
                "second subject",
                "-m",
                "body line one\nbody line two",
            ],
        );
        let hash = git_ok(&root, &["rev-parse", "HEAD"]).trim().to_string();

        let details = show_commit(&root, &hash).unwrap();
        assert_eq!(details.hash, hash);
        assert_eq!(details.short_hash, hash[..7]);
        assert_eq!(details.author, "Commit Reader");
        assert_eq!(details.author_email, "reader@example.com");
        assert_eq!(details.subject, "second subject");
        assert_eq!(details.body, "body line one\nbody line two");
        assert_eq!(details.parents.len(), 1);
        assert!(!details.diff_truncated);
        assert!(details.diff.contains("sample.txt"));
        assert!(details.diff.contains("-before"));
        assert!(details.diff.contains("+after"));
        assert!(show_commit(&root, "HEAD").is_ok());
        assert!(show_commit(&root, "--stat").is_err());
        assert!(show_commit(&root, "0000000000000000000000000000000000000000").is_err());
        assert!(show_commit(&root, "not-a-hash").is_err());

        std::fs::write(&file, "界".repeat(220_000)).unwrap();
        git_ok(&root, &["add", "sample.txt"]);
        git_ok(&root, &["commit", "-m", "oversized Unicode patch"]);
        let large = show_commit(&root, "HEAD").unwrap();
        assert!(large.diff_truncated);
        assert!(large.diff.contains("... commit diff truncated ..."));
        assert!(large.diff.len() < COMMIT_DIFF_MAX_BYTES + 128);
        assert_eq!(large.subject, "oversized Unicode patch");

        let (boundary_text, boundary_truncated) = decode_bounded_utf8("a界".as_bytes(), 2);
        assert_eq!(boundary_text, "a");
        assert!(boundary_truncated);
        let _ = std::fs::remove_dir_all(root);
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
