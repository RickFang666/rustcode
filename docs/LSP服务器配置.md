# LSP 服务器配置（stdio）

**简体中文** | [English](./en/language-servers.md)


RustCode 使用标准 LSP JSON-RPC（stdio）连接独立语言服务器。默认只为 `Cargo.toml` 工作区的 Rust 文档按需启动内置 `rust-analyzer`；其它语言通过用户级和可选的受信任工作区 `lsp.json` 显式配置，不会从网络自动下载或安装服务器。

## 配置文件与分层

- 用户级：Windows 为 `%APPDATA%\rustcode\lsp.json`；Linux/macOS 为 `~/.config/rustcode/lsp.json`。可用环境变量 `RUSTCODE_CONFIG_DIR` 覆盖用户配置目录。
- 工作区级：`<workspace>/.rustcode/lsp.json`。
- 两个文件都使用 JSONC（允许注释和尾随逗号）。同名服务器键后层整体替换前层定义。
- 不同服务器键不能声明同一个 `languageIds`（比较时不区分大小写），否则配置报错，避免路由歧义。

### 工作区配置的信任开关

只有**用户级** `lsp.json` 中的 `"allowWorkspaceServers": true` 才会启用工作区 `.rustcode/lsp.json`；默认 `false`。工作区文件本身写这个字段无效，恶意仓库不能通过提交配置自行启动命令。启用示例：

```jsonc
// 用户级 lsp.json
{
  "allowWorkspaceServers": true,
  "servers": {}
}
```

只在你信任的机器上打开此开关，并审查工作区中的 `command`/`args`。

## 配置结构

```jsonc
{
  "servers": {
    // 服务器键：用于分层覆盖，必须是唯一名称
    "pyright": {
      "command": "pyright-langserver",       // 必填：PATH 中的命令或绝对路径
      "args": ["--stdio"],                    // 可选：字符串数组
      "languageIds": ["python"],              // 必填：一个或多个 LSP languageId
      "env": { "PYRIGHT_LOG_LEVEL": "debug" },// 可选：字符串环境变量叠加
      "rootMarkers": ["pyproject.toml"],       // 可选：从文档向上查找项目根
      "initializationOptions": {              // 可选：任意 JSON，传给 initialize
        "python": { "analysis": { "typeCheckingMode": "strict" } }
      }
      // 也可用 "languageId": "python" 表示单个 ID
    },
    "vtsls": {
      "command": "vtsls",
      "args": ["--stdio"],
      "languageIds": ["javascript", "javascriptreact", "typescript", "typescriptreact"]
    },
    "clangd": {
      "command": "clangd",
      "args": ["--stdio"],
      "languageIds": ["c", "cpp"]
    }
  }
}
```

- `command` 必须是非空字符串；Windows 路径含空格时直接写完整路径，不要在同一字符串里混入参数。
- `args` 省略时为空数组；出现时只能包含字符串。
- `env` 可选，必须是字符串键值对象并叠加到继承环境；空键或非字符串值会被拒绝。
- `rootMarkers` 可选且必须是非空字符串数组；从当前文档目录向工作区根逐层查找最近的存在标记，找不到时回退工作区根。嵌套根会获得独立的管理器池键。
- `initializationOptions` 可选，可为任意非 null JSON 值，原样放入 LSP `initialize` 请求；崩溃重启继续使用同一配置。
- `languageIds` 或 `languageId` 必填且不能为空；同一服务器内重复的语言 ID 会被拒绝。
- 每个语言 ID 只能归属于一个服务器键。若要覆盖已有语言映射，请使用相同服务器键分层覆盖，而不是新增不同键。
- 当前支持的语言 ID 来自 `rc_syntax::language_for_path`：`rust`、`markdown`、`json`、`toml`、`python`、`javascript`、`javascriptreact`、`typescript`、`typescriptreact`、`c`、`cpp`、`go`、`java`、`css`、`html`、`yaml`、`shell`。常见扩展名 `.py`/`.pyi`、`.js`/`.mjs`/`.cjs`、`.jsx`、`.ts`/`.mts`/`.cts`、`.tsx` 会映射到对应 language ID。

## 运行行为

- 只有当前活动文档匹配到服务器键时才按需启动对应进程；工作目录/`rootUri` 为按 `rootMarkers` 选出的最近项目根，缺省为工作区根目录。
- 每个服务器键维护独立的 `LspManager`。在 Python、TypeScript 等标签间切换时，已初始化的服务器保留在池中；回到旧语言会复用原进程，而不是重启。
- 当前活动的服务器提供诊断、hover、补全（含惰性 `completionItem/resolve`、`additionalTextEdits` 与 `command`）、定义、引用、文档符号出现高亮（`textDocument/documentHighlight` 的 Text/Read/Write）、文档链接（`textDocument/documentLink` 自动拉取与 `documentLink/resolve` 惰性解析）、调用层次结构（`callHierarchyProvider`，`textDocument/prepareCallHierarchy` 与 `callHierarchy/incomingCalls`/`outgoingCalls`）、智能展开/缩小选择（`textDocument/selectionRange`，支持多位置嵌套链与本地回退）、格式化、重命名、代码动作和签名帮助。
- 非活动服务器仍会以约 500 ms 的低频轮询收取后台索引与诊断，避免空闲时持续 25 Hz 唤醒；Problems 面板和状态栏会聚合所有服务器及任务的诊断。
- 后台文件监视自动监听用户级与工作区级 `lsp.json`（新建、修改、删除均会触发，约 400 ms 轮询修改时间与字节长度并唤醒界面）：重读后仅在有效注册表变化时清理旧池、热替换并启动新选择；仅改空白/注释等无效变更不会重启服务器；写入非法 JSON 时保留正在运行的旧服务器并在状态栏提示，修复文件后的下一次保存会自动恢复；撤销 `allowWorkspaceServers` 后工作区服务器会立即被移除。仍可随时执行 `rustcode.reloadConfig` 手动重载完整设置。
- 沿用非阻塞多路复用、请求超时、`$/cancelRequest`、过期版本丢弃与指数退避重启。服务器能力来自 `initialize` 返回的 `capabilities`；环境变量覆盖与 `initializationOptions` 在重试/重启时保持不变。

## 当前边界

- 暂不支持 TCP/socket 传输或自动安装；`lsp.json` 变化由后台文件监视自动热重载，也可执行 `rustcode.reloadConfig` 手动触发。
- 后台自动监听覆盖 `lsp.json`、`settings.json` 与 `keybindings.json` 的用户/工作区各层配置；扩展贡献与任务仍通过 `rustcode.reloadConfig` 重新加载。文件监视基于约 400 ms 的修改时间+字节长度轮询，不是操作系统事件通知。
- 非 Rust 语言的语法高亮仍主要是轻量高亮，丰富的 Tree-sitter 语法覆盖仍在推进；LSP 语义能力不依赖该高亮。
- 这不是 VS Code 扩展/扩展市场自动发现；目前是 RustCode 原生的显式 stdio 配置层。

## 冒烟验证

```powershell
cargo run -p rc-ui-egui --features gui --offline --example configured_lsp_smoke
```

该示例在临时目录中启用用户级信任开关、写入工作区 `lsp.json`，启动外部 stdio 进程（同一示例可执行文件以 `--fake-lsp` 充当最小语言服务器），并验证 `rootMarkers` 嵌套项目根、子进程环境变量、嵌套 `initializationOptions`、`initialize`、文档打开和 `publishDiagnostics` 完整往返；同时有单元测试验证工作区配置在未获用户级信任时被忽略；冒烟还验证 `documentHighlightProvider` 能力协商及 Read/Write/Text 三类 `textDocument/documentHighlight` 范围往返（`DocumentHighlightKind` 为强制断言）；还验证两个位置的 `textDocument/selectionRange` 嵌套 parent 链、版本号和响应顺序；文档链接部分验证自动 `textDocument/documentLink` 响应、原始 `data` 透传和 `documentLink/resolve` 目标/tooltip 回填；调用层次结构部分验证准备根项及传入/传出调用往返。
