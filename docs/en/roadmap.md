# RustCode Roadmap

> Updated: 2026-12-21. Every verifiable unit must include tests, documentation and a focused local commit.

## Current position

**Usable now:** Rust-native editor core, workspace explorer/search, multi-tab workbench, official Codicons, real rust-analyzer diagnostics/hover/completion/definition/references/formatting/rename/code actions, task runner, Problems/Output/Terminal panels, ConPTY + stateful VT terminal, Git status/diff/stage/commit/branch picker, Outline, Go to Line and workspace symbols.

**Still missing:** full VS Code extension ecosystem, DAP debugging, Remote, multi-root workspaces, split editors/tab drag-reorder, Git remote/conflict workflows, multiple terminal instances/direct keystrokes, non-Rust language servers, crash recovery/auto-update/installers.

**Performance:** only microbenchmarks exist. A same-machine comparison against VS Code/rscode is required before making any superiority claim.

## Phase A — Editor core and workbench (mostly complete)

Next: split editors, draggable tabs, preview tabs, large-file guards, incremental parsing/viewport highlighting, side-by-side external-change comparison and crash recovery.

Exit: open a medium/large Rust repository and edit, navigate, search and save without data loss; model tests and headless render tests pass.

## Phase B — Language intelligence (foundation complete)

Done: background worker, non-blocking multiplexed requests, timeout/cancel/stale filtering, full-text debounce, diagnostics, hover, completion, definition, references, formatting, rename WorkspaceEdit, code actions and exponential-backoff crash restart.

Next: incremental didChange, semantic tokens, LSP-powered document/workspace symbols, multi-language server discovery, completion docs/signature help and preferred-action ranking.

Exit: language-server crash never affects editing/saving; tests cover timeout/cancel/out-of-order/restart; at least two language servers are configurable.

## Phase C — Complete developer workflow (in progress)

Done: tasks runner + Output/Problems, multi-tab ConPTY VT terminal, Git status/diff/stage/commit/branch checkout, background Fetch/Pull/Push/Sync with ahead/behind, and stash push/apply/pop/drop management.

Next, in order:
1. Terminal selection/copy, link detection and in-terminal search.
2. Git conflict/three-way merge, blame and inline diff.
3. DAP client, breakpoints, call stack, variables, watch and REPL.
4. wasmtime extension host, capability grants and a VS Code API subset.
5. Task `dependsOn`, `problemMatcher` mapping into Problems.

Exit: complete edit → task → Problems/Output → terminal/debug → Git commit/sync workflow on a real repository with a real DAP adapter.

## Phase D — Performance and ecosystem

- Reproducible benchmark harness with pinned VS Code/rscode/RustCode revisions.
- Metrics: startup-to-interactive, keystroke P99, scroll frame P99, RSS, large-file open, search throughput, LSP latency, Git latency and package size.
- Incremental parsing, viewport highlighting, background index caches and priority scheduling.
- Multi-root/recent workspaces, Remote SSH/WSL/Containers and full TextMate grammars.
- Cross-platform packages, auto-update and opt-in diagnostics only.

Exit: published scripts/raw results and regression gate (>10% regression blocks merge).

## Phase E — Release and community

- Signed Windows/macOS/Linux installers and CI release automation.
- Release notes, migration guide, extension authoring guide.
- Issue/PR templates, contribution guide, security policy and third-party audit.
