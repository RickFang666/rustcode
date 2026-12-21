//! 工作区内安全文件操作：禁止路径穿越、绝对路径、符号链接逃逸与递归删除。

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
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
    #[error("io error: {0}")]
    Io(#[from] io::Error),
}

/// 以某个工作区根目录为边界的安全文件操作器。
#[derive(Debug, Clone)]
pub struct FileOperations {
    root: PathBuf,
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
}
