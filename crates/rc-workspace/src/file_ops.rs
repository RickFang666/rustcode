//! 工作区内安全文件操作：禁止路径穿越、绝对路径、符号链接逃逸与递归删除。

use std::collections::{BTreeSet, HashMap};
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

/// 一条跨工作区根复制/移动请求：`from` 相对 `source_root`，`to` 相对目标根。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrossRootCopy {
    pub source_root: PathBuf,
    pub from: PathBuf,
    pub to: PathBuf,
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

/// 删除本批次刚创建的副本（回滚用）；先清除从源文件复制来的只读位，
/// 避免 Windows 上无法清理只读副本。
#[allow(clippy::permissions_set_readonly_false)]
fn remove_copy_best_effort(path: &Path) {
    if remove_tree_nofollow(path).is_ok() {
        return;
    }
    clear_readonly_recursive(path);
    let _ = remove_tree_nofollow(path);
}

#[allow(clippy::permissions_set_readonly_false)]
fn clear_readonly_recursive(path: &Path) {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return;
    };
    if metadata.file_type().is_symlink() {
        return;
    }
    if metadata.is_dir() {
        if let Ok(children) = fs::read_dir(path) {
            for child in children.flatten() {
                clear_readonly_recursive(&child.path());
            }
        }
    }
    let mut permissions = metadata.permissions();
    if permissions.readonly() {
        permissions.set_readonly(false);
        let _ = fs::set_permissions(path, permissions);
    }
}

fn copy_tree_nofollow(source: &Path, target: &Path, root: &Path) -> Result<(), FileOpError> {
    let metadata = fs::symlink_metadata(source)?;
    let relative = source.strip_prefix(root).unwrap_or(source).to_path_buf();
    if metadata.file_type().is_symlink() {
        return Err(FileOpError::Symlink(relative));
    }
    if metadata.is_dir() {
        fs::create_dir(target)?;
        let mut children: Vec<_> = fs::read_dir(source)?.flatten().collect();
        children.sort_by_key(|entry| entry.file_name());
        for child in children {
            copy_tree_nofollow(&child.path(), &target.join(child.file_name()), root)?;
        }
    } else if metadata.is_file() {
        fs::copy(source, target)?;
    } else {
        return Err(FileOpError::Invalid(relative));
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
        copy_tree_nofollow(source, target, &self.root)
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

struct PreparedTransfer {
    source_root: PathBuf,
    source: PathBuf,
    target: PathBuf,
}

struct CreatedTransfer {
    source_root: PathBuf,
    source: PathBuf,
    target: PathBuf,
}

fn prepare_cross_root_transfer(
    target_ops: &FileOperations,
    requests: &[CrossRootCopy],
) -> Result<Vec<PreparedTransfer>, FileOpError> {
    let mut source_ops: HashMap<PathBuf, FileOperations> = HashMap::new();
    let mut prepared: Vec<PreparedTransfer> = Vec::with_capacity(requests.len());
    let mut destinations = BTreeSet::new();
    let mut total_entries = 0usize;
    let mut total_bytes = 0u64;
    for request in requests {
        FileOperations::validate(&request.from)?;
        let source_root = fs::canonicalize(&request.source_root)?;
        if !source_root.is_dir() {
            return Err(FileOpError::Invalid(request.source_root.clone()));
        }
        let ops = source_ops
            .entry(source_root.clone())
            .or_insert_with(|| FileOperations {
                root: source_root.clone(),
            });
        let entry = ops.resolve_existing_entry(&request.from)?;
        if entry.file_type.is_symlink() {
            return Err(FileOpError::Symlink(request.from.clone()));
        }
        let target = target_ops.resolve_new(&request.to)?;
        if entry.is_dir && target.starts_with(&entry.path) {
            return Err(FileOpError::CopyIntoDescendant(request.to.clone()));
        }
        if target.exists() || !destinations.insert(target.clone()) {
            return Err(FileOpError::AlreadyExists(request.to.clone()));
        }
        if prepared.iter().any(|other| {
            entry.path.starts_with(&other.source) || other.source.starts_with(&entry.path)
        }) {
            return Err(FileOpError::Invalid(request.from.clone()));
        }
        let mut entries = 0usize;
        let mut bytes = 0u64;
        measure_copy_tree(
            &source_root,
            &entry.path,
            &request.from,
            &mut entries,
            &mut bytes,
        )?;
        total_entries = total_entries.saturating_add(entries);
        total_bytes = total_bytes.saturating_add(bytes);
        if total_entries > MAX_COPY_ENTRIES || total_bytes > MAX_COPY_BYTES {
            return Err(FileOpError::CopyTooLarge(request.from.clone()));
        }
        prepared.push(PreparedTransfer {
            source_root,
            source: entry.path,
            target,
        });
    }
    Ok(prepared)
}

fn execute_cross_root_transfer(
    target_root: &Path,
    requests: &[CrossRootCopy],
    remove_sources: bool,
) -> Result<Vec<PathBuf>, FileOpError> {
    execute_cross_root_transfer_with(target_root, requests, remove_sources, |path| {
        remove_tree_nofollow(path)
    })
}

fn execute_cross_root_transfer_with<F>(
    target_root: &Path,
    requests: &[CrossRootCopy],
    remove_sources: bool,
    remove_source: F,
) -> Result<Vec<PathBuf>, FileOpError>
where
    F: Fn(&Path) -> Result<(), FileOpError>,
{
    if requests.is_empty() {
        return Ok(Vec::new());
    }
    let target_ops = FileOperations::new(target_root)?;
    let prepared = prepare_cross_root_transfer(&target_ops, requests)?;
    let mut created: Vec<CreatedTransfer> = Vec::with_capacity(prepared.len());
    for item in prepared {
        if let Err(error) = copy_tree_nofollow(&item.source, &item.target, &item.source_root) {
            remove_copy_best_effort(&item.target);
            for done in created.iter().rev() {
                remove_copy_best_effort(&done.target);
            }
            return Err(error);
        }
        created.push(CreatedTransfer {
            source_root: item.source_root,
            source: item.source,
            target: item.target,
        });
    }
    if remove_sources {
        for index in 0..created.len() {
            let item = &created[index];
            if let Err(error) = remove_source(&item.source) {
                // 尽力回滚：已删除的源从副本恢复；尚未处理且源仍在的副本删除；
                // 源文件删除失败时源仍完整，可安全清理副本；目录删除半途失败则
                // 保留目标副本作为数据安全网。
                for (restore_index, done) in created.iter().enumerate() {
                    if restore_index < index {
                        if copy_tree_nofollow(&done.target, &done.source, &done.source_root).is_ok()
                        {
                            remove_copy_best_effort(&done.target);
                        }
                    } else if restore_index > index
                        || fs::symlink_metadata(&done.source)
                            .is_ok_and(|metadata| metadata.is_file())
                    {
                        remove_copy_best_effort(&done.target);
                    }
                }
                return Err(error);
            }
        }
    }
    Ok(created.into_iter().map(|item| item.target).collect())
}

/// 把来自一个或多个工作区根的条目复制到 `target_root`。
///
/// 整批预检先于任何写入：相对路径穿越、符号链接源、已存在或重复目标、
/// 把目录复制进自身后代，以及跨请求共享的条目/字节上限都会拒绝整批。
/// 复制中途失败时清理本批已创建的副本。返回值是目标根内的绝对路径。
pub fn copy_across_roots(
    target_root: impl AsRef<Path>,
    requests: &[CrossRootCopy],
) -> Result<Vec<PathBuf>, FileOpError> {
    execute_cross_root_transfer(target_root.as_ref(), requests, false)
}

/// 在工作区根之间移动条目：先完整复制整批，全部成功后再删除源。
///
/// 跨卷移动无法用单次原子 rename 完成；若删除某个源失败，会尽力回滚
/// （从副本恢复已删除的源、清理尚未处理的副本），恢复失败或目录删除
/// 半途失败时保留目标副本，绝不删除唯一的数据拷贝。
pub fn move_across_roots(
    target_root: impl AsRef<Path>,
    requests: &[CrossRootCopy],
) -> Result<Vec<PathBuf>, FileOpError> {
    execute_cross_root_transfer(target_root.as_ref(), requests, true)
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

    fn cross_root_fixture(name: &str) -> (PathBuf, PathBuf, PathBuf) {
        let base =
            std::env::temp_dir().join(format!("rc-fileops-xroot-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root_a = base.join("a");
        let root_b = base.join("b");
        fs::create_dir_all(&root_a).unwrap();
        fs::create_dir_all(&root_b).unwrap();
        (
            fs::canonicalize(&base).unwrap(),
            fs::canonicalize(&root_a).unwrap(),
            fs::canonicalize(&root_b).unwrap(),
        )
    }

    #[test]
    fn copy_across_roots_preflights_conflicts_and_copies_nested_batches() {
        let (base, root_a, root_b) = cross_root_fixture("copy");
        fs::create_dir_all(root_a.join("src/nested")).unwrap();
        fs::create_dir_all(root_a.join("src/empty")).unwrap();
        fs::create_dir_all(root_b.join("dest")).unwrap();
        fs::write(root_a.join("src/nested/file.txt"), "nested").unwrap();
        fs::write(root_a.join("single.txt"), "single").unwrap();
        fs::write(root_b.join("dest/conflict.txt"), "keep").unwrap();

        let conflict = copy_across_roots(
            &root_b,
            &[CrossRootCopy {
                source_root: root_a.clone(),
                from: "src".into(),
                to: "dest/conflict.txt".into(),
            }],
        )
        .unwrap_err();
        assert!(matches!(conflict, FileOpError::AlreadyExists(_)));
        assert_eq!(
            fs::read_to_string(root_b.join("dest/conflict.txt")).unwrap(),
            "keep"
        );
        assert!(!root_b.join("src").exists());

        let duplicate = copy_across_roots(
            &root_b,
            &[
                CrossRootCopy {
                    source_root: root_a.clone(),
                    from: "single.txt".into(),
                    to: "dup.txt".into(),
                },
                CrossRootCopy {
                    source_root: root_a.clone(),
                    from: "src".into(),
                    to: "dup.txt".into(),
                },
            ],
        )
        .unwrap_err();
        assert!(matches!(duplicate, FileOpError::AlreadyExists(_)));
        assert!(!root_b.join("dup.txt").exists());

        let escape = copy_across_roots(
            &root_b,
            &[CrossRootCopy {
                source_root: root_a.clone(),
                from: "../escape".into(),
                to: "escape.txt".into(),
            }],
        )
        .unwrap_err();
        assert!(matches!(escape, FileOpError::Invalid(_)));

        let copied = copy_across_roots(
            &root_b,
            &[
                CrossRootCopy {
                    source_root: root_a.clone(),
                    from: "src".into(),
                    to: "src".into(),
                },
                CrossRootCopy {
                    source_root: root_a.clone(),
                    from: "single.txt".into(),
                    to: "single.txt".into(),
                },
            ],
        )
        .unwrap();
        assert_eq!(copied, vec![root_b.join("src"), root_b.join("single.txt")]);
        assert_eq!(
            fs::read_to_string(root_b.join("src/nested/file.txt")).unwrap(),
            "nested"
        );
        assert!(root_b.join("src/empty").is_dir());
        assert_eq!(
            fs::read_to_string(root_b.join("single.txt")).unwrap(),
            "single"
        );
        assert!(
            root_a.join("src/nested/file.txt").exists(),
            "copy must keep the source"
        );

        let nested_root = root_a.join("src/nested-root");
        fs::create_dir_all(nested_root.join("src")).unwrap();
        let nested = copy_across_roots(
            &nested_root,
            &[CrossRootCopy {
                source_root: root_a.clone(),
                from: "src".into(),
                to: "src/inside".into(),
            }],
        )
        .unwrap_err();
        assert!(matches!(nested, FileOpError::CopyIntoDescendant(_)));
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn move_across_roots_preflights_and_removes_sources_only_after_success() {
        let (base, root_a, root_b) = cross_root_fixture("move");
        fs::create_dir_all(root_a.join("docs/sub")).unwrap();
        fs::write(root_a.join("docs/a.txt"), "a").unwrap();
        fs::write(root_a.join("docs/sub/b.txt"), "b").unwrap();
        fs::write(root_b.join("keep.txt"), "keep").unwrap();
        fs::create_dir_all(root_b.join("moved")).unwrap();

        let conflict = move_across_roots(
            &root_b,
            &[
                CrossRootCopy {
                    source_root: root_a.clone(),
                    from: "docs/a.txt".into(),
                    to: "moved/a.txt".into(),
                },
                CrossRootCopy {
                    source_root: root_a.clone(),
                    from: "docs/sub/b.txt".into(),
                    to: "keep.txt".into(),
                },
            ],
        )
        .unwrap_err();
        assert!(matches!(conflict, FileOpError::AlreadyExists(_)));
        assert!(root_a.join("docs/a.txt").exists());
        assert!(root_a.join("docs/sub/b.txt").exists());
        assert!(!root_b.join("moved/a.txt").exists());
        assert_eq!(fs::read_to_string(root_b.join("keep.txt")).unwrap(), "keep");

        let moved = move_across_roots(
            &root_b,
            &[
                CrossRootCopy {
                    source_root: root_a.clone(),
                    from: "docs/a.txt".into(),
                    to: "moved/a.txt".into(),
                },
                CrossRootCopy {
                    source_root: root_a.clone(),
                    from: "docs/sub".into(),
                    to: "moved/sub".into(),
                },
            ],
        )
        .unwrap();
        assert_eq!(
            moved,
            vec![root_b.join("moved/a.txt"), root_b.join("moved/sub")]
        );
        assert!(!root_a.join("docs/a.txt").exists());
        assert!(!root_a.join("docs/sub").exists());
        assert_eq!(fs::read_to_string(root_b.join("moved/a.txt")).unwrap(), "a");
        assert_eq!(
            fs::read_to_string(root_b.join("moved/sub/b.txt")).unwrap(),
            "b"
        );
        assert_eq!(fs::read_to_string(root_b.join("keep.txt")).unwrap(), "keep");
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn move_across_roots_rolls_back_when_source_deletion_fails() {
        let (base, root_a, root_b) = cross_root_fixture("rollback");
        fs::write(root_a.join("first.txt"), "first").unwrap();
        fs::write(root_a.join("second.txt"), "second").unwrap();
        let failing = root_a.join("second.txt");

        let error = execute_cross_root_transfer_with(
            &root_b,
            &[
                CrossRootCopy {
                    source_root: root_a.clone(),
                    from: "first.txt".into(),
                    to: "first.txt".into(),
                },
                CrossRootCopy {
                    source_root: root_a.clone(),
                    from: "second.txt".into(),
                    to: "second.txt".into(),
                },
            ],
            true,
            |source| {
                if source == failing {
                    Err(FileOpError::Io(std::io::Error::other(
                        "injected delete failure",
                    )))
                } else {
                    remove_tree_nofollow(source)
                }
            },
        )
        .unwrap_err();
        assert!(matches!(error, FileOpError::Io(_)), "{error}");
        // The first source had already been removed and must be restored from
        // its copy; the second source was never removed. No target copies stay.
        assert_eq!(
            fs::read_to_string(root_a.join("first.txt")).unwrap(),
            "first"
        );
        assert_eq!(
            fs::read_to_string(root_a.join("second.txt")).unwrap(),
            "second"
        );
        assert!(!root_b.join("first.txt").exists());
        assert!(!root_b.join("second.txt").exists());
        let _ = fs::remove_dir_all(base);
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
