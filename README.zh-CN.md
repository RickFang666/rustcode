# RustCode

![RustCode — 拥有熟悉 VS Code 工作流的原生 Rust 编辑器](assets/brand/banner.svg)

[English](README.md) | **简体中文**

[![CI](https://github.com/RickFang666/rustcode/actions/workflows/ci.yml/badge.svg)](https://github.com/RickFang666/rustcode/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#许可证)
[![Rust](https://img.shields.io/badge/rust-stable-orange.svg)](rust-toolchain.toml)
[![Release](https://img.shields.io/github/v/release/RickFang666/rustcode?include_prereleases&label=preview)](https://github.com/RickFang666/rustcode/releases/latest)
[![Status](https://img.shields.io/badge/status-preview-f59e0b.svg)](#项目状态)

RustCode 是用 Rust 从零构建的原生代码编辑器，采用熟悉的 VS Code 交互方式，但不依赖 Electron。它将增量编辑、语言智能、调试、终端、Git、任务系统和隔离运行的 WASM 扩展集成到一个紧凑的桌面应用中。

> **项目状态：** 早期预览版。核心编辑和工程工作流已经可以试用，但 RustCode 目前还不是 VS Code 的直接替代品，也不兼容 VS Code 扩展市场。

![RustCode 工作台与内置 TypeScript 演示工作区](assets/screenshots/workbench.png)

## 为什么选择 RustCode

- **原生性能，诚实测量。** 桌面版本不包含 Electron 运行时。在最近一次完整的同机基线中，RustCode 启动 5 秒后的 Working Set 为 **103.19 MB**，RSCode 为 **318.00 MB**，VS Code 为 **1,758.59 MB**。在该基线中，内存约为 RSCode 的 1/3.1、VS Code 的 1/17。完整基准报告保留全部计时样本和限制说明。
- **熟悉的 VS Code 式工作台。** 内置命令面板、Quick Open、并排编辑组、标签页、缩略图、资源管理器、搜索、状态栏、快捷键和 VS Code 风格 JSONC 配置。主要菜单、视图、命令、设置和对话框默认使用英文；少量次要状态消息仍在迁移中。
- **开箱即用的工程工具。** 包含 LSP 客户端、DAP 调试、集成终端、任务系统、Git、诊断、输出面板，以及 Rust、JavaScript/JSX、TypeScript/TSX 的 Tree-sitter 语法高亮。
- **重视隔离与协作。** WASM 扩展命令运行在独立扩展宿主进程中；架构、功能状态、基准和开发门禁均提供中英文文档。

## 当前能力

| 领域 | 已落地能力 |
|---|---|
| 编辑 | Rope 缓冲、事务撤销/重做、多光标、Unicode 查找替换、智能选择、括号匹配、折叠、缩略图、自动闭合和语言感知缩进 |
| 语言智能 | 基于 LSP 的悬停、补全、定义、引用、重命名、格式化、文档符号高亮、文档链接、语义 Token、选择范围和调用层级 |
| 调试 | `launch.json`、断点、调用栈、变量、监视、REPL、单步、异常过滤器和 `debugpy` 冒烟验证 |
| 终端 | ConPTY 终端、VT 仿真、鼠标上报、Bracketed Paste、焦点上报、查找、链接和多标签 |
| 源代码管理 | Git 状态、差异、暂存/取消暂存、提交、分支、Fetch/Pull/Push/Sync、Stash、Blame、合并冲突工具和行内 Quick Diff |
| 自动化 | 工作区任务、inputs、后台任务、问题匹配器、调试前后任务和复合调试配置 |
| 扩展 | 清单贡献、代码片段、状态栏项，以及支持超时、取消和重启的独立 WASM 扩展宿主 |

详细能力与边界见 [功能对标矩阵](docs/VSCode功能对标矩阵.md)。

## 试用 RustCode

### 下载预览版

[下载最新版本](https://github.com/RickFang666/rustcode/releases/latest)。Preview 2 提供 Windows、macOS 和 Linux 桌面包：

| 平台 | 文件 | 启动方式 |
|---|---|---|
| Windows x64 | `RustCode-v0.1.0-preview.2-windows-x64.zip` | 运行 `rustcode.exe` |
| macOS universal（Intel + Apple Silicon） | `RustCode-v0.1.0-preview.2-macos-universal.tar.gz` | 打开 `RustCode.app` |
| Linux x64 | `RustCode-v0.1.0-preview.2-linux-x86_64.tar.gz` | 运行 `./rustcode` |

每个包都附带 `.sha256` 校验文件。Windows 可用 `Get-FileHash <文件> -Algorithm SHA256`，Linux 可用 `sha256sum -c <文件>.sha256`。macOS 预览包使用 ad-hoc 签名；首次打开请右键选择“打开”，必要时执行 `xattr -dr com.apple.quarantine RustCode.app`。压缩包包含中英文 README、许可证、文档和 `examples/demo-workspace`。

### 从源码构建

需要 Rust stable；Windows GUI 还需要带 `cl.exe` 的 MSVC Build Tools。离线与自定义目录说明见 [开发环境](docs/开发环境.md)。

```bash
cargo build --release -p rc-app --features gui
cargo run --release -p rc-app --features gui -- gui examples/demo-workspace/src/workbench.ts
```

仓库内置的 [演示工作区](examples/demo-workspace/README.md) 同时用于生成项目截图。

### 导入已有 VS Code 配置

RustCode 可以复制 VS Code User 目录中的 `settings.json`、`keybindings.json` 和 `snippets`。默认不会覆盖已有文件；使用 `--force` 覆盖时，会在原位置保留备份。

```bash
# 自动发现标准的 VS Code、VS Code Insiders 或 VSCodium 配置
rustcode import-vscode --dry-run
rustcode import-vscode

# 或指定 User 目录，或包含 User/ 的父目录
rustcode import-vscode --from "$APPDATA/Code" --force
```

边界和更多示例见 [从 VS Code 迁移](docs/zh-CN/migrate-from-vs-code.md)。

## 性能快照

![RustCode 可交互启动探针](assets/benchmarks/interactive.svg)


![RustCode 效率对比](assets/benchmarks/performance.svg)

最近一次完整基线为提交 `b02d4e0`，在 Windows 同机、热缓存、禁用扩展的条件下对比 RSCode 1.151.0.5 与 VS Code 1.151.1。

| 指标 | RustCode | RSCode | VS Code |
|---|---:|---:|---:|
| 启动 5 秒 Working Set | **103.19 MB** | 318.00 MB | 1,758.59 MB |
| 启动 5 秒 Private Bytes | **186.39 MB** | 457.54 MB | 1,464.62 MB |
| 空闲进程树 | **1 个进程** | 3 个进程 | 11 个进程 |
| 首次接受编辑器输入（交互探针） | **840.63 ms** | 1,446.18 ms | 1,787.77 ms |

在该基线中，RustCode 的 Working Set 约为 VS Code 的 **1/17**、RSCode 的 **1/3.1**，并且只运行 **1 个原生进程**，而 VS Code 的空闲进程树为 11 个。另一组热缓存 5 样本交互探针中，RustCode 首次接受编辑器输入的中位数为 **840.63 ms**，RSCode 为 **1,446.18 ms**，VS Code 为 **1,787.77 ms**；反向顺序 3 样本复核中 RustCode 为 **843.36 ms**。这测的是同机同文件下首次接受输入，不是完整可工作状态启动。原始数据、方法和限制见 [基准报告](docs/基准报告.md)。

## 文档导航

- [英文文档导航](docs/README.md)
- [中文文档导航](docs/zh-CN/README.md)
- [执行计划](docs/执行计划.md)
- [技术方案](docs/技术方案.md)
- [功能对标矩阵](docs/VSCode功能对标矩阵.md)
- [LSP 服务器配置](docs/LSP服务器配置.md)
- [WASM 扩展开发指南](docs/扩展开发.md)
- [基准报告](docs/基准报告.md)
- [从 VS Code 迁移](docs/zh-CN/migrate-from-vs-code.md)

## 项目状态

RustCode 正在积极开发中，当前重点是让现有核心能力成为可靠的日常预览版：

- 提供独立发布包，降低首次运行门槛
- 完善会话恢复、中文输入法和崩溃恢复
- 提供 VS Code 设置、快捷键和代码片段的一键迁移
- 打通自动配置 `rust-analyzer` 的完整 Rust 开发流程
- 在最新提交上重新执行更完整的交互式性能基准

尚未实现：完整 VS Code Extension API/扩展市场兼容、Remote SSH/WSL/Container、自动更新、签名安装包、完整多根隔离和广泛的非 Rust Tree-sitter 覆盖。

## 参与贡献

欢迎提交缺陷报告、基准复现、文档修正和范围清晰的 Pull Request。请先阅读 [CONTRIBUTING.md](CONTRIBUTING.md)、[执行计划](docs/执行计划.md)，并关注 `good first issue` 或 `help wanted` 标签。

新提交和 Pull Request 默认使用英文标题与描述。双语文档以英文为主版本，同时维护简体中文翻译，并在成对页面顶部提供语言切换。

## 许可证

本项目采用以下任一许可证：

- Apache License, Version 2.0（[LICENSE-APACHE](LICENSE-APACHE)）
- MIT License（[LICENSE-MIT](LICENSE-MIT)）

第三方声明见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。

RustCode 是独立开源项目，与 Microsoft 或 VS Code 项目不存在隶属关系。
