# RustCode Benchmark Report

> Date: 2026-12-22.
> Conclusion: a pinned, same-machine Windows comparison of **startup and idle process-tree memory** is now complete. RustCode's median idle process-tree Working Set is **145.25 MB**, 53.5% lower than RSCode (312.26 MB, about 2.15x lower) and 91.7% lower than VS Code (1746.16 MB, about 12.02x lower). RustCode's median time to first window is **346.86 ms**, however, which is 5.8% slower than RSCode (327.89 ms) and 17.1% slower than VS Code (296.17 ms). The evidence supports a clear memory advantage, not an overall or startup performance lead.

## 1. Pinned versions and environment

- CPU: Intel Core i5-14600K
- Host: DESKTOP-D1KIGFE
- OS: Windows 11, NT 10.0.26200, x64
- Rust: `rustc 1.100.1 (20ddd0171 2026-11-25)`, release profile
- RustCode: commit `a60e6fd`, built with `cargo build --release -p rc-app --features gui --offline`
- RSCode: `1.151.0.5` official Windows x64 ZIP, SHA-256 `bda955378a8b51e3e4481ce4b23425f1699152d5098457753d9d64132aff39f8`
- VS Code: `1.151.1` official Windows x64 archive, SHA-256 `4e6ab3d7468ea9c0aeb743c81a38af44031605be9e410f62d6f830ed5e46d75a`
- Portable editor installs live under `D:\rust\benchmark-tools` and are not vendored into the RustCode repository.

CPU frequency, power plan, display scaling and unrelated Windows background processes were not isolated or pinned. Treat this as a reproducible same-machine comparison, not an isolated laboratory ranking.

## 2. Same-machine GUI startup and process-tree memory

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File benchmarks\run-editor-startup-compare.ps1 `
  -RustCodeExecutable .\target\release\rustcode.exe `
  -RscodeExecutable D:\rust\benchmark-tools\rscode-1.151.0.5\rscode.exe `
  -VsCodeExecutable D:\rust\benchmark-tools\vscode-1.151.1\Code.exe `
  -WorkspaceFile D:\ep-work\rustcode-benchmark-workspace\main.txt `
  -WarmupSamples 1 -Samples 5 -ObservationSeconds 5 -Rounds 3
```

- Workspace: neutral directory `D:\ep-work\rustcode-benchmark-workspace` outside any Git/Cargo repository, containing only a 400-line, 29.6 KB `main.txt`, with no extensions, language server or Git indexer.
- RSCode and VS Code use isolated `--user-data-dir` / `--extensions-dir`, `--disable-extensions`, `--skip-welcome`, `--skip-release-notes` and `--disable-workspace-trust`; RustCode receives an isolated `RUSTCODE_CONFIG_DIR`.
- Sampling: 3 rounds with rotating editor order; per editor per round, 1 warmup + 5 measured launches, for **15 measured samples per editor**, all successful. Warm file cache; process-tree memory captured after 5 seconds.
- Timing: `Start-Process` to the first non-zero `MainWindowHandle`; memory is the sum of Working Set / Private Bytes for the launched process and all descendants.

| Median metric | RustCode `a60e6fd` | RSCode `1.151.0.5` | VS Code `1.151.1` |
|---|---:|---:|---:|
| Time to first window | 346.86 ms | 327.89 ms | 296.17 ms |
| Time to first window P95 | 390.65 ms | 362.03 ms | 314.75 ms |
| Process-tree Working Set at window | 57.86 MB | 345.75 MB | 576.25 MB |
| Process-tree Working Set after 5 s | **145.25 MB** | 312.26 MB | 1746.16 MB |
| Process-tree Private Bytes after 5 s | **373.77 MB** | 468.43 MB | 1464.19 MB |
| Process count after 5 s | **1** | 3 | 11 |
| Successful samples | 15 / 15 | 15 / 15 | 15 / 15 |

Interpretation:

- RustCode's 5-second process-tree Working Set is about **46.5%** of RSCode (53.5% lower) and **8.3%** of VS Code (91.7% lower). Private Bytes are 20.2% lower than RSCode and 74.5% lower than VS Code.
- RustCode is a single-process tree; the former `conhost.exe` was removed by `FreeConsole` in GUI mode and skipping `GitState` probes outside repositories.
- Time to first window remains slightly slower than RSCode/VS Code. It measures native window creation, not workspace-ready time, typing latency or frame time.
- The pre-optimization 3-round run measured 361.14 ms / 155.68 MB / 2 processes; the post-optimization run measured 346.86 ms / 145.25 MB / 1 process. The delta includes run-to-run noise and is directional evidence only.

Raw data: `benchmarks/results/desktop-compare-20261222-014806/comparison.json`, `comparison-summary.csv` and per-run `gui-startup-*.json` / `.csv`.

## 3. RustCode microbenchmarks (median of 3 runs)

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File benchmarks\run-micro.ps1 -Runs 3
```

| Benchmark | Description | Median run mean | Median P99 | Throughput |
|---|---|---:|---:|---:|
| `buffer/edit+undo` | Insert + undo on a 1000-line document | 12.213 µs | 31.10 µs | 81,876 ops/s |
| `buffer/open-50k-lines` | Pre-generated text → Rope (~3 MB) | 2.013 ms | 2.224 ms | 497 ops/s |
| `syntax/plain` | 300 Rust functions with lightweight highlighting | 512.5 µs | 639.0 µs | 1,951 ops/s |
| `search/rg-like` | Current repository, `max_results=1000` | 5.507 ms | 5.744 ms | 182 ops/s |
| `terminal/vt-5k-lines` | Parse 5k colored/CJK/emoji lines and snapshot text | 6.464 ms | 6.696 ms | 155 ops/s |

Raw data: `benchmarks/results/rustcode-micro-20261222-015402.json` / `.csv`. These are RustCode-only microbenchmarks and are not equivalent to RSCode/VS Code JavaScript or Electron workloads; they cannot establish a cross-editor ranking alone.

## 4. Metrics still required for a full performance claim

This comparison covers warm-cache first window and 5-second idle process-tree memory. A comprehensive claim still requires:

1. Cold and warm starts separately, at least 20 samples, plus a measured ready-to-work timestamp rather than only the window handle.
2. Typing latency P50/P99, scroll frame P99, large-file open/highlight/save, search first-result and throughput.
3. LSP completion/definition/references/formatting latency, Git status/diff latency, terminal throughput and long-session memory.
4. 90-second or longer steady-state and peak memory, plus package/installer size.
5. Three independent repeats; use a lead/superiority claim only when multiple metrics agree statistically, and add a CI regression gate (>10% regression blocks merges).

## 5. Known performance risks

- Every local edit currently reparses syntax and rebuilds the Outline; large files need deferred/incremental updates.
- First-window time is not yet ahead of RSCode/VS Code; egui/winit initialization and first-frame work need dedicated profiling.
- Immediate-mode layout and color runs need further caching to avoid rebuilding complex viewports each frame.
- The terminal renderer builds up to 2,000 history `LayoutJob`s per frame; long sessions need viewport virtualization.
