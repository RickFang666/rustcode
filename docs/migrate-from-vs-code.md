# Import from VS Code

**English** | [简体中文](zh-CN/migrate-from-vs-code.md)

`rustcode import-vscode` copies a VS Code-style User profile into RustCode's user configuration directory. It is intended to reduce migration friction while the dedicated settings UI is still evolving.

## What is imported

- `settings.json`
- `keybindings.json`
- `User/snippets/**/*.json`
- `User/snippets/**/*.code-snippets`

Files are copied byte-for-byte. RustCode continues to ignore setting keys it does not implement; unsupported keys are not removed from the imported file.

## Quick start

Run the release binary from `target/release/rustcode.exe` or add it to `PATH` first.

```powershell
# Preview what would happen
.\target\release\rustcode.exe import-vscode --dry-run

# Import from the first detected VS Code, VS Code Insiders or VSCodium profile
.\target\release\rustcode.exe import-vscode

# Import from a specific profile root
.\target\release\rustcode.exe import-vscode --from "$env:APPDATA\Code"

# Import from a User directory directly
.\target\release\rustcode.exe import-vscode --from "$env:APPDATA\Code\User" --force
```

On Linux and macOS, use the equivalent path, for example `~/.config/Code/User`.

## Options

| Option | Behaviour |
|---|---|
| `[source]` or `--from <dir>` | Select a User directory, or a parent directory containing `User/` |
| `--dry-run` | Validate and print the plan without creating destination files |
| `--force` | Back up and replace files that already exist in the destination |
| `--no-snippets` | Skip the `snippets` directory |

Without `--force`, existing destination files are skipped and reported. With `--force`, each replaced file is renamed to `<file>.rustcode-backup`; further replacements use `.rustcode-backup.1`, `.rustcode-backup.2`, and so on.

## Destination and overrides

The destination is RustCode's user configuration directory:

- Windows: `%APPDATA%\rustcode`
- XDG platforms: `$XDG_CONFIG_HOME/rustcode` or `~/.config/rustcode`
- Override: set `RUSTCODE_CONFIG_DIR` to an isolated directory

Run `rustcode info` to inspect supported defaults. Restart RustCode after an import so settings and keybindings are loaded from the new files.

## Safety and limits

- Symbolic links in the snippets tree are ignored.
- Only `.json` and `.code-snippets` files are imported from `snippets`.
- Each file is limited to 2 MiB, the snippets tree to 256 files, and the entire profile to 32 MiB.
- Importing from the same directory as the destination is rejected.
- The command does not install extensions, language servers or executables referenced by tasks.

## Current limitations

The importer copies data; it does not translate every VS Code-only setting yet. Review `docs/en/feature-matrix.md` for supported configuration. Workflow-specific files such as `tasks.json` and `launch.json` remain workspace-local and are not copied into the user profile.
