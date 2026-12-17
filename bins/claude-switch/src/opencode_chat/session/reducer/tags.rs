//! Magic Context labels echoed in OpenCode replies. Work in source offsets so Copy
//! gets the same Markdown as the pane, including literal examples in code.

use std::ops::Range;

use mdview_core::html::{Token, Tokenizer};
use pulldown_cmark::{Event, LinkType, Options, Parser, Tag, utils::TextMergeWithOffset};

const DROPPED: &str = "[dropped ";

/// Only an unfinished stream can still turn a trailing prefix into a tag.
fn strip_tag(s: &str, streaming: bool) -> Option<&str> {
    if streaming && !s.is_empty() && DROPPED.starts_with(s) {
        return Some("");
    }
    let dropped = s.starts_with(DROPPED);
    let digits = s.strip_prefix(DROPPED).unwrap_or(s).strip_prefix('§')?;
    let tail = digits.trim_start_matches(|c: char| c.is_ascii_digit());
    if streaming && tail.is_empty() {
        return Some("");
    }
    if tail.len() == digits.len() {
        return None;
    }
    let rest = tail.strip_prefix('§')?;
    if dropped && !(streaming && rest.is_empty()) {
        return rest.strip_prefix(']');
    }
    Some(rest)
}

/// Keep in sync with mdview_core's private parse::options, used by view/preview.rs.
fn prose(source: &str) -> impl Iterator<Item = Range<usize>> {
    const VOID: &[&str] = &[
        "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source", "track", "wbr",
    ];
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_GFM
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_MATH;
    let events = Parser::new_ext(source, options).into_offset_iter();
    let mut protected_until = 0;
    let mut html_depth = 0usize;
    // Brackets in a literal [dropped ...] can come as separate text events.
    TextMergeWithOffset::new(events).filter_map(move |(event, span)| {
        if span.start < protected_until {
            return None;
        }
        match event {
            Event::Start(Tag::CodeBlock(_) | Tag::Link { link_type: LinkType::Autolink | LinkType::Email, .. }) => {
                protected_until = span.end;
            }
            Event::InlineHtml(html) => match Tokenizer::new(&html).next() {
                Some(Token::Open { name, self_closing: false, .. }) => {
                    if !VOID.iter().any(|tag| tag.eq_ignore_ascii_case(name)) {
                        html_depth += 1;
                    }
                }
                Some(Token::Close { .. }) => html_depth = html_depth.saturating_sub(1),
                _ => {}
            },
            // Code spans, HTML, math and link destinations aren't prose events.
            Event::Text(_) if html_depth == 0 => return Some(span),
            _ => {}
        }
        None
    })
}

/// None means the source itself is ready to display.
pub(super) fn hide(source: &str, streaming: bool) -> Option<String> {
    let pending = streaming && (1..=DROPPED.len()).any(|n| source.ends_with(&DROPPED[..n]));
    if !pending && !source.contains('§') {
        return None;
    }
    // The common streamed reply has just one bare label at byte zero. It
    // cannot be inside Markdown syntax, so avoid parsing the growing body.
    if !pending
        && source.starts_with('§')
        && let Some(rest) = strip_tag(source, streaming)
        && !rest.contains('§')
    {
        return Some(rest.strip_prefix(' ').unwrap_or(rest).to_owned());
    }

    // Removing a label can uncover a fence or create the blank line required
    // before indented code. Resolve those boundaries before editing the body.
    let exposed =
        if source.contains("~~~") || source.contains("```") || source.contains("\n    ") || source.contains("\n\t") {
            filter(source, false, true)
        } else {
            None
        };
    filter(exposed.as_deref().unwrap_or(source), streaming, false).or(exposed)
}

fn before_code(next: &str) -> bool {
    next.starts_with("~~~")
        || next.starts_with("```")
        || next
            .strip_prefix('\r')
            .unwrap_or(next)
            .strip_prefix('\n')
            .is_some_and(|line| line.starts_with("    ") || line.starts_with('\t'))
}

fn filter(source: &str, streaming: bool, boundaries_only: bool) -> Option<String> {
    let mut out = String::new();
    let mut from = 0;
    for span in prose(source) {
        let text = &source[span.clone()];
        if !(text.contains('§') || streaming && text.contains('[')) {
            continue;
        }
        let mut links = mdview_core::autolink::find_links(text).into_iter().peekable();
        for (offset, _) in text.match_indices(['§', '[']) {
            let start = span.start + offset;
            if start < from {
                continue;
            }
            // Check the source tail: the final space of a pending "[dropped "
            // may fall just outside the parser's last text span.
            let Some(after) = strip_tag(&source[start..], streaming) else { continue };
            while links.peek().is_some_and(|&(_, end, _)| end <= offset) {
                links.next();
            }
            if links.peek().is_some_and(|&(begin, _, _)| begin <= offset) {
                continue;
            }

            let end = source.len() - after.len();
            let next = after.strip_prefix(' ').unwrap_or(after);
            if boundaries_only && !before_code(next) {
                continue;
            }
            out.push_str(&source[from..start]);
            from = end;
            // Remove at most one separator. Never eat indentation or a line ending.
            let left = out.trim_end_matches([' ', '\t']);
            let at_margin = left.is_empty() || left.ends_with('\n');
            if !at_margin
                && (after.is_empty() || after.starts_with(['\r', '\n', '.', ',', ';', ':', '!', '?']))
                && out.ends_with(' ')
            {
                out.pop();
            } else if at_margin || out.ends_with(' ') {
                from += after.len() - next.len();
            }
        }
    }
    if from == 0 {
        return None;
    }
    out.push_str(&source[from..]);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_only_numeric_labels_and_their_gaps() {
        for (raw, shown) in [
            ("§11831§ Hello", "Hello"),
            ("§1§ \r\n\r\nHello", "\r\n\r\nHello"),
            ("One §2§ two §3§.", "One two."),
            ("One  §2§  two", "One   two"),
            ("§1§§2§ [dropped §30§] Done §4§", "Done"),
            ("One [dropped §123§] two", "One two"),
            ("a§0§b", "ab"),
            ("§5.2 §§ § §٣§ §-1§ §12", "§5.2 §§ § §٣§ §-1§ §12"),
        ] {
            assert_eq!(hide(raw, false).as_deref().unwrap_or(raw), shown, "{raw:?}");
        }
        assert_eq!(hide("No labels here.", true), None);
    }

    #[test]
    fn keeps_fences_indentation_and_line_endings() {
        for (raw, shown) in [
            ("Example:\n§1§\n~~~txt\n§2§\n~~~\n§3§ Done", "Example:\n\n~~~txt\n§2§\n~~~\nDone"),
            ("Example:\n§1§ ~~~txt\n§2§\n~~~\n§3§ Done", "Example:\n~~~txt\n§2§\n~~~\nDone"),
            ("- Parent\n  §1§ - Child", "- Parent\n  - Child"),
            ("- Parent\n§1§   - Child", "- Parent\n  - Child"),
            ("Intro\n§1§\n\n    §2§\n\nTail §3§", "Intro\n\n\n    §2§\n\nTail"),
            ("Intro\n§1§\n    §2§\n\nTail §3§", "Intro\n\n    §2§\n\nTail"),
        ] {
            for eol in ["\n", "\r\n"] {
                let input = raw.replace('\n', eol);
                assert_eq!(hide(&input, false), Some(shown.replace('\n', eol)), "{input:?}");
            }
        }
    }

    #[test]
    fn does_not_rewrite_links_or_html() {
        let protected = "[go](https://example.com/§1§) <https://example.org/§2§> https://example.net/§3§ \
            <span title=\"§4§\">§5§</span> <!-- §6§ -->\n\n<div>\n§7§\n</div>";
        assert_eq!(hide(&format!("§8§ {protected}\n\n§9§ Done"), false), Some(format!("{protected}\n\nDone")));
    }

    #[test]
    fn code_spans_cannot_cross_table_cell_boundaries() {
        let raw = "a | b\n---|---\n`x | §1§ y`\n`§2§` | §3§ ok";
        assert_eq!(hide(raw, false).as_deref(), Some("a | b\n---|---\n`x | y`\n`§2§` | ok"));
    }

    #[test]
    fn preserves_inline_fenced_and_indented_code() {
        assert_eq!(hide("§1§ ~~~\n§2§\n~~~", false).as_deref(), Some("~~~\n§2§\n~~~"));
        let code = "Try `§1§` or ``a ` [dropped §2§]``.\n\n~~~txt\n§3§\n~~~\n\n```\n[dropped §4§]\n```\n\n    §5§\n";
        assert_eq!(hide(&format!("§6§ {code}\n§7§ Done"), false), Some(format!("{code}\nDone")));
        assert_eq!(hide("```\n§12", true), None);
    }
}
