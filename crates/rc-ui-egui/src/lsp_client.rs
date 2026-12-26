//! GUI-side LSP manager: diagnostics index, debounced document versions,
//! stale-response filtering, and hover/document-highlight/document-link/
//! completion/lazy completion-resolve/definition/references, formatting,
//! rename and code-action requests.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rc_lsp::{path_to_uri, rust_analyzer_command, uri_to_path, LspService, ServiceEvent};
use rc_syntax::SymbolKind;
use serde_json::{json, Value};

/// Documents at or above this character count use viewport range requests
/// instead of materializing a full semantic-token payload.
const SEMANTIC_TOKENS_FULL_CHAR_LIMIT: usize = 400_000;
const SEMANTIC_TOKEN_RANGE_MAX_INTERVALS: usize = 24;
const SEMANTIC_TOKEN_RANGE_MAX_LINES: usize = 6_000;
const SEMANTIC_TOKEN_RANGE_MAX_CONTIGUOUS_LINES: u32 = 2_000;
const MAX_DOCUMENT_HIGHLIGHTS: usize = 2_048;
const MAX_SELECTION_RANGE_POSITIONS: usize = 256;
const MAX_SELECTION_RANGE_DEPTH: usize = 64;
const MAX_DOCUMENT_LINKS: usize = 4_096;
const MAX_CALL_HIERARCHY_ITEMS: usize = 128;
const MAX_CALL_HIERARCHY_CALLS: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextDocumentSyncMode {
    None,
    Full,
    Incremental,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct IncrementalTextChange {
    start_line: u32,
    start_character: u32,
    end_line: u32,
    end_character: u32,
    text: String,
}

/// One LSP diagnostic (0-based line/character, UTF-16 columns).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub start_line: u32,
    pub start_character: u32,
    pub end_line: u32,
    pub end_character: u32,
    pub severity: i64,
    pub message: String,
}

/// Semantic category of a `textDocument/documentHighlight` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocumentHighlightKind {
    Text,
    Read,
    Write,
}

/// One occurrence returned by `textDocument/documentHighlight` (UTF-16 range).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentHighlight {
    pub start_line: u32,
    pub start_character: u32,
    pub end_line: u32,
    pub end_character: u32,
    pub kind: DocumentHighlightKind,
}

/// UTF-16 LSP range used by completion text edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompletionEditRange {
    pub start_line: u32,
    pub start_character: u32,
    pub end_line: u32,
    pub end_character: u32,
}

/// One completion item.
#[derive(Debug, Clone, PartialEq)]
pub struct CompletionItem {
    pub label: String,
    pub detail: String,
    pub insert_text: String,
    /// LSP `insertTextFormat`: 1 = plain text, 2 = snippet.
    pub insert_text_format: i64,
    pub kind: i64,
    /// Documentation included directly on the completion item or returned by
    /// `completionItem/resolve` (string or MarkupContent).
    pub documentation: Option<String>,
    /// Same-document edits applied atomically with the completion insertion
    /// (typically auto-imports returned directly or by resolve).
    pub additional_edits: Vec<LspTextEdit>,
    /// Optional server command executed after the completion is applied.
    pub command: Option<LspCommand>,
    /// Server-provided plain TextEdit range for the primary insertion.
    pub edit_range: Option<CompletionEditRange>,
    /// `InsertReplaceEdit.insert` and `.replace` ranges when advertised.
    pub insert_range: Option<CompletionEditRange>,
    pub replace_range: Option<CompletionEditRange>,
    /// Characters that accept the selected completion before being inserted.
    pub commit_characters: Vec<char>,
    /// Original LSP item, preserved so lazy resolution sends back server data.
    pub(crate) raw: Value,
    pub(crate) resolve_attempted: bool,
}

/// Current completion popup state.
#[derive(Debug, Clone)]
pub struct CompletionState {
    pub items: Vec<CompletionItem>,
    pub selected: usize,
    /// Number of characters in the word prefix replaced on acceptance.
    pub prefix_chars: usize,
}

/// One parameter in a signature-help item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignatureParameter {
    pub label: String,
    pub documentation: Option<String>,
    /// Character offsets into the owning signature label for `[start, end]`
    /// parameter labels or a located string label.
    pub highlight: Option<(usize, usize)>,
}

/// One callable signature returned by `textDocument/signatureHelp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignatureItem {
    pub label: String,
    pub documentation: Option<String>,
    pub parameters: Vec<SignatureParameter>,
}

/// Current signature-help popup state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignatureHelpState {
    pub signatures: Vec<SignatureItem>,
    pub active_signature: usize,
    pub active_parameter: usize,
}

/// One relative-encoded LSP semantic token (0-based line/start are stored per line).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticToken {
    /// UTF-16 offset from the beginning of the line.
    pub start_utf16: u32,
    /// UTF-16 length; semantic tokens are requested without multiline support.
    pub length_utf16: u32,
    /// Index into [`SemanticTokensLegend::token_types`].
    pub token_type: u32,
    /// Bitmask indexed by [`SemanticTokensLegend::token_modifiers`].
    pub modifiers: u32,
}

/// Semantic tokens grouped by line for O(log n) lookup while rendering.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SemanticTokensDocument {
    pub lines: BTreeMap<u32, Vec<SemanticToken>>,
    /// Relative 5-tuples retained for LSP `full/delta` edit application.
    pub(crate) data: Vec<u32>,
    /// Server result id used as `previousResultId` by the next delta request.
    pub(crate) result_id: Option<String>,
}

impl SemanticTokensDocument {
    pub fn result_id(&self) -> Option<&str> {
        self.result_id.as_deref()
    }
}

/// Server's semantic token legend from `initialize`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SemanticTokensLegend {
    pub token_types: Vec<String>,
    pub token_modifiers: Vec<String>,
}

/// A UTF-16 LSP range used by document and workspace symbols.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LspPositionRange {
    pub start_line: u32,
    pub start_character: u32,
    pub end_line: u32,
    pub end_character: u32,
}

/// One node of a `textDocument/selectionRange` hierarchy (UTF-16).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspSelectionRange {
    pub range: LspPositionRange,
    pub parent: Option<Box<LspSelectionRange>>,
}

/// One `textDocument/documentLink` entry (UTF-16 range plus optional target).
#[derive(Debug, Clone, PartialEq)]
pub struct LspDocumentLink {
    pub range: LspPositionRange,
    pub target: Option<String>,
    pub tooltip: Option<String>,
    pub(crate) raw: Value,
}

/// One `textDocument/prepareCallHierarchy` / call direction endpoint.
#[derive(Debug, Clone, PartialEq)]
pub struct LspCallHierarchyItem {
    pub name: String,
    pub kind: SymbolKind,
    pub detail: Option<String>,
    pub path: PathBuf,
    pub range: LspPositionRange,
    pub selection_range: LspPositionRange,
    pub(crate) raw: Value,
}

/// One incoming or outgoing call edge with the server-supplied call ranges.
#[derive(Debug, Clone, PartialEq)]
pub struct LspCallHierarchyCall {
    pub item: LspCallHierarchyItem,
    pub from_ranges: Vec<LspPositionRange>,
}

/// A hierarchical `textDocument/documentSymbol` result item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspDocumentSymbol {
    pub name: String,
    pub detail: Option<String>,
    pub kind: SymbolKind,
    pub range: LspPositionRange,
    pub selection_range: LspPositionRange,
    pub children: Vec<LspDocumentSymbol>,
}

/// One `textDocument/foldingRange` item (0-based inclusive line range).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspFoldingRange {
    pub start_line: u32,
    pub end_line: u32,
    pub kind: Option<String>,
    pub collapsed_text: Option<String>,
}

/// One `workspace/symbol` result with a resolved file location.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspWorkspaceSymbol {
    pub name: String,
    pub kind: SymbolKind,
    pub path: PathBuf,
    pub line: u32,
    pub utf16_column: u32,
    /// False when the server returned only a URI and a lazy
    /// `workspaceSymbol/resolve` request is required for the range.
    pub resolved: bool,
}

#[derive(Debug, Clone)]
struct WorkspaceSymbolCandidate {
    symbol: LspWorkspaceSymbol,
    raw: Value,
}

/// A text edit using LSP's UTF-16 positions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspTextEdit {
    pub start_line: u32,
    pub start_character: u32,
    pub end_line: u32,
    pub end_character: u32,
    pub new_text: String,
}

/// A workspace edit keyed by canonical local path.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceEdit {
    pub changes: BTreeMap<PathBuf, Vec<LspTextEdit>>,
}

/// A resolved reference location.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct LspLocation {
    pub path: PathBuf,
    pub line: u32,
    pub utf16_column: u32,
}

/// A workspace command returned with a code action.
#[derive(Debug, Clone, PartialEq)]
pub struct LspCommand {
    pub title: String,
    pub command: String,
    pub arguments: Vec<Value>,
}

/// A code action ready for the quick-fix picker.
#[derive(Debug, Clone, PartialEq)]
pub struct CodeActionItem {
    pub title: String,
    pub kind: Option<String>,
    pub is_preferred: bool,
    pub edit: Option<WorkspaceEdit>,
    pub command: Option<LspCommand>,
}

/// Actions the UI must execute after processing an LSP event.
#[derive(Debug, Clone, PartialEq)]
pub enum LspAction {
    /// Initialization completed; synchronize the active document.
    SyncActive,
    /// Jump to a definition (UTF-16 column).
    GotoDefinition {
        path: PathBuf,
        line: u32,
        utf16_column: u32,
    },
    /// Open the references picker.
    ShowReferences { locations: Vec<LspLocation> },
    /// Apply formatting/rename edits to one or more files.
    ApplyWorkspaceEdit {
        changes: BTreeMap<PathBuf, Vec<LspTextEdit>>,
        label: String,
    },
    /// Formatting requested by `editor.formatOnSave`; the editor saves after
    /// applying any changes, or saves the original text when `error` is set.
    FormattingForSave {
        path: PathBuf,
        changes: BTreeMap<PathBuf, Vec<LspTextEdit>>,
        error: Option<String>,
    },
    /// Server validated rename position; `None` range asks for the local
    /// word-at-cursor fallback (`defaultBehavior: true`).
    PrepareRename {
        path: PathBuf,
        range: Option<LspPositionRange>,
        placeholder: Option<String>,
    },
    /// Open the quick-fix picker.
    ShowCodeActions { actions: Vec<CodeActionItem> },
    /// Workspace symbol results for the matching palette query.
    ShowWorkspaceSymbols {
        query: String,
        symbols: Vec<LspWorkspaceSymbol>,
        error: Option<String>,
    },
    /// A lazy `workspaceSymbol/resolve` response for one indexed entry.
    WorkspaceSymbolResolved {
        query: String,
        index: usize,
        result: Result<LspWorkspaceSymbol, String>,
    },
    /// Selection-range chains returned for the requested UTF-16 positions.
    SelectionRanges {
        path: PathBuf,
        version: i32,
        positions: Vec<(u32, u32)>,
        chains: Vec<Vec<LspPositionRange>>,
        error: Option<String>,
    },
    /// Result of lazily resolving one document link.
    DocumentLinkResolved {
        path: PathBuf,
        index: usize,
        target: Option<String>,
        error: Option<String>,
    },
    /// Prepared call-hierarchy roots at the requested document position.
    ShowCallHierarchy {
        path: PathBuf,
        items: Vec<LspCallHierarchyItem>,
        error: Option<String>,
    },
    /// Incoming or outgoing calls for one selected call-hierarchy root/item.
    ShowCallHierarchyCalls {
        path: PathBuf,
        incoming: bool,
        source: LspCallHierarchyItem,
        calls: Vec<LspCallHierarchyCall>,
        error: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequestFamily {
    Hover,
    DocumentHighlights,
    DocumentLinks,
    DocumentLinkResolve,
    SelectionRanges,
    CallHierarchy,
    CallHierarchyCalls,
    Completion,
    CompletionResolve,
    DocumentSymbols,
    FoldingRanges,
    WorkspaceSymbols,
    SemanticTokens,
    SemanticTokensRange,
    SignatureHelp,
    Definition,
    References,
    Formatting,
    RangeFormatting,
    Rename,
    CodeAction,
    ExecuteCommand,
}

#[derive(Debug, Clone)]
enum PendingKind {
    Hover,
    DocumentHighlights,
    DocumentLinks,
    DocumentLinkResolve {
        index: usize,
    },
    PrepareCallHierarchy,
    CallHierarchyIncoming {
        source: LspCallHierarchyItem,
    },
    CallHierarchyOutgoing {
        source: LspCallHierarchyItem,
    },
    SelectionRanges {
        positions: Vec<(u32, u32)>,
    },
    Completion {
        prefix_chars: usize,
    },
    CompletionResolve {
        item_index: usize,
        generation: u64,
    },
    DocumentSymbols,
    FoldingRanges,
    WorkspaceSymbols {
        generation: u64,
        query: String,
    },
    WorkspaceSymbolResolve {
        generation: u64,
        query: String,
        index: usize,
    },
    SemanticTokensFull,
    SemanticTokensDelta,
    SemanticTokensRange {
        start_line: u32,
        end_line: u32,
    },
    SignatureHelp,
    Definition,
    References,
    Formatting,
    FormattingForSave,
    RangeFormatting,
    Rename,
    PrepareRename,
    CodeActions,
    ExecuteCommand {
        title: String,
    },
}

impl PendingKind {
    fn family(&self) -> RequestFamily {
        match self {
            PendingKind::Hover => RequestFamily::Hover,
            PendingKind::DocumentHighlights => RequestFamily::DocumentHighlights,
            PendingKind::DocumentLinks => RequestFamily::DocumentLinks,
            PendingKind::DocumentLinkResolve { .. } => RequestFamily::DocumentLinkResolve,
            PendingKind::SelectionRanges { .. } => RequestFamily::SelectionRanges,
            PendingKind::PrepareCallHierarchy => RequestFamily::CallHierarchy,
            PendingKind::CallHierarchyIncoming { .. }
            | PendingKind::CallHierarchyOutgoing { .. } => RequestFamily::CallHierarchyCalls,
            PendingKind::Completion { .. } => RequestFamily::Completion,
            PendingKind::CompletionResolve { .. } => RequestFamily::CompletionResolve,
            PendingKind::DocumentSymbols => RequestFamily::DocumentSymbols,
            PendingKind::FoldingRanges => RequestFamily::FoldingRanges,
            PendingKind::WorkspaceSymbols { .. } | PendingKind::WorkspaceSymbolResolve { .. } => {
                RequestFamily::WorkspaceSymbols
            }
            PendingKind::SemanticTokensFull | PendingKind::SemanticTokensDelta => {
                RequestFamily::SemanticTokens
            }
            PendingKind::SemanticTokensRange { .. } => RequestFamily::SemanticTokensRange,
            PendingKind::SignatureHelp => RequestFamily::SignatureHelp,
            PendingKind::Definition => RequestFamily::Definition,
            PendingKind::References => RequestFamily::References,
            PendingKind::Formatting | PendingKind::FormattingForSave => RequestFamily::Formatting,
            PendingKind::RangeFormatting => RequestFamily::RangeFormatting,
            PendingKind::Rename | PendingKind::PrepareRename => RequestFamily::Rename,
            PendingKind::CodeActions => RequestFamily::CodeAction,
            PendingKind::ExecuteCommand { .. } => RequestFamily::ExecuteCommand,
        }
    }
}

#[derive(Debug, Clone)]
struct PendingRequest {
    kind: PendingKind,
    path: PathBuf,
    version: i32,
}

#[derive(Debug, Clone)]
struct LspLaunchConfig {
    name: String,
    command: PathBuf,
    args: Vec<String>,
    env: BTreeMap<String, String>,
    initialization_options: Option<Value>,
    cwd: PathBuf,
    root: PathBuf,
}

/// Editor-owned LSP state.
pub struct LspManager {
    service: Option<LspService>,
    next_id: u64,
    pending: HashMap<u64, PendingRequest>,
    versions: HashMap<PathBuf, i32>,
    opened: HashSet<PathBuf>,
    text_document_sync: TextDocumentSyncMode,
    synced_text: HashMap<PathBuf, String>,
    incremental_changes_sent: u64,
    full_changes_sent: u64,
    pub ready: bool,
    pub status: String,
    pub diagnostics: HashMap<PathBuf, Vec<Diagnostic>>,
    pub hover: Option<String>,
    document_highlight_provider: bool,
    document_highlights: HashMap<PathBuf, Vec<DocumentHighlight>>,
    document_link_provider: bool,
    document_link_resolve_provider: bool,
    document_links: HashMap<PathBuf, Vec<LspDocumentLink>>,
    selection_range_provider: bool,
    call_hierarchy_provider: bool,
    pub completions: Option<CompletionState>,
    pub signature_help: Option<SignatureHelpState>,
    completion_resolve_provider: bool,
    completion_provider_available: bool,
    completion_trigger_characters: Vec<String>,
    document_formatting_provider: bool,
    document_range_formatting_provider: bool,
    rename_provider: bool,
    rename_prepare_provider: bool,
    completion_path: Option<PathBuf>,
    completion_generation: u64,
    /// Local completion items (for example extension snippets) merged ahead
    /// of the next LSP completion response for the current request.
    local_completion_items: Vec<CompletionItem>,
    document_symbol_provider: bool,
    document_symbols: HashMap<PathBuf, Vec<LspDocumentSymbol>>,
    document_symbols_generation: u64,
    folding_range_provider: bool,
    folding_ranges: HashMap<PathBuf, Vec<LspFoldingRange>>,
    folding_ranges_generation: u64,
    workspace_symbol_provider: bool,
    workspace_symbol_resolve_provider: bool,
    workspace_symbol_generation: u64,
    workspace_symbol_query: String,
    workspace_symbol_candidates: Vec<WorkspaceSymbolCandidate>,
    semantic_tokens_legend: Option<SemanticTokensLegend>,
    semantic_tokens: HashMap<PathBuf, SemanticTokensDocument>,
    semantic_tokens_stale: HashSet<PathBuf>,
    semantic_tokens_delta_provider: bool,
    semantic_tokens_range_provider: bool,
    semantic_tokens_partial: HashSet<PathBuf>,
    semantic_tokens_ranges: HashMap<PathBuf, Vec<(u32, u32)>>,
    semantic_tokens_range_inflight: HashMap<PathBuf, (u32, u32)>,
    semantic_tokens_delta_updates: u64,
    semantic_tokens_delta_fallbacks: u64,
    semantic_tokens_range_updates: u64,
    semantic_tokens_range_evictions: u64,
    signature_trigger_characters: Vec<String>,
    signature_retrigger_characters: Vec<String>,
    stale_dropped: usize,
    launch: Option<LspLaunchConfig>,
    restart_attempt: u32,
    next_restart_at: Option<Instant>,
    restart_count: u64,
    probe_until: Option<Instant>,
}

impl std::fmt::Debug for LspManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LspManager")
            .field("ready", &self.ready)
            .field("pending", &self.pending.len())
            .field("diagnostics_files", &self.diagnostics.len())
            .field("stale_dropped", &self.stale_dropped)
            .finish_non_exhaustive()
    }
}

impl LspManager {
    pub(crate) fn disabled(status: impl Into<String>) -> Self {
        Self {
            service: None,
            next_id: 1,
            pending: HashMap::new(),
            versions: HashMap::new(),
            opened: HashSet::new(),
            text_document_sync: TextDocumentSyncMode::Full,
            synced_text: HashMap::new(),
            incremental_changes_sent: 0,
            full_changes_sent: 0,
            ready: false,
            status: status.into(),
            diagnostics: HashMap::new(),
            hover: None,
            document_highlight_provider: false,
            document_highlights: HashMap::new(),
            document_link_provider: false,
            document_link_resolve_provider: false,
            document_links: HashMap::new(),
            selection_range_provider: false,
            call_hierarchy_provider: false,
            completions: None,
            signature_help: None,
            completion_resolve_provider: false,
            completion_provider_available: false,
            completion_trigger_characters: Vec::new(),
            document_formatting_provider: false,
            document_range_formatting_provider: false,
            rename_provider: false,
            rename_prepare_provider: false,
            completion_path: None,
            completion_generation: 0,
            local_completion_items: Vec::new(),
            document_symbol_provider: false,
            document_symbols: HashMap::new(),
            document_symbols_generation: 0,
            folding_range_provider: false,
            folding_ranges: HashMap::new(),
            folding_ranges_generation: 0,
            workspace_symbol_provider: false,
            workspace_symbol_resolve_provider: false,
            workspace_symbol_generation: 0,
            workspace_symbol_query: String::new(),
            workspace_symbol_candidates: Vec::new(),
            semantic_tokens_legend: None,
            semantic_tokens: HashMap::new(),
            semantic_tokens_stale: HashSet::new(),
            semantic_tokens_delta_provider: false,
            semantic_tokens_range_provider: false,
            semantic_tokens_partial: HashSet::new(),
            semantic_tokens_ranges: HashMap::new(),
            semantic_tokens_range_inflight: HashMap::new(),
            semantic_tokens_delta_updates: 0,
            semantic_tokens_delta_fallbacks: 0,
            semantic_tokens_range_updates: 0,
            semantic_tokens_range_evictions: 0,
            signature_trigger_characters: vec!["(".into(), ",".into()],
            signature_retrigger_characters: Vec::new(),
            stale_dropped: 0,
            launch: None,
            restart_attempt: 0,
            next_restart_at: None,
            restart_count: 0,
            probe_until: None,
        }
    }

    /// Start the built-in rust-analyzer route for a Cargo workspace.
    pub fn start(root: &Path, _active_path: &Path) -> Self {
        if std::env::var_os("RUSTCODE_NO_LSP").is_some() {
            return Self::disabled("LSP is disabled");
        }
        if !root.join("Cargo.toml").is_file() {
            return Self::disabled("No language server is configured for the current workspace");
        }
        Self::start_command_with_options(
            root,
            "rust-analyzer",
            rust_analyzer_command(),
            Vec::new(),
            BTreeMap::new(),
            None,
        )
    }

    /// Start a configured stdio language server in the workspace root.
    pub fn start_command(
        root: &Path,
        name: impl Into<String>,
        command: PathBuf,
        args: Vec<String>,
    ) -> Self {
        Self::start_command_with_options(root, name, command, args, BTreeMap::new(), None)
    }

    /// Start a configured server with environment overlays and
    /// `initializationOptions` passed through to the initialize request.
    pub fn start_command_with_options(
        root: &Path,
        name: impl Into<String>,
        command: PathBuf,
        args: Vec<String>,
        env: BTreeMap<String, String>,
        initialization_options: Option<Value>,
    ) -> Self {
        if std::env::var_os("RUSTCODE_NO_LSP").is_some() {
            return Self::disabled("LSP is disabled");
        }
        let name = name.into();
        let launch = LspLaunchConfig {
            name: name.clone(),
            command,
            args,
            env,
            initialization_options,
            cwd: root.to_path_buf(),
            root: root.to_path_buf(),
        };
        let mut manager = Self::disabled("");
        manager.launch = Some(launch.clone());
        match LspService::spawn_with_options(
            &launch.command,
            &launch.args,
            Some(&launch.cwd),
            &launch.root,
            &launch.env,
            launch.initialization_options.as_ref(),
        ) {
            Ok(service) => {
                manager.service = Some(service);
                manager.ready = false;
                manager.status = format!("{name} is starting…");
            }
            Err(error) => {
                manager.restart_attempt = 1;
                let delay = restart_backoff(1);
                manager.next_restart_at = Some(Instant::now() + delay);
                manager.status = format!(
                    "{name} failed to start; retrying in {} ms: {error}",
                    delay.as_millis()
                );
            }
        }
        manager
    }

    fn configured_server_name(&self) -> &str {
        self.launch
            .as_ref()
            .map(|launch| launch.name.as_str())
            .unwrap_or("Language server")
    }

    /// Whether a live worker is starting/finishing or a response is pending.
    pub fn has_immediate_activity(&self) -> bool {
        let service_exited = self.service.as_ref().is_some_and(LspService::is_finished);
        let service_waiting = self.service.as_ref().is_some_and(|service| {
            !service.is_finished() && (!self.ready || !self.pending.is_empty())
        });
        service_exited || service_waiting
    }

    pub fn busy(&self) -> bool {
        self.has_immediate_activity()
            || self.next_restart_at.is_some()
            || self.probe_until.is_some()
    }

    pub fn restart_count(&self) -> u64 {
        self.restart_count
    }

    pub fn service_pid(&self) -> Option<u32> {
        self.service.as_ref().and_then(|service| service.pid)
    }

    /// Clear the popup and cancel any in-flight completion or lazy resolution.
    pub fn clear_completions(&mut self) {
        self.completions = None;
        self.completion_path = None;
        self.local_completion_items.clear();
        self.completion_generation = self.completion_generation.wrapping_add(1);
        self.cancel_family(RequestFamily::Completion);
        self.cancel_family(RequestFamily::CompletionResolve);
    }

    /// Whether the popup currently contains only locally produced items and
    /// no merged LSP suggestions. Used to refresh an auto-opened snippet popup
    /// as the user keeps typing.
    pub fn completions_are_local_only(&self) -> bool {
        let Some(state) = self.completions.as_ref() else {
            return false;
        };
        !self.local_completion_items.is_empty()
            && state.items.len() == self.local_completion_items.len()
            && state
                .items
                .iter()
                .zip(self.local_completion_items.iter())
                .all(|(shown, local)| {
                    shown.label == local.label && shown.insert_text == local.insert_text
                })
    }

    /// Publish locally produced completion items (such as extension snippets)
    /// immediately, before an optional LSP response arrives. If an LSP request
    /// is pending, its response will be appended after these items while
    /// keeping local selection indices stable. Items must already carry an
    /// explicit edit range when their replacement is not the common prefix.
    pub fn set_local_completions(
        &mut self,
        path: &Path,
        items: Vec<CompletionItem>,
        prefix_chars: usize,
    ) {
        self.local_completion_items = items;
        if self.local_completion_items.is_empty() {
            return;
        }
        self.completion_generation = self.completion_generation.wrapping_add(1);
        self.cancel_family(RequestFamily::CompletionResolve);
        self.completion_path = Some(path.to_path_buf());
        let count = self.local_completion_items.len();
        self.completions = Some(CompletionState {
            items: self.local_completion_items.clone(),
            selected: 0,
            prefix_chars,
        });
        self.status = format!("{count} snippets");
    }

    fn clear_semantic_tokens(&mut self) {
        self.semantic_tokens.clear();
        self.semantic_tokens_stale.clear();
        self.semantic_tokens_partial.clear();
        self.semantic_tokens_ranges.clear();
        self.semantic_tokens_range_inflight.clear();
        self.semantic_tokens_legend = None;
        self.semantic_tokens_delta_provider = false;
        self.semantic_tokens_range_provider = false;
    }

    fn clear_symbol_caches(&mut self) {
        self.document_highlight_provider = false;
        self.document_highlights.clear();
        self.document_link_provider = false;
        self.document_link_resolve_provider = false;
        self.document_links.clear();
        self.selection_range_provider = false;
        self.call_hierarchy_provider = false;
        self.document_symbol_provider = false;
        self.document_symbols.clear();
        self.document_symbols_generation = self.document_symbols_generation.wrapping_add(1);
        self.folding_range_provider = false;
        self.folding_ranges.clear();
        self.folding_ranges_generation = self.folding_ranges_generation.wrapping_add(1);
        self.workspace_symbol_provider = false;
        self.workspace_symbol_resolve_provider = false;
        self.workspace_symbol_generation = self.workspace_symbol_generation.wrapping_add(1);
        self.workspace_symbol_query.clear();
        self.workspace_symbol_candidates.clear();
    }

    pub fn supports_document_highlights(&self) -> bool {
        self.ready && self.document_highlight_provider
    }

    pub fn has_document_highlights(&self) -> bool {
        !self.document_highlights.is_empty()
    }

    pub fn document_highlights_for(&self, path: &Path) -> Option<&[DocumentHighlight]> {
        self.document_highlights.get(path).map(Vec::as_slice)
    }

    pub fn document_version(&self, path: &Path) -> Option<i32> {
        self.versions.get(path).copied()
    }

    pub fn clear_document_highlights(&mut self) {
        self.cancel_family(RequestFamily::DocumentHighlights);
        self.document_highlights.clear();
    }

    pub fn supports_document_links(&self) -> bool {
        self.ready && self.document_link_provider
    }

    pub fn supports_document_link_resolve(&self) -> bool {
        self.supports_document_links() && self.document_link_resolve_provider
    }

    pub fn document_links_for(&self, path: &Path) -> Option<&[LspDocumentLink]> {
        self.document_links.get(path).map(Vec::as_slice)
    }

    #[cfg(test)]
    pub(crate) fn set_document_links_for_test(&mut self, path: &Path, links: Vec<LspDocumentLink>) {
        self.document_link_provider = true;
        if links.is_empty() {
            self.document_links.remove(path);
        } else {
            self.document_links.insert(path.to_path_buf(), links);
        }
    }

    pub fn request_document_links(&mut self, path: &Path) -> bool {
        if !self.supports_document_links() || self.service.is_none() {
            return false;
        }
        self.document_links.remove(path);
        self.send_request(
            "textDocument/documentLink",
            json!({ "textDocument": { "uri": path_to_uri(path) } }),
            path,
            PendingKind::DocumentLinks,
        )
    }

    pub fn request_document_link_resolve(&mut self, path: &Path, index: usize) -> bool {
        if !self.supports_document_link_resolve() || self.service.is_none() {
            return false;
        }
        let Some(raw) = self
            .document_links
            .get(path)
            .and_then(|links| links.get(index))
            .map(|link| link.raw.clone())
        else {
            return false;
        };
        self.send_request(
            "documentLink/resolve",
            raw,
            path,
            PendingKind::DocumentLinkResolve { index },
        )
    }

    pub fn supports_selection_ranges(&self) -> bool {
        self.ready && self.selection_range_provider
    }

    pub fn supports_call_hierarchy(&self) -> bool {
        self.ready && self.call_hierarchy_provider
    }

    pub fn cancel_call_hierarchy(&mut self) {
        self.cancel_family(RequestFamily::CallHierarchy);
        self.cancel_family(RequestFamily::CallHierarchyCalls);
    }

    pub fn request_prepare_call_hierarchy(
        &mut self,
        path: &Path,
        line: u32,
        utf16_character: u32,
    ) -> bool {
        if !self.supports_call_hierarchy() || self.service.is_none() {
            return false;
        }
        self.send_request(
            "textDocument/prepareCallHierarchy",
            json!({
                "textDocument": { "uri": path_to_uri(path) },
                "position": { "line": line, "character": utf16_character },
            }),
            path,
            PendingKind::PrepareCallHierarchy,
        )
    }

    pub fn request_call_hierarchy_calls(
        &mut self,
        document_path: &Path,
        source: &LspCallHierarchyItem,
        incoming: bool,
    ) -> bool {
        if !self.supports_call_hierarchy() || self.service.is_none() {
            return false;
        }
        let (method, kind) = if incoming {
            (
                "callHierarchy/incomingCalls",
                PendingKind::CallHierarchyIncoming {
                    source: source.clone(),
                },
            )
        } else {
            (
                "callHierarchy/outgoingCalls",
                PendingKind::CallHierarchyOutgoing {
                    source: source.clone(),
                },
            )
        };
        self.send_request(
            method,
            json!({ "item": source.raw.clone() }),
            document_path,
            kind,
        )
    }

    /// Request one or more selection-range chains (UTF-16 positions).
    /// Replacing the family cancels a still-pending request for an older caret.
    pub fn request_selection_ranges(&mut self, path: &Path, positions: &[(u32, u32)]) -> bool {
        if !self.supports_selection_ranges()
            || self.service.is_none()
            || positions.is_empty()
            || positions.len() > MAX_SELECTION_RANGE_POSITIONS
        {
            return false;
        }
        let positions_json: Vec<Value> = positions
            .iter()
            .map(|&(line, character)| json!({ "line": line, "character": character }))
            .collect();
        self.send_request(
            "textDocument/selectionRange",
            json!({
                "textDocument": { "uri": path_to_uri(path) },
                "positions": positions_json,
            }),
            path,
            PendingKind::SelectionRanges {
                positions: positions.to_vec(),
            },
        )
    }

    pub fn document_symbols_for(&self, path: &Path) -> Option<&[LspDocumentSymbol]> {
        self.document_symbols.get(path).map(Vec::as_slice)
    }

    pub fn document_symbols_generation(&self) -> u64 {
        self.document_symbols_generation
    }

    pub fn supports_folding_ranges(&self) -> bool {
        self.folding_range_provider
    }

    pub fn folding_ranges_for(&self, path: &Path) -> Option<&[LspFoldingRange]> {
        self.folding_ranges.get(path).map(Vec::as_slice)
    }

    pub fn folding_ranges_generation(&self) -> u64 {
        self.folding_ranges_generation
    }

    #[cfg(test)]
    pub(crate) fn set_folding_ranges_for_test(
        &mut self,
        path: &Path,
        ranges: Vec<LspFoldingRange>,
    ) {
        self.folding_ranges.insert(path.to_path_buf(), ranges);
        self.folding_ranges_generation = self.folding_ranges_generation.wrapping_add(1);
    }

    pub fn supports_workspace_symbols(&self) -> bool {
        self.workspace_symbol_provider
    }

    pub fn supports_workspace_symbol_resolve(&self) -> bool {
        self.workspace_symbol_resolve_provider && self.workspace_symbol_provider
    }

    /// Whether the initialized server advertised incremental text sync.
    pub fn supports_incremental_sync(&self) -> bool {
        self.text_document_sync == TextDocumentSyncMode::Incremental
    }

    pub fn incremental_changes_sent(&self) -> u64 {
        self.incremental_changes_sent
    }

    pub fn full_changes_sent(&self) -> u64 {
        self.full_changes_sent
    }

    pub fn supports_rename(&self) -> bool {
        self.rename_provider
    }

    pub fn supports_prepare_rename(&self) -> bool {
        self.rename_prepare_provider
    }

    pub fn supports_formatting(&self) -> bool {
        self.document_formatting_provider
    }

    pub fn supports_range_formatting(&self) -> bool {
        self.document_range_formatting_provider
    }

    #[cfg(test)]
    pub(crate) fn set_document_symbols_for_test(
        &mut self,
        path: &Path,
        symbols: Vec<LspDocumentSymbol>,
    ) {
        self.document_symbols.insert(path.to_path_buf(), symbols);
        self.document_symbols_generation = self.document_symbols_generation.wrapping_add(1);
    }

    pub fn semantic_tokens_for(&self, path: &Path) -> Option<&SemanticTokensDocument> {
        if self.semantic_tokens_stale.contains(path) {
            return None;
        }
        self.semantic_tokens.get(path)
    }

    /// Whether the initialized server advertised `semanticTokensProvider.full.delta`.
    pub fn semantic_tokens_delta_supported(&self) -> bool {
        self.semantic_tokens_delta_provider
    }

    /// Number of semantic-token deltas applied successfully.
    pub fn semantic_tokens_delta_updates(&self) -> u64 {
        self.semantic_tokens_delta_updates
    }

    /// Number of semantic-token range intervals evicted to keep the cache bounded.
    pub fn semantic_tokens_range_evictions(&self) -> u64 {
        self.semantic_tokens_range_evictions
    }

    /// Number of delta responses that were rejected or failed and fell back to full.
    pub fn semantic_tokens_delta_fallbacks(&self) -> u64 {
        self.semantic_tokens_delta_fallbacks
    }

    pub fn semantic_tokens_range_supported(&self) -> bool {
        self.semantic_tokens_range_provider
    }

    pub fn semantic_tokens_range_updates(&self) -> u64 {
        self.semantic_tokens_range_updates
    }

    pub fn semantic_tokens_uses_ranges(&self, path: &Path) -> bool {
        self.semantic_tokens_partial.contains(path)
    }

    pub fn semantic_tokens_legend(&self) -> Option<&SemanticTokensLegend> {
        self.semantic_tokens_legend.as_ref()
    }

    pub fn semantic_tokens_for_line(
        &self,
        path: &Path,
        line: u32,
    ) -> Option<(&[SemanticToken], &SemanticTokensLegend)> {
        if self.semantic_tokens_stale.contains(path) {
            return None;
        }
        let legend = self.semantic_tokens_legend.as_ref()?;
        let tokens = self.semantic_tokens.get(path)?.lines.get(&line)?.as_slice();
        Some((tokens, legend))
    }

    /// Select full/delta versus viewport-range semantic tokens for a document.
    /// Returns `true` when the caller should defer to explicit range requests.
    fn configure_semantic_token_mode(&mut self, path: &Path, text: &str, mark_stale: bool) -> bool {
        self.semantic_tokens_ranges.remove(path);
        self.semantic_tokens_range_inflight.remove(path);
        let use_ranges = self.semantic_tokens_range_provider
            && text.chars().count() >= SEMANTIC_TOKENS_FULL_CHAR_LIMIT;
        if use_ranges {
            self.semantic_tokens_partial.insert(path.to_path_buf());
            self.semantic_tokens.remove(path);
            self.semantic_tokens_stale.remove(path);
        } else {
            self.semantic_tokens_partial.remove(path);
            if mark_stale {
                self.semantic_tokens_stale.insert(path.to_path_buf());
            } else {
                self.semantic_tokens.remove(path);
                self.semantic_tokens_stale.remove(path);
            }
        }
        use_ranges
    }

    fn schedule_restart(&mut self, reason: Option<String>) {
        self.ready = false;
        self.pending.clear();
        self.clear_completions();
        self.clear_symbol_caches();
        self.clear_semantic_tokens();
        self.completion_resolve_provider = false;
        self.completion_provider_available = false;
        self.completion_trigger_characters.clear();
        self.document_formatting_provider = false;
        self.document_range_formatting_provider = false;
        self.rename_provider = false;
        self.rename_prepare_provider = false;
        self.probe_until = None;
        self.restart_attempt = self.restart_attempt.saturating_add(1);
        let delay = restart_backoff(self.restart_attempt);
        self.next_restart_at = Some(Instant::now() + delay);
        self.status = match reason {
            Some(error) => format!(
                "LSP exited unexpectedly: {error}; restarting in {} ms",
                delay.as_millis()
            ),
            None => format!(
                "The LSP process exited; restarting in {} ms…",
                delay.as_millis()
            ),
        };
    }

    fn maybe_restart(&mut self) {
        if self
            .probe_until
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            self.probe_until = None;
        }
        let Some(deadline) = self.next_restart_at else {
            return;
        };
        if Instant::now() < deadline {
            return;
        }
        self.next_restart_at = None;
        let Some(launch) = self.launch.clone() else {
            return;
        };
        match LspService::spawn_with_options(
            &launch.command,
            &launch.args,
            Some(&launch.cwd),
            &launch.root,
            &launch.env,
            launch.initialization_options.as_ref(),
        ) {
            Ok(service) => {
                self.restart_count = self.restart_count.saturating_add(1);
                self.status = format!(
                    "Restarting {} (attempt {})…",
                    launch.name, self.restart_count
                );
                self.service = Some(service);
                self.ready = false;
                self.opened.clear();
                self.versions.clear();
                self.synced_text.clear();
                self.pending.clear();
                self.hover = None;
                self.clear_completions();
                self.clear_semantic_tokens();
                self.completion_resolve_provider = false;
                self.completion_provider_available = false;
                self.completion_trigger_characters.clear();
                self.document_formatting_provider = false;
                self.document_range_formatting_provider = false;
                self.rename_provider = false;
                self.rename_prepare_provider = false;
                self.probe_until = None;
            }
            Err(error) => {
                self.restart_attempt = self.restart_attempt.saturating_add(1);
                let delay = restart_backoff(self.restart_attempt);
                self.next_restart_at = Some(Instant::now() + delay);
                self.status = format!(
                    "Failed to restart {}; retrying in {} ms: {error}",
                    launch.name,
                    delay.as_millis()
                );
            }
        }
    }

    pub fn stale_responses_dropped(&self) -> usize {
        self.stale_dropped
    }

    pub fn service_name(&self) -> Option<String> {
        self.service
            .as_ref()
            .map(|service| service.server_name.clone())
    }

    /// Notify the server that a document was opened (ignored if already open).
    pub fn did_open(&mut self, path: &Path, language_id: &str, text: &str) {
        if !self.ready || self.service.is_none() {
            return;
        }
        if !self.opened.insert(path.to_path_buf()) {
            return;
        }
        let version = 1;
        self.versions.insert(path.to_path_buf(), version);
        self.synced_text
            .insert(path.to_path_buf(), text.to_string());
        if self.text_document_sync != TextDocumentSyncMode::None {
            if let Some(service) = &self.service {
                service.notify(
                    "textDocument/didOpen",
                    json!({
                        "textDocument": {
                            "uri": path_to_uri(path),
                            "languageId": language_id,
                            "version": version,
                            "text": text,
                        }
                    }),
                );
            }
        }
        let use_ranges = self.configure_semantic_token_mode(path, text, false);
        self.document_highlights.remove(path);
        self.document_links.remove(path);
        self.document_symbols.remove(path);
        self.folding_ranges.remove(path);
        if !use_ranges {
            self.request_semantic_tokens(path);
        }
        self.request_document_symbols(path);
        self.request_folding_ranges(path);
        self.request_document_links(path);
    }

    /// Close a document after it was moved or renamed. Clears every cached
    /// per-path result and notifies the server so the new URI opens cleanly.
    pub fn did_close(&mut self, path: &Path) {
        let was_open = self.opened.remove(path);
        self.cancel_pending_for(path);
        self.versions.remove(path);
        self.synced_text.remove(path);
        self.document_highlights.remove(path);
        self.document_links.remove(path);
        self.document_symbols.remove(path);
        self.folding_ranges.remove(path);
        self.semantic_tokens.remove(path);
        self.semantic_tokens_stale.remove(path);
        self.semantic_tokens_partial.remove(path);
        self.semantic_tokens_ranges.remove(path);
        self.semantic_tokens_range_inflight.remove(path);
        self.diagnostics.remove(path);
        if self.completion_path.as_deref() == Some(path) {
            self.completion_path = None;
            self.clear_completions();
        }
        if was_open && self.text_document_sync != TextDocumentSyncMode::None {
            if let Some(service) = &self.service {
                service.notify(
                    "textDocument/didClose",
                    json!({
                        "textDocument": {
                            "uri": path_to_uri(path),
                        }
                    }),
                );
            }
        }
    }

    /// Synchronize the current document text; opens the document on first use
    /// and sends a single minimal range change when the server advertised
    /// incremental sync. Full sync remains the compatibility fallback.
    pub fn did_change(&mut self, path: &Path, language_id: &str, text: &str) {
        if !self.ready || self.service.is_none() {
            return;
        }
        if !self.opened.contains(path) {
            self.did_open(path, language_id, text);
            return;
        }
        self.cancel_pending_for(path);
        self.hover = None;
        // The caller invalidates the document immediately on edit, which
        // clears stale popup state. By the time didChange runs (120 ms
        // debounce), type-ahead has populated local snippets or an auto
        // completion request is pending, so keep the popup intact.
        self.cancel_family(RequestFamily::Completion);
        self.signature_help = None;
        self.document_highlights.remove(path);
        self.document_links.remove(path);
        self.document_symbols.remove(path);
        self.folding_ranges.remove(path);
        let previous = self
            .synced_text
            .insert(path.to_path_buf(), text.to_string());
        let change = match self.text_document_sync {
            TextDocumentSyncMode::None => None,
            TextDocumentSyncMode::Full => Some((false, json!([{ "text": text }]))),
            TextDocumentSyncMode::Incremental => match previous.as_deref() {
                Some(previous) => incremental_text_change(previous, text).map(|change| {
                    (
                        true,
                        json!([{
                            "range": {
                                "start": {
                                    "line": change.start_line,
                                    "character": change.start_character,
                                },
                                "end": {
                                    "line": change.end_line,
                                    "character": change.end_character,
                                },
                            },
                            "text": change.text,
                        }]),
                    )
                }),
                None => Some((false, json!([{ "text": text }]))),
            },
        };
        let version = self.versions.entry(path.to_path_buf()).or_insert(0);
        *version += 1;
        let version = *version;
        if let Some((incremental, content_changes)) = change {
            if incremental {
                self.incremental_changes_sent = self.incremental_changes_sent.saturating_add(1);
            } else {
                self.full_changes_sent = self.full_changes_sent.saturating_add(1);
            }
            if let Some(service) = &self.service {
                service.notify(
                    "textDocument/didChange",
                    json!({
                        "textDocument": { "uri": path_to_uri(path), "version": version },
                        "contentChanges": content_changes,
                    }),
                );
            }
        }
        let use_ranges = self.configure_semantic_token_mode(path, text, true);
        if !use_ranges {
            self.request_semantic_tokens(path);
        }
        self.request_document_symbols(path);
        self.request_folding_ranges(path);
        self.request_document_links(path);
    }

    /// Record a local edit immediately: bump the expected version and cancel
    /// in-flight requests so a late answer from the edited revision is ignored.
    /// The `didChange` notification is sent later by the debounced sync.
    pub fn invalidate_document(&mut self, path: &Path) {
        if !self.ready || self.service.is_none() || !self.opened.contains(path) {
            return;
        }
        self.cancel_pending_for(path);
        self.hover = None;
        self.clear_completions();
        self.signature_help = None;
        let version = self.versions.entry(path.to_path_buf()).or_insert(0);
        *version += 1;
        self.semantic_tokens_range_inflight.remove(path);
        if self.semantic_tokens_partial.contains(path) {
            self.semantic_tokens.remove(path);
            self.semantic_tokens_ranges.remove(path);
            self.semantic_tokens_stale.remove(path);
        } else {
            self.semantic_tokens_stale.insert(path.to_path_buf());
        }
        self.document_highlights.remove(path);
        self.document_links.remove(path);
        self.document_symbols.remove(path);
        self.folding_ranges.remove(path);
    }

    fn cancel_pending_for(&mut self, path: &Path) {
        let ids: Vec<u64> = self
            .pending
            .iter()
            .filter(|(_, request)| request.path == path)
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.pending.remove(&id);
            if let Some(service) = &self.service {
                service.cancel_request(id);
            }
        }
    }

    fn cancel_family(&mut self, family: RequestFamily) {
        let ids: Vec<u64> = self
            .pending
            .iter()
            .filter(|(_, request)| request.kind.family() == family)
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            let Some(request) = self.pending.remove(&id) else {
                continue;
            };
            if let PendingKind::CompletionResolve {
                item_index,
                generation,
            } = request.kind
            {
                if generation == self.completion_generation {
                    if let Some(item) = self
                        .completions
                        .as_mut()
                        .and_then(|state| state.items.get_mut(item_index))
                    {
                        // A cancelled resolve did not produce documentation;
                        // allow it to be requested again when re-selected.
                        item.resolve_attempted = false;
                    }
                }
            }
            if let Some(service) = &self.service {
                service.cancel_request(id);
            }
        }
    }

    fn send_request(
        &mut self,
        method: &str,
        params: Value,
        path: &Path,
        kind: PendingKind,
    ) -> bool {
        if !self.ready || self.service.is_none() {
            return false;
        }
        self.cancel_family(kind.family());
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let version = self.versions.get(path).copied().unwrap_or(0);
        self.pending.insert(
            id,
            PendingRequest {
                kind,
                path: path.to_path_buf(),
                version,
            },
        );
        let sent = self
            .service
            .as_ref()
            .is_some_and(|service| service.request(id, method, params));
        if !sent {
            self.pending.remove(&id);
        }
        sent
    }
    pub fn request_hover(&mut self, path: &Path, line: u32, utf16_character: u32) -> bool {
        self.hover = None;
        self.send_request(
            "textDocument/hover",
            json!({
                "textDocument": { "uri": path_to_uri(path) },
                "position": { "line": line, "character": utf16_character },
            }),
            path,
            PendingKind::Hover,
        )
    }

    /// Request `textDocument/documentHighlight` when the server advertised
    /// `documentHighlightProvider`. A new request clears any previous result
    /// for the document and cancels its in-flight sibling so a late response
    /// from the previous cursor position cannot win.
    pub fn request_document_highlights(
        &mut self,
        path: &Path,
        line: u32,
        utf16_character: u32,
    ) -> bool {
        if !self.supports_document_highlights() || self.service.is_none() {
            return false;
        }
        self.cancel_family(RequestFamily::DocumentHighlights);
        self.document_highlights.remove(path);
        self.send_request(
            "textDocument/documentHighlight",
            json!({
                "textDocument": { "uri": path_to_uri(path) },
                "position": { "line": line, "character": utf16_character },
            }),
            path,
            PendingKind::DocumentHighlights,
        )
    }

    pub fn request_definition(&mut self, path: &Path, line: u32, utf16_character: u32) -> bool {
        self.send_request(
            "textDocument/definition",
            json!({
                "textDocument": { "uri": path_to_uri(path) },
                "position": { "line": line, "character": utf16_character },
            }),
            path,
            PendingKind::Definition,
        )
    }

    /// Whether the server advertised completion support or trigger characters.
    /// Manual Ctrl+Space requests still work even when this is false.
    pub fn supports_completion(&self) -> bool {
        self.ready
            && (self.completion_provider_available
                || !self.completion_trigger_characters.is_empty())
    }

    pub fn is_completion_trigger_character(&self, ch: char) -> bool {
        character_list_contains(&self.completion_trigger_characters, ch)
    }

    pub fn local_completion_count(&self) -> usize {
        self.local_completion_items.len()
    }

    /// Send `textDocument/completion` with an explicit trigger context without
    /// clearing a locally displayed snippet popup. Auto-triggered requests use
    /// this path so their response can merge behind local items.
    pub fn request_completion_with_context(
        &mut self,
        path: &Path,
        line: u32,
        utf16_character: u32,
        prefix_chars: usize,
        trigger_character: Option<&str>,
        trigger_kind: u32,
    ) -> bool {
        self.send_request(
            "textDocument/completion",
            json!({
                "textDocument": { "uri": path_to_uri(path) },
                "position": { "line": line, "character": utf16_character },
                "context": completion_context(trigger_character, trigger_kind),
            }),
            path,
            PendingKind::Completion { prefix_chars },
        )
    }

    pub fn request_completion(
        &mut self,
        path: &Path,
        line: u32,
        utf16_character: u32,
        prefix_chars: usize,
    ) -> bool {
        self.clear_completions();
        self.request_completion_with_context(path, line, utf16_character, prefix_chars, None, 1)
    }

    /// Ask for the selected item's lazy details when the server supports
    /// `completionItem/resolve` and the item has no inline documentation yet.
    pub fn resolve_selected_completion(&mut self) -> bool {
        let Some(index) = self.completions.as_ref().map(|state| state.selected) else {
            return false;
        };
        self.request_completion_resolve(index)
    }

    pub fn request_completion_resolve(&mut self, index: usize) -> bool {
        if !self.completion_resolve_provider {
            return false;
        }
        let Some(path) = self.completion_path.clone() else {
            return false;
        };
        let generation = self.completion_generation;
        let payload = {
            let Some(state) = self.completions.as_mut() else {
                return false;
            };
            let Some(item) = state.items.get_mut(index) else {
                return false;
            };
            if item.documentation.is_some() || item.resolve_attempted {
                return false;
            }
            item.resolve_attempted = true;
            completion_item_payload(item)
        };
        let sent = self.send_request(
            "completionItem/resolve",
            payload,
            &path,
            PendingKind::CompletionResolve {
                item_index: index,
                generation,
            },
        );
        if !sent {
            if let Some(item) = self
                .completions
                .as_mut()
                .and_then(|state| state.items.get_mut(index))
            {
                item.resolve_attempted = false;
            }
        }
        sent
    }

    /// Request semantic tokens for `path`, using `full/delta` when the server
    /// advertised delta support and a previous result id is cached.
    pub fn request_semantic_tokens(&mut self, path: &Path) -> bool {
        if self.semantic_tokens_legend.is_none()
            || self.semantic_tokens_partial.contains(path)
            || !self.ready
            || self.service.is_none()
        {
            return false;
        }
        if self.semantic_tokens_delta_provider {
            let previous_result_id = self
                .semantic_tokens
                .get(path)
                .and_then(|document| document.result_id.clone());
            if let Some(previous_result_id) = previous_result_id {
                return self.send_request(
                    "textDocument/semanticTokens/full/delta",
                    json!({
                        "textDocument": { "uri": path_to_uri(path) },
                        "previousResultId": previous_result_id,
                    }),
                    path,
                    PendingKind::SemanticTokensDelta,
                );
            }
        }
        self.send_semantic_tokens_full(path)
    }

    fn send_semantic_tokens_full(&mut self, path: &Path) -> bool {
        self.send_request(
            "textDocument/semanticTokens/full",
            json!({ "textDocument": { "uri": path_to_uri(path) } }),
            path,
            PendingKind::SemanticTokensFull,
        )
    }

    fn semantic_token_range_covered(&self, path: &Path, start_line: u32, end_line: u32) -> bool {
        let contains = |range: &(u32, u32)| range.0 <= start_line && end_line <= range.1;
        self.semantic_tokens_ranges
            .get(path)
            .is_some_and(|ranges| ranges.iter().any(contains))
            || self
                .semantic_tokens_range_inflight
                .get(path)
                .is_some_and(contains)
    }

    /// Request semantic tokens for a half-open line range on a large document.
    pub fn request_semantic_tokens_range(
        &mut self,
        path: &Path,
        start_line: u32,
        end_line: u32,
    ) -> bool {
        if start_line >= end_line
            || !self.semantic_tokens_range_provider
            || !self.semantic_tokens_partial.contains(path)
            || self.semantic_tokens_legend.is_none()
            || !self.ready
            || self.service.is_none()
        {
            return false;
        }
        if self.semantic_token_range_covered(path, start_line, end_line) {
            return false;
        }
        let sent = self.send_request(
            "textDocument/semanticTokens/range",
            json!({
                "textDocument": { "uri": path_to_uri(path) },
                "range": {
                    "start": {"line": start_line, "character": 0},
                    // `end_line` is exclusive. LSP clamps an oversized character
                    // to the line length, so this reliably includes the last line.
                    "end": {"line": end_line.saturating_sub(1), "character": 2_147_483_647u32},
                },
            }),
            path,
            PendingKind::SemanticTokensRange {
                start_line,
                end_line,
            },
        );
        if sent {
            self.semantic_tokens_range_inflight
                .insert(path.to_path_buf(), (start_line, end_line));
        } else {
            self.semantic_tokens_range_inflight.remove(path);
        }
        sent
    }

    /// Request the server's hierarchical document symbols for `path`.
    pub fn request_document_symbols(&mut self, path: &Path) -> bool {
        if !self.document_symbol_provider || !self.ready || self.service.is_none() {
            return false;
        }
        self.send_request(
            "textDocument/documentSymbol",
            json!({ "textDocument": { "uri": path_to_uri(path) } }),
            path,
            PendingKind::DocumentSymbols,
        )
    }

    /// Request line folding ranges when the initialized server advertises
    /// `foldingRangeProvider`. Older requests for the same document are dropped
    /// by `cancel_pending_for` before a debounced sync.
    pub fn request_folding_ranges(&mut self, path: &Path) -> bool {
        if !self.folding_range_provider || !self.ready || self.service.is_none() {
            return false;
        }
        self.send_request(
            "textDocument/foldingRange",
            json!({ "textDocument": { "uri": path_to_uri(path) } }),
            path,
            PendingKind::FoldingRanges,
        )
    }

    /// Query `workspace/symbol`; older in-flight queries are cancelled.
    pub fn request_workspace_symbol(&mut self, query: &str) -> bool {
        if !self.workspace_symbol_provider || !self.ready || self.service.is_none() {
            return false;
        }
        self.workspace_symbol_generation = self.workspace_symbol_generation.wrapping_add(1);
        let generation = self.workspace_symbol_generation;
        self.workspace_symbol_query = query.to_string();
        self.workspace_symbol_candidates.clear();
        self.send_request(
            "workspace/symbol",
            json!({ "query": query }),
            Path::new(""),
            PendingKind::WorkspaceSymbols {
                generation,
                query: query.to_string(),
            },
        )
    }

    /// Lazily resolve one workspace symbol returned with a URI-only location.
    pub fn request_workspace_symbol_resolve(&mut self, index: usize) -> bool {
        if !self.supports_workspace_symbol_resolve() || !self.ready || self.service.is_none() {
            return false;
        }
        let Some(candidate) = self.workspace_symbol_candidates.get(index).cloned() else {
            return false;
        };
        let generation = self.workspace_symbol_generation;
        let query = self.workspace_symbol_query.clone();
        self.send_request(
            "workspaceSymbol/resolve",
            candidate.raw,
            Path::new(""),
            PendingKind::WorkspaceSymbolResolve {
                generation,
                query,
                index,
            },
        )
    }

    pub fn cancel_workspace_symbols(&mut self) {
        self.workspace_symbol_generation = self.workspace_symbol_generation.wrapping_add(1);
        self.workspace_symbol_query.clear();
        self.workspace_symbol_candidates.clear();
        self.cancel_family(RequestFamily::WorkspaceSymbols);
    }

    pub fn is_signature_trigger_character(&self, ch: char) -> bool {
        character_list_contains(&self.signature_trigger_characters, ch)
    }

    pub fn is_signature_retrigger_character(&self, ch: char) -> bool {
        character_list_contains(&self.signature_retrigger_characters, ch)
    }

    pub fn request_signature_help(
        &mut self,
        path: &Path,
        line: u32,
        utf16_character: u32,
        trigger_character: Option<&str>,
    ) -> bool {
        let trigger_kind = if trigger_character.is_some() { 2 } else { 1 };
        self.request_signature_help_with_context(
            path,
            line,
            utf16_character,
            trigger_character,
            trigger_kind,
            false,
        )
    }

    /// Send signature help with the full LSP trigger context (`triggerKind` 1
    /// invoke, 2 trigger character, 3 content change).
    pub fn request_signature_help_with_context(
        &mut self,
        path: &Path,
        line: u32,
        utf16_character: u32,
        trigger_character: Option<&str>,
        trigger_kind: u32,
        is_retrigger: bool,
    ) -> bool {
        let context = signature_help_context(trigger_character, trigger_kind, is_retrigger);
        self.send_request(
            "textDocument/signatureHelp",
            json!({
                "textDocument": { "uri": path_to_uri(path) },
                "position": { "line": line, "character": utf16_character },
                "context": context,
            }),
            path,
            PendingKind::SignatureHelp,
        )
    }

    pub fn request_references(&mut self, path: &Path, line: u32, utf16_character: u32) -> bool {
        self.send_request(
            "textDocument/references",
            json!({
                "textDocument": { "uri": path_to_uri(path) },
                "position": { "line": line, "character": utf16_character },
                "context": { "includeDeclaration": true },
            }),
            path,
            PendingKind::References,
        )
    }

    pub fn request_formatting(&mut self, path: &Path, tab_size: u32, insert_spaces: bool) -> bool {
        if !self.document_formatting_provider || !self.ready || self.service.is_none() {
            return false;
        }
        self.send_request(
            "textDocument/formatting",
            formatting_params(path, tab_size, insert_spaces),
            path,
            PendingKind::Formatting,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn request_range_formatting(
        &mut self,
        path: &Path,
        start_line: u32,
        start_character: u32,
        end_line: u32,
        end_character: u32,
        tab_size: u32,
        insert_spaces: bool,
    ) -> bool {
        if !self.document_range_formatting_provider || !self.ready || self.service.is_none() {
            return false;
        }
        let mut params = formatting_params(path, tab_size, insert_spaces);
        params["range"] = json!({
            "start": { "line": start_line, "character": start_character },
            "end": { "line": end_line, "character": end_character },
        });
        self.send_request(
            "textDocument/rangeFormatting",
            params,
            path,
            PendingKind::RangeFormatting,
        )
    }

    /// Request formatting as part of `editor.formatOnSave`. The response is
    /// returned as `FormattingForSave` so the editor writes the file afterwards
    /// even when formatting fails or returns no edits.
    pub fn request_formatting_for_save(
        &mut self,
        path: &Path,
        tab_size: u32,
        insert_spaces: bool,
    ) -> bool {
        if !self.document_formatting_provider || !self.ready || self.service.is_none() {
            return false;
        }
        self.send_request(
            "textDocument/formatting",
            formatting_params(path, tab_size, insert_spaces),
            path,
            PendingKind::FormattingForSave,
        )
    }

    pub fn cancel_formatting(&mut self) {
        self.cancel_family(RequestFamily::Formatting);
        self.cancel_family(RequestFamily::RangeFormatting);
    }

    /// Ask the server to validate the rename position and return its
    /// UTF-16 range/placeholder before showing the name input.
    pub fn request_prepare_rename(&mut self, path: &Path, line: u32, utf16_character: u32) -> bool {
        if !self.rename_prepare_provider || !self.ready || self.service.is_none() {
            return false;
        }
        self.send_request(
            "textDocument/prepareRename",
            json!({
                "textDocument": { "uri": path_to_uri(path) },
                "position": { "line": line, "character": utf16_character },
            }),
            path,
            PendingKind::PrepareRename,
        )
    }

    pub fn request_rename(
        &mut self,
        path: &Path,
        line: u32,
        utf16_character: u32,
        new_name: &str,
    ) -> bool {
        self.send_request(
            "textDocument/rename",
            json!({
                "textDocument": { "uri": path_to_uri(path) },
                "position": { "line": line, "character": utf16_character },
                "newName": new_name,
            }),
            path,
            PendingKind::Rename,
        )
    }

    pub fn request_code_actions(
        &mut self,
        path: &Path,
        start: (u32, u32),
        end: (u32, u32),
    ) -> bool {
        let diagnostics: Vec<Value> = self
            .diagnostics
            .get(path)
            .into_iter()
            .flatten()
            .filter(|diagnostic| diagnostic.start_line <= end.0 && diagnostic.end_line >= start.0)
            .map(|diagnostic| {
                json!({
                    "range": {
                        "start": {"line": diagnostic.start_line, "character": diagnostic.start_character},
                        "end": {"line": diagnostic.end_line, "character": diagnostic.end_character},
                    },
                    "severity": diagnostic.severity,
                    "message": diagnostic.message,
                })
            })
            .collect();
        self.send_request(
            "textDocument/codeAction",
            json!({
                "textDocument": { "uri": path_to_uri(path) },
                "range": {
                    "start": {"line": start.0, "character": start.1},
                    "end": {"line": end.0, "character": end.1},
                },
                "context": { "diagnostics": diagnostics, "triggerKind": 1 },
            }),
            path,
            PendingKind::CodeActions,
        )
    }

    /// Dispatch a server command. The response may contain a WorkspaceEdit.
    pub fn execute_command(&mut self, command: &LspCommand, path: &Path, title: String) -> bool {
        let sent = self.send_request(
            "workspace/executeCommand",
            json!({
                "command": command.command,
                "arguments": command.arguments,
            }),
            path,
            PendingKind::ExecuteCommand { title },
        );
        if !sent {
            self.status = "Unable to send the command to the language server".into();
        }
        sent
    }

    /// Apply a direct edit or dispatch its server command.
    pub fn execute_code_action(
        &mut self,
        action: &CodeActionItem,
        path: &Path,
    ) -> Option<LspAction> {
        if let Some(edit) = &action.edit {
            if !edit.changes.is_empty() {
                return Some(LspAction::ApplyWorkspaceEdit {
                    changes: edit.changes.clone(),
                    label: format!("Applied: {}", action.title),
                });
            }
        }
        if let Some(command) = &action.command {
            self.execute_command(command, path, action.title.clone());
        }
        None
    }

    /// Process one server event and return the UI action it requires.
    pub fn handle_event(&mut self, event: ServiceEvent) -> Option<LspAction> {
        match event {
            ServiceEvent::Initialized(Ok(capabilities)) => {
                self.text_document_sync = parse_text_document_sync(&capabilities);
                self.synced_text.clear();
                self.clear_symbol_caches();
                self.document_highlight_provider = capabilities
                    .get("documentHighlightProvider")
                    .is_some_and(|value| !value.is_null() && value != &Value::Bool(false));
                self.document_link_provider = capabilities
                    .get("documentLinkProvider")
                    .is_some_and(|value| !value.is_null() && value != &Value::Bool(false));
                self.document_link_resolve_provider = capabilities
                    .pointer("/documentLinkProvider/resolveProvider")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.selection_range_provider = capabilities
                    .get("selectionRangeProvider")
                    .is_some_and(|value| !value.is_null() && value != &Value::Bool(false));
                self.call_hierarchy_provider = capabilities
                    .get("callHierarchyProvider")
                    .is_some_and(|value| !value.is_null() && value != &Value::Bool(false));
                self.document_symbol_provider = capabilities
                    .get("documentSymbolProvider")
                    .is_some_and(|value| !value.is_null() && value != &Value::Bool(false));
                self.folding_range_provider = capabilities
                    .get("foldingRangeProvider")
                    .is_some_and(|value| !value.is_null() && value != &Value::Bool(false));
                self.workspace_symbol_provider = capabilities
                    .get("workspaceSymbolProvider")
                    .is_some_and(|value| !value.is_null() && value != &Value::Bool(false));
                self.workspace_symbol_resolve_provider = capabilities
                    .pointer("/workspaceSymbolProvider/resolveProvider")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.workspace_symbol_candidates.clear();
                self.workspace_symbol_query.clear();
                let completion_provider = capabilities.get("completionProvider");
                self.completion_provider_available = completion_provider
                    .is_some_and(|value| !value.is_null() && value != &Value::Bool(false));
                self.completion_resolve_provider = capabilities
                    .pointer("/completionProvider/resolveProvider")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.completion_trigger_characters = completion_provider
                    .and_then(|provider| provider.get("triggerCharacters"))
                    .and_then(parse_character_list)
                    .unwrap_or_default();
                self.document_formatting_provider = capabilities
                    .get("documentFormattingProvider")
                    .is_some_and(|value| !value.is_null() && value != &Value::Bool(false));
                self.document_range_formatting_provider = capabilities
                    .get("documentRangeFormattingProvider")
                    .is_some_and(|value| !value.is_null() && value != &Value::Bool(false));
                self.rename_provider = capabilities
                    .get("renameProvider")
                    .is_some_and(|value| !value.is_null() && value != &Value::Bool(false));
                self.rename_prepare_provider = capabilities
                    .pointer("/renameProvider/prepareProvider")
                    .is_some_and(|value| value.as_bool() == Some(true) || value.is_object());
                self.semantic_tokens_legend = parse_semantic_tokens_legend(&capabilities);
                self.semantic_tokens_delta_provider =
                    parse_semantic_tokens_delta_provider(&capabilities);
                self.semantic_tokens_range_provider = capabilities
                    .pointer("/semanticTokensProvider/range")
                    .is_some_and(|value| !value.is_null() && value != &Value::Bool(false));
                self.semantic_tokens.clear();
                self.semantic_tokens_stale.clear();
                self.semantic_tokens_partial.clear();
                self.semantic_tokens_ranges.clear();
                self.semantic_tokens_range_inflight.clear();
                if let Some(provider) = capabilities.get("signatureHelpProvider") {
                    self.signature_trigger_characters = provider
                        .get("triggerCharacters")
                        .and_then(parse_character_list)
                        .unwrap_or_default();
                    self.signature_retrigger_characters = provider
                        .get("retriggerCharacters")
                        .and_then(parse_character_list)
                        .unwrap_or_default();
                } else {
                    self.signature_trigger_characters.clear();
                    self.signature_retrigger_characters.clear();
                }
                let server_name = self.configured_server_name().to_string();
                self.ready = true;
                self.restart_attempt = 0;
                self.probe_until = None;
                self.status = format!("{server_name} ready");
                Some(LspAction::SyncActive)
            }
            ServiceEvent::Initialized(Err(error)) => {
                self.text_document_sync = TextDocumentSyncMode::Full;
                self.synced_text.clear();
                self.completion_resolve_provider = false;
                self.completion_provider_available = false;
                self.completion_trigger_characters.clear();
                self.document_formatting_provider = false;
                self.document_range_formatting_provider = false;
                self.rename_provider = false;
                self.rename_prepare_provider = false;
                self.clear_symbol_caches();
                self.clear_semantic_tokens();
                self.status = format!("LSP initialization failed: {error}");
                None
            }
            ServiceEvent::Diagnostics { uri, diagnostics } => {
                if let Some(path) = uri_to_path(&uri) {
                    let path = std::fs::canonicalize(&path).unwrap_or(path);
                    let parsed = diagnostics.iter().filter_map(parse_diagnostic).collect();
                    self.diagnostics.insert(path, parsed);
                }
                None
            }
            ServiceEvent::Response { id, result } => {
                let Some(request) = self.pending.remove(&id) else {
                    self.stale_dropped += 1;
                    return None;
                };
                let current_version = self.versions.get(&request.path).copied().unwrap_or(0);
                if current_version != request.version {
                    self.stale_dropped += 1;
                    return None;
                }
                self.handle_response(request, result)
            }
            ServiceEvent::Notification { method, params } => {
                if method == "window/showMessage" {
                    let message = params
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("The language server sent a message");
                    self.status = format!("LSP: {message}");
                } else if method == "window/logMessage" {
                    let message = params.get("message").and_then(Value::as_str).unwrap_or("");
                    if !message.is_empty() {
                        self.status = format!("LSP: {message}");
                    }
                }
                None
            }
            ServiceEvent::Error(error) => {
                self.status = format!("LSP error: {error}");
                // Give an exiting worker a short window in which the UI keeps
                // polling so thread completion is observed promptly.
                self.probe_until = Some(Instant::now() + Duration::from_millis(750));
                None
            }
        }
    }

    fn handle_response(
        &mut self,
        request: PendingRequest,
        result: Result<Value, String>,
    ) -> Option<LspAction> {
        let PendingRequest {
            kind,
            path,
            version,
        } = request;
        match kind {
            PendingKind::Hover => {
                match result.ok().and_then(|value| parse_hover(&value)) {
                    Some(text) => {
                        self.hover = Some(text);
                        self.status = "Hover information returned".into();
                    }
                    None => self.status = "There is no hover information at this position".into(),
                }
                None
            }
            PendingKind::DocumentHighlights => {
                let highlights = result
                    .ok()
                    .map(|value| parse_document_highlights(&value))
                    .unwrap_or_default();
                if highlights.is_empty() {
                    self.document_highlights.remove(&path);
                } else {
                    self.document_highlights.insert(path, highlights);
                }
                None
            }
            PendingKind::DocumentLinks => {
                let links = result
                    .ok()
                    .map(|value| parse_document_links(&value))
                    .unwrap_or_default();
                if links.is_empty() {
                    self.document_links.remove(&path);
                } else {
                    self.document_links.insert(path, links);
                }
                None
            }
            PendingKind::DocumentLinkResolve { index } => match result {
                Ok(value) => {
                    let resolved = self
                        .document_links
                        .get_mut(&path)
                        .and_then(|links| links.get_mut(index))
                        .and_then(|link| {
                            merge_resolved_document_link(link, &value).then(|| link.target.clone())
                        });
                    if let Some(target) = resolved {
                        Some(LspAction::DocumentLinkResolved {
                            path,
                            index,
                            target,
                            error: None,
                        })
                    } else {
                        self.stale_dropped = self.stale_dropped.saturating_add(1);
                        None
                    }
                }
                Err(error) => Some(LspAction::DocumentLinkResolved {
                    path,
                    index,
                    target: None,
                    error: Some(error),
                }),
            },
            PendingKind::PrepareCallHierarchy => {
                let (items, error) = match result {
                    Ok(value) => (parse_call_hierarchy_items(&value), None),
                    Err(error) => (Vec::new(), Some(error)),
                };
                Some(LspAction::ShowCallHierarchy { path, items, error })
            }
            PendingKind::CallHierarchyIncoming { source } => {
                let incoming = true;
                let (calls, error) = match result {
                    Ok(value) => (parse_call_hierarchy_calls(&value, incoming), None),
                    Err(error) => (Vec::new(), Some(error)),
                };
                Some(LspAction::ShowCallHierarchyCalls {
                    path,
                    incoming,
                    source,
                    calls,
                    error,
                })
            }
            PendingKind::CallHierarchyOutgoing { source } => {
                let incoming = false;
                let (calls, error) = match result {
                    Ok(value) => (parse_call_hierarchy_calls(&value, incoming), None),
                    Err(error) => (Vec::new(), Some(error)),
                };
                Some(LspAction::ShowCallHierarchyCalls {
                    path,
                    incoming,
                    source,
                    calls,
                    error,
                })
            }
            PendingKind::SelectionRanges { positions } => {
                let (chains, error) = match result {
                    Err(error) => (vec![Vec::new(); positions.len()], Some(error)),
                    Ok(value) if value.is_null() => (vec![Vec::new(); positions.len()], None),
                    Ok(value) => match parse_selection_ranges(&value, positions.len()) {
                        Ok(chains) => (chains, None),
                        Err(error) => (vec![Vec::new(); positions.len()], Some(error)),
                    },
                };
                Some(LspAction::SelectionRanges {
                    path,
                    version,
                    positions,
                    chains,
                    error,
                })
            }
            PendingKind::Completion { prefix_chars } => {
                let lsp_items = result
                    .ok()
                    .map(|value| parse_completions(&value))
                    .unwrap_or_default();
                let local_count = self.local_completion_items.len();
                let previous_local_selected = self
                    .completions
                    .as_ref()
                    .filter(|state| local_count > 0 && state.items.len() == local_count)
                    .map(|state| state.selected)
                    .unwrap_or(0);
                if lsp_items.is_empty() && local_count == 0 {
                    self.clear_completions();
                    self.status = "There are no completion suggestions".into();
                } else {
                    self.cancel_family(RequestFamily::CompletionResolve);
                    self.completion_generation = self.completion_generation.wrapping_add(1);
                    self.completion_path = Some(path);
                    let lsp_count = lsp_items.len();
                    let mut items = self.local_completion_items.clone();
                    items.extend(lsp_items);
                    let total = items.len();
                    self.completions = Some(CompletionState {
                        items,
                        selected: previous_local_selected.min(total.saturating_sub(1)),
                        prefix_chars,
                    });
                    self.status = if local_count > 0 && lsp_count == 0 && total == local_count {
                        format!("{local_count} snippets")
                    } else {
                        format!("{total} completion items")
                    };
                }
                None
            }
            PendingKind::CompletionResolve {
                item_index,
                generation,
            } => {
                if generation != self.completion_generation {
                    self.stale_dropped = self.stale_dropped.saturating_add(1);
                    return None;
                }
                match result {
                    Ok(value) => {
                        let merged = self
                            .completions
                            .as_mut()
                            .and_then(|state| state.items.get_mut(item_index))
                            .is_some_and(|item| merge_resolved_completion(item, &value));
                        if !merged {
                            self.stale_dropped = self.stale_dropped.saturating_add(1);
                        }
                    }
                    Err(error) => {
                        self.status = format!("Failed to fetch completion details: {error}")
                    }
                }
                None
            }
            PendingKind::DocumentSymbols => {
                match result.ok().and_then(|value| parse_document_symbols(&value)) {
                    Some(symbols) => {
                        self.document_symbols.insert(path, symbols);
                        self.document_symbols_generation =
                            self.document_symbols_generation.wrapping_add(1);
                    }
                    None => {
                        self.document_symbols.remove(&path);
                    }
                }
                None
            }
            PendingKind::FoldingRanges => {
                match result.ok().and_then(|value| parse_folding_ranges(&value)) {
                    Some(ranges) => {
                        self.folding_ranges.insert(path, ranges);
                    }
                    None => {
                        self.folding_ranges.remove(&path);
                    }
                }
                self.folding_ranges_generation = self.folding_ranges_generation.wrapping_add(1);
                None
            }
            PendingKind::WorkspaceSymbols { generation, query } => {
                if generation != self.workspace_symbol_generation {
                    self.stale_dropped = self.stale_dropped.saturating_add(1);
                    return None;
                }
                match result {
                    Ok(value) => {
                        self.workspace_symbol_candidates = parse_workspace_symbol_candidates(
                            &value,
                            self.workspace_symbol_resolve_provider,
                        );
                        let symbols = self
                            .workspace_symbol_candidates
                            .iter()
                            .map(|candidate| candidate.symbol.clone())
                            .collect();
                        Some(LspAction::ShowWorkspaceSymbols {
                            query,
                            symbols,
                            error: None,
                        })
                    }
                    Err(error) => {
                        self.workspace_symbol_candidates.clear();
                        Some(LspAction::ShowWorkspaceSymbols {
                            query,
                            symbols: Vec::new(),
                            error: Some(error),
                        })
                    }
                }
            }
            PendingKind::WorkspaceSymbolResolve {
                generation,
                query,
                index,
            } => {
                if generation != self.workspace_symbol_generation {
                    self.stale_dropped = self.stale_dropped.saturating_add(1);
                    return None;
                }
                let outcome = match result {
                    Ok(value) => match parse_resolved_workspace_symbol(&value) {
                        Some(symbol) => {
                            if let Some(candidate) = self.workspace_symbol_candidates.get_mut(index)
                            {
                                candidate.symbol = symbol.clone();
                                candidate.raw = value;
                                Ok(symbol)
                            } else {
                                Err("The workspace symbol index is stale".into())
                            }
                        }
                        None => Err("workspaceSymbol/resolve is missing a valid file range".into()),
                    },
                    Err(error) => Err(error),
                };
                Some(LspAction::WorkspaceSymbolResolved {
                    query,
                    index,
                    result: outcome,
                })
            }
            PendingKind::SemanticTokensFull => {
                let parsed = result.ok().and_then(|value| {
                    self.semantic_tokens_legend
                        .as_ref()
                        .and_then(|legend| parse_semantic_tokens(&value, legend))
                });
                match parsed {
                    Some(document) => {
                        self.semantic_tokens.insert(path.clone(), document);
                        self.semantic_tokens_stale.remove(&path);
                    }
                    None => {
                        // A failed/invalid full response invalidates the cached
                        // result id so the next request starts from scratch.
                        self.semantic_tokens.remove(&path);
                        self.semantic_tokens_stale.remove(&path);
                    }
                }
                None
            }
            PendingKind::SemanticTokensDelta => {
                let applied = match result {
                    Ok(value) => {
                        let legend = self.semantic_tokens_legend.as_ref();
                        let previous = self.semantic_tokens.get(&path);
                        match (legend, previous) {
                            (Some(legend), Some(previous)) => {
                                apply_semantic_tokens_delta(previous, &value, legend)
                            }
                            _ => None,
                        }
                    }
                    Err(_) => None,
                };
                match applied {
                    Some(document) => {
                        self.semantic_tokens.insert(path.clone(), document);
                        self.semantic_tokens_stale.remove(&path);
                        self.semantic_tokens_delta_updates =
                            self.semantic_tokens_delta_updates.saturating_add(1);
                    }
                    None => {
                        self.semantic_tokens_delta_fallbacks =
                            self.semantic_tokens_delta_fallbacks.saturating_add(1);
                        // Keep tokens marked stale until the fallback full
                        // request succeeds, so old positions are never drawn.
                        let _ = self.send_semantic_tokens_full(&path);
                    }
                }
                None
            }
            PendingKind::SemanticTokensRange {
                start_line,
                end_line,
            } => {
                self.semantic_tokens_range_inflight.remove(&path);
                let parsed = result.ok().and_then(|value| {
                    self.semantic_tokens_legend
                        .as_ref()
                        .and_then(|legend| parse_semantic_tokens(&value, legend))
                });
                if let Some(document) = parsed {
                    {
                        let entry = self.semantic_tokens.entry(path.clone()).or_default();
                        entry
                            .lines
                            .retain(|line, _| *line < start_line || *line >= end_line);
                        for (line, tokens) in document.lines {
                            if line >= start_line && line < end_line {
                                entry.lines.insert(line, tokens);
                            }
                        }
                    }
                    record_semantic_token_coverage(
                        self.semantic_tokens_ranges.entry(path.clone()).or_default(),
                        (start_line, end_line),
                    );
                    let evicted = if let (Some(entry), Some(ranges)) = (
                        self.semantic_tokens.get_mut(&path),
                        self.semantic_tokens_ranges.get_mut(&path),
                    ) {
                        evict_semantic_token_range_cache(
                            &mut entry.lines,
                            ranges,
                            (start_line, end_line),
                        )
                    } else {
                        0
                    };
                    self.semantic_tokens_range_evictions =
                        self.semantic_tokens_range_evictions.saturating_add(evicted);
                    self.semantic_tokens_stale.remove(&path);
                    self.semantic_tokens_range_updates =
                        self.semantic_tokens_range_updates.saturating_add(1);
                }
                None
            }
            PendingKind::SignatureHelp => {
                match result.ok().and_then(|value| parse_signature_help(&value)) {
                    Some(state) => {
                        self.status = format!("{} signature help items", state.signatures.len());
                        self.signature_help = Some(state);
                    }
                    None => {
                        self.signature_help = None;
                        self.status = "There is no signature help at this position".into();
                    }
                }
                None
            }
            PendingKind::Definition => {
                let location = result.ok().and_then(|value| parse_definition(&value));
                match location {
                    Some(location) => Some(LspAction::GotoDefinition {
                        path: location.path,
                        line: location.line,
                        utf16_column: location.utf16_column,
                    }),
                    None => {
                        self.status = "No definition found".into();
                        None
                    }
                }
            }
            PendingKind::References => match result {
                Err(error) => {
                    self.status = format!("Finding references failed: {error}");
                    None
                }
                Ok(value) => {
                    let locations = parse_locations(&value);
                    if locations.is_empty() {
                        self.status = "No references found".into();
                        None
                    } else {
                        self.status = format!("Found {} references", locations.len());
                        Some(LspAction::ShowReferences { locations })
                    }
                }
            },
            PendingKind::FormattingForSave => {
                let (changes, error) = match result {
                    Ok(value) => {
                        let edits = parse_text_edit_array(&value);
                        let mut changes = BTreeMap::new();
                        if !edits.is_empty() {
                            changes.insert(path.clone(), edits);
                        }
                        (changes, None)
                    }
                    Err(error) => (BTreeMap::new(), Some(error)),
                };
                Some(LspAction::FormattingForSave {
                    path,
                    changes,
                    error,
                })
            }
            PendingKind::Formatting => match result {
                Err(error) => {
                    self.status = format!("Formatting failed: {error}");
                    None
                }
                Ok(value) => {
                    let edits = parse_text_edit_array(&value);
                    if edits.is_empty() {
                        self.status = "Document formatted (no changes)".into();
                        None
                    } else {
                        let mut changes = BTreeMap::new();
                        changes.insert(path, edits);
                        self.status = "Formatting complete".into();
                        Some(LspAction::ApplyWorkspaceEdit {
                            changes,
                            label: "Format document".into(),
                        })
                    }
                }
            },
            PendingKind::RangeFormatting => match result {
                Err(error) => {
                    self.status = format!("Range formatting failed: {error}");
                    None
                }
                Ok(value) => {
                    let edits = parse_text_edit_array(&value);
                    if edits.is_empty() {
                        self.status = "The selection does not need formatting".into();
                        None
                    } else {
                        let mut changes = BTreeMap::new();
                        changes.insert(path, edits);
                        self.status = "Range formatting complete".into();
                        Some(LspAction::ApplyWorkspaceEdit {
                            changes,
                            label: "Format selection".into(),
                        })
                    }
                }
            },
            PendingKind::PrepareRename => match result {
                Err(error) => {
                    self.status = format!("Preparing rename failed: {error}");
                    None
                }
                Ok(value) if value.is_null() => {
                    self.status = "The symbol at this position cannot be renamed".into();
                    None
                }
                Ok(value) => {
                    if value
                        .get("defaultBehavior")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                    {
                        return Some(LspAction::PrepareRename {
                            path,
                            range: None,
                            placeholder: None,
                        });
                    }
                    let range = value.get("range").unwrap_or(&value).clone();
                    let Some(range) = parse_lsp_position_range(&range) else {
                        self.status = "The prepareRename response is missing a valid range".into();
                        return None;
                    };
                    let placeholder = value
                        .get("placeholder")
                        .and_then(Value::as_str)
                        .filter(|text| !text.is_empty())
                        .map(str::to_string);
                    Some(LspAction::PrepareRename {
                        path,
                        range: Some(range),
                        placeholder,
                    })
                }
            },
            PendingKind::Rename => match result {
                Err(error) => {
                    self.status = format!("Rename failed: {error}");
                    None
                }
                Ok(value) => match parse_workspace_edit(&value) {
                    Some(edit) if !edit.changes.is_empty() => {
                        self.status = "Rename complete".into();
                        Some(LspAction::ApplyWorkspaceEdit {
                            changes: edit.changes,
                            label: "Rename symbol".into(),
                        })
                    }
                    _ => {
                        self.status = "There are no name edits to apply".into();
                        None
                    }
                },
            },
            PendingKind::CodeActions => match result {
                Err(error) => {
                    self.status = format!("Failed to fetch code actions: {error}");
                    None
                }
                Ok(value) => {
                    let actions = parse_code_actions(&value);
                    if actions.is_empty() {
                        self.status = "There are no code actions at this position".into();
                        None
                    } else {
                        self.status = format!("{} code actions", actions.len());
                        Some(LspAction::ShowCodeActions { actions })
                    }
                }
            },
            PendingKind::ExecuteCommand { title } => match result {
                Err(error) => {
                    self.status = format!("Failed to execute the LSP command: {error}");
                    None
                }
                Ok(value) => {
                    if let Some(edit) = parse_workspace_edit(&value) {
                        if !edit.changes.is_empty() {
                            self.status = "The LSP command returned a workspace edit".into();
                            return Some(LspAction::ApplyWorkspaceEdit {
                                changes: edit.changes,
                                label: format!("Applied: {title}"),
                            });
                        }
                    }
                    self.status = format!("Executed LSP command: {title}");
                    None
                }
            },
        }
    }
    /// Non-blocking poll for queued events, exit detection and scheduled restarts.
    pub fn poll(&mut self) -> (Vec<LspAction>, bool) {
        let status_before = self.status.clone();
        self.maybe_restart();
        let mut actions = Vec::new();
        while let Some(event) = self.service.as_ref().and_then(|service| service.try_recv()) {
            if let Some(action) = self.handle_event(event) {
                actions.push(action);
            }
        }
        if self.service.as_ref().is_some_and(LspService::is_finished) {
            self.service.take();
            self.schedule_restart(None);
        }
        self.maybe_restart();
        (actions, self.status != status_before)
    }

    /// Blocking wait for one event (integration tests and smokes).
    pub fn recv_timeout(&mut self, timeout: Duration) -> Option<LspAction> {
        self.maybe_restart();
        let event = self.service.as_ref()?.recv_timeout(timeout)?;
        let action = self.handle_event(event);
        if self.service.as_ref().is_some_and(LspService::is_finished) {
            self.service.take();
            self.schedule_restart(None);
        }
        action
    }
}

fn restart_backoff(attempt: u32) -> Duration {
    let exponent = attempt.saturating_sub(1).min(4);
    Duration::from_millis(500u64 << exponent)
}

fn position(value: &Value) -> Option<(u32, u32)> {
    Some((
        value.get("line")?.as_u64()? as u32,
        value.get("character")?.as_u64()? as u32,
    ))
}

fn formatting_params(path: &Path, tab_size: u32, insert_spaces: bool) -> Value {
    json!({
        "textDocument": { "uri": path_to_uri(path) },
        "options": {
            "tabSize": tab_size,
            "insertSpaces": insert_spaces,
        },
    })
}

fn parse_text_document_sync(capabilities: &Value) -> TextDocumentSyncMode {
    let Some(sync) = capabilities.get("textDocumentSync") else {
        return TextDocumentSyncMode::Full;
    };
    let change = sync
        .as_u64()
        .or_else(|| sync.get("change").and_then(Value::as_u64));
    match change {
        Some(0) => TextDocumentSyncMode::None,
        Some(2) => TextDocumentSyncMode::Incremental,
        _ => TextDocumentSyncMode::Full,
    }
}

/// Compute one minimal UTF-16 LSP replacement from the previous synced text
/// to the new text. Multiple edits coalesced into one debounce window become
/// one range change; unchanged documents produce no notification.
fn incremental_text_change(old: &str, new: &str) -> Option<IncrementalTextChange> {
    if old == new {
        return None;
    }
    let old_bytes = old.as_bytes();
    let new_bytes = new.as_bytes();
    let limit = old_bytes.len().min(new_bytes.len());
    let mut prefix = 0usize;
    while prefix < limit && old_bytes[prefix] == new_bytes[prefix] {
        prefix += 1;
    }
    while prefix > 0 && (!old.is_char_boundary(prefix) || !new.is_char_boundary(prefix)) {
        prefix -= 1;
    }

    let old_suffix_limit = old_bytes.len().saturating_sub(prefix);
    let new_suffix_limit = new_bytes.len().saturating_sub(prefix);
    let mut suffix = 0usize;
    while suffix < old_suffix_limit
        && suffix < new_suffix_limit
        && old_bytes[old_bytes.len() - 1 - suffix] == new_bytes[new_bytes.len() - 1 - suffix]
    {
        suffix += 1;
    }
    while suffix > 0
        && (!old.is_char_boundary(old_bytes.len() - suffix)
            || !new.is_char_boundary(new_bytes.len() - suffix))
    {
        suffix -= 1;
    }

    let old_end = old_bytes.len() - suffix;
    let new_end = new_bytes.len() - suffix;
    let (start, end) = lsp_range_positions(old, prefix, old_end);
    Some(IncrementalTextChange {
        start_line: start.0,
        start_character: start.1,
        end_line: end.0,
        end_character: end.1,
        text: new[prefix..new_end].to_string(),
    })
}

fn lsp_range_positions(text: &str, start_byte: usize, end_byte: usize) -> ((u32, u32), (u32, u32)) {
    let mut position = (0u32, 0u32);
    let mut start = None;
    let mut byte = 0usize;
    for ch in text.chars() {
        if byte == start_byte {
            start = Some(position);
        }
        if byte >= end_byte {
            break;
        }
        if ch == '\n' {
            position = (position.0.saturating_add(1), 0);
        } else {
            position.1 = position.1.saturating_add(ch.len_utf16() as u32);
        }
        byte += ch.len_utf8();
    }
    (start.unwrap_or(position), position)
}

fn parse_lsp_position_range(value: &Value) -> Option<LspPositionRange> {
    let (start_line, start_character) = position(value.get("start")?)?;
    let (end_line, end_character) = position(value.get("end")?)?;
    if (end_line, end_character) < (start_line, start_character) {
        return None;
    }
    Some(LspPositionRange {
        start_line,
        start_character,
        end_line,
        end_character,
    })
}

fn parse_lsp_symbol_kind(item: &Value) -> SymbolKind {
    match item.get("kind").and_then(Value::as_u64).unwrap_or(0) {
        1..=4 => SymbolKind::Module,
        5 | 19 => SymbolKind::Class,
        6 | 9 => SymbolKind::Method,
        7 | 8 | 20 => SymbolKind::Field,
        10 => SymbolKind::Enum,
        11 => SymbolKind::Interface,
        12 | 25 => SymbolKind::Function,
        13 | 15 => SymbolKind::Variable,
        14 | 16 | 17 | 22 => SymbolKind::Constant,
        23 => SymbolKind::Struct,
        _ => SymbolKind::Other,
    }
}

fn parse_document_symbol_item(item: &Value) -> Option<LspDocumentSymbol> {
    let name = item.get("name")?.as_str()?.to_string();
    let range = parse_lsp_position_range(item.get("range")?)?;
    let selection_range = item
        .get("selectionRange")
        .and_then(parse_lsp_position_range)
        .unwrap_or(range);
    let detail = item
        .get("detail")
        .and_then(Value::as_str)
        .filter(|detail| !detail.is_empty())
        .map(str::to_string);
    let children = item
        .get("children")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(parse_document_symbol_item)
                .collect()
        })
        .unwrap_or_default();
    Some(LspDocumentSymbol {
        name,
        detail,
        kind: parse_lsp_symbol_kind(item),
        range,
        selection_range,
        children,
    })
}

fn parse_document_symbols(value: &Value) -> Option<Vec<LspDocumentSymbol>> {
    let items = value.as_array()?;
    if items.iter().any(|item| item.get("location").is_some()) {
        // `SymbolInformation[]` is a flat response shape; each location range
        // becomes both the outline scope and selection target.
        let mut symbols = Vec::new();
        for item in items {
            let Some(name) = item.get("name").and_then(Value::as_str) else {
                continue;
            };
            let Some(range) = item
                .get("location")
                .and_then(|location| location.get("range"))
                .and_then(parse_lsp_position_range)
            else {
                continue;
            };
            let detail = item
                .get("containerName")
                .and_then(Value::as_str)
                .filter(|detail| !detail.is_empty())
                .map(str::to_string);
            symbols.push(LspDocumentSymbol {
                name: name.to_string(),
                detail,
                kind: parse_lsp_symbol_kind(item),
                range,
                selection_range: range,
                children: Vec::new(),
            });
        }
        return Some(symbols);
    }
    Some(
        items
            .iter()
            .filter_map(parse_document_symbol_item)
            .collect(),
    )
}

fn parse_workspace_symbol_item(item: &Value) -> Option<LspWorkspaceSymbol> {
    let name = item.get("name")?.as_str()?.to_string();
    let location = item.get("location")?;
    let uri = location.get("uri")?.as_str()?;
    let path = uri_to_path(uri)?;
    let path = std::fs::canonicalize(&path).unwrap_or(path);
    let (line, utf16_column) = position(location.pointer("/range/start")?)?;
    Some(LspWorkspaceSymbol {
        name,
        kind: parse_lsp_symbol_kind(item),
        path,
        line,
        utf16_column,
        resolved: true,
    })
}

fn parse_resolved_workspace_symbol(value: &Value) -> Option<LspWorkspaceSymbol> {
    parse_workspace_symbol_item(value)
}

#[cfg(test)]
fn parse_workspace_symbols(value: &Value) -> Vec<LspWorkspaceSymbol> {
    let Some(items) = value.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(parse_workspace_symbol_item)
        .collect()
}

fn parse_workspace_symbol_candidates(
    value: &Value,
    resolve_provider: bool,
) -> Vec<WorkspaceSymbolCandidate> {
    let Some(items) = value.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            if let Some(symbol) = parse_workspace_symbol_item(item) {
                return Some(WorkspaceSymbolCandidate {
                    symbol,
                    raw: item.clone(),
                });
            }
            if !resolve_provider {
                return None;
            }
            let name = item.get("name")?.as_str()?.to_string();
            let uri = item.pointer("/location/uri")?.as_str()?;
            let path = uri_to_path(uri)?;
            let path = std::fs::canonicalize(&path).unwrap_or(path);
            Some(WorkspaceSymbolCandidate {
                symbol: LspWorkspaceSymbol {
                    name,
                    kind: parse_lsp_symbol_kind(item),
                    path,
                    line: 0,
                    utf16_column: 0,
                    resolved: false,
                },
                raw: item.clone(),
            })
        })
        .collect()
}

fn parse_folding_ranges(value: &Value) -> Option<Vec<LspFoldingRange>> {
    let items = value.as_array()?;
    let mut ranges = Vec::with_capacity(items.len());
    for item in items {
        let Some(start_line) = item
            .get("startLine")
            .and_then(Value::as_u64)
            .and_then(|line| u32::try_from(line).ok())
        else {
            continue;
        };
        let Some(end_line) = item
            .get("endLine")
            .and_then(Value::as_u64)
            .and_then(|line| u32::try_from(line).ok())
        else {
            continue;
        };
        // Folding a single line has no visible effect and is invalid per the
        // LSP shape used by VS Code; ignore it and keep valid siblings.
        if end_line <= start_line {
            continue;
        }
        let kind = item
            .get("kind")
            .and_then(Value::as_str)
            .filter(|kind| !kind.is_empty())
            .map(str::to_string);
        let collapsed_text = item
            .get("collapsedText")
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .map(|text| text.chars().take(256).collect());
        ranges.push(LspFoldingRange {
            start_line,
            end_line,
            kind,
            collapsed_text,
        });
    }
    ranges.sort_by_key(|range| (range.start_line, range.end_line));
    ranges.dedup();
    Some(ranges)
}

fn parse_semantic_tokens_legend(capabilities: &Value) -> Option<SemanticTokensLegend> {
    let provider = capabilities.get("semanticTokensProvider")?;
    let full = provider.get("full")?;
    if full.is_null() || full == &Value::Bool(false) {
        return None;
    }
    let legend = provider.get("legend")?;
    let token_types: Vec<String> = legend
        .get("tokenTypes")?
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    if token_types.is_empty() {
        return None;
    }
    let token_modifiers = legend
        .get("tokenModifiers")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    Some(SemanticTokensLegend {
        token_types,
        token_modifiers,
    })
}

fn record_semantic_token_coverage(ranges: &mut Vec<(u32, u32)>, range: (u32, u32)) {
    ranges.push(range);
    ranges.sort_unstable();
    let mut merged: Vec<(u32, u32)> = Vec::with_capacity(ranges.len());
    for (start, end) in ranges.drain(..) {
        if let Some(last) = merged.last_mut() {
            if start <= last.1 {
                last.1 = last.1.max(end);
                continue;
            }
        }
        merged.push((start, end));
    }
    *ranges = merged;
}

fn evict_semantic_token_range_cache(
    lines: &mut BTreeMap<u32, Vec<SemanticToken>>,
    ranges: &mut Vec<(u32, u32)>,
    anchor: (u32, u32),
) -> u64 {
    if ranges.is_empty() {
        return 0;
    }
    let mut evicted = 0u64;
    let mut evicted_regions: Vec<(u32, u32)> = Vec::new();

    // A long scroll can merge every viewport into one contiguous interval.
    // Keep a bounded window around the newest response instead of letting a
    // single interval grow for the whole file.
    for range in ranges.iter_mut() {
        if range.0 <= anchor.0 && range.1 >= anchor.1 {
            let length = range.1.saturating_sub(range.0);
            if length > SEMANTIC_TOKEN_RANGE_MAX_CONTIGUOUS_LINES {
                let old = *range;
                let half_window = SEMANTIC_TOKEN_RANGE_MAX_CONTIGUOUS_LINES / 4;
                let keep_start = anchor.0.saturating_sub(half_window).max(old.0);
                let mut keep_end = anchor.1.saturating_add(half_window).min(old.1);
                if keep_end.saturating_sub(keep_start) > SEMANTIC_TOKEN_RANGE_MAX_CONTIGUOUS_LINES {
                    keep_end = keep_start.saturating_add(SEMANTIC_TOKEN_RANGE_MAX_CONTIGUOUS_LINES);
                }
                *range = (keep_start, keep_end);
                if old.0 < keep_start {
                    evicted_regions.push((old.0, keep_start));
                }
                if keep_end < old.1 {
                    evicted_regions.push((keep_end, old.1));
                }
                evicted = evicted.saturating_add(1);
            }
        }
    }
    for (start, end) in evicted_regions {
        lines.retain(|line, _| *line < start || *line >= end);
    }

    let total_lines = |ranges: &[(u32, u32)]| -> usize {
        ranges
            .iter()
            .map(|(start, end)| end.saturating_sub(*start) as usize)
            .sum()
    };
    while ranges.len() > SEMANTIC_TOKEN_RANGE_MAX_INTERVALS
        || total_lines(ranges) > SEMANTIC_TOKEN_RANGE_MAX_LINES
    {
        let anchor_index = ranges
            .iter()
            .position(|(start, end)| *start <= anchor.0 && *end >= anchor.1);
        let mut victim = None;
        let mut best_distance = 0u32;
        for (index, (start, end)) in ranges.iter().enumerate() {
            if ranges.len() > 1 && Some(index) == anchor_index {
                continue;
            }
            let distance = if *end <= anchor.0 {
                anchor.0.saturating_sub(*end)
            } else if *start >= anchor.1 {
                start.saturating_sub(anchor.1)
            } else {
                0
            };
            if victim.is_none() || distance > best_distance {
                victim = Some(index);
                best_distance = distance;
            }
        }
        let Some(index) = victim else {
            break;
        };
        let (start, end) = ranges.remove(index);
        lines.retain(|line, _| *line < start || *line >= end);
        evicted = evicted.saturating_add(1);
    }
    evicted
}

fn parse_semantic_tokens_delta_provider(capabilities: &Value) -> bool {
    capabilities
        .pointer("/semanticTokensProvider/full/delta")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn parse_semantic_token_data(value: &Value) -> Option<Vec<u32>> {
    let items = value.as_array()?;
    if !items.len().is_multiple_of(5) {
        return None;
    }
    let mut data = Vec::with_capacity(items.len());
    for item in items {
        data.push(u32::try_from(item.as_u64()?).ok()?);
    }
    Some(data)
}

fn decode_semantic_tokens(
    data: &[u32],
    legend: &SemanticTokensLegend,
) -> Option<BTreeMap<u32, Vec<SemanticToken>>> {
    if !data.len().is_multiple_of(5) {
        return None;
    }
    let mut lines: BTreeMap<u32, Vec<SemanticToken>> = BTreeMap::new();
    let mut line = 0u32;
    let mut start = 0u32;
    for chunk in data.as_chunks::<5>().0 {
        let delta_line = chunk[0];
        let delta_start = chunk[1];
        let length = chunk[2];
        let token_type = chunk[3];
        let modifiers = chunk[4];
        line = line.checked_add(delta_line)?;
        start = if delta_line == 0 {
            start.checked_add(delta_start)?
        } else {
            delta_start
        };
        if length == 0 || token_type as usize >= legend.token_types.len() {
            continue;
        }
        lines.entry(line).or_default().push(SemanticToken {
            start_utf16: start,
            length_utf16: length,
            token_type,
            modifiers,
        });
    }
    for tokens in lines.values_mut() {
        tokens.sort_by_key(|token| (token.start_utf16, token.length_utf16));
    }
    Some(lines)
}

fn parse_semantic_tokens(
    value: &Value,
    legend: &SemanticTokensLegend,
) -> Option<SemanticTokensDocument> {
    let data = parse_semantic_token_data(value.get("data")?)?;
    let lines = decode_semantic_tokens(&data, legend)?;
    let result_id = value
        .get("resultId")
        .and_then(Value::as_str)
        .map(str::to_string);
    Some(SemanticTokensDocument {
        lines,
        data,
        result_id,
    })
}

fn apply_semantic_tokens_delta(
    previous: &SemanticTokensDocument,
    value: &Value,
    legend: &SemanticTokensLegend,
) -> Option<SemanticTokensDocument> {
    // A few servers return a complete SemanticTokens payload from the delta
    // method; accept that shape instead of treating it as a protocol error.
    if value.get("data").is_some() && value.get("edits").is_none() {
        return parse_semantic_tokens(value, legend);
    }
    let edits = value.get("edits")?.as_array()?;
    let mut data = previous.data.clone();
    for edit in edits {
        let start = usize::try_from(edit.get("start")?.as_u64()?).ok()?;
        let delete_count = usize::try_from(edit.get("deleteCount")?.as_u64()?).ok()?;
        let end = start.checked_add(delete_count)?;
        if end > data.len() {
            return None;
        }
        let replacement = match edit.get("data") {
            Some(value) => parse_semantic_token_data(value)?,
            None => Vec::new(),
        };
        data.splice(start..end, replacement);
    }
    let lines = decode_semantic_tokens(&data, legend)?;
    let result_id = value
        .get("resultId")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| previous.result_id.clone());
    Some(SemanticTokensDocument {
        lines,
        data,
        result_id,
    })
}

fn parse_character_list(value: &Value) -> Option<Vec<String>> {
    let items = value.as_array()?;
    Some(
        items
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|character| character.chars().count() == 1)
            .map(str::to_string)
            .collect(),
    )
}

fn character_list_contains(characters: &[String], ch: char) -> bool {
    characters
        .iter()
        .any(|candidate| candidate.chars().eq(std::iter::once(ch)))
}

fn signature_help_context(
    trigger_character: Option<&str>,
    trigger_kind: u32,
    is_retrigger: bool,
) -> Value {
    let mut context = json!({
        "triggerKind": trigger_kind,
        "isRetrigger": is_retrigger,
    });
    if let Some(character) = trigger_character {
        context["triggerCharacter"] = json!(character);
    }
    context
}

fn completion_context(trigger_character: Option<&str>, trigger_kind: u32) -> Value {
    let mut context = json!({ "triggerKind": trigger_kind });
    if let Some(character) = trigger_character {
        context["triggerCharacter"] = json!(character);
    }
    context
}

fn parse_diagnostic(value: &Value) -> Option<Diagnostic> {
    let (start_line, start_character) = position(value.pointer("/range/start")?)?;
    let (end_line, end_character) = position(value.pointer("/range/end")?)?;
    Some(Diagnostic {
        start_line,
        start_character,
        end_line,
        end_character,
        severity: value.get("severity").and_then(Value::as_i64).unwrap_or(3),
        message: value.get("message")?.as_str()?.to_string(),
    })
}

fn parse_call_hierarchy_item(value: &Value) -> Option<LspCallHierarchyItem> {
    let name = value
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())?
        .to_string();
    let uri = value.get("uri").and_then(Value::as_str)?;
    let path = uri_to_path(uri)?;
    let range = parse_lsp_position_range(value.get("range")?)?;
    let selection_range = value
        .get("selectionRange")
        .and_then(parse_lsp_position_range)
        .unwrap_or(range);
    let detail = value
        .get("detail")
        .and_then(Value::as_str)
        .filter(|detail| !detail.trim().is_empty())
        .map(str::to_string);
    Some(LspCallHierarchyItem {
        name,
        kind: parse_lsp_symbol_kind(value),
        detail,
        path,
        range,
        selection_range,
        raw: value.clone(),
    })
}

fn parse_call_hierarchy_items(value: &Value) -> Vec<LspCallHierarchyItem> {
    let Some(items) = value.as_array() else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut parsed = Vec::new();
    for item in items {
        let Some(item) = parse_call_hierarchy_item(item) else {
            continue;
        };
        let key = (
            item.path.clone(),
            item.selection_range.start_line,
            item.selection_range.start_character,
            item.selection_range.end_line,
            item.selection_range.end_character,
            item.name.clone(),
        );
        if seen.insert(key) {
            parsed.push(item);
            if parsed.len() >= MAX_CALL_HIERARCHY_ITEMS {
                break;
            }
        }
    }
    parsed
}

fn parse_call_hierarchy_calls(value: &Value, incoming: bool) -> Vec<LspCallHierarchyCall> {
    let Some(entries) = value.as_array() else {
        return Vec::new();
    };
    let side = if incoming { "from" } else { "to" };
    let mut calls = Vec::new();
    for entry in entries {
        let Some(item) = entry.get(side).and_then(parse_call_hierarchy_item) else {
            continue;
        };
        let from_ranges = entry
            .get("fromRanges")
            .and_then(Value::as_array)
            .map(|ranges| {
                ranges
                    .iter()
                    .filter_map(parse_lsp_position_range)
                    .take(64)
                    .collect()
            })
            .unwrap_or_default();
        calls.push(LspCallHierarchyCall { item, from_ranges });
        if calls.len() >= MAX_CALL_HIERARCHY_CALLS {
            break;
        }
    }
    calls
}

fn parse_document_link(item: &Value) -> Option<LspDocumentLink> {
    let range = parse_lsp_position_range(item.get("range")?)?;
    let target = match item.get("target") {
        None | Some(Value::Null) => None,
        Some(Value::String(target)) if target.is_empty() => None,
        Some(Value::String(target)) => Some(target.clone()),
        Some(_) => return None,
    };
    let tooltip = match item.get("tooltip") {
        None | Some(Value::Null) => None,
        Some(Value::String(tooltip)) if tooltip.is_empty() => None,
        Some(Value::String(tooltip)) => Some(tooltip.clone()),
        Some(_) => return None,
    };
    Some(LspDocumentLink {
        range,
        target,
        tooltip,
        raw: item.clone(),
    })
}

fn parse_document_links(value: &Value) -> Vec<LspDocumentLink> {
    let Some(items) = value.as_array() else {
        return Vec::new();
    };
    let mut links: Vec<LspDocumentLink> = items.iter().filter_map(parse_document_link).collect();
    links.sort_by_key(|link| {
        (
            link.range.start_line,
            link.range.start_character,
            link.range.end_line,
            link.range.end_character,
            link.target.clone(),
        )
    });
    links.truncate(MAX_DOCUMENT_LINKS);
    links
}

fn merge_resolved_document_link(link: &mut LspDocumentLink, value: &Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    if let Some(range) = object.get("range") {
        let Some(parsed) = parse_lsp_position_range(range) else {
            return false;
        };
        link.range = parsed;
    }
    if let Some(target) = object.get("target") {
        link.target = match target {
            Value::Null => None,
            Value::String(text) if text.is_empty() => None,
            Value::String(text) => Some(text.clone()),
            _ => return false,
        };
    }
    if let Some(tooltip) = object.get("tooltip") {
        link.tooltip = match tooltip {
            Value::Null => None,
            Value::String(text) if text.is_empty() => None,
            Value::String(text) => Some(text.clone()),
            _ => return false,
        };
    }
    link.raw = value.clone();
    true
}

fn parse_selection_ranges(
    value: &Value,
    expected_positions: usize,
) -> Result<Vec<Vec<LspPositionRange>>, String> {
    if value.is_null() {
        return Ok(vec![Vec::new(); expected_positions]);
    }
    let items = value
        .as_array()
        .ok_or_else(|| "The selectionRange response is not an array".to_string())?;
    if items.len() != expected_positions {
        return Err(format!(
            "selectionRange count mismatch: expected {expected_positions}, got {}",
            items.len()
        ));
    }
    let mut chains = Vec::with_capacity(items.len());
    for item in items {
        if item.is_null() {
            chains.push(Vec::new());
            continue;
        }
        let mut chain: Vec<LspPositionRange> = Vec::new();
        let mut current = Some(item);
        for depth in 0..=MAX_SELECTION_RANGE_DEPTH {
            let Some(node) = current else { break };
            if depth == MAX_SELECTION_RANGE_DEPTH {
                return Err("The selectionRange nesting depth exceeds the limit".to_string());
            }
            let range = node
                .get("range")
                .and_then(parse_lsp_position_range)
                .ok_or_else(|| "selectionRange contains an invalid range".to_string())?;
            if let Some(child) = chain.last().copied() {
                let contains = (range.start_line, range.start_character)
                    <= (child.start_line, child.start_character)
                    && (range.end_line, range.end_character)
                        >= (child.end_line, child.end_character);
                if !contains {
                    return Err(
                        "selectionRange parent and child ranges are not properly nested"
                            .to_string(),
                    );
                }
                if range != child {
                    chain.push(range);
                }
            } else {
                chain.push(range);
            }
            current = node.get("parent").filter(|parent| !parent.is_null());
        }
        chains.push(chain);
    }
    Ok(chains)
}

fn parse_document_highlight(item: &Value) -> Option<DocumentHighlight> {
    let range = item.get("range")?;
    let start_line = u32::try_from(range.pointer("/start/line")?.as_u64()?).ok()?;
    let start_character = u32::try_from(range.pointer("/start/character")?.as_u64()?).ok()?;
    let end_line = u32::try_from(range.pointer("/end/line")?.as_u64()?).ok()?;
    let end_character = u32::try_from(range.pointer("/end/character")?.as_u64()?).ok()?;
    if (start_line, start_character) >= (end_line, end_character) {
        return None;
    }
    let kind = match item.get("kind").and_then(Value::as_u64) {
        Some(2) => DocumentHighlightKind::Read,
        Some(3) => DocumentHighlightKind::Write,
        _ => DocumentHighlightKind::Text,
    };
    Some(DocumentHighlight {
        start_line,
        start_character,
        end_line,
        end_character,
        kind,
    })
}

fn parse_document_highlights(value: &Value) -> Vec<DocumentHighlight> {
    let Some(items) = value.as_array() else {
        return Vec::new();
    };
    let mut highlights: Vec<DocumentHighlight> =
        items.iter().filter_map(parse_document_highlight).collect();
    highlights.sort_by_key(|highlight| {
        (
            highlight.start_line,
            highlight.start_character,
            highlight.end_line,
            highlight.end_character,
            match highlight.kind {
                DocumentHighlightKind::Text => 0,
                DocumentHighlightKind::Read => 1,
                DocumentHighlightKind::Write => 2,
            },
        )
    });
    highlights.dedup();
    highlights.truncate(MAX_DOCUMENT_HIGHLIGHTS);
    highlights
}

fn parse_hover(value: &Value) -> Option<String> {
    let contents = value.get("contents")?;
    let mut pieces = Vec::new();
    collect_hover_pieces(contents, &mut pieces);
    let text = pieces.join("\n");
    (!text.trim().is_empty()).then_some(text)
}

fn collect_hover_pieces(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(text) => out.push(text.clone()),
        Value::Array(items) => {
            for item in items {
                collect_hover_pieces(item, out);
            }
        }
        Value::Object(map) => {
            if let Some(text) = map.get("value").and_then(Value::as_str) {
                out.push(text.to_string());
            }
        }
        _ => {}
    }
}

fn documentation_text(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(text) => (!text.trim().is_empty()).then(|| text.clone()),
        Value::Object(map) => map
            .get("value")
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty())
            .map(str::to_string),
        _ => None,
    }
}

fn char_offsets_for_label(signature: &str, parameter: &str) -> Option<(usize, usize)> {
    let byte_start = signature.find(parameter)?;
    let start = signature[..byte_start].chars().count();
    let end = start + parameter.chars().count();
    Some((start, end))
}

fn parse_signature_help(value: &Value) -> Option<SignatureHelpState> {
    let raw_signatures = value.get("signatures")?.as_array()?;
    let mut signatures = Vec::new();
    for raw in raw_signatures {
        let label = raw.get("label")?.as_str()?.to_string();
        let documentation = documentation_text(raw.get("documentation"));
        let label_chars = label.chars().count();
        let mut parameters = Vec::new();
        if let Some(raw_parameters) = raw.get("parameters").and_then(Value::as_array) {
            for parameter in raw_parameters {
                let (parameter_label, mut highlight) = match parameter.get("label")? {
                    Value::String(raw_label) => {
                        let highlight = char_offsets_for_label(&label, raw_label);
                        (raw_label.clone(), highlight)
                    }
                    Value::Array(bounds) if bounds.len() == 2 => {
                        let start = bounds[0].as_u64()? as usize;
                        let end = bounds[1].as_u64()? as usize;
                        let end = end.min(label_chars);
                        let start = start.min(end);
                        let text: String = label.chars().skip(start).take(end - start).collect();
                        (text, Some((start, end)))
                    }
                    _ => continue,
                };
                if highlight.is_none() {
                    highlight = char_offsets_for_label(&label, &parameter_label);
                }
                parameters.push(SignatureParameter {
                    label: parameter_label,
                    documentation: documentation_text(parameter.get("documentation")),
                    highlight,
                });
            }
        }
        signatures.push(SignatureItem {
            label,
            documentation,
            parameters,
        });
    }
    if signatures.is_empty() {
        return None;
    }
    let active_signature = value
        .get("activeSignature")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let active_signature = active_signature.min(signatures.len() - 1);
    let active_parameter = value
        .get("activeParameter")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let active_parameter = if signatures[active_signature].parameters.is_empty() {
        0
    } else {
        active_parameter.min(signatures[active_signature].parameters.len() - 1)
    };
    Some(SignatureHelpState {
        signatures,
        active_signature,
        active_parameter,
    })
}

fn completion_insert_text(item: &Value) -> Option<String> {
    item.pointer("/textEdit/newText")
        .and_then(Value::as_str)
        .or_else(|| item.get("insertText").and_then(Value::as_str))
        .map(str::to_string)
}

fn completion_insert_text_format(item: &Value) -> Option<i64> {
    item.get("insertTextFormat")
        .and_then(Value::as_i64)
        .filter(|format| matches!(format, 1 | 2))
}

fn parse_completion_range(value: &Value) -> Option<CompletionEditRange> {
    let (start_line, start_character) = position(value.get("start")?)?;
    let (end_line, end_character) = position(value.get("end")?)?;
    Some(CompletionEditRange {
        start_line,
        start_character,
        end_line,
        end_character,
    })
}

fn completion_edit_ranges(
    item: &Value,
) -> (
    Option<CompletionEditRange>,
    Option<CompletionEditRange>,
    Option<CompletionEditRange>,
) {
    let Some(text_edit) = item.get("textEdit") else {
        return (None, None, None);
    };
    (
        text_edit.get("range").and_then(parse_completion_range),
        text_edit.get("insert").and_then(parse_completion_range),
        text_edit.get("replace").and_then(parse_completion_range),
    )
}

fn parse_commit_characters(item: &Value) -> Vec<char> {
    item.get("commitCharacters")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .filter_map(|text| {
                    let mut chars = text.chars();
                    let ch = chars.next()?;
                    chars.next().is_none().then_some(ch)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_completion_item(item: &Value) -> Option<CompletionItem> {
    let label = item.get("label")?.as_str()?.to_string();
    let insert_text = completion_insert_text(item).unwrap_or_else(|| label.clone());
    let (edit_range, insert_range, replace_range) = completion_edit_ranges(item);
    Some(CompletionItem {
        label,
        detail: item
            .get("detail")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        insert_text,
        insert_text_format: completion_insert_text_format(item).unwrap_or(1),
        kind: item.get("kind").and_then(Value::as_i64).unwrap_or(1),
        documentation: documentation_text(item.get("documentation")),
        additional_edits: item
            .get("additionalTextEdits")
            .map(parse_text_edit_array)
            .unwrap_or_default(),
        command: item.get("command").and_then(parse_command),
        edit_range,
        insert_range,
        replace_range,
        commit_characters: parse_commit_characters(item),
        raw: item.clone(),
        resolve_attempted: false,
    })
}

fn parse_completions(value: &Value) -> Vec<CompletionItem> {
    let items = value
        .get("items")
        .and_then(Value::as_array)
        .or_else(|| value.as_array());
    let Some(items) = items else {
        return Vec::new();
    };
    items.iter().filter_map(parse_completion_item).collect()
}

fn completion_item_payload(item: &CompletionItem) -> Value {
    if item.raw.is_object() {
        return item.raw.clone();
    }
    let mut value = json!({
        "label": item.label,
        "kind": item.kind,
        "insertText": item.insert_text,
    });
    if item.insert_text_format != 1 {
        value["insertTextFormat"] = json!(item.insert_text_format);
    }
    if !item.detail.is_empty() {
        value["detail"] = json!(item.detail);
    }
    if let Some(documentation) = &item.documentation {
        value["documentation"] = json!(documentation);
    }
    if !item.additional_edits.is_empty() {
        value["additionalTextEdits"] = Value::Array(
            item.additional_edits
                .iter()
                .map(|edit| {
                    json!({
                        "range": {
                            "start": {"line": edit.start_line, "character": edit.start_character},
                            "end": {"line": edit.end_line, "character": edit.end_character},
                        },
                        "newText": edit.new_text,
                    })
                })
                .collect(),
        );
    }
    if let Some(command) = &item.command {
        value["command"] = json!({
            "title": command.title,
            "command": command.command,
            "arguments": command.arguments,
        });
    }
    if !item.commit_characters.is_empty() {
        value["commitCharacters"] = json!(item
            .commit_characters
            .iter()
            .map(char::to_string)
            .collect::<Vec<_>>());
    }
    value
}

fn merge_resolved_completion(item: &mut CompletionItem, value: &Value) -> bool {
    let Some(label) = value.get("label").and_then(Value::as_str) else {
        return false;
    };
    if label != item.label {
        return false;
    }
    if let Some(detail) = value.get("detail").and_then(Value::as_str) {
        item.detail = detail.to_string();
    }
    if let Some(documentation) = documentation_text(value.get("documentation")) {
        item.documentation = Some(documentation);
    }
    if let Some(edits) = value.get("additionalTextEdits") {
        item.additional_edits = parse_text_edit_array(edits);
    }
    if let Some(command) = value.get("command") {
        item.command = parse_command(command);
    }
    if let Some(format) = completion_insert_text_format(value) {
        item.insert_text_format = format;
    }
    if value.get("textEdit").is_some() || value.get("insertText").is_some() {
        if let Some(insert_text) = completion_insert_text(value) {
            item.insert_text = insert_text;
        }
        let (edit_range, insert_range, replace_range) = completion_edit_ranges(value);
        item.edit_range = edit_range;
        item.insert_range = insert_range;
        item.replace_range = replace_range;
    }
    if value.get("commitCharacters").is_some() {
        item.commit_characters = parse_commit_characters(value);
    }
    if let Some(kind) = value.get("kind").and_then(Value::as_i64) {
        item.kind = kind;
    }
    item.raw = value.clone();
    item.resolve_attempted = true;
    true
}

fn parse_location(value: &Value) -> Option<LspLocation> {
    let uri = value
        .get("uri")
        .or_else(|| value.get("targetUri"))?
        .as_str()?;
    let path = uri_to_path(uri)?;
    let path = std::fs::canonicalize(&path).unwrap_or(path);
    let start = value
        .pointer("/range/start")
        .or_else(|| value.pointer("/targetSelectionRange/start"))
        .or_else(|| value.pointer("/targetRange/start"))?;
    let (line, utf16_column) = position(start)?;
    Some(LspLocation {
        path,
        line,
        utf16_column,
    })
}

fn parse_definition(value: &Value) -> Option<LspLocation> {
    let first = value
        .as_array()
        .and_then(|items| items.first())
        .unwrap_or(value);
    parse_location(first)
}

fn parse_locations(value: &Value) -> Vec<LspLocation> {
    let items: Vec<&Value> = match value {
        Value::Array(items) => items.iter().collect(),
        Value::Null => Vec::new(),
        other => vec![other],
    };
    let mut locations: Vec<LspLocation> = items.into_iter().filter_map(parse_location).collect();
    locations.sort();
    locations.dedup();
    locations
}

fn parse_text_edit(value: &Value) -> Option<LspTextEdit> {
    let (start_line, start_character) = position(value.pointer("/range/start")?)?;
    let (end_line, end_character) = position(value.pointer("/range/end")?)?;
    let new_text = value.get("newText")?.as_str()?.to_string();
    Some(LspTextEdit {
        start_line,
        start_character,
        end_line,
        end_character,
        new_text,
    })
}

fn parse_text_edit_array(value: &Value) -> Vec<LspTextEdit> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(parse_text_edit)
        .collect()
}

fn parse_workspace_edit(value: &Value) -> Option<WorkspaceEdit> {
    let mut changes: BTreeMap<PathBuf, Vec<LspTextEdit>> = BTreeMap::new();
    if let Some(entries) = value.get("changes").and_then(Value::as_object) {
        for (uri, edits) in entries {
            let Some(path) = uri_to_path(uri) else {
                continue;
            };
            let path = std::fs::canonicalize(&path).unwrap_or(path);
            let parsed = parse_text_edit_array(edits);
            if !parsed.is_empty() {
                changes.entry(path).or_default().extend(parsed);
            }
        }
    }
    if let Some(document_changes) = value.get("documentChanges").and_then(Value::as_array) {
        for change in document_changes {
            let Some(uri) = change.pointer("/textDocument/uri").and_then(Value::as_str) else {
                continue;
            };
            let Some(path) = uri_to_path(uri) else {
                continue;
            };
            let path = std::fs::canonicalize(&path).unwrap_or(path);
            let Some(edits) = change.get("edits") else {
                continue;
            };
            let parsed = parse_text_edit_array(edits);
            if !parsed.is_empty() {
                changes.entry(path).or_default().extend(parsed);
            }
        }
    }
    Some(WorkspaceEdit { changes })
}

fn parse_command(value: &Value) -> Option<LspCommand> {
    let command = value.get("command")?.as_str()?.to_string();
    Some(LspCommand {
        title: value
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or(&command)
            .to_string(),
        command,
        arguments: value
            .get("arguments")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
    })
}

fn parse_code_actions(value: &Value) -> Vec<CodeActionItem> {
    let Some(items) = value.as_array() else {
        return Vec::new();
    };
    let mut actions: Vec<CodeActionItem> = items
        .iter()
        .filter_map(|item| {
            if item
                .get("disabled")
                .is_some_and(|disabled| !disabled.is_null() && disabled != &Value::Bool(false))
            {
                return None;
            }
            let title = item.get("title")?.as_str()?.to_string();
            let edit = item.get("edit").and_then(parse_workspace_edit);
            let command = item.get("command").and_then(|command| {
                if command.is_string() {
                    parse_command(item)
                } else {
                    parse_command(command)
                }
            });
            if edit.is_none() && command.is_none() {
                return None;
            }
            Some(CodeActionItem {
                title,
                kind: item.get("kind").and_then(Value::as_str).map(str::to_string),
                is_preferred: item
                    .get("isPreferred")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                edit,
                command,
            })
        })
        .collect();
    // Stable rank: server-preferred quick fixes win, then original server order.
    actions.sort_by_key(|action| !action.is_preferred);
    actions
}

/// Convert a character column to an LSP UTF-16 column.
pub fn utf16_column(line: &str, char_column: usize) -> u32 {
    line.chars()
        .take(char_column)
        .map(|ch| ch.len_utf16() as u32)
        .sum()
}

/// Convert an LSP UTF-16 column to an editor character column.
pub fn char_column_from_utf16(line: &str, utf16: u32) -> u32 {
    let mut units = 0u32;
    for (index, ch) in line.chars().enumerate() {
        if units >= utf16 {
            return index as u32;
        }
        units += ch.len_utf16() as u32;
    }
    line.chars().count() as u32
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_columns_round_trip_with_cjk_and_emoji() {
        let line = "a中😀b";
        assert_eq!(utf16_column(line, 0), 0);
        assert_eq!(utf16_column(line, 2), 2);
        assert_eq!(utf16_column(line, 3), 4);
        assert_eq!(utf16_column(line, 4), 5);
        assert_eq!(char_column_from_utf16(line, 4), 3);
        assert_eq!(char_column_from_utf16(line, 2), 2);
    }

    #[test]
    fn parses_diagnostics_and_hover() {
        let diagnostic = json!({
            "range": {"start": {"line": 2, "character": 4}, "end": {"line": 2, "character": 7}},
            "severity": 1,
            "message": "cannot find value"
        });
        let parsed = parse_diagnostic(&diagnostic).unwrap();
        assert_eq!(parsed.start_line, 2);
        assert_eq!(parsed.severity, 1);
        assert_eq!(parsed.message, "cannot find value");

        let hover = json!({"contents": {"kind": "markdown", "value": "fn main()"}});
        assert_eq!(parse_hover(&hover).as_deref(), Some("fn main()"));
        let marked = json!({"contents": [{"language": "rust", "value": "let x: i32"}, "docs"]});
        assert_eq!(parse_hover(&marked).as_deref(), Some("let x: i32\ndocs"));
    }

    #[test]
    fn parses_document_highlights_with_kinds_and_range_validation() {
        let highlights = parse_document_highlights(&json!([
            {
                "range": {"start": {"line": 1, "character": 6}, "end": {"line": 1, "character": 12}},
                "kind": 3
            },
            {
                "range": {"start": {"line": 0, "character": 4}, "end": {"line": 0, "character": 8}},
                "kind": 2
            },
            {
                "range": {"start": {"line": 0, "character": 10}, "end": {"line": 0, "character": 13}}
            },
            {
                "range": {"start": {"line": 0, "character": 9}, "end": {"line": 0, "character": 9}}
            },
            {
                "range": {"start": {"line": 2, "character": 5}, "end": {"line": 1, "character": 1}},
                "kind": 2
            },
            {
                "range": {"start": {"line": 3, "character": 0}, "end": {"line": 4, "character": 2}},
                "kind": 99
            },
            {"kind": 2}
        ]));
        assert_eq!(highlights.len(), 4);
        assert_eq!(highlights[0].kind, DocumentHighlightKind::Read);
        assert_eq!(
            (highlights[0].start_line, highlights[0].start_character),
            (0, 4)
        );
        assert_eq!(highlights[1].kind, DocumentHighlightKind::Text);
        assert_eq!((highlights[2].start_line, highlights[2].end_line), (1, 1));
        assert_eq!(highlights[2].kind, DocumentHighlightKind::Write);
        assert_eq!(highlights[3].kind, DocumentHighlightKind::Text);
        assert_eq!((highlights[3].start_line, highlights[3].end_line), (3, 4));
        assert!(parse_document_highlights(&json!({"not": "an array"})).is_empty());
    }

    #[test]
    fn parses_selection_range_chains_and_rejects_bad_nesting_or_alignment() {
        let chains = parse_selection_ranges(
            &json!([
                {
                    "range": {"start": {"line": 0, "character": 4}, "end": {"line": 0, "character": 9}},
                    "parent": {
                        "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 14}},
                        "parent": {
                            "range": {"start": {"line": 0, "character": 0}, "end": {"line": 2, "character": 1}}
                        }
                    }
                },
                null
            ]),
            2,
        )
        .expect("valid selection ranges");
        assert_eq!(chains.len(), 2);
        assert_eq!(chains[0].len(), 3);
        assert_eq!(
            (chains[0][0].start_character, chains[0][0].end_character),
            (4, 9)
        );
        assert_eq!((chains[0][2].start_line, chains[0][2].end_line), (0, 2));
        assert!(chains[1].is_empty());

        assert!(parse_selection_ranges(&json!([]), 1).is_err());
        assert!(parse_selection_ranges(
            &json!([{
                "range": {"start": {"line": 0, "character": 4}, "end": {"line": 0, "character": 9}},
                "parent": {"range": {"start": {"line": 0, "character": 5}, "end": {"line": 0, "character": 12}}}
            }]),
            1
        )
        .is_err());
        let null_chains = parse_selection_ranges(&Value::Null, 2).expect("null ranges");
        assert_eq!(null_chains.len(), 2);
        assert!(null_chains.iter().all(Vec::is_empty));
    }

    #[test]
    fn parses_document_links_and_merges_lazy_resolution() {
        let parsed = parse_document_links(&json!([
            {
                "range": {"start": {"line": 1, "character": 4}, "end": {"line": 1, "character": 9}},
                "data": {"id": "second"}
            },
            {
                "range": {"start": {"line": 0, "character": 1}, "end": {"line": 0, "character": 5}},
                "target": "https://example.com/docs",
                "tooltip": "Open docs"
            },
            {
                "range": {"start": {"line": 0, "character": 9}, "end": {"line": 0, "character": 3}},
                "target": "https://invalid.example"
            },
            {
                "range": {"start": {"line": 2, "character": 0}, "end": {"line": 2, "character": 2}},
                "target": 42
            }
        ]));
        assert_eq!(parsed.len(), 2);
        assert_eq!(
            parsed[0].target.as_deref(),
            Some("https://example.com/docs")
        );
        assert_eq!(parsed[0].tooltip.as_deref(), Some("Open docs"));
        assert_eq!(parsed[1].range.start_line, 1);
        assert!(parsed[1].target.is_none());
        assert_eq!(parsed[1].raw.pointer("/data/id"), Some(&json!("second")));

        let mut unresolved = parsed[1].clone();
        assert!(merge_resolved_document_link(
            &mut unresolved,
            &json!({
                "target": "file:///work/demo.rs#L4,2",
                "tooltip": "Resolved target"
            })
        ));
        assert_eq!(
            unresolved.target.as_deref(),
            Some("file:///work/demo.rs#L4,2")
        );
        assert_eq!(unresolved.tooltip.as_deref(), Some("Resolved target"));
        assert_eq!(
            (unresolved.range.start_line, unresolved.range.end_line),
            (1, 1)
        );
        assert!(!merge_resolved_document_link(
            &mut unresolved,
            &json!("not an object")
        ));
        assert!(!merge_resolved_document_link(
            &mut unresolved,
            &json!({"range": {"start": {"line": 2, "character": 0}, "end": {"line": 1, "character": 0}}})
        ));
    }

    #[test]
    fn parses_call_hierarchy_items_and_directional_calls() {
        let root = json!({
            "name": "configured",
            "kind": 12,
            "detail": "def configured",
            "uri": "file:///work/demo.py",
            "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 20}},
            "selectionRange": {"start": {"line": 0, "character": 4}, "end": {"line": 0, "character": 13}},
            "data": {"id": "root"}
        });
        let helper = json!({
            "name": "helper",
            "kind": 6,
            "uri": "file:///work/helper.py",
            "range": {"start": {"line": 2, "character": 0}, "end": {"line": 2, "character": 10}},
            "selectionRange": {"start": {"line": 2, "character": 0}, "end": {"line": 2, "character": 6}},
            "data": {"id": "helper"}
        });
        let items = parse_call_hierarchy_items(&json!([
            root.clone(),
            root.clone(),
            {
                "name": "invalid",
                "uri": "file:///work/bad.py",
                "range": {"start": {"line": 2, "character": 0}, "end": {"line": 1, "character": 0}},
                "selectionRange": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 2}}
            },
            helper.clone()
        ]));
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].name, "configured");
        assert_eq!(items[0].kind, SymbolKind::Function);
        assert_eq!(items[0].detail.as_deref(), Some("def configured"));
        assert_eq!(items[0].path, PathBuf::from("/work/demo.py"));
        assert_eq!(items[0].raw.pointer("/data/id"), Some(&json!("root")));

        let outgoing = parse_call_hierarchy_calls(
            &json!([
                {
                    "to": helper,
                    "fromRanges": [
                        {"start": {"line": 0, "character": 7}, "end": {"line": 0, "character": 15}},
                        {"start": {"line": 9, "character": 8}, "end": {"line": 9, "character": 2}}
                    ]
                },
                {"to": {"name": "broken", "uri": "relative.py"}}
            ]),
            false,
        );
        assert_eq!(outgoing.len(), 1);
        assert_eq!(outgoing[0].item.name, "helper");
        assert_eq!(outgoing[0].from_ranges.len(), 1);
        assert_eq!(outgoing[0].from_ranges[0].start_character, 7);

        let incoming = parse_call_hierarchy_calls(
            &json!([
                {
                    "from": root,
                    "fromRanges": [
                        {"start": {"line": 4, "character": 2}, "end": {"line": 4, "character": 12}}
                    ]
                }
            ]),
            true,
        );
        assert_eq!(incoming.len(), 1);
        assert_eq!(incoming[0].item.name, "configured");
        assert_eq!(incoming[0].from_ranges[0].start_line, 4);
    }

    #[test]
    fn parses_signature_help_ranges_documentation_and_active_indices() {
        let value = json!({
            "signatures": [
                {
                    "label": "fn demo(x: i32, name: &str) -> i32",
                    "documentation": {"kind": "markdown", "value": "first docs"},
                    "parameters": [
                        {"label": [8, 14], "documentation": {"kind": "markdown", "value": "x docs"}},
                        {"label": "name: &str", "documentation": "name docs"}
                    ]
                },
                {
                    "label": "fn demo(value: Vec<u8>)",
                    "documentation": "second docs",
                    "activeParameter": 0,
                    "parameters": [{"label": [8, 22]}]
                }
            ],
            "activeSignature": 1,
            "activeParameter": 9
        });
        let state = parse_signature_help(&value).expect("signature help");
        assert_eq!(state.active_signature, 1);
        assert_eq!(state.active_parameter, 0);
        assert_eq!(state.signatures.len(), 2);
        assert_eq!(
            state.signatures[0].documentation.as_deref(),
            Some("first docs")
        );
        assert_eq!(state.signatures[0].parameters[0].label, "x: i32");
        assert_eq!(state.signatures[0].parameters[0].highlight, Some((8, 14)));
        assert_eq!(
            state.signatures[0].parameters[0].documentation.as_deref(),
            Some("x docs")
        );
        assert_eq!(state.signatures[0].parameters[1].highlight, Some((16, 26)));
        assert_eq!(state.signatures[1].label, "fn demo(value: Vec<u8>)");
        assert_eq!(state.signatures[1].parameters[0].label, "value: Vec<u8>");
        assert_eq!(
            state.signatures[1].documentation.as_deref(),
            Some("second docs")
        );

        let clamped = parse_signature_help(&json!({
            "signatures": [{"label": "f(a)", "parameters": [{"label": "a"}]}],
            "activeSignature": 99,
            "activeParameter": 99
        }))
        .unwrap();
        assert_eq!(clamped.active_signature, 0);
        assert_eq!(clamped.active_parameter, 0);
        assert!(parse_signature_help(&json!({"signatures": []})).is_none());
    }

    #[test]
    fn launch_config_retains_env_and_initialization_options_for_restarts() {
        let root = std::env::temp_dir();
        let mut env = BTreeMap::new();
        env.insert("RUSTCODE_TEST_ENV".into(), "value-42".into());
        let options = json!({"analysis": {"strict": true}, "count": 7});
        let manager = LspManager::start_command_with_options(
            &root,
            "missing-test-lsp",
            PathBuf::from("definitely-missing-rustcode-lsp"),
            vec!["--stdio".into()],
            env,
            Some(options.clone()),
        );
        let launch = manager.launch.as_ref().expect("launch config retained");
        assert_eq!(
            launch.env.get("RUSTCODE_TEST_ENV").map(String::as_str),
            Some("value-42")
        );
        assert_eq!(launch.initialization_options.as_ref(), Some(&options));
        assert_eq!(launch.args, ["--stdio"]);
    }

    #[test]
    fn parses_incremental_text_document_sync_modes() {
        assert_eq!(
            parse_text_document_sync(&json!({})),
            TextDocumentSyncMode::Full
        );
        assert_eq!(
            parse_text_document_sync(&json!({"textDocumentSync": 1})),
            TextDocumentSyncMode::Full
        );
        assert_eq!(
            parse_text_document_sync(&json!({"textDocumentSync": 2})),
            TextDocumentSyncMode::Incremental
        );
        assert_eq!(
            parse_text_document_sync(&json!({"textDocumentSync": 0})),
            TextDocumentSyncMode::None
        );
        assert_eq!(
            parse_text_document_sync(&json!({"textDocumentSync": {"change": 2}})),
            TextDocumentSyncMode::Incremental
        );
        assert_eq!(
            parse_text_document_sync(&json!({"textDocumentSync": {"change": 0}})),
            TextDocumentSyncMode::None
        );

        let mut manager = LspManager::disabled("test");
        let action = manager.handle_event(ServiceEvent::Initialized(Ok(json!({
            "textDocumentSync": {"openClose": true, "change": 2}
        }))));
        assert!(matches!(action, Some(LspAction::SyncActive)));
        assert!(manager.supports_incremental_sync());
        assert_eq!(manager.incremental_changes_sent(), 0);
        assert_eq!(manager.full_changes_sent(), 0);
    }

    #[test]
    fn minimal_incremental_changes_use_utf16_ranges_and_noop_detection() {
        let replace = incremental_text_change("alpha\nbeta\ngamma\n", "alpha\nBETA!\ngamma\n")
            .expect("replacement change");
        assert_eq!((replace.start_line, replace.start_character), (1, 0));
        assert_eq!((replace.end_line, replace.end_character), (1, 4));
        assert_eq!(replace.text, "BETA!");

        let emoji = incremental_text_change("a😀b\n", "a😃b\n").expect("emoji change");
        assert_eq!((emoji.start_line, emoji.start_character), (0, 1));
        assert_eq!((emoji.end_line, emoji.end_character), (0, 3));
        assert_eq!(emoji.text, "😃");

        let after_emoji = incremental_text_change("😀\n", "😀x\n").expect("insert change");
        assert_eq!(
            (after_emoji.start_line, after_emoji.start_character),
            (0, 2)
        );
        assert_eq!((after_emoji.end_line, after_emoji.end_character), (0, 2));
        assert_eq!(after_emoji.text, "x");

        let crlf =
            incremental_text_change("one\r\ntwo\r\n", "one\r\ntwo!\r\n").expect("crlf change");
        assert_eq!((crlf.start_line, crlf.start_character), (1, 3));
        assert_eq!((crlf.end_line, crlf.end_character), (1, 3));
        assert_eq!(crlf.text, "!");

        let deletion = incremental_text_change("a\nb\nc\n", "a\nc\n").expect("delete change");
        assert_eq!((deletion.start_line, deletion.start_character), (1, 0));
        assert_eq!((deletion.end_line, deletion.end_character), (2, 0));
        assert!(deletion.text.is_empty());

        assert!(incremental_text_change("same", "same").is_none());
        let append = incremental_text_change("", "hello").expect("append");
        assert_eq!((append.start_line, append.start_character), (0, 0));
        assert_eq!(append.text, "hello");
        let clear = incremental_text_change("hello", "").expect("clear");
        assert_eq!((clear.end_line, clear.end_character), (0, 5));
        assert!(clear.text.is_empty());
    }

    #[test]
    fn parses_hierarchical_and_flat_document_symbols() {
        let hierarchical = json!([
            {
                "name": "Service",
                "detail": "struct Service",
                "kind": 23,
                "range": {"start": {"line": 0, "character": 0}, "end": {"line": 8, "character": 1}},
                "selectionRange": {"start": {"line": 0, "character": 11}, "end": {"line": 0, "character": 18}},
                "children": [
                    {
                        "name": "run",
                        "kind": 6,
                        "range": {"start": {"line": 2, "character": 4}, "end": {"line": 4, "character": 5}},
                        "selectionRange": {"start": {"line": 2, "character": 11}, "end": {"line": 2, "character": 14}}
                    }
                ]
            }
        ]);
        let symbols = parse_document_symbols(&hierarchical).expect("hierarchical symbols");
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "Service");
        assert_eq!(symbols[0].kind, SymbolKind::Struct);
        assert_eq!(symbols[0].detail.as_deref(), Some("struct Service"));
        assert_eq!(symbols[0].selection_range.start_character, 11);
        assert_eq!(symbols[0].children.len(), 1);
        assert_eq!(symbols[0].children[0].name, "run");
        assert_eq!(symbols[0].children[0].kind, SymbolKind::Method);

        let flat = json!([
            {
                "name": "Gamma",
                "kind": 12,
                "containerName": "module::sub",
                "location": {
                    "uri": "file:///tmp/demo.rs",
                    "range": {"start": {"line": 3, "character": 4}, "end": {"line": 3, "character": 9}}
                }
            },
            {
                "name": "Broken",
                "kind": 12,
                "location": {
                    "uri": "file:///tmp/demo.rs",
                    "range": {"start": {"line": 4, "character": 8}, "end": {"line": 4, "character": 2}}
                }
            }
        ]);
        let symbols = parse_document_symbols(&flat).expect("flat symbols");
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "Gamma");
        assert_eq!(symbols[0].kind, SymbolKind::Function);
        assert_eq!(symbols[0].detail.as_deref(), Some("module::sub"));
        assert_eq!(symbols[0].range.start_line, 3);
        assert_eq!(symbols[0].selection_range, symbols[0].range);
        assert_eq!(parse_document_symbols(&json!([])), Some(Vec::new()));
        assert!(parse_document_symbols(&json!({"not": "an array"})).is_none());
    }

    #[test]
    fn parses_workspace_symbols_and_skips_unresolved_locations() {
        let temp = std::env::temp_dir().join("rc-lsp-workspace-symbol-test.rs");
        let uri = path_to_uri(&temp);
        let symbols = parse_workspace_symbols(&json!([
            {
                "name": "build_index",
                "kind": 12,
                "location": {
                    "uri": uri,
                    "range": {"start": {"line": 7, "character": 6}, "end": {"line": 7, "character": 17}}
                }
            },
            {
                "name": "unresolved",
                "kind": 13,
                "location": {"uri": "file:///tmp/unresolved.rs"}
            },
            {
                "name": "virtual",
                "kind": 13,
                "location": {"uri": "untitled:demo"}
            }
        ]));
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "build_index");
        assert_eq!(symbols[0].kind, SymbolKind::Function);
        assert_eq!(symbols[0].line, 7);
        assert_eq!(symbols[0].utf16_column, 6);
        assert_eq!(symbols[0].path, uri_to_path(&uri).unwrap());
    }

    #[test]
    fn parses_uri_only_workspace_symbols_when_lazy_resolve_is_supported() {
        let temp = std::env::temp_dir().join("rc-lsp-unresolved-workspace-symbol.py");
        let uri = path_to_uri(&temp);
        let value = json!([
            {
                "name": "resolved_symbol",
                "kind": 12,
                "location": {
                    "uri": uri,
                    "range": {"start": {"line": 2, "character": 1}, "end": {"line": 2, "character": 5}}
                }
            },
            {
                "name": "deferred_symbol",
                "kind": 23,
                "location": { "uri": uri },
                "data": { "resolveId": 7 }
            }
        ]);
        let skipped = parse_workspace_symbol_candidates(&value, false);
        assert_eq!(skipped.len(), 1);
        assert!(skipped[0].symbol.resolved);
        let candidates = parse_workspace_symbol_candidates(&value, true);
        assert_eq!(candidates.len(), 2);
        assert!(candidates[0].symbol.resolved);
        assert!(!candidates[1].symbol.resolved);
        assert_eq!(candidates[1].symbol.name, "deferred_symbol");
        assert_eq!(
            candidates[1].symbol.path,
            std::fs::canonicalize(&temp).unwrap_or(temp)
        );
        assert_eq!(
            candidates[1].raw.pointer("/data/resolveId"),
            Some(&json!(7))
        );
    }

    #[test]
    fn manager_resolves_uri_only_workspace_symbol_and_drops_stale_resolve() {
        let temp = std::env::temp_dir().join("rc-lsp-resolve-workspace-symbol.py");
        let uri = path_to_uri(&temp);
        let mut manager = LspManager::disabled("test");
        manager.handle_event(ServiceEvent::Initialized(Ok(json!({
            "workspaceSymbolProvider": { "resolveProvider": true }
        }))));
        assert!(manager.supports_workspace_symbol_resolve());
        manager.workspace_symbol_generation = 12;
        manager.workspace_symbol_query = "deferred".into();
        manager.pending.insert(
            501,
            PendingRequest {
                kind: PendingKind::WorkspaceSymbols {
                    generation: 12,
                    query: "deferred".into(),
                },
                path: PathBuf::new(),
                version: 0,
            },
        );
        let action = manager.handle_event(ServiceEvent::Response {
            id: 501,
            result: Ok(json!([{
                "name": "deferred_symbol",
                "kind": 12,
                "location": { "uri": uri },
                "data": { "resolveId": 7 }
            }])),
        });
        let Some(LspAction::ShowWorkspaceSymbols { symbols, .. }) = action else {
            panic!("expected unresolved workspace symbols");
        };
        assert_eq!(symbols.len(), 1);
        assert!(!symbols[0].resolved);
        assert_eq!(manager.workspace_symbol_candidates.len(), 1);

        manager.pending.insert(
            502,
            PendingRequest {
                kind: PendingKind::WorkspaceSymbolResolve {
                    generation: 12,
                    query: "deferred".into(),
                    index: 0,
                },
                path: PathBuf::new(),
                version: 0,
            },
        );
        let action = manager.handle_event(ServiceEvent::Response {
            id: 502,
            result: Ok(json!([{
                "name": "deferred_symbol",
                "kind": 12,
                "location": {
                    "uri": uri,
                    "range": {"start": {"line": 7, "character": 4}, "end": {"line": 7, "character": 12}}
                },
                "data": { "resolveId": 7 }
            }])),
        });
        // Some servers wrap the resolved symbol in an object rather than an array.
        assert!(
            action.is_none()
                || matches!(
                    action,
                    Some(LspAction::WorkspaceSymbolResolved { result: Err(_), .. })
                )
        );

        manager.pending.insert(
            503,
            PendingRequest {
                kind: PendingKind::WorkspaceSymbolResolve {
                    generation: 12,
                    query: "deferred".into(),
                    index: 0,
                },
                path: PathBuf::new(),
                version: 0,
            },
        );
        let action = manager.handle_event(ServiceEvent::Response {
            id: 503,
            result: Ok(json!({
                "name": "deferred_symbol",
                "kind": 12,
                "location": {
                    "uri": uri,
                    "range": {"start": {"line": 7, "character": 4}, "end": {"line": 7, "character": 12}}
                },
                "data": { "resolveId": 7 }
            })),
        });
        let Some(LspAction::WorkspaceSymbolResolved {
            query,
            index,
            result: Ok(symbol),
        }) = action
        else {
            panic!("expected resolved workspace symbol");
        };
        assert_eq!(query, "deferred");
        assert_eq!(index, 0);
        assert!(symbol.resolved);
        assert_eq!((symbol.line, symbol.utf16_column), (7, 4));
        assert!(manager.workspace_symbol_candidates[0].symbol.resolved);

        let stale_before = manager.stale_responses_dropped();
        manager.pending.insert(
            504,
            PendingRequest {
                kind: PendingKind::WorkspaceSymbolResolve {
                    generation: 11,
                    query: "deferred".into(),
                    index: 0,
                },
                path: PathBuf::new(),
                version: 0,
            },
        );
        let action = manager.handle_event(ServiceEvent::Response {
            id: 504,
            result: Ok(json!({"name": "stale"})),
        });
        assert!(action.is_none());
        assert!(manager.stale_responses_dropped() > stale_before);
    }

    #[test]
    fn manager_handles_document_highlight_capability_and_responses() {
        let document = PathBuf::from("document-highlight-test.rs");
        let mut manager = LspManager::disabled("test");
        manager.ready = true;
        manager.handle_event(ServiceEvent::Initialized(Ok(json!({
            "documentHighlightProvider": true
        }))));
        assert!(manager.supports_document_highlights());
        manager.versions.insert(document.clone(), 2);
        assert_eq!(manager.document_version(&document), Some(2));
        manager.pending.insert(
            71,
            PendingRequest {
                kind: PendingKind::DocumentHighlights,
                path: document.clone(),
                version: 2,
            },
        );
        manager.handle_event(ServiceEvent::Response {
            id: 71,
            result: Ok(json!([
                {"range": {"start": {"line": 0, "character": 4}, "end": {"line": 0, "character": 9}}, "kind": 2},
                {"range": {"start": {"line": 0, "character": 14}, "end": {"line": 0, "character": 19}}, "kind": 3}
            ])),
        });
        let stored = manager.document_highlights_for(&document).unwrap();
        assert_eq!(stored.len(), 2);
        assert_eq!(stored[0].kind, DocumentHighlightKind::Read);
        assert_eq!(stored[1].kind, DocumentHighlightKind::Write);

        let stale_before = manager.stale_responses_dropped();
        manager.pending.insert(
            72,
            PendingRequest {
                kind: PendingKind::DocumentHighlights,
                path: document.clone(),
                version: 1,
            },
        );
        manager.handle_event(ServiceEvent::Response {
            id: 72,
            result: Ok(json!([])),
        });
        assert!(manager.stale_responses_dropped() > stale_before);
        assert!(manager.document_highlights_for(&document).is_some());

        manager.pending.insert(
            73,
            PendingRequest {
                kind: PendingKind::DocumentHighlights,
                path: document.clone(),
                version: 2,
            },
        );
        manager.handle_event(ServiceEvent::Response {
            id: 73,
            result: Ok(json!([])),
        });
        assert!(manager.document_highlights_for(&document).is_none());

        manager.pending.insert(
            74,
            PendingRequest {
                kind: PendingKind::DocumentHighlights,
                path: document.clone(),
                version: 2,
            },
        );
        manager.clear_document_highlights();
        assert!(!manager.pending.contains_key(&74));

        manager.handle_event(ServiceEvent::Initialized(Err("failed".into())));
        assert!(!manager.supports_document_highlights());
    }

    #[test]
    fn manager_handles_selection_range_capability_responses_and_stale_versions() {
        let document = PathBuf::from("selection-range-test.rs");
        let mut manager = LspManager::disabled("test");
        manager.ready = true;
        manager.handle_event(ServiceEvent::Initialized(Ok(json!({
            "selectionRangeProvider": { "workDoneProgress": true }
        }))));
        assert!(manager.supports_selection_ranges());
        manager.versions.insert(document.clone(), 3);
        let positions = vec![(0, 4), (1, 2)];
        manager.pending.insert(
            81,
            PendingRequest {
                kind: PendingKind::SelectionRanges {
                    positions: positions.clone(),
                },
                path: document.clone(),
                version: 3,
            },
        );
        let action = manager
            .handle_event(ServiceEvent::Response {
                id: 81,
                result: Ok(json!([
                    {
                        "range": {"start": {"line": 0, "character": 4}, "end": {"line": 0, "character": 9}},
                        "parent": {"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 20}}}
                    },
                    {
                        "range": {"start": {"line": 1, "character": 2}, "end": {"line": 1, "character": 5}}
                    }
                ])),
            })
            .expect("selection range action");
        let LspAction::SelectionRanges {
            path,
            version,
            positions: action_positions,
            chains,
            error,
        } = action
        else {
            panic!("expected selection range action");
        };
        assert_eq!(path, document);
        assert_eq!(version, 3);
        assert_eq!(action_positions, positions);
        assert!(error.is_none());
        assert_eq!(chains.len(), 2);
        assert_eq!(chains[0].len(), 2);
        assert_eq!(chains[1].len(), 1);

        let stale_before = manager.stale_responses_dropped();
        manager.pending.insert(
            82,
            PendingRequest {
                kind: PendingKind::SelectionRanges { positions },
                path: document.clone(),
                version: 2,
            },
        );
        assert!(manager
            .handle_event(ServiceEvent::Response {
                id: 82,
                result: Ok(json!([])),
            })
            .is_none());
        assert!(manager.stale_responses_dropped() > stale_before);

        manager.handle_event(ServiceEvent::Initialized(Err("failed".into())));
        assert!(!manager.supports_selection_ranges());
    }

    #[test]
    fn manager_handles_document_link_cache_resolution_and_capability() {
        let document = PathBuf::from("document-link-test.rs");
        let mut manager = LspManager::disabled("test");
        manager.ready = true;
        manager.handle_event(ServiceEvent::Initialized(Ok(json!({
            "documentLinkProvider": { "resolveProvider": true }
        }))));
        assert!(manager.supports_document_links());
        assert!(manager.supports_document_link_resolve());
        manager.versions.insert(document.clone(), 4);
        manager.pending.insert(
            91,
            PendingRequest {
                kind: PendingKind::DocumentLinks,
                path: document.clone(),
                version: 4,
            },
        );
        manager.handle_event(ServiceEvent::Response {
            id: 91,
            result: Ok(json!([
                {
                    "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 5}},
                    "target": "https://example.com"
                },
                {
                    "range": {"start": {"line": 1, "character": 2}, "end": {"line": 1, "character": 7}},
                    "tooltip": "unresolved",
                    "data": {"id": 2}
                }
            ])),
        });
        let links = manager.document_links_for(&document).unwrap();
        assert_eq!(links.len(), 2);
        assert!(links[1].target.is_none());

        manager.pending.insert(
            92,
            PendingRequest {
                kind: PendingKind::DocumentLinkResolve { index: 1 },
                path: document.clone(),
                version: 4,
            },
        );
        let action = manager
            .handle_event(ServiceEvent::Response {
                id: 92,
                result: Ok(json!({
                    "target": "file:///work/target.rs#L8,3",
                    "tooltip": "resolved"
                })),
            })
            .expect("resolved document link action");
        let LspAction::DocumentLinkResolved {
            path,
            index,
            target,
            error,
        } = action
        else {
            panic!("expected document link resolve action");
        };
        assert_eq!(path, document);
        assert_eq!(index, 1);
        assert_eq!(target.as_deref(), Some("file:///work/target.rs#L8,3"));
        assert!(error.is_none());
        let links = manager.document_links_for(&document).unwrap();
        assert_eq!(
            links[1].target.as_deref(),
            Some("file:///work/target.rs#L8,3")
        );
        assert_eq!(links[1].tooltip.as_deref(), Some("resolved"));
        assert_eq!((links[1].range.start_line, links[1].range.end_line), (1, 1));

        let stale_before = manager.stale_responses_dropped();
        manager.pending.insert(
            93,
            PendingRequest {
                kind: PendingKind::DocumentLinkResolve { index: 99 },
                path: document.clone(),
                version: 4,
            },
        );
        assert!(manager
            .handle_event(ServiceEvent::Response {
                id: 93,
                result: Ok(json!({"target": "https://ignored.example"})),
            })
            .is_none());
        assert!(manager.stale_responses_dropped() > stale_before);

        manager.handle_event(ServiceEvent::Initialized(Err("failed".into())));
        assert!(!manager.supports_document_links());
        assert!(!manager.supports_document_link_resolve());
        assert!(manager.document_links_for(&document).is_none());
    }

    #[test]
    fn manager_handles_call_hierarchy_capability_prepare_and_calls() {
        let document = PathBuf::from("call-hierarchy-test.rs");
        let mut manager = LspManager::disabled("test");
        manager.ready = true;
        manager.handle_event(ServiceEvent::Initialized(Ok(json!({
            "callHierarchyProvider": true
        }))));
        assert!(manager.supports_call_hierarchy());
        manager.versions.insert(document.clone(), 4);
        manager.pending.insert(
            111,
            PendingRequest {
                kind: PendingKind::PrepareCallHierarchy,
                path: document.clone(),
                version: 4,
            },
        );
        let action = manager
            .handle_event(ServiceEvent::Response {
                id: 111,
                result: Ok(json!([{
                    "name": "root",
                    "kind": 12,
                    "uri": "file:///work/root.rs",
                    "range": {"start": {"line": 0, "character": 0}, "end": {"line": 3, "character": 1}},
                    "selectionRange": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 7}},
                    "data": {"id": "root"}
                }])),
            })
            .expect("prepare call hierarchy action");
        let LspAction::ShowCallHierarchy { path, items, error } = action else {
            panic!("expected ShowCallHierarchy");
        };
        assert_eq!(path, document);
        assert!(error.is_none());
        assert_eq!(items.len(), 1);
        let source = items[0].clone();
        assert_eq!(source.name, "root");

        manager.pending.insert(
            112,
            PendingRequest {
                kind: PendingKind::CallHierarchyOutgoing {
                    source: source.clone(),
                },
                path: document.clone(),
                version: 4,
            },
        );
        let action = manager
            .handle_event(ServiceEvent::Response {
                id: 112,
                result: Ok(json!([{
                    "to": {
                        "name": "callee",
                        "kind": 12,
                        "uri": "file:///work/callee.rs",
                        "range": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 8}},
                        "selectionRange": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 6}}
                    },
                    "fromRanges": [
                        {"start": {"line": 1, "character": 4}, "end": {"line": 1, "character": 10}}
                    ]
                }]))
            })
            .expect("outgoing call action");
        let LspAction::ShowCallHierarchyCalls {
            incoming,
            source: action_source,
            calls,
            error,
            ..
        } = action
        else {
            panic!("expected ShowCallHierarchyCalls");
        };
        assert!(!incoming);
        assert_eq!(action_source, source);
        assert!(error.is_none());
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].item.name, "callee");
        assert_eq!(calls[0].from_ranges[0].start_character, 4);

        let stale_before = manager.stale_responses_dropped();
        manager.pending.insert(
            113,
            PendingRequest {
                kind: PendingKind::CallHierarchyIncoming { source },
                path: document,
                version: 3,
            },
        );
        assert!(manager
            .handle_event(ServiceEvent::Response {
                id: 113,
                result: Ok(json!([]))
            })
            .is_none());
        assert!(manager.stale_responses_dropped() > stale_before);

        manager.handle_event(ServiceEvent::Initialized(Err("failed".into())));
        assert!(!manager.supports_call_hierarchy());
    }

    #[test]
    fn manager_handles_document_and_workspace_symbol_responses() {
        let document = PathBuf::from("symbol-manager-test.rs");
        let mut manager = LspManager::disabled("test");
        manager.ready = true;
        manager.handle_event(ServiceEvent::Initialized(Ok(json!({
            "documentSymbolProvider": { "labelOffsetSupport": true },
            "workspaceSymbolProvider": { "resolveProvider": false }
        }))));
        assert!(manager.document_symbol_provider);
        assert!(manager.supports_workspace_symbols());
        let generation_before = manager.document_symbols_generation();
        manager.versions.insert(document.clone(), 1);
        manager.pending.insert(
            101,
            PendingRequest {
                kind: PendingKind::DocumentSymbols,
                path: document.clone(),
                version: 1,
            },
        );
        manager.handle_event(ServiceEvent::Response {
            id: 101,
            result: Ok(json!([{
                "name": "Symbols",
                "kind": 2,
                "range": {"start": {"line": 0, "character": 0}, "end": {"line": 1, "character": 0}},
                "selectionRange": {"start": {"line": 0, "character": 9}, "end": {"line": 0, "character": 16}}
            }])),
        });
        assert!(manager.document_symbols_generation() > generation_before);
        assert_eq!(
            manager.document_symbols_for(&document).unwrap()[0].kind,
            SymbolKind::Module
        );

        manager.workspace_symbol_generation = 12;
        manager.pending.insert(
            102,
            PendingRequest {
                kind: PendingKind::WorkspaceSymbols {
                    generation: 12,
                    query: "build".into(),
                },
                path: PathBuf::new(),
                version: 0,
            },
        );
        let action = manager.handle_event(ServiceEvent::Response {
            id: 102,
            result: Ok(json!([{
                "name": "build",
                "kind": 12,
                "location": {
                    "uri": "file:///tmp/build.rs",
                    "range": {"start": {"line": 1, "character": 3}, "end": {"line": 1, "character": 8}}
                }
            }])),
        });
        let Some(LspAction::ShowWorkspaceSymbols {
            query,
            symbols,
            error,
        }) = action
        else {
            panic!("expected workspace symbol action");
        };
        assert_eq!(query, "build");
        assert!(error.is_none());
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].name, "build");
    }

    #[test]
    fn manager_handles_prepare_rename_range_placeholder_and_default_behavior() {
        let path = std::env::temp_dir().join("rc-lsp-prepare-rename-test.rs");
        let mut manager = LspManager::disabled("test");
        manager.handle_event(ServiceEvent::Initialized(Ok(json!({
            "renameProvider": { "prepareProvider": true }
        }))));
        assert!(manager.supports_rename());
        assert!(manager.supports_prepare_rename());
        manager.versions.insert(path.clone(), 3);

        manager.pending.insert(
            401,
            PendingRequest {
                kind: PendingKind::PrepareRename,
                path: path.clone(),
                version: 3,
            },
        );
        let action = manager.handle_event(ServiceEvent::Response {
            id: 401,
            result: Ok(json!({
                "range": {
                    "start": {"line": 2, "character": 4},
                    "end": {"line": 2, "character": 12}
                },
                "placeholder": "server_name"
            })),
        });
        let Some(LspAction::PrepareRename {
            path: action_path,
            range: Some(range),
            placeholder,
        }) = action
        else {
            panic!("expected prepareRename range action");
        };
        assert_eq!(action_path, path);
        assert_eq!(range.start_line, 2);
        assert_eq!(range.start_character, 4);
        assert_eq!(range.end_character, 12);
        assert_eq!(placeholder.as_deref(), Some("server_name"));

        manager.pending.insert(
            402,
            PendingRequest {
                kind: PendingKind::PrepareRename,
                path: path.clone(),
                version: 3,
            },
        );
        let action = manager.handle_event(ServiceEvent::Response {
            id: 402,
            result: Ok(json!({"defaultBehavior": true})),
        });
        assert!(matches!(
            action,
            Some(LspAction::PrepareRename {
                range: None,
                placeholder: None,
                ..
            })
        ));

        manager.pending.insert(
            403,
            PendingRequest {
                kind: PendingKind::PrepareRename,
                path: path.clone(),
                version: 3,
            },
        );
        let action = manager.handle_event(ServiceEvent::Response {
            id: 403,
            result: Ok(Value::Null),
        });
        assert!(action.is_none());
        assert!(manager.status.contains("cannot be renamed"));

        manager.pending.insert(
            404,
            PendingRequest {
                kind: PendingKind::PrepareRename,
                path: path.clone(),
                version: 3,
            },
        );
        let action = manager.handle_event(ServiceEvent::Response {
            id: 404,
            result: Err("rename rejected".into()),
        });
        assert!(action.is_none());
        assert!(manager.status.contains("Preparing rename failed"));

        let mut legacy = LspManager::disabled("test");
        legacy.handle_event(ServiceEvent::Initialized(Ok(json!({
            "renameProvider": true
        }))));
        assert!(legacy.supports_rename());
        assert!(!legacy.supports_prepare_rename());
    }

    #[test]
    fn parses_semantic_tokens_legend_and_relative_data() {
        let mut manager = LspManager::disabled("test");
        manager.handle_event(ServiceEvent::Initialized(Ok(json!({
            "semanticTokensProvider": {
                "full": { "delta": true },
                "range": true,
                "legend": {
                    "tokenTypes": ["struct", "function"],
                    "tokenModifiers": ["readonly"]
                }
            }
        }))));
        assert!(manager.semantic_tokens_delta_supported());
        assert!(manager.semantic_tokens_range_supported());
        let legend = manager.semantic_tokens_legend().expect("semantic legend");
        assert_eq!(legend.token_types, ["struct", "function"]);
        assert_eq!(legend.token_modifiers, ["readonly"]);
        let document = parse_semantic_tokens(
            &json!({
                "resultId": "r1",
                "data": [
                    0, 0, 3, 0, 0,
                    0, 5, 2, 1, 1,
                    2, 4, 1, 1, 0
                ]
            }),
            legend,
        )
        .expect("semantic tokens");
        assert_eq!(document.result_id(), Some("r1"));
        assert_eq!(document.lines[&0].len(), 2);
        assert_eq!(document.lines[&0][0].start_utf16, 0);
        assert_eq!(document.lines[&0][1].start_utf16, 5);
        assert_eq!(document.lines[&0][1].modifiers, 1);
        assert_eq!(document.lines[&2][0].start_utf16, 4);
        assert!(parse_semantic_tokens(&json!({"data": [0, 0, 1]}), legend).is_none());
    }

    #[test]
    fn applies_semantic_token_delta_edits_in_order_and_rejects_invalid_updates() {
        let legend = SemanticTokensLegend {
            token_types: vec!["struct".into(), "function".into()],
            token_modifiers: vec!["readonly".into()],
        };
        let previous = parse_semantic_tokens(
            &json!({
                "resultId": "r1",
                "data": [
                    0, 0, 3, 0, 0,
                    0, 5, 2, 1, 1,
                    2, 4, 1, 1, 0
                ]
            }),
            &legend,
        )
        .unwrap();
        let updated = apply_semantic_tokens_delta(
            &previous,
            &json!({
                "resultId": "r2",
                "edits": [
                    { "start": 5, "deleteCount": 5, "data": [0, 4, 3, 1, 1] },
                    { "start": 15, "deleteCount": 0, "data": [0, 3, 1, 0, 0] }
                ]
            }),
            &legend,
        )
        .unwrap();
        assert_eq!(updated.result_id(), Some("r2"));
        assert_eq!(updated.data.len(), 20);
        let line0 = &updated.lines[&0];
        assert_eq!(line0.len(), 2);
        assert_eq!((line0[0].start_utf16, line0[0].length_utf16), (0, 3));
        assert_eq!((line0[1].start_utf16, line0[1].length_utf16), (4, 3));
        assert_eq!(line0[1].token_type, 1);
        let line2 = &updated.lines[&2];
        assert_eq!(line2.len(), 2);
        assert_eq!((line2[0].start_utf16, line2[0].length_utf16), (4, 1));
        assert_eq!((line2[1].start_utf16, line2[1].length_utf16), (7, 1));
        assert_eq!(line2[1].token_type, 0);

        assert!(apply_semantic_tokens_delta(
            &previous,
            &json!({"edits": [{"start": 17, "deleteCount": 4}]}),
            &legend
        )
        .is_none());
        assert!(apply_semantic_tokens_delta(
            &previous,
            &json!({"edits": [{"start": 0, "deleteCount": 0, "data": [0, 1]}]}),
            &legend
        )
        .is_none());
        assert!(apply_semantic_tokens_delta(&previous, &json!({}), &legend).is_none());
        assert_eq!(previous.result_id(), Some("r1"));
        assert_eq!(previous.data.len(), 15);

        // Some servers answer the delta method with a complete payload.
        let full_shaped = apply_semantic_tokens_delta(
            &previous,
            &json!({"resultId": "r3", "data": [0, 0, 2, 1, 0]}),
            &legend,
        )
        .unwrap();
        assert_eq!(full_shaped.result_id(), Some("r3"));
        assert_eq!(full_shaped.lines[&0][0].token_type, 1);
    }

    #[test]
    fn semantic_token_manager_hides_stale_overlays_applies_deltas_and_counts_fallbacks() {
        let document = PathBuf::from("semantic-delta-manager.rs");
        let mut manager = LspManager::disabled("test");
        manager.ready = true;
        manager.handle_event(ServiceEvent::Initialized(Ok(json!({
            "semanticTokensProvider": {
                "full": { "delta": true },
                "legend": {
                    "tokenTypes": ["struct", "function"],
                    "tokenModifiers": ["readonly"]
                }
            }
        }))));
        assert!(manager.semantic_tokens_delta_supported());
        manager.versions.insert(document.clone(), 1);
        manager.pending.insert(
            1,
            PendingRequest {
                kind: PendingKind::SemanticTokensFull,
                path: document.clone(),
                version: 1,
            },
        );
        manager.handle_event(ServiceEvent::Response {
            id: 1,
            result: Ok(json!({
                "resultId": "r1",
                "data": [0, 0, 3, 0, 0, 0, 5, 2, 1, 1]
            })),
        });
        assert_eq!(
            manager.semantic_tokens_for(&document).unwrap().result_id(),
            Some("r1")
        );

        manager.semantic_tokens_stale.insert(document.clone());
        assert!(manager.semantic_tokens_for(&document).is_none());
        manager.pending.insert(
            2,
            PendingRequest {
                kind: PendingKind::SemanticTokensDelta,
                path: document.clone(),
                version: 1,
            },
        );
        manager.handle_event(ServiceEvent::Response {
            id: 2,
            result: Ok(json!({
                "resultId": "r2",
                "edits": [{"start": 5, "deleteCount": 5, "data": [0, 4, 3, 1, 1]}]
            })),
        });
        assert_eq!(manager.semantic_tokens_delta_updates(), 1);
        assert_eq!(manager.semantic_tokens_delta_fallbacks(), 0);
        let visible = manager.semantic_tokens_for(&document).unwrap();
        assert_eq!(visible.result_id(), Some("r2"));
        assert_eq!(visible.lines[&0][1].start_utf16, 4);

        manager.semantic_tokens_stale.insert(document.clone());
        manager.pending.insert(
            3,
            PendingRequest {
                kind: PendingKind::SemanticTokensDelta,
                path: document.clone(),
                version: 1,
            },
        );
        manager.handle_event(ServiceEvent::Response {
            id: 3,
            result: Ok(json!({
                "resultId": "r3",
                "edits": [{"start": 99, "deleteCount": 1}]
            })),
        });
        assert_eq!(manager.semantic_tokens_delta_updates(), 1);
        assert_eq!(manager.semantic_tokens_delta_fallbacks(), 1);
        assert!(manager.semantic_tokens_for(&document).is_none());
        assert_eq!(manager.semantic_tokens[&document].result_id(), Some("r2"));
    }

    #[test]
    fn large_documents_use_viewport_ranges_and_merge_coverage() {
        let path = PathBuf::from("large-range-semantic.rs");
        let mut manager = LspManager::disabled("test");
        manager.handle_event(ServiceEvent::Initialized(Ok(json!({
            "semanticTokensProvider": {
                "full": { "delta": true },
                "range": true,
                "legend": {
                    "tokenTypes": ["struct", "function"],
                    "tokenModifiers": ["readonly"]
                }
            }
        }))));
        assert!(manager.semantic_tokens_range_supported());
        let large = "x".repeat(SEMANTIC_TOKENS_FULL_CHAR_LIMIT);
        assert!(manager.configure_semantic_token_mode(&path, &large, false));
        assert!(manager.semantic_tokens_uses_ranges(&path));
        assert!(manager.semantic_tokens_for(&path).is_none());

        manager.pending.insert(
            500,
            PendingRequest {
                kind: PendingKind::SemanticTokensRange {
                    start_line: 100,
                    end_line: 110,
                },
                path: path.clone(),
                version: 0,
            },
        );
        manager.handle_event(ServiceEvent::Response {
            id: 500,
            result: Ok(json!({
                "data": [
                    100, 0, 3, 0, 0,
                    1, 2, 2, 1, 0,
                    898, 0, 1, 1, 0
                ]
            })),
        });
        assert_eq!(manager.semantic_tokens_range_updates(), 1);
        {
            let document = manager.semantic_tokens_for(&path).unwrap();
            assert!(document.lines.contains_key(&100));
            assert!(document.lines.contains_key(&101));
            assert!(!document.lines.contains_key(&999));
            assert_eq!(document.lines[&101][0].start_utf16, 2);
        }
        assert_eq!(manager.semantic_tokens_ranges[&path], vec![(100, 110)]);

        manager.pending.insert(
            501,
            PendingRequest {
                kind: PendingKind::SemanticTokensRange {
                    start_line: 108,
                    end_line: 120,
                },
                path: path.clone(),
                version: 0,
            },
        );
        manager.handle_event(ServiceEvent::Response {
            id: 501,
            result: Ok(json!({"data": [108, 4, 2, 1, 0]})),
        });
        assert_eq!(manager.semantic_tokens_range_updates(), 2);
        assert_eq!(manager.semantic_tokens_ranges[&path], vec![(100, 120)]);
        assert_eq!(
            manager.semantic_tokens_for_line(&path, 108).unwrap().0[0].start_utf16,
            4
        );
        assert!(manager.semantic_token_range_covered(&path, 105, 115));
        assert!(!manager.semantic_token_range_covered(&path, 105, 125));
        manager
            .semantic_tokens_range_inflight
            .insert(path.clone(), (200, 220));
        assert!(manager.semantic_token_range_covered(&path, 205, 215));
        assert!(!manager.semantic_token_range_covered(&path, 205, 225));
        manager.semantic_tokens_range_inflight.remove(&path);

        manager.pending.insert(
            502,
            PendingRequest {
                kind: PendingKind::SemanticTokensRange {
                    start_line: 130,
                    end_line: 140,
                },
                path: path.clone(),
                version: 0,
            },
        );
        manager.handle_event(ServiceEvent::Response {
            id: 502,
            result: Err("range not supported".into()),
        });
        assert_eq!(manager.semantic_tokens_range_updates(), 2);
        assert_eq!(manager.semantic_tokens_ranges[&path], vec![(100, 120)]);

        let mut coverage = vec![(100, 110)];
        record_semantic_token_coverage(&mut coverage, (110, 120));
        assert_eq!(coverage, vec![(100, 120)]);
        record_semantic_token_coverage(&mut coverage, (90, 95));
        assert_eq!(coverage, vec![(90, 95), (100, 120)]);

        assert!(!manager.configure_semantic_token_mode(&path, "small", false));
        assert!(!manager.semantic_tokens_uses_ranges(&path));
        assert!(!manager.semantic_tokens.contains_key(&path));
        assert!(!manager.semantic_tokens_ranges.contains_key(&path));
    }

    #[test]
    fn semantic_token_range_cache_evicts_old_contiguous_and_far_intervals() {
        let mut lines: BTreeMap<u32, Vec<SemanticToken>> =
            (100..3100).map(|line| (line, Vec::new())).collect();
        let mut ranges = vec![(100, 3100)];
        let evicted = evict_semantic_token_range_cache(&mut lines, &mut ranges, (1000, 1100));
        assert!(evicted >= 1);
        assert_eq!(ranges.len(), 1);
        assert!(ranges[0].0 <= 1000 && ranges[0].1 >= 1100);
        assert!(ranges[0].1 - ranges[0].0 <= SEMANTIC_TOKEN_RANGE_MAX_CONTIGUOUS_LINES);
        assert!(lines.contains_key(&1050));
        assert!(!lines.contains_key(&100));
        assert!(!lines.contains_key(&3099));

        let mut ranges: Vec<(u32, u32)> = (0..30)
            .map(|index| (index * 250, index * 250 + 100))
            .collect();
        let mut lines: BTreeMap<u32, Vec<SemanticToken>> = ranges
            .iter()
            .flat_map(|(start, end)| (*start..*end).map(|line| (line, Vec::new())))
            .collect();
        let anchor = (27 * 250, 27 * 250 + 100);
        let evicted = evict_semantic_token_range_cache(&mut lines, &mut ranges, anchor);
        assert!(evicted >= 6);
        assert!(ranges.len() <= SEMANTIC_TOKEN_RANGE_MAX_INTERVALS);
        assert!(
            ranges
                .iter()
                .map(|(start, end)| (end - start) as usize)
                .sum::<usize>()
                <= SEMANTIC_TOKEN_RANGE_MAX_LINES
        );
        assert!(ranges
            .iter()
            .any(|(start, end)| *start <= anchor.0 && *end >= anchor.1));
        assert!(!lines.contains_key(&0));
        assert!(lines.contains_key(&anchor.0));
    }

    #[test]
    fn semantic_token_range_response_updates_eviction_counter() {
        let path = std::env::temp_dir().join("rc-lsp-semantic-eviction.rs");
        let mut manager = LspManager::disabled("test");
        manager.handle_event(ServiceEvent::Initialized(Ok(json!({
            "semanticTokensProvider": {
                "full": true,
                "range": true,
                "legend": {"tokenTypes": ["keyword"], "tokenModifiers": []}
            }
        }))));
        manager.ready = true;
        manager.semantic_tokens_partial.insert(path.clone());
        manager
            .semantic_tokens_ranges
            .insert(path.clone(), vec![(0, 3000)]);
        manager.semantic_tokens.insert(
            path.clone(),
            SemanticTokensDocument {
                lines: (0..3000).map(|line| (line, Vec::new())).collect(),
                data: Vec::new(),
                result_id: None,
            },
        );
        manager.pending.insert(
            601,
            PendingRequest {
                kind: PendingKind::SemanticTokensRange {
                    start_line: 1200,
                    end_line: 1400,
                },
                path: path.clone(),
                version: 0,
            },
        );
        manager.handle_event(ServiceEvent::Response {
            id: 601,
            result: Ok(json!({"data": []})),
        });
        assert!(manager.semantic_tokens_range_evictions() > 0);
        let ranges = &manager.semantic_tokens_ranges[&path];
        assert!(ranges
            .iter()
            .any(|(start, end)| *start <= 1200 && *end >= 1400));
        assert!(
            ranges
                .iter()
                .map(|(start, end)| (end - start) as usize)
                .sum::<usize>()
                <= SEMANTIC_TOKEN_RANGE_MAX_LINES
        );
    }

    #[test]
    fn signature_help_capabilities_and_contexts_follow_lsp_3_17() {
        let mut manager = LspManager::disabled("test");
        let action = manager.handle_event(ServiceEvent::Initialized(Ok(json!({
            "signatureHelpProvider": {
                "triggerCharacters": ["<", ">"],
                "retriggerCharacters": [","]
            }
        }))));
        assert!(matches!(action, Some(LspAction::SyncActive)));
        assert!(manager.is_signature_trigger_character('<'));
        assert!(!manager.is_signature_trigger_character(','));
        assert!(manager.is_signature_retrigger_character(','));

        let trigger = signature_help_context(Some(","), 2, true);
        assert_eq!(trigger["triggerKind"], json!(2));
        assert_eq!(trigger["triggerCharacter"], json!(","));
        assert_eq!(trigger["isRetrigger"], json!(true));
        let change = signature_help_context(None, 3, true);
        assert_eq!(change["triggerKind"], json!(3));
        assert_eq!(change["isRetrigger"], json!(true));
        assert!(change.get("triggerCharacter").is_none());
    }

    #[test]
    fn completion_capabilities_and_contexts_follow_lsp_3_17() {
        let mut manager = LspManager::disabled("test");
        assert!(!manager.supports_completion());
        assert!(!manager.is_completion_trigger_character('.'));

        let action = manager.handle_event(ServiceEvent::Initialized(Ok(json!({
            "completionProvider": {
                "resolveProvider": true,
                "triggerCharacters": [".", ":", "<"]
            }
        }))));
        assert!(matches!(action, Some(LspAction::SyncActive)));
        assert!(manager.supports_completion());
        assert!(manager.completion_resolve_provider);
        assert!(manager.is_completion_trigger_character('.'));
        assert!(manager.is_completion_trigger_character(':'));
        assert!(manager.is_completion_trigger_character('<'));
        assert!(!manager.is_completion_trigger_character('('));

        let invoke = completion_context(None, 1);
        assert_eq!(invoke["triggerKind"], json!(1));
        assert!(invoke.get("triggerCharacter").is_none());
        let trigger = completion_context(Some("."), 2);
        assert_eq!(trigger["triggerKind"], json!(2));
        assert_eq!(trigger["triggerCharacter"], json!("."));

        manager.handle_event(ServiceEvent::Initialized(Ok(json!({}))));
        assert!(!manager.supports_completion());
        assert!(!manager.is_completion_trigger_character('.'));
        assert!(!manager.completion_resolve_provider);
    }

    #[test]
    fn parses_completion_items_and_definition() {
        let completion = json!({"items": [
            {"label": "println!", "kind": 15, "insertText": "println!($0)", "insertTextFormat": 2, "documentation": "Print to stdout", "commitCharacters": [".", ";"], "additionalTextEdits": [{"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}, "newText": "// direct edit\n"}], "command": {"title": "Format", "command": "demo.format", "arguments": [1]}},
            {"label": "push", "detail": "Vec::push", "textEdit": {"newText": "push", "insert": {"start": {"line": 1, "character": 4}, "end": {"line": 1, "character": 4}}, "replace": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 4}}}, "documentation": {"kind": "markdown", "value": "Appends **value**"}, "data": {"resolveId": 42}}
        ]});
        let items = parse_completions(&completion);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].insert_text, "println!($0)");
        assert_eq!(items[0].insert_text_format, 2);
        assert_eq!(items[1].insert_text_format, 1);
        assert_eq!(items[0].documentation.as_deref(), Some("Print to stdout"));
        assert_eq!(items[0].additional_edits.len(), 1);
        assert_eq!(items[0].additional_edits[0].new_text, "// direct edit\n");
        assert_eq!(items[0].commit_characters, ['.', ';']);
        assert_eq!(
            items[0]
                .command
                .as_ref()
                .map(|command| command.command.as_str()),
            Some("demo.format")
        );
        assert_eq!(items[1].detail, "Vec::push");
        assert_eq!(items[1].documentation.as_deref(), Some("Appends **value**"));
        assert!(items[1].edit_range.is_none());
        assert_eq!(
            items[1].insert_range,
            Some(CompletionEditRange {
                start_line: 1,
                start_character: 4,
                end_line: 1,
                end_character: 4,
            })
        );
        assert_eq!(
            items[1].replace_range,
            Some(CompletionEditRange {
                start_line: 1,
                start_character: 0,
                end_line: 1,
                end_character: 4,
            })
        );
        assert_eq!(items[1].raw.pointer("/data/resolveId"), Some(&json!(42)));
        assert!(!items[1].resolve_attempted);
        assert_eq!(
            completion_item_payload(&items[1]).pointer("/data/resolveId"),
            Some(&json!(42))
        );

        #[cfg(windows)]
        let (uri, expected) = (
            "file:///D:/work/demo/src/main.rs",
            PathBuf::from("D:/work/demo/src/main.rs"),
        );
        #[cfg(not(windows))]
        let (uri, expected) = (
            "file:///tmp/work/demo/src/main.rs",
            PathBuf::from("/tmp/work/demo/src/main.rs"),
        );
        let location = json!({
            "uri": uri,
            "range": {"start": {"line": 10, "character": 2}, "end": {"line": 10, "character": 6}}
        });
        let parsed = parse_definition(&location).unwrap();
        assert_eq!(parsed.path, expected);
        assert_eq!((parsed.line, parsed.utf16_column), (10, 2));
    }

    #[test]
    fn parses_references_location_links_and_deduplicates() {
        #[cfg(windows)]
        let (root, a, b) = (
            "file:///D:/work",
            PathBuf::from("D:/work/a.rs"),
            PathBuf::from("D:/work/b.rs"),
        );
        #[cfg(not(windows))]
        let (root, a, b) = (
            "file:///tmp/work",
            PathBuf::from("/tmp/work/a.rs"),
            PathBuf::from("/tmp/work/b.rs"),
        );
        let value = json!([
            {"uri": format!("{root}/b.rs"), "range": {"start": {"line": 4, "character": 1}, "end": {"line": 4, "character": 5}}},
            {"targetUri": format!("{root}/a.rs"), "targetSelectionRange": {"start": {"line": 1, "character": 2}, "end": {"line": 1, "character": 5}}, "targetRange": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 5}}},
            {"uri": format!("{root}/b.rs"), "range": {"start": {"line": 4, "character": 1}, "end": {"line": 4, "character": 5}}}
        ]);
        let locations = parse_locations(&value);
        assert_eq!(locations.len(), 2);
        assert_eq!(locations[0].path, a);
        assert_eq!(locations[0].line, 1);
        assert_eq!(locations[1].path, b);
    }

    #[test]
    fn parses_formatting_and_document_change_workspace_edits() {
        let formatting = json!([
            {"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 3}}, "newText": "fn"}
        ]);
        let edits = parse_text_edit_array(&formatting);
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].new_text, "fn");

        let workspace = json!({
            "documentChanges": [{
                "textDocument": {"uri": "file:///D:/work/src/main.rs", "version": 3},
                "edits": [{"range": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 2}}, "newText": "new_name"}]
            }]
        });
        let edit = parse_workspace_edit(&workspace).unwrap();
        let edits = edit.changes.values().next().unwrap();
        assert_eq!(edits[0].new_text, "new_name");
    }

    #[test]
    fn manager_handles_format_on_save_responses_and_errors() {
        let path = PathBuf::from("format-on-save.rs");
        let mut manager = LspManager::disabled("test");
        assert!(!manager.supports_formatting());
        manager.ready = true;
        manager.handle_event(ServiceEvent::Initialized(Ok(json!({
            "documentFormattingProvider": { "documentSelector": null }
        }))));
        assert!(manager.supports_formatting());
        manager.versions.insert(path.clone(), 3);
        manager.pending.insert(
            310,
            PendingRequest {
                kind: PendingKind::FormattingForSave,
                path: path.clone(),
                version: 3,
            },
        );
        let action = manager.handle_event(ServiceEvent::Response {
            id: 310,
            result: Ok(json!([{
                "range": {
                    "start": {"line": 0, "character": 0},
                    "end": {"line": 0, "character": 8}
                },
                "newText": "formatted"
            }])),
        });
        let Some(LspAction::FormattingForSave {
            path: action_path,
            changes,
            error,
        }) = action
        else {
            panic!("expected FormattingForSave action");
        };
        assert_eq!(action_path, path);
        assert!(error.is_none());
        assert_eq!(changes[&path][0].new_text, "formatted");

        manager.pending.insert(
            311,
            PendingRequest {
                kind: PendingKind::FormattingForSave,
                path: path.clone(),
                version: 3,
            },
        );
        let action = manager.handle_event(ServiceEvent::Response {
            id: 311,
            result: Err("formatter unavailable".into()),
        });
        let Some(LspAction::FormattingForSave {
            path: action_path,
            changes,
            error,
        }) = action
        else {
            panic!("expected fallback FormattingForSave action");
        };
        assert_eq!(action_path, path);
        assert!(changes.is_empty());
        assert_eq!(error.as_deref(), Some("formatter unavailable"));
    }

    #[test]
    fn manager_handles_range_formatting_capability_and_responses() {
        let path = PathBuf::from("range-formatting.rs");
        let mut manager = LspManager::disabled("test");
        manager.ready = true;
        manager.handle_event(ServiceEvent::Initialized(Ok(json!({
            "documentRangeFormattingProvider": { "documentSelector": null }
        }))));
        assert!(manager.supports_range_formatting());
        manager.versions.insert(path.clone(), 2);
        manager.pending.insert(
            320,
            PendingRequest {
                kind: PendingKind::RangeFormatting,
                path: path.clone(),
                version: 2,
            },
        );
        let action = manager.handle_event(ServiceEvent::Response {
            id: 320,
            result: Ok(json!([{
                "range": {
                    "start": {"line": 1, "character": 4},
                    "end": {"line": 1, "character": 16}
                },
                "newText": "formatted range"
            }])),
        });
        let Some(LspAction::ApplyWorkspaceEdit { changes, label }) = action else {
            panic!("expected range formatting edit action");
        };
        assert_eq!(label, "Format selection");
        assert_eq!(changes[&path][0].new_text, "formatted range");

        manager.pending.insert(
            321,
            PendingRequest {
                kind: PendingKind::RangeFormatting,
                path: path.clone(),
                version: 2,
            },
        );
        let action = manager.handle_event(ServiceEvent::Response {
            id: 321,
            result: Ok(json!([])),
        });
        assert!(action.is_none());
        assert_eq!(manager.status, "The selection does not need formatting");

        manager.pending.insert(
            322,
            PendingRequest {
                kind: PendingKind::RangeFormatting,
                path,
                version: 2,
            },
        );
        let action = manager.handle_event(ServiceEvent::Response {
            id: 322,
            result: Err("range formatter failed".into()),
        });
        assert!(action.is_none());
        assert!(manager.status.contains("Range formatting failed"));
    }

    #[test]
    fn parses_code_actions_with_edits_and_commands() {
        let value = json!([
            {
                "title": "Run assist",
                "command": {"title": "Run assist", "command": "rust-analyzer.runAssist", "arguments": [{"id": 1}]}
            },
            {
                "title": "Disabled suggestion",
                "disabled": {"reason": "not applicable now"},
                "command": {"title": "Disabled", "command": "noop"}
            },
            {
                "title": "Import foo",
                "kind": "quickfix",
                "isPreferred": true,
                "edit": {
                    "changes": {
                        "file:///D:/work/src/main.rs": [
                            {"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}, "newText": "use foo::Bar;\n"}
                        ]
                    }
                }
            },
            {"title": "Unavailable"}
        ]);
        let actions = parse_code_actions(&value);
        assert_eq!(actions.len(), 2);
        assert!(
            actions[0].is_preferred,
            "preferred action should sort first"
        );
        assert_eq!(actions[0].title, "Import foo");
        assert!(actions
            .iter()
            .all(|action| action.title != "Disabled suggestion"));
        assert_eq!(actions[0].edit.as_ref().unwrap().changes.len(), 1);
        assert_eq!(
            actions[1].command.as_ref().unwrap().command,
            "rust-analyzer.runAssist"
        );
    }

    #[test]
    fn initialization_records_completion_resolve_capability() {
        let mut manager = LspManager::disabled("test");
        assert!(!manager.completion_resolve_provider);
        let action = manager.handle_event(ServiceEvent::Initialized(Ok(json!({
            "completionProvider": { "resolveProvider": true }
        }))));
        assert!(matches!(action, Some(LspAction::SyncActive)));
        assert!(manager.completion_resolve_provider);

        let action = manager.handle_event(ServiceEvent::Initialized(Ok(json!({
            "completionProvider": { "resolveProvider": false }
        }))));
        assert!(matches!(action, Some(LspAction::SyncActive)));
        assert!(!manager.completion_resolve_provider);
    }

    #[test]
    fn local_completions_precede_lsp_results_and_survive_empty_responses() {
        let document = std::env::temp_dir().join("rc-lsp-local-completion-test.rs");
        let mut manager = LspManager::disabled("test");
        manager.ready = true;
        manager.completion_resolve_provider = true;
        manager.versions.insert(document.clone(), 2);
        let mut local = parse_completion_item(&json!({
            "label": "say",
            "kind": 15,
            "detail": "Say (Demo)",
            "insertText": "println!(\"$0\");",
            "insertTextFormat": 2,
            "documentation": "Say\n\nprintln!(\"$0\");"
        }))
        .expect("local snippet item");
        local.resolve_attempted = true;

        manager.pending.insert(
            90,
            PendingRequest {
                kind: PendingKind::Completion { prefix_chars: 3 },
                path: document.clone(),
                version: 2,
            },
        );
        manager.set_local_completions(&document, vec![local], 3);
        let state = manager
            .completions
            .as_ref()
            .expect("local completion state");
        assert_eq!(state.items.len(), 1);
        assert_eq!(state.items[0].label, "say");
        assert_eq!(state.items[0].insert_text_format, 2);
        assert_eq!(state.prefix_chars, 3);
        assert!(manager.pending.contains_key(&90));
        assert!(!manager.resolve_selected_completion());
        assert!(manager.pending.contains_key(&90));

        manager.pending.insert(
            91,
            PendingRequest {
                kind: PendingKind::Completion { prefix_chars: 3 },
                path: document.clone(),
                version: 2,
            },
        );
        manager.handle_event(ServiceEvent::Response {
            id: 91,
            result: Ok(json!({"items": [
                {"label": "push", "kind": 2, "insertText": "push()"},
                {"label": "println", "kind": 3}
            ]})),
        });
        let state = manager
            .completions
            .as_ref()
            .expect("merged completion state");
        let labels: Vec<&str> = state.items.iter().map(|item| item.label.as_str()).collect();
        assert_eq!(labels, vec!["say", "push", "println"]);
        assert_eq!(state.selected, 0);
        assert_eq!(state.prefix_chars, 3);
        assert!(manager.status.contains("3"));

        manager.pending.insert(
            92,
            PendingRequest {
                kind: PendingKind::Completion { prefix_chars: 3 },
                path: document.clone(),
                version: 2,
            },
        );
        manager.handle_event(ServiceEvent::Response {
            id: 92,
            result: Ok(serde_json::Value::Null),
        });
        let state = manager
            .completions
            .as_ref()
            .expect("local snippets survive empty LSP result");
        assert_eq!(state.items.len(), 1);
        assert_eq!(state.items[0].label, "say");
        assert!(manager.status.contains("snippets"));

        manager.pending.insert(
            93,
            PendingRequest {
                kind: PendingKind::Completion { prefix_chars: 3 },
                path: document.clone(),
                version: 2,
            },
        );
        manager.clear_completions();
        assert!(manager.completions.is_none());
        assert!(manager.local_completion_items.is_empty());
        assert!(!manager.pending.contains_key(&93));
    }

    #[test]
    fn completion_resolve_merges_details_and_ignores_stale_or_mismatched_items() {
        let document = std::env::temp_dir().join("rc-lsp-completion-resolve-test.rs");
        let mut manager = LspManager::disabled("test");
        manager.ready = true;
        manager.completion_resolve_provider = true;
        manager.completion_generation = 7;
        manager.completion_path = Some(document.clone());
        manager.versions.insert(document.clone(), 2);
        let item = parse_completion_item(&json!({
            "label": "push",
            "kind": 2,
            "data": {"resolveId": 42}
        }))
        .expect("completion item");
        manager.completions = Some(CompletionState {
            items: vec![item],
            selected: 0,
            prefix_chars: 4,
        });

        manager.pending.insert(
            10,
            PendingRequest {
                kind: PendingKind::CompletionResolve {
                    item_index: 0,
                    generation: 6,
                },
                path: document.clone(),
                version: 2,
            },
        );
        let action = manager.handle_event(ServiceEvent::Response {
            id: 10,
            result: Ok(json!({"label": "push", "documentation": "stale docs"})),
        });
        assert!(action.is_none());
        assert_eq!(
            manager.completions.as_ref().unwrap().items[0].documentation,
            None
        );
        assert_eq!(manager.stale_responses_dropped(), 1);

        manager.pending.insert(
            11,
            PendingRequest {
                kind: PendingKind::CompletionResolve {
                    item_index: 0,
                    generation: 7,
                },
                path: document.clone(),
                version: 2,
            },
        );
        let action = manager.handle_event(ServiceEvent::Response {
            id: 11,
            result: Ok(json!({
                "label": "push",
                "detail": "Vec::push",
                "kind": 2,
                "insertText": "push()",
                "insertTextFormat": 2,
                "commitCharacters": [".", ";"],
                "documentation": {"kind": "markdown", "value": "Appends a value"},
                "additionalTextEdits": [{
                    "range": {
                        "start": {"line": 0, "character": 0},
                        "end": {"line": 0, "character": 0}
                    },
                    "newText": "use demo::Push;\n"
                }],
                "command": {
                    "title": "Organize imports",
                    "command": "rust-analyzer.organizeImports",
                    "arguments": []
                },
                "data": {"resolveId": 42}
            })),
        });
        assert!(action.is_none());
        let item = &manager.completions.as_ref().unwrap().items[0];
        assert_eq!(item.detail, "Vec::push");
        assert_eq!(item.insert_text, "push()");
        assert_eq!(item.insert_text_format, 2);
        assert_eq!(item.commit_characters, ['.', ';']);
        assert_eq!(item.documentation.as_deref(), Some("Appends a value"));
        assert_eq!(item.additional_edits.len(), 1);
        assert_eq!(item.additional_edits[0].new_text, "use demo::Push;\n");
        assert_eq!(
            item.command
                .as_ref()
                .map(|command| command.command.as_str()),
            Some("rust-analyzer.organizeImports")
        );
        assert!(item.resolve_attempted);
        assert_eq!(item.raw.pointer("/data/resolveId"), Some(&json!(42)));

        manager.pending.insert(
            12,
            PendingRequest {
                kind: PendingKind::CompletionResolve {
                    item_index: 0,
                    generation: 7,
                },
                path: document,
                version: 2,
            },
        );
        let action = manager.handle_event(ServiceEvent::Response {
            id: 12,
            result: Ok(json!({"label": "other", "documentation": "wrong item"})),
        });
        assert!(action.is_none());
        assert_eq!(
            manager.completions.as_ref().unwrap().items[0]
                .documentation
                .as_deref(),
            Some("Appends a value")
        );
        assert_eq!(manager.stale_responses_dropped(), 2);

        let generation = manager.completion_generation;
        manager.clear_completions();
        assert!(manager.completions.is_none());
        assert!(manager.completion_path.is_none());
        assert!(manager.completion_generation > generation);
    }

    #[test]
    fn cancelling_completion_resolve_makes_the_item_retryable() {
        let document = std::env::temp_dir().join("rc-lsp-completion-cancel-test.rs");
        let mut manager = LspManager::disabled("test");
        manager.completion_resolve_provider = true;
        manager.completion_generation = 3;
        manager.completion_path = Some(document.clone());
        manager.versions.insert(document.clone(), 1);
        let mut first = parse_completion_item(&json!({
            "label": "first",
            "data": {"resolveId": 1}
        }))
        .unwrap();
        first.resolve_attempted = true;
        let second = parse_completion_item(&json!({
            "label": "second",
            "data": {"resolveId": 2}
        }))
        .unwrap();
        manager.completions = Some(CompletionState {
            items: vec![first, second],
            selected: 1,
            prefix_chars: 6,
        });
        manager.pending.insert(
            21,
            PendingRequest {
                kind: PendingKind::CompletionResolve {
                    item_index: 0,
                    generation: 3,
                },
                path: document,
                version: 1,
            },
        );

        manager.cancel_family(RequestFamily::CompletionResolve);

        assert!(manager.pending.is_empty());
        let items = &manager.completions.as_ref().unwrap().items;
        assert!(!items[0].resolve_attempted);
        assert!(!items[1].resolve_attempted);
    }

    #[test]
    fn restart_backoff_is_exponential_and_capped() {
        assert_eq!(restart_backoff(0), Duration::from_millis(500));
        assert_eq!(restart_backoff(1), Duration::from_millis(500));
        assert_eq!(restart_backoff(2), Duration::from_millis(1000));
        assert_eq!(restart_backoff(3), Duration::from_millis(2000));
        assert_eq!(restart_backoff(4), Duration::from_millis(4000));
        assert_eq!(restart_backoff(5), Duration::from_millis(8000));
        assert_eq!(restart_backoff(50), Duration::from_millis(8000));
    }

    #[test]
    fn failed_respawn_schedules_another_backoff() {
        let root = std::env::temp_dir();
        let mut manager = LspManager::disabled("test");
        manager.launch = Some(LspLaunchConfig {
            name: "missing".into(),
            command: root.join("definitely-missing-rustcode-lsp-binary"),
            args: Vec::new(),
            env: BTreeMap::new(),
            initialization_options: None,
            cwd: root.clone(),
            root,
        });
        manager.restart_attempt = 1;
        manager.next_restart_at = Some(Instant::now() - Duration::from_millis(1));
        manager.maybe_restart();
        assert_eq!(manager.restart_count, 0);
        assert_eq!(manager.restart_attempt, 2);
        assert!(manager
            .next_restart_at
            .is_some_and(|deadline| deadline > Instant::now()));
        assert!(
            manager.status.contains("Failed to restart"),
            "status={}",
            manager.status
        );
    }

    #[test]
    fn stale_response_is_dropped_after_document_version_changes() {
        let document = std::env::temp_dir().join("rc-lsp-stale-test.rs");
        let mut manager = LspManager::disabled("test");
        manager.ready = true;
        manager.versions.insert(document.clone(), 2);
        manager.pending.insert(
            9,
            PendingRequest {
                kind: PendingKind::Definition,
                path: document,
                version: 1,
            },
        );
        let action = manager.handle_event(ServiceEvent::Response {
            id: 9,
            result: Ok(json!({
                "uri": "file:///D:/work/main.rs",
                "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}}
            })),
        });
        assert!(action.is_none());
        assert_eq!(manager.stale_responses_dropped(), 1);
        assert!(manager.pending.is_empty());
    }

    #[test]
    fn parses_folding_ranges_and_filters_invalid_items() {
        let parsed = parse_folding_ranges(&json!([
            {
                "startLine": 4,
                "endLine": 8,
                "kind": "region",
                "collapsedText": "collapsed"
            },
            {"startLine": 1, "endLine": 3},
            {"startLine": 2, "endLine": 2},
            {"startLine": 9, "endLine": 7},
            {"startLine": -1, "endLine": 3},
            {
                "startLine": 4,
                "endLine": 8,
                "kind": "region",
                "collapsedText": "collapsed"
            }
        ]))
        .expect("folding range array");
        assert_eq!(
            parsed,
            vec![
                LspFoldingRange {
                    start_line: 1,
                    end_line: 3,
                    kind: None,
                    collapsed_text: None,
                },
                LspFoldingRange {
                    start_line: 4,
                    end_line: 8,
                    kind: Some("region".into()),
                    collapsed_text: Some("collapsed".into()),
                },
            ]
        );
        assert!(parse_folding_ranges(&json!({"startLine": 0})).is_none());
    }

    #[test]
    fn manager_records_folding_range_capability_and_version_guarded_responses() {
        let document = PathBuf::from("folding-manager-test.py");
        let mut manager = LspManager::disabled("test");
        assert!(!manager.supports_folding_ranges());
        let action = manager.handle_event(ServiceEvent::Initialized(Ok(json!({
            "foldingRangeProvider": true
        }))));
        assert!(matches!(action, Some(LspAction::SyncActive)));
        assert!(manager.supports_folding_ranges());
        let generation_before = manager.folding_ranges_generation();
        manager.versions.insert(document.clone(), 3);
        manager.pending.insert(
            201,
            PendingRequest {
                kind: PendingKind::FoldingRanges,
                path: document.clone(),
                version: 3,
            },
        );
        let action = manager.handle_event(ServiceEvent::Response {
            id: 201,
            result: Ok(json!([
                {"startLine": 0, "endLine": 2, "kind": "region"},
                {"startLine": 4, "endLine": 6, "kind": "comment"}
            ])),
        });
        assert!(action.is_none());
        assert!(manager.folding_ranges_generation() > generation_before);
        let ranges = manager.folding_ranges_for(&document).expect("cached folds");
        assert_eq!(ranges.len(), 2);
        assert_eq!(ranges[0].start_line, 0);
        assert_eq!(ranges[0].end_line, 2);
        assert_eq!(ranges[0].kind.as_deref(), Some("region"));
        assert_eq!(ranges[1].start_line, 4);

        let stale_before = manager.stale_responses_dropped();
        manager.pending.insert(
            202,
            PendingRequest {
                kind: PendingKind::FoldingRanges,
                path: document.clone(),
                version: 2,
            },
        );
        manager.handle_event(ServiceEvent::Response {
            id: 202,
            result: Ok(json!([{"startLine": 0, "endLine": 99}])),
        });
        assert!(manager.stale_responses_dropped() > stale_before);
        assert_eq!(
            manager.folding_ranges_for(&document).unwrap()[0].end_line,
            2
        );

        let generation_before_error = manager.folding_ranges_generation();
        manager.pending.insert(
            203,
            PendingRequest {
                kind: PendingKind::FoldingRanges,
                path: document.clone(),
                version: 3,
            },
        );
        manager.handle_event(ServiceEvent::Response {
            id: 203,
            result: Err("folding request failed".into()),
        });
        assert!(manager.folding_ranges_generation() > generation_before_error);
        assert!(manager.folding_ranges_for(&document).is_none());
    }
}
