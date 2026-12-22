//! 多文档标签页状态。
//!
//! 活动文档由 EditorApp 持有，后台标签页持有各自的 DocumentState；
//! 切换时使用交换而非复制，保留完整的编辑与撤销状态。

use std::path::{Path, PathBuf};

use crate::document::DocumentState;
use crate::file_monitor::FileStamp;
use rc_core::Transaction;

#[derive(Debug)]
struct TabSlot {
    path: PathBuf,
    /// 活动标签页为 None，其状态当前由 EditorApp 持有。
    state: Option<DocumentState>,
    /// 预览标签页：再次打开预览会替换它，编辑或双击后固定。
    preview: bool,
}

/// Map an open path through file/directory moves, preferring the most
/// specific matching source so nested moves remain deterministic.
pub fn remap_path(path: &Path, moves: &[(PathBuf, PathBuf)]) -> Option<PathBuf> {
    let (from, to) = moves
        .iter()
        .filter(|(from, _)| path == from || path.starts_with(from))
        .max_by_key(|(from, _)| from.components().count())?;
    let suffix = path.strip_prefix(from).ok()?;
    if suffix.as_os_str().is_empty() {
        Some(to.clone())
    } else {
        Some(to.join(suffix))
    }
}

/// 标签页管理器。
#[derive(Debug)]
pub struct TabManager {
    slots: Vec<TabSlot>,
    active: usize,
}

impl TabManager {
    pub fn new(initial_path: PathBuf) -> Self {
        Self {
            slots: vec![TabSlot {
                path: initial_path,
                state: None,
                preview: false,
            }],
            active: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    pub fn active_index(&self) -> usize {
        self.active
    }

    pub fn path(&self, index: usize) -> Option<&Path> {
        self.slots.get(index).map(|slot| slot.path.as_path())
    }

    pub fn title(&self, index: usize) -> Option<String> {
        self.path(index).map(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string())
        })
    }

    pub fn is_dirty(&self, index: usize, current: &DocumentState) -> bool {
        if index == self.active {
            current.dirty
        } else {
            self.slots[index]
                .state
                .as_ref()
                .is_some_and(|state| state.dirty)
        }
    }

    /// 指定标签是否为斜体预览标签。
    pub fn is_preview(&self, index: usize) -> bool {
        self.slots.get(index).is_some_and(|slot| slot.preview)
    }

    /// 固定指定标签，使其不再被后续预览替换。
    pub fn pin(&mut self, index: usize) -> bool {
        let Some(slot) = self.slots.get_mut(index) else {
            return false;
        };
        let changed = slot.preview;
        slot.preview = false;
        changed
    }

    /// 固定当前活动标签（编辑预览内容时调用）。
    pub fn pin_active(&mut self) -> bool {
        self.pin(self.active)
    }

    /// 返回所有已打开标签的路径（活动页与后台页）。
    pub fn paths(&self) -> Vec<PathBuf> {
        self.slots.iter().map(|slot| slot.path.clone()).collect()
    }

    pub fn index_of(&self, path: &Path) -> Option<usize> {
        self.slots.iter().position(|slot| slot.path == path)
    }

    /// Rebuild a group's tab list from persisted paths. Every entry is loaded
    /// from disk; `active` is clamped to the available tabs. Returns `None`
    /// when `paths` is empty.
    pub fn from_restored(paths: &[PathBuf], active: usize) -> Option<(Self, DocumentState)> {
        if paths.is_empty() {
            return None;
        }
        let active = active.min(paths.len() - 1);
        let mut slots = Vec::with_capacity(paths.len());
        let mut active_document = None;
        for (index, path) in paths.iter().enumerate() {
            let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.clone());
            let (document, _) = DocumentState::open(canonical.clone());
            if index == active {
                active_document = Some(document);
                slots.push(TabSlot {
                    path: canonical,
                    state: None,
                    preview: false,
                });
            } else {
                slots.push(TabSlot {
                    path: canonical,
                    state: Some(document),
                    preview: false,
                });
            }
        }
        Some((
            Self { slots, active },
            active_document.expect("active index is within restored paths"),
        ))
    }

    /// Disk stamps for all open tabs, including the active document.
    pub fn open_stamps(&self, current: &DocumentState) -> Vec<(PathBuf, Option<FileStamp>)> {
        self.slots
            .iter()
            .enumerate()
            .map(|(index, slot)| {
                let stamp = if index == self.active {
                    current.disk_stamp
                } else {
                    slot.state.as_ref().and_then(|state| state.disk_stamp)
                };
                (slot.path.clone(), stamp)
            })
            .collect()
    }

    /// Remember an external disk state without changing buffer contents.
    pub fn acknowledge_disk_stamp(
        &mut self,
        path: &Path,
        stamp: Option<FileStamp>,
        current: &mut DocumentState,
    ) -> bool {
        let Some(index) = self.index_of(path) else {
            return false;
        };
        if index == self.active {
            current.disk_stamp = stamp;
        } else if let Some(state) = self.slots[index].state.as_mut() {
            state.disk_stamp = stamp;
        }
        true
    }

    /// 切换标签页，保存当前文档状态并恢复目标文档。
    pub fn activate(&mut self, index: usize, current: &mut DocumentState) {
        if index == self.active || index >= self.slots.len() {
            return;
        }
        let target = self.slots[index]
            .state
            .take()
            .expect("background tab must hold its document state");
        let previous = std::mem::replace(current, target);
        self.slots[self.active].state = Some(previous);
        self.active = index;
    }

    /// 打开并固定路径；已打开则切换并取消其预览状态。
    pub fn open(&mut self, path: PathBuf, current: &mut DocumentState) -> Option<String> {
        self.open_impl(path, current, false)
    }

    /// 打开预览标签；若当前活动标签也是干净的预览，则原地替换它。
    pub fn open_preview(&mut self, path: PathBuf, current: &mut DocumentState) -> Option<String> {
        self.open_impl(path, current, true)
    }

    fn open_impl(
        &mut self,
        path: PathBuf,
        current: &mut DocumentState,
        preview: bool,
    ) -> Option<String> {
        if let Some(index) = self.slots.iter().position(|slot| slot.path == path) {
            self.activate(index, current);
            if !preview {
                self.slots[index].preview = false;
            }
            return None;
        }

        let (document, status) = DocumentState::open(path.clone());
        if preview && self.slots[self.active].preview && !current.dirty {
            let index = self.active;
            self.slots[index].path = path;
            self.slots[index].state = None;
            self.slots[index].preview = true;
            *current = document;
            return Some(status);
        }

        self.slots.push(TabSlot {
            path,
            state: Some(document),
            preview,
        });
        let index = self.slots.len() - 1;
        self.activate(index, current);
        Some(status)
    }

    /// 拖动重排标签；活动标签跟随被移动的槽位。
    pub fn reorder(&mut self, from: usize, to: usize) -> bool {
        let len = self.slots.len();
        if from >= len || to >= len || from == to {
            return false;
        }
        let moved = self.slots.remove(from);
        self.slots.insert(to, moved);
        if self.active == from {
            self.active = to;
        } else {
            let active_after_remove = if from < self.active {
                self.active - 1
            } else {
                self.active
            };
            self.active = if to <= active_after_remove {
                active_after_remove + 1
            } else {
                active_after_remove
            };
        }
        true
    }

    /// 关闭标签页。脏标签或最后一个标签页不关闭，返回 false。
    pub fn close(&mut self, index: usize, current: &mut DocumentState) -> bool {
        self.close_impl(index, current, false)
    }

    /// 关闭标签页并丢弃未保存修改（由 UI 的“不保存”确认框调用）。
    pub fn force_close(&mut self, index: usize, current: &mut DocumentState) -> bool {
        self.close_impl(index, current, true)
    }

    fn close_impl(&mut self, index: usize, current: &mut DocumentState, allow_dirty: bool) -> bool {
        if index >= self.slots.len()
            || self.slots.len() == 1
            || (!allow_dirty && self.is_dirty(index, current))
        {
            return false;
        }

        if index == self.active {
            self.slots.remove(index);
            let next = index.min(self.slots.len() - 1);
            *current = self.slots[next]
                .state
                .take()
                .expect("background tab must hold its document state");
            self.active = next;
        } else {
            self.slots.remove(index);
            if index < self.active {
                self.active -= 1;
            }
        }
        true
    }

    /// 返回所有存在未保存修改的标签路径（包括活动页）。
    pub fn dirty_paths(&self, current: &DocumentState) -> Vec<PathBuf> {
        (0..self.slots.len())
            .filter(|index| self.is_dirty(*index, current))
            .filter_map(|index| self.path(index).map(Path::to_path_buf))
            .collect()
    }

    /// 任一标签（包括当前活动页）存在未保存修改。
    pub fn any_dirty(&self, current: &DocumentState) -> bool {
        (0..self.slots.len()).any(|index| self.is_dirty(index, current))
    }

    /// 磁盘上的文件被外部替换后重新加载对应标签；返回活动文档是否被重载。
    pub fn reload_paths(&mut self, paths: &[PathBuf], current: &mut DocumentState) -> bool {
        let mut active_reloaded = false;
        for (index, slot) in self.slots.iter_mut().enumerate() {
            let affected = paths.iter().any(|changed| changed == &slot.path)
                || slot.path.canonicalize().ok().is_some_and(|canonical| {
                    paths
                        .iter()
                        .any(|changed| changed.canonicalize().ok().as_ref() == Some(&canonical))
                });
            if !affected {
                continue;
            }
            let (reloaded, _) = DocumentState::open(slot.path.clone());
            if index == self.active {
                *current = reloaded;
                active_reloaded = true;
            } else {
                slot.state = Some(reloaded);
            }
        }
        active_reloaded
    }

    /// Merge another group's tabs into this group while preserving every
    /// unique path and unsaved DocumentState. The other group's active
    /// document is taken by value; duplicate paths are deduplicated.
    pub fn absorb(&mut self, other: Self, other_current: DocumentState) {
        let TabManager {
            slots,
            active: other_active,
        } = other;
        let mut other_current = Some(other_current);
        for (index, slot) in slots.into_iter().enumerate() {
            if self.slots.iter().any(|existing| existing.path == slot.path) {
                continue;
            }
            let state = if index == other_active {
                other_current.take()
            } else {
                slot.state
            };
            self.slots.push(TabSlot {
                path: slot.path,
                state,
                preview: slot.preview,
            });
        }
    }

    /// Apply an active-pane edit to background duplicate tabs of the same path
    /// in another editor group.
    pub fn apply_shared_transaction(
        &mut self,
        path: &Path,
        transaction: &Transaction,
        history: &rc_core::History,
    ) {
        for (index, slot) in self.slots.iter_mut().enumerate() {
            if index == self.active || slot.path != path {
                continue;
            }
            if let Some(state) = slot.state.as_mut() {
                state.apply_shared_transaction(transaction);
                state.history = history.clone();
            }
        }
    }

    /// Rewrite every tab path affected by Explorer moves. Exact matches and
    /// descendants of a moved directory are both remapped while DocumentState
    /// contents, dirty flags, preview flags and undo history remain intact.
    pub fn remap_paths(&mut self, moves: &[(PathBuf, PathBuf)]) -> usize {
        let mut changed = 0;
        for slot in &mut self.slots {
            if let Some(mapped) = remap_path(&slot.path, moves) {
                slot.path = mapped;
                changed += 1;
            }
        }
        changed
    }

    /// Clear dirty/disk metadata for background duplicate tabs after a save.
    pub fn mark_path_saved(&mut self, path: &Path, stamp: Option<FileStamp>) {
        for (index, slot) in self.slots.iter_mut().enumerate() {
            if index == self.active || slot.path != path {
                continue;
            }
            if let Some(state) = slot.state.as_mut() {
                state.mark_saved(stamp);
            }
        }
    }

    /// Remove and return a tab while keeping the source group non-empty.
    /// The active slot hands its document to a neighboring slot and restores
    /// that neighbor into `current`.
    pub fn detach(
        &mut self,
        index: usize,
        current: &mut DocumentState,
    ) -> Option<(PathBuf, DocumentState, bool)> {
        if index >= self.slots.len() || self.slots.len() <= 1 {
            return None;
        }
        if index == self.active {
            let slot = self.slots.remove(index);
            let next = index.min(self.slots.len() - 1);
            let next_state = self.slots[next]
                .state
                .take()
                .expect("background tab must hold its document state");
            let moved = std::mem::replace(current, next_state);
            self.active = next;
            Some((slot.path, moved, slot.preview))
        } else {
            let slot = self.slots.remove(index);
            if index < self.active {
                self.active -= 1;
            }
            let state = slot
                .state
                .expect("background tab must hold its document state");
            Some((slot.path, state, slot.preview))
        }
    }

    /// Insert a detached tab at `index` and activate it without discarding
    /// the previous active document.
    pub fn insert_and_activate(
        &mut self,
        index: usize,
        path: PathBuf,
        state: DocumentState,
        preview: bool,
        current: &mut DocumentState,
    ) {
        let index = index.min(self.slots.len());
        if index <= self.active {
            self.active += 1;
        }
        self.slots.insert(
            index,
            TabSlot {
                path,
                state: Some(state),
                preview,
            },
        );
        self.activate(index, current);
        self.slots[index].preview = preview;
    }

    pub fn next(&mut self, current: &mut DocumentState) {
        let next = (self.active + 1) % self.slots.len();
        self.activate(next, current);
    }

    pub fn previous(&mut self, current: &mut DocumentState) {
        let previous = (self.active + self.slots.len() - 1) % self.slots.len();
        self.activate(previous, current);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::{Merge, Point};

    fn fixture(name: &str) -> (PathBuf, PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("rc-tabs-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        std::fs::write(&a, "aaa").unwrap();
        std::fs::write(&b, "bbb").unwrap();
        (dir, a, b)
    }

    #[test]
    fn switching_preserves_buffer_history_and_cursor() {
        let (dir, a, b) = fixture("switch");
        let (mut current, _) = DocumentState::open(a.clone());
        let tx = current.buffer.insert(0, "edit-");
        current.history.push(tx, Merge::None);
        current.cursor = Point::new(0, 2);
        current.dirty = true;

        let mut tabs = TabManager::new(a.clone());
        tabs.open(b.clone(), &mut current);
        assert_eq!(tabs.active_index(), 1);
        assert_eq!(current.buffer.to_string(), "bbb");

        tabs.activate(0, &mut current);
        assert_eq!(current.buffer.to_string(), "edit-aaa");
        assert_eq!(current.cursor, Point::new(0, 2));
        assert!(current.history.can_undo());
        assert!(tabs.is_dirty(0, &current));
        assert!(!tabs.is_dirty(1, &current));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn opening_same_path_switches_instead_of_duplicating() {
        let (dir, a, _) = fixture("dedup");
        let (mut current, _) = DocumentState::open(a.clone());
        let mut tabs = TabManager::new(a.clone());
        tabs.open(a, &mut current);
        assert_eq!(tabs.len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn force_close_discards_dirty_tab() {
        let (dir, a, b) = fixture("force-close");
        let (mut current, _) = DocumentState::open(a.clone());
        let mut tabs = TabManager::new(a);
        tabs.open(b, &mut current);
        current.buffer.replace_range(0..0, "dirty ");
        current.dirty = true;
        assert!(current.dirty);
        assert!(!tabs.close(1, &mut current));
        assert!(tabs.force_close(1, &mut current));
        assert_eq!(tabs.len(), 1);
        assert_eq!(current.path, dir.join("a.txt"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn preview_replaces_clean_preview_but_not_pinned_tab() {
        let (dir, a, b) = fixture("preview");
        let c = dir.join("c.txt");
        let d = dir.join("d.txt");
        let e = dir.join("e.txt");
        std::fs::write(&c, "ccc").unwrap();
        std::fs::write(&d, "ddd").unwrap();
        std::fs::write(&e, "eee").unwrap();
        let (mut current, _) = DocumentState::open(a.clone());
        let mut tabs = TabManager::new(a.clone());

        tabs.open_preview(b.clone(), &mut current);
        assert_eq!(tabs.len(), 2);
        assert_eq!(tabs.active_index(), 1);
        assert!(tabs.is_preview(1));
        assert_eq!(current.path, b);

        tabs.open_preview(c.clone(), &mut current);
        assert_eq!(tabs.len(), 2, "clean preview should be replaced in place");
        assert_eq!(tabs.active_index(), 1);
        assert_eq!(tabs.path(1), Some(c.as_path()));
        assert!(tabs.is_preview(1));
        assert_eq!(current.path, c);

        tabs.open(d.clone(), &mut current);
        assert_eq!(tabs.len(), 3);
        assert_eq!(tabs.path(2), Some(d.as_path()));
        assert!(!tabs.is_preview(2));
        tabs.open_preview(e.clone(), &mut current);
        assert_eq!(tabs.len(), 4);
        assert_eq!(tabs.path(3), Some(e.as_path()));
        assert!(tabs.is_preview(3));

        tabs.pin(3);
        assert!(!tabs.is_preview(3));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn reorder_tabs_keeps_active_document_and_preview_state() {
        let (dir, a, b) = fixture("reorder");
        let c = dir.join("c.txt");
        let d = dir.join("d.txt");
        std::fs::write(&c, "ccc").unwrap();
        std::fs::write(&d, "ddd").unwrap();
        let (mut current, _) = DocumentState::open(a.clone());
        let mut tabs = TabManager::new(a.clone());
        tabs.open(b.clone(), &mut current);
        tabs.open(c.clone(), &mut current);
        tabs.open_preview(d.clone(), &mut current);

        assert!(tabs.reorder(3, 0));
        assert_eq!(
            tabs.paths(),
            vec![d.clone(), a.clone(), b.clone(), c.clone()]
        );
        assert_eq!(tabs.active_index(), 0);
        assert_eq!(tabs.path(tabs.active_index()), Some(d.as_path()));
        assert!(tabs.is_preview(0));

        assert!(tabs.reorder(0, 2));
        assert_eq!(
            tabs.paths(),
            vec![a.clone(), b.clone(), d.clone(), c.clone()]
        );
        assert_eq!(tabs.active_index(), 2);
        assert_eq!(current.path, d);

        assert!(tabs.reorder(0, 1));
        assert_eq!(
            tabs.paths(),
            vec![b.clone(), a.clone(), d.clone(), c.clone()]
        );
        assert_eq!(tabs.active_index(), 2);

        tabs.activate(0, &mut current);
        assert_eq!(current.path, b);
        assert!(tabs.reorder(3, 0));
        assert_eq!(tabs.paths(), vec![c, b.clone(), a, d]);
        assert_eq!(tabs.active_index(), 1);
        assert_eq!(tabs.path(tabs.active_index()), Some(b.as_path()));
        assert!(!tabs.reorder(0, 0));
        assert!(!tabs.reorder(0, 99));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn close_active_restores_neighbor() {
        let (dir, a, b) = fixture("close");
        let (mut current, _) = DocumentState::open(a.clone());
        let mut tabs = TabManager::new(a);
        tabs.open(b, &mut current);
        assert!(tabs.close(1, &mut current));
        assert_eq!(tabs.len(), 1);
        assert_eq!(current.buffer.to_string(), "aaa");
        assert!(!tabs.close(0, &mut current));
        let _ = std::fs::remove_dir_all(dir);
    }
    #[test]
    fn remap_paths_tracks_file_and_directory_moves_without_losing_state() {
        let root = std::env::temp_dir().join(format!("rc-tabs-remap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src/nested")).unwrap();
        std::fs::create_dir_all(root.join("dest")).unwrap();
        let src = root.join("src");
        let nested = src.join("nested");
        let a = nested.join("a.rs");
        let b = src.join("b.rs");
        std::fs::write(&a, "fn a() {}\n").unwrap();
        std::fs::write(&b, "fn b() {}\n").unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        let src = root.join("src");
        let nested = src.join("nested");
        let a = nested.join("a.rs");
        let b = src.join("b.rs");
        let dest = root.join("dest");
        let (mut tabs, current) = TabManager::from_restored(&[a.clone(), b.clone()], 1).unwrap();
        let moves = vec![(src.clone(), dest.join("src"))];
        assert_eq!(tabs.remap_paths(&moves), 2);
        assert_eq!(tabs.path(0), Some(dest.join("src/nested/a.rs").as_path()));
        assert_eq!(tabs.path(1), Some(dest.join("src/b.rs").as_path()));
        assert_eq!(current.path, b);
        let _ = std::fs::remove_dir_all(root);
    }
}
