# Benchmark Report

> Date: 2026-12-21
> Conclusion: **No formal same-machine comparison against VS Code or rscode has been completed. Do not claim a performance lead.** These are RustCode baselines only.

## Environment

- CPU: Intel Core i5-14600K
- OS: Windows 11, NT 10.0.26200, x64
- Rust: `rustc 1.100.1 (20ddd0171 2026-11-25)`, release profile
- Syntax engine: lightweight `plain` highlighter (tree-sitter disabled)
- Raw data: `benchmarks/results/rustcode-micro-20261221-224055.json` (3 runs), `benchmarks/results/gui-startup-rustcode-20261221-224101.json` (5 samples)

The machine was not isolated, CPU frequency was not pinned and cold caches were not controlled. Treat these as local baselines, not a formal ranking.

## Microbenchmarks — median of 3 runs

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File benchmarks\run-micro.ps1 -Runs 3
```

| Benchmark | Description | Median run mean | Median P99 | Throughput |
|---|---|---:|---:|---:|
| `buffer/edit+undo` | Insert + undo on a 1000-line document | 11.215 µs | 17.80 µs | 89,159 ops/s |
| `buffer/open-50k-lines` | Pre-generated text → Rope (~3 MB) | 2.148 ms | 2.603 ms | 465 ops/s |
| `syntax/plain` | 300 Rust functions with lightweight highlighting | 506.9 µs | 611.5 µs | 1,973 ops/s |
| `search/rg-like` | Current repository, `max_results=1000` | 5.261 ms | 5.528 ms | 190 ops/s |
| `terminal/vt-5k-lines` | Parse 5k colored/CJK/emoji lines and snapshot text | 6.578 ms | 6.862 ms | 152 ops/s |

`rustcode bench --json` emits `meanUs`, `p50Us`, `p95Us`, `p99Us` and `opsPerSecond` for CI archival and regression tracking.

## GUI startup baseline — 5 samples

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File benchmarks\run-gui-startup.ps1 `
  -Name rustcode `
  -Executable .\target\release\rustcode.exe `
  -Arguments "gui,crates\rc-ui-egui\src\app.rs" `
  -Samples 5
```

| Metric | Result |
|---|---:|
| Successful samples | 5 / 5 |
| Median time to first non-zero `MainWindowHandle` | 360.71 ms |
| P95 for the same metric | 382.84 ms |
| Median main-process Working Set when the window appears | 14.59 MB |

Scope: timer begins at `Start-Process` and stops when the main window handle becomes non-zero. Only the RustCode main-process working set is recorded; the `rust-analyzer` child, filesystem cache and subsequent indexing are excluded. Samples are consecutive warm-cache starts.

## Required VS Code/rscode comparison protocol

1. Pin exact RustCode, VS Code and rscode revisions and use identical workspaces.
2. Fix power plan, scaling, extension set and OS build; close unrelated background processes.
3. Separate cold and warm starts, collect at least 20 samples and publish median/P95/P99 plus raw JSON/CSV.
4. Add process-tree RSS, typing latency P50/P99, scroll frame P99, large-file open/highlight/save, search first-result/throughput, LSP completion/definition/references/format latency, Git status/diff latency and package size.
5. Repeat at least three independent rounds; claim a lead only when results are statistically consistent across multiple metrics.

## Known performance risks

- Every local edit currently reparses syntax and rebuilds the Outline; large files need deferred/incremental updates.
- egui immediate-mode layout/color runs should be cached further.
- The terminal renderer currently creates up to 2,000 history `LayoutJob`s per frame and needs viewport virtualization for long sessions.
- Critical metrics should become a CI regression gate (block changes with >10% regression).
