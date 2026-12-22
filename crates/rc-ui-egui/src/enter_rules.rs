//! Pure language-aware Enter/indentation planner.
//!
//! The planner evaluates `onEnterRules` in declaration order, falls back to
//! VS Code-style bracket indentation, and then applies language
//! `indentationRules` (or the legacy `:`/`=>` heuristic) without mutating the
//! buffer. All edits for every selection are returned as one transaction.

use std::cell::RefCell;
use std::collections::HashMap;

use rc_core::{Edit, TextBuffer, Transaction};
use rc_ext::{
    CharacterPair, EnterAction, IndentAction, IndentationRules, LanguageConfigurationContribution,
    LanguageConfigurationField,
};
use rc_syntax::HighlightKind;

use crate::brackets::default_bracket_pairs;
use crate::line_ops::{IndentConfig, LineSelection};

/// Read-only bridge from the indentation planner to syntax highlighting.
/// Returning one optional kind per character lets the planner strip configured
/// bracket tokens from string/comment/regex spans without coupling pure tests
/// to a rendered editor view.
pub(super) trait IndentationSyntax {
    fn highlight_kinds_for_line(
        &self,
        line: usize,
        line_char_count: usize,
    ) -> Vec<Option<HighlightKind>>;
}

struct IndentationSource<'a> {
    buffer: &'a TextBuffer,
    tokens: Vec<Vec<char>>,
    syntax: Option<&'a dyn IndentationSyntax>,
    cache: RefCell<HashMap<usize, String>>,
}

impl<'a> IndentationSource<'a> {
    fn new(
        buffer: &'a TextBuffer,
        brackets: &[CharacterPair],
        syntax: Option<&'a dyn IndentationSyntax>,
    ) -> Self {
        Self {
            buffer,
            tokens: bracket_tokens(brackets),
            syntax,
            cache: RefCell::new(HashMap::new()),
        }
    }

    fn raw_line(&self, line: usize) -> String {
        self.buffer.line_text(line)
    }

    fn processed_line(&self, line: usize) -> String {
        if let Some(cached) = self.cache.borrow().get(&line) {
            return cached.clone();
        }
        let raw = self.buffer.line_text(line);
        let processed = self.process_segment(line, raw.chars().count(), &raw, 0);
        self.cache.borrow_mut().insert(line, processed.clone());
        processed
    }

    fn process_segment(
        &self,
        line: usize,
        full_line_len: usize,
        text: &str,
        start_column: usize,
    ) -> String {
        let Some(syntax) = self.syntax else {
            return text.to_string();
        };
        if self.tokens.is_empty() {
            return text.to_string();
        }
        let kinds = syntax.highlight_kinds_for_line(line, full_line_len);
        let end = start_column
            .saturating_add(text.chars().count())
            .min(kinds.len());
        let start = start_column.min(end);
        processed_indentation_text(text, &kinds[start..end], &self.tokens)
    }
}

fn bracket_tokens(brackets: &[CharacterPair]) -> Vec<Vec<char>> {
    let mut tokens: Vec<Vec<char>> = brackets
        .iter()
        .flat_map(|pair| [pair.open.as_str(), pair.close.as_str()])
        .filter(|token| !token.is_empty())
        .map(|token| token.chars().collect())
        .collect();
    tokens.sort_by(|left, right| right.len().cmp(&left.len()).then_with(|| left.cmp(right)));
    tokens.dedup();
    tokens
}

fn is_ignored_indentation_kind(kind: HighlightKind) -> bool {
    matches!(
        kind,
        HighlightKind::String | HighlightKind::Comment | HighlightKind::Regex
    )
}

fn processed_indentation_text(
    text: &str,
    kinds: &[Option<HighlightKind>],
    tokens: &[Vec<char>],
) -> String {
    if tokens.is_empty()
        || !kinds
            .iter()
            .flatten()
            .copied()
            .any(is_ignored_indentation_kind)
    {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let ignored = |index: usize| {
        kinds
            .get(index)
            .copied()
            .flatten()
            .is_some_and(is_ignored_indentation_kind)
    };
    let mut output = String::with_capacity(text.len());
    let mut index = 0;
    while index < chars.len() {
        if ignored(index) {
            let matched = tokens.iter().find(|token| {
                let end = index + token.len();
                end <= chars.len()
                    && token
                        .iter()
                        .enumerate()
                        .all(|(offset, ch)| chars[index + offset] == *ch && ignored(index + offset))
            });
            if let Some(token) = matched {
                index += token.len();
                continue;
            }
        }
        output.push(chars[index]);
        index += 1;
    }
    output
}

#[derive(Debug, Clone)]
pub(super) struct EnterPlan {
    /// One atomic replacement per accepted selection.
    pub transaction: Transaction,
    /// Post-edit caret for the primary selection.
    pub primary: usize,
    /// Post-edit carets for extra selections (the primary is kept separate).
    pub extras: Vec<usize>,
}

/// Plan Enter for every selection using the active language configuration.
#[cfg(test)]
pub(super) fn plan_enter(
    buffer: &TextBuffer,
    selections: &[LineSelection],
    indent: &IndentConfig,
    configuration: Option<&LanguageConfigurationContribution>,
) -> EnterPlan {
    plan_enter_impl(buffer, selections, indent, configuration, None)
}

/// Plan Enter while stripping configured brackets from string/comment/regex
/// spans before evaluating on-enter, bracket and indentation rules.
pub(super) fn plan_enter_with_syntax(
    buffer: &TextBuffer,
    selections: &[LineSelection],
    indent: &IndentConfig,
    configuration: Option<&LanguageConfigurationContribution>,
    syntax: &dyn IndentationSyntax,
) -> EnterPlan {
    plan_enter_impl(buffer, selections, indent, configuration, Some(syntax))
}

fn plan_enter_impl(
    buffer: &TextBuffer,
    selections: &[LineSelection],
    indent: &IndentConfig,
    configuration: Option<&LanguageConfigurationContribution>,
    syntax: Option<&dyn IndentationSyntax>,
) -> EnterPlan {
    let len = buffer.len_chars();
    let mut accepted: Vec<LineSelection> = Vec::new();
    for &raw in selections {
        let mut selection = raw;
        selection.start = raw.start.min(len);
        selection.end = raw.end.min(len).max(selection.start);
        if accepted
            .iter()
            .any(|existing| selections_conflict(existing, &selection))
        {
            continue;
        }
        accepted.push(selection);
    }
    if accepted.is_empty() {
        return EnterPlan {
            transaction: Transaction::new(),
            primary: 0,
            extras: Vec::new(),
        };
    }
    accepted.sort_by_key(|selection| (selection.start, selection.end));

    let brackets = match configuration {
        Some(config)
            if config.provides(LanguageConfigurationField::Brackets)
                || !config.brackets.is_empty() =>
        {
            config.brackets.as_slice()
        }
        _ => default_bracket_pairs(),
    };
    let source = IndentationSource::new(buffer, brackets, syntax);
    let mut edits = Vec::with_capacity(accepted.len());
    let mut extras = Vec::new();
    let mut primary = None;
    let mut shift = 0isize;

    for selection in accepted {
        let (replacement, cursor_in_replacement) =
            enter_replacement(&source, selection, indent, configuration, brackets);
        let old = buffer.text_range(selection.start..selection.end);
        let old_len = old.chars().count();
        let new_len = replacement.chars().count();
        let new_start = (selection.start as isize + shift).max(0) as usize;
        let caret = new_start + cursor_in_replacement;
        if selection.primary && primary.is_none() {
            primary = Some(caret);
        } else {
            extras.push(caret);
        }
        shift += new_len as isize - old_len as isize;
        edits.push(Edit::replace(
            selection.start,
            selection.end,
            old,
            replacement,
        ));
    }

    let primary = primary.unwrap_or_else(|| {
        if extras.is_empty() {
            0
        } else {
            extras.remove(0)
        }
    });
    EnterPlan {
        transaction: Transaction::from_edits(edits),
        primary,
        extras,
    }
}

/// Plan indentation adjustment plus character insertion when typing a token
/// newly makes a line match `decreaseIndentPattern`.
#[derive(Debug, Clone)]
pub(super) struct TypeIndentPlan {
    pub transaction: Transaction,
    pub primary: usize,
    pub extras: Vec<usize>,
}

/// Return `None` when any caret does not qualify so the caller can take the
/// normal literal insertion path, matching VS Code's all-or-nothing
/// `AutoIndentOperation`. Every qualifying caret shares one transaction and
/// has its leading indentation replaced while preserving text before the
/// caret and any suffix after it.
#[cfg(test)]
pub(super) fn plan_decrease_indent_on_type(
    buffer: &TextBuffer,
    selections: &[LineSelection],
    typed: char,
    indent: &IndentConfig,
    rules: &IndentationRules,
) -> Option<TypeIndentPlan> {
    plan_decrease_indent_on_type_impl(
        buffer,
        selections,
        typed,
        indent,
        rules,
        default_bracket_pairs(),
        None,
    )
}

/// Syntax-aware variant of the raw-text decrease-indent helper.
pub(super) fn plan_decrease_indent_on_type_with_syntax(
    buffer: &TextBuffer,
    selections: &[LineSelection],
    typed: char,
    indent: &IndentConfig,
    rules: &IndentationRules,
    brackets: &[CharacterPair],
    syntax: &dyn IndentationSyntax,
) -> Option<TypeIndentPlan> {
    plan_decrease_indent_on_type_impl(
        buffer,
        selections,
        typed,
        indent,
        rules,
        brackets,
        Some(syntax),
    )
}

fn plan_decrease_indent_on_type_impl(
    buffer: &TextBuffer,
    selections: &[LineSelection],
    typed: char,
    indent: &IndentConfig,
    rules: &IndentationRules,
    brackets: &[CharacterPair],
    syntax: Option<&dyn IndentationSyntax>,
) -> Option<TypeIndentPlan> {
    if selections.is_empty() {
        return None;
    }
    let source = IndentationSource::new(buffer, brackets, syntax);
    let mut edits = Vec::with_capacity(selections.len());
    let mut lines = Vec::with_capacity(selections.len());
    for selection in selections {
        if selection.start != selection.end {
            return None;
        }
        let point = buffer.char_to_point(selection.start);
        let line = point.line as usize;
        if lines.contains(&line) {
            return None;
        }
        let line_text = buffer.line_text(line);
        let line_len = line_text.chars().count();
        let column = point.column as usize;
        let raw_before: String = line_text.chars().take(column).collect();
        let raw_after: String = line_text.chars().skip(column).collect();
        let before = source.process_segment(line, line_len, &raw_before, 0);
        let after = source.process_segment(line, line_len, &raw_after, column);
        let old_context = format!("{before}{after}");
        if rules.decrease_indent_pattern.is_match(&old_context) {
            return None;
        }
        let mut new_context = before;
        new_context.push(typed);
        new_context.push_str(&after);
        if !rules.decrease_indent_pattern.is_match(&new_context) {
            return None;
        }

        let inherited = inherit_indent_for_line(&source, line, rules, false, None)?;
        let mut new_indent = inherited.indentation;
        if inherited.action != IndentAction::Indent {
            new_indent = outdent_indent(&new_indent, indent);
        }

        // VS Code aborts the whole auto-indent typing operation when the
        // computed indentation is already equal to the indentation at the
        // caret; the regular typing command then inserts the character.
        let leading_len = leading_whitespace(&line_text).chars().count();
        let current_indent: String = line_text.chars().take(leading_len.min(column)).collect();
        if new_indent == current_indent {
            return None;
        }

        // Replace from the line start through the caret. Text between the
        // leading whitespace and a mid-line caret is preserved, as is any
        // suffix after the caret.
        let middle: String = if column > leading_len {
            line_text
                .chars()
                .skip(leading_len)
                .take(column - leading_len)
                .collect()
        } else {
            String::new()
        };
        let mut replacement = new_indent;
        replacement.push_str(&middle);
        replacement.push(typed);
        lines.push(line);
        edits.push((
            buffer.line_to_char(line),
            selection.start,
            replacement,
            0,
            selection.primary,
        ));
    }
    Some(finish_type_indent_plan(buffer, edits))
}

/// Plan VS Code's `getIndentActionForType` special case for typing an
/// auto-closing opener on a whitespace-only line immediately after an
/// `indentNextLinePattern` header. The inherited indentation is returned
/// without adding another indentation unit because the typed opener itself
/// starts the new block. When `auto_close` is present, its closer is appended
/// and every caret is placed between the typed opener and closer in the same
/// transaction.
#[cfg(test)]
pub(super) fn plan_indent_next_line_on_type(
    buffer: &TextBuffer,
    selections: &[LineSelection],
    typed: char,
    indent: &IndentConfig,
    rules: &IndentationRules,
    auto_close: Option<&str>,
) -> Option<TypeIndentPlan> {
    plan_indent_next_line_on_type_impl(
        buffer,
        selections,
        typed,
        indent,
        rules,
        auto_close,
        default_bracket_pairs(),
        None,
    )
}

/// Syntax-aware variant of the raw-text indent-next helper.
#[allow(clippy::too_many_arguments)]
pub(super) fn plan_indent_next_line_on_type_with_syntax(
    buffer: &TextBuffer,
    selections: &[LineSelection],
    typed: char,
    indent: &IndentConfig,
    rules: &IndentationRules,
    auto_close: Option<&str>,
    brackets: &[CharacterPair],
    syntax: &dyn IndentationSyntax,
) -> Option<TypeIndentPlan> {
    plan_indent_next_line_on_type_impl(
        buffer,
        selections,
        typed,
        indent,
        rules,
        auto_close,
        brackets,
        Some(syntax),
    )
}

#[allow(clippy::too_many_arguments)]
fn plan_indent_next_line_on_type_impl(
    buffer: &TextBuffer,
    selections: &[LineSelection],
    typed: char,
    indent: &IndentConfig,
    rules: &IndentationRules,
    auto_close: Option<&str>,
    brackets: &[CharacterPair],
    syntax: Option<&dyn IndentationSyntax>,
) -> Option<TypeIndentPlan> {
    if selections.is_empty() {
        return None;
    }
    let indent_next_pattern = rules.indent_next_line_pattern.as_ref()?;
    let close = auto_close.unwrap_or_default();
    let close_len = close.chars().count();
    let source = IndentationSource::new(buffer, brackets, syntax);
    let mut edits = Vec::with_capacity(selections.len());
    let mut lines = Vec::with_capacity(selections.len());

    for selection in selections {
        if selection.start != selection.end {
            return None;
        }
        let point = buffer.char_to_point(selection.start);
        let line = point.line as usize;
        if line == 0 || lines.contains(&line) {
            return None;
        }
        let line_text = buffer.line_text(line);
        let line_len = line_text.chars().count();
        let column = point.column as usize;
        let raw_before: String = line_text.chars().take(column).collect();
        let raw_after: String = line_text.chars().skip(column).collect();
        let before = source.process_segment(line, line_len, &raw_before, 0);
        let after = source.process_segment(line, line_len, &raw_after, column);
        let processed_line = format!("{before}{after}");
        if !processed_line.chars().all(char::is_whitespace) {
            return None;
        }
        let previous_line = source.processed_line(line - 1);
        if !indent_next_pattern.is_match(&previous_line) {
            return None;
        }

        let mut new_context = before;
        new_context.push(typed);
        new_context.push_str(&after);
        if !rules.increase_indent_pattern.is_match(&new_context) {
            return None;
        }

        let inherited = inherit_indent_for_line(&source, line, rules, false, None)?;
        let actual_indentation = leading_whitespace(&line_text);
        let inferred_indentation = shift_indent(&inherited.indentation, indent);
        if inferred_indentation != actual_indentation {
            return None;
        }

        let mut replacement = inherited.indentation;
        replacement.push(typed);
        replacement.push_str(close);
        lines.push(line);
        edits.push((
            buffer.line_to_char(line),
            selection.start,
            replacement,
            close_len,
            selection.primary,
        ));
    }

    Some(finish_type_indent_plan(buffer, edits))
}

fn finish_type_indent_plan(
    buffer: &TextBuffer,
    mut edits: Vec<(usize, usize, String, usize, bool)>,
) -> TypeIndentPlan {
    edits.sort_by_key(|edit| edit.0);
    let mut transaction_edits = Vec::with_capacity(edits.len());
    let mut extras = Vec::new();
    let mut primary = None;
    let mut shift = 0isize;
    for (start, end, new_text, caret_before_end, is_primary) in edits {
        let old_text = buffer.text_range(start..end);
        let old_len = old_text.chars().count();
        let new_len = new_text.chars().count();
        let new_start = (start as isize + shift).max(0) as usize;
        let caret = new_start + new_len.saturating_sub(caret_before_end);
        if is_primary && primary.is_none() {
            primary = Some(caret);
        } else {
            extras.push(caret);
        }
        shift += new_len as isize - old_len as isize;
        transaction_edits.push(Edit::replace(start, end, old_text, new_text));
    }
    let primary = primary.unwrap_or_else(|| {
        if extras.is_empty() {
            0
        } else {
            extras.remove(0)
        }
    });
    TypeIndentPlan {
        transaction: Transaction::from_edits(transaction_edits),
        primary,
        extras,
    }
}

fn selections_conflict(a: &LineSelection, b: &LineSelection) -> bool {
    if a.start == b.start && a.end == b.end {
        return true;
    }
    if a.start == a.end {
        return b.start < a.start && a.start < b.end;
    }
    if b.start == b.end {
        return a.start < b.start && b.start < a.end;
    }
    a.start < b.end && b.start < a.end
}

fn enter_replacement(
    source: &IndentationSource<'_>,
    selection: LineSelection,
    indent: &IndentConfig,
    configuration: Option<&LanguageConfigurationContribution>,
    brackets: &[CharacterPair],
) -> (String, usize) {
    let buffer = source.buffer;
    let start_point = buffer.char_to_point(selection.start);
    let end_point = buffer.char_to_point(selection.end);
    let start_line = start_point.line as usize;
    let end_line = end_point.line as usize;
    let start_line_text = buffer.line_text(start_line);
    let end_line_text = buffer.line_text(end_line);
    let start_line_len = start_line_text.chars().count();
    let end_line_len = end_line_text.chars().count();
    let raw_before: String = start_line_text
        .chars()
        .take(start_point.column as usize)
        .collect();
    let raw_after: String = end_line_text
        .chars()
        .skip(end_point.column as usize)
        .collect();
    let before_enter_text = source.process_segment(start_line, start_line_len, &raw_before, 0);
    let after_enter_text = source.process_segment(
        end_line,
        end_line_len,
        &raw_after,
        end_point.column as usize,
    );
    let previous_line_text = if start_line > 0 {
        source.processed_line(start_line - 1)
    } else {
        String::new()
    };
    let base_indent = leading_whitespace(&raw_before);
    let newline = buffer.newline();
    if let Some(config) = configuration {
        if let Some(action) = match_on_enter_rules(
            &config.on_enter_rules,
            &previous_line_text,
            &before_enter_text,
            &after_enter_text,
        ) {
            return build_replacement(newline, base_indent, action, indent);
        }
    }
    if let Some(action) = bracket_enter_action(brackets, &before_enter_text, &after_enter_text) {
        return build_replacement(newline, base_indent, action, indent);
    }
    if let Some(rules) = configuration.and_then(|config| config.indentation_rules.as_ref()) {
        let computed_indent = indentation_rule_enter_indent(
            source,
            start_line,
            &raw_before,
            &before_enter_text,
            &after_enter_text,
            rules,
            indent,
        );
        return build_replacement(
            newline,
            &computed_indent,
            EnterAction {
                indent_action: IndentAction::None,
                append_text: None,
                remove_text: 0,
            },
            indent,
        );
    }
    let action = if legacy_indent(&start_line_text) {
        EnterAction {
            indent_action: IndentAction::Indent,
            append_text: None,
            remove_text: 0,
        }
    } else {
        EnterAction {
            indent_action: IndentAction::None,
            append_text: None,
            remove_text: 0,
        }
    };
    build_replacement(newline, base_indent, action, indent)
}

fn match_on_enter_rules(
    rules: &[rc_ext::OnEnterRule],
    previous_line_text: &str,
    before_enter_text: &str,
    after_enter_text: &str,
) -> Option<EnterAction> {
    rules.iter().find_map(|rule| {
        if !rule.before_text.is_match(before_enter_text) {
            return None;
        }
        if rule
            .after_text
            .as_ref()
            .is_some_and(|pattern| !pattern.is_match(after_enter_text))
        {
            return None;
        }
        if rule
            .previous_line_text
            .as_ref()
            .is_some_and(|pattern| !pattern.is_match(previous_line_text))
        {
            return None;
        }
        Some(rule.action.clone())
    })
}

fn bracket_enter_action(
    brackets: &[CharacterPair],
    before_enter_text: &str,
    after_enter_text: &str,
) -> Option<EnterAction> {
    if !before_enter_text.trim().is_empty() && !after_enter_text.trim().is_empty() {
        for pair in brackets {
            if ends_with_open_bracket(before_enter_text, &pair.open)
                && starts_with_close_bracket(after_enter_text, &pair.close)
            {
                return Some(EnterAction {
                    indent_action: IndentAction::IndentOutdent,
                    append_text: None,
                    remove_text: 0,
                });
            }
        }
    }
    if !before_enter_text.trim().is_empty() {
        for pair in brackets {
            if ends_with_open_bracket(before_enter_text, &pair.open) {
                return Some(EnterAction {
                    indent_action: IndentAction::Indent,
                    append_text: None,
                    remove_text: 0,
                });
            }
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct InheritedIndent {
    indentation: String,
    action: IndentAction,
}

#[derive(Clone, Copy)]
struct LineOverride<'a> {
    line: usize,
    raw: &'a str,
    processed: &'a str,
}

fn indentation_rule_enter_indent(
    source: &IndentationSource<'_>,
    start_line: usize,
    raw_before_enter_text: &str,
    before_enter_text: &str,
    after_enter_text: &str,
    rules: &IndentationRules,
    indent: &IndentConfig,
) -> String {
    let override_line = LineOverride {
        line: start_line,
        raw: raw_before_enter_text,
        processed: before_enter_text,
    };
    let Some(inherited) =
        inherit_indent_for_line(source, start_line + 1, rules, true, Some(override_line))
    else {
        return leading_whitespace(raw_before_enter_text).to_string();
    };
    let mut computed = inherited.indentation;
    if inherited.action == IndentAction::Indent {
        computed = shift_indent(&computed, indent);
    }
    if rules.decrease_indent_pattern.is_match(after_enter_text) {
        computed = outdent_indent(&computed, indent);
    }
    computed
}

/// Mirrors VS Code's `getInheritIndentForLine` for the line immediately above
/// `target_line`. `override_line` substitutes the pre-Enter virtual content of
/// the edited line without allocating a temporary text model.
fn inherit_indent_for_line(
    source: &IndentationSource<'_>,
    target_line: usize,
    rules: &IndentationRules,
    honor_intentional_indent: bool,
    override_line: Option<LineOverride<'_>>,
) -> Option<InheritedIndent> {
    let raw_text = |line: usize| -> String {
        if let Some(overridden) = override_line {
            if line == overridden.line {
                return overridden.raw.to_string();
            }
        }
        source.raw_line(line)
    };
    let rule_text = |line: usize| -> String {
        if let Some(overridden) = override_line {
            if line == overridden.line {
                return overridden.processed.to_string();
            }
        }
        source.processed_line(line)
    };

    if target_line == 0 {
        return Some(InheritedIndent {
            indentation: String::new(),
            action: IndentAction::None,
        });
    }

    // If every line above the target is truly empty (not merely whitespace),
    // the first non-blank line starts at column zero.
    for line in (0..target_line).rev() {
        let text = raw_text(line);
        if !text.is_empty() {
            break;
        }
        if line == 0 {
            return Some(InheritedIndent {
                indentation: String::new(),
                action: IndentAction::None,
            });
        }
    }

    let preceding = (0..target_line).rev().find(|&line| {
        let raw = raw_text(line);
        if is_whitespace_only(&raw) {
            return false;
        }
        let processed = rule_text(line);
        !is_unindented_line(rules, &processed)
    })?;

    let preceding_raw = raw_text(preceding);
    let preceding_text = rule_text(preceding);
    let indentation = leading_whitespace(&preceding_raw).to_string();
    if rules.increase_indent_pattern.is_match(&preceding_text)
        || is_indent_next_line(rules, &preceding_text)
    {
        return Some(InheritedIndent {
            indentation,
            action: IndentAction::Indent,
        });
    }
    if rules.decrease_indent_pattern.is_match(&preceding_text) {
        return Some(InheritedIndent {
            indentation,
            action: IndentAction::None,
        });
    }
    if preceding == 0 {
        return Some(InheritedIndent {
            indentation,
            action: IndentAction::None,
        });
    }

    let previous_line = preceding - 1;
    let previous_text = rule_text(previous_line);
    let previous_increases = rules.increase_indent_pattern.is_match(&previous_text);
    let previous_decreases = rules.decrease_indent_pattern.is_match(&previous_text);
    let previous_indents_next = is_indent_next_line(rules, &previous_text);

    // The nearest valid line is the one-off body of an `indentNextLinePattern`
    // header. Its indentation is temporary, so collapse back to the header's
    // own inherited level once Enter is pressed after that body line.
    if !previous_increases && !previous_decreases && previous_indents_next {
        let stop_line = temporary_indent_base_line(source, previous_line, rules, override_line);
        let stop_raw = raw_text(stop_line);
        return Some(InheritedIndent {
            indentation: leading_whitespace(&stop_raw).to_string(),
            action: IndentAction::None,
        });
    }

    if honor_intentional_indent {
        return Some(InheritedIndent {
            indentation,
            action: IndentAction::None,
        });
    }

    // Honor the computed structure rather than manual whitespace: walk upward
    // until a structural line supplies the real base indentation.
    for line in (0..=preceding).rev() {
        let text = rule_text(line);
        if rules.increase_indent_pattern.is_match(&text) {
            let raw = raw_text(line);
            return Some(InheritedIndent {
                indentation: leading_whitespace(&raw).to_string(),
                action: IndentAction::Indent,
            });
        }
        if is_indent_next_line(rules, &text) {
            let stop_line = temporary_indent_base_line(source, line, rules, override_line);
            let stop_raw = raw_text(stop_line);
            return Some(InheritedIndent {
                indentation: leading_whitespace(&stop_raw).to_string(),
                action: IndentAction::None,
            });
        }
        if rules.decrease_indent_pattern.is_match(&text) {
            let raw = raw_text(line);
            return Some(InheritedIndent {
                indentation: leading_whitespace(&raw).to_string(),
                action: IndentAction::None,
            });
        }
    }
    let first_line = raw_text(0);
    Some(InheritedIndent {
        indentation: leading_whitespace(&first_line).to_string(),
        action: IndentAction::None,
    })
}

fn temporary_indent_base_line(
    source: &IndentationSource<'_>,
    header_line: usize,
    rules: &IndentationRules,
    override_line: Option<LineOverride<'_>>,
) -> usize {
    for line in (0..header_line).rev() {
        let text = if let Some(overridden) = override_line {
            if line == overridden.line {
                overridden.processed.to_string()
            } else {
                source.processed_line(line)
            }
        } else {
            source.processed_line(line)
        };
        if is_indent_next_line(rules, &text) {
            continue;
        }
        return line + 1;
    }
    0
}

fn is_indent_next_line(rules: &IndentationRules, text: &str) -> bool {
    rules
        .indent_next_line_pattern
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(text))
}

fn is_unindented_line(rules: &IndentationRules, text: &str) -> bool {
    rules
        .un_indented_line_pattern
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(text))
}

fn is_whitespace_only(text: &str) -> bool {
    text.chars().all(char::is_whitespace)
}

fn leading_whitespace(text: &str) -> &str {
    let end = text
        .char_indices()
        .find_map(|(index, ch)| (!matches!(ch, ' ' | '\t')).then_some(index))
        .unwrap_or(text.len());
    &text[..end]
}

fn shift_indent(base: &str, indent: &IndentConfig) -> String {
    format!("{base}{}", indent.tab_stop)
}

fn legacy_indent(current_line_text: &str) -> bool {
    let trimmed = current_line_text.trim_end();
    trimmed.ends_with('{') || trimmed.ends_with(':') || trimmed.ends_with("=>")
}

fn ends_with_open_bracket(text: &str, open: &str) -> bool {
    if open.is_empty() {
        return false;
    }
    let trimmed = text.trim_end();
    let Some(prefix) = trimmed.strip_suffix(open) else {
        return false;
    };
    if open.chars().next().is_some_and(is_word_char) {
        prefix
            .chars()
            .next_back()
            .is_none_or(|ch| !is_word_char(ch))
    } else {
        true
    }
}

fn starts_with_close_bracket(text: &str, close: &str) -> bool {
    if close.is_empty() {
        return false;
    }
    let trimmed = text.trim_start();
    let Some(rest) = trimmed.strip_prefix(close) else {
        return false;
    };
    if close.chars().next_back().is_some_and(is_word_char) {
        rest.chars().next().is_none_or(|ch| !is_word_char(ch))
    } else {
        true
    }
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn build_replacement(
    newline: &str,
    base_indent: &str,
    action: EnterAction,
    indent: &IndentConfig,
) -> (String, usize) {
    let mut base: Vec<char> = base_indent.chars().collect();
    if action.remove_text > 0 {
        base.truncate(base.len().saturating_sub(action.remove_text));
    }
    let base: String = base.into_iter().collect();
    let mut append = action.append_text.unwrap_or_default();
    if append.is_empty() {
        if matches!(
            action.indent_action,
            IndentAction::Indent | IndentAction::IndentOutdent
        ) {
            append.push_str(&indent.tab_stop);
        }
    } else if action.indent_action == IndentAction::Indent {
        append = format!("{}{append}", indent.tab_stop);
    }

    let newline_len = newline.chars().count();
    match action.indent_action {
        IndentAction::IndentOutdent => {
            let increased = format!("{base}{append}");
            let cursor = newline_len + increased.chars().count();
            let text = format!("{newline}{increased}{newline}{base}");
            (text, cursor)
        }
        IndentAction::Outdent => {
            let line = format!("{}{append}", outdent_indent(&base, indent));
            let cursor = newline_len + line.chars().count();
            (format!("{newline}{line}"), cursor)
        }
        IndentAction::None | IndentAction::Indent => {
            let line = format!("{base}{append}");
            let cursor = newline_len + line.chars().count();
            (format!("{newline}{line}"), cursor)
        }
    }
}

fn outdent_indent(base: &str, indent: &IndentConfig) -> String {
    let mut chars: Vec<char> = base.chars().collect();
    if chars.last() == Some(&'\t') {
        chars.pop();
        return chars.into_iter().collect();
    }
    let tab_size = indent.tab_size.max(1);
    let trailing_spaces = chars
        .iter()
        .rev()
        .take(tab_size)
        .take_while(|ch| **ch == ' ')
        .count();
    chars.truncate(chars.len().saturating_sub(trailing_spaces));
    chars.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_ext::language_config::parse_language_configuration;

    fn config(json: &str) -> LanguageConfigurationContribution {
        parse_language_configuration(json).expect("valid language configuration")
    }

    fn indent() -> IndentConfig {
        IndentConfig {
            tab_size: 4,
            tab_stop: "    ".to_string(),
        }
    }

    fn marked(marked_text: &str) -> (TextBuffer, usize) {
        let caret = marked_text.find('|').expect("caret marker");
        (TextBuffer::from_str(&marked_text.replace('|', "")), caret)
    }

    fn single(caret: usize) -> Vec<LineSelection> {
        vec![LineSelection {
            start: caret,
            end: caret,
            reverse: false,
            primary: true,
        }]
    }

    struct MockSyntax {
        lines: Vec<Vec<Option<HighlightKind>>>,
    }

    impl MockSyntax {
        fn new(lines: Vec<Vec<Option<HighlightKind>>>) -> Self {
            Self { lines }
        }
    }

    impl IndentationSyntax for MockSyntax {
        fn highlight_kinds_for_line(
            &self,
            line: usize,
            line_char_count: usize,
        ) -> Vec<Option<HighlightKind>> {
            self.lines
                .get(line)
                .cloned()
                .unwrap_or_else(|| vec![None; line_char_count])
        }
    }

    fn kinds_for(line: &str, spans: &[(&str, HighlightKind)]) -> Vec<Option<HighlightKind>> {
        let mut kinds = vec![None; line.chars().count()];
        for &(needle, kind) in spans {
            let byte_start = line.find(needle).expect("highlight span exists");
            let start = line[..byte_start].chars().count();
            let end = start + needle.chars().count();
            for slot in &mut kinds[start..end] {
                *slot = Some(kind);
            }
        }
        kinds
    }

    #[test]
    fn on_enter_rules_match_prefix_after_and_previous_line() {
        let cfg = config(
            r##"{
              "onEnterRules": [
                {"beforeText":"^\\s*//\\s*\\S","afterText":"^\\S","action":{"indent":"none","appendText":"// "}},
                {"beforeText":"^\\s*/\\*\\*$","afterText":"^\\s*\\*/$","action":{"indent":"indentOutdent","appendText":" * "}},
                {"beforeText":"^\\s*/\\*\\*$","action":{"indent":"none","appendText":" * "}},
                {"previousLineText":"^doc:$","beforeText":"^\\s*text$","action":{"indent":"outdent"}}
              ]
            }"##,
        );

        let (buffer, caret) = marked("    // note|more");
        let plan = plan_enter(&buffer, &single(caret), &indent(), Some(&cfg));
        assert_eq!(plan.transaction.edits[0].new_text, "\n    // ");
        assert_eq!(plan.primary, caret + "\n    // ".chars().count());

        let (buffer, caret) = marked("    /**|*/");
        let plan = plan_enter(&buffer, &single(caret), &indent(), Some(&cfg));
        assert_eq!(plan.transaction.edits[0].new_text, "\n     * \n    ");
        assert_eq!(plan.primary, caret + "\n     * ".chars().count());

        let (buffer, caret) = marked("    /**|");
        let plan = plan_enter(&buffer, &single(caret), &indent(), Some(&cfg));
        assert_eq!(plan.transaction.edits[0].new_text, "\n     * ");
        assert_eq!(plan.primary, caret + "\n     * ".chars().count());

        let (buffer, caret) = marked("doc:\n    text|");
        let plan = plan_enter(&buffer, &single(caret), &indent(), Some(&cfg));
        assert_eq!(plan.transaction.edits[0].new_text, "\n");
        assert_eq!(plan.primary, caret + 1);

        let (buffer, caret) = marked("other:\n    text|");
        let plan = plan_enter(&buffer, &single(caret), &indent(), Some(&cfg));
        assert_eq!(plan.transaction.edits[0].new_text, "\n    ");

        let (buffer, caret) = marked("    // just|");
        let plan = plan_enter(&buffer, &single(caret), &indent(), Some(&cfg));
        assert_eq!(plan.transaction.edits[0].new_text, "\n    ");
    }

    #[test]
    fn indentation_rules_and_legacy_heuristics() {
        let cfg = config(
            r##"{
              "indentationRules": {
                "increaseIndentPattern": "^\\s*case\\b.*:\\s*$",
                "decreaseIndentPattern": "^\\s*\\}",
                "indentNextLinePattern": "^\\s*if\\b.*\\s*$",
                "unIndentedLinePattern": "^\\s*#"
              }
            }"##,
        );
        for (text, expected) in [
            ("    case x:|", "\n        "),
            ("    if ready|", "\n        "),
            ("    #region|", "\n    "),
            ("    }|", "\n    "),
            ("    key:|", "\n    "),
        ] {
            let (buffer, caret) = marked(text);
            let plan = plan_enter(&buffer, &single(caret), &indent(), Some(&cfg));
            assert_eq!(plan.transaction.edits[0].new_text, expected, "{text}");
        }

        let (buffer, caret) = marked("    key:|");
        let plan = plan_enter(&buffer, &single(caret), &indent(), None);
        assert_eq!(plan.transaction.edits[0].new_text, "\n        ");
        let (buffer, caret) = marked("    value =>|");
        let plan = plan_enter(&buffer, &single(caret), &indent(), None);
        assert_eq!(plan.transaction.edits[0].new_text, "\n        ");
    }

    #[test]
    fn bracket_actions_use_default_and_configured_pairs() {
        let (buffer, caret) = marked("    {|}");
        let plan = plan_enter(&buffer, &single(caret), &indent(), None);
        assert_eq!(plan.transaction.edits[0].new_text, "\n        \n    ");
        assert_eq!(plan.primary, caret + "\n        ".chars().count());

        let (buffer, caret) = marked("foo(|");
        let plan = plan_enter(&buffer, &single(caret), &indent(), None);
        assert_eq!(plan.transaction.edits[0].new_text, "\n    ");

        let cfg = config(r#"{"brackets":[["<",">"]]}"#);
        let (buffer, caret) = marked("  <|>");
        let plan = plan_enter(&buffer, &single(caret), &indent(), Some(&cfg));
        assert_eq!(plan.transaction.edits[0].new_text, "\n      \n  ");
        assert_eq!(plan.primary, caret + "\n      ".chars().count());

        let multi = config(r#"{"brackets":[["${","}"],["<!--","-->"]]}"#);
        let (buffer, caret) = marked("  ${|}");
        let plan = plan_enter(&buffer, &single(caret), &indent(), Some(&multi));
        assert_eq!(plan.transaction.edits[0].new_text, "\n      \n  ");
        assert_eq!(plan.primary, caret + "\n      ".chars().count());

        let (buffer, caret) = marked("  <!--|-->");
        let plan = plan_enter(&buffer, &single(caret), &indent(), Some(&multi));
        assert_eq!(plan.transaction.edits[0].new_text, "\n      \n  ");
        assert_eq!(plan.primary, caret + "\n      ".chars().count());

        let (buffer, caret) = marked("  <!--|");
        let plan = plan_enter(&buffer, &single(caret), &indent(), Some(&multi));
        assert_eq!(plan.transaction.edits[0].new_text, "\n      ");
    }

    #[test]
    fn outdent_and_remove_text_actions_shape_the_new_line() {
        let cfg = config(
            r#"{
              "onEnterRules": [
                {"beforeText":"^\\s*outdent$","action":{"indent":"outdent"}},
                {"beforeText":"^\\s*remove$","action":{"indent":"none","removeText":1}}
              ]
            }"#,
        );
        let (buffer, caret) = marked("        outdent|");
        let plan = plan_enter(&buffer, &single(caret), &indent(), Some(&cfg));
        assert_eq!(plan.transaction.edits[0].new_text, "\n    ");

        let (buffer, caret) = marked("    remove|");
        let plan = plan_enter(&buffer, &single(caret), &indent(), Some(&cfg));
        assert_eq!(plan.transaction.edits[0].new_text, "\n   ");
    }

    #[test]
    fn multi_cursor_and_selection_enter_are_atomic_and_preserve_primary() {
        let buffer = TextBuffer::from_str("fn f() {\n    one\n    two\n}");
        let primary = buffer.point_to_char(rc_core::Point::new(0, 8));
        let extra = buffer.point_to_char(rc_core::Point::new(2, 7));
        let selections = vec![
            LineSelection {
                start: primary,
                end: primary,
                reverse: false,
                primary: true,
            },
            LineSelection {
                start: extra,
                end: extra,
                reverse: false,
                primary: false,
            },
        ];
        let plan = plan_enter(&buffer, &selections, &indent(), None);
        assert_eq!(plan.transaction.edits.len(), 2);
        let mut post = buffer.clone();
        post.apply(&plan.transaction);
        assert_eq!(
            post.to_string(),
            "fn f() {\n    \n    one\n    two\n    \n}"
        );
        assert_eq!(post.char_to_point(plan.primary), rc_core::Point::new(1, 4));
        assert_eq!(plan.extras.len(), 1);
        assert_eq!(
            post.char_to_point(plan.extras[0]),
            rc_core::Point::new(4, 4)
        );

        let buffer = TextBuffer::from_str("    foo\r\nbar");
        let selection = LineSelection {
            start: 4,
            end: 7,
            reverse: false,
            primary: true,
        };
        let plan = plan_enter(&buffer, &[selection], &indent(), None);
        let mut post = buffer.clone();
        post.apply(&plan.transaction);
        assert_eq!(post.to_string(), "    \r\n    \r\nbar");
        assert_eq!(post.char_to_point(plan.primary), rc_core::Point::new(1, 4));
    }

    #[test]
    fn indentation_rules_inherit_across_lines_and_skip_unindented() {
        let cfg = config(
            r#"{
              "indentationRules": {
                "increaseIndentPattern": "^.*\\{[^}]*$",
                "decreaseIndentPattern": "^\\s*\\}",
                "indentNextLinePattern": "^\\s*(?:if|while|for)\\b.*$",
                "unIndentedLinePattern": "^\\s*#"
              }
            }"#,
        );
        for (text, expected, cursor_in_replacement) in [
            ("fn f() {\n    if ready\n        foo|", "\n    ", 5),
            (
                "    if outer\n        if inner\n            body|",
                "\n    ",
                5,
            ),
            ("fn f() {\n    if ready\n\n        |", "\n        ", 9),
            ("fn f() {\n        #directive|", "\n    ", 5),
            ("fn f() {\n        #directive\n    |", "\n    ", 5),
            ("fn f() {\n    foo|", "\n    ", 5),
            ("fn f() {\n    }|", "\n    ", 5),
        ] {
            let (buffer, caret) = marked(text);
            let plan = plan_enter(&buffer, &single(caret), &indent(), Some(&cfg));
            assert_eq!(plan.transaction.edits[0].new_text, expected, "{text}");
            assert_eq!(
                plan.primary,
                caret + cursor_in_replacement,
                "primary caret for {text}"
            );
        }

        let (buffer, caret) = marked("fn f() {\r\n    if ready\r\n        foo|");
        let plan = plan_enter(&buffer, &single(caret), &indent(), Some(&cfg));
        assert_eq!(plan.transaction.edits[0].new_text, "\r\n    ");
        assert_eq!(plan.primary, caret + "\r\n    ".chars().count());
    }

    #[test]
    fn typing_decrease_token_inherits_indent_and_preserves_mid_line_context() {
        let cfg = config(
            r#"{
              "indentationRules": {
                "increaseIndentPattern": "^begin$",
                "decreaseIndentPattern": "^\\s*foo.*bar$"
              }
            }"#,
        );
        let rules = cfg.indentation_rules.as_ref().unwrap();
        let (buffer, caret) = marked("begin\n        fo|bar");
        let plan = plan_decrease_indent_on_type(&buffer, &single(caret), 'o', &indent(), rules)
            .expect("mid-line typing should replace leading indentation");
        assert_eq!(plan.transaction.edits[0].old_text, "        fo");
        assert_eq!(plan.transaction.edits[0].new_text, "foo");
        let mut post = buffer.clone();
        post.apply(&plan.transaction);
        assert_eq!(post.to_string(), "begin\nfoobar");
        assert_eq!(post.char_to_point(plan.primary), rc_core::Point::new(1, 3));

        let nested = config(
            r#"{
              "indentationRules": {
                "increaseIndentPattern": "^.*\\{$",
                "decreaseIndentPattern": "^\\s*end$"
              }
            }"#,
        );
        let nested_rules = nested.indentation_rules.as_ref().unwrap();
        let (buffer, caret) = marked("fn f() {\n    if x {\n            en|\n    }\n}");
        let plan =
            plan_decrease_indent_on_type(&buffer, &single(caret), 'd', &indent(), nested_rules)
                .expect("nested end token should align with its opening block");
        assert_eq!(plan.transaction.edits[0].old_text, "            en");
        assert_eq!(plan.transaction.edits[0].new_text, "    end");
        let mut post = buffer.clone();
        post.apply(&plan.transaction);
        assert_eq!(post.to_string(), "fn f() {\n    if x {\n    end\n    }\n}");
        assert_eq!(post.char_to_point(plan.primary), rc_core::Point::new(2, 7));

        let upward = config(
            r#"{
              "indentationRules": {
                "increaseIndentPattern": "^begin$",
                "decreaseIndentPattern": "^\\s*end$"
              }
            }"#,
        );
        let upward_rules = upward.indentation_rules.as_ref().unwrap();
        let (buffer, caret) = marked("begin\n    manual\n        en|");
        let plan =
            plan_decrease_indent_on_type(&buffer, &single(caret), 'd', &indent(), upward_rules)
                .expect("honor_intentional_indent=false should find the structural ancestor");
        assert_eq!(plan.transaction.edits[0].old_text, "        en");
        assert_eq!(plan.transaction.edits[0].new_text, "end");
        let mut post = buffer.clone();
        post.apply(&plan.transaction);
        assert_eq!(post.to_string(), "begin\n    manual\nend");
        assert_eq!(post.char_to_point(plan.primary), rc_core::Point::new(2, 3));
    }

    #[test]
    fn typing_decrease_token_outdents_with_inherited_hierarchy() {
        let cfg = config(
            r#"{
              "indentationRules": {
                "increaseIndentPattern": "^.*\\{[^}]*$",
                "decreaseIndentPattern": "^\\s*\\}"
              }
            }"#,
        );
        let rules = cfg.indentation_rules.as_ref().unwrap();
        let (buffer, caret) = marked("fn f() {\n        |\n}");
        let plan = plan_decrease_indent_on_type(&buffer, &single(caret), '}', &indent(), rules)
            .expect("closing brace should outdent");
        assert_eq!(plan.transaction.edits[0].new_text, "}");
        let mut post = buffer.clone();
        post.apply(&plan.transaction);
        assert_eq!(post.to_string(), "fn f() {\n}\n}");
        assert_eq!(post.char_to_point(plan.primary), rc_core::Point::new(1, 1));

        assert!(
            plan_decrease_indent_on_type(&buffer, &single(caret), 'x', &indent(), rules).is_none()
        );
        let (already, caret) = marked("        }|");
        assert!(
            plan_decrease_indent_on_type(&already, &single(caret), '}', &indent(), rules).is_none()
        );
        let (selected_buffer, selected_caret) = marked("fn f() {\n        |\n}");
        let selected = vec![LineSelection {
            start: selected_buffer.line_to_char(2),
            end: selected_caret,
            reverse: false,
            primary: true,
        }];
        assert!(
            plan_decrease_indent_on_type(&selected_buffer, &selected, '}', &indent(), rules)
                .is_none()
        );
    }

    #[test]
    fn typing_decrease_token_is_atomic_for_multiple_indented_lines() {
        let cfg = config(
            r#"{
              "indentationRules": {
                "increaseIndentPattern": "^.*\\{[^}]*$",
                "decreaseIndentPattern": "^\\s*\\}"
              }
            }"#,
        );
        let rules = cfg.indentation_rules.as_ref().unwrap();
        let source = "fn f() {\n        \n    if ready {\n            \n";
        let buffer = TextBuffer::from_str(source);
        let primary = buffer.point_to_char(rc_core::Point::new(1, 8));
        let extra = buffer.point_to_char(rc_core::Point::new(3, 12));
        let selections = vec![
            LineSelection {
                start: primary,
                end: primary,
                reverse: false,
                primary: true,
            },
            LineSelection {
                start: extra,
                end: extra,
                reverse: false,
                primary: false,
            },
        ];
        let plan = plan_decrease_indent_on_type(&buffer, &selections, '}', &indent(), rules)
            .expect("both lines should outdent to their inherited levels");
        let mut post = buffer.clone();
        post.apply(&plan.transaction);
        assert_eq!(post.to_string(), "fn f() {\n}\n    if ready {\n    }\n");
        assert_eq!(post.char_to_point(plan.primary), rc_core::Point::new(1, 1));
        assert_eq!(plan.extras.len(), 1);
        assert_eq!(
            post.char_to_point(plan.extras[0]),
            rc_core::Point::new(3, 5)
        );
    }
    #[test]
    fn indent_next_line_opener_outdents_to_inherited_level_with_auto_close() {
        let cfg = config(
            r#"{
              "indentationRules": {
                "increaseIndentPattern": "^\\s*(?:\\{|\\[|\\()",
                "decreaseIndentPattern": "^\\s*(?:\\}|\\]|\\))",
                "indentNextLinePattern": "^\\s*(?:if|while|for)\\b.*$"
              }
            }"#,
        );
        let rules = cfg.indentation_rules.as_ref().unwrap();

        let (buffer, caret) = marked("if ready\n    |");
        let plan = plan_indent_next_line_on_type(
            &buffer,
            &single(caret),
            '{',
            &indent(),
            rules,
            Some("}"),
        )
        .expect("opener after indentNextLine header should outdent");
        assert_eq!(plan.transaction.edits[0].new_text, "{}");
        let mut post = buffer.clone();
        post.apply(&plan.transaction);
        assert_eq!(post.to_string(), "if ready\n{}");
        assert_eq!(post.char_to_point(plan.primary), rc_core::Point::new(1, 1));

        let (buffer, caret) = marked("if ready\n    |");
        let plan =
            plan_indent_next_line_on_type(&buffer, &single(caret), '{', &indent(), rules, None)
                .expect("pair existence should still adjust indentation without auto-close");
        assert_eq!(plan.transaction.edits[0].new_text, "{");
        let mut post = buffer.clone();
        post.apply(&plan.transaction);
        assert_eq!(post.to_string(), "if ready\n{");
        assert_eq!(post.char_to_point(plan.primary), rc_core::Point::new(1, 1));

        let (buffer, caret) =
            marked("fn f() {\n    if outer\n        if inner\n            |\n}\n");
        let plan = plan_indent_next_line_on_type(
            &buffer,
            &single(caret),
            '[',
            &indent(),
            rules,
            Some("]"),
        )
        .expect("nested indentNextLine chain should resolve to the outer header level");
        assert_eq!(plan.transaction.edits[0].new_text, "        []");
        let mut post = buffer.clone();
        post.apply(&plan.transaction);
        assert_eq!(
            post.to_string(),
            "fn f() {\n    if outer\n        if inner\n        []\n}\n"
        );
        assert_eq!(post.char_to_point(plan.primary), rc_core::Point::new(3, 9));

        let (wrong_indent, caret) = marked("if ready\n  |");
        assert!(plan_indent_next_line_on_type(
            &wrong_indent,
            &single(caret),
            '{',
            &indent(),
            rules,
            Some("}")
        )
        .is_none());
        let (content, caret) = marked("if ready\n    x|");
        assert!(plan_indent_next_line_on_type(
            &content,
            &single(caret),
            '{',
            &indent(),
            rules,
            Some("}")
        )
        .is_none());
        let (no_header, caret) = marked("fn f()\n    |");
        assert!(plan_indent_next_line_on_type(
            &no_header,
            &single(caret),
            '{',
            &indent(),
            rules,
            Some("}")
        )
        .is_none());
        let (buffer, caret) = marked("if ready\n    |");
        assert!(plan_indent_next_line_on_type(
            &buffer,
            &single(caret),
            'x',
            &indent(),
            rules,
            Some("}")
        )
        .is_none());
    }

    #[test]
    fn indent_next_line_auto_close_is_atomic_for_multiple_carets() {
        let cfg = config(
            r#"{
              "indentationRules": {
                "increaseIndentPattern": "^\\s*(?:\\{|\\[|\\()",
                "decreaseIndentPattern": "^\\s*(?:\\}|\\]|\\))",
                "indentNextLinePattern": "^\\s*if\\b.*$"
              }
            }"#,
        );
        let rules = cfg.indentation_rules.as_ref().unwrap();
        let buffer = TextBuffer::from_str("if a\n    \n    if b\n        \n");
        let primary = buffer.point_to_char(rc_core::Point::new(1, 4));
        let extra = buffer.point_to_char(rc_core::Point::new(3, 8));
        let selections = vec![
            LineSelection {
                start: primary,
                end: primary,
                reverse: false,
                primary: true,
            },
            LineSelection {
                start: extra,
                end: extra,
                reverse: false,
                primary: false,
            },
        ];
        let plan =
            plan_indent_next_line_on_type(&buffer, &selections, '{', &indent(), rules, Some("}"))
                .expect("both carets should outdent and auto-close atomically");
        let mut post = buffer.clone();
        post.apply(&plan.transaction);
        assert_eq!(post.to_string(), "if a\n{}\n    if b\n    {}\n");
        assert_eq!(post.char_to_point(plan.primary), rc_core::Point::new(1, 1));
        assert_eq!(plan.extras.len(), 1);
        assert_eq!(
            post.char_to_point(plan.extras[0]),
            rc_core::Point::new(3, 5)
        );

        let mut mixed = selections;
        mixed[1].end = mixed[1].start + 1;
        assert!(
            plan_indent_next_line_on_type(&buffer, &mixed, '{', &indent(), rules, Some("}"))
                .is_none()
        );
    }
    #[test]
    fn processed_indentation_text_strips_brackets_only_inside_syntax_tokens() {
        let brackets = [
            CharacterPair::new("${", "}"),
            CharacterPair::new("<!--", "-->"),
            CharacterPair::new("{", "}"),
            CharacterPair::new("[", "]"),
            CharacterPair::new("(", ")"),
        ];
        let tokens = bracket_tokens(&brackets);

        let line = r#"fn f() { let s = "{ [( )] }"; } // { comment }"#;
        let kinds = kinds_for(
            line,
            &[
                ("\"{ [( )] }\"", HighlightKind::String),
                ("{ comment }", HighlightKind::Comment),
            ],
        );
        assert_eq!(
            processed_indentation_text(line, &kinds, &tokens),
            "fn f() { let s = \"   \"; } //  comment "
        );

        let line = r#"fn f() { let s = "${value}"; } // <!-- note -->"#;
        let kinds = kinds_for(
            line,
            &[
                ("\"${value}\"", HighlightKind::String),
                ("<!-- note -->", HighlightKind::Comment),
            ],
        );
        assert_eq!(
            processed_indentation_text(line, &kinds, &tokens),
            "fn f() { let s = \"value\"; } //  note "
        );
    }

    #[test]
    fn enter_rules_use_processed_syntax_context() {
        let cfg = config(
            r#"{
              "indentationRules": {
                "increaseIndentPattern": "^.*\\{\\s*$",
                "decreaseIndentPattern": "^\\s*\\}"
              }
            }"#,
        );
        let string_line = "    let s = \"foo {\"";
        let marked_line = format!("{string_line}|\n");
        let (buffer, caret) = marked(&marked_line);
        let syntax = MockSyntax::new(vec![
            kinds_for(string_line, &[("\"foo {\"", HighlightKind::String)]),
            vec![None; 1],
        ]);
        let plan = plan_enter_with_syntax(&buffer, &single(caret), &indent(), Some(&cfg), &syntax);
        assert_eq!(plan.transaction.edits[0].new_text, "\n    ");

        let code_line = "    fn f() {";
        let (buffer, caret) = marked("    fn f() {|\n");
        let syntax = MockSyntax::new(vec![vec![None; code_line.len()], vec![None; 1]]);
        let plan = plan_enter_with_syntax(&buffer, &single(caret), &indent(), Some(&cfg), &syntax);
        assert_eq!(plan.transaction.edits[0].new_text, "\n        ");

        let (buffer, caret) = marked("    \"{|}\"");
        let syntax = MockSyntax::new(vec![kinds_for(
            "    \"{}\"",
            &[("\"{}\"", HighlightKind::String)],
        )]);
        let plan = plan_enter_with_syntax(&buffer, &single(caret), &indent(), Some(&cfg), &syntax);
        assert_eq!(plan.transaction.edits[0].new_text, "\n    ");

        let buffer = TextBuffer::from_str("fn f() {\n    xxxx}\n");
        let start = buffer.point_to_char(rc_core::Point::new(1, 4));
        let end = buffer.point_to_char(rc_core::Point::new(1, 8));
        let selection = LineSelection {
            start,
            end,
            reverse: false,
            primary: true,
        };
        let syntax = MockSyntax::new(vec![
            vec![None; "fn f() {".len()],
            kinds_for("    xxxx}", &[("}", HighlightKind::Comment)]),
            vec![],
        ]);
        let plan = plan_enter_with_syntax(&buffer, &[selection], &indent(), Some(&cfg), &syntax);
        assert_eq!(plan.transaction.edits[0].new_text, "\n    ");
    }

    #[test]
    fn typing_decrease_uses_processed_syntax_context_and_inheritance() {
        let brackets = [
            CharacterPair::new("{", "}"),
            CharacterPair::new("[", "]"),
            CharacterPair::new("(", ")"),
        ];
        let decrease_cfg = config(
            r#"{
              "indentationRules": {
                "increaseIndentPattern": "^begin$",
                "decreaseIndentPattern": "^\\s*end$"
              }
            }"#,
        );
        let decrease_rules = decrease_cfg.indentation_rules.as_ref().unwrap();
        let (buffer, caret) = marked("begin\n        }en|\n");
        let mut kinds = vec![None; "        }en".chars().count()];
        kinds[8] = Some(HighlightKind::String);
        let syntax = MockSyntax::new(vec![vec![None; "begin".len()], kinds, vec![]]);
        let plan = plan_decrease_indent_on_type_with_syntax(
            &buffer,
            &single(caret),
            'd',
            &indent(),
            decrease_rules,
            &brackets,
            &syntax,
        )
        .expect("processed line should newly match end after deleting the string brace");
        assert_eq!(plan.transaction.edits[0].old_text, "        }en");
        assert_eq!(plan.transaction.edits[0].new_text, "}end");
        let mut post = buffer.clone();
        post.apply(&plan.transaction);
        assert_eq!(post.to_string(), "begin\n}end\n");
        assert_eq!(post.char_to_point(plan.primary), rc_core::Point::new(1, 4));

        let inherited_cfg = config(
            r#"{
              "indentationRules": {
                "increaseIndentPattern": "^.*\\{\\s*$",
                "decreaseIndentPattern": "^\\s*\\}"
              }
            }"#,
        );
        let inherited_rules = inherited_cfg.indentation_rules.as_ref().unwrap();
        let source = "fn f() {\n    template {\n            \n";
        let buffer = TextBuffer::from_str(source);
        let caret = buffer.point_to_char(rc_core::Point::new(2, 12));
        let syntax = MockSyntax::new(vec![
            vec![None; "fn f() {".len()],
            kinds_for("    template {", &[("template {", HighlightKind::String)]),
            vec![None; 12],
        ]);
        let plan = plan_decrease_indent_on_type_with_syntax(
            &buffer,
            &single(caret),
            '}',
            &indent(),
            inherited_rules,
            &brackets,
            &syntax,
        )
        .expect("string brace must not create a deeper inherited indent");
        let mut post = buffer.clone();
        post.apply(&plan.transaction);
        assert_eq!(post.to_string(), "fn f() {\n    template {\n}\n");
        assert_eq!(post.char_to_point(plan.primary), rc_core::Point::new(2, 1));
    }
}
