//! 工作区搜索/替换的后台状态（不阻塞 UI 线程）。

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use rc_search::{replace_hits, search, SearchHit, SearchOptions};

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
    pub replace_visible: bool,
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
            replace_visible: false,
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

    /// Search one or more workspace roots in background, merging hits in root
    /// order and applying the same generation/cancellation semantics.
    pub fn start_roots(&mut self, roots: &[PathBuf]) {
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
        replace_hits(&self.results, &self.replacement).map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
