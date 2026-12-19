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

#[cfg(test)]
mod tests {
    use super::*;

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
}
