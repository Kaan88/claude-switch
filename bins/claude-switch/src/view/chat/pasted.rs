//! Long pastes in the message box: a card above the text instead of the text itself, sent after
//! what was typed as pastes of their own, so that Claude Code records each in its own tags and the
//! sent message shows the same card (owner, 2026-12-13; `ui::rows::PasteCard`).

use super::Chip;

/// Claude Code's own size for its `[Pasted text #n +m lines]` marker (2.1.346, measured): more
/// than 800 characters (UTF-16 units) or more than two line breaks.
const MAX_CHARS: usize = 800;
const MAX_BREAKS: usize = 2;

/// A paste that becomes a card: one Claude Code would show as its marker.
pub(super) fn long(text: &str) -> bool {
    let text = text.trim_matches(['\n', '\r']);
    text.encode_utf16().count() > MAX_CHARS || text.matches('\n').count() > MAX_BREAKS
}

/// The paste as a card keeps it as the box would: line breaks as `\n`, no other control
/// character but tabs, and without the blank lines around it.
pub(super) fn card_text(text: &str) -> String {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let text: String = text.chars().filter(|&c| !c.is_control() || c == '\n' || c == '\t').collect();
    text.trim_matches('\n').to_owned()
}

/// The card's first line (the first that is not blank) and its number of lines.
pub(super) fn summary(text: &str) -> (&str, usize) {
    let first = text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("");
    (first, text.lines().count().max(1))
}

/// "Pasted text · N lines", as the sent message's card says it.
pub(super) fn detail(lines: usize) -> String {
    if lines > 1 { format!("Pasted text · {lines} lines") } else { "Pasted text".to_owned() }
}

/// The pastes of a draft, in order.
pub(super) fn of(chips: &[Chip]) -> impl Iterator<Item = &str> {
    chips.iter().filter_map(|chip| match chip {
        Chip::Paste(text) => Some(text.as_str()),
        _ => None,
    })
}

/// A draft's text with its pastes put back after it, a blank line between each: what a saved tab,
/// an unsent draft and a relaunch keep (the box gets them back as text).
pub(super) fn joined(text: &str, chips: &[Chip]) -> String {
    let mut out = text.to_owned();
    for paste in of(chips) {
        if !out.trim().is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(paste);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_paste_is_a_card_where_claude_code_shows_its_marker() {
        assert!(!long(&"x".repeat(800)));
        assert!(long(&"x".repeat(801)));
        // UTF-16 units, as Claude Code counts: 400 emoji are 800 units.
        assert!(!long(&"😀".repeat(400)));
        assert!(long(&"😀".repeat(401)));
        assert!(!long("a\nb\nc"));
        assert!(long("a\nb\nc\nd"));
        // Line breaks around it are not counted: they are not part of the card.
        assert!(!long("\n\na\nb\nc\n\n"));
    }

    #[test]
    fn a_draft_saved_with_pastes_keeps_them_as_text_after_what_was_typed() {
        let chips = [Chip::Paste("one\ntwo".into()), Chip::Path("a.txt".into()), Chip::Paste("three".into())];
        assert_eq!(joined("Look:", &chips), "Look:\n\none\ntwo\n\nthree");
        assert_eq!(joined("", &chips), "one\ntwo\n\nthree");
        assert_eq!(joined("Look:", &[]), "Look:");
        assert_eq!(card_text("\r\n\r\nline 1\r\nline\x1b 2\r\n"), "line 1\nline 2");
        assert_eq!(summary("\n  \n  first \nsecond"), ("first", 4));
        assert_eq!(detail(1), "Pasted text");
        assert_eq!(detail(41), "Pasted text · 41 lines");
    }
}
