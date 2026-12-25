//! egui/eframe 图形后端（M1）。
//!
//! 设计目标：
//! - 只做「视图 + 输入」，所有文本操作都走 `rc-core` 的事务与历史；
//! - 复用 `rc-ui::EditorView` 的行渲染结果，UI 后端可替换；
//! - 只渲染可见行（`ScrollArea::show_rows` 虚拟化）。
//!
//! 说明：GPUI 0.3.0 的 crates.io 发布包缺少 `gpui_platform` 依赖
//! （原始清单里是 path 依赖，发布时被剥离），因此 M1 先用 egui 实现，
//! `rc-ui` 的抽象保持不变，后续可平滑替换为 GPUI。

#![cfg_attr(not(feature = "gui"), allow(unused_crate_dependencies))]

// Keep the syntax dependency referenced in CLI-only builds where GUI code is excluded.
#[cfg(not(feature = "gui"))]
use rc_syntax as _;

#[cfg(feature = "gui")]
pub mod app;

#[cfg(feature = "gui")]
pub mod blame;

#[cfg(feature = "gui")]
mod brackets;

pub mod codicons;

#[cfg(feature = "gui")]
pub mod debug;
#[cfg(feature = "gui")]
pub mod document;
#[cfg(feature = "gui")]
mod enter_rules;
#[cfg(feature = "gui")]
pub mod explorer;
#[cfg(feature = "gui")]
pub mod file_monitor;
#[cfg(feature = "gui")]
pub mod find;

#[cfg(feature = "gui")]
pub mod folding;
#[cfg(feature = "gui")]
pub mod layout;
#[cfg(feature = "gui")]
mod line_ops;

#[cfg(feature = "gui")]
pub mod lsp_client;
#[cfg(feature = "gui")]
pub mod minimap;
#[cfg(feature = "gui")]
pub mod panels;
#[cfg(feature = "gui")]
pub mod quick_diff;
#[cfg(feature = "gui")]
pub mod recent;
#[cfg(feature = "gui")]
pub mod settings_ui;
#[cfg(feature = "gui")]
pub mod snippet;
#[cfg(feature = "gui")]
pub mod snippet_catalog;
#[cfg(feature = "gui")]
pub mod tabs;
#[cfg(feature = "gui")]
pub mod terminals;
#[cfg(feature = "gui")]
pub mod workspace;
#[cfg(feature = "gui")]
pub mod workspace_search;
#[cfg(feature = "gui")]
pub mod workspace_symbols;

#[cfg(feature = "gui")]
pub use find::FindReplaceState;

#[cfg(feature = "gui")]
pub use app::{run, run_interactive_benchmarks, run_interactive_benchmarks_with_mode};

/// 无 GUI 特性时的占位启动函数：给出清晰的错误信息而不是编译失败。
#[cfg(not(feature = "gui"))]
pub fn run(_path: std::path::PathBuf) -> Result<(), String> {
    Err(
        "this build was compiled without the `gui` feature; rebuild with --features rc-ui-egui/gui"
            .into(),
    )
}
