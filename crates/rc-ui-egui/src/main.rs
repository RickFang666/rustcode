//! `rustcode-gui`：打开一个文件并用 egui 显示。
//!
//! 用法：`rustcode-gui <file>`
//! 未提供路径时打开当前目录下的 `README.md`（若不存在则显示空缓冲）。

fn main() -> eframe::Result<()> {
    let path = match std::env::args().nth(1) {
        Some(p) => std::path::PathBuf::from(p),
        None => std::path::PathBuf::from("README.md"),
    };
    rc_ui_egui::run(path)
}
