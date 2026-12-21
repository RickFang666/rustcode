# Feature Matrix

> Updated: 2026-12-22. ✅ implemented with automated or real-process verification; 🟡 partial/first version; ⬜ not implemented.
> This matrix reflects actual code, not roadmap intentions. RustCode is not yet a drop-in VS Code replacement.

## Open-source assets and reference

- Official **Codicons** (`@vscode/codicons 0.0.46-24`), embedded TTF with 746 glyph mappings.
- **Dark Modern palette**: `#1f1f1f` editor, `#181818` chrome, `#2b2b2b` borders, `#264f78` selection, `#0078d4` accent.
- Formats: LSP, JSONC settings, keybindings, `tasks.json`, TextMate `.tmTheme`.
- Official `microsoft/vscode` checkout is pinned in [VS Code Reference](./vscode-reference.md) and never vendored into this repository.

## Matrix

| Area | VS Code capability | Status | RustCode implementation / remaining gaps |
|---|---|---|---|
| Window | Custom title bar, menus, window controls | ✅ | Frameless egui title bar, menus, drag, minimize/maximize/close |
| Layout | Activity bar, sidebar, editor group, panel, status bar | 🟡 | Activity bar, Explorer/Search/SCM/Run and Debug, tabs, bottom Problems/Output/Terminal/Debug Console; split views and drag layout pending |
| Icons | Complete Codicons mapping | ✅ | Official font and 746 glyphs |
| Themes | Dark Modern, TextMate themes | 🟡 | Built-in Dark Modern + `.tmTheme` drag import; full TextMate rules/marketplace pending |
| Explorer | Tree, ignore rules, file operations | 🟡 | Lazy tree, nested `.gitignore`, refresh, new/rename/safe delete, Outline section; multi-select, drag move, reveal pending |
| Editor | Selection, multi-cursor, undo, find/replace, IME, encodings | 🟡 | Rope, transactional undo, multi-cursor, Unicode find/replace, BOM/UTF-16 preservation, auto-pairs/indent; folding, column selection, word commands and macros pending |
| Tabs | Open, switch, close, dirty protection | 🟡 | State-preserving tabs + Save / Don't Save / Cancel confirmation; split view, drag reorder and preview tabs pending |
| Navigation | Quick Open, Command Palette, Go to | ✅ first | `Ctrl+P`, `Ctrl+Shift+P`, `Ctrl+G` line/column, `Ctrl+Shift+O` symbols, `Ctrl+T` background workspace symbols; recent-file ranking and combined `@`/`:` syntax pending |
| External changes | Disk change detection, auto-reload, dirty conflict handling | ✅ first | Background watcher stats only open files; clean tabs auto-reload, dirty tabs offer reload from disk / overwrite disk with editor / keep editor content, deleted files can prompt and be recreated; side-by-side compare view and guaranteed same-size/same-mtime detection pending |
| Outline | Outline in Explorer | ✅ first | Hierarchical Rust symbols, collapse and click-to-jump, refreshed on edits |
| Find/Replace | File and workspace | ✅ first | Literal/regex, case/whole-word, grouped results, atomic replace, dirty-file protection; include/exclude, preserve-case and selection scope pending |
| Settings | JSONC, layered overrides, reload | 🟡 | User + `.vscode` + `.rustcode` layers; Settings UI and schema completion pending |
| Keybindings | `keybindings.json` + `when` | 🟡 | Default shortcuts, user/workspace overrides and common `when`; chord sequences and full when grammar pending |
| LSP basics | Diagnostics, hover, completion, definition | ✅ | Background real `rust-analyzer`, underlines, F1/F12/Ctrl+Space, real hover smoke passes |
| LSP advanced | References, formatting, rename, code actions | ✅ first | Shift+F12, Shift+Alt+F, F2 cross-file WorkspaceEdit, Ctrl+. actions; real smoke verified 4 references, rename across 2 files, 2 formatting edits |
| LSP scheduling | Debounce, cancel, stale responses, recovery | 🟡 | 120 ms sync debounce, request-family cancellation, version validation, non-blocking multiplexing, `$/cancelRequest`, exponential-backoff crash restart verified with a real process smoke; multi-language discovery pending |
| Git | Status, diff, stage, commit, branches and remote sync | 🟡 | Background status, groups, unified diff, stage/unstage, commit, local branch picker/safe checkout, status-bar entry, ahead/behind counts, background Fetch/Pull(--ff-only)/Push/Sync, stash push (optionally including untracked)/apply/pop/drop and stash manager, dirty-tab guard before pull/stash; merge-conflicts group, two-way/diff3 marker parsing, floating editor conflict bar, current/incoming/both, accept selection, previous/next, accept-all actions with single-transaction undo, official `merge-conflict.*` commands including `merge-conflict.compare` (side-by-side LCS conflict window with current/incoming labels and per-block opening), `merge-conflict.autoNavigateNextConflict.enabled`, dirty-buffer staging guard and real Git two-parent merge integration coverage; background `git blame --porcelain`, current-line status-bar item, optional current-line editor decoration, templates (`${hash}`, `${hashShort}`, `${subject}`, `${authorName}`, `${authorEmail}`, `${authorDate}`, `${authorDateAgo}`), short-hash and ignore-whitespace settings, `git.blame.toggleEditorDecoration`/`git.blame.toggleStatusBarItem`, stale-generation filtering, uncommitted state while editing and refresh after save; background Git Quick Diff runs path-limited `git diff --unified=0` and paints added/modified/deleted gutter markers with VS Code Dark default colors; `scm.diffDecorations` (all/gutter/none), `scm.diffDecorationsGutterWidth`, `scm.diffDecorationsGutterVisibility` (always/hover) and `scm.diffDecorationsGutterAction` (click opens a path-limited unified diff) are supported, stale marks hide during edits and refresh after save/stage/commit; side-by-side three-way merge editor, inline diff peek, overview ruler/minimap/pattern and click-to-open-commit from blame pending |
| Terminal | PTY, VT, colors, multiple instances | 🟡 | ConPTY/portable-pty, VT screen/scrollback, SGR 16/256/truecolor, cursor/erase/scroll/alt-screen, wide glyphs, streaming UTF-8, multi-instance tabs (new/switch/close/exit status), focused direct keyboard/paste/arrow/Ctrl+C input, drag selection with `Ctrl+Shift+C` copy, `Ctrl+F`/`F3` in-terminal search with match highlighting and scroll-to-match, Ctrl+hover URL/file underlines and Ctrl+Click opening (editor jump for `:line:column`, OS handler for URLs); OSC 8 explicit hyperlinks (BEL/ST, `id`/URI reuse, bounded 1024-entry interning, preserved across wide glyphs/scrollback/alternate screen), link metadata taking precedence over visible text, and HTTP(S)/`file://` targets with percent decoding; unified cross-row underline and more URI schemes pending |
| Tasks / Output / Problems | tasks.json, build, output, problem list | ✅ first | Process/shell, VSCode variables, `${env:...}`, `inputs` (`promptString` with password masking and echo redaction, `pickString` strings/label-value options, `${input:ID}` in command/args/cwd/env, ordered prompt queue and cancellation), `dependsOn` parallel/sequence stages with shared-dependency dedupe, cycle/missing checks and fail-fast chaining, default build `Ctrl+Shift+B`, picker, process-tree/task-chain termination, `problemMatcher` (`$rustc`/`$gcc`/`$tsc`/`$msCompile` plus custom single-line regex) streaming into Problems/status bar; `command` inputs, compound/conditional dependsOn, background/watch and custom multi-pattern pending |
| Debugging | DAP, breakpoints, call stack, variables | 🟡 | `rc-dap` background framing/request multiplexing/timeouts/stale-response dropping; JSONC `launch.json`, variable expansion, explicit adapter mapping and discovery; breakpoints/execution line, call stack, scopes/variables, Watch, Debug Console REPL, continue/pause/step, reverse `runInTerminal`, debug-console panel and floating toolbar; real `debugpy` breakpoint → locals → Watch → REPL → step → exit smoke passes; condition/hit-count/logpoint editing and restart implemented; adapter-advertised exception filters appear in the sidebar with live `setExceptionBreakpoints`, persist across restarts, and exception stops request `exceptionInfo` for a sidebar banner and exception-pause status bar; real debugpy verifies the `uncaught` filter, `ZeroDivisionError` stop, continue and exit; clients advertise `supportsInlineValues`, request `inlineValues` for the selected frame, render `variableName/expression = value` badges on matching editor lines with type/expression tooltips, and refresh/clear them on frame changes or resume (fake-adapter coverage; real-adapter validation pending). Exception-filter conditions, compounds/multi-target, real-adapter inline values and LLDB/GDB/CodeLLDB validation pending |
| Extensions | WASM sandbox, contributions, API | 🟡 | Manifest/permissions/command registry skeleton; wasmtime host and VS Code API subset pending |
| Workspace | Multi-root, recent workspaces, cache | ⬜ | Phase D |
| Remote | SSH / WSL / Containers | ⬜ | Phase D |
| Distribution | Installers, auto-update, packaging | ⬜ | Phase E |

## Evidence

- Workspace tests pass with tree-sitter and GUI features enabled.
- `rc-terminal` runs a real ConPTY/portable-pty shell test.
- `rc-tasks` verifies real stdout/stderr, exit code, shell execution, process-tree termination, parallel/sequence plans, cycle/missing detection and `problemMatcher` diagnostics from real process output.
- `rc-lsp` tests out-of-order multiplexed responses, `$/cancelRequest` and stale-response dropping.
- `rust_analyzer_smoke`: real initialization + hover.
- `advanced_lsp_smoke`: real references, cross-file rename edits and formatting edits.
- `lsp_restart_smoke`: kills a real rust-analyzer process, verifies backoff restart, document resync and hover recovery.
- `rc-dap` in-memory duplex tests cover DAP framing, Unicode, background multiplexing, timeouts, reverse requests, exception filters/`exceptionInfo`, `inlineValues` and the full debug-session state machine; `debugpy_smoke`, `debugpy_workbench_smoke` and `debugpy_exception_smoke` use a real `debugpy` adapter for conditional breakpoints, locals, Watch, REPL, stepping, restart re-hit, `uncaught` exception stops and clean exit.
- `rc-git` has 14 tests, including real `git blame --porcelain`, `quick diff` mapping, path-limited `diff_path` and skipping probes outside repositories.
- `rc-terminal` has 14 tests, adding OSC 8 BEL/ST, `id`/URI reuse, wide glyphs, scrollback and oversized-sequence protection.
- `rc-core` has 46 tests; the conflict module covers two-way/diff3 blocks, CRLF, Unicode, nested/unclosed marker recovery and single-undo batch resolution.
- `rc-workspace` has 26 tests and `rc-tasks` has 10 tests covering promptString/pickString parsing, `${input:ID}` resolution and ordered reference extraction.
- `rc-ui-egui` includes 87 unit/headless-render tests covering Run and Debug sidebar, breakpoint gutter, conditional/log breakpoint editor, restart, floating toolbar, Debug Console, real Git conflict navigation/accept/undo/resolve/two-parent commit, headless conflict-bar and side-by-side comparison rendering, Git Blame templates and real-repository status bar/editor decoration/toggles/save refresh, Git Quick Diff real-repository gutter shapes/refresh/staging, OSC 8 metadata precedence/file URI/unsupported-scheme filtering, cross-row/Unicode terminal selection copy, scrollback search, task plans/`problemMatcher` diagnostics in Problems, real-process task-input prompting/cancellation/password redaction, terminal URL/file link opening, shortcuts and real PTY coverage.

## Performance position

A pinned same-machine Windows startup/5-second idle process-tree memory comparison is complete: RustCode uses 145.25 MB Working Set (RSCode 312.26 MB, VS Code 1746.16 MB) and reaches its first window in 346.86 ms (RSCode 327.89 ms, VS Code 296.17 ms). Memory is clearly lower, but startup is not yet ahead; cold start/ready time, typing latency, scrolling, LSP/Git and long-session memory remain incomplete, so no overall superiority claim is justified. See the [Benchmark Report](./benchmark-report.md).
