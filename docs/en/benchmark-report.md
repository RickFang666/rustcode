# RustCode Benchmark Report

> Date: 2026-12-22.
> Conclusion: a pinned same-machine Windows comparison of **startup and idle process-tree memory** is complete. With the `glow` OpenGL backend, RustCode's median 5-second process-tree Working Set is **75.93 MB**, 75.7% lower than RSCode (311.98 MB, about 4.11x lower) and 95.6% lower than VS Code (1737.62 MB, about 22.88x lower); Private Bytes are 158.62 MB versus RSCode 466.05 MB and VS Code 1472.43 MB. Time to first window is **362.57 ms**, however, which remains 9.6% slower than RSCode (330.68 ms) and 22.3% slower than VS Code (296.37 ms). The evidence confirms a major memory advantage, not a startup or overall performance lead.

## 1. Pinned versions and environment

- CPU: Intel Core i5-14600K; host: DESKTOP-D1KIGFE
- OS: Windows 11, NT 10.0.26200, x64
- Rust: `rustc 1.100.1 (20ddd0171 2026-11-25)`, release profile
- RustCode: commit `8000cc1` (eframe + glow OpenGL backend), release executable about 9.77 MB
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

| Median metric | RustCode `8000cc1` | RSCode `1.151.0.5` | VS Code `1.151.1` |
|---|---:|---:|---:|
| Time to first window | 362.57 ms | 330.68 ms | 296.37 ms |
| Time to first window P95 | 420.72 ms | 362.73 ms | 362.53 ms |
| Process-tree Working Set at window | 75.82 MB | 344.22 MB | 572.26 MB |
| Process-tree Working Set after 5 s | **75.93 MB** | 311.98 MB | 1737.62 MB |
| Process-tree Private Bytes after 5 s | **158.62 MB** | 466.05 MB | 1472.43 MB |
| Process count after 5 s | **1** | 3 | 11 |
| Successful samples | 15 / 15 | 15 / 15 | 15 / 15 |

Interpretation and backend tradeoff:

- RustCode's 5-second process-tree Working Set is about **24.3%** of RSCode (75.7% lower) and **4.4%** of VS Code (95.6% lower); Private Bytes are 66.0% and 89.2% lower respectively.
- Compared with the previous `a60e6fd` build using eframe's default wgpu/accesskit stack (1 process), switching to `glow` in `8000cc1` reduced Working Set from ~145.25 to 75.93 MB (-47.7%), Private Bytes from ~373.77 to 158.62 MB (-57.6%), and executable size from ~15.0 to 9.77 MB. Median first-window time moved from 346.86 to 362.57 ms (+15.7 ms across separate runs, with run-to-run noise). Glow is retained for the large memory/private/size gain; first-window and ready-time work remains an optimization target.
- Time to first window measures native window creation, not workspace-ready time, typing latency, frame time or LSP/Git latency.

Raw data (both rounds retained):

- Current glow: `benchmarks/results/desktop-compare-20261222-020312/comparison.json`, `comparison-summary.csv` and `gui-startup-*.json` / `.csv`
- Previous wgpu: `benchmarks/results/desktop-compare-20261222-014806/`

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

## 4. RustCode headless interactive render latency and debounced Outline (median of 3 runs)

```powershell
cargo build --release -p rc-ui-egui --features gui --example interactive_perf --offline
powershell -NoProfile -ExecutionPolicy Bypass -File benchmarks\run-interactive.ps1 -Runs 3 -Iterations 120
```

| Scenario | Workload | Median run mean | P50 | P95 | P99 | Throughput |
|---|---|---:|---:|---:|---:|---:|
| `ui/type-key-to-frame-2k-lines` | 2,000-line `.txt`; 120 synthetic `Key(X)` events | 2.126 ms | 2.098 ms | 2.266 ms | 2.498 ms | 470 ops/s |
| `ui/type-key-to-frame-rust-2k-functions` | 2,000 Rust functions; 120 synthetic `Key(X)` events with 120 ms Outline debounce | 2.825 ms | 2.816 ms | 3.090 ms | 3.320 ms | 354 ops/s |
| `ui/wheel-scroll-frame-10k-lines` | 10,000-line `.txt`; alternating wheel scroll | 1.129 ms | 1.118 ms | 1.272 ms | 1.398 ms | 886 ops/s |

### 4.1 Before/after Outline debounce (2,000-function Rust typing)

| Metric | Synchronous baseline | Debounced | Change |
|---|---:|---:|---:|
| Median run mean | 4.643 ms | 2.825 ms | **-39.2%** |
| P50 | 4.611 ms | 2.816 ms | **-38.9%** |
| P95 | 5.212 ms | 3.090 ms | **-40.7%** |
| P99 | 5.402 ms | 3.320 ms | **-38.5%** |
| Throughput | 215 ops/s | 354 ops/s | **+64.4%** |

- Environment: Intel Core i5-14600K, Windows 11 NT 10.0.26200 x64, `rustc 1.100.1`, release profile, 1280×800 viewport; 4 warmup frames + 120 measured samples per scenario per run, 3 runs = 360 measured samples/scenario.
- Integrity checks: both typing scenarios verified that all 120 synthetic key events changed the buffer; the scroll scenario verified real vertical offset movement with a 745.77 px maximum offset; the Rust Outline contained 2,000 symbols after the deferred flush.
- Debounce behavior: edits schedule a refresh 120 ms ahead and subsequent keys reset the deadline; one catch-up flush runs after idle. The separately measured catch-up frame is 3.197 ms for Rust and 0.556 ms for plain text (one flush per 120-key burst, ~0.027 ms/key amortized). “Go to Symbol in File” forces a fresh refresh before opening; document switches still rebuild immediately.
- Boundary: synthetic `RawInput` key/pointer/wheel events enter the real `handle_input`, update the buffer and current syntax, and render a complete headless egui workbench frame; scrolling drives the real row-virtualized `ScrollArea`. This is **CPU-side only** and excludes OS event-loop wakeup, GPU submission/presentation and display refresh, so it is not desktop end-to-end input latency or a cross-editor ranking.
- Interpretation: optimized plain-text, Rust Outline and scrolling CPU-side paths are all below the 8 ms target, though the deferred flush can still cause one short frame. Real-window input-to-present latency, tree-sitter on a large file, LSP/Git load, long sessions and same-method RSCode/VS Code comparisons remain pending.

Raw data:
- Pre-optimization baseline (`7c0eb6e`): `benchmarks/results/rustcode-interactive-20261222-030659.json` / `.csv`
- Optimized: `benchmarks/results/rustcode-interactive-20261222-031043.json` / `.csv`

## 5. Metrics still required for a full performance claim

1. Cold and warm starts separately, a ready-to-work timestamp instead of only the window handle, and at least 20 samples.
2. Real-window input-to-present latency, GPU/display-side scroll frame P99, large-file open/highlight/save (including tree-sitter/incremental parsing), search first-result and throughput; only the headless CPU-side typing/scroll baseline exists so far.
3. LSP completion/definition/references/formatting latency, Git status/diff latency, terminal throughput and long-session memory.
4. 90-second or longer steady-state and peak memory, plus package/installer size.
5. Multiple independent repeats and a CI regression gate (>10% regression blocks merges).

## 6. Known performance risks

- First-window time remains behind RSCode (~9.6%) and VS Code (~22.3%); glutin/OpenGL context creation and first-frame work need profiling.
- The headless interactive baseline (2.164 ms typing P50 / 2.429 ms P99) covers only the CPU-side `.txt` lightweight path; it does not include real OpenGL/display presentation or RSCode/VS Code comparison yet.
- Every local edit still reparses syntax; Outline rebuilds are debounced by 120 ms but the catch-up still runs synchronously inside a UI frame (~3.197 ms for 2,000 Rust functions), so very large files need incremental/background parsing.
- Immediate-mode layout/color runs need further caching; terminal history builds up to 2,000 `LayoutJob`s per frame.
- Disabling `accesskit` by default saves startup/memory cost, but accessibility needs a lazy or separately enabled implementation later.
