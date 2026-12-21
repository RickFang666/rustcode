//! Built-in microbenchmarks for the editor's latency-sensitive paths.
//!
//! Run with `rustcode bench` or `rustcode bench --json`.

use std::hint::black_box;
use std::path::Path;
use std::time::{Duration, Instant};

use rc_core::{History, Merge, TextBuffer};
use rc_search::{search, SearchOptions};
#[cfg(not(feature = "tree-sitter"))]
use rc_syntax::PlainEngine;
use rc_syntax::SyntaxEngine;
use rc_terminal::TerminalEmulator;
use serde_json::{json, Value};

/// Result of one benchmark, including per-iteration samples for percentiles.
#[derive(Debug, Clone)]
pub struct BenchResult {
    pub name: &'static str,
    pub iterations: usize,
    pub total: Duration,
    pub samples: Vec<Duration>,
}

impl BenchResult {
    /// Mean iteration duration.
    pub fn per_iteration(&self) -> Duration {
        self.total / self.iterations.max(1) as u32
    }

    /// Throughput based on total wall time.
    pub fn ops_per_second(&self) -> f64 {
        let secs = self.total.as_secs_f64();
        if secs == 0.0 {
            f64::INFINITY
        } else {
            self.iterations as f64 / secs
        }
    }

    /// Nearest-rank style percentile over recorded iteration samples.
    pub fn percentile(&self, fraction: f64) -> Duration {
        if self.samples.is_empty() {
            return self.per_iteration();
        }
        let mut sorted = self.samples.clone();
        sorted.sort();
        let fraction = fraction.clamp(0.0, 1.0);
        let index = ((sorted.len().saturating_sub(1)) as f64 * fraction).round() as usize;
        sorted[index.min(sorted.len() - 1)]
    }

    pub fn median(&self) -> Duration {
        self.percentile(0.50)
    }

    pub fn p95(&self) -> Duration {
        self.percentile(0.95)
    }

    pub fn p99(&self) -> Duration {
        self.percentile(0.99)
    }

    /// Human-readable one-line report.
    pub fn report(&self) -> String {
        format!(
            "{:<28} {:>6} iters  mean {:>10.3?}  p50 {:>10.3?}  p99 {:>10.3?}  {:>9.0} ops/s",
            self.name,
            self.iterations,
            self.per_iteration(),
            self.median(),
            self.p99(),
            self.ops_per_second()
        )
    }

    /// Stable JSON representation for benchmark archival and CI comparisons.
    pub fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "iterations": self.iterations,
            "totalMs": self.total.as_secs_f64() * 1000.0,
            "meanUs": self.per_iteration().as_secs_f64() * 1_000_000.0,
            "p50Us": self.median().as_secs_f64() * 1_000_000.0,
            "p95Us": self.p95().as_secs_f64() * 1_000_000.0,
            "p99Us": self.p99().as_secs_f64() * 1_000_000.0,
            "opsPerSecond": self.ops_per_second(),
        })
    }
}

fn measure(name: &'static str, iterations: usize, mut f: impl FnMut(usize)) -> BenchResult {
    let iterations = iterations.max(1);
    // Warm up allocations, lazily initialized structures and file-system caches.
    f(0);
    let mut samples = Vec::with_capacity(iterations);
    let start = Instant::now();
    for i in 0..iterations {
        let iteration_start = Instant::now();
        f(i);
        samples.push(iteration_start.elapsed());
    }
    BenchResult {
        name,
        iterations,
        total: start.elapsed(),
        samples,
    }
}

/// Text edit + undo on a 1000-line document.
pub fn buffer_edit(iterations: usize) -> BenchResult {
    let source = (0..1000)
        .map(|i| format!("line {i}: fn example_{i}() {{ let x = {i}; }}\n"))
        .collect::<String>();

    measure("buffer/edit+undo", iterations, |_| {
        let mut buf = TextBuffer::from_str(&source);
        let mut history = History::new();
        let at = buf.len_chars();
        let tx = buf.insert(at, " // edited\n");
        history.push(tx, Merge::None);
        history.undo(&mut buf);
        black_box(&buf);
    })
}

/// Rope construction benchmark for a ~50k-line source file (generation excluded).
pub fn large_file_load(iterations: usize) -> BenchResult {
    let source = (0..50_000)
        .map(|i| {
            format!("pub fn generated_{i}(value: usize) -> usize {{ value + {i} /* padding */ }}\n")
        })
        .collect::<String>();

    measure("buffer/open-50k-lines", iterations, |_| {
        let buf = TextBuffer::from_str(&source);
        black_box(buf.len_lines());
    })
}

/// Syntax parsing benchmark (tree-sitter when enabled; otherwise plain highlighter).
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

/// Workspace search benchmark over the current RustCode repository.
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

/// VT parser/render-state throughput for 5,000 colored lines.
pub fn terminal_vt(iterations: usize) -> BenchResult {
    let mut source = String::new();
    for i in 0..5_000 {
        source.push_str(&format!(
            "\x1b[32mline-{i}\x1b[0m: \x1b[1;34mvalue-{i}\x1b[0m with 中文 and emoji 🚀\r\n"
        ));
    }
    measure("terminal/vt-5k-lines", iterations, |_| {
        let mut terminal = TerminalEmulator::new(30, 120);
        terminal.process_text(&source);
        black_box(terminal.screen_lines_text());
    })
}

/// Run all benchmarks, returning results in stable display order.
pub fn run_all(workspace_root: &Path) -> Vec<BenchResult> {
    vec![
        buffer_edit(2_000),
        large_file_load(5),
        syntax_parse(50),
        workspace_search(workspace_root, 5),
        terminal_vt(10),
    ]
}

/// Machine-readable suite report for `rustcode bench --json` and CI archival.
pub fn suite_json(workspace_root: &Path, results: &[BenchResult]) -> Value {
    json!({
        "schemaVersion": 1,
        "tool": "rustcode",
        "version": env!("CARGO_PKG_VERSION"),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "profile": if cfg!(debug_assertions) { "debug" } else { "release" },
        "syntaxEngine": if cfg!(feature = "tree-sitter") { "tree-sitter" } else { "plain" },
        "workspace": workspace_root.to_string_lossy(),
        "results": results.iter().map(BenchResult::to_json).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_have_sane_metrics_and_json() {
        let r = buffer_edit(10);
        assert_eq!(r.iterations, 10);
        assert!(r.total > Duration::ZERO);
        assert!(r.median() <= r.p99());
        let value = r.to_json();
        assert_eq!(value["name"], "buffer/edit+undo");
        assert!(value["meanUs"].as_f64().unwrap() > 0.0);
        assert!(r.report().contains("buffer/edit+undo"));
    }

    #[test]
    fn suite_json_contains_metadata_and_results() {
        let root = Path::new(".");
        let results = vec![buffer_edit(3)];
        let suite = suite_json(root, &results);
        assert_eq!(suite["schemaVersion"], 1);
        assert_eq!(suite["tool"], "rustcode");
        assert_eq!(suite["results"].as_array().unwrap().len(), 1);
    }
}
