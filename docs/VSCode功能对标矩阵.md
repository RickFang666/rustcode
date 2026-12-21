# VSCode 功能对标矩阵

> 更新日期：2026-12-22。状态含义：✅ 已实现并有自动化或真实进程验证；🟡 部分实现/首版；⬜ 未实现。
> 本矩阵描述真实完成度，不把路线图项目写成已完成，也不宣称已经全面兼容 VSCode。

## 已采用的开源资产与参考

- **Codicons**：VSCode 官方 `@vscode/codicons 0.0.46-24`，TTF 内嵌，746 个 glyph 映射，见 `vendor/codicons` 与 `THIRD_PARTY_NOTICES.md`。
- **Dark Modern 色板**：`#1f1f1f` 编辑器、`#181818` 侧栏/标题、`#2b2b2b` 边框、`#264f78` 选区、`#0078d4` 强调色。
- **协议与文件格式**：LSP、JSONC settings、keybindings、`tasks.json`、TextMate `.tmTheme`。
- **官方源码参考**：`microsoft/vscode` 固定提交见 [参考VSCode](./参考VSCode.md)；仅作对照，不混入仓库。

## 功能矩阵

| 领域 | VSCode 能力 | 状态 | RustCode 实现与剩余差距 |
|---|---|---|---|
| 窗口 | 自定义标题栏、菜单、窗口按钮 | ✅ 首版 | 无边框 egui 标题栏、菜单、拖拽、最小化/最大化/关闭 |
| 布局 | 活动栏、主侧边栏、编辑器组、面板、状态栏 | 🟡 | 活动栏、资源管理器/搜索/SCM/运行和调试、顶部标签、底部问题/输出/终端/调试控制台已完成；分屏与可拖拽布局待补 |
| 图标 | Codicons 全量映射 | ✅ | 官方字体与 746 项 glyph 映射 |
| 主题 | Dark Modern、TextMate 颜色主题 | 🟡 | 内置 Dark Modern 与拖入 `.tmTheme` 导入；完整 TextMate 语法规则与主题市场待补 |
| 资源管理器 | 文件树、忽略规则、文件操作 | 🟡 | 惰性展开、嵌套 `.gitignore`、刷新、新建/重命名/安全删除、底部 Outline；多选、拖拽移动、reveal 待补 |
| 编辑器 | 选区、多光标、撤销、查找替换、IME、编码 | 🟡 | Rope、事务撤销、多光标、Unicode 查找替换、BOM/UTF-16 保留、自动括号/缩进；GUI 启用真实 tree-sitter；每文档持久 `SyntaxSession` 与输入镜像，单条编辑以 UTF-8 字节偏移/行列构造 `SourceEdit`，通过 `Tree::edit` + 旧树 `Parser::parse` 增量重解析 Rust，再以 `changed_ranges` + 编辑行扩展范围、仅平移/删除重叠的字节高亮缓存并重扫受影响节点，`EditorView` 使用行索引按需取 token；多编辑/缓存不一致安全回退全量解析；代码折叠、列选择、词级命令、宏待补 |
| 标签页 | 打开、切换、关闭、脏保护、预览与重排 | 🟡 | 状态保留多标签、保存/不保存/取消确认；预览标签（Explorer 单击/Quick Open 鼠标单击预览，干净预览原地替换，编辑、双击或 Quick Open Enter 固定，斜体标题与 tooltip）；标签栏拖拽重排并保持活动文档与预览状态；分屏编辑器待补 |
| 导航 | Quick Open、命令面板、跳转 | ✅ 首版 | `Ctrl+P`、`Ctrl+Shift+P`、`Ctrl+G` 行/列、`Ctrl+Shift+P` 命令、`Ctrl+Shift+O` 文件符号、`Ctrl+T` 后台工作区符号；最近文件排序和 `@`/`:` 组合语法待补 |
| 外部修改 | 磁盘修改检测、自动重载、脏缓冲冲突处理 | ✅ 首版 | 后台仅轮询已打开文件；干净标签自动重载，脏标签提供从磁盘重新加载/用编辑器内容覆盖/保留内容，删除文件可提示并重新创建；并排比较视图与同长度同时间戳强制检测待补 |
| 大纲 | Explorer 内 Outline | ✅ 首版 | 当前 Rust 文件分层符号、折叠与点击跳转，随编辑刷新 |
| 查找/替换 | 文件内、工作区内 | ✅ 首版 | 正则、大小写、全词、结果分组、原子全局替换、脏文件保护；包含/排除、保留大小写、选区范围选项待补 |
| 设置 | JSONC、层级覆盖、热重载 | 🟡 | 用户 + `.vscode` + `.rustcode` 层级；设置 UI 与 schema 补全待补 |
| 快捷键 | `keybindings.json` 与 `when` | 🟡 | 默认常用快捷键、用户/工作区覆盖和常用 `when`；多段 chord、完整 when 语法待补 |
| LSP 基础 | 诊断、hover、补全、定义 | ✅ | 内置 `rust-analyzer` 路由与受信任 `lsp.json` 配置的 stdio 服务器均可驱动当前活动文档；诊断下划线、F1/F12/Ctrl+Space；补全弹窗解析直接返回或启用 `completionProvider.resolveProvider` 后按需 `completionItem/resolve` 的 string/MarkupContent `documentation` 与 `detail`，保留原始 `data`，在选中项旁显示可滚动文档侧栏；取消/切换选中项可重试、过期代际与标签不匹配响应丢弃，空帧/仅指针帧不再误关弹窗；接受补全时将主插入与 UTF-16 同文档 `additionalTextEdits`（如自动导入）合并为单个可撤销事务，重叠编辑拒绝、支持撤销一次回滚；并在同步最新文档后派发可选 `command`；协商 `commitCharactersSupport`/`insertReplaceSupport`，输入提交字符时先接受补全再继续输入该字符，主替换范围优先使用服务端 `textEdit.range` 与 `InsertReplaceEdit.insert`/`replace`，声明 `snippetSupport=true`，解析 `insertTextFormat=2` 的 tabstop、默认占位符、choice、嵌套占位符与常用 TextMate 变量，展开为单遍无正则解析；Tab/Shift+Tab 导航会选中占位文本，输入/删除/替换事务实时映射后续范围，Esc/方向键/鼠标点击退出，纯文本 `$0` 不误展开；真实 `advanced_lsp_smoke` 经惰性 `completionItem/resolve` 返回带文档的 `smoke_documented_helper()` snippet 及 `Instant` 自动导入编辑，真实 hover 冒烟通过 |
| LSP 高级 | 引用、格式化、重命名、代码动作、签名帮助 | ✅ 首版 | Shift+F12、Shift+Alt+F、F2 跨文件 WorkspaceEdit、Ctrl+. 代码动作、Ctrl+Shift+Space 参数提示；按 `initialize` 的 `signatureHelpProvider.triggerCharacters`/`retriggerCharacters` 在输入后等待 120ms 文档同步再发 `textDocument/signatureHelp`，发送 `triggerKind` 1/2/3、`triggerCharacter` 与 `isRetrigger`（弹窗打开时普通编辑走 ContentChange）；解析多签名、签名字符串与 `[start,end]` 参数高亮、Markdown/string 文档、越界 activeSignature/activeParameter 收敛，弹窗高亮当前参数并显示文档；多签名时 Up/Down、Alt+Up/Down 与弹窗上下箭头循环重载而不移动光标，Esc 关闭；LSP 语义 token：协商 `semanticTokensProvider.full`/legend，声明 relative 且 `delta=false`、`range=false`，`didOpen` 与防抖 `didChange` 后自动请求 full，按行缓存、转换 UTF-16 并切分语法片段叠加 Dark+ 语义色；真实冒烟在打开与变更后均收到非空 token，当前未实现 delta/range 增量。真实冒烟验证 4 引用、2 文件重命名、2 格式化编辑与 1 个签名及内容变更重触发 |
| LSP 调度 | 防抖、取消、陈旧响应、恢复、多语言路由 | ✅ 首版 | 120ms 同步防抖、请求家族取消（含 SignatureHelp 家族）、版本校验、非阻塞多路复用、`$/cancelRequest`、指数退避崩溃重启（真实进程 smoke 验证）；用户级 `lsp.json` 与仅在 `allowWorkspaceServers: true` 时叠加的 `.rustcode/lsp.json`（JSONC、同服务器键覆盖、重复 languageId 拒绝，工作区不能自行开启信任）；按 `languageIds` 惰性启动独立 stdio 服务器并按服务器键池化复用，非活动管理器约 500ms 低频轮询、Problems 聚合所有管理器诊断；每服务器根标记/环境变量/初始化选项、自动安装与配置热加载待补 |
| Git | 状态、diff、暂存、提交、分支与远端同步 | 🟡 | 后台状态、变更分组、统一 diff、stage/unstage、commit、本地分支选择/安全切换、状态栏入口、ahead/behind、后台 Fetch/Pull(--ff-only)/Push/Sync、Stash 储藏（可选含未跟踪文件）/应用/弹出/删除与管理面板、拉取/储藏前未保存保护；合并更改分组、两路/diff3 冲突标记解析、编辑器浮动冲突条、当前/传入/双方、采用光标所在侧、上一处/下一处、整文件全部接受（单事务撤销）、官方 `merge-conflict.*` 命令（含 `merge-conflict.compare` 并排 LCS 冲突比较窗口、当前/传入分支标签与逐块打开）、`merge-conflict.autoNavigateNextConflict.enabled` 设置、脏缓冲禁止误暂存并在保存后标记已解决、真实 Git 合并双父提交集成测试；后台 `git blame --porcelain`、当前行状态栏项、可选当前行编辑器装饰、`${hash}`/`${hashShort}`/`${subject}`/`${authorName}`/`${authorEmail}`/`${authorDate}`/`${authorDateAgo}` 模板、短哈希与忽略空白配置、`git.blame.toggleEditorDecoration`/`git.blame.toggleStatusBarItem` 命令、优雅过期过滤、编辑中未提交状态与保存后刷新，点击状态栏 Blame 或执行 `git.viewCommit`/`git.openCommit` 后在命名后台线程打开提交详情（完整/短哈希、作者/邮箱/日期、父提交、标题/正文、`git show` 统计与 patch），提交对象先解析为完整哈希再读取补丁，stdout 最多保留 512 KiB+1 字节即终止子进程并按 UTF-8 字符边界截断，未提交行明确拒绝；后台 Git Quick Diff 按单文件读取 `git diff --unified=0`，用 VS Code Dark 默认色板绘制新增/修改/删除 gutter 标记，支持 `scm.diffDecorations`（all/gutter/none）、`scm.diffDecorationsGutterWidth`、`scm.diffDecorationsGutterVisibility`（always/hover）与 `scm.diffDecorationsGutterAction`，编辑中隐藏过期标记并在保存/暂存/提交后刷新；Quick Diff 同次读取保留零上下文 `DiffHunk`，点击 gutter 打开锚定行内的红/绿 hunk 预览，提供“暂存此块”（原始 patch `git apply --cached --unidiff-zero`）、“还原此块”（`git apply --reverse` 并重载活动缓冲）与打开完整差异入口，应用前比对当前 hunk 头防止陈旧块误应用，仅普通已跟踪文本文件支持逐块操作；命令 `editor.action.dirtydiff.next`/`previous`（`Alt+F3`/`Shift+Alt+F3`）显示并循环行内预览，`workbench.action.editor.nextChange`/`previousChange`（`Alt+F5`/`Shift+Alt+F5`）按 VS Code 的 exclusive hunk 搜索移到 hunk 起始行并环绕文件首尾，移动到首/末更改时会将光标滚动到可见区域；真正虚拟行内联 diff 编辑器、并排三方合并编辑器、overview ruler/minimap/pattern 仍待补 |
| 终端 | PTY、VT、颜色、多实例 | 🟡 | ConPTY/portable-pty、VT 屏幕/回滚、SGR 16/256/TrueColor、光标/擦除/滚动/备用屏、宽字符、流式 UTF-8、多实例标签（新建/切换/关闭/退出状态）、聚焦后直接键盘输入/粘贴/方向键/Ctrl+C、拖动选区与 `Ctrl+Shift+C` 复制、`Ctrl+F`/`F3` 终端内查找与匹配高亮/滚动定位、Ctrl+悬停 URL/文件链接下划线与 Ctrl+Click 打开（文件 `:行:列` 跳转编辑器、URL 调系统处理器）；OSC 8 显式超链接（BEL/ST、`id` 与 URI 去重、有界 1024 项、宽字符/回滚/备用屏保留）、链接元数据优先于可见文本、HTTP(S)、带地址校验的 `mailto:` 与 `file://`（百分号解码）目标；VT 软换行标记随滚动/备用屏/擦除维护，连续换行行组成逻辑行，OSC 8、普通 URL 与文件 token 跨行合并为单链接并绘制多段统一悬停下划线，显式换行不误合并；更多 URI 协议与远程链接策略待补 |
| 任务/输出/问题 | tasks.json、构建任务、输出、问题列表 | ✅ 首版 | 用户级 `tasks.json` → `.vscode/tasks.json` → `.rustcode/tasks.json` 分层（同名任务后层覆盖、inputs 按 id 后层覆盖）、Process/Shell、`promptOnClose`（显式 `isBackground`/`isWatching` 时默认 `!isBackground`，否则默认 true；`close_requested` 触发 `CancelClose` 与任务列表确认弹窗，确认终止全部运行任务并退出，取消继续运行；非确认后台任务静默终止；修复 finished 与 Exited 事件竞态导致的完成事件丢失）、当前平台 `windows`/`linux`/`osx` 顶层覆盖对象（按字段覆盖 command/args/type/group/options/dependsOn/isBackground/presentation/problemMatcher，允许仅当前平台提供 command 或 dependsOn；非当前平台非法覆盖忽略、当前平台非对象覆盖报错）、VSCode 变量、`${env:...}`、`inputs`（`promptString` 密码遮蔽与回显脱敏、`pickString` 字符串/label-value 选项、`command` 调用已加载 WASM 扩展命令并传递可选对象/数组/字符串 `args`，返回 string 使用、null 取消、非 string 报错，非交互项自动解析并与弹窗按计划引用顺序交错执行、`${input:ID}` 解析到 command/args/cwd/env、取消不启动）、`dependsOn` 并行/串行阶段与共享依赖去重、循环/缺失/失败中止、无 command 的复合任务、`isBackground` 后台任务（`problemMatcher.background` 的 `beginsPattern`/`endsPattern`/`activeOnStart` 就绪门控，无 matcher 时启动即放行；不阻塞新任务，计划终止仅终止归属任务；兼容 `isWatching`、`problemMatcher.watching` 与 `watchedTaskBeginsRegExp`/`watchedTaskEndsRegExp` 旧字段；`beginsPattern`/`endsPattern` 支持字符串或 `{regexp, file}` 对象并校验正则与正整数捕获索引；`beginsPattern.file` 命中时解析相对/绝对路径并按 owner+路径发出清理事件，应用只移除同 owner/路径旧 Problems 并保留新周期诊断）、默认生成任务 Ctrl+Shift+B、任务选择、终止进程树与整条任务链、`problemMatcher`（`$rustc`/`$gcc`/`$tsc`/`$msCompile` 与自定义单行/有序多行 `pattern` 序列，逐行合并文件/位置/严重级别/代码/消息并在失配时恢复；仅最后一项的 `loop: true` 保留前置捕获并持续匹配后续行，每行产出独立诊断，新头部或无关输出会正确切换/清理状态）实时汇入 Problems 与状态栏；自定义 matcher 对象支持 `base` 继承 `$rustc`/`$gcc`/`$tsc`/`$msCompile`，可逐项覆盖 `owner`/`source`/`severity`/`fileLocation`/`pattern`/`background` 并继承未覆盖的内置正则或后台配置，未知 base 报错；扩展可通过 `contributes.problemPatterns` 提供命名单行/多行 pattern、通过 `contributes.problemMatchers` 提供命名 matcher，任务以 `$name` 引用，支持跨扩展 `base` 链展平、内置 `$tsc`/`$msCompile`/`$gcc` pattern 引用、后加载同名覆盖、缺失/环形引用隔离报错并保留其它有效贡献，真实进程任务诊断已覆盖；扩展 TaskProvider/自定义执行与 matcher 选择器标签待补 |
| 调试 | DAP、断点、调用栈、变量 | 🟡 | `rc-dap` 后台分帧/请求多路复用/超时与陈旧响应丢弃；JSONC `launch.json`、变量展开、适配器显式映射与发现；`preLaunchTask`/`postDebugTask` 支持字符串或 `{label}` 对象并展开变量，不发送给 DAP；预启动任务走完整任务计划（inputs、依赖、后台就绪门控）后才创建调试会话，失败/取消/手动终止取消待启动调试，调试会话结束后执行 post 任务；断点/执行行、调用栈、作用域/变量、Watch、调试控制台 REPL、继续/暂停/单步、反向 `runInTerminal`、调试控制台面板与浮动工具条；真实 `debugpy` 断点→变量→Watch→REPL→单步→退出冒烟通过；条件/命中次数/日志断点编辑与重启已实现；适配器声明的异常断点过滤器进入侧栏“异常断点”区并实时发送 `setExceptionBreakpoints`，重启保留选择；支持 `supportsCondition` 的过滤器显示条件摘要与编辑图标，按适配器 `supportsExceptionFilterOptions` 使用 `filters: []` + `filterOptions[{filterId, condition?}]` 发送并重启保留，能力缺失时保存条件并明确提示当前会话不会发送；`stopped(reason=exception)` 请求 `exceptionInfo`，侧栏显示异常类型/消息横幅，状态栏切换“异常暂停”；真实 debugpy 验证 `uncaught` 过滤器、`ZeroDivisionError` 停驻、继续与退出；声明 `supportsInlineValues`，选中栈帧时请求 `inlineValues`，在对应编辑器行以徽标显示 `variableName/expression = value` 并带类型/表达式 tooltip，运行/切换帧时清理或重取（fake adapter 覆盖，真实适配器待验证）。compound/多目标、真实适配器过滤条件与内联值、LLDB/GDB/CodeLLDB 真实验收待补 |
| 扩展 | WASM 沙箱、贡献点、API | 🟡 | `package.json` 子集（`displayName`、`activationEvents`、带 `title`/`category` 的 `commands`、`engines.rustcode`、`permissions`）；扫描工作区 `.rustcode/extensions`、用户扩展目录与 `RUSTCODE_EXTENSIONS`；wasmi 沙箱首次执行惰性编译并缓存模块，每次调用独立 Store/实例；20M 指令燃料、16 MiB 内存、4 MiB 模块、4,096 次主机调用与 4 MiB 读取预算；`rustcode.log` 日志捕获并在 Output 面板显示结果/错误；`fs.read` 权限校验、工作区规范化根目录、拒绝绝对路径/`..`/符号链接逃逸、单文件 1 MiB 上限；命令面板按标题/分类搜索执行，状态栏反馈；真实 `.wasm`/WAT、越界/非法响应、无限循环、权限与路径穿越测试通过；独立扩展宿主进程、持久状态、激活门控、`fs.write`/`process.spawn`/`net` 导入、Rust SDK 与 VSCode API 子集待补 |
| 工作区 | 多根、最近工作区、缓存 | ⬜ | 阶段 D |
| 远程开发 | SSH / WSL / Container | ⬜ | 阶段 D |
| 发布 | 安装包、自动更新、跨平台打包 | ⬜ | 阶段 E |

## 已完成的真实验证

- `cargo test --workspace --features rc-syntax/tree-sitter,rc-ui-egui/gui` 全部通过。
- `rc-syntax` 默认含 12 项测试、启用 `tree-sitter` 后 19 项，覆盖 UTF-8 字节列/多行 `SourceEdit`、单编辑增量重解析与撤销、多步插入/删除/替换/中文与结构编辑后的增量结果与全新解析完全一致、非法编辑回退，以及 `.py/.pyi`、`.js/.mjs/.cjs/.jsx`、`.ts/.mts/.cts/.tsx` 的 languageId 映射；`rc-ui` 的 16 项单元与 7 项主题集成测试覆盖行索引单行/跨行高亮切片与文档替换重建。
- `rc-terminal` 真实 ConPTY/portable-pty 会话输出测试通过。
- `rc-tasks` 真实进程 stdout/stderr、退出码、shell 任务、进程树终止、并行/串行依赖计划、循环/缺失检测及真实输出 `problemMatcher` 诊断测试通过。
- `rc-lsp` 内存双工测试覆盖并发乱序响应、`$/cancelRequest` 与取消后的陈旧响应丢弃。
- `rust_analyzer_smoke`：真实 rust-analyzer 初始化与 hover 通过。
- `advanced_lsp_smoke`：真实 rust-analyzer 返回引用、跨文件重命名编辑、格式化编辑、参数提示（含触发字符与 `triggerKind=3`/`isRetrigger=true` 内容变更重触发）、`semanticTokens/full` 在 `didOpen`/`didChange` 后自动刷新、真实 `InsertReplaceEdit` 范围解析、经惰性 `completionItem/resolve` 返回文档的补全项与 `Instant` 自动导入附加编辑。
- `configured_lsp_smoke`：在临时工作区启用用户级信任开关并写入 `lsp.json`，以外部 stdio 进程完成 `initialize`、文档打开和 `publishDiagnostics` 往返。
- `lsp_latency_bench`：release 构建对真实 rust-analyzer 执行 3 轮 × 每操作 5 预热 + 30 样本的 UI 侧往返统计；原始 JSON 与口径边界见 `docs/基准报告.md`。
- `lsp_restart_smoke`：强制终止真实 rust-analyzer 进程后，服务按退避策略重启、重新同步文档并恢复 hover。
- `rc-dap` 内存双工测试覆盖 DAP 分帧、Unicode、后台多路复用、超时、反向请求、异常过滤器/`filterOptions[].condition` 条件发送与清除/`exceptionInfo`、`inlineValues` 和完整调试会话状态机；`debugpy_smoke`、`debugpy_workbench_smoke` 与 `debugpy_exception_smoke` 使用真实 `debugpy` 验证条件断点、变量、Watch、REPL、单步、重启后再次命中断点、`uncaught` 异常停驻与退出。
- `rc-git` 含 16 项测试（新增真实仓库逐块 stage/reverse、索引与工作区分别验证及陈旧 hunk 拒绝），覆盖真实 `git blame --porcelain`、`show_commit` 的真实仓库元数据/父提交/正文/统计与 patch、安全 revision 校验、超大 Unicode 补丁的有界流式截断、`quick diff`/单文件 `diff_path` 以及非 Git 仓库跳过后台探测。
- `rc-terminal` 含 15 项测试，覆盖 OSC 8 BEL/ST、`id`/URI 复用、宽字符、滚动缓冲、超长序列保护以及软换行标记随滚动/备用屏/擦除/显式换行维护。
- `rc-core` 含 46 项测试，其中冲突模块覆盖两路/diff3、CRLF、Unicode、嵌套/未闭合标记恢复与批量单事务撤销。
- `rc-workspace` 含 41 项测试（新增 LSP `lsp.json` 分层/JSONC、schema/重复 languageId 校验、缺失文件/错误路径与用户级工作区信任门控，以及 `base` problemMatcher 解析/覆盖/未知 base 拒绝）、`rc-tasks` 含 16 项测试（新增继承 `$gcc` 正则并覆盖 owner/source/severity/pattern 的真实进程诊断），覆盖用户/工作区任务与 inputs 分层覆盖、windows/linux/osx 当前平台覆盖、`promptOnClose` 默认/显式值、平台专属 command/dependsOn、非法覆盖校验，以及 promptString/pickString/command 输入解析与参数校验、`${input:ID}`、复合任务、`isBackground`/`isWatching` 与 `background`/`watching` 就绪匹配、watching pattern `{regexp, file}` 对象与旧 `watchedTask*RegExp` 映射，以及自定义多 pattern 解析、非末项 loop 清理、跨行状态合并/失配恢复、末 pattern loop 保留基础捕获连续产出多条诊断、真实进程多行 loop 诊断输出，以及后台 begin `file` 清理事件先于新诊断、仅清理同 owner/路径旧问题。
- `rc-ext` 启用 `wasm` feature 后含 17 项测试，覆盖 camelCase 清单字段、扩展目录扫描与坏清单隔离、真实示例与临时 `.wasm` 加载、惰性编译缓存、参数/返回值 JSON、`rustcode.log`、`fs.read` 权限/路径穿越/缓冲区/大小限制、无限循环燃料终止、内存上限与非法响应；`rc-ui-egui` 无窗口测试验证扩展命令进入命令面板并在执行后写入 Output。
- `rc-ui-egui` 含 124 项单元/无窗口渲染测试，覆盖持久 Rust 语法会话单编辑增量重解析/撤销/多光标回退、交互性能基准的键入/滚轮样本、Outline 去抖/后台 generation 丢弃陈旧结果/强制刷新与偏移校验、预览标签替换/编辑固定、拖拽重排与活动页保持、斜体与拖拽状态无窗口渲染、command 任务输入自动解析/与 promptString 交错/真实进程输出/取消/非法返回值/未知命令、LSP 语义 token legend/relative 解码与行缓存/UTF-16 与 emoji 列转换/语法片段切分及语义色渲染、LSP 签名帮助解析/offset 与文档/活动参数收敛/服务器 trigger 与 retrigger 字符能力/`triggerKind` 1/2/3 与 `isRetrigger` 上下文 JSON/Up-Down 重载切换不移动光标/无窗口参数提示渲染/Esc 关闭、LSP 配置选择（配置优先/内置 Rust 回退）/跨语言标签切换复用每服务器管理器/非活动诊断集合聚合/多管理器 Problems 合并、LSP 补全 `commitCharacters` 接受并继续输入/服务端 `textEdit.range` 与 InsertReplace 范围选择/补全弹窗输入事件、LSP 补全项 string/MarkupContent 文档解析/原始 `data` 保留/能力协商/惰性 `completionItem/resolve` 合并文档与 detail/过期代际与标签不匹配拒绝/取消后可重试/直接与 resolve `additionalTextEdits` 与 `command` 解析/主补全与附加编辑 UTF-16 原子事务/重叠拒绝/单次撤销/无窗口文档侧栏渲染/空帧保持弹窗、异常断点条件编辑器存储/清除与无窗口弹窗/适配器提示，以及运行与调试侧栏、断点边栏、条件/日志断点编辑弹窗、重启、浮动工具条、调试控制台、真实 Git 合并冲突导航/接受/撤销/解决/双父提交、`preLaunchTask` 先完成后启动调试/失败阻止调试/`postDebugTask` 在适配器退出后运行、冲突条与并排比较窗口无窗口渲染、Git Blame 模板与真实仓库状态栏/编辑器装饰/切换/保存刷新/点击提交后台加载/元数据与 patch 校验/无窗口提交弹窗渲染/关闭与未提交拒绝、Git Quick Diff 真实仓库 gutter 形状/刷新/暂存/锚定行内 hunk 预览与逐块操作按钮渲染/下一与上一 hunk 预览循环/跳转命令环绕与光标定位、OSC 8 显式链接元数据优先/文件 URI/不支持协议过滤/`mailto:` 校验、软换行 OSC 8/URL/文件链接跨行合并与显式换行隔离、终端跨行/Unicode 选区复制、滚动缓冲搜索、任务依赖计划/problemMatcher 诊断汇入 Problems/后台 begin 标记按 owner 与路径清理旧诊断、`promptOnClose` 确认弹窗无窗口渲染/取消保持任务/确认终止并退出、未要求确认的后台任务静默终止与晚到 Exited 事件不丢失、任务 inputs 真实进程/无窗口提示/取消/密码脱敏、复合/后台任务真实进程编排、不阻塞行为与 begins/ends 就绪门控、终端 URL/文件链接打开、快捷键与真实 PTY 测试。

## 性能原则与证据状态

1. 无 Electron/Chromium/Node；Rust 原生 + egui/eframe + glow OpenGL 渲染（关闭默认 wgpu/accesskit 特性）。
2. 搜索、Git、LSP、任务、工作区符号索引与 PTY 读取在后台线程/进程完成。
3. Rope 不可变快照 + 虚拟化行渲染。
4. **已完成**固定版本的 Windows 同机启动/5 秒空闲进程树内存对比：RustCode 75.93 MB Working Set（RSCode 311.98 MB、VS Code 1737.62 MB），首窗口 362.57 ms（RSCode 330.68 ms、VS Code 296.37 ms）。历史采样内存明显占优，但启动尚未领先（该轮为较早纯文本构建，当前 GUI 已启用 tree-sitter，仍需重测）；当前 release 同二进制无窗口 CPU 侧 A/B（3 轮 × 120 样本）中，2k 行纯文本键入到整帧 P50/P99 1.948/2.233 ms，10k 行滚轮滚动帧 0.305/0.381 ms；2k 函数 Rust 单编辑增量 + 行索引为均值/P50/P99 4.814/4.734/5.639 ms，对比每键全量重解析 26.322/24.297/44.039 ms（P50 -80.5%、P99 -87.2%、吞吐 5.47 倍），不含 OS 唤醒/GPU 呈现。真实桌面输入到呈现、GPU 滚动、当前版本冷启动/就绪、LSP/Git 与长会话内存未完成，仍不能宣称“全面性能远超”。详见 [基准报告](./基准报告.md)。

## 持续推进顺序

1. 调试高级能力（compound、多会话、更多真实适配器 inlineValues/异常过滤条件）与 LLDB/GDB/CodeLLDB 真实验收。
2. 真实桌面输入到呈现 P99/GPU 滚动帧与跨编辑器对照、大文件与视口高亮查询、AccessKit 无障碍与长会话 RSS 基准。
3. 扩展宿主进阶（独立进程、激活事件、持久状态、`fs.write`/`process.spawn`/`net` 与 VSCode API 子集）、Git 并排三方合并编辑器。
4. 分屏编辑器/工作区多根、Remote 开发、安装包与自动更新。
