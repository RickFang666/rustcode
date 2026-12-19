# RustCode

> 用 Rust 编写、功能对标 VSCode、性能对标社区 Rust 编辑器的代码编辑器。

[![CI](https://github.com/your-org/rustcode/actions/workflows/ci.yml/badge.svg)](../../actions)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](./Cargo.toml)

## 项目状态

**M0 骨架已完成**：多 crate workspace、文本缓冲（Rope + 事务 + 撤销）、tree-sitter 语法高亮、
缓冲内查找、词边界移动、括号配对、自动缩进、注释切换、行尾保持、
gitignore 感知的并行工作区搜索、LSP 客户端（含端到端集成测试）、扩展宿主骨架、
终端 PTY 抽象、视图模型与 ANSI 渲染器。

**M1 图形界面已可用（egui/eframe 后端）**：打开文件、语法着色、行号、光标行高亮、
虚拟化滚动、ASCII 输入、退格/删除、Shift 选区、中文输入法预编辑/提交、撤销/重做、
Ctrl+S 保存、命令面板（Ctrl+Shift+P）、查找/替换（Ctrl+F / Ctrl+H）。

**工作区与语言智能**：多标签页、资源管理器、Quick Open（Ctrl+P）、工作区搜索/替换（Ctrl+Shift+F/H）、
多光标（Ctrl+D）、用户/工作区设置与快捷键、后台 rust-analyzer（诊断、F1 悬停、F12 转到定义、Ctrl+Space 补全）。

**界面**：按 VSCode Dark Modern 布局实现标题/菜单栏、活动栏、侧边栏、标签页、面包屑、状态栏，
以及查找、命令面板、补全和悬停浮层。

**Git**：活动栏源代码管理视图、分支、暂存/未暂存变更列表与状态栏分支显示（后台刷新）。GPUI 因 crates.io 发布包缺少
`gpui_platform` 依赖暂不可用，`rc-ui` 抽象层保持可替换。

## 构建要求

- Rust stable（本仓库带 `rust-toolchain.toml`）
- **默认特性不需要 C 编译器**，任何平台都能直接构建
- GUI（M1，GPUI）在 Windows 上需要 **MSVC 工具链**（Visual Studio Build Tools + Windows SDK）；GNU 工具链只能构建当前的纯 Rust 部分。\n- 若启用 tree-sitter（推荐），需要本机有 C 编译器：
  - Windows：MSVC Build Tools 或 MinGW-w64（`gcc` 在 PATH 中）
  - macOS：Xcode Command Line Tools
  - Linux：`gcc` / `clang`

```bash
# 默认构建（零 C 依赖，使用内置简易高亮器）
cargo build --release

# 启用 tree-sitter 语法高亮（需要 C 编译器）
cargo build --release --features rc-syntax/tree-sitter

# Windows GNU 工具链 + MinGW 时，需要先设置（rustc 仍使用自带 rust-lld 链接）：
#   $env:CC_x86_64_pc_windows_gnu = "D:/rust/mingw64/bin/gcc.exe"
#   $env:AR_x86_64_pc_windows_gnu = "D:/rust/mingw64/bin/ar.exe"
```

## 快速开始

```bash
# 图形界面（Windows 需要 MSVC 工具链）
cargo +stable-x86_64-pc-windows-msvc run --release -p rc-app --features gui -- gui crates/rc-core/src/lib.rs

# 语法高亮预览（带行号与光标行标记）
cargo run -p rc-app -- cat crates/rc-core/src/buffer.rs

# 语法检查与统计
cargo run -p rc-app -- check crates/rc-syntax/src/tree_sitter_engine.rs

# 全局搜索（尊重 .gitignore，二进制文件自动跳过）
cargo run -p rc-app -- search "TextBuffer" crates/

# 微基准（编辑 / 语法 / 搜索）
cargo run -p rc-app -- bench

# 核心编辑能力演示（编辑/撤销/注释切换/查找/括号配对）
cargo run -p rc-app -- demo
```

## 架构一览

```
UI 进程（渲染 / 输入 / 编辑器状态机）  ←→  扩展宿主进程（WASM 沙箱）
        │  只读快照（零拷贝）                      │ JSON-RPC
        ├── 工作线程池：语法解析 / 搜索 / IO          ├── 语言服务器进程 × N（LSP）
        └── 文件监视 / Git / 终端 PTY               └── 调试适配器进程（DAP）
```

详细设计见 [`docs/技术方案.md`](./docs/技术方案.md)，版本计划见 [`docs/里程碑.md`](./docs/里程碑.md)。

## Crate 结构

| Crate | 职责 |
|---|---|
| `rc-proto` | 进程间消息定义与 JSON-RPC 分帧 |
| `rc-core` | 文本缓冲、事务、撤销历史、多光标选择 |
| `rc-syntax` | tree-sitter 解析与高亮（含零依赖兜底实现） |
| `rc-search` | 并行工作区搜索（尊重 .gitignore） |
| `rc-lsp` | LSP 客户端（stdio、超时、通知旁路） |
| `rc-workspace` | JSONC 设置、快捷键、文件监视 |
| `rc-ext` | 扩展清单、命令注册表、扩展宿主 |
| `rc-terminal` | PTY 抽象（ConPTY 接入点） |
| `rc-ui` | 视图模型、样式、主题、headless ANSI 渲染 |
| `rc-bench` | 微基准 |
| `rc-app` | CLI 入口 |

## 技术选型

| 领域 | 选型 |
|---|---|
| 语言 | Rust stable |
| UI | egui/eframe（M1 已接入）；GPUI 保留为可替换后端 |
| 文本 | ropey（Rope + 不可变快照） |
| 语法 | tree-sitter（可选特性）+ 简易词法兜底 |
| 语义 | LSP（自研轻客户端） |
| 扩展 | wasmtime WASM 沙箱（M2） |
| 搜索 | 自研 gitignore 遍历 + 并行 regex 匹配 |
| 终端 | ConPTY / portable-pty（M2） |
| 文件监视 | 轮询实现（M1 接入原生 API） |

## 开发

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## 第三方开源资产

- 图标采用 VSCode 官方开源 Codicons（@vscode/codicons，CC-BY-4.0 / MIT），已内嵌字体并生成 746 项图标映射。详见 THIRD_PARTY_NOTICES.md。

## License

MIT OR Apache-2.0
