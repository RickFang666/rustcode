# RustCode Benchmark Harness / 基准工具

This directory contains reproducible measurement scripts. It deliberately avoids claiming a VS Code speedup until comparable raw data is collected on the same machine.

## 1. Build the release binary

```powershell
cargo build --release -p rc-app --features gui
```

## 2. Microbenchmarks (repeated, JSON + CSV)

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File benchmarks\run-micro.ps1 -Runs 5
```

The script runs `rustcode bench --json` repeatedly and saves raw runs plus median summaries under `benchmarks/results/`. Microbenchmarks cover Rope edit/undo, 50k-line buffer construction, syntax parsing, workspace search and the VT terminal parser.

## 3. GUI startup and process-tree memory

The v2 runner measures time from `Start-Process` to the first non-zero `MainWindowHandle`, process-tree working set/private bytes at window creation and after an `ObservationSeconds` window, and the process-tree size. The launched process and all descendants are terminated after each sample; warmup launches can populate caches/profile state without being recorded.

RustCode baseline:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File benchmarks\run-gui-startup.ps1 `
  -Name rustcode `
  -Executable .\target\release\rustcode.exe `
  -Arguments "gui,D:\ep-work\rustcode-benchmark-workspace\main.txt" `
  -WorkingDirectory D:\ep-work\rustcode `
  -WarmupSamples 1 -Samples 10 -ObservationSeconds 10
```

Pass comma-separated arguments through `-Arguments "a,b,c"` so Windows PowerShell 5.1 preserves them as separate argv entries. `-ObservationSeconds 0` keeps a quick first-window measurement.

### Multi-editor comparison

`run-editor-startup-compare.ps1` runs RustCode, RSCode and VS Code in rotating order with isolated profiles and writes per-run JSON/CSV plus a `comparison.json` / `comparison-summary.csv` aggregate:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File benchmarks\run-editor-startup-compare.ps1 `
  -RustCodeExecutable .\target\release\rustcode.exe `
  -RscodeExecutable D:\rust\benchmark-tools\rscode\RSCode.exe `
  -VsCodeExecutable D:\rust\benchmark-tools\vscode-1.151.1\Code.exe `
  -WorkspaceFile D:\ep-work\rustcode-benchmark-workspace\main.txt `
  -OutputDirectory D:\rust\benchmark-data `
  -ProfileRoot D:\rust\benchmark-profiles `
  -WarmupSamples 1 -Samples 5 -ObservationSeconds 5 -Rounds 3
```

VS Code and RSCode are launched with isolated `--user-data-dir` / `--extensions-dir`, `--disable-extensions`, `--skip-welcome`, `--skip-release-notes` and `--disable-workspace-trust`. RustCode gets an isolated `RUSTCODE_CONFIG_DIR`. Use a neutral workspace outside any Git/Cargo repository so no editor starts a language server or repository indexer.

These are warm-cache startup and idle-memory snapshots. They are not typing latency, editing throughput, search/LSP/Git latency or long-session peak-memory measurements; keep those as separate metrics in the report.

## 3b. Interactive input-readiness probe

`interactive_probe.py` measures time-to-first-accepted-input with a screen-difference detector. It focuses the editor area, types six harmless characters, and accepts only when consecutive downsampled captures differ by 8–1000 pixels (excluding full-workbench repaint deltas). It kills the process without saving. Raw 5-sample and reverse-order 3-sample JSON files are committed under `benchmarks/results/interactive-*-20261226.json`; the README claims only the measured warm-cache input-readiness result.

## 4. Headless interactive render latency

`run-interactive.ps1` runs the release `interactive_perf` headless egui example for 3 rounds by default and saves raw runs plus median summaries:

```powershell
# Incremental tree-sitter + changed-range highlight cache + line-indexed view (default)
powershell -NoProfile -ExecutionPolicy Bypass -File benchmarks\run-interactive.ps1 -Runs 3 -Iterations 120 -SyntaxMode incremental

# Same binary forced to fully reparse and extract all highlights per key (A/B baseline)
powershell -NoProfile -ExecutionPolicy Bypass -File benchmarks\run-interactive.ps1 -Runs 3 -Iterations 120 -SyntaxMode full
```

The harness measures `RawInput Key(X) -> handle_input -> buffer/syntax/Outline refresh -> full headless workbench frame` on a 2,000-line `.txt` and a 2,000-function `.rs`, and pointer+wheel scrolling through the real row-virtualized `ScrollArea` on a 10,000-line `.txt`. The `gui` feature enables real `rc-syntax/tree-sitter`; the script verifies the Rust scenario reports `syntaxEngine=tree-sitter`, completes exactly `Iterations + 4` incremental reparses in incremental mode (or 0 in full-reparse baseline mode), all synthetic edits reached the buffer, the generation-guarded background Outline refresh restored 2,000 Rust symbols, and the scroll offset moved. The due UI dispatch frame and background worker completion time are recorded separately. These are CPU-side headless frame timings; OS event-loop wakeup, GPU presentation, display refresh, real-window input-to-present and cross-editor comparison are out of scope.

## 5. Rules

- Compare the exact same workspace, OS power plan, display scaling and extension set.
- Do not reuse an already-running editor instance for cold-start samples.
- Publish raw JSON/CSV, CPU/OS/version metadata and any excluded/outlier samples.
- Treat results as releasable only after at least 3 independent rounds and consistent methodology.


## 6. Same-time controls and intermediate feature checks

Do not compare a fresh build only against numbers collected hours earlier. For hot-path changes, build the parent commit in a separate Git worktree and alternate current/control benchmark runs back to back in the same time window, publishing raw JSON/CSV for every pair. The 2026-12-22 multi-character language-pair check (`c4102e0` vs `9bd7cd8`, two alternating 3×120 pairs) showed P50 deltas from -3.5% to +1.3% with no consistent direction. The current complete desktop baseline is `b02d4e0` (`benchmarks/results/desktop-compare-20261222-201817/`): 103.19 MB Working Set, 186.39 MB Private Bytes, 341.49 ms median first window; current incremental/full interactive raw data are `benchmarks/results/rustcode-interactive-20261222-201748.json` and `rustcode-interactive-full-reparse-20261222-201808.json`. See the [Chinese report](../docs/基准报告.md) and [English report](../docs/en/benchmark-report.md).
