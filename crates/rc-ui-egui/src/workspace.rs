//! 工作区发现与 Quick Open 过滤（与窗口后端无关）。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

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
        let text = std::fs::read_to_string(workspace_file)
            .map_err(|error| format!("无法读取工作区文件 {}: {error}", workspace_file.display()))?;
        Self::parse(&text, workspace_file)
    }

    pub fn parse(text: &str, workspace_file: &Path) -> Result<Self, String> {
        let value = rc_workspace::jsonc::parse(text)
            .map_err(|error| format!("工作区 JSONC 无效: {error}"))?;
        let object = value
            .as_object()
            .ok_or_else(|| "工作区文件根必须是对象".to_string())?;
        let folders = object
            .get("folders")
            .and_then(Value::as_array)
            .ok_or_else(|| "工作区文件缺少 folders 数组".to_string())?;
        if folders.is_empty() {
            return Err("工作区文件的 folders 数组不能为空".into());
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
                .ok_or_else(|| format!("folders[{index}] 必须是对象"))?;
            let raw_path = folder
                .get("path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|path| !path.is_empty())
                .ok_or_else(|| format!("folders[{index}].path 必须是非空字符串"))?;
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
            return Err("工作区文件没有可用文件夹".into());
        }
        Ok(Self { folders: parsed })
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
            .contains("不能为空"));
        assert!(
            WorkspaceDefinition::parse(r#"{"folders":[{"name":"x"}]}"#, file)
                .unwrap_err()
                .contains("folders[0].path")
        );
        assert!(WorkspaceDefinition::parse("{ bad", file)
            .unwrap_err()
            .contains("JSONC"));
    }
}
