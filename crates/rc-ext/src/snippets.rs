//! Snippet contribution parsing and language scoping.
//!
//! This module intentionally implements the data-only subset of VS Code snippet
//! files that is needed for extension-contributed completion snippets. Snippet
//! expansion stays in the editor's existing snippet engine.

use std::path::Path;

use serde_json::Value;

/// Extension snippet files without an explicit language must use this suffix.
pub const SNIPPETS_FILE_EXTENSION: &str = ".code-snippets";
/// Maximum snippet file size accepted from an extension (1 MiB).
pub const MAX_SNIPPET_FILE_BYTES: u64 = 1024 * 1024;
/// Maximum snippets parsed from one contributed file.
pub const MAX_SNIPPETS_PER_FILE: usize = 2_000;
/// Maximum snippet files accepted from one extension manifest.
pub const MAX_SNIPPET_FILES_PER_EXTENSION: usize = 64;
/// Maximum snippets returned by one language query.
pub const MAX_SNIPPETS_PER_QUERY: usize = 4_096;
/// Maximum snippet body length in Unicode scalar values.
pub const MAX_SNIPPET_BODY_CHARS: usize = 65_536;
/// Maximum number of prefixes expanded from one snippet entry.
pub const MAX_SNIPPET_PREFIXES: usize = 32;
/// Maximum length of a snippet name.
pub const MAX_SNIPPET_NAME_CHARS: usize = 256;
/// Maximum length of one snippet prefix.
pub const MAX_SNIPPET_PREFIX_CHARS: usize = 256;
/// Maximum length of a snippet description.
pub const MAX_SNIPPET_DESCRIPTION_CHARS: usize = 1_024;

/// One parsed snippet template from a snippet file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnippetTemplate {
    pub name: String,
    pub prefix: String,
    pub description: String,
    pub body: String,
    /// Scopes from a `.code-snippets` entry. An empty list applies globally.
    pub scopes: Vec<String>,
}

impl SnippetTemplate {
    /// Whether this template applies to a document language. Empty scopes are
    /// global; dotted selectors also match their parent scope, mirroring VS
    /// Code's `_scopeSelect` recursion.
    pub fn matches_language(&self, language_id: &str) -> bool {
        scope_matches_language(&self.scopes, language_id)
    }
}

/// One snippet exposed by an extension to the workbench.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionSnippet {
    pub extension: String,
    pub source: String,
    /// Fixed contribution language. When present, the snippet file's own
    /// `scope` fields are ignored, matching VS Code's defaultScopes behavior.
    pub language: Option<String>,
    /// Per-snippet scopes used when `language` is None.
    pub scopes: Vec<String>,
    pub name: String,
    pub prefix: String,
    pub description: String,
    pub body: String,
}

impl ExtensionSnippet {
    pub fn matches_language(&self, language_id: &str) -> bool {
        if let Some(language) = &self.language {
            return language == language_id;
        }
        scope_matches_language(&self.scopes, language_id)
    }
}

/// Check a snippet scope list against one language id. An empty list means the
/// snippet applies to every language. A scope such as `source` also matches
/// `source.js`, matching VS Code's dotted scope fallback.
pub fn scope_matches_language(scopes: &[String], language_id: &str) -> bool {
    if scopes.is_empty() {
        return true;
    }
    let mut selector = language_id.trim();
    if selector.is_empty() {
        return false;
    }
    loop {
        if scopes.iter().any(|scope| scope == selector) {
            return true;
        }
        match selector.rfind('.') {
            Some(index) if index > 0 => selector = &selector[..index],
            _ => return false,
        }
    }
}

/// Parse one JSON snippet file. Invalid files and malformed entries are ignored;
/// this function never panics on untrusted extension input.
pub fn parse_snippet_file(json: &str) -> Vec<SnippetTemplate> {
    let Ok(root) = serde_json::from_str::<Value>(json) else {
        return Vec::new();
    };
    let Some(object) = root.as_object() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (name, value) in object {
        if !value.is_object() {
            continue;
        }
        if value.get("body").is_some() {
            collect_template(name, value, &mut out);
        } else if let Some(nested) = value.as_object() {
            // VS Code allows one nested category/group level inside a snippet file.
            for (nested_name, nested_value) in nested {
                collect_template(nested_name, nested_value, &mut out);
            }
        }
        if out.len() >= MAX_SNIPPETS_PER_FILE {
            out.truncate(MAX_SNIPPETS_PER_FILE);
            break;
        }
    }
    out
}

/// Load a snippet file relative to an extension directory, enforcing that the
/// resolved file stays inside that directory and stays under the size limit.
/// Unreadable, escaping, oversized or malformed files yield an empty list.
pub fn load_snippet_file_in_dir(extension_dir: &Path, relative_path: &str) -> Vec<SnippetTemplate> {
    if relative_path.trim().is_empty() {
        return Vec::new();
    }
    let Ok(base) = extension_dir.canonicalize() else {
        return Vec::new();
    };
    let candidate = extension_dir.join(relative_path);
    let Ok(canonical) = candidate.canonicalize() else {
        return Vec::new();
    };
    if !canonical.starts_with(&base) {
        return Vec::new();
    }
    let Ok(metadata) = std::fs::metadata(&canonical) else {
        return Vec::new();
    };
    if !metadata.is_file() || metadata.len() > MAX_SNIPPET_FILE_BYTES {
        return Vec::new();
    }
    let Ok(text) = std::fs::read_to_string(&canonical) else {
        return Vec::new();
    };
    parse_snippet_file(&text)
}

fn collect_template(name: &str, value: &Value, out: &mut Vec<SnippetTemplate>) {
    if out.len() >= MAX_SNIPPETS_PER_FILE {
        return;
    }
    let Some(object) = value.as_object() else {
        return;
    };
    let Some(body) = body_text(object.get("body")) else {
        return;
    };
    if body.chars().count() > MAX_SNIPPET_BODY_CHARS {
        return;
    }
    let Some(name) = bounded_nonempty(name, MAX_SNIPPET_NAME_CHARS) else {
        return;
    };
    let prefixes: Vec<String> = prefixes_from(object.get("prefix"))
        .into_iter()
        .filter(|prefix| prefix.chars().count() <= MAX_SNIPPET_PREFIX_CHARS)
        .take(MAX_SNIPPET_PREFIXES)
        .collect();
    if prefixes.is_empty() {
        return;
    }
    let description = description_text(object.get("description"));
    let scopes = scope_list(object.get("scope"));
    for prefix in prefixes {
        if out.len() >= MAX_SNIPPETS_PER_FILE {
            break;
        }
        out.push(SnippetTemplate {
            name: name.clone(),
            prefix,
            description: description.clone(),
            body: body.clone(),
            scopes: scopes.clone(),
        });
    }
}

fn body_text(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(body) => Some(body.clone()),
        Value::Array(parts) => {
            let mut lines = Vec::with_capacity(parts.len());
            for part in parts {
                lines.push(part.as_str()?.to_string());
            }
            Some(lines.join("\n"))
        }
        _ => None,
    }
}

fn prefixes_from(value: Option<&Value>) -> Vec<String> {
    match value {
        None | Some(Value::Null) => vec![String::new()],
        Some(Value::String(prefix)) => vec![prefix.clone()],
        Some(Value::Array(prefixes)) => prefixes
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        Some(_) => Vec::new(),
    }
}

fn description_text(value: Option<&Value>) -> String {
    let text = match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    };
    text.chars().take(MAX_SNIPPET_DESCRIPTION_CHARS).collect()
}

fn scope_list(value: Option<&Value>) -> Vec<String> {
    let Some(scope) = value.and_then(Value::as_str) else {
        return Vec::new();
    };
    scope
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect()
}

fn bounded_nonempty(value: &str, limit: usize) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.chars().count() > limit {
        return None;
    }
    Some(trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_prefix_arrays_body_arrays_and_nested_groups() {
        let snippets = parse_snippet_file(
            r#"{
              "For Loop": {
                "prefix": ["for", "fori"],
                "body": ["for (let i = 0; i < ${1:n}; i++) {", "\t$0", "}"],
                "description": ["Loop", "with a counter"],
                "scope": "javascript, typescript"
              },
              "Nested": {
                "Print": {
                  "prefix": "log",
                  "body": "console.log($1)$0",
                  "description": "Log a value"
                },
                "Broken": {"prefix": "x", "body": 11}
              },
              "also-broken": 42
            }"#,
        );
        assert_eq!(snippets.len(), 3);
        assert!(snippets
            .iter()
            .any(|s| s.name == "For Loop" && s.prefix == "for"));
        let loop_snippet = snippets
            .iter()
            .find(|s| s.prefix == "fori")
            .expect("second prefix");
        assert_eq!(loop_snippet.description, "Loop\nwith a counter");
        assert_eq!(
            loop_snippet.body,
            "for (let i = 0; i < ${1:n}; i++) {\n\t$0\n}"
        );
        assert_eq!(loop_snippet.scopes, vec!["javascript", "typescript"]);
        let nested = snippets
            .iter()
            .find(|s| s.name == "Print")
            .expect("nested snippet");
        assert_eq!(nested.prefix, "log");
        assert!(nested.scopes.is_empty());
    }

    #[test]
    fn invalid_or_empty_files_degrade_to_no_snippets() {
        assert!(parse_snippet_file("not json").is_empty());
        assert!(parse_snippet_file("[]").is_empty());
        assert!(parse_snippet_file(r#"{"x":{"prefix":"x"}}"#).is_empty());
        assert!(parse_snippet_file(r#"{"x":{"prefix":5,"body":"x"}}"#).is_empty());
        assert!(parse_snippet_file(r#"{"":{"prefix":"x","body":"x"}}"#).is_empty());
    }

    #[test]
    fn scopes_support_global_exact_and_dotted_parent_matches() {
        assert!(scope_matches_language(&[], "rust"));
        let scopes = vec!["source".to_string(), "source.js".to_string()];
        assert!(scope_matches_language(&scopes, "source"));
        assert!(scope_matches_language(&scopes, "source.js"));
        assert!(scope_matches_language(&scopes, "source.js.jsx"));
        assert!(!scope_matches_language(&scopes, "python"));
        assert!(!scope_matches_language(&scopes, ""));
    }

    #[test]
    fn snippet_template_limits_body_and_prefix_expansion() {
        let body = "x".repeat(MAX_SNIPPET_BODY_CHARS + 1);
        let json = serde_json::json!({
            "huge": {"prefix": "huge", "body": body},
        });
        assert!(parse_snippet_file(&json.to_string()).is_empty());

        let prefixes: Vec<String> = (0..(MAX_SNIPPET_PREFIXES + 10))
            .map(|index| format!("p{index}"))
            .collect();
        let json = serde_json::json!({
            "many": {"prefix": prefixes, "body": "ok"},
        });
        assert_eq!(
            parse_snippet_file(&json.to_string()).len(),
            MAX_SNIPPET_PREFIXES
        );
    }

    #[test]
    fn loader_rejects_paths_outside_the_extension_directory() {
        let root = std::env::temp_dir().join(format!(
            "rc-ext-snippet-loader-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let extension = root.join("extension");
        std::fs::create_dir_all(&extension).unwrap();
        std::fs::write(
            extension.join("inside.json"),
            r#"{"Inside":{"prefix":"in","body":"inside"}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("outside.json"),
            r#"{"Outside":{"prefix":"out","body":"outside"}}"#,
        )
        .unwrap();

        assert_eq!(load_snippet_file_in_dir(&extension, "inside.json").len(), 1);
        assert!(load_snippet_file_in_dir(&extension, "../outside.json").is_empty());
        assert!(load_snippet_file_in_dir(&extension, "missing.json").is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }
}
