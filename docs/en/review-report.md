# Review Report (Current Summary)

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

- Large-file editing still performs full parse/Outline refresh on edits; incremental work is a Phase D priority.
- WorkspaceEdit file creation/deletion/rename operations are not yet parsed; only text edits are applied.
- Multi-file disk writes are prepared up front but are not a transactional filesystem rename; a mid-write I/O failure can leave earlier files updated.
- Multi-instance terminal tabs and direct keyboard input are wired; selection/copy and link detection are still pending.
- Extension sandbox, DAP and Remote execution still need threat modeling before implementation.
- External-change detection relies on mtime + size; same-size/same-timestamp rewrites can be missed, and side-by-side diff is not yet available.
- Git Pull intentionally uses `--ff-only`; divergent/conflicting branches produce an error until a dedicated merge/conflict workflow exists.
- No formal performance comparison or security audit has been performed.

## Verification baseline

Every feature commit is expected to pass formatting, Clippy with GUI + tree-sitter features, workspace tests, and relevant real-process smokes (`rust_analyzer_smoke`, `advanced_lsp_smoke`, PTY/task tests).
