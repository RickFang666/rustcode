# RustCode

> 用 Rust 从零构建的开源代码编辑器。目标：在界面与工作流上持续对标最新开源 VSCode，同时以可复现基准验证性能和资源占用优势。

[![CI](https://github.com/RickFang666/rustcode/actions/workflows/ci.yml/badge.svg)](https://github.com/RickFang666/rustcode/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#许可证)
[![Rust](https://img.shields.io/badge/rust-stable-orange.svg)](rust-toolchain.toml)

**简体中文** | [English](./README.en.md)

> **真实状态：早期开发版。** RustCode 已具备可日常试用的核心工作流，但还不是完整 VSCode 替代品。功能完成度见 [VSCode 功能对标矩阵](./docs/VSCode功能对标矩阵.md)；已完成最近一次完整基准的 GUI + tree-sitter 构建 `b02d4e0`（含跨行/按语法 token 清洗的缩进、`indentNextLine` 开符号自动配对与自配对括号支持，系统 CJK 字体回退）的 Windows 同机启动/空闲进程树内存对比（RSCode 1.151.0.5、VS Code 1.151.1）：RustCode 5 秒进程树 Working Set 中位数 103.19 MB，约为 RSCode 318.00 MB 的 32.5%、VS Code 1758.59 MB 的 5.9%（低 67.6% / 94.1%）；Private Bytes 186.39 MB，低于 RSCode 457.54 MB（-59.3%）与 VS Code 1464.62 MB（-87.3%）；首窗口 341.49 ms，比 RSCode 343.67 ms 快 0.6%、比 VS Code 297.03 ms 慢 15.0%，P95 407.79 ms 分别慢 12.2% / 23.9%。上一轮 `2888978` 为 373.97 ms / 103.07 MB，`337aa9e` 为 344.66 ms / 103.11 MB，说明首窗口存在时段波动而内存稳定在 103 MB 左右；历史 `ac868b7`、`071e50c` 与纯文本 glow `8000cc1` 保留于报告。较早 `ac868b7` 构建完成 3 轮真实 `rust-analyzer` UI 侧往返延迟基准（每操作 90 个正式样本）：悬停 P50/P99 15.55/16.40 ms、补全 15.14/18.09 ms、定义 15.69/16.51 ms、引用 15.54/16.54 ms、签名帮助 15.58/16.73 ms、格式化 47.59/64.78 ms；含 IPC/响应解析，不含 OS 输入或 GPU 呈现。当前 `b02d4e0` 同机无窗口 CPU 侧交互基准（3 轮 × 120 样本）测得 2,000 行 `.txt` 键入到整帧 P50/P99 2.899/4.352 ms、10k 行滚轮 0.378/0.514 ms；2,000 函数 Rust 增量解析为均值/P50/P99 9.092/9.053/10.104 ms，对比同一二进制每键全量重解析 34.638/28.399/57.720 ms（P50 -68.1%、P99 -82.5%，P50 为 3.14 倍、均值吞吐 3.81 倍）。上一轮 `2888978` 的 P50 2.926/8.862/0.377 ms 与历史同时间窗口 `ac868b7` 对照继续保留；跨时段小幅变化（如 Rust P50 +2.2%）在缺少同时间对照时不能归因于代码。以上不含 OS 唤醒与 GPU 呈现。内存明显占优，本轮首窗口中位数与 RSCode 持平但仍慢于 VS Code，不能宣称全面“性能远超”；真实桌面输入到呈现、GPU 滚动、LSP/Git 与长会话内存仍未完成。详见 [基准报告](./docs/基准报告.md)。

## 目前能做什么

| 领域 | 已落地能力 |
|---|---|
| 编辑器核心 | Rope 文本缓冲、每文档持久语法引擎与单编辑 tree-sitter 增量重解析（GUI 内置 Rust、JavaScript/JSX、TypeScript/TSX 专用语法；UTF-8 字节坐标、输入镜像增量更新、多编辑安全回退）、事务撤销/重做、多光标 `Ctrl+D`、Unicode 查找/替换（正则模式与 `$1`/`${name}` 捕获替换、无效正则提示、保留大写/首字母大写/小写匹配风格、仅当前选区查找、跳过无效匹配的原子全部替换）、UTF-8 BOM 与 UTF-16 LE/BE 编码保留、原子保存、`editor.formatOnSave`（由 `documentFormattingProvider` 门控，写入前单事务格式化；无变化/失败/服务重启则直接保存原文并提示，编辑或切页会取消等待）；`editor.action.formatSelection` 格式化选区或当前行，`editor.action.format` 在有选区且服务器支持范围格式化时优先选区、否则整文档，范围请求按 `documentRangeFormattingProvider` 门控；VS Code 风格缩略图默认开启，读取 `editor.minimap.enabled`/`renderCharacters`/`maxColumn`/`size`/`showSlider`/`scale`，以语法着色采样缓存和视口滑块支持单击/拖动导航，`editor.action.toggleMinimap` 可即时切换；缩进：多行选区或整行选区按 Tab 增加行缩进（`editor.action.indentLines`）、Shift+Tab 减少行缩进（`editor.action.outdentLines`），折叠光标 Shift+Tab 减少当前行缩进；按 `editor.tabSize`/`editor.insertSpaces` 插入空格或制表符，退格最多移除一个制表符或 tabSize 个前导空格，多编辑单事务提交并同步调整选区列，部分单行选区 Tab 保持替换为缩进，snippet 会话中 Tab/Shift+Tab 仍仅切换占位符，多光标整行缩进按同行去重并同步移动全部光标与选区；词级编辑：`Ctrl+Left`/`Ctrl+Right` 与 `Ctrl+Shift+Left`/`Ctrl+Shift+Right` 对主光标和全部额外光标执行 `cursorWordLeft`/`cursorWordRight` 及对应选择扩展（保留主选区锚点、方向和反向活动端语义），`Ctrl+Backspace`/`Ctrl+Delete` 执行 `deleteWordLeft`/`deleteWordRight`，在非空选区时删除整段选区，折叠光标时按 `rc-core::motion` 的行感知规则删除词/标点/空白、行首 CRLF 或下一行缩进，多个光标合并重叠删除区间并以单个可撤销事务提交；这些多光标编辑以及括号移除/行操作会在 `rc-core::History` 条目中保存轻量 `SelectionState{primary,extras}` 前后快照，`Ctrl+Z`/`Ctrl+Y` 撤销或重做时同时恢复全部光标、额外选区和主选区方向；多光标增补：`editor.action.insertCursorAbove`/`insertCursorBelow`（`Ctrl+Alt+Up`/`Ctrl+Alt+Down`）按 VS Code 语义为每个现有光标/选区生成相邻行的平移副本（列按目标行长度收敛），`Alt+Click` 可在任意位置追加光标而不扰动主选区，`Esc` 优先退出 snippet 会话、否则收起全部额外光标；方向键、`Home`/`End`、`PageUp`/`PageDown` 在存在额外选区时同步移动全部光标，Shift 扩展时以规范化起点为锚点并保留反向方向；列/框选：以 `ColumnSelectionBand` 按 VS Code `CursorColumns` 规则维护可见列（Tab 按 `editor.tabSize` 停靠，CJK/emoji 按宽字符占 2 列近似），`Ctrl+Shift+Alt+Up`/`Down`/`Left`/`Right`/`PageUp`/`PageDown` 与文本区 `Alt`/`Shift+Alt` 拖拽生成跨行矩形多选区，固定原始锚点并只移动活动端；短行与跨度无交集时跳过，全部无交集时回退为各行行尾光标，0 宽列选区逐行绘制独立光标，输入/退格/删除以单事务提交并可一步撤销，`Esc` 与普通导航清理列模式；拖拽通过 `FoldDisplayLayout`/`InlineDiffLayout` 的显示行映射处理折叠、Quick Diff 虚拟删除行与滚动偏移；原生编辑器剪贴板：处理 egui `Copy`/`Cut`/`Paste` 事件（`Ctrl+C`/`Ctrl+X`/`Ctrl+V`），支持主/额外选区与 0 宽列选区复制剪切、空选区按整行复制/剪切、文档换行归一化与单事务撤销；内存元数据记录 `is_block` 和逐光标文本，列块粘贴按可见列跨行替换或补空格并可在文件末尾续写，多光标在粘贴行数与光标数相同时逐光标分发；普通鼠标拖动/Shift+Click 文本选择（正文改为非交互绘制，避免标签抢占行命中；编辑器行距严格等于 `lineHeight`）、拖入上下 24px 边缘带时逐帧自动滚动并继续扩展选区；`editor.columnSelection` 设置默认 false，开启后普通拖动、Shift+Click 与 Shift+方向键/翻页执行列选择，状态栏显示可点击的“列选择模式”，命令 `editor.action.toggleColumnSelection` 将开关写回用户 `settings.json`；多提供器代码折叠：`rc-ui-egui::folding` 合并 Rust/JS/TS/JSX/TSX tree-sitter 结构区间（函数、结构体、枚举、impl/trait/mod、匹配/闭包、代码块/数组/参数列表、宏 token tree、注释块与连续行注释，并随持久 `SyntaxSession` 增量语法树更新）、嵌套 `#region`/`#endregion` 注释标记、缩进回退和 LSP `textDocument/foldingRange`（`foldingRangeProvider` 能力门控，解析并保留 kind/collapsedText，丢弃版本过期响应，编辑时取消旧请求并清除缓存，响应到达后按 generation 重建，同起点取最宽区间并限制 5000 个区域）；每个文档保存独立 `FoldingState` 和折叠起始行，编辑后 200ms 去抖重算并保留已折叠状态；`Ctrl+Shift+[`/`]` 折叠/展开、`Ctrl+K Ctrl+L` 切换、`Ctrl+K Ctrl+[`/`]` 递归折叠/展开、`Ctrl+K Ctrl+0`/`J` 全部折叠/展开，支持多光标、`editor.folding=false`、行首 Codicons 折叠槽与 `...` 占位符；`FoldDisplayLayout` 以 O(log n) 映射显示行到 Quick Diff 虚拟行布局并隐藏折叠区内的缓冲行和虚拟删除行，移动到隐藏行自动展开，MiniMap/光标可见性与选区映射同步；设置窗口新增“代码折叠”“列选择模式”“自动在资源管理器中显示”等布尔项（共 14 项）；行操作：`Alt+Up`/`Alt+Down` 移动当前行或选中行块、`Shift+Alt+Up`/`Shift+Alt+Down` 向上/向下复制行（命令面板对应 `editor.action.moveLinesUpAction` / `moveLinesDownAction` / `copyLinesUpAction` / `copyLinesDownAction`），由纯函数规划器 `rc-ui-egui::line_ops` 合并互不重叠的多光标行块为单个可撤销事务，保留 CRLF 与文件末尾是否有换行的风格，完整行选区（结束列 0 排除下一行）会跟随移动/复制后的块，首/末行越界为安全无操作；冲突时主选区优先并整体丢弃冲突的次级操作，复制向下时选区跟随完整块高的下份副本，向上时留在上份，两个相同空行互换只移动光标且不写脏/不压空撤销项；括号匹配：语法感知扫描 `()[]{}`（跳过字符串/注释高亮、200,000 字符有界搜索），光标触碰或位于括号内时以 VS Code 默认 `#0064001a` 背景与 `#888` 边框高亮最近一对，支持 `editor.matchBrackets` 的 `always`/`near`/`never`；`editor.action.jumpToBracket`（`Ctrl+Shift+\`）、`editor.action.selectToBracket`、`editor.action.removeBrackets`（`Ctrl+Alt+Backspace`）支持多光标、闭合括号反向选择、嵌套包围回退及单事务移除/撤销，匹配缓存按光标/选区/设置复用并在编辑后失效；右侧概览标尺汇入 Quick Diff 与 LSP 诊断严重度标记 |
| 多文档与导航 | 多标签状态保留、预览标签（单击/Quick Open 预览、斜体提示、替换干净预览、编辑或双击固定）、标签拖拽重排、未保存标签关闭确认（保存/不保存/取消）、外部修改自动重载/覆盖/保留提示与只读并排差异比较（左为未保存编辑缓冲、右为最新磁盘内容，逐行对齐高亮并在窗口内直接重载/覆盖/保留，关闭后恢复原决策框）、Quick Open `Ctrl+P`、命令面板 `Ctrl+Shift+P`、Go to Line `Ctrl+G`、文件符号 `Ctrl+Shift+O`、工作区符号 `Ctrl+T`（本地 Rust 后台索引与 LSP `workspace/symbol` 查询合并去重；服务端声明 `workspaceSymbolProvider.resolveProvider` 时保留仅含 URI 的候选并标注“待解析”，选中后惰性请求 `workspaceSymbol/resolve`，回填 UTF-16 位置并自动跳转，查询变化/取消会丢弃旧响应）、Outline；并排双编辑器组：`Ctrl+\` 拆分、`Ctrl+1`/`Ctrl+2` 或点击标签/编辑区切换焦点、可拖动比例分隔条，两组各自保留标签/光标/选区/滚动与撤销历史，同路径副本实时同步编辑、撤销/重做与保存状态，合并组时去重并保留未保存文档；标签可直接拖到另一编辑器组的插入位置并显示指示线，移动保留文档状态，目标组已打开同路径时复用并去重，源组移动最后一个标签后自动收起空组，关闭分屏中某组最后一个标签（脏标签走保存/不保存/取消确认）同样收起该编辑器组并把焦点切回另一组；命令面板提供 `workbench.action.moveEditorToNextGroup`；会话布局持久化：用户配置目录 `workspace-state.json` 按规范化工作区路径（多根 `.code-workspace` 以清单文件路径为键）记录左右两组标签、各自活动标签、分屏开关、分隔比例与焦点侧，启动时恢复已有标签（缺失文件跳过，当前打开的新文件追加并聚焦，次组为空自动折叠为单组），标签/分屏/焦点/比例变化后 400ms 防抖写入，关闭窗口时立即落盘 |
| 工作区 | 兼容 VS Code `.code-workspace`（JSONC）的多根工作区首版（相对/绝对 folders、可选 name、去重、缺失目录告警、Explorer 多根标题/独立懒加载树、跨全部根 Quick Open 与全局搜索（含正则开关、包含/排除 glob 过滤）、活动文档按所属根选择 LSP；新建/重命名/删除/移动/复制/粘贴/拖放均支持跨根（目标冲突、重复目标、符号链接源与嵌套根复制进自身后代整批预检并回滚；工作区根目录受保护），活动文件夹上下文已接入：切换到其它根的文件时，按该根重载设置（用户层 + 该根 `.vscode/.rustcode/settings.json` 并重建监视）、任务（该根 `.vscode/.rustcode/tasks.json`）与调试启动配置（该根 `launch.json`，仅无活动调试会话时重绑）；LSP 缓存键包含解析后的服务器根，避免多根复用错误根的 rust-analyzer；Git（SCM 状态、提交/分支/远端/Stash 等操作、Blame 与 Quick Diff）默认随活动文档所属根切换，并支持工作区文件夹位于更大仓库子目录时向上发现仓库；`GitWorkspaceState` 在后台并行发现、去重并汇总全部工作区仓库的分支/变更数，多根 SCM 面板提供显式仓库选择器，选择后 Diff/暂存/提交/分支/远端/Stash 均作用于该仓库，切到另一活动文件夹后恢复自动跟随；布局持久化已按 `.code-workspace` 键控；工作区 Rust 符号索引按文件 `(size, mtime)` 缓存并持久化到用户配置目录 `workspace-symbol-cache/<hash>.json`（按 `.code-workspace` 或单根工作区键控）：未修改文件跨多次 `Ctrl+T` 与跨重启复用，修改/删除/超大/不可读文件自动失效淘汰，缓存原子写入、损坏自愈、16 MiB/100,000 符号上限并拒绝 mtime 不可靠文件命中，状态栏显示缓存命中数；按根持久化搜索索引仍待补；可通过“文件”菜单、命令面板或 Explorer 根标题右键菜单添加/移除文件夹并写回 `.code-workspace`，移除主根时把仍按主根运行的服务重绑定到新首根；打开过的 `.code-workspace` 记入用户级最近工作区（最多 10 条），“文件: 打开最近的工作区…”面板可搜索并同窗口切换，未保存缓冲区会阻止切换且保留会话布局持久化）、惰性文件树、嵌套 `.gitignore`、新建/重命名/安全删除、资源管理器多选与键盘导航（`Ctrl/Cmd+Click` 切换单项、`Shift+Click` 按当前可见行选取区间、`Ctrl+A` 全选、`↑`/`↓`/`Home`/`End` 移动焦点并自动滚动、`F2` 重命名单项、`Delete` 安全批量删除，Explorer 逻辑焦点不截断全局快捷键；支持把所选文件/文件夹拖到目录节点或工作区根进行批量移动，拖动时显示浮动计数和目标高亮，预检目标冲突/重复目标/目录移入自身并拒绝覆盖，成功后同步打开标签与文档路径、文件监视和 LSP URI 并保留未保存内容与撤销历史；`Shift+Alt+R` 或命令 `workbench.files.action.showActiveFileInExplorer` 会展开活动文件全部祖先目录、选中并滚动定位到 Explorer，忽略/工作区外文件给出明确状态提示；资源管理器右键菜单提供新建文件/文件夹、在资源管理器中显示活动文件、复制路径/相对路径/工作区路径、重命名单选与删除所选；`explorer.autoReveal` 默认 true，支持扁平或嵌套配置关闭自动展开，且不影响手动 Reveal；资源管理器内部文件剪贴板支持 Ctrl+C/X/V 与右键复制/剪切/粘贴/复制一份，复制自动生成 `name copy` 避免覆盖（单批最多 10,000 项 / 256 MiB，拒绝符号链接源与复制到自身后代），Ctrl+拖拽改为复制，剪切复用安全移动并重写打开标签；Delete 经一次确认后递归删除非空目录且不跟随符号链接）、后台全局搜索（正则开关、包含/排除 glob 过滤、非法模式内联提示）与原子替换（正则捕获 `$0`/`$1`/`${name}` 展开、`AB` 保留大小写）、JSONC 设置与 `keybindings.json`（用户/`.vscode`/`.rustcode` 分层，支持 `ctrl+k ctrl+s` 多段 chord，`Ctrl+,` 打开可搜索的可视化设置窗口、`Ctrl+K Ctrl+S` 打开/创建键盘快捷键 JSON（设置 JSON 经“首选项: 打开用户设置 (JSON)”打开），兼容 VS Code 扁平点号键与嵌套对象，后台文件监视自动热重载，非法编辑保留最后有效配置） |
| 界面 | egui/eframe + glow OpenGL 工作台（关闭默认 wgpu/accesskit 堆栈）、VSCode Dark Modern 布局、无边框标题栏、活动栏/侧边栏/标签/面包屑/状态栏/底部面板、官方 Codicons 图标、系统 CJK 字体回退（不打包字体，`RUSTCODE_UI_FONT` 可覆盖；中文界面与源码不再显示方框） |
| 语言智能 | 后台 `rust-analyzer`、诊断、悬停、补全（选中项内联文档侧栏，解析直接返回或 `completionProvider.resolveProvider` 下按需 `completionItem/resolve` 的 string/MarkupContent `documentation` 与 `detail`，保留原始 `data`、取消后重选可重试、丢弃过期代际；接受补全时将同文档 `additionalTextEdits` 与主插入合并为单个可撤销事务，并在同步最新文档后派发可选的 `command`；支持 `commitCharacters` 提交字符与服务器 `textEdit.range` / `InsertReplaceEdit.insert`/`replace` 精确主替换范围；声明 `snippetSupport=true`，单遍解析 `insertTextFormat=2` 的 `$n`/`${n:default}`/`${n|a,b|}`、嵌套占位符与 TextMate 变量；变量支持 `${VAR/regex/format/options}` 转换（捕获组 `$1`/`${1}`、`g`/`i`/`m`/`s` 标志、upcase/downcase/capitalize/pascalcase/camelcase/kebabcase/snakecase、`${1:?if:else}`/`+if`/`-else` 分支，非法或无法编译的正则回退原始变量值），同名镜像 tabstop（如 `let ${1:x} = $1;`）随活动占位符的输入/删除/退格/替换同步更新，并折叠进同一事务以一次撤销/重做且保持增量语法树一致；按 Tab/Shift+Tab 前进/后退、Esc/方向键/点击退出，纯文本中的 `$0` 保持字面量；多行 snippet 按插入行前导空格/Tab 为后续非空行加前缀并重映射全部主范围与镜像）、LSP 文档/工作区符号（`textDocument/documentSymbol` 分层 `DocumentSymbol[]` 与扁平 `SymbolInformation[]` 解析，UTF-16 范围转当前缓冲字符偏移后优先驱动 Outline 与 `Ctrl+Shift+O`；`workspace/symbol` 按 150ms 查询去抖并取消旧请求，与本地 Rust 索引合并去重，结果 UTF-16 列在打开文件后转换并跳转；由 `documentSymbolProvider`/`workspaceSymbolProvider` 能力门控）、文档符号出现高亮（按 `documentHighlightProvider` 能力门控 `textDocument/documentHighlight`；光标稳定 90ms 后按当前同步版本请求并取消上一位置的在途请求，旧版本/旧位置响应丢弃；解析 Text/Read/Write 三类 UTF-16 范围并按当前行拆分为跨行背景叠加，保留语义 token 前景/斜体/下划线；空结果、编辑、切换文档和清空缓存即时移除旧高亮）、智能选择（VS Code 的 Expand/Shrink Selection：`Shift+Alt+Right`/`Shift+Alt+Left`，命令 `editor.action.smartSelect.expand`/`shrink` 及 `grow` 别名；服务器声明 `selectionRangeProvider` 时刷新同步后发送多位置 `textDocument/selectionRange`，校验响应数量与嵌套 parent 链，取消旧请求并核对路径/版本/选区快照，快速连按排队步进；与本地驼峰/蛇形子词、完整词、成对括号内外、空白行与全文链合并，无服务器时仍可回退，并同步处理多光标和主选区反向方向）、文档链接（声明 `documentLink.tooltipSupport`，按 `documentLinkProvider` 在打开/变更后自动请求 `textDocument/documentLink`，解析并排序最多 4096 条 UTF-16 范围，保留原始 data；支持 `documentLink/resolve` 惰性补全目标与 tooltip，编辑/关闭立即清缓存并取消旧请求；编辑器以 `#4daafc` 下划线与语义 token/出现高亮背景叠加，Ctrl/Cmd 悬停显示手型与提示，Ctrl/Cmd+单击打开带 `#L行,列` 的本地文件 URI/相对或绝对路径，或经协议策略打开外部 URL、健壮处理缺失目标/文件不存在/解析失败）、调用层次结构（在客户端声明 `callHierarchy: {}`，按 `callHierarchyProvider` 支持 `textDocument/prepareCallHierarchy` 与 `callHierarchy/incomingCalls`/`outgoingCalls`；多根项先选择、单根自动查询传出调用，`Shift+Alt+H`/左右键/按钮切换传入与传出方向，面板按名称/detail/路径过滤并用 Enter 跳到 `selectionRange`，取消旧请求并按文档版本丢弃过期响应）、定义、引用、格式化（`documentFormattingProvider`/`documentRangeFormattingProvider` 门控；`editor.formatOnSave` 走独立保存前请求，`textDocument/rangeFormatting` 按 UTF-16 选区/当前行范围请求）、重命名（按 `renameProvider.prepareProvider` 发送 `textDocument/prepareRename`，支持 `Range`、`{range, placeholder}`、`defaultBehavior: true` 与 null/错误拒绝；切页或目标已变时忽略，未声明 prepare 时回退本地词范围）、代码动作（声明 `codeActionLiteralSupport` 与 `isPreferredSupport`，过滤 `disabled` 动作，按 `isPreferred: true` 稳定优先排序并在选择面板标注“首选”）、签名/参数提示（读取 `signatureHelpProvider.triggerCharacters`/`retriggerCharacters`，输入后等待 120ms 文档同步再请求 `textDocument/signatureHelp`，发送 `triggerKind` 1/2/3、`triggerCharacter` 与 `isRetrigger`；支持多签名、参数 offset/字符串高亮、文档、活动参数，多签名时用 Up/Down、Alt+Up/Down 或弹窗箭头切换重载，Esc 关闭和 `Ctrl+Shift+Space` 手动触发）、120ms 同步防抖（协商 `textDocumentSync` 0/1/2：Incremental 发送基于前后文本最小公共前后缀的单个 UTF-16 范围 `contentChanges`，Full 回退全文，None 抑制通知，相同文本不重复发送并记录增量/全量计数）、请求取消、过期响应丢弃与崩溃退避重启；LSP 语义 token（协商 `semanticTokensProvider.full` 与 legend，客户端声明 relative/full、full.delta=true/range=true；首次 `didOpen` 请求 `textDocument/semanticTokens/full` 并保存 resultId，防抖 `didChange` 后立即隐藏旧叠加并请求 `full/delta`，按顺序应用 5 元组 edits、重建按行 BTreeMap 缓存并以 UTF-16 转字符列叠加到 tree-sitter 着色，失败/非法 delta 自动回退 full；达到 40 万字符的大文档跳过 full 全量，按最近可见行 ±100 行请求 `textDocument/semanticTokens/range`，替换对应行区间并合并/抑制重复覆盖请求，范围缓存最多保留 24 个区间/6000 采样行且连续窗口不超过 2000 行，优先淘汰距当前视口最远的区间并计数，语义类型映射 Dark+ 色板，版本变更丢弃旧响应）；配置驱动多语言 LSP：用户级 `lsp.json` + 经用户级开关启用的 `.rustcode/lsp.json`（JSONC、按服务器键覆盖、重复 languageId 拒绝），按 `languageIds` 惰性启动独立 stdio 服务器、按语言保存并复用管理器；每服务器支持 `rootMarkers` 就近根目录选择（嵌套项目独立池化）、`env` 子进程环境变量叠加与 `initializationOptions` 原样透传至 `initialize`（崩溃重启继续复用）；后台文件监视自动监听用户级与工作区级 `lsp.json`（新建/修改/删除，约 400ms 轮询），仅在有效注册表变化时清理旧池并热替换、重启对应服务器，空白/注释变更不重启，非法配置保留旧服务器并在下次成功保存后自动恢复，撤销 `allowWorkspaceServers` 立即移除工作区服务器；`rustcode.reloadConfig` 仍可手动重载；非活动服务器约 500ms 低频轮询且 Problems 聚合全部诊断；自动补全在直接键入标识符字符或服务器声明的 `triggerCharacters` 时以 180 ms 防抖发送 `textDocument/completion`（`triggerKind` 1/2 与 `triggerCharacter`），与 120 ms `didChange` 同步协同且不再清掉已打开的本地片段弹窗，响应继续按本地优先合并并保留本地选中项；手动 `Ctrl+Space` 立即触发并清除旧自动调度。尚未实现 `editor.quickSuggestions`/`suggestOnTriggerCharacters` 设置、注释/字符串上下文门控与多字符 trigger |
| 任务与面板 | 兼容 `tasks.json`、变量替换、`inputs`（`promptString`/`pickString`、`command` 扩展命令输入（可选 `args` 对象/数组/字符串，返回 string 或 null 取消）、密码遮蔽与回显脱敏、`${input:ID}`）、用户级配置目录 `tasks.json` → `.vscode/tasks.json` → `.rustcode/tasks.json` 分层（任务按 label 后层覆盖、inputs 按 id 后层覆盖）、Process/Shell 任务、`promptOnClose`（未设置时显式 `isBackground` 默认 `!isBackground`，否则默认 true；关闭窗口时 `CancelClose` 拦截并列出待确认任务，确认后终止所有运行任务并退出、取消则继续运行；未要求确认的任务静默终止）、当前平台 `windows`/`linux`/`osx` 顶层任务覆盖对象（对 command/args/type/group/options/dependsOn/isBackground 等逐项覆盖，允许仅在当前平台定义 command/dependsOn）、`dependsOn` 并行/串行计划与循环/缺失检测、复合任务（无 command 仅 dependsOn）与 `isBackground` 长驻任务（`problemMatcher.background` 的 `beginsPattern`/`endsPattern`/`activeOnStart` 就绪门控；无 matcher 时启动即放行；不阻塞新任务）、默认生成任务 `Ctrl+Shift+B`、终止进程树与任务链、`problemMatcher`（`$rustc`/`$gcc`/`$tsc`/`$msCompile`、自定义单行或有序多行 `pattern` 序列、`base` 继承内置 matcher 并可逐项覆盖 owner/source/severity/fileLocation/pattern/background，最后一项支持 `loop` 保留前置捕获并为每个匹配行产出诊断；扩展的 `contributes.problemPatterns`/`contributes.problemMatchers` 可贡献命名 pattern 与 matcher，任务以 `$name` 引用，支持多行命名 pattern、跨扩展 `base` 链展平、后加载同名覆盖以及缺失/环形引用隔离报错）汇入 Problems/状态栏；兼容旧 `isWatching`、`problemMatcher.watching`、`watchedTaskBeginsRegExp`/`watchedTaskEndsRegExp` 字段，`beginsPattern`/`endsPattern` 支持字符串或 `{regexp, file}` 对象（`beginsPattern.file` 命中时按 owner/路径先发出清理事件再收集新诊断，`endsPattern` 触发就绪）、输出通道 |
| 集成终端 | portable-pty/ConPTY、真实 shell 会话、VT 仿真的屏幕与回滚缓冲、SGR 16/256/TrueColor、光标/擦除/滚动/备用屏、宽字符与流式 UTF-8、多终端标签、新建/切换/关闭/退出状态、聚焦后直接键盘输入/粘贴/Ctrl+C、DECCKM 应用光标键（SS3 方向/Home/End）、bracketed paste（`CSI ? 2004`，以 `ESC[200~...ESC[201~` 包裹并中和内嵌终止符）、焦点上报（`CSI ? 1004`，获得/失去焦点发送 `ESC[I`/`ESC[O`）、Ctrl+V/Ctrl+Shift+V 终端粘贴、xterm 鼠标上报（9/1000/1002/1003 追踪与 SGR 1006 扩展坐标、滚轮/修饰键/拖动，Shift 绕过鼠标上报供本地选区复制）、拖动选区与 `Ctrl+Shift+C` 复制、`Ctrl+F`/`F3` 终端内查找、匹配高亮与定位、Ctrl+Click URL/文件链接（`:行:列` 跳转编辑器）、软换行逻辑行合并（OSC 8/URL/文件 token 跨行生成单链接及多段统一下划线，显式换行不误合并）、OSC 8 显式超链接（BEL/ST、`id`/URI 复用、宽字符/回滚保留）、通用安全 URI 识别（`http(s)://`、`mailto:`、`tel:`、`file://` 与任意 `scheme://`，普通文本同样支持自定义协议）；默认仅允许 `file/http/https/mailto`，`terminal.integrated.allowedLinkSchemes` 支持扁平/嵌套配置与热重载，点击未允许协议进入明确风险确认框，允许后写回用户设置；`javascript:`/`data:`/`vbscript:`/`blob:` 永久拒绝，`file://` 始终内部打开 |
| Git | 后台状态、变更分组、统一 diff、暂存/取消暂存、提交、本地分支选择与安全切换、状态栏分支/↑↓同步状态、后台 Fetch/Pull(--ff-only)/Push/Sync、Stash 储藏/应用/弹出/删除与管理面板、合并冲突分组与编辑器解决（两路/diff3、当前/传入/双方、采用光标所在侧、上一处/下一处、全部接受、官方 `merge-conflict.*` 命令（含并排 `merge-conflict.compare` 与 `merge-conflict.openMergeEditor`）、单事务撤销、自动跳转设置；三路合并编辑器以“当前 / 共同基线（diff3）/ 传入”三列只读上下文+可编辑合并结果呈现，逐冲突选择当前/传入/双方/基线即时重建结果，手动编辑后锁定快捷选择并可重置，拒绝残留冲突标记后把结果作为单个可撤销事务写回文档、未保存脏缓冲暂存保护、后台 Git Blame（当前行状态栏归属、可选编辑器装饰、模板/短哈希/忽略空白配置、`git.blame.toggle*` 命令、编辑中显示未提交、保存后刷新、点击状态栏 Blame 或执行 `git.viewCommit`/`git.openCommit` 在后台打开提交详情与受限补丁（作者/邮箱/日期、父提交、正文、统计与 patch，512 KiB 上限并在 UTF-8 边界截断，未提交行明确拒绝））、后台 Git Quick Diff（单文件 `--unified=0`、增/改/删行槽标记、`scm.diffDecorations*` 显示/宽度/hover/点击设置、保存/暂存/提交后刷新；点击 gutter 在行内锚定显示该 hunk 的红/绿旧新文本，提供“暂存此块”“还原此块”（基于原始零上下文 patch 的 `git apply --cached` / `--reverse`，带 hunk 变更校验）和打开完整差异入口；`Alt+F3`/`Shift+Alt+F3` 循环显示下一个/上一个更改预览，`Alt+F5`/`Shift+Alt+F5` 按 VS Code 规则以排除当前 hunk 的搜索跳转并环绕到文件首尾；完整差异窗口默认并排（`diffEditor.renderSideBySide`，可切换并排/统一），removed/added 块逐行对齐并保留 context 同步，左右显示独立行号、红绿 token 背景，修改行对由 `rc_git::inline_diff`（公共前后缀裁剪 + 有界字符 LCS、单字符相等段合并、超大输入整段回退）计算旧/新字符范围，并用 egui Galley 字符光标测量在并排与统一视图绘制字符级高亮，CJK/emoji 按字符索引）；当 `scm.diffDecorations="all"` 时编辑器在修改块前与纯删除锚点后插入红底虚拟删除行（保留旧行号、`-` 前缀与原文本，单击直接打开该 hunk 预览/暂存/还原），同一布局还为修改行按 `rc_git::inline_diff` 的工作区侧字符范围绘制半透明插入文本高亮、为整行新增绘制整行浅绿背景（`measure_text` 字符列测量、CJK 感知，越界行号忽略），行映射缓存只保存虚拟行索引与受影响的修改/新增行（未变更大文件保持 O(1) 内存），编辑后立即隐藏；`overview` 模式仅提供概览标尺与 hunk 数据 |
| 调试 | DAP 后台传输与请求多路复用、JSONC `launch.json`、适配器显式映射/自动发现、断点、调用栈、作用域/变量、Watch、条件/命中次数/日志断点编辑、适配器声明的异常断点过滤器与 `setExceptionBreakpoints`、按 `supportsExceptionFilterOptions` 发送的 `filterOptions[].condition` 异常过滤条件（侧栏条件摘要/编辑弹窗、重启保留、能力缺失提示）、异常停驻 `exceptionInfo` 横幅/状态栏、适配器 `inlineValues` 行内值徽标、`preLaunchTask` / `postDebugTask`（字符串或 `{label}` 对象、变量展开；预启动任务经完整任务计划/inputs/依赖/后台就绪门控后才创建调试会话，失败、取消或终止会取消待启动调试，调试结束后运行 post 任务）、调试控制台 REPL、继续/暂停/单步/重启、`runInTerminal`、调试工具条与断点边栏；VS Code `compounds` 复合启动（成员校验、`stopAll`、任务字段、并行会话与侧栏会话切换，断点/Watch/异常过滤器/终端请求同步全部会话，活动会话停止位置聚焦，全部会话结束后执行 `postDebugTask`）；真实 debugpy 普通/异常停驻与双进程 compound 冒烟通过 |
| 主题 | 内置 Dark Modern，拖入 `.tmTheme` 导入 TextMate 颜色主题 |
| 扩展宿主 | `package.json` 子集（`displayName`、`activationEvents`、带 `title`/`category` 的 `commands`、`engines.rustcode`、`permissions`）、工作区 `.rustcode/extensions` 与用户扩展目录、wasmi 沙箱命令执行、惰性编译与模块缓存、20M 燃料/16 MiB 内存/4 MiB 模块/调用与 I/O 预算、`rustcode.log` 日志、受 `fs.read` / `fs.write` 权限约束的工作区相对路径读取与原子写入（同目录临时文件 + 重命名替换、拒绝目录/符号链接目标与路径穿越、单文件 1 MiB、读写共享 4 MiB 预算）、VS Code 风格激活事件门控（`*`/`onStartupFinished`/`onCommand:<id>`/`onCommand:*`/`onLanguage:<id>`/`workspaceContains:<glob>`/`onView:<viewId>`/`onDebug`/`onDebug:<type>`/`onDebugResolve:<type>`；未激活扩展的未声明命令在分发前拒绝，空列表保留隐式命令激活）、持久键值状态（宿主 ABI `rustcode.state_get`/`state_set` 全局状态与 `workspace_state_get`/`workspace_state_set` 工作区状态；每扩展独立 key→value，全局存于用户级 `extension-state/extension-state.json`，工作区状态按根存于 `.rustcode/extension-state/extension-state.json`，跨命令与重启保留；key ≤256 B、value ≤64 KiB、≤1,024 条、总计 ≤512 KiB，原子写入）、命令面板搜索执行与 Output 日志/结果展示；每个扩展首次执行后复用已编译模块与 WASM 实例：成功命令及 `{"ok":false}` 业务错误保留 guest 内存/全局状态，每次调用重置燃料、主机调用、日志与 I/O 计数，trap/非法响应/panic 丢弃实例并在下条命令重建；支持 `contributes.keybindings` 默认快捷键（`key` 与 `win`/`mac`/`linux` 平台覆盖、`when`、`args`；扩展层位于内置默认与用户/工作区快捷键之间，用户可覆盖，键位参数传给扩展命令并随配置热重载）；支持 `contributes.menus`（`commandPalette` 用 `when` 控制内置/扩展命令显隐，`explorer/context` 向文件/目录右键菜单追加扩展命令并传递 `{scheme,path,fsPath,selectedPaths}` 资源参数，`editor/context` 向活动编辑器行右键菜单追加扩展命令并按选择/焦点等布尔 `when` 键过滤）；支持 `contributes.configuration`（boolean/integer/number/string/string enum 属性进入可搜索的“设置”窗口，合并扩展默认值与用户/工作区覆盖，编辑写入用户设置；guest 可通过只读导入 `rustcode.config_get` 按点号键/嵌套路径读取 JSON 值，配置热重载无需重建 WASM 实例）；支持 `contributes.languages`（语言 `id`、别名、`extensions`/`filenames`、`firstLine` 与 `configuration`；精确文件名优先，其次最长扩展名后缀（多段后缀如 `.tar.gz`），并列后加载覆盖；无路径关联时回退扩展 `firstLine`（隐式 `^`、剥 BOM、首行前 4,096 字符、编译缓存）与内置 shebang 检测，并在打开/重载时固定；`configuration` 先加载内置语言默认配置再按顶层字段叠加扩展（`comments` 整体替换，`brackets`/`autoClosingPairs`/`surroundingPairs`/`wordPattern`/`indentationRules`/`onEnterRules` 存在即替换、缺失则继承，显式空数组可清除）；内置 Rust、JS/TS（含 JSX/TSX）、JSON/JSONC、HTML、CSS、C/C++、Go、Java、Python、Shell、YAML、Markdown、TOML、XML 的注释、括号、自动/周围配对、词模式、缩进与回车规则，无需任何扩展即可生效，解析结果按语言缓存为共享 `Arc`；解析 `comments.lineComment`/`comments.blockComment`（≤16 字符、256 KiB、扩展目录内路径校验）与 `brackets` 对（单/多字符 token，每侧 ≤16 字符，允许多个开符号共享同一闭符号，如 `${`/`{` → `}`、`<!--` → `-->`，也允许 token 唯一的自配对 `open == close`），分别驱动行注释（`edit.toggleComment`，同样支持多光标/多选区原子切换、冲突计划优先保留主选区并通过撤销/重做恢复完整选区状态）、`editor.action.blockComment`（默认 `Shift+Alt+A`，支持多光标/多选区原子同时包裹或解包、冲突计划优先保留主选区并恢复选区状态）与整 token 括号高亮/匹配/跳转/选区/删除；自配对 token 在忽略 string/comment/regex 区间后按出现顺序两两配对（第 1–2 个、第 3–4 个…，支持单/多字符并在有界扫描窗口内计算），并同样驱动自动配对、闭合符越过与括号回车；并解析 `autoClosingPairs`（单/多字符开闭序列，每个 token 1–16 字符）与 `surroundingPairs`（单/多字符 token，最多 64 对、按完整 `open` 去重，允许 `["$", ""]` 这类空前缀-后缀对），驱动自动配对、闭合符越过与选区包裹；多字符开序列在键入末字符时要求每个光标/选区前已有该前缀才追加闭合符，选区包裹复用已输入前缀（如选区前已有 `$` 时键入 `{` 得到 `${选区}`）；多字符闭合 token 支持逐字符透明越过已有后缀（如 `*/`、`-->`），未提供 `autoClosingPairs` 字段时依次回退 `brackets` 与内置五对，显式空数组则保持关闭且不触发回退；未提供 `surroundingPairs` 时回退有效自动配对表，显式空数组则禁用包裹；JS/TS 模板字符串中的 `${...}` 插值由轻量高亮器分段保留为代码区域，以便 `${` 括号匹配正常生效；`autoClosingPairs.notIn` 按语法高亮上下文在 `string`/`comment`/`regex` 内禁用自动闭合（多光标要求全部光标允许；当前 JS/TS 轻量引擎会分类常见 `/pattern/flags` 正则字面量并用于该条件与括号忽略，其他语言/复杂上下文仍由专用语法引擎补齐）；`beforeText` 支持字符串或 `{pattern, flags}`（Rust regex、≤1,024 字符、`i`/`m`/`s`/`u`/`g`，按“行前缀 + 键入字符”匹配，非法或含不支持语法的条目跳过）；回车规划现解析并执行有序 `onEnterRules`（`beforeText`/`afterText`/`previousLineText`，动作 `none`/`indent`/`indentOutdent`/`outdent`、`appendText`/`removeText`，最多 64 条）与 `indentationRules`（`increaseIndentPattern`/`decreaseIndentPattern` 必填，`indentNextLinePattern`/`unIndentedLinePattern` 可选），按 `onEnterRules` → 默认/自定义 `brackets` 括号配对 → 缩进规则的顺序逐光标计算；缩进规则按 VS Code `getInheritIndentForLine`/`getIndentForEnter` 向上继承真实层级（跳过空行、纯空白行与 `unIndentedLinePattern` 行，折叠 `indentNextLinePattern` 临时缩进链，继承 `increaseIndentPattern` 行时升一级、匹配 `decreaseIndentPattern` 时保留实际缩进，换行后后缀匹配减缩进时再降一级），支持多光标与 CRLF 单事务撤销；键入新匹配 `decreaseIndentPattern` 的字符时，纯规划器按 `getIndentActionForType` 的 `honorIntentionalIndent=false` 继承缩进，支持任意行内光标位置并保留光标前内容与行尾后缀（多光标保持主光标、单事务撤销）；在 `indentNextLinePattern` 头行后的纯空白行键入可自动配对开符号且当前缩进等于继承缩进加一级时，按 `getIndentActionForType` 特例回到继承基准并与有效 `autoClosingPairs`/`brackets` 回退/默认配对合成单个撤销事务（若 `beforeText`/`notIn` 禁止闭合则仅调整缩进并输入字符；实际缩进不符时保留用户缩进）；`onEnterRules`、括号回车动作与 `indentationRules` 评估前通过 `EditorView::highlight_kinds_for_line` 获取逐字符语法类别，并从 string/comment/regex token 中移除语言 `brackets` 的单/多字符开闭 token（含共享闭符号、按最长优先）后再匹配；原始文本、缩进和光标坐标保持不变；`wordPattern` 解析为语言词正则（Rust regex、≤1,024 字符、同 `i/m/s/u/g` 标志），按光标所在行把匹配区间视为词，驱动 `Ctrl+D` 选词、局部重命名与编辑器双击选词；`editor.wordSeparators` 设置（默认采用 VS Code 字符集，可在设置窗口编辑并热重载）驱动 `Ctrl+Left/Right` 词导航与 Shift 扩展、`Ctrl+Backspace/Delete` 按词删除，以及文件内查找/替换与工作区全局搜索的全词匹配（采用 VS Code Searcher 边界语义，标点分隔符位于词字符之间时自身也可作为全词命中）；驱动 `onLanguage:<id>`、状态栏显示名与 `lsp.json` 路由；自定义 TextMate/tree-sitter 语法加载与更多语言专用引擎仍待补（内置 JS/TS/JSX/TSX 已使用 tree-sitter 语法、正则/模板插值/JSX 标签属性高亮、类型与结构折叠））；支持 `rustcode.status_bar_set` 发布会话级状态栏项（`id`/`text`/`tooltip`/`command`/`args`/`alignment`/`priority`，`$(icon)` 映射 Codicons，空 `text` 移除，点击状态栏项携带参数触发命令）；正式 `rustcode.exe` 将 WASM 扩展命令委托给首次执行时惰性启动的独立 `extension-host` 子进程：UI 进程保留清单/贡献元数据与激活门控，隐藏子命令通过 16 MiB 帧上限的换行 JSON 协议接收工作区/扩展目录/状态目录/配置，回传逐命令日志、状态栏快照、结果或错误；配置热更新以通知同步，默认 10s 墙钟超时（`RUSTCODE_EXTENSION_TIMEOUT_MS` 可调 1–300s），`workbench.action.cancelExtensionCommand` 会硬终止 worker 并在下条命令自动重启（磁盘持久状态保留，内存态按崩溃语义重建）；测试/示例/`rustcode-gui.exe` 可用 `RUSTCODE_DISABLE_EXTENSION_HOST_PROCESS=1` 回退进程内协作线程，或用 `RUSTCODE_EXTENSION_HOST_EXE` 指定支持 `extension-host` 的可执行文件；任务 `command` input 走同一同步等待路径；`process.spawn`/`net`、Rust SDK、完整 VSCode API 与 Marketplace 尚未实现；支持 `contributes.snippets`（固定语言或全局 `.code-snippets` scope 片段文件；懒加载解析与宿主缓存；每扩展 ≤64 文件、单文件 ≤1 MiB、正文 ≤65,536 字符、查询 ≤4,096 条；目录内路径校验；键入匹配前缀自动弹窗、`Ctrl+Space` 与 LSP 补全本地优先合并，接受后复用 tabstop/镜像/变量展开；工作台另加载工作区 `.vscode`/`.rustcode` 与用户 `snippets/` 目录的 `*.code-snippets`/`<languageId>.json`（每语言懒加载缓存、`rustcode.reloadConfig` 清缓存），通过 `editor.action.insertSnippet`/`editor.action.showSnippets` 提供可搜索“插入代码片段”选择器及 `{snippet}`/`{name, langId}` 参数插入；片段文件热监听、按扩展启用/禁用与 `isFileTemplate` 仍待补） |

## 还没有完成什么

- 完整 VSCode 扩展 API、扩展市场与 Rust WASM 扩展 SDK；当前仅有原生 WASM 命令 ABI 首版，不能运行现有 VSCode JavaScript 插件
- 调试高级能力：分阶段多目标/动态增删会话、更多真实适配器 inlineValues 与异常过滤条件验收；目前真实适配器冒烟覆盖 debugpy（含双会话 compound），LLDB/GDB/CodeLLDB 仍待真实环境验收
- 任务高级能力：扩展 TaskProvider/自定义执行、贡献动态热重载、命名 matcher 选择器与标签展示
- Git 差异缩略图样式细化（可编辑并排三路合并编辑器已完成）
- 完整多根工作区的按根调试/设置隔离与同时展开多仓库变更分组（Git 仓库聚合与显式选择已接入）、三组以上/正交分屏与其他可拖拽面板布局
- 更多终端 URI 协议与远程链接策略
- 非 Rust 语言的完整 Tree-sitter 语法覆盖；LSP 服务器自动安装与 TCP/socket 传输
- Remote SSH/WSL/Container、AccessKit 无障碍接入、自动更新与安装包
- 真实桌面输入到呈现、GPU 滚动帧、冷启动/就绪时间、LSP/Git 与长会话内存，以及交互指标跨编辑器对照

路线图见 [执行计划](./docs/执行计划.md)。

## 快速开始

需要 Rust stable。Windows GUI 使用 MSVC 工具链；`gui` 特性会启用 tree-sitter，因此还需要可用的 C 编译器（Windows 上由 MSVC Build Tools 的 `cl.exe` 提供）；纯 CLI 默认构建不要求 C 编译器。详细依赖、离线环境和目录约定见 [开发环境](./docs/开发环境.md)。

```bash
# 构建带 GUI 的发布版
cargo build --release -p rc-app --features gui

# 启动 GUI（可传入文件或目录）
cargo run --release -p rc-app --features gui -- gui crates/rc-ui-egui/src/app.rs

# 命令行能力
cargo run -p rc-app -- check crates/rc-core/src/lib.rs
cargo run -p rc-app -- search "TextBuffer" crates/rc-core
cargo run -p rc-app -- cat crates/rc-core/src/lib.rs
cargo run -p rc-app --release -- bench
```

Windows 上可把 Rust 工具链、Cargo 缓存和便携工具放到空间更大的盘，例如：

```powershell
$env:RUSTUP_HOME = 'D:\rust\rustup'
$env:CARGO_HOME  = 'D:\rust\cargo'
$env:PATH        = "D:\rust\cargo\bin;$env:PATH"
```

## 调试

`.vscode/launch.json` 与 `.rustcode/launch.json` 均可直接读取（支持 JSONC 注释与尾逗号），并提供 `${workspaceFolder}`、`${file}`、`${relativeFile}`、`${fileBasename}`、`${env:...}` 等常见变量。由于扩展宿主尚未完成，可在配置或顶层 `debugAdapters` 中显式映射 `type` 到适配器可执行文件；也会尝试发现已安装的 CodeLLDB / `lldb-dap`、C/C++ `OpenDebugAD7`、`gdb --interpreter=dap` 与 Python `debugpy.adapter`。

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
    "name": "调试当前 Python 文件",
    "type": "debugpy",
    "request": "launch",
    "program": "${file}",
    "cwd": "${workspaceFolder}",
    "console": "internalConsole"
  }]
}
```

启动后工作台提供 VSCode 风格的运行与调试侧栏、浮动调试工具条、行号区断点、当前执行行高亮、变量/监视/调用堆栈/断点视图和“调试控制台”底部面板。断点视图中点击铅笔可编辑条件表达式、命中次数与日志消息（Logpoint），工具栏或 `Ctrl+Shift+F5` 可重启调试。`runInTerminal` 请求会在真实集成终端中启动目标进程。`launch.json` 的 `compounds` 可同时启动多个调试配置：侧栏显示会话下拉框与复合配置名，断点、Watch、异常断点、`runInTerminal` 和停止位置在所有会话间同步，配置 `stopAll: true` 时任一成员结束或被停止会关闭全部同伴，`postDebugTask` 在全部会话结束后执行。设置环境变量 `RUSTCODE_DAP_TRACE=1` 可输出 DAP 收发诊断日志。

## 常用快捷键

| 快捷键 | 功能 |
|---|---|
| `Ctrl+P` / `Ctrl+Shift+P` | Quick Open / 命令面板 |
| `Ctrl+Shift+F` / `Ctrl+H` | 工作区搜索 / 当前文件替换 |
| `Ctrl+Shift+O` / `Ctrl+T` | 文件符号 / 工作区符号 |
| `Alt+Click` / `Alt+拖拽` / `Shift+Alt+拖拽` | 添加光标 / 列（框）选择 |
| `Ctrl+C` / `Ctrl+X` / `Ctrl+V` | 复制 / 剪切 / 粘贴（含多光标分发与列块粘贴） |
| `Ctrl+Shift+Alt+方向键` / `Ctrl+Shift+Alt+PageUp/PageDown` | 扩展列选区 / 翻页扩展列选区 |
| `Ctrl+G` | 跳转到行或 `行:列` |
| `F1` / `F12` / `Shift+F12` | 悬停 / 定义 / 引用 |
| `F2` | 重命名符号 |
| `Shift+Alt+H` | 查看/切换调用层次结构（传入/传出调用） |
| `Ctrl+.` | 快速修复 / 代码动作 |
| `Shift+Alt+F` | 格式化文档 |
| `Alt+F3` / `Shift+Alt+F3` | 循环显示下一个 / 上一个 Git Quick Diff 更改预览 |
| `Alt+F5` / `Shift+Alt+F5` | 跳到下一个 / 上一个 Git 更改 |
| `Ctrl+Shift+B` | 运行默认生成任务 |
| `Ctrl+Shift+M` / `Ctrl+Shift+U` / `Ctrl+\`` | 问题 / 输出 / 终端面板 |
| `Ctrl+\`` / `Ctrl+Shift+\`` | 切换终端 / 新建终端 |
| `F5` / `Shift+F5` / `Ctrl+Shift+F5` / `F6` | 启动或继续 / 停止 / 重启 / 暂停调试 |
| `F9` / `F10` / `F11` / `Shift+F11` | 切换断点 / 单步跳过 / 单步进入 / 单步跳出 |
| `Ctrl+Shift+D` / `Ctrl+Shift+Y` | 运行和调试视图 / 调试控制台 |
| 终端内 `Ctrl+V` / `Ctrl+Shift+V` / `Ctrl+F` / `F3` / `Ctrl+Shift+C` | 粘贴（遵循 bracketed paste）/ 查找终端输出 / 下一个或上一个匹配 / 复制选区 |

## 架构

```text
egui/eframe 工作台（无 Electron / Chromium / Node）
  ├─ rc-core        Rope、事务、撤销、多光标、编码
  ├─ rc-syntax      tree-sitter（GUI 启用）+ 增量高亮缓存/行索引 + 轻量回退 + Rust 符号
  ├─ rc-search      gitignore 感知并行搜索与原子替换
  ├─ rc-workspace   JSONC 设置、快捷键、文件操作、tasks.json
  ├─ rc-tasks       任务变量解析、后台进程与进程树终止
  ├─ rc-lsp         stdio/JSON-RPC、多路复用、取消与过期响应过滤
  ├─ rc-git         status/diff/stage/commit/branches/checkout/conflicts
  ├─ rc-terminal    portable-pty/ConPTY + 有状态 VT 仿真器
  ├─ rc-dap         DAP 分帧/请求多路复用、launch.json 与调试会话状态机
  ├─ rc-ui / rc-ui-egui  视图模型、主题、工作台和交互
  ├─ rc-ext         扩展清单、权限、wasmi 沙箱、受控文件读取与日志
  └─ rc-app / rc-bench   CLI 与微基准
```

设计文档：[中文技术方案](./docs/技术方案.md) · [English Architecture](./docs/en/architecture.md)

## 验证

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --features rc-syntax/tree-sitter,rc-app/gui,rc-ui-egui/gui -- -D warnings
cargo test --workspace --offline
cargo test --workspace --features rc-syntax/tree-sitter,rc-ui-egui/gui --offline
cargo test -p rc-ext --features wasm --offline
cargo run -p rc-ui-egui --features gui --example advanced_lsp_smoke --offline
cargo run -p rc-ui-egui --features gui --example configured_lsp_smoke --offline
cargo run --release -p rc-ui-egui --features gui --offline --example lsp_latency_bench -- benchmarks/results/rustcode-lsp-latency-20261222-r1.json
# 安装 debugpy 后（路径按本机调整）：
cargo run -p rc-dap --example debugpy_smoke --offline -- python <debugpy-site-packages>
cargo run -p rc-ui-egui --features gui --example debugpy_workbench_smoke --offline -- python <debugpy-site-packages>
```

`advanced_lsp_smoke` 会启动真实 `rust-analyzer`，验证引用、跨文件重命名、格式化、签名帮助（含 `triggerKind=3`/`isRetrigger=true` 内容变更重触发）、`semanticTokens/full` 自动请求与 `didChange` 后重建、服务器返回的 `InsertReplaceEdit` 精确范围，经惰性 `completionItem/resolve` 返回补全项文档，以及 `Instant` 自动导入 `additionalTextEdits` 的完整往返；`configured_lsp_smoke` 验证受信任 `lsp.json` 路由、外部 stdio 进程初始化、诊断发布与 `textDocument/rangeFormatting` 编辑返回；`lsp_latency_bench` 通过 release 构建对真实 `rust-analyzer` 执行 3 轮 × 每操作 5 次预热 + 30 个样本的 UI 侧往返延迟采样；`lsp_restart_smoke` 会强制终止服务并验证退避重启与 hover 恢复。`debugpy_smoke`、`debugpy_workbench_smoke` 与 `debugpy_exception_smoke` 使用真实 `debugpy` 适配器验证断点、局部变量、Watch、REPL、单步、异常过滤器/异常停驻与退出流程。基准口径和当前数字见 [基准报告](./docs/基准报告.md)。

## 开源资产与 VSCode 参考

- 图标使用官方开源 **Codicons**（`@vscode/codicons`，CC-BY-4.0 / MIT），见 [THIRD_PARTY_NOTICES.md](./THIRD_PARTY_NOTICES.md)。
- 交互、布局和命令命名参考官方 [`microsoft/vscode`](https://github.com/microsoft/vscode) 源码；参考仓库只作为本地只读对照，不把 VSCode 源码混入 RustCode 仓库。记录见 [VSCode 参考仓库](./docs/参考VSCode.md)。
- RustCode 不包含 Microsoft 商标、产品 Logo 或远程服务。

## 文档

- [文档导航（中/英）](./docs/README.md)
- [VSCode 功能对标矩阵](./docs/VSCode功能对标矩阵.md) / [Feature Matrix (EN)](./docs/en/feature-matrix.md)
- [执行计划](./docs/执行计划.md) / [Roadmap (EN)](./docs/en/roadmap.md)
- [技术方案](./docs/技术方案.md) / [Architecture (EN)](./docs/en/architecture.md)
- [LSP 服务器配置](./docs/LSP服务器配置.md) / [Language Server Configuration (EN)](./docs/en/language-servers.md)
- [WASM 扩展开发指南](./docs/扩展开发.md) / [WASM Extension Development Guide (EN)](./docs/en/extension-development.md)
- [基准报告](./docs/基准报告.md) / [Benchmark Report (EN)](./docs/en/benchmark-report.md)
- [审阅记录](./docs/审查报告.md)

## 参与贡献

提交前请阅读 [CONTRIBUTING.md](./CONTRIBUTING.md) 与 [SECURITY.md](./SECURITY.md)。每个可验证改动都应包含测试、文档更新和独立本地提交。

## 许可证

RustCode 以 **MIT OR Apache-2.0** 双许可发布，详见 [LICENSE-MIT](./LICENSE-MIT) 与 [LICENSE-APACHE](./LICENSE-APACHE)。
