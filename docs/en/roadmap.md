# RustCode Roadmap

> Updated: 2026-12-22. Every verifiable unit must include tests, documentation and a focused local commit.

## Current position

**Usable now:** Rust-native editor core, workspace explorer/search, multi-tab workbench, official Codicons, real rust-analyzer diagnostics/hover/completion/definition/references/formatting/rename/code actions, task runner, Problems/Output/Terminal/Debug Console panels, ConPTY + stateful VT terminal with multi-tab selection/copy and in-terminal search, Git status/diff/stage/commit/branch/remote sync/stash workflows, in-editor merge-conflict resolution, Git Blame, Quick Diff, DAP debugging with exception filters (`launch.json`, breakpoints, call stack, variables, Watch, REPL, stepping, with a real debugpy smoke), Outline, Go to Line and workspace symbols.

**Still missing:** full VS Code extension ecosystem; advanced debugging (compounds, multi-session, exception-filter conditions and inline values across more real adapters, and real LLDB/GDB/CodeLLDB validation); Remote; multi-root workspaces; split editors; side-by-side Git merge editor, inline diff peek and blame commit navigation; non-Rust language-server discovery; crash recovery/auto-update/installers.

**Performance:** a pinned same-machine Windows startup/5-second idle process-tree memory comparison is complete: RustCode 75.93 MB Working Set (RSCode 311.98 MB, VS Code 1737.62 MB) and 362.57 ms to first window (RSCode 330.68 ms, VS Code 296.37 ms). Memory is clearly lower, but startup is not yet ahead. A RustCode-only headless CPU-side benchmark measured key-to-frame P50/P99 at 2.111/2.344 ms on 2,000 lines and wheel-scroll frames at 1.120/1.314 ms on 10,000 lines; a 120 ms Outline debounce plus a generation-guarded background worker reduced a 2,000-function Rust typing scenario from 4.611/5.402 ms to 2.730/3.138 ms (-40.8%/-41.9%, 2.029 ms due UI frame and 2.053 ms overlapped worker completion; excluding OS wakeup and GPU presentation); real desktop input-to-present, GPU scrolling, cold start/ready time, LSP/Git, long sessions and cross-editor interaction comparisons remain incomplete, so no overall superiority claim is justified.

## Phase A — Editor core and workbench (mostly complete)

Preview tabs (single-click preview, in-place replacement, pin on edit/double-click/Enter, italic label) and drag tab reordering are implemented. Next: split editors, large-file guards, incremental parsing/viewport highlighting, side-by-side external-change comparison and crash recovery.

Exit: open a medium/large Rust repository and edit, navigate, search and save without data loss; model tests and headless render tests pass.

## Phase B — Language intelligence (foundation complete)

Done: background worker, non-blocking multiplexed requests, timeout/cancel/stale filtering, full-text debounce, diagnostics, hover, completion, definition, references, formatting, rename WorkspaceEdit, code actions and exponential-backoff crash restart.

Next: incremental didChange, semantic tokens, LSP-powered document/workspace symbols, multi-language server discovery, completion docs/signature help and preferred-action ranking.

Exit: language-server crash never affects editing/saving; tests cover timeout/cancel/out-of-order/restart; at least two language servers are configurable.

## Phase C — Complete developer workflow (in progress)

Done: tasks runner + Output/Problems, multi-tab ConPTY VT terminal, Git status/diff/stage/commit/branch checkout, background Fetch/Pull/Push/Sync with ahead/behind, stash push/apply/pop/drop management, and DAP debugging via `rc-dap` with breakpoints, call stack, variables, Watch, Debug Console REPL, stepping, `runInTerminal`, floating toolbar a real debugpy smoke for both core and GUI controller, plus condition/hit-count/logpoint editing and restart with a re-hit. Adapter-advertised exception filters are shown in the Debug sidebar, synchronized through `setExceptionBreakpoints` and persisted across restarts; filters advertising `supportsCondition` have a condition summary and editor, and conditions are sent via `filters: []` plus `filterOptions[{filterId, condition?}]` when the adapter advertises `supportsExceptionFilterOptions` (saved with a warning otherwise) and preserved across restarts. Exception stops fetch `exceptionInfo` for a banner and exception-pause status bar, verified by a real debugpy `uncaught`/`ZeroDivisionError` smoke. DAP `inlineValues` responses are requested per selected frame and rendered as editor-line badges with type/expression tooltips; fake-adapter tests cover parse/refresh/clear behavior. Terminal selection/copy (`Ctrl+Shift+C`), in-terminal search (`Ctrl+F`/`F3`), match highlighting, scroll-to-match, Ctrl+Click URL/file link opening (editor jumps for `:line:column`, OS handler for URLs) and OSC 8 explicit hyperlinks (BEL/ST, `id`/URI reuse, bounded interning, HTTP(S)/`file://`, wide-glyph/scrollback preservation) are also implemented. Task definitions support compound tasks (dependsOn without a command) and `isBackground` tasks; `problemMatcher.background` begins/ends/activeOnStart patterns gate readiness before dependent stages proceed, matcher-less background tasks proceed on launch without blocking new foreground/background work, and plan termination only kills tasks owned by that plan. Task `inputs` support `promptString` (masked password plus redacted echo header), `pickString` (string or label/value options) and `command` (invoking loaded WASM extension commands with optional object/array/string `args`, accepting a returned string, cancelling on null and rejecting other types), interleaving auto-resolved and interactive inputs in plan-reference order and injecting `${input:ID}` into command/args/cwd/env before spawning. Task `dependsOn` parallel/sequence stages with shared-dependency dedupe/cycle/missing/fail-fast handling and `problemMatcher` (`$rustc`/`$gcc`/`$tsc`/`$msCompile` plus custom single-line or ordered multi-line `pattern` sequences, including final-pattern `loop` retaining base captures for repeated diagnostics) stream into Problems/status bar; legacy `isWatching`, `problemMatcher.watching` and `watchedTaskBeginsRegExp`/`watchedTaskEndsRegExp` aliases are accepted; watching patterns support `{regexp, file}` objects with validated capture indices. Git merge conflicts are grouped under **Merge Changes** and resolved in the editor with a floating bar, two-way/diff3 parsing, current/incoming/both, accept-selection, previous/next, accept-all commands, official `merge-conflict.*` IDs including a side-by-side LCS `merge-conflict.compare` window, undoable transactions, auto-navigate configuration and a dirty-buffer staging guard; the real Git merge test verifies a two-parent commit. Background `git blame --porcelain` powers the current-line status-bar item, an optional editor decoration, VSCode-style templates (hash, subject, author, email, date, relative date), short-hash/ignore-whitespace settings, official `git.blame.toggle*` commands, uncommitted state during edits and refresh after save. A background Quick Diff worker runs path-limited `git diff --unified=0`, maps added/modified/deleted lines and paints gutter markers using VS Code Dark default colors; `scm.diffDecorations*` controls visibility, width, hover mode and click-to-open unified diff, with refreshes after save/stage/commit. The first sandboxed WASM extension host is also implemented: camelCase `package.json` subset and command title/category contributions, workspace/user extension scanning, lazy wasmi compilation and caching, isolated per-command instances with fuel/memory/host-call/I/O quotas, `rustcode.log` capture, `fs.read` permission and canonical workspace-path checks, command-palette execution and Output/status-bar feedback; see the [Extension Development Guide](./extension-development.md).

Next, in order:
1. Advanced debugging: compounds, multi-session, exception-filter conditions and inline values across more real adapters, and real LLDB/GDB/CodeLLDB validation.
2. Unified cross-row terminal link underlines, more OSC 8 URI schemes and remote-link policy.
3. Git side-by-side three-way merge editor, inline diff peek and blame commit navigation.
4. Extension-host hardening: dedicated worker/host process, activation-event gating, persistent state and cancellation, `fs.write`/`process.spawn`/`net` imports, Rust guest SDK, VS Code `window`/`workspace`/`commands` API subset and menu/keybinding contributions.
5. Advanced tasks: global tasks, OS-specific overrides, `promptOnClose`, named/`base` matchers and background resource cleanup.

Exit: complete edit → task → Problems/Output → debug/terminal → Git commit/sync workflow on a real repository; Python debugging already passes a real debugpy smoke, while other adapters still need real-environment validation.

## Phase D — Performance and ecosystem

- ✅ Reproducible startup/process-tree benchmark harness with pinned VS Code/rscode/RustCode revisions and published raw results; continue cold-start, ready-time and interaction benchmarks.
- ✅ Headless CPU-side interactive benchmark (3 rounds × 120 samples) and background Outline optimization: key-to-frame on 2,000 lines P50/P99 2.111/2.344 ms, wheel-scroll frames on 10,000 lines 1.120/1.314 ms, and a 2,000-function Rust scenario reduced by a 120 ms Outline debounce plus generation-guarded background worker from 4.611/5.402 ms to 2.730/3.138 ms (-40.8%/-41.9%, 2.029 ms due UI frame, 2.053 ms overlapped worker completion), with emitted-edit, stale-result rejection, 2,000-symbol Outline and scroll-offset integrity checks; raw JSON/CSV published. This excludes OS wakeup and GPU presentation, so real desktop input-to-present and cross-editor comparisons remain open.
- Metrics: startup-to-interactive, keystroke P99, scroll frame P99, RSS, large-file open, search throughput, LSP latency, Git latency and package size.
- Incremental parsing, viewport highlighting, background index caches and priority scheduling.
- Multi-root/recent workspaces, Remote SSH/WSL/Containers and full TextMate grammars.
- Cross-platform packages, auto-update and opt-in diagnostics only.

Exit: published scripts/raw results and a regression gate (>10% regression blocks merge); startup/memory and CPU-side headless interaction data exist, while real desktop presentation, cross-editor interaction, readiness and long-session data remain open.

## Phase E — Release and community

- Signed Windows/macOS/Linux installers and CI release automation.
- Release notes, migration guide, extension authoring guide.
- Issue/PR templates, contribution guide, security policy and third-party audit.
