//! Display text shared by worker log formats.
use std::collections::VecDeque;

pub(super) fn display_chars(mut value: &str, multiline: bool) -> impl Iterator<Item = char> {
    std::iter::from_fn(move || {
        while value.starts_with('\u{1b}') {
            value = &value[crate::transcript::escape_len(value)..];
        }
        let c = value.chars().next()?;
        value = &value[c.len_utf8()..];
        if multiline && matches!(c, '\r' | '\n') {
            if c == '\r' {
                value = value.strip_prefix('\n').unwrap_or(value);
            }
            return Some('\n');
        }
        Some(if c.is_control() { ' ' } else { c })
    })
}

/// Preserve spaces inside quoted arguments and file names while keeping the row on one line.
pub(super) fn line(value: &str, limit: usize) -> String {
    display_chars(value, false).take(limit).collect()
}

/// Combining marks, joiners and variation selectors, which belong to the character before them.
fn continues_grapheme(c: char) -> bool {
    matches!(
        c,
        '\u{300}'..='\u{36F}'
            | '\u{483}'..='\u{489}'
            | '\u{591}'..='\u{5BD}'
            | '\u{5BF}' | '\u{5C1}'..='\u{5C2}' | '\u{5C4}'..='\u{5C5}' | '\u{5C7}'
            | '\u{610}'..='\u{61A}'
            | '\u{64B}'..='\u{65F}'
            | '\u{670}'
            | '\u{6D6}'..='\u{6DC}'
            | '\u{6DF}'..='\u{6E4}'
            | '\u{900}'..='\u{903}'
            | '\u{93A}'..='\u{93C}'
            | '\u{93E}'..='\u{94F}'
            | '\u{E31}' | '\u{E34}'..='\u{E3A}' | '\u{E47}'..='\u{E4E}'
            | '\u{1AB0}'..='\u{1AFF}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{200C}'..='\u{200D}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FE20}'..='\u{FE2F}'
            | '\u{1F3FB}'..='\u{1F3FF}'
    )
}

/// Keep the final 300 characters after squeezing whitespace, even for multi-MiB output.
pub(super) fn output_tail(chars: impl Iterator<Item = char>) -> String {
    const LIMIT: usize = 300;
    let mut tail = VecDeque::with_capacity(LIMIT);
    let mut space = false;
    let mut truncated = false;
    for c in chars {
        if c.is_whitespace() {
            space = !tail.is_empty();
            continue;
        }
        for visible in space.then_some(' ').into_iter().chain([c]) {
            if tail.len() == LIMIT {
                tail.pop_front();
                truncated = true;
            }
            tail.push_back(visible);
        }
        space = false;
    }
    // The cut may have taken the base of a grapheme: do not begin with what only goes onto one.
    while truncated && tail.front().is_some_and(|&c| c == ' ' || continues_grapheme(c)) {
        tail.pop_front();
    }
    truncated.then_some('…').into_iter().chain(tail).collect()
}
