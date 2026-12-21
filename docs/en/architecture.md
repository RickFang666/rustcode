# RustCode Technical Architecture

> Status: implementation-oriented architecture as of 2026-12-22. The Chinese [technical plan](../技术方案.md) records the original detailed design; this document maps the design to the current codebase and explicitly separates implemented pieces from planned ones.

## 1. Goals and constraints

RustCode is a native, open-source code editor written in Rust. The long-term goal is to match the workflows and interaction model of the latest open-source VS Code while keeping a much smaller resource footprint by avoiding Electron, Chromium and Node.

Design constraints:

- UI thread never blocks on search, Git, language servers, task processes or PTY reads.
- Text integrity is non-negotiable: transactions, undo history, file encoding and failed-read protection are core invariants.
- VS Code configuration and protocol formats are preferred where practical: JSONC settings, keybindings, `tasks.json`, TextMate themes, LSP and DAP.
- Every subsystem is a small workspace crate with a testable non-UI model.
- Performance claims require benchmarks against pinned VS Code and rscode revisions; architecture alone is not evidence.

## 2. Process, thread and data-flow model

```text
UI thread (egui/eframe workbench)
  │
  ├─ DocumentState / TabManager / EditorView        in-process UI state
  ├─ LspService worker thread                       stdio JSON-RPC, multiplexed requests
  ├─ WorkspaceSearch worker thread                  gitignore-aware parallel search
  ├─ WorkspaceSymbols worker thread                 Rust symbol index
  ├─ TaskRun waiter + stdout/stderr reader threads   child process + capture
  ├─ GitState background status thread              git status
  ├─ PtySession reader thread                       portable-pty/ConPTY
  ├─ rc-dap worker + adapter process                DAP framing/multiplexing/session
  └─ rust-analyzer child process                    LSP server
```

The UI polls background state with non-blocking `try_recv`/`Arc<AtomicBool>` checks. Repaint requests are scheduled only while work is pending; idle windows do not run a 60 Hz polling loop. On Windows the shared CLI/GUI executable calls `FreeConsole` when entering `gui` mode, so no `conhost.exe` remains attached for the lifetime of the editor.

## 3. Crate boundaries

| Crate | Responsibility | Key invariants |
|---|---|---|
| `rc-proto` | JSON-RPC/LSP `Content-Length` framing and messages | Correct stream framing; request/response/notification separation |
| `rc-core` | Rope buffer, transactions, history, multi-cursor, motions, encoding | Character-offset coordinates; reversible transactions; atomic encoding-preserving save |
| `rc-syntax` | Tree-sitter Rust engine (enabled by the GUI feature) with incremental edits and changed-range highlight cache; lexical fallback and Rust document symbols | Pure CLI can still build without tree-sitter; `SourceEdit` uses UTF-8 bytes for trees and char offsets for symbols |
| `rc-search` | Gitignore-aware file walking and parallel regex/literal search | Skipped binaries/ignored paths; char offsets; atomic cross-file replace |
| `rc-workspace` | JSONC settings, keymaps/when subset, watcher, safe file operations, tasks parsing | Preserve Unicode/comments; refuse unsafe deletion |
| `rc-tasks` | Task variable expansion and process/shell execution | Background waiter/readers; process-tree kill; captured stdout/stderr |
| `rc-lsp` | LSP client transport plus background service loop | Non-blocking multiplexing, request ids, timeout/cancel, stale-response filtering |
| `rc-git` | Status, unified diff, stage/unstage, commit, branches, checkout | Validate branch names; return structured errors |
| `rc-terminal` | portable-pty/ConPTY session and stateful VT emulator | Streaming UTF-8, scrollback bounds, cell widths, finite parser state |
| `rc-dap` | DAP framing/service worker, JSONC launch config/adapter discovery, stateful debug session | Non-blocking request multiplexing, timeout/stale filtering, generation-checked inspection, isolated adapter process |
| `rc-ui` | Backend-neutral view model, Dark Modern theme, ANSI helper | No egui dependency |
| `rc-ui-egui` | egui/eframe workbench and interaction wiring | Renderer-only responsibilities; background work via other crates |
| `rc-ext` | Extension manifest, permissions, command registry, wasmi sandbox and host imports | Least-privilege checks; bounded fuel, memory, host-call and I/O quotas; stateless per-command instances |
| `rc-bench` | Microbenchmarks | Stable, repeatable measurements |
| `rc-app` | CLI and GUI launch entry | GUI optional behind `gui` feature |

## 4. Text and editor core

`TextBuffer` wraps a `ropey::Rope`. Edits are represented as sorted, non-overlapping `Edit` values inside a `Transaction`; undo stores the inverse transaction. Multi-cursor edits are normalized, merged when overlapping, and applied as one transaction so one undo restores every cursor edit.

File loading preserves UTF-8 BOM and UTF-16 LE/BE through `TextEncoding`. A load error is retained in `DocumentState` and blocks saving an empty buffer over unreadable disk content. Saves serialize to a temporary sibling and replace the destination atomically.

`TabManager` stores the active `DocumentState` in `EditorApp` and inactive tabs in tab slots, swapping states on activation. This preserves buffer, viewport, cursor, selections and history. Preview tabs replace a clean active preview in place, render italic titles, and pin when edited, double-clicked or opened with Quick Open Enter; Explorer single-click and Quick Open mouse-click open previews. Dragging a tab reorders slots while keeping the active document and preview flag attached to the moved slot. Dirty tabs cannot be closed without an explicit Save / Don't Save / Cancel decision.

`FileMonitor` runs a dedicated worker that stats only currently open files (modification time + byte length) and wakes an idle egui context when a change appears. Clean tabs auto-reload; dirty or deleted files open a conflict dialog with Reload from Disk, Overwrite Disk and Keep Editor Content actions. Document states carry the last synchronized `FileStamp`, updated on save, reload, acknowledge and workspace edit. Because metadata is used for low overhead, an external rewrite preserving both size and timestamp could be missed; a compare view and optional content hash mode remain future work.

## 5. Workbench and interaction model

The current renderer is egui/eframe 0.38. GPUI 0.3.0 was evaluated but its crates.io package omitted `gpui_platform`, so `rc-ui` remains the abstraction layer for a future backend swap.

The workbench mirrors VS Code Dark Modern structure:

- Frameless title bar with drag/maximize and custom window buttons.
- Menus that dispatch the same command IDs exposed by the Command Palette and keybindings.
- Activity bar, lazy Explorer tree, Outline section, Search, Source Control and Run and Debug.
- Tab strip, breadcrumb, virtualized editor lines and status bar.
- Overlays: find/replace, completion, hover, command palette, Quick Open, references, code actions, Go to Line, rename, file prompts and dirty-tab confirmation.
- Bottom panel tabs for Problems, Output, Debug Console and Terminal.

Official Codicons are embedded from `@vscode/codicons` with all 746 glyph mappings. Layout and command naming are checked against the pinned official VS Code checkout described in [VS Code Reference](./vscode-reference.md).

## 6. Language intelligence (LSP)

### Transport and service loop

`rc-lsp::LspClient` owns stdio pipes and a reader thread. The background `LspService` performs `initialize`/`initialized`, then runs a single event loop that:

1. Drains a bounded batch of `Notify`, `Request`, `Cancel` and `Stop` commands.
2. Sends requests with caller-assigned ids without blocking.
3. Polls incoming messages with a short timeout.
4. Matches responses to pending ids, handles server-originated requests, and forwards notifications/diagnostics.
5. Expires requests after 8 seconds with `$/cancelRequest`.

Consequences: slow hover/rename/formatting requests do not block `didChange`, diagnostics or other requests; out-of-order responses are handled; cancelled responses are dropped.

### UI-side manager

`LspManager` tracks document versions, opened files, pending request kind/path/version, diagnostics and popups. Local edits immediately invalidate the expected version and cancel in-flight requests; full-text `didChange` is coalesced for 120 ms. Responses from older versions are discarded.

Implemented methods: hover, completion, signature help, definition, references, formatting, rename, code actions and `workspace/executeCommand` dispatch. Signature help uses the server `signatureHelpProvider.triggerCharacters` and `retriggerCharacters` (with `(`/`,` as pre-initialize fallback) and schedules 120 ms after input so the coalesced `didChange` is sent first. Requests carry `triggerKind` 1 (invoke), 2 (trigger character) or 3 (content change), `triggerCharacter` when applicable and `isRetrigger`, use a dedicated cancellation family and parse multiple signatures, string or `[start,end]` parameter labels, Markdown/string documentation and clamped active indices. The popup highlights the active parameter, shows signature/parameter docs and closes on Escape; `Ctrl+Shift+Space` triggers it manually. When multiple signatures exist, Up/Down or Alt+Up/Down (matching VS Code when `MultipleSignatures` is visible) and the popup chevron buttons cycle overloads without moving the cursor and clamp the active parameter to the selected overload. Semantic tokens negotiate `semanticTokensProvider.full` and its legend; the client advertises relative format with `range=false` and `delta=false`. `didOpen` and debounced `didChange` automatically send `textDocument/semanticTokens/full`; responses are decoded from relative 5-tuples into a per-line `BTreeMap`, stale versions are dropped by the normal request/version guard, and the renderer overlays UTF-16 token spans onto syntax spans with Dark+ semantic colors without cloning every frame. Delta/range semantic updates remain planned. Completion items preserve raw LSP payloads and parse direct string/MarkupContent `documentation`, `additionalTextEdits` and `command`; when `completionProvider.resolveProvider` is advertised, selecting an item that still needs lazy data sends `completionItem/resolve` with the original `data`, merges `documentation`/`detail`/`insertText`/`additionalTextEdits`/`command`, makes cancelled selections retryable and drops stale-generation or mismatched-label responses. `resolveSupport` advertises only `documentation`, `detail`, `additionalTextEdits` and `command`. Completion client capabilities advertise `commitCharactersSupport` and `insertReplaceSupport`. Accepting a completion prefers server `textEdit.range` or `InsertReplaceEdit.insert`/`replace` ranges (choosing replace when the typed prefix intersects the replace range, otherwise insert), falls back to `prefix_chars`, treats a typed single-character `commitCharacter` as accept-then-insert, combines the primary replacement with same-document UTF-16 `additionalTextEdits` into one undoable transaction, rejects overlaps, then flushes `didChange` before dispatching the optional command. The popup borrows its list for rendering and empty/pointer-only frames preserve it. Formatting/rename/code-action text edits are converted from UTF-16 positions into a single `rc-core::Transaction`.

### WorkspaceEdit safety

- All non-active files are loaded and validated before the active buffer is touched.
- Open dirty tabs not being directly edited cause the workspace edit to abort.
- Clean other files are written and reloaded in their tabs.
- Only text edits (`changes`/`documentChanges`) are parsed today; create/rename/delete resource operations remain future work.
- Multi-file disk writes are prepared up front but are not a filesystem transaction if an I/O failure occurs mid-write.

### Known gaps

LspManager detects worker exit and restarts with 500 ms → 1 s → 2 s → 4 s → 8 s capped backoff, clearing opened/version state and resynchronizing the active document after initialization; `lsp_restart_smoke` verifies this with a real killed rust-analyzer process. Incremental sync, snippet expansion, semantic-token delta/range updates and LSP-powered document/workspace symbols are still planned.

### Multi-language routing and pooling

`rc-workspace::LanguageServerRegistry` reads the user `lsp.json` and overlays `.rustcode/lsp.json` only when the user-level file sets `allowWorkspaceServers: true`; a workspace file cannot grant itself that trust. Both files are JSONC, later definitions replace earlier ones by server key, and duplicate language IDs across keys are rejected. `rc_syntax::language_for_path` maps common extensions to LSP language IDs (including `javascriptreact`/`typescriptreact` and `python`). The built-in Rust route starts `rust-analyzer` for `Cargo.toml` workspaces unless a configured `rust` server overrides it.

`EditorApp` resolves the active document to a server key and lazily starts that stdio server in the workspace root. Managers are pooled by server key: switching language tabs parks the old manager and restores an existing manager instead of restarting it. The active manager handles requests; inactive managers are polled at roughly 500 ms for background diagnostics, and Problems/status counts aggregate every manager via `lsp_diagnostic_sets()` without cloning maps. Per-server `rootMarkers`, environment/`initializationOptions`, auto-install, transports other than stdio and live config reload remain planned; see [Language server configuration](./language-servers.md).

## 7. Tasks, Output and Problems

`rc-workspace::tasks` parses `.vscode/tasks.json` and `.rustcode/tasks.json` as JSONC. `rc-tasks` expands `${workspaceFolder}`, `${file}`, `${relativeFile}`, `${fileBasename}`, `${fileDirname}`, `${fileExtname}`, `${workspaceFolderBasename}`, `${pathSeparator}`, `${cwd}`, `${env:NAME}` and `${input:ID}`. Supported input definitions are `promptString` (optional password masking), `pickString` (string or label/value options) and `command`. Referenced inputs are collected across the full task plan and resolved in reference order before any process starts. Command inputs invoke a loaded WASM extension command with optional object/array/string `args`; a returned JSON string becomes the value, `null` cancels without spawning and any other type is an error. Auto-resolved command inputs are interleaved with interactive prompts rather than batched separately. Password values are redacted from echoed command headers.

Tasks run as direct processes or via PowerShell/`sh` according to `"type"`. Child handles are shared behind a mutex so the UI can terminate a running task recursively (`taskkill /T /F` on Windows). Reader threads capture stdout/stderr; a waiter thread drains pipes before publishing `Exited` so output is never lost when the handle is dropped.

`dependsOn` is compiled into staged plans before any process starts: parallel direct dependencies are grouped in one stage, sequence dependencies keep declaration order, shared dependencies run once, compound tasks without a command expand only their dependencies, and missing tasks or cycles fail early with a visible task-plan error. `isBackground` tasks with `problemMatcher.background` wait for `beginsPattern`/`endsPattern` readiness (or start-ready when `activeOnStart` applies) before dependent stages proceed; legacy `isWatching`, `problemMatcher.watching` and `watchedTaskBeginsRegExp`/`watchedTaskEndsRegExp` fields are accepted as aliases. `beginsPattern`/`endsPattern` accept strings or `{regexp, file}` objects; regex syntax and positive capture indices are validated. When a non-active background matcher enters a new cycle and `beginsPattern.file` captures a path, the reader emits `TaskEvent::ProblemCleanup` (owner plus resolved path, or all owner problems when no file is captured) before any subsequent `TaskEvent::Problem`; the UI removes only matching owner/path entries and keeps diagnostics from the new cycle, while `endsPattern` signals readiness. Matcher-less background tasks are ready on launch and do not block new foreground/background tasks. `load_tasks` reads user-level `user_config_dir()/tasks.json` first, then `.vscode/tasks.json` and `.rustcode/tasks.json`; later layers replace same-label tasks and later inputs replace earlier ones by input id. Before task fields are parsed, `load_tasks` overlays the current OS object (`windows`, `linux` or `osx`; macOS aliases include `macos`/`darwin`/`mac`) onto each task, matching VSCode platform overrides field-by-field and allowing platform-only command/dependsOn definitions; malformed overrides for other platforms are ignored, while a non-object active override is rejected. Task runs expose `promptOnClose`, defaulting to `!isBackground` when `isBackground`/`isWatching` is explicitly present and to `true` otherwise. On `close_requested`, the app sends `ViewportCommand::CancelClose` when any live run requests confirmation, lists those labels in a modal, terminates all live tasks and reissues `Close` on confirm, or leaves tasks running on cancel; unprompted tasks are terminated silently on close. Task polling double-drains events after observing `finished` and removes runs only from the snapshot's finished ids, preventing a late `Exited` event from being lost between drain and removal. The plan owns and terminates only tasks it started. The workbench runs one foreground plan at a time and stops the chain when a stage fails.

`problemMatcher` supports built-in `$rustc` (multi-line header + location), `$gcc`, `$tsc`, `$msCompile`, and custom patterns supplied as one regex or an ordered multi-line sequence. Each sequence pattern merges captured file/line/column/severity/message/code fields; a mismatch resets the partial sequence, while a subsequent first-pattern match can restart it. Only the final pattern may set `loop: true`: its pre-final captures are retained while each consecutive match of the final pattern emits an independent diagnostic, ending when a new header starts a fresh sequence or unrelated output clears state. Non-final `loop` flags are cleared, matching VS Code. Matchers support owner/source/severity and relative/absolute `fileLocation`. Reader threads parse complete lines in streaming chunks and emit structured `TaskDiagnostic` events while retaining bounded raw output.

Extension manifests expose `contributes.problemPatterns` and `contributes.problemMatchers` as raw JSON through `rc-ext`; `rc-workspace::ProblemMatcherRegistry` registers all named patterns first, then parses named matchers (single-line or multi-line patterns, `$name` pattern references, inline overrides or `base` chains), flattens named `base` chains, overrides duplicate names with later contributions, and isolates missing references, invalid regexes and base cycles without discarding unrelated valid definitions. The GUI rebuilds this registry before calling `load_tasks_with_registry` on startup and configuration reload, so tasks can reference an extension matcher as `$name` while background readiness, owner/path cleanup and streaming diagnostics share the same runtime path as built-in and custom matchers.

The bottom panel keeps one bounded output channel per task label, shows running/exited state and duration, and merges LSP diagnostics with task diagnostics into a source-labelled clickable Problems list and status-bar counts. `Ctrl+Shift+B` selects an explicit default build task, a unique build task, or opens a filtered picker.

## 8. Integrated terminal

`rc-terminal::session` wraps `portable-pty` (ConPTY on Windows). A reader thread feeds byte chunks to the UI. `TerminalEmulator` decodes UTF-8 incrementally and parses C0 controls plus ESC/CSI/OSC sequences.

Implemented VT behavior:

- Fixed visible grid + bounded scrollback (`VecDeque<Vec<Cell>>`), cursor and saved cursor.
- CR/LF/backspace/tab, cursor movement, position, erase display/line, insert/delete chars and lines, scroll up/down and scroll regions.
- SGR: bold, dim, italic, underline, inverse, reset, 16 colors, 256-color and 24-bit RGB.
- OSC 0/2 window title; `?25` cursor visibility; `?7` auto-wrap; `?1049` alternate screen.
- Wide CJK/emoji cells, continuation cells and streaming UTF-8 across arbitrary chunks.

The desktop shell uses eframe with the glow OpenGL backend (default wgpu/accesskit features disabled; default fonts, clipboard, links and x11/wayland are enabled explicitly). The egui renderer converts cells into merged `LayoutJob` runs, applies VS Code terminal colors, renders the cursor cell, and caps rendered history per frame. Focused terminal input sends text/paste, xterm cursor/function key sequences and Ctrl+A/C/D/E/L/U/W/Z bytes directly to the PTY while preserving global palette/panel shortcuts. ConPTY DSR (`ESC[6n`) queries are answered across split reads. `TerminalManager` owns multiple independent PTY + emulator instances, drains all tabs in the background, supports new/switch/close/exit status and renders a VS Code-style terminal tab strip. The terminal UI adds drag selection anchored at the original press point, cross-row/Unicode clipboard copy via `Ctrl+Shift+C`, bounded scrollback+screen search via `Ctrl+F`, `F3`/`Shift+F3` navigation, selected/ordinary match highlighting and scroll-to-match. VT rows carry a soft-wrap flag maintained across auto-wrap, scrolling into scrollback, alternate-screen save/restore and erase operations. Link detection groups consecutive wrapped rows into one logical line so OSC 8 runs, URLs and file tokens with optional `:line:column` can span rows and become one `TerminalLink` with per-row segments; explicit newlines do not merge, and hovering any segment with Ctrl underlines every segment while Ctrl+Click opens the target (files in the editor, allowed URLs through the no-shell platform handler). OSC 8 hyperlinks support BEL/ST terminators, `id`/URI interning (bounded to 1024 entries), and cell-stored ids preserved across wide glyphs/scrollback/alternate screen; metadata takes precedence over visible text. Allowed external schemes are HTTP(S) and address-validated `mailto:`, plus percent-decoded `file://` targets; other schemes stay non-clickable. Broader URI schemes and remote-link policy remain planned.

## 8.1 Debug Adapter Protocol (DAP)

`rc-dap` keeps protocol transport and debug-session state off the UI thread. `DapService` launches an adapter process (or accepts arbitrary duplex streams), frames `Content-Length` JSON, matches responses by internal request id, enforces timeouts, drops late responses, and forwards adapter events and reverse requests. `DebugSession` drives `initialize → launch/attach → initialized → setBreakpoints → configurationDone`, tracks breakpoint revisions so stale `setBreakpoints` responses cannot overwrite newer edits, refreshes threads/stack frames/scopes/variables with generation checks, re-evaluates watches, sends continue/pause/next/stepIn/stepOut, evaluates REPL expressions, queues `runInTerminal` requests, and handles terminate/disconnect and adapter exit.

Launch definitions load from `.vscode/launch.json` and `.rustcode/launch.json` with JSONC stripping, recursive variable expansion and standard launch arguments. `preLaunchTask` and `postDebugTask` accept a label string or `{label}` object, expand variables and are stripped from the DAP arguments. `DebugManager::prepare_start` returns the selected configuration without spawning; the workbench stores a pending debug start, runs the pre-launch task through the normal task planner (including inputs, dependencies and background readiness), and calls `start_prepared` only when the plan completes/becomes ready. Task failure, input cancellation or manual task termination clears the pending start; when the debug session becomes inactive, the app runs `postDebugTask` through the task runner, while restart discards the old session without firing post-debug. `debugAdapter` / top-level `debugAdapters` map a debugger type to an executable; discovery checks common PATH tools and installed CodeLLDB, C/C++ and debugpy extension locations. Because there is no extension host yet, adapter installation/marketplace integration remains out of scope.

On the workbench side, `DebugManager` persists breakpoints, watch expressions, exception-filter selection and per-filter conditions across restarts, mirrors verified breakpoint state, exposes stop locations for editor navigation, and turns `runInTerminal` requests into direct processes inside real PTY terminal tabs. The UI renders a Run and Debug sidebar (configuration picker, controls, Variables, Watch, Call Stack, Breakpoints, exception filters), a floating debug toolbar, breakpoint gutter markers with current execution-line highlighting, a Debug Console bottom panel, a debug status-bar entry, VS Code-style F5/F6/F9/F10/F11 shortcuts, breakpoint condition/hit/log editing, exception-filter condition summary/edit modal and restart. `DebugSession` parses `supportsExceptionFilterOptions` and filter `supportsCondition`/`description`/`conditionDescription`; when supported it sends `filters: []` with `filterOptions[{filterId, condition?}]`, otherwise it falls back to the plain `filters` list while retaining a UI warning that conditions will not be transmitted.

Verification combines an in-memory fake adapter (full handshake, reverse request, timeout, inspection, watch, REPL, stepping and shutdown) with real `debugpy` 1.8.23 smokes for both `DebugSession` and `DebugManager`: verified conditional Python breakpoint, locals, Watch, REPL, step-over, restart re-hit and clean exit. Adapter-advertised exception filters are parsed from the `initialize` response, default selections are applied, toggles are synchronized with live `setExceptionBreakpoints` and selections persist across restarts. Stops with reason `exception` request `exceptionInfo`; the sidebar shows an exception banner and the status bar switches to exception-paused. Condition/hit-count/logpoint breakpoint editing, restart and exception filters are exercised by real debugpy smoke tests; The client advertises `supportsInlineValues`, requests `inlineValues` for the selected frame, renders matching editor-line badges with type/expression tooltips, and clears or refreshes them on resume/frame changes (fake-adapter coverage). Compounds, multi-session, real-adapter exception-condition/inline-value validation and real LLDB/GDB/CodeLLDB runs remain planned.

## 9. Git

`rc-git` runs git as a subprocess. `GitState` skips discovery threads and commands entirely when the workspace has no `.git` metadata, and Windows git subprocesses use `CREATE_NO_WINDOW`. In repositories it refreshes status on a background thread with generation-based stale result rejection. The source-control view groups merge conflicts, staged changes and unstaged changes; conflict rows open the working file instead of a unified diff. `rc-core::conflict` parses two-way and diff3 markers with character offsets, preserves CRLF/Unicode content and produces undoable transactions for one block or the whole file. The editor renders a floating conflict bar for current/incoming/both decisions and previous/next navigation, exposes the official `merge-conflict.*` command family including a side-by-side LCS `merge-conflict.compare` window with current/incoming labels, supports cursor-side `accept.selection` and `merge-conflict.autoNavigateNextConflict.enabled`, and blocks staging while the file has unsaved editor changes so stale on-disk markers cannot be marked resolved. A real `git merge` test verifies resolution, two-parent merge commit creation, undo and headless bar rendering.

Status also computes upstream ahead/behind counts. Fetch, Pull (`--ff-only`), Push and Sync run on background threads through `GitState`; Pull/Sync refuse to start when editor tabs are dirty, and successful pulls reload open documents, refresh explorer/search state and synchronize the file monitor. Stash entries are listed and managed from a palette; push/apply/pop/drop execute in the background, reload open files on worktree changes and reject worktree-mutating stash actions while editor tabs are dirty. A separate `GitBlameState` runs `git blame --porcelain` on a named background worker with generation-based stale-result rejection. It maps the active line to an attribution record, formats VSCode-style templates (`hash`, `hashShort`, `subject`, `authorName`, `authorEmail`, `authorDate`, `authorDateAgo`), renders a status-bar item by default and an optional current-line editor decoration, and exposes `git.blame.toggleEditorDecoration` / `git.blame.toggleStatusBarItem`. Settings cover templates, short hash length and `--ignore-whitespace`. Local edits invalidate stale saved-file blame immediately and show `未提交更改`; saving triggers a fresh background read. Clicking the blame item or running `git.viewCommit`/`git.openCommit` opens a commit viewer on a named `rc-git-commit` worker. `show_commit` accepts only `HEAD` or a 4–64 digit hex commit id, rejects option-like and all-zero uncommitted ids, reads author/parent/subject/body metadata, pins the patch command to the resolved full hash, and streams at most 512 KiB + one probe byte of `git show` stdout before terminating Git and truncating at a UTF-8 boundary; the modal renders loading/error/details/patch states. A `QuickDiffState` worker runs path-limited `git diff --unified=0` in the background, maps added/modified/deleted runs to current line numbers and renders gutter bars with VS Code Dark default colors. Settings cover `scm.diffDecorations` (all/gutter/none), gutter width, always/hover visibility and click-to-open unified diff. Unsaved edits hide stale decorations; save, stage and commit trigger a refresh. The diff viewer uses path-limited `diff_path` instead of scanning the whole repository. The quick-diff result also retains zero-context `DiffHunk`s. Clicking a gutter opens an inline-anchored peek near the editor row with removed (red) and added (green) lines, “Stage This Hunk” and “Revert This Hunk” when the header is a regular tracked modification, and an open-full-diff entry. Hunk actions send the selected raw patch hunk back to `git apply --cached --unidiff-zero` or `git apply --reverse --unidiff-zero`; the current header is compared with the expected hunk before applying, and a successful revert reloads the clean active buffer. Navigation mirrors VS Code QuickDiffModel: `editor.action.dirtydiff.next`/`previous` (`Alt+F3`/`Shift+Alt+F3`) open or cycle the inline hunk preview; `workbench.action.editor.nextChange`/`previousChange` (`Alt+F5`/`Shift+Alt+F5`) use exclusive hunk searches that wrap to the first/last change, jump to its modified start line, clear extra selections, and reveal the cursor. A true virtual-line in-editor diff, side-by-side three-way merge editor and overview ruler/minimap/pattern remain future work.

## 10. Configuration, themes and symbols

Settings load in order: defaults → user config → `.vscode` → `.rustcode`. Keymap evaluation supports common `when` boolean expressions. `tmTheme` files are parsed into global colors and scope colors.

The `gui` feature enables `rc-syntax/tree-sitter`; pure CLI builds retain the zero-dependency `PlainEngine` fallback. Each `DocumentState` owns a `SyntaxSession` containing the boxed engine and a persistent UTF-8 mirror of the last parsed source. Opening or reloading performs a full parse. For a single-edit transaction, `SourceEdit::from_transaction` derives old/new byte offsets and byte-column row positions from the post-edit rope plus transaction text; the session patches the mirror in place and `TreeSitterEngine::apply_edit` marks the old tree with `Tree::edit` and reparses against it with `Parser::parse(Some(&tree))`. The engine then uses `Tree::changed_ranges` plus edited-line expansion: cached highlights are stored in byte coordinates, suffix highlights shift by the edit delta, only spans overlapping affected lines are dropped/recomputed by a range-pruned tree walk, and the sorted cache is converted once to char positions for `ParsedDocument`. `EditorView` indexes single-line highlights into per-line offsets and keeps multi-line spans in a compact side list, so rendering a visible row no longer scans every token in the file. Undo feeds the inverse transaction through the same incremental path; multi-edit transactions (multi-cursor, replace-all, multi-file LSP edits) or any mirror mismatch fall back to a fresh parse. Tab switches move the whole `DocumentState`, keeping syntax state alive.

Rust document symbols use a lightweight lexical extractor in `rc-syntax` so they work without tree-sitter. Outline reuses this tree; `Ctrl+Shift+O` flattens the current file and forces any pending debounced refresh first; `Ctrl+T` starts a background scan over workspace Rust files (2 MB file cap, 20,000-symbol cap) with generation cancellation and name/path ranking. Editing schedules a 120 ms Outline rebuild and resets the deadline on subsequent keystrokes; when due, a named `rc-outline-refresh` thread scans a captured buffer with its document generation, and the frame loop polls and applies the result only if that generation is still current. Edits during a scan discard stale results and reschedule; opening the symbol picker forces a synchronous refresh, while switching documents cancels the old task and rebuilds immediately.

## 11. Extension host and security model

The first native WASM extension host is implemented in `rc-ext`. It parses a VS Code-shaped `package.json` subset (`displayName`, `activationEvents`, command `title`/`category`, `engines.rustcode`, `permissions`), scans workspace `.rustcode/extensions`, the user extension root and `RUSTCODE_EXTENSIONS`, then compiles modules lazily with `wasmi` and caches them. Each command invocation uses an isolated `Store`/instance with 20M instruction fuel, 16 MiB linear memory, a 4 MiB module cap, a 128-frame recursion limit, 4,096 host calls and a 4 MiB read budget. The guest ABI exposes `rustcode_alloc`, `rustcode_dispatch`, `rustcode.log` and `rustcode.fs_read`. `fs.read` requires the matching manifest permission and canonicalizes both the workspace root and target path, rejecting absolute paths, `..`, non-files and symlink escapes.

The workbench merges contributed commands into the command palette and displays logs/JSON results in the Output panel. Execution is still synchronous inside the editor process and bounded by quotas; it is **not** yet a separate extension-host process, does not persist state between commands, and does not implement activation-event gating, WASI, `fs.write`, `process.spawn`, `net`, the Rust guest SDK or the VS Code JavaScript API. Moving dispatch into a dedicated worker/process, cancellation and least-privilege APIs are the next extension milestones. See the [WASM Extension Development Guide](./extension-development.md) for the ABI and limits.

Security reporting policy is in [SECURITY.md](../../SECURITY.md). No third-party security audit has been completed.

## 12. Testing and performance strategy

The test strategy combines:

- Pure model tests for core editing, JSONC, search, tasks, LSP parsing, VT sequences and workspace symbols.
- In-memory duplex JSON-RPC tests for LSP cancellation and out-of-order responses.
- In-memory DAP framing/service/session tests plus real debugpy smokes for the core session and GUI controller.
- Real WASM binary/WAT integration tests for manifest discovery, lazy compilation, JSON invocation, logs, permission/path enforcement, fuel exhaustion and output-panel integration.
- Real process smokes for ConPTY shell output, task execution/termination, rust-analyzer hover/references/rename/formatting Git merge conflicts (including a two-parent merge commit) Git Blame (commit metadata, uncommitted lines, settings, toggles, headless decoration rendering, and background commit details/patch modal with bounded truncation) and Git Quick Diff (line mapping, real-repository gutter shapes, edits, save and staging refresh).
- Headless egui frame rendering to exercise layout, palettes and bottom panels without a visible window.

Performance work must move from microbenchmarks to a pinned same-machine suite (startup, input latency, frame time, RSS, large files, search, LSP, Git). The protocol and current numbers are in the [Benchmark Report](./benchmark-report.md). On the current release with GUI + tree-sitter, a same-binary 3×120-sample CPU-side A/B measured 2,000-function Rust typing at 4.814/4.734/5.639 ms mean/P50/P99 with single-edit incremental updates and line-indexed rendering versus 26.322/24.297/44.039 ms with a forced full reparse per key (P50 -80.5%, P99 -87.2%, 5.47× throughput); plain-text typing is 1.948/2.233 ms P50/P99 and 10k-line scrolling 0.305/0.381 ms. Outline remains on the 120 ms debounce + generation-guarded background worker. Optimization priorities now include lazy viewport-only extraction and cancellable initial parsing for huge files, multi-edit incremental updates, layout/color-run caching, background caches and priority scheduling; real-window present latency and cross-editor interaction comparisons remain open.
