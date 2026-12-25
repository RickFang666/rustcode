# RustCode Launch Kit

**English** | [简体中文](zh-CN/launch-kit.md)

## Position

**Keep your VS Code workflow. Lose the Electron memory.**

RustCode is a native Rust code editor for developers who like VS Code's editing model but want a smaller, low-memory native application. Lead with measured resource use and migration, not a claim of complete VS Code compatibility.

## Proof to show first

- Working Set snapshot: **103.19 MB** vs RSCode 318.00 MB vs VS Code 1,758.59 MB (`b02d4e0`, same Windows machine)
- Footprint headline: about **17x lower Working Set than VS Code** and **3.1x lower than RSCode**
- Idle process tree: **1 process** vs 3 for RSCode and 11 for VS Code
- `rustcode import-vscode` migration for settings, keybindings and snippets
- Native Rust, no Electron, LSP + DAP + Git + terminal + isolated WASM extension host
- Downloadable Windows, macOS universal and Linux preview packages

## 30-second demo script

1. Download and launch without installing Rust or Node.
2. Run `rustcode import-vscode` (or show the already-imported keybindings/settings).
3. Open the TypeScript/Rust demo workspace.
4. Show completion, go-to-definition, symbol highlights, command palette and minimap.
5. Open Source Control Quick Diff, terminal and one debug session.
6. Cut to the same-machine memory chart: 17x lighter than VS Code, 3.1x lighter than RSCode, one native process.
7. End with the GitHub release link and "Star / try / tell us what breaks".

## Show HN draft

**Title:** Show HN: RustCode – a native Rust editor with a VS Code-style workflow

**Body:** I built RustCode to explore how much of a practical code-editor workflow can run natively in Rust without Electron. It has multi-cursor editing, Tree-sitter Rust/JS/TS, LSP, DAP debugging, integrated terminal, Git Quick Diff, tasks and an isolated WASM extension host. In one Windows baseline it used 103 MB Working Set versus 1.76 GB for VS Code and ran as a single native process instead of an 11-process stack. It is an early preview, not a drop-in VS Code replacement. I would appreciate feedback on portability, daily Rust usage and what would make it worth switching to.

## Reddit / Rust community draft

I have been building RustCode, a native Rust editor with a familiar VS Code-style workflow. It is not claiming extension-market compatibility yet; the goal is a dependable low-memory core for Rust/TypeScript work, including LSP, debugging, Git, tasks, terminal and VS Code profile import. The first preview now has Windows, macOS universal and Linux packages. I would value testing and feedback on install, rendering, IME, language-server behavior and benchmark methodology.

## V2EX / Chinese draft

做了一个 Rust 原生代码编辑器 RustCode，目标是保留 VS Code 风格的编辑体验，但不带 Electron。已有 LSP、DAP 调试、Git Quick Diff、终端、任务和独立 WASM 扩展宿主。当前最明确的优势是内存：同机快照为 103 MB，VS Code 为 1.76 GB，并且 RustCode 只有一个原生主进程，VS Code 空闲时有 11 个进程。现在提供 Windows、macOS universal、Linux 预览包，欢迎试用并反馈安装、输入法、LSP 和稳定性问题。

## Launch checklist

- Verify every release asset downloads and has a matching SHA-256
- Pin the latest screenshot, performance chart and release link in README
- Post one clear demo video or GIF before asking for stars
- Reply to every early issue within a day
- Label starter tasks `good first issue` / `help wanted`
- Link every memory claim to the pinned same-machine baseline; avoid unmeasured startup claims
- Do not use fake stars, vote manipulation or misleading benchmark controls
