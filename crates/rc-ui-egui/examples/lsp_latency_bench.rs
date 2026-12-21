//! Reproducible warmed LSP round-trip latency benchmark against a real
//! rust-analyzer process using RustCode's UI-side LSP manager.
//!
//! Run:
//! `cargo run --release -p rc-ui-egui --features gui --example lsp_latency_bench -- [output.json]`

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rc_ui_egui::lsp_client::{LspAction, LspManager};
use serde_json::{json, Value};

const WARMUPS: usize = 5;
const SAMPLES: usize = 30;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

fn workspace_root() -> PathBuf {
    let cwd = std::env::current_dir().expect("current dir");
    for dir in cwd.ancestors() {
        if dir.join("crates/rc-core/src/multi.rs").is_file() {
            return dir.to_path_buf();
        }
    }
    panic!("run from the RustCode workspace");
}

fn latency_stats(mut samples_ms: Vec<f64>) -> Value {
    samples_ms.sort_by(|a, b| a.total_cmp(b));
    let percentile = |p: f64| -> f64 {
        if samples_ms.is_empty() {
            return 0.0;
        }
        let index = ((samples_ms.len() - 1) as f64 * p).round() as usize;
        samples_ms[index.min(samples_ms.len() - 1)]
    };
    let mean = if samples_ms.is_empty() {
        0.0
    } else {
        samples_ms.iter().sum::<f64>() / samples_ms.len() as f64
    };
    json!({
        "unit": "ms",
        "samples": samples_ms.len(),
        "min": samples_ms.first().copied().unwrap_or(0.0),
        "mean": mean,
        "p50": percentile(0.50),
        "p95": percentile(0.95),
        "p99": percentile(0.99),
        "max": samples_ms.last().copied().unwrap_or(0.0),
        "raw": samples_ms,
    })
}

fn measure_until<F>(
    lsp: &mut LspManager,
    timeout: Duration,
    mut ready: F,
) -> Result<(Duration, usize), String>
where
    F: FnMut(&mut LspManager, &[LspAction]) -> Option<usize>,
{
    let started = Instant::now();
    let deadline = started + timeout;
    let mut actions = Vec::new();
    loop {
        let (new_actions, _) = lsp.poll();
        actions.extend(new_actions);
        if let Some(size) = ready(lsp, &actions) {
            return Ok((started.elapsed(), size));
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "request timed out after {} ms; status={}",
                timeout.as_millis(),
                lsp.status
            ));
        }
        std::hint::spin_loop();
    }
}

fn prime_analysis(lsp: &mut LspManager, path: &Path, line: u32, column: u32) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        lsp.hover = None;
        if !lsp.request_hover(path, line, column) {
            return Err("failed to send priming hover request".into());
        }
        let attempt_deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < attempt_deadline {
            let _ = lsp.poll();
            if lsp.hover.is_some() {
                return Ok(());
            }
            std::hint::spin_loop();
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "rust-analyzer analysis did not become ready; status={}",
                lsp.status
            ));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn measure_samples<F>(lsp: &mut LspManager, mut operation: F) -> Result<(Value, usize), String>
where
    F: FnMut(&mut LspManager) -> Result<(Duration, usize), String>,
{
    for _ in 0..WARMUPS {
        operation(lsp)?;
    }
    let mut samples = Vec::with_capacity(SAMPLES);
    let mut last_size = 0;
    for _ in 0..SAMPLES {
        let (duration, size) = operation(lsp)?;
        samples.push(duration.as_secs_f64() * 1000.0);
        last_size = size;
    }
    Ok((latency_stats(samples), last_size))
}

fn hover_once(
    lsp: &mut LspManager,
    path: &Path,
    line: u32,
    column: u32,
) -> Result<(Duration, usize), String> {
    lsp.hover = None;
    if !lsp.request_hover(path, line, column) {
        return Err("failed to send hover request".into());
    }
    measure_until(lsp, REQUEST_TIMEOUT, |lsp, _| {
        lsp.hover.as_ref().map(|text| text.chars().count())
    })
}

fn completion_once(
    lsp: &mut LspManager,
    path: &Path,
    line: u32,
    column: u32,
    prefix_chars: usize,
) -> Result<(Duration, usize), String> {
    lsp.clear_completions();
    if !lsp.request_completion(path, line, column, prefix_chars) {
        return Err("failed to send completion request".into());
    }
    measure_until(lsp, REQUEST_TIMEOUT, |lsp, _| {
        lsp.completions.as_ref().map(|state| state.items.len())
    })
}

fn definition_once(
    lsp: &mut LspManager,
    path: &Path,
    line: u32,
    column: u32,
) -> Result<(Duration, usize), String> {
    if !lsp.request_definition(path, line, column) {
        return Err("failed to send definition request".into());
    }
    measure_until(lsp, REQUEST_TIMEOUT, |_, actions| {
        actions
            .iter()
            .rev()
            .find_map(|action| matches!(action, LspAction::GotoDefinition { .. }).then_some(1))
    })
}

fn references_once(
    lsp: &mut LspManager,
    path: &Path,
    line: u32,
    column: u32,
) -> Result<(Duration, usize), String> {
    if !lsp.request_references(path, line, column) {
        return Err("failed to send references request".into());
    }
    measure_until(lsp, REQUEST_TIMEOUT, |_, actions| {
        actions.iter().rev().find_map(|action| match action {
            LspAction::ShowReferences { locations } => Some(locations.len()),
            _ => None,
        })
    })
}

fn formatting_once(lsp: &mut LspManager, path: &Path) -> Result<(Duration, usize), String> {
    lsp.status.clear();
    if !lsp.request_formatting(path, 4, true) {
        return Err("failed to send formatting request".into());
    }
    measure_until(lsp, REQUEST_TIMEOUT, |lsp, actions| {
        actions
            .iter()
            .rev()
            .find_map(|action| match action {
                LspAction::ApplyWorkspaceEdit { changes, label } if label == "格式化文档" => {
                    Some(changes.values().map(Vec::len).sum())
                }
                _ => None,
            })
            .or_else(|| {
                matches!(lsp.status.as_str(), "格式化完成" | "文档已格式化（无变化）").then_some(0)
            })
    })
}

fn signature_once(
    lsp: &mut LspManager,
    path: &Path,
    line: u32,
    column: u32,
) -> Result<(Duration, usize), String> {
    lsp.signature_help = None;
    if !lsp.request_signature_help_with_context(path, line, column, Some("("), 2, false) {
        return Err("failed to send signatureHelp request".into());
    }
    measure_until(lsp, REQUEST_TIMEOUT, |lsp, _| {
        lsp.signature_help
            .as_ref()
            .map(|state| state.signatures.len())
    })
}

fn main() {
    let root = workspace_root();
    let main_rs = std::fs::canonicalize(root.join("crates/rc-core/src/multi.rs"))
        .expect("canonical multi.rs");
    let base = std::fs::read_to_string(&main_rs).expect("read multi.rs");
    let source = format!(
        "{base}\nfn smoke_documented_helper() {{}}\nfn bench_completion_probe() {{ let marker = smoke_documented_; }}\nfn bench_unformatted(){{let x=1+2;}}\n"
    );
    let line_and_column = |needle: &str, offset: usize| {
        source
            .lines()
            .enumerate()
            .find_map(|(line, text)| {
                text.find(needle)
                    .map(|start| (line as u32, (start + offset) as u32))
            })
            .expect("benchmark marker")
    };
    let (symbol_line, symbol_column) = line_and_column("pub fn replace_selections", 8);
    let (signature_line, signature_column) = source
        .lines()
        .enumerate()
        .find_map(|(line, text)| {
            text.find("normalize_selections(selections").map(|start| {
                (
                    line as u32,
                    (start + "normalize_selections(".len() + 1) as u32,
                )
            })
        })
        .expect("signature position");
    let completion_prefix = "smoke_documented_";
    let (completion_line, completion_column) = source
        .lines()
        .enumerate()
        .find_map(|(line, text)| {
            text.find("smoke_documented_;")
                .map(|start| (line as u32, (start + completion_prefix.len()) as u32))
        })
        .expect("completion position");

    let started = Instant::now();
    let mut lsp = LspManager::start(&root, &main_rs);
    let deadline = Instant::now() + Duration::from_secs(60);
    while !lsp.ready && Instant::now() < deadline {
        let _ = lsp.poll();
        std::hint::spin_loop();
    }
    let initialize_ms = started.elapsed().as_secs_f64() * 1000.0;
    assert!(
        lsp.ready,
        "rust-analyzer did not initialize: {}",
        lsp.status
    );
    lsp.did_open(&main_rs, "rust", &source);
    prime_analysis(&mut lsp, &main_rs, symbol_line, symbol_column)
        .expect("prime rust-analyzer analysis");

    let (hover, hover_size) = measure_samples(&mut lsp, |lsp| {
        hover_once(lsp, &main_rs, symbol_line, symbol_column)
    })
    .expect("hover benchmark");
    let (completion, completion_size) = measure_samples(&mut lsp, |lsp| {
        completion_once(
            lsp,
            &main_rs,
            completion_line,
            completion_column,
            completion_prefix.len(),
        )
    })
    .expect("completion benchmark");
    let (definition, definition_size) = measure_samples(&mut lsp, |lsp| {
        definition_once(lsp, &main_rs, symbol_line, symbol_column)
    })
    .expect("definition benchmark");
    let (references, reference_count) = measure_samples(&mut lsp, |lsp| {
        references_once(lsp, &main_rs, symbol_line, symbol_column)
    })
    .expect("references benchmark");
    let (formatting, format_edits) =
        measure_samples(&mut lsp, |lsp| formatting_once(lsp, &main_rs))
            .expect("formatting benchmark");
    let (signature, signature_count) = measure_samples(&mut lsp, |lsp| {
        signature_once(lsp, &main_rs, signature_line, signature_column)
    })
    .expect("signature benchmark");

    let report = json!({
        "schema": "rustcode.lsp-latency/v1",
        "generated_at_unix": SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs(),
        "workspace": root.display().to_string(),
        "warmups": WARMUPS,
        "samples_per_operation": SAMPLES,
        "initialize_ready_ms": initialize_ms,
        "operations": {
            "hover": hover,
            "completion": completion,
            "definition": definition,
            "references": references,
            "formatting": formatting,
            "signature_help": signature,
        },
        "last_result_sizes": {
            "hover_chars": hover_size,
            "completion_items": completion_size,
            "definition_items": definition_size,
            "references": reference_count,
            "format_edits": format_edits,
            "signatures": signature_count,
        },
        "notes": [
            "CPU-side UI-thread request-to-response latency measured by polling the real rust-analyzer stdio worker.",
            "Includes JSON-RPC serialization/deserialization and manager parsing; excludes OS input and GPU presentation.",
            "Warmups and samples run sequentially on one machine with the rust-analyzer worker already initialized; see report for caveats."
        ]
    });
    let output = serde_json::to_string_pretty(&report).expect("serialize report");
    if let Some(path) = std::env::args().nth(1) {
        let path = PathBuf::from(path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create result directory");
        }
        std::fs::write(&path, format!("{output}\n")).expect("write benchmark report");
        println!("LSP latency benchmark wrote {}", path.display());
    } else {
        println!("{output}");
    }
}
