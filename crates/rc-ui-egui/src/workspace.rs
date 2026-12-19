//! 工作区发现与 Quick Open 过滤（与窗口后端无关）。

use std::path::{Path, PathBuf};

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
}
