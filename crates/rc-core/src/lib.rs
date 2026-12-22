//! 编辑器核心数据结构：文本缓冲、事务、撤销历史、多光标选择。
//!
//! 设计要点：
//! - 文本以 [`ropey::Rope`] 存储，所有编辑都经由 [`Transaction`]，可正向应用也可反向撤销。
//! - [`TextBuffer::snapshot`] 产生只读快照，克隆代价 O(1)，可安全交给后台线程。
//! - 位置统一用字符偏移（`usize`），行列用 [`Point`] 表示，二者可在 O(log n) 内互转。

pub mod buffer;
pub mod conflict;
pub mod edit;
pub mod history;
pub mod motion;
pub mod multi;
pub mod point;
pub mod selection;
pub mod transaction;

pub use buffer::{BufferSnapshot, TextBuffer, TextEncoding};
pub use conflict::{
    apply_conflict_choice, apply_conflict_choices, conflict_index_at_cursor, find_conflicts,
    resolve_conflict_choice, ConflictBlock, ConflictChoice,
};
pub use edit::{detect_line_ending, BufferSearchOptions, LineEnding};
pub use history::{History, Merge, SelectionState};
pub use motion::{
    char_kind, delete_word_left_range, delete_word_left_range_with_pattern,
    delete_word_left_range_with_separators, delete_word_right_range,
    delete_word_right_range_with_pattern, delete_word_right_range_with_separators,
    matching_bracket, next_word_boundary, next_word_boundary_with_pattern,
    next_word_boundary_with_separators, prev_word_boundary, prev_word_boundary_with_pattern,
    prev_word_boundary_with_separators, word_range, word_range_with_pattern,
    word_range_with_separators, CharKind, USUAL_WORD_SEPARATORS,
};
pub use multi::{
    delete_backward, delete_forward, normalize_selections, replace_selections, MultiEditResult,
    SelectionRange,
};
pub use point::Point;
pub use selection::{Selection, Selections};
pub use transaction::{Edit, Transaction};
