//! Pure language-aware Enter/indentation planner.
//!
//! The planner evaluates `onEnterRules` in declaration order, falls back to
//! VS Code-style bracket indentation, and then applies language
//! `indentationRules` (or the legacy `:`/`=>` heuristic) without mutating the
//! buffer. All edits for every selection are returned as one transaction.

use rc_core::{Edit, TextBuffer, Transaction};
use rc_ext::{
    CharacterPair, EnterAction, IndentAction, IndentationRules, LanguageConfigurationContribution,
    LanguageConfigurationField,
};

use crate::brackets::default_bracket_pairs;
use crate::line_ops::{IndentConfig, LineSelection};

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
pub(super) fn plan_enter(
    buffer: &TextBuffer,
    selections: &[LineSelection],
    indent: &IndentConfig,
    configuration: Option<&LanguageConfigurationContribution>,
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
    let mut edits = Vec::with_capacity(accepted.len());
    let mut extras = Vec::new();
    let mut primary = None;
    let mut shift = 0isize;

    for selection in accepted {
        let (replacement, cursor_in_replacement) =
            enter_replacement(buffer, selection, indent, configuration, brackets);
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

/// Plan indentation adjustment plus character insertion when typing a closing
/// token makes a leading-whitespace line newly match `decreaseIndentPattern`.
#[derive(Debug, Clone)]
pub(super) struct TypeIndentPlan {
    pub transaction: Transaction,
    pub primary: usize,
    pub extras: Vec<usize>,
}

/// Return `None` when any caret does not qualify so the caller can take the
/// normal literal insertion path. All qualifying carets share one transaction.
pub(super) fn plan_decrease_indent_on_type(
    buffer: &TextBuffer,
    selections: &[LineSelection],
    typed: char,
    indent: &IndentConfig,
    rules: &IndentationRules,
) -> Option<TypeIndentPlan> {
    if selections.is_empty() {
        return None;
    }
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
        let before: String = line_text.chars().take(point.column as usize).collect();
        if !before.chars().all(|ch| matches!(ch, ' ' | '\t')) {
            return None;
        }
        let after: String = line_text.chars().skip(point.column as usize).collect();
        // Typing in the middle of leading whitespace is left to the regular
        // insertion path; the common case types at the end of the indentation.
        if after
            .chars()
            .next()
            .is_some_and(|ch| matches!(ch, ' ' | '\t'))
        {
            return None;
        }
        let old_context = format!("{before}{after}");
        if rules.decrease_indent_pattern.is_match(&old_context) {
            return None;
        }
        let mut new_context = before.clone();
        new_context.push(typed);
        new_context.push_str(&after);
        if !rules.decrease_indent_pattern.is_match(&new_context) {
            return None;
        }
        let mut replacement = outdent_indent(&before, indent);
        replacement.push(typed);
        lines.push(line);
        edits.push((
            buffer.line_to_char(line),
            selection.start,
            replacement,
            selection.primary,
        ));
    }
    edits.sort_by_key(|edit| edit.0);
    let mut transaction_edits = Vec::with_capacity(edits.len());
    let mut extras = Vec::new();
    let mut primary = None;
    let mut shift = 0isize;
    for (start, end, new_text, is_primary) in edits {
        let old_text = buffer.text_range(start..end);
        let old_len = old_text.chars().count();
        let new_len = new_text.chars().count();
        let new_start = (start as isize + shift).max(0) as usize;
        let caret = new_start + new_len;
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
    Some(TypeIndentPlan {
        transaction: Transaction::from_edits(transaction_edits),
        primary,
        extras,
    })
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
    buffer: &TextBuffer,
    selection: LineSelection,
    indent: &IndentConfig,
    configuration: Option<&LanguageConfigurationContribution>,
    brackets: &[CharacterPair],
) -> (String, usize) {
    let start_point = buffer.char_to_point(selection.start);
    let end_point = buffer.char_to_point(selection.end);
    let start_line = start_point.line as usize;
    let end_line = end_point.line as usize;
    let start_line_text = buffer.line_text(start_line);
    let end_line_text = buffer.line_text(end_line);
    let before_enter_text: String = start_line_text
        .chars()
        .take(start_point.column as usize)
        .collect();
    let after_enter_text: String = end_line_text
        .chars()
        .skip(end_point.column as usize)
        .collect();
    let previous_line_text = if start_line > 0 {
        buffer.line_text(start_line - 1)
    } else {
        String::new()
    };
    let base_indent: String = before_enter_text
        .chars()
        .take_while(|ch| matches!(ch, ' ' | '\t'))
        .collect();
    let action = resolve_action(
        configuration,
        brackets,
        &previous_line_text,
        &before_enter_text,
        &after_enter_text,
        &start_line_text,
    );
    build_replacement(buffer.newline(), &base_indent, action, indent)
}

fn resolve_action(
    configuration: Option<&LanguageConfigurationContribution>,
    brackets: &[CharacterPair],
    previous_line_text: &str,
    before_enter_text: &str,
    after_enter_text: &str,
    current_line_text: &str,
) -> EnterAction {
    if let Some(config) = configuration {
        if let Some(action) = match_on_enter_rules(
            &config.on_enter_rules,
            previous_line_text,
            before_enter_text,
            after_enter_text,
        ) {
            return action;
        }
    }
    if let Some(action) = bracket_enter_action(brackets, before_enter_text, after_enter_text) {
        return action;
    }
    if let Some(rules) = configuration.and_then(|config| config.indentation_rules.as_ref()) {
        return indentation_rule_action(rules, current_line_text);
    }
    if legacy_indent(current_line_text) {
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
    }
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

fn indentation_rule_action(rules: &IndentationRules, current_line_text: &str) -> EnterAction {
    if rules
        .un_indented_line_pattern
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(current_line_text))
    {
        return EnterAction {
            indent_action: IndentAction::None,
            append_text: None,
            remove_text: 0,
        };
    }
    if rules.increase_indent_pattern.is_match(current_line_text)
        || rules
            .indent_next_line_pattern
            .as_ref()
            .is_some_and(|pattern| pattern.is_match(current_line_text))
    {
        return EnterAction {
            indent_action: IndentAction::Indent,
            append_text: None,
            remove_text: 0,
        };
    }
    // A matching decrease line already carries its actual outdented indent;
    // keep that level (rather than adding an indentation unit) for the next line.
    // Lines matching both decrease and increase (for example `} else {`) already
    // returned above so an opening block still indents. Typing a token that
    // newly matches decrease is handled before this function by
    // `plan_decrease_indent_on_type`.
    EnterAction {
        indent_action: IndentAction::None,
        append_text: None,
        remove_text: 0,
    }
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
    fn typing_decrease_token_outdents_leading_whitespace_line() {
        let cfg = config(
            r#"{
              "indentationRules": {
                "increaseIndentPattern": "^\\s*\\{[^}]*$",
                "decreaseIndentPattern": "^\\s*\\}"
              }
            }"#,
        );
        let rules = cfg.indentation_rules.as_ref().unwrap();
        let (buffer, caret) = marked("fn f() {\n        |\n}");
        let plan = plan_decrease_indent_on_type(&buffer, &single(caret), '}', &indent(), rules)
            .expect("closing brace should outdent");
        assert_eq!(plan.transaction.edits[0].new_text, "    }");
        let mut post = buffer.clone();
        post.apply(&plan.transaction);
        assert_eq!(post.to_string(), "fn f() {\n    }\n}");
        assert_eq!(post.char_to_point(plan.primary), rc_core::Point::new(1, 5));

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
                "increaseIndentPattern": "^\\s*\\{",
                "decreaseIndentPattern": "^\\s*\\}"
              }
            }"#,
        );
        let rules = cfg.indentation_rules.as_ref().unwrap();
        let source = "fn f() {\n        \nfn g() {\n            \n";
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
            .expect("both lines should outdent");
        let mut post = buffer.clone();
        post.apply(&plan.transaction);
        assert_eq!(post.to_string(), "fn f() {\n    }\nfn g() {\n        }\n");
        assert_eq!(post.char_to_point(plan.primary), rc_core::Point::new(1, 5));
        assert_eq!(plan.extras.len(), 1);
        assert_eq!(
            post.char_to_point(plan.extras[0]),
            rc_core::Point::new(3, 9)
        );
    }
}
