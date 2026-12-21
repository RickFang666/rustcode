//! Git conflict-marker parsing and transaction-based resolution.
//!
//! Supports standard two-way markers and diff3 (`|||||||`) blocks. All ranges
//! use `TextBuffer` character offsets so edits integrate with undo history.

use crate::{Edit, TextBuffer, Transaction};

/// How one conflict block should be resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictChoice {
    /// Keep the current branch (`HEAD`) section.
    Current,
    /// Keep the incoming branch section.
    Incoming,
    /// Keep both sections in current-then-incoming order.
    Both,
}

impl ConflictChoice {
    pub fn label(self) -> &'static str {
        match self {
            Self::Current => "采用当前更改",
            Self::Incoming => "采用传入更改",
            Self::Both => "保留双方更改",
        }
    }
}

/// One parsed conflict block using character offsets in the original text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictBlock {
    /// Character offset of the `<<<<<<<` marker line.
    pub start: usize,
    /// Character offset after the start-marker line.
    pub ours_start: usize,
    /// Character offset of the `|||||||` base marker when present.
    pub base_separator_start: Option<usize>,
    /// Character offset of the `=======` marker line.
    pub separator_start: usize,
    /// Character offset after the `=======` marker line.
    pub theirs_start: usize,
    /// Character offset of the `>>>>>>>` marker line.
    pub end_marker_start: usize,
    /// Character offset after the end-marker line (or EOF when no newline).
    pub end: usize,
    pub ours_label: String,
    pub theirs_label: String,
}

impl ConflictBlock {
    /// End of the current/ours section (before base or separator marker).
    pub fn ours_end(&self) -> usize {
        self.base_separator_start.unwrap_or(self.separator_start)
    }

    /// End of the incoming/theirs section (before end marker).
    pub fn theirs_end(&self) -> usize {
        self.end_marker_start
    }
}

/// Find all complete conflict blocks in file order. Unclosed or malformed
/// markers are ignored rather than partially deleting user content.
pub fn find_conflicts(text: &str) -> Vec<ConflictBlock> {
    #[derive(Clone)]
    struct Partial {
        start: usize,
        ours_start: usize,
        base_separator_start: Option<usize>,
        separator_start: Option<usize>,
        theirs_start: Option<usize>,
        ours_label: String,
    }

    let mut blocks = Vec::new();
    let mut current: Option<Partial> = None;
    let mut char_offset = 0usize;

    for segment in text.split_inclusive('\n') {
        let next_offset = char_offset + segment.chars().count();
        let line = segment.strip_suffix('\n').unwrap_or(segment);
        let content = line.strip_suffix('\r').unwrap_or(line);

        if let Some(label) = marker_label(content, "<<<<<<<") {
            // A nested start marker invalidates the previous incomplete block and
            // starts a fresh candidate so later valid blocks can still recover.
            current = Some(Partial {
                start: char_offset,
                ours_start: next_offset,
                base_separator_start: None,
                separator_start: None,
                theirs_start: None,
                ours_label: label.to_string(),
            });
        } else if let Some(partial) = current.as_mut() {
            if partial.separator_start.is_none() {
                if partial.base_separator_start.is_none()
                    && marker_label(content, "|||||||").is_some()
                {
                    partial.base_separator_start = Some(char_offset);
                } else if is_separator(content) {
                    partial.separator_start = Some(char_offset);
                    partial.theirs_start = Some(next_offset);
                }
            } else if let Some(label) = marker_label(content, ">>>>>>>") {
                if let (Some(separator_start), Some(theirs_start)) =
                    (partial.separator_start, partial.theirs_start)
                {
                    blocks.push(ConflictBlock {
                        start: partial.start,
                        ours_start: partial.ours_start,
                        base_separator_start: partial.base_separator_start,
                        separator_start,
                        theirs_start,
                        end_marker_start: char_offset,
                        end: next_offset,
                        ours_label: partial.ours_label.clone(),
                        theirs_label: label.to_string(),
                    });
                }
                current = None;
            }
        }

        char_offset = next_offset;
    }

    blocks
}

fn marker_label<'a>(line: &'a str, marker: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(marker)?;
    if rest.is_empty() || rest.chars().next().is_some_and(char::is_whitespace) {
        Some(rest.trim())
    } else {
        None
    }
}

fn is_separator(content: &str) -> bool {
    let trimmed = content.trim_end();
    trimmed.len() >= 7 && trimmed.bytes().all(|byte| byte == b'=')
}

fn byte_index_at_char(text: &str, char_index: usize) -> Option<usize> {
    if char_index == text.chars().count() {
        return Some(text.len());
    }
    text.char_indices().nth(char_index).map(|(byte, _)| byte)
}

fn slice_chars(text: &str, start: usize, end: usize) -> Option<&str> {
    if start > end {
        return None;
    }
    let start = byte_index_at_char(text, start)?;
    let end = byte_index_at_char(text, end)?;
    text.get(start..end)
}

fn combine_choice(ours: &str, theirs: &str, choice: ConflictChoice) -> String {
    match choice {
        ConflictChoice::Current => ours.to_string(),
        ConflictChoice::Incoming => theirs.to_string(),
        ConflictChoice::Both => {
            let mut combined = String::with_capacity(ours.len() + theirs.len() + 2);
            combined.push_str(ours);
            if !combined.is_empty() && !combined.ends_with('\n') && !theirs.is_empty() {
                combined.push_str(if combined.contains("\r\n") || theirs.contains("\r\n") {
                    "\r\n"
                } else {
                    "\n"
                });
            }
            combined.push_str(theirs);
            combined
        }
    }
}

/// Return the replacement text for one conflict block and choice.
pub fn resolve_conflict_choice(
    text: &str,
    block: &ConflictBlock,
    choice: ConflictChoice,
) -> Option<String> {
    let ours = slice_chars(text, block.ours_start, block.ours_end())?;
    let theirs = slice_chars(text, block.theirs_start, block.theirs_end())?;
    Some(combine_choice(ours, theirs, choice))
}

fn validated_edit(
    buffer: &TextBuffer,
    block: &ConflictBlock,
    choice: ConflictChoice,
    previous_end: usize,
) -> Option<Edit> {
    let len = buffer.len_chars();
    let ours_end = block.ours_end();
    let theirs_end = block.theirs_end();
    let ordered = block.start >= previous_end
        && block.start <= block.ours_start
        && block.ours_start <= ours_end
        && ours_end <= block.separator_start
        && block.separator_start <= block.theirs_start
        && block.theirs_start <= theirs_end
        && theirs_end <= block.end_marker_start
        && block.end_marker_start <= block.end
        && block.end <= len;
    if !ordered {
        return None;
    }
    let old_text = buffer.text_range(block.start..block.end);
    let ours = buffer.text_range(block.ours_start..ours_end);
    let theirs = buffer.text_range(block.theirs_start..theirs_end);
    let new_text = combine_choice(&ours, &theirs, choice);
    Some(Edit::replace(block.start, block.end, old_text, new_text))
}

/// Resolve several conflict blocks as one undoable transaction.
pub fn apply_conflict_choices(
    buffer: &mut TextBuffer,
    blocks: &[ConflictBlock],
    choice: ConflictChoice,
) -> Option<Transaction> {
    if blocks.is_empty() {
        return None;
    }
    let mut edits = Vec::with_capacity(blocks.len());
    let mut previous_end = 0usize;
    for block in blocks {
        let edit = validated_edit(buffer, block, choice, previous_end)?;
        previous_end = block.end;
        edits.push(edit);
    }
    let transaction = Transaction::from_edits(edits);
    buffer.apply(&transaction);
    Some(transaction)
}

/// Resolve a conflict block in a buffer as one undoable transaction.
pub fn apply_conflict_choice(
    buffer: &mut TextBuffer,
    block: &ConflictBlock,
    choice: ConflictChoice,
) -> Option<Transaction> {
    apply_conflict_choices(buffer, std::slice::from_ref(block), choice)
}

/// Choose the conflict containing `cursor`; if the cursor is outside all
/// markers and there is exactly one conflict, resolve that single block.
pub fn conflict_index_at_cursor(
    conflicts: &[ConflictBlock],
    cursor: usize,
    text_len: usize,
) -> Option<usize> {
    conflicts
        .iter()
        .position(|block| cursor >= block.start && cursor <= block.end)
        .or_else(|| (conflicts.len() == 1 && cursor <= text_len).then_some(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TWO_WAY: &str =
        "head\n<<<<<<< HEAD\nours one\nours two\n=======\ntheirs one\n>>>>>>> feature\n tail\n";

    #[test]
    fn parses_and_resolves_current_incoming_and_both() {
        let conflicts = find_conflicts(TWO_WAY);
        assert_eq!(conflicts.len(), 1);
        let block = &conflicts[0];
        assert_eq!(block.ours_label, "HEAD");
        assert_eq!(block.theirs_label, "feature");
        assert_eq!(
            resolve_conflict_choice(TWO_WAY, block, ConflictChoice::Current).as_deref(),
            Some("ours one\nours two\n")
        );
        assert_eq!(
            resolve_conflict_choice(TWO_WAY, block, ConflictChoice::Incoming).as_deref(),
            Some("theirs one\n")
        );
        assert_eq!(
            resolve_conflict_choice(TWO_WAY, block, ConflictChoice::Both).as_deref(),
            Some("ours one\nours two\ntheirs one\n")
        );
    }

    #[test]
    fn resolves_diff3_and_unicode_through_undoable_transaction() {
        let text = "前\n<<<<<<< HEAD\n当前\n||||||| base\n基线\n=======\n传入\n>>>>>>> other\n后\n";
        let mut buffer = TextBuffer::from_str(text);
        let conflicts = find_conflicts(&buffer.to_string());
        assert_eq!(conflicts.len(), 1);
        assert!(conflicts[0].base_separator_start.is_some());
        let tx = apply_conflict_choice(&mut buffer, &conflicts[0], ConflictChoice::Incoming)
            .expect("resolve conflict");
        assert_eq!(buffer.to_string(), "前\n传入\n后\n");
        assert!(find_conflicts(&buffer.to_string()).is_empty());
        assert_eq!(tx.edits.len(), 1);
        buffer.revert(&tx);
        assert_eq!(buffer.to_string(), text);
    }

    #[test]
    fn finds_multiple_blocks_and_ignores_unclosed_trailing_marker() {
        let text = "a\n<<<<<<< ours\none\n=======\nuno\n>>>>>>> theirs\nb\n<<<<<<< ours\ntwo\n=======\ndos\n>>>>>>> theirs\nc\n<<<<<<< broken\n";
        let conflicts = find_conflicts(text);
        assert_eq!(conflicts.len(), 2);
        assert_eq!(
            conflict_index_at_cursor(&conflicts, 0, text.chars().count()),
            None
        );
        assert_eq!(
            conflict_index_at_cursor(
                &conflicts,
                conflicts[1].separator_start,
                text.chars().count()
            ),
            Some(1)
        );
    }

    #[test]
    fn separator_requires_marker_line() {
        assert_eq!(
            find_conflicts("<<<<<<< a\nx\n========not\n>>>>>>> b\n").len(),
            0
        );
        assert_eq!(
            find_conflicts("<<<<<<< a\nx\n=======   \n>>>>>>> b\n").len(),
            1
        );
    }

    #[test]
    fn nested_start_recovers_for_following_complete_block() {
        let text =
            "x\n<<<<<<< broken\nold\n<<<<<<< real\nours\n=======\ntheirs\n>>>>>>> feature\ny\n";
        let conflicts = find_conflicts(text);
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].ours_label, "real");
        assert_eq!(conflicts[0].theirs_label, "feature");
    }

    #[test]
    fn crlf_markers_preserve_line_endings() {
        let text = "a\r\n<<<<<<< HEAD\r\n当前\r\n=======\r\n传入\r\n>>>>>>> other\r\nb\r\n";
        let conflicts = find_conflicts(text);
        assert_eq!(conflicts.len(), 1);
        assert_eq!(
            resolve_conflict_choice(text, &conflicts[0], ConflictChoice::Both).as_deref(),
            Some("当前\r\n传入\r\n")
        );
        let mut buffer = TextBuffer::from_str(text);
        apply_conflict_choice(&mut buffer, &conflicts[0], ConflictChoice::Incoming).unwrap();
        assert_eq!(buffer.to_string(), "a\r\n传入\r\nb\r\n");
    }

    #[test]
    fn resolves_all_conflicts_at_once_with_single_undo() {
        let text = "a\n<<<<<<< HEAD\none\n=======\nuno\n>>>>>>> feature\nb\n<<<<<<< HEAD\ntwo\n=======\ndos\n>>>>>>> feature\nc\n";
        let mut buffer = TextBuffer::from_str(text);
        let conflicts = find_conflicts(text);
        assert_eq!(conflicts.len(), 2);
        let tx = apply_conflict_choices(&mut buffer, &conflicts, ConflictChoice::Incoming)
            .expect("resolve all");
        assert_eq!(buffer.to_string(), "a\nuno\nb\ndos\nc\n");
        assert_eq!(tx.edits.len(), 2);
        buffer.revert(&tx);
        assert_eq!(buffer.to_string(), text);
    }
}
