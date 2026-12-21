//! Headless interactive-latency benchmark (`--release` recommended).
//!
//! Usage: `cargo run --release -p rc-ui-egui --features gui --example interactive_perf -- 120`

fn main() {
    let iterations = std::env::args()
        .nth(1)
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(120);
    match rc_ui_egui::run_interactive_benchmarks(iterations) {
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
