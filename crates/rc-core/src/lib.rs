//! 编辑器核心数据结构：文本缓冲、事务、撤销历史、多光标选择。
//!
//! 设计要点：
//! - 文本以 [`ropey::Rope`] 存储，所有编辑都经由 [`Transaction`]，可正向应用也可反向撤销。
//! - [`TextBuffer::snapshot`] 产生只读快照，克隆代价 O(1)，可安全交给后台线程。
//! - 位置统一用字符偏移（`usize`），行列用 [`Point`] 表示，二者可在 O(log n) 内互转。

pub mod buffer;
pub mod history;
pub mod point;
pub mod selection;
pub mod transaction;

pub use buffer::{BufferSnapshot, TextBuffer};
pub use history::{History, Merge};
pub use point::Point;
pub use selection::{Selection, Selections};
pub use transaction::{Edit, Transaction};
