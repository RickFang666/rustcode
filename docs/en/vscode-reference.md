# VS Code Reference Checkout

**English** | [简体中文](../参考VSCode.md)

## Local location and revision

- Path: `D:\ep-work\reference\vscode`
- Upstream: `https://github.com/microsoft/vscode.git`
- Branch: `main` (shallow single-branch clone)
- Pinned commit: `5752945b2d8eb4caadb1b01aa3dfd02858643701`
- Commit date: 2026-12-21
- Subject: `build: update the distro pin (#354462)`
- Worktree: clean (`git status --porcelain` empty)

The checkout lives outside the RustCode repository, is not part of Cargo builds and is never pushed as RustCode source.

## Clone or update

```powershell
$env:GIT_LFS_SKIP_SMUDGE = '1'
git clone --depth 1 --single-branch --branch main https://github.com/microsoft/vscode.git D:\ep-work\reference\vscode

# Update later
$env:GIT_LFS_SKIP_SMUDGE = '1'
git -C D:\ep-work\reference\vscode fetch --depth 1 origin main
git -C D:\ep-work\reference\vscode reset --hard origin/main
```

Two LFS objects are intentionally skipped during checkout (`lfs.fetchexclude='*'`); all layout, editor, workbench and configuration source files needed for interaction reference are present.

## Usage boundaries

1. Use the checkout to study MIT-licensed interaction patterns, layout, command IDs and configuration formats.
2. Reimplement everything independently in Rust; do not copy TypeScript implementation files into RustCode.
3. Codicons are obtained from `@vscode/codicons` with their own license and attribution. Do not copy Microsoft trademarks, logos or brand assets.
4. Record every revision used for major UI/interaction changes in this document.
