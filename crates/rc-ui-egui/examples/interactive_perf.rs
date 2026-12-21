//! Headless interactive-latency benchmark (`--release` recommended).
//!
//! Usage:
//! `cargo run --release -p rc-ui-egui --features gui --example interactive_perf -- 120`
//! Add `--full-reparse` for the same-binary full-parse A/B baseline.

fn main() {
    let mut iterations = 120;
    let mut incremental = true;
    for argument in std::env::args().skip(1) {
        match argument.as_str() {
            "--full-reparse" => incremental = false,
            value => {
                if let Ok(parsed) = value.parse::<usize>() {
                    iterations = parsed;
                }
            }
        }
    }
    match rc_ui_egui::run_interactive_benchmarks_with_mode(iterations, incremental) {
        Ok(report) => match serde_json::to_string_pretty(&report) {
            Ok(text) => println!("{text}"),
            Err(error) => {
                eprintln!("failed to serialize interactive benchmark: {error}");
                std::process::exit(1);
            }
        },
        Err(error) => {
            eprintln!("interactive benchmark failed: {error}");
            std::process::exit(1);
        }
    }
}
