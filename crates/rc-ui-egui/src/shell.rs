//! VSCode Dark Modern 风格的工作台外壳。
//!
//! 只负责布局、配色与交互入口；文本事务、搜索、LSP 都调用父模块已有能力。
#![allow(deprecated)] // egui 0.38 的 Id::new 仍是稳定用法，替代 API 尚在调整

use super::*;
use crate::codicons;
use crate::minimap::{
    overview_y, MinimapConfig, MinimapShowSlider, MINIMAP_WIDTH, OVERVIEW_RULER_WIDTH,
};
use crate::panels::{collect_all_problems_from_sets, problem_counts};
use egui::text::LayoutJob;
use egui::{
    vec2, Align, Align2, Color32, CornerRadius, FontId, Layout, Margin, Order, RichText, Sense,
    Stroke, TextEdit, TextStyle,
};
use rc_dap::{ConsoleCategory, DebugSession, DebugState};
use rc_terminal::{Cell, TerminalColor};

const H_TITLE: f32 = 28.0;
const H_STATUS: f32 = 22.0;
const H_TAB: f32 = 35.0;
const H_BREADCRUMB: f32 = 24.0;
const W_ACTIVITY: f32 = 48.0;
const W_SIDEBAR: f32 = 280.0;
const H_ROW: f32 = 24.0;

#[derive(Debug, Clone)]
enum ExplorerContextAction {
    Copy(Vec<PathBuf>),
    Cut(Vec<PathBuf>),
    Paste,
    Duplicate(Vec<PathBuf>),
    CopyPath(PathBuf),
    CopyRelativePath(PathBuf),
    Rename(PathBuf),
    Delete(Vec<PathBuf>),
    NewFile(PathBuf),
    NewFolder(PathBuf),
    RevealActiveFile,
    RemoveRootFolder(PathBuf),
    ExtensionCommand {
        command: String,
        args: serde_json::Value,
    },
}

type TerminalRunStyle = (Color32, Option<Color32>, bool, bool);
type DebugFrameSnapshot = (u64, String, Option<(PathBuf, u32, u32)>);

fn icon_font(size: f32) -> FontId {
    FontId::new(size, egui::FontFamily::Name(codicons::FONT_FAMILY.into()))
}

fn icon_glyph(name: &str) -> String {
    codicons::glyph(name).unwrap_or('?').to_string()
}

fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb(
        ((hex >> 16) & 0xFF) as u8,
        ((hex >> 8) & 0xFF) as u8,
        (hex & 0xFF) as u8,
    )
}

fn bg_title() -> Color32 {
    rgb(0x181818)
}
fn bg_sidebar() -> Color32 {
    rgb(0x181818)
}
fn bg_editor() -> Color32 {
    rgb(0x1f1f1f)
}
fn bg_tab_inactive() -> Color32 {
    rgb(0x181818)
}
fn bg_border() -> Color32 {
    rgb(0x2b2b2b)
}
fn bg_hover() -> Color32 {
    rgb(0x2a2d2e)
}
fn bg_selected() -> Color32 {
    rgb(0x37373d)
}
fn bg_input() -> Color32 {
    rgb(0x3c3c3c)
}
fn bg_popup() -> Color32 {
    rgb(0x252526)
}
fn fg_primary() -> Color32 {
    rgb(0xcccccc)
}
fn fg_bright() -> Color32 {
    rgb(0xffffff)
}
fn fg_muted() -> Color32 {
    rgb(0x9d9d9d)
}
fn fg_icon() -> Color32 {
    rgb(0x858585)
}
fn accent() -> Color32 {
    rgb(0x0078d4)
}
fn accent_light() -> Color32 {
    rgb(0x75beff)
}
fn error_red() -> Color32 {
    rgb(0xf14c4c)
}
fn warning_orange() -> Color32 {
    rgb(0xcca700)
}

/// 设置 egui 的基础 Visuals 与字体层级，使其接近 VSCode Dark Modern。
pub(super) fn configure_style(ctx: &egui::Context) {
    configure_style_impl(ctx, true);
}

/// Configure the first frame without reading the large system CJK font from disk.
/// `install_deferred_cjk_font` is called after the first workbench frame.
pub(super) fn configure_startup_style(ctx: &egui::Context) {
    configure_style_impl(ctx, false);
}

pub(super) fn preload_cjk_font_async() -> std::sync::mpsc::Receiver<std::sync::Arc<egui::FontData>>
{
    let (sender, receiver) = std::sync::mpsc::channel();
    let _ = std::thread::Builder::new()
        .name("rustcode-font-preload".into())
        .spawn(move || {
            if let Some(font) = system_cjk_font() {
                let _ = sender.send(std::sync::Arc::clone(font));
            }
        });
    receiver
}

pub(super) fn install_cjk_font(ctx: &egui::Context, font: std::sync::Arc<egui::FontData>) {
    install_fonts(ctx, Some(font));
}

fn configure_style_impl(ctx: &egui::Context, include_cjk: bool) {
    // egui 0.38 keeps separate dark/light styles; force Dark before customizing.
    ctx.set_theme(egui::Theme::Dark);
    let cjk = if include_cjk {
        system_cjk_font().map(std::sync::Arc::clone)
    } else {
        None
    };
    install_fonts(ctx, cjk);

    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = bg_editor();
    visuals.window_fill = bg_popup();
    visuals.extreme_bg_color = bg_input();
    visuals.faint_bg_color = rgb(0x2a2d2e);
    visuals.window_stroke = Stroke::new(1.0, rgb(0x454545));
    visuals.window_corner_radius = CornerRadius::same(6);
    visuals.selection.bg_fill = rgb(0x264f78);
    visuals.selection.stroke = Stroke::new(1.0, accent_light());
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, fg_primary());
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, fg_primary());
    visuals.widgets.inactive.bg_fill = rgb(0x333333);
    visuals.widgets.inactive.weak_bg_fill = rgb(0x333333);
    visuals.widgets.hovered.bg_fill = rgb(0x3c3c3c);
    visuals.widgets.hovered.weak_bg_fill = rgb(0x3c3c3c);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, fg_bright());
    visuals.widgets.active.bg_fill = rgb(0x094771);
    visuals.widgets.active.weak_bg_fill = rgb(0x094771);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0, fg_bright());
    ctx.set_visuals(visuals);

    ctx.global_style_mut(|style| {
        style
            .text_styles
            .insert(TextStyle::Body, FontId::proportional(13.0));
        style
            .text_styles
            .insert(TextStyle::Button, FontId::proportional(13.0));
        style
            .text_styles
            .insert(TextStyle::Small, FontId::proportional(11.0));
        style
            .text_styles
            .insert(TextStyle::Monospace, FontId::monospace(13.0));
        style.spacing.item_spacing = vec2(6.0, 4.0);
        style.spacing.button_padding = vec2(6.0, 3.0);
    });
}

fn install_fonts(ctx: &egui::Context, cjk_font: Option<std::sync::Arc<egui::FontData>>) {
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        codicons::FONT_FAMILY.to_string(),
        std::sync::Arc::new(egui::FontData::from_static(codicons::FONT)),
    );
    fonts.families.insert(
        egui::FontFamily::Name(codicons::FONT_FAMILY.into()),
        vec![codicons::FONT_FAMILY.to_string()],
    );
    // Official Codicons do not include CJK glyphs. Install one system font as
    // a proportional/monospace fallback after the first frame to keep warm
    // startup off the large font-file read and atlas preparation path.
    if let Some(font) = cjk_font {
        let name = SYSTEM_CJK_FONT_NAME.to_string();
        fonts.font_data.insert(name.clone(), font);
        for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            let fallbacks = fonts.families.entry(family).or_default();
            if !fallbacks.contains(&name) {
                fallbacks.push(name.clone());
            }
        }
    }
    ctx.set_fonts(fonts);
}

const SYSTEM_CJK_FONT_NAME: &str = "system-cjk";

/// 从操作系统按平台候选顺序读取一份 CJK 字体，进程内只读一次并共享字节。
/// `RUSTCODE_UI_FONT` 可覆盖候选路径（自定义字体文件）。系统没有可用 CJK
/// 字体时返回 `None`，egui 仍使用内置拉丁字体回退。
fn system_cjk_font() -> Option<&'static std::sync::Arc<egui::FontData>> {
    use std::path::PathBuf;
    use std::sync::{Arc, OnceLock};
    static FONT: OnceLock<Option<Arc<egui::FontData>>> = OnceLock::new();
    FONT.get_or_init(|| {
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(path) = std::env::var_os("RUSTCODE_UI_FONT") {
            candidates.push(PathBuf::from(path));
        }
        #[cfg(target_os = "windows")]
        {
            let fonts_dir = std::env::var_os("WINDIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
                .join("Fonts");
            for name in [
                "msyh.ttc",
                "msyh.ttf",
                "simhei.ttf",
                "Deng.ttf",
                "simsun.ttc",
                "msjh.ttc",
            ] {
                candidates.push(fonts_dir.join(name));
            }
        }
        #[cfg(target_os = "macos")]
        {
            for path in [
                "/System/Library/Fonts/PingFang.ttc",
                "/System/Library/Fonts/Hiragino Sans GB.ttc",
                "/Library/Fonts/Arial Unicode.ttf",
            ] {
                candidates.push(PathBuf::from(path));
            }
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            for path in [
                "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
                "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
                "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
                "/usr/share/fonts/opentype/noto/NotoSansCJKsc-Regular.otf",
                "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
            ] {
                candidates.push(PathBuf::from(path));
            }
        }
        candidates.into_iter().find_map(|path| {
            std::fs::read(&path)
                .ok()
                .filter(|bytes| !bytes.is_empty())
                .map(|bytes| Arc::new(egui::FontData::from_owned(bytes)))
        })
    })
    .as_ref()
}

fn frame_fill(fill: Color32) -> egui::Frame {
    egui::Frame::NONE.fill(fill)
}

/// 工作台入口，每帧由 eframe 调用。
pub(super) fn render_workbench(app: &mut EditorApp, ui: &mut egui::Ui) {
    app.sync_active_folder_context();
    app.sync_extension_language_activation();
    app.sync_extension_view_activation();
    let ctx = ui.ctx().clone();
    let root_rect = ui.max_rect();
    if app.explorer_keyboard_active {
        let clicked_outside = ctx.input(|input| {
            input.pointer.any_click()
                && input.pointer.interact_pos().is_some_and(|pos| {
                    !app.explorer_tree_rect
                        .is_some_and(|rect| rect.contains(pos))
                })
        });
        if clicked_outside || !app.explorer_open || app.sidebar_view != SidebarView::Explorer {
            app.explorer_keyboard_active = false;
        }
    }
    app.file_monitor.attach_context(&ctx);
    app.lsp_config_monitor.attach_context(&ctx);
    app.config_monitor.attach_context(&ctx);
    app.poll_lsp();
    app.git_blame.poll();
    app.poll_git_commit();
    app.quick_diff.poll();
    app.poll_terminal();
    app.poll_tasks();
    app.poll_debug();
    app.poll_workspace_symbols();
    app.poll_external_changes();
    app.poll_lsp_config_changes();
    app.poll_config_changes();
    app.poll_outline_worker();
    app.flush_outline_refresh_if_due();
    app.flush_folding_refresh_if_due();
    if app.workspace_search.poll() {
        app.status = format!(
            "Workspace search finished: {} results",
            app.workspace_search.results.len()
        );
    }
    if app.git.poll() {
        app.status = format!("Git: {} changes", app.git.status.changes.len());
    }
    app.git_workspace.poll();
    app.poll_git_actions();
    app.poll_extension_command();
    let immediate_poll = app.any_lsp_busy()
        || app.workspace_search.searching
        || app.git.loading
        || app.git_workspace.loading
        || app.git.action_loading
        || app.extension_command_pending()
        || app.bottom_panel == Some(BottomPanelTab::Terminal)
        || !app.running_tasks.is_empty()
        || app.lsp_sync_due.is_some()
        || app.outline_refresh_due.is_some()
        || app.fold_refresh_due.is_some()
        || app.outline_worker_active()
        || app.workspace_symbols.needs_repaint()
        || app.git_blame.loading
        || app.git_commit_loading()
        || app.quick_diff.loading
        || app.debug.needs_poll();
    if immediate_poll {
        ctx.request_repaint_after(std::time::Duration::from_millis(40));
    } else if app.has_inactive_lsp() {
        // Inactive language servers keep indexing/diagnostics in the
        // background; a low-frequency poll avoids a permanent 25 Hz wakeup.
        ctx.request_repaint_after(std::time::Duration::from_millis(500));
    }

    let query_id = egui::Id::new("vscode-search-query");
    let replace_id = egui::Id::new("vscode-search-replace");
    let overlay_open = app.palette_open
        || app.find.visible
        || app.settings_ui.is_some()
        || app.file_prompt.is_some()
        || app.rename_prompt.is_some()
        || app.close_tab_prompt.is_some()
        || app.external_change_prompt.is_some()
        || app.external_compare.is_some()
        || app.git_stash_prompt.is_some()
        || app.task_input_prompt.is_some()
        || app.debug.breakpoint_editor.is_some()
        || app.debug.exception_condition_editor.is_some()
        || app.git_commit_view.is_some()
        || app.git_inline_peek.is_some()
        || app.conflict_compare.is_some()
        || app.merge_editor.is_some()
        || app.task_close_prompt.is_some()
        || app.terminal_scheme_prompt.is_some();
    let focused = ctx.memory(|m| m.focused());
    let search_focused = ctx.memory(|m| m.has_focus(query_id) || m.has_focus(replace_id));

    if overlay_open {
        app.overlay_was_open = true;
    } else if app.overlay_was_open || focused.is_none() {
        if !search_focused {
            ctx.memory_mut(|m| m.request_focus(editor_id()));
        }
        app.overlay_was_open = false;
    }

    if app.file_prompt.is_none()
        && app.rename_prompt.is_none()
        && app.close_tab_prompt.is_none()
        && app.external_change_prompt.is_none()
        && app.external_compare.is_none()
        && app.git_stash_prompt.is_none()
        && app.task_input_prompt.is_none()
        && app.debug.breakpoint_editor.is_none()
        && app.debug.exception_condition_editor.is_none()
        && app.git_commit_view.is_none()
        && app.git_inline_peek.is_none()
        && app.conflict_compare.is_none()
        && app.merge_editor.is_none()
        && app.task_close_prompt.is_none()
        && app.terminal_scheme_prompt.is_none()
        && app.settings_ui.is_none()
    {
        app.handle_input(&ctx);
        if app.lsp.resolve_selected_completion() {
            ctx.request_repaint_after(std::time::Duration::from_millis(40));
        }
    }

    let dropped_files: Vec<PathBuf> = ctx.input(|i| {
        i.raw
            .dropped_files
            .iter()
            .map(|file| file.path().to_path_buf())
            .collect()
    });
    for path in dropped_files.into_iter().take(16) {
        if path.is_file() {
            if path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("tmTheme"))
            {
                if let Err(error) = app.load_theme_file(&path) {
                    app.status = format!("Theme import failed: {error}");
                }
            } else {
                app.open_path(path);
            }
        }
    }

    ui.painter()
        .rect_filled(ui.max_rect(), CornerRadius::ZERO, rgb(0x181818));

    render_title_bar(app, ui, &ctx);
    render_status_bar(app, ui, &ctx);
    render_activity_bar(app, ui, &ctx);
    if app.explorer_open {
        render_sidebar(app, ui, &ctx);
    }
    if app.bottom_panel.is_some() {
        render_bottom_panel(app, ui, &ctx);
    }
    render_tabs(app, ui, &ctx);
    render_breadcrumb(app, ui);
    render_editor(app, ui, &ctx);
    render_conflict_bar(app, root_rect, &ctx);
    render_debug_toolbar(app, root_rect, &ctx);

    render_find_widget(app, &ctx);
    render_palette(app, &ctx);
    render_settings_window(app, &ctx);
    render_lsp_popups(app, &ctx);
    render_git_inline_peek(app, &ctx);
    render_git_diff_window(app, &ctx);
    render_git_commit_view(app, &ctx);
    render_conflict_compare_window(app, &ctx);
    render_merge_editor_window(app, &ctx);
    render_file_prompt(app, &ctx);
    render_rename_prompt(app, &ctx);
    render_close_tab_prompt(app, &ctx);
    render_external_compare_window(app, &ctx);
    render_external_change_prompt(app, &ctx);
    render_git_stash_prompt(app, &ctx);
    render_task_input_prompt(app, &ctx);
    render_task_close_prompt(app, &ctx);
    render_terminal_scheme_prompt(app, &ctx);
    render_breakpoint_editor(app, &ctx);
    render_exception_condition_editor(app, &ctx);
    app.poll_layout_persistence(&ctx);
}

fn render_title_bar(app: &mut EditorApp, ui: &mut egui::Ui, ctx: &egui::Context) {
    let mut action: Option<&'static str> = None;
    egui::Panel::top("vscode-titlebar")
        .exact_size(H_TITLE)
        .frame(frame_fill(bg_title()))
        .show_separator_line(false)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let title_rect = ui.max_rect();
            let drag_response = ui.interact(
                egui::Rect::from_min_max(
                    title_rect.left_top(),
                    egui::pos2(title_rect.right() - 138.0, title_rect.bottom()),
                ),
                egui::Id::new("vscode-titlebar-drag"),
                Sense::click_and_drag(),
            );
            if drag_response.drag_started() {
                ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }
            if drag_response.double_clicked() {
                let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
            }
            {
                let widgets = &mut ui.visuals_mut().widgets;
                widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
                widgets.inactive.bg_fill = Color32::TRANSPARENT;
                widgets.hovered.weak_bg_fill = bg_hover();
                widgets.hovered.bg_fill = bg_hover();
                widgets.active.weak_bg_fill = bg_selected();
            }
            ui.horizontal_centered(|ui| {
                ui.add_space(4.0);
                ui.menu_button(RichText::new("File").size(13.0).color(fg_primary()), |ui| {
                    menu_item(ui, "Save", "workbench.action.files.save", &mut action);
                    menu_item(ui, "Close Editor", "workbench.action.closeTab", &mut action);
                    ui.separator();
                    menu_item(
                        ui,
                        "Open Recent Workspace…",
                        "workbench.action.openRecent",
                        &mut action,
                    );
                    menu_item(
                        ui,
                        "Add Folder to Workspace…",
                        "workbench.action.addRootFolder",
                        &mut action,
                    );
                    menu_item(
                        ui,
                        "Remove Folder from Workspace",
                        "workbench.action.removeRootFolder",
                        &mut action,
                    );
                    ui.separator();
                    menu_item(ui, "Exit", "workbench.action.quit", &mut action);
                });
                ui.menu_button(RichText::new("Edit").size(13.0).color(fg_primary()), |ui| {
                    menu_item(ui, "Undo", "edit.undo", &mut action);
                    menu_item(ui, "Redo", "edit.redo", &mut action);
                    ui.separator();
                    menu_item(ui, "Find", "workbench.action.find", &mut action);
                    menu_item(ui, "Replace", "workbench.action.replace", &mut action);
                    menu_item(ui, "Find in Files", "workbench.action.search", &mut action);
                    menu_item(
                        ui,
                        "Replace in Files",
                        "workbench.action.globalReplace",
                        &mut action,
                    );
                });
                ui.menu_button(
                    RichText::new("Selection").size(13.0).color(fg_primary()),
                    |ui| {
                        menu_item(ui, "Select All", "edit.selectAll", &mut action);
                        menu_item(
                            ui,
                            "Add Next Occurrence",
                            "edit.addSelectionToNextFindMatch",
                            &mut action,
                        );
                    },
                );
                ui.menu_button(RichText::new("View").size(13.0).color(fg_primary()), |ui| {
                    menu_item(
                        ui,
                        "Command Palette…",
                        "workbench.action.showCommands",
                        &mut action,
                    );
                    menu_item(ui, "Quick Open…", "workbench.action.quickOpen", &mut action);
                    ui.separator();
                    menu_item(ui, "Explorer", "workbench.action.showExplorer", &mut action);
                    menu_item(
                        ui,
                        "Toggle Primary Side Bar",
                        "workbench.action.toggleSidebar",
                        &mut action,
                    );
                    menu_item(
                        ui,
                        "Show/Hide Line Numbers",
                        "view.toggleLineNumbers",
                        &mut action,
                    );
                    ui.separator();
                    menu_item(
                        ui,
                        "Problems",
                        "workbench.action.problems.focus",
                        &mut action,
                    );
                    menu_item(
                        ui,
                        "Output",
                        "workbench.action.output.toggleOutput",
                        &mut action,
                    );
                    menu_item(
                        ui,
                        "Terminal",
                        "workbench.action.terminal.toggle",
                        &mut action,
                    );
                });
                ui.menu_button(RichText::new("Go").size(13.0).color(fg_primary()), |ui| {
                    menu_item(
                        ui,
                        "Go to Symbol in File…",
                        "workbench.action.gotoSymbol",
                        &mut action,
                    );
                    menu_item(
                        ui,
                        "Go to Symbol in Workspace…",
                        "workbench.action.showAllSymbols",
                        &mut action,
                    );
                    menu_item(
                        ui,
                        "Go to Line/Column…",
                        "workbench.action.gotoLine",
                        &mut action,
                    );
                    ui.separator();
                    menu_item(
                        ui,
                        "Go to Definition",
                        "rustcode.lsp.definition",
                        &mut action,
                    );
                    menu_item(
                        ui,
                        "Find All References",
                        "editor.action.goToReferences",
                        &mut action,
                    );
                    menu_item(ui, "Rename Symbol", "editor.action.rename", &mut action);
                    menu_item(ui, "Quick Fix…", "editor.action.quickFix", &mut action);
                    ui.separator();
                    menu_item(
                        ui,
                        "Format Document",
                        "editor.action.formatDocument",
                        &mut action,
                    );
                    menu_item(ui, "Show Hover", "rustcode.lsp.hover", &mut action);
                    menu_item(
                        ui,
                        "Trigger Suggest",
                        "rustcode.lsp.completion",
                        &mut action,
                    );
                });
                ui.menu_button(RichText::new("Run").size(13.0).color(fg_primary()), |ui| {
                    menu_item(
                        ui,
                        "Run Build Task",
                        "workbench.action.tasks.build",
                        &mut action,
                    );
                    menu_item(
                        ui,
                        "Run Task…",
                        "workbench.action.tasks.runTask",
                        &mut action,
                    );
                    menu_item(
                        ui,
                        "Terminate Task",
                        "workbench.action.tasks.terminate",
                        &mut action,
                    );
                    ui.separator();
                    ui.add_enabled(
                        false,
                        egui::Button::new("Start Debugging (coming in Phase C)"),
                    );
                });
                ui.menu_button(
                    RichText::new("Terminal").size(13.0).color(fg_primary()),
                    |ui| {
                        menu_item(
                            ui,
                            "Toggle Integrated Terminal",
                            "workbench.action.terminal.toggle",
                            &mut action,
                        );
                        menu_item(
                            ui,
                            "New Terminal",
                            "workbench.action.terminal.new",
                            &mut action,
                        );
                    },
                );
                ui.menu_button(RichText::new("Help").size(13.0).color(fg_primary()), |ui| {
                    ui.label(
                        RichText::new("RustCode 0.1.0 · A code editor written in Rust").size(12.0),
                    );
                });
            });

            let title = format!("{} — RustCode", app.document.title());
            ui.painter().text(
                ui.max_rect().center(),
                Align2::CENTER_CENTER,
                title,
                FontId::proportional(12.0),
                fg_muted(),
            );
            // 自定义窗口按钮（无边框窗口）
            let controls = ui.max_rect();
            let close_rect = egui::Rect::from_min_max(
                egui::pos2(controls.right() - 46.0, controls.top()),
                controls.right_bottom(),
            );
            let max_rect = egui::Rect::from_min_max(
                egui::pos2(controls.right() - 92.0, controls.top()),
                egui::pos2(controls.right() - 46.0, controls.bottom()),
            );
            let min_rect = egui::Rect::from_min_max(
                egui::pos2(controls.right() - 138.0, controls.top()),
                egui::pos2(controls.right() - 92.0, controls.bottom()),
            );
            for (id, rect, icon, is_close) in [
                ("vscode-win-close", close_rect, "chrome-close", true),
                ("vscode-win-max", max_rect, "chrome-maximize", false),
                ("vscode-win-min", min_rect, "chrome-minimize", false),
            ] {
                let response = ui.interact(rect, egui::Id::new(id), Sense::click());
                if response.hovered() {
                    ui.painter().rect_filled(
                        rect,
                        CornerRadius::ZERO,
                        if is_close {
                            rgb(0xc42b1c)
                        } else {
                            rgb(0x2a2d2e)
                        },
                    );
                }
                ui.painter().text(
                    rect.center(),
                    Align2::CENTER_CENTER,
                    icon_glyph(icon),
                    icon_font(if is_close { 16.0 } else { 14.0 }),
                    if response.hovered() {
                        fg_bright()
                    } else {
                        fg_primary()
                    },
                );
                if response.clicked() {
                    match id {
                        "vscode-win-close" => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                        "vscode-win-max" => {
                            let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
                            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
                        }
                        _ => ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true)),
                    }
                }
            }
            ui.painter().hline(
                ui.max_rect().x_range(),
                ui.max_rect().bottom(),
                Stroke::new(1.0, bg_border()),
            );
        });
    if let Some(command) = action {
        app.execute_command(command, ctx);
    }
}

fn menu_item(
    ui: &mut egui::Ui,
    label: &str,
    command: &'static str,
    action: &mut Option<&'static str>,
) {
    if ui.button(label).clicked() {
        *action = Some(command);
        ui.close();
    }
}

fn render_status_bar(app: &mut EditorApp, ui: &mut egui::Ui, ctx: &egui::Context) {
    let mut branch_clicked = false;
    let mut column_mode_clicked = false;
    let mut sync_clicked = false;
    let mut debug_clicked = false;
    let mut blame_clicked = false;
    let mut status_bar_command: Option<(String, serde_json::Value)> = None;
    let status_items = app.extensions.status_bar_items();
    let (left_status_items, right_status_items): (Vec<_>, Vec<_>) = status_items
        .into_iter()
        .partition(|item| item.alignment == rc_ext::StatusBarAlignment::Left);
    #[cfg(test)]
    let mut extension_status_rects = Vec::new();
    egui::Panel::bottom("vscode-statusbar")
        .exact_size(H_STATUS)
        .frame(frame_fill(rgb(0x181818)))
        .show_separator_line(false)
        .show(ui, |ui| {
            let rect = ui.max_rect();
            ui.painter()
                .hline(rect.x_range(), rect.top(), Stroke::new(1.0, bg_border()));
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.horizontal_centered(|ui| {
                let (remote_rect, _) = ui.allocate_exact_size(vec2(26.0, H_STATUS), Sense::hover());
                ui.painter()
                    .rect_filled(remote_rect, CornerRadius::ZERO, accent());
                ui.painter().text(
                    remote_rect.center(),
                    Align2::CENTER_CENTER,
                    icon_glyph("remote"),
                    icon_font(13.0),
                    fg_bright(),
                );
                ui.add_space(8.0);
                let (dot_rect, _) = ui.allocate_exact_size(vec2(14.0, H_STATUS), Sense::hover());
                ui.painter().text(
                    dot_rect.center(),
                    Align2::CENTER_CENTER,
                    icon_glyph("circle-small-filled"),
                    icon_font(13.0),
                    accent_light(),
                );
                status_item(ui, &format!("LSP: {}", app.lsp.status));
                if app.column_selection_mode_enabled() {
                    ui.add_space(8.0);
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("Column Selection Mode")
                                    .font(FontId::proportional(11.0))
                                    .color(accent_light()),
                            )
                            .frame(false),
                        )
                        .on_hover_text("Toggle Column Selection Mode")
                        .clicked()
                    {
                        column_mode_clicked = true;
                    }
                    ui.add_space(8.0);
                }
                if app.debug.session().is_some() {
                    let color = match app.debug.state() {
                        Some(DebugState::Stopped { reason, .. }) if reason == "exception" => {
                            error_red()
                        }
                        Some(DebugState::Stopped { .. }) => warning_orange(),
                        Some(DebugState::Running) => accent_light(),
                        Some(DebugState::Failed(_)) => error_red(),
                        _ => fg_primary(),
                    };
                    let label = format!("{} {}", icon_glyph("debug-alt"), app.debug.state_label());
                    ui.add_space(8.0);
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(label)
                                    .font(FontId::proportional(11.0))
                                    .color(color),
                            )
                            .frame(false),
                        )
                        .on_hover_text("Show Run and Debug View")
                        .clicked()
                    {
                        debug_clicked = true;
                    }
                    ui.add_space(8.0);
                }
                if let Some(branch) = app.git.status.branch.as_deref() {
                    ui.add_space(8.0);
                    let clicked = ui
                        .add(
                            egui::Button::new(
                                RichText::new(format!(
                                    "{}  {}",
                                    icon_glyph("source-control"),
                                    branch
                                ))
                                .font(FontId::proportional(11.0))
                                .color(fg_primary()),
                            )
                            .frame(false),
                        )
                        .on_hover_text("Switch Git Branch")
                        .clicked();
                    if clicked {
                        branch_clicked = true;
                    }
                    ui.add_space(8.0);
                }
                if app.git.status.sync.upstream.is_some() {
                    let sync = &app.git.status.sync;
                    let label = if sync.ahead == 0 && sync.behind == 0 {
                        format!("{} is up to date", icon_glyph("sync"))
                    } else {
                        format!("{} ↑{} ↓{}", icon_glyph("sync"), sync.ahead, sync.behind)
                    };
                    let clicked = ui
                        .add(
                            egui::Button::new(
                                RichText::new(label)
                                    .font(FontId::proportional(11.0))
                                    .color(fg_primary()),
                            )
                            .frame(false),
                        )
                        .on_hover_text(format!(
                            "Sync {} (pull, then push)",
                            sync.upstream.as_deref().unwrap_or("upstream")
                        ))
                        .clicked();
                    if clicked {
                        sync_clicked = true;
                    }
                    ui.add_space(8.0);
                }
                ui.add_space(10.0);
                let problems =
                    collect_all_problems_from_sets(app.lsp_diagnostic_sets(), &app.task_problems);
                let (errors, warnings) = problem_counts(&problems);
                ui.add_space(8.0);
                let error_clicked = ui
                    .add(
                        egui::Button::new(
                            RichText::new(format!("{} {}", icon_glyph("error"), errors))
                                .font(FontId::proportional(11.0))
                                .color(fg_primary()),
                        )
                        .frame(false),
                    )
                    .on_hover_text("Toggle Problems Panel (Ctrl+Shift+M)")
                    .clicked();
                if error_clicked {
                    app.toggle_problems_panel();
                }
                ui.add_space(8.0);
                let warning_clicked = ui
                    .add(
                        egui::Button::new(
                            RichText::new(format!("{} {}", icon_glyph("warning"), warnings))
                                .font(FontId::proportional(11.0))
                                .color(fg_primary()),
                        )
                        .frame(false),
                    )
                    .on_hover_text("Toggle Problems Panel (Ctrl+Shift+M)")
                    .clicked();
                if warning_clicked {
                    app.toggle_problems_panel();
                }
                for item in &left_status_items {
                    ui.add_space(8.0);
                    let response = extension_status_response(ui, item);
                    #[cfg(test)]
                    if let Some(command) = &item.command {
                        extension_status_rects.push((command.clone(), response.rect));
                    }
                    if response.clicked() {
                        if let Some(command) = &item.command {
                            status_bar_command = Some((
                                command.clone(),
                                item.args.clone().unwrap_or(serde_json::Value::Null),
                            ));
                        }
                    }
                }
                ui.add_space(10.0);
                ui.label(
                    RichText::new(if app.status.is_empty() {
                        "Ready"
                    } else {
                        &app.status
                    })
                    .size(11.0)
                    .color(fg_primary()),
                );

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(icon_glyph("bell"))
                            .font(icon_font(12.0))
                            .color(fg_primary()),
                    );
                    ui.add_space(10.0);
                    for item in &right_status_items {
                        let response = extension_status_response(ui, item);
                        #[cfg(test)]
                        if let Some(command) = &item.command {
                            extension_status_rects.push((command.clone(), response.rect));
                        }
                        if response.clicked() {
                            if let Some(command) = &item.command {
                                status_bar_command = Some((
                                    command.clone(),
                                    item.args.clone().unwrap_or(serde_json::Value::Null),
                                ));
                            }
                        }
                        ui.add_space(8.0);
                    }
                    let language_label = app.document_language_display_name();
                    status_item(ui, &language_label);
                    status_item(
                        ui,
                        if app.document.buffer.newline() == "\r\n" {
                            "CRLF"
                        } else {
                            "LF"
                        },
                    );
                    status_item(ui, "UTF-8");
                    let spaces = if app.settings.editor.insert_spaces.unwrap_or(true) {
                        "Spaces"
                    } else {
                        "Tab Size"
                    };
                    status_item(
                        ui,
                        &format!("{spaces}: {}", app.settings.editor.tab_size.unwrap_or(4)),
                    );
                    let blame_line = app.document.cursor.line + 1;
                    if let Some(label) = app
                        .git_blame
                        .status_label(blame_line, crate::blame::unix_now())
                    {
                        ui.add_space(8.0);
                        let tooltip = app
                            .git_blame
                            .tooltip(blame_line)
                            .unwrap_or_else(|| "Git Blame Information".into());
                        let clicked = ui
                            .add(
                                egui::Button::new(
                                    RichText::new(format!(
                                        "{} {}",
                                        icon_glyph("git-commit"),
                                        label
                                    ))
                                    .font(FontId::proportional(11.0))
                                    .color(fg_primary()),
                                )
                                .frame(false),
                            )
                            .on_hover_text(tooltip)
                            .clicked();
                        if clicked {
                            blame_clicked = true;
                        }
                        ui.add_space(8.0);
                    }
                    ui.add_space(8.0);
                    let dirty = if app.document.dirty { " ●" } else { "" };
                    status_item(
                        ui,
                        &format!(
                            "Ln {}, Col {}{}",
                            app.document.cursor.line + 1,
                            app.document.cursor.column + 1,
                            dirty
                        ),
                    );
                });
            });
        });
    if column_mode_clicked {
        app.execute_command("editor.action.toggleColumnSelection", ctx);
    }
    if branch_clicked {
        app.open_branch_palette();
    }
    if sync_clicked {
        app.run_git_remote_action(rc_git::GitRemoteAction::Sync);
    }
    if debug_clicked {
        app.explorer_open = true;
        app.sidebar_view = SidebarView::Debug;
        let active = app.document.path.clone();
        app.debug.reload(Some(&active));
    }
    if blame_clicked {
        app.open_blame_commit();
    }
    #[cfg(test)]
    {
        app.last_extension_status_rects = extension_status_rects;
    }
    if let Some((command, args)) = status_bar_command {
        app.execute_command_with_args(&command, args, ctx);
    }
}

fn format_extension_status_text(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("$(") {
        output.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find(')') else {
            output.push_str(&rest[start..]);
            return output;
        };
        let name = &after[..end];
        if let Some(glyph) = codicons::glyph(name) {
            output.push(glyph);
        } else {
            output.push_str("$(");
            output.push_str(name);
            output.push(')');
        }
        rest = &after[end + 1..];
    }
    output.push_str(rest);
    output
}

fn extension_status_response(ui: &mut egui::Ui, item: &rc_ext::StatusBarItem) -> egui::Response {
    let label = RichText::new(format_extension_status_text(&item.text))
        .size(11.0)
        .color(fg_primary());
    let response = if item.command.is_some() {
        ui.add(egui::Button::new(label).frame(false))
    } else {
        ui.label(label)
    };
    if let Some(tooltip) = item.tooltip.as_deref() {
        response.on_hover_text(tooltip)
    } else {
        response
    }
}

fn status_item(ui: &mut egui::Ui, text: &str) {
    ui.add_space(8.0);
    ui.label(RichText::new(text).size(11.0).color(fg_primary()));
    ui.add_space(8.0);
}

fn render_activity_bar(app: &mut EditorApp, ui: &mut egui::Ui, ctx: &egui::Context) {
    let mut activate: Option<SidebarView> = None;
    let mut toggle_settings = false;
    egui::Panel::left("vscode-activitybar")
        .exact_size(W_ACTIVITY)
        .resizable(false)
        .frame(frame_fill(bg_title()))
        .show_separator_line(false)
        .show(ui, |ui| {
            let rect = ui.max_rect();
            ui.painter()
                .vline(rect.right(), rect.y_range(), Stroke::new(1.0, bg_border()));
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            let explorer_active = app.explorer_open && app.sidebar_view == SidebarView::Explorer;
            if activity_button(ui, "files", explorer_active, "Explorer (Ctrl+Shift+E)").clicked() {
                activate = Some(SidebarView::Explorer);
            }
            let search_active = app.explorer_open && app.sidebar_view == SidebarView::Search;
            if activity_button(ui, "search", search_active, "Search (Ctrl+Shift+F)").clicked() {
                app.open_workspace_search(false);
            }
            let scm_active = app.explorer_open && app.sidebar_view == SidebarView::SourceControl;
            if activity_button(ui, "source-control", scm_active, "Source Control").clicked() {
                app.open_source_control();
            }
            let debug_active = app.explorer_open && app.sidebar_view == SidebarView::Debug;
            if activity_button(
                ui,
                "run-all",
                debug_active,
                "Run and Debug (Ctrl+Shift+D, F5)",
            )
            .clicked()
            {
                if debug_active {
                    app.explorer_open = false;
                } else {
                    activate = Some(SidebarView::Debug);
                }
            }
            activity_button(ui, "extensions", false, "Extensions (coming in Phase C)");

            let remaining = ui.available_height();
            if remaining > 96.0 {
                ui.add_space(remaining - 96.0);
            }
            if activity_button(ui, "account", false, "Accounts").clicked() {
                app.status = "RustCode Local".into();
            }
            if activity_button(ui, "settings-gear", false, "Manage Settings").clicked() {
                toggle_settings = true;
            }
        });
    if let Some(view) = activate {
        app.explorer_open = true;
        app.sidebar_view = view;
        if view == SidebarView::Search {
            app.workspace_search.request_focus = true;
        } else if view == SidebarView::Debug {
            app.debug.reload(Some(&app.document.path));
        }
    }
    if toggle_settings {
        app.open_palette(PaletteMode::Commands);
        app.palette_query = "Settings".into();
    }
    let _ = ctx;
}

fn activity_button(
    ui: &mut egui::Ui,
    icon_name: &str,
    active: bool,
    tooltip: &str,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(vec2(W_ACTIVITY, 48.0), Sense::click());
    if active {
        ui.painter()
            .rect_filled(rect, CornerRadius::ZERO, rgb(0x1f1f1f));
        let stripe = egui::Rect::from_min_size(rect.left_top(), vec2(2.0, rect.height()));
        ui.painter()
            .rect_filled(stripe, CornerRadius::ZERO, accent());
    } else if response.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::ZERO, rgb(0x232323));
    }
    let color = if active {
        fg_bright()
    } else if response.hovered() {
        fg_primary()
    } else {
        fg_icon()
    };
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        icon_glyph(icon_name),
        icon_font(24.0),
        color,
    );
    response.on_hover_text(tooltip)
}

fn render_sidebar(app: &mut EditorApp, ui: &mut egui::Ui, ctx: &egui::Context) {
    match app.sidebar_view {
        SidebarView::Explorer => render_explorer(app, ui, ctx),
        SidebarView::Search => render_workspace_search(app, ui, ctx),
        SidebarView::SourceControl => render_source_control(app, ui, ctx),
        SidebarView::Debug => render_run_and_debug(app, ui, ctx),
    }
}

#[derive(Debug, Clone)]
enum DebugUiAction {
    SelectConfig(usize),
    SelectSession(usize),
    StartContinue,
    Pause,
    Stop,
    Restart,
    StepOver,
    StepInto,
    StepOut,
    OpenConfig,
    Reload,
    ToggleVariable(u64),
    SelectFrame(u64, Option<(PathBuf, u32, u32)>),
    SelectThread(u64),
    AddWatch,
    RemoveWatch(usize),
    ToggleBreakpoint(PathBuf, u32),
    EditBreakpoint(PathBuf, u32),
    ToggleExceptionFilter(String),
    EditExceptionFilter(String),
    OpenLocation(PathBuf, u32, u32),
}

fn render_run_and_debug(app: &mut EditorApp, ui: &mut egui::Ui, _ctx: &egui::Context) {
    let mut actions = Vec::new();
    egui::Panel::left("vscode-sidebar")
        .resizable(true)
        .default_size(300.0)
        .size_range(240.0..=560.0)
        .frame(frame_fill(bg_sidebar()))
        .show_separator_line(false)
        .show(ui, |ui| {
            let rect = ui.max_rect();
            ui.painter()
                .vline(rect.right(), rect.y_range(), Stroke::new(1.0, bg_border()));
            render_debug_controls(ui, &mut app.debug, &mut actions);
            ui.separator();
            render_debug_exception_banner(ui, &app.debug);
            egui::ScrollArea::vertical()
                .id_salt("vscode-run-debug-scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    render_debug_variables_section(ui, &mut app.debug, &mut actions);
                    render_debug_watch_section(ui, &mut app.debug, &mut actions);
                    render_debug_call_stack_section(ui, &mut app.debug, &mut actions);
                    render_debug_breakpoints_section(ui, &mut app.debug, &mut actions);
                    render_debug_exception_filters_section(ui, &mut app.debug, &mut actions);
                    if !app.debug.status.is_empty() {
                        ui.add_space(4.0);
                        ui.separator();
                        ui.horizontal_wrapped(|ui| {
                            ui.add_space(10.0);
                            ui.label(
                                RichText::new(&app.debug.status)
                                    .size(11.0)
                                    .color(fg_muted()),
                            );
                        });
                    }
                });
        });

    for action in actions {
        match action {
            DebugUiAction::SelectConfig(index) => {
                app.debug.select_configuration(index);
            }
            DebugUiAction::SelectSession(index) => {
                if app.debug.select_session(index) {
                    app.status = app.debug.status.clone();
                }
            }
            DebugUiAction::StartContinue => app.continue_or_start_debug(),
            DebugUiAction::Pause => app.pause_debug(),
            DebugUiAction::Stop => app.stop_debug(),
            DebugUiAction::Restart => app.restart_debug(),
            DebugUiAction::StepOver => app.step_over_debug(),
            DebugUiAction::StepInto => app.step_into_debug(),
            DebugUiAction::StepOut => app.step_out_debug(),
            DebugUiAction::OpenConfig => app.open_debug_configuration(),
            DebugUiAction::Reload => {
                let active = app.document.path.clone();
                app.debug.reload(Some(&active));
            }
            DebugUiAction::ToggleVariable(reference) => app.debug.toggle_variable(reference),
            DebugUiAction::SelectFrame(frame_id, location) => {
                if app.debug.select_frame(frame_id) {
                    if let Some((path, line, column)) = location {
                        app.open_debug_location(&DebugStopLocation { path, line, column });
                    }
                }
            }
            DebugUiAction::SelectThread(thread_id) => {
                app.debug.select_thread(thread_id);
            }
            DebugUiAction::AddWatch => {
                app.debug.add_watch_input();
            }
            DebugUiAction::RemoveWatch(index) => {
                app.debug.remove_watch(index);
            }
            DebugUiAction::ToggleBreakpoint(path, line) => {
                app.toggle_debug_breakpoint(path, line);
            }
            DebugUiAction::EditBreakpoint(path, line) => {
                app.debug.open_breakpoint_editor(&path, line);
            }
            DebugUiAction::ToggleExceptionFilter(filter) => {
                if let Some(enabled) = app.debug.toggle_exception_filter(&filter) {
                    app.debug.status = if enabled {
                        format!("Enabled exception breakpoint filter: {filter}")
                    } else {
                        format!("Disabled exception breakpoint filter: {filter}")
                    };
                    app.status = app.debug.status.clone();
                }
            }
            DebugUiAction::EditExceptionFilter(filter) => {
                if !app.debug.open_exception_condition_editor(&filter) {
                    app.status = app.debug.status.clone();
                }
            }
            DebugUiAction::OpenLocation(path, line, column) => {
                app.open_debug_location(&DebugStopLocation { path, line, column });
            }
        }
    }
}

fn render_debug_controls(
    ui: &mut egui::Ui,
    debug: &mut crate::debug::DebugManager,
    actions: &mut Vec<DebugUiAction>,
) {
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.add_space(16.0);
        ui.label(RichText::new("Run and Debug").size(11.0).color(fg_muted()));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add_space(8.0);
            if small_icon_button(ui, "refresh", "Reload launch.json").clicked() {
                actions.push(DebugUiAction::Reload);
            }
        });
    });
    ui.add_space(6.0);

    if let Some(error) = &debug.load_error {
        ui.horizontal_wrapped(|ui| {
            ui.add_space(12.0);
            ui.label(RichText::new(error).size(11.5).color(error_red()));
        });
        ui.add_space(4.0);
    }

    let config_names: Vec<String> = debug
        .configurations
        .iter()
        .map(|config| {
            if config.is_compound() {
                format!("{} (compound)", config.name)
            } else {
                config.name.clone()
            }
        })
        .collect();
    ui.horizontal(|ui| {
        ui.add_space(10.0);
        let play_enabled = !debug.is_active() || debug.is_stopped();
        let play_icon = if debug.is_stopped() {
            "debug-continue"
        } else {
            "debug-start"
        };
        let play_fill = if play_enabled {
            rgb(0x2ea043)
        } else {
            rgb(0x2d5d39)
        };
        let play = egui::Button::new(
            RichText::new(icon_glyph(play_icon))
                .font(icon_font(16.0))
                .color(if play_enabled {
                    fg_bright()
                } else {
                    fg_muted()
                }),
        )
        .fill(play_fill)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(3));
        let response = ui
            .add_enabled(play_enabled, play)
            .on_hover_text(if debug.is_stopped() {
                "Continue (F5)"
            } else {
                "Start Debugging (F5)"
            });
        if response.clicked() {
            actions.push(DebugUiAction::StartContinue);
        }

        let selected_label = config_names
            .get(debug.selected_config)
            .map(String::as_str)
            .unwrap_or("No debug configuration found");
        let combo_width = (ui.available_width() - 34.0).max(96.0);
        let mut selected = debug.selected_config;
        egui::ComboBox::from_id_salt("vscode-debug-config")
            .selected_text(RichText::new(selected_label).size(12.0).color(fg_primary()))
            .width(combo_width)
            .show_ui(ui, |ui| {
                for (index, name) in config_names.iter().enumerate() {
                    ui.selectable_value(&mut selected, index, name);
                }
            });
        if selected != debug.selected_config && selected < config_names.len() {
            actions.push(DebugUiAction::SelectConfig(selected));
        }
        if small_icon_button(ui, "gear", "Open launch.json").clicked() {
            actions.push(DebugUiAction::OpenConfig);
        }
    });

    if debug.session_count() > 1 {
        let session_names = debug.session_names();
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            ui.add_space(12.0);
            ui.label(RichText::new("Session").size(11.0).color(fg_muted()));
            let mut selected = 0usize;
            let selected_label = session_names
                .first()
                .map(String::as_str)
                .unwrap_or("Session");
            egui::ComboBox::from_id_salt("vscode-debug-session")
                .selected_text(RichText::new(selected_label).size(11.5).color(fg_primary()))
                .width((ui.available_width() - 18.0).max(96.0))
                .show_ui(ui, |ui| {
                    for (index, name) in session_names.iter().enumerate() {
                        ui.selectable_value(
                            &mut selected,
                            index,
                            format!("{name}{}", if index == 0 { " (current)" } else { "" }),
                        );
                    }
                });
            if selected > 0 && selected < session_names.len() {
                actions.push(DebugUiAction::SelectSession(selected));
            }
        });
        if let Some(compound) = debug.compound_name() {
            ui.horizontal_wrapped(|ui| {
                ui.add_space(16.0);
                ui.label(
                    RichText::new(format!("Compound configuration: {compound}"))
                        .size(10.5)
                        .color(fg_muted()),
                );
            });
        }
    }

    if debug.session().is_some() {
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            ui.add_space(12.0);
            let (dot_color, label) = match debug.state() {
                Some(DebugState::Starting | DebugState::Configuring) => {
                    (warning_orange(), "Starting")
                }
                Some(DebugState::Running) => (accent_light(), "Running"),
                Some(DebugState::Stopped { reason, .. }) if reason == "exception" => {
                    (error_red(), "Paused on Exception")
                }
                Some(DebugState::Stopped { .. }) => (warning_orange(), "Paused"),
                Some(DebugState::Terminated { .. }) => (fg_muted(), "Terminated"),
                Some(DebugState::Failed(_)) => (error_red(), "Failed"),
                None => (fg_muted(), "Not Debugging"),
            };
            ui.label(RichText::new("●").size(10.0).color(dot_color));
            let status_label = if debug.session_count() > 1 {
                format!(
                    "{label} · {}",
                    debug.active_session_name().unwrap_or("Debug Session")
                )
            } else {
                label.to_string()
            };
            ui.label(RichText::new(status_label).size(11.5).color(fg_primary()));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(6.0);
                if small_icon_button(ui, "debug-pause", "Pause (F6)").clicked()
                    && debug.is_running()
                {
                    actions.push(DebugUiAction::Pause);
                }
                if small_icon_button(ui, "debug-restart", "Restart (Ctrl+Shift+F5)").clicked()
                    && debug.is_active()
                {
                    actions.push(DebugUiAction::Restart);
                }
                let stop_tooltip = if debug.stops_all_on_stop() {
                    "Stop All Debug Sessions (Shift+F5)"
                } else if debug.session_count() > 1 {
                    "Stop Current Debug Session (Shift+F5)"
                } else {
                    "Stop (Shift+F5)"
                };
                if small_icon_button(ui, "debug-stop", stop_tooltip).clicked() && debug.is_active()
                {
                    actions.push(DebugUiAction::Stop);
                }
            });
        });
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            ui.add_space(12.0);
            let stopped = debug.is_stopped();
            for (icon, tooltip, action) in [
                (
                    "debug-step-over",
                    "Step Over (F10)",
                    DebugUiAction::StepOver,
                ),
                (
                    "debug-step-into",
                    "Step Into (F11)",
                    DebugUiAction::StepInto,
                ),
                (
                    "debug-step-out",
                    "Step Out (Shift+F11)",
                    DebugUiAction::StepOut,
                ),
            ] {
                let response = ui
                    .add_enabled_ui(stopped, |ui| small_icon_button(ui, icon, tooltip))
                    .inner;
                if response.clicked() {
                    actions.push(action);
                }
            }
        });
    } else if debug.configurations.is_empty() && debug.load_error.is_none() {
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.add_space(12.0);
            ui.label(
                RichText::new("No .vscode/launch.json or .rustcode/launch.json was found.")
                    .size(11.5)
                    .color(fg_muted()),
            );
        });
        ui.horizontal(|ui| {
            ui.add_space(12.0);
            if ui
                .add(egui::Button::new(
                    RichText::new("Create launch.json")
                        .size(11.5)
                        .color(fg_bright()),
                ))
                .clicked()
            {
                actions.push(DebugUiAction::OpenConfig);
            }
        });
    }
}

fn render_debug_exception_banner(ui: &mut egui::Ui, debug: &crate::debug::DebugManager) {
    let Some(summary) = debug.exception_summary() else {
        return;
    };
    ui.add_space(4.0);
    egui::Frame::NONE
        .fill(rgb(0x3a1d1d))
        .stroke(Stroke::new(1.0, rgb(0x8b2f2f)))
        .inner_margin(Margin::symmetric(10, 7))
        .show(ui, |ui| {
            ui.set_width((ui.available_width() - 20.0).max(180.0));
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(icon_glyph("error"))
                        .font(icon_font(13.0))
                        .color(error_red()),
                );
                ui.label(
                    RichText::new("Paused on Exception")
                        .size(12.0)
                        .strong()
                        .color(fg_bright()),
                );
                ui.label(RichText::new(summary).size(11.5).color(fg_primary()));
            });
        });
    ui.add_space(4.0);
}

fn render_debug_exception_filters_section(
    ui: &mut egui::Ui,
    debug: &mut crate::debug::DebugManager,
    actions: &mut Vec<DebugUiAction>,
) {
    let filters = debug.exception_breakpoint_filters().to_vec();
    if filters.is_empty() {
        return;
    }
    let enabled_count = filters
        .iter()
        .filter(|filter| debug.exception_filter_enabled(&filter.filter))
        .count();
    if debug_section_header(
        ui,
        "Exception Breakpoints",
        debug.exception_filters_open,
        Some(enabled_count),
    )
    .clicked()
    {
        debug.exception_filters_open = !debug.exception_filters_open;
    }
    if !debug.exception_filters_open {
        return;
    }
    ui.add_space(2.0);
    for filter in filters {
        let mut checked = debug.exception_filter_enabled(&filter.filter);
        let condition = debug
            .exception_filter_condition(&filter.filter)
            .map(str::to_string);
        let options_supported = debug.supports_exception_filter_options();
        ui.horizontal(|ui| {
            ui.add_space(16.0);
            let response = ui.checkbox(&mut checked, &filter.label);
            let response = if let Some(description) = &filter.description {
                response.on_hover_text(description)
            } else {
                response
            };
            if response.changed() {
                actions.push(DebugUiAction::ToggleExceptionFilter(filter.filter.clone()));
            }
            if filter.supports_condition {
                if let Some(condition) = condition.as_deref() {
                    ui.label(
                        RichText::new(format!("if {}", clip_ui_text(condition, 26)))
                            .size(10.5)
                            .color(accent_light()),
                    )
                    .on_hover_text(format!("Exception Breakpoint Condition: {condition}"));
                }
                let tooltip = if options_supported {
                    "Edit Exception Breakpoint Condition"
                } else {
                    "Edit Exception Breakpoint Condition (the adapter does not advertise supportsExceptionFilterOptions; the condition will not be sent in this session)"
                };
                if small_icon_button(ui, "edit", tooltip).clicked() {
                    actions.push(DebugUiAction::EditExceptionFilter(filter.filter.clone()));
                }
            }
        });
        ui.add_space(1.0);
    }
    ui.add_space(2.0);
}

fn debug_section_header(
    ui: &mut egui::Ui,
    title: &str,
    open: bool,
    count: Option<usize>,
) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width().max(220.0), 24.0), Sense::click());
    if response.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::ZERO, bg_hover());
    }
    ui.painter().text(
        egui::pos2(rect.left() + 9.0, rect.center().y),
        Align2::LEFT_CENTER,
        icon_glyph(if open {
            "chevron-down"
        } else {
            "chevron-right"
        }),
        icon_font(12.0),
        fg_muted(),
    );
    ui.painter().text(
        egui::pos2(rect.left() + 25.0, rect.center().y),
        Align2::LEFT_CENTER,
        title,
        FontId::proportional(12.0),
        fg_primary(),
    );
    if let Some(count) = count {
        ui.painter().text(
            egui::pos2(rect.right() - 10.0, rect.center().y),
            Align2::RIGHT_CENTER,
            count.to_string(),
            FontId::proportional(11.0),
            fg_muted(),
        );
    }
    response
}

fn clip_ui_text(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        text.to_string()
    } else {
        let mut clipped: String = text.chars().take(max_chars.saturating_sub(1)).collect();
        clipped.push('…');
        clipped
    }
}

fn render_debug_variables_section(
    ui: &mut egui::Ui,
    debug: &mut crate::debug::DebugManager,
    actions: &mut Vec<DebugUiAction>,
) {
    let scope_count = debug
        .session()
        .map(|session| session.scopes().len())
        .unwrap_or(0);
    if debug_section_header(ui, "Variables", debug.variables_open, Some(scope_count)).clicked() {
        debug.variables_open = !debug.variables_open;
    }
    if !debug.variables_open {
        return;
    }
    let Some(session) = debug.session.as_ref() else {
        debug_hint(ui, "Start debugging to inspect local variables and scopes");
        return;
    };
    if session.scopes().is_empty() {
        let hint = if session.is_stopped() {
            "Loading scopes…"
        } else {
            "Variables appear here while the program is paused"
        };
        debug_hint(ui, hint);
        return;
    }
    for scope in session.scopes() {
        let reference = scope.variables_reference;
        let expanded = reference > 0 && debug.expanded_variables.contains(&reference);
        let (rect, response) =
            ui.allocate_exact_size(vec2(ui.available_width().max(220.0), 22.0), Sense::click());
        if response.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::ZERO, bg_hover());
        }
        if reference > 0 {
            ui.painter().text(
                egui::pos2(rect.left() + 12.0, rect.center().y),
                Align2::LEFT_CENTER,
                icon_glyph(if expanded {
                    "chevron-down"
                } else {
                    "chevron-right"
                }),
                icon_font(11.0),
                fg_muted(),
            );
        }
        ui.painter().text(
            egui::pos2(rect.left() + 27.0, rect.center().y),
            Align2::LEFT_CENTER,
            clip_ui_text(&scope.name, 32),
            FontId::proportional(12.0),
            fg_primary(),
        );
        if reference > 0 && response.clicked() {
            actions.push(DebugUiAction::ToggleVariable(reference));
        }
        if expanded {
            let mut visited = std::collections::BTreeSet::new();
            visited.insert(reference);
            render_debug_variable_children(
                ui,
                session,
                reference,
                1,
                &debug.expanded_variables,
                &mut visited,
                actions,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_debug_variable_children(
    ui: &mut egui::Ui,
    session: &DebugSession,
    reference: u64,
    depth: usize,
    expanded: &std::collections::BTreeSet<u64>,
    visited: &mut std::collections::BTreeSet<u64>,
    actions: &mut Vec<DebugUiAction>,
) {
    let Some(variables) = session.variables().get(&reference) else {
        let (rect, _) =
            ui.allocate_exact_size(vec2(ui.available_width().max(220.0), 21.0), Sense::hover());
        ui.painter().with_clip_rect(rect).text(
            egui::pos2(rect.left() + 12.0 + depth as f32 * 13.0, rect.center().y),
            Align2::LEFT_CENTER,
            "Loading…",
            FontId::proportional(11.0),
            fg_muted(),
        );
        return;
    };
    for variable in variables {
        let (rect, response) =
            ui.allocate_exact_size(vec2(ui.available_width().max(220.0), 22.0), Sense::click());
        if response.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::ZERO, bg_hover());
        }
        let x = rect.left() + 10.0 + depth as f32 * 13.0;
        let has_children = variable.variables_reference > 0;
        let is_expanded = has_children && expanded.contains(&variable.variables_reference);
        if has_children {
            ui.painter().text(
                egui::pos2(x, rect.center().y),
                Align2::LEFT_CENTER,
                icon_glyph(if is_expanded {
                    "chevron-down"
                } else {
                    "chevron-right"
                }),
                icon_font(11.0),
                fg_muted(),
            );
        }
        ui.painter().with_clip_rect(rect).text(
            egui::pos2(x + 14.0, rect.center().y),
            Align2::LEFT_CENTER,
            clip_ui_text(&variable.name, 28),
            FontId::monospace(11.5),
            rgb(0x9cdcfe),
        );
        let value_x = (rect.left() + 148.0)
            .min(rect.right() - 108.0)
            .max(x + 96.0);
        ui.painter().with_clip_rect(rect).text(
            egui::pos2(value_x, rect.center().y),
            Align2::LEFT_CENTER,
            clip_ui_text(&variable.value, 42),
            FontId::monospace(11.5),
            rgb(0xce9178),
        );
        if let Some(type_name) = &variable.type_name {
            ui.painter().with_clip_rect(rect).text(
                egui::pos2(rect.right() - 8.0, rect.center().y),
                Align2::RIGHT_CENTER,
                clip_ui_text(type_name, 16),
                FontId::proportional(10.5),
                fg_muted(),
            );
        }
        if response
            .on_hover_text(format!("{} = {}", variable.name, variable.value))
            .clicked()
            && has_children
        {
            actions.push(DebugUiAction::ToggleVariable(variable.variables_reference));
        }
        if is_expanded && visited.insert(variable.variables_reference) {
            render_debug_variable_children(
                ui,
                session,
                variable.variables_reference,
                depth + 1,
                expanded,
                visited,
                actions,
            );
            visited.remove(&variable.variables_reference);
        }
    }
}

fn render_debug_watch_section(
    ui: &mut egui::Ui,
    debug: &mut crate::debug::DebugManager,
    actions: &mut Vec<DebugUiAction>,
) {
    if debug_section_header(ui, "Watch", debug.watch_open, Some(debug.watches.len())).clicked() {
        debug.watch_open = !debug.watch_open;
    }
    if !debug.watch_open {
        return;
    }
    for index in 0..debug.watches.len() {
        let expression = debug.watches[index].clone();
        let result = debug.watch_result(&expression).cloned();
        let (rect, response) =
            ui.allocate_exact_size(vec2(ui.available_width().max(220.0), 26.0), Sense::click());
        if response.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::ZERO, bg_hover());
        }
        ui.painter().with_clip_rect(rect).text(
            egui::pos2(rect.left() + 10.0, rect.center().y),
            Align2::LEFT_CENTER,
            clip_ui_text(&expression, 38),
            FontId::monospace(11.5),
            fg_primary(),
        );
        let (value, color) = match result {
            Some(entry) if entry.pending => ("Evaluating…".to_string(), fg_muted()),
            Some(entry) if entry.error.is_some() => (
                format!("Error: {}", entry.error.unwrap_or_default()),
                error_red(),
            ),
            Some(entry) => (
                entry.value.unwrap_or_else(|| "Undefined".into()),
                rgb(0xce9178),
            ),
            None => ("(not evaluated)".to_string(), fg_muted()),
        };
        let value_x = (rect.left() + (rect.width() * 0.42).max(105.0)).min(rect.right() - 82.0);
        ui.painter().with_clip_rect(rect).text(
            egui::pos2(value_x, rect.center().y),
            Align2::LEFT_CENTER,
            clip_ui_text(&value, 36),
            FontId::monospace(11.5),
            color,
        );
        ui.painter().text(
            egui::pos2(rect.right() - 13.0, rect.center().y),
            Align2::CENTER_CENTER,
            icon_glyph("close"),
            icon_font(11.0),
            if response.hovered() {
                fg_primary()
            } else {
                fg_muted()
            },
        );
        let remove_hit = response.clicked()
            && response
                .interact_pointer_pos()
                .is_some_and(|pos| pos.x >= rect.right() - 24.0);
        if remove_hit {
            actions.push(DebugUiAction::RemoveWatch(index));
        }
    }
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        ui.add_space(10.0);
        let enter = ui.input(|input| input.key_pressed(egui::Key::Enter));
        let width = (ui.available_width() - 30.0).max(90.0);
        let response = ui.add(
            TextEdit::singleline(&mut debug.watch_input)
                .id(egui::Id::new("vscode-debug-watch-input"))
                .desired_width(width)
                .margin(Margin::symmetric(6, 4))
                .background_color(bg_input())
                .text_color(fg_primary())
                .hint_text("Add Watch Expression"),
        );
        if enter && (response.has_focus() || response.lost_focus()) {
            actions.push(DebugUiAction::AddWatch);
        }
        if small_icon_button(ui, "add", "Add Watch Expression").clicked()
            && !debug.watch_input.trim().is_empty()
        {
            actions.push(DebugUiAction::AddWatch);
        }
    });
    ui.add_space(2.0);
}

fn debug_hint(ui: &mut egui::Ui, text: &str) {
    ui.horizontal_wrapped(|ui| {
        ui.add_space(16.0);
        ui.label(RichText::new(text).size(11.5).color(fg_muted()));
    });
    ui.add_space(2.0);
}

fn render_debug_call_stack_section(
    ui: &mut egui::Ui,
    debug: &mut crate::debug::DebugManager,
    actions: &mut Vec<DebugUiAction>,
) {
    let snapshot = debug.session().map(|session| {
        let threads: Vec<(u64, String)> = session
            .threads()
            .iter()
            .map(|thread| (thread.id, thread.name.clone()))
            .collect();
        let frames: Vec<DebugFrameSnapshot> = session
            .stack_frames()
            .iter()
            .map(|frame| {
                (
                    frame.id,
                    frame.name.clone(),
                    frame
                        .source_path
                        .as_ref()
                        .map(|path| (path.clone(), frame.line.max(1), frame.column.max(1))),
                )
            })
            .collect();
        (
            session.is_stopped(),
            session.selected_thread(),
            session.selected_frame(),
            threads,
            frames,
        )
    });
    let count = snapshot.as_ref().map(|state| state.4.len()).unwrap_or(0);
    if debug_section_header(ui, "Call Stack", debug.call_stack_open, Some(count)).clicked() {
        debug.call_stack_open = !debug.call_stack_open;
    }
    if !debug.call_stack_open {
        return;
    }
    let Some((stopped, selected_thread, selected_frame, threads, frames)) = snapshot else {
        debug_hint(ui, "Start debugging to inspect threads and call stacks");
        return;
    };
    if threads.len() > 1 {
        for (thread_id, name) in &threads {
            let active = selected_thread == Some(*thread_id);
            let (rect, response) =
                ui.allocate_exact_size(vec2(ui.available_width().max(220.0), 23.0), Sense::click());
            if active {
                ui.painter()
                    .rect_filled(rect, CornerRadius::ZERO, bg_selected());
            } else if response.hovered() {
                ui.painter()
                    .rect_filled(rect, CornerRadius::ZERO, bg_hover());
            }
            ui.painter().text(
                egui::pos2(rect.left() + 13.0, rect.center().y),
                Align2::LEFT_CENTER,
                icon_glyph(if active {
                    "circle-filled"
                } else {
                    "circle-outline"
                }),
                icon_font(10.0),
                if active { accent_light() } else { fg_muted() },
            );
            ui.painter().text(
                egui::pos2(rect.left() + 30.0, rect.center().y),
                Align2::LEFT_CENTER,
                clip_ui_text(name, 38),
                FontId::proportional(11.5),
                if active { fg_bright() } else { fg_primary() },
            );
            if response.clicked() {
                actions.push(DebugUiAction::SelectThread(*thread_id));
            }
        }
        ui.add_space(2.0);
    }
    if frames.is_empty() {
        debug_hint(
            ui,
            if stopped {
                "Loading call stack…"
            } else {
                "Call stack appears here while the program is paused"
            },
        );
        return;
    }
    for (frame_id, name, location) in frames {
        let active = selected_frame == Some(frame_id);
        let (rect, response) =
            ui.allocate_exact_size(vec2(ui.available_width().max(220.0), 34.0), Sense::click());
        if active {
            ui.painter()
                .rect_filled(rect, CornerRadius::ZERO, bg_selected());
        } else if response.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::ZERO, bg_hover());
        }
        ui.painter().text(
            egui::pos2(rect.left() + 14.0, rect.top() + 11.0),
            Align2::LEFT_CENTER,
            icon_glyph(if active {
                "debug-stackframe-focused"
            } else {
                "debug-stackframe"
            }),
            icon_font(13.0),
            if active {
                warning_orange()
            } else {
                accent_light()
            },
        );
        ui.painter().with_clip_rect(rect).text(
            egui::pos2(rect.left() + 32.0, rect.top() + 10.0),
            Align2::LEFT_CENTER,
            clip_ui_text(&name, 38),
            FontId::proportional(12.0),
            if active { fg_bright() } else { fg_primary() },
        );
        let location_text = location
            .as_ref()
            .map(|(path, line, _)| {
                format!(
                    "{}:{line}",
                    path.file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.display().to_string())
                )
            })
            .unwrap_or_else(|| "No source file".into());
        ui.painter().with_clip_rect(rect).text(
            egui::pos2(rect.left() + 32.0, rect.top() + 24.0),
            Align2::LEFT_CENTER,
            clip_ui_text(&location_text, 42),
            FontId::proportional(10.5),
            fg_muted(),
        );
        if response.clicked() {
            actions.push(DebugUiAction::SelectFrame(frame_id, location));
        }
    }
}

fn render_debug_breakpoints_section(
    ui: &mut egui::Ui,
    debug: &mut crate::debug::DebugManager,
    actions: &mut Vec<DebugUiAction>,
) {
    let entries = debug.active_breakpoints();
    if debug_section_header(
        ui,
        "Breakpoints",
        debug.breakpoints_open,
        Some(entries.len()),
    )
    .clicked()
    {
        debug.breakpoints_open = !debug.breakpoints_open;
    }
    if !debug.breakpoints_open {
        return;
    }
    if entries.is_empty() {
        debug_hint(ui, "Click the gutter or press F9 to add a breakpoint");
        return;
    }
    let workspace_root = debug.workspace_root().to_path_buf();
    let mut last_path: Option<PathBuf> = None;
    for (path, breakpoint) in entries {
        if last_path.as_ref() != Some(&path) {
            let (rect, _) =
                ui.allocate_exact_size(vec2(ui.available_width().max(220.0), 25.0), Sense::hover());
            ui.painter()
                .rect_filled(rect, CornerRadius::ZERO, rgb(0x202020));
            ui.painter().text(
                egui::pos2(rect.left() + 11.0, rect.center().y),
                Align2::LEFT_CENTER,
                icon_glyph("chevron-down"),
                icon_font(11.0),
                fg_muted(),
            );
            ui.painter().text(
                egui::pos2(rect.left() + 27.0, rect.center().y),
                Align2::LEFT_CENTER,
                icon_glyph("file"),
                icon_font(12.0),
                accent_light(),
            );
            let display = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            ui.painter().with_clip_rect(rect).text(
                egui::pos2(rect.left() + 43.0, rect.center().y),
                Align2::LEFT_CENTER,
                clip_ui_text(&display, 34),
                FontId::proportional(12.0),
                fg_bright(),
            );
            last_path = Some(path.clone());
        }
        let (rect, response) =
            ui.allocate_exact_size(vec2(ui.available_width().max(220.0), 25.0), Sense::click());
        if response.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::ZERO, bg_hover());
        }
        let icon = if breakpoint.condition.is_some() || breakpoint.log_message.is_some() {
            "debug-breakpoint-conditional"
        } else if breakpoint.verified == Some(false) {
            "debug-breakpoint-unverified"
        } else {
            "debug-breakpoint"
        };
        ui.painter().text(
            egui::pos2(rect.left() + 27.0, rect.center().y),
            Align2::CENTER_CENTER,
            icon_glyph(icon),
            icon_font(14.0),
            if breakpoint.verified == Some(false) {
                rgb(0x8a8a8a)
            } else {
                rgb(0xe51400)
            },
        );
        ui.painter().with_clip_rect(rect).text(
            egui::pos2(rect.left() + 43.0, rect.center().y),
            Align2::LEFT_CENTER,
            format!("Line {}", breakpoint.line),
            FontId::proportional(12.0),
            fg_primary(),
        );
        let detail = if let Some(log_message) = &breakpoint.log_message {
            Some(format!("Log: {log_message}"))
        } else if let Some(condition) = &breakpoint.condition {
            Some(format!("Condition: {condition}"))
        } else {
            breakpoint
                .hit_condition
                .as_ref()
                .map(|hit| format!("Hits: {hit}"))
        };
        if let Some(detail) = detail {
            ui.painter().with_clip_rect(rect).text(
                egui::pos2(rect.left() + 108.0, rect.center().y),
                Align2::LEFT_CENTER,
                clip_ui_text(&detail, 22),
                FontId::monospace(10.5),
                fg_muted(),
            );
        }
        let icon_color = if response.hovered() {
            fg_primary()
        } else {
            fg_muted()
        };
        ui.painter().text(
            egui::pos2(rect.right() - 36.0, rect.center().y),
            Align2::CENTER_CENTER,
            icon_glyph("edit"),
            icon_font(11.0),
            icon_color,
        );
        ui.painter().text(
            egui::pos2(rect.right() - 13.0, rect.center().y),
            Align2::CENTER_CENTER,
            icon_glyph("close"),
            icon_font(11.0),
            icon_color,
        );
        let pointer = response.interact_pointer_pos();
        let remove_hit =
            response.clicked() && pointer.is_some_and(|pos| pos.x >= rect.right() - 24.0);
        let edit_hit = response.clicked()
            && !remove_hit
            && pointer.is_some_and(|pos| pos.x >= rect.right() - 49.0);
        if remove_hit {
            actions.push(DebugUiAction::ToggleBreakpoint(
                path.clone(),
                breakpoint.line,
            ));
        } else if edit_hit {
            actions.push(DebugUiAction::EditBreakpoint(path.clone(), breakpoint.line));
        } else if response
            .on_hover_text(relative_display(&path, &workspace_root))
            .clicked()
        {
            actions.push(DebugUiAction::OpenLocation(path, breakpoint.line, 1));
        }
    }
    ui.add_space(2.0);
}

fn debug_toolbar_button(
    ui: &mut egui::Ui,
    icon: &str,
    tooltip: &str,
    enabled: bool,
    color: Color32,
) -> egui::Response {
    let button = egui::Button::new(
        RichText::new(icon_glyph(icon))
            .font(icon_font(16.0))
            .color(if enabled { color } else { fg_muted() }),
    )
    .frame(false);
    ui.add_enabled(enabled, button).on_hover_text(tooltip)
}

pub(super) fn render_conflict_bar(app: &mut EditorApp, screen: egui::Rect, ctx: &egui::Context) {
    let conflicts = app.active_file_conflicts();
    if conflicts.is_empty() {
        return;
    }
    let count = conflicts.len();
    let selected_index = app.active_conflict_index(&conflicts).unwrap_or(0);
    let selected = &conflicts[selected_index];
    let current_label = selected.ours_label.clone();
    let incoming_label = selected.theirs_label.clone();
    let mut choice: Option<(usize, rc_core::ConflictChoice)> = None;
    let mut compare: Option<usize> = None;
    let mut open_merge_editor = false;
    let mut navigate: Option<bool> = None;
    egui::Area::new(egui::Id::new("vscode-git-conflict-bar"))
        .order(Order::Foreground)
        .pivot(Align2::CENTER_TOP)
        .fixed_pos(egui::pos2(screen.center().x, screen.top() + 132.0))
        .show(ctx, |ui| {
            egui::Frame::NONE
                .fill(bg_popup())
                .stroke(Stroke::new(1.0, rgb(0x6b4b16)))
                .corner_radius(CornerRadius::same(5))
                .inner_margin(Margin::symmetric(8, 5))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        ui.label(
                            RichText::new(icon_glyph("warning"))
                                .font(icon_font(14.0))
                                .color(warning_orange()),
                        );
                        let progress = if count > 1 {
                            format!("Git Conflict · {}/{}", selected_index + 1, count)
                        } else {
                            format!("Git Conflict · {count}")
                        };
                        ui.label(RichText::new(progress).size(12.0).color(fg_bright()));
                        ui.add_space(4.0);
                        let button = |ui: &mut egui::Ui, text: &str| {
                            ui.add(
                                egui::Button::new(
                                    RichText::new(text).size(11.5).color(fg_primary()),
                                )
                                .fill(rgb(0x333333))
                                .stroke(Stroke::new(1.0, rgb(0x474747)))
                                .corner_radius(CornerRadius::same(3)),
                            )
                        };
                        if button(ui, "Accept Current")
                            .on_hover_text(format!(
                                "Keep the current branch content ({current_label})"
                            ))
                            .clicked()
                        {
                            choice = Some((selected_index, rc_core::ConflictChoice::Current));
                        }
                        if button(ui, "Accept Incoming")
                            .on_hover_text(format!(
                                "Keep the incoming branch content ({incoming_label})"
                            ))
                            .clicked()
                        {
                            choice = Some((selected_index, rc_core::ConflictChoice::Incoming));
                        }
                        if button(ui, "Accept Both")
                            .on_hover_text("Current content first, incoming content second")
                            .clicked()
                        {
                            choice = Some((selected_index, rc_core::ConflictChoice::Both));
                        }
                        if button(ui, "Compare")
                            .on_hover_text("Compare current and incoming content side by side")
                            .clicked()
                        {
                            compare = Some(selected_index);
                        }
                        if button(ui, "Merge Editor")
                            .on_hover_text(
                                "Open an editable three-way merge editor with a result pane",
                            )
                            .clicked()
                        {
                            open_merge_editor = true;
                        }
                        ui.separator();
                        let icon_button = |ui: &mut egui::Ui, icon: &str, tooltip: &str| {
                            ui.add(
                                egui::Button::new(
                                    RichText::new(icon_glyph(icon))
                                        .font(icon_font(14.0))
                                        .color(fg_primary()),
                                )
                                .fill(rgb(0x333333))
                                .stroke(Stroke::new(1.0, rgb(0x474747)))
                                .corner_radius(CornerRadius::same(3)),
                            )
                            .on_hover_text(tooltip)
                        };
                        if icon_button(ui, "chevron-up", "Previous Conflict").clicked() {
                            navigate = Some(false);
                        }
                        if icon_button(ui, "chevron-down", "Next Conflict").clicked() {
                            navigate = Some(true);
                        }
                    });
                });
        });
    if let Some((index, choice)) = choice {
        app.resolve_git_conflict_block(index, choice);
    } else if let Some(index) = compare {
        app.open_conflict_compare_at(index);
    } else if open_merge_editor {
        app.open_merge_editor();
    } else if let Some(forward) = navigate {
        if forward {
            app.goto_next_conflict();
        } else {
            app.goto_previous_conflict();
        }
    }
}

fn render_debug_toolbar(app: &mut EditorApp, screen: egui::Rect, ctx: &egui::Context) {
    if !app.debug.is_active() {
        return;
    }
    let stopped = app.debug.is_stopped();
    let running = app.debug.is_running();
    let mut action: Option<DebugUiAction> = None;
    egui::Area::new(egui::Id::new("vscode-debug-toolbar"))
        .order(Order::Foreground)
        .pivot(Align2::CENTER_TOP)
        .fixed_pos(egui::pos2(screen.center().x, screen.top() + 94.0))
        .show(ctx, |ui| {
            egui::Frame::NONE
                .fill(rgb(0x252526))
                .stroke(Stroke::new(1.0, rgb(0x454545)))
                .corner_radius(CornerRadius::same(5))
                .inner_margin(Margin::symmetric(5, 4))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        let (continue_icon, continue_tip) = ("debug-continue", "Continue (F5)");
                        if debug_toolbar_button(
                            ui,
                            continue_icon,
                            continue_tip,
                            stopped,
                            rgb(0x89d185),
                        )
                        .clicked()
                        {
                            action = Some(DebugUiAction::StartContinue);
                        }
                        if debug_toolbar_button(
                            ui,
                            "debug-pause",
                            "Pause (F6)",
                            running,
                            accent_light(),
                        )
                        .clicked()
                        {
                            action = Some(DebugUiAction::Pause);
                        }
                        if debug_toolbar_button(
                            ui,
                            "debug-step-over",
                            "Step Over (F10)",
                            stopped,
                            fg_primary(),
                        )
                        .clicked()
                        {
                            action = Some(DebugUiAction::StepOver);
                        }
                        if debug_toolbar_button(
                            ui,
                            "debug-step-into",
                            "Step Into (F11)",
                            stopped,
                            fg_primary(),
                        )
                        .clicked()
                        {
                            action = Some(DebugUiAction::StepInto);
                        }
                        if debug_toolbar_button(
                            ui,
                            "debug-step-out",
                            "Step Out (Shift+F11)",
                            stopped,
                            fg_primary(),
                        )
                        .clicked()
                        {
                            action = Some(DebugUiAction::StepOut);
                        }
                        ui.add_space(3.0);
                        if debug_toolbar_button(
                            ui,
                            "debug-stop",
                            "Stop (Shift+F5)",
                            true,
                            error_red(),
                        )
                        .clicked()
                        {
                            action = Some(DebugUiAction::Stop);
                        }
                    });
                });
        });
    match action {
        Some(DebugUiAction::StartContinue) => app.continue_or_start_debug(),
        Some(DebugUiAction::Pause) => app.pause_debug(),
        Some(DebugUiAction::Stop) => app.stop_debug(),
        Some(DebugUiAction::Restart) => app.restart_debug(),
        Some(DebugUiAction::StepOver) => app.step_over_debug(),
        Some(DebugUiAction::StepInto) => app.step_into_debug(),
        Some(DebugUiAction::StepOut) => app.step_out_debug(),
        _ => {}
    }
}

fn sidebar_header(ui: &mut egui::Ui, title: &str) -> bool {
    let mut refresh = false;
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.add_space(16.0);
        ui.label(RichText::new(title).size(11.0).color(fg_muted()));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add_space(8.0);
            if ui
                .add(
                    egui::Button::new(
                        RichText::new(icon_glyph("refresh"))
                            .font(icon_font(14.0))
                            .color(fg_primary()),
                    )
                    .frame(false),
                )
                .on_hover_text("Refresh")
                .clicked()
            {
                refresh = true;
            }
        });
    });
    ui.add_space(4.0);
    refresh
}

fn explorer_resource_menu_args(path: &Path, action_paths: &[PathBuf]) -> serde_json::Value {
    serde_json::json!({
        "scheme": "file",
        "path": path.to_string_lossy(),
        "fsPath": path.to_string_lossy(),
        "selectedPaths": action_paths
            .iter()
            .map(|selected| selected.to_string_lossy().into_owned())
            .collect::<Vec<_>>(),
    })
}

fn render_explorer_extension_entries(
    ui: &mut egui::Ui,
    entries: &[(String, String)],
    path: &Path,
    action_paths: &[PathBuf],
    actions: &mut Vec<ExplorerContextAction>,
) {
    if entries.is_empty() {
        return;
    }
    ui.separator();
    for (command, title) in entries {
        if ui.button(title).clicked() {
            actions.push(ExplorerContextAction::ExtensionCommand {
                command: command.clone(),
                args: explorer_resource_menu_args(path, action_paths),
            });
            ui.close();
        }
    }
}

fn render_explorer(app: &mut EditorApp, ui: &mut egui::Ui, ctx: &egui::Context) {
    let mut open_file: Option<(PathBuf, bool)> = None;
    let mut toggle_dir: Option<PathBuf> = None;
    let mut prompt_action: Option<FilePromptKind> = None;
    let mut refresh = false;
    let mut outline_goto: Option<usize> = None;
    let mut outline_toggle: Option<usize> = None;
    let mut outline_open_toggle = false;
    let mut row_actions: Vec<(PathBuf, bool, egui::Modifiers)> = Vec::new();
    let mut drag_start: Option<PathBuf> = None;
    let mut context_selection: Option<PathBuf> = None;
    let mut context_actions: Vec<ExplorerContextAction> = Vec::new();
    let mut row_rects: Vec<(PathBuf, bool, egui::Rect)> = Vec::new();
    let render_rows = app.explorer.rows();
    let visible_paths: Vec<PathBuf> = render_rows
        .iter()
        .filter(|row| !row.is_root)
        .map(|row| row.path.clone())
        .collect();
    let selected_before = app.explorer_selection.clone();
    let selected_paths_before = selected_before.paths_in_order(&visible_paths);
    let selected_count = selected_paths_before.len();
    let extension_file_menu = app.extension_explorer_menu_entries(true);
    let extension_folder_menu = app.extension_explorer_menu_entries(false);
    #[cfg(test)]
    let mut entry_rects = Vec::new();

    egui::Panel::left("vscode-sidebar")
        .resizable(true)
        .default_size(W_SIDEBAR)
        .size_range(180.0..=520.0)
        .frame(frame_fill(bg_sidebar()))
        .show_separator_line(false)
        .show(ui, |ui| {
            let rect = ui.max_rect();
            ui.painter()
                .vline(rect.right(), rect.y_range(), Stroke::new(1.0, bg_border()));
            refresh = sidebar_header(ui, "Explorer");
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                ui.spacing_mut().item_spacing.x = 2.0;
                if small_icon_button(ui, "new-file", "New File").clicked() {
                    prompt_action = Some(FilePromptKind::NewFile);
                }
                if small_icon_button(ui, "new-folder", "New Folder").clicked() {
                    prompt_action = Some(FilePromptKind::NewFolder);
                }
                let can_rename = selected_count == 1;
                if ui
                    .add_enabled(
                        can_rename,
                        egui::Button::new(
                            RichText::new(icon_glyph("rename"))
                                .font(icon_font(14.0))
                                .color(fg_primary()),
                        )
                        .frame(false),
                    )
                    .on_hover_text("Rename (F2)")
                    .clicked()
                {
                    if let Some(path) = selected_paths_before.first() {
                        prompt_action = Some(FilePromptKind::Rename(path.clone()));
                    }
                }
                let can_delete = selected_count > 0;
                let delete_hover = if selected_count > 1 {
                    format!("Delete Selected {selected_count} Items (Delete)")
                } else {
                    "Delete (Delete)".into()
                };
                if ui
                    .add_enabled(
                        can_delete,
                        egui::Button::new(
                            RichText::new(icon_glyph("trash"))
                                .font(icon_font(14.0))
                                .color(fg_primary()),
                        )
                        .frame(false),
                    )
                    .on_hover_text(delete_hover)
                    .clicked()
                    && can_delete
                {
                    prompt_action = Some(FilePromptKind::Delete(selected_paths_before.clone()));
                }
            });
            ui.add_space(2.0);
            let outline_height = if app.outline_open { 218.0 } else { 30.0 };
            let tree_height = (ui.available_height() - outline_height).max(100.0);
            let tree_rect =
                egui::Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), tree_height));
            app.explorer_tree_rect = Some(tree_rect);
            egui::ScrollArea::both()
                .id_salt("vscode-explorer-tree")
                .max_height(tree_height)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for row in &render_rows {
                        let sense = if row.is_root {
                            Sense::click()
                        } else {
                            Sense::click_and_drag()
                        };
                        let (rect, response) = ui.allocate_exact_size(
                            vec2(ui.available_width().max(260.0), H_ROW),
                            sense,
                        );
                        row_rects.push((row.path.clone(), row.is_dir, rect));
                        if row.is_root && row.path == app.workspace_root {
                            #[cfg(test)]
                            {
                                app.last_explorer_root_rect = Some(rect);
                            }
                        }
                        if app.pending_explorer_reveal.as_ref() == Some(&row.path) {
                            ui.scroll_to_rect(rect, Some(Align::Center));
                        }
                        #[cfg(test)]
                        if !row.is_root {
                            entry_rects.push((row.path.clone(), rect));
                        }

                        let pointer_pos = ui.input(|input| input.pointer.interact_pos());
                        let drop_target_here =
                            app.explorer_drag_paths.as_ref().is_some_and(|dragged| {
                                row.is_dir
                                    && pointer_pos.is_some_and(|pointer| rect.contains(pointer))
                                    && crate::explorer::can_drop_explorer_paths_across_roots(
                                        dragged,
                                        &row.path,
                                        &app.workspace_roots,
                                    )
                            });
                        if drop_target_here {
                            ui.painter()
                                .rect_filled(rect, CornerRadius::ZERO, bg_selected());
                            ui.painter().rect_filled(
                                egui::Rect::from_min_size(rect.min, vec2(2.0, rect.height())),
                                CornerRadius::ZERO,
                                accent_light(),
                            );
                        } else if !row.is_root {
                            let selected = app.explorer_selection.contains(&row.path)
                                || (app.explorer_selection.is_empty()
                                    && app.document.path == row.path);
                            if selected {
                                ui.painter()
                                    .rect_filled(rect, CornerRadius::ZERO, bg_selected());
                            } else if response.hovered() {
                                ui.painter()
                                    .rect_filled(rect, CornerRadius::ZERO, bg_hover());
                            }
                        } else if response.hovered() {
                            ui.painter()
                                .rect_filled(rect, CornerRadius::ZERO, bg_hover());
                        }

                        let x = rect.left() + 10.0 + row.depth as f32 * 12.0;
                        if row.is_root {
                            ui.painter().text(
                                egui::pos2(x, rect.center().y),
                                Align2::LEFT_CENTER,
                                icon_glyph("chevron-down"),
                                icon_font(14.0),
                                fg_muted(),
                            );
                            ui.painter().text(
                                egui::pos2(x + 20.0, rect.center().y),
                                Align2::LEFT_CENTER,
                                row.name.to_uppercase(),
                                FontId::proportional(12.0),
                                fg_primary(),
                            );
                            if response.secondary_clicked() {
                                context_selection = Some(row.path.clone());
                            }
                            let root_path = row.path.clone();
                            let paste_available = app.explorer_clipboard.is_some();
                            response.context_menu(|ui| {
                                ui.set_min_width(218.0);
                                if ui.button("New File").clicked() {
                                    context_actions
                                        .push(ExplorerContextAction::NewFile(root_path.clone()));
                                    ui.close();
                                }
                                if ui.button("New Folder").clicked() {
                                    context_actions
                                        .push(ExplorerContextAction::NewFolder(root_path.clone()));
                                    ui.close();
                                }
                                if ui
                                    .add_enabled(
                                        paste_available,
                                        egui::Button::new("Paste (Ctrl+V)"),
                                    )
                                    .clicked()
                                {
                                    context_actions.push(ExplorerContextAction::Paste);
                                    ui.close();
                                }
                                ui.separator();
                                if ui.button("Reveal Active File in Explorer").clicked() {
                                    context_actions.push(ExplorerContextAction::RevealActiveFile);
                                    ui.close();
                                }
                                if ui.button("Copy Workspace Path").clicked() {
                                    context_actions
                                        .push(ExplorerContextAction::CopyPath(root_path.clone()));
                                    ui.close();
                                }
                                if app.workspace_file.is_some() && app.explorer.root_count() > 1 {
                                    ui.separator();
                                    if ui.button("Remove Folder from Workspace").clicked() {
                                        context_actions.push(
                                            ExplorerContextAction::RemoveRootFolder(
                                                root_path.clone(),
                                            ),
                                        );
                                        ui.close();
                                    }
                                }
                                render_explorer_extension_entries(
                                    ui,
                                    &extension_folder_menu,
                                    &root_path,
                                    std::slice::from_ref(&root_path),
                                    &mut context_actions,
                                );
                            });
                            continue;
                        }

                        if row.is_dir {
                            let marker = if row.expanded {
                                "chevron-down"
                            } else {
                                "chevron-right"
                            };
                            ui.painter().text(
                                egui::pos2(x, rect.center().y),
                                Align2::LEFT_CENTER,
                                icon_glyph(marker),
                                icon_font(14.0),
                                fg_muted(),
                            );
                        }
                        let icon = if row.is_dir {
                            if row.expanded {
                                "folder-opened"
                            } else {
                                "folder"
                            }
                        } else {
                            "file"
                        };
                        ui.painter().text(
                            egui::pos2(x + 17.0, rect.center().y),
                            Align2::LEFT_CENTER,
                            icon_glyph(icon),
                            icon_font(14.0),
                            if row.is_dir {
                                accent_light()
                            } else {
                                fg_muted()
                            },
                        );
                        let selected = app.explorer_selection.contains(&row.path)
                            || (app.explorer_selection.is_empty() && app.document.path == row.path);
                        ui.painter().text(
                            egui::pos2(x + 36.0, rect.center().y),
                            Align2::LEFT_CENTER,
                            &row.name,
                            FontId::proportional(13.0),
                            if selected { fg_bright() } else { fg_primary() },
                        );
                        let response = if app.explorer_drag_paths.is_some() {
                            response
                        } else {
                            response.on_hover_text(app.workspace_relative_path(&row.path))
                        };
                        if response.secondary_clicked() {
                            context_selection = Some(row.path.clone());
                        }
                        if response.drag_started() {
                            drag_start = Some(row.path.clone());
                        }
                        let dragging = app.explorer_drag_paths.is_some() || drag_start.is_some();
                        let modifiers = ui.input(|input| input.modifiers);
                        if !dragging && response.double_clicked() {
                            row_actions.push((row.path.clone(), true, modifiers));
                        } else if !dragging && response.clicked() {
                            row_actions.push((row.path.clone(), false, modifiers));
                        }
                        if !dragging {
                            let action_paths = if app.explorer_selection.contains(&row.path) {
                                app.explorer_selection.paths_in_order(&visible_paths)
                            } else {
                                vec![row.path.clone()]
                            };
                            let can_rename = action_paths.len() == 1;
                            let can_delete = !action_paths.is_empty();
                            let paste_available = app.explorer_clipboard.is_some();
                            let delete_label = if action_paths.len() > 1 {
                                format!("Delete Selected {} Items (Delete)", action_paths.len())
                            } else {
                                "Delete (Delete)".to_string()
                            };
                            let path = row.path.clone();
                            response.context_menu(|ui| {
                                ui.set_min_width(218.0);
                                if ui
                                    .add_enabled(can_delete, egui::Button::new("Copy (Ctrl+C)"))
                                    .clicked()
                                {
                                    context_actions
                                        .push(ExplorerContextAction::Copy(action_paths.clone()));
                                    ui.close();
                                }
                                if ui
                                    .add_enabled(can_delete, egui::Button::new("Cut (Ctrl+X)"))
                                    .clicked()
                                {
                                    context_actions
                                        .push(ExplorerContextAction::Cut(action_paths.clone()));
                                    ui.close();
                                }
                                if ui
                                    .add_enabled(
                                        paste_available,
                                        egui::Button::new("Paste (Ctrl+V)"),
                                    )
                                    .clicked()
                                {
                                    context_actions.push(ExplorerContextAction::Paste);
                                    ui.close();
                                }
                                if ui
                                    .add_enabled(
                                        can_delete,
                                        egui::Button::new("Duplicate (Ctrl+D)"),
                                    )
                                    .clicked()
                                {
                                    context_actions.push(ExplorerContextAction::Duplicate(
                                        action_paths.clone(),
                                    ));
                                    ui.close();
                                }
                                ui.separator();
                                if ui.button("Copy Path").clicked() {
                                    context_actions
                                        .push(ExplorerContextAction::CopyPath(path.clone()));
                                    ui.close();
                                }
                                if ui.button("Copy Relative Path").clicked() {
                                    context_actions.push(ExplorerContextAction::CopyRelativePath(
                                        path.clone(),
                                    ));
                                    ui.close();
                                }
                                ui.separator();
                                if ui
                                    .add_enabled(can_rename, egui::Button::new("Rename (F2)"))
                                    .clicked()
                                {
                                    context_actions
                                        .push(ExplorerContextAction::Rename(path.clone()));
                                    ui.close();
                                }
                                if ui
                                    .add_enabled(can_delete, egui::Button::new(delete_label))
                                    .clicked()
                                {
                                    context_actions
                                        .push(ExplorerContextAction::Delete(action_paths.clone()));
                                    ui.close();
                                }
                                let extension_entries = if row.is_dir {
                                    &extension_folder_menu
                                } else {
                                    &extension_file_menu
                                };
                                render_explorer_extension_entries(
                                    ui,
                                    extension_entries,
                                    &path,
                                    &action_paths,
                                    &mut context_actions,
                                );
                            });
                        }
                    }
                });
            app.pending_explorer_reveal = None;
            #[cfg(test)]
            {
                app.last_explorer_entry_rects = entry_rects;
            }
            ui.separator();
            ui.horizontal(|ui| {
                ui.add_space(6.0);
                let chevron = if app.outline_open {
                    "chevron-down"
                } else {
                    "chevron-right"
                };
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new(icon_glyph(chevron))
                                .font(icon_font(13.0))
                                .color(fg_muted()),
                        )
                        .frame(false),
                    )
                    .on_hover_text("Collapse/Expand Outline")
                    .clicked()
                {
                    outline_open_toggle = true;
                }
                ui.label(RichText::new("Outline").size(11.0).color(fg_muted()));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(format!("{}", app.outline_symbols.len()))
                            .size(10.5)
                            .color(fg_muted()),
                    );
                });
            });
            if app.outline_open {
                if app.outline_symbols.is_empty() {
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.add_space(12.0);
                        ui.label(
                            RichText::new("No symbols to display in the current file")
                                .size(11.5)
                                .color(fg_muted()),
                        );
                    });
                } else {
                    let outline_height = ui.available_height().max(80.0);
                    egui::ScrollArea::vertical()
                        .id_salt("vscode-outline-scroll")
                        .max_height(outline_height)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            render_outline_tree(
                                ui,
                                &app.outline_symbols,
                                0,
                                &app.outline_collapsed,
                                &mut outline_goto,
                                &mut outline_toggle,
                            );
                        });
                }
            }
        });

    if let Some(path) = context_selection {
        if !app.explorer_selection.contains(&path) {
            app.explorer_selection.select_single(&path);
        }
        app.explorer_keyboard_active = true;
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
    }
    for action in context_actions {
        match action {
            ExplorerContextAction::Copy(paths) => {
                app.set_explorer_clipboard(&paths, false);
            }
            ExplorerContextAction::Cut(paths) => {
                app.set_explorer_clipboard(&paths, true);
            }
            ExplorerContextAction::Paste => {
                app.paste_explorer_clipboard();
            }
            ExplorerContextAction::Duplicate(paths) => {
                app.duplicate_explorer_paths(&paths);
            }
            ExplorerContextAction::CopyPath(path) => {
                app.copy_explorer_path(&path, false, ctx);
            }
            ExplorerContextAction::CopyRelativePath(path) => {
                app.copy_explorer_path(&path, true, ctx);
            }
            ExplorerContextAction::Rename(path) => {
                app.begin_file_prompt(FilePromptKind::Rename(path));
            }
            ExplorerContextAction::Delete(paths) => {
                app.begin_file_prompt(FilePromptKind::Delete(paths));
            }
            ExplorerContextAction::NewFile(root) => {
                app.explorer_selection.select_single(&root);
                app.begin_file_prompt(FilePromptKind::NewFile);
            }
            ExplorerContextAction::NewFolder(root) => {
                app.explorer_selection.select_single(&root);
                app.begin_file_prompt(FilePromptKind::NewFolder);
            }
            ExplorerContextAction::RevealActiveFile => {
                app.reveal_active_file_in_explorer();
            }
            ExplorerContextAction::RemoveRootFolder(root) => {
                app.remove_workspace_folder(&root);
            }
            ExplorerContextAction::ExtensionCommand { command, args } => {
                app.execute_command_with_args(&command, args, ctx);
            }
        }
    }

    let pointer_pos = ctx.input(|input| input.pointer.interact_pos());
    let pointer_released = ctx.input(|input| input.pointer.any_released());
    let drag_copy_modifier = ctx.input(|input| input.modifiers.ctrl || input.modifiers.command);
    let drag_started_this_frame = drag_start.is_some();
    if let Some(source) = drag_start {
        let dragged = if app.explorer_selection.contains(&source) {
            app.explorer_selection.paths_in_order(&visible_paths)
        } else {
            app.explorer_selection.select_single(&source);
            vec![source.clone()]
        };
        app.explorer_drag_paths = Some(crate::explorer::normalize_move_paths(&dragged));
        app.explorer_drop_target = None;
        app.explorer_keyboard_active = true;
    }
    let mut drop_target: Option<PathBuf> = None;
    if let Some(dragged) = app.explorer_drag_paths.as_ref() {
        if let Some(pointer) = pointer_pos {
            if let Some((path, _, _)) = row_rects
                .iter()
                .rev()
                .find(|(_, is_dir, rect)| *is_dir && rect.contains(pointer))
            {
                if crate::explorer::can_drop_explorer_paths_across_roots(
                    dragged,
                    path,
                    &app.workspace_roots,
                ) {
                    drop_target = Some(path.clone());
                }
            }
        }
    }
    app.explorer_drop_target = drop_target.clone();
    let dragged_paths = app.explorer_drag_paths.clone();
    if pointer_released && dragged_paths.is_some() {
        if let (Some(dragged), Some(target)) = (dragged_paths, drop_target) {
            if drag_copy_modifier {
                app.copy_explorer_paths_to(&dragged, &target, true);
                app.explorer_drag_paths = None;
                app.explorer_drop_target = None;
            } else {
                app.move_explorer_paths(&dragged, &target);
            }
        } else {
            app.explorer_drag_paths = None;
            app.explorer_drop_target = None;
        }
    }
    if let Some(dragged) = app.explorer_drag_paths.as_ref() {
        if let Some(pointer) = pointer_pos {
            let verb = if drag_copy_modifier { "Copy" } else { "Move" };
            let label = if dragged.len() == 1 {
                format!(
                    "{verb} {}",
                    dragged[0]
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| app.workspace_relative_path(&dragged[0]))
                )
            } else {
                format!("{verb} {} items", dragged.len())
            };
            egui::Area::new(egui::Id::new("vscode-explorer-drag-ghost"))
                .order(Order::Foreground)
                .fixed_pos(pointer + vec2(14.0, 12.0))
                .interactable(false)
                .show(ctx, |ui| {
                    egui::Frame::NONE
                        .fill(bg_popup())
                        .stroke(Stroke::new(1.0, accent_light()))
                        .corner_radius(CornerRadius::same(4))
                        .inner_margin(Margin::symmetric(8, 4))
                        .show(ui, |ui| {
                            ui.label(RichText::new(label).size(12.0).color(fg_bright()));
                        });
                });
        }
    }

    let had_row_action = !row_actions.is_empty();
    for (path, double_click, modifiers) in row_actions {
        let is_dir = render_rows
            .iter()
            .find(|row| row.path == path)
            .is_some_and(|row| row.is_dir);
        let command = modifiers.ctrl || modifiers.command;
        if modifiers.shift || command {
            let mode = if modifiers.shift {
                crate::explorer::ExplorerSelectMode::Range
            } else {
                crate::explorer::ExplorerSelectMode::Toggle
            };
            app.explorer_selection.click(&visible_paths, &path, mode);
            app.explorer_keyboard_active = true;
        } else if double_click {
            app.explorer_selection.select_single(&path);
            if is_dir {
                toggle_dir = Some(path);
                app.explorer_keyboard_active = true;
            } else {
                open_file = Some((path, false));
                app.explorer_keyboard_active = false;
            }
        } else {
            app.explorer_selection.select_single(&path);
            app.explorer_keyboard_active = true;
            if is_dir {
                toggle_dir = Some(path);
            } else {
                open_file = Some((path, true));
            }
        }
    }
    if had_row_action || drag_started_this_frame || app.explorer_drag_paths.is_some() {
        ctx.memory_mut(|memory| memory.request_focus(editor_id()));
    }
    if let Some(kind) = prompt_action {
        app.begin_file_prompt(kind);
    }
    if refresh {
        app.refresh_explorer_after_fs_change();
        app.status = "Explorer refreshed".into();
    }
    if let Some(path) = toggle_dir {
        app.explorer.toggle(&path);
    }
    if let Some((path, preview)) = open_file {
        if preview {
            app.preview_path(path);
        } else {
            app.open_path(path);
        }
    }
    if outline_open_toggle {
        app.outline_open = !app.outline_open;
    }
    if let Some(key) = outline_toggle {
        if !app.outline_collapsed.remove(&key) {
            app.outline_collapsed.insert(key);
        }
    }
    if let Some(offset) = outline_goto {
        let offset = offset.min(app.document.buffer.len_chars());
        app.select_match(offset..offset);
        app.status = "Navigated to symbol from Outline".into();
    }
}

fn render_outline_tree(
    ui: &mut egui::Ui,
    symbols: &[rc_syntax::DocumentSymbol],
    depth: usize,
    collapsed: &std::collections::HashSet<usize>,
    goto: &mut Option<usize>,
    toggle: &mut Option<usize>,
) {
    for symbol in symbols {
        let key = symbol.selection_range.start;
        let has_children = !symbol.children.is_empty();
        let (rect, response) =
            ui.allocate_exact_size(vec2(ui.available_width().max(220.0), 22.0), Sense::click());
        if response.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::ZERO, bg_hover());
        }
        let x = rect.left() + 8.0 + depth as f32 * 12.0;
        let collapsed_here = collapsed.contains(&key);
        if has_children {
            ui.painter().text(
                egui::pos2(x, rect.center().y),
                Align2::LEFT_CENTER,
                icon_glyph(if collapsed_here {
                    "chevron-right"
                } else {
                    "chevron-down"
                }),
                icon_font(12.0),
                fg_muted(),
            );
        }
        ui.painter().text(
            egui::pos2(x + 14.0, rect.center().y),
            Align2::LEFT_CENTER,
            icon_glyph(symbol.kind.codicon()),
            icon_font(13.0),
            accent_light(),
        );
        ui.painter().text(
            egui::pos2(x + 32.0, rect.center().y),
            Align2::LEFT_CENTER,
            &symbol.name,
            FontId::proportional(12.5),
            fg_primary(),
        );
        if response.clicked() {
            let on_chevron = has_children
                && response
                    .interact_pointer_pos()
                    .is_some_and(|pos| pos.x <= x + 13.0);
            if on_chevron {
                *toggle = Some(key);
            } else {
                *goto = Some(key);
            }
        }
        if has_children && !collapsed_here {
            render_outline_tree(ui, &symbol.children, depth + 1, collapsed, goto, toggle);
        }
    }
}

fn render_workspace_search(app: &mut EditorApp, ui: &mut egui::Ui, _ctx: &egui::Context) {
    let mut start_search = false;
    let mut hit_clicked: Option<usize> = None;
    let mut replace_all = false;
    let mut close_search = false;

    egui::Panel::left("vscode-sidebar")
        .resizable(true)
        .default_size(300.0)
        .size_range(220.0..=560.0)
        .frame(frame_fill(bg_sidebar()))
        .show_separator_line(false)
        .show(ui, |ui| {
            let rect = ui.max_rect();
            ui.painter()
                .vline(rect.right(), rect.y_range(), Stroke::new(1.0, bg_border()));
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.add_space(16.0);
                ui.label(RichText::new("Search").size(11.0).color(fg_muted()));
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.add_space(10.0);
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new(icon_glyph(if app.workspace_search.replace_visible {
                                "chevron-down"
                            } else {
                                "chevron-right"
                            }))
                            .font(icon_font(13.0))
                            .color(fg_primary()),
                        )
                        .frame(false),
                    )
                    .on_hover_text("Toggle Replace")
                    .clicked()
                {
                    app.workspace_search.replace_visible = !app.workspace_search.replace_visible;
                }
                let response = ui.add(
                    TextEdit::singleline(&mut app.workspace_search.query)
                        .id(egui::Id::new("vscode-search-query"))
                        .desired_width(f32::INFINITY)
                        .margin(Margin::symmetric(8, 5))
                        .background_color(bg_input())
                        .text_color(fg_primary())
                        .hint_text("Search in Files"),
                );
                if app.workspace_search.request_focus {
                    response.request_focus();
                    app.workspace_search.request_focus = false;
                }
                if response.changed() {
                    start_search = true;
                }
                if response.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    start_search = true;
                }
                if response.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    close_search = true;
                }
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.add_space(48.0);
                let mut toggles: Vec<(&str, &str, bool, u8)> = vec![
                    (
                        "Aa",
                        "Match Case (toggle case sensitivity)",
                        app.workspace_search.case_insensitive,
                        0u8,
                    ),
                    ("ab", "Match Whole Word", app.workspace_search.whole_word, 1u8),
                    (".*", "Use Regular Expression", app.workspace_search.use_regex, 2u8),
                ];
                if app.workspace_search.replace_visible {
                    toggles.push((
                        "AB",
                        "Preserve Case (UPPER, Title, lower matching styles)",
                        app.workspace_search.preserve_case,
                        3u8,
                    ));
                }
                for (label, tip, active, which) in toggles {
                    let button = egui::Button::new(
                        RichText::new(label)
                            .size(11.0)
                            .monospace()
                            .color(if active { fg_bright() } else { fg_muted() }),
                    )
                    .fill(if active {
                        rgb(0x04395e)
                    } else {
                        Color32::TRANSPARENT
                    })
                    .stroke(if active {
                        Stroke::new(1.0, accent())
                    } else {
                        Stroke::NONE
                    });
                    if ui.add(button).on_hover_text(tip).clicked() {
                        match which {
                            0 => {
                                app.workspace_search.case_insensitive =
                                    !app.workspace_search.case_insensitive
                            }
                            1 => app.workspace_search.whole_word = !app.workspace_search.whole_word,
                            2 => app.workspace_search.use_regex = !app.workspace_search.use_regex,
                            _ => {
                                app.workspace_search.preserve_case =
                                    !app.workspace_search.preserve_case
                            }
                        }
                        start_search = true;
                    }
                }
                let details_button =
                    egui::Button::new(RichText::new("...").size(11.0).monospace().color(
                        if app.workspace_search.details_visible {
                            fg_bright()
                        } else {
                            fg_muted()
                        },
                    ))
                    .fill(if app.workspace_search.details_visible {
                        rgb(0x04395e)
                    } else {
                        Color32::TRANSPARENT
                    })
                    .stroke(if app.workspace_search.details_visible {
                        Stroke::new(1.0, accent())
                    } else {
                        Stroke::NONE
                    });
                if ui
                    .add(details_button)
                    .on_hover_text("Toggle Search Details (include/exclude files)")
                    .clicked()
                {
                    app.workspace_search.details_visible = !app.workspace_search.details_visible;
                }
                ui.add_space(6.0);
                if app.workspace_search.searching {
                    ui.spinner();
                } else if let Some(error) = &app.workspace_search.error {
                    ui.label(RichText::new("!").color(error_red()))
                        .on_hover_text(error);
                }
                let summary = if app.workspace_search.truncated {
                    format!("{} results (truncated)", app.workspace_search.results.len())
                } else if app.workspace_search.results.is_empty()
                    && !app.workspace_search.query.is_empty()
                    && !app.workspace_search.searching
                {
                    "No results".into()
                } else {
                    format!("{} results", app.workspace_search.results.len())
                };
                ui.label(RichText::new(summary).size(11.0).color(fg_muted()));
            });

            if app.workspace_search.details_visible {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.add_space(48.0);
                    let response = ui
                        .add(
                            TextEdit::singleline(&mut app.workspace_search.include)
                                .id(egui::Id::new("vscode-search-include"))
                                .desired_width(f32::INFINITY)
                                .margin(Margin::symmetric(8, 3))
                                .background_color(bg_input())
                                .text_color(fg_primary())
                                .hint_text("Files to Include (for example: *.rs, src/**)"),
                        )
                        .on_hover_text(
                            "Search only files matching these comma-separated globs; ** crosses directories and {a,b} selects alternatives",
                        );
                    if response.changed() {
                        start_search = true;
                    }
                    if response.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        start_search = true;
                    }
                    if response.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        close_search = true;
                    }
                });
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    ui.add_space(48.0);
                    let response = ui
                        .add(
                            TextEdit::singleline(&mut app.workspace_search.exclude)
                                .id(egui::Id::new("vscode-search-exclude"))
                                .desired_width(f32::INFINITY)
                                .margin(Margin::symmetric(8, 3))
                                .background_color(bg_input())
                                .text_color(fg_primary())
                                .hint_text("Files to Exclude (for example: **/node_modules/**)"),
                        )
                        .on_hover_text("Exclude files and directories matching these globs; patterns beginning with ! re-include matches");
                    if response.changed() {
                        start_search = true;
                    }
                    if response.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        start_search = true;
                    }
                    if response.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        close_search = true;
                    }
                });
            }

            if app.workspace_search.replace_visible {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.add_space(48.0);
                    ui.add(
                        TextEdit::singleline(&mut app.workspace_search.replacement)
                            .id(egui::Id::new("vscode-search-replace"))
                            .desired_width(170.0)
                            .margin(Margin::symmetric(8, 5))
                            .background_color(bg_input())
                            .text_color(fg_primary())
                            .hint_text("Replace"),
                    );
                    if ui
                        .add(egui::Button::new(
                            RichText::new("Replace All").size(11.0).color(fg_primary()),
                        ))
                        .on_hover_text(
                            "Replace all current results; regex mode supports $0/$1/${name}/$$, and AB preserves match case",
                        )
                        .clicked()
                    {
                        replace_all = true;
                    }
                });
            }
            ui.add_space(6.0);
            ui.separator();

            if let Some(error) = &app.workspace_search.error {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.add_space(14.0);
                    ui.label(RichText::new(error).size(12.0).color(error_red()));
                });
            }

            egui::ScrollArea::both()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let mut last_path: Option<&std::path::Path> = None;
                    for (index, hit) in app.workspace_search.results.iter().enumerate() {
                        if last_path != Some(hit.path.as_path()) {
                            last_path = Some(hit.path.as_path());
                            let display = app.workspace_relative_path(&hit.path);
                            let (header_rect, _) = ui.allocate_exact_size(
                                vec2(ui.available_width().max(280.0), 26.0),
                                Sense::hover(),
                            );
                            ui.painter().rect_filled(
                                header_rect,
                                CornerRadius::ZERO,
                                rgb(0x202020),
                            );
                            ui.painter().text(
                                egui::pos2(header_rect.left() + 10.0, header_rect.center().y),
                                Align2::LEFT_CENTER,
                                icon_glyph("chevron-down"),
                                icon_font(12.0),
                                fg_muted(),
                            );
                            ui.painter().text(
                                egui::pos2(header_rect.left() + 26.0, header_rect.center().y),
                                Align2::LEFT_CENTER,
                                icon_glyph("folder"),
                                icon_font(13.0),
                                accent_light(),
                            );
                            ui.painter().text(
                                egui::pos2(header_rect.left() + 38.0, header_rect.center().y),
                                Align2::LEFT_CENTER,
                                display,
                                FontId::proportional(12.0),
                                fg_bright(),
                            );
                        }
                        let (row_rect, response) = ui.allocate_exact_size(
                            vec2(ui.available_width().max(280.0), 34.0),
                            Sense::click(),
                        );
                        if response.hovered() {
                            ui.painter()
                                .rect_filled(row_rect, CornerRadius::ZERO, bg_hover());
                        }
                        let excerpt: String = hit.text.trim().chars().take(120).collect();
                        ui.painter().text(
                            egui::pos2(row_rect.left() + 22.0, row_rect.top() + 9.0),
                            Align2::LEFT_CENTER,
                            excerpt,
                            FontId::monospace(12.0),
                            fg_primary(),
                        );
                        ui.painter().text(
                            egui::pos2(row_rect.left() + 22.0, row_rect.top() + 24.0),
                            Align2::LEFT_CENTER,
                            format!("Line {}, Column {}", hit.line, hit.column),
                            FontId::proportional(10.0),
                            fg_muted(),
                        );
                        if response.clicked() {
                            hit_clicked = Some(index);
                        }
                    }
                });

            // 未命中结果但输入了无效正则等情况由 error 行提示。
            let _ = _ctx;
        });

    if close_search {
        app.sidebar_view = SidebarView::Explorer;
        _ctx.memory_mut(|m| m.request_focus(editor_id()));
    }
    if start_search {
        app.start_workspace_search();
        _ctx.request_repaint_after(std::time::Duration::from_millis(30));
    }
    if let Some(index) = hit_clicked {
        if let Some(hit) = app.workspace_search.results.get(index).cloned() {
            app.open_search_hit(&hit);
        }
    }
    if replace_all {
        app.replace_all_workspace();
    }
}

fn render_source_control(app: &mut EditorApp, ui: &mut egui::Ui, _ctx: &egui::Context) {
    let mut refresh = false;
    let mut open_diff: Option<(PathBuf, bool)> = None;
    let mut stage_action: Option<(PathBuf, bool)> = None;
    let mut open_conflict: Option<PathBuf> = None;
    let mut commit_now = false;
    let mut git_remote_action: Option<rc_git::GitRemoteAction> = None;
    let mut stash_prompt_requested = false;
    let mut stash_palette_requested = false;
    let mut selected_repository: Option<PathBuf> = None;
    let repository_options: Vec<(PathBuf, String, String)> = app
        .git_workspace
        .repositories
        .iter()
        .map(|repository| {
            let label = app.git_repository_display_label(&repository.root);
            let summary = match &repository.error {
                Some(_) => "Read failed".to_string(),
                None => format!(
                    "{} · {} {}",
                    repository.status.branch.as_deref().unwrap_or("HEAD"),
                    repository.status.changes.len(),
                    "changes"
                ),
            };
            (
                repository.root.clone(),
                label.clone(),
                format!("{label} · {summary}"),
            )
        })
        .collect();
    let selected_repository_root = app.current_git_repository_root();
    let dirty_paths = app.dirty_paths_all_groups();
    egui::Panel::left("vscode-sidebar")
        .resizable(true)
        .default_size(300.0)
        .size_range(200.0..=540.0)
        .frame(frame_fill(bg_sidebar()))
        .show_separator_line(false)
        .show(ui, |ui| {
            let rect = ui.max_rect();
            ui.painter()
                .vline(rect.right(), rect.y_range(), Stroke::new(1.0, bg_border()));
            refresh = sidebar_header(ui, "Source Control");
            if app.workspace_roots.len() > 1
                && (app.git_workspace.loading || !repository_options.is_empty())
            {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.add_space(12.0);
                    ui.label(RichText::new("Repositories").size(11.0).color(fg_muted()));
                    if app.git_workspace.loading {
                        ui.spinner();
                    }
                    let current_index = selected_repository_root.as_ref().and_then(|root| {
                        repository_options
                            .iter()
                            .position(|(candidate, _, _)| same_file_path(candidate, root))
                    });
                    let selected_index = current_index.unwrap_or(0);
                    let selected_text = repository_options
                        .get(selected_index)
                        .map(|(_, _, text)| text.clone())
                        .unwrap_or_else(|| "Discovering repositories…".to_string());
                    let mut chosen: Option<usize> = None;
                    egui::ComboBox::from_id_salt("vscode-scm-repository")
                        .selected_text(RichText::new(selected_text).size(11.0).color(fg_primary()))
                        .width((ui.available_width() - 14.0).max(120.0))
                        .show_ui(ui, |ui| {
                            for (index, (root, _, text)) in repository_options.iter().enumerate() {
                                let response = ui
                                    .selectable_label(Some(index) == current_index, text)
                                    .on_hover_text(root.display().to_string());
                                if response.clicked() {
                                    chosen = Some(index);
                                }
                            }
                        });
                    if let Some(index) = chosen {
                        selected_repository = repository_options
                            .get(index)
                            .map(|(root, _, _)| root.clone());
                    }
                });
                if let Some(error) = &app.git_workspace.error {
                    ui.horizontal(|ui| {
                        ui.add_space(16.0);
                        ui.label(RichText::new(error).size(11.0).color(error_red()));
                    });
                }
            }
            if app.git.loading {
                ui.horizontal(|ui| {
                    ui.add_space(16.0);
                    ui.spinner();
                    ui.label(
                        RichText::new("Loading Git status…")
                            .size(12.0)
                            .color(fg_muted()),
                    );
                });
            }
            if let Some(error) = &app.git.error {
                ui.horizontal(|ui| {
                    ui.add_space(16.0);
                    ui.label(RichText::new(error).size(12.0).color(error_red()));
                });
            }
            if !app.git.status.is_repo && !app.git.loading {
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.add_space(16.0);
                    ui.label(
                        RichText::new("The current folder is not a Git repository")
                            .size(12.0)
                            .color(fg_muted()),
                    );
                });
                return;
            }

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                if small_icon_button(ui, "cloud-download", "Fetch Remote Updates").clicked() {
                    git_remote_action = Some(rc_git::GitRemoteAction::Fetch);
                }
                if small_icon_button(ui, "repo-pull", "Pull (Fast-forward)").clicked() {
                    git_remote_action = Some(rc_git::GitRemoteAction::Pull);
                }
                if small_icon_button(ui, "repo-push", "Push Current Branch").clicked() {
                    git_remote_action = Some(rc_git::GitRemoteAction::Push);
                }
                if small_icon_button(ui, "sync", "Sync (Pull, then Push)").clicked() {
                    git_remote_action = Some(rc_git::GitRemoteAction::Sync);
                }
                if small_icon_button(ui, "archive", "Stash Changes…").clicked() {
                    stash_prompt_requested = true;
                }
                let stash_tooltip = format!("Manage Stashes ({})", app.git.status.stash_count);
                if small_icon_button(ui, "history", &stash_tooltip).clicked() {
                    stash_palette_requested = true;
                }
                if app.git.action_loading {
                    ui.spinner();
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_space(12.0);
                    if let Some(upstream) = app.git.status.sync.upstream.as_deref() {
                        let sync = &app.git.status.sync;
                        ui.label(
                            RichText::new(format!(
                                "{}  ↑{} ↓{}",
                                upstream, sync.ahead, sync.behind
                            ))
                            .size(10.5)
                            .color(fg_muted()),
                        );
                    }
                });
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                let response = ui.add(
                    TextEdit::singleline(&mut app.commit_message)
                        .desired_width(170.0)
                        .margin(Margin::symmetric(8, 5))
                        .background_color(bg_input())
                        .text_color(fg_primary())
                        .hint_text("Message (Ctrl+Enter to commit)"),
                );
                if response.has_focus()
                    && ui.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::Enter))
                {
                    commit_now = true;
                }
                let commit_button = egui::Button::new(
                    RichText::new(icon_glyph("check"))
                        .font(icon_font(13.0))
                        .color(fg_bright()),
                )
                .fill(rgb(0x0e639c));
                if ui
                    .add(commit_button)
                    .on_hover_text("Commit Staged Changes")
                    .clicked()
                {
                    commit_now = true;
                }
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.add_space(16.0);
                let branch = app.git.status.branch.as_deref().unwrap_or("HEAD");
                ui.label(
                    RichText::new(icon_glyph("source-control"))
                        .font(icon_font(13.0))
                        .color(fg_primary()),
                );
                ui.label(RichText::new(branch).size(12.0).color(fg_primary()));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_space(12.0);
                    ui.label(
                        RichText::new(format!("{} changes", app.git.status.changes.len()))
                            .size(11.0)
                            .color(fg_muted()),
                    );
                });
            });
            ui.add_space(4.0);

            egui::ScrollArea::both()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for (title, group) in [
                        ("Merge Changes", 0u8),
                        ("Staged Changes", 1u8),
                        ("Changes", 2u8),
                    ] {
                        let staged = group == 1;
                        let items: Vec<_> = app
                            .git
                            .status
                            .changes
                            .iter()
                            .filter(|change| match group {
                                0 => change.kind == rc_git::GitChangeKind::Conflict,
                                1 => {
                                    change.kind != rc_git::GitChangeKind::Conflict && change.staged
                                }
                                _ => {
                                    change.kind != rc_git::GitChangeKind::Conflict
                                        && change.unstaged
                                }
                            })
                            .collect();
                        if items.is_empty() {
                            continue;
                        }
                        let (header_rect, _) = ui.allocate_exact_size(
                            vec2(ui.available_width().max(280.0), 26.0),
                            Sense::hover(),
                        );
                        ui.painter()
                            .rect_filled(header_rect, CornerRadius::ZERO, rgb(0x202020));
                        ui.painter().text(
                            egui::pos2(header_rect.left() + 10.0, header_rect.center().y),
                            Align2::LEFT_CENTER,
                            icon_glyph("chevron-down"),
                            icon_font(13.0),
                            fg_muted(),
                        );
                        ui.painter().text(
                            egui::pos2(header_rect.left() + 28.0, header_rect.center().y),
                            Align2::LEFT_CENTER,
                            title,
                            FontId::proportional(12.0),
                            fg_primary(),
                        );
                        ui.painter().text(
                            egui::pos2(header_rect.right() - 12.0, header_rect.center().y),
                            Align2::RIGHT_CENTER,
                            format!("{}", items.len()),
                            FontId::proportional(11.0),
                            fg_muted(),
                        );

                        for change in items {
                            let (row_rect, response) = ui.allocate_exact_size(
                                vec2(ui.available_width().max(280.0), H_ROW),
                                Sense::click(),
                            );
                            if response.hovered() {
                                ui.painter()
                                    .rect_filled(row_rect, CornerRadius::ZERO, bg_hover());
                            }
                            let color = match change.kind {
                                rc_git::GitChangeKind::Modified => rgb(0xe2c08d),
                                rc_git::GitChangeKind::Added | rc_git::GitChangeKind::Untracked => {
                                    rgb(0x73c991)
                                }
                                rc_git::GitChangeKind::Deleted => error_red(),
                                rc_git::GitChangeKind::Conflict => warning_orange(),
                                _ => accent_light(),
                            };
                            ui.painter().text(
                                egui::pos2(row_rect.left() + 34.0, row_rect.center().y),
                                Align2::LEFT_CENTER,
                                format!("{}", change.kind.badge()),
                                FontId::monospace(12.0),
                                color,
                            );
                            let display = relative_display(&change.path, &app.workspace_root);
                            let name = change
                                .path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| display.clone());
                            ui.painter().text(
                                egui::pos2(row_rect.left() + 54.0, row_rect.center().y),
                                Align2::LEFT_CENTER,
                                &name,
                                FontId::proportional(13.0),
                                fg_primary(),
                            );
                            let stage_rect = egui::Rect::from_min_size(
                                egui::pos2(row_rect.right() - 28.0, row_rect.top() + 2.0),
                                vec2(20.0, 20.0),
                            );
                            let stage_response = ui.interact(
                                stage_rect,
                                ui.make_persistent_id(("git-stage", &change.path, staged)),
                                Sense::click(),
                            );
                            if stage_response.hovered() {
                                ui.painter().rect_filled(
                                    stage_rect,
                                    CornerRadius::same(3),
                                    bg_selected(),
                                );
                            }
                            ui.painter().text(
                                stage_rect.center(),
                                Align2::CENTER_CENTER,
                                icon_glyph(if staged { "remove" } else { "add" }),
                                icon_font(13.0),
                                if stage_response.hovered() {
                                    fg_bright()
                                } else {
                                    fg_muted()
                                },
                            );
                            let path_is_dirty = dirty_paths
                                .iter()
                                .any(|dirty| same_file_path(dirty, &change.path));
                            let stage_tooltip = if change.kind == rc_git::GitChangeKind::Conflict {
                                if path_is_dirty {
                                    "Save the file before marking it resolved (staged)"
                                } else {
                                    "Mark as Resolved (Stage)"
                                }
                            } else if staged {
                                "Unstage"
                            } else if path_is_dirty {
                                "Save the file before staging changes"
                            } else {
                                "Stage Changes"
                            };
                            if stage_response.on_hover_text(stage_tooltip).clicked() {
                                stage_action = Some((change.path.clone(), staged));
                            } else if response
                                .on_hover_text(format!("{display} · {}", change.path.display()))
                                .clicked()
                            {
                                if change.kind == rc_git::GitChangeKind::Conflict {
                                    open_conflict = Some(change.path.clone());
                                } else {
                                    open_diff = Some((change.path.clone(), staged));
                                }
                            }
                        }
                    }
                });
        });
    if let Some(repository_root) = selected_repository {
        app.select_git_repository(repository_root);
    }
    if refresh {
        app.refresh_git_state();
    }
    if stash_prompt_requested {
        app.open_git_stash_prompt();
    }
    if stash_palette_requested {
        app.open_stash_palette();
    }
    if let Some(action) = git_remote_action {
        app.run_git_remote_action(action);
    }
    if let Some((path, staged)) = stage_action {
        app.toggle_git_stage(path, staged);
    } else if let Some(path) = open_conflict {
        app.open_path(path);
        app.status = "Opened the conflicted file; use the conflict action bar or Command Palette to resolve it".into();
    } else if let Some((path, staged)) = open_diff {
        app.open_git_diff(path, staged);
    }
    if commit_now {
        app.commit_git();
    }
}

fn build_terminal_jobs(app: &EditorApp) -> Vec<LayoutJob> {
    let Some(instance) = app.terminals.active() else {
        return Vec::new();
    };
    let emulator = &instance.emulator;
    let history_skip = emulator.scrollback().len().saturating_sub(2_000);
    let cursor = emulator.cursor();
    let cursor_visible = emulator.cursor_visible()
        && !instance.exited
        && app.terminal_keyboard_active
        && app.bottom_panel == Some(BottomPanelTab::Terminal);
    let mut jobs = Vec::with_capacity(
        emulator.scrollback().len().saturating_sub(history_skip) + emulator.screen().len(),
    );
    let mut row_index = 0usize;
    for line in emulator.scrollback().iter().skip(history_skip) {
        jobs.push(terminal_line_job(
            line,
            12.5,
            None,
            instance.selection_range_for_row(row_index),
            &instance.search_ranges_for_row(row_index),
        ));
        row_index += 1;
    }
    for (row, line) in emulator.screen().iter().enumerate() {
        let cursor_col = (cursor_visible && row == cursor.0).then_some(cursor.1);
        jobs.push(terminal_line_job(
            line,
            12.5,
            cursor_col,
            instance.selection_range_for_row(row_index),
            &instance.search_ranges_for_row(row_index),
        ));
        row_index += 1;
    }
    jobs
}

fn terminal_point_from_pointer(
    pointer: Option<egui::Pos2>,
    row_rects: &[egui::Rect],
    cell_width: f32,
    cols: usize,
) -> Option<crate::terminals::TerminalPoint> {
    let pointer = pointer?;
    if row_rects.is_empty() {
        return None;
    }
    let row = row_rects
        .iter()
        .enumerate()
        .find(|(_, rect)| pointer.y >= rect.top() && pointer.y <= rect.bottom())
        .map(|(index, _)| index)
        .unwrap_or_else(|| {
            if pointer.y < row_rects[0].top() {
                0
            } else {
                row_rects.len() - 1
            }
        });
    let row_rect = row_rects[row];
    let column = ((pointer.x - row_rect.left() - 10.0) / cell_width.max(1.0))
        .round()
        .clamp(0.0, cols as f32) as usize;
    Some(crate::terminals::TerminalPoint { row, col: column })
}
fn terminal_line_job(
    line: &[Cell],
    font_size: f32,
    cursor_col: Option<usize>,
    selection: Option<(usize, usize)>,
    search_matches: &[(usize, usize, bool)],
) -> LayoutJob {
    let mut last = 0usize;
    for (index, cell) in line.iter().enumerate() {
        let visible_glyph = cell.width > 0 && !cell.ch.is_whitespace();
        if visible_glyph || cell.style.bg.is_some() || cursor_col == Some(index) {
            last = index + 1;
        }
    }
    if last == 0 {
        last = 1.min(line.len());
    }
    let mut runs: Vec<(String, TerminalRunStyle)> = Vec::new();
    for (index, cell) in line.iter().take(last).enumerate() {
        if cell.width == 0 {
            continue;
        }
        let mut colors = terminal_cell_colors(cell, cursor_col == Some(index));
        if let Some((_, _, selected_match)) = search_matches
            .iter()
            .find(|(start, end, _)| index >= *start && index < *end)
        {
            colors.1 = Some(if *selected_match {
                rgb(0x9e6a03)
            } else {
                rgb(0x5a4d00)
            });
        }
        if selection.is_some_and(|(start, end)| index >= start && index < end) {
            colors.1 = Some(rgb(0x264f78));
        }
        if let Some((text, key)) = runs.last_mut() {
            if *key == colors {
                text.push(cell.ch);
                continue;
            }
        }
        runs.push((cell.ch.to_string(), colors));
    }
    let mut job = LayoutJob::default();
    if runs.is_empty() {
        job.append(
            " ",
            0.0,
            TextFormat {
                font_id: FontId::monospace(font_size),
                color: fg_primary(),
                line_height: Some(font_size + 3.0),
                ..Default::default()
            },
        );
        return job;
    }
    for (text, (fg, bg, underline, italic)) in runs {
        job.append(
            &text,
            0.0,
            TextFormat {
                font_id: FontId::monospace(font_size),
                color: fg,
                background: bg.unwrap_or(Color32::TRANSPARENT),
                italics: italic,
                underline: if underline {
                    Stroke::new(1.0, fg)
                } else {
                    Stroke::NONE
                },
                line_height: Some(font_size + 3.0),
                ..Default::default()
            },
        );
    }
    job
}

fn terminal_cell_colors(cell: &Cell, is_cursor: bool) -> TerminalRunStyle {
    let mut fg = match cell.style.fg {
        Some(TerminalColor::Indexed(index)) if cell.style.bold && index < 8 => {
            ansi_indexed_color(index + 8)
        }
        Some(color) => terminal_color_to_color32(color),
        None => fg_primary(),
    };
    if cell.style.dim {
        fg = Color32::from_rgb(
            (fg.r() as f32 * 0.68) as u8,
            (fg.g() as f32 * 0.68) as u8,
            (fg.b() as f32 * 0.68) as u8,
        );
    }
    let mut bg = cell.style.bg.map(terminal_color_to_color32);
    if cell.style.inverse {
        let old_fg = fg;
        fg = bg.unwrap_or(rgb(0x181818));
        bg = Some(old_fg);
    }
    if is_cursor {
        let old_fg = fg;
        fg = bg.unwrap_or(rgb(0x181818));
        bg = Some(old_fg);
    }
    (fg, bg, cell.style.underline, cell.style.italic)
}

fn terminal_color_to_color32(color: TerminalColor) -> Color32 {
    match color {
        TerminalColor::Indexed(index) => ansi_indexed_color(index),
        TerminalColor::Rgb(r, g, b) => Color32::from_rgb(r, g, b),
    }
}

fn ansi_indexed_color(index: u8) -> Color32 {
    const ANSI: [u32; 16] = [
        0x000000, 0xcd3131, 0x0dbc79, 0xe5e510, 0x2472c8, 0xbc3fbc, 0x11a8cd, 0xe5e5e5, 0x666666,
        0xf14c4c, 0x23d18b, 0xf5f543, 0x3b8eea, 0xd670d6, 0x29b8db, 0xe5e5e5,
    ];
    if index < 16 {
        return rgb(ANSI[index as usize]);
    }
    if index < 232 {
        const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
        let value = index - 16;
        let r = LEVELS[(value / 36) as usize];
        let g = LEVELS[((value / 6) % 6) as usize];
        let b = LEVELS[(value % 6) as usize];
        return Color32::from_rgb(r, g, b);
    }
    let gray = 8 + (index - 232) * 10;
    Color32::from_rgb(gray, gray, gray)
}

fn bottom_tab_button(
    ui: &mut egui::Ui,
    label: &str,
    badge: Option<usize>,
    active: bool,
) -> egui::Response {
    let text = match badge {
        Some(count) => format!("{label}  {count}"),
        None => label.to_string(),
    };
    let response = ui.add(
        egui::Button::new(RichText::new(text).size(12.0).color(if active {
            fg_bright()
        } else {
            fg_muted()
        }))
        .frame(false),
    );
    if active {
        ui.painter().hline(
            response.rect.x_range(),
            response.rect.bottom() + 2.0,
            Stroke::new(1.0, accent_light()),
        );
    }
    response
}

fn format_duration_ms(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else {
        format!("{:.2} s", ms as f64 / 1000.0)
    }
}

fn render_bottom_panel(app: &mut EditorApp, ui: &mut egui::Ui, ctx: &egui::Context) {
    let Some(active_tab) = app.bottom_panel else {
        return;
    };
    let problems = collect_all_problems_from_sets(app.lsp_diagnostic_sets(), &app.task_problems);
    let channel_names: Vec<String> = app.task_outputs.keys().cloned().collect();
    let active_channel = app
        .active_output_channel
        .clone()
        .filter(|channel| app.task_outputs.contains_key(channel))
        .or_else(|| channel_names.first().cloned());
    let output_snapshot = active_channel
        .as_ref()
        .and_then(|channel| app.task_outputs.get(channel))
        .cloned();
    let running_count = app.running_tasks.len();

    let mut select_tab: Option<BottomPanelTab> = None;
    let mut select_output: Option<String> = None;
    let mut jump_problem: Option<(PathBuf, u32, u32)> = None;
    let mut close = false;
    let mut clear_output = false;
    let mut terminate_task = false;
    let mut clear_terminal = false;
    let mut new_terminal = false;
    let mut select_terminal: Option<usize> = None;
    let mut close_terminal: Option<usize> = None;
    let mut clear_debug_console = false;
    let mut submit_debug_console = false;

    egui::Panel::bottom("vscode-bottom-panel")
        .resizable(true)
        .default_size(220.0)
        .size_range(110.0..=560.0)
        .frame(frame_fill(rgb(0x181818)))
        .show_separator_line(false)
        .show(ui, |ui| {
            let rect = ui.max_rect();
            ui.painter()
                .hline(rect.x_range(), rect.top(), Stroke::new(1.0, bg_border()));
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                ui.spacing_mut().item_spacing.x = 6.0;
                if bottom_tab_button(
                    ui,
                    "Problems",
                    (!problems.is_empty()).then_some(problems.len()),
                    active_tab == BottomPanelTab::Problems,
                )
                .clicked()
                {
                    select_tab = Some(BottomPanelTab::Problems);
                }
                if bottom_tab_button(
                    ui,
                    "Output",
                    (running_count > 0).then_some(running_count),
                    active_tab == BottomPanelTab::Output,
                )
                .clicked()
                {
                    select_tab = Some(BottomPanelTab::Output);
                }
                if (app.debug.session().is_some()
                    || active_tab == BottomPanelTab::DebugConsole)
                    && bottom_tab_button(
                        ui,
                        "Debug Console",
                        None,
                        active_tab == BottomPanelTab::DebugConsole,
                    )
                    .clicked()
                {
                    select_tab = Some(BottomPanelTab::DebugConsole);
                }
                if bottom_tab_button(ui, "Terminal", None, active_tab == BottomPanelTab::Terminal)
                    .clicked()
                {
                    select_tab = Some(BottomPanelTab::Terminal);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_space(8.0);
                    if small_icon_button(ui, "close", "Close Panel").clicked() {
                        close = true;
                    }
                    match active_tab {
                        BottomPanelTab::Problems => {}
                        BottomPanelTab::Output => {
                            if small_icon_button(ui, "trash", "Clear Output").clicked() {
                                clear_output = true;
                            }
                            if small_icon_button(ui, "debug-stop", "Terminate Task").clicked() {
                                terminate_task = true;
                            }
                        }
                        BottomPanelTab::Terminal => {
                            if small_icon_button(ui, "trash", "Clear Current Terminal Output").clicked() {
                                clear_terminal = true;
                            }
                        }
                        BottomPanelTab::DebugConsole => {
                            if small_icon_button(ui, "trash", "Clear Debug Console").clicked() {
                                clear_debug_console = true;
                            }
                        }
                    }
                });
            });
            ui.separator();

            match active_tab {
                BottomPanelTab::Problems => {
                    if problems.is_empty() {
                        ui.add_space(26.0);
                        ui.vertical_centered(|ui| {
                            ui.label(
                                RichText::new("No problems detected")
                                    .size(12.0)
                                    .color(fg_muted()),
                            );
                        });
                    } else {
                        egui::ScrollArea::vertical()
                            .id_salt("vscode-problems-scroll")
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 0.0;
                                for item in &problems {
                                    let (row, response) = ui.allocate_exact_size(
                                        vec2(ui.available_width(), 26.0),
                                        Sense::click(),
                                    );
                                    if response.hovered() {
                                        ui.painter().rect_filled(
                                            row,
                                            CornerRadius::ZERO,
                                            bg_hover(),
                                        );
                                    }
                                    let (icon, color) = match item.severity {
                                        1 => ("error", error_red()),
                                        2 => ("warning", warning_orange()),
                                        3 => ("info", accent_light()),
                                        _ => ("info", fg_muted()),
                                    };
                                    let painter = ui.painter().with_clip_rect(row);
                                    painter.text(
                                        egui::pos2(row.left() + 16.0, row.center().y),
                                        Align2::LEFT_CENTER,
                                        icon_glyph(icon),
                                        icon_font(13.0),
                                        color,
                                    );
                                    let name = item
                                        .path
                                        .file_name()
                                        .map(|name| name.to_string_lossy().into_owned())
                                        .unwrap_or_default();
                                    painter.text(
                                        egui::pos2(row.left() + 38.0, row.center().y),
                                        Align2::LEFT_CENTER,
                                        name,
                                        FontId::proportional(12.0),
                                        fg_bright(),
                                    );
                                    painter.text(
                                        egui::pos2(row.left() + 168.0, row.center().y),
                                        Align2::LEFT_CENTER,
                                        format!("[{}] {}", item.source, item.message),
                                        FontId::proportional(12.0),
                                        fg_primary(),
                                    );
                                    painter.text(
                                        egui::pos2(row.right() - 10.0, row.center().y),
                                        Align2::RIGHT_CENTER,
                                        format!(
                                            "{}:{}  {}",
                                            relative_display(&item.path, &app.workspace_root),
                                            item.line + 1,
                                            item.utf16_column + 1
                                        ),
                                        FontId::proportional(10.5),
                                        fg_muted(),
                                    );
                                    let response = response.on_hover_text(format!(
                                        "[{}] {}\n{}:{}:{}",
                                        item.source,
                                        item.message,
                                        item.path.display(),
                                        item.line + 1,
                                        item.utf16_column + 1
                                    ));
                                    if response.clicked() {
                                        jump_problem = Some((
                                            item.path.clone(),
                                            item.line,
                                            item.utf16_column,
                                        ));
                                    }
                                }
                            });
                    }
                }
                BottomPanelTab::Output => {
                    ui.horizontal(|ui| {
                        ui.add_space(10.0);
                        ui.label(RichText::new("Output Channels").size(11.0).color(fg_muted()));
                        ui.add_space(4.0);
                        egui::ScrollArea::horizontal()
                            .id_salt("vscode-output-channels")
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    for channel in &channel_names {
                                        let selected =
                                            active_channel.as_deref() == Some(channel.as_str());
                                        let output = app.task_outputs.get(channel);
                                        let text = if output.is_some_and(|state| state.running) {
                                            format!("● {channel}")
                                        } else {
                                            channel.clone()
                                        };
                                        if ui.selectable_label(selected, text).clicked() {
                                            select_output = Some(channel.clone());
                                        }
                                    }
                                });
                            });
                    });
                    ui.separator();
                    if let Some(output) = &output_snapshot {
                        ui.horizontal(|ui| {
                            ui.add_space(10.0);
                            if output.running {
                                ui.spinner();
                            }
                            let color = if output.running {
                                fg_primary()
                            } else if output.status.contains("Exit Code 0") {
                                Color32::from_rgb(137, 209, 133)
                            } else if output.exit_code.is_some_and(|code| code != 0) {
                                error_red()
                            } else {
                                fg_muted()
                            };
                            ui.label(
                                RichText::new(format!("{} · {}", output.channel, output.status))
                                    .size(11.0)
                                    .color(color),
                            );
                            if let Some(duration) = output.duration_ms {
                                ui.label(
                                    RichText::new(format_duration_ms(duration))
                                        .size(11.0)
                                        .color(fg_muted()),
                                );
                            }
                        });
                        let output_height = (ui.available_height() - 28.0).max(40.0);
                        egui::ScrollArea::vertical()
                            .id_salt("vscode-task-output-scroll")
                            .stick_to_bottom(true)
                            .max_height(output_height)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                let text = if output.text.is_empty() && output.running {
                                    "Waiting for task output…"
                                } else if output.text.is_empty() {
                                    "No output in this channel yet"
                                } else {
                                    output.text.as_str()
                                };
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    ui.add_space(12.0);
                                    ui.label(
                                        RichText::new(text)
                                            .monospace()
                                            .size(12.0)
                                            .color(fg_primary()),
                                    );
                                });
                            });
                    } else {
                        ui.add_space(26.0);
                        ui.vertical_centered(|ui| {
                            ui.label(
                                RichText::new(
                                    "Run a task to see its output here. Press Ctrl+Shift+B for a build task or Ctrl+Shift+P for any task.",
                                )
                                .size(12.0)
                                .color(fg_muted()),
                            );
                        });
                    }
                }
                BottomPanelTab::Terminal => {
                    let active_index = app.terminals.active_index();
                    let terminal_tabs: Vec<(usize, String, bool, bool)> = app
                        .terminals
                        .instances()
                        .iter()
                        .enumerate()
                        .map(|(index, instance)| {
                            (
                                index,
                                instance.label.clone(),
                                instance.exited,
                                instance.error.is_some(),
                            )
                        })
                        .collect();
                    let terminal_error = app
                        .terminals
                        .active()
                        .and_then(|instance| instance.error().map(str::to_string));
                    let terminal_exit = app
                        .terminals
                        .active()
                        .filter(|instance| instance.exited)
                        .and_then(|instance| instance.exit_code);
                    let terminal_search_visible = app
                        .terminals
                        .active()
                        .is_some_and(|instance| instance.search.visible);

                    ui.horizontal(|ui| {
                        ui.add_space(8.0);
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let tab_area_width = (ui.available_width() - 32.0).max(80.0);
                        egui::ScrollArea::horizontal()
                            .id_salt("vscode-terminal-tabs")
                            .max_width(tab_area_width)
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 2.0;
                                    for (index, label, exited, has_error) in &terminal_tabs {
                                        let display = if *exited {
                                            format!("{label} · Exit")
                                        } else {
                                            label.clone()
                                        };
                                        let width =
                                            (display.chars().count() as f32 * 7.2 + 54.0)
                                                .clamp(102.0, 240.0);
                                        let (rect, response) = ui.allocate_exact_size(
                                            vec2(width, 25.0),
                                            Sense::click(),
                                        );
                                        let active = *index == active_index;
                                        if active {
                                            ui.painter().rect_filled(
                                                rect,
                                                CornerRadius::ZERO,
                                                rgb(0x1f1f1f),
                                            );
                                            ui.painter().hline(
                                                rect.x_range(),
                                                rect.bottom(),
                                                Stroke::new(2.0, accent_light()),
                                            );
                                        } else if response.hovered() {
                                            ui.painter().rect_filled(
                                                rect,
                                                CornerRadius::ZERO,
                                                bg_hover(),
                                            );
                                        }
                                        let icon_color = if *has_error {
                                            error_red()
                                        } else if active {
                                            accent_light()
                                        } else {
                                            fg_muted()
                                        };
                                        ui.painter().text(
                                            egui::pos2(rect.left() + 11.0, rect.center().y),
                                            Align2::LEFT_CENTER,
                                            icon_glyph("terminal"),
                                            icon_font(13.0),
                                            icon_color,
                                        );
                                        ui.painter().text(
                                            egui::pos2(rect.left() + 29.0, rect.center().y),
                                            Align2::LEFT_CENTER,
                                            display,
                                            FontId::proportional(12.0),
                                            if active { fg_bright() } else { fg_primary() },
                                        );
                                        ui.painter().text(
                                            egui::pos2(rect.right() - 13.0, rect.center().y),
                                            Align2::CENTER_CENTER,
                                            icon_glyph("close"),
                                            icon_font(11.0),
                                            fg_muted(),
                                        );
                                        let close_hit = response.clicked()
                                            && response
                                                .interact_pointer_pos()
                                                .is_some_and(|pos| pos.x >= rect.right() - 24.0);
                                        if close_hit {
                                            close_terminal = Some(*index);
                                        } else if response.clicked() {
                                            select_terminal = Some(*index);
                                        }
                                    }
                                });
                            });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.add_space(6.0);
                            if small_icon_button(ui, "add", "New Terminal").clicked() {
                                new_terminal = true;
                            }
                            if small_icon_button(
                                ui,
                                "search",
                                if terminal_search_visible {
                                    "Close Terminal Find (Esc)"
                                } else {
                                    "Find in Terminal (Ctrl+F)"
                                },
                            )
                            .clicked()
                            {
                                if terminal_search_visible {
                                    app.terminals.close_search_active();
                                    app.terminal_focus = true;
                                } else {
                                    app.terminals.open_search_active();
                                    app.terminal_keyboard_active = false;
                                }
                            }
                        });
                    });
                    ui.separator();

                    if app
                        .terminals
                        .active()
                        .is_some_and(|instance| instance.search.visible)
                    {
                        let mut refresh_search = false;
                        let mut previous_match = false;
                        let mut next_match = false;
                        let mut close_search = false;
                        if let Some(instance) = app.terminals.active_mut() {
                            let search = &mut instance.search;
                            ui.horizontal(|ui| {
                                ui.add_space(8.0);
                                let enter = ui.input(|input| input.key_pressed(egui::Key::Enter));
                                let shift = ui.input(|input| input.modifiers.shift);
                                let input_width = (ui.available_width() - 195.0).max(130.0);
                                let response = ui.add(
                                    TextEdit::singleline(&mut search.query)
                                        .id(egui::Id::new("vscode-terminal-search-input"))
                                        .desired_width(input_width)
                                        .margin(Margin::symmetric(6, 4))
                                        .background_color(bg_input())
                                        .text_color(fg_primary())
                                        .font(FontId::monospace(12.0))
                                        .hint_text("Find in Terminal"),
                                );
                                if search.focus {
                                    response.request_focus();
                                    search.focus = false;
                                }
                                if response.changed() {
                                    refresh_search = true;
                                }
                                let count = if search.query.trim().is_empty() {
                                    String::new()
                                } else if search.matches.is_empty() {
                                    "No results".into()
                                } else {
                                    format!("{} / {}", search.selected + 1, search.matches.len())
                                };
                                ui.label(RichText::new(count).size(11.0).color(fg_muted()));
                                if small_icon_button(ui, "arrow-up", "Previous Match (Shift+Enter)").clicked()
                                {
                                    previous_match = true;
                                }
                                if small_icon_button(ui, "arrow-down", "Next Match (Enter)").clicked()
                                {
                                    next_match = true;
                                }
                                if small_icon_button(ui, "close", "Close Find (Esc)").clicked() {
                                    close_search = true;
                                }
                                if enter && (response.has_focus() || response.lost_focus()) {
                                    if shift {
                                        previous_match = true;
                                    } else {
                                        next_match = true;
                                    }
                                }
                                if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                                    close_search = true;
                                }
                            });
                        }
                        if refresh_search {
                            app.terminals.refresh_search_active(true);
                        }
                        if previous_match {
                            app.terminals.search_step_active(false);
                        }
                        if next_match {
                            app.terminals.search_step_active(true);
                        }
                        if close_search {
                            app.terminals.close_search_active();
                            app.terminal_focus = true;
                        }
                        ui.separator();
                    }

                    let surface_id = terminal_id();
                    if app.terminal_focus && app.terminals.active().is_some() {
                        app.terminal_keyboard_active = true;
                        app.terminal_focus = false;
                        ctx.memory_mut(|m| m.request_focus(surface_id));
                    }
                    let search_visible = app
                        .terminals
                        .active()
                        .is_some_and(|instance| instance.search.visible);
                    let search_scroll_row = app.terminals.active().and_then(|instance| {
                        (instance.search.visible && instance.search.scroll_to_selected)
                            .then(|| instance.search.current_match().map(|item| item.row))
                            .flatten()
                    });
                    let terminal_cols = app
                        .terminals
                        .active()
                        .map(|instance| instance.emulator.cols())
                        .unwrap_or(120);
                    let cell_width = measure_text(ui, "M", 12.5).max(1.0);
                    let surface_rect = ui.max_rect();
                    let output_height = ui.available_height().max(40.0);
                    let terminal_jobs = build_terminal_jobs(app);
                    let scroll_output = egui::ScrollArea::vertical()
                        .id_salt("vscode-terminal-scroll")
                        .stick_to_bottom(!search_visible)
                        .max_height(output_height)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            let mut row_rects = Vec::with_capacity(terminal_jobs.len());
                            if let Some(error) = &terminal_error {
                                ui.label(
                                    RichText::new(error)
                                        .monospace()
                                        .size(12.0)
                                        .color(error_red()),
                                );
                            }
                            if let Some(code) = terminal_exit {
                                ui.label(
                                    RichText::new(format!("Process exited with code {code}"))
                                        .size(11.5)
                                        .color(fg_muted()),
                                );
                            }
                            for (row_index, job) in terminal_jobs.into_iter().enumerate() {
                                let row = ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 0.0;
                                    ui.add_space(10.0);
                                    ui.label(job);
                                });
                                let rect = row.response.rect;
                                if search_scroll_row == Some(row_index) {
                                    ui.scroll_to_rect(rect, Some(Align::Center));
                                }
                                row_rects.push(rect);
                            }
                            row_rects
                        });
                    let row_rects = scroll_output.inner;
                    if search_scroll_row.is_some() {
                        app.terminals.clear_search_scroll_flag();
                    }
                    let response = ui.interact(surface_rect, surface_id, Sense::click_and_drag());
                    let ctrl_down = ui.input(|input| input.modifiers.ctrl || input.modifiers.command);
                    let hovered_link = if ctrl_down {
                        response
                            .hover_pos()
                            .or_else(|| response.interact_pointer_pos())
                            .and_then(|pointer| {
                                terminal_point_from_pointer(
                                    Some(pointer),
                                    &row_rects,
                                    cell_width,
                                    terminal_cols,
                                )
                            })
                            .and_then(|point| {
                                app.terminals
                                    .active()
                                    .and_then(|instance| instance.link_at(point.row, point.col))
                            })
                    } else {
                        None
                    };
                    if let Some(link) = &hovered_link {
                        for segment in &link.segments {
                            if let Some(row_rect) = row_rects.get(segment.row) {
                                let start_x = row_rect.left()
                                    + 10.0
                                    + segment.start_col as f32 * cell_width;
                                let end_x = row_rect.left()
                                    + 10.0
                                    + segment.end_col as f32 * cell_width;
                                ui.painter().hline(
                                    start_x..=end_x,
                                    row_rect.bottom() - 2.0,
                                    Stroke::new(1.0, accent_light()),
                                );
                            }
                        }
                    }
                    let response = if hovered_link.is_some() {
                        response.on_hover_cursor(egui::CursorIcon::PointingHand)
                    } else {
                        response
                    };
                    let shift_down = ui.input(|input| input.modifiers.shift);
                    let mouse_mode = app.terminals.active_mouse_reporting_mode();
                    let mouse_captures =
                        mouse_mode != 0 && !shift_down && !(ctrl_down && hovered_link.is_some());
                    if mouse_captures {
                        let events = ui.input(|input| input.events.clone());
                        let hovered = response.hovered();
                        for event in events {
                            match event {
                                egui::Event::PointerButton {
                                    pos,
                                    button,
                                    pressed,
                                    modifiers,
                                } => {
                                    let Some(button_code) = terminal_mouse_button_code(button)
                                    else {
                                        continue;
                                    };
                                    if !surface_rect.contains(pos) {
                                        if !pressed {
                                            app.terminal_mouse_button = None;
                                        }
                                        continue;
                                    }
                                    let Some(point) = terminal_point_from_pointer(
                                        Some(pos),
                                        &row_rects,
                                        cell_width,
                                        terminal_cols,
                                    ) else {
                                        continue;
                                    };
                                    let modifier_bits = terminal_mouse_modifier_bits(&modifiers);
                                    if pressed {
                                        app.terminal_mouse_button = Some(button_code);
                                        app.send_terminal_mouse_event(
                                            point,
                                            button_code,
                                            false,
                                            true,
                                            modifier_bits,
                                        );
                                    } else {
                                        let released = app
                                            .terminal_mouse_button
                                            .take()
                                            .unwrap_or(button_code);
                                        app.send_terminal_mouse_event(
                                            point,
                                            released,
                                            false,
                                            false,
                                            modifier_bits,
                                        );
                                    }
                                }
                                egui::Event::PointerMoved(pos) => {
                                    if !hovered && app.terminal_mouse_button.is_none() {
                                        continue;
                                    }
                                    let mode = app.terminals.active_mouse_reporting_mode();
                                    let (motion, button) = if mode == 1003 {
                                        (true, app.terminal_mouse_button.unwrap_or(3))
                                    } else if mode == 1002 {
                                        match app.terminal_mouse_button {
                                            Some(button) if button <= 2 => (true, button),
                                            _ => continue,
                                        }
                                    } else {
                                        continue;
                                    };
                                    let Some(point) = terminal_point_from_pointer(
                                        Some(pos),
                                        &row_rects,
                                        cell_width,
                                        terminal_cols,
                                    ) else {
                                        continue;
                                    };
                                    let modifier_bits = ui.input(|input| {
                                        terminal_mouse_modifier_bits(&input.modifiers)
                                    });
                                    app.send_terminal_mouse_event(
                                        point,
                                        button,
                                        motion,
                                        true,
                                        modifier_bits,
                                    );
                                }
                                egui::Event::MouseWheel {
                                    delta, modifiers, ..
                                } => {
                                    let button = if delta.y > 0.0 {
                                        64u8
                                    } else if delta.y < 0.0 {
                                        65
                                    } else if delta.x > 0.0 {
                                        66
                                    } else if delta.x < 0.0 {
                                        67
                                    } else {
                                        continue;
                                    };
                                    let Some(pos) = response.hover_pos() else {
                                        continue;
                                    };
                                    let Some(point) = terminal_point_from_pointer(
                                        Some(pos),
                                        &row_rects,
                                        cell_width,
                                        terminal_cols,
                                    ) else {
                                        continue;
                                    };
                                    app.send_terminal_mouse_event(
                                        point,
                                        button,
                                        false,
                                        true,
                                        terminal_mouse_modifier_bits(&modifiers),
                                    );
                                }
                                _ => {}
                            }
                        }
                    }
                    if !mouse_captures && response.drag_started() {
                        // egui only reports drag_started after the pointer passes
                        // its drag threshold; anchor at the original press point so
                        // the first selected characters are not lost.
                        let anchor_pos = ctx
                            .input(|input| input.pointer.press_origin())
                            .or_else(|| response.interact_pointer_pos());
                        if let Some(point) = terminal_point_from_pointer(
                            anchor_pos,
                            &row_rects,
                            cell_width,
                            terminal_cols,
                        ) {
                            if let Some(instance) = app.terminals.active_mut() {
                                instance.selection = Some(crate::terminals::TerminalSelection {
                                    anchor: point,
                                    focus: point,
                                    dragging: true,
                                });
                            }
                            app.terminal_keyboard_active = true;
                            app.terminal_focus = false;
                            ctx.memory_mut(|m| m.request_focus(surface_id));
                        }
                    }
                    if !mouse_captures && response.dragged() {
                        if let Some(point) = terminal_point_from_pointer(
                            response.interact_pointer_pos(),
                            &row_rects,
                            cell_width,
                            terminal_cols,
                        ) {
                            if let Some(selection) = app
                                .terminals
                                .active_mut()
                                .and_then(|instance| instance.selection.as_mut())
                            {
                                selection.focus = point;
                                selection.dragging = true;
                            }
                        }
                    }
                    if !mouse_captures && response.drag_stopped() {
                        let empty = app
                            .terminals
                            .active_mut()
                            .and_then(|instance| instance.selection.as_mut())
                            .is_some_and(|selection| {
                                selection.dragging = false;
                                selection.anchor == selection.focus
                            });
                        if empty {
                            app.terminals.clear_selection_active();
                        }
                    }
                    if response.clicked() && app.terminals.active().is_some() {
                        let mut opened_link = false;
                        if ctrl_down {
                            if let Some(link) = &hovered_link {
                                app.open_terminal_link(link, ctx);
                                opened_link = true;
                            }
                        }
                        if !opened_link {
                            if !mouse_captures && response.interact_pointer_pos().is_some() {
                                app.terminals.clear_selection_active();
                            }
                            app.terminal_keyboard_active = true;
                            app.terminal_focus = false;
                            ctx.memory_mut(|m| m.request_focus(surface_id));
                            app.status = if mouse_captures {
                                "Terminal focused: mouse events are sent to the foreground program; Shift+drag selects text, Ctrl+Click opens links, Ctrl+F finds".into()
                            } else {
                                "Terminal focused: drag to select and press Ctrl+Shift+C to copy, Ctrl+F to find, Ctrl+Click to open links, Ctrl+C to interrupt".into()
                            };
                        }
                    }
                }
                BottomPanelTab::DebugConsole => {
                    {
                        let lines = app
                            .debug
                            .session()
                            .map(|session| session.console())
                            .unwrap_or(&[]);
                        let console_height = (ui.available_height() - 38.0).max(36.0);
                        egui::ScrollArea::vertical()
                            .id_salt("vscode-debug-console-scroll")
                            .stick_to_bottom(true)
                            .max_height(console_height)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                if lines.is_empty() {
                                    ui.add_space(10.0);
                                    ui.horizontal(|ui| {
                                        ui.add_space(12.0);
                                        ui.label(
                                            RichText::new(
                                                "Program output, adapter messages and evaluation results appear here after debugging starts.",
                                            )
                                            .size(12.0)
                                            .color(fg_muted()),
                                        );
                                    });
                                }
                                for line in lines {
                                    let text = line.text.trim_end_matches('\n');
                                    if text.is_empty() {
                                        continue;
                                    }
                                    let color = match line.category {
                                        ConsoleCategory::Stdout => fg_primary(),
                                        ConsoleCategory::Stderr => error_red(),
                                        ConsoleCategory::Important => accent_light(),
                                        ConsoleCategory::Telemetry => fg_muted(),
                                        ConsoleCategory::System => rgb(0x9cdcfe),
                                        ConsoleCategory::Console => rgb(0xd4d4d4),
                                    };
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 0.0;
                                        ui.add_space(10.0);
                                        ui.label(
                                            RichText::new(text)
                                                .monospace()
                                                .size(12.0)
                                                .color(color),
                                        );
                                    });
                                }
                            });
                    }
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.add_space(10.0);
                        ui.label(
                            RichText::new(icon_glyph("chevron-right"))
                                .font(icon_font(12.0))
                                .color(accent_light()),
                        );
                        let active = app.debug.is_active();
                        let enter = ui.input(|input| input.key_pressed(egui::Key::Enter));
                        let input_width = (ui.available_width() - 16.0).max(120.0);
                        let response = ui.add_enabled(
                            active,
                            TextEdit::singleline(&mut app.debug.console_input)
                                .id(egui::Id::new("vscode-debug-console-input"))
                                .desired_width(input_width)
                                .margin(Margin::symmetric(6, 4))
                                .background_color(rgb(0x1f1f1f))
                                .text_color(fg_primary())
                                .font(FontId::monospace(12.0))
                                .hint_text(if active {
                                    "Enter an expression and press Enter to evaluate"
                                } else {
                                    "Start debugging to enter expressions here"
                                }),
                        );
                        if app.debug.console_focus_requested && active {
                            response.request_focus();
                            app.debug.console_focus_requested = false;
                        }
                        if active && enter && (response.has_focus() || response.lost_focus()) {
                            submit_debug_console = true;
                        }
                    });
                }
            }
        });

    if let Some(tab) = select_tab {
        app.show_bottom_panel(tab);
    }
    if let Some(channel) = select_output {
        app.active_output_channel = Some(channel);
    }
    if clear_output {
        app.clear_active_output();
    }
    if terminate_task {
        app.terminate_active_task();
    }
    if let Some(index) = select_terminal {
        app.activate_terminal(index);
    }
    if let Some(index) = close_terminal {
        app.close_terminal(index);
    }
    if clear_terminal {
        app.clear_terminal();
    }
    if clear_debug_console {
        app.debug.clear_console();
    }
    if submit_debug_console {
        app.debug.submit_console_input();
        app.debug.console_focus_requested = true;
    }
    if new_terminal {
        app.new_terminal();
    }
    if let Some((path, line, column)) = jump_problem {
        app.goto_problem(path, line, column);
    }
    if close {
        app.bottom_panel = None;
        app.terminal_keyboard_active = false;
        app.debug.console_focus_requested = false;
        app.overlay_was_open = true;
        ctx.memory_mut(|m| m.request_focus(editor_id()));
    }
}

const EDITOR_SPLITTER_WIDTH: f32 = 5.0;

#[derive(Debug, Clone)]
struct TabStripItem {
    title: String,
    dirty: bool,
    preview: bool,
    active: bool,
}

#[derive(Debug, Clone, Default)]
struct TabStripSnapshot {
    items: Vec<TabStripItem>,
}

#[derive(Debug, Clone, Copy)]
struct CrossGroupDrop {
    source_side: EditorGroupSide,
    source_index: usize,
    target_index: usize,
}

#[derive(Debug, Default)]
struct TabStripActions {
    activate: Option<usize>,
    pin: Option<usize>,
    close: Option<usize>,
    drag_start: Option<usize>,
    reorder: Option<(usize, usize)>,
    cross_move: Option<CrossGroupDrop>,
    pointer_released: bool,
}

fn split_pane_rects(
    rect: egui::Rect,
    ratio: f32,
    splitter_width: f32,
) -> (egui::Rect, egui::Rect, egui::Rect) {
    let splitter_width = splitter_width.min(rect.width().max(0.0));
    let usable = (rect.width() - splitter_width).max(0.0);
    let ratio = if ratio.is_finite() {
        ratio.clamp(0.25, 0.75)
    } else {
        0.5
    };
    let left_width = usable * ratio;
    let separator = egui::Rect::from_min_max(
        egui::pos2(rect.left() + left_width, rect.top()),
        egui::pos2(rect.left() + left_width + splitter_width, rect.bottom()),
    );
    let left = egui::Rect::from_min_max(rect.min, egui::pos2(separator.left(), rect.bottom()));
    let right = egui::Rect::from_min_max(egui::pos2(separator.right(), rect.top()), rect.max);
    (left, right, separator)
}

fn snapshot_tab_strip(tabs: &TabManager, document: &DocumentState) -> TabStripSnapshot {
    let active_index = tabs.active_index();
    TabStripSnapshot {
        items: (0..tabs.len())
            .map(|index| TabStripItem {
                title: tabs.title(index).unwrap_or_else(|| "untitled".into()),
                dirty: tabs.is_dirty(index, document),
                preview: tabs.is_preview(index),
                active: index == active_index,
            })
            .collect(),
    }
}

fn render_tab_strip_ui(
    ui: &mut egui::Ui,
    snapshot: &TabStripSnapshot,
    side: EditorGroupSide,
    group_active: bool,
    drag_source: Option<(EditorGroupSide, usize)>,
    allow_drag: bool,
) -> TabStripActions {
    let mut actions = TabStripActions {
        pointer_released: ui.input(|input| input.pointer.any_released()),
        ..Default::default()
    };
    let rect = ui.max_rect();
    ui.set_clip_rect(rect);
    ui.spacing_mut().item_spacing.x = 0.0;
    ui.horizontal_centered(|ui| {
        for (index, item) in snapshot.items.iter().enumerate() {
            let width = (item.title.chars().count() as f32 * 7.5 + 78.0).clamp(120.0, 250.0);
            let sense = if allow_drag {
                Sense::click_and_drag()
            } else {
                Sense::click()
            };
            let (tab_rect, response) = ui.allocate_exact_size(vec2(width, H_TAB), sense);
            let selected = group_active && item.active;
            if selected {
                ui.painter()
                    .rect_filled(tab_rect, CornerRadius::ZERO, bg_editor());
                ui.painter().rect_filled(
                    egui::Rect::from_min_size(tab_rect.left_top(), vec2(tab_rect.width(), 1.0)),
                    CornerRadius::ZERO,
                    accent(),
                );
            } else if response.hovered() {
                ui.painter()
                    .rect_filled(tab_rect, CornerRadius::ZERO, rgb(0x1f1f1f));
            }
            if allow_drag {
                if let Some((source_side, from)) = drag_source {
                    if source_side == side {
                        if from != index && response.contains_pointer() {
                            let indicator_x = if from < index {
                                tab_rect.right()
                            } else {
                                tab_rect.left()
                            };
                            ui.painter().rect_filled(
                                egui::Rect::from_min_max(
                                    egui::pos2(indicator_x - 1.5, tab_rect.top()),
                                    egui::pos2(indicator_x + 1.5, tab_rect.bottom()),
                                ),
                                CornerRadius::ZERO,
                                accent(),
                            );
                        }
                        if actions.pointer_released && response.contains_pointer() {
                            actions.reorder = Some((from, index));
                        }
                    } else if response.contains_pointer() {
                        let pointer_x = ui.input(|input| {
                            input
                                .pointer
                                .interact_pos()
                                .map_or(tab_rect.left(), |pos| pos.x)
                        });
                        let after = pointer_x > tab_rect.center().x;
                        let indicator_x = if after {
                            tab_rect.right()
                        } else {
                            tab_rect.left()
                        };
                        ui.painter().rect_filled(
                            egui::Rect::from_min_max(
                                egui::pos2(indicator_x - 1.5, tab_rect.top()),
                                egui::pos2(indicator_x + 1.5, tab_rect.bottom()),
                            ),
                            CornerRadius::ZERO,
                            accent_light(),
                        );
                        if actions.pointer_released {
                            actions.cross_move = Some(CrossGroupDrop {
                                source_side,
                                source_index: from,
                                target_index: index + usize::from(after),
                            });
                        }
                    }
                }
            }
            ui.painter().vline(
                tab_rect.right(),
                tab_rect.y_range(),
                Stroke::new(1.0, bg_border()),
            );
            let icon_color = file_icon_color(&item.title);
            ui.painter().text(
                egui::pos2(tab_rect.left() + 12.0, tab_rect.center().y),
                Align2::LEFT_CENTER,
                icon_glyph("file"),
                icon_font(13.0),
                icon_color,
            );
            let text_color = if selected { fg_bright() } else { fg_muted() };
            paint_tab_title(
                ui.painter(),
                egui::pos2(tab_rect.left() + 28.0, tab_rect.center().y),
                &item.title,
                text_color,
                item.preview,
            );
            let close_rect = egui::Rect::from_min_size(
                egui::pos2(tab_rect.right() - 28.0, tab_rect.top() + 7.0),
                vec2(20.0, 20.0),
            );
            let close_response = ui.interact(
                close_rect,
                ui.make_persistent_id(("vscode-tab-close", side, index)),
                Sense::click(),
            );
            let (symbol, symbol_font) = if item.dirty {
                (icon_glyph("circle-small-filled"), icon_font(11.0))
            } else {
                (icon_glyph("close"), icon_font(15.0))
            };
            let symbol_color = if close_response.hovered() {
                fg_bright()
            } else {
                fg_muted()
            };
            ui.painter().text(
                close_rect.center(),
                Align2::CENTER_CENTER,
                symbol,
                symbol_font,
                symbol_color,
            );
            if allow_drag && response.drag_started() {
                actions.drag_start = Some(index);
            }
            if close_response.clicked() {
                actions.close = Some(index);
            } else if response.double_clicked() {
                actions.activate = Some(index);
                actions.pin = Some(index);
            } else if response.clicked() {
                actions.activate = Some(index);
            }
            if item.preview {
                response.on_hover_text("Preview tab: edit or double-click to pin");
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add_space(8.0);
            ui.label(
                RichText::new(icon_glyph("ellipsis"))
                    .font(icon_font(16.0))
                    .color(fg_muted()),
            );
            ui.add_space(8.0);
        });
    });
    if allow_drag {
        if let Some((source_side, from)) = drag_source {
            if source_side != side {
                let pointer_in_strip = ui.input(|input| {
                    input
                        .pointer
                        .interact_pos()
                        .is_some_and(|pos| rect.contains(pos))
                });
                if pointer_in_strip {
                    let indicator_x = (rect.right() - 7.0).max(rect.left() + 2.0);
                    ui.painter().rect_filled(
                        egui::Rect::from_min_max(
                            egui::pos2(indicator_x - 1.5, rect.top()),
                            egui::pos2(indicator_x + 1.5, rect.bottom()),
                        ),
                        CornerRadius::ZERO,
                        accent_light(),
                    );
                    if actions.pointer_released && actions.cross_move.is_none() {
                        actions.cross_move = Some(CrossGroupDrop {
                            source_side,
                            source_index: from,
                            target_index: snapshot.items.len(),
                        });
                    }
                }
            }
        }
    }
    actions
}

fn apply_tab_strip_actions(app: &mut EditorApp, side: EditorGroupSide, actions: TabStripActions) {
    let split = app.has_split_editor();
    let has_interaction = actions.activate.is_some()
        || actions.pin.is_some()
        || actions.close.is_some()
        || actions.drag_start.is_some()
        || actions.reorder.is_some();
    if split && side != app.active_editor_group && has_interaction {
        app.focus_editor_group(side, None, None);
    }
    if split && side != app.active_editor_group {
        return;
    }
    if let Some(from) = actions.drag_start {
        app.tab_drag = (!actions.pointer_released).then_some(from);
        app.tab_drag_group = side;
    }
    if let Some((from, to)) = actions.reorder {
        app.tabs.reorder(from, to);
        app.tab_drag = None;
    } else if actions.pointer_released {
        app.tab_drag = None;
    }
    if let Some(index) = actions.pin {
        app.tabs.pin(index);
    }
    if let Some(index) = actions.activate {
        app.activate_tab(index);
    }
    if let Some(index) = actions.close {
        app.close_tab(index);
    }
}

fn render_tabs(app: &mut EditorApp, ui: &mut egui::Ui, ctx: &egui::Context) {
    let split = app.has_split_editor();
    let active_side = app.active_editor_group;
    let split_ratio = app.editor_split_ratio;
    let drag_source = app.tab_drag.map(|from| (app.tab_drag_group, from));
    let active_snapshot = snapshot_tab_strip(&app.tabs, &app.document);
    let inactive_snapshot = if split {
        app.inactive_tabs
            .as_ref()
            .zip(app.inactive_document.as_ref())
            .map(|(tabs, document)| snapshot_tab_strip(tabs, document))
    } else {
        None
    };
    let mut left_actions = TabStripActions::default();
    let mut right_actions = TabStripActions::default();

    egui::Panel::top("vscode-tabs")
        .exact_size(H_TAB)
        .frame(frame_fill(bg_tab_inactive()))
        .show_separator_line(false)
        .show(ui, |ui| {
            let rect = ui.max_rect();
            ui.painter()
                .rect_filled(rect, CornerRadius::ZERO, bg_tab_inactive());
            if !split {
                #[cfg(test)]
                {
                    app.last_tab_pane_rects = None;
                }
                left_actions =
                    render_tab_strip_ui(ui, &active_snapshot, active_side, true, drag_source, true);
            } else {
                let (left_rect, right_rect, separator) =
                    split_pane_rects(rect, split_ratio, EDITOR_SPLITTER_WIDTH);
                #[cfg(test)]
                {
                    app.last_tab_pane_rects = Some((left_rect, right_rect));
                }
                let left_group_active = active_side == EditorGroupSide::Left;
                let left_snapshot = if left_group_active {
                    &active_snapshot
                } else {
                    inactive_snapshot.as_ref().unwrap_or(&active_snapshot)
                };
                let right_snapshot = if left_group_active {
                    inactive_snapshot.as_ref().unwrap_or(&active_snapshot)
                } else {
                    &active_snapshot
                };
                left_actions = ui
                    .scope_builder(egui::UiBuilder::new().max_rect(left_rect), |ui| {
                        render_tab_strip_ui(
                            ui,
                            left_snapshot,
                            EditorGroupSide::Left,
                            left_group_active,
                            drag_source,
                            true,
                        )
                    })
                    .inner;
                right_actions = ui
                    .scope_builder(egui::UiBuilder::new().max_rect(right_rect), |ui| {
                        render_tab_strip_ui(
                            ui,
                            right_snapshot,
                            EditorGroupSide::Right,
                            !left_group_active,
                            drag_source,
                            true,
                        )
                    })
                    .inner;
                ui.painter().rect_filled(
                    egui::Rect::from_min_max(
                        egui::pos2(separator.left(), rect.top()),
                        egui::pos2(separator.right(), rect.bottom()),
                    ),
                    CornerRadius::ZERO,
                    bg_border(),
                );
            }
            ui.painter()
                .hline(rect.x_range(), rect.bottom(), Stroke::new(1.0, bg_border()));
        });

    if let Some(drop) = left_actions.cross_move.or(right_actions.cross_move) {
        let target = if left_actions.cross_move.is_some() {
            EditorGroupSide::Left
        } else {
            EditorGroupSide::Right
        };
        app.tab_drag = None;
        if app.move_tab_between_groups(
            drop.source_side,
            drop.source_index,
            target,
            drop.target_index,
        ) {
            let _ = ctx;
            return;
        }
    }
    apply_tab_strip_actions(app, EditorGroupSide::Left, left_actions);
    if split {
        apply_tab_strip_actions(app, EditorGroupSide::Right, right_actions);
    }
    let _ = ctx;
}

fn paint_tab_title(
    painter: &egui::Painter,
    center_left: egui::Pos2,
    title: &str,
    color: Color32,
    preview: bool,
) {
    let job = LayoutJob::single_section(
        title.to_owned(),
        egui::TextFormat {
            font_id: FontId::proportional(13.0),
            color,
            italics: preview,
            ..Default::default()
        },
    );
    let galley = painter.layout_job(job);
    let pos = egui::pos2(center_left.x, center_left.y - galley.size().y * 0.5);
    painter.galley(pos, galley, color);
}

fn file_icon_color(name: &str) -> Color32 {
    if name.ends_with(".rs") {
        rgb(0xd7ba7d)
    } else if name.ends_with(".md") {
        accent_light()
    } else if name.ends_with(".json") || name.ends_with(".toml") {
        warning_orange()
    } else {
        fg_muted()
    }
}

fn render_breadcrumb_pane(ui: &mut egui::Ui, document: &DocumentState, workspace_root: &Path) {
    ui.spacing_mut().item_spacing.x = 0.0;
    ui.horizontal_centered(|ui| {
        ui.add_space(16.0);
        let display = relative_display(&document.path, workspace_root);
        let parts: Vec<&str> = display.split('/').filter(|part| !part.is_empty()).collect();
        for (index, part) in parts.iter().enumerate() {
            let last = index + 1 == parts.len();
            let color = if last { fg_primary() } else { fg_muted() };
            ui.label(RichText::new(*part).size(11.5).color(color));
            if !last {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(icon_glyph("chevron-right"))
                        .font(icon_font(12.0))
                        .color(fg_icon()),
                );
                ui.add_space(4.0);
            }
        }
    });
}

fn render_breadcrumb(app: &mut EditorApp, ui: &mut egui::Ui) {
    let split = app.has_split_editor();
    let active_side = app.active_editor_group;
    let split_ratio = app.editor_split_ratio;
    egui::Panel::top("vscode-breadcrumb")
        .exact_size(H_BREADCRUMB)
        .frame(frame_fill(bg_editor()))
        .show_separator_line(false)
        .show(ui, |ui| {
            let rect = ui.max_rect();
            if !split {
                render_breadcrumb_pane(ui, &app.document, &app.workspace_root);
                return;
            }
            let (left_rect, right_rect, separator) =
                split_pane_rects(rect, split_ratio, EDITOR_SPLITTER_WIDTH);
            let left_document = if active_side == EditorGroupSide::Left {
                &app.document
            } else {
                app.inactive_document.as_ref().unwrap_or(&app.document)
            };
            let right_document = if active_side == EditorGroupSide::Right {
                &app.document
            } else {
                app.inactive_document.as_ref().unwrap_or(&app.document)
            };
            ui.scope_builder(egui::UiBuilder::new().max_rect(left_rect), |ui| {
                ui.set_clip_rect(left_rect);
                render_breadcrumb_pane(ui, left_document, &app.workspace_root);
            });
            ui.scope_builder(egui::UiBuilder::new().max_rect(right_rect), |ui| {
                ui.set_clip_rect(right_rect);
                ui.painter()
                    .rect_filled(right_rect, CornerRadius::ZERO, bg_editor());
                render_breadcrumb_pane(ui, right_document, &app.workspace_root);
            });
            ui.painter()
                .rect_filled(separator, CornerRadius::ZERO, bg_border());
        });
}

struct InactiveEditorRender {
    scroll_offset: f32,
    click: Option<Point>,
}

fn render_active_editor_pane(
    app: &mut EditorApp,
    ui: &mut egui::Ui,
    editor_rect: egui::Rect,
    ctx: &egui::Context,
    minimap_config: &MinimapConfig,
) {
    let right_reserve = if minimap_config.enabled {
        MINIMAP_WIDTH
    } else {
        OVERVIEW_RULER_WIDTH
    };
    let content_rect = egui::Rect::from_min_max(
        editor_rect.min,
        egui::pos2(
            (editor_rect.right() - right_reserve).max(editor_rect.left() + 120.0),
            editor_rect.bottom(),
        ),
    );
    #[cfg(test)]
    {
        app.last_editor_content_rect = Some(content_rect);
    }
    let line_height = app.line_height();
    let row_count = app.editor_row_count();
    let mut scroll = egui::ScrollArea::vertical()
        .id_salt("vscode-editor-scroll")
        .content_margin(egui::Margin::ZERO)
        .auto_shrink([false, false]);
    if let Some(offset) = app.pending_editor_scroll.take() {
        scroll = scroll.vertical_scroll_offset(offset);
    }
    let scroll_output = ui
        .scope_builder(egui::UiBuilder::new().max_rect(content_rect), |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            scroll.show_rows(ui, line_height, row_count, |ui, range| {
                let visible = app.visible_buffer_lines_for_rows(range.clone());
                app.visible_lines = visible;
                for index in range {
                    app.render_editor_row(ui, index);
                }
            })
        })
        .inner;
    app.editor_scroll_offset = scroll_output.state.offset().y;
    app.handle_editor_pointer_drag(ui, ctx, content_rect);
    if let Some(cursor) = app.pending_cursor.take() {
        app.cancel_snippet_session();
        app.column_selection = None;
        app.column_drag_origin = None;
        app.selection_drag_origin = None;
        app.document.cursor = cursor;
        app.document.anchor = cursor;
        app.document.extra_selections.clear();
        app.document.view.set_cursor(cursor);
        app.ensure_cursor_visible = true;
        app.status = format!("Cursor {cursor}");
        ctx.memory_mut(|m| m.request_focus(editor_id()));
    }

    render_editor_minimap(app, ui, editor_rect, minimap_config);

    if ctx.input(|i| i.pointer.any_click()) {
        if let Some(pointer) = ctx.input(|i| i.pointer.interact_pos()) {
            if content_rect.contains(pointer) {
                ctx.memory_mut(|m| m.request_focus(editor_id()));
            }
        }
    }
}

fn render_inactive_editor_pane(
    ui: &mut egui::Ui,
    pane_rect: egui::Rect,
    document: &DocumentState,
    show_line_numbers: bool,
    font_size: f32,
    line_height: f32,
    pending_scroll: Option<f32>,
) -> InactiveEditorRender {
    let theme = document.view.theme().clone();
    let line_count = document.view.line_count().max(1);
    let gutter_width = (font_size * 3.8).max(48.0);
    let text_x = if show_line_numbers { gutter_width } else { 8.0 };
    let mut clicked = None;
    let mut scroll = egui::ScrollArea::vertical()
        .id_salt("vscode-editor-scroll-inactive")
        .content_margin(egui::Margin::ZERO)
        .auto_shrink([false, false]);
    if let Some(offset) = pending_scroll {
        scroll = scroll.vertical_scroll_offset(offset);
    }
    let scroll_output = ui
        .scope_builder(egui::UiBuilder::new().max_rect(pane_rect), |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            scroll.show_rows(ui, line_height, line_count, |ui, range| {
                for index in range {
                    let line = document.view.render_line(index);
                    let (rect, response) = ui.allocate_exact_size(
                        egui::vec2(ui.available_width().max(160.0), line_height),
                        Sense::click(),
                    );
                    let painter = ui.painter().with_clip_rect(pane_rect);
                    if line.is_cursor_line {
                        painter.rect_filled(
                            rect,
                            CornerRadius::ZERO,
                            theme.cursor_line_bg.into_color32(),
                        );
                    }
                    if show_line_numbers {
                        painter.text(
                            egui::pos2(rect.left() + gutter_width - 14.0, rect.center().y),
                            Align2::RIGHT_CENTER,
                            line.number.to_string(),
                            FontId::monospace(font_size),
                            theme.gutter_fg.into_color32(),
                        );
                    }
                    let job = build_line_job_with_semantic_overlays(&line, &theme, font_size, &[]);
                    let galley = painter.layout_job(job);
                    let text_pos = egui::pos2(
                        rect.left() + text_x,
                        rect.center().y - galley.size().y * 0.5,
                    );
                    painter.galley(text_pos, galley, theme.default_fg.into_color32());
                    if line.is_cursor_line {
                        let text = line.text();
                        let prefix = prefix_chars(&text, document.cursor.column as usize);
                        let caret_x = rect.left() + text_x + measure_text(ui, &prefix, font_size);
                        painter.rect_filled(
                            egui::Rect::from_min_size(
                                egui::pos2(caret_x, rect.top() + 3.0),
                                vec2(2.0, (line_height - 6.0).max(8.0)),
                            ),
                            CornerRadius::ZERO,
                            theme.default_fg.into_color32(),
                        );
                    }
                    if response.clicked() {
                        if let Some(pointer) = response.interact_pointer_pos() {
                            let col = column_at_x(
                                ui,
                                &line.text(),
                                pointer.x - rect.left() - text_x,
                                font_size,
                            );
                            clicked = Some(Point::new(index as u32, col));
                        }
                    }
                }
            })
        })
        .inner;
    InactiveEditorRender {
        scroll_offset: scroll_output.state.offset().y,
        click: clicked,
    }
}

fn render_editor(app: &mut EditorApp, ui: &mut egui::Ui, ctx: &egui::Context) {
    let minimap_config = MinimapConfig::from_settings(&app.settings);
    if minimap_config.enabled {
        app.minimap.ensure_cache(&app.document, &minimap_config);
    }
    app.ensure_inline_diff_layout();

    egui::CentralPanel::default()
        .frame(egui::Frame::NONE.fill(bg_editor()))
        .show(ui, |ui| {
            let editor_rect = ui.max_rect();
            if !app.has_split_editor() {
                #[cfg(test)]
                {
                    app.last_editor_pane_rects = None;
                }
                render_active_editor_pane(app, ui, editor_rect, ctx, &minimap_config);
                return;
            }
            let (left_rect, right_rect, separator) =
                split_pane_rects(editor_rect, app.editor_split_ratio, EDITOR_SPLITTER_WIDTH);
            ui.painter()
                .rect_filled(left_rect, CornerRadius::ZERO, bg_editor());
            ui.painter()
                .rect_filled(right_rect, CornerRadius::ZERO, bg_editor());
            #[cfg(test)]
            {
                app.last_editor_pane_rects = Some((left_rect, right_rect));
            }
            let active_side = app.active_editor_group;
            let inactive_side = active_side.other();
            let inactive_rect = if inactive_side == EditorGroupSide::Left {
                left_rect
            } else {
                right_rect
            };
            let active_rect = if active_side == EditorGroupSide::Left {
                left_rect
            } else {
                right_rect
            };
            let pending_inactive = app.pending_inactive_scroll.take();
            let inactive_result = app.inactive_document.as_ref().map(|document| {
                render_inactive_editor_pane(
                    ui,
                    inactive_rect,
                    document,
                    app.show_line_numbers,
                    app.font_size(),
                    app.line_height(),
                    pending_inactive,
                )
            });
            if let Some(result) = inactive_result {
                app.inactive_scroll_offset = result.scroll_offset;
                render_active_editor_pane(app, ui, active_rect, ctx, &minimap_config);
                let response = ui
                    .interact(
                        separator,
                        egui::Id::new("vscode-editor-splitter"),
                        Sense::click_and_drag(),
                    )
                    .on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
                ui.painter().rect_filled(
                    separator,
                    CornerRadius::ZERO,
                    if response.hovered() || response.dragged() {
                        accent()
                    } else {
                        bg_border()
                    },
                );
                if response.dragged() {
                    if let Some(pointer) = response.interact_pointer_pos() {
                        app.editor_split_ratio = ((pointer.x - editor_rect.left())
                            / editor_rect.width().max(1.0))
                        .clamp(0.25, 0.75);
                        ctx.request_repaint();
                    }
                }
                if let Some(click) = result.click {
                    app.focus_editor_group(inactive_side, Some(click), Some(result.scroll_offset));
                    ctx.memory_mut(|m| m.request_focus(editor_id()));
                    ctx.request_repaint();
                }
            } else {
                render_active_editor_pane(app, ui, active_rect, ctx, &minimap_config);
            }
        });
}

fn render_editor_minimap(
    app: &mut EditorApp,
    ui: &mut egui::Ui,
    editor_rect: egui::Rect,
    config: &MinimapConfig,
) {
    let width = if config.enabled {
        MINIMAP_WIDTH
    } else {
        OVERVIEW_RULER_WIDTH
    };
    if editor_rect.width() <= width + 120.0 || editor_rect.height() < 20.0 {
        app.minimap.last_rect = None;
        app.minimap.last_rendered_samples = 0;
        app.minimap.last_overview_marks = 0;
        return;
    }
    let rect = egui::Rect::from_min_max(
        egui::pos2(editor_rect.right() - width, editor_rect.top()),
        editor_rect.max,
    );
    app.minimap.last_rect = Some(rect);
    let response = ui
        .interact(
            rect,
            egui::Id::new("vscode-editor-minimap"),
            Sense::click_and_drag(),
        )
        .on_hover_text("Click or drag to navigate the document");
    let painter = ui.painter().with_clip_rect(rect);
    let line_count = app.document.view.line_count().max(1);
    let text_right = (rect.right() - OVERVIEW_RULER_WIDTH).max(rect.left() + 1.0);
    let text_left = rect.left() + 3.0;

    if config.enabled {
        painter.rect_filled(rect, CornerRadius::ZERO, rgb(0x1c1c1c));
    }
    if config.enabled {
        if let Some(mesh) = app.minimap.ensure_mesh(rect, text_left, text_right, config) {
            painter.add(mesh);
        }
    }
    app.minimap.last_rendered_samples = if config.enabled {
        app.minimap.cache_len()
    } else {
        0
    };

    let viewport_height = editor_rect.height().max(1.0);
    let line_height = app.line_height();
    let row_count = app.editor_row_count().max(1);
    let content_height = (row_count as f32 * line_height).max(viewport_height);
    let max_scroll = (content_height - viewport_height).max(0.0);
    let slider_visible = config.enabled
        && max_scroll > 0.5
        && (config.show_slider == MinimapShowSlider::Always
            || response.hovered()
            || response.dragged()
            || response.is_pointer_button_down_on());
    if slider_visible {
        let slider_height =
            (rect.height() * viewport_height / content_height).clamp(20.0, rect.height());
        let travel = (rect.height() - slider_height).max(0.0);
        let slider_top =
            rect.top() + (app.editor_scroll_offset / max_scroll).clamp(0.0, 1.0) * travel;
        let slider_rect = egui::Rect::from_min_size(
            egui::pos2(rect.left() + 1.0, slider_top),
            vec2((text_right - rect.left() - 2.0).max(4.0), slider_height),
        );
        let active = response.dragged() || response.is_pointer_button_down_on();
        painter.rect_filled(
            slider_rect,
            CornerRadius::same(2),
            Color32::from_rgba_unmultiplied(121, 121, 121, if active { 90 } else { 42 }),
        );
        painter.rect_stroke(
            slider_rect,
            CornerRadius::same(2),
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(160, 160, 160, 120)),
            egui::StrokeKind::Inside,
        );
    }

    if config.enabled || config.overview_ruler_border {
        painter.vline(
            text_right,
            rect.y_range(),
            Stroke::new(1.0, Color32::from_rgb(0x2b, 0x2b, 0x2b)),
        );
    }

    let mut marks: Vec<(usize, Color32, f32)> = Vec::new();
    for hunk in app.quick_diff.hunks() {
        let line = hunk.new_start.max(1).saturating_sub(1) as usize;
        let color = if hunk.old_lines == 0 {
            Color32::from_rgb(0x48, 0x7e, 0x02)
        } else if hunk.new_lines == 0 {
            Color32::from_rgb(0xf4, 0x87, 0x71)
        } else {
            Color32::from_rgb(0x1b, 0x81, 0xa8)
        };
        marks.push((line, color, 3.0));
    }
    if let Some(diagnostics) = app.lsp.diagnostics.get(&app.document.path) {
        for diagnostic in diagnostics {
            let color = match diagnostic.severity {
                1 => Color32::from_rgb(0xf1, 0x4c, 0x4c),
                2 => Color32::from_rgb(0xcc, 0xa7, 0x00),
                3 => Color32::from_rgb(0x37, 0x94, 0xff),
                _ => Color32::from_rgb(0xb6, 0xb6, 0xb6),
            };
            marks.push((diagnostic.start_line as usize, color, 2.0));
        }
    }
    let mark_x = rect.right() - OVERVIEW_RULER_WIDTH + 3.0;
    let mark_width = (OVERVIEW_RULER_WIDTH - 5.0).max(2.0);
    for (line, color, height) in &marks {
        let y = overview_y(*line, line_count, rect);
        painter.rect_filled(
            egui::Rect::from_min_size(
                egui::pos2(mark_x, y - height * 0.5),
                vec2(mark_width, *height),
            ),
            CornerRadius::same(1),
            *color,
        );
    }
    app.minimap.last_overview_marks = marks.len();

    if response.clicked() || response.dragged() || response.is_pointer_button_down_on() {
        if let Some(pointer) = response.interact_pointer_pos() {
            let fraction = ((pointer.y - rect.top()) / rect.height().max(1.0)).clamp(0.0, 1.0);
            app.scroll_to_minimap_fraction(fraction, viewport_height, response.clicked());
            ui.ctx().request_repaint();
        }
    }
}

fn render_find_widget(app: &mut EditorApp, ctx: &egui::Context) {
    if !app.find.visible {
        return;
    }
    let mut action: Option<u8> = None;
    egui::Area::new(egui::Id::new("vscode-find-widget"))
        .order(Order::Foreground)
        .anchor(Align2::RIGHT_TOP, [-30.0, 94.0])
        .show(ctx, |ui| {
            egui::Frame::NONE
                .fill(bg_popup())
                .stroke(Stroke::new(1.0, rgb(0x3c3c3c)))
                .corner_radius(CornerRadius::same(5))
                .inner_margin(Margin::same(8))
                .show(ui, |ui| {
                    ui.set_width(470.0);
                    ui.horizontal(|ui| {
                        let response = ui.add(
                            TextEdit::singleline(&mut app.find.query)
                                .id(egui::Id::new("vscode-find-query"))
                                .desired_width(210.0)
                                .margin(Margin::symmetric(6, 4))
                                .background_color(rgb(0x3c3c3c))
                                .text_color(fg_primary())
                                .hint_text("Find"),
                        );
                        if app.focus_find_query {
                            response.request_focus();
                            app.focus_find_query = false;
                        }
                        if response.changed() {
                            action = Some(0);
                        }
                        let count = format!(
                            "{} / {}",
                            app.find.selected_index().map(|i| i + 1).unwrap_or(0),
                            app.find.matches().len()
                        );
                        ui.label(RichText::new(count).size(11.0).color(fg_muted()));
                        if small_icon_button(ui, "arrow-up", "Previous Match (Shift+Enter)")
                            .clicked()
                        {
                            action = Some(2);
                        }
                        if small_icon_button(ui, "arrow-down", "Next Match (Enter)").clicked() {
                            action = Some(1);
                        }
                        if small_icon_button(ui, "close", "Close (Esc)").clicked() {
                            action = Some(5);
                        }
                    });
                    ui.horizontal(|ui| {
                        if toggle_chip(ui, "Aa", "Match Case", app.find.case_insensitive).clicked()
                        {
                            app.find.case_insensitive = !app.find.case_insensitive;
                            action = Some(0);
                        }
                        if toggle_chip(ui, "ab", "Match Whole Word", app.find.whole_word).clicked()
                        {
                            app.find.whole_word = !app.find.whole_word;
                            action = Some(0);
                        }
                        if toggle_chip(
                            ui,
                            ".*",
                            "Regular Expression (replacements support $1 captures)",
                            app.find.regex,
                        )
                        .clicked()
                        {
                            app.find.regex = !app.find.regex;
                            action = Some(0);
                        }
                        if toggle_chip(
                            ui,
                            "AB",
                            "Preserve Case (UPPER/Title/lower)",
                            app.find.preserve_case,
                        )
                        .clicked()
                        {
                            app.find.preserve_case = !app.find.preserve_case;
                        }
                        if toggle_chip(
                            ui,
                            "Selection",
                            "Find in Selection Only",
                            app.find.in_selection,
                        )
                        .clicked()
                        {
                            let mut refresh_scope = true;
                            if app.find.in_selection {
                                app.find.disable_selection_scope();
                            } else if let Some((start, end)) = app.selection_offsets() {
                                app.find.enable_selection_scope(start..end);
                            } else {
                                app.find.in_selection = false;
                                app.find.error = Some(
                                    "A non-empty selection is required for selection-only search"
                                        .into(),
                                );
                                refresh_scope = false;
                            }
                            if refresh_scope {
                                action = Some(0);
                            }
                        }
                    });
                    if let Some(error) = &app.find.error {
                        ui.label(
                            RichText::new(format!("Regex error: {error}"))
                                .size(10.5)
                                .color(error_red()),
                        );
                    }
                    if app.find.replace_visible {
                        ui.horizontal(|ui| {
                            ui.add(
                                TextEdit::singleline(&mut app.find.replacement)
                                    .id(egui::Id::new("vscode-find-replace"))
                                    .desired_width(210.0)
                                    .margin(Margin::symmetric(6, 4))
                                    .background_color(rgb(0x3c3c3c))
                                    .text_color(fg_primary())
                                    .hint_text(if app.find.regex {
                                        "Replace (supports $1 captures and ${name})"
                                    } else {
                                        "Replace"
                                    }),
                            );
                            if ui
                                .add(egui::Button::new(RichText::new("Replace").size(11.0)))
                                .clicked()
                            {
                                action = Some(3);
                            }
                            if ui
                                .add(egui::Button::new(RichText::new("Replace All").size(11.0)))
                                .clicked()
                            {
                                action = Some(4);
                            }
                        });
                    }
                });
        });
    match action {
        Some(0) => {
            let cursor = app.document.buffer.point_to_char(app.document.cursor);
            app.find.refresh(&app.document.buffer, cursor);
            if let Some(range) = app.find.selected_range() {
                app.select_match(range);
            }
        }
        Some(1) => app.find_next(),
        Some(2) => app.find_previous(),
        Some(3) => app.replace_current(),
        Some(4) => app.replace_all(),
        Some(5) => app.find.close(),
        _ => {}
    }
}

fn small_icon_button(ui: &mut egui::Ui, icon: &str, tooltip: &str) -> egui::Response {
    ui.add(
        egui::Button::new(
            RichText::new(icon_glyph(icon))
                .font(icon_font(14.0))
                .color(fg_primary()),
        )
        .frame(false),
    )
    .on_hover_text(tooltip)
}

fn toggle_chip(ui: &mut egui::Ui, label: &str, tooltip: &str, active: bool) -> egui::Response {
    let button = egui::Button::new(
        RichText::new(label)
            .size(11.0)
            .monospace()
            .color(if active { fg_bright() } else { fg_muted() }),
    )
    .fill(if active {
        rgb(0x04395e)
    } else {
        Color32::TRANSPARENT
    })
    .stroke(if active {
        Stroke::new(1.0, accent())
    } else {
        Stroke::NONE
    });
    ui.add(button).on_hover_text(tooltip)
}

fn render_palette(app: &mut EditorApp, ctx: &egui::Context) {
    if !app.palette_open {
        return;
    }
    let mode = app.palette_mode;
    let mut command_action: Option<String> = None;
    let mut file_action: Option<PathBuf> = None;
    let mut symbol_action: Option<usize> = None;
    let mut task_action: Option<usize> = None;
    let mut reference_action: Option<usize> = None;
    let mut code_action: Option<usize> = None;
    let mut workspace_symbol_action: Option<usize> = None;
    let mut branch_action: Option<usize> = None;
    let mut recent_action: Option<PathBuf> = None;
    let mut snippet_action: Option<usize> = None;
    let mut stash_pop_action: Option<usize> = None;
    let mut stash_apply_action: Option<usize> = None;
    let mut stash_drop_action: Option<usize> = None;
    let mut call_hierarchy_root_action: Option<usize> = None;
    let mut call_hierarchy_call_action: Option<usize> = None;
    let mut call_hierarchy_direction_action: Option<bool> = None;
    egui::Area::new(egui::Id::new("vscode-command-center"))
        .order(Order::Foreground)
        .anchor(Align2::CENTER_TOP, [0.0, 36.0])
        .show(ctx, |ui| {
            egui::Frame::NONE
                .fill(bg_popup())
                .stroke(Stroke::new(1.0, rgb(0x454545)))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::same(6))
                .show(ui, |ui| {
                    ui.set_width(600.0);
                    let response = ui.add(
                        TextEdit::singleline(&mut app.palette_query)
                            .id(egui::Id::new("vscode-palette-input"))
                            .desired_width(f32::INFINITY)
                            .margin(Margin::symmetric(8, 6))
                            .background_color(rgb(0x3c3c3c))
                            .text_color(fg_bright())
                            .hint_text(match mode {
                                PaletteMode::Commands => "Type a command name",
                                PaletteMode::Files => "Search files by name",
                                PaletteMode::Symbols => "Search symbols by name (@)",
                                PaletteMode::Tasks => "Select a task to run",
                                PaletteMode::References => "Search reference locations",
                                PaletteMode::CodeActions => "Select a code action",
                                PaletteMode::WorkspaceSymbols => "Search workspace symbols by name (Ctrl+T)",
                                PaletteMode::GoToLine => "Type a line number, for example 42 or 42:8",
                                PaletteMode::Branches => "Select a Git branch to switch to",
                                PaletteMode::Stashes => "Search stashes (Enter pops · Ctrl+Enter applies · Delete removes)",
                                PaletteMode::RecentWorkspaces => "Search recently opened workspaces",
                                PaletteMode::Snippets => "Search snippets by name",
                                PaletteMode::CallHierarchy => {
                                    "Search call hierarchy items (Left/Right switches incoming/outgoing)"
                                }
                            }),
                    );
                    response.request_focus();
                    ui.add_space(4.0);
                    match mode {
                        PaletteMode::Commands => {
                            let commands = app.command_palette_entries();
                            let current =
                                app.palette_selected.min(commands.len().saturating_sub(1));
                            egui::ScrollArea::vertical()
                                .max_height(340.0)
                                .show(ui, |ui| {
                                    ui.spacing_mut().item_spacing.y = 0.0;
                                    for (index, (id, title)) in commands.iter().enumerate() {
                                        let (rect, response) = ui.allocate_exact_size(
                                            vec2(ui.available_width(), 28.0),
                                            Sense::click(),
                                        );
                                        if index == current {
                                            ui.painter().rect_filled(
                                                rect,
                                                CornerRadius::same(3),
                                                rgb(0x04395e),
                                            );
                                        } else if response.hovered() {
                                            ui.painter().rect_filled(
                                                rect,
                                                CornerRadius::same(3),
                                                bg_hover(),
                                            );
                                        }
                                        ui.painter().text(
                                            egui::pos2(rect.left() + 40.0, rect.center().y),
                                            Align2::LEFT_CENTER,
                                            title.as_str(),
                                            FontId::proportional(13.0),
                                            fg_bright(),
                                        );
                                        ui.painter().text(
                                            egui::pos2(rect.right() - 10.0, rect.center().y),
                                            Align2::RIGHT_CENTER,
                                            id.as_str(),
                                            FontId::proportional(11.0),
                                            fg_muted(),
                                        );
                                        ui.painter().text(
                                            egui::pos2(rect.left() + 10.0, rect.center().y),
                                            Align2::LEFT_CENTER,
                                            icon_glyph("chevron-right"),
                                            icon_font(15.0),
                                            fg_muted(),
                                        );
                                        if response.clicked() {
                                            command_action = Some(id.clone());
                                        }
                                    }
                                });
                        }
                        PaletteMode::Files => {
                            let files = filter_files(
                                &app.palette_query,
                                &app.workspace_files,
                                &app.workspace_root,
                            );
                            let current = app.palette_selected.min(files.len().saturating_sub(1));
                            egui::ScrollArea::vertical()
                                .max_height(340.0)
                                .show(ui, |ui| {
                                    ui.spacing_mut().item_spacing.y = 0.0;
                                    for (index, path) in files.iter().enumerate() {
                                        let (rect, response) = ui.allocate_exact_size(
                                            vec2(ui.available_width(), 28.0),
                                            Sense::click(),
                                        );
                                        if index == current {
                                            ui.painter().rect_filled(
                                                rect,
                                                CornerRadius::same(3),
                                                rgb(0x04395e),
                                            );
                                        } else if response.hovered() {
                                            ui.painter().rect_filled(
                                                rect,
                                                CornerRadius::same(3),
                                                bg_hover(),
                                            );
                                        }
                                        let display = relative_display(path, &app.workspace_root);
                                        let name = path
                                            .file_name()
                                            .map(|n| n.to_string_lossy().into_owned())
                                            .unwrap_or_default();
                                        ui.painter().text(
                                            egui::pos2(rect.left() + 12.0, rect.center().y),
                                            Align2::LEFT_CENTER,
                                            icon_glyph("file"),
                                            icon_font(13.0),
                                            file_icon_color(&name),
                                        );
                                        ui.painter().text(
                                            egui::pos2(rect.left() + 30.0, rect.center().y),
                                            Align2::LEFT_CENTER,
                                            name,
                                            FontId::proportional(13.0),
                                            fg_bright(),
                                        );
                                        ui.painter().text(
                                            egui::pos2(rect.right() - 10.0, rect.center().y),
                                            Align2::RIGHT_CENTER,
                                            display,
                                            FontId::proportional(11.0),
                                            fg_muted(),
                                        );
                                        if response.clicked() {
                                            file_action = Some(path.clone());
                                        }
                                    }
                                });
                        }
                        PaletteMode::Symbols => {
                            let indices =
                                filtered_symbol_indices(&app.palette_query, &app.palette_symbols);
                            let current = app.palette_selected.min(indices.len().saturating_sub(1));
                            egui::ScrollArea::vertical()
                                .max_height(340.0)
                                .show(ui, |ui| {
                                    ui.spacing_mut().item_spacing.y = 0.0;
                                    for (row_index, &symbol_index) in indices.iter().enumerate() {
                                        let symbol = &app.palette_symbols[symbol_index];
                                        let (rect, response) = ui.allocate_exact_size(
                                            vec2(ui.available_width(), 28.0),
                                            Sense::click(),
                                        );
                                        if row_index == current {
                                            ui.painter().rect_filled(
                                                rect,
                                                CornerRadius::same(3),
                                                rgb(0x04395e),
                                            );
                                        } else if response.hovered() {
                                            ui.painter().rect_filled(
                                                rect,
                                                CornerRadius::same(3),
                                                bg_hover(),
                                            );
                                        }
                                        ui.painter().text(
                                            egui::pos2(rect.left() + 12.0, rect.center().y),
                                            Align2::LEFT_CENTER,
                                            icon_glyph(symbol.kind.codicon()),
                                            icon_font(13.0),
                                            accent_light(),
                                        );
                                        ui.painter().text(
                                            egui::pos2(rect.left() + 32.0, rect.center().y),
                                            Align2::LEFT_CENTER,
                                            &symbol.name,
                                            FontId::proportional(13.0),
                                            fg_bright(),
                                        );
                                        ui.painter().text(
                                            egui::pos2(rect.right() - 10.0, rect.center().y),
                                            Align2::RIGHT_CENTER,
                                            format!(":{}", symbol.selection_range.start),
                                            FontId::proportional(10.5),
                                            fg_muted(),
                                        );
                                        if response.clicked() {
                                            symbol_action = Some(symbol_index);
                                        }
                                    }
                                });
                        }
                        PaletteMode::Tasks => {
                            let indices = app.task_indices();
                            let current = app.palette_selected.min(indices.len().saturating_sub(1));
                            if indices.is_empty() {
                                ui.add_space(18.0);
                                ui.vertical_centered(|ui| {
                                    ui.label(
                                        RichText::new(
                                            if app.palette_task_scope == Some(TaskGroup::Build) {
                                                "No matching build tasks"
                                            } else {
                                                "No matching tasks"
                                            },
                                        )
                                        .size(12.0)
                                        .color(fg_muted()),
                                    );
                                });
                            } else {
                                egui::ScrollArea::vertical()
                                    .id_salt("vscode-task-palette-scroll")
                                    .max_height(340.0)
                                    .show(ui, |ui| {
                                        ui.spacing_mut().item_spacing.y = 0.0;
                                        for (row_index, &task_index) in indices.iter().enumerate() {
                                            let task = &app.workspace_tasks[task_index];
                                            let (rect, response) = ui.allocate_exact_size(
                                                vec2(ui.available_width(), 28.0),
                                                Sense::click(),
                                            );
                                            if row_index == current {
                                                ui.painter().rect_filled(
                                                    rect,
                                                    CornerRadius::same(3),
                                                    rgb(0x04395e),
                                                );
                                            } else if response.hovered() {
                                                ui.painter().rect_filled(
                                                    rect,
                                                    CornerRadius::same(3),
                                                    bg_hover(),
                                                );
                                            }
                                            ui.painter().text(
                                                egui::pos2(rect.left() + 12.0, rect.center().y),
                                                Align2::LEFT_CENTER,
                                                icon_glyph("play"),
                                                icon_font(13.0),
                                                accent_light(),
                                            );
                                            let default_badge =
                                                task.is_default && task.group == TaskGroup::Build;
                                            let title = if default_badge {
                                                format!("{} · Default Build Task", task.label)
                                            } else {
                                                task.label.clone()
                                            };
                                            ui.painter().text(
                                                egui::pos2(rect.left() + 32.0, rect.center().y),
                                                Align2::LEFT_CENTER,
                                                title,
                                                FontId::proportional(13.0),
                                                fg_bright(),
                                            );
                                            let detail = if task.args.is_empty() {
                                                task.command.clone()
                                            } else {
                                                format!("{} {}", task.command, task.args.join(" "))
                                            };
                                            ui.painter().text(
                                                egui::pos2(rect.right() - 10.0, rect.center().y),
                                                Align2::RIGHT_CENTER,
                                                detail,
                                                FontId::proportional(10.5),
                                                fg_muted(),
                                            );
                                            if response.clicked() {
                                                task_action = Some(task_index);
                                            }
                                        }
                                    });
                            }
                        }
                        PaletteMode::References => {
                            let indices = app.reference_indices();
                            let current = app.palette_selected.min(indices.len().saturating_sub(1));
                            if indices.is_empty() {
                                ui.add_space(18.0);
                                ui.vertical_centered(|ui| {
                                    ui.label(
                                        RichText::new("No matching references")
                                            .size(12.0)
                                            .color(fg_muted()),
                                    );
                                });
                            } else {
                                egui::ScrollArea::vertical()
                                    .id_salt("vscode-references-scroll")
                                    .max_height(340.0)
                                    .show(ui, |ui| {
                                        ui.spacing_mut().item_spacing.y = 0.0;
                                        for (row_index, &location_index) in
                                            indices.iter().enumerate()
                                        {
                                            let location = &app.palette_locations[location_index];
                                            let (rect, response) = ui.allocate_exact_size(
                                                vec2(ui.available_width(), 28.0),
                                                Sense::click(),
                                            );
                                            if row_index == current {
                                                ui.painter().rect_filled(
                                                    rect,
                                                    CornerRadius::same(3),
                                                    rgb(0x04395e),
                                                );
                                            } else if response.hovered() {
                                                ui.painter().rect_filled(
                                                    rect,
                                                    CornerRadius::same(3),
                                                    bg_hover(),
                                                );
                                            }
                                            let name = location
                                                .path
                                                .file_name()
                                                .map(|name| name.to_string_lossy().into_owned())
                                                .unwrap_or_default();
                                            ui.painter().text(
                                                egui::pos2(rect.left() + 12.0, rect.center().y),
                                                Align2::LEFT_CENTER,
                                                icon_glyph("references"),
                                                icon_font(13.0),
                                                accent_light(),
                                            );
                                            ui.painter().text(
                                                egui::pos2(rect.left() + 32.0, rect.center().y),
                                                Align2::LEFT_CENTER,
                                                name,
                                                FontId::proportional(13.0),
                                                fg_bright(),
                                            );
                                            ui.painter().text(
                                                egui::pos2(rect.right() - 10.0, rect.center().y),
                                                Align2::RIGHT_CENTER,
                                                format!(
                                                    "{}:{}:{}",
                                                    relative_display(
                                                        &location.path,
                                                        &app.workspace_root
                                                    ),
                                                    location.line + 1,
                                                    location.utf16_column + 1
                                                ),
                                                FontId::proportional(10.5),
                                                fg_muted(),
                                            );
                                            if response.clicked() {
                                                reference_action = Some(location_index);
                                            }
                                        }
                                    });
                            }
                        }
                        PaletteMode::CodeActions => {
                            let indices = app.code_action_indices();
                            let current = app.palette_selected.min(indices.len().saturating_sub(1));
                            if indices.is_empty() {
                                ui.add_space(18.0);
                                ui.vertical_centered(|ui| {
                                    ui.label(
                                        RichText::new("No matching code actions")
                                            .size(12.0)
                                            .color(fg_muted()),
                                    );
                                });
                            } else {
                                egui::ScrollArea::vertical()
                                    .id_salt("vscode-code-actions-scroll")
                                    .max_height(340.0)
                                    .show(ui, |ui| {
                                        ui.spacing_mut().item_spacing.y = 0.0;
                                        for (row_index, &action_index) in indices.iter().enumerate()
                                        {
                                            let action = &app.palette_code_actions[action_index];
                                            let (rect, response) = ui.allocate_exact_size(
                                                vec2(ui.available_width(), 28.0),
                                                Sense::click(),
                                            );
                                            if row_index == current {
                                                ui.painter().rect_filled(
                                                    rect,
                                                    CornerRadius::same(3),
                                                    rgb(0x04395e),
                                                );
                                            } else if response.hovered() {
                                                ui.painter().rect_filled(
                                                    rect,
                                                    CornerRadius::same(3),
                                                    bg_hover(),
                                                );
                                            }
                                            ui.painter().text(
                                                egui::pos2(rect.left() + 12.0, rect.center().y),
                                                Align2::LEFT_CENTER,
                                                icon_glyph("lightbulb"),
                                                icon_font(13.0),
                                                accent_light(),
                                            );
                                            let title = if action.is_preferred {
                                                format!("{} · Preferred", action.title)
                                            } else {
                                                action.title.clone()
                                            };
                                            ui.painter().text(
                                                egui::pos2(rect.left() + 32.0, rect.center().y),
                                                Align2::LEFT_CENTER,
                                                title,
                                                FontId::proportional(13.0),
                                                fg_bright(),
                                            );
                                            if let Some(kind) = &action.kind {
                                                ui.painter().text(
                                                    egui::pos2(
                                                        rect.right() - 10.0,
                                                        rect.center().y,
                                                    ),
                                                    Align2::RIGHT_CENTER,
                                                    kind,
                                                    FontId::proportional(10.5),
                                                    fg_muted(),
                                                );
                                            }
                                            if response.clicked() {
                                                code_action = Some(action_index);
                                            }
                                        }
                                    });
                            }
                        }
                        PaletteMode::WorkspaceSymbols => {
                            let indices = app.workspace_symbol_indices();
                            let current = app.palette_selected.min(indices.len().saturating_sub(1));
                            if (app.workspace_symbols.loading
                                || app.workspace_symbols.lsp_loading)
                                && app.workspace_symbols.entries.is_empty()
                            {
                                ui.add_space(18.0);
                                ui.vertical_centered(|ui| {
                                    ui.label(
                                        RichText::new("Indexing workspace symbols…")
                                            .size(12.0)
                                            .color(fg_muted()),
                                    );
                                });
                            } else if indices.is_empty() {
                                ui.add_space(18.0);
                                ui.vertical_centered(|ui| {
                                    let text = app
                                        .workspace_symbols
                                        .error
                                        .as_deref()
                                        .or(app.workspace_symbols.lsp_error.as_deref())
                                        .unwrap_or("No matching workspace symbols");
                                    ui.label(RichText::new(text).size(12.0).color(fg_muted()));
                                });
                            } else {
                                egui::ScrollArea::vertical()
                                    .id_salt("vscode-workspace-symbols-scroll")
                                    .max_height(340.0)
                                    .show(ui, |ui| {
                                        ui.spacing_mut().item_spacing.y = 0.0;
                                        for (row_index, &symbol_index) in indices.iter().enumerate()
                                        {
                                            let symbol =
                                                &app.workspace_symbols.entries[symbol_index];
                                            let (rect, response) = ui.allocate_exact_size(
                                                vec2(ui.available_width(), 28.0),
                                                Sense::click(),
                                            );
                                            if row_index == current {
                                                ui.painter().rect_filled(
                                                    rect,
                                                    CornerRadius::same(3),
                                                    rgb(0x04395e),
                                                );
                                            } else if response.hovered() {
                                                ui.painter().rect_filled(
                                                    rect,
                                                    CornerRadius::same(3),
                                                    bg_hover(),
                                                );
                                            }
                                            ui.painter().text(
                                                egui::pos2(rect.left() + 12.0, rect.center().y),
                                                Align2::LEFT_CENTER,
                                                icon_glyph(symbol.kind.codicon()),
                                                icon_font(13.0),
                                                accent_light(),
                                            );
                                            ui.painter().text(
                                                egui::pos2(rect.left() + 32.0, rect.center().y),
                                                Align2::LEFT_CENTER,
                                                &symbol.name,
                                                FontId::proportional(13.0),
                                                fg_bright(),
                                            );
                                            let location_label = if symbol.needs_resolve {
                                                format!(
                                                    "{} · Pending",
                                                    relative_display(
                                                        &symbol.path,
                                                        &app.workspace_root
                                                    )
                                                )
                                            } else {
                                                format!(
                                                    "{}:{}",
                                                    relative_display(
                                                        &symbol.path,
                                                        &app.workspace_root
                                                    ),
                                                    symbol.line + 1
                                                )
                                            };
                                            ui.painter().text(
                                                egui::pos2(rect.right() - 10.0, rect.center().y),
                                                Align2::RIGHT_CENTER,
                                                location_label,
                                                FontId::proportional(10.5),
                                                fg_muted(),
                                            );
                                            if response.clicked() {
                                                workspace_symbol_action = Some(symbol_index);
                                            }
                                        }
                                    });
                            }
                        }
                        PaletteMode::RecentWorkspaces => {
                            let indices = app.recent_workspace_indices();
                            let current =
                                app.palette_selected.min(indices.len().saturating_sub(1));
                            if indices.is_empty() {
                                ui.add_space(18.0);
                                ui.vertical_centered(|ui| {
                                    ui.label(
                                        RichText::new("No matching recent workspaces")
                                            .size(12.0)
                                            .color(fg_muted()),
                                    );
                                });
                            } else {
                                egui::ScrollArea::vertical()
                                    .id_salt("vscode-recent-workspaces-scroll")
                                    .max_height(340.0)
                                    .show(ui, |ui| {
                                        ui.spacing_mut().item_spacing.y = 0.0;
                                        for (row_index, &entry_index) in indices.iter().enumerate()
                                        {
                                            let entry = &app.palette_recent_workspaces[entry_index];
                                            let (rect, response) = ui.allocate_exact_size(
                                                vec2(ui.available_width(), 36.0),
                                                Sense::click(),
                                            );
                                            if row_index == current {
                                                ui.painter().rect_filled(
                                                    rect,
                                                    CornerRadius::same(3),
                                                    rgb(0x04395e),
                                                );
                                            } else if response.hovered() {
                                                ui.painter().rect_filled(
                                                    rect,
                                                    CornerRadius::same(3),
                                                    bg_hover(),
                                                );
                                            }
                                            ui.painter().text(
                                                egui::pos2(rect.left() + 12.0, rect.top() + 11.0),
                                                Align2::LEFT_CENTER,
                                                icon_glyph("folder"),
                                                icon_font(13.0),
                                                accent_light(),
                                            );
                                            ui.painter().text(
                                                egui::pos2(rect.left() + 32.0, rect.top() + 11.0),
                                                Align2::LEFT_CENTER,
                                                entry.name.as_str(),
                                                FontId::proportional(13.0),
                                                fg_bright(),
                                            );
                                            ui.painter().text(
                                                egui::pos2(rect.left() + 32.0, rect.top() + 26.0),
                                                Align2::LEFT_CENTER,
                                                entry.path.display().to_string(),
                                                FontId::proportional(10.5),
                                                fg_muted(),
                                            );
                                            if response.clicked() {
                                                recent_action = Some(entry.path.clone());
                                            }
                                        }
                                    });
                            }
                        }
                        PaletteMode::Snippets => {
                            let indices = app.snippet_palette_indices();
                            let current =
                                app.palette_selected.min(indices.len().saturating_sub(1));
                            if indices.is_empty() {
                                ui.add_space(18.0);
                                ui.vertical_centered(|ui| {
                                    ui.label(
                                        RichText::new("No matching snippets")
                                            .size(12.0)
                                            .color(fg_muted()),
                                    );
                                });
                                ui.add_space(18.0);
                            } else {
                                egui::ScrollArea::vertical()
                                    .id_salt("vscode-snippets-scroll")
                                    .max_height(340.0)
                                    .show(ui, |ui| {
                                        ui.spacing_mut().item_spacing.y = 2.0;
                                        for (row_index, &snippet_index) in
                                            indices.iter().enumerate()
                                        {
                                            let snippet = &app.palette_snippets[snippet_index];
                                            let (rect, response) = ui.allocate_exact_size(
                                                vec2(ui.available_width(), 40.0),
                                                Sense::click(),
                                            );
                                            if row_index == current {
                                                ui.painter().rect_filled(
                                                    rect,
                                                    CornerRadius::same(3),
                                                    rgb(0x04395e),
                                                );
                                            } else if response.hovered() {
                                                ui.painter().rect_filled(
                                                    rect,
                                                    CornerRadius::same(3),
                                                    bg_hover(),
                                                );
                                            }
                                            ui.painter().text(
                                                egui::pos2(rect.left() + 14.0, rect.center().y),
                                                Align2::LEFT_CENTER,
                                                icon_glyph("symbol-snippet"),
                                                icon_font(14.0),
                                                accent_light(),
                                            );
                                            let label_source = if snippet.prefix.is_empty() {
                                                snippet.name.as_str()
                                            } else {
                                                snippet.prefix.as_str()
                                            };
                                            let label = super::truncate_chars(label_source, 30);
                                            ui.painter().text(
                                                egui::pos2(rect.left() + 36.0, rect.center().y),
                                                Align2::LEFT_CENTER,
                                                label,
                                                FontId::proportional(13.0),
                                                fg_bright(),
                                            );
                                            let detail_source = if snippet
                                                .description
                                                .trim()
                                                .is_empty()
                                            {
                                                format!("{} · {}", snippet.name, snippet.source)
                                            } else {
                                                format!(
                                                    "{} · {}",
                                                    snippet.description, snippet.source
                                                )
                                            };
                                            let detail =
                                                super::truncate_chars(&detail_source, 70);
                                            ui.painter().text(
                                                egui::pos2(rect.right() - 12.0, rect.center().y),
                                                Align2::RIGHT_CENTER,
                                                detail,
                                                FontId::proportional(10.5),
                                                fg_muted(),
                                            );
                                            let tooltip = format!(
                                                "{}\n{}\n\n{}",
                                                snippet.name, snippet.source, snippet.body
                                            );
                                            if response.on_hover_text(tooltip).clicked() {
                                                snippet_action = Some(snippet_index);
                                            }
                                        }
                                    });
                                ui.separator();
                                ui.horizontal(|ui| {
                                    ui.add_space(10.0);
                                    ui.label(
                                        RichText::new(
                                            "Enter inserts the snippet · Tab/Shift+Tab moves through placeholders · Esc cancels",
                                        )
                                        .size(10.5)
                                        .color(fg_muted()),
                                    );
                                });
                            }
                        }
                        PaletteMode::CallHierarchy => {
                            if let Some(root) = app.call_hierarchy_root.as_ref() {
                                ui.horizontal(|ui| {
                                    ui.add_space(10.0);
                                    ui.label(
                                        RichText::new(format!(
                                            "{} {}",
                                            icon_glyph(root.kind.codicon()),
                                            root.name
                                        ))
                                        .size(12.5)
                                        .color(fg_bright()),
                                    );
                                    if let Some(detail) = &root.detail {
                                        ui.label(
                                            RichText::new(detail)
                                                .size(11.0)
                                                .color(fg_muted()),
                                        );
                                    }
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui
                                                .selectable_label(
                                                    !app.call_hierarchy_incoming,
                                                    "Outgoing Calls",
                                                )
                                                .clicked()
                                            {
                                                call_hierarchy_direction_action = Some(false);
                                            }
                                            if ui
                                                .selectable_label(
                                                    app.call_hierarchy_incoming,
                                                    "Incoming Calls",
                                                )
                                                .clicked()
                                            {
                                                call_hierarchy_direction_action = Some(true);
                                            }
                                        },
                                    );
                                });
                                ui.separator();
                            }
                            let indices = app.call_hierarchy_indices();
                            let current =
                                app.palette_selected.min(indices.len().saturating_sub(1));
                            if app.call_hierarchy_loading && indices.is_empty() {
                                ui.add_space(18.0);
                                ui.vertical_centered(|ui| {
                                    ui.label(
                                        RichText::new("Querying call hierarchy…")
                                            .size(12.0)
                                            .color(fg_muted()),
                                    );
                                });
                            } else if indices.is_empty() {
                                ui.add_space(18.0);
                                ui.vertical_centered(|ui| {
                                    let message = app
                                        .call_hierarchy_error
                                        .as_deref()
                                        .unwrap_or("No matching call hierarchy items");
                                    ui.label(
                                        RichText::new(message).size(12.0).color(fg_muted()),
                                    );
                                });
                            } else {
                                let selecting_root = app.call_hierarchy_root.is_none();
                                egui::ScrollArea::vertical()
                                    .id_salt("vscode-call-hierarchy-scroll")
                                    .max_height(340.0)
                                    .show(ui, |ui| {
                                        ui.spacing_mut().item_spacing.y = 0.0;
                                        for (row_index, &item_index) in indices.iter().enumerate() {
                                            let (item, call_ranges) = if selecting_root {
                                                (
                                                    &app.call_hierarchy_prepared[item_index],
                                                    &[][..],
                                                )
                                            } else {
                                                let call = &app.call_hierarchy_calls[item_index];
                                                (&call.item, call.from_ranges.as_slice())
                                            };
                                            let (rect, response) = ui.allocate_exact_size(
                                                vec2(ui.available_width(), 30.0),
                                                Sense::click(),
                                            );
                                            if row_index == current {
                                                ui.painter().rect_filled(
                                                    rect,
                                                    CornerRadius::same(3),
                                                    rgb(0x04395e),
                                                );
                                            } else if response.hovered() {
                                                ui.painter().rect_filled(
                                                    rect,
                                                    CornerRadius::same(3),
                                                    bg_hover(),
                                                );
                                            }
                                            ui.painter().text(
                                                egui::pos2(rect.left() + 12.0, rect.center().y),
                                                Align2::LEFT_CENTER,
                                                icon_glyph(item.kind.codicon()),
                                                icon_font(13.0),
                                                accent_light(),
                                            );
                                            ui.painter().text(
                                                egui::pos2(rect.left() + 32.0, rect.center().y),
                                                Align2::LEFT_CENTER,
                                                &item.name,
                                                FontId::proportional(13.0),
                                                fg_bright(),
                                            );
                                            if let Some(detail) = &item.detail {
                                                ui.painter().text(
                                                    egui::pos2(rect.left() + 190.0, rect.center().y),
                                                    Align2::LEFT_CENTER,
                                                    super::truncate_chars(detail, 32),
                                                    FontId::proportional(10.5),
                                                    fg_muted(),
                                                );
                                            }
                                            let location = format!(
                                                "{}:{}",
                                                relative_display(&item.path, &app.workspace_root),
                                                item.selection_range.start_line + 1
                                            );
                                            ui.painter().text(
                                                egui::pos2(rect.right() - 10.0, rect.center().y),
                                                Align2::RIGHT_CENTER,
                                                super::truncate_chars(&location, 52),
                                                FontId::proportional(10.5),
                                                fg_muted(),
                                            );
                                            let range_summary = if call_ranges.is_empty() {
                                                String::new()
                                            } else {
                                                let positions = call_ranges
                                                    .iter()
                                                    .take(4)
                                                    .map(|range| format!("{}:{}", range.start_line + 1, range.start_character + 1))
                                                    .collect::<Vec<_>>()
                                                    .join(", ");
                                                format!("\nCall sites: {positions}")
                                            };
                                            let tooltip = format!(
                                                "{}{}\n{}{}",
                                                item.name,
                                                item.detail
                                                    .as_deref()
                                                    .map(|detail| format!(" — {detail}"))
                                                    .unwrap_or_default(),
                                                location,
                                                range_summary
                                            );
                                            if response.on_hover_text(tooltip).clicked() {
                                                if selecting_root {
                                                    call_hierarchy_root_action = Some(item_index);
                                                } else {
                                                    call_hierarchy_call_action = Some(item_index);
                                                }
                                            }
                                        }
                                    });
                            }
                            ui.separator();
                            ui.horizontal(|ui| {
                                ui.add_space(10.0);
                                let hint = if app.call_hierarchy_root.is_some() {
                                    "Enter jumps · Left/Right or the buttons switch incoming/outgoing · Esc closes"
                                } else {
                                    "Enter selects a call hierarchy root · Esc closes"
                                };
                                ui.label(RichText::new(hint).size(10.5).color(fg_muted()));
                            });
                        }
                        PaletteMode::GoToLine => {
                            ui.add_space(8.0);
                            let valid = parse_goto_line(
                                &app.palette_query,
                                app.document.buffer.len_lines(),
                            );
                            ui.horizontal(|ui| {
                                ui.add_space(10.0);
                                match valid {
                                    Some((line, column)) => ui.label(
                                        RichText::new(format!(
                                            "Go to line {line}, column {column} — press Enter to confirm"
                                        ))
                                        .size(12.0)
                                        .color(fg_bright()),
                                    ),
                                    None => ui.label(
                                        RichText::new(
                                            "Enter a 1-based line number, optionally followed by :column, then press Enter",
                                        )
                                        .size(12.0)
                                        .color(fg_muted()),
                                    ),
                                };
                            });
                            ui.add_space(8.0);
                        }
                        PaletteMode::Branches => {
                            let indices = app.branch_indices();
                            let current = app.palette_selected.min(indices.len().saturating_sub(1));
                            if indices.is_empty() {
                                ui.add_space(18.0);
                                ui.vertical_centered(|ui| {
                                    ui.label(
                                        RichText::new("No matching local branches")
                                            .size(12.0)
                                            .color(fg_muted()),
                                    );
                                });
                            } else {
                                egui::ScrollArea::vertical()
                                    .id_salt("vscode-branches-scroll")
                                    .max_height(340.0)
                                    .show(ui, |ui| {
                                        ui.spacing_mut().item_spacing.y = 0.0;
                                        for (row_index, &branch_index) in indices.iter().enumerate()
                                        {
                                            let branch = &app.palette_branches[branch_index];
                                            let (rect, response) = ui.allocate_exact_size(
                                                vec2(ui.available_width(), 28.0),
                                                Sense::click(),
                                            );
                                            if row_index == current {
                                                ui.painter().rect_filled(
                                                    rect,
                                                    CornerRadius::same(3),
                                                    rgb(0x04395e),
                                                );
                                            } else if response.hovered() {
                                                ui.painter().rect_filled(
                                                    rect,
                                                    CornerRadius::same(3),
                                                    bg_hover(),
                                                );
                                            }
                                            ui.painter().text(
                                                egui::pos2(rect.left() + 12.0, rect.center().y),
                                                Align2::LEFT_CENTER,
                                                icon_glyph("source-control"),
                                                icon_font(13.0),
                                                accent_light(),
                                            );
                                            ui.painter().text(
                                                egui::pos2(rect.left() + 32.0, rect.center().y),
                                                Align2::LEFT_CENTER,
                                                &branch.name,
                                                FontId::proportional(13.0),
                                                fg_bright(),
                                            );
                                            if branch.current {
                                                ui.painter().text(
                                                    egui::pos2(
                                                        rect.right() - 12.0,
                                                        rect.center().y,
                                                    ),
                                                    Align2::RIGHT_CENTER,
                                                    format!("{} · Current", icon_glyph("check")),
                                                    FontId::proportional(10.5),
                                                    Color32::from_rgb(137, 209, 133),
                                                );
                                            }
                                            if response.clicked() {
                                                branch_action = Some(branch_index);
                                            }
                                        }
                                    });
                            }
                        }
                        PaletteMode::Stashes => {
                            let indices = app.stash_indices();
                            let current =
                                app.palette_selected.min(indices.len().saturating_sub(1));
                            if indices.is_empty() {
                                ui.add_space(18.0);
                                ui.vertical_centered(|ui| {
                                    ui.label(
                                        RichText::new("No matching stashes")
                                            .size(12.0)
                                            .color(fg_muted()),
                                    );
                                });
                            } else {
                                egui::ScrollArea::vertical()
                                    .id_salt("vscode-stashes-scroll")
                                    .max_height(310.0)
                                    .show(ui, |ui| {
                                        ui.spacing_mut().item_spacing.y = 2.0;
                                        for (row_index, &stash_index) in indices.iter().enumerate() {
                                            let stash = &app.palette_stashes[stash_index];
                                            let (rect, response) = ui.allocate_exact_size(
                                                vec2(ui.available_width(), 32.0),
                                                Sense::click(),
                                            );
                                            if row_index == current {
                                                ui.painter().rect_filled(
                                                    rect,
                                                    CornerRadius::same(3),
                                                    rgb(0x04395e),
                                                );
                                            } else if response.hovered() {
                                                ui.painter().rect_filled(
                                                    rect,
                                                    CornerRadius::same(3),
                                                    bg_hover(),
                                                );
                                            }
                                            let actions_left = rect.right() - 82.0;
                                            let painter = ui.painter().with_clip_rect(
                                                egui::Rect::from_min_max(
                                                    rect.min,
                                                    egui::pos2(actions_left, rect.bottom()),
                                                ),
                                            );
                                            painter.text(
                                                egui::pos2(rect.left() + 12.0, rect.center().y),
                                                Align2::LEFT_CENTER,
                                                icon_glyph("archive"),
                                                icon_font(13.0),
                                                accent_light(),
                                            );
                                            let message = if stash.message.is_empty() {
                                                "(Unnamed stash)"
                                            } else {
                                                stash.message.as_str()
                                            };
                                            painter.text(
                                                egui::pos2(rect.left() + 32.0, rect.center().y),
                                                Align2::LEFT_CENTER,
                                                message,
                                                FontId::proportional(13.0),
                                                fg_bright(),
                                            );
                                            let detail = match &stash.branch {
                                                Some(branch) => format!("{} · {branch}", stash.selector),
                                                None => stash.selector.clone(),
                                            };
                                            painter.text(
                                                egui::pos2(actions_left - 8.0, rect.center().y),
                                                Align2::RIGHT_CENTER,
                                                detail,
                                                FontId::proportional(10.0),
                                                fg_muted(),
                                            );

                                            let pop_rect = egui::Rect::from_min_max(
                                                egui::pos2(rect.right() - 80.0, rect.top() + 4.0),
                                                egui::pos2(rect.right() - 54.0, rect.bottom() - 4.0),
                                            );
                                            let apply_rect = egui::Rect::from_min_max(
                                                egui::pos2(rect.right() - 54.0, rect.top() + 4.0),
                                                egui::pos2(rect.right() - 28.0, rect.bottom() - 4.0),
                                            );
                                            let drop_rect = egui::Rect::from_min_max(
                                                egui::pos2(rect.right() - 28.0, rect.top() + 4.0),
                                                egui::pos2(rect.right() - 4.0, rect.bottom() - 4.0),
                                            );
                                            for (id_suffix, button_rect, icon, tooltip) in [
                                                ("pop", pop_rect, "check", "Pop Stash (Apply and Delete)"),
                                                ("apply", apply_rect, "cloud-download", "Apply Stash (Keep Entry)"),
                                                ("drop", drop_rect, "trash", "Delete Stash"),
                                            ] {
                                                let button_response = ui.interact(
                                                    button_rect,
                                                    ui.make_persistent_id((
                                                        "vscode-stash-action",
                                                        id_suffix,
                                                        stash_index,
                                                    )),
                                                    Sense::click(),
                                                );
                                                if button_response.hovered() {
                                                    ui.painter().rect_filled(
                                                        button_rect,
                                                        CornerRadius::same(3),
                                                        bg_selected(),
                                                    );
                                                }
                                                ui.painter().text(
                                                    button_rect.center(),
                                                    Align2::CENTER_CENTER,
                                                    icon_glyph(icon),
                                                    icon_font(13.0),
                                                    if button_response.hovered() {
                                                        fg_bright()
                                                    } else {
                                                        fg_muted()
                                                    },
                                                );
                                                if button_response.on_hover_text(tooltip).clicked() {
                                                    match id_suffix {
                                                        "pop" => stash_pop_action = Some(stash_index),
                                                        "apply" => stash_apply_action = Some(stash_index),
                                                        "drop" => stash_drop_action = Some(stash_index),
                                                        _ => {}
                                                    }
                                                }
                                            }
                                            let actions_hit = response
                                                .interact_pointer_pos()
                                                .is_some_and(|pos| pos.x >= actions_left);
                                            if response.clicked() && !actions_hit {
                                                stash_pop_action = Some(stash_index);
                                            }
                                        }
                                    });
                                ui.separator();
                                ui.horizontal(|ui| {
                                    ui.add_space(10.0);
                                    ui.label(
                                        RichText::new(
                                            "Enter pops · Ctrl+Enter applies · Delete removes · buttons on the right are also available",
                                        )
                                        .size(10.5)
                                        .color(fg_muted()),
                                    );
                                });
                            }
                        }
                    }
                });
        });
    if let Some(incoming) = call_hierarchy_direction_action {
        app.show_call_hierarchy_direction(incoming);
    } else if let Some(index) = call_hierarchy_root_action {
        app.select_call_hierarchy_root(index);
    } else if let Some(index) = call_hierarchy_call_action {
        if let Some(position) = app
            .call_hierarchy_indices()
            .iter()
            .position(|&item_index| item_index == index)
        {
            app.palette_selected = position;
        }
        app.activate_call_hierarchy_selection();
    } else if let Some(id) = command_action {
        app.palette_open = false;
        app.execute_command(&id, ctx);
    } else if let Some(index) = symbol_action {
        let offset = app.palette_symbols[index].selection_range.start;
        let name = app.palette_symbols[index].name.clone();
        app.palette_open = false;
        app.select_match(offset..offset);
        app.status = format!("Navigated to {name}");
    } else if let Some(index) = task_action {
        let task = app.workspace_tasks[index].clone();
        app.palette_open = false;
        app.run_task(task);
    } else if let Some(index) = reference_action {
        let location = app.palette_locations[index].clone();
        app.palette_open = false;
        app.goto_location(
            location.path,
            location.line,
            location.utf16_column,
            "Navigated to reference",
        );
    } else if let Some(index) = code_action {
        let action = app.palette_code_actions[index].clone();
        app.palette_open = false;
        app.trigger_code_action(action);
    } else if let Some(index) = workspace_symbol_action {
        app.activate_workspace_symbol(index);
    } else if let Some(index) = branch_action {
        app.activate_branch(index);
    } else if let Some(index) = stash_pop_action {
        app.apply_stash_at(index, true);
    } else if let Some(index) = stash_apply_action {
        app.apply_stash_at(index, false);
    } else if let Some(index) = stash_drop_action {
        app.drop_stash_at(index);
    } else if let Some(path) = recent_action {
        app.palette_open = false;
        app.request_open_workspace(path);
    } else if let Some(index) = snippet_action {
        app.activate_palette_snippet(index);
    } else if let Some(path) = file_action {
        app.palette_open = false;
        app.preview_path(path);
    }
}

fn render_lsp_popups(app: &mut EditorApp, ctx: &egui::Context) {
    let screen = ctx.content_rect();
    let cursor_rect = app.last_cursor_rect;
    if let Some(hover) = app.lsp.hover.clone() {
        let proposed = cursor_rect
            .map(|rect| egui::pos2(rect.left(), rect.bottom() + 4.0))
            .unwrap_or_else(|| egui::pos2(screen.left() + 120.0, screen.top() + 120.0));
        let pos = egui::pos2(
            proposed
                .x
                .min(screen.right() - 500.0)
                .max(screen.left() + 60.0),
            proposed
                .y
                .min(screen.bottom() - 140.0)
                .max(screen.top() + 80.0),
        );
        egui::Area::new(egui::Id::new("vscode-hover"))
            .order(Order::Tooltip)
            .fixed_pos(pos)
            .show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(rgb(0x252526))
                    .stroke(Stroke::new(1.0, rgb(0x454545)))
                    .corner_radius(CornerRadius::same(4))
                    .inner_margin(Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_max_width(460.0);
                        ui.label(
                            RichText::new(hover)
                                .monospace()
                                .size(12.0)
                                .color(fg_primary()),
                        );
                    });
            });
    }

    if let Some(state) = app.lsp.signature_help.clone() {
        let mut signature_cycle: Option<isize> = None;
        let proposed = cursor_rect
            .map(|rect| {
                if rect.top() > screen.top() + 170.0 {
                    egui::pos2(rect.left(), rect.top() - 86.0)
                } else {
                    egui::pos2(rect.left(), rect.bottom() + 34.0)
                }
            })
            .unwrap_or_else(|| egui::pos2(screen.left() + 140.0, screen.top() + 140.0));
        let pos = egui::pos2(
            proposed
                .x
                .min(screen.right() - 500.0)
                .max(screen.left() + 60.0),
            proposed
                .y
                .min(screen.bottom() - 130.0)
                .max(screen.top() + 78.0),
        );
        egui::Area::new(egui::Id::new("vscode-signature-help"))
            .order(Order::Tooltip)
            .fixed_pos(pos)
            .show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(rgb(0x252526))
                    .stroke(Stroke::new(1.0, rgb(0x454545)))
                    .corner_radius(CornerRadius::same(4))
                    .inner_margin(Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_width(450.0);
                        if let Some(signature) = state.signatures.get(state.active_signature) {
                            let active_parameter = signature.parameters.get(state.active_parameter);
                            let highlight =
                                active_parameter.and_then(|parameter| parameter.highlight);
                            let chars: Vec<char> = signature.label.chars().collect();
                            let (start, end) = highlight
                                .map(|(start, end)| {
                                    (
                                        start.min(chars.len()),
                                        end.min(chars.len()).max(start.min(chars.len())),
                                    )
                                })
                                .unwrap_or((chars.len(), chars.len()));
                            let normal = TextFormat {
                                font_id: FontId::monospace(12.5),
                                color: fg_primary(),
                                ..Default::default()
                            };
                            let active = TextFormat {
                                font_id: FontId::monospace(12.5),
                                color: fg_bright(),
                                underline: Stroke::new(1.5, accent_light()),
                                ..Default::default()
                            };
                            let mut job = LayoutJob::default();
                            if start > 0 {
                                job.append(
                                    &chars[..start].iter().collect::<String>(),
                                    0.0,
                                    normal.clone(),
                                );
                            }
                            if end > start {
                                job.append(
                                    &chars[start..end].iter().collect::<String>(),
                                    0.0,
                                    active,
                                );
                            }
                            if end < chars.len() {
                                job.append(&chars[end..].iter().collect::<String>(), 0.0, normal);
                            }
                            ui.horizontal(|ui| {
                                ui.add(egui::Label::new(job).wrap());
                                if state.signatures.len() > 1 {
                                    ui.vertical(|ui| {
                                        ui.spacing_mut().item_spacing.y = 0.0;
                                        let up = egui::Button::new(
                                            RichText::new(icon_glyph("chevron-up"))
                                                .font(icon_font(11.0))
                                                .color(fg_muted()),
                                        )
                                        .frame(false)
                                        .min_size(vec2(16.0, 13.0));
                                        if ui.add(up).on_hover_text("Previous Reload").clicked() {
                                            signature_cycle = Some(-1);
                                        }
                                        let down = egui::Button::new(
                                            RichText::new(icon_glyph("chevron-down"))
                                                .font(icon_font(11.0))
                                                .color(fg_muted()),
                                        )
                                        .frame(false)
                                        .min_size(vec2(16.0, 13.0));
                                        if ui.add(down).on_hover_text("Next Reload").clicked() {
                                            signature_cycle = Some(1);
                                        }
                                    });
                                    ui.label(
                                        RichText::new(format!(
                                            "{}/{}",
                                            state.active_signature + 1,
                                            state.signatures.len()
                                        ))
                                        .size(10.5)
                                        .color(fg_muted()),
                                    );
                                }
                            });
                            if let Some(documentation) = &signature.documentation {
                                ui.label(RichText::new(documentation).size(11.0).color(fg_muted()));
                            }
                            if let Some(parameter) = active_parameter {
                                if let Some(documentation) = &parameter.documentation {
                                    ui.label(
                                        RichText::new(documentation).size(11.0).color(fg_muted()),
                                    );
                                }
                            }
                        }
                    });
            });
        if let Some(delta) = signature_cycle {
            app.cycle_signature_help(delta);
        }
    }

    let Some(state) = app.lsp.completions.as_ref() else {
        return;
    };
    // Borrow the selected list for this pass instead of cloning every item
    // (and its preserved LSP JSON payload) on each frame.
    let documentation = state
        .items
        .get(state.selected)
        .and_then(|item| item.documentation.as_deref())
        .filter(|text| !text.trim().is_empty());
    let panel_width = if documentation.is_some() {
        680.0
    } else {
        440.0
    };
    let mut accept: Option<usize> = None;
    let proposed = cursor_rect
        .map(|rect| egui::pos2(rect.left(), rect.bottom() + 2.0))
        .unwrap_or_else(|| egui::pos2(screen.left() + 140.0, screen.top() + 140.0));
    let pos = egui::pos2(
        proposed
            .x
            .min(screen.right() - panel_width - 40.0)
            .max(screen.left() + 60.0),
        proposed
            .y
            .min(screen.bottom() - 260.0)
            .max(screen.top() + 80.0),
    );
    egui::Area::new(egui::Id::new("vscode-completion"))
        .order(Order::Foreground)
        .fixed_pos(pos)
        .show(ctx, |ui| {
            egui::Frame::NONE
                .fill(rgb(0x252526))
                .stroke(Stroke::new(1.0, rgb(0x454545)))
                .corner_radius(CornerRadius::same(4))
                .inner_margin(Margin::same(4))
                .show(ui, |ui| {
                    ui.set_width(panel_width);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.vertical(|ui| {
                            ui.set_width(420.0);
                            let page_start = (state.selected / 12) * 12;
                            let page_end = (page_start + 12).min(state.items.len());
                            for index in page_start..page_end {
                                let item = &state.items[index];
                                let (rect, response) =
                                    ui.allocate_exact_size(vec2(420.0, 24.0), Sense::click());
                                if index == state.selected {
                                    ui.painter().rect_filled(
                                        rect,
                                        CornerRadius::same(3),
                                        rgb(0x04395e),
                                    );
                                } else if response.hovered() {
                                    ui.painter().rect_filled(
                                        rect,
                                        CornerRadius::same(3),
                                        bg_hover(),
                                    );
                                }
                                ui.painter().text(
                                    egui::pos2(rect.left() + 8.0, rect.center().y),
                                    Align2::LEFT_CENTER,
                                    icon_glyph(completion_codicon(item.kind)),
                                    icon_font(13.0),
                                    accent_light(),
                                );
                                ui.painter().text(
                                    egui::pos2(rect.left() + 26.0, rect.center().y),
                                    Align2::LEFT_CENTER,
                                    &item.label,
                                    FontId::proportional(13.0),
                                    fg_bright(),
                                );
                                ui.painter().text(
                                    egui::pos2(rect.right() - 8.0, rect.center().y),
                                    Align2::RIGHT_CENTER,
                                    &item.detail,
                                    FontId::proportional(11.0),
                                    fg_muted(),
                                );
                                if response.clicked() {
                                    accept = Some(index);
                                }
                            }
                        });
                        if let Some(documentation) = documentation {
                            ui.separator();
                            ui.vertical(|ui| {
                                ui.set_width(220.0);
                                ui.label(
                                    RichText::new("Document")
                                        .size(11.0)
                                        .strong()
                                        .color(fg_muted()),
                                );
                                ui.add_space(2.0);
                                egui::ScrollArea::vertical()
                                    .id_salt("vscode-completion-docs")
                                    .max_height(250.0)
                                    .show(ui, |ui| {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(documentation)
                                                    .size(11.5)
                                                    .color(fg_primary()),
                                            )
                                            .wrap(),
                                        );
                                    });
                            });
                        }
                    });
                });
        });
    if let Some(index) = accept {
        if let Some(state) = app.lsp.completions.as_mut() {
            state.selected = index;
        }
        app.accept_completion();
    }
}

fn render_git_commit_view(app: &mut EditorApp, ctx: &egui::Context) {
    let Some(view) = app.git_commit_view.clone() else {
        return;
    };
    let mut close = false;
    egui::Window::new(format!("Git Commit — {}", view.short_hash))
        .id(egui::Id::new("vscode-git-commit-view"))
        .collapsible(false)
        .resizable(true)
        .default_width(980.0)
        .default_height(640.0)
        .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
        .order(Order::Foreground)
        .show(ctx, |ui| {
            if view.loading {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(
                        RichText::new(format!("Loading commit {}…", view.short_hash))
                            .size(12.5)
                            .color(fg_primary()),
                    );
                });
            } else if let Some(error) = &view.error {
                ui.label(
                    RichText::new(format!("Failed to load commit: {error}"))
                        .size(12.5)
                        .color(error_red()),
                );
            } else if let Some(details) = &view.details {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(&details.subject)
                            .size(16.0)
                            .strong()
                            .color(fg_bright()),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(
                                egui::Button::new(RichText::new("Close").color(fg_bright()))
                                    .fill(accent()),
                            )
                            .clicked()
                        {
                            close = true;
                        }
                    });
                });
                ui.label(
                    RichText::new(format!(
                        "{} · {} <{}> · {}",
                        details.short_hash,
                        details.author,
                        details.author_email,
                        details.author_date
                    ))
                    .size(11.5)
                    .color(fg_muted()),
                );
                if !details.parents.is_empty() {
                    let parents = details
                        .parents
                        .iter()
                        .map(|parent| parent.chars().take(12).collect::<String>())
                        .collect::<Vec<_>>()
                        .join(", ");
                    ui.label(
                        RichText::new(format!("Parents: {parents}"))
                            .size(11.0)
                            .color(fg_muted()),
                    );
                }
                if !details.body.is_empty() {
                    ui.add_space(4.0);
                    ui.label(RichText::new(&details.body).size(12.0).color(fg_primary()));
                }
                ui.add_space(6.0);
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Change Statistics and Patch")
                            .size(12.0)
                            .strong()
                            .color(fg_primary()),
                    );
                    if details.diff_truncated {
                        ui.label(
                            RichText::new("Patch is too large and was truncated")
                                .size(11.0)
                                .color(warning_orange()),
                        );
                    }
                });
                ui.add_space(4.0);
                egui::ScrollArea::both()
                    .id_salt("vscode-git-commit-diff")
                    .auto_shrink([false, false])
                    .max_height(430.0)
                    .show(ui, |ui| {
                        if details.diff.trim().is_empty() {
                            ui.label(
                                RichText::new("This commit has no textual diff to display (it is empty or a merge commit)")
                                    .size(12.0)
                                    .color(fg_muted()),
                            );
                        } else {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&details.diff)
                                        .font(FontId::monospace(11.5))
                                        .color(fg_primary()),
                                )
                                .extend()
                                .selectable(true),
                            );
                        }
                    });
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("Close (Esc)").clicked() {
                        close = true;
                    }
                    ui.label(
                        RichText::new("Commit details load on a background thread and do not block editor input")
                            .size(10.5)
                            .color(fg_muted()),
                    );
                });
            }
        });
    if close || ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
        app.close_git_commit_view();
    }
}

fn render_git_inline_peek(app: &mut EditorApp, ctx: &egui::Context) {
    let Some(peek) = app.git_inline_peek.clone() else {
        return;
    };
    let can_apply = app.quick_diff.hunk_actions_supported();
    let screen = ctx.content_rect();
    let width = 640.0;
    let pos = egui::pos2(
        peek.anchor_x
            .min(screen.right() - width - 24.0)
            .max(screen.left() + 24.0),
        (peek.anchor_y + 24.0)
            .min(screen.bottom() - 280.0)
            .max(screen.top() + 72.0),
    );
    let mut close = false;
    let mut open_full = false;
    let mut action: Option<rc_git::QuickDiffHunkAction> = None;
    egui::Area::new(egui::Id::new("vscode-git-inline-peek"))
        .order(Order::Foreground)
        .fixed_pos(pos)
        .show(ctx, |ui| {
            egui::Frame::NONE
                .fill(rgb(0x252526))
                .stroke(Stroke::new(1.0, rgb(0x454545)))
                .corner_radius(CornerRadius::same(4))
                .inner_margin(Margin::same(8))
                .show(ui, |ui| {
                    ui.set_width(width);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "Inline Diff · Line {} · Hunk #{}",
                                peek.hunk.new_start.max(1),
                                peek.hunk_index + 1
                            ))
                            .size(12.5)
                            .strong()
                            .color(fg_bright()),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.button("Close").clicked() {
                                close = true;
                            }
                        });
                    });
                    if let Some(error) = &peek.error {
                        ui.label(
                            RichText::new(error)
                                .size(11.5)
                                .color(Color32::from_rgb(0xf4, 0x87, 0x71)),
                        );
                    }
                    ui.separator();
                    egui::ScrollArea::both()
                        .id_salt("vscode-git-inline-peek-lines")
                        .max_height(240.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            if peek.hunk.lines.is_empty() {
                                ui.label(
                                    RichText::new("This diff hunk has no textual lines to display")
                                        .size(12.0)
                                        .color(fg_muted()),
                                );
                            }
                            for line in &peek.hunk.lines {
                                let (prefix, bg, color) = match line.kind {
                                    rc_git::DiffLineKind::Added => {
                                        ('+', rgb(0x1e3a24), rgb(0xb5cea8))
                                    }
                                    rc_git::DiffLineKind::Removed => {
                                        ('-', rgb(0x442222), rgb(0xf48771))
                                    }
                                    rc_git::DiffLineKind::Context => {
                                        (' ', Color32::TRANSPARENT, fg_primary())
                                    }
                                };
                                egui::Frame::NONE
                                    .fill(bg)
                                    .inner_margin(Margin::symmetric(5, 1))
                                    .show(ui, |ui| {
                                        ui.label(
                                            RichText::new(format!("{prefix}{}", line.text))
                                                .monospace()
                                                .size(12.5)
                                                .color(color),
                                        );
                                    });
                            }
                        });
                    ui.separator();
                    ui.horizontal(|ui| {
                        if can_apply {
                            if ui.button("Stage This Hunk").clicked() {
                                action = Some(rc_git::QuickDiffHunkAction::Stage);
                            }
                            if ui.button("Revert This Hunk").clicked() {
                                action = Some(rc_git::QuickDiffHunkAction::Revert);
                            }
                        }
                        if ui.button("Open Full Diff").clicked() {
                            open_full = true;
                        }
                        ui.label(
                            RichText::new("Per-hunk actions are only supported for unstaged changes in regular tracked text files")
                                .size(10.5)
                                .color(fg_muted()),
                        );
                    });
                });
        });
    if ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
        close = true;
    }
    if let Some(action) = action {
        app.apply_git_inline_peek_action(action);
    } else if open_full {
        app.git_inline_peek = None;
        app.open_git_diff(peek.path, false);
    } else if close {
        app.git_inline_peek = None;
    }
}

/// Paint character-level diff highlights behind text that is drawn separately.
/// The text is laid out with the row's monospace font so character-indexed
/// cursor positions yield accurate pixel spans, including CJK fallback widths.
#[allow(clippy::too_many_arguments)]
fn paint_inline_diff_highlights(
    painter: &egui::Painter,
    clip_rect: egui::Rect,
    text_x: f32,
    row_rect: egui::Rect,
    text: &str,
    ranges: &[std::ops::Range<usize>],
    color: Color32,
    char_offset: usize,
) {
    if ranges.is_empty() || text.is_empty() || color == Color32::TRANSPARENT {
        return;
    }
    let galley = painter.layout_no_wrap(text.to_string(), FontId::monospace(13.0), color);
    let clipped = painter.with_clip_rect(clip_rect);
    for range in ranges {
        if range.start >= range.end {
            continue;
        }
        let start = range.start + char_offset;
        let end = range.end + char_offset;
        let x0 = text_x
            + galley
                .pos_from_cursor(egui::text::CCursor::new(start))
                .left();
        let x1 = text_x + galley.pos_from_cursor(egui::text::CCursor::new(end)).left();
        if x1 <= x0 {
            continue;
        }
        let highlight = egui::Rect::from_min_max(
            egui::pos2(x0, row_rect.top() + 1.5),
            egui::pos2(x1, row_rect.bottom() - 1.5),
        );
        clipped.rect_filled(highlight, CornerRadius::same(2), color);
    }
}

/// Interactive Settings window: search, grouped controls and immediate writes
/// to the user settings.json layer (which the config watcher also observes).
fn render_dynamic_setting_spec(
    ui: &mut egui::Ui,
    spec: &crate::settings_ui::DynamicSettingSpec,
    settings: &Settings,
    edits: &mut Vec<(String, serde_json::Value)>,
) {
    use crate::settings_ui::DynamicSettingKind;
    let value = spec.effective_value(settings);
    egui::Frame::NONE
        .fill(rgb(0x252526))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new(&spec.label).size(13.0).color(fg_bright()));
                    if !spec.description.is_empty() {
                        ui.label(
                            RichText::new(&spec.description)
                                .size(11.0)
                                .color(fg_muted()),
                        );
                    }
                    ui.label(
                        RichText::new(&spec.key)
                            .monospace()
                            .size(10.5)
                            .color(fg_muted()),
                    );
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    match &spec.kind {
                        DynamicSettingKind::Bool => {
                            let mut checked = value.as_bool().unwrap_or(false);
                            if ui.checkbox(&mut checked, "").changed() {
                                edits.push((spec.key.clone(), serde_json::Value::Bool(checked)));
                            }
                        }
                        DynamicSettingKind::Integer { min, max } => {
                            let mut number = value.as_i64().unwrap_or(*min);
                            let response = ui.add(
                                egui::DragValue::new(&mut number)
                                    .range(*min..=*max)
                                    .speed(1),
                            );
                            if response.changed() {
                                edits.push((spec.key.clone(), serde_json::Value::from(number)));
                            }
                        }
                        DynamicSettingKind::Float { min, max, step } => {
                            let mut number = value.as_f64().unwrap_or(*min);
                            let response = ui.add(
                                egui::DragValue::new(&mut number)
                                    .range(*min..=*max)
                                    .speed(*step)
                                    .fixed_decimals(2),
                            );
                            if response.changed() {
                                if let Some(number) = serde_json::Number::from_f64(number) {
                                    edits.push((
                                        spec.key.clone(),
                                        serde_json::Value::Number(number),
                                    ));
                                }
                            }
                        }
                        DynamicSettingKind::Text => {
                            let mut text = value.as_str().unwrap_or("").to_string();
                            let response = ui.add(
                                TextEdit::singleline(&mut text)
                                    .desired_width(180.0)
                                    .margin(Margin::symmetric(8, 4))
                                    .background_color(bg_input())
                                    .text_color(fg_primary()),
                            );
                            if response.changed() {
                                edits.push((spec.key.clone(), serde_json::Value::String(text)));
                            }
                        }
                        DynamicSettingKind::Choices(choices) => {
                            let current = value
                                .as_str()
                                .or_else(|| choices.first().map(String::as_str))
                                .unwrap_or("");
                            let mut selected = current.to_string();
                            egui::ComboBox::from_id_salt((
                                "settings-ui-extension-choice",
                                spec.key.as_str(),
                            ))
                            .selected_text(current)
                            .show_ui(ui, |ui| {
                                for choice in choices {
                                    ui.selectable_value(
                                        &mut selected,
                                        choice.clone(),
                                        choice.as_str(),
                                    );
                                }
                            });
                            if selected != current {
                                edits.push((spec.key.clone(), serde_json::Value::String(selected)));
                            }
                        }
                    }
                });
            });
        });
}

fn render_settings_window(app: &mut EditorApp, ctx: &egui::Context) {
    let Some(state) = app.settings_ui.clone() else {
        return;
    };
    let settings = app.settings.clone();
    let mut open = true;
    let mut query = state.query.clone();
    let mut focus_search = state.focus_search;
    let mut error = state.error.clone();
    let mut edits: Vec<(String, serde_json::Value)> = Vec::new();
    let extension_specs =
        crate::settings_ui::dynamic_setting_specs(&app.extensions.configuration_contributions());
    let mut categories: Vec<String> = crate::settings_ui::setting_categories()
        .into_iter()
        .map(str::to_string)
        .collect();
    for spec in &extension_specs {
        if !categories.iter().any(|category| category == &spec.category) {
            categories.push(spec.category.clone());
        }
    }
    egui::Window::new("Settings")
        .id(egui::Id::new("vscode-settings-ui"))
        .collapsible(false)
        .resizable(true)
        .default_size([700.0, 560.0])
        .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            let response = ui.add(
                TextEdit::singleline(&mut query)
                    .id(egui::Id::new("settings-ui-query"))
                    .desired_width(f32::INFINITY)
                    .margin(Margin::symmetric(8, 5))
                    .background_color(bg_input())
                    .text_color(fg_primary())
                    .hint_text(
                        "Search settings (for example: font size, line numbers, git, fontSize)",
                    ),
            );
            if focus_search {
                response.request_focus();
                focus_search = false;
            }
            if let Some(message) = &error {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(message)
                        .size(12.0)
                        .color(Color32::from_rgb(0xf4, 0x87, 0x71)),
                );
            }
            ui.add_space(6.0);
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let mut shown = 0usize;
                    for category in &categories {
                        let specs: Vec<&crate::settings_ui::SettingSpec> =
                            crate::settings_ui::SETTINGS_SPECS
                                .iter()
                                .filter(|spec| {
                                    spec.category == category.as_str()
                                        && crate::settings_ui::setting_matches_query(spec, &query)
                                })
                                .collect();
                        let dynamic_specs: Vec<&crate::settings_ui::DynamicSettingSpec> =
                            extension_specs
                                .iter()
                                .filter(|spec| {
                                    spec.category.as_str() == category.as_str()
                                        && spec.matches_query(&query)
                                })
                                .collect();
                        if specs.is_empty() && dynamic_specs.is_empty() {
                            continue;
                        }
                        shown += specs.len() + dynamic_specs.len();
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(category)
                                .size(13.0)
                                .strong()
                                .color(accent_light()),
                        );
                        for spec in specs {
                            let value = spec.effective_value(&settings);
                            egui::Frame::NONE
                                .fill(rgb(0x252526))
                                .corner_radius(CornerRadius::same(4))
                                .inner_margin(Margin::symmetric(10, 8))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.vertical(|ui| {
                                            ui.label(
                                                RichText::new(spec.label)
                                                    .size(13.0)
                                                    .color(fg_bright()),
                                            );
                                            ui.label(
                                                RichText::new(spec.description)
                                                    .size(11.0)
                                                    .color(fg_muted()),
                                            );
                                            ui.label(
                                                RichText::new(spec.key)
                                                    .monospace()
                                                    .size(10.5)
                                                    .color(fg_muted()),
                                            );
                                        });
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| match spec.kind {
                                                crate::settings_ui::SettingKind::Bool => {
                                                    let mut checked =
                                                        value.as_bool().unwrap_or(false);
                                                    if ui.checkbox(&mut checked, "").changed() {
                                                        edits.push((
                                                            spec.key.to_string(),
                                                            serde_json::Value::Bool(checked),
                                                        ));
                                                    }
                                                }
                                                crate::settings_ui::SettingKind::Integer {
                                                    min,
                                                    max,
                                                } => {
                                                    let mut number = value.as_i64().unwrap_or(min);
                                                    let response = ui.add(
                                                        egui::DragValue::new(&mut number)
                                                            .range(min..=max)
                                                            .speed(1),
                                                    );
                                                    if response.changed() {
                                                        edits.push((
                                                            spec.key.to_string(),
                                                            serde_json::Value::from(number),
                                                        ));
                                                    }
                                                }
                                                crate::settings_ui::SettingKind::Float {
                                                    min,
                                                    max,
                                                    step,
                                                } => {
                                                    let mut number = value.as_f64().unwrap_or(min);
                                                    let response = ui.add(
                                                        egui::DragValue::new(&mut number)
                                                            .range(min..=max)
                                                            .speed(step)
                                                            .fixed_decimals(1),
                                                    );
                                                    if response.changed() {
                                                        if let Some(number) =
                                                            serde_json::Number::from_f64(number)
                                                        {
                                                            edits.push((
                                                                spec.key.to_string(),
                                                                serde_json::Value::Number(number),
                                                            ));
                                                        }
                                                    }
                                                }
                                                crate::settings_ui::SettingKind::Text => {
                                                    let mut text =
                                                        value.as_str().unwrap_or("").to_string();
                                                    let response = ui.add(
                                                        TextEdit::singleline(&mut text)
                                                            .desired_width(200.0)
                                                            .margin(Margin::symmetric(8, 4))
                                                            .background_color(bg_input())
                                                            .text_color(fg_primary()),
                                                    );
                                                    if response.changed() {
                                                        edits.push((
                                                            spec.key.to_string(),
                                                            serde_json::Value::String(text),
                                                        ));
                                                    }
                                                }
                                                crate::settings_ui::SettingKind::Choices(
                                                    choices,
                                                ) => {
                                                    let current =
                                                        value.as_str().unwrap_or(choices[0]);
                                                    let mut selected = current.to_string();
                                                    egui::ComboBox::from_id_salt((
                                                        "settings-ui-choice",
                                                        spec.key,
                                                    ))
                                                    .selected_text(current)
                                                    .show_ui(ui, |ui| {
                                                        for choice in choices {
                                                            ui.selectable_value(
                                                                &mut selected,
                                                                choice.to_string(),
                                                                *choice,
                                                            );
                                                        }
                                                    });
                                                    if selected != current {
                                                        edits.push((
                                                            spec.key.to_string(),
                                                            serde_json::Value::String(selected),
                                                        ));
                                                    }
                                                }
                                            },
                                        );
                                    });
                                });
                            ui.add_space(6.0);
                        }
                        for spec in dynamic_specs {
                            render_dynamic_setting_spec(ui, spec, &settings, &mut edits);
                            ui.add_space(6.0);
                        }
                    }
                    if shown == 0 {
                        ui.add_space(20.0);
                        ui.label(
                            RichText::new("No matching settings")
                                .size(12.0)
                                .color(fg_muted()),
                        );
                    }
                });
            if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                open = false;
            }
        });
    for (key, value) in edits {
        match app.write_user_setting(&key, value) {
            Ok(()) => error = None,
            Err(message) => error = Some(format!("Failed to write settings: {message}")),
        }
    }
    if open {
        app.settings_ui = Some(SettingsUiState {
            query,
            focus_search,
            error,
        });
    } else {
        app.settings_ui = None;
    }
}

fn render_git_diff_window(app: &mut EditorApp, ctx: &egui::Context) {
    let Some(mut view) = app.git_diff.clone() else {
        return;
    };
    let mut close = false;
    let mut toggle_stage = false;
    let title = format!(
        "{} — {}",
        relative_display(&view.path, &app.workspace_root),
        if view.staged {
            "Staged Changes"
        } else {
            "Changes"
        }
    );
    egui::Window::new(title)
        .collapsible(false)
        .resizable(true)
        .default_width(1080.0)
        .default_height(640.0)
        .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(if view.staged { "Staged" } else { "Workspace" })
                        .size(12.0)
                        .color(fg_muted()),
                );
                if ui
                    .button(if view.staged {
                        "Unstage"
                    } else {
                        "Stage Changes"
                    })
                    .clicked()
                {
                    toggle_stage = true;
                }
                ui.separator();
                if ui
                    .selectable_label(view.side_by_side, "Side by Side")
                    .clicked()
                {
                    view.side_by_side = true;
                }
                if ui.selectable_label(!view.side_by_side, "Unified").clicked() {
                    view.side_by_side = false;
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Close").clicked() {
                        close = true;
                    }
                });
            });
            ui.separator();
            egui::ScrollArea::both()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if view.files.is_empty() {
                        ui.label(
                            RichText::new("This file has no textual diff to display")
                                .size(12.0)
                                .color(fg_muted()),
                        );
                    }
                    for (file_index, file) in view.files.iter().enumerate() {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(relative_display(&file.path, &app.workspace_root))
                                .monospace()
                                .size(12.0)
                                .color(accent_light()),
                        );
                        if file.binary {
                            ui.label(
                                RichText::new("Binary files cannot be displayed as text")
                                    .size(12.0)
                                    .color(fg_muted()),
                            );
                            continue;
                        }
                        for (hunk_index, hunk) in file.hunks.iter().enumerate() {
                            let inline_hunk = view
                                .inline
                                .get(file_index)
                                .and_then(|file_hunks| file_hunks.get(hunk_index));
                            let header = format!(
                                "@@ -{},{} +{},{} @@",
                                hunk.old_start, hunk.old_lines, hunk.new_start, hunk.new_lines
                            );
                            let (rect, _) = ui.allocate_exact_size(
                                vec2(ui.available_width().max(900.0), 22.0),
                                Sense::hover(),
                            );
                            ui.painter()
                                .rect_filled(rect, CornerRadius::ZERO, rgb(0x264f78));
                            ui.painter().text(
                                egui::pos2(rect.left() + 8.0, rect.center().y),
                                Align2::LEFT_CENTER,
                                header,
                                FontId::monospace(12.0),
                                fg_bright(),
                            );
                            if view.side_by_side {
                                let total_width = ui.available_width().max(900.0);
                                let half = ((total_width - 1.0) / 2.0).max(200.0);
                                for (row_index, row) in
                                    side_by_side_diff_rows(hunk).into_iter().enumerate()
                                {
                                    let (rect, _) = ui.allocate_exact_size(
                                        vec2(total_width, 20.0),
                                        Sense::hover(),
                                    );
                                    let left_rect = egui::Rect::from_min_max(
                                        rect.min,
                                        egui::pos2(rect.left() + half, rect.bottom()),
                                    );
                                    let right_rect = egui::Rect::from_min_max(
                                        egui::pos2(left_rect.right() + 1.0, rect.top()),
                                        rect.max,
                                    );
                                    let removed = matches!(
                                        row.kind,
                                        SideBySideDiffKind::Modified | SideBySideDiffKind::Removed
                                    );
                                    let added = matches!(
                                        row.kind,
                                        SideBySideDiffKind::Modified | SideBySideDiffKind::Added
                                    );
                                    if removed && row.old_text.is_some() {
                                        ui.painter().rect_filled(
                                            left_rect,
                                            CornerRadius::ZERO,
                                            rgb(0x442222),
                                        );
                                    }
                                    if added && row.new_text.is_some() {
                                        ui.painter().rect_filled(
                                            right_rect,
                                            CornerRadius::ZERO,
                                            rgb(0x1e3a24),
                                        );
                                    }
                                    ui.painter().line_segment(
                                        [
                                            egui::pos2(left_rect.right(), rect.top()),
                                            egui::pos2(left_rect.right(), rect.bottom()),
                                        ],
                                        Stroke::new(1.0, rgb(0x3c3c3c)),
                                    );
                                    if row.kind == SideBySideDiffKind::Modified {
                                        if let Some(inline_row) =
                                            inline_hunk.and_then(|hunk| hunk.rows.get(row_index))
                                        {
                                            if let Some(text) = row.old_text {
                                                paint_inline_diff_highlights(
                                                    ui.painter(),
                                                    left_rect,
                                                    left_rect.left() + 42.0,
                                                    rect,
                                                    text,
                                                    &inline_row.old_ranges,
                                                    rgb(0x7a2b2b),
                                                    0,
                                                );
                                            }
                                            if let Some(text) = row.new_text {
                                                paint_inline_diff_highlights(
                                                    ui.painter(),
                                                    right_rect,
                                                    right_rect.left() + 42.0,
                                                    rect,
                                                    text,
                                                    &inline_row.new_ranges,
                                                    rgb(0x2d5d35),
                                                    0,
                                                );
                                            }
                                        }
                                    }
                                    let left_painter = ui.painter().with_clip_rect(left_rect);
                                    if let Some(number) = row.old_line {
                                        left_painter.text(
                                            egui::pos2(left_rect.left() + 6.0, rect.center().y),
                                            Align2::LEFT_CENTER,
                                            number.to_string(),
                                            FontId::monospace(11.0),
                                            fg_muted(),
                                        );
                                    }
                                    if let Some(text) = row.old_text {
                                        left_painter.text(
                                            egui::pos2(left_rect.left() + 42.0, rect.center().y),
                                            Align2::LEFT_CENTER,
                                            text,
                                            FontId::monospace(13.0),
                                            if removed { rgb(0xf48771) } else { fg_primary() },
                                        );
                                    }
                                    let right_painter = ui.painter().with_clip_rect(right_rect);
                                    if let Some(number) = row.new_line {
                                        right_painter.text(
                                            egui::pos2(right_rect.left() + 6.0, rect.center().y),
                                            Align2::LEFT_CENTER,
                                            number.to_string(),
                                            FontId::monospace(11.0),
                                            fg_muted(),
                                        );
                                    }
                                    if let Some(text) = row.new_text {
                                        right_painter.text(
                                            egui::pos2(right_rect.left() + 42.0, rect.center().y),
                                            Align2::LEFT_CENTER,
                                            text,
                                            FontId::monospace(13.0),
                                            if added { rgb(0xb5cea8) } else { fg_primary() },
                                        );
                                    }
                                }
                            } else {
                                for (line_index, line) in hunk.lines.iter().enumerate() {
                                    let (prefix, bg, color) = match line.kind {
                                        rc_git::DiffLineKind::Added => {
                                            ('+', rgb(0x1e3a24), rgb(0xb5cea8))
                                        }
                                        rc_git::DiffLineKind::Removed => {
                                            ('-', rgb(0x442222), rgb(0xf48771))
                                        }
                                        rc_git::DiffLineKind::Context => {
                                            (' ', Color32::TRANSPARENT, fg_primary())
                                        }
                                    };
                                    let (rect, _) = ui.allocate_exact_size(
                                        vec2(ui.available_width().max(900.0), 20.0),
                                        Sense::hover(),
                                    );
                                    if bg != Color32::TRANSPARENT {
                                        ui.painter().rect_filled(rect, CornerRadius::ZERO, bg);
                                    }
                                    let full_text = format!("{prefix}{}", line.text);
                                    if let Some(ranges) = inline_hunk
                                        .and_then(|hunk| hunk.unified.get(line_index))
                                        .and_then(|ranges| ranges.as_deref())
                                    {
                                        let highlight = match line.kind {
                                            rc_git::DiffLineKind::Removed => rgb(0x7a2b2b),
                                            rc_git::DiffLineKind::Added => rgb(0x2d5d35),
                                            rc_git::DiffLineKind::Context => Color32::TRANSPARENT,
                                        };
                                        paint_inline_diff_highlights(
                                            ui.painter(),
                                            rect,
                                            rect.left() + 8.0,
                                            rect,
                                            &full_text,
                                            ranges,
                                            highlight,
                                            1,
                                        );
                                    }
                                    ui.painter().text(
                                        egui::pos2(rect.left() + 8.0, rect.center().y),
                                        Align2::LEFT_CENTER,
                                        &full_text,
                                        FontId::monospace(13.0),
                                        color,
                                    );
                                }
                            }
                        }
                    }
                });
        });
    if toggle_stage {
        app.git_diff = None;
        app.toggle_git_stage(view.path.clone(), view.staged);
    } else if close {
        app.git_diff = None;
    } else if let Some(stored) = app.git_diff.as_mut() {
        stored.side_by_side = view.side_by_side;
    }
}

fn render_diff_rows_grid(
    ui: &mut egui::Ui,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    rows: &[ConflictDiffRow],
    pane_width: f32,
    empty_text: &str,
) {
    if rows.is_empty() {
        ui.label(RichText::new(empty_text).size(12.0).color(fg_muted()));
    }
    egui::Grid::new(id_salt)
        .num_columns(4)
        .spacing([8.0, 0.0])
        .show(ui, |ui| {
            for row in rows {
                let (left_no, left_text, left_bg, left_fg) = match &row.left {
                    Some((number, text)) => (
                        format!("{number:>4}"),
                        text.as_str(),
                        if row.kind == ConflictDiffKind::Removed {
                            rgb(0x442222)
                        } else {
                            Color32::TRANSPARENT
                        },
                        if row.kind == ConflictDiffKind::Removed {
                            rgb(0xf48771)
                        } else {
                            fg_primary()
                        },
                    ),
                    None => ("    ".into(), "", Color32::TRANSPARENT, fg_muted()),
                };
                let (right_no, right_text, right_bg, right_fg) = match &row.right {
                    Some((number, text)) => (
                        format!("{number:>4}"),
                        text.as_str(),
                        if row.kind == ConflictDiffKind::Added {
                            rgb(0x1e3a24)
                        } else {
                            Color32::TRANSPARENT
                        },
                        if row.kind == ConflictDiffKind::Added {
                            rgb(0xb5cea8)
                        } else {
                            fg_primary()
                        },
                    ),
                    None => ("    ".into(), "", Color32::TRANSPARENT, fg_muted()),
                };
                ui.label(
                    RichText::new(left_no)
                        .monospace()
                        .size(11.5)
                        .color(fg_muted()),
                );
                ui.allocate_ui_with_layout(
                    vec2(pane_width, 20.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        egui::Frame::NONE
                            .fill(left_bg)
                            .inner_margin(Margin::symmetric(4, 1))
                            .show(ui, |ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(if left_text.is_empty() {
                                            " "
                                        } else {
                                            left_text
                                        })
                                        .monospace()
                                        .size(12.5)
                                        .color(left_fg),
                                    )
                                    .extend(),
                                );
                            });
                    },
                );
                ui.label(
                    RichText::new(right_no)
                        .monospace()
                        .size(11.5)
                        .color(fg_muted()),
                );
                ui.allocate_ui_with_layout(
                    vec2(pane_width, 20.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        egui::Frame::NONE
                            .fill(right_bg)
                            .inner_margin(Margin::symmetric(4, 1))
                            .show(ui, |ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(if right_text.is_empty() {
                                            " "
                                        } else {
                                            right_text
                                        })
                                        .monospace()
                                        .size(12.5)
                                        .color(right_fg),
                                    )
                                    .extend(),
                                );
                            });
                    },
                );
                ui.end_row();
            }
        });
}

fn render_merge_readonly_pane(ui: &mut egui::Ui, title: &str, title_color: Color32, text: &str) {
    ui.vertical(|ui| {
        ui.label(RichText::new(title).size(12.5).color(title_color));
        egui::Frame::NONE
            .fill(bg_editor())
            .stroke(Stroke::new(1.0, bg_border()))
            .corner_radius(CornerRadius::same(3))
            .inner_margin(Margin::same(4))
            .show(ui, |ui| {
                egui::ScrollArea::both()
                    .id_salt(("vscode-merge-pane", title))
                    .max_height(190.0)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let mut readonly = text.to_string();
                        ui.add(
                            egui::TextEdit::multiline(&mut readonly)
                                .code_editor()
                                .interactive(false)
                                .text_color(fg_primary())
                                .desired_rows(10)
                                .desired_width(f32::INFINITY),
                        );
                    });
            });
    });
}

fn render_merge_editor_window(app: &mut EditorApp, ctx: &egui::Context) {
    let Some(display) = app
        .merge_editor
        .as_ref()
        .map(|state| relative_display(&state.path, &app.workspace_root))
    else {
        return;
    };
    let Some(state) = app.merge_editor.as_mut() else {
        return;
    };
    #[derive(Clone, Copy)]
    enum MergeUiAction {
        Choice(Option<MergeEditorChoice>),
        Previous,
        Next,
        Reset,
        Apply,
    }
    let mut action: Option<MergeUiAction> = None;
    let mut close = false;
    let count = state.conflicts.len();
    let selected_index = state.selected;
    let conflict = state.conflicts.get(selected_index).cloned();
    let selected_choice = state.choices.get(selected_index).copied().flatten();
    let edited = state.result_edited;
    let focus_result = state.focus_result;
    state.focus_result = false;

    egui::Window::new(format!("{display}: Merge Editor"))
        .id(egui::Id::new("vscode-merge-editor"))
        .collapsible(false)
        .resizable(true)
        .default_size([1280.0, 790.0])
        .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                close = true;
            }
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Three-Way Merge").size(14.0).color(fg_bright()));
                ui.label(
                    RichText::new(format!("Conflicts {} / {}", selected_index + 1, count))
                        .size(12.0)
                        .color(accent_light()),
                );
                if edited {
                    ui.label(
                        RichText::new("Result manually edited")
                            .size(11.5)
                            .color(warning_orange()),
                    );
                }
                ui.separator();
                if ui.button("← Previous").clicked() {
                    action = Some(MergeUiAction::Previous);
                }
                if ui.button("Next →").clicked() {
                    action = Some(MergeUiAction::Next);
                }
                if ui
                    .add_enabled(!edited, egui::Button::new("Reset Result"))
                    .on_hover_text("Discard quick picks and manual edits, restoring the original conflict markers")
                    .clicked()
                {
                    action = Some(MergeUiAction::Reset);
                }
                if ui
                    .add(
                        egui::Button::new(RichText::new("Apply Merge Result").color(fg_bright()))
                            .fill(accent()),
                    )
                    .on_hover_text("Write the editable result back to the document as one undoable transaction")
                    .clicked()
                {
                    action = Some(MergeUiAction::Apply);
                }
                if ui.button("Close").clicked() {
                    close = true;
                }
            });
            ui.separator();
            if let Some(conflict) = &conflict {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("Current conflict:")
                            .size(12.0)
                            .color(fg_primary()),
                    );
                    let choices = [
                        (MergeEditorChoice::Current, "Accept Current", true),
                        (MergeEditorChoice::Incoming, "Accept Incoming", true),
                        (MergeEditorChoice::Both, "Accept Both", true),
                        (
                            MergeEditorChoice::Base,
                            "Accept Base",
                            conflict.base.is_some(),
                        ),
                    ];
                    for (choice, label, available) in choices {
                        let selected = selected_choice == Some(choice);
                        let button = egui::Button::new(
                            RichText::new(label)
                                .size(12.0)
                                .color(if selected { fg_bright() } else { fg_primary() }),
                        )
                        .fill(if selected { accent() } else { rgb(0x333333) })
                        .stroke(Stroke::new(1.0, rgb(0x474747)))
                        .corner_radius(CornerRadius::same(3));
                        let enabled = available && !edited;
                        let response = ui
                            .add_enabled(enabled, button)
                            .on_hover_text(if edited {
                                "Result has manual edits; reset the result before using quick picks"
                            } else if !available {
                                "This conflict does not include a common diff3 base"
                            } else {
                                "Rebuild the merge result with this version"
                            });
                        if response.clicked() {
                            action = Some(MergeUiAction::Choice(Some(choice)));
                        }
                    }
                    if selected_choice.is_some()
                        && ui
                            .add_enabled(!edited, egui::Button::new("Reset This Hunk"))
                            .clicked()
                    {
                        action = Some(MergeUiAction::Choice(None));
                    }
                });
                ui.add_space(4.0);
                ui.columns(3, |columns| {
                    render_merge_readonly_pane(
                        &mut columns[0],
                        &format!("Current · {}", conflict.current_label),
                        accent_light(),
                        &conflict.current,
                    );
                    if let Some(base) = &conflict.base {
                        render_merge_readonly_pane(
                            &mut columns[1],
                            "Common Base",
                            fg_muted(),
                            base,
                        );
                    } else {
                        columns[1].vertical(|ui| {
                            ui.label(RichText::new("Common Base").size(12.5).color(fg_muted()));
                            egui::Frame::NONE
                                .fill(bg_editor())
                                .stroke(Stroke::new(1.0, bg_border()))
                                .corner_radius(CornerRadius::same(3))
                                .inner_margin(Margin::same(6))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new("This conflict does not include a common diff3 base.\nUse git config merge.conflictStyle diff3 to generate a base, or continue editing the result directly.")
                                            .size(11.5)
                                            .color(fg_muted()),
                                    );
                                });
                        });
                    }
                    render_merge_readonly_pane(
                        &mut columns[2],
                        &format!("Incoming · {}", conflict.incoming_label),
                        warning_orange(),
                        &conflict.incoming,
                    );
                });
            }
            ui.add_space(6.0);
            ui.separator();
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Merge Result (editable)")
                        .size(13.0)
                        .color(fg_bright()),
                );
                ui.label(
                    RichText::new("Quick picks rebuild from the original conflict; after manual edits, reset the result before using quick picks")
                        .size(11.0)
                        .color(fg_muted()),
                );
            });
            let result_response = ui.add(
                egui::TextEdit::multiline(&mut state.result)
                    .id(egui::Id::new("vscode-merge-result"))
                    .code_editor()
                    .desired_rows(14)
                    .desired_width(f32::INFINITY)
                    .background_color(bg_editor()),
            );
            if result_response.changed() {
                state.result_edited = true;
            }
            if focus_result {
                result_response.request_focus();
            }
        });

    match action {
        Some(MergeUiAction::Choice(choice)) => {
            app.set_merge_editor_choice(choice);
        }
        Some(MergeUiAction::Previous) => {
            app.select_merge_conflict(false);
        }
        Some(MergeUiAction::Next) => {
            app.select_merge_conflict(true);
        }
        Some(MergeUiAction::Reset) => app.reset_merge_editor_result(),
        Some(MergeUiAction::Apply) => {
            app.apply_merge_editor_result();
        }
        None => {}
    }
    if close {
        app.merge_editor = None;
        app.status = "Closed the merge editor without applying the result".into();
    }
}

fn diff_rows_pane_width(rows: &[ConflictDiffRow]) -> f32 {
    let max_chars = rows
        .iter()
        .flat_map(|row| [row.left.as_ref(), row.right.as_ref()])
        .flatten()
        .map(|(_, line)| line.chars().count())
        .max()
        .unwrap_or(20);
    ((max_chars as f32 * 7.8) + 72.0).clamp(360.0, 1400.0)
}

fn render_conflict_compare_window(app: &mut EditorApp, ctx: &egui::Context) {
    let Some(view) = app.conflict_compare.clone() else {
        return;
    };
    let mut close = false;
    let display = relative_display(&view.path, &app.workspace_root);
    let title = format!("{display}: Current Change ↔ Incoming Change");
    let pane_width = diff_rows_pane_width(&view.rows);
    egui::Window::new(title)
        .id(egui::Id::new("vscode-conflict-compare"))
        .collapsible(false)
        .resizable(true)
        .default_size([1040.0, 620.0])
        .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                close = true;
            }
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("Conflicts {} / {}", view.index + 1, view.total))
                        .size(12.0)
                        .color(fg_muted()),
                );
                ui.label(
                    RichText::new(format!("Current: {}", view.current_label))
                        .size(12.0)
                        .color(accent_light()),
                );
                ui.label(RichText::new("↔").size(13.0).color(fg_muted()));
                ui.label(
                    RichText::new(format!("Incoming: {}", view.incoming_label))
                        .size(12.0)
                        .color(warning_orange()),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Close").clicked() {
                        close = true;
                    }
                });
            });
            ui.separator();
            egui::ScrollArea::both()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    render_diff_rows_grid(
                        ui,
                        ("conflict-compare-grid", view.index, view.total),
                        &view.rows,
                        pane_width,
                        "Both sides of this conflict hunk are empty",
                    );
                });
        });
    if close {
        app.conflict_compare = None;
    }
}

fn render_external_compare_window(app: &mut EditorApp, ctx: &egui::Context) {
    let Some(view) = app.external_compare.clone() else {
        return;
    };
    let display = relative_display(&view.prompt.path, &app.workspace_root);
    let title = format!("{display}: Editor ↔ Disk");
    let pane_width = diff_rows_pane_width(&view.rows);
    let mut close = false;
    let mut decision: Option<ExternalChangeDecision> = None;
    egui::Window::new(title)
        .id(egui::Id::new("vscode-external-compare"))
        .collapsible(false)
        .resizable(true)
        .default_size([1120.0, 660.0])
        .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                close = true;
            }
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Editor (unsaved)")
                        .size(12.0)
                        .color(accent_light()),
                );
                ui.label(RichText::new("↔").size(13.0).color(fg_muted()));
                ui.label(
                    RichText::new("Disk (changed)")
                        .size(12.0)
                        .color(warning_orange()),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Close").clicked() {
                        close = true;
                    }
                });
            });
            ui.separator();
            egui::ScrollArea::both()
                .auto_shrink([false, false])
                .max_height(520.0)
                .show(ui, |ui| {
                    render_diff_rows_grid(
                        ui,
                        "external-compare-grid",
                        &view.rows,
                        pane_width,
                        "Editor and disk contents match",
                    );
                });
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add(
                        egui::Button::new(RichText::new("Reload from Disk").color(fg_bright()))
                            .fill(accent()),
                    )
                    .clicked()
                {
                    decision = Some(ExternalChangeDecision::ReloadFromDisk);
                }
                if ui.button("Overwrite Disk with Editor Contents").clicked() {
                    decision = Some(ExternalChangeDecision::OverwriteDisk);
                }
                if ui.button("Keep Editor Contents").clicked() {
                    decision = Some(ExternalChangeDecision::Dismiss);
                }
            });
        });
    if let Some(decision) = decision {
        app.resolve_external_compare(Some(decision));
    } else if close {
        app.resolve_external_compare(None);
    }
}

fn render_terminal_scheme_prompt(app: &mut EditorApp, ctx: &egui::Context) {
    let Some(prompt) = app.terminal_scheme_prompt.clone() else {
        return;
    };
    let mut allow = false;
    let mut cancel = false;
    egui::Window::new("Allow the terminal to open an external protocol?")
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
        .order(Order::Foreground)
        .show(ctx, |ui| {
            ui.set_width(520.0);
            ui.label(
                RichText::new(format!(
                    "Terminal output requested to open a {}: link, but this scheme is not on the allow list.",
                    prompt.scheme
                ))
                .size(13.0)
                .color(fg_bright()),
            );
            ui.add_space(4.0);
            ui.label(
                RichText::new(&prompt.uri)
                    .monospace()
                    .size(11.5)
                    .color(accent_light()),
            );
            ui.add_space(6.0);
            ui.label(
                RichText::new("Opening an external URI can start a system protocol handler and introduce security risk. Allow it only for trusted sources; the scheme will be added to terminal.integrated.allowedLinkSchemes.")
                    .size(11.5)
                    .color(warning_orange()),
            );
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new(format!("Allow {} and Open", prompt.scheme))
                                .color(fg_bright()),
                        )
                        .fill(accent()),
                    )
                    .clicked()
                {
                    allow = true;
                }
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
            });
            if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                cancel = true;
            }
        });
    if allow {
        app.resolve_terminal_scheme_prompt(true);
    } else if cancel {
        app.resolve_terminal_scheme_prompt(false);
    }
}

fn render_breakpoint_editor(app: &mut EditorApp, ctx: &egui::Context) {
    let Some(editor) = app.debug.breakpoint_editor.as_mut() else {
        return;
    };
    let mut submit = false;
    let mut cancel = false;
    egui::Window::new("Edit Breakpoint")
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
        .order(Order::Foreground)
        .show(ctx, |ui| {
            ui.set_width(500.0);
            let display = editor
                .path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| editor.path.display().to_string());
            ui.label(
                RichText::new(format!("{display}:{}", editor.line))
                    .size(13.5)
                    .color(fg_bright()),
            );
            ui.label(
                RichText::new("Conditional breakpoints pause only when the expression is true; hit counts accept a number or expression depending on the adapter; a non-empty log message creates a Logpoint that logs without pausing.")
                    .size(11.0)
                    .color(fg_muted()),
            );
            ui.add_space(10.0);

            ui.label(RichText::new("Condition Expression (condition)").size(11.5).color(fg_primary()));
            let condition = ui.add(
                TextEdit::singleline(&mut editor.condition)
                    .id(egui::Id::new("vscode-breakpoint-condition"))
                    .desired_width(f32::INFINITY)
                    .margin(Margin::symmetric(8, 5))
                    .background_color(bg_input())
                    .text_color(fg_primary())
                    .font(FontId::monospace(12.0))
                    .hint_text("For example: a > 1 or x == 42"),
            );
            if editor.focus {
                condition.request_focus();
                editor.focus = false;
            }
            ui.add_space(6.0);

            ui.label(RichText::new("Hit Count (hitCondition)").size(11.5).color(fg_primary()));
            ui.add(
                TextEdit::singleline(&mut editor.hit_condition)
                    .id(egui::Id::new("vscode-breakpoint-hit-condition"))
                    .desired_width(f32::INFINITY)
                    .margin(Margin::symmetric(8, 5))
                    .background_color(bg_input())
                    .text_color(fg_primary())
                    .font(FontId::monospace(12.0))
                    .hint_text("For example: 5 or >= 3"),
            );
            ui.add_space(6.0);

            ui.label(RichText::new("Log Message (logMessage)").size(11.5).color(fg_primary()));
            ui.add(
                TextEdit::singleline(&mut editor.log_message)
                    .id(egui::Id::new("vscode-breakpoint-log-message"))
                    .desired_width(f32::INFINITY)
                    .margin(Margin::symmetric(8, 5))
                    .background_color(bg_input())
                    .text_color(fg_primary())
                    .font(FontId::monospace(12.0))
                    .hint_text("For example: a = {a}, b = {b}"),
            );
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui
                    .add(
                        egui::Button::new(RichText::new("Save and Apply").color(fg_bright()))
                            .fill(accent()),
                    )
                    .clicked()
                {
                    submit = true;
                }
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
                ui.add_space(8.0);
                ui.label(
                    RichText::new("Enter saves · Esc cancels")
                        .size(10.5)
                        .color(fg_muted()),
                );
            });
            if ui.input(|input| input.key_pressed(egui::Key::Enter)) {
                submit = true;
            }
            if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                cancel = true;
            }
        });
    if cancel {
        app.debug.cancel_breakpoint_editor();
        app.status = "Breakpoint editing cancelled".into();
    } else if submit && app.debug.save_breakpoint_editor() {
        app.status = app.debug.status.clone();
    }
}
fn render_exception_condition_editor(app: &mut EditorApp, ctx: &egui::Context) {
    let options_supported = app.debug.supports_exception_filter_options();
    let has_session = app.debug.session.is_some();
    let Some(editor) = app.debug.exception_condition_editor.as_mut() else {
        return;
    };
    let mut submit = false;
    let mut cancel = false;
    egui::Window::new("Exception Breakpoint Condition")
        .id(egui::Id::new("vscode-exception-condition-editor"))
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
        .order(Order::Foreground)
        .show(ctx, |ui| {
            ui.set_width(460.0);
            ui.label(RichText::new(&editor.label).size(14.0).color(fg_bright()));
            if let Some(description) = &editor.description {
                ui.label(RichText::new(description).size(11.5).color(fg_primary()));
            }
            ui.label(
                RichText::new("Match this exception filter only when the expression is true; leave empty for unconditional matching.")
                    .size(11.0)
                    .color(fg_muted()),
            );
            if has_session && !options_supported {
                ui.label(
                    RichText::new(
                        "The adapter does not advertise supportsExceptionFilterOptions: the condition is preserved but will not be sent in this session.",
                    )
                    .size(11.0)
                    .color(warning_orange()),
                );
            }
            ui.add_space(10.0);
            ui.label(RichText::new("Condition Expression (condition)").size(11.5).color(fg_primary()));
            let response = ui.add(
                TextEdit::singleline(&mut editor.condition)
                    .id(egui::Id::new("vscode-exception-condition-input"))
                    .desired_width(f32::INFINITY)
                    .margin(Margin::symmetric(8, 6))
                    .background_color(bg_input())
                    .text_color(fg_primary())
                    .font(FontId::monospace(12.0))
                    .hint_text(
                        editor
                            .condition_description
                            .as_deref()
                            .unwrap_or("For example: exc is not None"),
                    ),
            );
            if editor.focus {
                response.request_focus();
                editor.focus = false;
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui
                    .add(
                        egui::Button::new(RichText::new("Save and Apply").color(fg_bright()))
                            .fill(accent()),
                    )
                    .clicked()
                {
                    submit = true;
                }
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
                ui.add_space(8.0);
                ui.label(
                    RichText::new("Enter saves · Esc cancels")
                        .size(10.5)
                        .color(fg_muted()),
                );
            });
            if ui.input(|input| input.key_pressed(egui::Key::Enter)) {
                submit = true;
            }
            if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                cancel = true;
            }
        });
    if cancel {
        app.debug.cancel_exception_condition_editor();
        app.status = "Exception breakpoint condition editing cancelled".into();
    } else if submit && app.debug.save_exception_condition_editor() {
        app.status = app.debug.status.clone();
    }
}

fn render_task_input_prompt(app: &mut EditorApp, ctx: &egui::Context) {
    let Some(prompt) = app.task_input_prompt.as_mut() else {
        return;
    };
    let current = prompt.current.clone();
    let mut submit = false;
    let mut cancel = false;
    let step = prompt.answers.len() + 1;
    let description = current.description.as_deref().unwrap_or(&current.id);
    egui::Window::new("Task Input")
        .id(egui::Id::new("vscode-task-input"))
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
        .order(Order::Foreground)
        .show(ctx, |ui| {
            ui.set_width(440.0);
            ui.label(
                RichText::new(format!("Input {step} / {}", prompt.total))
                    .size(11.0)
                    .color(fg_muted()),
            );
            ui.label(RichText::new(description).size(14.0).color(fg_bright()));
            ui.add_space(8.0);
            match &current.kind {
                TaskInputKind::PromptString { password } => {
                    let response = ui.add(
                        TextEdit::singleline(&mut prompt.value)
                            .id(egui::Id::new(("task-input-string", &current.id)))
                            .password(*password)
                            .desired_width(f32::INFINITY)
                            .margin(Margin::symmetric(8, 6))
                            .background_color(bg_input())
                            .text_color(fg_primary())
                            .hint_text("Enter a value"),
                    );
                    if prompt.focus {
                        response.request_focus();
                    }
                    if response.has_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter))
                    {
                        submit = true;
                    }
                }
                TaskInputKind::Command { command, .. } => {
                    ui.label(
                        RichText::new(format!("Resolving task input command: {command}"))
                            .size(12.0)
                            .color(fg_muted()),
                    );
                }
                TaskInputKind::PickString { options } => {
                    for (index, option) in options.iter().enumerate() {
                        let label = if option.label == option.value {
                            option.label.clone()
                        } else {
                            format!("{}  ({})", option.label, option.value)
                        };
                        if ui
                            .selectable_label(prompt.selected == index, label)
                            .clicked()
                        {
                            prompt.selected = index;
                        }
                    }
                    if ui.input(|input| input.key_pressed(egui::Key::Enter)) {
                        submit = true;
                    }
                }
            }
            if let Some(error) = &prompt.error {
                ui.label(RichText::new(error).size(11.5).color(error_red()));
            }
            if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                cancel = true;
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let confirm_label = if prompt.remaining.is_empty() {
                    "Run Task"
                } else {
                    "Next"
                };
                if ui
                    .add(
                        egui::Button::new(RichText::new(confirm_label).color(fg_bright()))
                            .fill(accent()),
                    )
                    .clicked()
                {
                    submit = true;
                }
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
                ui.add_space(8.0);
                ui.label(
                    RichText::new("Enter confirms · Esc cancels")
                        .size(10.5)
                        .color(fg_muted()),
                );
            });
        });
    prompt.focus = false;
    if cancel {
        app.cancel_task_input_prompt();
    } else if submit {
        app.submit_task_input_prompt();
    }
}

fn render_git_stash_prompt(app: &mut EditorApp, ctx: &egui::Context) {
    let Some(prompt) = app.git_stash_prompt.as_mut() else {
        return;
    };
    let mut submit = false;
    let mut cancel = false;
    egui::Window::new("Stash Changes")
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
        .order(Order::Foreground)
        .show(ctx, |ui| {
            ui.set_width(430.0);
            ui.label(
                RichText::new("Save current workspace changes to the Git stash.")
                    .size(13.0)
                    .color(fg_bright()),
            );
            ui.label(
                RichText::new("Message is optional; untracked files are included by default and can be disabled below.")
                    .size(11.0)
                    .color(fg_muted()),
            );
            ui.add_space(8.0);
            let response = ui.add(
                TextEdit::singleline(&mut prompt.message)
                    .id(egui::Id::new("git-stash-message"))
                    .desired_width(f32::INFINITY)
                    .margin(Margin::symmetric(8, 5))
                    .background_color(bg_input())
                    .text_color(fg_primary())
                    .hint_text("Stash message (optional)"),
            );
            if prompt.focus {
                response.request_focus();
            }
            ui.add_space(6.0);
            ui.checkbox(&mut prompt.include_untracked, "Include untracked files (-u)");
            if response.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                submit = true;
            }
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                cancel = true;
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui
                    .add(egui::Button::new(RichText::new("Stash").color(fg_bright())).fill(accent()))
                    .clicked()
                {
                    submit = true;
                }
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
            });
        });
    prompt.focus = false;
    if cancel {
        app.git_stash_prompt = None;
        app.status = "Stash cancelled".into();
    } else if submit {
        app.submit_git_stash_prompt();
    }
}

fn render_external_change_prompt(app: &mut EditorApp, ctx: &egui::Context) {
    let Some(prompt) = app.external_change_prompt.as_ref() else {
        return;
    };
    let path = prompt.path.clone();
    let removed = prompt.observed_stamp.is_none();
    let display = relative_display(&path, &app.workspace_root);
    let mut decision: Option<ExternalChangeDecision> = None;
    let mut compare = false;
    egui::Window::new("File Changed on Disk")
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
        .order(Order::Foreground)
        .show(ctx, |ui| {
            ui.set_width(470.0);
            ui.label(
                RichText::new(if removed {
                    "This file was deleted from disk but still has content open in the editor."
                } else {
                    "This file was modified on disk by another program while the editor has unsaved changes."
                })
                .size(13.0)
                .color(fg_bright()),
            );
            ui.label(
                RichText::new("Choose how to proceed so unsaved work is not overwritten.")
                    .size(11.0)
                    .color(fg_muted()),
            );
            ui.add_space(4.0);
            ui.label(RichText::new(display).size(10.5).color(fg_muted()));
            ui.add_space(12.0);
            ui.horizontal_wrapped(|ui| {
                if !removed && ui.button("Compare").clicked() {
                    compare = true;
                }
                if !removed
                    && ui
                        .add(
                            egui::Button::new(RichText::new("Reload from Disk").color(fg_bright()))
                                .fill(accent()),
                        )
                        .clicked()
                {
                    decision = Some(ExternalChangeDecision::ReloadFromDisk);
                }
                let overwrite_label = if removed {
                    "Recreate File"
                } else {
                    "Overwrite Disk with Editor Contents"
                };
                if ui.button(overwrite_label).clicked() {
                    decision = Some(ExternalChangeDecision::OverwriteDisk);
                }
                if ui.button("Keep Editor Contents").clicked() {
                    decision = Some(ExternalChangeDecision::Dismiss);
                }
            });
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                decision = Some(ExternalChangeDecision::Dismiss);
            }
        });
    if compare {
        app.open_external_compare();
    } else if let Some(decision) = decision {
        app.resolve_external_change_prompt(decision);
    }
}

fn render_task_close_prompt(app: &mut EditorApp, ctx: &egui::Context) {
    let Some(prompt) = app.task_close_prompt.as_ref() else {
        return;
    };
    let labels = prompt.labels.clone();
    let mut decision: Option<bool> = None;
    egui::Window::new("Tasks Are Running")
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
        .order(Order::Foreground)
        .show(ctx, |ui| {
            ui.set_width(460.0);
            ui.label(
                RichText::new(format!(
                    "{} tasks are still running. Terminate them and exit RustCode?",
                    labels.len()
                ))
                .size(13.0)
                .color(fg_bright()),
            );
            ui.label(
                RichText::new(
                    "The window will not close and tasks will not be terminated until you confirm.",
                )
                .size(11.0)
                .color(fg_muted()),
            );
            ui.add_space(8.0);
            for label in labels.iter().take(8) {
                ui.label(
                    RichText::new(format!("• {label}"))
                        .size(11.5)
                        .color(fg_primary()),
                );
            }
            if labels.len() > 8 {
                ui.label(
                    RichText::new(format!("…and {} more tasks", labels.len() - 8))
                        .size(11.0)
                        .color(fg_muted()),
                );
            }
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new("Terminate Tasks and Exit").color(fg_bright()),
                        )
                        .fill(accent()),
                    )
                    .clicked()
                {
                    decision = Some(true);
                }
                if ui.button("Cancel").clicked() {
                    decision = Some(false);
                }
            });
            if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                decision = Some(false);
            }
        });
    match decision {
        Some(true) => app.confirm_close_with_tasks(ctx),
        Some(false) => app.cancel_close_with_tasks(),
        None => {}
    }
}

fn render_close_tab_prompt(app: &mut EditorApp, ctx: &egui::Context) {
    let Some(index) = app.close_tab_prompt else {
        return;
    };
    let title = app.tabs.title(index).unwrap_or_else(|| "Document".into());
    let path = app
        .tabs
        .path(index)
        .map(|path| relative_display(path, &app.workspace_root))
        .unwrap_or_default();
    let mut decision: Option<CloseTabDecision> = None;
    egui::Window::new("Save Changes")
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
        .order(Order::Foreground)
        .show(ctx, |ui| {
            ui.set_width(420.0);
            ui.label(
                RichText::new(format!("Save changes to “{title}”?"))
                    .size(13.0)
                    .color(fg_bright()),
            );
            ui.label(
                RichText::new("If you do not save, your changes will be lost.")
                    .size(11.0)
                    .color(fg_muted()),
            );
            ui.add_space(4.0);
            ui.label(RichText::new(path).size(10.5).color(fg_muted()));
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if ui
                    .add(egui::Button::new(RichText::new("Save").color(fg_bright())).fill(accent()))
                    .clicked()
                {
                    decision = Some(CloseTabDecision::Save);
                }
                if ui.button("Don't Save").clicked() {
                    decision = Some(CloseTabDecision::Discard);
                }
                if ui.button("Cancel").clicked() {
                    decision = Some(CloseTabDecision::Cancel);
                }
            });
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                decision = Some(CloseTabDecision::Cancel);
            }
        });
    if let Some(decision) = decision {
        app.resolve_close_tab_prompt(decision);
        if !matches!(decision, CloseTabDecision::Cancel) && app.close_tab_prompt.is_none() {
            app.overlay_was_open = true;
            ctx.memory_mut(|m| m.request_focus(editor_id()));
        }
    }
}

fn render_rename_prompt(app: &mut EditorApp, ctx: &egui::Context) {
    let Some(prompt) = app.rename_prompt.as_mut() else {
        return;
    };
    let mut submit = false;
    let mut cancel = false;
    egui::Area::new(egui::Id::new("vscode-rename-prompt"))
        .order(Order::Foreground)
        .anchor(Align2::CENTER_TOP, [0.0, 86.0])
        .show(ctx, |ui| {
            egui::Frame::NONE
                .fill(bg_popup())
                .stroke(Stroke::new(1.0, accent()))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.set_width(420.0);
                    ui.label(
                        RichText::new(format!("Rename Symbol: {}", prompt.old_name))
                            .size(12.0)
                            .color(fg_bright()),
                    );
                    ui.add_space(6.0);
                    let response = ui.add(
                        TextEdit::singleline(&mut prompt.new_name)
                            .id(egui::Id::new("vscode-rename-input"))
                            .desired_width(f32::INFINITY)
                            .margin(Margin::symmetric(8, 5))
                            .background_color(bg_input())
                            .text_color(fg_bright())
                            .hint_text("Enter a new name and press Enter"),
                    );
                    if prompt.focus {
                        response.request_focus();
                    }
                    if response.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        submit = true;
                    }
                    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        cancel = true;
                    }
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("Esc cancels  ·  Enter applies  ·  Cross-file WorkspaceEdit is supported")
                            .size(10.5)
                            .color(fg_muted()),
                    );
                });
        });
    prompt.focus = false;
    if cancel {
        app.rename_prompt = None;
        app.overlay_was_open = true;
        app.status = "Rename cancelled".into();
        ctx.memory_mut(|m| m.request_focus(editor_id()));
    } else if submit {
        app.submit_rename();
        if app.rename_prompt.is_none() {
            app.overlay_was_open = true;
            ctx.memory_mut(|m| m.request_focus(editor_id()));
        }
    }
}

fn render_file_prompt(app: &mut EditorApp, ctx: &egui::Context) {
    let Some(prompt) = app.file_prompt.clone() else {
        return;
    };
    let (title, confirm_label, is_delete) = match &prompt.kind {
        FilePromptKind::NewFile => ("New File", "Create", false),
        FilePromptKind::NewFolder => ("New Folder", "Create", false),
        FilePromptKind::Rename(_) => ("Rename", "Rename", false),
        FilePromptKind::Delete(_) => ("Confirm Delete", "Delete", true),
        FilePromptKind::AddWorkspaceFolder => ("Add Folder to Workspace", "Add", false),
    };
    let mut input = prompt.input.clone();
    let mut decision: Option<bool> = None;
    egui::Window::new(title)
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
        .order(Order::Foreground)
        .show(ctx, |ui| {
            ui.set_width(400.0);
            if is_delete {
                if let FilePromptKind::Delete(paths) = &prompt.kind {
                    let summary = if paths.len() == 1 {
                        format!(
                            "Delete {}?",
                            relative_display(&paths[0], &app.workspace_root)
                        )
                    } else {
                        format!("Delete the {} selected items?", paths.len())
                    };
                    ui.label(RichText::new(summary).size(13.0).color(fg_bright()));
                    for path in paths.iter().take(6) {
                        ui.label(
                            RichText::new(format!(
                                "  {}",
                                relative_display(path, &app.workspace_root)
                            ))
                            .size(11.5)
                            .color(fg_primary()),
                        );
                    }
                    if paths.len() > 6 {
                        ui.label(
                            RichText::new(format!("  …and {} more items", paths.len() - 6))
                                .size(11.0)
                                .color(fg_muted()),
                        );
                    }
                }
                ui.label(
                    RichText::new("The selected files and folders will be deleted recursively (symbolic links are not followed). This cannot be undone.")
                        .size(11.0)
                        .color(fg_muted()),
                );
            } else {
                let adding_root = matches!(prompt.kind, FilePromptKind::AddWorkspaceFolder);
                if adding_root {
                    ui.label(
                        RichText::new(
                            "Enter a folder path to add (absolute, or relative to the .code-workspace file).",
                        )
                        .size(11.0)
                        .color(fg_muted()),
                    );
                    ui.add_space(4.0);
                }
                let hint = if adding_root {
                    "For example: ../shared or D:/projects/shared"
                } else {
                    "Enter a name or relative path"
                };
                let response = ui.add(
                    TextEdit::singleline(&mut input)
                        .desired_width(f32::INFINITY)
                        .margin(Margin::symmetric(8, 5))
                        .background_color(bg_input())
                        .text_color(fg_primary())
                        .hint_text(hint),
                );
                if prompt.focus {
                    response.request_focus();
                }
                if response.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    decision = Some(true);
                }
            }
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                decision = Some(false);
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let color = if is_delete { error_red() } else { accent() };
                if ui
                    .add(
                        egui::Button::new(RichText::new(confirm_label).color(fg_bright()))
                            .fill(color),
                    )
                    .clicked()
                {
                    decision = Some(true);
                }
                if ui.button("Cancel").clicked() {
                    decision = Some(false);
                }
            });
        });
    if let Some(state) = app.file_prompt.as_mut() {
        state.input = input;
        state.focus = false;
    }
    if let Some(confirm) = decision {
        app.submit_file_prompt(confirm);
    }
}

/// LSP CompletionItemKind -> official Codicon name.
fn completion_codicon(kind: i64) -> &'static str {
    match kind {
        2..=4 => "symbol-method",
        5 => "symbol-field",
        6 => "symbol-variable",
        7 => "symbol-class",
        8 => "symbol-interface",
        9 => "symbol-namespace",
        10 => "symbol-property",
        11 => "symbol-ruler",
        12 => "symbol-constant",
        13 => "symbol-enum",
        14 => "symbol-keyword",
        15 => "symbol-snippet",
        16 => "symbol-color",
        17 => "symbol-file",
        18 => "symbol-file",
        19 => "symbol-file",
        20 => "symbol-enum-member",
        21 => "symbol-constant",
        22 => "symbol-struct",
        23 => "symbol-event",
        24 => "symbol-operator",
        25 => "symbol-type-parameter",
        _ => "symbol-misc",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_fonts_render_cjk_ui_text_without_tofu() {
        let ctx = egui::Context::default();
        configure_style(&ctx);
        assert!(
            ctx.fonts_mut(
                |fonts| fonts.has_glyphs(&FontId::proportional(13.0), "资源管理器搜索替换调试终端")
            ),
            "proportional family must cover the Chinese UI labels"
        );
        assert!(
            ctx.fonts_mut(|fonts| fonts.has_glyphs(&FontId::monospace(13.0), "中文源码注释")),
            "monospace family must cover CJK source text"
        );
        // Latin UI text still uses the bundled default fonts and Codicons
        // stay addressable through their dedicated family.
        assert!(ctx.fonts_mut(|fonts| fonts.has_glyph(&FontId::proportional(13.0), 'A')));
        assert!(ctx.fonts_mut(|fonts| fonts.has_glyph(
            &FontId::new(13.0, egui::FontFamily::Name(codicons::FONT_FAMILY.into())),
            '\u{eac5}'
        )));
        let fallback_installed = ctx.fonts(|fonts| {
            fonts
                .definitions()
                .families
                .get(&egui::FontFamily::Proportional)
                .is_some_and(|family| family.iter().any(|name| name == SYSTEM_CJK_FONT_NAME))
        });
        assert_eq!(fallback_installed, system_cjk_font().is_some());
    }
}
