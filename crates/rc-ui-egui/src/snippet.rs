//! LSP/TextMate snippet expansion for completion items.
//!
//! Supports tabstops, default placeholders, choices, nested placeholders,
//! escaped metacharacters and common TextMate variables. Expansion is a
//! single linear pass with no regular expressions; positions are stored as
//! character offsets so Unicode text maps directly onto `rc-core` buffers.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use regex::{Captures, Regex};

const MAX_SNIPPET_DEPTH: usize = 32;

/// Context used to resolve snippet variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnippetContext {
    file_path: Option<PathBuf>,
    workspace_root: Option<PathBuf>,
    line_index: u32,
    language_id: Option<String>,
    unix_seconds: u64,
}

impl SnippetContext {
    pub fn new(
        file_path: Option<&Path>,
        workspace_root: Option<&Path>,
        line_index: u32,
        language_id: Option<&str>,
    ) -> Self {
        Self {
            file_path: file_path.map(Path::to_path_buf),
            workspace_root: workspace_root.map(Path::to_path_buf),
            line_index,
            language_id: language_id.map(str::to_string),
            unix_seconds: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
        }
    }

    fn variable_value(&self, name: &str) -> Option<String> {
        let file = self.file_path.as_deref();
        let workspace = self.workspace_root.as_deref();
        let value = match name {
            "TM_FILENAME" => file
                .and_then(Path::file_name)
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            "TM_FILENAME_BASE" => file
                .and_then(Path::file_stem)
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            "TM_DIRECTORY" => file
                .and_then(Path::parent)
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_default(),
            "TM_FILEPATH" => file
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_default(),
            "RELATIVE_FILEPATH" => match (file, workspace) {
                (Some(file), Some(workspace)) => file
                    .strip_prefix(workspace)
                    .unwrap_or(file)
                    .to_string_lossy()
                    .into_owned(),
                (Some(file), None) => file.to_string_lossy().into_owned(),
                (None, _) => String::new(),
            },
            "WORKSPACE_NAME" => workspace
                .and_then(Path::file_name)
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            "WORKSPACE_FOLDER" => workspace
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_default(),
            "TM_LINE_INDEX" => self.line_index.to_string(),
            "TM_LINE_NUMBER" => self.line_index.saturating_add(1).to_string(),
            "TM_SELECTED_TEXT" => String::new(),
            "CURRENT_SECONDS_UNIX" => self.unix_seconds.to_string(),
            "CURRENT_YEAR"
            | "CURRENT_YEAR_SHORT"
            | "CURRENT_MONTH"
            | "CURRENT_MONTH_NAME"
            | "CURRENT_MONTH_NAME_SHORT"
            | "CURRENT_DATE"
            | "CURRENT_DAY_NAME"
            | "CURRENT_DAY_NAME_SHORT"
            | "CURRENT_HOUR"
            | "CURRENT_MINUTE"
            | "CURRENT_SECOND" => {
                let time = UtcTime::from_unix_seconds(self.unix_seconds);
                match name {
                    "CURRENT_YEAR" => format!("{:04}", time.year),
                    "CURRENT_YEAR_SHORT" => format!("{:02}", time.year.rem_euclid(100)),
                    "CURRENT_MONTH" => format!("{:02}", time.month),
                    "CURRENT_MONTH_NAME" => month_names()[(time.month - 1) as usize].to_string(),
                    "CURRENT_MONTH_NAME_SHORT" => {
                        month_names_short()[(time.month - 1) as usize].to_string()
                    }
                    "CURRENT_DATE" => format!("{:02}", time.day),
                    "CURRENT_DAY_NAME" => day_names()[time.weekday as usize].to_string(),
                    "CURRENT_DAY_NAME_SHORT" => {
                        day_names_short()[time.weekday as usize].to_string()
                    }
                    "CURRENT_HOUR" => format!("{:02}", time.hour),
                    "CURRENT_MINUTE" => format!("{:02}", time.minute),
                    "CURRENT_SECOND" => format!("{:02}", time.second),
                    _ => unreachable!(),
                }
            }
            "BLOCK_COMMENT_START" => self.comment_tokens().0.to_string(),
            "BLOCK_COMMENT_END" => self.comment_tokens().1.to_string(),
            "LINE_COMMENT" => self.comment_tokens().2.to_string(),
            _ => return None,
        };
        Some(value)
    }

    fn comment_tokens(&self) -> (&'static str, &'static str, &'static str) {
        match self
            .language_id
            .as_deref()
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some(
                "rust" | "c" | "cpp" | "javascript" | "javascriptreact" | "typescript"
                | "typescriptreact" | "java" | "csharp" | "go" | "swift" | "kotlin" | "scala",
            ) => ("/*", "*/", "//"),
            Some("python" | "shellscript" | "bash" | "ruby" | "yaml" | "toml" | "perl") => {
                ("", "", "#")
            }
            Some("html" | "xml" | "markdown") => ("<!--", "-->", ""),
            _ => ("", "", ""),
        }
    }
}

/// A secondary occurrence of a tabstop that mirrors the editable one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnippetMirror {
    pub start: usize,
    pub end: usize,
}

/// One navigable tab stop in expanded snippet text, in character offsets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnippetStop {
    pub index: u32,
    pub start: usize,
    pub end: usize,
    /// Whether entering this stop should select its placeholder text.
    pub select_text: bool,
    /// Other occurrences of the same tabstop index, in text order. They are
    /// kept in sync with the primary range while the snippet stays active.
    pub mirrors: Vec<SnippetMirror>,
}

/// Expanded snippet text plus ordered tab stops (`$0` is always last).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpandedSnippet {
    pub text: String,
    pub stops: Vec<SnippetStop>,
}

impl ExpandedSnippet {
    /// Whether accepting this snippet needs interactive Tab navigation.
    pub fn has_navigation(&self) -> bool {
        let end = self.text.chars().count();
        self.stops.len() > 1
            || self
                .stops
                .iter()
                .any(|stop| stop.index != 0 || stop.start != end || stop.end != end)
    }
}

/// Expand one LSP snippet string. Malformed constructs degrade to literal text
/// instead of failing the completion.
pub fn expand_snippet(template: &str, context: &SnippetContext) -> ExpandedSnippet {
    let mut parser = SnippetParser {
        source: template.chars().collect(),
        pos: 0,
        context,
        text: String::new(),
        char_len: 0,
        stops: Vec::new(),
        placeholder_defaults: BTreeMap::new(),
    };
    parser.parse_sequence(None, 0);
    parser.finish()
}

/// Indent non-empty lines after the first with `base_indent` and remap stops.
/// Existing relative indentation in the snippet is preserved (base prefix is
/// added before it); blank lines receive no trailing whitespace.
pub fn indent_multiline_snippet(expanded: &ExpandedSnippet, base_indent: &str) -> ExpandedSnippet {
    if base_indent.is_empty() || !expanded.text.contains('\n') {
        return expanded.clone();
    }
    let chars: Vec<char> = expanded.text.chars().collect();
    let mut mapping = Vec::with_capacity(chars.len() + 1);
    mapping.push(0usize);
    let indent_chars = base_indent.chars().count();
    let mut text = String::with_capacity(expanded.text.len() + base_indent.len() * 4);
    let mut new_len = 0usize;
    for (index, ch) in chars.iter().enumerate() {
        text.push(*ch);
        new_len += 1;
        if *ch == '\n' {
            let next = chars.get(index + 1);
            if next.is_some_and(|next| *next != '\n' && *next != '\r') {
                text.push_str(base_indent);
                new_len += indent_chars;
            }
        }
        mapping.push(new_len);
    }
    let stops = expanded
        .stops
        .iter()
        .map(|stop| {
            let start = mapping.get(stop.start).copied().unwrap_or(new_len);
            let end = mapping.get(stop.end).copied().unwrap_or(new_len).max(start);
            let mirrors = stop
                .mirrors
                .iter()
                .map(|mirror| {
                    let start = mapping.get(mirror.start).copied().unwrap_or(new_len);
                    let end = mapping
                        .get(mirror.end)
                        .copied()
                        .unwrap_or(new_len)
                        .max(start);
                    SnippetMirror { start, end }
                })
                .collect();
            SnippetStop {
                index: stop.index,
                start,
                end,
                select_text: stop.select_text,
                mirrors,
            }
        })
        .collect();
    ExpandedSnippet { text, stops }
}

#[derive(Debug, Clone, Copy)]
struct RawStop {
    index: u32,
    start: usize,
    end: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CaseMode {
    None,
    Upcase,
    Downcase,
    Capitalize,
    Pascal,
    Camel,
    Kebab,
    Snake,
}

impl CaseMode {
    fn from_name(name: &str) -> Self {
        match name {
            "upcase" => Self::Upcase,
            "downcase" => Self::Downcase,
            "capitalize" => Self::Capitalize,
            "pascalcase" => Self::Pascal,
            "camelcase" => Self::Camel,
            "kebabcase" => Self::Kebab,
            "snakecase" => Self::Snake,
            _ => Self::None,
        }
    }
}

#[derive(Debug, Clone)]
enum FormatNode {
    Text(String),
    Group {
        index: usize,
        case: CaseMode,
    },
    Conditional {
        index: usize,
        if_value: Option<String>,
        else_value: Option<String>,
    },
}

/// Compiled `${VAR/regex/format/options}` variable transformation.
#[derive(Debug, Clone)]
struct SnippetTransform {
    regex: Regex,
    nodes: Vec<FormatNode>,
    global: bool,
}

impl SnippetTransform {
    fn apply(&self, value: &str) -> String {
        let mut output = String::with_capacity(value.len());
        let mut matched = false;
        if self.global {
            let mut last_end = 0usize;
            for captures in self.regex.captures_iter(value) {
                let Some(whole) = captures.get(0) else {
                    continue;
                };
                output.push_str(&value[last_end..whole.start()]);
                output.push_str(&self.expand(Some(&captures)));
                last_end = whole.end();
                matched = true;
            }
            output.push_str(&value[last_end..]);
        } else if let Some(captures) = self.regex.captures(value) {
            if let Some(whole) = captures.get(0) {
                output.push_str(&value[..whole.start()]);
                output.push_str(&self.expand(Some(&captures)));
                output.push_str(&value[whole.end()..]);
                matched = true;
            }
        } else {
            output.push_str(value);
        }
        // VS Code runs the else branches with empty captures only when the
        // regex did not match at all and some format node has an else value.
        if !matched && self.has_else_branch() {
            return self.expand(None);
        }
        output
    }

    fn has_else_branch(&self) -> bool {
        self.nodes.iter().any(|node| {
            matches!(
                node,
                FormatNode::Conditional {
                    else_value: Some(value),
                    ..
                } if !value.is_empty()
            )
        })
    }

    fn expand(&self, captures: Option<&Captures<'_>>) -> String {
        let mut output = String::new();
        for node in &self.nodes {
            match node {
                FormatNode::Text(text) => output.push_str(text),
                FormatNode::Group { index, case } => {
                    let value = capture_text(captures, *index);
                    output.push_str(&apply_case(*case, &value));
                }
                FormatNode::Conditional {
                    index,
                    if_value,
                    else_value,
                } => {
                    let value = capture_text(captures, *index);
                    if !value.is_empty() {
                        match if_value {
                            Some(if_value) => output.push_str(if_value),
                            None => output.push_str(&value),
                        }
                    } else if let Some(else_value) = else_value {
                        output.push_str(else_value);
                    }
                }
            }
        }
        output
    }
}

fn capture_text(captures: Option<&Captures<'_>>, index: usize) -> String {
    captures
        .and_then(|captures| captures.get(index))
        .map(|matched| matched.as_str().to_string())
        .unwrap_or_default()
}

fn apply_case(mode: CaseMode, value: &str) -> String {
    if value.is_empty() {
        return String::new();
    }
    match mode {
        CaseMode::None => value.to_string(),
        CaseMode::Upcase => value.to_uppercase(),
        CaseMode::Downcase => value.to_lowercase(),
        CaseMode::Capitalize => uppercase_first(value),
        CaseMode::Pascal => unicode_words(value)
            .into_iter()
            .map(|word| uppercase_first(&word))
            .collect(),
        CaseMode::Camel => unicode_words(value)
            .into_iter()
            .enumerate()
            .map(|(index, word)| {
                if index == 0 {
                    lowercase_first(&word)
                } else {
                    uppercase_first(&word)
                }
            })
            .collect(),
        CaseMode::Kebab => kebab_case(value),
        CaseMode::Snake => snake_case(value),
    }
}

fn unicode_words(value: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    for ch in value.chars() {
        if ch.is_alphanumeric() {
            current.push(ch);
        } else if !current.is_empty() {
            words.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

fn uppercase_first(word: &str) -> String {
    let mut chars = word.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut output: String = first.to_uppercase().collect();
    output.push_str(chars.as_str());
    output
}

fn lowercase_first(word: &str) -> String {
    let mut chars = word.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut output: String = first.to_lowercase().collect();
    output.push_str(chars.as_str());
    output
}

fn kebab_case(value: &str) -> String {
    let trimmed = value.trim().trim_matches('_');
    let mut words = Vec::new();
    let mut cluster_start = 0usize;
    let chars: Vec<char> = trimmed.chars().collect();
    for (index, ch) in chars.iter().enumerate() {
        if !ch.is_alphanumeric() {
            split_camel_cluster(&chars[cluster_start..index], &mut words);
            cluster_start = index + 1;
        }
    }
    split_camel_cluster(&chars[cluster_start..], &mut words);
    if words.is_empty() {
        return trimmed.to_lowercase();
    }
    words
        .iter()
        .map(|word| word.to_lowercase())
        .collect::<Vec<_>>()
        .join("-")
}

fn split_camel_cluster(cluster: &[char], words: &mut Vec<String>) {
    if cluster.is_empty() {
        return;
    }
    let mut start = 0usize;
    for index in 1..cluster.len() {
        let previous = cluster[index - 1];
        let current = cluster[index];
        let next = cluster.get(index + 1).copied();
        let boundary = (current.is_uppercase()
            && (previous.is_lowercase() || previous.is_numeric()))
            || (current.is_uppercase()
                && previous.is_uppercase()
                && next.is_some_and(char::is_lowercase));
        if boundary {
            words.push(cluster[start..index].iter().collect());
            start = index;
        }
    }
    words.push(cluster[start..].iter().collect());
}

fn snake_case(value: &str) -> String {
    let mut output = String::new();
    let mut previous: Option<char> = None;
    let mut separator = false;
    for ch in value.chars() {
        if ch.is_whitespace() || ch == '-' {
            if !separator {
                output.push('_');
                separator = true;
            }
            previous = Some(ch);
            continue;
        }
        separator = false;
        if previous.is_some_and(|previous| previous.is_lowercase()) && ch.is_uppercase() {
            output.push('_');
        }
        output.extend(ch.to_lowercase());
        previous = Some(ch);
    }
    output
}

#[derive(Debug, Clone)]
struct TextSnapshot {
    byte_len: usize,
    char_len: usize,
    stops_len: usize,
    placeholder_defaults: BTreeMap<u32, String>,
}

struct SnippetParser<'a> {
    source: Vec<char>,
    pos: usize,
    context: &'a SnippetContext,
    text: String,
    char_len: usize,
    stops: Vec<RawStop>,
    placeholder_defaults: BTreeMap<u32, String>,
}

impl<'a> SnippetParser<'a> {
    fn peek(&self) -> Option<char> {
        self.source.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += 1;
        Some(ch)
    }

    fn push(&mut self, ch: char) {
        self.text.push(ch);
        self.char_len += 1;
    }

    fn push_str(&mut self, text: &str) {
        self.text.push_str(text);
        self.char_len += text.chars().count();
    }

    fn snapshot(&self) -> TextSnapshot {
        TextSnapshot {
            byte_len: self.text.len(),
            char_len: self.char_len,
            stops_len: self.stops.len(),
            placeholder_defaults: self.placeholder_defaults.clone(),
        }
    }

    fn restore(&mut self, snapshot: TextSnapshot) {
        self.text.truncate(snapshot.byte_len);
        self.char_len = snapshot.char_len;
        self.stops.truncate(snapshot.stops_len);
        self.placeholder_defaults = snapshot.placeholder_defaults;
    }

    fn record_stop(&mut self, index: u32, start: usize, end: usize) {
        if end > start && !self.placeholder_defaults.contains_key(&index) {
            let default = self
                .text
                .chars()
                .skip(start)
                .take(end - start)
                .collect::<String>();
            self.placeholder_defaults.insert(index, default);
        }
        self.stops.push(RawStop { index, start, end });
    }

    fn record_zero_or_mirror_stop(&mut self, index: u32) {
        let start = self.char_len;
        if let Some(default) = self.placeholder_defaults.get(&index).cloned() {
            self.push_str(&default);
            let end = self.char_len;
            self.stops.push(RawStop { index, start, end });
        } else {
            self.stops.push(RawStop {
                index,
                start,
                end: start,
            });
        }
    }

    fn parse_sequence(&mut self, terminator: Option<char>, depth: usize) {
        if depth > MAX_SNIPPET_DEPTH {
            while let Some(ch) = self.next() {
                if Some(ch) == terminator {
                    return;
                }
                self.push(ch);
            }
            return;
        }
        while let Some(ch) = self.peek() {
            if Some(ch) == terminator {
                self.pos += 1;
                return;
            }
            self.pos += 1;
            match ch {
                '\\' => match self.next() {
                    Some(escaped) if matches!(escaped, '$' | '}' | '\\' | ',' | '|') => {
                        self.push(escaped);
                    }
                    Some(escaped) => {
                        self.push('\\');
                        self.push(escaped);
                    }
                    None => self.push('\\'),
                },
                '$' => self.parse_dollar(depth),
                _ => self.push(ch),
            }
        }
    }

    fn parse_dollar(&mut self, depth: usize) {
        let Some(next) = self.peek() else {
            self.push('$');
            return;
        };
        if next.is_ascii_digit() {
            let digits = self.consume_digits();
            if let Ok(index) = digits.parse::<u32>() {
                self.record_zero_or_mirror_stop(index);
            } else {
                self.push('$');
                self.push_str(&digits);
            }
            return;
        }
        if next == '{' {
            self.pos += 1;
            self.parse_braced(depth);
            return;
        }
        if is_variable_start(next) {
            let name = self.consume_variable_name();
            if let Some(value) = self.context.variable_value(&name) {
                self.push_str(&value);
            }
            return;
        }
        self.push('$');
    }

    fn parse_braced(&mut self, depth: usize) {
        let Some(first) = self.peek() else {
            self.push_str("${");
            return;
        };
        if first.is_ascii_digit() {
            let digits = self.consume_digits();
            let Ok(index) = digits.parse::<u32>() else {
                self.push_str("${");
                self.push_str(&digits);
                return;
            };
            match self.peek() {
                Some('}') => {
                    self.pos += 1;
                    self.record_zero_or_mirror_stop(index);
                }
                Some(':') => {
                    self.pos += 1;
                    let start = self.char_len;
                    self.parse_sequence(Some('}'), depth + 1);
                    let end = self.char_len;
                    self.record_stop(index, start, end);
                }
                Some('|') => {
                    self.pos += 1;
                    let choice = self.parse_choice().unwrap_or_default();
                    let start = self.char_len;
                    self.push_str(&choice);
                    let end = self.char_len;
                    self.record_stop(index, start, end);
                }
                _ => {
                    self.push_str("${");
                    self.push_str(&digits);
                }
            }
            return;
        }
        if is_variable_start(first) {
            let name = self.consume_variable_name();
            match self.peek() {
                Some('}') => {
                    self.pos += 1;
                    if let Some(value) = self.context.variable_value(&name) {
                        self.push_str(&value);
                    }
                }
                Some(':') => {
                    self.pos += 1;
                    let snapshot = self.snapshot();
                    self.parse_sequence(Some('}'), depth + 1);
                    if let Some(value) = self.context.variable_value(&name) {
                        self.restore(snapshot);
                        self.push_str(&value);
                    }
                }
                Some('/') => {
                    self.pos += 1;
                    let transform = self.parse_transformation();
                    let value = self.context.variable_value(&name).unwrap_or_default();
                    let output = match transform {
                        Some(transform) => transform.apply(&value),
                        None => value,
                    };
                    self.push_str(&output);
                }
                _ => {
                    self.push_str("${");
                    self.push_str(&name);
                }
            }
            return;
        }
        self.push_str("${");
    }

    fn consume_digits(&mut self) -> String {
        let start = self.pos;
        while self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
            self.pos += 1;
        }
        self.source[start..self.pos].iter().collect()
    }

    fn consume_variable_name(&mut self) -> String {
        let start = self.pos;
        while self.peek().is_some_and(is_variable_char) {
            self.pos += 1;
        }
        self.source[start..self.pos].iter().collect()
    }

    fn parse_choice(&mut self) -> Option<String> {
        let mut options = Vec::new();
        let mut current = String::new();
        let mut closed_pipe = false;
        while let Some(ch) = self.next() {
            match ch {
                '\\' => match self.next() {
                    Some(escaped) if matches!(escaped, ',' | '|' | '\\') => current.push(escaped),
                    Some(escaped) => {
                        current.push('\\');
                        current.push(escaped);
                    }
                    None => current.push('\\'),
                },
                '|' => {
                    options.push(std::mem::take(&mut current));
                    closed_pipe = true;
                    break;
                }
                ',' => options.push(std::mem::take(&mut current)),
                _ => current.push(ch),
            }
        }
        if !closed_pipe {
            options.push(current);
            return None;
        }
        if self.peek() == Some('}') {
            self.pos += 1;
        }
        options.into_iter().next()
    }

    /// Parse `/regex/format/options}` after the leading slash. Malformed or
    /// uncompilable transformations degrade to the untransformed variable.
    fn parse_transformation(&mut self) -> Option<SnippetTransform> {
        let pattern = self.consume_transform_regex()?;
        let nodes = self.consume_transform_format()?;
        let options = self.consume_transform_options()?;
        let mut builder = regex::RegexBuilder::new(&pattern);
        builder
            .case_insensitive(options.contains('i'))
            .multi_line(options.contains('m'))
            .dot_matches_new_line(options.contains('s'));
        let regex = builder.build().ok()?;
        Some(SnippetTransform {
            regex,
            nodes,
            global: options.contains('g'),
        })
    }

    fn consume_transform_regex(&mut self) -> Option<String> {
        let mut pattern = String::new();
        loop {
            match self.next()? {
                '/' => return Some(pattern),
                '\\' => match self.next()? {
                    '/' => pattern.push('/'),
                    other => {
                        pattern.push('\\');
                        pattern.push(other);
                    }
                },
                other => pattern.push(other),
            }
        }
    }

    fn consume_transform_format(&mut self) -> Option<Vec<FormatNode>> {
        let mut nodes = Vec::new();
        let mut literal = String::new();
        loop {
            match self.next()? {
                '/' => {
                    flush_format_literal(&mut nodes, &mut literal);
                    return Some(nodes);
                }
                '\\' => match self.next()? {
                    '\\' => literal.push('\\'),
                    '/' => literal.push('/'),
                    other => {
                        literal.push('\\');
                        literal.push(other);
                    }
                },
                '$' => {
                    if !self.try_parse_format_node(&mut nodes, &mut literal) {
                        literal.push('$');
                    }
                }
                other => literal.push(other),
            }
        }
    }

    fn try_parse_format_node(&mut self, nodes: &mut Vec<FormatNode>, literal: &mut String) -> bool {
        match self.peek() {
            Some(ch) if ch.is_ascii_digit() => {
                let digits = self.consume_digits();
                let Ok(index) = digits.parse::<usize>() else {
                    return false;
                };
                flush_format_literal(nodes, literal);
                nodes.push(FormatNode::Group {
                    index,
                    case: CaseMode::None,
                });
                true
            }
            Some('{') => {
                let saved = self.pos;
                self.pos += 1;
                let digits = self.consume_digits();
                if digits.is_empty() {
                    self.pos = saved;
                    return false;
                }
                let Ok(index) = digits.parse::<usize>() else {
                    self.pos = saved;
                    return false;
                };
                match self.peek() {
                    Some('}') => {
                        self.pos += 1;
                        flush_format_literal(nodes, literal);
                        nodes.push(FormatNode::Group {
                            index,
                            case: CaseMode::None,
                        });
                        true
                    }
                    Some(':') => {
                        self.pos += 1;
                        self.parse_format_expression(index, saved, nodes, literal)
                    }
                    _ => {
                        self.pos = saved;
                        false
                    }
                }
            }
            _ => false,
        }
    }

    fn parse_format_expression(
        &mut self,
        index: usize,
        saved: usize,
        nodes: &mut Vec<FormatNode>,
        literal: &mut String,
    ) -> bool {
        match self.peek() {
            Some('/') => {
                self.pos += 1;
                let name_start = self.pos;
                while self
                    .peek()
                    .is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '_')
                {
                    self.pos += 1;
                }
                let name: String = self.source[name_start..self.pos].iter().collect();
                if name.is_empty() || self.peek() != Some('}') {
                    self.pos = saved;
                    return false;
                }
                self.pos += 1;
                flush_format_literal(nodes, literal);
                nodes.push(FormatNode::Group {
                    index,
                    case: CaseMode::from_name(&name),
                });
                true
            }
            Some('+') => {
                self.pos += 1;
                let Some(if_value) = self.consume_format_until('}') else {
                    self.pos = saved;
                    return false;
                };
                if if_value.is_empty() {
                    self.pos = saved;
                    return false;
                }
                flush_format_literal(nodes, literal);
                nodes.push(FormatNode::Conditional {
                    index,
                    if_value: Some(if_value),
                    else_value: None,
                });
                true
            }
            Some('-') => {
                self.pos += 1;
                let Some(else_value) = self.consume_format_until('}') else {
                    self.pos = saved;
                    return false;
                };
                if else_value.is_empty() {
                    self.pos = saved;
                    return false;
                }
                flush_format_literal(nodes, literal);
                nodes.push(FormatNode::Conditional {
                    index,
                    if_value: None,
                    else_value: Some(else_value),
                });
                true
            }
            Some('?') => {
                self.pos += 1;
                let Some(if_value) = self.consume_format_until(':') else {
                    self.pos = saved;
                    return false;
                };
                let Some(else_value) = self.consume_format_until('}') else {
                    self.pos = saved;
                    return false;
                };
                if if_value.is_empty() || else_value.is_empty() {
                    self.pos = saved;
                    return false;
                }
                flush_format_literal(nodes, literal);
                nodes.push(FormatNode::Conditional {
                    index,
                    if_value: Some(if_value),
                    else_value: Some(else_value),
                });
                true
            }
            Some(_) => {
                let Some(else_value) = self.consume_format_until('}') else {
                    self.pos = saved;
                    return false;
                };
                if else_value.is_empty() {
                    self.pos = saved;
                    return false;
                }
                flush_format_literal(nodes, literal);
                nodes.push(FormatNode::Conditional {
                    index,
                    if_value: None,
                    else_value: Some(else_value),
                });
                true
            }
            None => {
                self.pos = saved;
                false
            }
        }
    }

    fn consume_format_until(&mut self, terminator: char) -> Option<String> {
        let mut value = String::new();
        loop {
            let ch = self.next()?;
            if ch == terminator {
                return Some(value);
            }
            if ch == '}' || ch == '/' {
                return None;
            }
            value.push(ch);
        }
    }

    fn consume_transform_options(&mut self) -> Option<String> {
        let mut options = String::new();
        loop {
            match self.next()? {
                '}' => return Some(options),
                other => options.push(other),
            }
        }
    }

    fn finish(mut self) -> ExpandedSnippet {
        if !self.stops.iter().any(|stop| stop.index == 0) {
            self.stops.push(RawStop {
                index: 0,
                start: self.char_len,
                end: self.char_len,
            });
        }

        let mut occurrences: BTreeMap<u32, Vec<RawStop>> = BTreeMap::new();
        for stop in &self.stops {
            occurrences.entry(stop.index).or_default().push(*stop);
        }
        let final_occurrences = occurrences.remove(&0).unwrap_or_default();
        let mut stops = Vec::new();
        for (index, group) in occurrences {
            stops.push(self.build_stop(index, group));
        }
        if !final_occurrences.is_empty() {
            stops.push(self.build_stop(0, final_occurrences));
        }
        ExpandedSnippet {
            text: self.text,
            stops,
        }
    }

    fn build_stop(&self, index: u32, mut occurrences: Vec<RawStop>) -> SnippetStop {
        occurrences.sort_by_key(|stop| (stop.start, stop.end));
        let primary = occurrences.remove(0);
        let contains_nested = self.stops.iter().any(|other| {
            other.index != 0
                && other.index != index
                && other.start >= primary.start
                && other.end <= primary.end
                && (other.start > primary.start || other.end < primary.end)
        });
        let mut mirrors: Vec<SnippetMirror> = occurrences
            .into_iter()
            .map(|stop| SnippetMirror {
                start: stop.start,
                end: stop.end,
            })
            .collect();
        mirrors.sort_by_key(|mirror| (mirror.start, mirror.end));
        SnippetStop {
            index,
            start: primary.start,
            end: primary.end,
            select_text: primary.end > primary.start && !contains_nested,
            mirrors,
        }
    }
}

fn flush_format_literal(nodes: &mut Vec<FormatNode>, literal: &mut String) {
    if !literal.is_empty() {
        nodes.push(FormatNode::Text(std::mem::take(literal)));
    }
}

fn is_variable_start(ch: char) -> bool {
    ch.is_ascii_alphabetic() || ch == '_'
}

fn is_variable_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct UtcTime {
    year: i64,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
    /// 0 = Sunday.
    weekday: u32,
}

impl UtcTime {
    fn from_unix_seconds(unix_seconds: u64) -> Self {
        let seconds = unix_seconds % 86_400;
        let hour = (seconds / 3_600) as u32;
        let minute = ((seconds % 3_600) / 60) as u32;
        let second = (seconds % 60) as u32;
        let days = (unix_seconds / 86_400) as i64;
        let weekday = (days + 4).rem_euclid(7) as u32;

        // Howard Hinnant's civil-from-days conversion, valid for proleptic
        // Gregorian dates and therefore sufficient for snippet timestamps.
        let z = days + 719_468;
        let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
        let day_of_era = z - era * 146_097;
        let year_of_era =
            (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
        let mut year = year_of_era + era * 400;
        let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let month_prime = (5 * day_of_year + 2) / 153;
        let day = (day_of_year - (153 * month_prime + 2) / 5 + 1) as u32;
        let month = (month_prime + if month_prime < 10 { 3 } else { -9 }) as u32;
        if month <= 2 {
            year += 1;
        }
        Self {
            year,
            month,
            day,
            hour,
            minute,
            second,
            weekday,
        }
    }
}

fn month_names() -> [&'static str; 12] {
    [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ]
}

fn month_names_short() -> [&'static str; 12] {
    [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
}

fn day_names() -> [&'static str; 7] {
    [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ]
}

fn day_names_short() -> [&'static str; 7] {
    ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixed_context() -> SnippetContext {
        let workspace = PathBuf::from("repo");
        SnippetContext {
            file_path: Some(workspace.join("src").join("main.rs")),
            workspace_root: Some(workspace),
            line_index: 6,
            language_id: Some("rust".into()),
            unix_seconds: 0,
        }
    }

    #[test]
    fn expands_placeholders_choices_nested_stops_and_final_cursor() {
        let expanded = expand_snippet(
            "fn ${1:name}(${2|i32,u32|}) { ${3:todo!()} }$0",
            &fixed_context(),
        );
        assert_eq!(expanded.text, "fn name(i32) { todo!() }");
        assert_eq!(
            expanded
                .stops
                .iter()
                .map(|stop| stop.index)
                .collect::<Vec<_>>(),
            vec![1, 2, 3, 0]
        );
        assert_eq!((expanded.stops[0].start, expanded.stops[0].end), (3, 7));
        assert!(expanded.stops[0].select_text);
        assert_eq!((expanded.stops[1].start, expanded.stops[1].end), (8, 11));
        assert_eq!((expanded.stops[2].start, expanded.stops[2].end), (15, 22));
        assert_eq!(expanded.stops[3].start, expanded.text.chars().count());
        assert!(expanded.has_navigation());

        let nested = expand_snippet("${1:outer ${2:inner}}", &fixed_context());
        assert_eq!(nested.text, "outer inner");
        assert_eq!((nested.stops[0].start, nested.stops[0].end), (0, 11));
        assert!(!nested.stops[0].select_text);
        assert_eq!((nested.stops[1].start, nested.stops[1].end), (6, 11));
        assert!(nested.stops[1].select_text);
    }

    #[test]
    fn expands_variables_defaults_paths_and_fixed_epoch_time() {
        let expanded = expand_snippet(
            "${TM_FILENAME}|${TM_FILENAME_BASE}|${WORKSPACE_NAME}|${RELATIVE_FILEPATH}|${CURRENT_YEAR}-${CURRENT_MONTH}-${CURRENT_DATE} ${CURRENT_HOUR}:${CURRENT_MINUTE}:${CURRENT_SECOND} ${CURRENT_DAY_NAME}|${UNKNOWN:fallback}|$UNKNOWN|${LINE_COMMENT}",
            &fixed_context(),
        );
        let relative = PathBuf::from("repo")
            .join("src")
            .join("main.rs")
            .strip_prefix("repo")
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let expected =
            format!("main.rs|main|repo|{relative}|1970-01-01 00:00:00 Thursday|fallback||//");
        assert_eq!(expanded.text, expected);
    }

    #[test]
    fn indents_multiline_snippets_and_remaps_tabstops() {
        let expanded = expand_snippet("fn ${1:name}() {\n    ${2:body}$0\n}", &fixed_context());
        let indented = indent_multiline_snippet(&expanded, "    ");
        assert_eq!(indented.text, "fn name() {\n        body\n    }");
        let text_at = |stop: &SnippetStop| {
            indented
                .text
                .chars()
                .skip(stop.start)
                .take(stop.end.saturating_sub(stop.start))
                .collect::<String>()
        };
        assert_eq!(text_at(&indented.stops[0]), "name");
        assert_eq!(text_at(&indented.stops[1]), "body");
        assert_eq!((indented.stops[2].start, indented.stops[2].end), (24, 24));
        assert_eq!(indented.stops[0].start, 3);

        let blank = indent_multiline_snippet(&expand_snippet("a\n\nb", &fixed_context()), "  ");
        assert_eq!(blank.text, "a\n\n  b");
        let tabs = indent_multiline_snippet(&expand_snippet("{\n$0}", &fixed_context()), "\t");
        assert_eq!(tabs.text, "{\n\t}");
        assert_eq!(tabs.stops[0].start, 3);
        assert_eq!(
            indent_multiline_snippet(&expanded, ""),
            expanded,
            "empty base indentation must be a no-op"
        );
    }

    #[test]
    fn handles_escapes_unicode_and_implicit_final_tabstop() {
        let expanded = expand_snippet(r"😀 \$1 \${2:x} \\ \} \q + ${1:arg}", &fixed_context());
        assert_eq!(expanded.text, r"😀 $1 ${2:x} \ } \q + arg");
        assert_eq!(
            expanded
                .stops
                .iter()
                .map(|stop| stop.index)
                .collect::<Vec<_>>(),
            vec![1, 0]
        );
        assert_eq!((expanded.stops[0].start, expanded.stops[0].end), (21, 24));
        assert_eq!(expanded.stops[1].start, expanded.text.chars().count());

        let plain = expand_snippet("plain text", &fixed_context());
        assert_eq!(plain.text, "plain text");
        assert!(!plain.has_navigation());

        let mirrored = expand_snippet("let ${1:value} = $1;", &fixed_context());
        assert_eq!(mirrored.text, "let value = value;");
        assert_eq!(
            mirrored
                .stops
                .iter()
                .map(|stop| stop.index)
                .collect::<Vec<_>>(),
            vec![1, 0]
        );
        assert_eq!((mirrored.stops[0].start, mirrored.stops[0].end), (4, 9));
    }

    #[test]
    fn malformed_snippets_degrade_to_literal_text_without_panicking() {
        let expanded = expand_snippet("${1:open $2 ${UNKNOWN:fallback", &fixed_context());
        assert!(
            expanded.text.starts_with("open  fallback"),
            "text={:?} stops={:?}",
            expanded.text,
            expanded.stops
        );
        assert!(expanded.stops.iter().any(|stop| stop.index == 2));
        let nested = format!("{}${{1:inner", "${".repeat(MAX_SNIPPET_DEPTH + 5));
        let _ = expand_snippet(&nested, &fixed_context());
    }

    fn named_context(file_name: &str) -> SnippetContext {
        let workspace = PathBuf::from("repo");
        SnippetContext {
            file_path: Some(workspace.join("src").join(file_name)),
            workspace_root: Some(workspace),
            line_index: 0,
            language_id: Some("rust".into()),
            unix_seconds: 0,
        }
    }

    #[test]
    fn applies_regex_variable_transforms_with_groups_and_case_modes() {
        let ctx = fixed_context();
        // main.rs -> stem / upper / capitalized forms.
        assert_eq!(
            expand_snippet(r"${TM_FILENAME/(.*)\.(.*)/$1/}", &ctx).text,
            "main"
        );
        assert_eq!(
            expand_snippet(r"${TM_FILENAME/(.*)/${1:/upcase}/}", &ctx).text,
            "MAIN.RS"
        );
        assert_eq!(
            expand_snippet(r"${TM_FILENAME/(.*)/${1:/downcase}/}", &ctx).text,
            "main.rs"
        );
        let words = named_context("my_file_name.rs");
        let cases = [
            ("pascalcase", "MyFileName"),
            ("camelcase", "myFileName"),
            ("kebabcase", "my-file-name"),
            ("snakecase", "my_file_name"),
            ("capitalize", "My_file_name"),
        ];
        for (mode, expected) in cases {
            let template = format!("${{TM_FILENAME_BASE/(.*)/${{1:/{mode}}}/}}");
            assert_eq!(expand_snippet(&template, &words).text, expected, "{mode}");
        }
        // Acronym and digit boundaries for kebab-case.
        let acronym = named_context("HTTPServer2.rs");
        assert_eq!(
            expand_snippet("${TM_FILENAME_BASE/(.*)/${1:/kebabcase}/}", &acronym).text,
            "http-server2"
        );
        // CamelCase -> snake_case boundary insertion then lowercase.
        let camel = named_context("myFileName.rs");
        assert_eq!(
            expand_snippet("${TM_FILENAME_BASE/(.*)/${1:/snakecase}/}", &camel).text,
            "my_file_name"
        );
    }

    #[test]
    fn applies_global_ignore_case_and_conditional_format_branches() {
        let banana = named_context("banana.rs");
        assert_eq!(
            expand_snippet("${TM_FILENAME/a/A/}", &banana).text,
            "bAnana.rs",
            "without /g only the first match is replaced"
        );
        assert_eq!(
            expand_snippet("${TM_FILENAME/a/A/g}", &banana).text,
            "bAnAnA.rs"
        );
        assert_eq!(
            expand_snippet("${TM_FILENAME/RS/rs/i}", &banana).text,
            "banana.rs"
        );
        let main = fixed_context();
        // $1 with surrounding literal text plus conditional branches.
        assert_eq!(
            expand_snippet(r"${TM_FILENAME/(main)/[$1]/}", &main).text,
            "[main].rs"
        );
        assert_eq!(
            expand_snippet(r"${TM_FILENAME/(main)/${1:?yes:no}/}", &main).text,
            "yes.rs"
        );
        assert_eq!(
            expand_snippet(r"${TM_FILENAME/(zzz)/${1:?yes:no}/}", &main).text,
            "no",
            "a no-match transform with an else branch evaluates the else branch"
        );
        assert_eq!(
            expand_snippet(r"${TM_FILENAME/(zzz)/[$1]/}", &main).text,
            "main.rs",
            "no match without any else branch keeps the variable value"
        );
        // No match + an else branch re-evaluates the format with empty captures.
        assert_eq!(
            expand_snippet(r"${TM_FILENAME/zzz/pre${1:-else}post/}", &main).text,
            "preelsepost"
        );
        // A matching regex with an unmatched optional group uses the else branch.
        assert_eq!(
            expand_snippet(r"${TM_FILENAME/(main)(x)?/${2:-none}/}", &main).text,
            "none.rs"
        );
        // + branch prints only on a non-empty capture; plain else prints on empty.
        assert_eq!(
            expand_snippet(r"${TM_FILENAME/(main)/${1:+present}${2:-absent}/}", &main).text,
            "presentabsent.rs"
        );
        // Escaped slash in the format string and literal dollars.
        assert_eq!(
            expand_snippet(r"${TM_FILENAME/(main)/a\/b $$ $1/}", &main).text,
            "a/b $$ main.rs"
        );
    }

    #[test]
    fn malformed_or_invalid_transforms_degrade_to_the_variable_value() {
        let ctx = fixed_context();
        assert_eq!(
            expand_snippet("${TM_FILENAME/([/replacement/}", &ctx).text,
            "main.rs"
        );
        assert_eq!(
            expand_snippet("${TM_FILENAME/unterminated", &ctx).text,
            "main.rs"
        );
        assert_eq!(
            expand_snippet("${TM_FILENAME/(main)/${1:/unknowncase}/}", &ctx).text,
            "main.rs"
        );
        assert_eq!(
            expand_snippet("${TM_FILENAME/(main)/$1/${1:bad/}", &ctx).text,
            "main.rs"
        );
    }

    #[test]
    fn mirrors_record_every_occurrence_of_a_tabstop() {
        let expanded = expand_snippet("let ${1:value} = $1; // $1$0", &fixed_context());
        assert_eq!(expanded.text, "let value = value; // value");
        assert_eq!(expanded.stops.len(), 2);
        let stop = &expanded.stops[0];
        assert_eq!(stop.index, 1);
        assert_eq!((stop.start, stop.end), (4, 9));
        assert!(stop.select_text);
        assert_eq!(
            stop.mirrors,
            vec![
                SnippetMirror { start: 12, end: 17 },
                SnippetMirror { start: 22, end: 27 }
            ]
        );
        assert_eq!(
            (expanded.stops[1].start, expanded.stops[1].end),
            (27, 27),
            "implicit $0 follows the last mirrored placeholder"
        );

        let indented = indent_multiline_snippet(
            &expand_snippet("fn f() {\n  let ${1:x} = $1;\n}", &fixed_context()),
            "    ",
        );
        assert_eq!(indented.stops[0].mirrors.len(), 1);
        let mirror = indented.stops[0].mirrors[0];
        assert_eq!(
            indented
                .text
                .chars()
                .skip(mirror.start)
                .take(mirror.end - mirror.start)
                .collect::<String>(),
            "x"
        );
    }
}
