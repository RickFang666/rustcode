//! Parsing for the safe subset of `contributes.languages.configuration` files.
//!
//! The editor currently consumes `comments.lineComment`, `comments.blockComment`,
//! single-character `brackets`, `autoClosingPairs` and `surroundingPairs`. Other
//! fields accepted by VS Code are ignored without rejecting the file.

use std::path::Path;

use serde_json::Value;

/// Maximum language-configuration JSON size accepted from an extension.
pub const MAX_LANGUAGE_CONFIGURATION_FILE_BYTES: u64 = 256 * 1024;
/// Maximum comment-token length in Unicode scalar values.
pub const MAX_COMMENT_TOKEN_CHARS: usize = 16;
/// Maximum single-character bracket pairs retained from one configuration.
pub const MAX_BRACKET_PAIRS: usize = 32;
/// Maximum auto-closing/surrounding pairs retained from one configuration.
pub const MAX_AUTO_PAIRS: usize = 64;

/// Standard token classes that can disable an `autoClosingPairs` entry via `notIn`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AutoClosingConditions {
    /// Do not auto-close when the preceding token is a string literal.
    pub not_in_string: bool,
    /// Do not auto-close when the preceding token is a comment.
    pub not_in_comment: bool,
    /// Parsed `regex` exclusion. Current syntax engines do not classify RegEx tokens separately.
    pub not_in_regex: bool,
}

/// One single-character `autoClosingPairs` entry and its `notIn` conditions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutoClosingPair {
    pub open: char,
    pub close: char,
    pub conditions: AutoClosingConditions,
}

impl AutoClosingPair {
    pub const fn unconditional(open: char, close: char) -> Self {
        Self {
            open,
            close,
            conditions: AutoClosingConditions {
                not_in_string: false,
                not_in_comment: false,
                not_in_regex: false,
            },
        }
    }
}

/// The subset of a language configuration consumed by the workbench.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageConfigurationContribution {
    /// `comments.lineComment`, copied verbatim (including intentional spacing).
    pub line_comment: Option<String>,
    /// `comments.blockComment` as an `(open, close)` token pair.
    pub block_comment: Option<(String, String)>,
    /// Single-character `brackets` pairs used for matching and navigation.
    pub brackets: Vec<(char, char)>,
    /// Single-character `autoClosingPairs` used for typing open/close pairs.
    pub auto_closing_pairs: Vec<AutoClosingPair>,
    /// Single-character `surroundingPairs` used when typing over a selection.
    pub surrounding_pairs: Vec<(char, char)>,
}

/// Parse one language-configuration JSON document. Returns `None` only when the
/// JSON text or top-level shape is invalid; a valid object with no usable
/// line-comment prefix yields an empty configuration.
pub fn parse_language_configuration(json: &str) -> Option<LanguageConfigurationContribution> {
    let value = serde_json::from_str::<Value>(json).ok()?;
    let root = value.as_object()?;
    let comments = root.get("comments").and_then(Value::as_object);
    let line_comment = comments
        .and_then(|comments| comments.get("lineComment"))
        .and_then(Value::as_str)
        .filter(|prefix| valid_comment_token(prefix))
        .map(str::to_string);
    let block_comment = comments
        .and_then(|comments| comments.get("blockComment"))
        .and_then(Value::as_array)
        .and_then(|tokens| {
            if tokens.len() != 2 {
                return None;
            }
            let open = tokens[0].as_str()?;
            let close = tokens[1].as_str()?;
            (valid_comment_token(open) && valid_comment_token(close))
                .then(|| (open.to_string(), close.to_string()))
        });
    let brackets = parse_brackets(root.get("brackets"));
    let auto_closing_pairs = parse_auto_closing_pairs(root.get("autoClosingPairs"), MAX_AUTO_PAIRS);
    let surrounding_pairs = parse_character_pairs(root.get("surroundingPairs"), MAX_AUTO_PAIRS);
    Some(LanguageConfigurationContribution {
        line_comment,
        block_comment,
        brackets,
        auto_closing_pairs,
        surrounding_pairs,
    })
}

fn valid_comment_token(token: &str) -> bool {
    !token.trim().is_empty()
        && !token.contains(['\n', '\r'])
        && token.chars().count() <= MAX_COMMENT_TOKEN_CHARS
}

fn parse_brackets(value: Option<&Value>) -> Vec<(char, char)> {
    let mut out = Vec::new();
    let Some(items) = value.and_then(Value::as_array) else {
        return out;
    };
    for item in items {
        let Some(pair) = item.as_array() else {
            continue;
        };
        if pair.len() != 2 {
            continue;
        }
        let (Some(open), Some(close)) = (
            pair[0].as_str().and_then(single_char),
            pair[1].as_str().and_then(single_char),
        ) else {
            continue;
        };
        if open == close
            || out.iter().any(|(candidate_open, candidate_close)| {
                *candidate_open == open || *candidate_close == close
            })
        {
            continue;
        }
        out.push((open, close));
        if out.len() >= MAX_BRACKET_PAIRS {
            break;
        }
    }
    out
}

fn parse_auto_closing_pairs(value: Option<&Value>, limit: usize) -> Vec<AutoClosingPair> {
    let mut out = Vec::new();
    let Some(items) = value.and_then(Value::as_array) else {
        return out;
    };
    for item in items {
        let Some((open, close)) = parse_character_pair(item) else {
            continue;
        };
        if out
            .iter()
            .any(|candidate: &AutoClosingPair| candidate.open == open)
        {
            continue;
        }
        let mut conditions = AutoClosingConditions::default();
        if let Some(labels) = item
            .as_object()
            .and_then(|object| object.get("notIn"))
            .and_then(Value::as_array)
        {
            for label in labels {
                match label.as_str() {
                    Some("string") => conditions.not_in_string = true,
                    Some("comment") => conditions.not_in_comment = true,
                    Some("regex") => conditions.not_in_regex = true,
                    _ => {}
                }
            }
        }
        out.push(AutoClosingPair {
            open,
            close,
            conditions,
        });
        if out.len() >= limit {
            break;
        }
    }
    out
}

fn parse_character_pairs(value: Option<&Value>, limit: usize) -> Vec<(char, char)> {
    let mut out = Vec::new();
    let Some(items) = value.and_then(Value::as_array) else {
        return out;
    };
    for item in items {
        let Some((open, close)) = parse_character_pair(item) else {
            continue;
        };
        if out
            .iter()
            .any(|(candidate_open, _)| *candidate_open == open)
        {
            continue;
        }
        out.push((open, close));
        if out.len() >= limit {
            break;
        }
    }
    out
}

fn parse_character_pair(item: &Value) -> Option<(char, char)> {
    if let Some(array) = item.as_array() {
        if array.len() != 2 {
            return None;
        }
        Some((
            array[0].as_str().and_then(single_char)?,
            array[1].as_str().and_then(single_char)?,
        ))
    } else if let Some(object) = item.as_object() {
        Some((
            object
                .get("open")
                .and_then(Value::as_str)
                .and_then(single_char)?,
            object
                .get("close")
                .and_then(Value::as_str)
                .and_then(single_char)?,
        ))
    } else {
        None
    }
}

fn single_char(value: &str) -> Option<char> {
    let mut chars = value.trim().chars();
    let ch = chars.next()?;
    chars.next().is_none().then_some(ch)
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
    fn parses_comments_and_single_char_brackets_and_ignores_other_fields() {
        let config = parse_language_configuration(
            r##"{
              "comments": { "lineComment": ";;", "blockComment": ["#|", "|#"] },
              "brackets": [["(", ")"], ["[", "]"], ["<", ">"], ["<", ">"], ["<<", ">>"]],
              "autoClosingPairs": [
                {"open": "(", "close": ")", "notIn": ["string", "comment", "regex", "unknown", 1]},
                {"open": "{", "close": "}"},
                {"open": "(", "close": ")"},
                ["<", ">"],
                ["<<", ">>"],
                {"open": 1, "close": ")"}
              ],
              "surroundingPairs": [["(", ")"], {"open": "[", "close": "]"}]
            }"##,
        )
        .expect("valid config");
        assert_eq!(config.line_comment.as_deref(), Some(";;"));
        assert_eq!(
            config.block_comment,
            Some(("#|".to_string(), "|#".to_string()))
        );
        assert_eq!(config.brackets, vec![('(', ')'), ('[', ']'), ('<', '>')]);
        assert_eq!(
            config.auto_closing_pairs,
            vec![
                AutoClosingPair {
                    open: '(',
                    close: ')',
                    conditions: AutoClosingConditions {
                        not_in_string: true,
                        not_in_comment: true,
                        not_in_regex: true,
                    },
                },
                AutoClosingPair::unconditional('{', '}'),
                AutoClosingPair::unconditional('<', '>'),
            ]
        );
        assert_eq!(config.surrounding_pairs, vec![('(', ')'), ('[', ']')]);

        let spaced = parse_language_configuration(r#"{"comments":{"lineComment":"// "}}"#).unwrap();
        assert_eq!(spaced.line_comment.as_deref(), Some("// "));
        assert_eq!(spaced.block_comment, None);
        assert!(spaced.brackets.is_empty());

        let empty = parse_language_configuration(r#"{"brackets":[["(",")"]]}"#).unwrap();
        assert_eq!(empty.line_comment, None);
        assert_eq!(empty.block_comment, None);
        assert_eq!(empty.brackets, vec![('(', ')')]);
        assert!(empty.auto_closing_pairs.is_empty());
        assert!(empty.surrounding_pairs.is_empty());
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
        let too_long = "x".repeat(MAX_COMMENT_TOKEN_CHARS + 1);
        let json = serde_json::json!({"comments": {"lineComment": too_long}}).to_string();
        assert_eq!(
            parse_language_configuration(&json).unwrap().line_comment,
            None
        );

        for bad_comment in [
            r#"{"comments":{"blockComment":"/* */"}}"#,
            r#"{"comments":{"blockComment":["/*"]}}"#,
            r#"{"comments":{"blockComment":["/*","*/","extra"]}}"#,
            r#"{"comments":{"blockComment":["  ","*/"]}}"#,
            r#"{"comments":{"blockComment":["/*\n","*/"]}}"#,
        ] {
            assert_eq!(
                parse_language_configuration(bad_comment)
                    .unwrap()
                    .block_comment,
                None,
                "{bad_comment}"
            );
        }
        let long_block = serde_json::json!({
            "comments": {"blockComment": ["/*", "x".repeat(MAX_COMMENT_TOKEN_CHARS + 1) + "*/"]}
        })
        .to_string();
        assert_eq!(
            parse_language_configuration(&long_block)
                .unwrap()
                .block_comment,
            None
        );

        let bad_brackets = parse_language_configuration(
            r#"{"brackets":[
              ["(", ")"], ["(", ")"], ["[", "]"], ["[", "{"],
              ["<<", ">>"], ["{", ""], ["x"], ["a", "b"], [1, 2]
            ]}"#,
        )
        .unwrap();
        assert_eq!(
            bad_brackets.brackets,
            vec![('(', ')'), ('[', ']'), ('a', 'b')]
        );

        let bad_pairs = parse_language_configuration(
            r#"{
              "autoClosingPairs": [
                {"open": "(", "close": ")"},
                {"open": "(", "close": "]"},
                {"open": "<<", "close": ">>"},
                ["[", "]"],
                {"open": "{", "close": ""},
                "x",
                [1, 2]
              ],
              "surroundingPairs": [["<", ">"], {"open": "<", "close": ">"}, {"open": "x"}]
            }"#,
        )
        .unwrap();
        assert_eq!(
            bad_pairs.auto_closing_pairs,
            vec![
                AutoClosingPair::unconditional('(', ')'),
                AutoClosingPair::unconditional('[', ']'),
            ]
        );
        assert_eq!(bad_pairs.surrounding_pairs, vec![('<', '>')]);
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
