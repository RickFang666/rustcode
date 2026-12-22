# RustCode Benchmark Report

> Date: 2026-12-22.
> Conclusion: a pinned same-machine Windows comparison of **startup and idle process-tree memory** is complete for the current GUI + tree-sitter build `ac868b7` (version `0.1.0+ac868b7`, including the system CJK font fallback, workspace-search filters and cross-root file operations) against RSCode `1.151.0.5` and VS Code `1.151.1`. RustCode’s median 5-second process-tree Working Set is **102.84 MB**, 67.0% lower than RSCode (311.41 MB, about 3.03× lower) and 94.1% lower than VS Code (1736.97 MB, about 16.89× lower); Private Bytes are **185.57 MB** versus RSCode 460.06 MB (59.7% lower) and VS Code 1465.47 MB (87.3% lower). Time to first window is **343.56 ms**, effectively tied with RSCode (346.01 ms; 0.7% lower, within sample noise) and 21.6% slower than VS Code (282.56 ms); P95 is 389.34 ms, 4.7% lower than RSCode’s 408.55 ms and 24.3% higher than VS Code’s 313.25 ms. Compared with the previous `071e50c` run (84.17 MB / 166.97 MB / 376.43 ms), Working Set rose by about 18.7 MB, matching the 18.8 MB one-time `msyh.ttc` read for CJK fallback; this build confirms a large memory advantage and startup parity with RSCode, but not a startup lead over VS Code or an overall performance lead. The previous `071e50c` run and the historical plain-text glow baseline `8000cc1` (75.93 MB / 362.57 ms) are retained for traceability. A 3-round real `rust-analyzer` UI-side round-trip benchmark (90 measured samples per operation) measured P50/P99 of 15.55/16.40 ms for hover, 15.14/18.09 ms for completion, 15.69/16.51 ms for definition, 15.54/16.54 ms for references, 15.58/16.73 ms for signature help and 47.59/64.78 ms for formatting; it includes IPC and response parsing, excludes OS input/GPU presentation and is not a cross-editor comparison. A separate same-binary, current-release, GUI + tree-sitter headless CPU-side A/B reduced 2,000-function Rust typing mean/P50/P99 from 26.322/24.297/44.039 ms with a full reparse per key to 4.814/4.734/5.639 ms with single-edit incremental updates plus line-indexed highlights (P50 -80.5%, P99 -87.2%, 5.47× throughput); plain-text typing is 1.948/2.233 ms P50/P99 and 10k-line scrolling is 0.305/0.381 ms. The interactive A/B remains CPU-side only and excludes OS wakeup and GPU presentation.

## 1. Pinned versions and environment

- CPU: Intel Core i5-14600K; host: DESKTOP-D1KIGFE
- OS: Windows 11, NT 10.0.26200, x64
- Rust: `rustc 1.100.1 (20ddd0171 2026-11-25)`, release profile
- RustCode (current run): commit `ac868b7` (version `0.1.0+ac868b7`, eframe + glow OpenGL backend, GUI + tree-sitter, system CJK font fallback), release executable about 14.03 MB
- RustCode (historical run): commit `071e50c` (version `0.1.0+071e50c`), release executable about 13.95 MB
- RSCode: `1.151.0.5` official Windows x64 ZIP, SHA-256 `bda955378a8b51e3e4481ce4b23425f1699152d5098457753d9d64132aff39f8`
- VS Code: `1.151.1` official Windows x64 archive, SHA-256 `4e6ab3d7468ea9c0aeb743c81a38af44031605be9e410f62d6f830ed5e46d75a`
- Portable editors are installed under `D:\rust\benchmark-tools` and are not vendored into the RustCode repository.

CPU frequency, power plan, display scaling and unrelated Windows background processes were not pinned or isolated. Treat this as a reproducible same-machine comparison, not an isolated laboratory ranking.

## 2. Same-machine GUI startup and process-tree memory

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File benchmarks\run-editor-startup-compare.ps1 `
  -RustCodeExecutable .\target\release\rustcode.exe `
  -RscodeExecutable D:\rust\benchmark-tools\rscode-1.151.0.5\rscode.exe `
  -VsCodeExecutable D:\rust\benchmark-tools\vscode-1.151.1\Code.exe `
  -WorkspaceFile D:\ep-work\rustcode-benchmark-workspace\main.txt `
  -WarmupSamples 1 -Samples 5 -ObservationSeconds 5 -Rounds 3
```

- Workspace: `D:\ep-work\rustcode-benchmark-workspace\main.txt` outside any Git/Cargo repository (400 lines, 29.6 KB), with no extensions, language server or Git indexer.
- RSCode and VS Code use isolated `--user-data-dir` / `--extensions-dir`, `--disable-extensions`, `--skip-welcome`, `--skip-release-notes` and `--disable-workspace-trust`; RustCode uses an isolated `RUSTCODE_CONFIG_DIR`.
- Sampling: 3 rounds with rotating editor order; per editor per round, 1 warmup + 5 measured launches, for **15 measured samples per editor**, all successful. Warm file cache; process-tree memory captured after 5 seconds.

| Median metric | RustCode `ac868b7` | RSCode `1.151.0.5` | VS Code `1.151.1` |
|---|---:|---:|---:|
| Time to first window | 343.56 ms | 346.01 ms | 282.56 ms |
| Time to first window P95 | 389.34 ms | 408.55 ms | 313.25 ms |
| Process-tree Working Set at window | 105.16 MB | 341.19 MB | 573.60 MB |
| Process-tree Working Set after 5 s | **102.84 MB** | 311.41 MB | 1736.97 MB |
| Process-tree Private Bytes after 5 s | **185.57 MB** | 460.06 MB | 1465.47 MB |
| Process count after 5 s | **1** | 3 | 11 |
| Successful samples | 15 / 15 | 15 / 15 | 15 / 15 |

Interpretation and backend tradeoff:

- RustCode's 5-second process-tree Working Set is about **33.0%** of RSCode (67.0% lower) and **5.9%** of VS Code (94.1% lower); Private Bytes are 59.7% and 87.3% lower respectively. Process-tree Working Set at window creation is 69.2% and 81.7% lower. Time to first window is effectively tied with RSCode (343.56 vs 346.01 ms, -0.7%, within sample noise) and 21.6% slower than VS Code; P95 is 4.7% below RSCode and 24.3% above VS Code.
- The current `ac868b7` build (system CJK font fallback, search filters and cross-root file operations, release executable about 14.03 MB) uses about 18.7 MB more Working Set and 18.6 MB more Private Bytes than the previous `071e50c` run (84.17 MB / 166.97 MB / 376.43 ms), matching the one-time 18.8 MB `msyh.ttc` read for CJK fallback; first window was about 32.9 ms faster, while competitors also fluctuated between time windows (RSCode 342.60→346.01 ms, VS Code 301.46→282.56 ms), so no single-feature attribution is made for timing deltas. Glow remains selected for its large memory/private-bytes/size advantage; first-window startup is now at parity with RSCode but still behind VS Code, and ready-time plus real desktop input-to-present remain optimization targets.
- Time to first window measures native window creation, not workspace-ready time, typing latency, frame time or LSP/Git latency. P95 and run-to-run variance come from 15 samples and still need longer time-series and isolated-environment repetition.

Raw data (current, historical glow and wgpu rounds retained):

- Current tree-sitter GUI `ac868b7` (with system CJK font fallback): `benchmarks/results/desktop-compare-20261222-133557/comparison.json`, `comparison-summary.csv` and `gui-startup-*.json` / `.csv`
- Previous tree-sitter GUI `071e50c`: `benchmarks/results/desktop-compare-20261222-124338/comparison.json`, `comparison-summary.csv` and `gui-startup-*.json` / `.csv`
- Historical plain-text glow `8000cc1`: `benchmarks/results/desktop-compare-20261222-020312/comparison.json`, `comparison-summary.csv` and `gui-startup-*.json` / `.csv`
- Earlier wgpu: `benchmarks/results/desktop-compare-20261222-014806/`

## 3. RustCode microbenchmarks (median of 3 runs)

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File benchmarks\run-micro.ps1 -Runs 3
```

| Benchmark | Description | Median run mean | Median P99 | Throughput |
|---|---|---:|---:|---:|
| `buffer/edit+undo` | Insert + undo on a 1000-line document | 11.184 µs | 15.00 µs | 89,411 ops/s |
| `buffer/open-50k-lines` | Pre-generated text → Rope (~3 MB) | 2.087 ms | 2.228 ms | 479 ops/s |
| `syntax/plain` | 300 Rust functions with lightweight highlighting | 534.0 µs | 618.2 µs | 1,873 ops/s |
| `search/rg-like` | Current repository, `max_results=1000` | 5.499 ms | 5.868 ms | 182 ops/s |
| `terminal/vt-5k-lines` | Parse 5k colored/CJK/emoji lines and snapshot text | 6.456 ms | 6.648 ms | 155 ops/s |

Raw data: `benchmarks/results/rustcode-micro-20261222-020903.json` / `.csv`. These are RustCode-only microbenchmarks and cannot alone establish a cross-editor ranking.

## 4. RustCode headless interactive render latency and incremental syntax A/B (median of 3 runs)

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File benchmarks/run-interactive.ps1 -Runs 3 -Iterations 120 -SyntaxMode incremental
powershell -NoProfile -ExecutionPolicy Bypass -File benchmarks/run-interactive.ps1 -Runs 3 -Iterations 120 -SyntaxMode full
```

- Both modes run the same current-release `interactive_perf.exe` from the `gui` feature (which enables tree-sitter). Each run uses 4 warmup inputs + 120 measured samples per scenario, for 360 measured samples/scenario across 3 runs. The script enforces `syntaxEngine=tree-sitter`, exactly `Iterations + 4 = 124` incremental reparses in incremental mode, and zero incremental reparses in the full baseline.
- `incremental-edit`: each `DocumentState` keeps a persistent `SyntaxSession` and UTF-8 source mirror. A single-edit transaction produces a `SourceEdit` passed to `Tree::edit` and `Parser::parse(Some(&tree))`. The engine expands affected areas from `changed_ranges` plus the edited line, shifts/drops only cached byte highlights overlapping those ranges, rescanning just affected nodes before one byte-to-character conversion; `EditorView` then uses a per-line index to fetch only requested-line tokens.
- `full-reparse-baseline`: the same binary uses a benchmark-only switch that forces a fresh full tree-sitter parse and full highlight extraction on every key, keeping the A/B comparison on identical hardware and binary.

| Scenario | Scale and mode | Median run mean | P50 | P95 | P99 | Throughput |
|---|---|---:|---:|---:|---:|---:|
| `ui/type-key-to-frame-2k-lines` | 2,000-line `.txt`; 120 synthetic `Key(X)` | 1.967 ms | 1.948 ms | 2.129 ms | 2.233 ms | 508 ops/s |
| `ui/type-key-to-frame-rust-2k-functions` | 2,000 Rust functions; incremental parse + line-indexed highlights + background Outline | **4.814 ms** | **4.734 ms** | **5.336 ms** | **5.639 ms** | **208 ops/s** |
| `ui/wheel-scroll-frame-10k-lines` | 10,000-line `.txt`; alternating wheel scroll | 0.296 ms | 0.305 ms | 0.342 ms | 0.381 ms | 3,374 ops/s |

### 4.1 Same-binary Rust full-reparse vs incremental-update A/B

| Metric (2,000 functions, 120 key events) | Full reparse per key | Single-edit incremental + line index | Change |
|---|---:|---:|---:|
| Median run mean | 26.322 ms | **4.814 ms** | **-81.7%** |
| P50 | 24.297 ms | **4.734 ms** | **-80.5%** |
| P95 | 41.846 ms | **5.336 ms** | **-87.2%** |
| P99 | 44.039 ms | **5.639 ms** | **-87.2%** |
| Throughput | 38.0 ops/s | **207.7 ops/s** | **5.47× (+446.8%)** |

- Correctness: both typing scenarios verify all 120 synthetic `Key(X)` events reached the buffer; incremental mode reused the tree for all 124 edits (4 warmup + 120 measured), and the post-run Outline debounce still restored 2,000 Rust symbols. `rc-syntax` also checks incremental results equal a fresh parse across insertions, deletions, replacements, mixed CJK/ASCII lines and structural edits.
- Boundary: Intel Core i5-14600K, Windows 11 NT 10.0.26200 x64, `rustc 1.100.1`, release profile, 1280×800 viewport. Synthetic `RawInput` enters the real `handle_input` and renders a complete headless egui workbench frame; the wheel scenario drives the real row-virtualized `ScrollArea` with a 745.77 px maximum offset. This is **CPU-side only**, excluding OS event-loop wakeup, GPU submission/presentation and display refresh, and is not desktop end-to-end latency or a cross-editor ranking.
- Interpretation: the current GUI's real tree-sitter highlighting reaches a CPU-side P99 of 5.639 ms, 87.2% below the same-binary full-reparse baseline, but remains slower than the plain-text path. Real-window presentation, first full parse of very large files, concurrent LSP/Git load and long sessions still need measurement.

### 4.2 Historical Outline background-worker path (retained)

An earlier plain-highlighter GUI build (before tree-sitter was enabled for GUI) first optimized Outline: 2,000-function Rust typing improved from synchronous per-key rebuild P50/P99 4.611/5.402 ms to a 120 ms debounce plus generation-guarded background worker at 2.730/3.138 ms, with a 2.029 ms due UI frame and 2.053 ms worker completion. Raw results remain in `benchmarks/results/rustcode-interactive-20261222-031529.json` / `.csv` (with `030659` synchronous and `031043` debounced-synchronous intermediates). These historical numbers are not included in the current tree-sitter A/B figures above.

Raw data:
- Current incremental mode: `benchmarks/results/rustcode-interactive-20261222-035330.json` / `.csv`
- Current full-reparse baseline: `benchmarks/results/rustcode-interactive-full-reparse-20261222-035345.json` / `.csv`
- Historical Outline worker: `benchmarks/results/rustcode-interactive-20261222-031529.json` / `.csv`

## 5. Real rust-analyzer LSP round-trip latency (3 rounds)

```powershell
cargo run --release -p rc-ui-egui --features gui --offline --example lsp_latency_bench -- benchmarks/results/rustcode-lsp-latency-20261222-r1.json
```

- Three independent release processes; each round runs 5 warmups + 30 measured samples per operation, giving 90 measured samples per operation. Requests go through the real `LspManager` and stdio JSON-RPC to `rust-analyzer`; the UI thread records wall time from request to renderable response/action.
- Initialization handshake (`initialize` response only, not full workspace readiness) was 101.64 / 62.34 / 34.42 ms across rounds, median 62.34 ms; variation is dominated by warm OS cache and scheduling.
- Result sizes matched in all rounds: 132 completion items, 1 definition, 4 references, 4 formatting edits, 201 hover characters and 1 signature.

| Operation | Median round P50 | Median P95 | Median P99 | Median round mean |
|---|---:|---:|---:|---:|
| Hover | 15.553 ms | 16.246 ms | 16.397 ms | 15.502 ms |
| Completion | 15.140 ms | 17.377 ms | 18.091 ms | 15.252 ms |
| Definition | 15.686 ms | 16.426 ms | 16.509 ms | 15.638 ms |
| References | 15.537 ms | 16.348 ms | 16.542 ms | 15.642 ms |
| Formatting | 47.588 ms | 61.929 ms | 64.780 ms | 49.224 ms |
| Signature help | 15.581 ms | 16.413 ms | 16.730 ms | 15.567 ms |

- Boundary: Intel Core i5-14600K, Windows 11, `rustc 1.100.1` release example, unsaved revision of `crates/rc-core/src/multi.rs`; each round launches a fresh `rust-analyzer` sequentially, so OS file caches warm across rounds. The roughly 15 ms baseline includes thread/pipe scheduling and spin-polling in the sampling thread; it is **not** pure language-analysis time. This measures current UI-side request round trips and excludes OS input wakeup, GPU presentation and any same-method RSCode/VS Code comparison.
- Raw data: `benchmarks/results/rustcode-lsp-latency-20261222-r1.json`, `r2.json`, `r3.json`.

## 6. Metrics still required for a full performance claim

1. Cold and warm starts separately, a ready-to-work timestamp instead of only the window handle, and at least 20 samples.
2. Real-window input-to-present latency, GPU/display-side scroll frame P99, large-file open/highlight/save (including 50k+-line initial full tree-sitter parse and incremental scaling), search first-result and throughput; only headless CPU-side typing/scroll and same-binary incremental A/B data exist so far.
3. Git status/diff latency, terminal throughput and long-session memory (LSP round-trip latency is recorded above, but cross-editor and OS-input-to-present comparisons remain missing).
4. 90-second or longer steady-state and peak memory, plus package/installer size.
5. Multiple independent repeats and a CI regression gate (>10% regression blocks merges).

## 7. Known performance risks

- The pinned run's first-window time remains behind RSCode (~9.6%) and VS Code (~22.3%), and that round used an earlier plain-text build; the current tree-sitter-enabled GUI needs fresh startup sampling and profiling of glutin/OpenGL context creation and first-frame work.
- The current headless interactive baseline (plain-text P50/P99 1.948/2.233 ms; incremental tree-sitter Rust 4.734/5.639 ms) covers CPU-side work only and does not include real OpenGL/display presentation or RSCode/VS Code interaction comparisons yet.
- Single edits now reuse the syntax tree and rescan only changed ranges; multi-cursor, replace-all, multi-edit LSP changes or cache mismatches still fall back to full parsing, as do open/reload and first parse of large files. Forced Outline refresh on symbol-picker open and cancellable scans for very large files remain open.
- Immediate-mode layout/color runs need further caching; terminal history builds up to 2,000 `LayoutJob`s per frame.
- Disabling `accesskit` by default saves startup/memory cost, but accessibility needs a lazy or separately enabled implementation later.
