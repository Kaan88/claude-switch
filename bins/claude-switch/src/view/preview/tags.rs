//! Magic Context labels in OpenCode answers and reasoning only.
//!
//! What a reply hides is decided once for its text and stream state ([`decided`]), in one pass
//! over the renderer's own reading of it, and kept: the drawing, Copy, a selection's Copy and the
//! wait for the rest of a tag still arriving all come from that one [`Hidden`].
use std::cell::RefCell;
use std::collections::VecDeque;
use std::ops::Range;
use std::rc::Rc;

use super::{BlockKind, Document, SPACER, SpanKind};
use crate::opencode_chat::session::reducer::PART_TRUNCATED_SUFFIX;

const DROPPED: &str = "[dropped ";
/// Decisions kept for replies laid out again or shown again, newest first, and the text they hold.
const KEPT: usize = 64;
const KEPT_BYTES: usize = 8 << 20;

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

/// The ranges of `text` the candidates `hide` picks take out: each with a space beside it, as if
/// the tag had never been written, when `may_take` allows that space to go.
fn strip(
    text: &str,
    candidates: &[Range<usize>],
    mut hide: impl FnMut(usize) -> bool,
    may_take: impl Fn(usize) -> bool,
) -> Vec<Range<usize>> {
    let mut out = String::new();
    let mut removed = Vec::new();
    let mut from = 0;
    for (i, tag) in candidates.iter().enumerate() {
        if tag.start < from || !hide(i) {
            continue;
        }
        out.push_str(&text[from..tag.start]);
        let after = &text[tag.end..];
        let left = out.ends_with(' ') && may_take(tag.start - 1);
        let trim_left = tag.start > from
            && left
            && (after.is_empty() || after.starts_with(['\n', '\r', '.', ',', ':', ';', '!', '?']));
        if trim_left {
            out.pop();
        }
        // After a space, a line start or an opening mark (`[`, `**`), the space after the tag goes.
        let opens = out.is_empty() || out.ends_with(|c: char| c.is_whitespace() || "[(*_~".contains(c));
        let to = tag.end + usize::from(!trim_left && after.starts_with(' ') && opens && may_take(tag.end));
        removed.push(tag.start - usize::from(trim_left)..to);
        from = to;
    }
    removed
}

/// Whether `range` meets any of the sorted, apart `spans`.
fn meets(spans: &[Range<usize>], range: &Range<usize>) -> bool {
    let at = spans.partition_point(|s| s.end <= range.start);
    spans.get(at).is_some_and(|s| s.start < range.end.max(range.start + 1))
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

/// What hiding takes from one reply, decided once from the renderer's own reading of it.
pub(super) struct Hidden {
    /// What leaves the drawn text, sorted: ranges of `Document::text` as the reply was parsed.
    drawn: Vec<Range<usize>>,
    /// The source the reply was parsed from without the hidden tags, line for line.
    pub(super) source: String,
    /// The lines of `source`, from 1, that held nothing but hidden tags: no copy has them.
    pub(super) gone: Vec<u32>,
    /// Nothing of the reply is left to draw.
    empty: bool,
}

impl Hidden {
    /// Takes the hidden tags out of `doc`, the reading [`decide`] was given (or the same one again).
    pub(super) fn hide(&self, doc: &mut Document) {
        let mut shown = String::with_capacity(doc.text.len());
        let mut edits = Vec::with_capacity(self.drawn.len());
        let (mut from, mut removed) = (0, 0);
        for run in &self.drawn {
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
}

#[cfg(test)]
thread_local! {
    /// How many times [`decide`] ran on this thread.
    pub(super) static DECISIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A reply's text, whether it was still arriving, and what it hides.
type Decision = (String, bool, Option<Rc<Hidden>>);

thread_local! {
    static DECIDED: RefCell<VecDeque<Decision>> = const { RefCell::new(VecDeque::new()) };
}

/// What hiding takes from the reply `raw` in this stream state, kept apart from any layout:
/// `decide` runs only the first time, and a reply laid out again (another width, scale or theme)
/// or checked for a row reuses its decision.
pub(super) fn decided(raw: &str, streaming: bool, decide: impl FnOnce() -> Option<Hidden>) -> Option<Rc<Hidden>> {
    if open_end(raw, streaming).is_none() && !raw.contains('§') {
        return None;
    }
    let found = DECIDED.with_borrow_mut(|kept| {
        let at = kept.iter().position(|(text, open, _)| *open == streaming && text == raw)?;
        let entry = kept.remove(at)?;
        let hidden = entry.2.clone();
        kept.push_front(entry);
        Some(hidden)
    });
    if let Some(hidden) = found {
        return hidden;
    }
    let hidden = decide().map(Rc::new);
    DECIDED.with_borrow_mut(|kept| {
        kept.push_front((raw.to_owned(), streaming, hidden.clone()));
        let mut bytes = 0;
        let keep = kept
            .iter()
            .take_while(|(text, ..)| {
                bytes += text.len();
                bytes <= KEPT_BYTES
            })
            .count()
            .clamp(1, KEPT);
        kept.truncate(keep);
    });
    hidden
}

/// Where each line of `source` starts.
fn line_starts(source: &str) -> Vec<usize> {
    std::iter::once(0).chain(source.match_indices('\n').map(|(at, _)| at + 1)).collect()
}

/// Which of the tags `written` in `source` is the one drawn at `at` of `doc.text`, when that is
/// certain. The renderer's source marks say where a piece of drawn text is written; around the
/// tag, the drawn piece and the written text must hold that tag equally often (a link's address,
/// a title or an attribute with the same tag makes it uncertain, and then it stays).
fn locate(doc: &Document, source: &str, lines: &[usize], written: &[Range<usize>], at: Range<usize>) -> Option<usize> {
    let text = doc.text.as_str();
    let tag = text[at.clone()].trim_end();
    let i = doc.marks.partition_point(|m| m.text as usize <= at.start).checked_sub(1)?;
    let place = |m: &mdview_core::model::LineMark| {
        let p = lines.get(m.line.checked_sub(1)? as usize)? + m.col as usize;
        (p <= source.len() && source.is_char_boundary(p)).then_some(p)
    };
    let mark = &doc.marks[i];
    let from = place(mark)?;
    let line_end = source[from..].find('\n').map_or(source.len(), |n| from + n);
    let (text_end, to) = match doc.marks.get(i + 1) {
        Some(next) => (next.text as usize, place(next).filter(|&p| p > from).unwrap_or(line_end)),
        None => (text.len(), source.len()),
    };
    let piece = mark.text as usize;
    // The mark is where this text is written, unless the parser made the text (an entity).
    if text[piece..].chars().next() != source[from..].chars().next() {
        return None;
    }
    let drawn: Vec<usize> = text[piece..text_end].match_indices(tag).map(|(p, _)| piece + p).collect();
    let k = drawn.iter().position(|&p| p == at.start)?;
    let places: Vec<usize> = source[from..to].match_indices(tag).map(|(p, _)| from + p).collect();
    if places.len() != drawn.len() {
        return None;
    }
    written.binary_search_by_key(&places[k], |w| w.start).ok()
}

/// Which tags `doc`, the renderer's reading of `source`, hides, and what `source` is without
/// them; `None` when it hides none. A tag is hidden where the drawing shows it as ordinary text
/// (not in code, inline code, an autolink or HTML) and where it is written is certain, so the
/// drawing and every copy leave out the same tags. One still arriving at the end waits only when
/// `source` itself ends in what can still become a tag.
pub(super) fn decide(doc: &Document, source: &str, streaming: bool) -> Option<Hidden> {
    #[cfg(test)]
    DECISIONS.with(|n| n.set(n.get() + 1));
    let open = open_end(source, streaming);
    if open.is_none() && !source.contains('§') {
        return None;
    }
    let written = candidates(source, open);
    if written.is_empty() {
        return None;
    }
    let text = doc.text.as_str();
    let open_drawn = open.and_then(|_| open_end(text, streaming));
    let literal = literal_spans(doc);
    let lines = line_starts(source);
    let mut taken = vec![false; written.len()];
    let mut drawn = Vec::new();
    let mut prose = |a: usize, b: usize| {
        if a >= b || !text[a..b].contains(['§', '[']) {
            return;
        }
        let run = &text[a..b];
        let tags = candidates(run, open_drawn.filter(|&end| a < end && end <= b).map(|end| end - a));
        let found: Vec<Option<usize>> = tags
            .iter()
            .map(|t| {
                let at = a + t.start..a + t.end;
                if meets(&literal, &at) { None } else { locate(doc, source, &lines, &written, at) }
            })
            .collect();
        // A space inside inline code is the code's own.
        let removed = strip(
            run,
            &tags,
            |i| found[i].inspect(|&w| taken[w] = true).is_some(),
            |p| !meets(&literal, &(a + p..a + p + 1)),
        );
        drawn.extend(removed.into_iter().map(|r| a + r.start..a + r.end));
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
    if drawn.is_empty() {
        return None;
    }
    drawn.sort_unstable_by_key(|r| r.start);
    let mut firsts: Vec<u32> = doc
        .blocks
        .iter()
        .filter(|b| matches!(b.kind, BlockKind::Paragraph { .. } | BlockKind::Plain | BlockKind::Heading { .. }))
        .map(|b| b.line)
        .collect();
    firsts.sort_unstable();
    let (source, gone) = copied(source, &written, &taken, &firsts);
    let blank = |s: &str| s.chars().all(|c| c.is_whitespace() || SPACER.contains(c));
    let mut from = 0;
    let mut empty = doc.images.is_empty();
    for r in &drawn {
        empty &= blank(&text[from..r.start]);
        from = r.end;
    }
    empty &= blank(&text[from..]);
    Some(Hidden { drawn, source, gone, empty })
}

/// `source` without the `taken` tags, line for line, and the lines left with nothing but them,
/// which no copy has. The copy reads as the drawing does: where a tag no longer stands before a
/// line's content, `~~~`, `#`, `>` or `- ` there would start a block the drawing does not have,
/// so they get a backslash; the line after a dropped first line of a paragraph takes that line's
/// indentation, so it does not become code.
fn copied(source: &str, written: &[Range<usize>], taken: &[bool], firsts: &[u32]) -> (String, Vec<u32>) {
    let mut removed = strip(source, written, |i| taken[i], |_| true).into_iter().peekable();
    let mut out = String::with_capacity(source.len());
    let mut gone = Vec::new();
    // The quote marks and indentation of a paragraph's first line that only held tags.
    let mut carry: Option<String> = None;
    let mut at = 0;
    for (i, line) in source.split_inclusive('\n').enumerate() {
        let n = i as u32 + 1;
        let body = line.trim_end_matches(['\n', '\r']);
        let (eol, end) = (&line[body.len()..], at + body.len());
        let mut kept = String::with_capacity(body.len());
        let mut cut = None;
        let mut from = at;
        while let Some(r) = removed.next_if(|r| r.start < at + line.len()) {
            let start = r.start.clamp(from, end);
            kept.push_str(&source[from..start]);
            cut.get_or_insert(kept.len());
            from = r.end.clamp(start, end);
        }
        kept.push_str(&source[from..end]);
        at += line.len();
        let mut kept = match cut {
            None if body.trim().is_empty() => {
                carry = None;
                out.push_str(line);
                continue;
            }
            None => kept,
            Some(_) if kept.chars().all(|c| c.is_whitespace() || c == '>') => {
                gone.push(n);
                if carry.is_none() && firsts.binary_search(&n).is_ok() {
                    carry = Some(kept);
                }
                out.push_str(line);
                continue;
            }
            Some(cut) if container(&kept[..cut]) => {
                let rest = kept[cut..].trim_start_matches([' ', '\t']);
                with_escape(&kept[..cut], rest, opens_block(rest))
            }
            Some(_) => kept,
        };
        if let Some(prefix) = carry.take() {
            kept = carried(&prefix, &kept);
        }
        out.push_str(&kept);
        out.push_str(eol);
    }
    (out, gone)
}

fn with_escape(prefix: &str, rest: &str, at: Option<usize>) -> String {
    let mut s = String::with_capacity(prefix.len() + rest.len() + 1);
    s.push_str(prefix);
    match at {
        Some(at) => {
            s.push_str(&rest[..at]);
            s.push('\\');
            s.push_str(&rest[at..]);
        }
        None => s.push_str(rest),
    }
    s
}

/// `prefix` holds only what opens containers: indentation, quote marks and list markers.
fn container(prefix: &str) -> bool {
    let mut p = prefix;
    loop {
        p = p.trim_start_matches([' ', '\t']);
        if p.is_empty() {
            return true;
        }
        if let Some(rest) = p.strip_prefix('>') {
            p = rest;
            continue;
        }
        let n = digits(p);
        let marker = if p.starts_with(['-', '+', '*']) {
            1
        } else if (1..=9).contains(&n) && p[n..].starts_with(['.', ')']) {
            n + 1
        } else {
            return false;
        };
        p = &p[marker..];
        if !p.starts_with([' ', '\t']) {
            return false;
        }
    }
}

/// The line after a paragraph's dropped first line: in the drawing it went on that paragraph, so
/// it takes the dropped line's quote marks and indentation; what it starts with stays text.
fn carried(prefix: &str, line: &str) -> String {
    let content = line.trim_start_matches([' ', '\t', '>']);
    let lead = &line[..line.len() - content.len()];
    if lead.matches('>').count() > prefix.matches('>').count() {
        // A deeper quote starts a block of its own there in the drawing too.
        return line.to_owned();
    }
    let indent = |s: &str| {
        let after = &s[s.rfind('>').map_or(0, |q| q + 1)..];
        after.chars().map(|c| if c == '\t' { 4 } else { 1 }).sum::<usize>()
    };
    // Indented four more, it was the paragraph's text; less, only a list that cannot break into a
    // paragraph (one not numbered from 1) was text.
    let at = if indent(lead) >= indent(prefix) + 4 {
        opens_block(content)
    } else {
        ordered(content).and_then(|(at, one)| (!one).then_some(at))
    };
    with_escape(prefix, content, at)
}

/// Where a backslash keeps the start of a line's content `s` as text: it would start a quote, a
/// heading, a list item, a fence, a rule or a link definition. (HTML shows its text either way.)
fn opens_block(s: &str) -> Option<usize> {
    let c = s.chars().next()?;
    let rest = &s[c.len_utf8()..];
    let spaced = |r: &str| r.is_empty() || r.starts_with([' ', '\t']);
    let rule = |m: char| s.matches(m).count() >= 3 && s.chars().all(|x| x == m || x == ' ' || x == '\t');
    let start = match c {
        '>' => true,
        '#' => {
            let n = s.len() - s.trim_start_matches('#').len();
            n <= 6 && spaced(&s[n..])
        }
        '`' => s.starts_with("```"),
        '~' => s.starts_with("~~~"),
        '-' | '+' | '*' => spaced(rest) || rule(c),
        '_' => rule('_'),
        '=' => s.trim_end().chars().all(|x| x == '='),
        '[' => rest.find(']').is_some_and(|e| e > 0 && rest[e + 1..].starts_with(':')),
        _ => return ordered(s).map(|(at, _)| at),
    };
    start.then_some(0)
}

/// An ordered list marker at the start of `s`: where its `.` or `)` is, and whether it counts from 1.
fn ordered(s: &str) -> Option<(usize, bool)> {
    let n = digits(s);
    let after = &s[n..];
    let rest = after.strip_prefix(['.', ')'])?;
    ((1..=9).contains(&n) && (rest.is_empty() || rest.starts_with([' ', '\t'])))
        .then(|| (n, s[..n].parse::<u32>() == Ok(1)))
}

pub(in crate::view) fn empty(raw: &str, streaming: bool) -> bool {
    if !raw.contains('§') && open_end(raw, streaming).is_none() {
        return raw.trim().is_empty();
    }
    // Most answers start with words, possibly after a label. Avoid reading the reply just to
    // decide visibility in that common case.
    let start = raw.trim_start();
    let rest = &start[label(start).unwrap_or(0)..];
    if rest.trim_start().starts_with(char::is_alphanumeric) {
        return false;
    }
    super::reply_tags(raw, streaming).map_or_else(|| raw.trim().is_empty(), |hidden| hidden.empty)
}

#[cfg(test)]
mod tests {
    use super::super::{Preview, safe_document};
    use super::*;
    use mdshared_ui::theme::{DARK, LIGHT};

    /// The reply as drawn and what Copy gives for it, from one decision.
    fn read(raw: &str, streaming: bool) -> (Document, String) {
        let mut doc = safe_document(raw);
        let Some(hidden) = decide(&doc, raw, streaming) else { return (doc, raw.to_owned()) };
        hidden.hide(&mut doc);
        let copy = hidden
            .source
            .split_inclusive('\n')
            .enumerate()
            .filter(|(i, _)| hidden.gone.binary_search(&(*i as u32 + 1)).is_err())
            .map(|(_, line)| line)
            .collect();
        (doc, copy)
    }

    fn shown(raw: &str) -> Document {
        read(raw, false).0
    }

    fn copied(raw: &str) -> String {
        read(raw, false).1
    }

    /// The code blocks of `doc` and its text outside them, trimmed.
    fn reading(doc: &Document) -> (Vec<&str>, String) {
        let code = doc
            .blocks
            .iter()
            .filter(|b| matches!(b.kind, BlockKind::CodeBlock { .. }))
            .map(|b| doc.text_of(b.text))
            .collect();
        (code, doc.text.split_whitespace().collect::<Vec<_>>().join(" "))
    }

    /// Copy, read as Markdown again, is what the drawing shows: no code made or lost.
    fn copy_reads_as_drawn(raw: &str) -> (String, String) {
        let (doc, copy) = read(raw, false);
        let again = safe_document(&copy);
        assert_eq!(reading(&again), reading(&doc), "{raw:?} copied as {copy:?}");
        (doc.text, copy)
    }

    #[test]
    fn a_tag_before_a_fence_leaves_the_code_as_drawn() {
        let raw = "§1§~~~txt\n§2§\n    x\n~~~";
        let (drawn, copy) = copy_reads_as_drawn(raw);
        assert_eq!(drawn.trim_end(), "~~~txt x");
        assert_eq!(copy, "\\~~~txt\n    x\n~~~");
        // A real fence after a tag keeps its code, tags and all.
        let (drawn, copy) = copy_reads_as_drawn("Intro\n§1§\n```\n§2§\n```");
        assert!(drawn.contains("§2§") && !drawn.contains("§1§"), "{drawn:?}");
        assert_eq!(copy, "Intro\n```\n§2§\n```");
        for raw in [
            "§1§```sh\necho §2§\n```",
            "§1§# Not a heading",
            "§1§ > not a quote",
            "§1§ - not a list\n§2§ 2. nor this",
            "§1§ ---",
            "a\n§1§ ***",
            "§1§\n    not code",
            "> §1§\n>     not code",
            "- item\n\n  §1§\n      not code",
            "§1§\n3. not a list",
            "a\n§1§\nb",
            "§1§ <span>inline</span> html",
            "§1§ [a]: not a definition",
            "§1§ <https://example.org> stays a link",
        ] {
            copy_reads_as_drawn(raw);
        }
    }

    #[test]
    fn a_space_in_inline_code_stays() {
        let doc = shown("§1§` x` and §2§ `y `");
        let code: Vec<_> = doc
            .spans
            .iter()
            .filter(|s| s.kind == SpanKind::Code)
            .map(|s| &doc.text[s.start as usize..s.end as usize])
            .collect();
        assert_eq!(code, [" x", "y "], "{:?}", doc.text);
        assert_eq!(copied("§1§` x`"), "` x`");
    }

    #[test]
    fn a_link_that_shows_its_address_keeps_its_tag_in_copy_too() {
        let raw = "[https://example.org/§3§](https://example.org/§3§)";
        assert!(shown(raw).text.contains("https://example.org/§3§"));
        assert_eq!(copied(raw), raw);
        let raw = format!("§1§ See {raw}");
        assert_eq!(copied(&raw), raw.replace("§1§ ", ""));
    }

    #[test]
    fn only_a_source_that_can_still_become_a_tag_is_held_back() {
        for (raw, drawn) in
            [("Read **§12**", "Read §12"), ("Read `§12`", "Read §12"), ("Read **§12", "Read **"), ("Read §12", "Read")]
        {
            let (doc, copy) = read(raw, true);
            assert_eq!(doc.text.trim_end(), drawn, "{raw:?}");
            assert_eq!(copy == raw, drawn.contains("§12"), "{raw:?}: {copy:?}");
        }
    }

    #[test]
    fn a_reply_laid_out_again_reuses_its_decision() {
        let raw = "§1§ Reused\n\n```sh\necho §2§\n```";
        let count = || DECISIONS.with(std::cell::Cell::get);
        let before = count();
        assert!(!empty(raw, false));
        let widths = [(&LIGHT, 1.0, 400.0), (&LIGHT, 1.0, 300.0), (&LIGHT, 2.0, 300.0), (&DARK, 1.5, 500.0)];
        for (pal, scale, width) in widths {
            let p = Preview::with_code_headers(raw, pal, scale, width, 16.0, None, Some(false));
            assert_eq!(
                p.text().trim_start_matches(|c: char| c.is_whitespace() || c == '\u{200b}').get(..6),
                Some("Reused")
            );
            assert_eq!(p.copy_all().as_deref(), Some("Reused\n\n```sh\necho §2§\n```"));
        }
        assert_eq!(count() - before, 1, "one decision for the reply, whatever its layout");
        // Another stream state is another decision.
        Preview::with_code_headers(raw, &LIGHT, 1.0, 400.0, 16.0, None, Some(true));
        assert_eq!(count() - before, 2);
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
