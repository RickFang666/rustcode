//! Syntax-aware bracket matching and navigation helpers.
//!
//! Brackets covered by string/comment highlight spans are ignored. Default
//! pairs match VS Code's `()`/`[]`/`{}` behavior; language configurations may
//! supply single- or multi-character tokens (for example `${`/`}`,
//! `<!--`/`-->`) with shared closing tokens. All offsets are character offsets.

use std::sync::OnceLock;

use rc_core::{Point, TextBuffer};
use rc_ext::CharacterPair;

/// Upper bound for one bracket search, so malformed or huge files never turn
/// cursor navigation into an unbounded main-thread scan.
const MAX_BRACKET_SCAN_CHARS: usize = 200_000;

/// A matched bracket pair in character coordinates. Token lengths allow
/// multi-character brackets such as `${` and `-->` to be highlighted, selected
/// and removed as complete tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct BracketPair {
    pub open: usize,
    pub close: usize,
    pub open_len: usize,
    pub close_len: usize,
}

impl BracketPair {
    pub(super) fn open_end(self) -> usize {
        self.open.saturating_add(self.open_len)
    }

    pub(super) fn close_end(self) -> usize {
        self.close.saturating_add(self.close_len)
    }
}

static DEFAULT_BRACKET_PAIRS: OnceLock<Vec<CharacterPair>> = OnceLock::new();

/// Default single-character bracket pairs used when a language has no
/// `brackets` configuration. The static allocation is created once.
pub(super) fn default_bracket_pairs() -> &'static [CharacterPair] {
    DEFAULT_BRACKET_PAIRS
        .get_or_init(|| {
            vec![
                CharacterPair::new("(", ")"),
                CharacterPair::new("[", "]"),
                CharacterPair::new("{", "}"),
            ]
        })
        .as_slice()
}

/// Backwards-compatible helper for tests: whether `ch` is part of any
/// configured bracket token.
#[cfg(test)]
pub(super) fn is_bracket_with_pairs(ch: char, pairs: &[CharacterPair]) -> bool {
    pairs
        .iter()
        .any(|pair| pair.open.contains(ch) || pair.close.contains(ch))
}

fn ignored_at(buffer: &TextBuffer, offset: usize, is_ignored: &impl Fn(Point) -> bool) -> bool {
    offset < buffer.len_chars() && is_ignored(buffer.char_to_point(offset))
}

fn token_len(token: &str) -> usize {
    token.chars().count()
}

/// Match `token` at a character offset without allocating a substring.
fn token_matches_at(buffer: &TextBuffer, offset: usize, token: &str) -> bool {
    let rope = buffer.rope();
    for (index, expected) in (offset..).zip(token.chars()) {
        if rope.get_char(index) != Some(expected) {
            return false;
        }
    }
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenKind {
    /// Specific opening token identified by its pair index.
    Open(usize),
    /// A closing token; its text is checked against the expected pair close.
    Close,
    /// A token that is both the opening and closing side of one pair.
    SelfPair(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MatchedToken {
    start: usize,
    len: usize,
    kind: TokenKind,
}

fn matched_token_at(
    buffer: &TextBuffer,
    offset: usize,
    pairs: &[CharacterPair],
) -> Option<MatchedToken> {
    if offset >= buffer.len_chars() {
        return None;
    }
    let mut best: Option<MatchedToken> = None;
    for (pair_index, pair) in pairs.iter().enumerate() {
        if pair.open == pair.close {
            if pair.open.is_empty() {
                continue;
            }
            let len = token_len(&pair.open);
            if best.is_some_and(|candidate| len <= candidate.len) {
                continue;
            }
            if token_matches_at(buffer, offset, &pair.open) {
                best = Some(MatchedToken {
                    start: offset,
                    len,
                    kind: TokenKind::SelfPair(pair_index),
                });
            }
            continue;
        }
        // Open is checked before close so equal-length ties keep the opening
        // side first; longer tokens always replace shorter prefix matches.
        for (is_open, text) in [(true, pair.open.as_str()), (false, pair.close.as_str())] {
            if text.is_empty() {
                continue;
            }
            let len = token_len(text);
            if best.is_some_and(|candidate| len <= candidate.len) {
                continue;
            }
            if token_matches_at(buffer, offset, text) {
                best = Some(MatchedToken {
                    start: offset,
                    len,
                    kind: if is_open {
                        TokenKind::Open(pair_index)
                    } else {
                        TokenKind::Close
                    },
                });
            }
        }
    }
    best
}

fn token_ignored(
    buffer: &TextBuffer,
    token: MatchedToken,
    is_ignored: &impl Fn(Point) -> bool,
) -> bool {
    (token.start..token.start.saturating_add(token.len))
        .any(|offset| ignored_at(buffer, offset, is_ignored))
}

/// Find the next non-ignored bracket token starting at or after `from` and
/// ending at or before `limit`. Ignored multi-character tokens are skipped as
/// a whole so an inner prefix token (for example `{` inside `${`) is not
/// reclassified inside a string/comment.
fn next_token(
    buffer: &TextBuffer,
    from: usize,
    limit: usize,
    pairs: &[CharacterPair],
    is_ignored: &impl Fn(Point) -> bool,
) -> Option<MatchedToken> {
    let limit = limit.min(buffer.len_chars());
    let mut offset = from.min(limit);
    while offset < limit {
        if let Some(token) = matched_token_at(buffer, offset, pairs) {
            let end = token.start.saturating_add(token.len);
            if end <= limit {
                if !token_ignored(buffer, token, is_ignored) {
                    return Some(token);
                }
                offset = end;
                continue;
            }
        }
        offset += 1;
    }
    None
}

const MAX_FAST_BRACKET_PAIRS: usize = 32;

/// Stack-allocated single-character pairs for the hot path. Converting once
/// per operation avoids re-reading `String` tokens for every scanned character.
struct SingleCharPairs {
    len: usize,
    pairs: [(char, char); MAX_FAST_BRACKET_PAIRS],
}

impl SingleCharPairs {
    fn as_slice(&self) -> &[(char, char)] {
        &self.pairs[..self.len]
    }
}

/// Return a character-tuple table only for purely single-character pairs with
/// unique open and close characters. Multi-character tokens or duplicate
/// closers fall through to the generic token scanner.
fn single_char_pairs(pairs: &[CharacterPair]) -> Option<SingleCharPairs> {
    if pairs.len() > MAX_FAST_BRACKET_PAIRS {
        return None;
    }
    let mut converted = [('\0', '\0'); MAX_FAST_BRACKET_PAIRS];
    for (index, pair) in pairs.iter().enumerate() {
        let open = pair.open_char()?;
        let close = pair.close_char()?;
        if open == close {
            return None;
        }
        if converted[..index]
            .iter()
            .any(|&(existing_open, existing_close)| {
                existing_open == open || existing_close == close
            })
        {
            return None;
        }
        converted[index] = (open, close);
    }
    Some(SingleCharPairs {
        len: pairs.len(),
        pairs: converted,
    })
}

fn closing_for(open: char, pairs: &[(char, char)]) -> Option<char> {
    pairs
        .iter()
        .find(|(candidate, _)| *candidate == open)
        .map(|(_, close)| *close)
}

fn opening_for(close: char, pairs: &[(char, char)]) -> Option<char> {
    pairs
        .iter()
        .find(|(_, candidate)| *candidate == close)
        .map(|(open, _)| *open)
}

fn pair_index(open: char, pairs: &[(char, char)]) -> Option<usize> {
    pairs.iter().position(|(candidate, _)| *candidate == open)
}

fn is_single_bracket(ch: char, pairs: &[(char, char)]) -> bool {
    closing_for(ch, pairs).is_some() || opening_for(ch, pairs).is_some()
}

fn match_single_char_at(
    buffer: &TextBuffer,
    offset: usize,
    is_ignored: &impl Fn(Point) -> bool,
    pairs: &[(char, char)],
) -> Option<BracketPair> {
    if offset >= buffer.len_chars() || ignored_at(buffer, offset, is_ignored) {
        return None;
    }
    let ch = buffer.rope().get_char(offset)?;

    if let Some(close) = closing_for(ch, pairs) {
        let mut depth = 0usize;
        for (step, candidate) in buffer
            .rope()
            .chars_at(offset + 1)
            .take(MAX_BRACKET_SCAN_CHARS)
            .enumerate()
        {
            let index = offset + 1 + step;
            if candidate != ch && candidate != close {
                continue;
            }
            if ignored_at(buffer, index, is_ignored) {
                continue;
            }
            if candidate == ch {
                depth = depth.saturating_add(1);
            } else if depth == 0 {
                return Some(BracketPair {
                    open: offset,
                    close: index,
                    open_len: 1,
                    close_len: 1,
                });
            } else {
                depth -= 1;
            }
        }
        return None;
    }

    let open = opening_for(ch, pairs)?;
    let mut depth = 0usize;
    for (step, candidate) in buffer
        .rope()
        .chars_at(offset)
        .reversed()
        .take(MAX_BRACKET_SCAN_CHARS)
        .enumerate()
    {
        let index = offset.checked_sub(step + 1)?;
        if candidate != ch && candidate != open {
            continue;
        }
        if ignored_at(buffer, index, is_ignored) {
            continue;
        }
        if candidate == ch {
            depth = depth.saturating_add(1);
        } else if depth == 0 {
            return Some(BracketPair {
                open: index,
                close: offset,
                open_len: 1,
                close_len: 1,
            });
        } else {
            depth -= 1;
        }
    }
    None
}

fn close_token_matches_pair_at(
    buffer: &TextBuffer,
    close_start: usize,
    close_len: usize,
    pair: &CharacterPair,
) -> bool {
    token_len(&pair.close) == close_len && token_matches_at(buffer, close_start, &pair.close)
}

fn match_self_pair_forward(
    buffer: &TextBuffer,
    open_start: usize,
    open_len: usize,
    pair_index: usize,
    pairs: &[CharacterPair],
    is_ignored: &impl Fn(Point) -> bool,
) -> Option<BracketPair> {
    let target_pair = pairs.get(pair_index)?;
    if target_pair.open != target_pair.close || target_pair.close.is_empty() {
        return None;
    }
    let close_len = token_len(&target_pair.close);
    let mut cursor = open_start.saturating_add(open_len);
    let limit = cursor
        .saturating_add(MAX_BRACKET_SCAN_CHARS)
        .min(buffer.len_chars());
    while let Some(token) = next_token(buffer, cursor, limit, pairs, is_ignored) {
        cursor = token.start.saturating_add(token.len);
        if token.kind == TokenKind::SelfPair(pair_index) {
            return Some(BracketPair {
                open: open_start,
                close: token.start,
                open_len,
                close_len,
            });
        }
    }
    None
}

/// Resolve a self-pair token by pairing occurrences in order: the first token
/// is an opener, the next closes it, and so on within a bounded scan window.
/// Ignored tokens are skipped by `next_token`, so strings/comments do not flip
/// the pairing parity.
fn match_self_pair_at(
    buffer: &TextBuffer,
    offset: usize,
    token_len_at: usize,
    pair_index: usize,
    pairs: &[CharacterPair],
    is_ignored: &impl Fn(Point) -> bool,
) -> Option<BracketPair> {
    let target_pair = pairs.get(pair_index)?;
    if target_pair.open != target_pair.close || target_pair.close.is_empty() {
        return None;
    }
    let window_start = offset.saturating_sub(MAX_BRACKET_SCAN_CHARS);
    let mut preceding = 0usize;
    let mut previous = None;
    let mut cursor = window_start;
    while let Some(token) = next_token(buffer, cursor, offset, pairs, is_ignored) {
        cursor = token.start.saturating_add(token.len);
        if token.kind == TokenKind::SelfPair(pair_index) {
            preceding += 1;
            previous = Some(token);
        }
    }
    if preceding.is_multiple_of(2) {
        match_self_pair_forward(buffer, offset, token_len_at, pair_index, pairs, is_ignored)
    } else {
        previous.map(|open| BracketPair {
            open: open.start,
            close: offset,
            open_len: open.len,
            close_len: token_len_at,
        })
    }
}

/// Scan forward from an opening token. All openings that share the target
/// closing token contribute to nesting depth; unrelated bracket types do not
/// interfere, preserving VS Code's per-pair behavior for mismatched nesting.
fn match_forward_from_open(
    buffer: &TextBuffer,
    open_start: usize,
    open_len: usize,
    pair_index: usize,
    pairs: &[CharacterPair],
    is_ignored: &impl Fn(Point) -> bool,
) -> Option<BracketPair> {
    let target_pair = pairs.get(pair_index)?;
    if target_pair.close.is_empty() {
        return None;
    }
    if target_pair.open == target_pair.close {
        return match_self_pair_forward(
            buffer, open_start, open_len, pair_index, pairs, is_ignored,
        );
    }
    let close_len = token_len(&target_pair.close);
    let mut depth = 1usize;
    let mut cursor = open_start.saturating_add(open_len);
    let limit = cursor
        .saturating_add(MAX_BRACKET_SCAN_CHARS)
        .min(buffer.len_chars());
    while let Some(token) = next_token(buffer, cursor, limit, pairs, is_ignored) {
        cursor = token.start.saturating_add(token.len);
        match token.kind {
            TokenKind::Open(index) if pairs[index].close.as_str() == target_pair.close.as_str() => {
                depth = depth.saturating_add(1);
            }
            TokenKind::Close
                if token.len == close_len
                    && token_matches_at(buffer, token.start, &target_pair.close) =>
            {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(BracketPair {
                        open: open_start,
                        close: token.start,
                        open_len,
                        close_len,
                    });
                }
            }
            _ => {}
        }
    }
    None
}

/// Scan bounded text before a closing token to find its nearest unmatched
/// opening token. Every opening whose pair shares this closing token takes part
/// in the balance (for example JS `${` and `{` both close with `}`).
fn match_backward_from_close(
    buffer: &TextBuffer,
    close_start: usize,
    close_len: usize,
    pairs: &[CharacterPair],
    is_ignored: &impl Fn(Point) -> bool,
) -> Option<BracketPair> {
    let closing_pair_index = pairs
        .iter()
        .position(|pair| close_token_matches_pair_at(buffer, close_start, close_len, pair))?;
    let target_close = pairs[closing_pair_index].close.as_str();
    let window_start = close_start.saturating_sub(MAX_BRACKET_SCAN_CHARS);
    let mut stack: Vec<(usize, usize, usize)> = Vec::new();
    let mut cursor = window_start;
    while let Some(token) = next_token(buffer, cursor, close_start, pairs, is_ignored) {
        cursor = token.start.saturating_add(token.len);
        match token.kind {
            TokenKind::Open(index) if pairs[index].close.as_str() == target_close => {
                stack.push((token.start, index, token.len));
            }
            TokenKind::Close
                if token.len == close_len
                    && token_matches_at(buffer, token.start, target_close) =>
            {
                stack.pop();
            }
            _ => {}
        }
    }
    let (open, _, open_len) = stack.pop()?;
    Some(BracketPair {
        open,
        close: close_start,
        open_len,
        close_len,
    })
}

fn match_matched_token(
    buffer: &TextBuffer,
    token: MatchedToken,
    pairs: &[CharacterPair],
    is_ignored: &impl Fn(Point) -> bool,
) -> Option<BracketPair> {
    match token.kind {
        TokenKind::Open(pair_index) => match_forward_from_open(
            buffer,
            token.start,
            token.len,
            pair_index,
            pairs,
            is_ignored,
        ),
        TokenKind::Close => {
            match_backward_from_close(buffer, token.start, token.len, pairs, is_ignored)
        }
        TokenKind::SelfPair(pair_index) => match_self_pair_at(
            buffer,
            token.start,
            token.len,
            pair_index,
            pairs,
            is_ignored,
        ),
    }
}

/// From a specific bracket-token start, find its matching partner.
#[cfg(test)]
pub(super) fn match_bracket_at(
    buffer: &TextBuffer,
    offset: usize,
    is_ignored: &impl Fn(Point) -> bool,
) -> Option<BracketPair> {
    match_bracket_at_with_pairs(buffer, offset, is_ignored, default_bracket_pairs())
}

pub(super) fn match_bracket_at_with_pairs(
    buffer: &TextBuffer,
    offset: usize,
    is_ignored: &impl Fn(Point) -> bool,
    pairs: &[CharacterPair],
) -> Option<BracketPair> {
    if offset >= buffer.len_chars() || pairs.is_empty() || ignored_at(buffer, offset, is_ignored) {
        return None;
    }
    if let Some(fast) = single_char_pairs(pairs) {
        return match_single_char_at(buffer, offset, is_ignored, fast.as_slice());
    }
    let token = matched_token_at(buffer, offset, pairs)?;
    if token_ignored(buffer, token, is_ignored) {
        return None;
    }
    match_matched_token(buffer, token, pairs, is_ignored)
}

fn match_single_char_at_cursor(
    buffer: &TextBuffer,
    cursor_offset: usize,
    is_ignored: &impl Fn(Point) -> bool,
    pairs: &[(char, char)],
) -> Option<BracketPair> {
    let len = buffer.len_chars();
    let cursor_offset = cursor_offset.min(len);
    let mut candidates = [usize::MAX; 2];
    let mut count = 0usize;
    if cursor_offset < len {
        candidates[count] = cursor_offset;
        count += 1;
    }
    if cursor_offset > 0 {
        candidates[count] = cursor_offset - 1;
        count += 1;
    }
    for &offset in &candidates[..count] {
        let Some(ch) = buffer.rope().get_char(offset) else {
            continue;
        };
        if !is_single_bracket(ch, pairs) {
            continue;
        }
        if let Some(pair) = match_single_char_at(buffer, offset, is_ignored, pairs) {
            return Some(pair);
        }
    }
    None
}

/// Cursor positions on either side of (or inside) a bracket token count as
/// touching it; the right-hand token is preferred when two candidates touch.
#[cfg(test)]
pub(super) fn match_bracket_at_cursor(
    buffer: &TextBuffer,
    cursor_offset: usize,
    is_ignored: &impl Fn(Point) -> bool,
) -> Option<BracketPair> {
    match_bracket_at_cursor_with_pairs(buffer, cursor_offset, is_ignored, default_bracket_pairs())
}

pub(super) fn match_bracket_at_cursor_with_pairs(
    buffer: &TextBuffer,
    cursor_offset: usize,
    is_ignored: &impl Fn(Point) -> bool,
    pairs: &[CharacterPair],
) -> Option<BracketPair> {
    if pairs.is_empty() {
        return None;
    }
    if let Some(fast) = single_char_pairs(pairs) {
        return match_single_char_at_cursor(buffer, cursor_offset, is_ignored, fast.as_slice());
    }
    let len = buffer.len_chars();
    let cursor_offset = cursor_offset.min(len);
    let max_token_len = pairs
        .iter()
        .map(|pair| token_len(&pair.open).max(token_len(&pair.close)))
        .max()
        .unwrap_or(0);
    if max_token_len == 0 {
        return None;
    }
    let min_start = cursor_offset.saturating_sub(max_token_len);
    let mut best_len = 0usize;
    for start in min_start..=cursor_offset {
        let Some(token) = matched_token_at(buffer, start, pairs) else {
            continue;
        };
        if cursor_offset <= token.start.saturating_add(token.len)
            && !token_ignored(buffer, token, is_ignored)
        {
            best_len = best_len.max(token.len);
        }
    }
    if best_len == 0 {
        return None;
    }
    // Prefer the right-most token of the longest covering length (for example
    // the right `)` in `|)` when the previous character is `(`).
    for start in (min_start..=cursor_offset).rev() {
        let Some(token) = matched_token_at(buffer, start, pairs) else {
            continue;
        };
        if token.len != best_len
            || cursor_offset > token.start.saturating_add(token.len)
            || token_ignored(buffer, token, is_ignored)
        {
            continue;
        }
        if let Some(pair) = match_matched_token(buffer, token, pairs, is_ignored) {
            return Some(pair);
        }
    }
    None
}

fn find_single_char_enclosing(
    buffer: &TextBuffer,
    cursor_offset: usize,
    is_ignored: &impl Fn(Point) -> bool,
    pairs: &[(char, char)],
) -> Option<BracketPair> {
    if pairs.is_empty() {
        return None;
    }
    let len = buffer.len_chars();
    let cursor_offset = cursor_offset.min(len);
    let mut closes = vec![0usize; pairs.len()];
    let mut openers: Vec<Option<usize>> = vec![None; pairs.len()];
    let mut found = 0usize;

    for (step, ch) in buffer
        .rope()
        .chars_at(cursor_offset)
        .reversed()
        .take(MAX_BRACKET_SCAN_CHARS)
        .enumerate()
    {
        let Some(offset) = cursor_offset.checked_sub(step + 1) else {
            break;
        };
        if !is_single_bracket(ch, pairs) || ignored_at(buffer, offset, is_ignored) {
            continue;
        }
        if let Some(open) = opening_for(ch, pairs) {
            if let Some(index) = pair_index(open, pairs) {
                closes[index] = closes[index].saturating_add(1);
            }
        } else if closing_for(ch, pairs).is_some() {
            let Some(index) = pair_index(ch, pairs) else {
                continue;
            };
            if closes[index] > 0 {
                closes[index] -= 1;
            } else if openers[index].is_none() {
                openers[index] = Some(offset);
                found += 1;
                if found == pairs.len() {
                    break;
                }
            }
        }
    }

    let mut candidates: Vec<usize> = openers.into_iter().flatten().collect();
    candidates.sort_unstable_by(|left, right| right.cmp(left));
    candidates
        .into_iter()
        .find_map(|open| match_single_char_at(buffer, open, is_ignored, pairs))
}

fn find_generic_enclosing(
    buffer: &TextBuffer,
    cursor_offset: usize,
    is_ignored: &impl Fn(Point) -> bool,
    pairs: &[CharacterPair],
) -> Option<BracketPair> {
    let mut group_ids = vec![usize::MAX; pairs.len()];
    let mut group_reps: Vec<usize> = Vec::new();
    for (index, pair) in pairs.iter().enumerate() {
        if pair.close.is_empty() || pair.open == pair.close {
            continue;
        }
        let group = group_reps
            .iter()
            .position(|&representative| pairs[representative].close.as_str() == pair.close.as_str())
            .unwrap_or_else(|| {
                group_reps.push(index);
                group_reps.len() - 1
            });
        group_ids[index] = group;
    }
    if pairs.iter().all(|pair| pair.close.is_empty()) {
        return None;
    }
    let len = buffer.len_chars();
    let cursor_offset = cursor_offset.min(len);
    let window_start = cursor_offset.saturating_sub(MAX_BRACKET_SCAN_CHARS);
    let max_token_len = pairs
        .iter()
        .map(|pair| token_len(&pair.open).max(token_len(&pair.close)))
        .max()
        .unwrap_or(0);
    let scan_limit = cursor_offset.saturating_add(max_token_len).min(len);
    let mut stacks: Vec<Vec<(usize, usize, usize)>> = vec![Vec::new(); group_reps.len()];
    let mut self_open: Vec<Option<(usize, usize)>> = vec![None; pairs.len()];
    let mut cursor = window_start;
    while let Some(token) = next_token(buffer, cursor, scan_limit, pairs, is_ignored) {
        if token.start >= cursor_offset {
            break;
        }
        cursor = token.start.saturating_add(token.len);
        match token.kind {
            TokenKind::Open(index) => {
                let group = group_ids[index];
                if group != usize::MAX {
                    stacks[group].push((token.start, index, token.len));
                }
            }
            TokenKind::Close => {
                if let Some(group) = group_reps.iter().position(|&representative| {
                    close_token_matches_pair_at(
                        buffer,
                        token.start,
                        token.len,
                        &pairs[representative],
                    )
                }) {
                    stacks[group].pop();
                }
            }
            TokenKind::SelfPair(index) => {
                if self_open[index].take().is_none() {
                    self_open[index] = Some((token.start, token.len));
                }
            }
        }
    }
    let mut candidates: Vec<(usize, usize, usize)> = stacks
        .into_iter()
        .filter_map(|stack| stack.last().copied())
        .collect();
    for (index, pair) in pairs.iter().enumerate() {
        if pair.open == pair.close {
            if let Some((open, open_len)) = self_open[index] {
                candidates.push((open, index, open_len));
            }
        }
    }
    candidates.sort_unstable_by_key(|candidate| std::cmp::Reverse(candidate.0));
    candidates
        .into_iter()
        .find_map(|(open, pair_index, open_len)| {
            let pair =
                match_forward_from_open(buffer, open, open_len, pair_index, pairs, is_ignored)?;
            (pair.close >= cursor_offset).then_some(pair)
        })
}

/// Find the nearest bracket pair strictly enclosing the cursor.
#[cfg(test)]
pub(super) fn find_enclosing_brackets(
    buffer: &TextBuffer,
    cursor_offset: usize,
    is_ignored: &impl Fn(Point) -> bool,
) -> Option<BracketPair> {
    find_enclosing_brackets_with_pairs(buffer, cursor_offset, is_ignored, default_bracket_pairs())
}

pub(super) fn find_enclosing_brackets_with_pairs(
    buffer: &TextBuffer,
    cursor_offset: usize,
    is_ignored: &impl Fn(Point) -> bool,
    pairs: &[CharacterPair],
) -> Option<BracketPair> {
    if pairs.is_empty() {
        return None;
    }
    if let Some(fast) = single_char_pairs(pairs) {
        return find_single_char_enclosing(buffer, cursor_offset, is_ignored, fast.as_slice());
    }
    find_generic_enclosing(buffer, cursor_offset, is_ignored, pairs)
}

fn find_single_next(
    buffer: &TextBuffer,
    cursor_offset: usize,
    is_ignored: &impl Fn(Point) -> bool,
    pairs: &[(char, char)],
) -> Option<usize> {
    let cursor_offset = cursor_offset.min(buffer.len_chars());
    for (step, ch) in buffer
        .rope()
        .chars_at(cursor_offset)
        .take(MAX_BRACKET_SCAN_CHARS)
        .enumerate()
    {
        if !is_single_bracket(ch, pairs) {
            continue;
        }
        let offset = cursor_offset + step;
        if !ignored_at(buffer, offset, is_ignored) {
            return Some(offset);
        }
    }
    None
}

/// Find the start of the first non-ignored bracket token at/after the cursor.
#[cfg(test)]
pub(super) fn find_next_bracket(
    buffer: &TextBuffer,
    cursor_offset: usize,
    is_ignored: &impl Fn(Point) -> bool,
) -> Option<usize> {
    find_next_bracket_with_pairs(buffer, cursor_offset, is_ignored, default_bracket_pairs())
}

pub(super) fn find_next_bracket_with_pairs(
    buffer: &TextBuffer,
    cursor_offset: usize,
    is_ignored: &impl Fn(Point) -> bool,
    pairs: &[CharacterPair],
) -> Option<usize> {
    if pairs.is_empty() {
        return None;
    }
    if let Some(fast) = single_char_pairs(pairs) {
        return find_single_next(buffer, cursor_offset, is_ignored, fast.as_slice());
    }
    let cursor_offset = cursor_offset.min(buffer.len_chars());
    let limit = cursor_offset
        .saturating_add(MAX_BRACKET_SCAN_CHARS)
        .min(buffer.len_chars());
    next_token(buffer, cursor_offset, limit, pairs, is_ignored).map(|token| token.start)
}

/// Whether a cursor offset touches a bracket token occupying `[offset,
/// offset + token_len]` in character-boundary coordinates.
pub(super) fn cursor_touches_bracket(
    cursor_offset: usize,
    bracket_offset: usize,
    token_len: usize,
) -> bool {
    cursor_offset >= bracket_offset && cursor_offset <= bracket_offset.saturating_add(token_len)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn never_ignored(_: Point) -> bool {
        false
    }

    fn one(open: usize, close: usize) -> BracketPair {
        BracketPair {
            open,
            close,
            open_len: 1,
            close_len: 1,
        }
    }

    fn pairs(items: &[(&str, &str)]) -> Vec<CharacterPair> {
        items
            .iter()
            .map(|&(open, close)| CharacterPair::new(open, close))
            .collect()
    }

    #[test]
    fn matches_nested_and_multiline_brackets() {
        let buffer = TextBuffer::from_str("fn a() {\n    let x = [(1 + 2)];\n}\n");
        let outer = match_bracket_at(&buffer, 7, &never_ignored).unwrap();
        assert_eq!(outer, one(7, 32));
        assert_eq!(
            match_bracket_at(&buffer, 21, &never_ignored),
            Some(one(21, 29))
        );
    }

    #[test]
    fn cursor_touches_either_side_and_prefers_right_bracket() {
        let buffer = TextBuffer::from_str("()");
        assert_eq!(
            match_bracket_at_cursor(&buffer, 0, &never_ignored),
            Some(one(0, 1))
        );
        assert_eq!(
            match_bracket_at_cursor(&buffer, 1, &never_ignored),
            Some(one(0, 1))
        );
        assert_eq!(
            match_bracket_at_cursor(&buffer, 2, &never_ignored),
            Some(one(0, 1))
        );
    }

    #[test]
    fn ignored_ranges_do_not_balance_outer_brackets() {
        let buffer = TextBuffer::from_str("(( ignored ))\n");
        let ignored = |point: Point| point.line == 0 && (1..=11).contains(&point.column);
        assert_eq!(match_bracket_at(&buffer, 0, &ignored), Some(one(0, 12)));
        assert_eq!(match_bracket_at(&buffer, 1, &ignored), None);
        assert_eq!(find_next_bracket(&buffer, 2, &ignored), Some(12));
    }

    #[test]
    fn enclosing_prefers_innermost_pair_before_and_after_cursor() {
        let buffer = TextBuffer::from_str("outside { outer [ inner { x } ] tail }");
        let cursor = 25;
        assert_eq!(
            find_enclosing_brackets(&buffer, cursor, &never_ignored),
            Some(one(24, 28))
        );
        let cursor = 19;
        assert_eq!(
            find_enclosing_brackets(&buffer, cursor, &never_ignored),
            Some(one(16, 30))
        );
    }

    #[test]
    fn next_bracket_respects_utf8_char_offsets() {
        let buffer = TextBuffer::from_str("中文 (value)");
        assert_eq!(find_next_bracket(&buffer, 0, &never_ignored), Some(3));
        assert_eq!(
            match_bracket_at(&buffer, 3, &never_ignored),
            Some(one(3, 9))
        );
    }

    #[test]
    fn custom_single_character_pairs_match_and_find_enclosing() {
        let configured = pairs(&[("«", "»"), ("‹", "›")]);
        let buffer = TextBuffer::from_str("«outer ‹inner› tail»");
        let inner_open = "«outer ".chars().count();
        let inner_close = inner_open + "‹inner›".chars().count() - 1;
        let outer_close = buffer.len_chars() - 1;
        assert!(is_bracket_with_pairs('«', &configured));
        assert!(!is_bracket_with_pairs('(', &configured));
        assert_eq!(match_bracket_at(&buffer, 0, &never_ignored), None);
        assert_eq!(
            match_bracket_at_with_pairs(&buffer, 0, &never_ignored, &configured),
            Some(one(0, outer_close))
        );
        assert_eq!(
            match_bracket_at_with_pairs(&buffer, inner_open, &never_ignored, &configured),
            Some(one(inner_open, inner_close))
        );
        assert_eq!(
            find_enclosing_brackets_with_pairs(
                &buffer,
                inner_open + 2,
                &never_ignored,
                &configured
            ),
            Some(one(inner_open, inner_close))
        );
        assert_eq!(
            find_next_bracket_with_pairs(&buffer, 1, &never_ignored, &configured),
            Some(inner_open)
        );
    }

    #[test]
    fn multi_character_pairs_match_shared_closers_and_span_lengths() {
        let configured = pairs(&[("${", "}"), ("{", "}"), ("[", "]"), ("(", ")")]);
        let source = "const s = `${ {a: [1]} }`;";
        let buffer = TextBuffer::from_str(source);
        let dollar_open = source.find("${").unwrap();
        let last_close = source.rfind('}').unwrap();
        assert_eq!(
            match_bracket_at_with_pairs(&buffer, dollar_open, &never_ignored, &configured),
            Some(BracketPair {
                open: dollar_open,
                close: last_close,
                open_len: 2,
                close_len: 1,
            })
        );
        assert_eq!(
            match_bracket_at_cursor_with_pairs(
                &buffer,
                dollar_open + 1,
                &never_ignored,
                &configured
            ),
            Some(BracketPair {
                open: dollar_open,
                close: last_close,
                open_len: 2,
                close_len: 1,
            })
        );
        let nested_open = source.find("{a:").unwrap();
        let nested_close = source[nested_open..].find('}').unwrap() + nested_open;
        assert_eq!(
            match_bracket_at_with_pairs(&buffer, nested_open, &never_ignored, &configured),
            Some(BracketPair {
                open: nested_open,
                close: nested_close,
                open_len: 1,
                close_len: 1,
            })
        );
    }

    #[test]
    fn multi_character_comment_tokens_enclosed_markup_and_find_enclosing() {
        let configured = pairs(&[("<!--", "-->"), ("{", "}")]);
        let source = "<!-- outer { inner } tail -->";
        let buffer = TextBuffer::from_str(source);
        let inner_open = source.find('{').unwrap();
        let inner_close = source.find('}').unwrap();
        let outer_close = source.find("-->").unwrap();
        assert_eq!(
            match_bracket_at_with_pairs(&buffer, 0, &never_ignored, &configured),
            Some(BracketPair {
                open: 0,
                close: outer_close,
                open_len: 4,
                close_len: 3,
            })
        );
        assert_eq!(
            find_enclosing_brackets_with_pairs(
                &buffer,
                inner_open + 2,
                &never_ignored,
                &configured
            ),
            Some(BracketPair {
                open: inner_open,
                close: inner_close,
                open_len: 1,
                close_len: 1,
            })
        );
        assert_eq!(
            find_enclosing_brackets_with_pairs(
                &buffer,
                outer_close - 1,
                &never_ignored,
                &configured
            ),
            Some(BracketPair {
                open: 0,
                close: outer_close,
                open_len: 4,
                close_len: 3,
            })
        );
        assert!(cursor_touches_bracket(2, 0, 4));
        assert!(cursor_touches_bracket(4, 0, 4));
        assert!(!cursor_touches_bracket(5, 0, 4));
        assert_eq!(
            match_bracket_at_cursor_with_pairs(&buffer, 4, &never_ignored, &configured),
            Some(BracketPair {
                open: 0,
                close: outer_close,
                open_len: 4,
                close_len: 3,
            })
        );
    }

    #[test]
    fn self_pair_brackets_pair_in_order_and_find_enclosing() {
        let configured = pairs(&[("|", "|")]);
        assert!(single_char_pairs(&configured).is_none());
        let buffer = TextBuffer::from_str("|a| |b|");
        assert_eq!(
            match_bracket_at_with_pairs(&buffer, 0, &never_ignored, &configured),
            Some(one(0, 2))
        );
        assert_eq!(
            match_bracket_at_with_pairs(&buffer, 2, &never_ignored, &configured),
            Some(one(0, 2))
        );
        assert_eq!(
            match_bracket_at_with_pairs(&buffer, 4, &never_ignored, &configured),
            Some(one(4, 6))
        );
        assert_eq!(
            match_bracket_at_with_pairs(&buffer, 6, &never_ignored, &configured),
            Some(one(4, 6))
        );
        assert_eq!(
            find_enclosing_brackets_with_pairs(&buffer, 1, &never_ignored, &configured),
            Some(one(0, 2))
        );
        assert_eq!(
            find_enclosing_brackets_with_pairs(&buffer, 3, &never_ignored, &configured),
            None
        );
        assert_eq!(
            find_enclosing_brackets_with_pairs(&buffer, 5, &never_ignored, &configured),
            Some(one(4, 6))
        );
        assert_eq!(
            match_bracket_at_cursor_with_pairs(&buffer, 1, &never_ignored, &configured),
            Some(one(0, 2))
        );

        let odd = TextBuffer::from_str("|a| |");
        assert_eq!(
            match_bracket_at_with_pairs(&odd, 4, &never_ignored, &configured),
            None
        );
    }

    #[test]
    fn self_pair_brackets_support_multichar_mixed_and_ignored_tokens() {
        let configured = pairs(&[("::", "::"), ("(", ")")]);
        let source = "::a:: ::b::";
        let buffer = TextBuffer::from_str(source);
        let hits: Vec<usize> = source
            .match_indices("::")
            .map(|(offset, _)| offset)
            .collect();
        assert_eq!(hits, vec![0, 3, 6, 9]);
        let multi = |open: usize, close: usize| BracketPair {
            open,
            close,
            open_len: 2,
            close_len: 2,
        };
        assert_eq!(
            match_bracket_at_with_pairs(&buffer, 0, &never_ignored, &configured),
            Some(multi(0, 3))
        );
        assert_eq!(
            match_bracket_at_with_pairs(&buffer, 3, &never_ignored, &configured),
            Some(multi(0, 3))
        );
        assert_eq!(
            match_bracket_at_with_pairs(&buffer, 6, &never_ignored, &configured),
            Some(multi(6, 9))
        );
        assert_eq!(
            find_enclosing_brackets_with_pairs(&buffer, 7, &never_ignored, &configured),
            Some(multi(6, 9))
        );
        assert_eq!(
            find_enclosing_brackets_with_pairs(&buffer, 4, &never_ignored, &configured),
            None
        );

        let mixed = pairs(&[("|", "|"), ("(", ")")]);
        let buffer = TextBuffer::from_str("| (x) |");
        assert_eq!(
            find_enclosing_brackets_with_pairs(&buffer, 3, &never_ignored, &mixed),
            Some(one(2, 4))
        );
        assert_eq!(
            find_enclosing_brackets_with_pairs(&buffer, 1, &never_ignored, &mixed),
            Some(one(0, 6))
        );

        let buffer = TextBuffer::from_str("|a| |ignored|");
        let ignored = |point: Point| point.column >= 4;
        assert_eq!(
            match_bracket_at_with_pairs(&buffer, 0, &ignored, &pairs(&[("|", "|")])),
            Some(one(0, 2))
        );
        assert_eq!(
            match_bracket_at_with_pairs(&buffer, 4, &ignored, &pairs(&[("|", "|")])),
            None
        );
    }
}
