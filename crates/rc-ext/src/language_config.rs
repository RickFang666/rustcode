//! Parsing for the safe subset of `contributes.languages.configuration` files.
//!
//! The editor currently consumes `comments`, single- or multi-character
//! `brackets`, `autoClosingPairs`, `surroundingPairs`, `wordPattern`,
//! `indentationRules` and `onEnterRules`. Other fields accepted by VS Code are
//! ignored without rejecting the file.

use std::path::Path;

use regex::Regex;
use serde_json::Value;

/// Maximum language-configuration JSON size accepted from an extension.
pub const MAX_LANGUAGE_CONFIGURATION_FILE_BYTES: u64 = 256 * 1024;
/// Maximum comment-token length in Unicode scalar values.
pub const MAX_COMMENT_TOKEN_CHARS: usize = 16;
/// Maximum bracket pairs retained from one configuration.
pub const MAX_BRACKET_PAIRS: usize = 32;
/// Maximum auto-closing or surrounding pairs retained from one configuration.
pub const MAX_AUTO_PAIRS: usize = 64;
/// Maximum `beforeText` regex pattern length in Unicode scalar values.
pub const MAX_BEFORE_TEXT_PATTERN_CHARS: usize = 1_024;
/// Maximum characters in one auto-closing, bracket or surrounding-pair token.
pub const MAX_AUTO_PAIR_TOKEN_CHARS: usize = 16;
/// Maximum `onEnterRules` entries retained from one configuration.
pub const MAX_ON_ENTER_RULES: usize = 64;
/// Maximum `onEnterRules[].action.appendText` length in Unicode scalar values.
pub const MAX_ENTER_APPEND_CHARS: usize = 256;
/// Maximum supported `removeText` value in characters.
pub const MAX_ENTER_REMOVE_CHARS: usize = 1_024;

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

/// Validated configuration regex (Rust `regex` syntax).
///
/// The original pattern/flags are retained for diagnostics/equality while the
/// compiled regex makes reuse allocation-free after loading.
#[derive(Debug, Clone)]
pub struct RegexPattern {
    pattern: String,
    flags: String,
    regex: Regex,
}

/// Backwards-compatible name for the regex type originally introduced for
/// `autoClosingPairs[].beforeText`.
pub type BeforeTextPattern = RegexPattern;

impl PartialEq for RegexPattern {
    fn eq(&self, other: &Self) -> bool {
        self.pattern == other.pattern && self.flags == other.flags
    }
}

impl Eq for RegexPattern {}

impl RegexPattern {
    /// Compile a pattern with VS Code-style flags. `i`/`m`/`s` map to Rust
    /// inline flags, `u` is Rust's Unicode default and `g` is a no-op for a
    /// stateless boolean test. Unsupported, duplicate or invalid flags return
    /// `None` so the caller can skip that pair.
    pub fn new(pattern: &str, flags: &str) -> Option<Self> {
        if pattern.chars().count() > MAX_BEFORE_TEXT_PATTERN_CHARS {
            return None;
        }
        let mut seen = 0u8;
        let mut inline = String::new();
        for flag in flags.chars() {
            let bit = match flag {
                'i' => 1,
                'm' => 2,
                's' => 4,
                'u' => 8,
                'g' => 16,
                _ => return None,
            };
            if seen & bit != 0 {
                return None;
            }
            seen |= bit;
            if matches!(flag, 'i' | 'm' | 's') {
                inline.push(flag);
            }
        }
        let regex_source = if inline.is_empty() {
            pattern.to_string()
        } else {
            format!("(?{inline}){pattern}")
        };
        let regex = Regex::new(&regex_source).ok()?;
        Some(Self {
            pattern: pattern.to_string(),
            flags: flags.to_string(),
            regex,
        })
    }

    pub fn pattern(&self) -> &str {
        &self.pattern
    }

    pub fn flags(&self) -> &str {
        &self.flags
    }

    pub fn is_match(&self, text: &str) -> bool {
        self.regex.is_match(text)
    }

    /// Compiled regex for consumers that need match ranges (for example
    /// language-defined word boundaries).
    pub fn regex(&self) -> &Regex {
        &self.regex
    }
}

/// A configured opening/closing token pair (`brackets` or `surroundingPairs`).
///
/// Both sides are retained as strings so multi-character pairs such as `${`/`}`
/// and `<!--`/`-->` can participate in bracket matching and surround editing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CharacterPair {
    pub open: String,
    pub close: String,
}

impl CharacterPair {
    pub fn new(open: impl Into<String>, close: impl Into<String>) -> Self {
        Self {
            open: open.into(),
            close: close.into(),
        }
    }

    pub fn open_char(&self) -> Option<char> {
        let mut chars = self.open.chars();
        let ch = chars.next()?;
        chars.next().is_none().then_some(ch)
    }

    pub fn close_char(&self) -> Option<char> {
        let mut chars = self.close.chars();
        let ch = chars.next()?;
        chars.next().is_none().then_some(ch)
    }
}

/// One `autoClosingPairs` entry (single- or multi-character) and its typing conditions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoClosingPair {
    pub open: String,
    pub close: String,
    pub conditions: AutoClosingConditions,
    pub before_text: Option<RegexPattern>,
}

impl AutoClosingPair {
    pub fn unconditional(open: impl Into<String>, close: impl Into<String>) -> Self {
        Self {
            open: open.into(),
            close: close.into(),
            conditions: AutoClosingConditions {
                not_in_string: false,
                not_in_comment: false,
                not_in_regex: false,
            },
            before_text: None,
        }
    }
}

/// Action performed when inserting a newline, matching VS Code `IndentAction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndentAction {
    None,
    Indent,
    IndentOutdent,
    Outdent,
}

/// Resolved action for one `onEnterRules` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnterAction {
    pub indent_action: IndentAction,
    pub append_text: Option<String>,
    pub remove_text: usize,
}

/// One conditional rule evaluated before default bracket/indentation behavior.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnEnterRule {
    pub before_text: RegexPattern,
    pub after_text: Option<RegexPattern>,
    pub previous_line_text: Option<RegexPattern>,
    pub action: EnterAction,
}

/// Language-specific indentation patterns used when editing lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndentationRules {
    pub increase_indent_pattern: RegexPattern,
    pub decrease_indent_pattern: RegexPattern,
    pub indent_next_line_pattern: Option<RegexPattern>,
    pub un_indented_line_pattern: Option<RegexPattern>,
}

/// Tracks which top-level VS Code configuration fields were explicitly
/// present in a parsed contribution. A field is overlaid as a unit when it is
/// present, matching `combineLanguageConfigurations` in VS Code rather than
/// merging individual pairs or regex properties.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct SpecifiedLanguageFields(u8);

impl SpecifiedLanguageFields {
    const COMMENTS: u8 = 1 << 0;
    const BRACKETS: u8 = 1 << 1;
    const AUTO_CLOSING_PAIRS: u8 = 1 << 2;
    const SURROUNDING_PAIRS: u8 = 1 << 3;
    const WORD_PATTERN: u8 = 1 << 4;
    const INDENTATION_RULES: u8 = 1 << 5;
    const ON_ENTER_RULES: u8 = 1 << 6;

    fn contains(self, field: u8) -> bool {
        self.0 & field != 0
    }

    fn insert(&mut self, field: u8) {
        self.0 |= field;
    }
}

/// Top-level fields that may be provided by a language configuration.
///
/// Consumers use [`LanguageConfigurationContribution::provides`] to distinguish
/// an absent field (use the consumer fallback) from an explicitly supplied
/// empty collection (suppress the fallback), matching VS Code's truthy-array
/// replacement behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LanguageConfigurationField {
    Comments,
    Brackets,
    AutoClosingPairs,
    SurroundingPairs,
    WordPattern,
    IndentationRules,
    OnEnterRules,
}

/// The subset of a language configuration consumed by the workbench.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageConfigurationContribution {
    /// `comments.lineComment`, copied verbatim (including intentional spacing).
    pub line_comment: Option<String>,
    /// `comments.blockComment` as an `(open, close)` token pair.
    pub block_comment: Option<(String, String)>,
    /// `brackets` pairs (up to 16 chars per token) used for matching and
    /// navigation, including multi-character tokens such as `${`/`}`.
    pub brackets: Vec<CharacterPair>,
    /// `autoClosingPairs` (up to 16 chars per token) used for typing open/close pairs.
    pub auto_closing_pairs: Vec<AutoClosingPair>,
    /// `surroundingPairs` (up to 16 chars per token; an empty close is
    /// allowed for prefix-only pairs such as `["$", ""]`) used for selection wrapping.
    pub surrounding_pairs: Vec<CharacterPair>,
    /// Optional language-defined word regex (`wordPattern`).
    pub word_pattern: Option<RegexPattern>,
    /// Optional pattern-driven indentation rules.
    pub indentation_rules: Option<IndentationRules>,
    /// Ordered `onEnterRules` (up to `MAX_ON_ENTER_RULES`).
    pub on_enter_rules: Vec<OnEnterRule>,
    /// Presence bits are intentionally private: callers consume the resolved
    /// value through [`merge_language_configurations`] instead of guessing
    /// whether an empty vector means "absent" or "explicitly cleared".
    specified: SpecifiedLanguageFields,
}

impl LanguageConfigurationContribution {
    fn with_specified_fields(mut self, specified: SpecifiedLanguageFields) -> Self {
        self.specified = specified;
        self
    }

    /// Whether this configuration (or any base it was merged with) supplied
    /// the given top-level field. An explicitly supplied empty list still
    /// reports `true`.
    pub fn provides(&self, field: LanguageConfigurationField) -> bool {
        let bit = match field {
            LanguageConfigurationField::Comments => SpecifiedLanguageFields::COMMENTS,
            LanguageConfigurationField::Brackets => SpecifiedLanguageFields::BRACKETS,
            LanguageConfigurationField::AutoClosingPairs => {
                SpecifiedLanguageFields::AUTO_CLOSING_PAIRS
            }
            LanguageConfigurationField::SurroundingPairs => {
                SpecifiedLanguageFields::SURROUNDING_PAIRS
            }
            LanguageConfigurationField::WordPattern => SpecifiedLanguageFields::WORD_PATTERN,
            LanguageConfigurationField::IndentationRules => {
                SpecifiedLanguageFields::INDENTATION_RULES
            }
            LanguageConfigurationField::OnEnterRules => SpecifiedLanguageFields::ON_ENTER_RULES,
        };
        self.specified.contains(bit)
    }
}

/// Overlay an extension configuration on a built-in/base configuration using
/// VS Code's top-level field replacement semantics.
///
/// `comments` is replaced as one unit (so an extension that only supplies
/// `lineComment` also clears a built-in `blockComment`), and each pair/regex
/// collection is replaced when its field is present. Fields absent from the
/// overlay retain the base value. Explicit empty arrays are therefore able to
/// clear built-in pairs.
pub fn merge_language_configurations(
    base: &LanguageConfigurationContribution,
    overlay: &LanguageConfigurationContribution,
) -> LanguageConfigurationContribution {
    let mut merged = base.clone();
    if overlay
        .specified
        .contains(SpecifiedLanguageFields::COMMENTS)
    {
        merged.line_comment = overlay.line_comment.clone();
        merged.block_comment = overlay.block_comment.clone();
    }
    if overlay
        .specified
        .contains(SpecifiedLanguageFields::BRACKETS)
    {
        merged.brackets = overlay.brackets.clone();
    }
    if overlay
        .specified
        .contains(SpecifiedLanguageFields::AUTO_CLOSING_PAIRS)
    {
        merged.auto_closing_pairs = overlay.auto_closing_pairs.clone();
    }
    if overlay
        .specified
        .contains(SpecifiedLanguageFields::SURROUNDING_PAIRS)
    {
        merged.surrounding_pairs = overlay.surrounding_pairs.clone();
    }
    if overlay
        .specified
        .contains(SpecifiedLanguageFields::WORD_PATTERN)
    {
        merged.word_pattern = overlay.word_pattern.clone();
    }
    if overlay
        .specified
        .contains(SpecifiedLanguageFields::INDENTATION_RULES)
    {
        merged.indentation_rules = overlay.indentation_rules.clone();
    }
    if overlay
        .specified
        .contains(SpecifiedLanguageFields::ON_ENTER_RULES)
    {
        merged.on_enter_rules = overlay.on_enter_rules.clone();
    }
    merged.specified.0 |= overlay.specified.0;
    merged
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
    let brackets_value = root.get("brackets");
    let auto_closing_value = root.get("autoClosingPairs");
    let surrounding_value = root.get("surroundingPairs");
    let on_enter_value = root.get("onEnterRules");
    let brackets = parse_brackets(brackets_value);
    let auto_closing_pairs = parse_auto_closing_pairs(auto_closing_value, MAX_AUTO_PAIRS);
    let surrounding_pairs = parse_character_pairs(surrounding_value, MAX_AUTO_PAIRS);
    let word_pattern = root.get("wordPattern").and_then(parse_regex_pattern);
    let indentation_rules = parse_indentation_rules(root.get("indentationRules"));
    let on_enter_rules = parse_on_enter_rules(on_enter_value);

    let mut specified = SpecifiedLanguageFields::default();
    if comments.is_some() {
        specified.insert(SpecifiedLanguageFields::COMMENTS);
    }
    if brackets_value.is_some_and(Value::is_array) {
        specified.insert(SpecifiedLanguageFields::BRACKETS);
    }
    if auto_closing_value.is_some_and(Value::is_array) {
        specified.insert(SpecifiedLanguageFields::AUTO_CLOSING_PAIRS);
    }
    if surrounding_value.is_some_and(Value::is_array) {
        specified.insert(SpecifiedLanguageFields::SURROUNDING_PAIRS);
    }
    if word_pattern.is_some() {
        specified.insert(SpecifiedLanguageFields::WORD_PATTERN);
    }
    if indentation_rules.is_some() {
        specified.insert(SpecifiedLanguageFields::INDENTATION_RULES);
    }
    if on_enter_value.is_some_and(Value::is_array) {
        specified.insert(SpecifiedLanguageFields::ON_ENTER_RULES);
    }

    Some(
        LanguageConfigurationContribution {
            line_comment,
            block_comment,
            brackets,
            auto_closing_pairs,
            surrounding_pairs,
            word_pattern,
            indentation_rules,
            on_enter_rules,
            specified: SpecifiedLanguageFields::default(),
        }
        .with_specified_fields(specified),
    )
}

fn valid_comment_token(token: &str) -> bool {
    !token.trim().is_empty()
        && !token.contains(['\n', '\r'])
        && token.chars().count() <= MAX_COMMENT_TOKEN_CHARS
}

fn parse_brackets(value: Option<&Value>) -> Vec<CharacterPair> {
    let mut out = Vec::new();
    let Some(items) = value.and_then(Value::as_array) else {
        return out;
    };
    for item in items {
        let Some((open, close)) = parse_character_token_pair(item, false) else {
            continue;
        };
        // A pair token must be unique as an opening token and cannot collide
        // with either side of another pair. Self-pairs (`open == close`) are
        // accepted while unique. Multiple openings may still share one closing
        // token (JS uses both `${` and `{` closing with `}`).
        if out.iter().any(|candidate: &CharacterPair| {
            candidate.open == open || candidate.close == open || candidate.open == close
        }) {
            continue;
        }
        out.push(CharacterPair::new(open, close));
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
        let Some((open, close)) = parse_auto_closing_token_pair(item) else {
            continue;
        };
        if out
            .iter()
            .any(|candidate: &AutoClosingPair| candidate.open == open)
        {
            continue;
        }
        let object = item.as_object();
        let mut conditions = AutoClosingConditions::default();
        if let Some(raw_not_in) = object.and_then(|object| object.get("notIn")) {
            let Some(labels) = raw_not_in.as_array() else {
                continue;
            };
            let mut valid_labels = true;
            for label in labels {
                let Some(label) = label.as_str() else {
                    valid_labels = false;
                    break;
                };
                match label {
                    "string" => conditions.not_in_string = true,
                    "comment" => conditions.not_in_comment = true,
                    "regex" => conditions.not_in_regex = true,
                    _ => {}
                }
            }
            if !valid_labels {
                continue;
            }
        }
        let before_text = match object.and_then(|object| object.get("beforeText")) {
            None => None,
            Some(value) => match parse_regex_pattern(value) {
                Some(pattern) => Some(pattern),
                // VS Code drops the whole entry when beforeText cannot be compiled.
                None => continue,
            },
        };
        out.push(AutoClosingPair {
            open,
            close,
            conditions,
            before_text,
        });
        if out.len() >= limit {
            break;
        }
    }
    out
}

fn parse_auto_closing_token_pair(item: &Value) -> Option<(String, String)> {
    if let Some(array) = item.as_array() {
        if array.len() != 2 {
            return None;
        }
        Some((
            array[0].as_str().and_then(auto_closing_token)?,
            array[1].as_str().and_then(auto_closing_token)?,
        ))
    } else if let Some(object) = item.as_object() {
        Some((
            object
                .get("open")
                .and_then(Value::as_str)
                .and_then(auto_closing_token)?,
            object
                .get("close")
                .and_then(Value::as_str)
                .and_then(auto_closing_token)?,
        ))
    } else {
        None
    }
}

fn auto_closing_token(value: &str) -> Option<String> {
    (!value.is_empty()
        && !value.contains(['\n', '\r'])
        && value.chars().count() <= MAX_AUTO_PAIR_TOKEN_CHARS)
        .then(|| value.to_string())
}

fn parse_regex_pattern(value: &Value) -> Option<RegexPattern> {
    match value {
        Value::String(pattern) => RegexPattern::new(pattern, ""),
        Value::Object(object) => {
            let pattern = object.get("pattern")?.as_str()?;
            let flags = match object.get("flags") {
                None => "",
                Some(Value::String(flags)) => flags.as_str(),
                Some(_) => return None,
            };
            RegexPattern::new(pattern, flags)
        }
        _ => None,
    }
}

fn parse_indentation_rules(value: Option<&Value>) -> Option<IndentationRules> {
    let object = value?.as_object()?;
    let increase_indent_pattern = parse_regex_pattern(object.get("increaseIndentPattern")?)?;
    let decrease_indent_pattern = parse_regex_pattern(object.get("decreaseIndentPattern")?)?;
    let indent_next_line_pattern = object
        .get("indentNextLinePattern")
        .and_then(parse_regex_pattern);
    let un_indented_line_pattern = object
        .get("unIndentedLinePattern")
        .and_then(parse_regex_pattern);
    Some(IndentationRules {
        increase_indent_pattern,
        decrease_indent_pattern,
        indent_next_line_pattern,
        un_indented_line_pattern,
    })
}

fn parse_on_enter_rules(value: Option<&Value>) -> Vec<OnEnterRule> {
    let mut out = Vec::new();
    let Some(items) = value.and_then(Value::as_array) else {
        return out;
    };
    for item in items {
        if out.len() >= MAX_ON_ENTER_RULES {
            break;
        }
        let Some(object) = item.as_object() else {
            continue;
        };
        let Some(action_object) = object.get("action").and_then(Value::as_object) else {
            continue;
        };
        let Some(indent_action) = action_object
            .get("indent")
            .and_then(Value::as_str)
            .and_then(|indent| match indent {
                "none" => Some(IndentAction::None),
                "indent" => Some(IndentAction::Indent),
                "indentOutdent" => Some(IndentAction::IndentOutdent),
                "outdent" => Some(IndentAction::Outdent),
                _ => None,
            })
        else {
            continue;
        };
        let Some(before_text) = object.get("beforeText").and_then(parse_regex_pattern) else {
            continue;
        };
        let after_text = object.get("afterText").and_then(parse_regex_pattern);
        let previous_line_text = object.get("previousLineText").and_then(parse_regex_pattern);
        let append_text = match action_object.get("appendText") {
            Some(Value::String(text))
                if !text.is_empty() && text.chars().count() <= MAX_ENTER_APPEND_CHARS =>
            {
                Some(text.clone())
            }
            _ => None,
        };
        let remove_text = action_object
            .get("removeText")
            .and_then(Value::as_u64)
            .map(|amount| (amount as usize).min(MAX_ENTER_REMOVE_CHARS))
            .unwrap_or(0);
        out.push(OnEnterRule {
            before_text,
            after_text,
            previous_line_text,
            action: EnterAction {
                indent_action,
                append_text,
                remove_text,
            },
        });
    }
    out
}

fn parse_character_pairs(value: Option<&Value>, limit: usize) -> Vec<CharacterPair> {
    let mut out = Vec::new();
    let Some(items) = value.and_then(Value::as_array) else {
        return out;
    };
    for item in items {
        // An empty close is valid for surrounding pairs such as JS ["$", ""].
        let Some((open, close)) = parse_character_token_pair(item, true) else {
            continue;
        };
        if out
            .iter()
            .any(|candidate: &CharacterPair| candidate.open == open)
        {
            continue;
        }
        out.push(CharacterPair::new(open, close));
        if out.len() >= limit {
            break;
        }
    }
    out
}

fn parse_character_token_pair(item: &Value, allow_empty_close: bool) -> Option<(String, String)> {
    let (open, close) = if let Some(array) = item.as_array() {
        if array.len() != 2 {
            return None;
        }
        (array[0].as_str()?, array[1].as_str()?)
    } else {
        let object = item.as_object()?;
        (
            object.get("open")?.as_str()?,
            object.get("close")?.as_str()?,
        )
    };
    Some((
        character_pair_token(open, false)?,
        character_pair_token(close, allow_empty_close)?,
    ))
}

fn character_pair_token(value: &str, allow_empty: bool) -> Option<String> {
    if value.is_empty() {
        return allow_empty.then(String::new);
    }
    (!value.contains(['\n', '\r']) && value.chars().count() <= MAX_AUTO_PAIR_TOKEN_CHARS)
        .then(|| value.to_string())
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
    fn merge_replaces_present_top_level_fields_and_preserves_absent_fields() {
        let base = parse_language_configuration(
            r##"{
              "comments": {"lineComment": "//", "blockComment": ["/*", "*/"]},
              "brackets": [["{", "}"], ["[", "]"]],
              "autoClosingPairs": [["{", "}"], ["\"", "\""]],
              "surroundingPairs": [["{", "}"]],
              "wordPattern": "[A-Za-z_]+",
              "indentationRules": {
                "increaseIndentPattern": "\\{$",
                "decreaseIndentPattern": "^\\}"
              },
              "onEnterRules": [
                {"beforeText": "^//", "action": {"indent": "none", "appendText": "// "}}
              ]
            }"##,
        )
        .unwrap();
        let partial =
            parse_language_configuration(r#"{"autoClosingPairs": [["(", ")"]]}"#).unwrap();
        let merged = merge_language_configurations(&base, &partial);
        assert_eq!(merged.line_comment.as_deref(), Some("//"));
        assert_eq!(
            merged.block_comment,
            Some(("/*".to_string(), "*/".to_string()))
        );
        assert_eq!(merged.brackets, base.brackets);
        assert_eq!(merged.auto_closing_pairs, partial.auto_closing_pairs);
        assert_eq!(merged.surrounding_pairs, base.surrounding_pairs);
        assert_eq!(merged.word_pattern, base.word_pattern);
        assert_eq!(merged.indentation_rules, base.indentation_rules);
        assert_eq!(merged.on_enter_rules, base.on_enter_rules);
        assert!(merged.provides(LanguageConfigurationField::AutoClosingPairs));
        assert!(merged.provides(LanguageConfigurationField::IndentationRules));
    }

    #[test]
    fn field_presence_distinguishes_absent_from_explicit_empty_collections() {
        let absent = parse_language_configuration("{}").unwrap();
        assert!(!absent.provides(LanguageConfigurationField::Comments));
        assert!(!absent.provides(LanguageConfigurationField::Brackets));
        assert!(!absent.provides(LanguageConfigurationField::AutoClosingPairs));
        assert!(!absent.provides(LanguageConfigurationField::SurroundingPairs));
        assert!(!absent.provides(LanguageConfigurationField::OnEnterRules));

        let explicit = parse_language_configuration(
            r#"{"brackets": [], "autoClosingPairs": [], "surroundingPairs": [], "onEnterRules": []}"#,
        )
        .unwrap();
        assert!(explicit.provides(LanguageConfigurationField::Brackets));
        assert!(explicit.provides(LanguageConfigurationField::AutoClosingPairs));
        assert!(explicit.provides(LanguageConfigurationField::SurroundingPairs));
        assert!(explicit.provides(LanguageConfigurationField::OnEnterRules));
        assert!(explicit.brackets.is_empty());
        assert!(explicit.auto_closing_pairs.is_empty());
        assert!(explicit.surrounding_pairs.is_empty());
        assert!(explicit.on_enter_rules.is_empty());
    }

    #[test]
    fn merge_treats_comments_as_one_field_and_allows_explicit_empty_collections() {
        let base = parse_language_configuration(
            r##"{
              "comments": {"lineComment": "//", "blockComment": ["/*", "*/"]},
              "brackets": [["{", "}"]],
              "autoClosingPairs": [["{", "}"]],
              "surroundingPairs": [["{", "}"]],
              "wordPattern": "[A-Za-z_]+",
              "indentationRules": {
                "increaseIndentPattern": "\\{$",
                "decreaseIndentPattern": "^\\}"
              },
              "onEnterRules": [
                {"beforeText": "^//", "action": {"indent": "none", "appendText": "// "}}
              ]
            }"##,
        )
        .unwrap();
        let cleared = parse_language_configuration(
            r#"{
              "comments": {"lineComment": ";;"},
              "brackets": [],
              "autoClosingPairs": [],
              "surroundingPairs": [],
              "onEnterRules": [],
              "wordPattern": "[unclosed",
              "indentationRules": {"increaseIndentPattern": "[unclosed"}
            }"#,
        )
        .unwrap();
        let merged = merge_language_configurations(&base, &cleared);
        // VS Code replaces `comments` as one object, so a partial comments
        // object cannot retain the built-in block-comment tokens.
        assert_eq!(merged.line_comment.as_deref(), Some(";;"));
        assert!(merged.block_comment.is_none());
        assert!(merged.brackets.is_empty());
        assert!(merged.auto_closing_pairs.is_empty());
        assert!(merged.surrounding_pairs.is_empty());
        assert!(merged.on_enter_rules.is_empty());
        // Malformed regex fields were not accepted as contributions and must
        // not erase a valid base configuration.
        assert_eq!(merged.word_pattern, base.word_pattern);
        assert_eq!(merged.indentation_rules, base.indentation_rules);
    }

    #[test]
    fn empty_override_preserves_all_base_fields() {
        let base = parse_language_configuration(r#"{"comments":{"blockComment":["<!--","-->"]}}"#)
            .unwrap();
        let empty = parse_language_configuration("{}").unwrap();
        let merged = merge_language_configurations(&base, &empty);
        assert_eq!(merged.block_comment, base.block_comment);
        assert_eq!(merged.brackets, base.brackets);
        assert_eq!(merged.auto_closing_pairs, base.auto_closing_pairs);
    }

    #[test]
    fn parses_comments_and_character_pairs_and_ignores_other_fields() {
        let config = parse_language_configuration(
            r##"{
              "comments": { "lineComment": ";;", "blockComment": ["#|", "|#"] },
              "brackets": [["(", ")"], ["[", "]"], ["<", ">"], ["<", ">"], ["<<", ">>"]],
              "autoClosingPairs": [
                {"open": "(", "close": ")", "notIn": ["string", "comment", "regex", "unknown"], "beforeText": "^\\s*\\{$"},
                {"open": "{", "close": "}", "beforeText": {"pattern": "^\\s*if\\s+\\{$", "flags": "i"}},
                {"open": "(", "close": ")"},
                ["<", ">"],
                ["<<", ">>"],
                ["/*", "*/"],
                {"open": 1, "close": ")"}
              ],
              "surroundingPairs": [["(", ")"], {"open": "[", "close": "]"}, ["${", "}"], ["$", ""]],
              "wordPattern": {"pattern": "^[a-z_][a-z0-9_]*$", "flags": "i"}
            }"##,
        )
        .expect("valid config");
        assert_eq!(config.line_comment.as_deref(), Some(";;"));
        assert_eq!(
            config.block_comment,
            Some(("#|".to_string(), "|#".to_string()))
        );
        assert_eq!(
            config.brackets,
            vec![
                CharacterPair::new("(", ")"),
                CharacterPair::new("[", "]"),
                CharacterPair::new("<", ">"),
                CharacterPair::new("<<", ">>"),
            ]
        );
        assert_eq!(
            config.auto_closing_pairs,
            vec![
                AutoClosingPair {
                    open: "(".to_string(),
                    close: ")".to_string(),
                    conditions: AutoClosingConditions {
                        not_in_string: true,
                        not_in_comment: true,
                        not_in_regex: true,
                    },
                    before_text: Some(RegexPattern::new("^\\s*\\{$", "").unwrap()),
                },
                AutoClosingPair {
                    open: "{".to_string(),
                    close: "}".to_string(),
                    conditions: AutoClosingConditions::default(),
                    before_text: Some(RegexPattern::new("^\\s*if\\s+\\{$", "i").unwrap()),
                },
                AutoClosingPair::unconditional("<", ">"),
                AutoClosingPair::unconditional("<<", ">>"),
                AutoClosingPair::unconditional("/*", "*/"),
            ]
        );
        let condition = config.auto_closing_pairs[0].before_text.as_ref().unwrap();
        assert_eq!(condition.pattern(), "^\\s*\\{$");
        assert_eq!(condition.flags(), "");
        assert!(condition.is_match("    {"));
        assert!(!condition.is_match("    let {"));
        let flagged = config.auto_closing_pairs[1].before_text.as_ref().unwrap();
        assert!(flagged.is_match("  IF {"));
        assert_eq!(
            config.surrounding_pairs,
            vec![
                CharacterPair::new("(", ")"),
                CharacterPair::new("[", "]"),
                CharacterPair::new("${", "}"),
                CharacterPair::new("$", ""),
            ]
        );
        let word_pattern = config.word_pattern.as_ref().expect("wordPattern");
        assert_eq!(word_pattern.pattern(), "^[a-z_][a-z0-9_]*$");
        assert_eq!(word_pattern.flags(), "i");
        assert!(word_pattern.is_match("Foo_1"));
        assert!(!word_pattern.is_match("foo-bar"));

        let spaced = parse_language_configuration(r#"{"comments":{"lineComment":"// "}}"#).unwrap();
        assert_eq!(spaced.line_comment.as_deref(), Some("// "));
        assert_eq!(spaced.block_comment, None);
        assert!(spaced.brackets.is_empty());

        let empty = parse_language_configuration(r#"{"brackets":[["(",")"]]}"#).unwrap();
        assert_eq!(empty.line_comment, None);
        assert_eq!(empty.block_comment, None);
        assert_eq!(empty.brackets, vec![CharacterPair::new("(", ")")]);
        assert!(empty.auto_closing_pairs.is_empty());
        assert!(empty.surrounding_pairs.is_empty());
    }

    #[test]
    fn allows_unique_self_pair_brackets_and_rejects_collisions() {
        let parsed = parse_language_configuration(
            r#"{"brackets":[
              ["|", "|"], ["\"", "\""], ["|", "x"], ["x", "|"],
              ["(", ")"], ["|", "|"], ["(", "x"],
              ["::", "::"], ["::", "::"], ["<", ">"], ["<", "<>"]
            ]}"#,
        )
        .unwrap();
        assert_eq!(
            parsed.brackets,
            vec![
                CharacterPair::new("|", "|"),
                CharacterPair::new("\"", "\""),
                CharacterPair::new("(", ")"),
                CharacterPair::new("::", "::"),
                CharacterPair::new("<", ">"),
            ]
        );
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
              ["${", "}"], ["{", "}"],
              ["<<", ">>"], ["{", ""], ["x"], ["a", "b"], [1, 2], ["b", "a"],
              ["12345678901234567", "z"], ["/*", "*/"]
            ]}"#,
        )
        .unwrap();
        assert_eq!(
            bad_brackets.brackets,
            vec![
                CharacterPair::new("(", ")"),
                CharacterPair::new("[", "]"),
                CharacterPair::new("${", "}"),
                CharacterPair::new("{", "}"),
                CharacterPair::new("<<", ">>"),
                CharacterPair::new("a", "b"),
                CharacterPair::new("/*", "*/"),
            ]
        );

        let bad_pairs = parse_language_configuration(
            r#"{
              "autoClosingPairs": [
                {"open": "(", "close": ")"},
                {"open": "(", "close": "]"},
                ["[", "]"],
                {"open": "{", "close": ""},
                {"open": "12345678901234567", "close": "z"},
                {"open": "", "close": "z"},
                {"open": "z", "close": "a\nb"},
                {"open": "{", "close": "}", "notIn": ["string", 1]},
                {"open": "<", "close": ">", "beforeText": "("},
                {"open": "]", "close": "[", "beforeText": {"pattern": "x", "flags": "z"}},
                {"open": "x", "close": "y", "beforeText": {"pattern": "x", "flags": 1}},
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
                AutoClosingPair::unconditional("(", ")"),
                AutoClosingPair::unconditional("[", "]"),
            ]
        );
        assert_eq!(
            bad_pairs.surrounding_pairs,
            vec![CharacterPair::new("<", ">")]
        );
    }

    #[test]
    fn parses_indentation_and_on_enter_rules_with_safe_regex_subset() {
        let config = parse_language_configuration(
            r##"{
              "indentationRules": {
                "increaseIndentPattern": {"pattern": "\\{\\s*$", "flags": "i"},
                "decreaseIndentPattern": "^\\s*\\}",
                "indentNextLinePattern": "^\\s*if\\b",
                "unIndentedLinePattern": "["
              },
              "onEnterRules": [
                {
                  "beforeText": "^\\s*//\\s*\\S",
                  "afterText": "^\\S",
                  "previousLineText": "^ok$",
                  "action": {"indent": "none", "appendText": "// "}
                },
                {
                  "beforeText": {"pattern": "^\\s*/\\*\\*$", "flags": "i"},
                  "afterText": "(?=x)",
                  "action": {"indent": "indentOutdent", "appendText": " * "}
                },
                {"beforeText": "x", "action": {"indent": "indent", "removeText": 2}},
                {"beforeText": "bad[", "action": {"indent": "indent"}},
                {"beforeText": "x", "action": {"indent": "weird"}},
                {"beforeText": "x", "action": "bad"},
                {"beforeText": "x", "action": {"indent": "outdent", "appendText": 1, "removeText": -1}}
              ]
            }"##,
        )
        .expect("valid config");
        let indentation = config.indentation_rules.as_ref().expect("indent rules");
        assert!(indentation.increase_indent_pattern.is_match("  {"));
        assert!(indentation.decrease_indent_pattern.is_match("  }"));
        assert!(indentation
            .indent_next_line_pattern
            .as_ref()
            .unwrap()
            .is_match("  if ready"));
        assert!(indentation.un_indented_line_pattern.is_none());
        assert_eq!(config.on_enter_rules.len(), 4);
        let first = &config.on_enter_rules[0];
        assert_eq!(
            first.action,
            EnterAction {
                indent_action: IndentAction::None,
                append_text: Some("// ".to_string()),
                remove_text: 0,
            }
        );
        assert!(first.after_text.as_ref().unwrap().is_match("body"));
        assert!(first.previous_line_text.as_ref().unwrap().is_match("ok"));
        let second = &config.on_enter_rules[1];
        assert_eq!(second.action.indent_action, IndentAction::IndentOutdent);
        assert_eq!(second.action.append_text.as_deref(), Some(" * "));
        // Rust regex does not support JS lookahead; VS Code ignores invalid optional conditions.
        assert!(second.after_text.is_none());
        assert_eq!(
            config.on_enter_rules[2].action,
            EnterAction {
                indent_action: IndentAction::Indent,
                append_text: None,
                remove_text: 2,
            }
        );
        assert_eq!(
            config.on_enter_rules[3].action,
            EnterAction {
                indent_action: IndentAction::Outdent,
                append_text: None,
                remove_text: 0,
            }
        );

        let missing_decrease =
            parse_language_configuration(r#"{"indentationRules":{"increaseIndentPattern":"x"}}"#)
                .unwrap();
        assert!(missing_decrease.indentation_rules.is_none());
        let capped = serde_json::json!({
            "onEnterRules": (0..(MAX_ON_ENTER_RULES + 3))
                .map(|_| serde_json::json!({"beforeText":"x","action":{"indent":"none"}}))
                .collect::<Vec<_>>()
        })
        .to_string();
        assert_eq!(
            parse_language_configuration(&capped)
                .unwrap()
                .on_enter_rules
                .len(),
            MAX_ON_ENTER_RULES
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
