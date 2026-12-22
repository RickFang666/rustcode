//! Workspace and user snippet discovery plus the shared snippet model.
//!
//! Extension-contributed snippets are already cached by `rc-ext`; this module
//! adds VS Code-style `.vscode/*.code-snippets` workspace files and global or
//! language-specific files in the user `snippets/` directory. All parsing uses
//! the shared bounded snippet parser and canonical extension-style containment
//! checks, and per-language results are cached until invalidation.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use rc_ext::snippets::{load_snippet_file_in_dir, SnippetTemplate};
use rc_ext::ExtensionSnippet;

/// Maximum files inspected from one snippets directory per language query.
const MAX_CATALOG_FILES_PER_DIRECTORY: usize = 64;
/// Upper bound for local (non-extension) snippets returned for one language.
const MAX_CATALOG_SNIPPETS_PER_QUERY: usize = 4_096;

/// Origin bucket used for stable ordering, mirroring VS Code's snippet sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SnippetOrigin {
    User,
    Workspace,
    Extension,
}

impl SnippetOrigin {
    pub fn label(self) -> &'static str {
        match self {
            SnippetOrigin::User => "user",
            SnippetOrigin::Workspace => "workspace",
            SnippetOrigin::Extension => "extension",
        }
    }
}

/// One snippet displayed in completion and the snippet picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentSnippet {
    pub origin: SnippetOrigin,
    /// User-visible source name (extension display name or snippet source).
    pub source: String,
    pub name: String,
    pub prefix: String,
    pub description: String,
    pub body: String,
}

impl DocumentSnippet {
    pub fn from_extension(snippet: ExtensionSnippet) -> Self {
        Self {
            origin: SnippetOrigin::Extension,
            source: snippet.source,
            name: snippet.name,
            prefix: snippet.prefix,
            description: snippet.description,
            body: snippet.body,
        }
    }

    pub fn from_template(origin: SnippetOrigin, source: &str, template: SnippetTemplate) -> Self {
        Self {
            origin,
            source: source.to_string(),
            name: template.name,
            prefix: template.prefix,
            description: template.description,
            body: template.body,
        }
    }
}

#[derive(Debug, Default)]
struct CatalogState {
    workspace_roots: Vec<PathBuf>,
    user_dir: Option<PathBuf>,
    cache: HashMap<String, Arc<Vec<DocumentSnippet>>>,
}

/// Per-document-host cache for workspace/user snippets. The configured
/// workspace roots and user snippets directory are compared on each query so
/// root additions/removals invalidate automatically; `invalidate` handles file
/// edits picked up by `rustcode.reloadConfig`.
#[derive(Debug, Default)]
pub struct SnippetCatalog {
    state: Mutex<CatalogState>,
}

impl SnippetCatalog {
    pub fn snippets_for_language(
        &self,
        language_id: &str,
        workspace_roots: &[PathBuf],
        user_dir: Option<&Path>,
    ) -> Arc<Vec<DocumentSnippet>> {
        let language_id = language_id.trim();
        if language_id.is_empty() {
            return Arc::new(Vec::new());
        }
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let user_dir_buf = user_dir.map(Path::to_path_buf);
        if state.workspace_roots.as_slice() != workspace_roots || state.user_dir != user_dir_buf {
            state.workspace_roots = workspace_roots.to_vec();
            state.user_dir = user_dir_buf;
            state.cache.clear();
        }
        if let Some(cached) = state.cache.get(language_id) {
            return Arc::clone(cached);
        }
        let loaded = Arc::new(load_local_snippets(language_id, workspace_roots, user_dir));
        state
            .cache
            .insert(language_id.to_string(), Arc::clone(&loaded));
        loaded
    }

    /// Drop cached parse results while keeping configuration. Call after
    /// `rustcode.reloadConfig` or when snippet files are externally edited.
    pub fn invalidate(&self) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .cache
            .clear();
    }
}

/// Load user and workspace snippets for one language. Exposed for tests and
/// callers that want a one-shot uncached read.
pub fn load_local_snippets(
    language_id: &str,
    workspace_roots: &[PathBuf],
    user_dir: Option<&Path>,
) -> Vec<DocumentSnippet> {
    let language_id = language_id.trim();
    if language_id.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    if let Some(user_dir) = user_dir {
        collect_user_snippets(user_dir, language_id, &mut out);
    }
    for root in workspace_roots {
        if out.len() >= MAX_CATALOG_SNIPPETS_PER_QUERY {
            break;
        }
        for folder in [".vscode", ".rustcode"] {
            collect_workspace_snippets(&root.join(folder), language_id, &mut out);
        }
    }
    out.sort_by(|a, b| {
        a.origin
            .cmp(&b.origin)
            .then_with(|| a.source.cmp(&b.source))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.prefix.cmp(&b.prefix))
            .then_with(|| a.description.cmp(&b.description))
            .then_with(|| a.body.cmp(&b.body))
    });
    out.dedup();
    out.truncate(MAX_CATALOG_SNIPPETS_PER_QUERY);
    out
}

fn collect_workspace_snippets(dir: &Path, language_id: &str, out: &mut Vec<DocumentSnippet>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_type()
                .map(|kind| kind.is_file())
                .unwrap_or(false)
        })
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.to_ascii_lowercase().ends_with(".code-snippets"))
        .collect();
    files.sort();
    for file in files.into_iter().take(MAX_CATALOG_FILES_PER_DIRECTORY) {
        if out.len() >= MAX_CATALOG_SNIPPETS_PER_QUERY {
            break;
        }
        for template in load_snippet_file_in_dir(dir, &file) {
            if out.len() >= MAX_CATALOG_SNIPPETS_PER_QUERY {
                break;
            }
            if template.matches_language(language_id) {
                out.push(DocumentSnippet::from_template(
                    SnippetOrigin::Workspace,
                    "Workspace Snippet",
                    template,
                ));
            }
        }
    }
}

fn collect_user_snippets(dir: &Path, language_id: &str, out: &mut Vec<DocumentSnippet>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let language_file = format!("{language_id}.json");
    let mut files: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_type()
                .map(|kind| kind.is_file())
                .unwrap_or(false)
        })
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| {
            name.to_ascii_lowercase().ends_with(".code-snippets") || name == &language_file
        })
        .collect();
    files.sort();
    for file in files.into_iter().take(MAX_CATALOG_FILES_PER_DIRECTORY) {
        if out.len() >= MAX_CATALOG_SNIPPETS_PER_QUERY {
            break;
        }
        let global_file = file.to_ascii_lowercase().ends_with(".code-snippets");
        for template in load_snippet_file_in_dir(dir, &file) {
            if out.len() >= MAX_CATALOG_SNIPPETS_PER_QUERY {
                break;
            }
            // A language-specific `<id>.json` file selects its language by
            // filename and ignores per-entry `scope`, matching VS Code's
            // `_filepathSelect`; global `.code-snippets` files filter by scope.
            if global_file && !template.matches_language(language_id) {
                continue;
            }
            out.push(DocumentSnippet::from_template(
                SnippetOrigin::User,
                "User Snippet",
                template,
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "rc-snippet-catalog-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn workspace_code_snippets_apply_scopes_and_parent_language_fallback() {
        let root = temp_root("workspace");
        let vscode = root.join(".vscode");
        let rustcode = root.join(".rustcode");
        std::fs::create_dir_all(&vscode).unwrap();
        std::fs::create_dir_all(&rustcode).unwrap();
        std::fs::write(
            vscode.join("local.code-snippets"),
            r##"{
              "Rust Scoped": {"prefix": "wr", "body": "workspace($1)", "scope": "rust", "description": "Rust only"},
              "Python Scoped": {"prefix": "wp", "body": "python()", "scope": "python"},
              "Source Parent": {"prefix": "ws", "body": "source($0)", "scope": "source"},
              "Global": {"prefix": "wg", "body": "global()"}
            }"##,
        )
        .unwrap();
        std::fs::write(
            rustcode.join("extra.code-snippets"),
            r##"{"Extra": {"prefix": "we", "body": "extra()", "scope": "rust"}}"##,
        )
        .unwrap();

        let rust = load_local_snippets("rust", std::slice::from_ref(&root), None);
        let names: Vec<&str> = rust.iter().map(|snippet| snippet.name.as_str()).collect();
        assert_eq!(names, vec!["Extra", "Global", "Rust Scoped"]);
        assert!(rust
            .iter()
            .all(|snippet| snippet.origin == SnippetOrigin::Workspace
                && snippet.source == "Workspace Snippet"));
        assert!(!names.contains(&"Python Scoped"));

        let source_js = load_local_snippets("source.js", std::slice::from_ref(&root), None);
        assert!(source_js
            .iter()
            .any(|snippet| snippet.name == "Source Parent"));
        let python = load_local_snippets("python", std::slice::from_ref(&root), None);
        let names: Vec<&str> = python.iter().map(|snippet| snippet.name.as_str()).collect();
        assert_eq!(names, vec!["Global", "Python Scoped"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn user_snippets_language_files_global_scopes_and_cache_invalidation() {
        let root = temp_root("user");
        let workspace = root.join("workspace");
        let user_dir = root.join("user-snippets");
        std::fs::create_dir_all(workspace.join(".vscode")).unwrap();
        std::fs::create_dir_all(&user_dir).unwrap();
        std::fs::write(
            workspace.join(".vscode/workspace.code-snippets"),
            r##"{"Workspace Rust": {"prefix": "ws", "body": "ws()", "scope": "rust"}}"##,
        )
        .unwrap();
        std::fs::write(
            user_dir.join("rust.json"),
            r##"{
              "User Rust": {
                "prefix": "ur",
                "body": "user($0)",
                "scope": "python",
                "description": "selected by filename"
              }
            }"##,
        )
        .unwrap();
        std::fs::write(
            user_dir.join("global.code-snippets"),
            r##"{
              "User Global Rust": {"prefix": "ug", "body": "global()", "scope": "rust"},
              "User Go": {"prefix": "ugo", "body": "go()", "scope": "go"}
            }"##,
        )
        .unwrap();
        std::fs::write(
            user_dir.join("go.json"),
            r##"{"Go Specific": {"prefix": "gs", "body": "go($0)"}}"##,
        )
        .unwrap();

        let catalog = SnippetCatalog::default();
        let roots = vec![workspace.clone()];
        let first = catalog.snippets_for_language("rust", &roots, Some(&user_dir));
        let names: Vec<&str> = first.iter().map(|snippet| snippet.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["User Global Rust", "User Rust", "Workspace Rust"]
        );
        assert_eq!(first[0].origin, SnippetOrigin::User);
        assert_eq!(first[2].origin, SnippetOrigin::Workspace);
        assert_eq!(first[0].source, "User Snippet");

        // Cached results survive deletion until invalidated.
        std::fs::remove_file(user_dir.join("rust.json")).unwrap();
        let cached = catalog.snippets_for_language("rust", &roots, Some(&user_dir));
        assert!(cached.iter().any(|snippet| snippet.name == "User Rust"));
        catalog.invalidate();
        let refreshed = catalog.snippets_for_language("rust", &roots, Some(&user_dir));
        assert!(!refreshed.iter().any(|snippet| snippet.name == "User Rust"));
        assert!(refreshed
            .iter()
            .any(|snippet| snippet.name == "Workspace Rust"));

        // Changing workspace roots clears the cache and picks up new folders.
        let second = root.join("second-workspace");
        std::fs::create_dir_all(second.join(".vscode")).unwrap();
        std::fs::write(
            second.join(".vscode/second.code-snippets"),
            r##"{"Second Workspace": {"prefix": "sw", "body": "sw()"}}"##,
        )
        .unwrap();
        let changed = catalog.snippets_for_language("rust", &[second], Some(&user_dir));
        assert!(changed
            .iter()
            .any(|snippet| snippet.name == "Second Workspace"));
        assert!(!changed
            .iter()
            .any(|snippet| snippet.name == "Workspace Rust"));

        // Language-specific user files still filter by selector.
        let go = load_local_snippets("go", std::slice::from_ref(&workspace), Some(&user_dir));
        assert!(go.iter().any(|snippet| snippet.name == "Go Specific"));
        assert!(go.iter().any(|snippet| snippet.name == "User Go"));
        assert!(load_local_snippets("  ", &roots, Some(&user_dir)).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn extension_snippets_convert_to_shared_document_model() {
        let snippet = ExtensionSnippet {
            extension: "demo".into(),
            source: "Demo Extension".into(),
            language: Some("rust".into()),
            scopes: vec!["rust".into()],
            name: "Print".into(),
            prefix: "pln".into(),
            description: "Print a line".into(),
            body: "println!(\"$0\");".into(),
        };
        let converted = DocumentSnippet::from_extension(snippet);
        assert_eq!(converted.origin, SnippetOrigin::Extension);
        assert_eq!(converted.source, "Demo Extension");
        assert_eq!(converted.prefix, "pln");
        assert_eq!(converted.origin.label(), "extension");
    }
}
