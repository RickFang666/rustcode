//! Real rust-analyzer smoke test for references, rename, formatting, signature help,
//! completion documentation, auto-import additional edits and code actions.
//!
//! Run from the RustCode workspace:
//! `cargo run -p rc-ui-egui --features gui --example advanced_lsp_smoke`

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rc_syntax::SymbolKind;
use rc_ui_egui::lsp_client::{
    CodeActionItem, CompletionItem, LspAction, LspDocumentSymbol, LspFoldingRange, LspLocation,
    LspManager, LspTextEdit, LspWorkspaceSymbol,
};
use rc_ui_egui::snippet::{expand_snippet, SnippetContext};

fn retry_until<R, A>(
    lsp: &mut LspManager,
    timeout: Duration,
    mut request: R,
    mut accept: A,
) -> LspAction
where
    R: FnMut(&mut LspManager),
    A: FnMut(&LspAction) -> bool,
{
    let deadline = Instant::now() + timeout;
    loop {
        request(lsp);
        let step_deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < step_deadline {
            if let Some(action) = lsp.recv_timeout(Duration::from_millis(200)) {
                if accept(&action) {
                    return action;
                }
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for LSP action; status={}",
            lsp.status
        );
        std::thread::sleep(Duration::from_millis(400));
    }
}

fn wait_for_resolved_completion<P, R>(
    lsp: &mut LspManager,
    path: &Path,
    position: (u32, u32),
    prefix_chars: usize,
    matches: P,
    ready: R,
    timeout: Duration,
) -> (CompletionItem, bool)
where
    P: Fn(&CompletionItem) -> bool,
    R: Fn(&CompletionItem) -> bool,
{
    let (line, column) = position;
    let deadline = Instant::now() + timeout;
    loop {
        assert!(
            lsp.request_completion(path, line, column, prefix_chars),
            "send completion request; status={}",
            lsp.status
        );
        let attempt_deadline = (Instant::now() + Duration::from_secs(4)).min(deadline);
        let mut resolve_requested = false;
        while Instant::now() < attempt_deadline {
            let _ = lsp.recv_timeout(Duration::from_millis(200));
            let mut ready_item = None;
            let mut resolve_index = None;
            if let Some(state) = &lsp.completions {
                if let Some((index, item)) = state
                    .items
                    .iter()
                    .enumerate()
                    .find(|(_, item)| matches(item))
                {
                    if ready(item) {
                        ready_item = Some(item.clone());
                    } else {
                        resolve_index = Some(index);
                    }
                }
            }
            if let Some(item) = ready_item {
                return (item, resolve_requested);
            }
            if let Some(index) = resolve_index {
                if !resolve_requested {
                    assert!(
                        lsp.request_completion_resolve(index),
                        "send completionItem/resolve; status={}",
                        lsp.status
                    );
                    resolve_requested = true;
                }
            }
        }
        assert!(
            Instant::now() < deadline,
            "completion resolve timed out; status={}",
            lsp.status
        );
        std::thread::sleep(Duration::from_millis(300));
    }
}

fn wait_for_semantic_tokens(lsp: &mut LspManager, path: &Path, timeout: Duration) -> usize {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(document) = lsp.semantic_tokens_for(path) {
            return document.lines.values().map(Vec::len).sum();
        }
        assert!(
            Instant::now() < deadline,
            "semantic tokens timed out; status={}",
            lsp.status
        );
        let _ = lsp.recv_timeout(Duration::from_millis(200));
    }
}

fn wait_for_document_symbols(
    lsp: &mut LspManager,
    path: &Path,
    timeout: Duration,
) -> Vec<LspDocumentSymbol> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(symbols) = lsp.document_symbols_for(path) {
            if !symbols.is_empty() {
                return symbols.to_vec();
            }
        }
        assert!(
            Instant::now() < deadline,
            "document symbols timed out; status={}",
            lsp.status
        );
        let _ = lsp.recv_timeout(Duration::from_millis(200));
    }
}

fn wait_for_folding_ranges(
    lsp: &mut LspManager,
    path: &Path,
    timeout: Duration,
) -> Vec<LspFoldingRange> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(ranges) = lsp.folding_ranges_for(path) {
            if !ranges.is_empty() {
                return ranges.to_vec();
            }
        }
        assert!(
            Instant::now() < deadline,
            "folding ranges timed out; status={}",
            lsp.status
        );
        let _ = lsp.recv_timeout(Duration::from_millis(200));
    }
}

fn wait_for_workspace_symbols(
    lsp: &mut LspManager,
    query: &str,
    timeout: Duration,
) -> Vec<LspWorkspaceSymbol> {
    let deadline = Instant::now() + timeout;
    loop {
        assert!(
            lsp.request_workspace_symbol(query),
            "send workspace/symbol query; status={}",
            lsp.status
        );
        let step_deadline = (Instant::now() + Duration::from_secs(4)).min(deadline);
        while Instant::now() < step_deadline {
            if let Some(LspAction::ShowWorkspaceSymbols {
                query: response_query,
                symbols,
                error,
            }) = lsp.recv_timeout(Duration::from_millis(200))
            {
                if response_query == query {
                    if let Some(error) = error {
                        panic!("workspace/symbol failed for {query}: {error}");
                    }
                    if !symbols.is_empty() {
                        return symbols;
                    }
                }
            }
        }
        assert!(
            Instant::now() < deadline,
            "workspace symbols timed out; status={}",
            lsp.status
        );
        std::thread::sleep(Duration::from_millis(300));
    }
}

fn workspace_root() -> PathBuf {
    if let Some(root) = std::env::var_os("RUSTCODE_SMOKE_ROOT") {
        return PathBuf::from(root)
            .canonicalize()
            .expect("canonical smoke root");
    }
    let cwd = std::env::current_dir().expect("current dir");
    for dir in cwd.ancestors() {
        if dir.join("crates/rc-core/src/multi.rs").is_file() {
            return dir.to_path_buf();
        }
    }
    panic!("run this example from the RustCode workspace");
}

fn main() {
    let root = workspace_root();
    let main_rs = std::fs::canonicalize(root.join("crates/rc-core/src/multi.rs"))
        .expect("canonical multi.rs");
    let base = std::fs::read_to_string(&main_rs).expect("read multi.rs");
    let (symbol_line, symbol_column) = base
        .lines()
        .enumerate()
        .find_map(|(line, text)| {
            text.find("pub fn replace_selections")
                .map(|column| (line as u32, (column + 8) as u32))
        })
        .expect("replace_selections not found");
    // Open an unsaved, deliberately unformatted revision: the disk file stays untouched.
    let source = format!(
        "{base}\n/// Smoke docs marker for completion.\nfn smoke_documented_helper() {{}}\nfn smoke_completion_probe() {{\n    let marker = smoke_documented_;\n}}\nfn smoke_auto_import_probe() {{\n    let _ = Instant;\n}}\nfn smoke_unformatted(){{let x=1+2;}}\n"
    );

    let mut lsp = LspManager::start(&root, &main_rs);
    let deadline = Instant::now() + Duration::from_secs(45);
    while !lsp.ready && Instant::now() < deadline {
        let _ = lsp.recv_timeout(Duration::from_millis(250));
    }
    assert!(
        lsp.ready,
        "rust-analyzer did not initialize: {}",
        lsp.status
    );
    lsp.did_open(&main_rs, "rust", &source);

    let document_symbols = wait_for_document_symbols(&mut lsp, &main_rs, Duration::from_secs(30));
    let mut folding_ranges = wait_for_folding_ranges(&mut lsp, &main_rs, Duration::from_secs(30));
    assert!(lsp.supports_folding_ranges());
    assert!(folding_ranges
        .iter()
        .any(|range| range.end_line > range.start_line));
    assert!(
        document_symbols.iter().any(|symbol| {
            symbol.name == "replace_selections" && symbol.kind == SymbolKind::Function
        }),
        "expected replace_selections in textDocument/documentSymbol: {document_symbols:?}"
    );
    let workspace_symbols =
        wait_for_workspace_symbols(&mut lsp, "replace_selections", Duration::from_secs(30));
    assert!(
        workspace_symbols
            .iter()
            .any(|symbol| symbol.name.contains("replace_selections") && symbol.path == main_rs),
        "expected replace_selections from workspace/symbol: {workspace_symbols:?}"
    );

    let references = retry_until(
        &mut lsp,
        Duration::from_secs(45),
        |lsp| {
            assert!(
                lsp.request_references(&main_rs, symbol_line, symbol_column),
                "send references request"
            );
        },
        |action| matches!(action, LspAction::ShowReferences { .. }),
    );
    let LspAction::ShowReferences { locations } = references else {
        unreachable!()
    };
    assert!(
        locations.len() >= 2,
        "expected definition and call references, got {locations:?}"
    );
    let _: Vec<LspLocation> = locations;

    assert!(
        lsp.supports_prepare_rename(),
        "rust-analyzer should advertise renameProvider.prepareProvider"
    );
    let prepared_rename = retry_until(
        &mut lsp,
        Duration::from_secs(30),
        |lsp| {
            assert!(
                lsp.request_prepare_rename(&main_rs, symbol_line, symbol_column),
                "send prepareRename request"
            );
        },
        |action| matches!(action, LspAction::PrepareRename { range: Some(_), .. }),
    );
    let LspAction::PrepareRename {
        path: prepared_path,
        range: Some(prepared_range),
        placeholder,
    } = prepared_rename
    else {
        unreachable!()
    };
    assert_eq!(prepared_path, main_rs);
    assert_eq!(prepared_range.start_line, symbol_line);
    assert!(prepared_range.start_character <= symbol_column);
    assert!(prepared_range.end_character > prepared_range.start_character);
    if let Some(placeholder) = placeholder.as_deref() {
        assert_eq!(placeholder, "replace_selections");
    }

    let rename = retry_until(
        &mut lsp,
        Duration::from_secs(30),
        |lsp| {
            assert!(
                lsp.request_rename(
                    &main_rs,
                    symbol_line,
                    symbol_column,
                    "replace_selection_items"
                ),
                "send rename request"
            );
        },
        |action| matches!(action, LspAction::ApplyWorkspaceEdit { .. }),
    );
    let LspAction::ApplyWorkspaceEdit { changes, .. } = rename else {
        unreachable!()
    };
    let renamed: BTreeMap<PathBuf, Vec<LspTextEdit>> = changes;
    let edit_count: usize = renamed.values().map(Vec::len).sum();
    assert!(
        edit_count >= 2,
        "rename should edit definition and usages: {renamed:?}"
    );
    assert!(
        renamed
            .values()
            .flatten()
            .any(|edit| edit.new_text == "replace_selection_items"),
        "rename edit did not contain the new name: {renamed:?}"
    );

    let formatting = retry_until(
        &mut lsp,
        Duration::from_secs(30),
        |lsp| {
            assert!(
                lsp.request_formatting(&main_rs, 4, true),
                "send formatting request"
            );
        },
        |action| matches!(action, LspAction::ApplyWorkspaceEdit { label, .. } if label == "格式化文档"),
    );
    let LspAction::ApplyWorkspaceEdit { changes, .. } = formatting else {
        unreachable!()
    };
    let format_edits: usize = changes.values().map(Vec::len).sum();
    assert!(
        format_edits > 0,
        "rust-analyzer returned no formatting edits"
    );
    let save_formatting = retry_until(
        &mut lsp,
        Duration::from_secs(30),
        |lsp| {
            assert!(
                lsp.request_formatting_for_save(&main_rs, 4, true),
                "send format-on-save request"
            );
        },
        |action| matches!(action, LspAction::FormattingForSave { error: None, .. }),
    );
    let LspAction::FormattingForSave {
        path: save_format_path,
        changes: save_format_changes,
        error: save_format_error,
    } = save_formatting
    else {
        unreachable!()
    };
    assert_eq!(save_format_path, main_rs);
    assert!(save_format_error.is_none());
    assert!(save_format_changes.values().map(Vec::len).sum::<usize>() > 0);

    let (signature_line, signature_column) = source
        .lines()
        .enumerate()
        .find_map(|(line, text)| {
            text.find("normalize_selections(selections").map(|start| {
                (
                    line as u32,
                    (start + "normalize_selections(".len() + 1) as u32,
                )
            })
        })
        .expect("signature smoke call");
    let signature_deadline = Instant::now() + Duration::from_secs(30);
    let signature_count = loop {
        assert!(
            lsp.request_signature_help(&main_rs, signature_line, signature_column, Some("("),),
            "send signature help request"
        );
        let step_deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < step_deadline {
            let _ = lsp.recv_timeout(Duration::from_millis(200));
            if lsp.signature_help.is_some() {
                break;
            }
        }
        if let Some(state) = &lsp.signature_help {
            assert!(!state.signatures.is_empty());
            assert_eq!(state.active_signature, 0);
            break state.signatures.len();
        }
        assert!(
            Instant::now() < signature_deadline,
            "signature help timed out; status={}",
            lsp.status
        );
        std::thread::sleep(Duration::from_millis(300));
    };
    lsp.signature_help = None;
    assert!(
        lsp.request_signature_help_with_context(
            &main_rs,
            signature_line,
            signature_column,
            None,
            3,
            true,
        ),
        "send content-change signature retrigger"
    );
    let retrigger_deadline = Instant::now() + Duration::from_secs(15);
    while lsp.signature_help.is_none() && Instant::now() < retrigger_deadline {
        let _ = lsp.recv_timeout(Duration::from_millis(200));
    }
    let retriggered = lsp
        .signature_help
        .as_ref()
        .expect("content-change signature retrigger timed out");
    assert!(!retriggered.signatures.is_empty());

    let marker_prefix = "smoke_documented_";
    let (completion_line, completion_column) = source
        .lines()
        .enumerate()
        .find_map(|(line, text)| {
            text.find("smoke_documented_;")
                .map(|start| (line as u32, (start + marker_prefix.len()) as u32))
        })
        .expect("completion smoke call");
    let (completion_item, completion_was_lazy) = wait_for_resolved_completion(
        &mut lsp,
        &main_rs,
        (completion_line, completion_column),
        marker_prefix.len(),
        |item| item.label.trim_end_matches("()") == "smoke_documented_helper",
        |item| {
            item.documentation.as_deref().is_some_and(|documentation| {
                documentation.contains("Smoke docs marker for completion.")
            })
        },
        Duration::from_secs(30),
    );
    let completion_docs = completion_item
        .documentation
        .clone()
        .expect("documented completion");
    assert!(
        completion_docs.contains("Smoke docs marker for completion."),
        "unexpected inline completion documentation: {completion_docs:?}"
    );
    assert_eq!(
        completion_item.insert_text_format, 2,
        "rust-analyzer should return a snippet after snippetSupport negotiation: {:?}",
        completion_item.insert_text
    );
    let expanded_snippet = expand_snippet(
        &completion_item.insert_text,
        &SnippetContext::new(Some(&main_rs), Some(&root), completion_line, Some("rust")),
    );
    assert_eq!(expanded_snippet.text, "smoke_documented_helper()");
    assert_eq!(
        expanded_snippet
            .stops
            .last()
            .map(|stop| (stop.index, stop.start)),
        Some((0, expanded_snippet.text.chars().count()))
    );

    let import_prefix = "Instant";
    let (import_line, import_column) = source
        .lines()
        .enumerate()
        .find_map(|(line, text)| {
            text.find("let _ = Instant").map(|start| {
                (
                    line as u32,
                    (start + "let _ = ".len() + import_prefix.len()) as u32,
                )
            })
        })
        .expect("auto-import smoke call");
    let (import_item, import_was_lazy) = wait_for_resolved_completion(
        &mut lsp,
        &main_rs,
        (import_line, import_column),
        import_prefix.len(),
        |item| item.label.starts_with("Instant(") || item.label == "Instant",
        |item| !item.additional_edits.is_empty(),
        Duration::from_secs(30),
    );
    assert_eq!(import_item.insert_text, "Instant");
    assert!(
        import_item.insert_range.is_some() && import_item.replace_range.is_some(),
        "rust-analyzer should return an InsertReplaceEdit after capability negotiation"
    );
    assert!(
        import_item
            .additional_edits
            .iter()
            .any(|edit| edit.new_text.contains("use std::time::Instant")),
        "missing auto-import edit: {:?}",
        import_item.additional_edits
    );

    // `didOpen` automatically requests semanticTokens/full; then `didChange`
    // clears the overlay and requests a fresh set without an explicit caller.
    let initial_semantic_count =
        wait_for_semantic_tokens(&mut lsp, &main_rs, Duration::from_secs(15));
    assert!(initial_semantic_count > 0);
    assert!(
        lsp.semantic_tokens_delta_supported(),
        "rust-analyzer should advertise semanticTokensProvider.full.delta after negotiation"
    );
    assert!(
        lsp.semantic_tokens_range_supported(),
        "rust-analyzer should advertise semanticTokensProvider.range after negotiation"
    );
    let delta_before = lsp.semantic_tokens_delta_updates();
    lsp.did_change(&main_rs, "rust", &source);
    assert!(
        lsp.semantic_tokens_for(&main_rs).is_none(),
        "tokens must be hidden between didChange and the refreshed result"
    );
    let semantic_count = wait_for_semantic_tokens(&mut lsp, &main_rs, Duration::from_secs(15));
    assert!(semantic_count > 0);
    let refreshed_folding_ranges =
        wait_for_folding_ranges(&mut lsp, &main_rs, Duration::from_secs(15));
    assert!(!refreshed_folding_ranges.is_empty());
    folding_ranges = refreshed_folding_ranges;
    assert!(
        lsp.semantic_tokens_delta_updates() > delta_before,
        "expected a semantic token delta update, fallbacks={}, status={}",
        lsp.semantic_tokens_delta_fallbacks(),
        lsp.status
    );
    assert_eq!(
        lsp.semantic_tokens_delta_fallbacks(),
        0,
        "a valid rust-analyzer delta should not fall back to a full request"
    );
    let semantic_legend = lsp
        .semantic_tokens_legend()
        .expect("semantic tokens legend");
    assert!(semantic_legend
        .token_types
        .iter()
        .any(|kind| matches!(kind.as_str(), "function" | "method" | "struct" | "variable")));

    // Code actions depend on the assist context; verify the round-trip works
    // and that any returned items are valid for the UI picker.
    let _ = lsp.request_code_actions(
        &main_rs,
        (symbol_line, symbol_column),
        (symbol_line, symbol_column + 5),
    );
    let code_action_deadline = Instant::now() + Duration::from_secs(15);
    let mut action_count = 0usize;
    let mut preferred_action_count = 0usize;
    while Instant::now() < code_action_deadline {
        match lsp.recv_timeout(Duration::from_millis(200)) {
            Some(LspAction::ShowCodeActions { actions }) => {
                assert!(
                    actions
                        .windows(2)
                        .all(|pair| pair[0].is_preferred || !pair[1].is_preferred),
                    "preferred code actions must sort before non-preferred actions"
                );
                action_count = actions.len();
                preferred_action_count =
                    actions.iter().filter(|action| action.is_preferred).count();
                let _: Vec<CodeActionItem> = actions;
                break;
            }
            Some(_) => {}
            None => {
                if lsp.status.contains("没有代码动作") {
                    break;
                }
            }
        }
    }

    println!(
        "advanced LSP smoke OK: prepareRename range, {} references, {} rename edits across {} files, {} format edits, {} signature(s) with content-change retrigger, {} document symbols, {} folding ranges (refreshed after didChange), {} workspace symbols, {} semantic tokens ({} delta update(s)), documented completion `smoke_documented_helper` ({}), auto-import edit for `{}` ({}), {} code actions ({} preferred, sorted)",
        locations.len(),
        edit_count,
        renamed.len(),
        format_edits,
        signature_count,
        document_symbols.len(),
        folding_ranges.len(),
        workspace_symbols.len(),
        semantic_count,
        lsp.semantic_tokens_delta_updates(),
        if completion_was_lazy {
            "lazy completionItem/resolve"
        } else {
            "inline"
        },
        import_item.label,
        if import_was_lazy {
            "lazy completionItem/resolve"
        } else {
            "inline"
        },
        action_count,
        preferred_action_count
    );
    drop(lsp);
}
