# RustCode 发布推广手册

[English](../launch-kit.md) | **简体中文**

## 定位

**保留 VS Code 工作流，摆脱 Electron 内存占用。**

RustCode 面向喜欢 VS Code 编辑方式、同时希望使用更小、内存占用更低的原生应用的开发者。对外传播时优先展示实测资源占用和配置迁移，不要声称已经完整兼容 VS Code。

## 首先展示的证据

- 启动 5 秒 Working Set：RustCode 103.19 MB，RSCode 318.00 MB，VS Code 1,758.59 MB（同机 `b02d4e0`）
- 同时说明首窗口为 341.49 ms，VS Code 为 297.03 ms，不隐藏落后指标
- `rustcode import-vscode` 迁移设置、快捷键和 snippets
- Rust 原生、无 Electron，包含 LSP、DAP、Git、终端和独立 WASM 扩展宿主
- 可直接下载的 Windows、macOS universal 与 Linux 预览包

## 30 秒演示脚本

1. 不安装 Rust 或 Node，直接运行下载包。
2. 展示 `rustcode import-vscode` 或已经迁移的快捷键和设置。
3. 打开 TypeScript/Rust 演示工作区。
4. 展示补全、定义跳转、符号高亮、命令面板和缩略图。
5. 打开 Git Quick Diff、终端和一次调试会话。
6. 切换到同机内存图表和诚实的启动速度对比。
7. 最后给出 GitHub Release 地址和“试用、Star、反馈问题”的邀请。

## 发布原则

- 先确认所有 Release 文件可下载且 SHA-256 匹配
- README 首屏固定最新截图、性能图和 Release 链接
- 向社区要 Star 前，先准备一段清晰真实的演示视频或 GIF
- 早期 Issue 尽量在一天内回复
- 持续维护 `good first issue` 和 `help wanted`
- 没有最新实测时，不声称全面兼容或全面更快
- 不使用虚假 Star、刷票或误导性基准条件
