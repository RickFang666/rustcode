//! Background workspace symbol index for `Ctrl+T` (Rust files).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, UNIX_EPOCH};

use rc_syntax::{document_symbols, DocumentSymbol, SymbolKind};
use serde::{Deserialize, Serialize};

const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_SYMBOLS: usize = 20_000;
const SYMBOL_CACHE_VERSION: u32 = 1;
const SYMBOL_CACHE_MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
const SYMBOL_CACHE_MAX_SYMBOLS: usize = 100_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceSymbolEntry {
    pub name: String,
    pub kind: SymbolKind,
    pub path: PathBuf,
    pub offset: usize,
    pub line: u32,
    /// LSP results arrive as UTF-16 columns and are converted after opening the file.
    pub utf16_column: Option<u32>,
    /// URI-only workspace symbol that still needs `workspaceSymbol/resolve`.
    pub needs_resolve: bool,
    /// Index into `LspManager` workspace candidates (not the merged palette).
    pub lsp_index: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SymbolFileStamp {
    len: u64,
    modified_ns: Option<u64>,
}

#[derive(Clone)]
struct CachedSymbolFile {
    stamp: SymbolFileStamp,
    entries: Vec<WorkspaceSymbolEntry>,
}

#[derive(Default)]
struct WorkspaceSymbolCache {
    files: HashMap<PathBuf, CachedSymbolFile>,
    loaded_from_disk: bool,
    path: Option<PathBuf>,
    workspace_key: Option<String>,
    dirty: bool,
}

type WorkspaceSymbolCacheHandle = Arc<Mutex<WorkspaceSymbolCache>>;

#[derive(Debug, Serialize, Deserialize)]
struct PersistedSymbolCache {
    version: u32,
    workspace: String,
    files: BTreeMap<String, PersistedSymbolFile>,
}

#[derive(Debug, Serialize, Deserialize)]
struct PersistedSymbolFile {
    len: u64,
    modified_ns: u64,
    entries: Vec<PersistedSymbolEntry>,
}

#[derive(Debug, Serialize, Deserialize)]
struct PersistedSymbolEntry {
    name: String,
    kind: u8,
    offset: usize,
    line: u32,
}

struct WorkspaceSymbolsMessage {
    generation: u64,
    result: Result<IndexBuildResult, String>,
}

struct IndexBuildResult {
    entries: Vec<WorkspaceSymbolEntry>,
    elapsed_ms: u128,
    cache_hits: usize,
    cache_misses: usize,
}

#[derive(Default)]
pub struct WorkspaceSymbolsState {
    /// Local index plus LSP results, deduplicated for the palette UI.
    pub entries: Vec<WorkspaceSymbolEntry>,
    pub loading: bool,
    pub lsp_loading: bool,
    pub error: Option<String>,
    pub lsp_error: Option<String>,
    local_entries: Vec<WorkspaceSymbolEntry>,
    pub lsp_entries: Vec<WorkspaceSymbolEntry>,
    /// Entry currently waiting for `workspaceSymbol/resolve`.
    pub resolving: Option<usize>,
    lsp_query: Option<String>,
    lsp_query_due: Option<Instant>,
    receiver: Option<Receiver<WorkspaceSymbolsMessage>>,
    generation: u64,
    pub elapsed_ms: Option<u128>,
    /// Number of unchanged Rust files served from the per-session cache.
    pub cache_hits: usize,
    /// Number of Rust files parsed during the latest index pass.
    pub cache_misses: usize,
    cache: WorkspaceSymbolCacheHandle,
}

impl std::fmt::Debug for WorkspaceSymbolsState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspaceSymbolsState")
            .field("entries", &self.entries.len())
            .field("local_entries", &self.local_entries.len())
            .field("lsp_entries", &self.lsp_entries.len())
            .field("loading", &self.loading)
            .field("lsp_loading", &self.lsp_loading)
            .field("generation", &self.generation)
            .field("cache_hits", &self.cache_hits)
            .field("cache_misses", &self.cache_misses)
            .finish_non_exhaustive()
    }
}

impl WorkspaceSymbolsState {
    /// Bind this state to a user-level persistent per-file symbol cache keyed by
    /// the canonical workspace (manifest path for multi-root workspaces).
    pub fn set_disk_cache_key(&mut self, workspace_key: &Path) {
        let path = workspace_symbol_cache_path(workspace_key);
        self.configure_disk_cache(workspace_key, Some(path));
    }

    fn configure_disk_cache(&mut self, workspace_key: &Path, path: Option<PathBuf>) {
        let key = workspace_key.to_string_lossy().into_owned();
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        if cache.workspace_key.as_deref() == Some(key.as_str()) && cache.path == path {
            return;
        }
        cache.files.clear();
        cache.loaded_from_disk = false;
        cache.dirty = false;
        cache.workspace_key = Some(key);
        cache.path = path;
    }

    /// Start a new index build; any older in-flight build is ignored.
    pub fn start(&mut self, files: Vec<PathBuf>) {
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.entries.clear();
        self.local_entries.clear();
        self.lsp_entries.clear();
        self.lsp_query = None;
        self.lsp_query_due = None;
        self.error = None;
        self.lsp_error = None;
        self.elapsed_ms = None;
        self.cache_hits = 0;
        self.cache_misses = 0;
        self.loading = true;
        self.lsp_loading = false;
        self.resolving = None;
        let cache = Arc::clone(&self.cache);
        let (tx, rx) = mpsc::channel();
        self.receiver = Some(rx);
        let spawn = std::thread::Builder::new()
            .name("rc-workspace-symbols".into())
            .spawn(move || {
                let result = index_files_cached(&files, &cache);
                let _ = tx.send(WorkspaceSymbolsMessage { generation, result });
            });
        if let Err(error) = spawn {
            self.loading = false;
            self.receiver = None;
            self.error = Some(format!("Unable to start the symbol index thread: {error}"));
        }
    }

    pub fn cancel(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.receiver = None;
        self.loading = false;
        self.lsp_loading = false;
        self.lsp_query_due = None;
        self.resolving = None;
    }

    /// Schedule a debounced `workspace/symbol` query when the palette text changes.
    pub fn schedule_lsp_query(&mut self, query: &str) {
        if self.lsp_query.as_deref() == Some(query) {
            return;
        }
        self.lsp_query = Some(query.to_string());
        self.lsp_query_due = Some(Instant::now() + Duration::from_millis(150));
        self.lsp_loading = true;
        self.lsp_error = None;
        self.resolving = None;
        self.lsp_entries.clear();
        self.rebuild_entries();
    }

    pub fn take_lsp_query_due(&mut self, now: Instant) -> Option<String> {
        if self.lsp_query_due.is_some_and(|deadline| now >= deadline) {
            self.lsp_query_due = None;
            return self.lsp_query.clone();
        }
        None
    }

    pub fn finish_lsp_query_unavailable(&mut self, query: &str) {
        if self.lsp_query.as_deref() == Some(query) {
            self.lsp_loading = false;
            self.lsp_query_due = None;
        }
    }

    /// Apply an LSP response only when it belongs to the current palette query.
    pub fn apply_lsp_results(
        &mut self,
        query: &str,
        entries: Vec<WorkspaceSymbolEntry>,
        error: Option<String>,
    ) -> bool {
        if self.lsp_query.as_deref() != Some(query) {
            return false;
        }
        self.lsp_entries = entries;
        self.lsp_loading = false;
        self.lsp_query_due = None;
        self.resolving = None;
        self.lsp_error = error;
        self.rebuild_entries();
        true
    }

    pub fn begin_resolve(&mut self, entry_index: usize) -> bool {
        if self.resolving == Some(entry_index) {
            return false;
        }
        self.resolving = Some(entry_index);
        true
    }

    /// Apply a resolved workspace symbol to the one-to-one LSP entry table.
    pub fn apply_resolved_entry(
        &mut self,
        query: &str,
        lsp_index: usize,
        entry: WorkspaceSymbolEntry,
    ) -> bool {
        if self.lsp_query.as_deref() != Some(query) || lsp_index >= self.lsp_entries.len() {
            return false;
        }
        self.lsp_entries[lsp_index] = entry;
        self.resolving = None;
        self.lsp_error = None;
        self.rebuild_entries();
        true
    }

    pub fn fail_resolve(&mut self, query: &str, lsp_index: usize, error: String) -> bool {
        if self.lsp_query.as_deref() != Some(query) || lsp_index >= self.lsp_entries.len() {
            return false;
        }
        self.resolving = None;
        self.lsp_error = Some(error);
        true
    }

    pub fn retry_lsp_query(&mut self) {
        self.lsp_query = None;
    }

    pub fn needs_repaint(&self) -> bool {
        self.loading || self.lsp_loading || self.lsp_query_due.is_some()
    }

    fn rebuild_entries(&mut self) {
        let mut seen = BTreeSet::new();
        let mut merged = Vec::with_capacity(self.local_entries.len() + self.lsp_entries.len());
        for entry in self.local_entries.iter().chain(self.lsp_entries.iter()) {
            let key = (
                entry.name.clone(),
                entry.path.clone(),
                entry.line,
                entry.kind,
                entry.needs_resolve,
            );
            if seen.insert(key) {
                merged.push(entry.clone());
            }
        }
        self.entries = merged;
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
                    Ok(result) => {
                        self.local_entries = result.entries;
                        self.rebuild_entries();
                        self.elapsed_ms = Some(result.elapsed_ms);
                        self.cache_hits = result.cache_hits;
                        self.cache_misses = result.cache_misses;
                        self.error = None;
                    }
                    Err(error) => {
                        self.local_entries.clear();
                        self.rebuild_entries();
                        self.cache_hits = 0;
                        self.cache_misses = 0;
                        self.error = Some(error);
                    }
                }
                true
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                self.receiver = None;
                self.loading = false;
                self.error = Some("The symbol index thread exited unexpectedly".into());
                true
            }
        }
    }
}

pub fn workspace_symbol_cache_path(workspace_key: &Path) -> PathBuf {
    let key = workspace_key.to_string_lossy();
    let hash = fnv1a64(key.as_bytes());
    rc_workspace::settings::user_config_dir()
        .join("workspace-symbol-cache")
        .join(format!("{hash:016x}.json"))
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn modified_ns(meta: &fs::Metadata) -> Option<u64> {
    meta.modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_nanos().min(u128::from(u64::MAX)) as u64)
}

#[cfg(test)]
fn index_files(files: &[PathBuf]) -> Result<Vec<WorkspaceSymbolEntry>, String> {
    let cache: WorkspaceSymbolCacheHandle = Arc::new(Mutex::new(WorkspaceSymbolCache::default()));
    Ok(index_files_cached(files, &cache)?.entries)
}

fn ensure_disk_cache_loaded(cache: &WorkspaceSymbolCacheHandle) {
    let (path, workspace_key) = {
        let mut guard = cache.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.loaded_from_disk {
            return;
        }
        guard.loaded_from_disk = true;
        (guard.path.clone(), guard.workspace_key.clone())
    };
    let (Some(path), Some(workspace_key)) = (path, workspace_key) else {
        return;
    };
    let Some(files) = load_persisted_symbol_cache(&path, &workspace_key) else {
        return;
    };
    let mut guard = cache.lock().unwrap_or_else(PoisonError::into_inner);
    for (path, file) in files {
        guard.files.entry(path).or_insert(file);
    }
}

fn load_persisted_symbol_cache(
    path: &Path,
    workspace_key: &str,
) -> Option<HashMap<PathBuf, CachedSymbolFile>> {
    let metadata = fs::metadata(path).ok()?;
    if metadata.len() > SYMBOL_CACHE_MAX_FILE_BYTES {
        return None;
    }
    let text = fs::read_to_string(path).ok()?;
    let persisted: PersistedSymbolCache = serde_json::from_str(&text).ok()?;
    if persisted.version != SYMBOL_CACHE_VERSION || persisted.workspace != workspace_key {
        return None;
    }
    let mut files = HashMap::new();
    let mut total_symbols = 0usize;
    for (raw_path, file) in persisted.files {
        let file_path = PathBuf::from(raw_path);
        let is_rust = file_path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("rs"));
        if !is_rust {
            continue;
        }
        let mut entries = Vec::with_capacity(file.entries.len());
        for entry in file.entries {
            if total_symbols >= SYMBOL_CACHE_MAX_SYMBOLS {
                break;
            }
            if entry.name.is_empty() {
                continue;
            }
            entries.push(WorkspaceSymbolEntry {
                name: entry.name,
                kind: symbol_kind_from_u8(entry.kind),
                path: file_path.clone(),
                offset: entry.offset,
                line: entry.line,
                utf16_column: None,
                needs_resolve: false,
                lsp_index: None,
            });
            total_symbols += 1;
        }
        files.insert(
            file_path,
            CachedSymbolFile {
                stamp: SymbolFileStamp {
                    len: file.len,
                    modified_ns: Some(file.modified_ns),
                },
                entries,
            },
        );
    }
    Some(files)
}

fn persist_disk_cache(cache: &WorkspaceSymbolCacheHandle) {
    let (path, workspace_key, files) = {
        let mut guard = cache.lock().unwrap_or_else(PoisonError::into_inner);
        if !guard.dirty {
            return;
        }
        let (Some(path), Some(workspace_key)) = (guard.path.clone(), guard.workspace_key.clone())
        else {
            return;
        };
        guard.dirty = false;
        let mut files = BTreeMap::new();
        let mut total_symbols = 0usize;
        for (file_path, file) in &guard.files {
            let Some(modified_ns) = file.stamp.modified_ns else {
                continue;
            };
            let Some(raw_path) = file_path.to_str() else {
                continue;
            };
            let mut entries = Vec::new();
            for entry in &file.entries {
                if total_symbols >= SYMBOL_CACHE_MAX_SYMBOLS {
                    break;
                }
                entries.push(PersistedSymbolEntry {
                    name: entry.name.clone(),
                    kind: symbol_kind_to_u8(entry.kind),
                    offset: entry.offset,
                    line: entry.line,
                });
                total_symbols += 1;
            }
            files.insert(
                raw_path.to_string(),
                PersistedSymbolFile {
                    len: file.stamp.len,
                    modified_ns,
                    entries,
                },
            );
        }
        (path, workspace_key, files)
    };
    let persisted = PersistedSymbolCache {
        version: SYMBOL_CACHE_VERSION,
        workspace: workspace_key,
        files,
    };
    let Ok(bytes) = serde_json::to_vec(&persisted) else {
        cache.lock().unwrap_or_else(PoisonError::into_inner).dirty = true;
        return;
    };
    if atomic_write_symbol_cache(&path, &bytes).is_err() {
        cache.lock().unwrap_or_else(PoisonError::into_inner).dirty = true;
    }
}

fn atomic_write_symbol_cache(path: &Path, bytes: &[u8]) -> Result<(), std::io::Error> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "symbols.json".into());
    let unique = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temp = parent.join(format!(".{file_name}.tmp-{}-{unique}", std::process::id()));
    fs::write(&temp, bytes)?;
    if let Err(error) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    Ok(())
}

fn symbol_kind_to_u8(kind: SymbolKind) -> u8 {
    match kind {
        SymbolKind::Function => 0,
        SymbolKind::Method => 1,
        SymbolKind::Struct => 2,
        SymbolKind::Enum => 3,
        SymbolKind::Trait => 4,
        SymbolKind::Interface => 5,
        SymbolKind::Class => 6,
        SymbolKind::Module => 7,
        SymbolKind::Constant => 8,
        SymbolKind::Variable => 9,
        SymbolKind::Field => 10,
        SymbolKind::Impl => 11,
        SymbolKind::Other => 12,
    }
}

fn symbol_kind_from_u8(kind: u8) -> SymbolKind {
    match kind {
        0 => SymbolKind::Function,
        1 => SymbolKind::Method,
        2 => SymbolKind::Struct,
        3 => SymbolKind::Enum,
        4 => SymbolKind::Trait,
        5 => SymbolKind::Interface,
        6 => SymbolKind::Class,
        7 => SymbolKind::Module,
        8 => SymbolKind::Constant,
        9 => SymbolKind::Variable,
        10 => SymbolKind::Field,
        11 => SymbolKind::Impl,
        _ => SymbolKind::Other,
    }
}

fn index_files_cached(
    files: &[PathBuf],
    cache: &WorkspaceSymbolCacheHandle,
) -> Result<IndexBuildResult, String> {
    ensure_disk_cache_loaded(cache);
    let started = Instant::now();
    let mut entries = Vec::new();
    let mut cache_hits = 0usize;
    let mut cache_misses = 0usize;
    let mut seen = HashSet::new();
    for path in files {
        let is_rust = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("rs"));
        if !is_rust {
            continue;
        }
        seen.insert(path.clone());
        let Ok(meta) = fs::metadata(path) else {
            let mut guard = cache.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.files.remove(path).is_some() {
                guard.dirty = true;
            }
            continue;
        };
        if meta.len() > MAX_FILE_BYTES {
            let mut guard = cache.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.files.remove(path).is_some() {
                guard.dirty = true;
            }
            continue;
        }
        let stamp = SymbolFileStamp {
            len: meta.len(),
            modified_ns: modified_ns(&meta),
        };
        let cached = {
            let guard = cache.lock().unwrap_or_else(PoisonError::into_inner);
            guard
                .files
                .get(path)
                .filter(|entry| entry.stamp == stamp && stamp.modified_ns.is_some())
                .map(|entry| entry.entries.clone())
        };
        if let Some(file_entries) = cached {
            cache_hits += 1;
            entries.extend(file_entries);
            continue;
        }
        cache_misses += 1;
        let Ok(text) = fs::read_to_string(path) else {
            let mut guard = cache.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.files.remove(path).is_some() {
                guard.dirty = true;
            }
            continue;
        };
        let mut line_starts = vec![0usize];
        for (index, ch) in text.chars().enumerate() {
            if ch == '\n' {
                line_starts.push(index + 1);
            }
        }
        let mut file_entries = Vec::new();
        for symbol in document_symbols(&text, "rust") {
            collect_symbol(&symbol, path, &line_starts, &mut file_entries);
        }
        entries.extend(file_entries.iter().cloned());
        let persistable = stamp.modified_ns.is_some();
        let mut guard = cache.lock().unwrap_or_else(PoisonError::into_inner);
        guard.files.insert(
            path.clone(),
            CachedSymbolFile {
                stamp,
                entries: file_entries,
            },
        );
        if persistable {
            guard.dirty = true;
        }
    }
    {
        let mut guard = cache.lock().unwrap_or_else(PoisonError::into_inner);
        let before = guard.files.len();
        guard.files.retain(|path, _| seen.contains(path));
        if guard.files.len() != before {
            guard.dirty = true;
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
    persist_disk_cache(cache);
    Ok(IndexBuildResult {
        entries,
        elapsed_ms: started.elapsed().as_millis(),
        cache_hits,
        cache_misses,
    })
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
        utf16_column: None,
        needs_resolve: false,
        lsp_index: None,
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

    fn wait_for_index(state: &mut WorkspaceSymbolsState) {
        let deadline = Instant::now() + std::time::Duration::from_secs(3);
        while state.loading && Instant::now() < deadline {
            state.poll();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!state.loading, "workspace symbol index timed out");
    }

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
                utf16_column: None,
                needs_resolve: false,
                lsp_index: None,
            },
            WorkspaceSymbolEntry {
                name: "build".into(),
                kind: SymbolKind::Function,
                path: root.join("src/a.rs"),
                offset: 0,
                line: 0,
                utf16_column: None,
                needs_resolve: false,
                lsp_index: None,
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

    #[test]
    fn file_cache_reuses_unchanged_and_reindexes_modified_files() {
        let root = std::env::temp_dir().join(format!(
            "rc-ws-symbols-cache-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("lib.rs");
        std::fs::write(&file, "pub struct Alpha;\n").unwrap();

        let mut state = WorkspaceSymbolsState::default();
        state.start(vec![file.clone()]);
        wait_for_index(&mut state);
        assert_eq!(state.cache_hits, 0);
        assert_eq!(state.cache_misses, 1);
        assert!(state.entries.iter().any(|entry| entry.name == "Alpha"));

        // Opening the picker again with an unchanged file avoids re-reading and
        // reparsing it, while still rebuilding the palette entry list.
        state.start(vec![file.clone()]);
        wait_for_index(&mut state);
        assert_eq!(state.cache_hits, 1);
        assert_eq!(state.cache_misses, 0);
        assert!(state.entries.iter().any(|entry| entry.name == "Alpha"));

        // A changed size/mtime invalidates only that file's cached symbols.
        std::fs::write(&file, "pub struct Alpha;\npub struct Beta;\n").unwrap();
        state.start(vec![file.clone()]);
        wait_for_index(&mut state);
        assert_eq!(state.cache_hits, 0);
        assert_eq!(state.cache_misses, 1);
        assert!(state.entries.iter().any(|entry| entry.name == "Beta"));

        // Files no longer present in the workspace are pruned from the cache.
        state.start(Vec::new());
        wait_for_index(&mut state);
        assert!(state.entries.is_empty());
        assert!(state
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .files
            .is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn disk_cache_survives_state_restart_and_recovers_from_corruption() {
        let root = std::env::temp_dir().join(format!(
            "rc-ws-symbols-disk-cache-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("lib.rs");
        std::fs::write(&file, "pub struct Alpha;\n").unwrap();
        let workspace_key = root.join("workspace.code-workspace");
        let cache_path = root.join("cache/symbols.json");

        let mut first = WorkspaceSymbolsState::default();
        first.configure_disk_cache(&workspace_key, Some(cache_path.clone()));
        first.start(vec![file.clone()]);
        wait_for_index(&mut first);
        assert_eq!(first.cache_hits, 0);
        assert_eq!(first.cache_misses, 1);
        assert!(first.entries.iter().any(|entry| entry.name == "Alpha"));
        assert!(cache_path.is_file(), "disk cache should be written");

        // A fresh state loads the valid file cache by (size, mtime) and avoids
        // re-reading the Rust file entirely.
        let mut second = WorkspaceSymbolsState::default();
        second.configure_disk_cache(&workspace_key, Some(cache_path.clone()));
        second.start(vec![file.clone()]);
        wait_for_index(&mut second);
        assert_eq!(second.cache_hits, 1);
        assert_eq!(second.cache_misses, 0);
        assert!(second.entries.iter().any(|entry| entry.name == "Alpha"));

        // A changed file invalidates its persisted entry and rewrites the cache.
        std::fs::write(&file, "pub struct Alpha;\npub struct Beta;\n").unwrap();
        let mut third = WorkspaceSymbolsState::default();
        third.configure_disk_cache(&workspace_key, Some(cache_path.clone()));
        third.start(vec![file.clone()]);
        wait_for_index(&mut third);
        assert_eq!(third.cache_hits, 0);
        assert_eq!(third.cache_misses, 1);
        assert!(third.entries.iter().any(|entry| entry.name == "Beta"));

        // Corrupt cache JSON is ignored, the index still succeeds and the next
        // save repairs the cache file.
        std::fs::write(&cache_path, "{ not valid json").unwrap();
        let mut fourth = WorkspaceSymbolsState::default();
        fourth.configure_disk_cache(&workspace_key, Some(cache_path.clone()));
        fourth.start(vec![file.clone()]);
        wait_for_index(&mut fourth);
        assert_eq!(fourth.cache_hits, 0);
        assert_eq!(fourth.cache_misses, 1);
        assert!(fourth.entries.iter().any(|entry| entry.name == "Beta"));
        let repaired: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&cache_path).unwrap()).unwrap();
        assert_eq!(repaired["version"], 1);

        // A different workspace key never reuses another workspace's disk cache.
        let other_key = root.join("other.code-workspace");
        let other_cache = root.join("cache/other.json");
        let mut isolated = WorkspaceSymbolsState::default();
        isolated.configure_disk_cache(&other_key, Some(other_cache));
        isolated.start(vec![file]);
        wait_for_index(&mut isolated);
        assert_eq!(isolated.cache_hits, 0);
        assert_eq!(isolated.cache_misses, 1);
        assert!(isolated.entries.iter().any(|entry| entry.name == "Beta"));

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn lsp_results_merge_with_local_index_and_ignore_stale_queries() {
        let root = PathBuf::from("repo");
        let alpha_path = root.join("src/alpha.rs");
        let beta_path = root.join("src/beta.rs");
        let mut state = WorkspaceSymbolsState {
            local_entries: vec![WorkspaceSymbolEntry {
                name: "Alpha".into(),
                kind: SymbolKind::Struct,
                path: alpha_path.clone(),
                offset: 4,
                line: 0,
                utf16_column: None,
                needs_resolve: false,
                lsp_index: None,
            }],
            ..Default::default()
        };
        state.rebuild_entries();

        state.schedule_lsp_query("alpha");
        assert!(state.lsp_loading);
        assert!(state.needs_repaint());
        state.lsp_query_due = Some(Instant::now());
        assert_eq!(
            state.take_lsp_query_due(Instant::now()),
            Some("alpha".into())
        );
        let applied = state.apply_lsp_results(
            "alpha",
            vec![
                WorkspaceSymbolEntry {
                    name: "Alpha".into(),
                    kind: SymbolKind::Struct,
                    path: alpha_path,
                    offset: 0,
                    line: 0,
                    utf16_column: Some(4),
                    needs_resolve: false,
                    lsp_index: None,
                },
                WorkspaceSymbolEntry {
                    name: "Beta".into(),
                    kind: SymbolKind::Function,
                    path: beta_path.clone(),
                    offset: 0,
                    line: 2,
                    utf16_column: Some(7),
                    needs_resolve: false,
                    lsp_index: None,
                },
            ],
            None,
        );
        assert!(applied);
        assert!(!state.lsp_loading);
        assert!(!state.needs_repaint());
        assert_eq!(
            state
                .entries
                .iter()
                .filter(|entry| entry.name == "Alpha")
                .count(),
            1
        );
        assert_eq!(
            state
                .entries
                .iter()
                .filter(|entry| entry.name == "Beta")
                .count(),
            1
        );
        assert!(state
            .entries
            .iter()
            .any(|entry| entry.utf16_column == Some(7)));

        assert!(!state.apply_lsp_results(
            "old-query",
            vec![WorkspaceSymbolEntry {
                name: "Stale".into(),
                kind: SymbolKind::Function,
                path: beta_path,
                offset: 0,
                line: 0,
                utf16_column: Some(0),
                needs_resolve: false,
                lsp_index: None,
            }],
            None,
        ));
        assert!(state.entries.iter().all(|entry| entry.name != "Stale"));

        state.schedule_lsp_query("beta");
        assert!(state.lsp_entries.is_empty());
        assert!(state.lsp_loading);
        assert!(state.entries.iter().all(|entry| entry.name != "Beta"));
        assert!(state.entries.iter().any(|entry| entry.name == "Alpha"));
    }

    #[test]
    fn resolved_lsp_entry_updates_table_and_rebuilds_merged_entries() {
        let path = PathBuf::from("deferred.rs");
        let unresolved = WorkspaceSymbolEntry {
            name: "deferred".into(),
            kind: SymbolKind::Function,
            path: path.clone(),
            offset: 0,
            line: 0,
            utf16_column: Some(0),
            needs_resolve: true,
            lsp_index: Some(0),
        };
        let mut state = WorkspaceSymbolsState {
            lsp_query: Some("deferred".into()),
            lsp_entries: vec![unresolved],
            ..Default::default()
        };
        state.rebuild_entries();
        assert!(state.entries[0].needs_resolve);
        assert!(state.begin_resolve(0));
        assert!(
            !state.begin_resolve(0),
            "duplicate resolve request is suppressed"
        );
        let resolved = WorkspaceSymbolEntry {
            name: "deferred".into(),
            kind: SymbolKind::Function,
            path,
            offset: 0,
            line: 9,
            utf16_column: Some(4),
            needs_resolve: false,
            lsp_index: Some(0),
        };
        assert!(state.apply_resolved_entry("deferred", 0, resolved.clone()));
        assert_eq!(state.lsp_entries[0], resolved);
        assert!(!state.entries[0].needs_resolve);
        assert_eq!(state.entries[0].line, 9);
        assert!(state.resolving.is_none());
        assert!(!state.apply_resolved_entry("other-query", 0, resolved));
    }
}
