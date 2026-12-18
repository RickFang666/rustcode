//! UI 层的**平台无关**部分：视图模型、样式、主题，以及一个 headless 渲染器。
//!
//! 把「编辑器如何把文本+高亮变成带样式的行」与具体窗口系统解耦：
//! - 测试与 CLI 可以直接用 [`ansi`] 渲染彩色文本；
//! - M1 接入 GPUI 时，只需把同样的 [`Line`] / [`StyledSpan`] 喂给 GPU 文本管线。

pub mod ansi;
pub mod style;
pub mod theme;
pub mod view;

pub use style::{Color, Style, StyledSpan};
pub use theme::Theme;
pub use view::{EditorView, Line};
