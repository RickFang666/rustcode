# Changelog / 更新日志

All notable changes are documented here. The project is pre-1.0; interfaces may change.

## [Unreleased] — 2026-12-21

### Added / 新增

- Task runner for VSCode-compatible `tasks.json`, variable expansion, process/shell execution, default build task and process-tree termination.
- Bottom panel with Problems, Output channels and Terminal tabs; clickable diagnostics and bounded task output.
- Non-blocking multiplexed LSP requests, `$/cancelRequest`, timeout handling and stale-response filtering.
- LSP formatting, references picker, rename prompt with cross-file WorkspaceEdit, and code-action picker/command dispatch.
- 120 ms document sync debounce with immediate version invalidation on local edits.
- LSP crash detection with capped exponential backoff (500 ms → 8 s), document resync and hover recovery, verified by a real process-kill smoke test.
- Explorer Outline, `Ctrl+T` background workspace symbol index, `Ctrl+G` Go to Line and refreshed application menus.
- Save / Don't Save / Cancel dialog when closing a dirty tab.
- Stateful VT emulator: screen/scrollback, SGR 16/256/truecolor, cursor movement, erase/insert/delete, scroll regions, alternate screen, wide glyphs and streaming UTF-8.
- Colored terminal grid renderer with cursor cell and task/terminal output cleanup.
- Direct terminal keyboard/paste input with xterm sequences, Ctrl+C/control bytes and global terminal shortcuts; fixed split-read ConPTY DSR response so PowerShell reliably starts.
- Multiple terminal tabs with independent PTY/VT state, background polling, new/switch/close actions, exit status and unique shell labels.
- Background open-file monitor with clean auto-reload and dirty/deleted conflict dialog (reload, overwrite/recreate, keep editor content).
- Git ahead/behind tracking, background Fetch, fast-forward-only Pull, Push and Sync, SCM toolbar actions, status-bar sync indicator and dirty-tab guard.
- Git stash prompt (optional message and untracked files), stash manager palette with apply/pop/drop actions, background stash execution and open-file reload.
- Git branch picker, dirty-tab guard, checkout reload and clickable status-bar branch entry.
- Bilingual README and documentation, dual MIT/Apache-2.0 license files, contribution/security policies, issue/PR templates, Dependabot and expanded CI including real rust-analyzer smokes.

### Verification / 验证

- Workspace tests, Clippy with tree-sitter + GUI features, ConPTY/task/LSP real-process tests.
- `advanced_lsp_smoke` on real rust-analyzer: references, cross-file rename edits and formatting edits.
- Reference VS Code checkout pinned to `5752945b2d8e` (2026-12-21), outside this repository.
