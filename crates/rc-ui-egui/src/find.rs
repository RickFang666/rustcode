//! 查找/替换状态机，与具体 UI 后端无关。
//!
//! 匹配结果只在查询或文档变化时刷新，避免每帧扫描全文。

use std::ops::Range;

use rc_core::{BufferSearchOptions, Edit, TextBuffer, Transaction};

/// 查找/替换状态。
#[derive(Debug, Clone, Default)]
pub struct FindReplaceState {
    pub visible: bool,
    pub replace_visible: bool,
    pub query: String,
    pub replacement: String,
    pub case_insensitive: bool,
    pub whole_word: bool,
    /// Interpret the query as a regular expression instead of escaped literal text.
    pub regex: bool,
    /// Preserve the matched text's all-upper / title / lower case on replacement.
    pub preserve_case: bool,
    /// Restrict matches to the captured primary selection range.
    pub in_selection: bool,
    pub error: Option<String>,
    matches: Vec<Range<usize>>,
    selected: Option<usize>,
    scope: Option<Range<usize>>,
    /// `editor.wordSeparators` snapshot used for whole-word matching.
    word_separators: Option<String>,
}

impl FindReplaceState {
    /// Open panel and compute the first batch of results.
    pub fn open(&mut self, replace: bool, buffer: &TextBuffer, cursor: usize) {
        self.open_with_word_separators(replace, buffer, cursor, None);
    }

    pub fn open_with_word_separators(
        &mut self,
        replace: bool,
        buffer: &TextBuffer,
        cursor: usize,
        word_separators: Option<&str>,
    ) {
        self.visible = true;
        self.replace_visible = replace;
        self.refresh_with_word_separators(buffer, cursor, word_separators);
    }

    pub fn close(&mut self) {
        self.visible = false;
    }

    /// Capture the current primary selection as the one-shot search scope.
    pub fn enable_selection_scope(&mut self, range: Range<usize>) {
        if range.start < range.end {
            self.scope = Some(range);
            self.in_selection = true;
        } else {
            self.scope = None;
            self.in_selection = false;
            self.matches.clear();
            self.selected = None;
            self.error = Some("The selection is empty; cannot search only in the selection".into());
        }
    }

    pub fn disable_selection_scope(&mut self) {
        self.in_selection = false;
        self.scope = None;
        self.error = None;
    }

    pub fn scope(&self) -> Option<Range<usize>> {
        self.scope.clone()
    }

    /// Refresh matches after query/options or document changes. Invalid regex
    /// patterns are reported through `error` and produce no matches.
    pub fn refresh(&mut self, buffer: &TextBuffer, cursor: usize) {
        self.refresh_with_word_separators(buffer, cursor, None);
    }

    /// Refresh matches while applying VS Code `editor.wordSeparators` for
    /// whole-word filtering. Passing `None` keeps the legacy `\b` behavior.
    pub fn refresh_with_word_separators(
        &mut self,
        buffer: &TextBuffer,
        cursor: usize,
        word_separators: Option<&str>,
    ) {
        self.word_separators = word_separators.map(str::to_string);
        if self.query.is_empty() {
            self.matches.clear();
            self.selected = None;
            self.error = None;
            return;
        }
        let options = BufferSearchOptions {
            case_insensitive: self.case_insensitive,
            whole_word: self.whole_word,
            regex: self.regex,
            max_results: None,
        };
        match buffer.try_find_all_with_word_separators(
            &self.query,
            &options,
            if self.whole_word {
                word_separators
            } else {
                None
            },
        ) {
            Ok(mut matches) => {
                self.error = None;
                if self.in_selection {
                    let scope = self.scope.clone();
                    matches.retain(|range| {
                        scope.as_ref().is_some_and(|scope| {
                            range.start >= scope.start && range.end <= scope.end
                        })
                    });
                }
                self.matches = matches;
            }
            Err(error) => {
                self.error = Some(error.to_string());
                self.matches.clear();
            }
        }
        self.selected = self.nearest_match(cursor);
    }

    fn nearest_match(&self, cursor: usize) -> Option<usize> {
        if self.matches.is_empty() {
            return None;
        }
        if let Some(index) = self
            .matches
            .iter()
            .position(|range| cursor >= range.start && cursor <= range.end)
        {
            return Some(index);
        }
        Some(
            self.matches
                .iter()
                .position(|range| range.start >= cursor)
                .unwrap_or(0),
        )
    }

    pub fn matches(&self) -> &[Range<usize>] {
        &self.matches
    }

    pub fn selected_index(&self) -> Option<usize> {
        self.selected
    }

    pub fn selected_range(&self) -> Option<Range<usize>> {
        self.selected
            .and_then(|index| self.matches.get(index).cloned())
    }

    /// Select the next match, wrapping at the end.
    pub fn select_next(&mut self) -> Option<Range<usize>> {
        if self.matches.is_empty() {
            self.selected = None;
            return None;
        }
        let next = self
            .selected
            .map(|index| (index + 1) % self.matches.len())
            .unwrap_or(0);
        self.selected = Some(next);
        self.selected_range()
    }

    /// Select the previous match, wrapping at the start.
    pub fn select_previous(&mut self) -> Option<Range<usize>> {
        if self.matches.is_empty() {
            self.selected = None;
            return None;
        }
        let previous = self
            .selected
            .map(|index| (index + self.matches.len() - 1) % self.matches.len())
            .unwrap_or(0);
        self.selected = Some(previous);
        self.selected_range()
    }

    fn replacement_for_match(&self, matched: &str) -> String {
        let replacement = if self.regex {
            self.compile_regex()
                .ok()
                .and_then(|regex| regex.captures(matched))
                .map(|captures| {
                    let mut expanded = String::new();
                    captures.expand(&self.replacement, &mut expanded);
                    expanded
                })
                .unwrap_or_else(|| self.replacement.clone())
        } else {
            self.replacement.clone()
        };
        if self.preserve_case {
            preserve_case(matched, &replacement)
        } else {
            replacement
        }
    }

    fn compile_regex(&self) -> Result<regex::Regex, regex::Error> {
        // Whole-word boundaries are applied while finding matches; replacement
        // capture expansion always compiles the original query expression.
        regex::RegexBuilder::new(&self.query)
            .case_insensitive(self.case_insensitive)
            .build()
    }

    fn adjust_scope_after_replace(&mut self, range: &Range<usize>, delta: isize) {
        if !self.in_selection {
            return;
        }
        if let Some(scope) = self.scope.as_mut() {
            if range.end <= scope.end {
                scope.end = (scope.end as isize + delta).max(scope.start as isize) as usize;
            }
        }
    }

    /// Replace the current match and select the next one. The returned
    /// transaction can be undone as one step.
    pub fn replace_current(&mut self, buffer: &mut TextBuffer) -> Option<Transaction> {
        let range = self.selected_range()?;
        let matched = buffer.text_range(range.clone());
        let replacement = self.replacement_for_match(&matched);
        let delta = replacement.chars().count() as isize - matched.chars().count() as isize;
        let next_offset = (range.start as isize + replacement.chars().count() as isize) as usize;
        let tx = buffer.replace_range(range.clone(), &replacement);
        self.adjust_scope_after_replace(&range, delta);
        let separators = self.word_separators.clone();
        self.refresh_with_word_separators(buffer, next_offset, separators.as_deref());
        Some(tx)
    }

    /// Replace all matches in a single transaction.
    pub fn replace_all(&mut self, buffer: &mut TextBuffer) -> Option<Transaction> {
        if self.matches.is_empty() {
            return None;
        }
        let mut total_delta = 0isize;
        let edits = self
            .matches
            .iter()
            .map(|range| {
                let matched = buffer.text_range(range.clone());
                let replacement = self.replacement_for_match(&matched);
                total_delta +=
                    replacement.chars().count() as isize - matched.chars().count() as isize;
                Edit::replace(range.start, range.end, matched, replacement)
            })
            .collect();
        let tx = Transaction::from_edits(edits);
        buffer.apply(&tx);
        if let Some(scope) = self.scope.as_ref() {
            if self.in_selection {
                let start = scope.start;
                let end = (scope.end as isize + total_delta).max(start as isize) as usize;
                self.scope = Some(start..end);
            }
        }
        let separators = self.word_separators.clone();
        self.refresh_with_word_separators(buffer, 0, separators.as_deref());
        Some(tx)
    }
}

fn preserve_case(matched: &str, replacement: &str) -> String {
    let letters: Vec<char> = matched.chars().filter(|ch| ch.is_alphabetic()).collect();
    if letters.is_empty() {
        return replacement.to_string();
    }
    if letters.iter().all(|ch| ch.is_uppercase()) {
        return replacement.to_uppercase();
    }
    let first_upper = letters.first().is_some_and(|ch| ch.is_uppercase());
    let rest_lower = letters.iter().skip(1).all(|ch| ch.is_lowercase());
    if first_upper && rest_lower {
        let mut out = String::new();
        let mut changed = false;
        for ch in replacement.chars() {
            if !changed && ch.is_alphabetic() {
                out.extend(ch.to_uppercase());
                changed = true;
            } else {
                out.extend(ch.to_lowercase());
            }
        }
        return out;
    }
    replacement.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buffer() -> TextBuffer {
        TextBuffer::from_str("a cat\nanother cat\nCAT\n")
    }

    #[test]
    fn refresh_navigation_and_wrap() {
        let buf = buffer();
        let mut state = FindReplaceState {
            query: "cat".into(),
            ..Default::default()
        };
        state.open(false, &buf, 0);
        assert_eq!(state.match_count_for_test(), 2);
        assert_eq!(state.selected_range(), Some(2..5));
        state.select_next();
        assert_eq!(state.selected_range(), Some(14..17));
        state.select_next();
        assert_eq!(state.selected_range(), Some(2..5));
        state.select_previous();
        assert_eq!(state.selected_range(), Some(14..17));
    }

    #[test]
    fn case_insensitive_and_whole_word() {
        let buf = buffer();
        let mut state = FindReplaceState {
            query: "cat".into(),
            case_insensitive: true,
            whole_word: true,
            ..Default::default()
        };
        state.open(false, &buf, 0);
        assert_eq!(state.matches().len(), 3);
    }

    #[test]
    fn replace_current_advances_and_undoes() {
        let mut buf = buffer();
        let mut state = FindReplaceState {
            query: "cat".into(),
            replacement: "dog".into(),
            ..Default::default()
        };
        state.open(true, &buf, 0);
        let tx = state.replace_current(&mut buf).unwrap();
        assert_eq!(buf.to_string(), "a dog\nanother cat\nCAT\n");
        assert_eq!(state.selected_range(), Some(14..17));
        buf.revert(&tx);
        assert_eq!(buf.to_string(), "a cat\nanother cat\nCAT\n");
    }

    #[test]
    fn replace_all_is_one_transaction() {
        let mut buf = buffer();
        let mut state = FindReplaceState {
            query: "cat".into(),
            replacement: "动物".into(),
            case_insensitive: true,
            ..Default::default()
        };
        state.open(true, &buf, 0);
        let tx = state.replace_all(&mut buf).unwrap();
        assert_eq!(buf.to_string(), "a 动物\nanother 动物\n动物\n");
        assert!(state.matches().is_empty());
        buf.revert(&tx);
        assert_eq!(buf.to_string(), "a cat\nanother cat\nCAT\n");
    }

    #[test]
    fn empty_query_never_edits() {
        let mut buf = buffer();
        let mut state = FindReplaceState::default();
        state.open(true, &buf, 0);
        assert!(state.replace_current(&mut buf).is_none());
        assert!(state.replace_all(&mut buf).is_none());
    }

    #[test]
    fn regex_mode_expands_captures_and_reports_invalid_patterns() {
        let mut buf = TextBuffer::from_str("x-12 and y-345\n");
        let mut state = FindReplaceState {
            query: r"([a-z])-(\d+)".into(),
            replacement: "$2:$1".into(),
            regex: true,
            ..Default::default()
        };
        state.open(true, &buf, 0);
        assert!(state.error.is_none());
        assert_eq!(state.matches().len(), 2);
        let tx = state.replace_all(&mut buf).unwrap();
        assert_eq!(buf.to_string(), "12:x and 345:y\n");
        buf.revert(&tx);
        assert_eq!(buf.to_string(), "x-12 and y-345\n");

        state.query = "([a-z".into();
        state.refresh(&buf, 0);
        assert!(state
            .error
            .as_deref()
            .is_some_and(|error| error.contains("regex")));
        assert!(state.matches().is_empty());
        assert!(state.replace_all(&mut buf).is_none());
    }

    #[test]
    fn preserve_case_maps_upper_title_and_lower_matches() {
        let mut buf = TextBuffer::from_str("cat Cat CAT concat\n");
        let mut state = FindReplaceState {
            query: "cat".into(),
            replacement: "dog".into(),
            case_insensitive: true,
            whole_word: true,
            preserve_case: true,
            ..Default::default()
        };
        state.open(true, &buf, 0);
        state.replace_all(&mut buf).unwrap();
        assert_eq!(buf.to_string(), "dog Dog DOG concat\n");
        assert_eq!(preserve_case("Item", "new-value"), "New-value");
        assert_eq!(preserve_case("ITEM", "new-value"), "NEW-VALUE");
        assert_eq!(preserve_case("item", "New-Value"), "New-Value");
    }

    #[test]
    fn selection_scope_restricts_matches_and_tracks_replacement_growth() {
        let mut buf = TextBuffer::from_str("cat cat cat\n");
        let mut state = FindReplaceState {
            query: "cat".into(),
            replacement: "kitten".into(),
            ..Default::default()
        };
        state.enable_selection_scope(4..11);
        state.open(true, &buf, 0);
        assert_eq!(state.matches(), &[4..7, 8..11]);
        let tx = state.replace_all(&mut buf).unwrap();
        assert_eq!(buf.to_string(), "cat kitten kitten\n");
        assert_eq!(state.scope(), Some(4..17));
        assert_eq!(state.matches().len(), 0, "kitten no longer matches cat");
        state.query = "kitten".into();
        state.refresh(&buf, 0);
        assert_eq!(
            state.matches().len(),
            2,
            "shifted selection scope still contains replacements"
        );
        buf.revert(&tx);
        assert_eq!(buf.to_string(), "cat cat cat\n");
    }

    impl FindReplaceState {
        fn match_count_for_test(&self) -> usize {
            self.matches.len()
        }
    }

    #[test]
    fn whole_word_search_uses_word_separators_and_replace_all_refreshes_with_them() {
        let mut buffer = TextBuffer::from_str("foo-bar foo foobar");
        let mut state = FindReplaceState {
            query: "foo".into(),
            replacement: "FOO".into(),
            whole_word: true,
            case_insensitive: true,
            ..Default::default()
        };
        state.refresh_with_word_separators(&buffer, 0, Some(""));
        assert_eq!(state.matches().len(), 1);
        assert_eq!(state.matches()[0], 8..11);
        state.refresh_with_word_separators(&buffer, 0, Some("- "));
        assert_eq!(state.matches(), &[0..3, 8..11]);
        let transaction = state.replace_all(&mut buffer).expect("replace all");
        assert_eq!(transaction.edits.len(), 2);
        assert_eq!(buffer.to_string(), "FOO-bar FOO foobar");
        assert_eq!(state.matches(), &[0..3, 8..11]);

        state.query = "FOO-bar".into();
        state.replacement = "x".into();
        state.refresh_with_word_separators(&buffer, 0, Some("- "));
        assert_eq!(state.matches().len(), 1);
        assert_eq!(state.matches()[0], 0..7);
        state
            .replace_all(&mut buffer)
            .expect("hyphenated whole word");
        assert_eq!(buffer.to_string(), "x FOO foobar");
    }
}
