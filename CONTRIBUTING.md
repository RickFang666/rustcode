# Contributing to RustCode

**English** | [简体中文](CONTRIBUTING.zh-CN.md)

Thank you for helping improve RustCode. We prioritize focused, verifiable changes with tests and clear documentation.

## Development workflow

1. Search existing issues and pull requests first. Open an issue for a larger change with the use case, expected behavior and acceptance criteria.
2. Fork the repository and create a short-lived branch from `main`.
3. Keep each pull request focused on one verifiable problem. Do not mix unrelated refactors or formatting.
4. Add automated tests. Changes involving LSP, PTY, tasks or extension processes should include a real-process smoke test, or explain why one is not practical.
5. Update the affected English and Chinese documentation and the feature matrix. Never describe planned work as implemented.
6. Run the quality gates before opening a pull request:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --features rc-syntax/tree-sitter,rc-app/gui,rc-ui-egui/gui -- -D warnings
cargo test --workspace --features rc-syntax/tree-sitter,rc-app/gui,rc-ui-egui/gui
cargo run -p rc-ui-egui --features gui --example advanced_lsp_smoke
```

## Commits and pull requests

Use English Conventional Commit titles and descriptions, for example:

- `feat(terminal): add multi-terminal tabs`
- `fix(lsp): drop responses after document close`
- `docs: sync bilingual feature matrix`

Pull request titles and descriptions should also be written in English. Chinese discussion is welcome in issues, but English is the default for repository history.

## Documentation

- English is the primary documentation version.
- Add a language switch to the top of every paired page.
- Keep commands, feature limits and benchmark claims consistent with code and tests.
- Put detailed evidence in `docs/` instead of expanding the README.

## Assets and licensing

- Document every new third-party crate, font, icon or code snippet in `THIRD_PARTY_NOTICES.md` with its source, version and license.
- Do not submit Microsoft trademarks, product logos or copied TypeScript implementation files from VS Code.
- Follow the [VS Code reference guide](docs/en/vscode-reference.md) when studying upstream behavior.

## Performance claims

Do not claim a speedup over VS Code or another editor without reproducible scripts, raw data and same-machine conditions. Microbenchmarks are regression signals only.
