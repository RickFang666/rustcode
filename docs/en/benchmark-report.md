# RustCode Benchmark Report

> Date: 2026-12-22.
> Conclusion: a pinned same-machine Windows comparison of **startup and idle process-tree memory** is complete for the latest fully benchmarked GUI + tree-sitter build `2888978` (version `0.1.0+2888978`, eframe + glow OpenGL backend, GUI + tree-sitter, system CJK font fallback, language/Enter rules and language-query caches) against RSCode `1.151.0.5` and VS Code `1.151.1`. RustCode's median 5-second process-tree Working Set is **103.07 MB**, 67.3% lower than RSCode (314.98 MB, about 3.06× lower) and 94.0% lower than VS Code (1721.72 MB, about 16.70× lower); Private Bytes are **186.25 MB** versus RSCode 457.48 MB (59.3% lower) and VS Code 1473.19 MB (87.4% lower). Median time to first window is **373.97 ms**, 8.4% slower than RSCode (344.91 ms) and 26.5% slower than VS Code (295.74 ms); P95 is 435.99 ms, 16.2% above RSCode's 375.15 ms and 40.0% above VS Code's 311.37 ms. A `337aa9e` run 43 minutes earlier measured 344.66 ms first window and 103.11 MB Working Set, demonstrating substantial time-window variance for startup (343–374 ms) while memory stays near 103 MB; historical `ac868b7` (102.84 MB / 185.57 MB / 343.56 ms), `071e50c` and plain-text glow `8000cc1` remain in the report. The result confirms a large idle-memory advantage but no startup lead over RSCode or VS Code and no overall performance lead. A 3-round real `rust-analyzer` UI-side round-trip benchmark on the earlier `ac868b7` build (90 measured samples per operation) measured P50/P99 of 15.55/16.40 ms for hover, 15.14/18.09 ms for completion, 15.69/16.51 ms for definition, 15.54/16.54 ms for references, 15.58/16.73 ms for signature help and 47.59/64.78 ms for formatting; this includes IPC and response parsing but excludes OS input and GPU presentation. On current `2888978`, a same-binary headless CPU-side benchmark (3 runs × 120 samples, GUI + tree-sitter) measured 2.926/3.407 ms P50/P99 for key-to-frame on 2,000 plain-text lines and 0.377/0.510 ms for wheel-scroll on 10,000 lines; for 2,000 Rust functions, single-edit incremental updates plus line-indexed highlights achieved 8.880/8.862/9.895 ms mean/P50/P99 versus 28.526/28.532/30.509 ms with full reparsing per key (P50 -68.9%, P99 -67.6%, 3.21× throughput). A same-time control rebuild of `ac868b7` measured 2.789/8.916/0.346 ms P50: current Rust is 0.6% faster while plain typing/scroll are 4.9%/9.0% slower. The earlier apparent large regression against the hours-old `ac868b7` interactive numbers (1.948/4.734/0.305 ms) was mostly machine-time drift, as rebuilding that same source under current conditions reproduced ~2.8/8.9/0.35 ms; the historical values remain for traceability. This CPU-side benchmark excludes OS wakeup and GPU presentation. An intermediate feature check at `c4102e0` (multi-character bracket/surrounding pairs, 19:02–19:03) ran two alternating same-time 3×120 pairs against parent `9bd7cd8`; P50 deltas ranged from -3.5% to +1.3% and flipped direction between pairs, showing no systematic regression. The full desktop startup/memory baseline remains `2888978`; see section 4.3.

## 1. Pinned versions and environment

- CPU: Intel Core i5-14600K; host: DESKTOP-D1KIGFE
- OS: Windows 11, NT 10.0.26200, x64
- Rust: `rustc 1.100.1 (20ddd0171 2026-11-25)`, release profile
- RustCode (current run): commit `2888978` (version `0.1.0+2888978`, eframe + glow OpenGL backend, GUI + tree-sitter, system CJK font fallback, language/Enter rules and language-query caches), release executable `15,307,264 bytes` (about 14.60 MiB / 15.31 MB)
- RustCode (previous runs retained): `337aa9e` (version `0.1.0+337aa9e`, 344.66 ms / 103.11 MB startup-memory window), `ac868b7` (about 14.03 MB, historical startup/memory and interactive baseline) and `071e50c`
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
  -OutputDirectory D:\ep-work\rustcode\benchmarks\results `
  -ProfileRoot D:\rust\benchmark-profiles `
  -WarmupSamples 1 -Samples 5 -ObservationSeconds 5 -Rounds 3 -TimeoutSeconds 60
```

- Workspace: `D:\ep-work\rustcode-benchmark-workspace\main.txt` outside any Git/Cargo repository (400 lines, 29.6 KB), with no extensions, language server or Git indexer.
- RSCode and VS Code use isolated `--user-data-dir` / `--extensions-dir`, `--disable-extensions`, `--skip-welcome`, `--skip-release-notes` and `--disable-workspace-trust`; RustCode uses an isolated `RUSTCODE_CONFIG_DIR`.
- Sampling: 3 rounds with rotating editor order; per editor per round, 1 warmup + 5 measured launches, for **15 measured samples per editor**, all successful. Warm file cache; process-tree memory captured after 5 seconds.

| Median metric | RustCode `2888978` | RSCode `1.151.0.5` | VS Code `1.151.1` |
|---|---:|---:|---:|
| Time to first window | 373.97 ms | 344.91 ms | 295.74 ms |
| Time to first window P95 | 435.99 ms | 375.15 ms | 311.37 ms |
| Process-tree Working Set at window | 105.39 MB | 345.80 MB | 583.79 MB |
| Process-tree Working Set after 5 s | **103.07 MB** | 314.98 MB | 1721.72 MB |
| Process-tree Private Bytes after 5 s | **186.25 MB** | 457.48 MB | 1473.19 MB |
| Process count after 5 s | **1** | 3 | 11 |
| Successful samples | 15 / 15 | 15 / 15 | 15 / 15 |

Interpretation and backend tradeoff:

- RustCode\'s 5-second process-tree Working Set is about **32.7%** of RSCode (67.3% lower, 3.06×) and **6.0%** of VS Code (94.0% lower, 16.70×); Private Bytes are 59.3% and 87.4% lower respectively. Process-tree Working Set at window creation is also 69.5% / 82.0% lower.
- This round\'s median time to first window is 8.4% slower than RSCode and 26.5% slower than VS Code; P95 is 16.2% / 40.0% slower. The earlier `337aa9e` round 43 minutes before measured 344.66 ms vs RSCode 346.84 ms and VS Code 297.17 ms, with nearly identical memory (103.11 MB WS / 185.70 MB Private). Both raw rounds are retained: startup timing on this non-isolated machine has 8–10% time-window variance and should not be cherry-picked, while idle memory is stable around 103 MB.
- Compared with historical `ac868b7` (102.84 MB WS / 185.57 MB Private / 343.56 ms), current memory is within ±0.7 MB and startup timing is dominated by the same run-to-run variance; earlier `071e50c` (84.17 MB / 166.97 MB / 376.43 ms) and plain-text glow `8000cc1` (75.93 MB / 362.57 ms) remain for traceability. The earlier ~18.7 MB step matches the one-time 18.8 MB `msyh.ttc` read for CJK fallback.
- Time to first window measures native window creation, not workspace-ready time, typing latency, frame time or LSP/Git latency; 15 samples and a non-isolated machine leave P95 uncertain.

Raw data (current and historical rounds retained):

- Current tree-sitter GUI `2888978`: `benchmarks/results/desktop-compare-20261222-175426/comparison.json`, `comparison-summary.csv` and `gui-startup-*.json` / `.csv`
- Previous round `337aa9e` (43 minutes earlier): `benchmarks/results/desktop-compare-20261222-173348/comparison.json`, `comparison-summary.csv` and `gui-startup-*.json` / `.csv`
- Historical tree-sitter GUI `ac868b7`: `benchmarks/results/desktop-compare-20261222-133557/comparison.json`, `comparison-summary.csv` and `gui-startup-*.json` / `.csv`
- Earlier tree-sitter GUI `071e50c`: `benchmarks/results/desktop-compare-20261222-124338/comparison.json`, `comparison-summary.csv` and `gui-startup-*.json` / `.csv`
- Historical plain-text glow `8000cc1`: `benchmarks/results/desktop-compare-20261222-020312/comparison.json`, `comparison-summary.csv` and `gui-startup-*.json` / `.csv`
- Earlier wgpu: `benchmarks/results/desktop-compare-20261222-014806/`

## 3. RustCode microbenchmarks (median of 3 runs)

> Historical `ac868b7` measurements retained for traceability; microbenchmarks were not rerun for `337aa9e` in this refresh.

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
powershell -NoProfile -ExecutionPolicy Bypass -File benchmarks\run-interactive.ps1 -Runs 3 -Iterations 120 -SyntaxMode incremental
powershell -NoProfile -ExecutionPolicy Bypass -File benchmarks\run-interactive.ps1 -Runs 3 -Iterations 120 -SyntaxMode full
```

- Both modes run the same current-release (`2888978`) `interactive_perf.exe` from the `gui` feature (which enables tree-sitter). Each run uses 4 warmup inputs + 120 measured samples per scenario, for 360 measured samples/scenario across 3 runs. The script enforces `syntaxEngine=tree-sitter`, exactly `Iterations + 4 = 124` incremental reparses in incremental mode, and zero incremental reparses in the full baseline; all 120 synthetic edits reached the buffer and the post-run Outline refresh restored 2,000 Rust symbols.
- `incremental-edit`: each `DocumentState` keeps a persistent `SyntaxSession` and UTF-8 source mirror. A single-edit transaction produces a `SourceEdit` passed to `Tree::edit` and `Parser::parse(Some(&tree))`. The engine expands affected areas from `changed_ranges` plus the edited line, shifts/drops only cached byte highlights overlapping those ranges, rescanning just affected nodes before one byte-to-character conversion; `EditorView` then uses a per-line index to fetch only requested-line tokens.
- `full-reparse-baseline`: the same binary uses a benchmark-only switch that forces a fresh full tree-sitter parse and full highlight extraction on every key, keeping the A/B comparison on identical hardware and binary.

| Scenario | Scale and mode | Median run mean | P50 | P95 | P99 | Throughput |
|---|---|---:|---:|---:|---:|---:|
| `ui/type-key-to-frame-2k-lines` | 2,000-line `.txt`; 120 synthetic `Key(X)` | 2.941 ms | 2.926 ms | 3.192 ms | 3.407 ms | 340 ops/s |
| `ui/type-key-to-frame-rust-2k-functions` | 2,000 Rust functions; incremental parse + line-indexed highlights + background Outline | **8.880 ms** | **8.862 ms** | **9.481 ms** | **9.895 ms** | **113 ops/s** |
| `ui/wheel-scroll-frame-10k-lines` | 10,000-line `.txt`; alternating wheel scroll | 0.370 ms | 0.377 ms | 0.425 ms | 0.510 ms | 2,700 ops/s |

### 4.1 Same-binary Rust full-reparse vs incremental-update A/B

| Metric (2,000 functions, 120 key events) | Full reparse per key | Single-edit incremental + line index | Change |
|---|---:|---:|---:|
| Median run mean | 28.526 ms | **8.880 ms** | **-68.9%** |
| P50 | 28.532 ms | **8.862 ms** | **-68.9%** |
| P95 | 29.507 ms | **9.481 ms** | **-67.9%** |
| P99 | 30.509 ms | **9.895 ms** | **-67.6%** |
| Throughput | 35.1 ops/s | **112.6 ops/s** | **3.21× (+220.8%)** |

- Correctness: both typing scenarios verify all 120 synthetic `Key(X)` events reached the buffer; incremental mode reused the tree for all 124 edits (4 warmup + 120 measured), and the post-run Outline debounce still restored 2,000 Rust symbols. `rc-syntax` also checks incremental results equal a fresh parse across insertions, deletions, replacements, mixed CJK/ASCII lines and structural edits.
- Boundary: Intel Core i5-14600K, Windows 11 NT 10.0.26200 x64, `rustc 1.100.1`, release profile, 1280×800 viewport. Synthetic `RawInput` enters the real `handle_input` and renders a complete headless egui workbench frame; the wheel scenario drives the real row-virtualized `ScrollArea` with a 745.77 px maximum offset. This is **CPU-side only**, excluding OS event-loop wakeup, GPU submission/presentation and display refresh, and is not desktop end-to-end latency or a cross-editor ranking.
- Same-time control and correction: the earlier `ac868b7` measurements from 03:53 were 1.948/2.233 ms plain, 4.734/5.639 ms incremental Rust and 0.305/0.381 ms scroll (P50/P99). Rebuilding the same `ac868b7` commit at 17:50 reproduced 2.789/3.401 ms plain, 8.916/9.970 ms Rust and 0.346/0.468 ms scroll, so that historical gap was primarily machine/time-window drift, not a large code regression. Against the same-time `ac868b7` control, current `2888978` is 0.6% faster on Rust P50, 4.9% slower on plain typing and 9.0% slower on scroll; the cache optimization improved the preceding `337aa9e` optimized sequence (`174232` → `174900`) on all three P50s (2.986→2.926 ms, 8.879→8.862 ms, 0.392→0.377 ms). Further reducing the small plain/scroll overhead remains useful but is no longer described as a major regression.
- Interpretation: the current GUI\'s tree-sitter incremental path beats full reparsing by 3.21× at P50; real-window presentation, first full parse of very large files, concurrent LSP/Git load and long sessions still need measurement.

### 4.2 Historical Outline background-worker path (retained)

An earlier plain-highlighter GUI build (before tree-sitter was enabled for GUI) first optimized Outline: 2,000-function Rust typing improved from synchronous per-key rebuild P50/P99 4.611/5.402 ms to a 120 ms debounce plus generation-guarded background worker at 2.730/3.138 ms, with a 2.029 ms due UI frame and 2.053 ms worker completion. Raw results remain in `benchmarks/results/rustcode-interactive-20261222-031529.json` / `.csv` (with `030659` synchronous and `031043` debounced-synchronous intermediates). These historical numbers are not included in the current tree-sitter A/B figures above.

Raw data:
- Current `2888978` incremental mode: `benchmarks/results/rustcode-interactive-20261222-174900.json` / `.csv`
- Current `2888978` full-reparse baseline: `benchmarks/results/rustcode-interactive-full-reparse-20261222-175201.json` / `.csv`
- Same-time `ac868b7` control rebuild: `benchmarks/results/rustcode-interactive-ac868b7-same-time-20261222-175038.json` / `.csv`
- Earlier `337aa9e` incremental runs: `benchmarks/results/rustcode-interactive-20261222-174150.json` / `.csv`, `rustcode-interactive-20261222-174232.json` / `.csv`
- Earlier `337aa9e` full baseline: `benchmarks/results/rustcode-interactive-full-reparse-20261222-174212.json` / `.csv`
- Historical `ac868b7` morning runs: `benchmarks/results/rustcode-interactive-20261222-035330.json` / `.csv`, `rustcode-interactive-full-reparse-20261222-035345.json` / `.csv`
- Historical Outline worker: `benchmarks/results/rustcode-interactive-20261222-031529.json` / `.csv`

### 4.3 Multi-character language-pair feature check: `c4102e0` vs `9bd7cd8` same-time control (2026-12-22 19:02–19:03)

> Purpose: verify that multi-character `brackets`/`surroundingPairs` and the single-character fast-path refactor do not regress typing or scrolling. Only the headless CPU-side interactive benchmark was rerun here; GUI startup/memory still uses the complete `2888978` desktop comparison and must not be conflated with this intermediate check.

- Method: built release-profile `interactive_perf.exe` for current commit `c4102e0` and parent `9bd7cd8` on the same machine, then ran two consecutive pairs in order current → parent → current → parent, each with 3 runs × 120 samples. Both sides enabled `gui`/tree-sitter and passed the harness checks for 124 incremental tree reuses, 120 synthetic edits, 2,000 restored Outline symbols and real scroll movement.
- Result: P50 deltas ranged from -3.5% to +1.3% and changed direction between pairs (pair 1: current slightly slower on plain/scroll, faster on Rust; pair 2: current faster on plain, slightly slower on Rust/scroll). There is no consistent systematic regression, and the spread is at or below the time-window/run-to-run variance observed in this session.

| Scenario (median P50) | Pair 1 `c4102e0` | Pair 1 `9bd7cd8` | Change | Pair 2 `c4102e0` | Pair 2 `9bd7cd8` | Change |
|---|---:|---:|---:|---:|---:|---:|
| 2,000-line plain-text typing | 2.942 ms | 2.927 ms | +0.5% | 2.861 ms | 2.965 ms | -3.5% |
| 2,000-function Rust incremental typing | 9.028 ms | 9.104 ms | -0.8% | 8.985 ms | 8.886 ms | +1.1% |
| 10,000-line wheel scrolling | 0.374 ms | 0.378 ms | -1.1% | 0.383 ms | 0.378 ms | +1.3% |

- P99 is more sensitive to noise in short runs and also flips direction: pair 1 measured +11.8%/-8.6%/-18.3% for plain/Rust/scroll, while pair 2 measured -6.2%/+0.7%/-1.0%. A single pair's P99 therefore cannot establish either an improvement or a regression, nor an interactive advantage over another editor.
- Pre-optimization diagnostic (raw rounds retained): the first `CharacterPair` implementation repeatedly parsed single-character `String` tokens while scanning brackets and allocated a selection-offset list for every closing-token check. Against same-time control `185900`, the unoptimized `185552`/`185850` rounds measured plain-text P50 3.676/3.658 ms (control 2.856 ms) and Rust 9.819/9.714 ms (control 8.751 ms). Converting purely single-character configurations once into a stack `SingleCharPairs` fast path and adding an allocation-free precheck before closing overtype restored the noise-level parity shown above; the pre-optimization rounds are retained only for traceability, not as the current result.
- Raw data:
  - Pair 1 current `c4102e0`: `benchmarks/results/rustcode-interactive-20261222-190234.json` / `.csv`
  - Pair 1 parent `9bd7cd8`: `benchmarks/results/rustcode-interactive-9bd7cd8-same-time-20261222-190243.json` / `.csv`
  - Pair 2 current `c4102e0`: `benchmarks/results/rustcode-interactive-20261222-190309.json` / `.csv`
  - Pair 2 parent `9bd7cd8`: `benchmarks/results/rustcode-interactive-9bd7cd8-same-time-20261222-190319.json` / `.csv`
  - Pre-optimization diagnostic: `benchmarks/results/rustcode-interactive-20261222-185552.json` / `.csv`, `rustcode-interactive-20261222-185850.json` / `.csv`, and `rustcode-interactive-9bd7cd8-preoptimization-20261222-185900.json` / `.csv`

## 5. Real rust-analyzer LSP round-trip latency (3 rounds)

```powershell
cargo run --release -p rc-ui-egui --features gui --offline --example lsp_latency_bench -- benchmarks/results/rustcode-lsp-latency-20261222-r1.json
```

- These measurements were recorded on the earlier `ac868b7` build and were not rerun for `337aa9e` in this refresh.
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

1. Cold starts and a ready-to-work timestamp instead of only the window handle, with at least 20 samples (the warm-cache window comparison currently has 15).
2. Real-window input-to-present latency, GPU/display-side scroll frame P99, large-file open/highlight/save (including 50k+-line initial full tree-sitter parse and incremental scaling), search first-result and throughput; only headless CPU-side typing/scroll and same-binary incremental A/B data exist so far.
3. Git status/diff latency, terminal throughput and long-session memory (LSP round-trip latency is recorded above, but cross-editor and OS-input-to-present comparisons remain missing).
4. 90-second or longer steady-state and peak memory, plus package/installer size.
5. Multiple independent repeats and a CI regression gate (>10% regression blocks merges).

## 7. Known performance risks

- Current `2888978` median/P95 time to first window is 373.97/435.99 ms, 8.4%/16.2% behind RSCode and 26.5%/40.0% behind VS Code in this round, while the `337aa9e` round 43 minutes earlier measured 344.66 ms median; reduce time-window variance with isolated power/CPU conditions and continue profiling glutin/OpenGL context creation and first-frame work alongside ready-to-work time.
- Current `2888978` headless interactive P50/P99 is 2.926/3.407 ms for plain typing, 8.862/9.895 ms for incremental Rust and 0.377/0.510 ms for scroll. Against the same-time `ac868b7` control rebuild (2.789/8.916/0.346 ms P50) this is -0.6% on Rust, +4.9% on plain typing and +9.0% on scroll; machine-time drift explains the much larger apparent gap versus the morning run. Continue trimming per-key snippet/frame work and add real OpenGL/display and cross-editor interaction measurements.
- Single edits now reuse the syntax tree and rescan only changed ranges; multi-cursor, replace-all, multi-edit LSP changes or cache mismatches still fall back to full parsing, as do open/reload and first parse of large files. Forced Outline refresh on symbol-picker open and cancellable scans for very large files remain open.
- Immediate-mode layout/color runs need further caching; terminal history builds up to 2,000 `LayoutJob`s per frame.
- Disabling `accesskit` by default saves startup/memory cost, but accessibility needs a lazy or separately enabled implementation later.
