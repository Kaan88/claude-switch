//! Quote reply: the conversation's selection, as Copy gives it, added to the message box as a
//! Markdown quote. `> ` goes before each line (an empty line is `>` alone), an empty line follows,
//! and the caret waits on the line below it. A draft already in the box is kept: the quote goes at
//! its end, after a blank line. Claude tabs' Chat (`ui::select`) and the OpenCode chat share it.

/// The selection as a quote block, with no line break after its last line. Windows and old Mac
/// line breaks count as one, and the Unicode line and paragraph separators and NEL are line
/// breaks too (the message boxes turn them into one, so each needs its own `> `). Only the one
/// line break Copy may end with is dropped; empty lines the selection ends with are quoted.
pub(in crate::view) fn block(selection: &str) -> String {
    let text = selection.replace("\r\n", "\n").replace(['\r', '\u{2028}', '\u{2029}', '\u{85}'], "\n");
    text.strip_suffix('\n')
        .unwrap_or(&text)
        .split('\n')
        .map(|line| if line.is_empty() { ">".to_owned() } else { format!("> {line}") })
        .collect::<Vec<_>>()
        .join("\n")
}

/// What to add at the end of `draft` to quote `selection`: a blank line after a draft, the
/// block, then an empty line. The caret goes after it all.
pub(in crate::view) fn addition(draft: &str, selection: &str) -> String {
    let breaks = trailing_breaks(draft);
    let gap = if draft.is_empty() { 0 } else { 2usize.saturating_sub(breaks) };
    format!("{}{}\n\n", "\n".repeat(gap), block(selection))
}

/// How many line breaks the text ends with, up to two (`\r\n` is one).
fn trailing_breaks(text: &str) -> usize {
    let mut rest = text;
    let mut count = 0;
    while count < 2 {
        if let Some(before) = rest.strip_suffix("\r\n").or_else(|| rest.strip_suffix(['\n', '\r'])) {
            rest = before;
            count += 1;
        } else {
            break;
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_line_is_quoted_and_an_empty_line_is_a_bare_mark() {
        assert_eq!(block("one line"), "> one line");
        assert_eq!(block("first\nsecond\nthird"), "> first\n> second\n> third");
        assert_eq!(block("para one\n\npara two"), "> para one\n>\n> para two");
        assert_eq!(block("a\n\n\nb"), "> a\n>\n>\n> b");
        // Spaces and tabs are kept as the selection had them.
        assert_eq!(block("  indented\n\tcode"), ">   indented\n> \tcode");
    }

    #[test]
    fn only_the_final_line_break_goes_and_windows_breaks_do_not_add_lines() {
        assert_eq!(block("ends with a break\n"), "> ends with a break");
        // A selected empty line after the text is kept, quoted.
        assert_eq!(block("first\n\n"), "> first\n>");
        assert_eq!(block("two\n\n\n"), "> two\n>\n>");
        assert_eq!(block("one\r\ntwo\r\n\r\nthree\r\n"), "> one\n> two\n>\n> three");
        assert_eq!(block("old\rmac"), "> old\n> mac");
    }

    #[test]
    fn unicode_line_and_paragraph_separators_are_line_breaks() {
        assert_eq!(block("one\u{2028}two"), "> one\n> two");
        assert_eq!(block("one\u{2029}\u{2029}two"), "> one\n>\n> two");
        assert_eq!(block("one\u{85}two\u{2028}"), "> one\n> two");
    }

    #[test]
    fn a_selection_that_is_already_a_quote_nests_one_level_deeper() {
        assert_eq!(block("> said before\n> and more"), "> > said before\n> > and more");
        assert_eq!(block(">tight"), "> >tight");
        assert_eq!(block("> quoted\n\nreply"), "> > quoted\n>\n> reply");
    }

    #[test]
    fn an_empty_box_gets_the_quote_and_an_empty_line_with_the_caret_below() {
        let added = addition("", "hello");
        assert_eq!(added, "> hello\n\n");
        // The caret, at the end, is on the third line: quote, empty line, caret.
        assert_eq!(added.split('\n').collect::<Vec<_>>(), ["> hello", "", ""]);
    }

    #[test]
    fn a_draft_is_kept_and_the_quote_follows_it_after_one_blank_line() {
        assert_eq!(format!("draft{}", addition("draft", "x")), "draft\n\n> x\n\n");
        assert_eq!(addition("draft\n", "x"), "\n> x\n\n");
        assert_eq!(addition("draft\n\n", "x"), "> x\n\n");
        assert_eq!(addition("draft\n\n\n", "x"), "> x\n\n", "never takes away what the draft has");
        assert_eq!(addition("draft\r\n", "x"), "\n> x\n\n");
        // A second quote after a first one: one blank line between them, as after any draft.
        let first = addition("", "a");
        assert_eq!(format!("{first}{}", addition(&first, "b")), "> a\n\n> b\n\n");
    }
}
