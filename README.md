# RustCode

> 用 Rust 从零构建的开源代码编辑器。目标：在界面与工作流上持续对标最新开源 VSCode，同时以可复现基准验证性能和资源占用优势。

[![CI](https://github.com/RickFang666/rustcode/actions/workflows/ci.yml/badge.svg)](https://github.com/RickFang666/rustcode/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#许可证)
[![Rust](https://img.shields.io/badge/rust-stable-orange.svg)](rust-toolchain.toml)

**简体中文** | [English](./README.en.md)

> **真实状态：早期开发版。** RustCode 已具备可日常试用的核心工作流，但还不是完整 VSCode 替代品。功能完成度见 [VSCode 功能对标矩阵](./docs/VSCode功能对标矩阵.md)；性能优势必须在与 VSCode/rscode 的同机基准跑完并公开结果后才能对外宣称。

## 目前能做什么

| 领域 | 已落地能力 |
|---|---|
| 编辑器核心 | Rope 文本缓冲、事务撤销/重做、多光标 `Ctrl+D`、Unicode 查找/替换、UTF-8 BOM 与 UTF-16 LE/BE 编码保留、原子保存 |
| 多文档与导航 | 多标签状态保留、未保存标签关闭确认（保存/不保存/取消）、外部修改自动重载/覆盖/保留提示、Quick Open `Ctrl+P`、命令面板 `Ctrl+Shift+P`、Go to Line `Ctrl+G`、文件符号 `Ctrl+Shift+O`、工作区符号 `Ctrl+T`、Outline |
| 工作区 | 惰性文件树、嵌套 `.gitignore`、新建/重命名/安全删除、后台全局搜索与原子替换、JSONC 设置与 `keybindings.json` |
| 界面 | egui/eframe 工作台、VSCode Dark Modern 布局、无边框标题栏、活动栏/侧边栏/标签/面包屑/状态栏/底部面板、官方 Codicons 图标 |
| 语言智能 | 后台 `rust-analyzer`、诊断、悬停、补全、定义、引用、格式化、重命名、代码动作、120ms 同步防抖、请求取消、过期响应丢弃与崩溃退避重启 |
| 任务与面板 | 兼容 `tasks.json`、变量替换、Process/Shell 任务、默认生成任务 `Ctrl+Shift+B`、终止进程树、输出通道、问题列表 |
| 集成终端 | portable-pty/ConPTY、真实 shell 会话、VT 仿真的屏幕与回滚缓冲、SGR 16/256/TrueColor、光标/擦除/滚动/备用屏、宽字符与流式 UTF-8、多终端标签、新建/切换/关闭/退出状态、聚焦后直接键盘输入/粘贴/Ctrl+C |
| Git | 后台状态、变更分组、统一 diff、暂存/取消暂存、提交、本地分支选择与安全切换、状态栏分支/↑↓同步状态、后台 Fetch/Pull(--ff-only)/Push/Sync、Stash 储藏/应用/弹出/删除与管理面板 |
| 主题 | 内置 Dark Modern，拖入 `.tmTheme` 导入 TextMate 颜色主题 |

## 还没有完成什么

- 完整 VSCode 扩展 API、扩展市场与 WASM 扩展宿主
- DAP 调试、断点、调用栈、变量与调试控制台
- Git 三方合并与冲突解决、blame、行内 diff
- 分屏编辑、标签拖拽排序、预览标签、多根工作区
- 终端选区/复制、链接识别与终端内搜索
- 非 Rust 语言的完整语法和语言服务器自动发现
- Remote SSH/WSL/Container、设置 UI、自动更新与安装包
- 与 VSCode/rscode 的正式同机横向基准

路线图见 [执行计划](./docs/执行计划.md)。

## 快速开始

需要 Rust stable。Windows GUI 使用 MSVC 工具链；启用 tree-sitter 还需要 C 编译器。详细依赖、离线环境和目录约定见 [开发环境](./docs/开发环境.md)。

```bash
# 构建带 GUI 的发布版
cargo build --release -p rc-app --features gui

# 启动 GUI（可传入文件或目录）
cargo run --release -p rc-app --features gui -- gui crates/rc-ui-egui/src/app.rs

# 命令行能力
cargo run -p rc-app -- check crates/rc-core/src/lib.rs
cargo run -p rc-app -- search "TextBuffer" crates/rc-core
cargo run -p rc-app -- cat crates/rc-core/src/lib.rs
cargo run -p rc-app --release -- bench
```

Windows 上可把 Rust 工具链、Cargo 缓存和便携工具放到空间更大的盘，例如：

```powershell
$env:RUSTUP_HOME = 'D:\rust\rustup'
$env:CARGO_HOME  = 'D:\rust\cargo'
$env:PATH        = "D:\rust\cargo\bin;$env:PATH"
```

## 常用快捷键

| 快捷键 | 功能 |
|---|---|
| `Ctrl+P` / `Ctrl+Shift+P` | Quick Open / 命令面板 |
| `Ctrl+Shift+F` / `Ctrl+H` | 工作区搜索 / 当前文件替换 |
| `Ctrl+Shift+O` / `Ctrl+T` | 文件符号 / 工作区符号 |
| `Ctrl+G` | 跳转到行或 `行:列` |
| `F1` / `F12` / `Shift+F12` | 悬停 / 定义 / 引用 |
| `F2` | 重命名符号 |
| `Ctrl+.` | 快速修复 / 代码动作 |
| `Shift+Alt+F` | 格式化文档 |
| `Ctrl+Shift+B` | 运行默认生成任务 |
| `Ctrl+Shift+M` / `Ctrl+Shift+U` / `Ctrl+\`` | 问题 / 输出 / 终端面板 |
| `Ctrl+\`` / `Ctrl+Shift+\`` | 切换终端 / 新建终端 |

## 架构

```text
egui/eframe 工作台（无 Electron / Chromium / Node）
  ├─ rc-core        Rope、事务、撤销、多光标、编码
  ├─ rc-syntax      tree-sitter（可选）+ 轻量高亮 + Rust 符号
  ├─ rc-search      gitignore 感知并行搜索与原子替换
  ├─ rc-workspace   JSONC 设置、快捷键、文件操作、tasks.json
  ├─ rc-tasks       任务变量解析、后台进程与进程树终止
  ├─ rc-lsp         stdio/JSON-RPC、多路复用、取消与过期响应过滤
  ├─ rc-git         status/diff/stage/commit/branches/checkout
  ├─ rc-terminal    portable-pty/ConPTY + 有状态 VT 仿真器
  ├─ rc-ui / rc-ui-egui  视图模型、主题、工作台和交互
  ├─ rc-ext         扩展清单、权限与命令注册表骨架
  └─ rc-app / rc-bench   CLI 与微基准
```

设计文档：[中文技术方案](./docs/技术方案.md) · [English Architecture](./docs/en/architecture.md)

## 验证

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --features rc-syntax/tree-sitter,rc-app/gui,rc-ui-egui/gui -- -D warnings
cargo test --workspace --offline
cargo test --workspace --features rc-syntax/tree-sitter,rc-ui-egui/gui --offline
cargo run -p rc-ui-egui --features gui --example advanced_lsp_smoke --offline
```

`advanced_lsp_smoke` 会启动真实 `rust-analyzer`，验证引用、跨文件重命名与格式化的完整往返；`lsp_restart_smoke` 会强制终止服务并验证退避重启与 hover 恢复。基准口径和当前数字见 [基准报告](./docs/基准报告.md)。

## 开源资产与 VSCode 参考

- 图标使用官方开源 **Codicons**（`@vscode/codicons`，CC-BY-4.0 / MIT），见 [THIRD_PARTY_NOTICES.md](./THIRD_PARTY_NOTICES.md)。
- 交互、布局和命令命名参考官方 [`microsoft/vscode`](https://github.com/microsoft/vscode) 源码；参考仓库只作为本地只读对照，不把 VSCode 源码混入 RustCode 仓库。记录见 [VSCode 参考仓库](./docs/参考VSCode.md)。
- RustCode 不包含 Microsoft 商标、产品 Logo 或远程服务。

## 文档

- [文档导航（中/英）](./docs/README.md)
- [VSCode 功能对标矩阵](./docs/VSCode功能对标矩阵.md) / [Feature Matrix (EN)](./docs/en/feature-matrix.md)
- [执行计划](./docs/执行计划.md) / [Roadmap (EN)](./docs/en/roadmap.md)
- [技术方案](./docs/技术方案.md) / [Architecture (EN)](./docs/en/architecture.md)
- [基准报告](./docs/基准报告.md) / [Benchmark Report (EN)](./docs/en/benchmark-report.md)
- [审阅记录](./docs/审查报告.md)

## 参与贡献

提交前请阅读 [CONTRIBUTING.md](./CONTRIBUTING.md) 与 [SECURITY.md](./SECURITY.md)。每个可验证改动都应包含测试、文档更新和独立本地提交。

## 许可证

RustCode 以 **MIT OR Apache-2.0** 双许可发布，详见 [LICENSE-MIT](./LICENSE-MIT) 与 [LICENSE-APACHE](./LICENSE-APACHE)。
