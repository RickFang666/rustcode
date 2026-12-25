# 从 VS Code 迁移

[English](../migrate-from-vs-code.md) | **简体中文**

`rustcode import-vscode` 可以将 VS Code 风格的 User 配置复制到 RustCode 的用户配置目录，用于降低迁移成本。

## 会导入什么

- `settings.json`
- `keybindings.json`
- `User/snippets/**/*.json`
- `User/snippets/**/*.code-snippets`

文件会按字节原样复制。RustCode 会继续忽略尚未实现的设置项，但不会从导入文件中删除这些键。

## 快速开始

先运行 `target/release/rustcode.exe`，或者把该目录加入 `PATH`。

```powershell
# 只预览导入计划，不写入文件
.\target\release\rustcode.exe import-vscode --dry-run

# 自动发现 VS Code、VS Code Insiders 或 VSCodium 配置并导入
.\target\release\rustcode.exe import-vscode

# 指定配置根目录
.\target\release\rustcode.exe import-vscode --from "$env:APPDATA\Code"

# 直接指定 User 目录并覆盖现有文件
.\target\release\rustcode.exe import-vscode --from "$env:APPDATA\Code\User" --force
```

Linux 和 macOS 使用对应路径，例如 `~/.config/Code/User`。

## 参数

| 参数 | 行为 |
|---|---|
| `[source]` 或 `--from <dir>` | 指定 User 目录，或包含 `User/` 的父目录 |
| `--dry-run` | 校验并打印计划，不创建目标文件 |
| `--force` | 备份并替换目标中已有文件 |
| `--no-snippets` | 跳过 `snippets` 目录 |

未指定 `--force` 时，目标中已存在的文件会被跳过并显示在结果中。指定 `--force` 时，被替换的文件会重命名为 `<文件名>.rustcode-backup`；再次覆盖时依次使用 `.rustcode-backup.1`、`.rustcode-backup.2`。

## 目标目录与覆盖方式

默认目标为 RustCode 用户配置目录：

- Windows：`%APPDATA%\rustcode`
- XDG 平台：`$XDG_CONFIG_HOME/rustcode` 或 `~/.config/rustcode`
- 覆盖方式：设置 `RUSTCODE_CONFIG_DIR`

可运行 `rustcode info` 查看当前支持的默认项。导入后请重启 RustCode，使新配置和快捷键生效。

## 安全限制

- 忽略 snippets 目录中的符号链接。
- snippets 仅导入 `.json` 和 `.code-snippets` 文件。
- 单文件上限 2 MiB，snippets 最多 256 个文件，整个配置上限 32 MiB。
- 源目录与目标目录相同时会拒绝导入。
- 该命令不会安装扩展、语言服务器或任务中引用的可执行程序。

## 当前边界

导入工具只负责复制配置，尚未自动转换所有 VS Code 独有设置；支持范围见 [功能对标矩阵](../VSCode功能对标矩阵.md)。`tasks.json` 和 `launch.json` 等工作区文件仍保留在工作区中，不会复制到用户配置目录。
