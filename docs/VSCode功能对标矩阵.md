# VSCode 功能对标矩阵

> 目标是行为与交互对标开源 VSCode，而不是仅模仿外观。
> 状态：✅ 已实现并测试；🟡 首版/部分；⬜ 未实现。

## 已采用的开源资产

- **Codicons**：VSCode 官方图标字体 @vscode/codicons 0.0.46-24，内嵌 TTF + 746 项 glyph 映射，见 vendor/codicons 与 THIRD_PARTY_NOTICES.md。
- **Dark Modern 配色**：编辑器背景 #1f1f1f、侧栏/标题 #181818、边框 #2b2b2b、选中 #264f78、强调 #0078d4 等。
- **协议与配置格式**：LSP、DAP（规划）、JSONC settings、VSCode keybindings 结构、package.json 清单子集。

## 功能矩阵

| 领域 | VSCode 能力 | 状态 | RustCode 实现/差距 |
|---|---|---|---|
| 窗口 | 自定义标题栏、菜单、窗口按钮、拖拽 | ✅ | 无边框 egui 顶栏 + Codicons 控制按钮 |
| 布局 | 活动栏、主侧边栏、编辑器区、状态栏、面板 | 🟡 | 活动栏/侧边栏/标签/面包屑/状态栏完成；底部面板尚未独立 |
| 图标 | Codicons | ✅ | 官方字体与 746 映射 |
| 主题 | Dark Modern 默认色 | 🟡 | 内置配色已对齐；TextMate .tmTheme 已支持拖入导入，完整主题市场/自动补全配色待补 |
| 资源管理器 | 文件树、展开、忽略规则、刷新 | 🟡 | 新建文件/文件夹、重命名、安全删除已补；拖拽移动、多选、reveal 待补 |
| 标签页 | 打开、切换、关闭、脏标记 | ✅ 首版 | 分屏、拖动排序、预览标签待补 |
| Quick Open | Ctrl+P 子序列搜索 | ✅ 首版 | 文件 Quick Open 与 Ctrl+Shift+O 文件符号搜索完成；最近打开排序、:行跳转、工作区符号待补 |
| 命令面板 | Ctrl+Shift+P，过滤与执行 | ✅ 首版 | 键位提示、最近使用、类别分组、扩展命令待补 |
| 编辑 | 选区、多光标、撤销、剪贴板、IME | 🟡 | 核心与 Ctrl+D 完成；列选择、词级删除、剪贴板历史、代码折叠待补 |
| 查找/替换 | 当前文件、工作区、选项 | ✅ 首版 | 正则 UI、保留大小写、选区查找、搜索包含/排除待补 |
| 设置 | JSONC、层级覆盖、Schema | 🟡 | 用户/.vscode/.rustcode 层级与热重载完成；设置 UI 待补 |
| 快捷键 | keybindings.json + when | 🟡 | 覆盖与常用 when 完成；多段 chord、完整 when 语法待补 |
| LSP | 诊断/hover/补全/定义 | 🟡 | 真实 rust-analyzer 冒烟通过；格式化、rename、code action、引用、符号、防抖/取消/重启待补 |
| Git | 状态、diff、暂存、提交、分支 | 🟡 | 状态/分组、统一 diff 查看器、暂存/取消暂存、提交完成；分支切换 UI、行内 diff、冲突三方待补 |
| 终端 | ConPTY、VT、多实例 | 🟡 | ConPTY 后端、真实 shell 输出、基础终端面板与输入完成；完整 VT 仿真、多终端实例、链接/选区待补 |
| 任务/输出 | tasks.json、问题/输出面板 | ⬜ | 阶段 C |
| 调试 | DAP、断点、变量、调用栈 | ⬜ | 阶段 C |
| 扩展 | WASM 沙箱、贡献点、API | 🟡 | 清单/权限/命令注册表骨架；wasmtime 宿主阶段 C |
| Git 生态 | blame、行内 diff、冲突三方 | ⬜ | 阶段 C |
| 工作区 | 多根、搜索范围、最近工作区 | ⬜ | 阶段 D |
| 远程开发 | SSH/WSL/容器 | ⬜ | 阶段 D |

## 性能原则（RustCode 对比 VSCode）

1. 无 Electron/Node/Chromium；原生 Rust + GPU 渲染，发布体积与空闲内存以数量级更低为目标。
2. 所有搜索、Git、LSP、语法解析在后台线程/进程，UI 线程不做同步 IO。
3. Rope 不可变快照 + 增量布局；只渲染可见行。
4. 基准门禁：启动、输入延迟 P99、帧时间、打开大文件、搜索吞吐、空闲 RSS；任何回归 >10% 阻止合并。

## 持续推进顺序

1. LSP：补全过滤/Markdown hover、didChange 去抖、取消和陈旧响应丢弃、格式化/rename/references/code action。
2. Git：diff 视图、stage/unstage、commit、分支切换。
3. 终端 + 问题/输出面板 + 任务系统。
4. 资源管理器文件操作与标签交互（新建/重命名/删除、分屏、拖拽）。
5. 调试 DAP、符号索引、WASM 扩展、TextMate 主题/语法导入。
