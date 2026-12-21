//! Background workspace symbol index for `Ctrl+T` (Rust files).

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Instant;

use rc_syntax::{document_symbols, DocumentSymbol, SymbolKind};

const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_SYMBOLS: usize = 20_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceSymbolEntry {
    pub name: String,
    pub kind: SymbolKind,
    pub path: PathBuf,
    pub offset: usize,
    pub line: u32,
}

struct WorkspaceSymbolsMessage {
    generation: u64,
    result: Result<(Vec<WorkspaceSymbolEntry>, u128), String>,
}

#[derive(Default)]
pub struct WorkspaceSymbolsState {
    pub entries: Vec<WorkspaceSymbolEntry>,
    pub loading: bool,
    pub error: Option<String>,
    receiver: Option<Receiver<WorkspaceSymbolsMessage>>,
    generation: u64,
    pub elapsed_ms: Option<u128>,
}

impl std::fmt::Debug for WorkspaceSymbolsState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspaceSymbolsState")
            .field("entries", &self.entries.len())
            .field("loading", &self.loading)
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

impl WorkspaceSymbolsState {
    /// Start a new index build; any older in-flight build is ignored.
    pub fn start(&mut self, files: Vec<PathBuf>) {
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.entries.clear();
        self.error = None;
        self.elapsed_ms = None;
        self.loading = true;
        let (tx, rx) = mpsc::channel();
        self.receiver = Some(rx);
        let spawn = std::thread::Builder::new()
            .name("rc-workspace-symbols".into())
            .spawn(move || {
                let started = Instant::now();
                let result = index_files(&files);
                let _ = tx.send(WorkspaceSymbolsMessage {
                    generation,
                    result: result.map(|entries| (entries, started.elapsed().as_millis())),
                });
            });
        if let Err(error) = spawn {
            self.loading = false;
            self.receiver = None;
            self.error = Some(format!("无法启动符号索引线程: {error}"));
        }
    }

    pub fn cancel(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.receiver = None;
        self.loading = false;
    }

    /// Poll the worker. Returns `true` when entries/error/loading state changed.
    pub fn poll(&mut self) -> bool {
        let Some(receiver) = &self.receiver else {
            return false;
        };
        match receiver.try_recv() {
            Ok(message) => {
                self.receiver = None;
                if message.generation != self.generation {
                    return false;
                }
                self.loading = false;
                match message.result {
                    Ok((entries, elapsed)) => {
                        self.entries = entries;
                        self.elapsed_ms = Some(elapsed);
                        self.error = None;
                    }
                    Err(error) => {
                        self.entries.clear();
                        self.error = Some(error);
                    }
                }
                true
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                self.receiver = None;
                self.loading = false;
                self.error = Some("符号索引线程意外退出".into());
                true
            }
        }
    }
}

fn index_files(files: &[PathBuf]) -> Result<Vec<WorkspaceSymbolEntry>, String> {
    let mut entries = Vec::new();
    for path in files {
        let is_rust = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("rs"));
        if !is_rust {
            continue;
        }
        if std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0) > MAX_FILE_BYTES {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        let mut line_starts = vec![0usize];
        for (index, ch) in text.chars().enumerate() {
            if ch == '\n' {
                line_starts.push(index + 1);
            }
        }
        for symbol in document_symbols(&text, "rust") {
            collect_symbol(&symbol, path, &line_starts, &mut entries);
        }
    }
    entries.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.offset.cmp(&b.offset))
    });
    entries.truncate(MAX_SYMBOLS);
    Ok(entries)
}

fn collect_symbol(
    symbol: &DocumentSymbol,
    path: &Path,
    line_starts: &[usize],
    out: &mut Vec<WorkspaceSymbolEntry>,
) {
    let offset = symbol.selection_range.start;
    let line = line_starts
        .partition_point(|start| *start <= offset)
        .saturating_sub(1) as u32;
    out.push(WorkspaceSymbolEntry {
        name: symbol.name.clone(),
        kind: symbol.kind,
        path: path.to_path_buf(),
        offset,
        line,
    });
    for child in &symbol.children {
        collect_symbol(child, path, line_starts, out);
    }
}

/// Filter and rank workspace symbols by name, falling back to path matches.
pub fn filtered_indices(
    query: &str,
    entries: &[WorkspaceSymbolEntry],
    workspace_root: &Path,
) -> Vec<usize> {
    let query = query.trim().to_lowercase();
    let mut scored: Vec<(u8, usize)> = entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            if query.is_empty() {
                return Some((0, index));
            }
            let name = entry.name.to_lowercase();
            if name.starts_with(&query) {
                Some((0, index))
            } else if name.contains(&query) {
                Some((1, index))
            } else {
                let path = entry
                    .path
                    .strip_prefix(workspace_root)
                    .unwrap_or(&entry.path)
                    .to_string_lossy()
                    .to_lowercase();
                path.contains(&query).then_some((2, index))
            }
        })
        .collect();
    scored.sort_by_key(|(score, _)| *score);
    scored.into_iter().map(|(_, index)| index).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexes_rust_symbols_with_lines_and_ignores_non_rust() {
        let root = std::env::temp_dir().join(format!("rc-ws-symbols-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let rust = root.join("lib.rs");
        let text = root.join("notes.txt");
        std::fs::write(
            &rust,
            "pub struct Alpha;\n\nimpl Alpha {\n    pub fn beta(&self) {}\n}\n",
        )
        .unwrap();
        std::fs::write(&text, "fn ignored() {}").unwrap();

        let entries = index_files(&[rust.clone(), text]).unwrap();
        let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
        assert!(names.contains(&"Alpha"));
        assert!(names.contains(&"beta"));
        assert!(!names.contains(&"ignored"));
        let beta = entries.iter().find(|entry| entry.name == "beta").unwrap();
        assert_eq!(beta.line, 3);
        assert_eq!(beta.kind, SymbolKind::Function);
        assert_eq!(beta.path, rust);
    }

    #[test]
    fn filters_by_name_with_prefix_priority() {
        let root = PathBuf::from("D:/repo");
        let entries = vec![
            WorkspaceSymbolEntry {
                name: "my_build".into(),
                kind: SymbolKind::Function,
                path: root.join("src/z.rs"),
                offset: 0,
                line: 0,
            },
            WorkspaceSymbolEntry {
                name: "build".into(),
                kind: SymbolKind::Function,
                path: root.join("src/a.rs"),
                offset: 0,
                line: 0,
            },
        ];
        let indices = filtered_indices("build", &entries, &root);
        assert_eq!(indices, vec![1, 0]);
        assert_eq!(filtered_indices("z.rs", &entries, &root), vec![0]);
    }

    #[test]
    fn background_state_builds_entries() {
        let root = std::env::temp_dir().join(format!("rc-ws-symbols-bg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("main.rs");
        std::fs::write(&file, "fn main() {}\n").unwrap();

        let mut state = WorkspaceSymbolsState::default();
        state.start(vec![file]);
        let deadline = Instant::now() + std::time::Duration::from_secs(3);
        while state.loading && Instant::now() < deadline {
            state.poll();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!state.loading);
        assert!(state.error.is_none());
        assert!(state.entries.iter().any(|entry| entry.name == "main"));
        let _ = std::fs::remove_dir_all(root);
    }
}
