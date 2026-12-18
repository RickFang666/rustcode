//! 目录遍历：递归收集文件，应用 gitignore 与隐藏文件规则。

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::{gitignore::Gitignore, SearchError, SearchOptions};

/// 递归收集待搜索文件。
pub fn collect_files(root: &Path, opts: &SearchOptions) -> Result<Vec<PathBuf>, SearchError> {
    let start = std::time::Instant::now();
    let mut out = Vec::new();
    let mut stack: Vec<(PathBuf, Vec<Gitignore>)> = vec![(root.to_path_buf(), Vec::new())];

    while let Some((dir, mut ignores)) = stack.pop() {
        // 每级目录独立加载 gitignore，规则只作用于其子树
        let gi = Gitignore::load(&dir);
        if !gi.rules.is_empty() {
            ignores.push(gi);
        }

        let entries = match fs::read_dir(&dir) {
            Ok(e) => e,
            Err(_) => continue, // 无权限目录：跳过而不是让整个搜索失败
        };

        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name == ".git" {
                continue;
            }
            if !opts.hidden && name.starts_with('.') {
                continue;
            }

            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let is_dir = file_type.is_dir();

            let Ok(rel) = path.strip_prefix(root) else {
                continue;
            };
            if ignores.iter().any(|gi| gi.is_ignored(root, rel, is_dir)) {
                continue;
            }

            if is_dir {
                stack.push((path, ignores.clone()));
            } else if file_type.is_file() {
                out.push(path);
            }
        }
    }

    debug_assert!(start.elapsed() < Duration::from_secs(60));
    Ok(out)
}
