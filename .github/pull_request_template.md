## Summary / 摘要

<!-- What user-visible problem does this solve? / 解决了什么可验证问题？ -->

## Verification / 验证

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy --workspace --all-targets --features rc-syntax/tree-sitter,rc-app/gui,rc-ui-egui/gui -- -D warnings`
- [ ] `cargo test --workspace --features rc-syntax/tree-sitter,rc-ui-egui/gui`
- [ ] Real-process smoke updated/run (LSP, PTY or task) when relevant
- [ ] Chinese/English docs or feature matrix updated when status changed
- [ ] No performance superiority claimed without benchmark data

## Screenshots / 截图

<!-- For UI changes, include before/after if possible. / UI 改动请尽量附前后对比。 -->

## Risks / 风险

<!-- Known limitations, follow-up work, or rollback notes. -->
