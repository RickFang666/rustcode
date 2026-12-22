//! Workspace session layout persistence (open editors and split state).
//!
//! Stored in the user config directory as `workspace-state.json`, keyed by the
//! canonical workspace root (or by the `.code-workspace` manifest path for
//! multi-root workspaces). Missing or invalid files are ignored so a damaged
//! session file can never prevent the editor from starting.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const WORKSPACE_STATE_FILE: &str = "workspace-state.json";
const STATE_VERSION: u32 = 1;
const MAX_REMEMBERED_WORKSPACES: usize = 128;

fn default_split_ratio() -> f32 {
    0.5
}

fn default_state_version() -> u32 {
    STATE_VERSION
}

/// Tabs and active index of one editor group, in physical left/right order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupLayout {
    #[serde(default)]
    pub paths: Vec<PathBuf>,
    #[serde(default)]
    pub active: usize,
}

/// Persisted layout for one workspace: split state, ratio, focused group and
/// the tabs of both physical groups.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceLayout {
    #[serde(default)]
    pub split: bool,
    #[serde(default = "default_split_ratio")]
    pub split_ratio: f32,
    /// `"left"` or `"right"`; unknown values fall back to the left group.
    #[serde(default)]
    pub active_group: String,
    #[serde(default)]
    pub left: GroupLayout,
    #[serde(default)]
    pub right: GroupLayout,
}

impl Default for WorkspaceLayout {
    fn default() -> Self {
        Self {
            split: false,
            split_ratio: default_split_ratio(),
            active_group: "left".into(),
            left: GroupLayout::default(),
            right: GroupLayout::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct WorkspaceStateFile {
    #[serde(default = "default_state_version")]
    version: u32,
    #[serde(default)]
    workspaces: BTreeMap<String, WorkspaceLayout>,
}

impl Default for WorkspaceStateFile {
    fn default() -> Self {
        Self {
            version: STATE_VERSION,
            workspaces: BTreeMap::new(),
        }
    }
}

/// Stable key for a workspace root: canonical path when available.
pub fn workspace_key(root: &Path) -> String {
    std::fs::canonicalize(root)
        .unwrap_or_else(|_| root.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

fn read_state_file(path: &Path) -> WorkspaceStateFile {
    let Ok(text) = std::fs::read_to_string(path) else {
        return WorkspaceStateFile::default();
    };
    serde_json::from_str::<WorkspaceStateFile>(&text).unwrap_or_default()
}

/// Load the persisted layout for `root`, or `None` when absent or invalid.
pub fn load_workspace_layout(state_path: &Path, root: &Path) -> Option<WorkspaceLayout> {
    read_state_file(state_path)
        .workspaces
        .get(&workspace_key(root))
        .cloned()
}

/// Insert or replace one workspace layout while preserving other workspaces.
pub fn store_workspace_layout(
    state_path: &Path,
    root: &Path,
    layout: &WorkspaceLayout,
) -> Result<(), String> {
    let mut file = read_state_file(state_path);
    file.version = STATE_VERSION;
    let key = workspace_key(root);
    file.workspaces.insert(key.clone(), layout.clone());
    while file.workspaces.len() > MAX_REMEMBERED_WORKSPACES {
        // BTreeMap order is lexicographic; dropping the lexicographically first
        // other entry keeps the file bounded without storing timestamps.
        let Some(first) = file.workspaces.keys().next().cloned() else {
            break;
        };
        if first == key {
            let Some(second) = file.workspaces.keys().nth(1).cloned() else {
                break;
            };
            file.workspaces.remove(&second);
        } else {
            file.workspaces.remove(&first);
        }
    }
    if let Some(parent) = state_path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let text = serde_json::to_string_pretty(&file).map_err(|error| error.to_string())?;
    std::fs::write(state_path, text).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "rc-layout-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("ws-a")).unwrap();
        std::fs::create_dir_all(root.join("ws-b")).unwrap();
        root
    }

    #[test]
    fn stores_and_loads_layouts_per_workspace() {
        let root = temp_root("roundtrip");
        let state = root.join("state/workspace-state.json");
        let ws_a = root.join("ws-a");
        let ws_b = root.join("ws-b");
        let layout_a = WorkspaceLayout {
            split: true,
            split_ratio: 0.62,
            active_group: "right".into(),
            left: GroupLayout {
                paths: vec![ws_a.join("a.rs"), ws_a.join("b.rs")],
                active: 1,
            },
            right: GroupLayout {
                paths: vec![ws_a.join("c.rs")],
                active: 0,
            },
        };
        let layout_b = WorkspaceLayout {
            split: false,
            split_ratio: 0.4,
            active_group: "left".into(),
            left: GroupLayout {
                paths: vec![ws_b.join("only.rs")],
                active: 0,
            },
            right: GroupLayout::default(),
        };
        store_workspace_layout(&state, &ws_a, &layout_a).unwrap();
        store_workspace_layout(&state, &ws_b, &layout_b).unwrap();
        assert_eq!(load_workspace_layout(&state, &ws_a), Some(layout_a));
        assert_eq!(load_workspace_layout(&state, &ws_b), Some(layout_b));
        assert!(load_workspace_layout(&state, &root.join("missing")).is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn corrupt_or_missing_state_is_ignored_and_rewritten() {
        let root = temp_root("corrupt");
        let state = root.join("workspace-state.json");
        assert!(load_workspace_layout(&state, &root.join("ws-a")).is_none());
        std::fs::write(&state, "{ not valid json").unwrap();
        assert!(load_workspace_layout(&state, &root.join("ws-a")).is_none());

        let layout = WorkspaceLayout::default();
        store_workspace_layout(&state, &root.join("ws-a"), &layout).unwrap();
        assert_eq!(
            load_workspace_layout(&state, &root.join("ws-a")),
            Some(layout)
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
