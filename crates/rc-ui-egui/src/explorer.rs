//! 工作区文件树模型（不依赖 egui，可在无窗口环境测试）。

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use rc_search::Gitignore;

/// 文件树中可见的一行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    pub path: PathBuf,
    pub name: String,
    pub depth: usize,
    pub is_dir: bool,
    pub expanded: bool,
}

/// 按目录展开状态扁平化的文件树。
#[derive(Debug)]
pub struct FileTree {
    root: PathBuf,
    expanded: BTreeSet<PathBuf>,
    entries: Vec<FileEntry>,
}

impl FileTree {
    pub fn new(root: PathBuf) -> Self {
        let mut expanded = BTreeSet::new();
        expanded.insert(root.clone());
        let mut tree = Self {
            root,
            expanded,
            entries: Vec::new(),
        };
        tree.refresh();
        tree
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn entries(&self) -> &[FileEntry] {
        &self.entries
    }

    pub fn toggle(&mut self, path: &Path) {
        if self.expanded.contains(path) {
            self.expanded.remove(path);
        } else {
            self.expanded.insert(path.to_path_buf());
        }
        self.refresh();
    }

    pub fn expand(&mut self, path: &Path) {
        if self.expanded.insert(path.to_path_buf()) {
            self.refresh();
        }
    }

    /// Expand every ancestor of `path` so it becomes a visible row. Returns
    /// false for paths outside the workspace, ignored paths, or missing files.
    pub fn reveal(&mut self, path: &Path) -> bool {
        if !path.starts_with(&self.root) || path == self.root || !path.exists() {
            return false;
        }
        let mut current = path.parent();
        while let Some(dir) = current {
            if dir.starts_with(&self.root) {
                self.expanded.insert(dir.to_path_buf());
            }
            if dir == self.root {
                break;
            }
            current = dir.parent();
        }
        self.refresh();
        self.entries.iter().any(|entry| entry.path == path)
    }

    /// 重新读取目录并按展开状态生成可见行。
    pub fn refresh(&mut self) {
        self.entries.clear();
        let root_ignore = Gitignore::load(&self.root);
        let mut ignores = Vec::new();
        if !root_ignore.rules.is_empty() {
            ignores.push(root_ignore);
        }
        let expanded = self.expanded.clone();
        self.visit_dir(&self.root.clone(), 0, &mut ignores, &expanded);
    }

    fn visit_dir(
        &mut self,
        dir: &Path,
        depth: usize,
        ignores: &mut Vec<Gitignore>,
        expanded: &BTreeSet<PathBuf>,
    ) {
        let Ok(read_dir) = fs::read_dir(dir) else {
            return;
        };
        let mut children: Vec<_> = read_dir.flatten().collect();
        children.sort_by(|a, b| {
            let a_dir = a.file_type().map(|t| t.is_dir()).unwrap_or(false);
            let b_dir = b.file_type().map(|t| t.is_dir()).unwrap_or(false);
            b_dir.cmp(&a_dir).then_with(|| {
                a.file_name()
                    .to_string_lossy()
                    .to_lowercase()
                    .cmp(&b.file_name().to_string_lossy().to_lowercase())
            })
        });

        for child in children {
            let name = child.file_name().to_string_lossy().into_owned();
            if name == ".git" {
                continue;
            }
            let path = child.path();
            let Ok(file_type) = child.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            let is_dir = file_type.is_dir();
            let Ok(relative) = path.strip_prefix(&self.root) else {
                continue;
            };

            let mut ignored = false;
            for gi in ignores.iter() {
                if let Some(decision) = gi.match_decision(&self.root, relative, is_dir) {
                    ignored = decision;
                }
            }
            if ignored {
                continue;
            }

            let is_expanded = is_dir && expanded.contains(&path);
            self.entries.push(FileEntry {
                path: path.clone(),
                name,
                depth,
                is_dir,
                expanded: is_expanded,
            });

            if is_expanded {
                let local = Gitignore::load(&path);
                let pushed = !local.rules.is_empty();
                if pushed {
                    ignores.push(local);
                }
                self.visit_dir(&path, depth + 1, ignores, expanded);
                if pushed {
                    ignores.pop();
                }
            }
        }
    }
}

/// A renderable row from one or more workspace roots. Root headers are
/// represented explicitly so a multi-root workspace remains a single tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExplorerRow {
    pub path: PathBuf,
    pub name: String,
    pub depth: usize,
    pub is_dir: bool,
    pub expanded: bool,
    pub is_root: bool,
}

/// One or more workspace folders with independent lazy file trees.
#[derive(Debug)]
pub struct WorkspaceFileTree {
    roots: Vec<(String, FileTree)>,
}

impl WorkspaceFileTree {
    pub fn new(root_folders: &[(String, PathBuf)]) -> Self {
        let roots = root_folders
            .iter()
            .map(|(name, path)| (name.clone(), FileTree::new(path.clone())))
            .collect();
        Self { roots }
    }

    pub fn root_count(&self) -> usize {
        self.roots.len()
    }

    /// Append a workspace folder while preserving the expansion state of the
    /// existing trees (used when adding a root to a `.code-workspace`).
    pub fn add_root(&mut self, name: String, path: PathBuf) {
        self.roots.push((name, FileTree::new(path)));
    }

    /// Remove the tree whose root equals `path`; returns false when absent.
    pub fn remove_root(&mut self, path: &Path) -> bool {
        let before = self.roots.len();
        self.roots.retain(|(_, tree)| tree.root() != path);
        self.roots.len() != before
    }

    pub fn refresh(&mut self) {
        for (_, tree) in &mut self.roots {
            tree.refresh();
        }
    }

    pub fn expand(&mut self, path: &Path) {
        if let Some((_, tree)) = self.tree_for_path_mut(path) {
            tree.expand(path);
        }
    }

    pub fn toggle(&mut self, path: &Path) {
        if let Some((_, tree)) = self.tree_for_path_mut(path) {
            tree.toggle(path);
        }
    }

    pub fn reveal(&mut self, path: &Path) -> bool {
        let Some((_, tree)) = self.tree_for_path_mut(path) else {
            return false;
        };
        tree.reveal(path)
    }

    /// Flatten all non-header entries for callers that only need paths.
    pub fn entries(&self) -> Vec<FileEntry> {
        let mut entries = Vec::new();
        for (_, tree) in &self.roots {
            entries.extend(tree.entries().iter().cloned().map(|mut entry| {
                entry.depth += 1;
                entry
            }));
        }
        entries
    }

    pub fn rows(&self) -> Vec<ExplorerRow> {
        let mut rows = Vec::new();
        for (name, tree) in &self.roots {
            rows.push(ExplorerRow {
                path: tree.root().to_path_buf(),
                name: name.clone(),
                depth: 0,
                is_dir: true,
                expanded: true,
                is_root: true,
            });
            rows.extend(tree.entries().iter().map(|entry| ExplorerRow {
                path: entry.path.clone(),
                name: entry.name.clone(),
                depth: entry.depth + 1,
                is_dir: entry.is_dir,
                expanded: entry.expanded,
                is_root: false,
            }));
        }
        rows
    }

    fn tree_for_path_mut(&mut self, path: &Path) -> Option<&mut (String, FileTree)> {
        self.roots
            .iter_mut()
            .filter(|(_, tree)| path.starts_with(tree.root()))
            .max_by_key(|(_, tree)| tree.root().components().count())
    }
}

/// Pointer/keyboard selection mode for an Explorer row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExplorerSelectMode {
    Replace,
    Toggle,
    Range,
}

/// Multi-selection state for the Explorer tree.
///
/// `active` is the focused row (dotted outline), `anchor` is the stationary
/// end of a Shift range, and `selected` contains the rows acted on by rename,
/// delete and drag operations.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExplorerSelection {
    active: Option<PathBuf>,
    anchor: Option<PathBuf>,
    selected: BTreeSet<PathBuf>,
}

impl ExplorerSelection {
    pub fn active(&self) -> Option<&Path> {
        self.active.as_deref()
    }

    pub fn anchor(&self) -> Option<&Path> {
        self.anchor.as_deref()
    }

    pub fn len(&self) -> usize {
        self.selected.len()
    }

    pub fn is_empty(&self) -> bool {
        self.selected.is_empty()
    }

    pub fn contains(&self, path: &Path) -> bool {
        self.selected.contains(path)
    }

    pub fn paths(&self) -> Vec<PathBuf> {
        self.selected.iter().cloned().collect()
    }

    /// Return selected paths in the current visible tree order.
    pub fn paths_in_order(&self, visible: &[PathBuf]) -> Vec<PathBuf> {
        visible
            .iter()
            .filter(|path| self.selected.contains(*path))
            .cloned()
            .collect()
    }

    pub fn clear(&mut self) {
        self.active = None;
        self.anchor = None;
        self.selected.clear();
    }

    pub fn select_single(&mut self, path: &Path) {
        self.selected.clear();
        self.selected.insert(path.to_path_buf());
        self.active = Some(path.to_path_buf());
        self.anchor = Some(path.to_path_buf());
    }

    pub fn select_all(&mut self, visible: &[PathBuf]) {
        self.selected = visible.iter().cloned().collect();
        let anchor = self
            .active
            .as_ref()
            .filter(|path| self.selected.contains(*path))
            .cloned()
            .or_else(|| visible.first().cloned());
        self.active = anchor.clone();
        self.anchor = anchor;
    }

    /// Apply a row gesture using the current visible order for Shift ranges.
    pub fn click(&mut self, visible: &[PathBuf], path: &Path, mode: ExplorerSelectMode) {
        match mode {
            ExplorerSelectMode::Replace => self.select_single(path),
            ExplorerSelectMode::Toggle => {
                if !self.selected.remove(path) {
                    self.selected.insert(path.to_path_buf());
                    if self.anchor.is_none() {
                        self.anchor = Some(path.to_path_buf());
                    }
                }
                self.active = Some(path.to_path_buf());
                if self.selected.is_empty() || self.anchor.is_none() {
                    self.anchor = Some(path.to_path_buf());
                }
            }
            ExplorerSelectMode::Range => {
                let anchor = self
                    .anchor
                    .clone()
                    .or_else(|| self.active.clone())
                    .unwrap_or_else(|| path.to_path_buf());
                let anchor_index = visible.iter().position(|item| item == &anchor);
                let target_index = visible.iter().position(|item| item == path);
                if let (Some(anchor_index), Some(target_index)) = (anchor_index, target_index) {
                    let (start, end) = if anchor_index <= target_index {
                        (anchor_index, target_index)
                    } else {
                        (target_index, anchor_index)
                    };
                    self.selected = visible[start..=end].iter().cloned().collect();
                    self.active = Some(path.to_path_buf());
                    self.anchor = Some(anchor);
                } else {
                    // The anchor scrolled out of the visible tree (for example
                    // after collapsing a parent). Start a fresh range here.
                    self.select_single(path);
                }
            }
        }
    }

    /// Drop disappeared paths after filesystem refresh or deletion.
    pub fn prune_missing(&mut self) {
        self.selected.retain(|path| path.exists());
        if self.active.as_ref().is_some_and(|path| !path.exists()) {
            self.active = self.selected.iter().next_back().cloned();
        }
        if self.anchor.as_ref().is_some_and(|path| !path.exists()) {
            self.anchor = self.active.clone();
        }
    }
}

/// Remove duplicate paths and descendants whose ancestor is already selected.
/// Moving the ancestor then moves the whole subtree as one operation.
pub fn normalize_move_paths(paths: &[PathBuf]) -> Vec<PathBuf> {
    let unique: BTreeSet<PathBuf> = paths.iter().cloned().collect();
    let mut normalized: Vec<PathBuf> = unique
        .iter()
        .filter(|path| {
            !unique
                .iter()
                .any(|ancestor| ancestor != *path && path.starts_with(ancestor))
        })
        .cloned()
        .collect();
    normalized.sort();
    normalized
}

/// Whether at least one dragged item can actually move into `target_dir`.
/// Files are dropped only on directories; dropping a directory into itself or
/// into one of its descendants is rejected. Dropping every item into its own
/// current parent is a no-op and therefore not a valid drop target.
fn can_drop_explorer_paths_with(
    dragged: &[PathBuf],
    target_dir: &Path,
    in_workspace: impl Fn(&Path) -> bool,
) -> bool {
    if !in_workspace(target_dir) || !target_dir.is_dir() {
        return false;
    }
    let dragged = normalize_move_paths(dragged);
    if dragged.is_empty() || !dragged.iter().all(|source| in_workspace(source)) {
        return false;
    }
    let mut movable = false;
    for source in &dragged {
        if target_dir == source || target_dir.starts_with(source) {
            return false;
        }
        if source.parent() != Some(target_dir) {
            movable = true;
        }
    }
    movable
}

pub fn can_drop_explorer_paths(
    dragged: &[PathBuf],
    target_dir: &Path,
    workspace_root: &Path,
) -> bool {
    can_drop_explorer_paths_with(dragged, target_dir, |path| path.starts_with(workspace_root))
}

/// Multi-root variant: sources and the target directory may belong to any
/// workspace root, so dragging between Explorer root trees performs a
/// cross-root move (or copy with the drag-copy modifier).
pub fn can_drop_explorer_paths_across_roots(
    dragged: &[PathBuf],
    target_dir: &Path,
    workspace_roots: &[PathBuf],
) -> bool {
    can_drop_explorer_paths_with(dragged, target_dir, |path| {
        workspace_roots.iter().any(|root| path.starts_with(root))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reveal_expands_nested_ancestors_and_rejects_ignored_or_outside_paths() {
        let root = std::env::temp_dir().join(format!("rc-reveal-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("src/nested")).unwrap();
        fs::write(root.join(".gitignore"), "ignored.rs\n").unwrap();
        fs::write(root.join("src/nested/file.rs"), "fn x() {}").unwrap();
        fs::write(root.join("ignored.rs"), "no").unwrap();
        let root = fs::canonicalize(&root).unwrap();
        let file = root.join("src/nested/file.rs");
        let mut tree = FileTree::new(root.clone());
        assert!(!tree.entries().iter().any(|entry| entry.path == file));
        assert!(tree.reveal(&file));
        let paths: Vec<_> = tree
            .entries()
            .iter()
            .map(|entry| entry.path.clone())
            .collect();
        assert!(paths.contains(&root.join("src")));
        assert!(paths.contains(&root.join("src/nested")));
        assert!(paths.contains(&file));

        // A collapsed ancestor can be revealed again.
        tree.toggle(&root.join("src"));
        assert!(!tree.entries().iter().any(|entry| entry.path == file));
        assert!(tree.reveal(&file));
        assert!(tree.entries().iter().any(|entry| entry.path == file));

        assert!(!tree.reveal(&root.join("ignored.rs")));
        let outside = root.parent().unwrap().join("outside-reveal.txt");
        assert!(!tree.reveal(&outside));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn move_normalization_dedupes_descendants_and_validates_drop_targets() {
        let root = std::env::temp_dir().join(format!("rc-explorer-drop-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("src/nested")).unwrap();
        fs::create_dir_all(root.join("dest")).unwrap();
        fs::write(root.join("src/a.rs"), "a").unwrap();
        let root = fs::canonicalize(&root).unwrap();
        let src = root.join("src");
        let nested = src.join("nested");
        let file = src.join("a.rs");
        let dest = root.join("dest");

        let normalized =
            normalize_move_paths(&[file.clone(), nested.clone(), src.clone(), file.clone()]);
        assert_eq!(normalized, vec![src.clone()]);
        assert!(can_drop_explorer_paths(
            std::slice::from_ref(&src),
            &dest,
            &root
        ));
        assert!(!can_drop_explorer_paths(
            std::slice::from_ref(&src),
            &src,
            &root
        ));
        assert!(!can_drop_explorer_paths(
            std::slice::from_ref(&src),
            &nested,
            &root
        ));
        assert!(!can_drop_explorer_paths(
            std::slice::from_ref(&file),
            &src,
            &root
        ));
        assert!(!can_drop_explorer_paths(
            std::slice::from_ref(&file),
            &file,
            &root
        ));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn workspace_tree_adds_and_removes_roots_preserving_other_expansion() {
        let base = std::env::temp_dir().join(format!("rc-explorer-roots-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("one/src")).unwrap();
        fs::create_dir_all(base.join("two/docs")).unwrap();
        fs::write(base.join("one/src/main.rs"), "fn main() {}").unwrap();
        fs::write(base.join("two/docs/readme.md"), "hello").unwrap();
        let base = fs::canonicalize(&base).unwrap();
        let one = base.join("one");
        let two = base.join("two");

        let mut tree = WorkspaceFileTree::new(&[("One".into(), one.clone())]);
        tree.expand(&one.join("src"));
        assert!(tree
            .rows()
            .iter()
            .any(|row| row.path == one.join("src/main.rs")));
        tree.add_root("Two".into(), two.clone());
        assert_eq!(tree.root_count(), 2);
        let rows = tree.rows();
        assert!(rows.iter().any(|row| row.is_root && row.name == "One"));
        assert!(rows.iter().any(|row| row.is_root && row.name == "Two"));
        assert!(
            rows.iter().any(|row| row.path == one.join("src/main.rs")),
            "existing tree expansion must survive adding a root"
        );
        assert!(tree.reveal(&two.join("docs/readme.md")));

        assert!(tree.remove_root(&one));
        assert!(!tree.remove_root(&one));
        assert_eq!(tree.root_count(), 1);
        let rows = tree.rows();
        assert!(rows.iter().all(|row| !row.path.starts_with(&one)));
        assert!(rows
            .iter()
            .any(|row| row.path == two.join("docs/readme.md")));
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn cross_root_drop_accepts_other_roots_and_rejects_descendants_and_outsiders() {
        let base = std::env::temp_dir().join(format!("rc-explorer-xroot-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("frontend/src/nested")).unwrap();
        fs::create_dir_all(base.join("backend/dest")).unwrap();
        fs::create_dir_all(base.join("outside")).unwrap();
        let base = fs::canonicalize(&base).unwrap();
        let frontend = base.join("frontend");
        let backend = base.join("backend");
        let roots = vec![frontend.clone(), backend.clone()];
        let source_dir = frontend.join("src");
        let source_file = source_dir.join("nested/a.rs");
        let dest = backend.join("dest");
        let outside = base.join("outside/file.rs");

        assert!(can_drop_explorer_paths_across_roots(
            std::slice::from_ref(&source_file),
            &dest,
            &roots
        ));
        assert!(can_drop_explorer_paths_across_roots(
            std::slice::from_ref(&source_dir),
            &backend,
            &roots
        ));
        assert!(!can_drop_explorer_paths_across_roots(
            std::slice::from_ref(&source_dir),
            &source_dir.join("nested"),
            &roots
        ));
        assert!(can_drop_explorer_paths_across_roots(
            std::slice::from_ref(&source_file),
            &source_dir,
            &roots
        ));
        assert!(!can_drop_explorer_paths_across_roots(
            std::slice::from_ref(&source_file),
            &source_dir.join("nested"),
            &roots
        ));
        assert!(!can_drop_explorer_paths_across_roots(
            std::slice::from_ref(&outside),
            &dest,
            &roots
        ));
        assert!(!can_drop_explorer_paths_across_roots(
            std::slice::from_ref(&source_dir),
            &outside,
            &roots
        ));
        // The single-root helper still refuses cross-root drops.
        assert!(!can_drop_explorer_paths(
            std::slice::from_ref(&source_dir),
            &dest,
            &frontend
        ));
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn selection_supports_ctrl_toggle_shift_ranges_and_select_all() {
        let visible = vec![
            PathBuf::from("root/src"),
            PathBuf::from("root/a.rs"),
            PathBuf::from("root/b.rs"),
            PathBuf::from("root/c.rs"),
        ];
        let mut selection = ExplorerSelection::default();
        selection.click(&visible, &visible[2], ExplorerSelectMode::Replace);
        assert_eq!(selection.paths(), vec![visible[2].clone()]);
        assert_eq!(selection.active(), Some(visible[2].as_path()));

        selection.click(&visible, &visible[3], ExplorerSelectMode::Toggle);
        assert_eq!(
            selection.paths(),
            vec![visible[2].clone(), visible[3].clone()]
        );
        assert_eq!(selection.anchor(), Some(visible[2].as_path()));

        // Shift uses the stationary plain-click anchor, not the Ctrl-clicked row.
        selection.click(&visible, &visible[1], ExplorerSelectMode::Range);
        assert_eq!(
            selection.paths(),
            vec![visible[1].clone(), visible[2].clone()]
        );
        assert_eq!(selection.active(), Some(visible[1].as_path()));
        assert_eq!(selection.anchor(), Some(visible[2].as_path()));

        selection.click(&visible, &visible[3], ExplorerSelectMode::Range);
        assert_eq!(
            selection.paths_in_order(&visible),
            vec![visible[2].clone(), visible[3].clone()]
        );

        selection.select_all(&visible);
        assert_eq!(selection.len(), visible.len());
        assert_eq!(selection.paths_in_order(&visible), visible);

        selection.click(&visible, &visible[0], ExplorerSelectMode::Toggle);
        assert!(!selection.contains(&visible[0]));
        assert_eq!(selection.len(), visible.len() - 1);
        assert_eq!(selection.active(), Some(visible[0].as_path()));
    }

    #[test]
    fn respects_gitignore_and_expands_directories() {
        let root = std::env::temp_dir().join(format!("rc-tree-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("src/nested")).unwrap();
        fs::write(root.join(".gitignore"), "ignored.rs\n").unwrap();
        fs::write(root.join("README.md"), "hi").unwrap();
        fs::write(root.join("ignored.rs"), "no").unwrap();
        fs::write(root.join("src/lib.rs"), "pub fn x() {}").unwrap();
        fs::write(root.join("src/nested/deep.rs"), "fn deep() {}").unwrap();

        let mut tree = FileTree::new(root.clone());
        let names: Vec<_> = tree.entries().iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["src", ".gitignore", "README.md"]);
        assert!(tree.entries()[0].is_dir);

        tree.toggle(&root.join("src"));
        let names: Vec<_> = tree.entries().iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["src", "nested", "lib.rs", ".gitignore", "README.md"]
        );

        tree.toggle(&root.join("src/nested"));
        let names: Vec<_> = tree.entries().iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "src",
                "nested",
                "deep.rs",
                "lib.rs",
                ".gitignore",
                "README.md"
            ]
        );
        let _ = fs::remove_dir_all(root);
    }
    #[test]
    fn workspace_file_tree_renders_root_headers_and_reveals_across_roots() {
        let root = std::env::temp_dir().join(format!("rc-multi-tree-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("one/src")).unwrap();
        fs::create_dir_all(root.join("two/nested")).unwrap();
        fs::write(root.join("one/src/a.rs"), "a").unwrap();
        fs::write(root.join("two/nested/b.rs"), "b").unwrap();
        let one = fs::canonicalize(root.join("one")).unwrap();
        let two = fs::canonicalize(root.join("two")).unwrap();
        let mut tree = WorkspaceFileTree::new(&[
            ("Frontend".into(), one.clone()),
            ("Backend".into(), two.clone()),
        ]);
        let rows = tree.rows();
        assert_eq!(
            rows.len(),
            4,
            "two root headers plus one visible child each"
        );
        assert!(rows[0].is_root && rows[0].name == "Frontend");
        assert!(rows[0].is_dir && rows[0].depth == 0);
        assert!(!rows[1].is_root && rows[1].depth == 1);
        assert!(rows[2].is_root && rows[2].path == two);
        let nested = two.join("nested/b.rs");
        assert!(tree.reveal(&nested));
        assert!(tree.reveal(&one.join("src/a.rs")));
        assert!(tree.rows().iter().any(|row| row.path == nested));
        let entries = tree.entries();
        assert!(entries
            .iter()
            .any(|entry| entry.path == one.join("src/a.rs")));
        assert!(entries.iter().any(|entry| entry.path == nested));
        let _ = fs::remove_dir_all(root);
    }
}
