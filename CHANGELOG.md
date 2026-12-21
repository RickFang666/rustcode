# Changelog / 更新日志

All notable changes are documented here. The project is pre-1.0; interfaces may change.

## [Unreleased] — 2026-12-22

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
- Git merge-conflict workflow: Merge Changes group, in-editor conflict bar, two-way/diff3 marker parser, current/incoming/both and cursor-side accept, previous/next navigation, accept-all commands, official `merge-conflict.*` command IDs, `merge-conflict.autoNavigateNextConflict.enabled`, undoable transactions and dirty-buffer staging protection. Real Git integration resolves two conflicts, undoes, stages a saved result and completes a two-parent merge commit. / Git 合并冲突工作流：合并更改分组、编辑器冲突条、两路/diff3 标记解析、当前/传入/双方与光标选边、上一处/下一处、全部接受命令、官方 `merge-conflict.*` 命令 ID、自动跳转设置、可撤销事务与脏缓冲暂存保护；真实 Git 集成测试验证两处冲突解决、撤销、保存暂存并完成双父合并提交。
- DAP debugging stack: `rc-dap` framing/background worker, request multiplexing, timeout/stale filtering, JSONC `launch.json` + variable expansion, adapter mapping/discovery, stateful session with breakpoints, threads/stack/scopes/variables, Watch, REPL, stepping, `runInTerminal`, and clean lifecycle. / DAP 调试栈：`rc-dap` 分帧/后台工作线程、请求多路复用、超时与陈旧响应过滤、JSONC `launch.json` 与变量展开、适配器映射/发现、带断点/线程/调用栈/作用域/变量/Watch/REPL/单步/`runInTerminal` 的状态机会话与退出清理。
- VS Code-style Run and Debug workbench: sidebar with config picker and Variables/Watch/Call Stack/Breakpoints, floating toolbar, gutter breakpoints and current execution-line highlight, Debug Console bottom tab, status-bar debug entry, F5/F6/F9/F10/F11 shortcuts, and real PTY terminal launch for `runInTerminal`. / VSCode 风格运行与调试工作台：配置选择及变量/监视/调用堆栈/断点侧栏、浮动工具条、行号区断点与当前执行行高亮、调试控制台底部标签、状态栏调试入口、F5/F6/F9/F10/F11 快捷键，以及 `runInTerminal` 真实 PTY 终端启动。
- Real `debugpy` 1.8.23 smoke tests for both `DebugSession` and GUI `DebugManager`: verified breakpoint, locals, Watch, REPL, step-over and clean exit. / 真实 `debugpy` 1.8.23 冒烟同时覆盖 `DebugSession` 与 GUI `DebugManager`：断点验证、局部变量、Watch、REPL、单步与正常退出。
- Breakpoint condition/hit-count/logpoint editor from the Breakpoints view, plus debug restart from the sidebar/toolbar and `Ctrl+Shift+F5`; real debugpy smoke now verifies a conditional breakpoint, restart and re-hit. / 断点视图支持编辑条件/命中次数/Logpoint，运行与调试侧栏、工具条及 `Ctrl+Shift+F5` 支持重启调试；真实 debugpy 冒烟验证条件断点、重启与再次命中。
- Terminal selection/copy and search: drag selection anchored at the original press point, cross-row/Unicode `Ctrl+Shift+C` copy, `Ctrl+F`/`F3`/`Shift+F3` search over bounded scrollback+screen, match highlighting and scroll-to-match. / 终端选区复制与查找：按下点锚定的拖动选择、跨行/Unicode `Ctrl+Shift+C` 复制、覆盖有界回滚与屏幕的 `Ctrl+F`/`F3`/`Shift+F3` 查找、匹配高亮与滚动定位。
- Task orchestration and diagnostics: `dependsOn` parallel/sequence staged plans with shared-dependency dedupe, cycle/missing detection, fail-fast chaining and whole-plan termination; `problemMatcher` streaming for `$rustc`/`$gcc`/`$tsc`/`$msCompile` and custom single-line patterns merged into source-labelled Problems/status-bar counts. / 任务编排与诊断：`dependsOn` 并行/串行阶段计划、共享依赖去重、循环/缺失检测、失败中止与整链终止；`problemMatcher` 流式解析 `$rustc`/`$gcc`/`$tsc`/`$msCompile` 与自定义单行正则并汇入带来源的 Problems/状态栏计数。
- Terminal link interaction: per-row URL and file path detection with optional `:line:column`, Ctrl+hover underline and pointing cursor, Ctrl+Click editor jump for files, and shell-free OS protocol-handler launch for `http`/`https` URLs. / 终端链接交互：逐行识别 URL 与带 `:行:列` 的文件路径、Ctrl+悬停下划线与手型光标、Ctrl+Click 文件跳转编辑器，以及无 shell 注入的 `http`/`https` 系统协议处理器打开。
- Workbench reliability fixes found during live debugging: UTF-8 BOM JSONC parsing for launch/settings files, standalone editor row geometry for cursor/caret/click/breakpoint hit-testing, forced egui Dark theme before styling 0.38 widgets, and maximized HiDPI-friendly startup. / 实机调试中修复的工作台问题：launch/设置 JSONC 的 UTF-8 BOM 解析、编辑器单行几何（光标/点击/断点命中）、egui 0.38 控件样式前强制 Dark 主题，以及高分屏友好的最大化启动。
- Bilingual README and documentation, dual MIT/Apache-2.0 license files, contribution/security policies, issue/PR templates, Dependabot and expanded CI including real rust-analyzer smokes.

- Git Blame: background `git blame --porcelain`, current-line status-bar attribution, optional current-line editor decoration, VSCode-style templates, short-hash and ignore-whitespace settings, `git.blame.toggleEditorDecoration`/`git.blame.toggleStatusBarItem`, generation-based stale filtering, immediate uncommitted state on edits and refresh after save. / Git Blame：后台 `git blame --porcelain`、当前行状态栏归属、可选当前行编辑器装饰、VSCode 风格模板、短哈希与忽略空白配置、官方切换命令、基于 generation 的过期结果过滤、编辑时立即显示未提交并在保存后刷新。

- Git Quick Diff: background path-limited `git diff --unified=0`, added/modified/deleted gutter markers with VS Code Dark colors, `scm.diffDecorations*` visibility/width/hover/click-to-open settings, stale-mark hiding during edits, refresh after save/stage/commit and path-limited diff viewer reads. / Git Quick Diff：后台单文件 `git diff --unified=0`、VS Code Dark 色板新增/修改/删除 gutter 标记、`scm.diffDecorations*` 可见性/宽度/hover/点击打开设置、编辑中隐藏过期标记、保存/暂存/提交后刷新，以及单文件 diff 查看器读取。

- Terminal OSC 8 hyperlinks: BEL/ST termination, bounded `id`/URI interning, cell-level hyperlink ids preserved across wide glyphs/scrollback/alternate screen, metadata-first link detection, HTTP(S) and percent-decoded `file://` targets, and oversized-sequence protection. / 终端 OSC 8 超链接：BEL/ST 终止、有界 `id`/URI 复用、单元格链接 ID 随宽字符/回滚/备用屏保留、链接元数据优先、HTTP(S) 与百分号解码 `file://` 目标以及超长序列保护。

- `merge-conflict.compare`: side-by-side LCS comparison window for the active conflict block, current/incoming branch labels, per-block opening from the conflict bar and command palette, bounded large-block fallback and headless render coverage. / `merge-conflict.compare`：当前冲突块的并排 LCS 比较窗口、当前/传入分支标签、冲突条与命令面板逐块打开、大块有界回退和无窗口渲染测试。

- Task inputs: `promptString` (password masking and echo-header redaction) and `pickString` (string or label/value options), `${input:ID}` expansion in command/args/cwd/env, ordered plan-reference prompts, cancellation without spawning and clear errors for missing inputs. / 任务 inputs：`promptString`（密码遮蔽与回显脱敏）和 `pickString`（字符串或 label/value 选项）、`${input:ID}` 解析到 command/args/cwd/env、按计划引用顺序提示、取消不启动任务以及缺失输入明确报错。

- Debug exception filters and exception stops: adapter `exceptionBreakpointFilters` capabilities, sidebar checkboxes, live `setExceptionBreakpoints`, selection persistence across restart, `exceptionInfo` retrieval, exception banner and exception-pause status bar. Real `debugpy` verifies the `uncaught` filter and `ZeroDivisionError` stop/continue/exit. / 调试异常过滤器与异常停驻：解析适配器 `exceptionBreakpointFilters`、侧栏勾选、实时 `setExceptionBreakpoints`、重启保留选择、请求 `exceptionInfo`、异常横幅与异常暂停状态栏；真实 `debugpy` 验证 `uncaught` 过滤器及 `ZeroDivisionError` 停驻/继续/退出。

- Debug inline values: advertise `supportsInlineValues`, request `inlineValues` for the selected stack frame, parse variable/expression/type/line metadata, render inline badges on matching editor lines with type/expression tooltips, and refresh/clear on frame changes and resume. / 调试内联值：声明 `supportsInlineValues`、按选中栈帧请求 `inlineValues`、解析变量/表达式/类型/行信息、在对应编辑器行显示徽标及类型/表达式 tooltip，并在切帧/继续运行时刷新或清理。

- Startup/memory optimization: `GitState` skips discovery threads/commands outside Git repositories, and Windows `git` subprocesses use `CREATE_NO_WINDOW` to avoid console-host overhead. / 启动/内存优化：`GitState` 在非 Git 仓库中跳过探测线程与命令，Windows `git` 子进程使用 `CREATE_NO_WINDOW` 避免控制台宿主开销。

- Windows GUI startup optimization: the shared CLI/GUI executable detaches its console in `gui` mode (`FreeConsole`), eliminating the otherwise persistent `conhost.exe` child from the running editor process tree. / Windows GUI 启动优化：共用 CLI/GUI 可执行文件在 `gui` 模式调用 `FreeConsole` 释放控制台，消除常驻 `conhost.exe` 子进程。

- Same-machine startup/process-tree benchmark: pinned RustCode `8000cc1`, RSCode `1.151.0.5` and VS Code `1.151.1`; 3 rotated rounds, 15 measured samples/editor, SHA-256-verified official editor archives, isolated profiles and neutral non-Git workspace. Median 5-second process-tree Working Set: RustCode 75.93 MB, RSCode 311.98 MB, VS Code 1737.62 MB; time to first window: 362.57 ms / 330.68 ms / 296.37 ms. / 同机启动/进程树基准：固定 RustCode `8000cc1`、RSCode `1.151.0.5`、VS Code `1.151.1`，3 轮轮换、15 个正式样本/编辑器、校验官方包 SHA-256、隔离配置与中性非 Git 工作区；5 秒进程树 Working Set 中位数分别为 75.93 MB / 311.98 MB / 1737.62 MB，首窗口时间 362.57 ms / 330.68 ms / 296.37 ms。

- UI backend optimization: switched `eframe` from its default wgpu/accesskit stack to the glow OpenGL backend with explicit `default_fonts`, `clipboard`, `links`, `x11` and `wayland` features. The release executable dropped from ~15 MB to ~9.8 MB and a 5-sample smoke measured idle process-tree Working Set dropping from ~145 MB to ~76 MB; formal cross-editor rerun is tracked in the benchmark report. / UI 后端优化：将 `eframe` 从默认 wgpu/accesskit 堆栈切换为 glow OpenGL，并显式启用默认字体、剪贴板、链接及 x11/wayland；发布可执行文件约 15 MB 降至 9.8 MB，5 样本冒烟中空闲进程树 Working Set 约 145 MB 降至 76 MB，正式跨编辑器复测记录在基准报告。

- Compound and background tasks: allow `dependsOn`-only compound tasks with no command, parse `isBackground`, release subsequent plan stages and new work after launching background tasks, track plan-owned tasks for termination, and cover real-process non-blocking orchestration. / 复合与后台任务：支持无 command 的 `dependsOn` 复合任务、解析 `isBackground`、后台任务启动后放行后续阶段与新任务、记录计划归属任务用于终止，并覆盖真实进程非阻塞编排测试。

- Background readiness matchers: parse and validate `problemMatcher.background` (`activeOnStart`, `beginsPattern`, `endsPattern`), signal `BackgroundReady` from task output streams, gate dependent plan stages until ready, and preserve start-ready behavior for matcher-less background tasks. / 后台就绪匹配：解析校验 `problemMatcher.background`（`activeOnStart`、`beginsPattern`、`endsPattern`），从任务输出流发出 `BackgroundReady`，在就绪前阻塞依赖阶段，并保留无 matcher 后台任务的启动即放行行为。

- Task matcher compatibility: custom `problemMatcher.pattern` now accepts non-empty ordered arrays, merging captured file/line/column/severity/code/message fields across consecutive lines, resetting incomplete sequences on unrelated output and supporting a fresh restart; legacy task `isWatching` and `problemMatcher.watching` fields map to background readiness. / 任务匹配器兼容：自定义 `problemMatcher.pattern` 支持非空有序数组，按顺序跨行合并文件/行/列/严重级别/代码/消息字段，在无关输出时重置未完成序列并允许重新开始；兼容旧任务 `isWatching` 与 `problemMatcher.watching` 后台就绪字段。

- VSCode-style preview tabs and drag tab reordering: Explorer single-click and Quick Open mouse-click open italic preview tabs, a clean active preview is replaced in place, editing, double-clicking or pressing Enter in Quick Open pins the tab, and dragging tabs reorders them while preserving the active document and preview flag. / VSCode 风格预览标签与拖拽重排：Explorer 单击与 Quick Open 鼠标单击打开斜体预览标签，干净预览原地替换，编辑、双击或 Quick Open Enter 固定标签；拖动标签可重排并保持活动文档与预览状态。

- Sandboxed WASM extension host MVP: VS Code-shaped `package.json` subset (`displayName`, `activationEvents`, command `title`/`category`, `engines.rustcode`, `permissions`), workspace `.rustcode/extensions` and user extension discovery, lazy wasmi compilation with module cache, isolated per-command stores, 20M instruction fuel, 16 MiB memory, 4 MiB module, host-call and I/O budgets, `rustcode.log`, permission-gated canonical `rustcode.fs_read`, command-palette integration, Output-panel logs/results and status feedback. Includes a runnable WAT sample and bilingual extension guide. This is a native WASM ABI MVP, not VS Code JavaScript extension compatibility. / 沙箱化 WASM 扩展宿主首版：VSCode 风格 `package.json` 子集（`displayName`、`activationEvents`、命令 `title`/`category`、`engines.rustcode`、`permissions`）、工作区 `.rustcode/extensions` 与用户扩展发现、wasmi 惰性编译与模块缓存、每次命令独立 Store、20M 指令燃料/16 MiB 内存/4 MiB 模块/主机调用与 I/O 预算、`rustcode.log`、受权限约束且规范化路径的 `rustcode.fs_read`、命令面板接入、Output 日志/结果与状态栏反馈；附带可运行 WAT 示例和中英文扩展开发指南。这是原生 WASM ABI 首版，不等同于 VSCode JavaScript 扩展兼容。

### Verification / 验证

- Workspace tests, Clippy with tree-sitter + GUI features, ConPTY/task/LSP/DAP real-process tests.
- `debugpy_smoke`, `debugpy_workbench_smoke` and `debugpy_exception_smoke`: real Python conditional breakpoint, locals, Watch, REPL, step-over, restart re-hit, `uncaught` exception filter/`ZeroDivisionError` stop and exit; `rc-core` has 46 tests, `rc-git` has 14 tests, `rc-terminal` has 14 tests, `rc-workspace` has 29 tests, `rc-tasks` has 14 tests, `rc-ext` with `wasm` has 17 tests and `rc-ui-egui` has 93 unit/headless-render tests, including real Git conflict/compare/Blame/Quick Diff, OSC 8, task-input and WASM extension-palette/Output workflows.
- `advanced_lsp_smoke` on real rust-analyzer: references, cross-file rename edits and formatting edits.
- Reference VS Code checkout pinned to `5752945b2d8e` (2026-12-21), outside this repository.
