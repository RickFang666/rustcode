# 官方 VSCode 参考仓库

**简体中文** | [English](./en/vscode-reference.md)


## 本地位置与版本

- 路径：`D:\ep-work\reference\vscode`
- 上游：`https://github.com/microsoft/vscode.git`
- 分支：`main`（浅克隆 `--depth 1 --single-branch`）
- 固定提交：`5752945b2d8eb4caadb1b01aa3dfd02858643701`
- 提交日期：2026-12-21
- 提交标题：`build: update the distro pin (#354462)`
- 工作树：干净（`git status --porcelain` 为空）

该仓库位于 RustCode 工作区之外，不纳入 RustCode Git 历史，也不参与 Cargo 构建。

## 克隆与更新

```powershell
# 可选：跳过 VSCode 的 LFS 大文件，仅保留源码参考
$env:GIT_LFS_SKIP_SMUDGE = '1'
git clone --depth 1 --single-branch --branch main https://github.com/microsoft/vscode.git D:\ep-work\reference\vscode

# 更新
$env:GIT_LFS_SKIP_SMUDGE = '1'
git -C D:\ep-work\reference\vscode fetch --depth 1 origin main
git -C D:\ep-work\reference\vscode reset --hard origin/main
```

本机克隆时两个 LFS 对象未下载，已设置 `lfs.fetchexclude='*'` 并通过 `git restore --source=HEAD --worktree --staged :/` 完成源码检出；源码、布局、命令与交互文件均完整，LFS 大文件不是当前参考所需。

## 使用边界

1. **可以借鉴**：MIT 许可下的交互逻辑、命令 ID、工作台布局、配置格式、菜单结构与状态管理思路。
2. **独立实现**：RustCode 使用 Rust、egui 和自研 crate 重新实现，不直接复制 TypeScript 实现。
3. **资产许可**：Codicons 单独来自 `@vscode/codicons` 并保留原许可证与声明；不使用 Microsoft 产品 Logo、商标或受品牌条款限制的素材。
4. **提交源码**：不把 VSCode 源码或构建产物复制进 RustCode 仓库。
5. **更新记录**：每次依据新版本做重要 UI/交互调整时，在本文件记录新的提交哈希与日期。

## 当前参考重点

- `src/vs/workbench/`：工作台布局、活动栏、侧边栏、编辑器组、面板与状态栏。
- `src/vs/editor/`：编辑交互、查找、建议、代码动作、格式化与导航；`common/languages/languageConfigurationRegistry.ts`、`supports/onEnter.ts`、`supports/characterPair.ts` 用于核对语言配置合并与编辑语义。
- `src/vs/workbench/contrib/tasks/`：`tasks.json` 与任务执行表现。
- `src/vs/workbench/contrib/terminal/`：终端面板与多实例交互。
- `src/vs/workbench/contrib/scm/`：源代码管理与分支选择交互。
- `extensions/*/language-configuration.json`：内置语言默认注释、括号、配对、词模式、缩进与回车规则的参考来源（经 Rust 安全子集适配并在 `THIRD_PARTY_NOTICES.md` 归属）。
- `src/vs/platform/languagePacks/`：后续本地化词条组织方式参考。
