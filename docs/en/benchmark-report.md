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

## 4. RustCode headless interactive render latency and background Outline worker (median of 3 runs)

```powershell
cargo build --release -p rc-ui-egui --features gui --example interactive_perf --offline
powershell -NoProfile -ExecutionPolicy Bypass -File benchmarks\run-interactive.ps1 -Runs 3 -Iterations 120
```

| Scenario | Workload | Median run mean | P50 | P95 | P99 | Throughput |
|---|---|---:|---:|---:|---:|---:|
| `ui/type-key-to-frame-2k-lines` | 2,000-line `.txt`; 120 synthetic `Key(X)` events | 2.124 ms | 2.111 ms | 2.258 ms | 2.344 ms | 471 ops/s |
| `ui/type-key-to-frame-rust-2k-functions` | 2,000 Rust functions; 120 synthetic `Key(X)` events with 120 ms debounce + background Outline | 2.758 ms | 2.730 ms | 2.991 ms | 3.138 ms | 363 ops/s |
| `ui/wheel-scroll-frame-10k-lines` | 10,000-line `.txt`; alternating wheel scroll | 1.118 ms | 1.120 ms | 1.249 ms | 1.314 ms | 894 ops/s |

### 4.1 Outline optimization path (2,000-function Rust typing)

| Metric | Synchronous per-key rebuild (`7c0eb6e`) | 120 ms debounce + sync flush (`ee21b80`) | Debounce + background worker (final) |
|---|---:|---:|---:|
| Median run mean | 4.643 ms | 2.825 ms | **2.758 ms** |
| P50 | 4.611 ms | 2.816 ms | **2.730 ms** |
| P95 | 5.212 ms | 3.090 ms | **2.991 ms** |
| P99 | 5.402 ms | 3.320 ms | **3.138 ms** |
| Throughput | 215 ops/s | 354 ops/s | **363 ops/s** |
| Due UI frame | Full Outline inside every key | 3.197 ms catch-up frame | **2.029 ms ordinary frame** (scan on thread) |

- Versus the synchronous baseline: P50 **-40.8%**, P99 **-41.9%**, throughput **+68.3%**. Versus the debounced synchronous-flush build: the UI catch-up frame drops 3.197 → 2.029 ms (**-36.5%**) and typing P99 drops 3.320 → 3.138 ms (-5.5%).
- Background implementation: after the debounce deadline a named `rc-outline-refresh` thread captures the document generation; results are applied only if that generation is still current, while edits during a scan discard stale results and reschedule for the newest buffer. Measured worker completion from trigger is 2.053 ms, almost fully overlapped with the 2.029 ms ordinary UI frame, so no extra full scan executes inside the UI frame.
- Correctness: “Go to Symbol in File” forces a synchronous refresh of the current buffer before opening; document switches cancel the previous task and rebuild immediately; the deferred result restores all 2,000 Rust symbols.
- Integrity and boundary: both typing scenarios verify all 120 synthetic key events reached the buffer; the wheel scenario verifies real offset movement with a 745.77 px maximum. Environment: Intel Core i5-14600K, Windows 11 NT 10.0.26200 x64, `rustc 1.100.1`, release profile, 1280×800 viewport; 4 warmup frames + 120 measured samples per scenario per run, 3 runs = 360 measured samples/scenario. Synthetic `RawInput` enters the real `handle_input` and renders a complete headless egui workbench frame; scrolling drives the real row-virtualized `ScrollArea`. This is **CPU-side only**, excluding OS wakeup, GPU submission/presentation and display refresh, and is not desktop end-to-end latency or a cross-editor ranking.
- Interpretation: optimized plain-text, Rust Outline and scroll paths are below the 8 ms CPU-side target, but every edit still reparses syntax and real-window input-to-present, tree-sitter on large files, LSP/Git load, long sessions and same-method RSCode/VS Code comparisons remain pending.

Raw data:
- Synchronous per-key rebuild baseline (`7c0eb6e`): `benchmarks/results/rustcode-interactive-20261222-030659.json` / `.csv`
- Debounced synchronous-flush intermediate (`ee21b80`): `benchmarks/results/rustcode-interactive-20261222-031043.json` / `.csv`
- Debounced background-worker final result: `benchmarks/results/rustcode-interactive-20261222-031529.json` / `.csv`

## 5. Metrics still required for a full performance claim

1. Cold and warm starts separately, a ready-to-work timestamp instead of only the window handle, and at least 20 samples.
2. Real-window input-to-present latency, GPU/display-side scroll frame P99, large-file open/highlight/save (including tree-sitter/incremental parsing), search first-result and throughput; only the headless CPU-side typing/scroll baseline exists so far.
3. LSP completion/definition/references/formatting latency, Git status/diff latency, terminal throughput and long-session memory.
4. 90-second or longer steady-state and peak memory, plus package/installer size.
5. Multiple independent repeats and a CI regression gate (>10% regression blocks merges).

## 6. Known performance risks

- First-window time remains behind RSCode (~9.6%) and VS Code (~22.3%); glutin/OpenGL context creation and first-frame work need profiling.
- The headless interactive baseline (2.164 ms typing P50 / 2.429 ms P99) covers only the CPU-side `.txt` lightweight path; it does not include real OpenGL/display presentation or RSCode/VS Code comparison yet.
- Every local edit still reparses syntax; Outline rebuilds are debounced by 120 ms and scanned on a background thread, but opening the symbol picker forces a synchronous refresh, and very large files still need incremental parsing plus cancellable/incremental scans.
- Immediate-mode layout/color runs need further caching; terminal history builds up to 2,000 `LayoutJob`s per frame.
- Disabling `accesskit` by default saves startup/memory cost, but accessibility needs a lazy or separately enabled implementation later.
