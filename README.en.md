# RustCode

> An open-source code editor built from scratch in Rust. The goal is to match the UI and workflows of the latest open-source VS Code while validating performance and memory advantages with reproducible benchmarks.

[![CI](https://github.com/RickFang666/rustcode/actions/workflows/ci.yml/badge.svg)](https://github.com/RickFang666/rustcode/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)
[![Rust](https://img.shields.io/badge/rust-stable-orange.svg)](rust-toolchain.toml)

[简体中文](./README.md) | **English**

> **Actual status: early development.** RustCode already has a usable core workflow, but it is not a complete VS Code replacement. See the [Feature Matrix](./docs/en/feature-matrix.md). A pinned same-machine Windows startup/idle process-tree memory comparison is complete (RustCode `8000cc1`, RSCode 1.151.0.5, VS Code 1.151.1): RustCode's median 5-second process-tree Working Set is 75.93 MB (about 24.3% of RSCode and 4.4% of VS Code), while time to first window is 362.57 ms, still 9.6% slower than RSCode and 22.3% slower than VS Code (that round used an earlier plain-text build; the current tree-sitter-enabled GUI needs a fresh pinned startup/memory comparison). A 3-round real `rust-analyzer` UI-side round-trip benchmark (90 measured samples per operation) measured P50/P99 of 15.55/16.40 ms for hover, 15.14/18.09 ms for completion, 15.69/16.51 ms for definition, 15.54/16.54 ms for references, 15.58/16.73 ms for signature help and 47.59/64.78 ms for formatting; this includes IPC and response parsing but excludes OS input and GPU presentation. A separate same-machine headless CPU-side interactive A/B benchmark on the current release (3 runs × 120 samples, GUI + tree-sitter) measured 1.948/2.233 ms P50/P99 for key-to-frame on 2,000 plain-text lines and 0.305/0.381 ms for wheel-scroll frames on 10,000 lines; for 2,000 Rust functions, single-edit incremental parsing plus changed-range highlight splicing achieved 4.814/4.734/5.639 ms mean/P50/P99 versus 26.322/24.297/44.039 ms when the same binary forced a full reparse per key (P50 -80.5%, P99 -87.2%, 5.47× throughput), while Outline remains debounced onto a background thread. This excludes OS wakeup and GPU presentation. Memory is clearly lower in the historical run, but startup is not yet ahead; current-build real desktop input-to-present, GPU scrolling, LSP/Git and long-session memory remain incomplete, so no overall superiority claim is justified. See the [Benchmark Report](./docs/en/benchmark-report.md).

## What works today

| Area | Implemented |
|---|---|
| Editor core | Rope buffer, persistent per-document syntax engine with single-edit incremental tree-sitter reparsing (UTF-8 byte coordinates, incrementally patched source mirror, safe multi-edit fallback), transactional undo/redo, multi-cursor `Ctrl+D`, Unicode find/replace, UTF-8 BOM and UTF-16 LE/BE preservation, atomic saves, and `editor.formatOnSave` (gated by `documentFormattingProvider`; formats in one transaction before writing, falls back to saving original text with a warning on no-op/error/restart, and cancels pending work on edits or tab switches); `editor.action.formatSelection` formats the selection or current line, while `editor.action.format` prefers range formatting for a selection when supported and otherwise formats the document, gated by `documentRangeFormattingProvider`; a VS Code-style minimap is enabled by default, honors `editor.minimap.enabled`/`renderCharacters`/`maxColumn`/`size`/`showSlider`/`scale`, renders a syntax-coloured bounded projection with a viewport slider and click/drag navigation, and can be toggled live with `editor.action.toggleMinimap`; indentation follows VS Code: Tab on a multi-line or whole-line selection runs `editor.action.indentLines`, Shift+Tab runs `editor.action.outdentLines` (also on a collapsed caret), partial single-line selections still replace with indentation, and snippet sessions keep Tab/Shift+Tab for placeholder navigation; indentation uses `editor.tabSize`/`editor.insertSpaces`, outdent removes one leading tab or up to tabSize leading spaces, edits are one multi-edit undoable transaction with selection columns adjusted, and multi-cursor line indentation deduplicates shared lines while moving every surviving caret/selection; word commands expose `cursorWordLeft`/`cursorWordRight`, `cursorWordLeftSelect`/`cursorWordRightSelect`, `deleteWordLeft` and `deleteWordRight` on `Ctrl+Left`/`Ctrl+Right`, `Ctrl+Shift+Left`/`Ctrl+Shift+Right`, `Ctrl+Backspace` and `Ctrl+Delete` across the primary and all extra cursors, preserving selection anchor/direction and active-end semantics while `rc-core::motion` supplies line-aware word/punctuation/whitespace, line-start CRLF and next-line-indent deletion ranges and overlapping deletions merge into one undoable transaction; those edits plus bracket removal and line operations store lightweight `rc-core::History` before/after `SelectionState{primary,extras}` snapshots so `Ctrl+Z`/`Ctrl+Y` restore every caret, extra selection and primary direction as well as the text; multi-cursor expansion adds `editor.action.insertCursorAbove`/`insertCursorBelow` (`Ctrl+Alt+Up`/`Ctrl+Alt+Down`) that translate every existing caret/selection onto the adjacent line with target-line column clamping, `Alt+Click` adds a caret without disturbing the primary selection, and `Esc` exits snippets first or clears all secondary cursors; arrow keys, `Home`/`End` and `PageUp`/`PageDown` move every cursor together, with `Shift` extending from the normalized selection start and preserving reverse direction; code folding uses `rc-ui-egui::folding` to compute indentation candidates in one stack pass (tab stop aware and trimming trailing blank lines), stores per-document `FoldingState`/collapsed headers with a 200 ms debounced refresh after edits, exposes `Ctrl+Shift+[`/`]` fold/unfold, `Ctrl+K Ctrl+L` toggle, `Ctrl+K Ctrl+[`/`]` recursive fold/unfold and `Ctrl+K Ctrl+0`/`J` fold-all/unfold-all, supports multiple cursors and `editor.folding=false`, paints Codicons gutter chevrons and a `...` placeholder, maps display rows through folded ranges and Quick Diff virtual rows in O(log n), auto-reveals hidden navigation targets, and adds the twelfth live Settings row; line operations move the current line or selected line block with `Alt+Up`/`Alt+Down` and duplicate it above/below with `Shift+Alt+Up`/`Shift+Alt+Down` (command IDs `editor.action.moveLinesUpAction`, `moveLinesDownAction`, `copyLinesUpAction`, `copyLinesDownAction`), with the pure `rc-ui-egui::line_ops` planner merging non-overlapping multi-cursor blocks into one undoable transaction while preserving CRLF and trailing-newline style; full-line selections ending at column 0 exclude the next line and follow the moved/copied block, out-of-bounds moves at the first/last line are safe no-ops, conflicts favor the primary selection and drop the conflicting secondary operation as a whole, copy-down follows the lower copy by the full block height while copy-up stays on the upper copy, and swapping two identical empty lines only moves the caret without dirtying the buffer or pushing an empty undo entry; syntax-aware bracket matching scans `()[]{}` while skipping string/comment highlights with a 200,000-character search bound, paints the nearest pair with VS Code's default `#0064001a` background and `#888888` border, honors `editor.matchBrackets` (`always`/`near`/`never`), and exposes `editor.action.jumpToBracket` (`Ctrl+Shift+\`), `editor.action.selectToBracket` and `editor.action.removeBrackets` (`Ctrl+Alt+Backspace`) with multi-cursor support, closing-bracket reverse selection, enclosing-pair fallback, atomic removal/undo and cursor/selection/mode-keyed cache invalidation on edits; the overview ruler plots Quick Diff hunks and LSP diagnostic severities |
| Documents & navigation | State-preserving tabs, dirty-tab close confirmation (Save / Don't Save / Cancel), external-change auto-reload/reload/overwrite prompts, Quick Open `Ctrl+P`, Command Palette `Ctrl+Shift+P`, Go to Line `Ctrl+G`, document symbols `Ctrl+Shift+O`, workspace symbols `Ctrl+T` (local Rust index merged and deduplicated with LSP `workspace/symbol`; when `workspaceSymbolProvider.resolveProvider` is advertised, URI-only candidates remain visible as “pending resolve”, selection lazily calls `workspaceSymbol/resolve`, fills UTF-16 positions and navigates, while query changes/cancellation drop stale replies), Outline; two side-by-side editor groups with `Ctrl+\` split, `Ctrl+1`/`Ctrl+2` or click-to-focus tabs/editors, draggable proportional splitter, independent tabs/cursors/selections/scroll/history per group, live duplicate-path edit/undo/redo/save synchronization, and join-all-groups deduplication that preserves unsaved documents; tabs can be dragged across groups to an insertion indicator while preserving document state, same-path targets reuse/deduplicate the existing tab, moving the last source tab automatically collapses the empty group, closing the last tab of a split group (through the Save / Don't Save / Cancel prompt when dirty) collapses that group and focuses the surviving group, and `workbench.action.moveEditorToNextGroup` exposes the move from the Command Palette; session layout persistence stores both groups' tabs, active tabs, split flag, splitter ratio and focused side per canonical workspace in `workspace-state.json` under the user config directory, restores existing tabs on startup (missing files are skipped, a newly requested file is appended and focused, and a split whose secondary group lost every file collapses to one group), debounces layout edits for 400 ms and flushes immediately when the window closes |
| Workspace | Lazy explorer tree, nested `.gitignore`, create/rename/safe-delete, background search and atomic replace, JSONC settings and `keybindings.json` (user/`.vscode`/`.rustcode` layers, VS Code flat dotted keys and nested objects, multi-chord bindings such as `ctrl+k ctrl+s`, `Ctrl+,` opening the searchable Settings window, `Ctrl+K Ctrl+S` opening/creating the user keybindings JSON while Preferences: Open User Settings (JSON) opens the settings JSON, hot-reloaded by a background file monitor that keeps the last valid config on invalid edits) |
| Workbench | egui/eframe + glow OpenGL workbench (default wgpu/accesskit stack disabled), VS Code Dark Modern layout, custom title bar, activity bar, sidebar, tabs, breadcrumbs, status bar, bottom panel, official Codicons |
| Language intelligence | Background `rust-analyzer`, diagnostics, hover, completion (selected-item inline documentation side panel parsing direct or lazy `completionItem/resolve` string/MarkupContent `documentation` and `detail` when `completionProvider.resolveProvider` is advertised, preserving raw `data`, retrying cancelled selections and dropping stale generations; accepting completion merges same-document `additionalTextEdits` with the primary insertion into one undoable transaction and dispatches an optional `command` after syncing the latest document; `commitCharacters` accept the selection and insert the typed character, while server `textEdit.range` and `InsertReplaceEdit.insert`/`replace` ranges take precedence over prefix fallback, and `snippetSupport` enables a single-pass expander for `insertTextFormat=2` `$n`/`${n:default}`/`${n|a,b|}`, nested placeholders and TextMate variables; variables support `${VAR/regex/format/options}` transforms (capture `$1`/`${1}`, `g`/`i`/`m`/`s` flags, upcase/downcase/capitalize/pascalcase/camelcase/kebabcase/snakecase, and `${1:?if:else}`/`+if`/`-else` branches, degrading invalid or uncompilable regexes to the raw variable value), and mirrored occurrences of the same tabstop (e.g. `let ${1:x} = $1;`) update in the same atomic transaction as typing, deletion, backspace or replacement in the active placeholder so undo/redo and incremental syntax stay consistent; Tab/Shift+Tab navigate placeholder selections whose ranges follow edit transactions, Esc/arrow/click cancels, literal `$0` stays plain text, and multiline snippets prefix non-empty continuation lines with the insertion line's leading spaces/tabs while remapping all primary ranges and mirrors), LSP document/workspace symbols (parses hierarchical `DocumentSymbol[]` and flat `SymbolInformation[]` from `textDocument/documentSymbol`, converts UTF-16 ranges to current-buffer character offsets to drive Outline and `Ctrl+Shift+O`; debounces `workspace/symbol` by 150 ms, cancels superseded queries, merges/deduplicates results with the local Rust index, and converts UTF-16 columns after opening the target file; gated by `documentSymbolProvider`/`workspaceSymbolProvider` capabilities), definition, references, formatting (gated by `documentFormattingProvider`/`documentRangeFormattingProvider`, with format-on-save requests and UTF-16 selection/current-line `textDocument/rangeFormatting`), rename (sends `textDocument/prepareRename` when `renameProvider.prepareProvider` is advertised, accepts a `Range`, `{range, placeholder}` or `defaultBehavior: true`, rejects null/errors, ignores stale results after switching documents and falls back to local word-at-cursor when prepare is unavailable), code actions (advertises `codeActionLiteralSupport` and `isPreferredSupport`, filters `disabled` actions, stable-sorts `isPreferred: true` first and labels the preferred picker row), signature/parameter help (uses `signatureHelpProvider.triggerCharacters`/`retriggerCharacters`, waits for the 120 ms document sync before `textDocument/signatureHelp`, and sends `triggerKind` 1/2/3, `triggerCharacter` and `isRetrigger`; multiple signatures, parameter offsets/string highlighting, docs, active parameter, Up/Down or Alt+Up/Down and popup arrows to cycle overloads, Esc close and manual `Ctrl+Shift+Space`), 120 ms sync debounce with `textDocumentSync` 0/1/2 negotiation (Incremental sends one minimal UTF-16-range `contentChanges` entry derived from the previous/new text common prefix and suffix, Full falls back to whole text, None suppresses notifications, identical text sends nothing, and incremental/full counters are tracked), request cancellation, stale-response dropping and backoff crash restart; LSP semantic tokens (negotiates `semanticTokensProvider.full` and legend, clients advertise relative/full with full.delta=true/range=true; initial `didOpen` requests `textDocument/semanticTokens/full` and stores its resultId, debounced `didChange` hides stale overlays immediately and requests `full/delta`, applies ordered 5-tuples edits, rebuilds the by-line BTreeMap cache and overlays UTF-16→character spans onto tree-sitter colors with Dark+ semantic colors; failed/invalid deltas fall back to full; documents with at least 400,000 characters skip full materialization and request `textDocument/semanticTokens/range` for the visible viewport padded by 100 lines, replacing only that interval and merging/suppressing duplicate coverage; the range cache is bounded to 24 intervals / 6,000 sampled lines with contiguous windows capped at 2,000 lines, evicts farthest-from-viewport intervals first and tracks an eviction counter; version-stale responses are dropped); config-driven multi-language LSP: user `lsp.json` plus `.rustcode/lsp.json` only when the user-level trust flag enables it (JSONC, replace-by-server-key, duplicate language-ID rejection), lazy independent stdio servers keyed by `languageIds`, pooled manager reuse per language, per-server `rootMarkers` nearest-root discovery (nested projects pool separately), child `env` overlays and `initializationOptions` forwarded to `initialize` (and preserved across crash restarts); a background file monitor watches both `lsp.json` layers (create/modify/delete, ~400 ms polling), hot-swaps and restarts affected servers only when the effective registry changes, keeps whitespace/comment saves from restarting servers, preserves old servers on invalid config and recovers on the next successful save, and drops workspace servers immediately when `allowWorkspaceServers` is revoked; `rustcode.reloadConfig` remains a manual reload, ~500 ms polling for inactive servers and Problems aggregation across all diagnostics |
| Tasks & panels | `tasks.json` parsing, variable expansion, `inputs` (`promptString`/`pickString`, `command` extension-command inputs with optional object/array/string `args` returning a string or null to cancel, masked passwords with echo redaction, `${input:ID}`), layered user-config `tasks.json` → `.vscode/tasks.json` → `.rustcode/tasks.json` loading (later layers override tasks by label and inputs by id), process/shell tasks, `promptOnClose` (VSCode defaults: `!isBackground` when `isBackground`/`isWatching` is explicit, otherwise true; window close is intercepted with `CancelClose` and a task list modal, confirm terminates all live tasks and closes, cancel keeps them running, unprompted tasks terminate silently), current-platform top-level `windows`/`linux`/`osx` task override objects (field-wise overrides for command/args/type/group/options/dependsOn/isBackground and platform-only command/dependsOn definitions), `dependsOn` parallel/sequence plans with cycle/missing checks, compound tasks (dependsOn without a command) and `isBackground` long-running tasks with `problemMatcher.background` readiness gating (`beginsPattern`/`endsPattern`/`activeOnStart`; start-ready when no matcher, without blocking new work), default build task `Ctrl+Shift+B`, process-tree and task-chain termination, `problemMatcher` (`$rustc`/`$gcc`/`$tsc`/`$msCompile`, custom single-line or ordered multi-line `pattern` sequences, `base` inheritance from built-in matchers with owner/source/severity/fileLocation/pattern/background overrides, final-pattern `loop` that retains base captures and emits one diagnostic per matching line, and extension-contributed `contributes.problemPatterns`/`contributes.problemMatchers` resolved by task `$name` references with multi-line named patterns, flattened cross-extension base chains, later-definition override, and isolated cycle/missing-reference diagnostics) feeding Problems/status bar, with legacy `isWatching`, `problemMatcher.watching` and `watchedTaskBeginsRegExp`/`watchedTaskEndsRegExp` fields; `beginsPattern`/`endsPattern` accept strings or `{regexp, file}` objects (`beginsPattern.file` emits an owner/path cleanup before the new diagnostics and `endsPattern` signals readiness), and output channels |
| Integrated terminal | portable-pty/ConPTY, real shell sessions, stateful VT emulator, scrollback, SGR 16/256/truecolor, cursor/erase/scroll/alternate screen, wide glyphs, streaming UTF-8, multi-terminal tabs (new/switch/close/exit status) direct keyboard/paste/Ctrl+C input when focused, drag selection with `Ctrl+Shift+C` copy, and `Ctrl+F`/`F3` in-terminal search with match highlighting and scroll-to-match, and Ctrl+Click URL/file links (jumping to `:line:column` in the editor), soft-wrapped logical-row joining (OSC 8/URL/file tokens become one link with unified multi-segment hover underlines while explicit newlines do not merge), and OSC 8 explicit hyperlinks (BEL/ST, `id`/URI reuse, wide-glyph/scrollback preservation, HTTP(S), validated `mailto:` and `file://`) |
| Git | Background status, change groups, unified diff, stage/unstage, commit, local branch picker and safe checkout, clickable branch and ahead/behind sync indicator, background Fetch/Pull(--ff-only)/Push/Sync, stash push/apply/pop/drop and stash manager, merge-conflict group and in-editor resolution (two-way/diff3 markers, current/incoming/both, accept selection, previous/next, accept all, official `merge-conflict.*` commands including side-by-side `merge-conflict.compare`, transaction undo, auto-navigate setting) and dirty-buffer staging guard, and background Git Blame (current-line status-bar attribution, optional editor decoration, template/short-hash/ignore-whitespace settings, `git.blame.toggle*` commands, uncommitted state while editing and refresh after save, clicking the blame status-bar item or running `git.viewCommit`/`git.openCommit` to open a background commit details/patch modal with author/email/date, parents, body, stat and a 512 KiB bounded UTF-8-safe patch, and an explicit uncommitted-line refusal), and background Git Quick Diff (per-file `--unified=0`, added/modified/deleted gutter markers, `scm.diffDecorations*` visibility/width/hover/click settings and refresh after save/stage/commit; clicking the gutter opens an inline-anchored hunk peek with red/green old/new text, “Stage This Hunk”/“Revert This Hunk” actions (raw zero-context patch through `git apply --cached` / `--reverse` with hunk-change validation) and an open-full-diff entry; `Alt+F3`/`Shift+Alt+F3` cycle next/previous inline change previews, while `Alt+F5`/`Shift+Alt+F5` jump with VS Code-compatible exclusive-hunk search and wrap-around; the full diff window defaults to side-by-side (`diffEditor.renderSideBySide`, with a side-by-side/unified toggle), aligns removed/added blocks row-by-row while keeping context synchronized, and shows independent left/right line numbers with red/green token backgrounds, computes character-level old/new ranges for modified line pairs via `rc_git::inline_diff` (common prefix/suffix trimming plus bounded character LCS, single-character equal-run merging and whole-middle fallback), and paints them behind both side-by-side halves and unified lines using egui Galley cursor metrics with character-indexed CJK/emoji offsets); with `scm.diffDecorations="all"`, the editor inserts red-background virtual removed lines before modified blocks and after pure-deletion anchors (preserving old line numbers, a `-` prefix and original text; clicking opens that hunk preview/stage/revert); the same layout pairs removed/added runs by offset to paint translucent character-level inserted-text highlights on modified working-tree lines from `rc_git::inline_diff` and a full-line green background on added lines using `measure_text` character columns (CJK-aware, out-of-range lines ignored), while the row-map cache stores only virtual-row indices plus the affected modified/added lines for O(1) memory on large unchanged files and hides immediately on edits; `overview` mode supplies only the overview ruler and hunk data |
| Debugging | Background DAP transport and request multiplexing, JSONC `launch.json`, explicit adapter mapping and discovery, breakpoints, call stack, scopes/variables, Watch, condition/hit-count/logpoint breakpoint editing, adapter-advertised exception filters with `setExceptionBreakpoints`, per-filter conditions sent through `filterOptions[].condition` when `supportsExceptionFilterOptions` is advertised (sidebar condition summary/editor, restart persistence and capability warning), exception-stop `exceptionInfo` banner/status bar, adapter `inlineValues` inline badges, `preLaunchTask` / `postDebugTask` (string or `{label}` object with variable expansion; pre-launch runs through the full task plan/inputs/dependencies/background-readiness gate before creating the debug session, failure/cancel/termination cancels pending debug, and post-debug runs after the session ends), debug console REPL, continue/pause/step/restart, `runInTerminal`, floating debug toolbar and breakpoint gutter; real debugpy normal and exception-stop smokes pass |
| Themes | Built-in Dark Modern and drag-and-drop `.tmTheme` TextMate color theme import |
| Extensions | `package.json` subset (`displayName`, `activationEvents`, commands with `title`/`category`, `engines.rustcode`, `permissions`), workspace `.rustcode/extensions` and user extension roots, wasmi-sandboxed command execution, lazy compilation and module cache, quotas for 20M fuel / 16 MiB memory / 4 MiB module / host calls / I/O, `rustcode.log`, `fs.read`-gated workspace-relative file reads, command-palette discovery and Output-panel logs/results; full VS Code APIs and Marketplace are not implemented yet |

## Known gaps

- Full VS Code extension API, marketplace, extension-host process isolation and a Rust WASM extension SDK; the current native WASM command ABI cannot run existing VS Code JavaScript extensions
- Advanced debugging: multi-target/compound sessions, multi-session workflows, real-adapter validation of inline values and exception-filter conditions; real-adapter smoke currently covers debugpy, while LLDB/GDB/CodeLLDB still need verification in real environments
- Advanced tasks: extension TaskProvider/custom execution, live contribution reload, and named-matcher picker labels
- Editable side-by-side Git three-way merge editor and refined diff minimap patterns
- Multi-root workspaces, 3+/orthogonal split layouts and other draggable panel layouts
- More terminal URI schemes and remote-link policy
- Full Tree-sitter syntax coverage for non-Rust languages, automatic language-server installation and TCP/socket language-server transports
- Remote SSH/WSL/Containers, AccessKit accessibility, auto-update and installers
- Real desktop input-to-present, GPU scroll frames, cold start/ready time, LSP/Git and long-session memory, plus cross-editor interaction comparisons

See the [Roadmap](./docs/en/roadmap.md).

## Quick start

Rust stable is required. Windows GUI builds use the MSVC toolchain; the `gui` feature enables tree-sitter and therefore also requires a working C compiler (`cl.exe` from MSVC Build Tools on Windows), while the default pure-CLI build does not require a C compiler.

```bash
cargo build --release -p rc-app --features gui
cargo run --release -p rc-app --features gui -- gui crates/rc-ui-egui/src/app.rs

cargo run -p rc-app -- check crates/rc-core/src/lib.rs
cargo run -p rc-app -- search "TextBuffer" crates/rc-core
cargo run -p rc-app -- cat crates/rc-core/src/lib.rs
cargo run -p rc-app --release -- bench
```

## Debugging

RustCode reads both `.vscode/launch.json` and `.rustcode/launch.json` (JSONC comments and trailing commas supported), expanding common variables such as `${workspaceFolder}`, `${file}`, `${relativeFile}`, `${fileBasename}` and `${env:...}`. Until the extension host is available, map each `type` to an adapter executable in the configuration or top-level `debugAdapters` map. RustCode also attempts to discover installed CodeLLDB / `lldb-dap`, C/C++ `OpenDebugAD7`, `gdb --interpreter=dap` and Python `debugpy.adapter`.

```jsonc
{
  "version": "0.2.0",
  "debugAdapters": {
    "debugpy": {
      "command": "python",
      "args": ["-m", "debugpy.adapter"]
    }
  },
  "configurations": [{
    "name": "Debug current Python file",
    "type": "debugpy",
    "request": "launch",
    "program": "${file}",
    "cwd": "${workspaceFolder}",
    "console": "internalConsole"
  }]
}
```

While debugging, the workbench provides a VS Code-style Run and Debug sidebar, floating debug toolbar, breakpoint gutter, current execution-line highlight, Variables / Watch / Call Stack / Breakpoints views, and a Debug Console bottom panel. Clicking the pencil in the Breakpoints view edits condition, hit count and log message (Logpoint); the toolbar or `Ctrl+Shift+F5` restarts debugging. `runInTerminal` reverse requests start the target process in a real integrated terminal. Set `RUSTCODE_DAP_TRACE=1` to print DAP send/receive diagnostics.

## Shortcuts

| Shortcut | Action |
|---|---|
| `Ctrl+P` / `Ctrl+Shift+P` | Quick Open / Command Palette |
| `Ctrl+Shift+F` / `Ctrl+H` | Workspace search / Replace in file |
| `Ctrl+Shift+O` / `Ctrl+T` | Document symbols / Workspace symbols |
| `Ctrl+G` | Go to line or `line:column` |
| `F1` / `F12` / `Shift+F12` | Hover / Definition / References |
| `F2` | Rename symbol |
| `Ctrl+.` | Quick fix / Code actions |
| `Shift+Alt+F` | Format document |
| `Alt+F3` / `Shift+Alt+F3` | Cycle next / previous Git Quick Diff change preview |
| `Alt+F5` / `Shift+Alt+F5` | Go to next / previous Git change |
| `Ctrl+Shift+B` | Run default build task |
| `Ctrl+Shift+M` / `Ctrl+Shift+U` / `Ctrl+\`` | Problems / Output / Terminal panel |
| `Ctrl+\`` / `Ctrl+Shift+\`` | Toggle terminal / New terminal |
| `F5` / `Shift+F5` / `Ctrl+Shift+F5` / `F6` | Start or continue / Stop / Restart / Pause debugging |
| `F9` / `F10` / `F11` / `Shift+F11` | Toggle breakpoint / Step over / Step into / Step out |
| `Ctrl+Shift+D` / `Ctrl+Shift+Y` | Run and Debug view / Debug Console |
| Terminal `Ctrl+F` / `F3` / `Ctrl+Shift+C` | Find in terminal / Next or previous match / Copy selection |

## Architecture

```text
egui/eframe workbench (no Electron, Chromium or Node)
  ├─ rc-core        Rope, transactions, undo, multi-cursor, encodings
  ├─ rc-syntax      tree-sitter (enabled by GUI) + incremental highlight cache/line index + lexical fallback + Rust symbols
  ├─ rc-search      gitignore-aware parallel search and atomic replacement
  ├─ rc-workspace   JSONC settings, keybindings, file ops, tasks.json
  ├─ rc-tasks       task variables, background processes, process-tree termination
  ├─ rc-lsp         stdio/JSON-RPC, multiplexing, cancellation, stale filtering
  ├─ rc-git         status/diff/stage/commit/branches/checkout/conflicts
  ├─ rc-terminal    portable-pty/ConPTY + stateful VT emulator
  ├─ rc-dap         DAP framing/multiplexing, launch.json and debug session state machine
  ├─ rc-ui / rc-ui-egui  view models, theme, workbench and interaction
  ├─ rc-ext         extension manifests, permissions, wasmi sandbox, gated file reads and logs
  └─ rc-app / rc-bench  CLI and microbenchmarks
```

Read the [English Architecture](./docs/en/architecture.md) or the [Chinese technical plan](./docs/技术方案.md).

## Verification

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --features rc-syntax/tree-sitter,rc-app/gui,rc-ui-egui/gui -- -D warnings
cargo test --workspace --offline
cargo test --workspace --features rc-syntax/tree-sitter,rc-ui-egui/gui --offline
cargo test -p rc-ext --features wasm --offline
cargo run -p rc-ui-egui --features gui --example advanced_lsp_smoke --offline
cargo run -p rc-ui-egui --features gui --example configured_lsp_smoke --offline
cargo run --release -p rc-ui-egui --features gui --offline --example lsp_latency_bench -- benchmarks/results/rustcode-lsp-latency-20261222-r1.json
# With debugpy installed (adjust paths for your machine):
cargo run -p rc-dap --example debugpy_smoke --offline -- python <debugpy-site-packages>
cargo run -p rc-ui-egui --features gui --example debugpy_workbench_smoke --offline -- python <debugpy-site-packages>
```

`advanced_lsp_smoke` launches a real `rust-analyzer` and validates references, cross-file rename edits, formatting, signature help with content-change retrigger (`triggerKind=3`/`isRetrigger=true`), `semanticTokens/full` automatic open/change refresh, a real `InsertReplaceEdit`, lazy `completionItem/resolve` documentation and an `Instant` auto-import `additionalTextEdits` round-trip; `configured_lsp_smoke` validates trusted `lsp.json` routing, external stdio initialization, diagnostic publication and `textDocument/rangeFormatting` edits; `lsp_latency_bench` runs the release build against real `rust-analyzer` for 3 rounds × 5 warmups + 30 samples per operation of UI-side round-trip latency; `lsp_restart_smoke` kills the server and verifies backoff restart plus hover recovery. `debugpy_smoke`, `debugpy_workbench_smoke` and `debugpy_exception_smoke` use a real `debugpy` adapter to verify breakpoints, locals, Watch, REPL evaluation, stepping, exception filters/exception stops and clean exit. Current measurements are in the [Benchmark Report](./docs/en/benchmark-report.md).

## Open-source assets and VS Code reference

- Uses official **Codicons** (`@vscode/codicons`, CC-BY-4.0 / MIT). See [THIRD_PARTY_NOTICES.md](./THIRD_PARTY_NOTICES.md).
- Layout, interaction and command IDs are informed by [`microsoft/vscode`](https://github.com/microsoft/vscode). The reference checkout stays outside this repository and is never vendored into RustCode. See [VS Code Reference](./docs/en/vscode-reference.md).
- RustCode does not include Microsoft trademarks, product logos or remote services.

## Documentation

- [Documentation index (Chinese/English)](./docs/README.md)
- [Feature Matrix (EN)](./docs/en/feature-matrix.md) / [功能对标矩阵](./docs/VSCode功能对标矩阵.md)
- [Roadmap (EN)](./docs/en/roadmap.md) / [执行计划](./docs/执行计划.md)
- [Architecture (EN)](./docs/en/architecture.md)
- [Language Server Configuration](./docs/en/language-servers.md) / [LSP 服务器配置](./docs/LSP服务器配置.md)
- [WASM Extension Development Guide (EN)](./docs/en/extension-development.md) / [中文指南](./docs/扩展开发.md)
- [Benchmark Report (EN)](./docs/en/benchmark-report.md)

## Contributing

Read [CONTRIBUTING.md](./CONTRIBUTING.md) and [SECURITY.md](./SECURITY.md) before opening a change. Every verifiable feature should include tests, documentation updates and a focused local commit.

## License

Licensed under **MIT OR Apache-2.0**. See [LICENSE-MIT](./LICENSE-MIT) and [LICENSE-APACHE](./LICENSE-APACHE).
