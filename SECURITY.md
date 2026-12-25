# Security Policy

**English** | [简体中文](SECURITY.zh-CN.md)

## Supported versions

RustCode is in early development. Only the latest commit on `main` receives security fixes.

## Reporting a vulnerability

Please use GitHub's private **Security → Report a vulnerability** channel. Do not publish exploit details or user data in a public issue. Include:

- affected revision and operating system
- reproduction steps and a minimal example
- impact, such as arbitrary code execution, path traversal, file overwrite, command injection or permission bypass
- a suggested mitigation if known

## Current security model

- The desktop release launches WASM extension commands in a separate `rustcode extension-host` child process by default, with bounded framing, wall-clock timeout, cancellation and restart. `RUSTCODE_DISABLE_EXTENSION_HOST_PROCESS=1` selects the documented in-process fallback for development and tests; do not use that fallback with untrusted extensions.
- Extension execution uses the wasmi sandbox with bounded fuel, memory, host calls and file I/O. File permissions are checked against the canonical workspace root, and traversal or symlink escapes are rejected.
- Tasks, Git operations and debug adapters start local processes from workspace configuration. Open only trusted repositories and review `.vscode`/`.rustcode` configuration before running tasks or debug sessions.
- Settings, `tasks.json`, `launch.json`, `.tmTheme`, `lsp.json`, snippets and language-server responses are treated as untrusted input and parsed with bounded or validated readers.
- LSP servers, tasks, Git operations and terminal sessions run outside the UI rendering path where supported, so malformed external output should not block the workbench.
- No third-party security audit has been completed. Do not use RustCode as a sandbox for hostile code or untrusted workspaces yet.
