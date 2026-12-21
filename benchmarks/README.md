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

## 3. GUI startup and memory baseline

RustCode:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File benchmarks\run-gui-startup.ps1 `
  -Name rustcode `
  -Executable .\target\release\rustcode.exe `
  -Arguments "gui,crates\rc-ui-egui\src\app.rs" `
  -Samples 10
```

Pass comma-separated arguments through `-Arguments "a,b,c"` so Windows PowerShell 5.1 preserves them as separate argv entries. The script measures time from `Start-Process` until `MainWindowHandle` becomes non-zero and records the launched process working set. It terminates only the process it launched.

VS Code comparison must use a pinned `Code.exe`, an isolated `--user-data-dir` and `--extensions-dir`, identical workspace and machine conditions. For example:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File benchmarks\run-gui-startup.ps1 `
  -Name vscode `
  -Executable "C:\Path\To\Microsoft VS Code\Code.exe" `
  -Arguments "--user-data-dir=D:\bench\vscode-user,--extensions-dir=D:\bench\vscode-ext,--disable-extensions,D:\ep-work\rustcode" `
  -Samples 10
```

For rscode, pass its executable and workspace arguments in the same way. Also record process-tree RSS separately (the current script records the main process only) and use identical warm/cold filesystem cache conditions.

## Rules

- Compare the exact same workspace, OS power plan, display scaling and extension set.
- Do not reuse an already-running editor instance for cold-start samples.
- Publish raw JSON/CSV, CPU/OS/version metadata and any excluded/outlier samples.
- Treat results as releasable only after at least 3 independent rounds and consistent methodology.
