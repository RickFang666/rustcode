//! 工作区搜索/替换的后台状态（不阻塞 UI 线程）。

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use rc_search::{replace_hits_with, search, ReplaceOptions, SearchHit, SearchOptions};

struct SearchResponse {
    generation: u64,
    result: Result<Vec<SearchHit>, String>,
}

/// 全局搜索状态。
pub struct WorkspaceSearchState {
    pub query: String,
    pub replacement: String,
    pub case_insensitive: bool,
    pub whole_word: bool,
    /// 全部替换时按匹配文本大小写风格转换替换结果（全大写/首字母大写）。
    pub preserve_case: bool,
    /// 把查询当作正则表达式（默认字面量搜索）。
    pub use_regex: bool,
    /// 以逗号分隔的包含 glob（如 `*.rs, src/**`）。
    pub include: String,
    /// 以逗号分隔的排除 glob（如 `**/node_modules/**, !keep.log`）。
    pub exclude: String,
    pub replace_visible: bool,
    /// 是否展开 VS Code 风格的“搜索详细信息”（包含/排除输入框）。
    pub details_visible: bool,
    pub results: Vec<SearchHit>,
    pub error: Option<String>,
    pub searching: bool,
    pub truncated: bool,
    pub request_focus: bool,
    generation: u64,
    sender: Sender<SearchResponse>,
    receiver: Receiver<SearchResponse>,
    max_results: usize,
}

impl Default for WorkspaceSearchState {
    fn default() -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            query: String::new(),
            replacement: String::new(),
            case_insensitive: false,
            whole_word: false,
            preserve_case: false,
            use_regex: false,
            include: String::new(),
            exclude: String::new(),
            replace_visible: false,
            details_visible: false,
            results: Vec::new(),
            error: None,
            searching: false,
            truncated: false,
            request_focus: false,
            generation: 0,
            sender,
            receiver,
            max_results: 1000,
        }
    }
}

impl std::fmt::Debug for WorkspaceSearchState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspaceSearchState")
            .field("query", &self.query)
            .field("results", &self.results.len())
            .field("searching", &self.searching)
            .finish_non_exhaustive()
    }
}

impl WorkspaceSearchState {
    pub fn open(&mut self, replace: bool) {
        self.replace_visible = replace;
        self.request_focus = true;
    }

    /// 启动后台搜索；旧请求结果会因 generation 不匹配被丢弃。
    pub fn start(&mut self, root: &Path) {
        self.start_roots(&[root.to_path_buf()]);
    }

    /// Search one or more workspace roots with the legacy regex `\b`
    /// whole-word boundary; callers that need VS Code semantics should use
    /// [`Self::start_roots_with_word_separators`].
    pub fn start_roots(&mut self, roots: &[PathBuf]) {
        self.start_roots_with_word_separators(roots, None);
    }

    /// Search one or more workspace roots in background, merging hits in root
    /// order and applying the same generation/cancellation semantics.
    /// `word_separators` is forwarded only when `whole_word` is enabled.
    pub fn start_roots_with_word_separators(
        &mut self,
        roots: &[PathBuf],
        word_separators: Option<&str>,
    ) {
        self.generation += 1;
        self.error = None;
        self.truncated = false;
        if self.query.trim().is_empty() || roots.is_empty() {
            self.results.clear();
            self.searching = false;
            return;
        }
        let generation = self.generation;
        let roots = roots.to_vec();
        let query = self.query.clone();
        let sender = self.sender.clone();
        let max_results = self.max_results;
        let options = SearchOptions {
            case_insensitive: self.case_insensitive,
            whole_word: self.whole_word,
            word_separators: if self.whole_word {
                word_separators.map(str::to_string)
            } else {
                None
            },
            literal: !self.use_regex,
            include: split_glob_list(&self.include),
            exclude: split_glob_list(&self.exclude),
            max_results: Some(max_results + 1),
            ..Default::default()
        };
        self.searching = true;
        std::thread::spawn(move || {
            let mut combined = Vec::new();
            let mut failure = None;
            for root in roots {
                match search(&root, &query, &options) {
                    Ok(mut hits) => {
                        combined.append(&mut hits);
                        if combined.len() > max_results {
                            combined.truncate(max_results + 1);
                            break;
                        }
                    }
                    Err(error) => {
                        failure = Some(error.to_string());
                        break;
                    }
                }
            }
            let result = match failure {
                Some(error) => Err(error),
                None => Ok(combined),
            };
            let _ = sender.send(SearchResponse { generation, result });
        });
    }

    /// 非阻塞收集后台结果，返回状态是否发生变化。
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Ok(response) = self.receiver.try_recv() {
            if response.generation != self.generation {
                continue;
            }
            self.searching = false;
            changed = true;
            match response.result {
                Ok(mut results) => {
                    self.truncated = results.len() > self.max_results;
                    results.truncate(self.max_results);
                    self.results = results;
                    self.error = None;
                }
                Err(error) => {
                    self.results.clear();
                    self.error = Some(error);
                }
            }
        }
        changed
    }

    /// 阻塞等待当前 generation 的结果（测试和基准使用）。
    pub fn wait_for_results(&mut self, timeout: Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            if self.poll() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    /// 替换全部当前结果；调用方需先保证打开文档没有未保存修改。
    pub fn replace_all(&mut self) -> Result<Vec<PathBuf>, String> {
        if self.results.is_empty() {
            return Ok(Vec::new());
        }
        let options = ReplaceOptions {
            replacement: &self.replacement,
            preserve_case: self.preserve_case,
        };
        replace_hits_with(&self.results, options).map_err(|error| error.to_string())
    }
}

/// 拆分以逗号分隔的 glob 列表；花括号/方括号内的逗号不拆分（如 `*.{rs,toml}`）。
pub fn split_glob_list(input: &str) -> Vec<String> {
    let mut patterns = Vec::new();
    let mut current = String::new();
    let mut brace_depth = 0usize;
    let mut bracket_depth = 0usize;
    for ch in input.chars() {
        match ch {
            '{' => {
                brace_depth += 1;
                current.push(ch);
            }
            '}' => {
                brace_depth = brace_depth.saturating_sub(1);
                current.push(ch);
            }
            '[' => {
                bracket_depth += 1;
                current.push(ch);
            }
            ']' => {
                bracket_depth = bracket_depth.saturating_sub(1);
                current.push(ch);
            }
            ',' if brace_depth == 0 && bracket_depth == 0 => {
                let trimmed = current.trim();
                if !trimmed.is_empty() {
                    patterns.push(trimmed.to_string());
                }
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    let trimmed = current.trim();
    if !trimmed.is_empty() {
        patterns.push(trimmed.to_string());
    }
    patterns
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_glob_list_respects_braces_and_trims_entries() {
        assert_eq!(
            split_glob_list(" *.rs, src/{a,b}/** , , !**/vendor/** , "),
            vec!["*.rs", "src/{a,b}/**", "!**/vendor/**"]
        );
        assert_eq!(
            split_glob_list("*.{rs,toml}, Cargo.lock"),
            vec!["*.{rs,toml}", "Cargo.lock"]
        );
        assert!(split_glob_list("  ,  ").is_empty());
    }

    #[test]
    fn background_search_applies_regex_and_include_exclude_globs() {
        let base =
            std::env::temp_dir().join(format!("rc-ws-search-filters-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("src")).unwrap();
        std::fs::create_dir_all(base.join("vendor")).unwrap();
        std::fs::create_dir_all(base.join("docs")).unwrap();
        std::fs::write(
            base.join("src/main.rs"),
            "let answer = 41;\nlet answer = 42;\n",
        )
        .unwrap();
        std::fs::write(base.join("src/lib.rs"), "let answer = 41;\n").unwrap();
        std::fs::write(base.join("vendor/skip.rs"), "let answer = 41;\n").unwrap();
        std::fs::write(base.join("docs/readme.md"), "answer = 41\n").unwrap();

        let mut state = WorkspaceSearchState {
            query: r"answer = 4[12]".into(),
            use_regex: true,
            include: "src/**, vendor/**".into(),
            exclude: "vendor/**, *.md".into(),
            ..Default::default()
        };
        state.start(&base);
        assert!(state.wait_for_results(Duration::from_secs(5)));
        assert!(state.error.is_none(), "unexpected error: {:?}", state.error);
        let mut paths: Vec<_> = state.results.iter().map(|hit| hit.path.clone()).collect();
        paths.sort();
        assert_eq!(paths.len(), 3);
        assert!(paths.iter().all(|path| path.starts_with(base.join("src"))));
        assert!(paths.iter().any(|path| path.ends_with("src/main.rs")));
        assert!(paths.iter().any(|path| path.ends_with("src/lib.rs")));

        // A literal query with regex disabled must not interpret metacharacters.
        state.query = "(".into();
        state.use_regex = false;
        state.include.clear();
        state.exclude.clear();
        state.start(&base);
        assert!(state.wait_for_results(Duration::from_secs(5)));
        assert!(
            state.error.is_none(),
            "literal query failed: {:?}",
            state.error
        );
        assert!(state.results.is_empty());

        // An invalid glob or regex is surfaced without leaving a stale result set.
        state.query = "answer".into();
        state.exclude = "{broken".into();
        state.start(&base);
        assert!(state.wait_for_results(Duration::from_secs(5)));
        assert!(
            state
                .error
                .as_deref()
                .is_some_and(|error| error.contains("glob")),
            "{:?}",
            state.error
        );
        assert!(state.results.is_empty());

        state.exclude.clear();
        state.use_regex = true;
        state.query = "(".into();
        state.start(&base);
        assert!(state.wait_for_results(Duration::from_secs(5)));
        assert!(
            state
                .error
                .as_deref()
                .is_some_and(|error| error.contains("regex")),
            "{:?}",
            state.error
        );
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn background_search_combines_multiple_roots() {
        let base = std::env::temp_dir().join(format!("rc-ws-search-roots-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("one")).unwrap();
        std::fs::create_dir_all(base.join("two")).unwrap();
        std::fs::write(base.join("one/a.txt"), "needle one\n").unwrap();
        std::fs::write(base.join("two/b.txt"), "needle two\n").unwrap();
        let mut state = WorkspaceSearchState {
            query: "needle".into(),
            ..Default::default()
        };
        state.start_roots(&[base.join("one"), base.join("two")]);
        assert!(state.wait_for_results(Duration::from_secs(5)));
        assert!(!state.searching);
        assert!(state.error.is_none());
        let mut paths: Vec<_> = state.results.iter().map(|hit| hit.path.clone()).collect();
        paths.sort();
        assert_eq!(paths.len(), 2);
        assert!(paths.iter().any(|path| path.ends_with("one/a.txt")));
        assert!(paths.iter().any(|path| path.ends_with("two/b.txt")));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn background_search_can_be_polled() {
        let dir = std::env::temp_dir().join(format!("rc-ws-search-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "needle one\nneedle two\n").unwrap();

        let mut state = WorkspaceSearchState {
            query: "needle".into(),
            ..Default::default()
        };
        state.start(&dir);
        assert!(state.wait_for_results(Duration::from_secs(3)));
        assert!(!state.searching);
        assert_eq!(state.results.len(), 2);
        assert!(state.error.is_none());

        state.replacement = "X".into();
        let changed = state.replace_all().unwrap();
        assert_eq!(changed, vec![dir.join("a.txt")]);
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt")).unwrap(),
            "X one\nX two\n"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn background_search_applies_editor_word_separators() {
        let dir = std::env::temp_dir().join(format!(
            "rc-ws-search-separators-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("words.txt"),
            "foo-bar foo foobar -\n中文foo中文 foo\n",
        )
        .unwrap();

        let mut state = WorkspaceSearchState {
            query: "foo".into(),
            whole_word: true,
            ..Default::default()
        };
        state.start_roots_with_word_separators(std::slice::from_ref(&dir), Some("- "));
        assert!(state.wait_for_results(Duration::from_secs(5)));
        assert!(state.error.is_none(), "{:?}", state.error);
        assert_eq!(
            state
                .results
                .iter()
                .map(|hit| (hit.line, hit.column, hit.matched.as_str()))
                .collect::<Vec<_>>(),
            vec![(1, 1, "foo"), (1, 9, "foo"), (2, 9, "foo")]
        );

        // Empty configured separators make `-` a regular word character, so
        // `foo-bar` is excluded while whitespace-delimited `foo` still hits.
        state.start_roots_with_word_separators(std::slice::from_ref(&dir), Some(""));
        assert!(state.wait_for_results(Duration::from_secs(5)));
        assert_eq!(
            state
                .results
                .iter()
                .map(|hit| (hit.line, hit.column))
                .collect::<Vec<_>>(),
            vec![(1, 9), (2, 9)]
        );

        // The same custom boundary filter composes with regex mode and keeps
        // captures available for replacement.
        state.query = "fo+".into();
        state.use_regex = true;
        state.start_roots_with_word_separators(std::slice::from_ref(&dir), Some("- "));
        assert!(state.wait_for_results(Duration::from_secs(5)));
        assert_eq!(state.results.len(), 3);
        assert!(state.results.iter().all(|hit| hit.matched == "foo"));
        assert!(state.results.iter().all(|hit| !hit.captures.is_empty()));

        // Omitting separators preserves the legacy `\b` API for standalone
        // callers while the workbench always supplies editor.wordSeparators.
        state.query = "foo".into();
        state.use_regex = false;
        state.start_roots(std::slice::from_ref(&dir));
        assert!(state.wait_for_results(Duration::from_secs(5)));
        assert_eq!(state.results.len(), 3);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn replace_all_expands_regex_captures_and_preserves_case() {
        let dir = std::env::temp_dir().join(format!(
            "rc-ws-search-captures-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("captures.txt");
        std::fs::write(&path, "value=1\nVALUE=2\nValue=3\n").unwrap();

        let mut state = WorkspaceSearchState {
            query: r"(?P<key>value)=(\d)".into(),
            use_regex: true,
            case_insensitive: true,
            preserve_case: true,
            replacement: "${key}: $2 ($$$0)".into(),
            ..Default::default()
        };
        state.start(&dir);
        assert!(state.wait_for_results(Duration::from_secs(5)));
        assert!(state.error.is_none(), "{:?}", state.error);
        assert_eq!(state.results.len(), 3);
        let changed = state.replace_all().unwrap();
        assert_eq!(changed, vec![path.clone()]);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "value: 1 ($value=1)\nVALUE: 2 ($VALUE=2)\nValue: 3 ($value=3)\n"
        );

        // Literal workspace replacement keeps dollar sequences untouched even
        // when preserve-case is enabled.
        std::fs::write(&path, "Price price PRICE\n").unwrap();
        state.query = "price".into();
        state.use_regex = false;
        state.case_insensitive = true;
        state.replacement = "$1 item".into();
        state.start(&dir);
        assert!(state.wait_for_results(Duration::from_secs(5)));
        assert_eq!(state.results.len(), 3);
        state.replace_all().unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "$1 Item $1 item $1 ITEM\n"
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
