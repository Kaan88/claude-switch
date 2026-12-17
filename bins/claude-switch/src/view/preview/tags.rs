//! Magic Context labels in OpenCode answers and reasoning only.
use super::{BlockKind, Document, SpanKind, safe_document};

const DROPPED: &str = "[dropped ";

fn label(s: &str, open: bool) -> Option<usize> {
    let inner = s.strip_prefix(DROPPED).unwrap_or(s);
    let digits = inner.strip_prefix('§')?;
    let tail = digits.trim_start_matches(|c: char| c.is_ascii_digit());
    if open && tail.is_empty() {
        return Some(s.len());
    }
    if digits.len() == tail.len() {
        return None;
    }
    let mut rest = tail.strip_prefix('§')?;
    if inner.len() != s.len() && !(open && rest.is_empty()) {
        rest = rest.strip_prefix(']')?;
    }
    Some(s.len() - rest.len())
}

// Copy works on the original Markdown. Deliberately apply the same token
// rule everywhere there, including literal examples in code.
pub(in crate::view) fn copy(raw: &str, open: bool) -> Option<String> {
    if !raw.contains('§') {
        return None;
    }
    strip(raw, open, |_, _| true, |_, _| {})
}

fn strip(
    raw: &str,
    open: bool,
    mut prose: impl FnMut(usize, usize) -> bool,
    mut edit: impl FnMut(usize, usize),
) -> Option<String> {
    let mut out = String::new();
    let mut from = 0;
    for (start, _) in raw.match_indices(['§', '[']) {
        if start < from {
            continue;
        }
        let Some(len) = label(&raw[start..], open) else { continue };
        let end = start + len;
        if !prose(start, end) {
            continue;
        }
        out.push_str(&raw[from..start]);
        let after = &raw[end..];
        let left = out.ends_with(' ');
        let trim_left =
            start > from && left && (after.is_empty() || after.starts_with(['\n', '\r', '.', ',', ':', ';', '!', '?']));
        if trim_left {
            out.pop();
        }
        from =
            end + usize::from(!trim_left && after.starts_with(' ') && (left || out.is_empty() || out.ends_with('\n')));
        edit(start - usize::from(trim_left), from);
    }
    if from == 0 {
        return None;
    }
    out.push_str(&raw[from..]);
    Some(out)
}

/// The renderer has already resolved Markdown and autolinks. Only edit its
/// visible prose. Destinations and HTML attributes live outside doc.text.
pub(super) fn hide(doc: &mut Document, raw: &str, streaming: bool) {
    if !raw.contains('§') {
        return;
    }
    let mut protected = Vec::new();
    for b in &doc.blocks {
        // The viewer marks Markdown text runs, but not raw HTML blocks.
        let first = doc.marks.partition_point(|m| m.text < b.text.start);
        if matches!(b.kind, BlockKind::CodeBlock { .. }) || doc.marks.get(first).is_none_or(|m| m.text >= b.text.end) {
            protected.push(b.text.usize());
        }
    }
    for s in &doc.spans {
        let literal = match s.kind {
            SpanKind::Code => true,
            SpanKind::Link(i) => {
                // A Markdown label is prose. An autolink displays its destination.
                let dest = doc.str(doc.links[i as usize].dest);
                let label = &doc.text[s.start as usize..s.end as usize];
                dest == label
                    || dest.strip_prefix("http://") == Some(label)
                    || dest.strip_prefix("mailto:") == Some(label)
            }
            _ => false,
        };
        if literal {
            protected.push(s.start as usize..s.end as usize);
        }
    }
    protected.sort_unstable_by_key(|r| r.start);
    let mut protected = protected.into_iter().peekable();
    let mut edits = Vec::new();
    let text = doc.text.trim_end();
    let Some(mut shown) = strip(
        text,
        streaming && raw.ends_with(|c: char| c == '§' || c.is_ascii_digit()),
        |start, end| {
            while protected.peek().is_some_and(|r| r.end <= start) {
                protected.next();
            }
            protected.peek().is_none_or(|r| r.start >= end)
        },
        |start, end| {
            let removed = edits.last().map_or(0, |&(_, _, n)| n);
            edits.push((start, end, removed + end - start));
        },
    ) else {
        return;
    };
    shown.push_str(&doc.text[text.len()..]);
    doc.text = shown;
    // Block, span and source-map offsets are UTF-8 byte positions in doc.text.
    let remap = |offset: &mut u32| {
        let p = *offset as usize;
        let n = edits.partition_point(|&(start, _, _)| start < p);
        if n > 0 {
            let (_, end, removed) = edits[n - 1];
            *offset = (p.max(end) - removed) as u32;
        }
    };
    for b in &mut doc.blocks {
        remap(&mut b.text.start);
        remap(&mut b.text.end);
    }
    for s in &mut doc.spans {
        remap(&mut s.start);
        remap(&mut s.end);
    }
    for m in &mut doc.marks {
        remap(&mut m.text);
    }
}

pub(in crate::view) fn empty(raw: &str, streaming: bool) -> bool {
    if !raw.contains('§') {
        return raw.trim().is_empty();
    }
    // Most answers start with words, possibly after a label. Avoid building
    // a document just to decide visibility in that common case.
    let start = raw.trim_start();
    let rest = &start[label(start, streaming).unwrap_or(0)..];
    if rest.trim_start().starts_with(char::is_alphanumeric) {
        return false;
    }
    let mut doc = safe_document(raw);
    hide(&mut doc, raw, streaming);
    doc.text.trim().is_empty() && doc.images.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(raw: &str) -> Document {
        let mut doc = safe_document(raw);
        hide(&mut doc, raw, false);
        doc
    }

    #[test]
    fn prose_inside_markdown_keeps_structure() {
        let raw = "§31§ One §2§ two [dropped §3§] three. §5.2 §§ §١§\n\n- Parent\n  - §4§ Child\n\n> §5§ Quote\n\nA | B\n---|---\n§6§ Cell | `§7§`";
        let doc = shown(raw);
        assert!(doc.text.contains("One two three. §5.2 §§ §١§"), "{}", doc.text);
        for word in ["Child", "Quote", "Cell", "§7§"] {
            assert!(doc.text.contains(word));
        }
        assert!(!doc.text.contains("§4§") && !doc.text.contains("§5§") && !doc.text.contains("§6§"));
        assert_eq!(doc.blocks.iter().filter(|b| matches!(b.kind, BlockKind::List { .. })).count(), 2);
        assert!(
            doc.blocks.iter().any(|b| matches!(b.kind, BlockKind::TableCell { .. }) && doc.text_of(b.text) == "Cell")
        );
    }

    #[test]
    fn code_after_indentation_and_placeholder_before_prose() {
        let raw = "    §1§\r\n\r\n~~~txt\r\n§2§\r\n    §3§\r\n~~~\r\n\r\nUse <filename> §4§ then `§5§`.";
        let doc = shown(raw);
        for tag in ["§1§", "§2§", "§3§", "§5§"] {
            assert!(doc.text.contains(tag), "{}", doc.text);
        }
        assert!(!doc.text.contains("§4§"), "{}", doc.text);
        assert!(
            doc.spans.iter().any(|s| s.kind == SpanKind::Code && &doc.text[s.start as usize..s.end as usize] == "§5§")
        );
    }

    #[test]
    fn links_and_html_are_not_rewritten() {
        let url = "https://example.com/a_b_c/*hi*/§3§";
        let raw =
            format!("§1§ [§6§ label](https://example.com/§2§) {url} <https://example.org/§4§>\n\n<div>\n§5§\n</div>");
        let doc = shown(&raw);
        let links: Vec<_> = doc.links.iter().map(|l| doc.str(l.dest)).collect();
        for dest in ["https://example.com/§2§", url, "https://example.org/§4§"] {
            assert!(links.contains(&dest), "{links:?}");
        }
        assert!(!doc.text.contains("§6§"));
        assert!(doc.text.contains(url) && doc.text.contains("§5§"), "{}", doc.text);
    }
}
