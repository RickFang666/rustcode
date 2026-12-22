//! Parsing for the safe subset of `contributes.languages.configuration` files.
//!
//! Only the line-comment prefix is currently consumed by the editor. Other
//! fields accepted by VS Code are ignored without rejecting the file.

use std::path::Path;

use serde_json::Value;

/// Maximum language-configuration JSON size accepted from an extension.
pub const MAX_LANGUAGE_CONFIGURATION_FILE_BYTES: u64 = 256 * 1024;
/// Maximum line-comment prefix length in Unicode scalar values.
pub const MAX_LINE_COMMENT_CHARS: usize = 16;

/// The subset of a language configuration consumed by the workbench.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageConfigurationContribution {
    /// `comments.lineComment`, copied verbatim (including intentional spacing).
    pub line_comment: Option<String>,
}

/// Parse one language-configuration JSON document. Returns `None` only when the
/// JSON text or top-level shape is invalid; a valid object with no usable
/// line-comment prefix yields an empty configuration.
pub fn parse_language_configuration(json: &str) -> Option<LanguageConfigurationContribution> {
    let value = serde_json::from_str::<Value>(json).ok()?;
    let root = value.as_object()?;
    let line_comment = root
        .get("comments")
        .and_then(Value::as_object)
        .and_then(|comments| comments.get("lineComment"))
        .and_then(Value::as_str)
        .filter(|prefix| {
            !prefix.trim().is_empty()
                && !prefix.contains(['\n', '\r'])
                && prefix.chars().count() <= MAX_LINE_COMMENT_CHARS
        })
        .map(str::to_string);
    Some(LanguageConfigurationContribution { line_comment })
}

/// Load a language-configuration file relative to an extension directory.
/// Canonical containment, regular-file status and the 256 KiB size cap are
/// enforced before UTF-8 decoding. Missing or unsafe files return `None`.
pub fn load_language_configuration_in_dir(
    extension_dir: &Path,
    relative_path: &str,
) -> Option<LanguageConfigurationContribution> {
    if relative_path.trim().is_empty() {
        return None;
    }
    let base = extension_dir.canonicalize().ok()?;
    let canonical = extension_dir.join(relative_path).canonicalize().ok()?;
    if !canonical.starts_with(&base) {
        return None;
    }
    let metadata = std::fs::metadata(&canonical).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_LANGUAGE_CONFIGURATION_FILE_BYTES {
        return None;
    }
    let text = std::fs::read_to_string(&canonical).ok()?;
    parse_language_configuration(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_line_comment_and_tolerates_other_fields() {
        let config = parse_language_configuration(
            r##"{
              "comments": { "lineComment": ";;", "blockComment": ["#|", "|#"] },
              "brackets": [["(", ")"]],
              "autoClosingPairs": [{"open": "(", "close": ")"}]
            }"##,
        )
        .expect("valid config");
        assert_eq!(config.line_comment.as_deref(), Some(";;"));

        let spaced = parse_language_configuration(r#"{"comments":{"lineComment":"// "}}"#).unwrap();
        assert_eq!(spaced.line_comment.as_deref(), Some("// "));

        let empty = parse_language_configuration(r#"{"brackets":[["(",")"]]}"#).unwrap();
        assert_eq!(empty.line_comment, None);
    }

    #[test]
    fn rejects_invalid_json_shapes_and_unsafe_prefixes() {
        assert!(parse_language_configuration("not json").is_none());
        assert!(parse_language_configuration("[]").is_none());
        assert_eq!(
            parse_language_configuration(r#"{"comments":{"lineComment":12}}"#)
                .unwrap()
                .line_comment,
            None
        );
        assert_eq!(
            parse_language_configuration(r#"{"comments":{"lineComment":"  "}}"#)
                .unwrap()
                .line_comment,
            None
        );
        assert_eq!(
            parse_language_configuration(r#"{"comments":{"lineComment":"a\nb"}}"#)
                .unwrap()
                .line_comment,
            None
        );
        let too_long = "x".repeat(MAX_LINE_COMMENT_CHARS + 1);
        let json = serde_json::json!({"comments": {"lineComment": too_long}}).to_string();
        assert_eq!(
            parse_language_configuration(&json).unwrap().line_comment,
            None
        );
    }

    #[test]
    fn loader_enforces_extension_directory_and_size_bounds() {
        let root = std::env::temp_dir().join(format!(
            "rc-ext-lang-config-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let extension = root.join("extension");
        std::fs::create_dir_all(&extension).unwrap();
        std::fs::write(
            extension.join("language-configuration.json"),
            r##"{"comments":{"lineComment":"#"}}"##,
        )
        .unwrap();
        std::fs::write(
            root.join("outside.json"),
            r#"{"comments":{"lineComment":"%"}}"#,
        )
        .unwrap();
        std::fs::write(
            extension.join("oversized.json"),
            " ".repeat(MAX_LANGUAGE_CONFIGURATION_FILE_BYTES as usize + 1),
        )
        .unwrap();

        let config =
            load_language_configuration_in_dir(&extension, "language-configuration.json").unwrap();
        assert_eq!(config.line_comment.as_deref(), Some("#"));
        assert!(load_language_configuration_in_dir(&extension, "../outside.json").is_none());
        assert!(load_language_configuration_in_dir(&extension, "oversized.json").is_none());
        assert!(load_language_configuration_in_dir(&extension, "missing.json").is_none());
        let _ = std::fs::remove_dir_all(&root);
    }
}
