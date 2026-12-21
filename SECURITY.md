# 安全策略 / Security Policy

## Supported versions / 支持版本

RustCode 目前处于早期开发阶段，仅 `main` 分支的最新提交接收安全修复。
RustCode is in early development; only the latest commit on `main` receives security fixes.

## Reporting a vulnerability / 报告漏洞

请不要在公开 Issue 中披露可利用细节或用户数据。使用 GitHub 仓库的 **Security → Report a vulnerability** 私密通道，说明：

- 受影响版本/提交与操作系统
- 复现步骤与最小示例
- 影响范围（任意代码执行、路径穿越、文件覆盖、命令注入、权限绕过等）
- 建议修复方向（如已知）

Please use GitHub's private **Security → Report a vulnerability** channel. Do not post exploit details publicly. Include affected revision/OS, reproduction steps, impact and suggested mitigation if known.

## Security model / 安全模型（当前）

- `rc-ext` 在 wasmi 中执行原生 WASM 扩展命令；当前没有 WASI 导入，仅暴露 `rustcode.log` 与受 `fs.read` 权限约束的 `rustcode.fs_read`。`fs.read` 仅允许工作区内相对路径，经根目录与目标规范化后校验前缀，并限制模块、内存、燃料、主机调用、日志和文件读取预算。
- 扩展命令目前仍在编辑器进程内同步分派并受资源上限约束，不属于独立进程级隔离，也未经过第三方安全审计；在独立 worker/宿主进程落地前，只应打开可信工作区并运行可信扩展。
- 任务执行和 Git 操作会启动本机进程，参数来自工作区配置；只打开可信仓库。
- LSP、任务、Git 与终端应在后台线程/进程中运行，避免阻塞 UI。
- `.tmTheme`、`tasks.json`、settings 和 LSP 响应均视为不可信输入；解析失败不得导致任意文件覆盖或越权执行。
- 当前尚未进行第三方安全审计。
  No third-party security audit has been completed yet.
