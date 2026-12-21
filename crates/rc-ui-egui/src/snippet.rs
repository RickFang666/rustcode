//! LSP/TextMate snippet expansion for completion items.
//!
//! Supports tabstops, default placeholders, choices, nested placeholders,
//! escaped metacharacters and common TextMate variables. Expansion is a
//! single linear pass with no regular expressions; positions are stored as
//! character offsets so Unicode text maps directly onto `rc-core` buffers.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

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

/// One navigable tab stop in expanded snippet text, in character offsets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnippetStop {
    pub index: u32,
    pub start: usize,
    pub end: usize,
    /// Whether entering this stop should select its placeholder text.
    pub select_text: bool,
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
            SnippetStop {
                index: stop.index,
                start,
                end,
                select_text: stop.select_text,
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
                    self.skip_transformation();
                    if let Some(value) = self.context.variable_value(&name) {
                        self.push_str(&value);
                    }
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

    fn skip_transformation(&mut self) {
        let mut nested_braces = 0usize;
        while let Some(ch) = self.next() {
            match ch {
                '\\' => {
                    let _ = self.next();
                }
                '{' => nested_braces += 1,
                '}' if nested_braces == 0 => break,
                '}' => nested_braces -= 1,
                _ => {}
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

        let mut first_by_index: BTreeMap<u32, RawStop> = BTreeMap::new();
        for stop in &self.stops {
            first_by_index.entry(stop.index).or_insert(*stop);
        }
        let final_stop = first_by_index.remove(&0);
        let mut ordered: Vec<RawStop> = first_by_index.into_values().collect();
        ordered.sort_by_key(|stop| stop.index);
        if let Some(final_stop) = final_stop {
            ordered.push(final_stop);
        }

        let all_stops = ordered.clone();
        let stops = ordered
            .into_iter()
            .map(|stop| {
                let contains_nested = all_stops.iter().any(|other| {
                    other.index != 0
                        && other.index != stop.index
                        && other.start >= stop.start
                        && other.end <= stop.end
                        && (other.start > stop.start || other.end < stop.end)
                });
                SnippetStop {
                    index: stop.index,
                    start: stop.start,
                    end: stop.end,
                    select_text: stop.end > stop.start && !contains_nested,
                }
            })
            .collect();
        ExpandedSnippet {
            text: self.text,
            stops,
        }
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
}
