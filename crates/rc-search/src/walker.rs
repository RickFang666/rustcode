//! 目录遍历：递归收集文件，应用 gitignore 与隐藏文件规则。

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::{gitignore::Gitignore, glob::GlobFilter, SearchError, SearchOptions};

/// 递归收集待搜索文件。
pub fn collect_files(root: &Path, opts: &SearchOptions) -> Result<Vec<PathBuf>, SearchError> {
    let start = std::time::Instant::now();
    if root.is_file() {
        // 显式指定单文件时不套用目录的 ignore 规则，与 ripgrep 行为一致。
        return Ok(vec![root.to_path_buf()]);
    }
    if !root.exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("search root does not exist: {}", root.display()),
        )
        .into());
    }

    let filter = GlobFilter::new(&opts.include, &opts.exclude).map_err(SearchError::Glob)?;
    let mut out = Vec::new();
    let mut visited = HashSet::new();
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
            let is_dir = if file_type.is_symlink() && opts.follow_links {
                fs::metadata(&path).map(|m| m.is_dir()).unwrap_or(false)
            } else {
                file_type.is_dir()
            };
            let is_file = if file_type.is_symlink() && opts.follow_links {
                fs::metadata(&path).map(|m| m.is_file()).unwrap_or(false)
            } else {
                file_type.is_file()
            };

            let Ok(rel) = path.strip_prefix(root) else {
                continue;
            };
            let rel_glob = rel.to_string_lossy().replace('\\', "/");
            if is_dir && filter.excludes_directory(&rel_glob) {
                continue;
            }
            let mut ignored = false;
            // 规则按目录层级依次生效；子目录的反选可以覆盖父目录的忽略规则。
            for gi in &ignores {
                if let Some(decision) = gi.match_decision(root, rel, is_dir) {
                    ignored = decision;
                }
            }
            if ignored {
                continue;
            }

            if is_dir {
                let canonical = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                if visited.insert(canonical) {
                    stack.push((path, ignores.clone()));
                }
            } else if is_file {
                if !filter.allows(&rel_glob) {
                    continue;
                }
                out.push(path);
            }
        }
    }

    debug_assert!(start.elapsed() < Duration::from_secs(60));
    Ok(out)
}
