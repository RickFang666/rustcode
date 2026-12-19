//! 工作区搜索：自研 gitignore 感知遍历 + 并行正则匹配。
//!
//! 不依赖 `ignore` / `grep` crate，一方面避免跨平台依赖问题，另一方面
//! 把「遍历策略 + 匹配调度」掌握在自己手里，便于后续做索引与增量搜索。
//!
//! ```
//! use rc_search::{search, SearchOptions};
//! let hits = search(".", "fn main", &SearchOptions::default()).unwrap();
//! ```

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use regex::{Regex, RegexBuilder};

pub mod gitignore;
mod walker;

pub use gitignore::Gitignore;

/// 搜索选项。
#[derive(Debug, Clone)]
pub struct SearchOptions {
    /// 忽略大小写。
    pub case_insensitive: bool,
    /// 全词匹配。
    pub whole_word: bool,
    /// 最多返回多少条结果（`None` 表示不限制）。
    pub max_results: Option<usize>,
    /// 是否搜索隐藏文件（默认跳过）。
    pub hidden: bool,
    /// 是否跟随符号链接。
    pub follow_links: bool,
    /// 单个文件大小上限（字节），超过则跳过，默认 32MB。
    pub max_file_size: u64,
    /// 并行线程数，`None` 表示 CPU 核心数。
    pub threads: Option<usize>,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            case_insensitive: false,
            whole_word: false,
            max_results: None,
            hidden: false,
            follow_links: false,
            max_file_size: 32 * 1024 * 1024,
            threads: None,
        }
    }
}

/// 一条搜索命中。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    /// 文件路径。
    pub path: PathBuf,
    /// 行号（从 1 开始）。
    pub line: usize,
    /// 列号（从 1 开始，按字符计数）。
    pub column: usize,
    /// 该行内容（不含换行符）。
    pub text: String,
}

/// 枚举工作区文件（不读取内容），供 Quick Open / 文件树使用。
pub fn list_files(
    root: impl AsRef<Path>,
    opts: &SearchOptions,
) -> Result<Vec<PathBuf>, SearchError> {
    let mut files = walker::collect_files(root.as_ref(), opts)?;
    files.sort();
    Ok(files)
}

/// 搜索错误。
#[derive(Debug, thiserror::Error)]
pub enum SearchError {
    #[error("invalid regex: {0}")]
    Regex(#[from] regex::Error),
    #[error("io error: {0}")]
    Io(#[from] io::Error),
}

/// 在 `root` 下递归搜索 `pattern`。
pub fn search(
    root: impl AsRef<Path>,
    pattern: &str,
    opts: &SearchOptions,
) -> Result<Vec<SearchHit>, SearchError> {
    let root = root.as_ref();
    let pattern = if opts.whole_word {
        format!(r"\b(?:{pattern})\b")
    } else {
        pattern.to_string()
    };
    let re = RegexBuilder::new(&pattern)
        .case_insensitive(opts.case_insensitive)
        .build()?;

    let started = std::time::Instant::now();
    let files = walker::collect_files(root, opts)?;
    let hits = match_parallel(&files, &re, opts);

    let mut all: Vec<SearchHit> = hits;
    all.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then(a.line.cmp(&b.line))
            .then(a.column.cmp(&b.column))
    });
    if let Some(max) = opts.max_results {
        all.truncate(max);
    }

    // 让调用方可以感知遍历耗时（调试用）
    let _ = started.elapsed();
    Ok(all)
}

/// 并行匹配所有文件。
fn match_parallel(files: &[PathBuf], re: &Regex, opts: &SearchOptions) -> Vec<SearchHit> {
    if files.is_empty() {
        return Vec::new();
    }

    let threads = opts
        .threads
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4)
        })
        .max(1)
        .min(files.len());
    let chunk_size = files.len().div_ceil(threads);
    let hits = Mutex::new(Vec::<SearchHit>::new());
    let match_count = AtomicUsize::new(0);
    let limit = opts.max_results.unwrap_or(usize::MAX);

    std::thread::scope(|scope| {
        for chunk in files.chunks(chunk_size.max(1)) {
            let hits = &hits;
            let match_count = &match_count;
            scope.spawn(move || {
                let mut local = Vec::new();
                for path in chunk {
                    if match_count.load(Ordering::Relaxed) >= limit {
                        break;
                    }
                    match_file(path, re, opts, &mut local, match_count, limit);
                }
                if !local.is_empty() {
                    hits.lock().unwrap().extend(local);
                }
            });
        }
    });

    hits.into_inner().unwrap_or_default()
}

/// 匹配单个文件。
fn match_file(
    path: &Path,
    re: &Regex,
    opts: &SearchOptions,
    out: &mut Vec<SearchHit>,
    match_count: &AtomicUsize,
    limit: usize,
) {
    let Ok(meta) = fs::metadata(path) else { return };
    if meta.len() > opts.max_file_size {
        return;
    }
    let Ok(bytes) = fs::read(path) else { return };
    if is_binary(&bytes) {
        return;
    }

    let text = String::from_utf8_lossy(&bytes);
    for (line_idx, line) in text.lines().enumerate() {
        for m in re.find_iter(line) {
            if match_count.load(Ordering::Relaxed) >= limit {
                return;
            }
            let column = line[..m.start()].chars().count() + 1;
            out.push(SearchHit {
                path: path.to_path_buf(),
                line: line_idx + 1,
                column,
                text: line.trim_end().to_string(),
            });
            match_count.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// 前 8KB 内出现 `\0` 即认为是二进制文件。
fn is_binary(bytes: &[u8]) -> bool {
    let probe = &bytes[..bytes.len().min(8192)];
    probe.contains(&0)
}

/// 遍历耗时统计（供基准输出）。
#[derive(Debug, Clone, Default)]
pub struct WalkStats {
    pub files: usize,
    pub elapsed: Option<Duration>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_tree(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("rc-search-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src/nested")).unwrap();
        fs::write(dir.join("src/main.rs"), "fn main() {\n    let x = 1;\n}\n").unwrap();
        fs::write(
            dir.join("src/nested/lib.rs"),
            "pub fn helper() {}\nfn other() {}\n",
        )
        .unwrap();
        fs::write(dir.join("README.md"), "this file has fn inside markdown\n").unwrap();
        fs::write(dir.join(".binary"), b"abc\0def").unwrap();
        fs::write(dir.join(".gitignore"), "ignored.rs\n").unwrap();
        fs::write(dir.join("src/ignored.rs"), "fn ignored() {}\n").unwrap();
        dir
    }

    #[test]
    fn finds_matches_and_respects_gitignore() {
        let dir = temp_tree("basic");
        let hits = search(&dir, "fn main", &SearchOptions::default()).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].line, 1);
        assert_eq!(hits[0].column, 1);
        assert!(hits[0].path.ends_with("main.rs"));

        let all = search(&dir, "fn", &SearchOptions::default()).unwrap();
        assert!(all.iter().any(|h| h.path.ends_with("lib.rs")));
        assert!(
            !all.iter().any(|h| h.path.ends_with("ignored.rs")),
            "gitignore must be respected"
        );
        assert!(!all.iter().any(|h| h.path.ends_with(".binary")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn case_insensitive_and_word_boundaries() {
        let dir = temp_tree("opts");
        let ci = search(
            &dir,
            "FN MAIN",
            &SearchOptions {
                case_insensitive: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(ci.len(), 1);

        let ww = search(
            &dir,
            "mai",
            &SearchOptions {
                whole_word: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(ww.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn max_results_is_respected() {
        let dir = temp_tree("limit");
        let hits = search(
            &dir,
            "fn",
            &SearchOptions {
                max_results: Some(1),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn columns_count_chars() {
        let dir = std::env::temp_dir().join("rc-search-test-utf8");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("u.rs"), "中文 fn\n").unwrap();
        let hits = search(&dir, "fn", &SearchOptions::default()).unwrap();
        assert_eq!(hits[0].column, 4);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn nested_gitignore_can_reinclude_file() {
        let dir = temp_tree("nested-negation");
        fs::write(
            dir.join(".gitignore"),
            "*.log
",
        )
        .unwrap();
        fs::write(
            dir.join("src/.gitignore"),
            "!keep.log
",
        )
        .unwrap();
        fs::write(
            dir.join("src/drop.log"),
            "needle drop
",
        )
        .unwrap();
        fs::write(
            dir.join("src/keep.log"),
            "needle keep
",
        )
        .unwrap();

        let hits = search(&dir, "needle", &SearchOptions::default()).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].path.ends_with("keep.log"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn accepts_single_file_as_search_root() {
        let dir = temp_tree("single-file");
        let path = dir.join("src/main.rs");
        let hits = search(&path, "fn main", &SearchOptions::default()).unwrap();
        assert_eq!(hits.len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn hidden_files_are_skipped_unless_requested() {
        let dir = temp_tree("hidden");
        fs::write(dir.join(".hidden.rs"), "fn secret() {}\n").unwrap();
        assert!(search(&dir, "secret", &SearchOptions::default())
            .unwrap()
            .is_empty());
        let opts = SearchOptions {
            hidden: true,
            ..Default::default()
        };
        assert_eq!(search(&dir, "secret", &opts).unwrap().len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }
}
