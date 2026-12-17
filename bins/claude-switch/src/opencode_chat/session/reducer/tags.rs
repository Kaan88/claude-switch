//! Magic Context labels echoed in OpenCode replies. Work in source offsets so Copy
//! gets the same Markdown as the pane, including literal examples in code.

use pulldown_cmark::{Event, Parser, Tag};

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

/// None means the source itself is ready to display.
pub(super) fn hide(source: &str, streaming: bool) -> Option<String> {
    // A leading label can itself obscure a Markdown fence. Usually it's the only
    // label, so the whole streaming reply can skip Markdown parsing as well.
    let mut raw = source;
    while let Some(rest) = strip_tag(raw, streaming) {
        raw = rest.trim_start_matches([' ', '\t']).trim_start_matches(['\r', '\n']);
    }
    let pending = streaming && (1..=DROPPED.len()).any(|n| raw.ends_with(&DROPPED[..n]));
    if !pending && !raw.contains('§') {
        return (raw.len() != source.len()).then(|| raw.to_owned());
    }

    let mut code = Parser::new(raw)
        .into_offset_iter()
        .filter_map(|(event, span)| matches!(event, Event::Code(_) | Event::Start(Tag::CodeBlock(_))).then_some(span))
        .peekable();
    let mut out = String::new();
    let mut from = 0;
    for (start, _) in raw.match_indices(['§', '[']) {
        if start < from {
            continue;
        }
        let Some(after) = strip_tag(&raw[start..], streaming) else { continue };
        while code.peek().is_some_and(|span| span.end <= start) {
            code.next();
        }
        if code.peek().is_some_and(|span| span.contains(&start)) {
            continue;
        }

        out.push_str(&raw[from..start]);
        let left = out.trim_end_matches([' ', '\t']);
        let right = after.trim_start_matches([' ', '\t']);
        // Close just the gap around the label. Keep indentation on the next line.
        let next = if left.is_empty() || left.ends_with('\n') {
            out.truncate(left.len());
            right.trim_start_matches(['\r', '\n'])
        } else if right.is_empty() || right.starts_with(['\r', '\n', '.', ',', ';', ':', '!', '?']) {
            out.truncate(left.len());
            right
        } else {
            if left.len() != out.len() || right.len() != after.len() {
                out.truncate(left.len());
                out.push(' ');
            }
            right
        };
        from = raw.len() - next.len();
    }
    if from == 0 && raw.len() == source.len() {
        return None;
    }
    out.push_str(&raw[from..]);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_only_numeric_labels_and_their_gaps() {
        for (raw, shown) in [
            ("§11831§ Hello", "Hello"),
            ("§1§ \r\n\r\nHello", "Hello"),
            ("One §2§ two §3§.", "One two."),
            ("One  §2§  two", "One two"),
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
    fn preserves_inline_fenced_and_indented_code() {
        assert_eq!(hide("§1§ ~~~\n§2§\n~~~", false).as_deref(), Some("~~~\n§2§\n~~~"));
        let code = "Try `§1§` or ``a ` [dropped §2§]``.\n\n~~~txt\n§3§\n~~~\n\n```\n[dropped §4§]\n```\n\n    §5§\n";
        assert_eq!(hide(&format!("§6§ {code}\n§7§ Done"), false), Some(format!("{code}\nDone")));
        assert_eq!(hide("```\n§12", true), None);
    }
}
