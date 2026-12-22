//! 工作区内安全文件操作：禁止路径穿越、绝对路径、符号链接逃逸与递归删除。

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Component, Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum FileOpError {
    #[error("path must be relative to the workspace: {0}")]
    NotRelative(PathBuf),
    #[error("path escapes the workspace: {0}")]
    Escape(PathBuf),
    #[error("path is not allowed: {0}")]
    Invalid(PathBuf),
    #[error("target already exists: {0}")]
    AlreadyExists(PathBuf),
    #[error("directory is not empty: {0}")]
    NotEmpty(PathBuf),
    #[error("cannot move a directory into itself: {0}")]
    MoveIntoDescendant(PathBuf),
    #[error("cannot copy a directory into itself: {0}")]
    CopyIntoDescendant(PathBuf),
    #[error("cannot copy symbolic link: {0}")]
    Symlink(PathBuf),
    #[error("copy exceeds the safe entry/size limit: {0}")]
    CopyTooLarge(PathBuf),
    #[error("io error: {0}")]
    Io(#[from] io::Error),
}

/// 以某个工作区根目录为边界的安全文件操作器。
#[derive(Debug, Clone)]
pub struct FileOperations {
    root: PathBuf,
}

const MAX_COPY_ENTRIES: usize = 10_000;
const MAX_COPY_BYTES: u64 = 256 * 1024 * 1024;

struct ResolvedEntry {
    path: PathBuf,
    is_dir: bool,
    file_type: fs::FileType,
}

fn remove_tree_nofollow(path: &Path) -> Result<(), FileOpError> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() {
        if let Err(error) = fs::remove_file(path) {
            if error.kind() == ErrorKind::PermissionDenied {
                fs::remove_dir(path)?;
            } else {
                return Err(FileOpError::Io(error));
            }
        }
    } else if metadata.is_dir() {
        for child in fs::read_dir(path)? {
            remove_tree_nofollow(&child?.path())?;
        }
        fs::remove_dir(path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(())
}

fn measure_copy_tree(
    root: &Path,
    path: &Path,
    display_relative: &Path,
    entries: &mut usize,
    bytes: &mut u64,
) -> Result<(), FileOpError> {
    *entries = entries.saturating_add(1);
    if *entries > MAX_COPY_ENTRIES || *bytes > MAX_COPY_BYTES {
        return Err(FileOpError::CopyTooLarge(display_relative.to_path_buf()));
    }
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() {
        return Err(FileOpError::Symlink(
            path.strip_prefix(root).unwrap_or(path).to_path_buf(),
        ));
    }
    if metadata.is_dir() {
        for child in fs::read_dir(path)? {
            measure_copy_tree(root, &child?.path(), display_relative, entries, bytes)?;
        }
    } else if metadata.is_file() {
        *bytes = bytes.saturating_add(metadata.len());
        if *bytes > MAX_COPY_BYTES {
            return Err(FileOpError::CopyTooLarge(display_relative.to_path_buf()));
        }
    } else {
        return Err(FileOpError::Invalid(display_relative.to_path_buf()));
    }
    Ok(())
}

impl FileOperations {
    pub fn new(root: impl AsRef<Path>) -> io::Result<Self> {
        let root = fs::canonicalize(root)?;
        if !root.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                "workspace root is not a directory",
            ));
        }
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn validate(relative: &Path) -> Result<(), FileOpError> {
        if relative.as_os_str().is_empty() {
            return Err(FileOpError::Invalid(relative.to_path_buf()));
        }
        if relative.is_absolute() {
            return Err(FileOpError::NotRelative(relative.to_path_buf()));
        }
        for component in relative.components() {
            match component {
                Component::Normal(_) | Component::CurDir => {}
                _ => return Err(FileOpError::Invalid(relative.to_path_buf())),
            }
        }
        Ok(())
    }

    /// 解析已存在的目标，并在跟随符号链接后确认仍位于工作区内。
    fn resolve_existing(&self, relative: &Path) -> Result<PathBuf, FileOpError> {
        Self::validate(relative)?;
        let joined = self.root.join(relative);
        let canonical = fs::canonicalize(&joined)?;
        if !canonical.starts_with(&self.root) {
            return Err(FileOpError::Escape(relative.to_path_buf()));
        }
        if canonical == self.root {
            return Err(FileOpError::Invalid(relative.to_path_buf()));
        }
        Ok(canonical)
    }

    /// 解析待创建/重命名目标：父目录必须已存在且在根目录内，目标名称必须是普通组件。
    fn resolve_new(&self, relative: &Path) -> Result<PathBuf, FileOpError> {
        Self::validate(relative)?;
        let name = relative
            .file_name()
            .ok_or_else(|| FileOpError::Invalid(relative.to_path_buf()))?;
        let parent_rel = relative.parent().unwrap_or_else(|| Path::new(""));
        let parent = if parent_rel.as_os_str().is_empty() {
            self.root.clone()
        } else {
            let joined = self.root.join(parent_rel);
            let canonical = fs::canonicalize(joined)?;
            if !canonical.starts_with(&self.root) {
                return Err(FileOpError::Escape(relative.to_path_buf()));
            }
            canonical
        };
        Ok(parent.join(name))
    }

    /// 新建文件，目标已存在时失败且不覆盖。
    pub fn create_file(&self, relative: &Path, contents: &str) -> Result<PathBuf, FileOpError> {
        let path = self.resolve_new(relative)?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|error| {
                if error.kind() == io::ErrorKind::AlreadyExists {
                    FileOpError::AlreadyExists(relative.to_path_buf())
                } else {
                    FileOpError::Io(error)
                }
            })?;
        file.write_all(contents.as_bytes())?;
        Ok(path)
    }

    /// 新建目录（仅创建单层，父目录必须存在）。
    pub fn create_directory(&self, relative: &Path) -> Result<PathBuf, FileOpError> {
        let path = self.resolve_new(relative)?;
        if path.exists() {
            return Err(FileOpError::AlreadyExists(relative.to_path_buf()));
        }
        fs::create_dir(&path)?;
        Ok(path)
    }

    /// 重命名/移动；目标已存在时失败，不覆盖。
    pub fn rename(&self, from: &Path, to: &Path) -> Result<PathBuf, FileOpError> {
        let source = self.resolve_existing(from)?;
        let target = self.resolve_new(to)?;
        if target.exists() {
            return Err(FileOpError::AlreadyExists(to.to_path_buf()));
        }
        fs::rename(&source, &target)?;
        Ok(target)
    }

    /// Move one or more files/directories after preflighting the entire batch.
    /// Existing targets, duplicate destinations and directory-into-self moves
    /// reject the batch before any source is changed. Requests whose source
    /// already equals the target are treated as no-ops.
    pub fn rename_many(
        &self,
        requests: &[(PathBuf, PathBuf)],
    ) -> Result<Vec<PathBuf>, FileOpError> {
        struct PreparedMove {
            source: PathBuf,
            target: PathBuf,
        }

        let mut prepared = Vec::with_capacity(requests.len());
        let mut destinations = std::collections::BTreeSet::new();
        for (from, to) in requests {
            let source = self.resolve_existing(from)?;
            let target = self.resolve_new(to)?;
            if source == target {
                continue;
            }
            if source.is_dir() && target.starts_with(&source) {
                return Err(FileOpError::MoveIntoDescendant(to.to_path_buf()));
            }
            if target.exists() {
                return Err(FileOpError::AlreadyExists(to.to_path_buf()));
            }
            if !destinations.insert(target.clone()) {
                return Err(FileOpError::AlreadyExists(to.to_path_buf()));
            }
            // A batch that contains both a directory and one of its
            // descendants cannot be executed in one rename pass; reject the
            // whole batch during preflight rather than partially moving it.
            if prepared.iter().any(|other: &PreparedMove| {
                source.starts_with(&other.source) || other.source.starts_with(&source)
            }) {
                return Err(FileOpError::Invalid(from.to_path_buf()));
            }
            prepared.push(PreparedMove { source, target });
        }

        let mut moved = Vec::with_capacity(prepared.len());
        for item in prepared {
            fs::rename(&item.source, &item.target)?;
            moved.push(item.target);
        }
        Ok(moved)
    }

    /// Recursively remove a file or directory without following symbolic links.
    /// The containing directory is canonicalized and must remain inside root.
    pub fn delete_recursive(&self, relative: &Path) -> Result<(), FileOpError> {
        Self::validate(relative)?;
        let Some(name) = relative.file_name() else {
            return Err(FileOpError::Invalid(relative.to_path_buf()));
        };
        let parent_rel = relative.parent().unwrap_or_else(|| Path::new(""));
        let parent = if parent_rel.as_os_str().is_empty() {
            self.root.clone()
        } else {
            let canonical = fs::canonicalize(self.root.join(parent_rel))?;
            if !canonical.starts_with(&self.root) || !canonical.is_dir() {
                return Err(FileOpError::Escape(relative.to_path_buf()));
            }
            canonical
        };
        let target = parent.join(name);
        if fs::symlink_metadata(&target).is_err() {
            return Err(FileOpError::Io(std::io::Error::new(
                ErrorKind::NotFound,
                "target does not exist",
            )));
        }
        remove_tree_nofollow(&target)
    }

    /// Copy files/directories after preflighting the whole batch. Existing
    /// targets, duplicate destinations, symlinks, directory-into-self copies
    /// and oversized trees reject the batch before anything is created.
    pub fn copy_many(&self, requests: &[(PathBuf, PathBuf)]) -> Result<Vec<PathBuf>, FileOpError> {
        struct PreparedCopy {
            source: PathBuf,
            target: PathBuf,
        }
        let mut prepared: Vec<PreparedCopy> = Vec::new();
        let mut destinations = BTreeSet::new();
        let mut total_entries = 0usize;
        let mut total_bytes = 0u64;
        for (from, to) in requests {
            Self::validate(from)?;
            let entry = self.resolve_existing_entry(from)?;
            if entry.file_type.is_symlink() {
                return Err(FileOpError::Symlink(from.to_path_buf()));
            }
            let target = self.resolve_new(to)?;
            if entry.is_dir && target.starts_with(&entry.path) {
                return Err(FileOpError::CopyIntoDescendant(to.to_path_buf()));
            }
            if target.exists() {
                return Err(FileOpError::AlreadyExists(to.to_path_buf()));
            }
            if !destinations.insert(target.clone()) {
                return Err(FileOpError::AlreadyExists(to.to_path_buf()));
            }
            if prepared.iter().any(|other| {
                entry.path.starts_with(&other.source) || other.source.starts_with(&entry.path)
            }) {
                return Err(FileOpError::Invalid(from.to_path_buf()));
            }
            let mut entries = 0usize;
            let mut bytes = 0u64;
            measure_copy_tree(&self.root, &entry.path, from, &mut entries, &mut bytes)?;
            total_entries = total_entries.saturating_add(entries);
            total_bytes = total_bytes.saturating_add(bytes);
            if total_entries > MAX_COPY_ENTRIES || total_bytes > MAX_COPY_BYTES {
                return Err(FileOpError::CopyTooLarge(from.to_path_buf()));
            }
            prepared.push(PreparedCopy {
                source: entry.path,
                target,
            });
        }

        let mut created: Vec<PathBuf> = Vec::with_capacity(prepared.len());
        for item in prepared {
            if self.copy_tree(&item.source, &item.target).is_err() {
                let _ = remove_tree_nofollow(&item.target);
                for path in created.iter().rev() {
                    let _ = remove_tree_nofollow(path);
                }
                return Err(FileOpError::Io(std::io::Error::other(
                    "failed to copy one or more workspace entries",
                )));
            }
            created.push(item.target);
        }
        Ok(created)
    }

    fn resolve_existing_entry(&self, relative: &Path) -> Result<ResolvedEntry, FileOpError> {
        Self::validate(relative)?;
        let Some(name) = relative.file_name() else {
            return Err(FileOpError::Invalid(relative.to_path_buf()));
        };
        let parent_rel = relative.parent().unwrap_or_else(|| Path::new(""));
        let parent = if parent_rel.as_os_str().is_empty() {
            self.root.clone()
        } else {
            let canonical = fs::canonicalize(self.root.join(parent_rel))?;
            if !canonical.starts_with(&self.root) || !canonical.is_dir() {
                return Err(FileOpError::Escape(relative.to_path_buf()));
            }
            canonical
        };
        let path = parent.join(name);
        let metadata = fs::symlink_metadata(&path)?;
        if path == self.root || !path.starts_with(&self.root) {
            return Err(FileOpError::Escape(relative.to_path_buf()));
        }
        Ok(ResolvedEntry {
            path,
            is_dir: metadata.is_dir(),
            file_type: metadata.file_type(),
        })
    }

    fn copy_tree(&self, source: &Path, target: &Path) -> Result<(), FileOpError> {
        let metadata = fs::symlink_metadata(source)?;
        let relative = source
            .strip_prefix(&self.root)
            .unwrap_or(source)
            .to_path_buf();
        if metadata.file_type().is_symlink() {
            return Err(FileOpError::Symlink(relative));
        }
        if metadata.is_dir() {
            fs::create_dir(target)?;
            let mut children: Vec<_> = fs::read_dir(source)?.flatten().collect();
            children.sort_by_key(|entry| entry.file_name());
            for child in children {
                self.copy_tree(&child.path(), &target.join(child.file_name()))?;
            }
        } else if metadata.is_file() {
            fs::copy(source, target)?;
        } else {
            return Err(FileOpError::Invalid(relative));
        }
        Ok(())
    }

    /// 删除文件或空目录；非空目录拒绝递归删除。
    pub fn delete(&self, relative: &Path) -> Result<(), FileOpError> {
        let path = self.resolve_existing(relative)?;
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.is_dir() {
            if fs::read_dir(&path)?.next().is_some() {
                return Err(FileOpError::NotEmpty(relative.to_path_buf()));
            }
            fs::remove_dir(&path)?;
        } else {
            fs::remove_file(&path)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> (PathBuf, FileOperations) {
        let root = std::env::temp_dir().join(format!("rc-fileops-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let ops = FileOperations::new(&root).unwrap();
        (root, ops)
    }

    #[test]
    fn creates_renames_and_deletes_files() {
        let (root, ops) = fixture("basic");
        let created = ops.create_file(Path::new("a.txt"), "hello").unwrap();
        assert_eq!(fs::read_to_string(&created).unwrap(), "hello");
        assert!(matches!(
            ops.create_file(Path::new("a.txt"), "again"),
            Err(FileOpError::AlreadyExists(_))
        ));

        let renamed = ops.rename(Path::new("a.txt"), Path::new("b.txt")).unwrap();
        assert_eq!(fs::read_to_string(&renamed).unwrap(), "hello");
        assert!(!root.join("a.txt").exists());
        ops.delete(Path::new("b.txt")).unwrap();
        assert!(!root.join("b.txt").exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn rejects_traversal_absolute_and_nonempty_delete() {
        let (root, ops) = fixture("safety");
        assert!(matches!(
            ops.create_file(Path::new("../escape.txt"), "x"),
            Err(FileOpError::Invalid(_))
        ));
        assert!(matches!(
            ops.create_file(&root.join("abs.txt"), "x"),
            Err(FileOpError::NotRelative(_))
        ));
        ops.create_directory(Path::new("dir")).unwrap();
        ops.create_file(Path::new("dir/file.txt"), "x").unwrap();
        assert!(matches!(
            ops.delete(Path::new("dir")),
            Err(FileOpError::NotEmpty(_))
        ));
        ops.delete(Path::new("dir/file.txt")).unwrap();
        ops.delete(Path::new("dir")).unwrap();
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn rename_many_preflights_conflicts_and_moves_batch() {
        let (root, ops) = fixture("move-many");
        ops.create_directory(Path::new("src")).unwrap();
        ops.create_directory(Path::new("dest")).unwrap();
        ops.create_file(Path::new("src/one.txt"), "one").unwrap();
        ops.create_file(Path::new("src/two.txt"), "two").unwrap();
        ops.create_file(Path::new("dest/existing.txt"), "keep")
            .unwrap();

        // The first request is valid, the second conflicts: neither may move.
        assert!(matches!(
            ops.rename_many(&[
                (PathBuf::from("src/two.txt"), PathBuf::from("dest/two.txt")),
                (
                    PathBuf::from("src/one.txt"),
                    PathBuf::from("dest/existing.txt"),
                ),
            ]),
            Err(FileOpError::AlreadyExists(_))
        ));
        assert!(
            root.join("src/two.txt").exists(),
            "preflight must prevent partial moves"
        );
        assert!(root.join("src/one.txt").exists());
        assert_eq!(
            fs::read_to_string(root.join("dest/existing.txt")).unwrap(),
            "keep"
        );

        ops.create_directory(Path::new("other")).unwrap();
        ops.create_file(Path::new("other/two.txt"), "other")
            .unwrap();
        // Duplicate destinations reject before moving either source.
        assert!(matches!(
            ops.rename_many(&[
                (PathBuf::from("src/two.txt"), PathBuf::from("dest/two.txt")),
                (
                    PathBuf::from("other/two.txt"),
                    PathBuf::from("dest/two.txt")
                ),
            ]),
            Err(FileOpError::AlreadyExists(_))
        ));
        assert!(root.join("src/two.txt").exists());
        assert!(root.join("other/two.txt").exists());

        let moved = ops
            .rename_many(&[
                (PathBuf::from("src/one.txt"), PathBuf::from("dest/one.txt")),
                (PathBuf::from("src/two.txt"), PathBuf::from("dest/two.txt")),
                (
                    PathBuf::from("other/two.txt"),
                    PathBuf::from("other/two.txt"),
                ),
            ])
            .unwrap();
        assert_eq!(
            moved,
            vec![
                ops.root().join("dest").join("one.txt"),
                ops.root().join("dest").join("two.txt")
            ]
        );
        assert_eq!(
            fs::read_to_string(root.join("dest/one.txt")).unwrap(),
            "one"
        );
        assert_eq!(
            fs::read_to_string(root.join("dest/two.txt")).unwrap(),
            "two"
        );
        assert!(!root.join("src/one.txt").exists());
        assert!(!root.join("src/two.txt").exists());
        assert_eq!(
            fs::read_to_string(root.join("other/two.txt")).unwrap(),
            "other"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn rename_many_rejects_directory_into_descendant() {
        let (root, ops) = fixture("move-descendant");
        ops.create_directory(Path::new("a")).unwrap();
        ops.create_directory(Path::new("a/b")).unwrap();
        ops.create_file(Path::new("a/b/file.txt"), "x").unwrap();
        assert!(matches!(
            ops.rename_many(&[(PathBuf::from("a"), PathBuf::from("a/b/a"))]),
            Err(FileOpError::MoveIntoDescendant(_))
        ));
        assert!(root.join("a/b/file.txt").exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn rename_does_not_overwrite_existing_target() {
        let (root, ops) = fixture("collision");
        ops.create_file(Path::new("a.txt"), "a").unwrap();
        ops.create_file(Path::new("b.txt"), "b").unwrap();
        assert!(matches!(
            ops.rename(Path::new("a.txt"), Path::new("b.txt")),
            Err(FileOpError::AlreadyExists(_))
        ));
        assert_eq!(fs::read_to_string(root.join("b.txt")).unwrap(), "b");
        let _ = fs::remove_dir_all(root);
    }
    #[test]
    fn copy_many_copies_nested_trees_preflights_conflicts_and_rejects_unsafe_sources() {
        let (root, ops) = fixture("copy-many");
        fs::create_dir_all(root.join("src/nested")).unwrap();
        fs::create_dir_all(root.join("dest")).unwrap();
        fs::write(root.join("src/a.txt"), "alpha").unwrap();
        fs::write(root.join("src/nested/b.txt"), "bravo").unwrap();
        fs::write(root.join("solo.txt"), "solo").unwrap();

        let copied = ops
            .copy_many(&[
                (PathBuf::from("src"), PathBuf::from("dest/src")),
                (PathBuf::from("solo.txt"), PathBuf::from("dest/solo.txt")),
            ])
            .unwrap();
        assert_eq!(
            copied,
            vec![
                ops.root().join("dest/src"),
                ops.root().join("dest/solo.txt")
            ]
        );
        assert_eq!(
            fs::read_to_string(root.join("dest/src/a.txt")).unwrap(),
            "alpha"
        );
        assert_eq!(
            fs::read_to_string(root.join("dest/src/nested/b.txt")).unwrap(),
            "bravo"
        );
        assert_eq!(
            fs::read_to_string(root.join("dest/solo.txt")).unwrap(),
            "solo"
        );
        assert!(
            root.join("src/a.txt").exists(),
            "copy must leave source intact"
        );

        // Any existing destination rejects the entire batch before writing.
        assert!(matches!(
            ops.copy_many(&[
                (PathBuf::from("src/a.txt"), PathBuf::from("dest/new-a.txt")),
                (PathBuf::from("solo.txt"), PathBuf::from("dest/solo.txt")),
            ]),
            Err(FileOpError::AlreadyExists(_))
        ));
        assert!(!root.join("dest/new-a.txt").exists());

        // Duplicate target names in one batch are rejected.
        assert!(matches!(
            ops.copy_many(&[
                (PathBuf::from("src/a.txt"), PathBuf::from("dest/same.txt")),
                (PathBuf::from("solo.txt"), PathBuf::from("dest/same.txt")),
            ]),
            Err(FileOpError::AlreadyExists(_))
        ));
        assert!(!root.join("dest/same.txt").exists());

        // Copying a directory into its own descendant is rejected.
        assert!(matches!(
            ops.copy_many(&[(PathBuf::from("src"), PathBuf::from("src/nested/self-copy"))]),
            Err(FileOpError::CopyIntoDescendant(_))
        ));
        assert!(!root.join("src/nested/self-copy").exists());

        // Symlink sources are rejected when the platform allows creating one.
        #[cfg(windows)]
        let link_created =
            std::os::windows::fs::symlink_file(root.join("solo.txt"), root.join("link.txt"))
                .is_ok();
        #[cfg(unix)]
        let link_created =
            std::os::unix::fs::symlink(root.join("solo.txt"), root.join("link.txt")).is_ok();
        #[cfg(not(any(windows, unix)))]
        let link_created = false;
        if link_created {
            assert!(matches!(
                ops.copy_many(&[(PathBuf::from("link.txt"), PathBuf::from("dest/link.txt"))]),
                Err(FileOpError::Symlink(_))
            ));
            assert!(!root.join("dest/link.txt").exists());
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn delete_recursive_removes_nested_directories_without_following_symlinks() {
        let (root, ops) = fixture("delete-recursive");
        fs::create_dir_all(root.join("tree/nested/empty")).unwrap();
        fs::write(root.join("tree/nested/file.txt"), "remove me").unwrap();
        ops.delete_recursive(Path::new("tree")).unwrap();
        assert!(!root.join("tree").exists());

        assert!(matches!(
            ops.delete_recursive(Path::new("../escape")),
            Err(FileOpError::Invalid(_))
        ));
        assert!(matches!(
            ops.delete_recursive(&root.join("absolute")),
            Err(FileOpError::NotRelative(_))
        ));

        let outside = root.parent().unwrap().join(format!(
            "rc-fileops-outside-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), "keep").unwrap();
        #[cfg(windows)]
        let link_created =
            std::os::windows::fs::symlink_dir(&outside, root.join("outside-link")).is_ok();
        #[cfg(unix)]
        let link_created = std::os::unix::fs::symlink(&outside, root.join("outside-link")).is_ok();
        #[cfg(not(any(windows, unix)))]
        let link_created = false;
        if link_created {
            ops.delete_recursive(Path::new("outside-link")).unwrap();
            assert!(!root.join("outside-link").exists());
            assert_eq!(
                fs::read_to_string(outside.join("secret.txt")).unwrap(),
                "keep",
                "recursive delete must remove the link, never its target"
            );
        }
        let _ = fs::remove_dir_all(outside);
        let _ = fs::remove_dir_all(root);
    }
}
