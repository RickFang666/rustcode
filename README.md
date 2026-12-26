# RustCode

![RustCode — native Rust editor with a familiar VS Code workflow](assets/brand/banner.svg)

**English** | [简体中文](README.zh-CN.md)

[![CI](https://github.com/RickFang666/rustcode/actions/workflows/ci.yml/badge.svg)](https://github.com/RickFang666/rustcode/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)
[![Rust](https://img.shields.io/badge/rust-stable-orange.svg)](rust-toolchain.toml)
[![Release](https://img.shields.io/github/v/release/RickFang666/rustcode?include_prereleases&label=preview)](https://github.com/RickFang666/rustcode/releases/latest)
[![Status](https://img.shields.io/badge/status-preview-f59e0b.svg)](#project-status)

RustCode is a native code editor written in Rust, built around a VS Code-style workflow without Electron. It combines incremental editing, language intelligence, debugging, terminal, Git, tasks and isolated WASM extensions in a compact desktop application.

> **Project status:** early preview. Core editing and engineering workflows are usable, but RustCode is not yet a drop-in VS Code replacement or compatible with the VS Code extension marketplace.

![RustCode workbench showing the bundled TypeScript demo workspace](assets/screenshots/workbench.png)

## Why RustCode

- **Native performance, measured honestly.** The desktop release has no Electron runtime. In the latest complete same-machine baseline, RustCode used **103.19 MB Working Set** versus **318.00 MB for RSCode** and **1,758.59 MB for VS Code** at a five-second idle snapshot. That baseline is about 3.1x lower than RSCode and 17x lower than VS Code. The detailed benchmark report keeps every timing sample and limitation.
- **A familiar workbench.** Command Palette, Quick Open, split editors, tabs, minimap, Explorer, search, status bar, keybindings and VS Code-style JSONC configuration are built in. Primary menus, views, commands, settings and dialogs default to English; a few secondary status messages are still being migrated.
- **Engineering tools included.** LSP client, DAP debugging, integrated terminal, tasks, Git operations, diagnostics, output panels and Tree-sitter highlighting for Rust, JavaScript/JSX and TypeScript/TSX.
- **Designed for isolation and contribution.** WASM extension commands run in a separate extension-host process; architecture, feature status, benchmarks and development gates are documented in English and Chinese.

## Highlights

| Area | What works today |
|---|---|
| Editing | Rope buffers, transactional undo/redo, multi-cursor, Unicode search/replace, smart selection, bracket matching, folding, minimap, auto-closing pairs and language-aware indentation |
| Language intelligence | Hover, completion, definition, references, rename, formatting, document highlights, document links, semantic tokens, selection ranges and call hierarchy over LSP |
| Debugging | `launch.json`, breakpoints, call stack, variables, watch, REPL, stepping, exception filters and `debugpy` smoke coverage |
| Terminal | ConPTY-backed terminal, VT emulation, mouse reporting, bracketed paste, focus reporting, search, links and multiple tabs |
| Source control | Git status/diff/stage/unstage/commit, branches, fetch/pull/push/sync, stash, blame, merge-conflict tools and inline Quick Diff |
| Automation | Workspace tasks, inputs, background tasks, problem matchers, pre/post-debug tasks and compound debug configurations |
| Extensions | Manifest contributions, snippets, status-bar items and a separate WASM extension-host process with timeout, cancellation and restart |

See the [feature matrix](docs/en/feature-matrix.md) for verified details and known limits.

## Try RustCode

### Download the preview

[Download the latest release](https://github.com/RickFang666/rustcode/releases/latest). Preview 3 provides native packages for all three desktop platforms:

| Platform | Asset | Launch |
|---|---|---|
| Windows x64 | `RustCode-v0.1.0-preview.3-windows-x64.zip` | Run `rustcode.exe` |
| macOS universal (Intel + Apple Silicon) | `RustCode-v0.1.0-preview.3-macos-universal.tar.gz` | Open `RustCode.app` |
| Linux x64 | `RustCode-v0.1.0-preview.3-linux-x86_64.tar.gz` | Run `./rustcode` |

Each archive has an attached `.sha256` file. Verify with `Get-FileHash <archive> -Algorithm SHA256` on Windows or `sha256sum -c <file>.sha256` on Linux. The macOS preview is ad-hoc signed; on first launch use right-click **Open**, or run `xattr -dr com.apple.quarantine RustCode.app` if needed. Archives include bilingual READMEs, licenses, documentation and `examples/demo-workspace`.

### Build from source

Requirements: Rust stable and, for the Windows GUI, MSVC Build Tools with `cl.exe`. See the [development guide](docs/en/development-environment.md) for offline and custom-directory setups.

```bash
cargo build --release -p rc-app --features gui
cargo run --release -p rc-app --features gui -- gui examples/demo-workspace/src/workbench.ts
```

The bundled [demo workspace](examples/demo-workspace/README.md) is also used to produce the project screenshot.

### Import an existing VS Code profile

RustCode can copy `settings.json`, `keybindings.json` and `snippets` from a VS Code User directory. Existing files are skipped unless `--force` is supplied; replaced files are backed up in place.

```bash
# Auto-detect a standard VS Code, VS Code Insiders or VSCodium profile
rustcode import-vscode --dry-run
rustcode import-vscode

# Or point at a specific User directory (or a parent containing User/)
rustcode import-vscode --from "$APPDATA/Code" --force
```

See [Importing from VS Code](docs/migrate-from-vs-code.md) for limits and examples.

## Performance snapshot

![RustCode interactive input readiness probe](assets/benchmarks/interactive.svg)


![RustCode efficiency snapshot](assets/benchmarks/performance.svg)

Latest complete baseline: `b02d4e0`, measured on the same Windows machine against RSCode 1.151.0.5 and VS Code 1.151.1 with warm caches and extensions disabled.

| Metric | RustCode | RSCode | VS Code |
|---|---:|---:|---:|
| Working Set after 5 s | **103.19 MB** | 318.00 MB | 1,758.59 MB |
| Private Bytes after 5 s | **186.39 MB** | 457.54 MB | 1,464.62 MB |
| Idle process tree | **1 process** | 3 processes | 11 processes |
| First accepted editor input (interactive probe) | **840.63 ms** | 1,446.18 ms | 1,787.77 ms |

RustCode is roughly **17x lighter** than VS Code and **3.1x lighter** than RSCode on Working Set in this baseline, while running as a **single native process** instead of an 11-process editor stack. In a separate warm-cache five-sample interactive probe, RustCode accepted editor input in **840.63 ms** median versus **1,446.18 ms** for RSCode and **1,787.77 ms** for VS Code; a reverse-order three-sample check reproduced RustCode at **843.36 ms**. This measures first accepted input on the same file and machine, not a full ready-to-code benchmark. Raw samples, methodology and limitations are in the [benchmark report](docs/en/benchmark-report.md).

## Documentation

- [Documentation index](docs/README.md)
- [Roadmap](docs/en/roadmap.md)
- [Architecture](docs/en/architecture.md)
- [Feature matrix](docs/en/feature-matrix.md)
- [Language server setup](docs/en/language-servers.md)
- [WASM extension development](docs/en/extension-development.md)
- [Benchmark report](docs/en/benchmark-report.md)
- [Importing from VS Code](docs/migrate-from-vs-code.md)

Chinese documentation is available from the [中文文档导航](docs/zh-CN/README.md).

## Project status

RustCode is under active development. The current focus is turning the existing core into a dependable daily-use preview:

- standalone release packages and easier first-run setup
- reliable session restoration, IME input and crash recovery
- one-command migration from VS Code settings, keybindings and snippets
- a polished Rust development workflow with automatic `rust-analyzer` setup
- broader interactive performance benchmarks on the latest commit

Not yet implemented: full VS Code Extension API/marketplace compatibility, Remote SSH/WSL/Container, automatic updates, signed installers, complete multi-root isolation and broad non-Rust Tree-sitter coverage.

## Contributing

Bug reports, benchmark reproductions, documentation fixes and focused pull requests are welcome. Start with [CONTRIBUTING.md](CONTRIBUTING.md), the [roadmap](docs/en/roadmap.md) and issues labelled `good first issue` or `help wanted`.

All new commits and pull requests should use English titles and descriptions. Bilingual documentation is maintained in English first, with a Simplified Chinese translation and language switchers on every paired page.

## License

Licensed under either of:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT License ([LICENSE-MIT](LICENSE-MIT))

at your option. Third-party notices are recorded in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

RustCode is an independent open-source project and is not affiliated with Microsoft or the VS Code project.
