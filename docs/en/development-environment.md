# Development Environment

## Verified environment

- Date: 2026-12-21
- OS: Windows 11 x64
- Rust: stable `x86_64-pc-windows-msvc`
- GUI: egui/eframe 0.38
- Language server: real `rust-analyzer` + rustfmt

RustCode does not depend on Node, Electron or Chromium. `rc-ui` stays renderer-agnostic; `rc-ui-egui` is the current backend.

## Dependencies

- Rust stable and Cargo
- Windows GUI: MSVC Build Tools and Windows SDK
- `--features rc-syntax/tree-sitter`: a C compiler
- `advanced_lsp_smoke`: `rust-analyzer` and `rustfmt` rustup components
- Git for source control features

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
cargo test --workspace --features rc-syntax/tree-sitter,rc-ui-egui/gui --offline
cargo run -p rc-lsp --example rust_analyzer_smoke --offline
cargo run -p rc-ui-egui --features gui --example advanced_lsp_smoke --offline
cargo run -p rc-app --release --offline -- bench
```

`advanced_lsp_smoke` opens an unsaved in-memory revision, so disk files are never modified. It verifies references, cross-file rename edits and formatting edits returned by the real Rust language server.

## VS Code reference checkout

The local reference checkout lives outside the repository, conventionally at `D:\ep-work\reference\vscode`. Its pinned commit and update policy are documented in [VS Code Reference](./vscode-reference.md).
