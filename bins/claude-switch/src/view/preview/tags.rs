//! Magic Context labels in OpenCode answers and reasoning only.
use std::fmt::Write as _;
use std::ops::Range;

use super::{BlockKind, Document, SpanKind, safe_document};
use crate::opencode_chat::session::reducer::PART_TRUNCATED_SUFFIX;

const DROPPED: &str = "[dropped ";
/// Tags are numbered by their place for [`hidden`] from here, so no tag a model writes is
/// mistaken for one of them.
const NUMBERED: usize = 900_000_000;

fn digits(s: &str) -> usize {
    s.len() - s.trim_start_matches(|c: char| c.is_ascii_digit()).len()
}

/// A whole tag at the start of `s` (`§N§` or `[dropped §N§]`): its length.
fn label(s: &str) -> Option<usize> {
    let inner = s.strip_prefix(DROPPED);
    let number = inner.unwrap_or(s).strip_prefix('§')?;
    let n = digits(number);
    if n == 0 {
        return None;
    }
    let mut rest = number[n..].strip_prefix('§')?;
    if inner.is_some() {
        rest = rest.strip_prefix(']')?;
    }
    Some(s.len() - rest.len())
}

/// `s` is the start of a tag and nothing else, all that has arrived of it so far: `§12`,
/// `[dropped §12§`, `[dro`.
fn pending(s: &str) -> bool {
    let inner = match s.strip_prefix(DROPPED) {
        Some(inner) => inner,
        None if s.starts_with('[') => return DROPPED.starts_with(s),
        None => s,
    };
    let dropped = inner.len() < s.len();
    let Some(number) = inner.strip_prefix('§') else { return dropped && inner.is_empty() };
    let n = digits(number);
    n == number.len() || (dropped && n > 0 && &number[n..] == "§")
}

/// Where an unfinished tag may end in `text`, when one does: at the end of a reply still
/// streaming, or where the reducer cut a reply at its size limit (then for good).
fn open_end(text: &str, streaming: bool) -> Option<usize> {
    let shown = text.trim_end();
    let cut = PART_TRUNCATED_SUFFIX.trim_start();
    let (end, open) = match shown.strip_suffix(cut) {
        Some(before) if before.ends_with(char::is_whitespace) => (before.trim_end().len(), true),
        _ => (shown.len(), streaming),
    };
    let head = &text[..end];
    let starts = |at: Option<usize>| at.is_some_and(|at| pending(&head[at..]));
    (open && (starts(head.rfind('[')) || starts(head.rfind('§')))).then_some(end)
}

/// The tags in `text`, left to right and apart, the last one unfinished when it ends at `open`.
fn candidates(text: &str, open: Option<usize>) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut from = 0;
    for (start, _) in text.match_indices(['§', '[']) {
        if start < from {
            continue;
        }
        let len = match open {
            // A space after it still arriving (`[dropped `) is the tag's own.
            Some(end) if start < end && pending(&text[start..end]) => {
                if text[end..].trim_end().is_empty() {
                    text.len() - start
                } else {
                    end - start
                }
            }
            _ => match label(&text[start..]) {
                Some(len) => len,
                None => continue,
            },
        };
        from = start + len;
        out.push(start..from);
    }
    out
}

/// `text` without the candidates `hide` picks, each with a space beside it as if the tag had
/// never been written, and the ranges taken out.
fn strip(
    text: &str,
    candidates: &[Range<usize>],
    mut hide: impl FnMut(usize, &Range<usize>) -> bool,
) -> Option<(String, Vec<Range<usize>>)> {
    let mut out = String::new();
    let mut removed = Vec::new();
    let mut from = 0;
    for (i, tag) in candidates.iter().enumerate() {
        if tag.start < from || !hide(i, tag) {
            continue;
        }
        out.push_str(&text[from..tag.start]);
        let after = &text[tag.end..];
        let left = out.ends_with(' ');
        let trim_left = tag.start > from
            && left
            && (after.is_empty() || after.starts_with(['\n', '\r', '.', ',', ':', ';', '!', '?']));
        if trim_left {
            out.pop();
        }
        // After a space, a line start or an opening mark (`[`, `**`), the space after the tag goes.
        let opens = out.is_empty() || out.ends_with(|c: char| c.is_whitespace() || "[(*_~".contains(c));
        let to = tag.end + usize::from(!trim_left && after.starts_with(' ') && opens);
        removed.push(tag.start - usize::from(trim_left)..to);
        from = to;
    }
    if removed.is_empty() {
        return None;
    }
    out.push_str(&text[from..]);
    Some((out, removed))
}

/// Inline code and autolinks show their text as written. Sorted and apart.
fn literal_spans(doc: &Document) -> Vec<Range<usize>> {
    let mut spans: Vec<_> = doc
        .spans
        .iter()
        .filter(|s| match s.kind {
            SpanKind::Code => true,
            SpanKind::Link(i) => doc.links.get(i as usize).is_some_and(|link| {
                // A Markdown label is prose. An autolink displays its destination.
                let dest = doc.str(link.dest);
                let label = &doc.text[s.start as usize..s.end as usize];
                dest == label
                    || dest.strip_prefix("http://") == Some(label)
                    || dest.strip_prefix("mailto:") == Some(label)
            }),
            _ => false,
        })
        .map(|s| s.start as usize..s.end as usize)
        .collect();
    spans.sort_unstable_by_key(|r| r.start);
    let mut apart: Vec<Range<usize>> = Vec::with_capacity(spans.len());
    for span in spans {
        match apart.last_mut() {
            Some(last) if span.start <= last.end => last.end = last.end.max(span.end),
            _ => apart.push(span),
        }
    }
    apart
}

/// Text from an HTML block has no source marks: it is shown as written. The cells of a Markdown
/// row share the row's one mark, so a block in a table goes by the whole table.
fn from_html(doc: &Document, block: usize) -> bool {
    let mut scope = block;
    let mut at = block;
    while let Some(b) = doc.blocks.get(at) {
        if b.kind == BlockKind::Table {
            scope = at;
            break;
        }
        if b.parent == mdview_core::model::NONE {
            break;
        }
        at = b.parent as usize;
    }
    let text = doc.blocks[scope].text;
    let first = doc.marks.partition_point(|m| m.text < text.start);
    doc.marks.get(first).is_none_or(|m| m.text >= text.end)
}

/// What [`hide`] takes out of `doc.text`, sorted: the tags in each run of text a block holds
/// itself, outside code, inline code, autolinks and HTML.
fn hidden_runs(doc: &Document, streaming: bool) -> Vec<Range<usize>> {
    let text = doc.text.as_str();
    let open = open_end(text, streaming);
    if open.is_none() && !text.contains('§') {
        return Vec::new();
    }
    let literal = literal_spans(doc);
    let mut runs = Vec::new();
    let mut prose = |a: usize, b: usize| {
        if a >= b || !text[a..b].contains(['§', '[']) {
            return;
        }
        let run = &text[a..b];
        let tags = candidates(run, open.filter(|&end| a < end && end <= b).map(|end| end - a));
        let shown = |_: usize, tag: &Range<usize>| {
            let (start, end) = (a + tag.start, a + tag.end);
            let at = literal.partition_point(|l| l.end <= start);
            literal.get(at).is_none_or(|l| l.start >= end)
        };
        if let Some((_, removed)) = strip(run, &tags, shown) {
            runs.extend(removed.into_iter().map(|r| a + r.start..a + r.end));
        }
    };
    for (i, b) in doc.blocks.iter().enumerate() {
        if matches!(b.kind, BlockKind::CodeBlock { .. }) || from_html(doc, i) {
            continue;
        }
        // Only the block's own text: its children's is theirs.
        let mut at = b.text.start as usize;
        let mut child = i + 1;
        while child < b.end as usize {
            let c = &doc.blocks[child];
            prose(at, c.text.start as usize);
            at = at.max(c.text.end as usize);
            child = (c.end as usize).max(child + 1);
        }
        prose(at, b.text.end as usize);
    }
    runs.sort_unstable_by_key(|r| r.start);
    runs
}

/// The renderer has already resolved Markdown and autolinks. Only edit its
/// visible prose. Destinations and HTML attributes live outside doc.text.
pub(super) fn hide(doc: &mut Document, streaming: bool) {
    let runs = hidden_runs(doc, streaming);
    if runs.is_empty() {
        return;
    }
    let mut shown = String::with_capacity(doc.text.len());
    let mut edits = Vec::with_capacity(runs.len());
    let (mut from, mut removed) = (0, 0);
    for run in runs {
        shown.push_str(&doc.text[from..run.start]);
        removed += run.len();
        edits.push((run.start, run.end, removed));
        from = run.end;
    }
    shown.push_str(&doc.text[from..]);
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

/// Which tags of `raw` its drawn form hides, by their place among its candidates, or `None` when
/// none. The renderer's own reading decides, so the Markdown copied keeps the tags in code, HTML
/// and destinations exactly where the drawing keeps them, however the Markdown is laid out.
pub(super) fn hidden(raw: &str, streaming: bool) -> Option<Vec<bool>> {
    let open = open_end(raw, streaming);
    if open.is_none() && !raw.contains('§') {
        return None;
    }
    let tags = candidates(raw, open);
    if tags.is_empty() {
        return None;
    }
    // Give each tag its place as its number, so the drawn text tells which ones went.
    let mut numbered = String::with_capacity(raw.len() + 10 * tags.len());
    let mut from = 0;
    for (i, tag) in tags.iter().enumerate() {
        let Some(at) = raw[tag.clone()].find('§').map(|at| tag.start + at + '§'.len_utf8()) else { continue };
        let n = digits(&raw[at..tag.end]);
        if n > 0 {
            numbered.push_str(&raw[from..at]);
            let _ = write!(numbered, "{}", NUMBERED + i);
            from = at + n;
        }
    }
    numbered.push_str(&raw[from..]);
    let doc = safe_document(&numbered);
    let mut hidden = vec![false; tags.len()];
    for run in hidden_runs(&doc, streaming) {
        let gone = &doc.text[run];
        let number = gone.find('§').map(|at| &gone[at + '§'.len_utf8()..]);
        let place = number.and_then(|n| n[..digits(n)].parse::<usize>().ok()).and_then(|n| n.checked_sub(NUMBERED));
        match place {
            Some(i) if i < hidden.len() => hidden[i] = true,
            // Only an unfinished tag at the end has no number to tell.
            _ if open.is_some() && number.is_none_or(|n| digits(n) == 0) => {
                *hidden.last_mut().expect("a tag") = true;
            }
            _ => {}
        }
    }
    hidden.contains(&true).then_some(hidden)
}

/// `raw` without the tags [`hidden`] found hidden in its drawing (or in that of the same text
/// with header room added, which has the same tags).
pub(in crate::view) fn apply(raw: &str, streaming: bool, hidden: &[bool]) -> Option<String> {
    let tags = candidates(raw, open_end(raw, streaming));
    strip(raw, &tags, |i, _| hidden.get(i).copied().unwrap_or(false)).map(|(text, _)| text)
}

pub(in crate::view) fn empty(raw: &str, streaming: bool) -> bool {
    if !raw.contains('§') && open_end(raw, streaming).is_none() {
        return raw.trim().is_empty();
    }
    // Most answers start with words, possibly after a label. Avoid building
    // a document just to decide visibility in that common case.
    let start = raw.trim_start();
    let rest = &start[label(start).unwrap_or(0)..];
    if rest.trim_start().starts_with(char::is_alphanumeric) {
        return false;
    }
    let mut doc = safe_document(raw);
    hide(&mut doc, streaming);
    doc.text.trim().is_empty() && doc.images.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(raw: &str) -> Document {
        let mut doc = safe_document(raw);
        hide(&mut doc, false);
        doc
    }

    fn copied(raw: &str) -> String {
        hidden(raw, false).and_then(|h| apply(raw, false, &h)).unwrap_or_else(|| raw.to_owned())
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
        let copy = copied(raw);
        assert!(copy.starts_with("One two three. §5.2 §§ §١§\n\n- Parent\n  - Child\n\n> Quote"), "{copy}");
        assert!(copy.ends_with("Cell | `§7§`"), "{copy}");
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
        assert_eq!(copied(raw), raw.replace(" §4§", ""));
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
        assert_eq!(copied(&raw), raw.replace("§1§ ", "").replace("§6§ ", ""));
        assert_eq!(copied("**§1§ bold** and *§2§ it*"), "**bold** and *it*");
    }

    #[test]
    fn unfinished_tags_wait_only_at_the_open_end() {
        for s in ["§", "§12", "[", "[dro", "[dropped", "[dropped ", "[dropped §", "[dropped §12", "[dropped §12§"]
        {
            assert!(pending(s), "{s:?}");
        }
        for s in ["§12§", "§1a", "[x", "[dropped §§", "[dropped §12§]", "[dropped 12"] {
            assert!(!pending(s), "{s:?}");
        }
        assert_eq!(open_end("Hi §5", true), Some("Hi §5".len()));
        assert_eq!(open_end("Hi §5", false), None);
        assert_eq!(open_end("Hi §5.2", true), None);
        assert_eq!(open_end("Hi [dropped §1§] there", true), None);
    }

    #[test]
    fn the_cut_marker_is_the_reducers() {
        assert!(PART_TRUNCATED_SUFFIX.starts_with('\n'));
        let raw = format!("Text §12{PART_TRUNCATED_SUFFIX}");
        assert_eq!(copied(&raw), format!("Text{PART_TRUNCATED_SUFFIX}"));
    }
}
