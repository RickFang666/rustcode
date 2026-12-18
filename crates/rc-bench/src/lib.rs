//! 内置微基准。
//!
//! 覆盖最影响编辑器手感的四条路径：文本编辑、撤销、语法解析、工作区搜索。
//! 运行方式：`rustcode bench` 或 `cargo run -p rc-bench`。

use std::hint::black_box;
use std::path::Path;
use std::time::{Duration, Instant};

use rc_core::{History, Merge, TextBuffer};
use rc_search::{search, SearchOptions};
#[cfg(not(feature = "tree-sitter"))]
use rc_syntax::PlainEngine;
use rc_syntax::SyntaxEngine;

/// 一次基准的结果。
#[derive(Debug, Clone)]
pub struct BenchResult {
    pub name: &'static str,
    pub iterations: usize,
    pub total: Duration,
}

impl BenchResult {
    /// 单次迭代耗时。
    pub fn per_iteration(&self) -> Duration {
        self.total / self.iterations.max(1) as u32
    }

    /// 每秒迭代次数。
    pub fn ops_per_second(&self) -> f64 {
        let secs = self.total.as_secs_f64();
        if secs == 0.0 {
            f64::INFINITY
        } else {
            self.iterations as f64 / secs
        }
    }

    /// 人类可读的一行报告。
    pub fn report(&self) -> String {
        format!(
            "{:<24} {:>6} iters  {:>10.3?}/iter  {:>10.0} ops/s",
            self.name,
            self.iterations,
            self.per_iteration(),
            self.ops_per_second()
        )
    }
}

fn measure(name: &'static str, iterations: usize, mut f: impl FnMut(usize)) -> BenchResult {
    // 预热一次，排除首次分配 / JIT 等影响
    f(0);
    let start = Instant::now();
    for i in 0..iterations {
        f(i);
    }
    BenchResult {
        name,
        iterations,
        total: start.elapsed(),
    }
}

/// 文本编辑 + 撤销基准（1000 行文档，反复插入/删除）。
pub fn buffer_edit(iterations: usize) -> BenchResult {
    let source = (0..1000)
        .map(|i| format!("line {i}: fn example_{i}() {{ let x = {i}; }}\n"))
        .collect::<String>();

    measure("buffer/edit+undo", iterations, |_i| {
        let mut buf = TextBuffer::from_str(&source);
        let mut history = History::new();
        let at = buf.len_chars();
        let tx = buf.insert(at, " // edited\n");
        history.push(tx, Merge::None);
        history.undo(&mut buf);
        black_box(&buf);
    })
}

/// 语法解析基准（tree-sitter 特性未开启时使用简易引擎，结果不可横向比较）。
pub fn syntax_parse(iterations: usize) -> BenchResult {
    let source = (0..300)
        .map(|i| {
            format!(
                "// 第 {i} 行\npub fn demo_{i}(x: i32, y: &str) -> Option<Vec<u32>> {{\n    let s = \"value-{i}\";\n    if x > 0 {{ Some(vec![x as u32]) }} else {{ None }}\n}}\n"
            )
        })
        .collect::<String>();

    #[cfg(feature = "tree-sitter")]
    {
        let mut engine = rc_syntax::TreeSitterEngine::rust();
        measure("syntax/parse-rust", iterations, |_| {
            let doc = engine.reparse(&source);
            black_box(&doc);
        })
    }
    #[cfg(not(feature = "tree-sitter"))]
    {
        let mut engine = PlainEngine::rust();
        measure("syntax/plain", iterations, |_| {
            let doc = engine.parse(&source);
            black_box(&doc);
        })
    }
}

/// 工作区搜索基准。
pub fn workspace_search(root: &Path, iterations: usize) -> BenchResult {
    let opts = SearchOptions {
        max_results: Some(1000),
        ..Default::default()
    };
    measure("search/rg-like", iterations, |_| {
        let hits = search(root, "fn", &opts).expect("search failed");
        black_box(hits);
    })
}

/// 运行全部基准，返回结果列表。
pub fn run_all(workspace_root: &Path) -> Vec<BenchResult> {
    vec![
        buffer_edit(2_000),
        syntax_parse(50),
        workspace_search(workspace_root, 3),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_have_sane_metrics() {
        let r = buffer_edit(10);
        assert_eq!(r.iterations, 10);
        assert!(r.total > Duration::ZERO);
        assert!(r.report().contains("buffer/edit+undo"));
    }
}
