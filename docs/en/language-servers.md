# Language server configuration (stdio)

**English** | [简体中文](../LSP服务器配置.md)

RustCode connects to independent language servers over standard LSP JSON-RPC (stdio). The built-in route lazily starts `rust-analyzer` for Rust documents in a `Cargo.toml` workspace. Other languages are configured explicitly through a user-level and optional trusted workspace `lsp.json`; RustCode does not download or install servers automatically.

## Files and layering

- User: `%APPDATA%\rustcode\lsp.json` on Windows, or `~/.config/rustcode/lsp.json` on Linux/macOS. Set `RUSTCODE_CONFIG_DIR` to override the user config directory.
- Workspace: `<workspace>/.rustcode/lsp.json`.
- Both files accept JSONC (comments and trailing commas). A later definition with the same server key replaces the earlier definition as a whole.
- Two different server keys cannot own the same `languageIds` value (case-insensitive), preventing ambiguous routing.

### Workspace-config trust gate

Only `"allowWorkspaceServers": true` in the **user-level** `lsp.json` enables the workspace `.rustcode/lsp.json`; it defaults to `false`. Setting the flag inside the workspace file has no effect, so a repository cannot opt itself into launching commands. To opt in:

```jsonc
// user-level lsp.json
{
  "allowWorkspaceServers": true,
  "servers": {}
}
```

Enable this only on machines/workspaces you trust, and review the workspace `command` and `args`.

## Schema

```jsonc
{
  "servers": {
    // Stable server key used for layered replacement
    "pyright": {
      "command": "pyright-langserver",       // required: PATH executable or absolute path
      "args": ["--stdio"],                    // optional string array
      "languageIds": ["python"],              // required: one or more LSP languageIds
      "env": { "PYRIGHT_LOG_LEVEL": "debug" },// optional child env overlay
      "rootMarkers": ["pyproject.toml"],       // optional nearest-root markers
      "initializationOptions": {              // optional JSON sent to initialize
        "python": { "analysis": { "typeCheckingMode": "strict" } }
      }
      // "languageId": "python" is accepted for a single ID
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

- `command` must be a non-empty string. For a Windows path with spaces, provide the complete path without mixing arguments into the string.
- `args` defaults to an empty array and may contain only strings.
- `env` is optional and must be an object of string values overlaid on the inherited process environment; empty keys and non-string values are rejected.
- `rootMarkers` is optional and must be an array of non-empty strings; the nearest ancestor containing any marker wins, falling back to the workspace root. Nested roots receive independent manager-pool keys.
- `initializationOptions` is optional and may be any non-null JSON value, forwarded verbatim in `initialize` and retained across crash restarts.
- `languageIds` or `languageId` is required and must be non-empty; duplicate IDs within one server are rejected.
- Each language ID belongs to at most one server key. To override an existing mapping, layer the same server key rather than defining a second key for that language.
- Current IDs come from `rc_syntax::language_for_path`: `rust`, `markdown`, `json`, `toml`, `python`, `javascript`, `javascriptreact`, `typescript`, `typescriptreact`, `c`, `cpp`, `go`, `java`, `css`, `html`, `yaml`, `shell`. Common extensions `.py`/`.pyi`, `.js`/`.mjs`/`.cjs`, `.jsx`, `.ts`/`.mts`/`.cts`, `.tsx` map to the matching ID.

## Runtime behavior

- A matching server starts lazily only when its document becomes active; its working directory/`rootUri` is the nearest project root chosen by `rootMarkers`, or the workspace root when none matches.
- Each server key owns an independent `LspManager`. Switching among Python, TypeScript and other tabs keeps initialized servers in a pool; returning to a previous language reuses its process instead of restarting it.
- The active server powers diagnostics, hover, completion (including lazy `completionItem/resolve`, `additionalTextEdits` and `command`), definition, references, document highlights (`textDocument/documentHighlight` Text/Read/Write), document links (`textDocument/documentLink` automatic fetch and lazy `documentLink/resolve`), call hierarchy (`callHierarchyProvider` with `textDocument/prepareCallHierarchy` and `callHierarchy/incomingCalls`/`outgoingCalls`), smart expand/shrink selection (`textDocument/selectionRange` with multi-position nested chains and local fallback), formatting, rename, code actions and signature help.
- Inactive servers are polled at roughly 500 ms to collect background indexing/diagnostics without a permanent 25 Hz wakeup. Problems and status-bar counts aggregate diagnostics from all server managers plus tasks.
- A background file monitor watches both the user-level and workspace-level `lsp.json` (create, modify and delete; ~400 ms polling of mtime + byte length that wakes the UI). After re-reading, only a changed effective registry clears stale pools, hot-swaps and starts the new selection; whitespace/comment-only saves leave running servers untouched; invalid JSON keeps existing servers alive with a status-bar warning and recovers automatically on the next successful save; revoking `allowWorkspaceServers` drops workspace servers immediately. `rustcode.reloadConfig` remains available as a manual full reload.
- Non-blocking request multiplexing, timeouts, `$/cancelRequest`, stale-version dropping and exponential backoff restart apply to configured servers. Provider capabilities come from the `initialize` response, and env/initializationOptions remain in effect across retries and restarts.

## Current limits

- TCP/socket transports and auto-install are not implemented yet; `lsp.json` changes hot-reload automatically through the background file monitor, and `rustcode.reloadConfig` remains available for a manual full reload.
- Background watching covers the user/workspace layers of `lsp.json`, `settings.json` and `keybindings.json`; extension contributions and tasks still reload through `rustcode.reloadConfig`. The monitor polls mtime + byte length roughly every 400 ms rather than subscribing to OS file events.
- Rich Tree-sitter syntax coverage for non-Rust languages is still in progress; LSP semantic features do not depend on it.
- This is not VS Code extension/marketplace discovery; it is RustCode's explicit native stdio configuration layer.

## Smoke verification

```powershell
cargo run -p rc-ui-egui --features gui --offline --example configured_lsp_smoke
```

The example enables the user-level trust flag in a temporary directory, writes a workspace `lsp.json`, launches an external stdio process (the same example executable acts as a minimal server under `--fake-lsp`), and validates nested `rootMarkers` project root selection, child environment variables, nested `initializationOptions`, `initialize`, document open and `publishDiagnostics` round-trips. A unit test also verifies that workspace config is ignored without user-level opt-in; the smoke also checks `documentHighlightProvider` negotiation and the Read/Write/Text `textDocument/documentHighlight` round-trip with strict `DocumentHighlightKind` assertions; it also validates a two-position `textDocument/selectionRange` nested-parent chain, response version and position ordering; its document-link round-trip checks automatic `textDocument/documentLink`, raw `data` preservation and `documentLink/resolve` target/tooltip filling; the call-hierarchy round-trip checks prepared roots plus incoming and outgoing calls.
