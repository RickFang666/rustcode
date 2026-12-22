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
pub mod glob;
mod walker;

pub use gitignore::Gitignore;
pub use glob::GlobFilter;

/// 搜索选项。
#[derive(Debug, Clone)]
pub struct SearchOptions {
    /// 忽略大小写。
    pub case_insensitive: bool,
    /// 全词匹配。
    pub whole_word: bool,
    /// 把查询当作字面量（默认 true）；false 时按正则表达式解释。
    pub literal: bool,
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
    /// 只搜索匹配这些 glob 的文件（空表示不限制）；支持 `!` 反选、`{a,b}`、`**`。
    pub include: Vec<String>,
    /// 排除匹配这些 glob 的文件/目录；`!` 可重新包含，存在反选时不整目录剪枝。
    pub exclude: Vec<String>,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            case_insensitive: false,
            whole_word: false,
            literal: true,
            max_results: None,
            hidden: false,
            follow_links: false,
            max_file_size: 32 * 1024 * 1024,
            threads: None,
            include: Vec::new(),
            exclude: Vec::new(),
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
    /// 匹配起点（整个文件内的字符偏移）。
    pub start_char: usize,
    /// 匹配终点（字符偏移，开区间）。
    pub end_char: usize,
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
    #[error("invalid glob: {0}")]
    Glob(String),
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
    let raw = if opts.literal {
        regex::escape(pattern)
    } else {
        pattern.to_string()
    };
    let pattern = if opts.whole_word {
        format!(r"\b(?:{raw})\b")
    } else {
        raw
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
    // 只搜索合法 UTF-8，避免 lossy 转换后偏移与磁盘内容不一致。
    let Ok(text) = String::from_utf8(bytes) else {
        return;
    };

    let mut line_start_char = 0usize;
    for (line_idx, segment) in text.split_inclusive('\n').enumerate() {
        let line = segment
            .strip_suffix('\n')
            .unwrap_or(segment)
            .strip_suffix('\r')
            .unwrap_or_else(|| segment.strip_suffix('\n').unwrap_or(segment));
        for m in re.find_iter(line) {
            if match_count.load(Ordering::Relaxed) >= limit {
                return;
            }
            let column_chars = line[..m.start()].chars().count();
            let match_chars = line[m.start()..m.end()].chars().count();
            out.push(SearchHit {
                path: path.to_path_buf(),
                line: line_idx + 1,
                column: column_chars + 1,
                text: line.trim_end().to_string(),
                start_char: line_start_char + column_chars,
                end_char: line_start_char + column_chars + match_chars,
            });
            match_count.fetch_add(1, Ordering::Relaxed);
        }
        line_start_char += segment.chars().count();
    }
}

/// 用同一替换文本改写命中所在的 UTF-8 文件，返回被修改的文件列表。
///
/// 每个文件采用临时文件 + rename；同文件内按倒序替换字符区间。
pub fn replace_hits(hits: &[SearchHit], replacement: &str) -> Result<Vec<PathBuf>, SearchError> {
    use std::collections::BTreeMap;

    let mut by_file: BTreeMap<&Path, Vec<&SearchHit>> = BTreeMap::new();
    for hit in hits {
        by_file.entry(hit.path.as_path()).or_default().push(hit);
    }

    let mut changed = Vec::with_capacity(by_file.len());
    for (path, mut file_hits) in by_file {
        let bytes = fs::read(path)?;
        let text =
            String::from_utf8(bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let mut boundaries: Vec<usize> = text.char_indices().map(|(byte, _)| byte).collect();
        boundaries.push(text.len());
        if boundaries.len() <= 1 {
            continue;
        }

        file_hits.sort_by_key(|hit| std::cmp::Reverse(hit.start_char));
        let mut updated = text;
        for hit in file_hits {
            let Some(&start) = boundaries.get(hit.start_char) else {
                continue;
            };
            let Some(&end) = boundaries.get(hit.end_char) else {
                continue;
            };
            if start <= end && end <= updated.len() {
                updated.replace_range(start..end, replacement);
            }
        }

        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("untitled");
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let temp = path.with_file_name(format!(
            ".{file_name}.rustcode-replace-{}-{unique}.tmp",
            std::process::id()
        ));
        fs::write(&temp, updated.as_bytes())?;
        if let Err(error) = fs::rename(&temp, path) {
            let _ = fs::remove_file(&temp);
            return Err(error.into());
        }
        changed.push(path.to_path_buf());
    }
    Ok(changed)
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
    fn literal_search_handles_regex_metacharacters() {
        let dir = temp_tree("literal");
        fs::write(dir.join("meta.txt"), "a (b) [c]\n").unwrap();
        let hits = search(&dir, "(b)", &SearchOptions::default()).unwrap();
        assert_eq!(hits.len(), 1);
        let hits = search(&dir, "(b", &SearchOptions::default()).unwrap();
        assert_eq!(hits.len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn hits_carry_character_offsets_and_can_replace() {
        let dir = temp_tree("replace");
        let path = dir.join("replace.txt");
        fs::write(&path, "中文 needle\nneedle again\n").unwrap();
        let hits = search(&dir, "needle", &SearchOptions::default()).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].start_char, 3);
        assert_eq!(hits[0].end_char, 9);
        let changed = replace_hits(&hits, "X").unwrap();
        assert_eq!(changed, vec![path.clone()]);
        assert_eq!(fs::read_to_string(&path).unwrap(), "中文 X\nX again\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn include_and_exclude_globs_filter_search_and_listing() {
        let dir = temp_tree("globs");
        fs::create_dir_all(dir.join("vendor/pkg")).unwrap();
        fs::create_dir_all(dir.join("src/generated")).unwrap();
        fs::write(dir.join("vendor/pkg/lib.rs"), "fn needle() {}\n").unwrap();
        fs::write(dir.join("src/generated/schema.rs"), "fn needle() {}\n").unwrap();
        fs::write(dir.join("src/main.rs"), "fn needle() {}\n").unwrap();
        fs::write(dir.join("src/notes.md"), "needle\n").unwrap();

        let excluded = SearchOptions {
            exclude: vec!["vendor".into(), "target".into(), "*.md".into()],
            ..Default::default()
        };
        let hits = search(&dir, "needle", &excluded).unwrap();
        let paths: Vec<String> = hits
            .iter()
            .map(|hit| {
                hit.path
                    .strip_prefix(&dir)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        assert_eq!(paths, vec!["src/generated/schema.rs", "src/main.rs"]);

        let included = SearchOptions {
            include: vec!["src/**/*.rs".into(), "!src/generated/**".into()],
            ..Default::default()
        };
        let hits = search(&dir, "needle", &included).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].path.ends_with("src/main.rs"));

        // list_files ignores file contents, so it keeps every matching source
        // file (main.rs and nested/lib.rs) while still applying both globs.
        let listed = list_files(&dir, &included).unwrap();
        assert_eq!(listed.len(), 2);
        assert!(listed.iter().any(|path| path.ends_with("src/main.rs")));
        assert!(listed
            .iter()
            .any(|path| path.ends_with("src/nested/lib.rs")));
        assert!(!listed.iter().any(|path| path.ends_with("schema.rs")));
        assert!(!listed.iter().any(|path| path.ends_with("README.md")));

        let bad = SearchOptions {
            exclude: vec!["{broken".into()],
            ..Default::default()
        };
        let error = search(&dir, "needle", &bad).unwrap_err();
        assert!(matches!(error, SearchError::Glob(_)), "{error}");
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
