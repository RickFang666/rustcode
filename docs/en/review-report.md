# Review Report (Current Summary)

**English** | [简体中文](../审查报告.md)

> Historical review snapshots live in the Chinese `docs/审查报告.md`; this page tracks the concerns that remain relevant after the recent implementation passes.

## Correctness invariants

- All text changes go through `rc-core` transactions so undo/redo uses pre-edit offsets.
- Original file encoding (UTF-8 BOM, UTF-16 LE/BE) must survive load/save; read errors never overwrite the original file.
- Multi-file LSP workspace edits are prepared before touching the active buffer and abort when another dirty tab would be overwritten.
- Request responses are checked against document versions; cancelled or timed-out responses are dropped.
- Task termination targets the process tree, not only the shell wrapper.
- Terminal UTF-8 decoding is incremental so multi-byte characters split across PTY reads remain valid.
- Git checkout requires all editor tabs to be clean before reloading content from the target branch.

## Remaining risks

- Single edits now reuse tree-sitter trees and splice changed byte-highlight ranges, but multi-edit transactions, open/reload and initial large-file parsing still run a full parse; lazy viewport-only extraction and cancellable large-file scanning remain open.
- WorkspaceEdit file creation/deletion/rename operations are not yet parsed; only text edits are applied.
- Multi-file disk writes are prepared up front but are not a transactional filesystem rename; a mid-write I/O failure can leave earlier files updated.
- Terminal multi-tab input, selection/copy, search, OSC 8 links, soft-wrapped cross-row URL/file/OSC 8 links with unified underlines and validated `mailto:` are implemented; additional URI schemes and a remote-link policy remain open.
- The WASM extension sandbox and DAP/debugpy paths are implemented but need independent threat modeling; extensions still execute in-process rather than in a separate host process, and Remote execution is not implemented.
- External-change detection relies on mtime + size; same-size/same-timestamp rewrites can be missed, and side-by-side diff is not yet available.
- Git Pull intentionally remains `--ff-only`; in-editor conflict resolution exists, but a dedicated three-way merge editor and non-fast-forward Pull flow are still pending.
- A pinned startup/memory comparison and a CPU-side incremental-syntax A/B benchmark are published, but real desktop presentation, cross-editor interaction and long-session comparisons remain pending; no independent security audit has been performed.

## Verification baseline

Every feature commit is expected to pass formatting, Clippy with GUI + tree-sitter features, workspace tests, and relevant real-process smokes (`rust_analyzer_smoke`, `advanced_lsp_smoke`, PTY/task tests).
