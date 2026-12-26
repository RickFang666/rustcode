//! 工作区发现与 Quick Open 过滤（与窗口后端无关）。

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use serde_json::Value;

/// One folder entry from a VS Code-compatible `.code-workspace` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceFolder {
    pub name: String,
    pub path: PathBuf,
}

/// Parsed `.code-workspace` folder list. Paths are resolved relative to the
/// workspace file, canonicalized when they exist and deduplicated in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceDefinition {
    pub folders: Vec<WorkspaceFolder>,
}

pub fn is_code_workspace_file(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("code-workspace"))
}

impl WorkspaceDefinition {
    pub fn load(workspace_file: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(workspace_file).map_err(|error| {
            format!(
                "Unable to read the workspace file {}: {error}",
                workspace_file.display()
            )
        })?;
        Self::parse(&text, workspace_file)
    }

    pub fn parse(text: &str, workspace_file: &Path) -> Result<Self, String> {
        let value = rc_workspace::jsonc::parse(text)
            .map_err(|error| format!("Invalid workspace JSONC: {error}"))?;
        let object = value
            .as_object()
            .ok_or_else(|| "The workspace file root must be an object".to_string())?;
        let folders = object
            .get("folders")
            .and_then(Value::as_array)
            .ok_or_else(|| "The workspace file is missing the folders array".to_string())?;
        if folders.is_empty() {
            return Err("The folders array in the workspace file cannot be empty".into());
        }
        let workspace_file = absolutize_path(workspace_file);
        let base = workspace_file
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let mut seen = BTreeSet::new();
        let mut parsed = Vec::new();
        for (index, folder) in folders.iter().enumerate() {
            let folder = folder
                .as_object()
                .ok_or_else(|| format!("folders[{index}] must be an object"))?;
            let raw_path = folder
                .get("path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|path| !path.is_empty())
                .ok_or_else(|| format!("folders[{index}].path must be a non-empty string"))?;
            let raw = Path::new(raw_path);
            let joined = if raw.is_absolute() {
                raw.to_path_buf()
            } else {
                base.join(raw)
            };
            let absolute =
                std::fs::canonicalize(&joined).unwrap_or_else(|_| absolutize_path(&joined));
            if !seen.insert(absolute.clone()) {
                continue;
            }
            let name = folder
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    absolute
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                })
                .unwrap_or_else(|| absolute.to_string_lossy().into_owned());
            parsed.push(WorkspaceFolder {
                name,
                path: absolute,
            });
        }
        if parsed.is_empty() {
            return Err("The workspace file has no usable folders".into());
        }
        Ok(Self { folders: parsed })
    }

    /// 构造只含指定文件夹列表的工作区定义（用于添加/移除根后写回）。
    pub fn from_folders(folders: Vec<WorkspaceFolder>) -> Self {
        Self { folders }
    }

    /// 把当前 `folders` 写回 `.code-workspace` 文件：保留其它顶层键，
    /// 路径优先写为相对工作区文件所在目录的 `/` 分隔形式（跨盘符写绝对路径），
    /// 同时写入显示名。JSONC 注释与原始排版会因重新格式化而丢失。
    pub fn save(&self, workspace_file: &Path) -> Result<(), String> {
        if self.folders.is_empty() {
            return Err("A workspace needs at least one folder".into());
        }
        let workspace_file = absolutize_path(workspace_file);
        let text = std::fs::read_to_string(&workspace_file).map_err(|error| {
            format!(
                "Unable to read the workspace file {}: {error}",
                workspace_file.display()
            )
        })?;
        let mut value = rc_workspace::jsonc::parse(&text)
            .map_err(|error| format!("Invalid workspace JSONC: {error}"))?;
        let Some(object) = value.as_object_mut() else {
            return Err("The workspace file root must be an object".into());
        };
        let base = workspace_file
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let base = std::fs::canonicalize(&base).unwrap_or(base);
        let folders = self
            .folders
            .iter()
            .map(|folder| {
                let folder_path =
                    std::fs::canonicalize(&folder.path).unwrap_or_else(|_| folder.path.clone());
                let mut entry = serde_json::Map::new();
                entry.insert(
                    "path".into(),
                    Value::String(workspace_display_path(&base, &folder_path)),
                );
                if !folder.name.trim().is_empty() {
                    entry.insert("name".into(), Value::String(folder.name.clone()));
                }
                Value::Object(entry)
            })
            .collect::<Vec<_>>();
        object.insert("folders".into(), Value::Array(folders));
        let mut rendered = serde_json::to_string_pretty(&value)
            .map_err(|error| format!("Unable to serialize the workspace file: {error}"))?;
        rendered.push('\n');
        // Round-trip before replacing the file so a bad rewrite can never
        // clobber a working workspace definition.
        Self::parse(&rendered, &workspace_file)?;
        let file_name = workspace_file
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "workspace.code-workspace".into());
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let temp = workspace_file.with_file_name(format!(
            ".{file_name}.rustcode-save-{}-{unique}.tmp",
            std::process::id()
        ));
        std::fs::write(&temp, rendered.as_bytes())
            .map_err(|error| format!("Unable to write the temporary workspace file: {error}"))?;
        if let Err(error) = std::fs::rename(&temp, &workspace_file) {
            let _ = std::fs::remove_file(&temp);
            return Err(format!("Unable to replace the workspace file: {error}"));
        }
        Ok(())
    }
}

/// 计算写入 `.code-workspace` 的路径文本：优先相对工作区文件所在目录，
/// 跨盘符或无法比较前缀时回退为去掉 Windows verbatim 前缀的绝对路径。
fn workspace_display_path(base: &Path, target: &Path) -> String {
    if let Some(relative) = relative_path_between(base, target) {
        return relative.to_string_lossy().replace('\\', "/");
    }
    let raw = target.to_string_lossy().replace('\\', "/");
    raw.strip_prefix("//?/").unwrap_or(&raw).to_string()
}

fn relative_path_between(base: &Path, target: &Path) -> Option<PathBuf> {
    let base_components: Vec<Component> = base.components().collect();
    let target_components: Vec<Component> = target.components().collect();
    let base_prefix = base_components
        .first()
        .filter(|component| matches!(component, Component::Prefix(_)));
    let target_prefix = target_components
        .first()
        .filter(|component| matches!(component, Component::Prefix(_)));
    if !same_prefix(base_prefix, target_prefix) {
        return None;
    }
    let mut common = 0usize;
    while common < base_components.len()
        && common < target_components.len()
        && same_component(&base_components[common], &target_components[common])
    {
        common += 1;
    }
    let mut relative = PathBuf::new();
    for component in &base_components[common..] {
        if matches!(component, Component::Normal(_)) {
            relative.push("..");
        }
    }
    for component in &target_components[common..] {
        relative.push(component.as_os_str());
    }
    if relative.as_os_str().is_empty() {
        relative.push(".");
    }
    Some(relative)
}

fn same_prefix(left: Option<&Component>, right: Option<&Component>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => prefix_text(left).eq_ignore_ascii_case(&prefix_text(right)),
        _ => false,
    }
}

fn prefix_text(component: &Component) -> String {
    component.as_os_str().to_string_lossy().into_owned()
}

fn same_component(left: &Component, right: &Component) -> bool {
    match (left, right) {
        (Component::Prefix(left), Component::Prefix(right)) => left
            .as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(&right.as_os_str().to_string_lossy()),
        (Component::RootDir, Component::RootDir) => true,
        (Component::CurDir, Component::CurDir) => true,
        (Component::ParentDir, Component::ParentDir) => true,
        (Component::Normal(_), Component::Normal(_)) => {
            if cfg!(windows) {
                left.as_os_str()
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&right.as_os_str().to_string_lossy())
            } else {
                left.as_os_str() == right.as_os_str()
            }
        }
        _ => false,
    }
}

fn absolutize_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    }
}

/// 从打开的文件或目录向上查找 git 根目录；找不到时返回起始目录。
pub fn discover_workspace_root(initial: &Path) -> PathBuf {
    let absolute = if initial.is_absolute() {
        initial.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(initial)
    };
    let absolute = std::fs::canonicalize(&absolute).unwrap_or(absolute);
    let start = if absolute.is_dir() {
        absolute
    } else {
        absolute.parent().map(Path::to_path_buf).unwrap_or(absolute)
    };

    for ancestor in start.ancestors() {
        if ancestor.join(".git").exists() {
            return ancestor.to_path_buf();
        }
    }
    start
}

/// 把工作区路径显示为相对路径。
pub fn relative_display(path: &Path, root: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

/// Quick Open 过滤：按相对路径做不区分大小写的子序列匹配，短路径优先。
pub fn filter_files(query: &str, files: &[PathBuf], root: &Path) -> Vec<PathBuf> {
    let query = query.trim().to_lowercase();
    let mut scored: Vec<(usize, String, PathBuf)> = files
        .iter()
        .filter_map(|path| {
            let display = relative_display(path, root);
            let haystack = display.to_lowercase();
            let score = if query.is_empty() {
                Some(0)
            } else {
                fuzzy_score(&haystack, &query)
            }?;
            Some((score, display, path.clone()))
        })
        .collect();

    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    scored
        .into_iter()
        .take(200)
        .map(|(_, _, path)| path)
        .collect()
}

/// 子序列匹配的粗略评分：连续命中、文件名命中和更短路径得分更高。
fn fuzzy_score(haystack: &str, needle: &str) -> Option<usize> {
    let mut positions = Vec::new();
    let mut search_from = 0usize;
    for ch in needle.chars() {
        let relative = haystack[search_from..].find(ch)?;
        let position = search_from + relative;
        positions.push(position);
        search_from = position + ch.len_utf8();
    }

    let gaps: usize = positions
        .windows(2)
        .map(|pair| pair[1].saturating_sub(pair[0] + 1))
        .sum();
    let base_name = haystack.rsplit('/').next().unwrap_or(haystack);
    let base_penalty = if base_name.contains(needle) { 0 } else { 200 };
    Some(positions[0] + gaps * 8 + haystack.len() / 4 + base_penalty)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_git_ancestor() {
        let dir = std::env::temp_dir().join(format!("rc-workspace-root-{}", std::process::id()));
        let nested = dir.join("a/b");
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("file.rs"), "fn main() {}").unwrap();
        let root = discover_workspace_root(&nested.join("file.rs"));
        assert_eq!(root, std::fs::canonicalize(&dir).unwrap());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn fuzzy_filter_prefers_basename_and_subsequence() {
        let root = Path::new("/repo");
        let files = vec![
            root.join("src/main.rs"),
            root.join("README.md"),
            root.join("crates/rc-core/src/buffer.rs"),
        ];
        let hits = filter_files("buf", &files, root);
        assert_eq!(hits[0], root.join("crates/rc-core/src/buffer.rs"));
        let hits = filter_files("mrs", &files, root);
        assert_eq!(hits[0], root.join("src/main.rs"));
        assert!(filter_files("zzz", &files, root).is_empty());
    }
    #[test]
    fn workspace_definition_parses_jsonc_relative_paths_names_and_dedupes() {
        let root = std::env::temp_dir().join(format!("rc-workspace-def-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::create_dir_all(root.join("project-a")).unwrap();
        std::fs::create_dir_all(root.join("project-b")).unwrap();
        let workspace_file = root.join("config/demo.code-workspace");
        let text = r#"{
            // shared multi-root workspace
            "folders": [
                { "path": "../project-a" },
                { "path": "../project-b", "name": "Backend" },
                { "path": "../project-a" },
            ],
        }"#;
        let definition = WorkspaceDefinition::parse(text, &workspace_file).unwrap();
        assert_eq!(definition.folders.len(), 2);
        assert_eq!(definition.folders[0].name, "project-a");
        assert_eq!(
            definition.folders[0].path,
            std::fs::canonicalize(root.join("project-a")).unwrap()
        );
        assert_eq!(definition.folders[1].name, "Backend");
        assert_eq!(
            definition.folders[1].path,
            std::fs::canonicalize(root.join("project-b")).unwrap()
        );
        assert!(is_code_workspace_file(&workspace_file));
        assert!(!is_code_workspace_file(Path::new("main.rs")));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn workspace_definition_reports_missing_or_malformed_folders() {
        let file = Path::new("/tmp/demo.code-workspace");
        assert!(WorkspaceDefinition::parse("{}", file)
            .unwrap_err()
            .contains("folders"));
        assert!(WorkspaceDefinition::parse(r#"{"folders":[]}"#, file)
            .unwrap_err()
            .contains("cannot be empty"));
        assert!(
            WorkspaceDefinition::parse(r#"{"folders":[{"name":"x"}]}"#, file)
                .unwrap_err()
                .contains("folders[0].path")
        );
        assert!(WorkspaceDefinition::parse("{ bad", file)
            .unwrap_err()
            .contains("JSONC"));
    }

    #[test]
    fn workspace_definition_save_round_trips_folders_and_preserves_other_keys() {
        let root = std::env::temp_dir().join(format!(
            "rc-workspace-save-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::create_dir_all(root.join("project-a")).unwrap();
        std::fs::create_dir_all(root.join("apps/project-b")).unwrap();
        let workspace_file = root.join("config/demo.code-workspace");
        let original = r#"{
            "folders": [{ "path": "../project-a" }],
            "settings": { "editor.tabSize": 2 },
            "launch": true
        }"#;
        std::fs::write(&workspace_file, original).unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        let workspace_file = root.join("config/demo.code-workspace");
        let project_a = root.join("project-a");
        let project_b = root.join("apps/project-b");

        let mut definition = WorkspaceDefinition::load(&workspace_file).unwrap();
        definition.folders.push(WorkspaceFolder {
            name: "Web App".into(),
            path: project_b.clone(),
        });
        definition.save(&workspace_file).unwrap();

        let text = std::fs::read_to_string(&workspace_file).unwrap();
        let value = rc_workspace::jsonc::parse(&text).unwrap();
        assert_eq!(value["settings"]["editor.tabSize"], 2);
        assert_eq!(value["launch"], true);
        assert_eq!(value["folders"][0]["path"], "../project-a");
        assert_eq!(value["folders"][1]["path"], "../apps/project-b");
        assert_eq!(value["folders"][1]["name"], "Web App");

        let reloaded = WorkspaceDefinition::load(&workspace_file).unwrap();
        assert_eq!(reloaded.folders.len(), 2);
        assert_eq!(reloaded.folders[0].path, project_a);
        assert_eq!(reloaded.folders[0].name, "project-a");
        assert_eq!(reloaded.folders[1].path, project_b);
        assert_eq!(reloaded.folders[1].name, "Web App");
        let leftovers: Vec<_> = std::fs::read_dir(root.join("config"))
            .unwrap()
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .contains("rustcode-save")
            })
            .collect();
        assert!(leftovers.is_empty(), "temporary save files must be cleaned");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn workspace_definition_save_rejects_empty_folder_list_and_bad_json() {
        let root =
            std::env::temp_dir().join(format!("rc-workspace-save-bad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let workspace_file = root.join("demo.code-workspace");
        std::fs::write(&workspace_file, "{ not json").unwrap();
        let invalid = WorkspaceDefinition {
            folders: vec![WorkspaceFolder {
                name: "x".into(),
                path: root.clone(),
            }],
        };
        assert!(invalid.save(&workspace_file).is_err());
        assert_eq!(
            std::fs::read_to_string(&workspace_file).unwrap(),
            "{ not json"
        );
        assert!(WorkspaceDefinition::from_folders(Vec::new())
            .save(&workspace_file)
            .unwrap_err()
            .contains("needs at least one folder"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn workspace_relative_display_handles_siblings_nested_and_other_drives() {
        let base = Path::new("C:/repo/config");
        assert_eq!(
            workspace_display_path(base, Path::new("C:/repo/apps/web")),
            "../apps/web"
        );
        assert_eq!(
            workspace_display_path(base, Path::new("C:/repo/config/sub")),
            "sub"
        );
        assert_eq!(workspace_display_path(base, base), ".");
        #[cfg(windows)]
        {
            assert!(relative_path_between(base, Path::new("D:/other")).is_none());
            assert_eq!(
                workspace_display_path(base, Path::new("D:/other")),
                "D:/other"
            );
        }
    }
}
