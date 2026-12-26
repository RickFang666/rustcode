//! 最近打开的 `.code-workspace` 工作区（用户级 JSON 持久化）。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const RECENT_WORKSPACES_FILE: &str = "recent-workspaces.json";
pub const MAX_RECENT_WORKSPACES: usize = 10;

/// 一条最近工作区记录。`path` 始终为规范化的绝对路径。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentWorkspace {
    pub path: PathBuf,
    pub name: String,
}

pub fn recent_workspaces_path() -> PathBuf {
    rc_workspace::settings::user_config_dir().join(RECENT_WORKSPACES_FILE)
}

pub fn load_recent_workspaces() -> Vec<RecentWorkspace> {
    load_recent_workspaces_from(&recent_workspaces_path())
}

/// 读取列表并过滤不存在、非 `.code-workspace`、重复项，保持最近在前。
pub fn load_recent_workspaces_from(state_path: &Path) -> Vec<RecentWorkspace> {
    let Ok(text) = std::fs::read_to_string(state_path) else {
        return Vec::new();
    };
    let entries: Vec<RecentWorkspace> = serde_json::from_str(&text).unwrap_or_default();
    sanitize_recent_workspaces(entries)
}

fn sanitize_recent_workspaces(entries: Vec<RecentWorkspace>) -> Vec<RecentWorkspace> {
    let mut seen = std::collections::BTreeSet::new();
    let mut sanitized = Vec::new();
    for mut entry in entries {
        let Ok(canonical) = std::fs::canonicalize(&entry.path) else {
            continue;
        };
        if !canonical.is_file() || !crate::workspace::is_code_workspace_file(&canonical) {
            continue;
        }
        if !seen.insert(normalized_key(&canonical)) {
            continue;
        }
        entry.path = user_facing_path(&canonical);
        if entry.name.trim().is_empty() {
            entry.name = workspace_name(&entry.path);
        }
        sanitized.push(entry);
        if sanitized.len() == MAX_RECENT_WORKSPACES {
            break;
        }
    }
    sanitized
}

/// Windows `canonicalize` returns verbatim paths such as `\\?\C:\...`;
/// store and display the ordinary drive/UNC form so users see readable paths
/// while reopening still resolves through `canonicalize`.
fn user_facing_path(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

fn normalized_key(path: &Path) -> String {
    let key = user_facing_path(path).to_string_lossy().replace('\\', "/");
    if cfg!(windows) {
        key.to_lowercase()
    } else {
        key
    }
}

fn workspace_name(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| path.display().to_string())
}

/// 把工作区文件记为最近打开（置顶、去重、最多 10 条）并原子写回。
pub fn record_recent_workspace(workspace_file: &Path) -> Result<Vec<RecentWorkspace>, String> {
    record_recent_workspace_at(&recent_workspaces_path(), workspace_file)
}

pub fn record_recent_workspace_at(
    state_path: &Path,
    workspace_file: &Path,
) -> Result<Vec<RecentWorkspace>, String> {
    if !crate::workspace::is_code_workspace_file(workspace_file) {
        return Err("Only .code-workspace files are recorded in recent workspaces".into());
    }
    let canonical = std::fs::canonicalize(workspace_file)
        .map_err(|error| format!("Unable to read the workspace file: {error}"))?;
    if !canonical.is_file() {
        return Err("The workspace path is not a file".into());
    }
    let mut entries = load_recent_workspaces_from(state_path);
    let key = normalized_key(&canonical);
    entries.retain(|entry| normalized_key(&entry.path) != key);
    entries.insert(
        0,
        RecentWorkspace {
            name: workspace_name(&canonical),
            path: user_facing_path(&canonical),
        },
    );
    entries.truncate(MAX_RECENT_WORKSPACES);
    write_recent_workspaces(state_path, &entries)?;
    Ok(entries)
}

pub fn clear_recent_workspaces() -> Result<(), String> {
    clear_recent_workspaces_at(&recent_workspaces_path())
}

pub fn clear_recent_workspaces_at(state_path: &Path) -> Result<(), String> {
    write_recent_workspaces(state_path, &[])
}

fn write_recent_workspaces(state_path: &Path, entries: &[RecentWorkspace]) -> Result<(), String> {
    if let Some(parent) = state_path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            format!("Unable to create the recent workspaces directory: {error}")
        })?;
    }
    let mut text = serde_json::to_string_pretty(entries)
        .map_err(|error| format!("Unable to serialize recent workspaces: {error}"))?;
    text.push('\n');
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let file_name = state_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| RECENT_WORKSPACES_FILE.into());
    let temp =
        state_path.with_file_name(format!(".{file_name}.tmp-{}-{unique}", std::process::id()));
    std::fs::write(&temp, text.as_bytes())
        .map_err(|error| format!("Unable to write recent workspaces: {error}"))?;
    if let Err(error) = std::fs::rename(&temp, state_path) {
        let _ = std::fs::remove_file(&temp);
        return Err(format!(
            "Unable to replace the recent workspaces list: {error}"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored_path(path: &Path) -> PathBuf {
        user_facing_path(&std::fs::canonicalize(path).unwrap())
    }

    fn temp_state(name: &str) -> (PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "rc-recent-workspaces-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let state = root.join(RECENT_WORKSPACES_FILE);
        (root, state)
    }

    #[test]
    fn record_dedupes_truncates_and_persists_most_recent_first() {
        let (root, state) = temp_state("record");
        let mut workspaces = Vec::new();
        for index in 0..12 {
            let workspace = root.join(format!("ws{index}.code-workspace"));
            std::fs::write(&workspace, r#"{"folders":[{"path":"."}]}"#).unwrap();
            workspaces.push(workspace);
        }
        for workspace in &workspaces {
            record_recent_workspace_at(&state, workspace).unwrap();
        }
        let entries = load_recent_workspaces_from(&state);
        assert_eq!(entries.len(), MAX_RECENT_WORKSPACES);
        assert_eq!(entries[0].path, stored_path(&workspaces[11]));
        assert_eq!(entries[0].name, "ws11");
        assert!(entries
            .iter()
            .all(|entry| entry.path != stored_path(&workspaces[0])));

        // Re-recording an older entry moves it to the top without duplication.
        let updated = record_recent_workspace_at(&state, &workspaces[3]).unwrap();
        assert_eq!(updated.len(), MAX_RECENT_WORKSPACES);
        assert_eq!(updated[0].path, stored_path(&workspaces[3]));
        assert_eq!(
            updated
                .iter()
                .filter(|entry| entry.path == stored_path(&workspaces[3]))
                .count(),
            1
        );

        // Missing workspaces and non-workspace files are dropped or rejected.
        std::fs::remove_file(&workspaces[4]).unwrap();
        assert!(load_recent_workspaces_from(&state)
            .iter()
            .all(|entry| !entry.path.ends_with("ws4.code-workspace")));
        let plain = root.join("notes.txt");
        std::fs::write(&plain, "x").unwrap();
        assert!(record_recent_workspace_at(&state, &plain).is_err());

        // Corrupt state degrades to an empty list instead of panicking.
        std::fs::write(&state, "{ not json").unwrap();
        assert!(load_recent_workspaces_from(&state).is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn clear_writes_empty_list_and_names_use_file_stem() {
        let (root, state) = temp_state("clear");
        let workspace = root.join("team-workspace.code-workspace");
        std::fs::write(&workspace, "{}").unwrap();
        let entries = record_recent_workspace_at(&state, &workspace).unwrap();
        assert_eq!(entries[0].name, "team-workspace");
        clear_recent_workspaces_at(&state).unwrap();
        assert!(load_recent_workspaces_from(&state).is_empty());
        assert_eq!(std::fs::read_to_string(&state).unwrap().trim(), "[]");
        let _ = std::fs::remove_dir_all(root);
    }
}
