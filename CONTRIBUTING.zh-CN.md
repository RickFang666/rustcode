# 参与贡献 RustCode

[English](CONTRIBUTING.md) | **简体中文**

感谢你帮助改进 RustCode。我们优先接受范围清晰、可验证、带测试和明确文档的改动。

## 开发流程

1. 先搜索已有 Issue 和 Pull Request。较大的功能请先创建 Issue，说明使用场景、预期行为和验收标准。
2. Fork 仓库，并从 `main` 创建短生命周期分支。
3. 一个 Pull Request 只解决一个可验证问题，不要混入无关重构或格式化。
4. 添加自动化测试。涉及 LSP、PTY、任务或扩展进程的改动应提供真实进程冒烟测试，或说明无法自动化的原因。
5. 同步更新受影响的英文、中文文档和功能对标矩阵，不要把计划功能写成已完成。
6. 提交 Pull Request 前运行：

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --features rc-syntax/tree-sitter,rc-app/gui,rc-ui-egui/gui -- -D warnings
cargo test --workspace --features rc-syntax/tree-sitter,rc-app/gui,rc-ui-egui/gui
cargo run -p rc-ui-egui --features gui --example advanced_lsp_smoke
```

## 提交与 Pull Request

提交标题和描述默认使用英文 Conventional Commits，例如：

- `feat(terminal): add multi-terminal tabs`
- `fix(lsp): drop responses after document close`
- `docs: sync bilingual feature matrix`

Pull Request 标题和描述也默认使用英文。Issue 中欢迎使用中文讨论，但仓库历史默认使用英文。

## 文档

- 英文是主版本文档。
- 每个成对页面顶部都需要提供语言切换。
- 命令、功能边界和性能声明必须与代码和测试一致。
- 详细验证材料放在 `docs/`，不要在 README 中无限展开。

## 资产与许可

- 新增第三方 crate、字体、图标或代码片段时，必须在 `THIRD_PARTY_NOTICES.md` 中记录来源、版本和许可证。
- 不要提交 Microsoft 商标、产品 Logo 或从 VS Code 复制的 TypeScript 实现文件。
- 研究上游行为时遵守 [参考仓库说明](docs/参考VSCode.md)。

## 性能声明

除非附带可复现脚本、原始数据和同机条件，否则不要声称比 VS Code 或其他编辑器更快。微基准仅作为回归信号。
