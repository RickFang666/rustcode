//! 多文档标签页状态。
//!
//! 活动文档由 EditorApp 持有，后台标签页持有各自的 DocumentState；
//! 切换时使用交换而非复制，保留完整的编辑与撤销状态。

use std::path::{Path, PathBuf};

use crate::document::DocumentState;
use crate::file_monitor::FileStamp;

#[derive(Debug)]
struct TabSlot {
    path: PathBuf,
    /// 活动标签页为 None，其状态当前由 EditorApp 持有。
    state: Option<DocumentState>,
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

    /// 返回所有已打开标签的路径（活动页与后台页）。
    pub fn paths(&self) -> Vec<PathBuf> {
        self.slots.iter().map(|slot| slot.path.clone()).collect()
    }

    pub fn index_of(&self, path: &Path) -> Option<usize> {
        self.slots.iter().position(|slot| slot.path == path)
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

    /// 打开路径；已打开则切换。返回新文档的初始状态栏文本。
    pub fn open(&mut self, path: PathBuf, current: &mut DocumentState) -> Option<String> {
        if let Some(index) = self.slots.iter().position(|slot| slot.path == path) {
            self.activate(index, current);
            return None;
        }

        let (document, status) = DocumentState::open(path.clone());
        self.slots.push(TabSlot {
            path,
            state: Some(document),
        });
        let index = self.slots.len() - 1;
        self.activate(index, current);
        Some(status)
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
}
