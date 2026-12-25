# RustCode WASM Extension Development Guide

**English** | [简体中文](../扩展开发.md)

> Status: first release of the native v0.1 WASM extension ABI. The goal is to validate the full path from a constrained manifest to contributed commands, sandboxed execution and capability grants. **This is not a runtime for existing VS Code JavaScript extensions and cannot install VS Code Marketplace extensions directly.**

## 1. Quick start

The repository includes a minimal runnable sample: [`examples/extensions/hello-wasm`](../../examples/extensions/hello-wasm).

```powershell
# From the RustCode repository root
New-Item -ItemType Directory -Force .rustcode/extensions | Out-Null
Copy-Item -Recurse examples/extensions/hello-wasm .rustcode/extensions/hello-wasm
cargo run -p rc-app --features gui --offline -- gui README.md
```

Press `Ctrl+Shift+P`, search for `Hello WASM: Say Hello` and run it. Afterwards:

- the status bar reports success or failure;
- the bottom `Output` panel opens the `扩展: Hello WASM` channel;
- the channel shows extension logs and the JSON result.

The bundled sample uses `.wat` text input. Production extensions should ship a `.wasm` binary. `rc-ext` enables wasmi's `wat` parser, so both work during development.

## 2. Discovery and manifest

The host scans these extension roots in order; each child directory must contain `package.json`:

1. Workspace: `<workspace>/.rustcode/extensions/<extension>/`
2. User directory: `%APPDATA%\RustCode\extensions\<extension>\` on Windows or `$HOME/.rustcode/extensions/<extension>/` elsewhere
3. If `RUSTCODE_EXTENSIONS` is set, it replaces the default user directory

Directories starting with `.` are ignored. Later loaded extensions override command registrations with the same ID; built-in commands take precedence over extension commands in the command palette. Startup reads manifests and registers commands only. A WASM module is compiled and cached lazily on the first execution of an extension command.

### Supported `package.json` subset

```json
{
  "name": "hello-wasm",
  "displayName": "Hello WASM",
  "version": "0.1.0",
  "engines": { "rustcode": "^0.1" },
  "activationEvents": ["onCommand:hello-wasm.say"],
  "contributes": {
    "commands": [
      {
        "command": "hello-wasm.say",
        "title": "Say Hello",
        "category": "Hello WASM"
      }
    ]
  },
  "main": "./hello.wasm",
  "permissions": []
}
```

Parsed fields:

| Field | Behavior |
|---|---|
| `name` / `version` | Extension identity and version; required |
| `displayName` | Output channel label after execution; legacy alias `display_name` is also accepted |
| `activationEvents` | VS Code grammar: `*`, `onStartupFinished`, `onCommand:<id>` (including `onCommand:*`), `onLanguage:<id>`, `workspaceContains:<glob>`, `onView:<viewId>`, `onDebug`, `onDebug:<type>` and `onDebugResolve:<type>`. `onView` fires when the matching built-in sidebar/bottom-panel view becomes visible; `onDebug` fires before a debug configuration launches (before `preLaunchTask`), with compound configurations firing each member's real debug type. Commands wait until the owning extension is activated by a matching event; legacy manifests with an empty list keep VS Code's implicit command activation. The legacy `activation_events` alias is accepted |
| `contributes.commands` | Registers `command`, `title` and optional `category`; the palette shows `category: title` |
| `contributes.keybindings` | Extension default shortcuts: `key`, platform overrides `win`/`mac`/`linux` (used instead of `key` when present), `command`, optional `when` and `args`; layered between built-in defaults and user/workspace `keybindings.json`, user-overridable, with binding `args` forwarded to extension commands |
| `contributes.menus` | Menu contributions: `commandPalette` gates built-in/extension command visibility by `when`; `explorer/context` uses `when` (e.g. `resourceIsFile`, `resourceIsFolder`), sorts by `group` and appends to Explorer file/folder context menus with `{scheme,path,fsPath,selectedPaths}` resource arguments; `editor/context` appends entries to active editor-line context menus, sorted by `group` and filtered by boolean `when` keys such as `editorTextFocus`, `editorHasSelection`, `editorReadonly`, `editorHasMultipleSelections` and `inDebugMode` (unsupported advanced/string-comparison syntax hides entries conservatively); extension commands do not currently receive automatic resource arguments |
| `contributes.configuration` | Settings contributions: an object or array of objects whose `properties` support boolean/integer/number/string/string enum (`minimum`/`maximum`/`multipleOf`/`default`/`description`/`markdownDescription`); rendered as dynamic Settings cards merging extension defaults with user/workspace overrides; array/object schemas are ignored; effective values are readable through `rustcode.config_get` |
| `contributes.languages` | Language contributions: `id`, `aliases`, `extensions` (normalized with leading dot/lowercase), exact `filenames`, `firstLine` and `configuration`. Detection priority is exact filename → longest extension suffix (e.g. `.tar.gz` beats `.gz`, later entries win ties) → `firstLine` (implicit `^` anchor, BOM stripped, only the first 4,096 line chars, Rust regex syntax, compiled cache); with no path association it falls back to built-in shebang detection. The relative `configuration` path must stay inside the extension folder and is read as JSON ≤256 KiB, then merged over 20 built-in language defaults by top-level field (whole-object `comments` replacement, explicit empty arrays clearing lists and suppressing fallbacks, cached as `Arc` per language), parsing `comments`, `brackets` (single- or multi-character with optional shared closers), `autoClosingPairs` (single/multi-character with `notIn`/`beforeText`), `surroundingPairs` (single- or multi-character, optional empty close), `indentationRules`, ordered `onEnterRules` and `wordPattern`; custom grammars and similar points remain pending |
| `contributes.snippets` | Extension code snippets: entries are `{ "language"?: "rust", "path": "./snippets/rust.json" }`. A fixed `language` restricts the file to that language and ignores per-entry `scope`; omitting `language` requires a `.code-snippets` file and filters each entry by comma-separated `scope` (empty = all languages, with dotted parent-scope fallback). Supports string/array `prefix`, string/array `body` (joined with `\n`), string/array `description`, and one nested grouping level. Paths must stay inside the extension folder (absolute paths, `..` and symlink escapes are rejected); limits are 64 files/extension, 1 MiB / 2,000 snippets per file, 65,536 body chars, 4,096 results per query. Files parse lazily and cache per host instance, reloading on `rustcode.reloadConfig`. Matching prefixes auto-open the completion popup; `Ctrl+Space` also lists local snippets. Acceptance reuses the existing tabstop/mirror/variable snippet engine and shows name, summary, source and body documentation. The workbench also loads workspace `.vscode`/`.rustcode/*.code-snippets` and user-config `snippets/*.code-snippets` / `<languageId>.json` (lazy per-language cache cleared by `rustcode.reloadConfig`), and provides the searchable `editor.action.insertSnippet` / `editor.action.showSnippets` picker plus `{snippet}` / `{name, langId}` argument insertion; `isFileTemplate`, `include`/`exclude`, per-extension enablement and file watching remain unimplemented |
| `contributes.problemPatterns` / `contributes.problemMatchers` | Contributes named single/multi-line problem patterns and named matchers, referenced from tasks as `$name`, with `$namedPattern`, built-in pattern references and cross-extension `base` chains |
| `main` | Relative `.wasm` or `.wat` entry inside the extension directory; absolute paths, `..` and symlink escapes are rejected |
| `permissions` | Capability declarations; `fs.read` and `fs.write` are exposed. `process.spawn` and `net` are parsed but have no host APIs yet |
| `engines.rustcode` | Lightweight `^x.y` / `^x` compatibility check; incompatible extensions are rejected |

Load failures are counted in the startup/reload status bar message. A broken manifest, missing entry or oversized entry in one folder does not prevent other extensions from loading.


### Language detection and configuration

`contributes.languages` can declare file associations, first-line detection and language configuration. The resolved language ID drives `onLanguage:<id>` activation, status-bar naming, `lsp.json` routing, snippet selection, comment toggling and bracket matching:

```json
{
  "contributes": {
    "languages": [
      {
        "id": "lispy",
        "aliases": ["Lispy"],
        "extensions": [".lisp", ".lispy"],
        "filenames": ["LispInit"],
        "firstLine": "^#!.*lispy",
        "configuration": "./language-configuration.json"
      },
      {
        "id": "archive",
        "aliases": ["Archive"],
        "extensions": [".tar.gz"]
      }
    ]
  }
}
```

`language-configuration.json` uses a subset of the VS Code schema:

```json
{
  "comments": { "lineComment": ";;", "blockComment": ["#|", "|#"] },
  "brackets": [["(", ")"]],
  "autoClosingPairs": [
    { "open": "<", "close": ">", "notIn": ["string"] },
    ["\"", "\""],
    ["/*", "*/"]
  ],
  "surroundingPairs": [["(", ")"], ["<", ">"]],
  "wordPattern": { "pattern": "[A-Za-z_][A-Za-z0-9_]*", "flags": "" },
  "indentationRules": {
    "increaseIndentPattern": "^\\s*\\{[^}]*$",
    "decreaseIndentPattern": "^\\s*\\}",
    "indentNextLinePattern": "^\\s*if\\b.*$",
    "unIndentedLinePattern": "^\\s*#"
  },
  "onEnterRules": [
    {
      "beforeText": "^\\s*;;\\s*\\S",
      "action": { "indent": "none", "appendText": ";; " }
    },
    {
      "beforeText": "^\\s*/\\*\\*\\s*$",
      "afterText": "^\\s*\\*/\\s*$",
      "action": { "indent": "indentOutdent", "appendText": " * " }
    }
  ]
}
```

What is active today:

- **Built-in defaults and top-level merging**: the bundled tables are adapted from VS Code's `language-configuration.json` files at reference commit `5752945b2d8eb4caadb1b01aa3dfd02858643701` and pass through the same safe parser as extension entries. They currently cover Rust, JavaScript/JavaScript React, TypeScript/TypeScript React, JSON/JSONC, CSS, HTML, C, C++, Go, Java, Python, Shell/shellscript, YAML, Markdown, TOML and XML (20 canonical ids, plus common aliases such as `rs`, `js`, `ts`, `py` and `yml`). Comments, brackets, auto/surrounding pairs, `wordPattern`, indentation rules and Enter rules work without installing any extension; for example Rust deliberately avoids auto-closing single quotes so lifetimes are not broken, JS/TS supports `${` and `/**`, Python supports prefixed strings such as `f"` and `r'`, and CSS has block comments only rather than an incorrect `//` line comment. A few upstream patterns that rely on JavaScript lookaround/backreferences are simplified to the Rust `regex` subset or omitted instead of copying an unsafe pattern. Extensions override **top-level fields**: `comments` is replaced as one object (supplying only `lineComment` clears inherited `blockComment`); `brackets`, `autoClosingPairs`, `surroundingPairs`, `wordPattern`, `indentationRules` and `onEnterRules` replace the whole field when present and inherit the built-in value when absent. Explicit empty arrays clear the inherited list and suppress that field's fallback, while invalid regexes/fields do not erase a valid base. Parsed extension files, built-in tables and merged results are cached as shared `Arc`s; loading another extension bumps the host revision and clears merged entries, so typing/Enter hot paths never re-parse or clone regexes.- `comments.lineComment` / `comments.blockComment`: the former drives `edit.toggleComment`; the latter is a two-element `[open, close]` array used by `editor.action.blockComment` (default `Shift+Alt+A`). Comment tokens preserve their original characters while empty, multiline or >16-char tokens are rejected. A non-empty selection wraps with `open + space` / `space + close` and a second invocation detects/removes the outside tokens (including optional spaces); an empty caret inserts `open + two spaces + close` with the caret between the spaces, or removes a line-local surrounding block comment and maps the caret back into the inner content. Each single-selection toggle is one undoable transaction. With multiple carets/selections, both `edit.toggleComment` and `editor.action.blockComment` plan every normalized selection against the original buffer: line comments toggle the non-empty lines touched by each selection, while conflicting secondary plans are skipped with the primary selection kept, and all accepted edits are merged into one transaction with mapped selections and undo/redo snapshots. For block comments, `editor.action.blockComment` plans every normalized selection against the original buffer, skips secondary plans whose edit ranges overlap or meet at the same boundary (always keeping the primary selection), merges the remaining edits into one transaction, maps every resulting selection and stores before/after selection snapshots for undo/redo; running the command again unwraps all matching selections together. Built-in defaults provide `/* */` for Rust/JS/TS/JSON/C/C++/Go/Java/CSS, `<!-- -->` for HTML/Markdown/XML, `"""` block markers for Python and `#` line comments for Shell/YAML/TOML; block-only languages such as CSS do not inherit an incorrect line-comment fallback. The UTF-8 JSON file must be ≤256 KiB with a canonical path inside the extension folder (absolute paths, `..` and symlink escapes rejected); missing or invalid files are ignored.
- `brackets`: `[[open, close], ...]` contains single- or multi-character tokens (1–16 chars per side, up to 32 pairs) and drives whole-token bracket highlighting, matching jumps, select-to-bracket, enclosing lookup and whole-token removal. Opens must be unique and cannot collide with either side of another pair; a unique self-pair with `open == close` is allowed (for example `["|","|"]`) and pairs occurrences in order after ignored string/comment/regex spans are skipped (1st–2nd, 3rd–4th, single- or multi-character tokens within the bounded 200,000-character window), driving highlighting, matching/jumps/selection/removal, auto-closing, closing overtype and bracket Enter too. Multiple opens may share one closer (JS/TS `${` and `{` both close with `}`); conflicts such as one side colliding with another side are skipped, but `["${","}"]` followed by `["{","}"]` is valid. Bundled defaults also cover markers such as `<!--`/`-->`; duplicate opens, empty tokens, newlines, over-long tokens or cross-side role conflicts are ignored. Built-in languages provide their language-appropriate set/order (for example JSON uses only `{}`/`[]`, HTML uses `<!--`/`-->`, `{}` and `()`, and Rust uses `{}`/`[]`/`()`); unknown languages without a `brackets` field fall back to `()[]{}`.
- `autoClosingPairs` / `surroundingPairs`: accept either two-element arrays `["(", ")"]` or objects `{"open":"(","close":")"}`, at most 64 pairs deduplicated by full `open` (first valid entry wins); invalid entries, newlines and tokens over 16 characters are ignored; both sides of `autoClosingPairs` must be non-empty, while `surroundingPairs` may use an empty close such as JS `["$", ""]`. `autoClosingPairs` accepts single- or multi-character open/close sequences (for example `/*`/`*/` or triple quotes): a single-character open inserts its paired close and places the caret between them; a multi-character open checks on its final typed character that every caret is preceded by the remaining prefix, then appends the close and places each caret after the full opening token (typing `/`, `*` yields `/**/` with carets after `/*`); all carets must match. Closing tokens overtype existing text transparently: a single-character close advances when it matches the next character, and a multi-character close (for example `*/`, `-->` or ` */`) advances one character at a time whenever the pending text is a suffix of that close, so typing the full closing sequence never duplicates it. `surroundingPairs` accepts single- and multi-character pairs; when the typed final open character and an already-present prefix precede a non-empty selection, the prefix is reused (typing `{` after a preceding `$` yields `${selection}`), and an empty close such as `$` inserts only the prefix. When the `autoClosingPairs` field is absent, configuration falls back to the language `brackets` and then to five built-in pairs (`() [] {} " " ' '`); an explicit empty array disables auto-closing and suppresses the bracket fallback. When `surroundingPairs` is absent it falls back to the effective auto-pair list; an explicit empty array disables selection wrapping. Object entries may include `notIn: ["string", "comment", "regex"]`: auto-closing is suppressed when syntax highlighting marks the token before the caret as `string`/`comment`/`regex` (empty lines are allowed; with multiple carets every caret must allow pairing, matching VS Code). The JS/TS lightweight engine classifies common `/pattern/flags` literals (including character classes/escapes with conservative division disambiguation) as `HighlightKind::Regex`, feeding both `notIn` and bracket ignoring; other languages and complex contexts remain for dedicated grammar engines. Object entries may also include `beforeText`, either a string or `{"pattern":"...","flags":"i"}`: it compiles as Rust `regex` (≤1,024 chars, flags `i`/`m`/`s`/`u`/`g`) and is tested at typing time against the current line prefix plus the character being typed, with every caret required to match. Invalid regexes, duplicate/unknown flags, JS-only lookaround/backreference syntax unsupported by Rust regex, or a non-string `notIn` array cause the whole entry to be skipped.
- `wordPattern`: accepts a string or `{pattern, flags}`, compiled as Rust `regex` (≤1,024 chars, flags `i`/`m`/`s`/`u`/`g`); invalid or over-long patterns are safely ignored while retaining a built-in language pattern or default word classification. Built-in JavaScript/TypeScript, C/C++, CSS, HTML and XML already include compatible rules, so an extension only needs to override fields it intends to change. At runtime the pattern runs on the caret line, marking matched spans as words and grouping remaining characters as whitespace or punctuation, which drives `Ctrl+D` selection, local rename and editor double-click selection. Word navigation/deletion and whole-word Find/Replace follow the `editor.wordSeparators` setting (matching VS Code) rather than `wordPattern`.
- `indentationRules`: `increaseIndentPattern` and `decreaseIndentPattern` are required valid Rust `regex` values (string or `{pattern, flags}`, ≤1,024 chars, flags `i`/`m`/`s`/`u`/`g`); a missing or invalid required pattern drops the whole rule set. Optional `indentNextLinePattern` / `unIndentedLinePattern` are ignored individually when invalid. Enter consults these rules only after no `onEnterRules` or bracket rule matched and follows VS Code `getInheritIndentForLine` / `getIndentForEnter`: starting above the target new line it skips empty, whitespace-only and `unIndentedLinePattern` lines to find the nearest valid line; an increase/indent-next line contributes its leading whitespace plus `Indent`; a decrease line keeps its actual indentation; an ordinary line immediately after an indent-next-only header collapses to that header's inherited base, otherwise it keeps its own indentation; a post-Enter suffix matching `decreaseIndentPattern` removes one level; an all-empty prefix starts at column 0 and no valid predecessor falls back to the caret's pre-Enter leading whitespace. Without `indentationRules`, the legacy `{`/`:`/`=>` line-end heuristic remains. When typing a character, if every collapsed caret on a distinct line did not match `decreaseIndentPattern` before insertion and does match after insertion, `getIndentActionForType` runs with `honorIntentionalIndent=false`: the planner inherits upward through structural lines, uses the inherited base directly when its action is `Indent` and otherwise unshifts one level, accepts carets in leading whitespace, mid-line or after existing content, replaces from line start through the caret while preserving pre-caret content and the suffix, preserves the primary caret and commits one transaction. If any caret fails or the computed indentation equals the indentation at that caret, the whole batch falls back to ordinary typing, matching VS Code `AutoIndentOperation`. Typing an effective auto-closing opener on a whitespace-only line immediately after an `indentNextLinePattern` header follows VS Code's second `getIndentActionForType` branch when every collapsed caret is on a distinct line, the post-typing line matches `increaseIndentPattern`, the inherited indentation plus one level exactly equals the actual indentation, and a matching auto-closing opener exists: it returns to the inherited base (without adding a level), combines the indentation edit with the allowed closing suffix in one transaction and places each caret between opener and closer. If configured `beforeText`/`notIn` conditions suppress closing, it still outdents but inserts only the typed character; any failing caret or intentionally changed indentation falls back to ordinary typing for the whole batch. Before the matching above, the editor calls `EditorView::highlight_kinds_for_line` to resolve per-character syntax kinds and removes configured single-/multi-character `brackets` tokens (shared closers included, longest token first) from `String`/`Comment`/`Regex` spans while raw text, leading whitespace and caret coordinates remain unchanged. This cleaning applies to `onEnterRules`, bracket Enter actions, `increaseIndentPattern`/`decreaseIndentPattern`/`indentNextLinePattern`/`unIndentedLinePattern` and inherited lines, so pseudo-brackets in strings, template literals, comments and regex do not indent, outdent or trigger bracket newlines while real code brackets still do. Scope: this uses the current single-language lightweight/tree-sitter tokens, not VS Code embedded-language boundaries or full TextMate tokenization.
- `onEnterRules`: up to 64 rules are retained in declaration order. `beforeText` is required and an invalid regex drops that rule; optional `afterText` / `previousLineText` are ignored individually when invalid, matching VS Code. `action.indent` supports `none`, `indent`, `indentOutdent` and `outdent`; non-empty `appendText` up to 256 chars is appended to the new line; non-negative integer `removeText` is clamped to 1,024. Enter resolves `onEnterRules` → default/configured `brackets` pairing → `indentationRules` independently per caret: `indent` adds one indentation unit; `indentOutdent` inserts two newlines with the caret on the indented line; `outdent` removes one indentation unit; `removeText` trims characters from the inherited indentation; and `appendText` follows any indentation added by `indent`. Every cursor is evaluated independently while the primary caret is preserved, CRLF documents use `\r\n`, and all edits commit in one undoable transaction.
- Detection priority matches VS Code: exact filenames first; otherwise the longest extension suffix across all extension/built-in associations wins (`.tar.gz` over `.gz`), with later-loaded extensions/later entries breaking ties; `firstLine` runs only when no path association matched. Patterns receive an implicit `^` when missing, inspect the first line after stripping UTF-8 BOM, and are capped at the first 4,096 chars. They compile as Rust `regex` and are cached; invalid patterns or patterns over 1,024 chars are ignored.
- A first-line match is captured when the document opens or reloads, so editing the first line (for example commenting out a shebang) does not change the language of an already-open document; closing/reopening or an external reload detects it again.
- When no path association and no extension `firstLine` match, built-in shebang fallback recognizes common interpreters (`python`/`python3.x`, `sh`/`bash`/`zsh`/`fish`, `node`, `deno`, `ts-node` and similar, including `/usr/bin/env` and `-S`).
- After editing `firstLine` or a language configuration file, run `rustcode.reloadConfig` or switch workspaces to rebuild the extension host.
- JavaScript/TypeScript template literals: the lightweight highlighter marks backtick text as strings while leaving `${...}` interpolation regions as code (handling nested braces, strings, comments and nested templates up to 64 levels), so `${`/`}` bracket matching, auto-pairing and highlighting work inside template expressions. Full JSX/TypeScript semantic highlighting remains for a dedicated grammar engine.

Not implemented yet: configuration regexes outside Rust `regex` such as JS lookaround/backreferences (unsupported extension patterns are ignored by the rules above, while bundled defaults use a safe equivalent subset or omit that individual rule), dedicated full JS/TS regex/JSX grammar engines and custom grammars; those limitations are safely ignored; multi-cursor behavior for implemented commands is described above.

### Contributing snippets

An extension can contribute snippets without a WASM `main` entry. Declare the language (or reuse a built-in ID such as `rust`) and point `contributes.snippets` at a relative file:

```json
{
  "name": "rust-snippets",
  "displayName": "Rust Snippets",
  "version": "0.1.0",
  "engines": { "rustcode": "^0.1" },
  "contributes": {
    "snippets": [
      { "language": "rust", "path": "./snippets/rust.json" }
    ]
  }
}
```

`snippets/rust.json` uses VS Code's snippet-file format:

```json
{
  "Print line": {
    "prefix": ["pln", "println"],
    "body": "println!(\"${1:message}\");$0",
    "description": "Print a line"
  }
}
```

Typing `pl` or `pln` in a Rust document opens the completion popup automatically. Use arrow keys and `Enter`/`Tab` to accept; `Tab`/`Shift+Tab` then move across placeholders, edits update mirrored tabstops, and `Esc` exits. `Ctrl+Space` immediately merges extension snippets with any available LSP completions, and still shows local snippets when the language server is not ready; after a short typing pause the workbench also requests LSP completion automatically and merges it into an open local snippet popup. A `.code-snippets` file without `language` can use per-entry `"scope": "javascript, typescript"` (an empty scope applies globally). Invalid, corrupt or escaping snippet files are ignored without affecting other contributions.

In addition to extension snippets, the workbench loads:

- **Workspace snippets**: every workspace root's `.vscode/*.code-snippets` and `.rustcode/*.code-snippets`, shown with source `Workspace Snippet`; entries are matched to the active language through `scope` (empty = all, dotted parent scope supported), and one file can hold entries for multiple languages.
- **User snippets**: `snippets/*.code-snippets` (global files filtered by `scope`) and `snippets/<languageId>.json` (selected by filename and ignoring per-entry `scope`) under the user config directory (`RUSTCODE_CONFIG_DIR` or the platform RustCode config directory), shown with source `User Snippet`.

Local and extension snippets share the same bounded parser/expander (≤1 MiB and ≤2,000 snippets per file, at most 64 candidate files per directory, ≤4,096 local results per language) and use source priority user → workspace → extension (the picker groups by origin and completion prefers local snippets on equal prefixes) and are cached. Workspace-root changes invalidate the cache automatically; after editing snippet files run `rustcode.reloadConfig` to reload them.

Run **Insert Snippet** from the command palette (command `editor.action.insertSnippet`, alias `editor.action.showSnippets`) to open a searchable picker showing prefix, description and source; `Enter` or click inserts at the current caret/selection and reuses placeholder, mirror and multiline indentation expansion. Command arguments follow VS Code: `{ "snippet": "..." }` (optionally with `name`) inserts inline text directly, and `{ "name": "...", "langId"?: "..." }` looks up and inserts a named snippet; with no resolvable arguments the picker opens. `Tab`/`Shift+Tab` navigate within the snippet session and `Esc` exits. Current limits: picker insertion affects only the primary caret/selection, while multi-cursor insertion, `$TM_SELECTED_TEXT`, file templates (`isFileTemplate`), `include`/`exclude` globs, snippet enable/disable, usage-frequency sorting and watching snippet files are not implemented.

### Contributing editor context menus

`contributes.menus` entries under `editor/context` append to the active editor line's context menu and sort lexicographically by `group`. The menu includes VS Code-style Cut, Copy, Paste, Select All, Format Document and Command Palette items; right-clicking a line outside the current selection moves the caret to the clicked position, while right-clicking inside a selection preserves it:

```json
{
  "contributes": {
    "commands": [
      { "command": "demo.selectionInfo", "title": "Show Selection", "category": "Demo" },
      { "command": "demo.emptyInfo", "title": "Show Context", "category": "Demo" }
    ],
    "menus": {
      "editor/context": [
        { "command": "demo.selectionInfo", "when": "editorHasSelection", "group": "1_selection" },
        { "command": "demo.emptyInfo", "when": "!editorHasSelection", "group": "2_context" }
      ]
    }
  }
}
```

The current `when` evaluator supports boolean flags only. Available keys are `editorTextFocus` (true while the menu opens), `editorHasSelection`, `editorReadonly` (true when loading the document failed), `editorHasMultipleSelections` and `inDebugMode`. `!`, `&&`, `||` and parentheses work; string comparisons such as `resourceLangId == ...` / `resourceExtname == ...` and unknown keys conservatively evaluate to false and hide the entry.

Limits: the menu is attached only to real lines in the active editor group (not virtual Quick Diff removed lines or empty space below lines), extension commands do not automatically receive a file URI/selection argument, and Paste uses the viewport `RequestPaste` clipboard round-trip before entering the existing paste path. Multi-cursor menu actions are not batch-expanded specially.
### Contributing named problem patterns and matchers

An extension can contribute task diagnostics even without a WASM `main` entry:

```json
{
  "contributes": {
    "problemPatterns": [
      {
        "name": "demo-line",
        "regexp": "^(?P<file>.+?):(?P<line>\\d+):(?P<column>\\d+):\\s*(?P<severity>error|warning):\\s*(?P<message>.+)$",
        "file": 1,
        "line": 2,
        "column": 3,
        "severity": 4,
        "message": 5
      }
    ],
    "problemMatchers": [
      {
        "name": "demo-lint",
        "base": "$gcc",
        "owner": "demo",
        "source": "demo",
        "severity": "warning",
        "fileLocation": ["relative", "${workspaceFolder}"],
        "pattern": "$demo-line"
      }
    ]
  }
}
```

Reference it from a task as `"problemMatcher": "$demo-lint"`. Semantics and current boundaries:

- `name` omits the leading `$`; tasks add it when referencing the definition. `problemPatterns` accepts a single-line object or `{ "name": "...", "patterns": [...] }`; `loop` on the final multi-line pattern retains preceding captures.
- `problemMatchers.pattern` accepts an inline object/array, an extension `$namedPattern`, or the built-in `$tsc` / `$msCompile` / `$gcc` named patterns. `base` chains may inherit a built-in `$rustc` / `$gcc` / `$tsc` / `$msCompile` or another contributed matcher; chains are flattened and overrides applied before task execution.
- All `problemPatterns` register before `problemMatchers`, so cross-extension references do not depend on directory load order. Later definitions override duplicate names; invalid regexes, unknown pattern/base references and base cycles are reported in the startup/reload status and isolated while unrelated valid definitions remain usable.
- Supported fields are `name`, `label` (retained; picker display is pending), `owner`, `source`, `severity`, `fileLocation`, `pattern`, `base`, `background`/`watching` and legacy `watchedTaskBeginsRegExp`/`watchedTaskEndsRegExp`. `applyTo`, `filePrefix`, `fileLocation: ["search", ...]`, `endLine`/`endColumn` are not implemented yet; regular expressions use Rust `regex` syntax and do not support JavaScript backreferences or look-around.

## 3. Execution model

Each extension lazily compiles and instantiates one wasmi `Store`/WASM instance on its first command. Successful commands and explicit `{"ok":false}` business errors keep reusing that instance, so **guest linear memory, globals and in-memory caches persist between commands**. Every command invocation still:

1. resets the per-call host-call, log and file-I/O counters and installs a fresh 20M instruction-fuel budget;
2. serializes the request, writes it into guest linear memory and calls `rustcode_dispatch`;
3. reads the packed return value and parses the JSON response envelope;
4. collects `rustcode.log` output and shows logs plus the result in the Output panel;
5. keeps the instance after success; traps, fuel exhaustion, invalid responses, out-of-bounds returns or host panics discard it so the next command starts from a fresh instance. The compiled module stays cached and is never recompiled.

Workbench UI extension commands (command palette, keybindings) are submitted by `ExtensionHost::spawn_execute` to a named background worker thread. Foreground `execute_captured` calls and background commands share an `execution_lock`, so they serialize over the same persistent WASM instance in start order. Each invocation captures only its own `rustcode.log` records, and the workbench polls every 40 ms to update the Output entry with running / completed / failed / cancelled state. `workbench.action.cancelExtensionCommand` (searchable in the command palette as “取消正在执行的扩展命令”) skips a queued command before its handler starts; cancelling an in-flight command marks its result cancelled once the bounded call returns (exit code 130). Cancellation is cooperative: pure guest instruction loops cannot be preempted mid-instruction and remain bounded by the 20M fuel budget. Task `command` inputs need an immediate return value, so they still block on the execution lock and result.

Production `rustcode.exe` enables process isolation by default: the UI process still reads manifest/contribution metadata and activation gates locally for fast menus/language configuration, then lazily starts the hidden `rustcode extension-host` child on the first extension command. The parent sends the workspace root, extension directories, state directory, effective configuration and version as the first JSON line, followed by bounded 16 MiB newline-delimited JSON `execute`/configuration-notification messages; the child returns results, per-command logs, session status-bar snapshots and errors. Live configuration updates do not restart the worker; the default 10 s wall-clock timeout is configurable from 1–300 s with `RUSTCODE_EXTENSION_TIMEOUT_MS`. `workbench.action.cancelExtensionCommand`, timeout or disconnect terminates the worker and the next command restarts it; global/workspace state that survives restarts is provided by `state_*`/`workspace_state_*`, while in-memory guest state follows crash semantics. Tests/examples or direct `rustcode-gui.exe` launches can fall back to the in-process cooperative worker via `RUSTCODE_DISABLE_EXTENSION_HOST_PROCESS=1`, or select a worker executable with `RUSTCODE_EXTENSION_HOST_EXE`. Asynchronous extension events/cross-command queues and further host capabilities remain future work.

## 4. Using extension commands as task `command` inputs

Loaded extension commands can be used from `tasks.json` `inputs`:

```json
{
  "id": "target",
  "type": "command",
  "command": "demo.chooseTarget",
  "args": { "profile": "dev" }
}
```

- `args` may be omitted or be an object, array or string; the host passes it as request `args`;
- the extension must return `{"ok":true,"result":"..."}` where `result` is a string, which becomes `${input:target}`;
- `result: null` cancels the task before anything spawns;
- arrays, objects, numbers, booleans or `ok:false` abort the task with a visible error;
- inputs resolve in task-plan reference order, interleaving non-interactive commands with `promptString`/`pickString` prompts. Success does not steal focus to Output while logs still go to the extension channel; extension execution failures (error envelopes/traps) open Output, while cancellation or invalid result types are reported by the task-input flow and status bar.

## 5. WASM ABI v1

### Required exports

| Export | Type | Meaning |
|---|---|---|
| `memory` | memory | Linear memory, at least one page |
| `rustcode_alloc` | `(i32 size) -> i32` | Returns a guest pointer with at least `size` writable bytes; maximum `size` is 1 MiB; negative on failure |
| `rustcode_dispatch` | `(i32 ptr, i32 len) -> i64` | Reads JSON request bytes from `memory[ptr..ptr+len)` and returns packed response pointer and length |

Packing rule:

```text
packed = (response_ptr as u32 as u64) << 32 | (response_len as u32 as u64)
```

`response_ptr` plus `response_len` must be within current guest linear memory. Empty responses, out-of-bounds ranges, invalid UTF-8 and invalid JSON return explicit errors without crashing the editor.

### Request JSON

```json
{"command":"hello-wasm.say","args":null}
```

`args` is any JSON value passed by the host; it is `null` when invoked from the command palette.

### Response envelope

Success:

```json
{"ok":true,"result":{"message":"hello"}}
```

Failure:

```json
{"ok":false,"error":"human readable error"}
```

A missing `result` becomes `null`. `ok:false` fails the command and displays `error` in the status bar and Output panel.

### Host imports

Nine imports are currently exposed, all in module `rustcode`:

```wat
(import "rustcode" "log" (func (param i32 i32 i32) (result i32)))
(import "rustcode" "fs_read" (func (param i32 i32 i32 i32) (result i32)))
(import "rustcode" "fs_write" (func (param i32 i32 i32 i32) (result i32)))
(import "rustcode" "state_get" (func (param i32 i32 i32 i32) (result i32)))
(import "rustcode" "state_set" (func (param i32 i32 i32 i32) (result i32)))
(import "rustcode" "workspace_state_get" (func (param i32 i32 i32 i32) (result i32)))
(import "rustcode" "workspace_state_set" (func (param i32 i32 i32 i32) (result i32)))
(import "rustcode" "config_get" (func (param i32 i32 i32 i32) (result i32)))
(import "rustcode" "status_bar_set" (func (param i32 i32) (result i32)))
```

#### `rustcode.log(level, ptr, len) -> i32`

- `level`: `0` error, `1` warn, `2` info, `3` debug; other values return `-2`.
- `ptr..ptr+len` must contain UTF-8 text in current memory, at most 8192 bytes.
- Return values: `0` success, `-1` invalid bounds/arguments, `-2` invalid level, `-3` invalid UTF-8, `-4` call/log budget exhausted.
- Total log budget is 64 KiB per command; excess logs are rejected so logs cannot grow without bound.

#### `rustcode.fs_read(path_ptr, path_len, dst_ptr, dst_cap) -> i32`

- The manifest must declare `"permissions": ["fs.read"]`; otherwise this returns `-1`.
- The path must be a UTF-8 relative path. Absolute paths, `..`, empty paths and NUL return `-2`.
- The host canonicalizes both the workspace root and the target, then verifies the canonical target starts with the workspace root. Escapes through `../` and symlinks outside the workspace are rejected.
- A file may be at most 1 MiB; cumulative reads are at most 4 MiB per command.
- Returns: `>=0` bytes copied to `dst_ptr`; `-1` permission denied; `-2` invalid/escaping path; `-3` I/O or non-regular file; `-4` file or cumulative I/O limit exceeded; `-5` destination buffer too small; `-6` invalid pointer/arguments or host-call budget exhausted.

A guest can retry with a larger destination buffer after receiving `-5`. On success, raw bytes are available at `memory[dst_ptr..dst_ptr+returned_len]`.

#### `rustcode.fs_write(path_ptr, path_len, data_ptr, data_len) -> i32`

- The manifest must declare `"permissions": ["fs.write"]`; otherwise this returns `-1`.
- Paths use the same UTF-8 workspace-relative validation as `fs_read`; absolute paths, `..`, empty paths and NUL return `-2`.
- The target parent must already exist and remain inside the canonical workspace root after canonicalization. Directory or symlink targets return `-2` and are never followed outside the workspace.
- The host creates a unique `.rustcode-write-<pid>-<seq>.tmp` with `create_new` in the target directory, writes and flushes `data_ptr..data_ptr+data_len`, then atomically renames it over the target. Failures remove the temporary file and never leave a partial write.
- A payload may be at most 1 MiB; writes and reads share the 4 MiB cumulative per-command I/O budget. Zero-byte payloads are valid and create/truncate an empty file.
- Returns: `>=0` bytes written; `-1` permission denied; `-2` invalid/escaping/directory/symlink path; `-3` I/O error; `-4` per-write or cumulative I/O limit exceeded; `-6` invalid pointer/arguments or host-call budget exhausted.

#### `rustcode.state_get(key_ptr, key_len, dst_ptr, dst_cap) -> i32`

- Reads the current extension's persistent key/value state (per-extension namespace persisted at user level in `extension-state/extension-state.json`); no extra permission is required.
- `key` is 1–256 UTF-8 bytes; `value` is at most 64 KiB; each call consumes one host-call from the per-command budget.
- Returns: `>=0` value bytes written to `dst_ptr`; `-1` key missing; `-2` invalid argument/UTF-8/memory range; `-3` state limit exceeded; `-4` destination buffer too small; `-5` persistence I/O failure; `-6` host-call budget exhausted.
- Use a 64 KiB destination buffer and grow/retry on `-4`.

#### `rustcode.state_set(key_ptr, key_len, value_ptr, value_len) -> i32`

- Writes the current extension's state across commands and restarts: the in-memory map updates first, then only this extension's entry is merge-written to `extension-state.json` (unique same-directory temp file + atomic rename, preserving other extensions; a corrupt root file is rebuilt as an empty object).
- Limits: key 1–256 bytes, value ≤64 KiB, ≤1,024 entries and ≤512 KiB total (keys + values) per extension; over-limit writes leave state unchanged. An empty string is a valid value.
- Returns: `0` success; `-2` invalid argument; `-3` over limit; `-5` I/O failure (in-memory change rolled back); `-6` host-call budget exhausted.
- Without a configured state directory (for example an embedded `ExtensionHost` that never calls `set_state_dir`), state is shared only in memory per extension within the current host process.

#### `rustcode.workspace_state_get(key_ptr, key_len, dst_ptr, dst_cap) -> i32`

- Same parameters, return codes and host-call budget as `state_get`, but reads the state table for the **current workspace root** (persisted at `<workspace_root>/.rustcode/extension-state/extension-state.json`).
- Workspace roots are isolated from each other; the global state file is never read or written.

#### `rustcode.workspace_state_set(key_ptr, key_len, value_ptr, value_len) -> i32`

- Same key/value/entry-count/total-byte limits, return codes, atomic writes and rollback-on-failure semantics as `state_set`, but writes the current workspace's state file and persists across commands and restarts.
- Workspace state always lives under `<workspace_root>/.rustcode/extension-state/` and never touches the user-level global state file.

#### `rustcode.config_get(key_ptr, key_len, dst_ptr, dst_cap) -> i32`

- Reads the effective merged value of an extension setting without requiring a permission. `key` is a 1–256-byte UTF-8 dotted key; the host checks a flat dotted key first (`demo.enabled`) and otherwise walks nested objects (`{"demo":{"enabled":true}}`).
- Returns the setting encoded as JSON text (for example `true`, `"fast"`, `42`), capped at 64 KiB. Contributed extension defaults are merged with user/workspace overrides, and configuration hot reload updates existing persistent instances live.
- Each call consumes one host-call from the per-command budget. Returns: `>=0` JSON bytes; `-1` key missing; `-2` invalid argument/UTF-8/memory range; `-3` value larger than 64 KiB; `-4` destination buffer too small; `-6` host-call budget exhausted.

#### `rustcode.status_bar_set(payload_ptr, payload_len) -> i32`

- Takes a UTF-8 JSON object (at most 8 KiB): `id` (1–128 B), `text` (≤256 B), optional `tooltip` (≤1024 B), `command` (≤256 B), `args` (any JSON), `alignment` (`"left"`/`"right"`) and `priority` (integer).
- Stores/replaces an item keyed by `(extension name, id)` in the current session status bar; an empty `text` removes it. Items update dynamically from any command and are cleared on host restart/extension reload.
- The workbench renders left/right items by priority, expands `$(icon)` tokens through Codicons, and clicking an item with a `command` dispatches its `args` through `execute_command_with_args`.
- Returns: `0` success; `-2` invalid JSON/fields/UTF-8/memory range; `-3` size limit exceeded or more than 64 items per host; `-6` host-call budget exhausted.

## 6. Resource and security limits

| Resource | Current limit |
|---|---:|
| Module entry file | 4 MiB |
| Request / response JSON | 1 MiB each |
| Linear memory | 16 MiB per instance lifetime |
| Table elements | 10,000 per instance lifetime |
| Instruction fuel per command | 20,000,000 |
| Recursion depth | 128 |
| wasmi value stack | 256 KiB |
| Host calls per command | 4,096 |
| Cumulative file reads + writes per command | 4 MiB |
| Cumulative logs per command | 64 KiB |
| State key / value | 256 B / 64 KiB |
| Configuration key / JSON value | 256 B / 64 KiB |
| Status bar payload / items | 8 KiB / max 64 per host |
| State entries / total per extension | 1,024 / 512 KiB |
| Extension-host protocol frame | 16 MiB |
| Wall-clock timeout per command | 10 s default (`RUSTCODE_EXTENSION_TIMEOUT_MS`, 1–300 s) |

These limits guard against infinite loops, memory growth and unbounded I/O. Compilation failures, traps, fuel exhaustion and out-of-bounds host calls become errors. Memory and table limits cover the lifetime of the reused instance and are not reclaimed when a command returns; extensions should avoid unbounded caches or continuous allocation. The current ABI has no explicit free callback, and hitting a limit or trapping discards and recreates the instance. `permissions` is an explicit capability declaration, not a substitute for a security audit: `process.spawn` and `net` have no host implementation yet. `fs.write` performs atomic replacement but still requires per-call permission checks, canonical parent validation and directory/symlink target rejection; every future API must enforce the same boundary.

## 7. Complete minimal example

With `package.json` above, `hello.wat`:

```wat
(module
  ;; The host writes requests at offset 1024; this sample uses a fixed buffer.
  (memory (export "memory") 1)
  (func (export "rustcode_alloc") (param $size i32) (result i32)
    i32.const 1024)
  (func (export "rustcode_dispatch") (param $ptr i32) (param $len i32) (result i64)
    ;; Packed value (256 << 32) | 40; response data lives at offset 256.
    i64.const 256
    i64.const 32
    i64.shl
    i64.const 40
    i64.or)
  (data (i32.const 256) "{\"ok\":true,\"result\":{\"message\":\"hello\"}}"))
```

Use WABT `wat2wasm hello.wat -o hello.wasm` or `wasm-tools parse hello.wat -o hello.wasm` to produce a binary entry.

For production extensions written in Rust:

- target raw WebAssembly exports as above;
- do not depend on WASI imports, since the host does not provide a WASI linker yet;
- enforce explicit size limits and provide a custom allocator/exported functions;
- until the planned `rustcode-extension-api` guest SDK exists, wire `rustcode_alloc`, `rustcode_dispatch` and host imports manually.

## 8. Testing and troubleshooting

```bash
cargo test -p rc-ext --features wasm --offline
cargo test -p rc-ui-egui --features gui --offline workspace_wasm_extension_is_listed_filtered_and_executed
cargo run -p rc-ui-egui --features gui --example extension_host_smoke --offline
cargo test -p rc-app --features gui --test extension_host_process --offline
```

Coverage includes:

- camelCase manifest fields, command title/category, directory scanning and isolation of broken manifests;
- named problem pattern/matcher contributions, multi-line patterns, flattened cross-extension `base` chains, later-definition override, isolated invalid/cyclic references and real-process task diagnostics;
- real `.wasm` file loading, lazy compilation and module caching;
- JSON command/argument transport, log collection and error envelopes;
- `fs.read` permission denial, traversal/absolute paths, undersized buffers and oversized files; `fs.write` permission denial, create/overwrite/empty writes, traversal/absolute/directory/missing-parent/oversized rejection, atomic replacement and temporary-file cleanup;
- infinite-loop fuel termination, memory limits, out-of-bounds responses, invalid UTF-8/JSON and missing exports;
- command-palette filtering and Output-panel logs/results after execution;
- process-host protocol (ping/configuration notification/shutdown, 16 MiB frame bound and init round-trip), real distinct worker PID, guest memory across business errors, live configuration update, status/log propagation, a 250 ms wall-clock timeout, hard cancellation/restart and the hidden `extension-host` CLI protocol.

Troubleshooting:

- **Palette does not show the command**: verify `<workspace>/.rustcode/extensions/<name>/package.json`, valid JSON and an `engines.rustcode` compatible with `0.1.x`.
- **Task reports `unknown problem matcher` / `unknown named problem pattern`**: verify contribution `name` omits `$`, task references include `$`, pattern names match, inspect the startup/reload status for contribution errors and run `rustcode.reloadConfig`.
- **Task reports `problem matcher base cycle`**: break the cycle in `base`; cyclic definitions are isolated and other matchers remain available.
- **`failed to compile WASM extension`**: the entry is not valid WASM/WAT or imports APIs the host does not provide.
- **`rustcode_dispatch` / `rustcode_alloc` missing or invalid**: check exported names and exact signatures.
- **Fuel exhausted**: look for infinite loops or oversized work; split commands and bound inputs.
- **`fs_read` always fails**: check `permissions: ["fs.read"]`, use a workspace-relative path and ensure `dst_cap` is large enough.
- **`fs_write` returns a negative code**: check `permissions: ["fs.write"]`, use a workspace-relative path, ensure the parent exists and the target is not a directory/symlink, and keep the payload within 1 MiB and the cumulative budget.

## 9. Next steps

1. Add remaining activation events (`onUri`, `onFileSystem`, webview/custom editor, …) and asynchronous events/cross-command queues (isolated extension-host process with hard cancellation/wall-clock timeout/restart, core plus view/debug activation gating, background UI command workers, persistent instances and global/workspace-scoped persistent key/value state are implemented).
2. Expose least-privilege `process.spawn` and `net` APIs with per-call authorization, and build workspace-edit operations on top of atomic `fs.write`.
3. Ship `rustcode-extension-api`, Rust guest SDK, `.wasm` build templates and samples.
4. Add a VS Code API-compatible subset for `window`, `workspace`, `commands` and events.
5. Add further language/model contribution points plus packaging/update and signature verification (keybindings, menus, configuration and basic status bar items are implemented).
