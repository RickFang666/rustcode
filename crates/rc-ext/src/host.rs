//! 扩展宿主：发现扩展、注册贡献命令、隔离执行并收集日志。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::activation::{manifest_matches, ActivationTrigger};
use crate::builtin_languages::builtin_language_configuration;
use crate::command::{CommandHandler, CommandRegistry, CommandSource};
use crate::language_config::{
    load_language_configuration_in_dir, merge_language_configurations,
    LanguageConfigurationContribution,
};
use crate::manifest::{
    ConfigurationPropertyContribution, ExtensionManifest, KeybindingContribution,
    LanguageContribution,
};
use crate::snippets::{
    load_snippet_file_in_dir, ExtensionSnippet, SnippetTemplate, MAX_SNIPPETS_PER_QUERY,
};
#[cfg(feature = "wasm")]
use crate::wasm::WasmProgram;
use crate::ExtensionError;

/// Maximum number of characters from the first document line inspected by
/// extension `firstLine` regexes.
const MAX_FIRST_LINE_CHARS: usize = 4_096;

/// Monotonic identifier for host configuration revisions. Every new host and
/// every loaded extension receives a fresh revision so UI-side caches never
/// survive a host replacement or contribution update.
static NEXT_EXTENSION_HOST_REVISION: AtomicU64 = AtomicU64::new(1);

fn next_extension_host_revision() -> u64 {
    NEXT_EXTENSION_HOST_REVISION.fetch_add(1, Ordering::Relaxed)
}

/// Look up a setting by flat dotted key first, then by nested object path.
pub(crate) fn lookup_configuration_value<'a>(root: &'a Value, key: &str) -> Option<&'a Value> {
    if let Some(value) = root.get(key) {
        return Some(value);
    }
    let mut current = root;
    for segment in key.split('.') {
        current = current.get(segment)?;
    }
    Some(current)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StatusBarAlignment {
    Left,
    Right,
}

/// Status bar item published by an extension command in the current session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatusBarItem {
    pub extension: String,
    pub id: String,
    pub text: String,
    pub tooltip: Option<String>,
    pub command: Option<String>,
    pub args: Option<Value>,
    pub alignment: StatusBarAlignment,
    pub priority: i32,
}

/// 扩展通过 `rustcode.log` 输出的一条日志。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WasmLog {
    pub extension: String,
    /// 0 = error，1 = warning，2 = info，3 = debug。
    pub level: i32,
    pub message: String,
}

impl WasmLog {
    pub fn level_label(&self) -> &'static str {
        match self.level {
            0 => "error",
            1 => "warn",
            2 => "info",
            3 => "debug",
            _ => "log",
        }
    }
}

/// 一个已加载的扩展。
#[derive(Debug, Clone)]
pub struct LoadedExtension {
    pub manifest: ExtensionManifest,
    /// 扩展目录。
    pub dir: PathBuf,
    /// 是否加载了清单声明的 WASM 入口。
    pub has_wasm: bool,
}

/// 扩展目录扫描中的单项失败。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionLoadFailure {
    pub dir: PathBuf,
    pub message: String,
}

/// 一次扩展目录扫描的汇总。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExtensionLoadReport {
    pub loaded: usize,
    pub failures: Vec<ExtensionLoadFailure>,
}

/// One resolved menu item contributed by an extension.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuContribution {
    pub extension: String,
    pub command: String,
    pub title: String,
    pub when_expr: Option<String>,
    pub group: Option<String>,
}

/// One completed extension command, including only the logs produced by that call.
#[derive(Debug, Clone, PartialEq)]
pub struct ExtensionCommandOutcome {
    pub extension: String,
    pub display_name: String,
    pub result: Result<Value, String>,
    pub logs: Vec<WasmLog>,
    pub cancelled: bool,
}

/// Non-blocking status of a background extension command.
#[derive(Debug, Clone, PartialEq)]
pub enum ExtensionCommandPoll {
    Pending,
    Finished(ExtensionCommandOutcome),
    Disconnected,
}

/// Handle to a background extension command. Local mode uses cooperative
/// cancellation plus WASM fuel; process-isolated mode hard-terminates the
/// worker (with automatic restart on the next request) and reports cancellation.
pub struct ExtensionCommandExecution {
    receiver: Receiver<ExtensionCommandOutcome>,
    cancel: Arc<AtomicBool>,
    cancel_hook: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl ExtensionCommandExecution {
    pub fn request_cancel(&self) {
        if !self.cancel.swap(true, Ordering::AcqRel) {
            if let Some(hook) = &self.cancel_hook {
                hook();
            }
        }
    }

    pub fn is_cancel_requested(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    pub fn poll(&self) -> ExtensionCommandPoll {
        match self.receiver.try_recv() {
            Ok(outcome) => ExtensionCommandPoll::Finished(outcome),
            Err(TryRecvError::Empty) => ExtensionCommandPoll::Pending,
            Err(TryRecvError::Disconnected) => ExtensionCommandPoll::Disconnected,
        }
    }

    /// Wait for the worker to finish (intended for tests and blocking callers).
    pub fn wait(self) -> Result<ExtensionCommandOutcome, String> {
        self.receiver
            .recv()
            .map_err(|_| "extension command worker disconnected".to_string())
    }
}

/// 扩展宿主。
pub struct ExtensionHost {
    registry: CommandRegistry,
    extensions: Vec<LoadedExtension>,
    logs: Arc<Mutex<Vec<WasmLog>>>,
    /// Serializes foreground and background command dispatch so one
    /// extension instance and its log capture cannot interleave.
    execution_lock: Arc<Mutex<()>>,
    /// Effective merged settings (`Settings.extra`) shared with every WASM
    /// instance for the read-only `rustcode.config_get` import.
    configuration: Arc<Mutex<Value>>,
    /// Session-scoped status bar items keyed by (extension, id).
    status_bar: Arc<Mutex<BTreeMap<(String, String), StatusBarItem>>>,
    /// 已触发激活事件的扩展名（同一次运行内保持激活）。
    activated: BTreeSet<String>,
    /// Lazily parsed snippet files keyed by lexically joined extension path.
    snippet_cache: Mutex<BTreeMap<PathBuf, Arc<Vec<SnippetTemplate>>>>,
    /// Compiled extension `firstLine` regexes (None caches invalid patterns).
    first_line_patterns: Mutex<BTreeMap<String, Option<Regex>>>,
    /// Parsed extension language-configuration files keyed by joined path.
    language_configuration_cache:
        Mutex<BTreeMap<PathBuf, Option<Arc<LanguageConfigurationContribution>>>>,
    /// Winning `(extension dir, relative config path)` for each language id;
    /// `None` caches a miss so typing does not rescan manifests.
    language_configuration_winners: Mutex<BTreeMap<String, Option<(PathBuf, String)>>>,
    /// Built-in configuration overlaid with the winning extension contribution.
    /// Misses are cached too so hot editor paths never re-run manifest scans.
    resolved_language_configuration_cache:
        Mutex<BTreeMap<String, Option<Arc<LanguageConfigurationContribution>>>>,
    /// Changes whenever this host is created or an extension is loaded.
    revision: u64,
    startup_finished: bool,
    /// 持久状态目录；未设置时扩展状态仅在当前宿主进程内共享。
    state_dir: Option<PathBuf>,
    /// Optional out-of-process WASM execution backend. Manifest/language
    /// metadata stays local for fast UI reads; guest commands run in a child.
    #[cfg(feature = "wasm")]
    process_host: Option<crate::process_host::ExtensionProcessClient>,
}

impl Default for ExtensionHost {
    fn default() -> Self {
        Self::new()
    }
}

impl ExtensionHost {
    pub fn new() -> Self {
        Self {
            registry: CommandRegistry::new(),
            extensions: Vec::new(),
            logs: Arc::new(Mutex::new(Vec::new())),
            execution_lock: Arc::new(Mutex::new(())),
            configuration: Arc::new(Mutex::new(Value::Object(Default::default()))),
            status_bar: Arc::new(Mutex::new(BTreeMap::new())),
            activated: BTreeSet::new(),
            snippet_cache: Mutex::new(BTreeMap::new()),
            first_line_patterns: Mutex::new(BTreeMap::new()),
            language_configuration_cache: Mutex::new(BTreeMap::new()),
            language_configuration_winners: Mutex::new(BTreeMap::new()),
            resolved_language_configuration_cache: Mutex::new(BTreeMap::new()),
            revision: next_extension_host_revision(),
            startup_finished: false,
            state_dir: None,
            #[cfg(feature = "wasm")]
            process_host: None,
        }
    }

    /// Enable out-of-process WASM execution using the given executable (which
    /// must support the hidden `extension-host` subcommand). The child starts
    /// lazily on the first command request.
    #[cfg(feature = "wasm")]
    pub fn enable_process_host(
        &mut self,
        executable: &Path,
        args: &[String],
        workspace_root: &Path,
        extension_dirs: Vec<PathBuf>,
        current_version: &str,
    ) -> Result<(), ExtensionError> {
        self.enable_process_host_with_timeout(
            executable,
            args,
            workspace_root,
            extension_dirs,
            current_version,
            crate::process_host::default_request_timeout(),
        )
    }

    /// Same as [`Self::enable_process_host`] with an explicit wall-clock
    /// timeout for each command request.
    #[cfg(feature = "wasm")]
    pub fn enable_process_host_with_timeout(
        &mut self,
        executable: &Path,
        args: &[String],
        workspace_root: &Path,
        extension_dirs: Vec<PathBuf>,
        current_version: &str,
        timeout: std::time::Duration,
    ) -> Result<(), ExtensionError> {
        let configuration = self
            .configuration
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let init = crate::process_host::ExtensionHostInit {
            workspace_root: workspace_root.to_path_buf(),
            extension_dirs,
            state_dir: self.state_dir.clone(),
            configuration,
            current_version: current_version.to_string(),
        };
        self.process_host = Some(crate::process_host::ExtensionProcessClient::new(
            executable.to_path_buf(),
            args.to_vec(),
            init,
            timeout,
        ));
        Ok(())
    }

    /// Disable process isolation (used by tests and explicit local-only mode).
    #[cfg(feature = "wasm")]
    pub fn disable_process_host(&mut self) {
        if let Some(process) = self.process_host.take() {
            process.shutdown();
        }
    }

    #[cfg(feature = "wasm")]
    pub fn uses_process_host(&self) -> bool {
        self.process_host.is_some()
    }

    #[cfg(feature = "wasm")]
    pub fn process_host_pid(&self) -> Option<u32> {
        self.process_host
            .as_ref()
            .and_then(|process| process.process_id())
    }

    /// 从目录加载扩展，工作区根目录默认取扩展目录的父目录。
    pub fn load_dir(
        &mut self,
        dir: &Path,
        current_version: &str,
    ) -> Result<&LoadedExtension, ExtensionError> {
        let workspace = dir.parent().unwrap_or_else(|| Path::new("."));
        self.load_dir_for_workspace(dir, workspace, current_version)
    }

    /// 从目录加载扩展，并把 `workspace_root` 作为 `fs.read` 的唯一可见根目录。
    pub fn load_dir_for_workspace(
        &mut self,
        dir: &Path,
        _workspace_root: &Path,
        current_version: &str,
    ) -> Result<&LoadedExtension, ExtensionError> {
        let manifest = ExtensionManifest::load(dir)?;
        manifest.check_compatibility(current_version)?;

        #[cfg(feature = "wasm")]
        let program = WasmProgram::load(
            dir,
            _workspace_root,
            &manifest,
            Arc::clone(&self.logs),
            self.state_dir.clone(),
            Arc::clone(&self.configuration),
            Arc::clone(&self.status_bar),
        )?;

        #[cfg(not(feature = "wasm"))]
        let program = {
            if manifest.main.is_some() {
                return Err(ExtensionError::Invalid(format!(
                    "extension `{}` declares a WASM `main`, but rc-ext was built without the `wasm` feature",
                    manifest.name
                )));
            }
            None::<()>
        };

        let has_wasm = program.is_some();
        let entry = LoadedExtension {
            manifest: manifest.clone(),
            dir: dir.to_path_buf(),
            has_wasm,
        };

        for contribution in manifest.command_contributions() {
            let title = contribution.display_title();
            let id = contribution.command;
            let source = CommandSource::Extension(manifest.name.clone());

            #[cfg(feature = "wasm")]
            if let Some(program) = program.clone() {
                let command_id = id.clone();
                self.registry.register(id, title, source, move |args| {
                    program.dispatch(&command_id, args)
                });
                continue;
            }

            #[cfg(not(feature = "wasm"))]
            let _ = &program;

            let missing_id = id.clone();
            self.registry.register(id, title, source, move |_| {
                Err(format!(
                    "extension command `{missing_id}` has no WASM implementation (manifest has no `main`)"
                ))
            });
        }

        self.extensions.push(entry);
        self.revision = next_extension_host_revision();
        self.language_configuration_winners
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.language_configuration_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.resolved_language_configuration_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        Ok(self.extensions.last().expect("just pushed"))
    }

    /// 扫描 `<extensions_dir>/<extension>/package.json`，跳过隐藏目录。
    pub fn load_extensions_dir(
        &mut self,
        extensions_dir: &Path,
        workspace_root: &Path,
        current_version: &str,
    ) -> ExtensionLoadReport {
        let entries = match fs::read_dir(extensions_dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return ExtensionLoadReport::default()
            }
            Err(error) => {
                return ExtensionLoadReport {
                    loaded: 0,
                    failures: vec![ExtensionLoadFailure {
                        dir: extensions_dir.to_path_buf(),
                        message: format!("failed to read extension directory: {error}"),
                    }],
                }
            }
        };

        let mut dirs: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
            .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
            .map(|entry| entry.path())
            .filter(|dir| dir.join("package.json").is_file())
            .collect();
        dirs.sort();

        let mut report = ExtensionLoadReport::default();
        for dir in dirs {
            match self.load_dir_for_workspace(&dir, workspace_root, current_version) {
                Ok(_) => report.loaded += 1,
                Err(error) => report.failures.push(ExtensionLoadFailure {
                    dir,
                    message: error.to_string(),
                }),
            }
        }
        report
    }

    /// 命令注册表。
    pub fn registry(&self) -> &CommandRegistry {
        &self.registry
    }

    /// 已加载的扩展。
    pub fn extensions(&self) -> &[LoadedExtension] {
        &self.extensions
    }

    /// 扩展贡献的命令 `(id, display_title)`，用于合并进命令面板。
    pub fn palette_commands(&self) -> Vec<(String, String)> {
        let mut commands = BTreeMap::new();
        for extension in &self.extensions {
            for contribution in extension.manifest.command_contributions() {
                commands.insert(contribution.command.clone(), contribution.display_title());
            }
        }
        commands.into_iter().collect()
    }

    /// Resolve an extension-contributed language id for a path. Exact filename
    /// contributions win; otherwise the longest matching extension suffix wins
    /// (for example `.tar.gz` over `.gz`), with later-loaded extensions and
    /// later language entries breaking ties.
    pub fn language_id_for_path(&self, path: &Path) -> Option<String> {
        let filename = path.file_name().and_then(|name| name.to_str())?;
        for extension in self.extensions.iter().rev() {
            let languages = extension.manifest.language_contributions();
            if let Some(language) = languages
                .iter()
                .rev()
                .find(|language| language.matches_filename(filename))
            {
                return Some(language.id.clone());
            }
        }
        let mut best: Option<(usize, String)> = None;
        for extension in &self.extensions {
            for language in extension.manifest.language_contributions() {
                let Some(len) = language.matching_extension_len(filename) else {
                    continue;
                };
                if best.as_ref().is_some_and(|(best_len, _)| len < *best_len) {
                    continue;
                }
                best = Some((len, language.id));
            }
        }
        best.map(|(_, id)| id)
    }

    /// Resolve an extension language from the first document line. This is a
    /// lowest-priority fallback after filename/extension associations in the
    /// workbench. Patterns are implicitly anchored with `^` unless already
    /// anchored, matching VS Code; a leading UTF-8 BOM and only the first 4,096
    /// characters are inspected.
    pub fn language_id_for_first_line(&self, first_line: &str) -> Option<String> {
        let first_line = first_line.strip_prefix('\u{feff}').unwrap_or(first_line);
        if first_line.is_empty() {
            return None;
        }
        let sample = match first_line.char_indices().nth(MAX_FIRST_LINE_CHARS) {
            Some((index, _)) => &first_line[..index],
            None => first_line,
        };
        for extension in self.extensions.iter().rev() {
            let languages = extension.manifest.language_contributions();
            for language in languages.iter().rev() {
                let Some(pattern) = language.first_line.as_deref() else {
                    continue;
                };
                if self.first_line_pattern_matches(pattern, sample) {
                    return Some(language.id.clone());
                }
            }
        }
        None
    }

    /// Combined association lookup: filename/extension wins over first-line
    /// matching, mirroring VS Code's association priority.
    pub fn language_id_for_path_and_first_line(
        &self,
        path: &Path,
        first_line: Option<&str>,
    ) -> Option<String> {
        self.language_id_for_path(path)
            .or_else(|| first_line.and_then(|line| self.language_id_for_first_line(line)))
    }

    fn first_line_pattern_matches(&self, pattern: &str, first_line: &str) -> bool {
        let normalized = if pattern.starts_with('^') {
            pattern.to_string()
        } else {
            format!("^{pattern}")
        };
        let mut cache = self
            .first_line_patterns
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !cache.contains_key(&normalized) {
            let compiled = Regex::new(&normalized).ok();
            cache.insert(normalized.clone(), compiled);
        }
        cache
            .get(&normalized)
            .and_then(Option::as_ref)
            .is_some_and(|regex| regex.is_match(first_line))
    }

    /// Monotonic revision for UI-side caches keyed by extension state.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Load the consumed subset of an extension language-configuration file.
    ///
    /// Results are parsed lazily and cached as shared `Arc`s; the winning
    /// contribution for each language id is resolved once (including misses and
    /// unsafe/missing file fall-through). Later lookups avoid scanning every
    /// extension manifest and avoid cloning compiled patterns while typing.
    pub fn language_configuration_arc(
        &self,
        language_id: &str,
    ) -> Option<Arc<LanguageConfigurationContribution>> {
        let language_id = language_id.trim();
        if language_id.is_empty() || self.extensions.is_empty() {
            return None;
        }
        let cached = {
            let winners = self
                .language_configuration_winners
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            winners.get(language_id).cloned()
        };
        if let Some(winner) = cached {
            return match winner {
                Some((extension_dir, relative_path)) => {
                    self.cached_language_configuration(&extension_dir, &relative_path)
                }
                None => None,
            };
        }

        let mut winner = None;
        let mut loaded = None;
        'scan: for extension in self.extensions.iter().rev() {
            for language in extension.manifest.language_contributions().iter().rev() {
                if language.id != language_id {
                    continue;
                }
                let Some(path) = language.configuration.as_deref() else {
                    continue;
                };
                if let Some(config) = self.cached_language_configuration(&extension.dir, path) {
                    winner = Some((extension.dir.clone(), path.to_string()));
                    loaded = Some(config);
                    break 'scan;
                }
            }
        }
        self.language_configuration_winners
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(language_id.to_string(), winner);
        loaded
    }

    /// Effective language configuration for editor hot paths.
    ///
    /// The built-in defaults are used as the base and the winning extension
    /// contribution is overlaid onto them with VS Code's top-level field
    /// replacement semantics. Both built-in and extension `Arc`s are already
    /// cached; this final merge is cached per language until the host revision
    /// changes. A built-in-only result reuses the static `Arc` directly.
    pub fn resolved_language_configuration_arc(
        &self,
        language_id: &str,
    ) -> Option<Arc<LanguageConfigurationContribution>> {
        let language_id = language_id.trim();
        if language_id.is_empty() {
            return None;
        }
        {
            let cache = self
                .resolved_language_configuration_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(cached) = cache.get(language_id) {
                return cached.clone();
            }
        }
        let builtin = builtin_language_configuration(language_id);
        let contributed = self.language_configuration_arc(language_id);
        let resolved = match (builtin, contributed) {
            (Some(base), Some(overlay)) => {
                Some(Arc::new(merge_language_configurations(&base, &overlay)))
            }
            (Some(base), None) => Some(base),
            (None, Some(overlay)) => Some(overlay),
            (None, None) => None,
        };
        self.resolved_language_configuration_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(language_id.to_string(), resolved.clone());
        resolved
    }

    /// Clone-friendly effective configuration lookup retained for callers that
    /// need an owned value; hot paths should prefer
    /// [`Self::resolved_language_configuration_arc`].
    pub fn resolved_language_configuration(
        &self,
        language_id: &str,
    ) -> Option<LanguageConfigurationContribution> {
        self.resolved_language_configuration_arc(language_id)
            .map(|configuration| (*configuration).clone())
    }

    fn cached_language_configuration(
        &self,
        extension_dir: &Path,
        relative_path: &str,
    ) -> Option<Arc<LanguageConfigurationContribution>> {
        let key = extension_dir.join(relative_path);
        {
            let cache = self
                .language_configuration_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(cached) = cache.get(&key) {
                return cached.clone();
            }
        }
        let loaded = load_language_configuration_in_dir(extension_dir, relative_path).map(Arc::new);
        let mut cache = self
            .language_configuration_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        cache.insert(key, loaded.clone());
        loaded
    }

    /// Clone-friendly configuration lookup retained for callers that need an
    /// owned value; hot editor paths should prefer [`Self::language_configuration_arc`].
    pub fn language_configuration(
        &self,
        language_id: &str,
    ) -> Option<LanguageConfigurationContribution> {
        self.language_configuration_arc(language_id)
            .map(|configuration| (*configuration).clone())
    }

    /// First alias for a contributed language id, or `None` when the id is not
    /// provided by a loaded extension.
    pub fn language_display_name(&self, id: &str) -> Option<String> {
        for extension in self.extensions.iter().rev() {
            let languages = extension.manifest.language_contributions();
            if let Some(language) = languages.iter().rev().find(|language| language.id == id) {
                return Some(language.display_name().to_string());
            }
        }
        None
    }

    /// All extension language contributions in load order (for tests/tools).
    pub fn language_contributions(&self) -> Vec<LanguageContribution> {
        self.extensions
            .iter()
            .flat_map(|extension| extension.manifest.language_contributions())
            .collect()
    }

    fn cached_extension_snippets(
        &self,
        extension_dir: &Path,
        relative_path: &str,
    ) -> Arc<Vec<SnippetTemplate>> {
        let key = extension_dir.join(relative_path);
        {
            let cache = self
                .snippet_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(hit) = cache.get(&key) {
                return Arc::clone(hit);
            }
        }
        let loaded = Arc::new(load_snippet_file_in_dir(extension_dir, relative_path));
        let mut cache = self
            .snippet_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Arc::clone(cache.entry(key).or_insert(loaded))
    }

    /// Return extension-contributed snippets applicable to one language id.
    /// Files are parsed lazily on first use and cached for this host instance.
    /// A fixed contribution language overrides per-snippet scopes; global
    /// `.code-snippets` files use their own `scope` field (empty = all).
    pub fn snippets_for_language(&self, language_id: &str) -> Vec<ExtensionSnippet> {
        let language_id = language_id.trim();
        if language_id.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for extension in &self.extensions {
            let source = extension
                .manifest
                .display_name
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .unwrap_or(&extension.manifest.name)
                .to_string();
            let mut seen = BTreeSet::new();
            for contribution in extension.manifest.snippet_contributions() {
                if let Some(fixed) = &contribution.language {
                    if fixed != language_id {
                        continue;
                    }
                }
                if !seen.insert((contribution.path.clone(), contribution.language.clone())) {
                    continue;
                }
                let templates = self.cached_extension_snippets(&extension.dir, &contribution.path);
                for template in templates.iter() {
                    if contribution.language.is_none() && !template.matches_language(language_id) {
                        continue;
                    }
                    out.push(ExtensionSnippet {
                        extension: extension.manifest.name.clone(),
                        source: source.clone(),
                        language: contribution.language.clone(),
                        scopes: template.scopes.clone(),
                        name: template.name.clone(),
                        prefix: template.prefix.clone(),
                        description: template.description.clone(),
                        body: template.body.clone(),
                    });
                    if out.len() >= MAX_SNIPPETS_PER_QUERY {
                        return out;
                    }
                }
            }
        }
        out
    }

    /// Replace the effective merged settings visible to extension `config_get`
    /// calls. Existing persistent WASM instances observe the update through
    /// their shared Arc without reinstantiation.
    pub fn set_configuration(&mut self, extra: Value) {
        let mut merged = if extra.is_object() {
            extra.clone()
        } else {
            Value::Object(serde_json::Map::new())
        };
        if let Some(map) = merged.as_object_mut() {
            for property in self.configuration_contributions() {
                if lookup_configuration_value(&extra, &property.key).is_none() {
                    map.insert(property.key, property.default);
                }
            }
        }
        *self
            .configuration
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = merged.clone();
        #[cfg(feature = "wasm")]
        if let Some(process) = &self.process_host {
            process.update_configuration(merged);
        }
    }

    /// Read one effective extension setting by flat dotted key or nested path.
    pub fn configuration_value(&self, key: &str) -> Option<Value> {
        let guard = self
            .configuration
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        lookup_configuration_value(&guard, key).cloned()
    }

    /// 已加载扩展贡献的设置属性；重复 key 由后加载扩展覆盖。
    pub fn configuration_contributions(&self) -> Vec<ConfigurationPropertyContribution> {
        let mut out: Vec<ConfigurationPropertyContribution> = Vec::new();
        for extension in &self.extensions {
            for property in extension.manifest.configuration_contributions() {
                if let Some(index) = out.iter().position(|existing| existing.key == property.key) {
                    out[index] = property;
                } else {
                    out.push(property);
                }
            }
        }
        out
    }

    /// All extension status bar items in the current session, sorted by
    /// alignment, descending priority, extension and id for stable rendering.
    pub fn status_bar_items(&self) -> Vec<StatusBarItem> {
        let mut items: Vec<StatusBarItem> = self
            .status_bar
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .cloned()
            .collect();
        items.sort_by(|a, b| {
            (a.alignment == StatusBarAlignment::Right)
                .cmp(&(b.alignment == StatusBarAlignment::Right))
                .then_with(|| b.priority.cmp(&a.priority))
                .then_with(|| a.extension.cmp(&b.extension))
                .then_with(|| a.id.cmp(&b.id))
        });
        items
    }

    /// 已加载扩展为指定菜单贡献的条目（保持扩展加载顺序，标题为命令面板展示标题）。
    pub fn menu_contributions(&self, menu_id: &str) -> Vec<MenuContribution> {
        let mut out = Vec::new();
        for extension in &self.extensions {
            for entry in extension.manifest.menu_contributions(menu_id) {
                let title = extension
                    .manifest
                    .command_display_title(&entry.command)
                    .unwrap_or_else(|| entry.command.clone());
                out.push(MenuContribution {
                    extension: extension.manifest.name.clone(),
                    command: entry.command,
                    title,
                    when_expr: entry.when_expr,
                    group: entry.group,
                });
            }
        }
        out
    }

    /// 已加载扩展贡献的默认快捷键（按当前平台解析，保持加载顺序）。
    pub fn keybinding_contributions(&self) -> Vec<KeybindingContribution> {
        self.extensions
            .iter()
            .flat_map(|extension| extension.manifest.keybinding_contributions())
            .collect()
    }

    /// 扩展贡献的命名 problem pattern `(extension name, raw contribution)`。
    pub fn problem_pattern_contributions(&self) -> Vec<(String, Value)> {
        let mut contributions = Vec::new();
        for extension in &self.extensions {
            for value in extension.manifest.problem_pattern_contributions() {
                contributions.push((extension.manifest.name.clone(), value.clone()));
            }
        }
        contributions
    }

    /// 扩展贡献的命名 problem matcher `(extension name, raw contribution)`。
    pub fn problem_matcher_contributions(&self) -> Vec<(String, Value)> {
        let mut contributions = Vec::new();
        for extension in &self.extensions {
            for value in extension.manifest.problem_matcher_contributions() {
                contributions.push((extension.manifest.name.clone(), value.clone()));
            }
        }
        contributions
    }

    /// 查找贡献指定命令的扩展。
    pub fn extension_for_command(&self, id: &str) -> Option<&LoadedExtension> {
        self.extensions
            .iter()
            .rev()
            .find(|extension| extension.manifest.has_command(id))
    }

    /// 取出并清空尚未消费的扩展日志。
    pub fn drain_logs(&self) -> Vec<WasmLog> {
        let mut logs = self.logs.lock().unwrap_or_else(PoisonError::into_inner);
        std::mem::take(&mut *logs)
    }

    /// 扩展是否已由某个激活事件（或显式调用）激活。
    /// 设置扩展持久状态的目录（通常是用户配置目录下的 `extension-state`）。
    pub fn set_state_dir(&mut self, dir: impl Into<PathBuf>) {
        self.state_dir = Some(dir.into());
    }

    pub fn state_dir(&self) -> Option<&Path> {
        self.state_dir.as_deref()
    }

    pub fn is_activated(&self, extension_name: &str) -> bool {
        self.activated.contains(extension_name)
    }

    pub fn activated_extensions(&self) -> Vec<String> {
        self.activated.iter().cloned().collect()
    }

    /// 是否已触发过启动完成阶段（`activate_startup`）。
    pub fn is_startup_finished(&self) -> bool {
        self.startup_finished
    }

    /// 触发 `*` 与 `onStartupFinished` 激活事件，返回本次新激活的扩展名。
    pub fn activate_startup(&mut self) -> Vec<String> {
        self.startup_finished = true;
        self.activate_matching(|manifest| {
            manifest_matches(
                &manifest.activation_events,
                ActivationTrigger::StartupFinished,
            )
        })
    }

    /// 触发 `onLanguage:<id>` / `*` 激活事件，返回本次新激活的扩展名。
    pub fn activate_for_language(&mut self, language_id: &str) -> Vec<String> {
        let language = language_id.trim();
        if language.is_empty() {
            return Vec::new();
        }
        self.activate_matching(|manifest| {
            manifest_matches(
                &manifest.activation_events,
                ActivationTrigger::Language(language),
            )
        })
    }

    /// 触发 `onView:<id>` / `*` 激活事件，返回本次新激活的扩展名。
    pub fn activate_for_view(&mut self, view_id: &str) -> Vec<String> {
        let view_id = view_id.trim();
        if view_id.is_empty() {
            return Vec::new();
        }
        self.activate_matching(|manifest| {
            manifest_matches(
                &manifest.activation_events,
                ActivationTrigger::View(view_id),
            )
        })
    }

    /// 触发 `onDebug` / `onDebug:<type>` / `onDebugResolve:<type>` / `*`。
    pub fn activate_for_debug(&mut self, debug_type: &str) -> Vec<String> {
        let debug_type = debug_type.trim();
        if debug_type.is_empty() {
            return Vec::new();
        }
        self.activate_matching(|manifest| {
            manifest_matches(
                &manifest.activation_events,
                ActivationTrigger::Debug(debug_type),
            )
        })
    }

    /// 用相对工作区根的文件路径触发 `workspaceContains:<glob>` / `*` 激活事件。
    pub fn activate_for_workspace_files(&mut self, relative_files: &[PathBuf]) -> Vec<String> {
        if relative_files.is_empty() {
            return Vec::new();
        }
        self.activate_matching(|manifest| {
            relative_files.iter().any(|file| {
                let relative = file.to_string_lossy();
                manifest_matches(
                    &manifest.activation_events,
                    ActivationTrigger::WorkspaceFile(&relative),
                )
            })
        })
    }

    /// 显式激活指定扩展；未知扩展或已激活时返回 false。
    pub fn activate_extension(&mut self, extension_name: &str) -> bool {
        let Some(extension) = self
            .extensions
            .iter()
            .find(|extension| extension.manifest.name == extension_name)
        else {
            return false;
        };
        self.activated.insert(extension.manifest.name.clone())
    }

    fn activate_matching(&mut self, predicate: impl Fn(&ExtensionManifest) -> bool) -> Vec<String> {
        let mut newly = Vec::new();
        for extension in &self.extensions {
            let manifest = &extension.manifest;
            if self.activated.contains(&manifest.name) || !predicate(manifest) {
                continue;
            }
            self.activated.insert(manifest.name.clone());
            newly.push(manifest.name.clone());
        }
        newly
    }

    fn prepare_command_target(
        &mut self,
        id: &str,
    ) -> Result<(String, String, CommandHandler), ExtensionError> {
        let mut extension_name = String::new();
        let mut display_name = String::new();
        if let Some(index) = self
            .extensions
            .iter()
            .rposition(|extension| extension.manifest.has_command(id))
        {
            let manifest = &self.extensions[index].manifest;
            extension_name = manifest.name.clone();
            display_name = manifest
                .display_name
                .clone()
                .unwrap_or_else(|| manifest.name.clone());
            if !self.activated.contains(&extension_name) {
                let implicit = manifest.activation_events.is_empty();
                let command_event =
                    manifest_matches(&manifest.activation_events, ActivationTrigger::Command(id));
                if !implicit && !command_event {
                    return Err(ExtensionError::CommandFailed(format!(
                        "extension `{extension_name}` is not activated for `{id}` (activationEvents: {})",
                        manifest.activation_events.join(", ")
                    )));
                }
                self.activated.insert(extension_name.clone());
            }
        }
        let handler = self
            .registry
            .handler(id)
            .ok_or_else(|| ExtensionError::UnknownCommand(id.to_string()))?;
        Ok((extension_name, display_name, handler))
    }

    fn take_pending_logs(logs: &Arc<Mutex<Vec<WasmLog>>>) -> Vec<WasmLog> {
        std::mem::take(&mut *logs.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn restore_pending_logs(logs: &Arc<Mutex<Vec<WasmLog>>>, pending: Vec<WasmLog>) {
        if !pending.is_empty() {
            *logs.lock().unwrap_or_else(PoisonError::into_inner) = pending;
        }
    }

    fn run_command_handler(handler: &CommandHandler, args: &Value) -> Result<Value, String> {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handler(args))) {
            Ok(result) => result,
            Err(_) => Err("extension command handler panicked".into()),
        }
    }

    #[cfg(feature = "wasm")]
    fn lookup_command_target(
        &self,
        id: &str,
    ) -> Result<(String, String, CommandHandler), ExtensionError> {
        let mut extension_name = String::new();
        let mut display_name = String::new();
        if let Some(extension) = self
            .extensions
            .iter()
            .rev()
            .find(|extension| extension.manifest.has_command(id))
        {
            extension_name = extension.manifest.name.clone();
            display_name = extension
                .manifest
                .display_name
                .clone()
                .unwrap_or_else(|| extension.manifest.name.clone());
        }
        let handler = self
            .registry
            .handler(id)
            .ok_or_else(|| ExtensionError::UnknownCommand(id.to_string()))?;
        Ok((extension_name, display_name, handler))
    }

    #[cfg(feature = "wasm")]
    fn apply_status_bar_snapshot(&self, items: &[StatusBarItem]) {
        apply_status_bar_snapshot(&self.status_bar, items);
    }

    /// Execute a command already validated/activated by the UI-side host.
    /// Used only by the trusted extension-host worker process, which must not
    /// re-apply activation events that are owned by the UI process.
    #[cfg(feature = "wasm")]
    pub(crate) fn execute_trusted_captured(
        &mut self,
        id: &str,
        args: Value,
    ) -> Result<ExtensionCommandOutcome, ExtensionError> {
        let (extension, display_name, handler) = self.lookup_command_target(id)?;
        let _guard = self
            .execution_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let pending = Self::take_pending_logs(&self.logs);
        let result = Self::run_command_handler(&handler, &args);
        let logs = Self::take_pending_logs(&self.logs);
        Self::restore_pending_logs(&self.logs, pending);
        Ok(ExtensionCommandOutcome {
            extension,
            display_name,
            result,
            logs,
            cancelled: false,
        })
    }

    /// 执行命令并返回该次调用产生的日志，不污染宿主待消费日志队列。
    /// 扩展命令需要其扩展已激活，或清单的 `activationEvents` 允许由本次命令
    /// 触发（`*`、`onCommand:<id>`、`onCommand:*`）；未声明任何激活事件的
    /// 旧式清单按 VSCode 规则隐式允许命令激活。
    pub fn execute_captured(
        &mut self,
        id: &str,
        args: Value,
    ) -> Result<ExtensionCommandOutcome, ExtensionError> {
        let (extension, display_name, handler) = self.prepare_command_target(id)?;
        let _guard = self
            .execution_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        #[cfg(feature = "wasm")]
        if let Some(process) = self.process_host.clone() {
            let remote = process
                .execute(id, args)
                .map_err(ExtensionError::CommandFailed)?;
            self.apply_status_bar_snapshot(&remote.status_bar);
            return Ok(ExtensionCommandOutcome {
                extension: if remote.extension.is_empty() {
                    extension
                } else {
                    remote.extension
                },
                display_name: if remote.display_name.is_empty() {
                    display_name
                } else {
                    remote.display_name
                },
                result: remote.result,
                logs: remote.logs,
                cancelled: remote.cancelled,
            });
        }
        let pending = Self::take_pending_logs(&self.logs);
        let result = Self::run_command_handler(&handler, &args);
        let logs = Self::take_pending_logs(&self.logs);
        Self::restore_pending_logs(&self.logs, pending);
        Ok(ExtensionCommandOutcome {
            extension,
            display_name,
            result,
            logs,
            cancelled: false,
        })
    }

    /// 在后台线程中执行扩展命令，返回可轮询/取消的执行句柄。多个后台与
    /// 前台命令共享执行锁，按开始顺序串行使用扩展实例且分别捕获日志。
    pub fn spawn_execute(
        &mut self,
        id: &str,
        args: Value,
    ) -> Result<ExtensionCommandExecution, ExtensionError> {
        let (extension, display_name, handler) = self.prepare_command_target(id)?;
        #[cfg(feature = "wasm")]
        if let Some(process) = self.process_host.clone() {
            let execution_lock = Arc::clone(&self.execution_lock);
            let status_bar = Arc::clone(&self.status_bar);
            let cancel = Arc::new(AtomicBool::new(false));
            let worker_cancel = Arc::clone(&cancel);
            let kill_process = process.clone();
            let worker_id = id.to_string();
            let (sender, receiver) = mpsc::channel();
            let spawned = std::thread::Builder::new()
                .name("rc-ext-process-command".into())
                .spawn(move || {
                    let _guard = execution_lock
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    let pre_cancelled = worker_cancel.load(Ordering::Acquire);
                    let (result, logs, extension, display_name, cancelled) = if pre_cancelled {
                        (
                            Err("extension command cancelled".into()),
                            Vec::new(),
                            extension,
                            display_name,
                            true,
                        )
                    } else {
                        match process.execute(&worker_id, args) {
                            Ok(remote) => {
                                apply_status_bar_snapshot(&status_bar, &remote.status_bar);
                                let cancelled =
                                    worker_cancel.load(Ordering::Acquire) || remote.cancelled;
                                let result = if cancelled {
                                    Err("extension command cancelled".into())
                                } else {
                                    remote.result
                                };
                                (
                                    result,
                                    remote.logs,
                                    if remote.extension.is_empty() {
                                        extension
                                    } else {
                                        remote.extension
                                    },
                                    if remote.display_name.is_empty() {
                                        display_name
                                    } else {
                                        remote.display_name
                                    },
                                    cancelled,
                                )
                            }
                            Err(error) => {
                                let cancelled = worker_cancel.load(Ordering::Acquire);
                                (
                                    Err(if cancelled {
                                        "extension command cancelled".into()
                                    } else {
                                        error
                                    }),
                                    Vec::new(),
                                    extension,
                                    display_name,
                                    cancelled,
                                )
                            }
                        }
                    };
                    let _ = sender.send(ExtensionCommandOutcome {
                        extension,
                        display_name,
                        result,
                        logs,
                        cancelled,
                    });
                });
            if let Err(error) = spawned {
                return Err(ExtensionError::CommandFailed(format!(
                    "failed to start extension host command worker: {error}"
                )));
            }
            return Ok(ExtensionCommandExecution {
                receiver,
                cancel,
                cancel_hook: Some(Arc::new(move || kill_process.kill())),
            });
        }
        let logs = Arc::clone(&self.logs);
        let execution_lock = Arc::clone(&self.execution_lock);
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let (sender, receiver) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("rc-ext-command".into())
            .spawn(move || {
                let _guard = execution_lock
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let pending = ExtensionHost::take_pending_logs(&logs);
                let mut cancelled = worker_cancel.load(Ordering::Acquire);
                let mut captured = Vec::new();
                let result = if cancelled {
                    Err("extension command cancelled".into())
                } else {
                    let value = ExtensionHost::run_command_handler(&handler, &args);
                    captured = ExtensionHost::take_pending_logs(&logs);
                    if worker_cancel.load(Ordering::Acquire) {
                        cancelled = true;
                        Err("extension command cancelled".into())
                    } else {
                        value
                    }
                };
                ExtensionHost::restore_pending_logs(&logs, pending);
                let _ = sender.send(ExtensionCommandOutcome {
                    extension,
                    display_name,
                    result,
                    logs: captured,
                    cancelled,
                });
            });
        if let Err(error) = spawned {
            return Err(ExtensionError::CommandFailed(format!(
                "failed to start extension command worker: {error}"
            )));
        }
        Ok(ExtensionCommandExecution {
            receiver,
            cancel,
            cancel_hook: None,
        })
    }

    /// 执行命令（内置或扩展贡献的）。扩展命令需要其扩展已激活，或清单的
    /// `activationEvents` 允许由本次命令触发（`*`、`onCommand:<id>`、`onCommand:*`）；
    /// 未声明任何激活事件的旧式清单按 VSCode 规则隐式允许命令激活。
    pub fn execute(&mut self, id: &str, args: Value) -> Result<Value, ExtensionError> {
        let ExtensionCommandOutcome { result, logs, .. } = self.execute_captured(id, args)?;
        if !logs.is_empty() {
            self.logs
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend(logs);
        }
        result.map_err(ExtensionError::CommandFailed)
    }
}

#[cfg(feature = "wasm")]
fn apply_status_bar_snapshot(
    target: &Arc<Mutex<BTreeMap<(String, String), StatusBarItem>>>,
    items: &[StatusBarItem],
) {
    let mut map = BTreeMap::new();
    for item in items {
        map.insert((item.extension.clone(), item.id.clone()), item.clone());
    }
    *target.lock().unwrap_or_else(PoisonError::into_inner) = map;
}

impl Drop for ExtensionHost {
    fn drop(&mut self) {
        #[cfg(feature = "wasm")]
        if let Some(process) = self.process_host.take() {
            process.shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::language_config::{AutoClosingConditions, AutoClosingPair};
    use crate::CharacterPair;
    use std::fs;

    fn temp_extension(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rc-ext-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("package.json"),
            r#"{
              "name": "demo",
              "version": "0.1.0",
              "engines": { "rustcode": "^0.1" },
              "contributes": { "commands": [{ "command": "demo.hello", "title": "Hello" }] }
            }"#,
        )
        .unwrap();
        dir
    }

    fn language_extension(name: &str, language_id: &str, configuration: &str) -> PathBuf {
        let dir = temp_extension(name);
        fs::write(
            dir.join("package.json"),
            format!(
                r#"{{
                  "name": "demo",
                  "version": "0.1.0",
                  "engines": {{ "rustcode": "^0.1" }},
                  "contributes": {{
                    "languages": [{{
                      "id": "{language_id}",
                      "configuration": "./language-configuration.json"
                    }}]
                  }}
                }}"#
            ),
        )
        .unwrap();
        fs::write(dir.join("language-configuration.json"), configuration).unwrap();
        dir
    }

    #[test]
    fn loads_extension_and_registers_commands() {
        let dir = temp_extension("load");
        let mut host = ExtensionHost::new();
        host.load_dir(&dir, "0.1.0").unwrap();

        assert_eq!(host.extensions().len(), 1);
        assert!(!host.extensions()[0].has_wasm);
        assert!(host.registry().contains("demo.hello"));
        assert!(host.execute("demo.hello", Value::Null).is_err());
        assert_eq!(
            host.palette_commands(),
            vec![("demo.hello".into(), "Hello".into())]
        );
        assert!(host.extension_for_command("demo.hello").is_some());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn activation_events_gate_extension_commands_and_lazy_activate_on_command() {
        let dir = temp_extension("activation-gating");
        fs::write(
            dir.join("package.json"),
            r#"{
              "name": "gated",
              "version": "0.1.0",
              "engines": { "rustcode": "^0.1" },
              "activationEvents": ["onCommand:gated.run"],
              "contributes": { "commands": [
                { "command": "gated.run", "title": "Run" },
                { "command": "gated.other", "title": "Other" }
              ] }
            }"#,
        )
        .unwrap();
        let mut host = ExtensionHost::new();
        host.load_dir(&dir, "0.1.0").unwrap();
        assert!(!host.is_activated("gated"));

        // The declared onCommand event lazily activates the extension so the
        // command reaches the registry (which reports the missing WASM entry).
        let error = host
            .execute("gated.run", Value::Null)
            .unwrap_err()
            .to_string();
        assert!(error.contains("no WASM implementation"), "{error}");
        assert!(host.is_activated("gated"));
        assert_eq!(host.activated_extensions(), vec!["gated".to_string()]);

        // Once activated, sibling commands pass the gate too.
        let error = host
            .execute("gated.other", Value::Null)
            .unwrap_err()
            .to_string();
        assert!(error.contains("no WASM implementation"), "{error}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn activation_gates_reject_commands_until_language_workspace_or_startup_events() {
        let triggers = temp_extension("activation-triggers");
        fs::write(
            triggers.join("package.json"),
            r#"{
              "name": "triggers",
              "version": "0.1.0",
              "engines": { "rustcode": "^0.1" },
              "activationEvents": ["onLanguage:rust", "workspaceContains:**/Cargo.toml"],
              "contributes": { "commands": [{ "command": "triggers.check", "title": "Check" }] }
            }"#,
        )
        .unwrap();
        let mut host = ExtensionHost::new();
        host.load_dir(&triggers, "0.1.0").unwrap();
        let error = host
            .execute("triggers.check", Value::Null)
            .unwrap_err()
            .to_string();
        assert!(error.contains("not activated"), "{error}");
        assert!(!host.is_activated("triggers"));
        assert!(host.activate_for_language("python").is_empty());
        assert!(host
            .activate_for_workspace_files(&[PathBuf::from("README.md")])
            .is_empty());
        assert_eq!(
            host.activate_for_workspace_files(&[PathBuf::from("crates/demo/Cargo.toml")]),
            vec!["triggers".to_string()]
        );
        assert!(host.is_activated("triggers"));
        let error = host
            .execute("triggers.check", Value::Null)
            .unwrap_err()
            .to_string();
        assert!(error.contains("no WASM implementation"), "{error}");

        let language = temp_extension("activation-language");
        fs::write(
            language.join("package.json"),
            r#"{
              "name": "lang",
              "version": "0.1.0",
              "engines": { "rustcode": "^0.1" },
              "activationEvents": ["onLanguage:rust"],
              "contributes": { "commands": [{ "command": "lang.check", "title": "Check" }] }
            }"#,
        )
        .unwrap();
        let startup = temp_extension("activation-startup");
        fs::write(
            startup.join("package.json"),
            r#"{
              "name": "startup",
              "version": "0.1.0",
              "engines": { "rustcode": "^0.1" },
              "activationEvents": ["onStartupFinished"],
              "contributes": { "commands": [{ "command": "startup.check", "title": "Check" }] }
            }"#,
        )
        .unwrap();
        let mut host = ExtensionHost::new();
        host.load_dir(&language, "0.1.0").unwrap();
        host.load_dir(&startup, "0.1.0").unwrap();
        assert!(!host.is_startup_finished());
        assert!(host
            .execute("startup.check", Value::Null)
            .unwrap_err()
            .to_string()
            .contains("not activated"));
        assert!(host
            .execute("lang.check", Value::Null)
            .unwrap_err()
            .to_string()
            .contains("not activated"));
        assert_eq!(host.activate_for_language("rust"), vec!["lang".to_string()]);
        assert!(host.is_activated("lang"));
        assert!(!host.is_activated("startup"));
        assert_eq!(host.activate_startup(), vec!["startup".to_string()]);
        assert!(host.is_startup_finished());
        for command in ["lang.check", "startup.check"] {
            let error = host.execute(command, Value::Null).unwrap_err().to_string();
            assert!(error.contains("no WASM implementation"), "{error}");
        }
        assert!(!host.activate_extension("missing"));
        let _ = fs::remove_dir_all(triggers);
        let _ = fs::remove_dir_all(language);
        let _ = fs::remove_dir_all(startup);
    }

    #[test]
    fn view_and_debug_activation_events_are_gated_and_case_insensitive_for_debug_types() {
        let root = temp_extension("activation-view-debug");
        for (folder, name, events) in [
            ("scm", "scm-view", r#"["onView:workbench.view.scm"]"#),
            ("any-debug", "any-debug", r#"["onDebug"]"#),
            ("py-debug", "py-debug", r#"["onDebugResolve:debugpy"]"#),
        ] {
            let dir = root.join(folder);
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("package.json"),
                format!(
                    r#"{{"name":"{name}","version":"0.1.0","engines":{{"rustcode":"^0.1"}},"activationEvents":{events},"contributes":{{"commands":[{{"command":"{name}.check","title":"Check"}}]}}}}"#
                ),
            )
            .unwrap();
        }
        let mut host = ExtensionHost::new();
        for folder in ["scm", "any-debug", "py-debug"] {
            host.load_dir(&root.join(folder), "0.1.0").unwrap();
        }
        assert!(host.activate_for_view("   ").is_empty());
        assert!(host.activate_for_debug("").is_empty());
        assert!(!host.is_activated("scm-view"));
        assert!(!host.is_activated("any-debug"));
        assert!(!host.is_activated("py-debug"));

        assert!(host.activate_for_view("workbench.view.search").is_empty());
        assert_eq!(
            host.activate_for_view("workbench.view.scm"),
            vec!["scm-view".to_string()]
        );
        assert!(host.is_activated("scm-view"));
        assert!(host.activate_for_view("workbench.view.scm").is_empty());

        assert_eq!(
            host.activate_for_debug("DEBUGPY"),
            vec!["any-debug".to_string(), "py-debug".to_string()]
        );
        assert!(host.is_activated("any-debug"));
        assert!(host.is_activated("py-debug"));
        assert!(host.activate_for_debug("lldb").is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn background_extension_commands_serialize_and_capture_isolated_logs() {
        let dir = temp_extension("background-serial");
        fs::write(
            dir.join("package.json"),
            r#"{
              "name": "bg",
              "displayName": "Background Demo",
              "version": "0.1.0",
              "engines": { "rustcode": "^0.1" },
              "activationEvents": ["onCommand:bg.slow", "onCommand:bg.fast"],
              "contributes": { "commands": [
                { "command": "bg.slow", "title": "Slow" },
                { "command": "bg.fast", "title": "Fast" }
              ] }
            }"#,
        )
        .unwrap();
        let mut host = ExtensionHost::new();
        host.load_dir(&dir, "0.1.0").unwrap();

        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let slow_logs = Arc::clone(&host.logs);
        host.registry.register(
            "bg.slow",
            "Slow",
            CommandSource::Extension("bg".into()),
            move |_| {
                let _ = started_tx.send(());
                slow_logs
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(WasmLog {
                        extension: "bg".into(),
                        level: 2,
                        message: "slow log".into(),
                    });
                std::thread::sleep(std::time::Duration::from_millis(120));
                Ok(serde_json::json!("slow"))
            },
        );
        let fast_ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let fast_ran_worker = Arc::clone(&fast_ran);
        host.registry.register(
            "bg.fast",
            "Fast",
            CommandSource::Extension("bg".into()),
            move |_| {
                fast_ran_worker.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(serde_json::json!("fast"))
            },
        );
        host.logs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(WasmLog {
                extension: "other".into(),
                level: 2,
                message: "pending".into(),
            });

        let slow = host.spawn_execute("bg.slow", Value::Null).unwrap();
        started_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("slow command did not start");
        let fast = host.spawn_execute("bg.fast", Value::Null).unwrap();
        assert_eq!(fast.poll(), ExtensionCommandPoll::Pending);
        assert!(!fast_ran.load(std::sync::atomic::Ordering::SeqCst));

        let slow_outcome = slow.wait().expect("slow outcome");
        assert_eq!(slow_outcome.extension, "bg");
        assert_eq!(slow_outcome.display_name, "Background Demo");
        assert_eq!(slow_outcome.result, Ok(serde_json::json!("slow")));
        assert!(!slow_outcome.cancelled);
        assert_eq!(slow_outcome.logs.len(), 1);
        assert_eq!(slow_outcome.logs[0].message, "slow log");

        let fast_outcome = loop {
            match fast.poll() {
                ExtensionCommandPoll::Finished(outcome) => break outcome,
                ExtensionCommandPoll::Pending => {
                    std::thread::sleep(std::time::Duration::from_millis(5))
                }
                ExtensionCommandPoll::Disconnected => panic!("fast command worker disconnected"),
            }
        };
        assert_eq!(fast_outcome.result, Ok(serde_json::json!("fast")));
        assert!(fast_ran.load(std::sync::atomic::Ordering::SeqCst));
        assert!(fast_outcome.logs.is_empty());
        let pending = host.drain_logs();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].message, "pending");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancelling_background_commands_skips_queued_and_marks_in_flight_execution() {
        let dir = temp_extension("background-cancel");
        fs::write(
            dir.join("package.json"),
            r#"{
              "name": "cancel",
              "version": "0.1.0",
              "engines": { "rustcode": "^0.1" },
              "activationEvents": [
                "onCommand:cancel.block",
                "onCommand:cancel.queued",
                "onCommand:cancel.inflight"
              ],
              "contributes": { "commands": [
                { "command": "cancel.block", "title": "Block" },
                { "command": "cancel.queued", "title": "Queued" },
                { "command": "cancel.inflight", "title": "In-flight" }
              ] }
            }"#,
        )
        .unwrap();
        let mut host = ExtensionHost::new();
        host.load_dir(&dir, "0.1.0").unwrap();

        let (block_started_tx, block_started_rx) = std::sync::mpsc::channel();
        host.registry.register(
            "cancel.block",
            "Block",
            CommandSource::Extension("cancel".into()),
            move |_| {
                let _ = block_started_tx.send(());
                std::thread::sleep(std::time::Duration::from_millis(120));
                Ok(serde_json::json!("blocked"))
            },
        );
        let queued_ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let queued_ran_worker = Arc::clone(&queued_ran);
        host.registry.register(
            "cancel.queued",
            "Queued",
            CommandSource::Extension("cancel".into()),
            move |_| {
                queued_ran_worker.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(serde_json::json!("queued"))
            },
        );
        let (inflight_started_tx, inflight_started_rx) = std::sync::mpsc::channel();
        host.registry.register(
            "cancel.inflight",
            "In-flight",
            CommandSource::Extension("cancel".into()),
            move |_| {
                let _ = inflight_started_tx.send(());
                std::thread::sleep(std::time::Duration::from_millis(100));
                Ok(serde_json::json!("finished"))
            },
        );

        let block = host.spawn_execute("cancel.block", Value::Null).unwrap();
        block_started_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("blocking command did not start");
        let queued = host.spawn_execute("cancel.queued", Value::Null).unwrap();
        queued.request_cancel();
        assert!(queued.is_cancel_requested());
        assert_eq!(
            block.wait().unwrap().result,
            Ok(serde_json::json!("blocked"))
        );
        let queued_outcome = loop {
            match queued.poll() {
                ExtensionCommandPoll::Finished(outcome) => break outcome,
                ExtensionCommandPoll::Pending => {
                    std::thread::sleep(std::time::Duration::from_millis(5))
                }
                ExtensionCommandPoll::Disconnected => panic!("queued command disconnected"),
            }
        };
        assert!(queued_outcome.cancelled);
        assert!(queued_outcome
            .result
            .as_ref()
            .is_err_and(|error| error.contains("cancelled")));
        assert!(!queued_ran.load(std::sync::atomic::Ordering::SeqCst));

        let inflight = host.spawn_execute("cancel.inflight", Value::Null).unwrap();
        inflight_started_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("in-flight command did not start");
        inflight.request_cancel();
        let inflight_outcome = inflight.wait().unwrap();
        assert!(inflight_outcome.cancelled);
        assert!(inflight_outcome
            .result
            .as_ref()
            .is_err_and(|error| error.contains("cancelled")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn language_lookup_prefers_filename_and_later_extension_overrides() {
        let root = std::env::temp_dir().join(format!(
            "rc-ext-languages-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&root);
        let first = root.join("first");
        let second = root.join("second");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();
        fs::write(
            first.join("package.json"),
            r#"{"name":"lang-first","version":"0.1.0","contributes":{"languages":[{"id":"first-lang","aliases":["First Language"],"extensions":[".demo"],"filenames":["SpecialDemo"]}]}}"#,
        )
        .unwrap();
        fs::write(
            second.join("package.json"),
            r#"{"name":"lang-second","version":"0.1.0","contributes":{"languages":[{"id":"second-lang","aliases":["Second Language"],"extensions":[".demo",".other"]}]}}"#,
        )
        .unwrap();
        let mut host = ExtensionHost::new();
        host.load_dir(&first, "0.1.0").unwrap();
        host.load_dir(&second, "0.1.0").unwrap();
        assert_eq!(
            host.language_id_for_path(Path::new("SpecialDemo")),
            Some("first-lang".to_string())
        );
        assert_eq!(
            host.language_id_for_path(Path::new("src/example.demo")),
            Some("second-lang".to_string())
        );
        assert_eq!(
            host.language_id_for_path(Path::new("example.OTHER")),
            Some("second-lang".to_string())
        );
        assert!(host
            .language_id_for_path(Path::new("example.txt"))
            .is_none());
        assert_eq!(
            host.language_display_name("first-lang").as_deref(),
            Some("First Language")
        );
        assert_eq!(
            host.language_display_name("second-lang").as_deref(),
            Some("Second Language")
        );
        assert!(host.language_display_name("unknown").is_none());
        assert_eq!(host.language_contributions().len(), 2);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn first_line_longest_extension_and_language_configuration_are_scoped() {
        let root = std::env::temp_dir().join(format!(
            "rc-ext-lang-detect-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&root);
        let first = root.join("first");
        let second = root.join("second");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();
        fs::write(
            first.join("package.json"),
            r#"{
              "name": "lang-first", "version": "0.1.0",
              "contributes": {"languages": [
                {"id": "archive", "aliases": ["Archive"], "extensions": [".tar.gz"], "firstLine": "^ARCHIVE:"},
                {"id": "gzip", "aliases": ["Gzip"], "extensions": [".gz"], "firstLine": "^GZIP:"},
                {
                  "id": "shell-script",
                  "aliases": ["Shell Script"],
                  "firstLine": "^#!.*(?:sh|bash)$",
                  "configuration": "./shell-config.json"
                },
                {"id": "tie-first", "extensions": [".tie"]},
                {"id": "bad-config", "configuration": "../outside.json"}
              ]}
            }"#,
        )
        .unwrap();
        fs::write(
            first.join("shell-config.json"),
            r##"{"comments":{"lineComment":";;","blockComment":["/*","*/"]},"brackets":[["(",")"],["<",">"]],"autoClosingPairs":[{"open":"{","close":"}","notIn":["comment"]}],"surroundingPairs":[["[","]"]],"wordPattern":"[A-Za-z_][A-Za-z0-9_]*","indentationRules":{"increaseIndentPattern":"^ *[{]$","decreaseIndentPattern":"^ *[}]"},"onEnterRules":[{"beforeText":"^ *//","action":{"indent":"none","appendText":"// "}}]}"##,
        )
        .unwrap();
        fs::write(
            second.join("package.json"),
            r#"{
              "name": "lang-second", "version": "0.1.0",
              "contributes": {"languages": [
                {"id": "tie-second", "extensions": [".tie"]},
                {"id": "broken-first", "firstLine": "[unclosed"}
              ]}
            }"#,
        )
        .unwrap();

        let mut host = ExtensionHost::new();
        host.load_dir(&first, "0.1.0").unwrap();
        host.load_dir(&second, "0.1.0").unwrap();

        assert_eq!(
            host.language_id_for_path(Path::new("bundle.tar.gz")),
            Some("archive".to_string())
        );
        assert_eq!(
            host.language_id_for_path(Path::new("single.gz")),
            Some("gzip".to_string())
        );
        assert_eq!(
            host.language_id_for_path(Path::new("file.tie")),
            Some("tie-second".to_string())
        );
        assert_eq!(
            host.language_id_for_path_and_first_line(
                Path::new("script"),
                Some("\u{feff}#!/bin/bash")
            ),
            Some("shell-script".to_string())
        );
        assert_eq!(
            host.language_id_for_first_line("GZIP: payload"),
            Some("gzip".to_string())
        );
        // A filename/extension association beats a conflicting first line.
        assert_eq!(
            host.language_id_for_path_and_first_line(
                Path::new("file.gz"),
                Some("ARCHIVE: payload")
            ),
            Some("gzip".to_string())
        );
        // Invalid regexes are ignored (and cached as invalid) without panicking.
        assert_eq!(host.language_id_for_first_line("anything"), None);
        assert_eq!(host.language_id_for_first_line(""), None);
        assert!(!host.first_line_patterns.lock().unwrap().is_empty());

        let config = host
            .language_configuration("shell-script")
            .expect("line comment configuration");
        assert_eq!(config.line_comment.as_deref(), Some(";;"));
        assert_eq!(
            config.block_comment,
            Some(("/*".to_string(), "*/".to_string()))
        );
        assert_eq!(
            config.brackets,
            vec![CharacterPair::new("(", ")"), CharacterPair::new("<", ">")]
        );
        assert_eq!(
            config.auto_closing_pairs,
            vec![AutoClosingPair {
                open: "{".to_string(),
                close: "}".to_string(),
                conditions: AutoClosingConditions {
                    not_in_string: false,
                    not_in_comment: true,
                    not_in_regex: false,
                },
                before_text: None,
            }]
        );
        assert_eq!(config.surrounding_pairs, vec![CharacterPair::new("[", "]")]);
        assert!(config
            .word_pattern
            .as_ref()
            .expect("word pattern")
            .is_match("snake_case"));
        let indentation = config
            .indentation_rules
            .as_ref()
            .expect("indentation rules");
        assert!(indentation.increase_indent_pattern.is_match("    {"));
        assert!(indentation.decrease_indent_pattern.is_match("    }"));
        assert_eq!(config.on_enter_rules.len(), 1);
        assert!(config.on_enter_rules[0].before_text.is_match("    // note"));
        assert_eq!(
            config.on_enter_rules[0].action.append_text.as_deref(),
            Some("// ")
        );
        assert!(host.language_configuration("archive").is_none());
        assert!(host.language_configuration("bad-config").is_none());
        assert!(host.language_configuration("  ").is_none());

        let first_arc = host
            .language_configuration_arc("shell-script")
            .expect("cached configuration arc");
        let second_arc = host
            .language_configuration_arc("shell-script")
            .expect("second cached configuration arc");
        assert!(Arc::ptr_eq(&first_arc, &second_arc));
        let before_revision = host.revision();
        let extra = temp_extension("language-config-revision");
        host.load_dir(&extra, "0.1.0").unwrap();
        assert_ne!(host.revision(), before_revision);
        let reloaded = host
            .language_configuration_arc("shell-script")
            .expect("configuration after host revision bump");
        assert_eq!(reloaded.line_comment.as_deref(), Some(";;"));
        let _ = fs::remove_dir_all(&extra);

        // Configuration files are cached lazily until the host is rebuilt.
        fs::remove_file(first.join("shell-config.json")).unwrap();
        assert_eq!(
            host.language_configuration("shell-script")
                .and_then(|config| config.line_comment)
                .as_deref(),
            Some(";;")
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn resolved_language_configuration_merges_and_caches_builtin_defaults() {
        let mut host = ExtensionHost::new();
        let builtin = host
            .resolved_language_configuration_arc("javascript")
            .expect("built-in JavaScript configuration");
        let builtin_again = host
            .resolved_language_configuration_arc("javascript")
            .expect("cached built-in configuration");
        assert!(Arc::ptr_eq(&builtin, &builtin_again));
        assert!(Arc::ptr_eq(
            &builtin,
            &crate::builtin_languages::builtin_language_configuration("javascript").unwrap()
        ));
        assert!(host.resolved_language_configuration_arc("   ").is_none());
        assert!(host
            .resolved_language_configuration_arc("unknown")
            .is_none());
        assert!(host.resolved_language_configuration("unknown").is_none());

        let overlay = language_extension(
            "resolved-language-overlay",
            "javascript",
            r#"{
              "comments": {"lineComment": ";;"},
              "autoClosingPairs": [["<", ">"]],
              "wordPattern": "[unclosed"
            }"#,
        );
        host.load_dir(&overlay, "0.1.0").unwrap();
        let merged = host
            .resolved_language_configuration_arc("javascript")
            .expect("merged JavaScript configuration");
        let merged_again = host
            .resolved_language_configuration_arc("javascript")
            .expect("cached merged configuration");
        assert!(Arc::ptr_eq(&merged, &merged_again));
        assert!(!Arc::ptr_eq(&builtin, &merged));
        assert_eq!(merged.line_comment.as_deref(), Some(";;"));
        assert!(
            merged.block_comment.is_none(),
            "comments must be replaced as one top-level field"
        );
        assert_eq!(
            merged
                .auto_closing_pairs
                .iter()
                .map(|pair| (pair.open.as_str(), pair.close.as_str()))
                .collect::<Vec<_>>(),
            vec![("<", ">")]
        );
        // Fields absent from the extension contribution stay inherited.
        assert_eq!(merged.brackets, builtin.brackets);
        assert_eq!(merged.surrounding_pairs, builtin.surrounding_pairs);
        assert_eq!(merged.word_pattern, builtin.word_pattern);
        assert_eq!(merged.indentation_rules, builtin.indentation_rules);
        assert_eq!(merged.on_enter_rules.len(), 6);

        let replacement = language_extension(
            "resolved-language-replacement",
            "javascript",
            r#"{
              "brackets": [],
              "onEnterRules": [],
              "indentationRules": {
                "increaseIndentPattern": "\\{$",
                "decreaseIndentPattern": "^\\}"
              }
            }"#,
        );
        let before_revision = host.revision();
        host.load_dir(&replacement, "0.1.0").unwrap();
        assert_ne!(host.revision(), before_revision);
        let replaced = host
            .resolved_language_configuration_arc("javascript")
            .expect("replacement configuration");
        assert!(!Arc::ptr_eq(&merged, &replaced));
        assert!(replaced.brackets.is_empty());
        assert!(replaced.on_enter_rules.is_empty());
        let rules = replaced.indentation_rules.as_ref().unwrap();
        assert!(rules.increase_indent_pattern.is_match("{"));
        assert!(rules.decrease_indent_pattern.is_match("}"));
        // The latest winning extension does not provide comments, so the
        // built-in comment configuration remains authoritative.
        assert_eq!(replaced.line_comment.as_deref(), Some("//"));
        assert_eq!(
            replaced.block_comment,
            Some(("/*".to_string(), "*/".to_string()))
        );
        let _ = fs::remove_dir_all(&overlay);
        let _ = fs::remove_dir_all(&replacement);
    }

    #[test]
    fn collects_problem_pattern_and_matcher_contributions() {
        let dir = temp_extension("problem-matchers");
        fs::write(
            dir.join("package.json"),
            r#"{
              "name": "demo", "version": "0.1.0",
              "contributes": {
                "problemPatterns": [{"name":"demo-line","regexp":"^(.+)$","file":1,"message":1}],
                "problemMatchers": [{"name":"demo-lint","owner":"demo","pattern":"$demo-line"}]
              }
            }"#,
        )
        .unwrap();
        let mut host = ExtensionHost::new();
        host.load_dir(&dir, "0.1.0").unwrap();
        let patterns = host.problem_pattern_contributions();
        assert_eq!(patterns.len(), 1);
        assert_eq!(patterns[0].0, "demo");
        assert_eq!(patterns[0].1["name"], "demo-line");
        let matchers = host.problem_matcher_contributions();
        assert_eq!(matchers.len(), 1);
        assert_eq!(matchers[0].0, "demo");
        assert_eq!(matchers[0].1["name"], "demo-lint");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_incompatible_extension() {
        let dir = temp_extension("compat");
        let mut host = ExtensionHost::new();
        assert!(matches!(
            host.load_dir(&dir, "9.0.0"),
            Err(ExtensionError::Incompatible(_, _))
        ));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn scans_extension_directory_and_reports_bad_manifests() {
        let root = std::env::temp_dir().join(format!("rc-ext-scan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let extensions = root.join(".rustcode").join("extensions");
        let good = extensions.join("good");
        let bad = extensions.join("bad");
        fs::create_dir_all(&good).unwrap();
        fs::create_dir_all(&bad).unwrap();
        fs::write(
            good.join("package.json"),
            r#"{"name":"good","version":"0.1.0","contributes":{"commands":[{"command":"good.run","title":"Run"}]}}"#,
        )
        .unwrap();
        fs::write(bad.join("package.json"), "{not json").unwrap();

        let mut host = ExtensionHost::new();
        let report = host.load_extensions_dir(&extensions, &root, "0.1.0");
        assert_eq!(report.loaded, 1);
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.failures[0].dir, bad);
        assert!(host.registry().contains("good.run"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn loads_and_filters_extension_snippets_lazily() {
        let dir = temp_extension("snippets");
        fs::create_dir_all(dir.join("snippets")).unwrap();
        fs::write(
            dir.join("package.json"),
            r#"{
              "name": "snippet-ext",
              "displayName": "Snippet Extension",
              "version": "0.1.0",
              "engines": {"rustcode": "^0.1"},
              "contributes": {
                "snippets": [
                  {"language": "demo", "path": "./snippets/demo.json"},
                  {"language": "demo", "path": "./snippets/demo.json"},
                  {"path": "./snippets/global.code-snippets"},
                  {"language": "demo", "path": "../escape.json"}
                ]
              }
            }"#,
        )
        .unwrap();
        fs::write(
            dir.join("snippets").join("demo.json"),
            r#"{
              "Say": {
                "prefix": "say",
                "body": "console.log($1);",
                "description": "Log a message",
                "scope": "other"
              }
            }"#,
        )
        .unwrap();
        fs::write(
            dir.join("snippets").join("global.code-snippets"),
            r#"{
              "Demo Scoped": {"prefix": "dm", "body": "demo()", "scope": "demo"},
              "Other Scoped": {"prefix": "ot", "body": "other()", "scope": "other"},
              "Global": {"prefix": "gl", "body": "global()"}
            }"#,
        )
        .unwrap();

        let mut host = ExtensionHost::new();
        host.load_dir(&dir, "0.1.0").unwrap();
        assert!(host.snippet_cache.lock().unwrap().is_empty());

        let demo = host.snippets_for_language("demo");
        assert_eq!(demo.len(), 3);
        assert!(demo.iter().any(|snippet| {
            snippet.prefix == "say"
                && snippet.source == "Snippet Extension"
                && snippet.language.as_deref() == Some("demo")
                && snippet.body == "console.log($1);"
        }));
        assert!(demo.iter().any(|snippet| snippet.prefix == "dm"));
        assert!(demo.iter().any(|snippet| snippet.prefix == "gl"));
        assert!(!demo.iter().any(|snippet| snippet.prefix == "ot"));

        let other = host.snippets_for_language("other");
        assert_eq!(other.len(), 2);
        assert!(other.iter().any(|snippet| snippet.prefix == "ot"));
        assert!(other.iter().any(|snippet| snippet.prefix == "gl"));
        assert!(!other.iter().any(|snippet| snippet.prefix == "say"));
        assert!(host.snippets_for_language("  ").is_empty());

        // Parsed files are cached; removing the source file does not re-read
        // it until the extension host is rebuilt (reloadConfig/root switch).
        fs::remove_file(dir.join("snippets").join("demo.json")).unwrap();
        assert!(host
            .snippets_for_language("demo")
            .iter()
            .any(|snippet| snippet.prefix == "say"));
        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(all(test, feature = "wasm"))]
mod wasm_tests {
    use super::*;
    use crate::wasm::{WASM_MAX_FILE_BYTES, WASM_MAX_MODULE_BYTES};
    use serde_json::json;
    use std::time::{Duration, Instant};

    fn temp_workspace(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("rc-ext-wasm-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn wat_data(bytes: &[u8]) -> String {
        let mut out = String::new();
        for byte in bytes {
            out.push_str(&format!("\\{byte:02x}"));
        }
        out
    }

    fn response_wat_bytes(response: &[u8]) -> String {
        format!(
            r#"(module
              (memory (export "memory") 1)
              (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0)
              (func (export "rustcode_dispatch") (param i32 i32) (result i64)
                i64.const 256
                i64.const 32
                i64.shl
                i64.const {}
                i64.or)
              (data (i32.const 256) "{}"))"#,
            response.len(),
            wat_data(response)
        )
    }

    fn response_wat(response: &str) -> String {
        response_wat_bytes(response.as_bytes())
    }

    fn manifest_json(
        name: &str,
        main: Option<&str>,
        permissions: &[&str],
        command: &str,
        title: &str,
    ) -> String {
        serde_json::to_string_pretty(&json!({
            "name": name,
            "version": "0.1.0",
            "engines": { "rustcode": "^0.1" },
            "activationEvents": [format!("onCommand:{command}")],
            "contributes": {
                "commands": [{ "command": command, "title": title, "category": "WasmDemo" }]
            },
            "main": main,
            "permissions": permissions
        }))
        .unwrap()
    }

    fn write_extension(
        workspace: &Path,
        folder: &str,
        manifest: &str,
        wat_source: &str,
    ) -> PathBuf {
        let dir = workspace.join(".rustcode").join("extensions").join(folder);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("package.json"), manifest).unwrap();
        let wasm = wat::parse_str(wat_source).unwrap();
        fs::write(dir.join("demo.wasm"), wasm).unwrap();
        dir
    }

    #[test]
    fn executes_wasm_command_and_caches_compiled_module() {
        let root = temp_workspace("execute");
        let response = r#"{"ok":true,"result":{"pong":true,"n":7}}"#;
        write_extension(
            &root,
            "demo",
            &manifest_json("demo", Some("./demo.wasm"), &[], "demo.ping", "Ping"),
            &response_wat(response),
        );

        let mut host = ExtensionHost::new();
        let extensions = root.join(".rustcode").join("extensions");
        let report = host.load_extensions_dir(&extensions, &root, "0.1.0");
        assert_eq!(
            report,
            ExtensionLoadReport {
                loaded: 1,
                failures: vec![]
            }
        );
        assert!(host.extensions()[0].has_wasm);
        assert_eq!(
            host.palette_commands(),
            vec![("demo.ping".into(), "WasmDemo: Ping".into())]
        );

        let expected = json!({"pong": true, "n": 7});
        assert_eq!(
            host.execute("demo.ping", json!({"x": 1})).unwrap(),
            expected
        );
        assert_eq!(
            host.execute("demo.ping", json!({"x": 2})).unwrap(),
            expected
        );
        assert!(host.drain_logs().is_empty());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn reuses_persistent_instance_and_preserves_guest_state_across_business_errors() {
        let root = temp_workspace("persistent-instance");
        let first = r#"{"ok":true,"result":{"count":1}}"#;
        let second = r#"{"ok":false,"error":"transient guest error"}"#;
        let third = r#"{"ok":true,"result":{"count":3}}"#;
        let source = format!(
            r#"(module
              (memory (export "memory") 1)
              (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0)
              (func (export "rustcode_dispatch") (param i32 i32) (result i64)
                (local $n i32)
                (local.set $n (i32.load (i32.const 9000)))
                (i32.store (i32.const 9000) (i32.add (local.get $n) (i32.const 1)))
                (if (result i64) (i32.eq (local.get $n) (i32.const 0))
                  (then
                    (i64.or (i64.shl (i64.const 256) (i64.const 32)) (i64.const {})))
                  (else
                    (if (result i64) (i32.eq (local.get $n) (i32.const 1))
                      (then
                        (i64.or (i64.shl (i64.const 512) (i64.const 32)) (i64.const {})))
                      (else
                        (i64.or (i64.shl (i64.const 768) (i64.const 32)) (i64.const {})))))))
              (data (i32.const 256) "{}")
              (data (i32.const 512) "{}")
              (data (i32.const 768) "{}"))"#,
            first.len(),
            second.len(),
            third.len(),
            wat_data(first.as_bytes()),
            wat_data(second.as_bytes()),
            wat_data(third.as_bytes()),
        );
        write_extension(
            &root,
            "persistent",
            &manifest_json(
                "persistent",
                Some("./demo.wasm"),
                &[],
                "persistent.run",
                "Persistent",
            ),
            &source,
        );
        let mut host = ExtensionHost::new();
        let extensions = root.join(".rustcode").join("extensions");
        assert_eq!(
            host.load_extensions_dir(&extensions, &root, "0.1.0").loaded,
            1
        );

        assert_eq!(
            host.execute("persistent.run", json!({"call": 1})).unwrap(),
            json!({"count": 1})
        );
        let error = host
            .execute("persistent.run", json!({"call": 2}))
            .unwrap_err()
            .to_string();
        assert!(error.contains("transient guest error"), "{error}");
        assert_eq!(
            host.execute("persistent.run", json!({"call": 3})).unwrap(),
            json!({"count": 3})
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn recreates_instance_after_guest_trap() {
        let root = temp_workspace("persistent-trap");
        let fresh = r#"{"ok":true,"result":{"state":"fresh"}}"#;
        let stale = r#"{"ok":true,"result":{"state":"stale"}}"#;
        let source = format!(
            r#"(module
              (memory (export "memory") 1)
              (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0)
              (func (export "rustcode_dispatch") (param i32 i32) (result i64)
                (local $n i32)
                (local.set $n (i32.load (i32.const 9000)))
                (i32.store (i32.const 9000) (i32.add (local.get $n) (i32.const 1)))
                (if (result i64) (i32.eq (local.get $n) (i32.const 0))
                  (then
                    (i64.or (i64.shl (i64.const 256) (i64.const 32)) (i64.const {})))
                  (else
                    (if (result i64) (i32.eq (local.get $n) (i32.const 1))
                      (then unreachable)
                      (else
                        (i64.or (i64.shl (i64.const 512) (i64.const 32)) (i64.const {})))))))
              (data (i32.const 256) "{}")
              (data (i32.const 512) "{}"))"#,
            fresh.len(),
            stale.len(),
            wat_data(fresh.as_bytes()),
            wat_data(stale.as_bytes()),
        );
        write_extension(
            &root,
            "trap",
            &manifest_json("trap", Some("./demo.wasm"), &[], "trap.run", "Trap"),
            &source,
        );
        let mut host = ExtensionHost::new();
        let extensions = root.join(".rustcode").join("extensions");
        assert_eq!(
            host.load_extensions_dir(&extensions, &root, "0.1.0").loaded,
            1
        );

        assert_eq!(
            host.execute("trap.run", Value::Null).unwrap(),
            json!({"state": "fresh"})
        );
        let error = host
            .execute("trap.run", Value::Null)
            .unwrap_err()
            .to_string();
        assert!(error.contains("trap"), "{error}");
        // A trap discards the poisoned instance, so the next command starts from
        // fresh linear memory instead of observing the stale counter.
        assert_eq!(
            host.execute("trap.run", Value::Null).unwrap(),
            json!({"state": "fresh"})
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn resets_per_command_host_call_budget_on_reused_instance() {
        let root = temp_workspace("persistent-budget");
        let allowed = r#"{"ok":true,"result":"reset"}"#;
        let limited = r#"{"ok":true,"result":"limited"}"#;
        let source = format!(
            r#"(module
              (import "rustcode" "fs_read" (func $read (param i32 i32 i32 i32) (result i32)))
              (memory (export "memory") 1)
              (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0)
              (func (export "rustcode_dispatch") (param i32 i32) (result i64)
                (local $i i32)
                (local $status i32)
                (if (i32.eq (i32.load (i32.const 9000)) (i32.const 0))
                  (then
                    (loop $burn
                      (drop (call $read (i32.const 1024) (i32.const 1) (i32.const 2048) (i32.const 1)))
                      (local.set $i (i32.add (local.get $i) (i32.const 1)))
                      (br_if $burn (i32.lt_u (local.get $i) (i32.const 4097)))
                    )
                    (i32.store (i32.const 9000) (i32.const 1))))
                (local.set $status
                  (call $read (i32.const 1024) (i32.const 1) (i32.const 2048) (i32.const 1)))
                (if (result i64) (i32.eq (local.get $status) (i32.const -1))
                  (then
                    (i64.or (i64.shl (i64.const 256) (i64.const 32)) (i64.const {})))
                  (else
                    (i64.or (i64.shl (i64.const 512) (i64.const 32)) (i64.const {})))))
              (data (i32.const 256) "{}")
              (data (i32.const 512) "{}")
              (data (i32.const 1024) "x"))"#,
            allowed.len(),
            limited.len(),
            wat_data(allowed.as_bytes()),
            wat_data(limited.as_bytes()),
        );
        write_extension(
            &root,
            "budget",
            &manifest_json("budget", Some("./demo.wasm"), &[], "budget.run", "Budget"),
            &source,
        );
        let mut host = ExtensionHost::new();
        let extensions = root.join(".rustcode").join("extensions");
        assert_eq!(
            host.load_extensions_dir(&extensions, &root, "0.1.0").loaded,
            1
        );

        // Without fs.read permission each call returns -1 after consuming one
        // host-call slot. The first command exceeds the 4,096-call budget (-6);
        // the second command reuses the instance and gets a fresh budget (-1).
        assert_eq!(
            host.execute("budget.run", Value::Null).unwrap(),
            json!("limited")
        );
        assert_eq!(
            host.execute("budget.run", Value::Null).unwrap(),
            json!("reset")
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn passes_command_and_arguments_into_guest_memory() {
        let root = temp_workspace("args");
        let args = json!({"ok": true, "result": {"echo": "RustCode", "n": 42}});
        let command = "demo.echo";
        let request = serde_json::to_vec(&json!({"command": command, "args": args})).unwrap();
        let args_bytes = serde_json::to_vec(&args).unwrap();
        let args_offset = request
            .windows(args_bytes.len())
            .position(|window| window == args_bytes.as_slice())
            .unwrap();
        let tail_len = request.len() - args_offset - args_bytes.len();
        let total_trim = args_offset + tail_len;
        let source = format!(
            r#"(module
              (memory (export "memory") 1)
              (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0)
              (func (export "rustcode_dispatch") (param $ptr i32) (param $len i32) (result i64)
                local.get $ptr
                i32.const {args_offset}
                i32.add
                i64.extend_i32_u
                i64.const 32
                i64.shl
                local.get $len
                i32.const {total_trim}
                i32.sub
                i64.extend_i32_u
                i64.or))"#
        );
        write_extension(
            &root,
            "echo",
            &manifest_json("echo", Some("./demo.wasm"), &[], command, "Echo"),
            &source,
        );
        let mut host = ExtensionHost::new();
        let report =
            host.load_extensions_dir(&root.join(".rustcode").join("extensions"), &root, "0.1.0");
        assert_eq!(report.loaded, 1);

        assert_eq!(
            host.execute(command, args).unwrap(),
            json!({"echo": "RustCode", "n": 42})
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn captures_host_logs_and_enforces_log_status() {
        let root = temp_workspace("logs");
        let response = r#"{"ok":true,"result":"logged"}"#;
        let message = "hello from guest";
        let source = format!(
            r#"(module
              (import "rustcode" "log" (func $log (param i32 i32 i32) (result i32)))
              (memory (export "memory") 1)
              (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0)
              (func (export "rustcode_dispatch") (param i32 i32) (result i64)
                (drop (call $log (i32.const 2) (i32.const 1024) (i32.const {})))
                (drop (call $log (i32.const 9) (i32.const 1024) (i32.const {})))
                (drop (call $log (i32.const 2) (i32.const 65530) (i32.const 20)))
                i64.const 256
                i64.const 32
                i64.shl
                i64.const {}
                i64.or)
              (data (i32.const 256) "{}")
              (data (i32.const 1024) "{}"))"#,
            message.len(),
            message.len(),
            response.len(),
            wat_data(response.as_bytes()),
            wat_data(message.as_bytes())
        );
        write_extension(
            &root,
            "logger",
            &manifest_json("logger", Some("./demo.wasm"), &[], "logger.run", "Run"),
            &source,
        );
        let mut host = ExtensionHost::new();
        host.load_extensions_dir(&root.join(".rustcode").join("extensions"), &root, "0.1.0");

        assert_eq!(
            host.execute("logger.run", Value::Null).unwrap(),
            json!("logged")
        );
        let logs = host.drain_logs();
        assert_eq!(
            logs,
            vec![WasmLog {
                extension: "logger".into(),
                level: 2,
                message: message.into(),
            }]
        );
        assert_eq!(logs[0].level_label(), "info");
        assert!(host.drain_logs().is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    fn fs_guest_wat(path: &str, content_len: usize, dst_cap: usize) -> String {
        let yes = r#"{"ok":true,"result":{"read":true}}"#;
        let no = r#"{"ok":true,"result":{"read":false}}"#;
        format!(
            r#"(module
              (import "rustcode" "fs_read" (func $fs_read (param i32 i32 i32 i32) (result i32)))
              (memory (export "memory") 1)
              (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0)
              (func (export "rustcode_dispatch") (param i32 i32) (result i64)
                (local $status i32)
                (local.set $status
                  (call $fs_read
                    (i32.const 1024)
                    (i32.const {})
                    (i32.const 2048)
                    (i32.const {})))
                (if (result i64)
                  (i32.and
                    (i32.eq (local.get $status) (i32.const {}))
                    (i32.and
                      (i32.eq (i32.load8_u (i32.const 2048)) (i32.const 111))
                      (i32.eq (i32.load8_u (i32.const 2049)) (i32.const 107))))
                  (then
                    i64.const 256
                    i64.const 32
                    i64.shl
                    i64.const {}
                    i64.or)
                  (else
                    i64.const 512
                    i64.const 32
                    i64.shl
                    i64.const {}
                    i64.or)))
              (data (i32.const 256) "{}")
              (data (i32.const 512) "{}")
              (data (i32.const 1024) "{}"))"#,
            path.len(),
            dst_cap,
            content_len,
            yes.len(),
            no.len(),
            wat_data(yes.as_bytes()),
            wat_data(no.as_bytes()),
            wat_data(path.as_bytes())
        )
    }

    fn fs_write_guest_wat(
        path: &str,
        data: &[u8],
        data_len_override: Option<usize>,
        expect_success: bool,
    ) -> String {
        let yes = r#"{"ok":true,"result":{"written":true}}"#;
        let no = r#"{"ok":true,"result":{"written":false}}"#;
        let (then_response, else_response) = if expect_success { (yes, no) } else { (no, yes) };
        let data_len = data_len_override.unwrap_or(data.len());
        let check = if expect_success {
            format!("(i32.eq (local.get $status) (i32.const {data_len}))")
        } else {
            "(i32.lt_s (local.get $status) (i32.const 0))".to_string()
        };
        let data_segment = if data.is_empty() {
            String::new()
        } else {
            format!("(data (i32.const 2048) \"{}\")", wat_data(data))
        };
        format!(
            r#"(module
              (import "rustcode" "fs_write" (func $fs_write (param i32 i32 i32 i32) (result i32)))
              (memory (export "memory") 1)
              (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0)
              (func (export "rustcode_dispatch") (param i32 i32) (result i64)
                (local $status i32)
                (local.set $status
                  (call $fs_write
                    (i32.const 1024)
                    (i32.const {})
                    (i32.const 2048)
                    (i32.const {})))
                (if (result i64)
                  {}
                  (then
                    i64.const 256
                    i64.const 32
                    i64.shl
                    i64.const {}
                    i64.or)
                  (else
                    i64.const 512
                    i64.const 32
                    i64.shl
                    i64.const {}
                    i64.or)))
              (data (i32.const 256) "{}")
              (data (i32.const 512) "{}")
              (data (i32.const 1024) "{}") {})"#,
            path.len(),
            data_len,
            check,
            then_response.len(),
            else_response.len(),
            wat_data(then_response.as_bytes()),
            wat_data(else_response.as_bytes()),
            wat_data(path.as_bytes()),
            data_segment
        )
    }

    #[test]
    fn fs_read_enforces_permission_root_and_buffer_bounds() {
        let temp = temp_workspace("fs-read");
        let workspace = temp.join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        fs::write(workspace.join("good.txt"), "ok").unwrap();
        fs::write(temp.join("secret.txt"), "ok").unwrap();
        fs::write(
            workspace.join("large.txt"),
            vec![b'x'; WASM_MAX_FILE_BYTES + 1],
        )
        .unwrap();

        let absolute_secret = temp.join("secret.txt").to_string_lossy().into_owned();
        let cases = [
            ("allowed", vec!["fs.read"], "good.txt", 2, 64, true),
            ("denied", vec![], "good.txt", 2, 64, false),
            ("traversal", vec!["fs.read"], "../secret.txt", 2, 64, false),
            (
                "absolute",
                vec!["fs.read"],
                absolute_secret.as_str(),
                2,
                64,
                false,
            ),
            ("small-buffer", vec!["fs.read"], "good.txt", 2, 1, false),
            ("large-file", vec!["fs.read"], "large.txt", 2, 64, false),
        ];

        let mut host = ExtensionHost::new();
        for (name, permissions, path, content_len, dst_cap, _) in &cases {
            write_extension(
                &workspace,
                name,
                &manifest_json(
                    name,
                    Some("./demo.wasm"),
                    permissions,
                    &format!("{name}.run"),
                    "Run",
                ),
                &fs_guest_wat(path, *content_len, *dst_cap),
            );
        }
        let report = host.load_extensions_dir(
            &workspace.join(".rustcode").join("extensions"),
            &workspace,
            "0.1.0",
        );
        assert_eq!(report.loaded, cases.len());
        assert!(report.failures.is_empty());

        for (name, _, _, _, _, expected) in cases {
            let value = host
                .execute(&format!("{name}.run"), Value::Null)
                .unwrap_or_else(|error| panic!("{name} failed: {error}"));
            assert_eq!(value, json!({"read": expected}), "extension {name}");
        }
        let _ = fs::remove_dir_all(&temp);
    }

    #[test]
    fn fs_write_enforces_permission_root_limits_and_atomic_replacement() {
        let temp = temp_workspace("fs-write");
        let workspace = temp.join("workspace");
        fs::create_dir_all(workspace.join("dir")).unwrap();
        fs::write(workspace.join("existing.txt"), "old").unwrap();
        fs::write(temp.join("outside.txt"), "outside").unwrap();
        let absolute_target = workspace
            .join("absolute.txt")
            .to_string_lossy()
            .into_owned();

        struct Case {
            name: &'static str,
            permissions: Vec<&'static str>,
            path: String,
            data: Vec<u8>,
            data_len_override: Option<usize>,
            expect_success: bool,
        }
        let cases = vec![
            Case {
                name: "create",
                permissions: vec!["fs.write"],
                path: "created.txt".into(),
                data: b"hello\nworld".to_vec(),
                data_len_override: None,
                expect_success: true,
            },
            Case {
                name: "overwrite",
                permissions: vec!["fs.write"],
                path: "existing.txt".into(),
                data: b"replacement".to_vec(),
                data_len_override: None,
                expect_success: true,
            },
            Case {
                name: "empty",
                permissions: vec!["fs.write"],
                path: "empty.txt".into(),
                data: Vec::new(),
                data_len_override: None,
                expect_success: true,
            },
            Case {
                name: "denied",
                permissions: vec![],
                path: "denied.txt".into(),
                data: b"no".to_vec(),
                data_len_override: None,
                expect_success: false,
            },
            Case {
                name: "read-only",
                permissions: vec!["fs.read"],
                path: "read-only.txt".into(),
                data: b"no".to_vec(),
                data_len_override: None,
                expect_success: false,
            },
            Case {
                name: "traversal",
                permissions: vec!["fs.write"],
                path: "../escaped.txt".into(),
                data: b"no".to_vec(),
                data_len_override: None,
                expect_success: false,
            },
            Case {
                name: "absolute",
                permissions: vec!["fs.write"],
                path: absolute_target.clone(),
                data: b"no".to_vec(),
                data_len_override: None,
                expect_success: false,
            },
            Case {
                name: "directory",
                permissions: vec!["fs.write"],
                path: "dir".into(),
                data: b"no".to_vec(),
                data_len_override: None,
                expect_success: false,
            },
            Case {
                name: "missing-parent",
                permissions: vec!["fs.write"],
                path: "missing/child.txt".into(),
                data: b"no".to_vec(),
                data_len_override: None,
                expect_success: false,
            },
            Case {
                name: "too-large",
                permissions: vec!["fs.write"],
                path: "too-large.txt".into(),
                data: Vec::new(),
                data_len_override: Some(WASM_MAX_FILE_BYTES + 1),
                expect_success: false,
            },
        ];

        let mut host = ExtensionHost::new();
        for case in &cases {
            write_extension(
                &workspace,
                case.name,
                &manifest_json(
                    case.name,
                    Some("./demo.wasm"),
                    &case.permissions,
                    &format!("{}.run", case.name),
                    "Run",
                ),
                &fs_write_guest_wat(
                    &case.path,
                    &case.data,
                    case.data_len_override,
                    case.expect_success,
                ),
            );
        }
        let report = host.load_extensions_dir(
            &workspace.join(".rustcode").join("extensions"),
            &workspace,
            "0.1.0",
        );
        assert_eq!(report.loaded, cases.len());
        assert!(report.failures.is_empty());

        for case in &cases {
            let value = host
                .execute(&format!("{}.run", case.name), Value::Null)
                .unwrap_or_else(|error| panic!("{} failed: {error}", case.name));
            assert_eq!(
                value,
                json!({"written": case.expect_success}),
                "extension {}",
                case.name
            );
        }

        assert_eq!(
            fs::read(workspace.join("created.txt")).unwrap(),
            b"hello\nworld"
        );
        assert_eq!(
            fs::read(workspace.join("existing.txt")).unwrap(),
            b"replacement"
        );
        assert_eq!(fs::metadata(workspace.join("empty.txt")).unwrap().len(), 0);
        for rejected in [
            "denied.txt",
            "read-only.txt",
            "absolute.txt",
            "too-large.txt",
            "missing/child.txt",
        ] {
            assert!(
                !workspace.join(rejected).exists(),
                "{rejected} must not exist"
            );
        }
        assert!(workspace.join("dir").is_dir());
        assert!(!temp.join("escaped.txt").exists());
        assert_eq!(fs::read(temp.join("outside.txt")).unwrap(), b"outside");
        let leftover_temp = fs::read_dir(&workspace).unwrap().flatten().any(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(".rustcode-write-")
        });
        assert!(!leftover_temp, "atomic write temp files must be cleaned up");
        let _ = fs::remove_dir_all(&temp);
    }

    #[test]
    fn config_get_returns_merged_json_values_and_enforces_buffer_limits() {
        let root = temp_workspace("config-get");
        let response = r#"{"ok":true,"result":{"configured":true}}"#;
        let source = format!(
            r#"(module
              (import "rustcode" "config_get" (func $config_get (param i32 i32 i32 i32) (result i32)))
              (memory (export "memory") 1)
              (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0)
              (func (export "rustcode_dispatch") (param i32 i32) (result i64)
                (local $status i32)
                (local.set $status
                  (call $config_get (i32.const 1024) (i32.const 13) (i32.const 2048) (i32.const 64)))
                (if (i32.ne (local.get $status) (i32.const 4)) (then unreachable))
                (if (i32.ne (i32.load8_u (i32.const 2048)) (i32.const 34)) (then unreachable))
                (if (i32.ne (i32.load8_u (i32.const 2049)) (i32.const 104)) (then unreachable))
                (if (i32.ne (i32.load8_u (i32.const 2050)) (i32.const 105)) (then unreachable))
                (local.set $status
                  (call $config_get (i32.const 1024) (i32.const 13) (i32.const 2048) (i32.const 2)))
                (if (i32.ne (local.get $status) (i32.const -4)) (then unreachable))
                (local.set $status
                  (call $config_get (i32.const 1100) (i32.const 10) (i32.const 2048) (i32.const 64)))
                (if (i32.ne (local.get $status) (i32.const 1)) (then unreachable))
                (if (i32.ne (i32.load8_u (i32.const 2048)) (i32.const 51)) (then unreachable))
                (local.set $status
                  (call $config_get (i32.const 1160) (i32.const 12) (i32.const 2048) (i32.const 64)))
                (if (i32.ne (local.get $status) (i32.const 4)) (then unreachable))
                (if (i32.ne (i32.load8_u (i32.const 2048)) (i32.const 116)) (then unreachable))
                (local.set $status
                  (call $config_get (i32.const 1220) (i32.const 12) (i32.const 2048) (i32.const 64)))
                (if (i32.ne (local.get $status) (i32.const -1)) (then unreachable))
                i64.const 256
                i64.const 32
                i64.shl
                i64.const {}
                i64.or)
              (data (i32.const 256) "{}")
              (data (i32.const 1024) "demo.greeting")
              (data (i32.const 1100) "demo.level")
              (data (i32.const 1160) "nested.value")
              (data (i32.const 1220) "demo.missing"))"#,
            response.len(),
            wat_data(response.as_bytes()),
        );
        write_extension(
            &root,
            "config-reader",
            &manifest_json(
                "config-reader",
                Some("./demo.wasm"),
                &[],
                "config.read",
                "Read config",
            ),
            &source,
        );
        let mut host = ExtensionHost::new();
        host.set_configuration(serde_json::json!({
            "demo.greeting": "hi",
            "demo": {"level": 3},
            "nested": {"value": true}
        }));
        assert_eq!(
            host.configuration_value("demo.greeting"),
            Some(serde_json::json!("hi"))
        );
        assert_eq!(
            host.configuration_value("demo.level"),
            Some(serde_json::json!(3))
        );
        assert_eq!(
            host.configuration_value("nested.value"),
            Some(serde_json::json!(true))
        );
        assert!(host.configuration_value("demo.missing").is_none());
        assert_eq!(
            host.load_extensions_dir(&root.join(".rustcode").join("extensions"), &root, "0.1.0")
                .loaded,
            1
        );
        assert_eq!(
            host.execute("config.read", Value::Null).unwrap(),
            json!({"configured": true})
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn status_bar_set_publishes_session_item_to_host() {
        let root = temp_workspace("status-bar");
        let payload = r#"{"id":"demo.ready","text":"Ready $(check)","tooltip":"Demo ready","command":"demo.run","args":{"from":"guest"},"alignment":"right","priority":5}"#;
        let response = r#"{"ok":true,"result":{"shown":true}}"#;
        let source = format!(
            r#"(module
              (import "rustcode" "status_bar_set" (func $status_set (param i32 i32) (result i32)))
              (memory (export "memory") 1)
              (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0)
              (func (export "rustcode_dispatch") (param i32 i32) (result i64)
                (if
                  (i32.ne
                    (call $status_set (i32.const 1024) (i32.const {}))
                    (i32.const 0))
                  (then unreachable))
                i64.const 256
                i64.const 32
                i64.shl
                i64.const {}
                i64.or)
              (data (i32.const 256) "{}")
              (data (i32.const 1024) "{}"))"#,
            payload.len(),
            response.len(),
            wat_data(response.as_bytes()),
            wat_data(payload.as_bytes()),
        );
        write_extension(
            &root,
            "status-demo",
            &manifest_json(
                "status-demo",
                Some("./demo.wasm"),
                &[],
                "status.show",
                "Show status",
            ),
            &source,
        );
        let mut host = ExtensionHost::new();
        assert_eq!(
            host.load_extensions_dir(&root.join(".rustcode").join("extensions"), &root, "0.1.0")
                .loaded,
            1
        );
        assert_eq!(
            host.execute("status.show", Value::Null).unwrap(),
            json!({"shown": true})
        );
        let items = host.status_bar_items();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].extension, "status-demo");
        assert_eq!(items[0].id, "demo.ready");
        assert_eq!(items[0].text, "Ready $(check)");
        assert_eq!(items[0].tooltip.as_deref(), Some("Demo ready"));
        assert_eq!(items[0].command.as_deref(), Some("demo.run"));
        assert_eq!(items[0].args, Some(json!({"from": "guest"})));
        assert_eq!(items[0].alignment, StatusBarAlignment::Right);
        assert_eq!(items[0].priority, 5);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn fuel_limit_stops_an_infinite_loop() {
        let root = temp_workspace("fuel");
        let source = r#"(module
          (memory (export "memory") 1)
          (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0)
          (func (export "rustcode_dispatch") (param i32 i32) (result i64)
            (loop $forever
              br $forever)
            i64.const 0))"#;
        write_extension(
            &root,
            "loop",
            &manifest_json("loop", Some("./demo.wasm"), &[], "loop.run", "Loop"),
            source,
        );
        let mut host = ExtensionHost::new();
        host.load_extensions_dir(&root.join(".rustcode").join("extensions"), &root, "0.1.0");

        let started = Instant::now();
        let error = host
            .execute("loop.run", Value::Null)
            .unwrap_err()
            .to_string();
        assert!(error.contains("fuel") || error.contains("trap"), "{error}");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "fuel limit took {:?}",
            started.elapsed()
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_oversized_memory_and_invalid_guest_responses() {
        let root = temp_workspace("limits");
        let memory_source = r#"(module
          (memory (export "memory") 300)
          (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0)
          (func (export "rustcode_dispatch") (param i32 i32) (result i64) i64.const 0))"#;
        write_extension(
            &root,
            "memory",
            &manifest_json("memory", Some("./demo.wasm"), &[], "memory.run", "Memory"),
            memory_source,
        );
        write_extension(
            &root,
            "invalid-json",
            &manifest_json(
                "invalid-json",
                Some("./demo.wasm"),
                &[],
                "invalid-json.run",
                "Invalid JSON",
            ),
            &response_wat_bytes(&[0xff, 0xfe]),
        );
        write_extension(
            &root,
            "oob",
            &manifest_json("oob", Some("./demo.wasm"), &[], "oob.run", "OOB"),
            r#"(module
              (memory (export "memory") 1)
              (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0)
              (func (export "rustcode_dispatch") (param i32 i32) (result i64)
                i64.const 281474976710656
                i64.const 10
                i64.or))"#,
        );
        write_extension(
            &root,
            "error",
            &manifest_json("error", Some("./demo.wasm"), &[], "error.run", "Error"),
            &response_wat(r#"{"ok":false,"error":"boom"}"#),
        );
        write_extension(
            &root,
            "no-dispatch",
            &manifest_json(
                "no-dispatch",
                Some("./demo.wasm"),
                &[],
                "no-dispatch.run",
                "No dispatch",
            ),
            r#"(module
              (memory (export "memory") 1)
              (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0))"#,
        );

        let mut host = ExtensionHost::new();
        host.load_extensions_dir(&root.join(".rustcode").join("extensions"), &root, "0.1.0");

        let memory_error = host
            .execute("memory.run", Value::Null)
            .unwrap_err()
            .to_string();
        assert!(
            memory_error.contains("instantiate") || memory_error.contains("memory"),
            "{memory_error}"
        );
        let json_error = host
            .execute("invalid-json.run", Value::Null)
            .unwrap_err()
            .to_string();
        assert!(json_error.contains("invalid JSON"), "{json_error}");
        let oob_error = host
            .execute("oob.run", Value::Null)
            .unwrap_err()
            .to_string();
        assert!(oob_error.contains("outside linear memory"), "{oob_error}");
        let guest_error = host
            .execute("error.run", Value::Null)
            .unwrap_err()
            .to_string();
        assert!(guest_error.contains("boom"), "{guest_error}");
        let export_error = host
            .execute("no-dispatch.run", Value::Null)
            .unwrap_err()
            .to_string();
        assert!(export_error.contains("rustcode_dispatch"), "{export_error}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn bundled_hello_extension_example_loads_and_runs() {
        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .unwrap()
            .to_path_buf();
        let extension_dir = repo_root
            .join("examples")
            .join("extensions")
            .join("hello-wasm");
        let mut host = ExtensionHost::new();
        host.load_dir_for_workspace(&extension_dir, &repo_root, "0.1.0")
            .unwrap();
        assert!(host.extensions()[0].has_wasm);
        assert_eq!(
            host.execute("hello-wasm.say", Value::Null).unwrap(),
            json!({"message": "hello"})
        );
    }

    #[test]
    fn validates_entry_paths_size_and_lazy_compilation() {
        let root = temp_workspace("entry");
        let ext_root = root.join(".rustcode").join("extensions");
        fs::create_dir_all(&ext_root).unwrap();

        let escape = ext_root.join("escape");
        fs::create_dir_all(&escape).unwrap();
        fs::write(
            root.join("outside.wasm"),
            wat::parse_str(response_wat(r#"{"ok":true}"#)).unwrap(),
        )
        .unwrap();
        fs::write(
            escape.join("package.json"),
            manifest_json(
                "escape",
                Some("../outside.wasm"),
                &[],
                "escape.run",
                "Escape",
            ),
        )
        .unwrap();

        let missing = ext_root.join("missing");
        fs::create_dir_all(&missing).unwrap();
        fs::write(
            missing.join("package.json"),
            manifest_json(
                "missing",
                Some("./missing.wasm"),
                &[],
                "missing.run",
                "Missing",
            ),
        )
        .unwrap();

        let oversized = ext_root.join("oversized");
        fs::create_dir_all(&oversized).unwrap();
        fs::write(
            oversized.join("package.json"),
            manifest_json(
                "oversized",
                Some("./demo.wasm"),
                &[],
                "oversized.run",
                "Oversized",
            ),
        )
        .unwrap();
        fs::write(
            oversized.join("demo.wasm"),
            vec![0_u8; WASM_MAX_MODULE_BYTES + 1],
        )
        .unwrap();

        let invalid = ext_root.join("invalid");
        fs::create_dir_all(&invalid).unwrap();
        fs::write(
            invalid.join("package.json"),
            manifest_json(
                "invalid",
                Some("./demo.wasm"),
                &[],
                "invalid.run",
                "Invalid",
            ),
        )
        .unwrap();
        fs::write(invalid.join("demo.wasm"), b"not a wasm module").unwrap();

        let mut host = ExtensionHost::new();
        let report = host.load_extensions_dir(&ext_root, &root, "0.1.0");
        assert_eq!(report.loaded, 1);
        assert_eq!(report.failures.len(), 3);
        let failures = report
            .failures
            .iter()
            .map(|failure| failure.message.as_str())
            .collect::<Vec<_>>();
        assert!(failures
            .iter()
            .any(|message| message.contains("relative path")));
        assert!(failures
            .iter()
            .any(|message| message.contains("cannot resolve WASM entry")));
        assert!(failures.iter().any(|message| message.contains("limit")));
        assert!(host.extensions()[0].has_wasm);
        let compile_error = host
            .execute("invalid.run", Value::Null)
            .unwrap_err()
            .to_string();
        assert!(
            compile_error.contains("failed to compile WASM extension"),
            "{compile_error}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn wasm_state_persists_across_commands_and_host_instances() {
        let root = temp_workspace("state");
        let state_dir = temp_workspace("state-dir");
        let first = r#"{"ok":true,"result":{"value":"first"}}"#;
        let second = r#"{"ok":true,"result":{"value":"second"}}"#;
        let wat_source = format!(
            r#"(module
              (import "rustcode" "state_get" (func $get (param i32 i32 i32 i32) (result i32)))
              (import "rustcode" "state_set" (func $set (param i32 i32 i32 i32) (result i32)))
              (memory (export "memory") 1)
              (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0)
              (func (export "rustcode_dispatch") (param i32 i32) (result i64)
                (local $n i32)
                (local.set $n (call $get (i32.const 1024) (i32.const 7) (i32.const 1200) (i32.const 128)))
                (if (result i64) (i32.gt_s (local.get $n) (i32.const 0))
                  (then
                    (i64.or
                      (i64.shl (i64.const 1200) (i64.const 32))
                      (i64.extend_i32_u (local.get $n))))
                  (else
                    (drop (call $set (i32.const 1024) (i32.const 7) (i32.const 1500) (i32.const {})))
                    (i64.or
                      (i64.shl (i64.const 1800) (i64.const 32))
                      (i64.const {})))))
              (data (i32.const 1024) "counter")
              (data (i32.const 1500) "{}")
              (data (i32.const 1800) "{}"))"#,
            second.len(),
            first.len(),
            wat_data(second.as_bytes()),
            wat_data(first.as_bytes()),
        );
        write_extension(
            &root,
            "state-demo",
            &manifest_json(
                "state-demo",
                Some("./demo.wasm"),
                &[],
                "state.demo",
                "State Demo",
            ),
            &wat_source,
        );
        let ext_root = root.join(".rustcode").join("extensions");

        let mut host = ExtensionHost::new();
        host.set_state_dir(state_dir.clone());
        assert_eq!(host.state_dir(), Some(state_dir.as_path()));
        assert_eq!(
            host.load_extensions_dir(&ext_root, &root, "0.1.0").loaded,
            1
        );
        // First call misses, stores the "second" response, and returns "first".
        assert_eq!(
            host.execute("state.demo", Value::Null).unwrap(),
            json!({"value": "first"})
        );
        // Second call reads the stored "second" response from the in-memory state.
        assert_eq!(
            host.execute("state.demo", Value::Null).unwrap(),
            json!({"value": "second"})
        );
        let state_file = state_dir.join(crate::state::STATE_FILE_NAME);
        let persisted = fs::read_to_string(&state_file).unwrap();
        assert!(persisted.contains("counter"), "{persisted}");
        assert!(persisted.contains("second"), "{persisted}");

        // A fresh host sharing the state directory loads the persisted value.
        let mut fresh = ExtensionHost::new();
        fresh.set_state_dir(state_dir.clone());
        assert_eq!(
            fresh.load_extensions_dir(&ext_root, &root, "0.1.0").loaded,
            1
        );
        assert_eq!(
            fresh.execute("state.demo", Value::Null).unwrap(),
            json!({"value": "second"})
        );

        // Without a state directory, a fresh host has no persisted state.
        let mut ephemeral = ExtensionHost::new();
        assert!(ephemeral.state_dir().is_none());
        assert_eq!(
            ephemeral
                .load_extensions_dir(&ext_root, &root, "0.1.0")
                .loaded,
            1
        );
        assert_eq!(
            ephemeral.execute("state.demo", Value::Null).unwrap(),
            json!({"value": "first"})
        );

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&state_dir);
    }

    #[test]
    fn wasm_workspace_state_is_scoped_to_the_workspace_root() {
        let global_dir = temp_workspace("wsstate-global");
        let root_a = temp_workspace("wsstate-a");
        let root_b = temp_workspace("wsstate-b");
        let first = r#"{"ok":true,"result":{"scope":"first"}}"#;
        let second = r#"{"ok":true,"result":{"scope":"second"}}"#;
        let wat_source = format!(
            r#"(module
              (import "rustcode" "workspace_state_get" (func $get (param i32 i32 i32 i32) (result i32)))
              (import "rustcode" "workspace_state_set" (func $set (param i32 i32 i32 i32) (result i32)))
              (memory (export "memory") 1)
              (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0)
              (func (export "rustcode_dispatch") (param i32 i32) (result i64)
                (local $n i32)
                (local.set $n (call $get (i32.const 1024) (i32.const 7) (i32.const 1200) (i32.const 128)))
                (if (result i64) (i32.gt_s (local.get $n) (i32.const 0))
                  (then
                    (i64.or
                      (i64.shl (i64.const 1200) (i64.const 32))
                      (i64.extend_i32_u (local.get $n))))
                  (else
                    (drop (call $set (i32.const 1024) (i32.const 7) (i32.const 1500) (i32.const {})))
                    (i64.or
                      (i64.shl (i64.const 1800) (i64.const 32))
                      (i64.const {})))))
              (data (i32.const 1024) "counter")
              (data (i32.const 1500) "{}")
              (data (i32.const 1800) "{}"))"#,
            second.len(),
            first.len(),
            wat_data(second.as_bytes()),
            wat_data(first.as_bytes()),
        );
        for root in [&root_a, &root_b] {
            write_extension(
                root,
                "ws-state",
                &manifest_json(
                    "ws-state",
                    Some("./demo.wasm"),
                    &[],
                    "wsstate.demo",
                    "Workspace State Demo",
                ),
                &wat_source,
            );
        }
        let ext_a = root_a.join(".rustcode").join("extensions");
        let ext_b = root_b.join(".rustcode").join("extensions");

        let mut host_a = ExtensionHost::new();
        host_a.set_state_dir(global_dir.clone());
        assert_eq!(
            host_a.load_extensions_dir(&ext_a, &root_a, "0.1.0").loaded,
            1
        );
        assert_eq!(
            host_a.execute("wsstate.demo", Value::Null).unwrap(),
            json!({"scope": "first"})
        );
        assert_eq!(
            host_a.execute("wsstate.demo", Value::Null).unwrap(),
            json!({"scope": "second"})
        );
        let file_a = root_a
            .join(".rustcode")
            .join("extension-state")
            .join("extension-state.json");
        assert!(file_a.is_file(), "workspace state file was not created");
        assert!(fs::read_to_string(&file_a).unwrap().contains("second"));
        assert!(
            !global_dir.join("extension-state.json").exists(),
            "workspace_state_set must not touch the global state file"
        );

        // A fresh host for the same workspace root loads the persisted value.
        let mut host_a_fresh = ExtensionHost::new();
        host_a_fresh.set_state_dir(global_dir.clone());
        assert_eq!(
            host_a_fresh
                .load_extensions_dir(&ext_a, &root_a, "0.1.0")
                .loaded,
            1
        );
        assert_eq!(
            host_a_fresh.execute("wsstate.demo", Value::Null).unwrap(),
            json!({"scope": "second"})
        );

        // Another workspace root sharing the same global state dir starts clean.
        let mut host_b = ExtensionHost::new();
        host_b.set_state_dir(global_dir.clone());
        assert_eq!(
            host_b.load_extensions_dir(&ext_b, &root_b, "0.1.0").loaded,
            1
        );
        assert_eq!(
            host_b.execute("wsstate.demo", Value::Null).unwrap(),
            json!({"scope": "first"})
        );
        assert_eq!(
            host_b.execute("wsstate.demo", Value::Null).unwrap(),
            json!({"scope": "second"})
        );
        assert!(root_b
            .join(".rustcode")
            .join("extension-state")
            .join("extension-state.json")
            .is_file());

        for dir in [global_dir, root_a, root_b] {
            let _ = fs::remove_dir_all(dir);
        }
    }
}
