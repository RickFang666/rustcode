//! Background Git blame for the active editor line (status bar + optional decoration).

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use rc_git::BlameLine;
use rc_workspace::Settings;

const DEFAULT_EDITOR_TEMPLATE: &str = "${subject}, ${authorName} (${authorDateAgo})";
const DEFAULT_STATUS_TEMPLATE: &str = "${authorName} (${authorDateAgo})";

#[derive(Debug, Clone)]
struct BlameConfig {
    editor_enabled: bool,
    status_bar_enabled: bool,
    ignore_whitespace: bool,
    editor_template: String,
    status_template: String,
    short_hash_len: usize,
}

impl BlameConfig {
    fn from_settings(settings: &Settings) -> Self {
        let extra = &settings.extra;
        let flag = |key: &str, default: bool| {
            extra
                .get(key)
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(default)
        };
        let template = |key: &str, default: &str| {
            extra
                .get(key)
                .and_then(serde_json::Value::as_str)
                .unwrap_or(default)
                .to_string()
        };
        let short_hash_len = extra
            .get("git.commitShortHashLength")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(7)
            .clamp(7, 64) as usize;
        Self {
            editor_enabled: flag("git.blame.editorDecoration.enabled", false),
            status_bar_enabled: flag("git.blame.statusBarItem.enabled", true),
            ignore_whitespace: flag("git.blame.ignoreWhitespace", false),
            editor_template: template(
                "git.blame.editorDecoration.template",
                DEFAULT_EDITOR_TEMPLATE,
            ),
            status_template: template("git.blame.statusBarItem.template", DEFAULT_STATUS_TEMPLATE),
            short_hash_len,
        }
    }

    fn needs_refresh(&self, next: &Self) -> bool {
        self.ignore_whitespace != next.ignore_whitespace
            || (!self.editor_enabled && next.editor_enabled)
            || (!self.status_bar_enabled && next.status_bar_enabled)
    }
}

struct BlameMessage {
    generation: u64,
    result: Result<Vec<BlameLine>, String>,
}

pub struct GitBlameState {
    config: BlameConfig,
    workspace: PathBuf,
    path: PathBuf,
    lines: Vec<BlameLine>,
    uncommitted: bool,
    pub loading: bool,
    pub error: Option<String>,
    receiver: Option<Receiver<BlameMessage>>,
    generation: u64,
}

impl std::fmt::Debug for GitBlameState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitBlameState")
            .field("path", &self.path)
            .field("lines", &self.lines.len())
            .field("uncommitted", &self.uncommitted)
            .field("loading", &self.loading)
            .field("editor_enabled", &self.config.editor_enabled)
            .field("status_bar_enabled", &self.config.status_bar_enabled)
            .finish_non_exhaustive()
    }
}

impl GitBlameState {
    pub fn new(workspace: PathBuf, path: PathBuf, settings: &Settings) -> Self {
        let mut state = Self {
            config: BlameConfig::from_settings(settings),
            workspace,
            path,
            lines: Vec::new(),
            uncommitted: false,
            loading: false,
            error: None,
            receiver: None,
            generation: 0,
        };
        state.refresh();
        state
    }

    pub fn editor_enabled(&self) -> bool {
        self.config.editor_enabled
    }

    pub fn status_bar_enabled(&self) -> bool {
        self.config.status_bar_enabled
    }

    fn visible(&self) -> bool {
        self.config.editor_enabled || self.config.status_bar_enabled
    }

    /// Re-read configuration after settings reload, replacing session toggles.
    pub fn configure(&mut self, settings: &Settings) {
        let next = BlameConfig::from_settings(settings);
        let refresh = self.config.needs_refresh(&next);
        let was_visible = self.visible();
        self.config = next;
        if !self.visible() {
            self.clear();
        } else if refresh || !was_visible {
            self.refresh();
        }
    }

    /// 当前文档所属工作区根。
    pub fn workspace(&self) -> &Path {
        &self.workspace
    }

    pub fn set_document(&mut self, workspace: &Path, path: &Path) {
        self.workspace = workspace.to_path_buf();
        self.path = path.to_path_buf();
        self.refresh();
    }

    pub fn toggle_editor_decoration(&mut self) -> bool {
        self.config.editor_enabled = !self.config.editor_enabled;
        if self.config.editor_enabled {
            self.refresh_if_empty();
        } else if !self.visible() {
            self.clear();
        }
        self.config.editor_enabled
    }

    pub fn toggle_status_bar_item(&mut self) -> bool {
        self.config.status_bar_enabled = !self.config.status_bar_enabled;
        if self.config.status_bar_enabled {
            self.refresh_if_empty();
        } else if !self.visible() {
            self.clear();
        }
        self.config.status_bar_enabled
    }

    fn clear(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.receiver = None;
        self.loading = false;
        self.lines.clear();
        self.uncommitted = false;
        self.error = None;
    }

    fn refresh_if_empty(&mut self) {
        if self.receiver.is_none() && self.lines.is_empty() && !self.uncommitted {
            self.refresh();
        }
    }

    /// Mark local edits as uncommitted and ignore any in-flight saved-file blame.
    pub fn is_uncommitted(&self) -> bool {
        self.uncommitted
    }

    pub fn invalidate_uncommitted(&mut self) {
        if !self.visible() {
            return;
        }
        self.generation = self.generation.wrapping_add(1);
        self.receiver = None;
        self.loading = false;
        self.lines.clear();
        self.uncommitted = true;
        self.error = None;
    }

    /// Start a background `git blame` for the active document.
    pub fn refresh(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.receiver = None;
        self.loading = false;
        self.lines.clear();
        self.uncommitted = false;
        self.error = None;
        if !self.visible()
            || self.workspace.as_os_str().is_empty()
            || self.path.as_os_str().is_empty()
            || !self.workspace.join(".git").exists()
        {
            return;
        }

        let workspace = self.workspace.clone();
        let path = self.path.clone();
        let ignore_whitespace = self.config.ignore_whitespace;
        let (sender, receiver) = mpsc::channel();
        let spawn = std::thread::Builder::new()
            .name("rc-git-blame".into())
            .spawn(move || {
                let result = run_blame(&workspace, &path, ignore_whitespace);
                let _ = sender.send(BlameMessage { generation, result });
            });
        match spawn {
            Ok(_) => {
                self.loading = true;
                self.receiver = Some(receiver);
            }
            Err(error) => {
                self.error = Some(format!("Unable to start the Git Blame thread: {error}"));
            }
        }
    }

    /// Poll the worker. Returns `true` when blame data or loading state changed.
    pub fn poll(&mut self) -> bool {
        let received = match self.receiver.as_ref() {
            Some(receiver) => receiver.try_recv(),
            None => return false,
        };
        let message = match received {
            Ok(message) => message,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => {
                self.receiver = None;
                self.loading = false;
                self.error = Some("The Git Blame thread exited unexpectedly".into());
                return true;
            }
        };
        self.receiver = None;
        self.loading = false;
        if message.generation != self.generation {
            return false;
        }
        match message.result {
            Ok(lines) => {
                self.lines = lines;
                self.uncommitted = false;
                self.error = None;
            }
            Err(error) => {
                self.lines.clear();
                self.uncommitted = false;
                self.error = Some(error);
            }
        }
        true
    }

    pub fn line_info(&self, line: u32) -> Option<&BlameLine> {
        if line == 0 {
            return None;
        }
        let info = self.lines.get((line - 1) as usize)?;
        (info.line == line).then_some(info)
    }

    fn label_for(&self, line: u32, now: i64, template: &str) -> Option<String> {
        if self.uncommitted {
            return Some("Uncommitted changes".into());
        }
        let info = self.line_info(line)?;
        if info.is_uncommitted() {
            Some("Uncommitted changes".into())
        } else {
            Some(format_blame_template(
                template,
                info,
                self.config.short_hash_len,
                now,
            ))
        }
    }

    pub fn editor_label(&self, line: u32, now: i64) -> Option<String> {
        self.config
            .editor_enabled
            .then(|| self.label_for(line, now, &self.config.editor_template))
            .flatten()
    }

    pub fn status_label(&self, line: u32, now: i64) -> Option<String> {
        self.config
            .status_bar_enabled
            .then(|| self.label_for(line, now, &self.config.status_template))
            .flatten()
    }

    pub fn tooltip(&self, line: u32) -> Option<String> {
        if self.uncommitted {
            return Some("Uncommitted changes\nSave the file to refresh Git blame".into());
        }
        let info = self.line_info(line)?;
        Some(format_blame_tooltip(info, self.config.short_hash_len))
    }
}

fn run_blame(
    workspace: &Path,
    path: &Path,
    ignore_whitespace: bool,
) -> Result<Vec<BlameLine>, String> {
    let repo = rc_git::discover_repo(workspace)
        .ok_or_else(|| "The current workspace is not a Git repository".to_string())?;
    let relative = path
        .strip_prefix(&repo)
        .map_err(|_| "The current file is not inside a Git repository root".to_string())?;
    rc_git::blame(&repo, relative, ignore_whitespace).map_err(|error| error.to_string())
}

/// Current Unix time in seconds for relative blame dates.
pub fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

/// Format one blame line using the VSCode-style `${variable}` template syntax.
pub fn format_blame_template(
    template: &str,
    info: &BlameLine,
    short_hash_len: usize,
    now_unix: i64,
) -> String {
    let short_hash: String = info.commit.chars().take(short_hash_len).collect();
    template
        .replace("${hashShort}", &short_hash)
        .replace("${hash}", &info.commit)
        .replace("${subject}", &info.summary)
        .replace("${authorName}", &info.author)
        .replace("${authorEmail}", &info.author_email)
        .replace(
            "${authorDateAgo}",
            &relative_time(info.author_time, now_unix),
        )
        .replace(
            "${authorDate}",
            &author_date(info.author_time, &info.author_tz),
        )
}

pub fn format_blame_tooltip(info: &BlameLine, short_hash_len: usize) -> String {
    if info.is_uncommitted() {
        return "Uncommitted changes\nSave the file to refresh Git blame".into();
    }
    let short_hash: String = info.commit.chars().take(short_hash_len).collect();
    format!(
        "Commit: {short_hash} ({})\nAuthor: {} <{}>\nDate: {}\nSubject: {}",
        info.commit,
        info.author,
        info.author_email,
        author_date(info.author_time, &info.author_tz),
        info.summary
    )
}

fn relative_time(timestamp: i64, now: i64) -> String {
    let seconds = now.saturating_sub(timestamp).max(0);
    if seconds < 60 {
        "Just now".into()
    } else if seconds < 3_600 {
        format!("{} minutes ago", seconds / 60)
    } else if seconds < 86_400 {
        format!("{} hours ago", seconds / 3_600)
    } else if seconds < 30 * 86_400 {
        format!("{} days ago", seconds / 86_400)
    } else if seconds < 365 * 86_400 {
        format!("{} months ago", seconds / (30 * 86_400))
    } else {
        format!("{} years ago", seconds / (365 * 86_400))
    }
}

fn author_date(timestamp: i64, timezone: &str) -> String {
    let offset = parse_timezone_offset(timezone);
    let local = timestamp.saturating_add(offset);
    let days = local.div_euclid(86_400);
    let day_seconds = local.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = day_seconds / 3_600;
    let minute = (day_seconds % 3_600) / 60;
    if timezone.is_empty() {
        format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02} UTC")
    } else {
        format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02} {timezone}")
    }
}

fn parse_timezone_offset(timezone: &str) -> i64 {
    let bytes = timezone.as_bytes();
    if bytes.len() != 5
        || !matches!(bytes[0], b'+' | b'-')
        || !bytes[1..].iter().all(u8::is_ascii_digit)
    {
        return 0;
    }
    let hours = i64::from(bytes[1] - b'0') * 10 + i64::from(bytes[2] - b'0');
    let minutes = i64::from(bytes[3] - b'0') * 10 + i64::from(bytes[4] - b'0');
    let magnitude = hours * 3_600 + minutes * 60;
    if bytes[0] == b'-' {
        -magnitude
    } else {
        magnitude
    }
}

/// Convert days since 1970-01-01 to a proleptic Gregorian calendar date.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    let year = y + i64::from(month <= 2);
    (year, month as u32, day as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_line() -> BlameLine {
        BlameLine {
            line: 2,
            original_line: 1,
            commit: "abcdef0123456789abcdef0123456789abcdef01".into(),
            author: "Alice".into(),
            author_email: "alice@example.com".into(),
            author_time: 1_700_000_000,
            author_tz: "+0800".into(),
            summary: "Fix parser".into(),
        }
    }

    #[test]
    fn parses_blame_settings_and_clamps_short_hash() {
        let settings = Settings::from_jsonc(
            r#"{
                "git.blame.editorDecoration.enabled": true,
                "git.blame.statusBarItem.enabled": false,
                "git.blame.ignoreWhitespace": true,
                "git.blame.editorDecoration.template": "${hashShort} ${subject}",
                "git.commitShortHashLength": 3
            }"#,
        )
        .unwrap();
        let config = BlameConfig::from_settings(&settings);
        assert!(config.editor_enabled);
        assert!(!config.status_bar_enabled);
        assert!(config.ignore_whitespace);
        assert_eq!(config.editor_template, "${hashShort} ${subject}");
        assert_eq!(config.short_hash_len, 7);
        assert_eq!(config.status_template, DEFAULT_STATUS_TEMPLATE);
    }

    #[test]
    fn formats_templates_relative_time_and_author_date() {
        let info = sample_line();
        let now = info.author_time + 125;
        assert_eq!(
            format_blame_template(
                "${hashShort} ${subject}, ${authorName} (${authorDateAgo})",
                &info,
                7,
                now,
            ),
            "abcdef0 Fix parser, Alice (2 minutes ago)"
        );
        assert_eq!(
            format_blame_template("${authorDate}", &info, 7, now),
            "2023-11-15 06:13 +0800"
        );
        let rendered = format_blame_template("${hash}|${authorEmail}", &info, 10, now);
        assert_eq!(rendered, format!("{}|alice@example.com", info.commit));
        assert_eq!(
            format_blame_template("${hashShort}", &info, 10, now),
            "abcdef0123"
        );
        assert_eq!(
            format_blame_template("${unknown}", &info, 7, now),
            "${unknown}"
        );
        let tooltip = format_blame_tooltip(&info, 7);
        assert!(tooltip.contains(&info.commit));
        assert!(tooltip.contains("Alice <alice@example.com>"));
        assert!(tooltip.contains("Fix parser"));
    }

    #[test]
    fn formats_uncommitted_and_empty_state() {
        let mut state = GitBlameState {
            config: BlameConfig::from_settings(&Settings::default_settings()),
            workspace: PathBuf::new(),
            path: PathBuf::new(),
            lines: Vec::new(),
            uncommitted: true,
            loading: false,
            error: None,
            receiver: None,
            generation: 0,
        };
        assert_eq!(
            state.status_label(1, 0).as_deref(),
            Some("Uncommitted changes")
        );
        assert!(state
            .tooltip(1)
            .unwrap()
            .contains("Save the file to refresh"));
        state.uncommitted = false;
        assert!(state.status_label(1, 0).is_none());
        assert!(state.toggle_editor_decoration());
        assert!(state.editor_enabled());
        assert!(!state.toggle_editor_decoration());
        assert!(!state.editor_enabled());
    }
}
