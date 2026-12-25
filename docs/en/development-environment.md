# Development Environment

**English** | [简体中文](../开发环境.md)

## Verified environment

- Date: 2026-12-26
- OS: Windows 11 x64
- Rust: stable `x86_64-pc-windows-msvc`
- GUI: egui/eframe 0.38
- Language server: real `rust-analyzer` + rustfmt
- Debug adapter: real `debugpy` 1.8.23 (Python 3.13, optionally installed on drive D)

RustCode does not depend on Node, Electron or Chromium. `rc-ui` stays renderer-agnostic; `rc-ui-egui` is the current backend.

## Dependencies

- Rust stable and Cargo
- Windows GUI: MSVC Build Tools + Windows SDK with a working C compiler (`cl.exe`), because the `gui` feature enables tree-sitter
- The default pure-CLI build does not enable tree-sitter or require a C compiler; one is needed only for `rc-syntax/tree-sitter` or GUI builds
- `advanced_lsp_smoke`: `rust-analyzer` and `rustfmt` rustup components
- Git for source control features
- Optional real-debug smoke: `debugpy` (install under `D:\rust\python-packages` and set `PYTHONPATH`)

## Build and run

```powershell
cargo build --release -p rc-app --features gui --offline
.\target\release\rustcode.exe gui crates\rc-ui-egui\src\app.rs

# Development build
cargo run -p rc-app --features gui -- gui crates\rc-ui-egui\src\app.rs
```

`target\release\rustcode.exe` is produced by `rc-app`. A release build without `--features gui` produces a CLI-only executable with the same filename, so rebuild with the GUI feature before launching the desktop app.

Keeping Rust and Cargo on a larger drive is supported:

```powershell
$env:RUSTUP_HOME      = 'D:\rust\rustup'
$env:CARGO_HOME       = 'D:\rust\cargo'
$env:RUSTUP_TOOLCHAIN = 'stable-x86_64-pc-windows-msvc'
$env:PATH             = "D:\rust\cargo\bin;$env:PATH"
```

## Quality gates

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --features rc-syntax/tree-sitter,rc-app/gui,rc-ui-egui/gui --offline -- -D warnings
cargo test --workspace --offline
cargo test -p rc-app --bin rustcode --offline
cargo test --workspace --features rc-syntax/tree-sitter,rc-ui-egui/gui --offline
cargo run -p rc-lsp --example rust_analyzer_smoke --offline
cargo run -p rc-ui-egui --features gui --example advanced_lsp_smoke --offline
cargo run -p rc-ui-egui --features gui --example configured_lsp_smoke --offline
cargo run -p rc-ui-egui --features gui --example extension_host_smoke --offline
cargo test -p rc-app --features gui --test extension_host_process --offline
cargo run --release -p rc-ui-egui --features gui --offline --example lsp_latency_bench -- benchmarks/results/rustcode-lsp-latency-20261222-r1.json
cargo run -p rc-app --release --offline -- bench
```

`advanced_lsp_smoke` opens an unsaved in-memory revision, so disk files are never modified. It verifies references, cross-file rename edits, formatting edits, signature help (including trigger characters and content-change retrigger), `semanticTokens/full` automatic open/change refreshes, a server-provided `InsertReplaceEdit`, a completion item whose documentation is resolved lazily with `completionItem/resolve`, and an `Instant` auto-import `additionalTextEdits` result from the real Rust language server. `configured_lsp_smoke` enables user-level trust in a temporary workspace, loads `.rustcode/lsp.json`, and uses the same executable as an external stdio fake server to verify initialization, document open and diagnostic publication. `extension_host_smoke` uses five WAT extensions to verify distinct worker PID, live configuration notifications, guest memory across business errors, status/log propagation, a 250 ms wall-clock timeout, hard cancellation and restart; the `rc-app` integration test verifies the hidden `rustcode extension-host` protocol entry point. `cargo test -p rc-app --bin rustcode --offline` runs five CLI unit tests, including VS Code profile import default-skip, forced-backup and dry-run cases. Production `rustcode.exe` enables isolation by default; set `RUSTCODE_DISABLE_EXTENSION_HOST_PROCESS=1` for the local-thread fallback, `RUSTCODE_EXTENSION_TIMEOUT_MS` (1–300 s, default 10 s) for the wall-clock timeout, or `RUSTCODE_EXTENSION_HOST_EXE` to override the worker binary. `lsp_latency_bench` runs a release build against real `rust-analyzer` for UI-side hover/completion/definition/references/formatting/signature round-trip statistics and writes a JSON report (5 warmups + 30 measured samples per round).

## Optional real debug adapter

DAP protocol and state-machine tests do not require an external debugger; the real Python debug smoke uses debugpy. Install it into a directory on drive D without modifying the global Python environment:

```powershell
python -m pip install --index-url https://pypi.org/simple --target D:\rust\python-packages debugpy
cargo run -p rc-dap --example debugpy_smoke --offline -- python D:\rust\python-packages
cargo run -p rc-ui-egui --features gui --example debugpy_workbench_smoke --offline -- python D:\rust\python-packages
```

Both smokes create a temporary Python file and verify a real breakpoint, locals, Watch, REPL, stepping and clean shutdown; the temporary directory is removed afterwards. A `launch.json` can point `debugAdapters.debugpy.env.PYTHONPATH` at the same directory.

## VS Code reference checkout

The local reference checkout lives outside the repository, conventionally at `D:\ep-work\reference\vscode`. Its pinned commit and update policy are documented in [VS Code Reference](./vscode-reference.md).
