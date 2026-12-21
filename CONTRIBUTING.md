# 参与贡献 / Contributing

感谢你愿意改进 RustCode。我们优先接受**范围清晰、可验证、带测试**的改动。

## 中文

### 开发流程

1. 先搜索已有 Issue/PR，较大的功能请先开 Issue 描述使用场景、行为和验收标准。
2. Fork 后从 `main` 创建短生命周期分支。
3. 一个 PR 只解决一个可验证问题；避免把重构、格式化与功能混在一起。
4. 改动应包含自动化测试；涉及 LSP/PTY/任务时补充真实进程冒烟或说明无法自动化的原因。
5. 更新受影响的中英文文档与功能矩阵，不把计划功能写成已完成。
6. 提交 PR 前运行：

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --features rc-syntax/tree-sitter,rc-app/gui,rc-ui-egui/gui -- -D warnings
cargo test --workspace --features rc-syntax/tree-sitter,rc-ui-egui/gui
cargo run -p rc-ui-egui --features gui --example advanced_lsp_smoke
```

### 提交信息

使用 Conventional Commits 风格，例如：

- `feat(terminal): add multi-terminal tabs`
- `fix(lsp): drop responses after document close`
- `docs: sync bilingual feature matrix`

### 资产与许可

- 新增第三方代码/字体/图标必须在 `THIRD_PARTY_NOTICES.md` 说明来源、版本和许可证。
- 不要提交 Microsoft 商标、产品 Logo 或从 VS Code 复制的 TypeScript 实现。
- 参考 `microsoft/vscode` 时遵守 [参考仓库说明](./docs/参考VSCode.md)。

### 性能声明

除非 PR 附带可复现脚本、原始数据和同机对比条件，否则不要声称“比 VS Code 快多少”。微基准只用于观察回归。

## English

### Workflow

1. Search existing issues/PRs first. Open an issue for larger features with use cases, expected behavior and acceptance criteria.
2. Branch from `main` in your fork; keep branches short-lived.
3. One PR should solve one verifiable problem. Avoid mixing unrelated refactors or formatting.
4. Add automated tests. For LSP, PTY or task changes, include a real-process smoke test or explain why it cannot be automated.
5. Update affected Chinese/English docs and the feature matrix. Never mark planned work as complete.
6. Run the quality gates listed above before opening a PR.

### Assets and licensing

- Document every new third-party crate, font, icon or code snippet in `THIRD_PARTY_NOTICES.md` with source, version and license.
- Do not submit Microsoft trademarks, product logos or copied TypeScript implementation files from VS Code.
- Follow [VS Code Reference](./docs/en/vscode-reference.md) when studying upstream behavior.

### Performance claims

Do not claim a speedup against VS Code without reproducible scripts, raw data and same-machine conditions. Microbenchmarks are regression signals only.
