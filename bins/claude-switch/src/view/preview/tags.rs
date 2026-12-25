//! Magic Context labels in OpenCode answers and reasoning only.
//!
//! What a reply hides is decided once for its text and stream state, in one pass over the
//! renderer's own reading of it, and kept with the reply in the model ([`Slot`]): the drawing,
//! Copy, a selection's Copy and the wait for the rest of a tag still arriving all come from that
//! one [`Hidden`], whatever the layout.
use std::cell::OnceCell;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;

use super::{BlockKind, Document, SPACER, SpanKind};

/// What the end of a reply that was cut says.
const PART_TRUNCATED_SUFFIX: &str = "\n… (message truncated)";
const DROPPED: &str = "[dropped ";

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

/// The ranges of `text` the candidates `hide` picks take out, with the candidate each is for:
/// each with a space beside it, as if the tag had never been written, when `may_take` allows that
/// space to go. `shape` says which emphasis marks beside a tag open or close a span with it.
fn strip(
    text: &str,
    candidates: &[Range<usize>],
    mut hide: impl FnMut(usize) -> bool,
    may_take: impl Fn(usize) -> bool,
    shape: impl Fn(usize) -> Option<Shape>,
) -> Vec<(usize, Range<usize>)> {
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
            && (after.is_empty()
                || after.starts_with(['\n', '\r', '.', ',', ':', ';', '!', '?', ']', ')'])
                // Before a closing emphasis mark too (`**bold §1§**`), where the parse says it closes.
                || shape(i).is_some_and(|s| s.closes) && after.starts_with(['*', '_', '~']));
        if trim_left {
            out.pop();
        }
        // After a space, a line start or an opening mark (`[`, or `**` where the parse says it opens
        // a span with the tag; never one that closes a span before it), the space after the tag goes.
        let opens = out.is_empty()
            || out.ends_with(|c: char| c.is_whitespace() || "[(".contains(c))
            || shape(i).is_some_and(|s| s.opens) && out.ends_with(['*', '_', '~']);
        let to = tag.end + usize::from(!trim_left && after.starts_with(' ') && opens && may_take(tag.end));
        removed.push((i, tag.start - usize::from(trim_left)..to));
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
        if b.parent == mdshared_md_core::model::NONE {
            break;
        }
        at = b.parent as usize;
    }
    let text = doc.blocks[scope].text;
    let first = doc.marks.partition_point(|m| m.text < text.start);
    doc.marks.get(first).is_none_or(|m| m.text >= text.end)
}

/// What hiding takes from one reply, decided once from the renderer's own reading of it. It holds
/// only what changes: the reply's text stays with the reply.
pub(super) struct Hidden {
    /// What leaves the drawn text, sorted: ranges of `Document::text` as the reply was parsed.
    drawn: Vec<Range<usize>>,
    /// The lines of the source (from 1) that read otherwise without the hidden tags, sorted:
    /// their new text without the line break, or `None` for a line no copy has (it held nothing
    /// but hidden tags).
    lines: Vec<(u32, Option<String>)>,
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

    /// The lines of `source` (the text [`decide`] read) a copy has, without the hidden tags: the
    /// line's number, its text and its line break.
    pub(super) fn copy_lines<'a>(&'a self, source: &'a str) -> impl Iterator<Item = (u32, &'a str, &'a str)> + 'a {
        source.split_inclusive('\n').enumerate().filter_map(|(i, line)| {
            let n = i as u32 + 1;
            let body = line.trim_end_matches(['\n', '\r']);
            let eol = &line[body.len()..];
            match self.lines.binary_search_by_key(&n, |(at, _)| *at) {
                Ok(at) => self.lines[at].1.as_deref().map(|text| (n, text, eol)),
                Err(_) => Some((n, body, eol)),
            }
        })
    }

    #[cfg(test)]
    fn stored(&self) -> usize {
        size_of::<Self>()
            + self.drawn.len() * size_of::<Range<usize>>()
            + self
                .lines
                .iter()
                .map(|(_, l)| size_of::<(u32, Option<String>)>() + l.as_ref().map_or(0, String::len))
                .sum::<usize>()
    }
}

/// One reply's decision in one stream state. The model keeps it with the reply and drops it when
/// the reply's text or state changes or the reply goes; whichever needs it first (the row check
/// or the layout) fills it, and every layout after that reuses it.
pub(in crate::view) struct Slot {
    pub(super) streaming: bool,
    text: u64,
    hidden: OnceCell<Option<Rc<Hidden>>>,
}

impl Slot {
    /// `None` when nothing in `raw` can be hidden.
    pub(in crate::view) fn new(raw: &str, streaming: bool) -> Option<Rc<Slot>> {
        (raw.contains('§') || open_end(raw, streaming).is_some())
            .then(|| Rc::new(Slot { streaming, text: fingerprint(raw), hidden: OnceCell::new() }))
    }

    /// The decision for `raw`, made by `decide` the first time. A slot read with another text
    /// (never, as the model keeps them) decides afresh and keeps nothing.
    pub(super) fn get(&self, raw: &str, decide: impl FnOnce() -> Option<Hidden>) -> Option<Rc<Hidden>> {
        if fingerprint(raw) != self.text {
            return decide().map(Rc::new);
        }
        self.hidden.get_or_init(|| decide().map(Rc::new)).clone()
    }
}

fn fingerprint(raw: &str) -> u64 {
    let mut h = DefaultHasher::new();
    raw.hash(&mut h);
    h.finish()
}

#[cfg(test)]
thread_local! {
    /// How many times [`decide`] ran on this thread, and how many steps [`walk`] took.
    pub(in crate::view) static DECISIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static WALKED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How many bytes the searches for an entity's `;` and a shortcode's `:` looked at.
    static SCANNED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The length of a character reference (`&amp;`, `&#167;`, `&#xA7;`) at the start of `s`.
fn entity(s: &str) -> Option<usize> {
    let body = s.strip_prefix('&')?;
    // The longest reference is `&#x` and six digits, or a name of 32: look no further for its `;`.
    let window = &body.as_bytes()[..body.len().min(34)];
    #[cfg(test)]
    SCANNED.with(|n| n.set(n.get() + window.len()));
    let end = window.iter().position(|&b| b == b';')?;
    let name = &body[..end];
    let ok = match name.strip_prefix('#') {
        Some(n) => match n.strip_prefix(['x', 'X']) {
            Some(hex) => (1..=6).contains(&hex.len()) && hex.chars().all(|c| c.is_ascii_hexdigit()),
            None => (1..=7).contains(&n.len()) && n.chars().all(|c| c.is_ascii_digit()),
        },
        None => {
            (2..=32).contains(&name.len())
                && name.starts_with(|c: char| c.is_ascii_alphabetic())
                && name.chars().all(|c| c.is_ascii_alphanumeric())
        }
    };
    ok.then_some(end + 2)
}

/// The end of the bracketed or parenthesised part opening at the start of `s` (`[…]`, `(…)`).
/// In a link's `(…)`, an address in `<…>` and a quoted title may hold any bracket, and an escaped
/// one never counts.
fn closing(s: &str) -> Option<usize> {
    let (open, close) = if s.starts_with('(') { ('(', ')') } else { ('[', ']') };
    let mut depth = 0;
    let mut escaped = false;
    // The `>` or quote that ends the address or title being read, in a link's `(…)`.
    let mut until: Option<char> = None;
    for (i, c) in s.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '\n' if until == Some('>') => return None,
            _ if until.is_some() => {
                if until == Some(c) {
                    until = None;
                }
            }
            '<' if open == '(' && depth == 1 && s[1..i].trim().is_empty() => until = Some('>'),
            '"' | '\'' if open == '(' && depth == 1 && s[..i].ends_with(char::is_whitespace) => until = Some(c),
            _ if c == open => depth += 1,
            _ if c == close => {
                depth -= 1;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
    }
    None
}

/// How much of `s` (not in code) is Markdown the parser consumed without drawing it, before the
/// drawn character `c`: emphasis and code marks, a link's address and title, an image, a
/// footnote mark, an escape's backslash, an HTML tag or comment. `None` when `s` does not start
/// with such markup.
fn markup(s: &str, c: char) -> Option<usize> {
    let first = s.chars().next()?;
    Some(match first {
        '\\' if s[1..].starts_with('\n') || s[1..].starts_with(|n: char| n.is_ascii_punctuation()) => 1,
        '*' | '_' | '~' | '$' | '#' | '|' | '>' => 1,
        '[' if s.starts_with("[^") => closing(s)?,
        '[' => 1,
        '!' if s.starts_with("![") => {
            let alt = closing(&s[1..])? + 1;
            alt + if s[alt..].starts_with(['(', '[']) { closing(&s[alt..])? } else { 0 }
        }
        ']' if s[1..].starts_with(['(', '[']) => 1 + closing(&s[1..])?,
        ']' => 1,
        '<' if s.starts_with("<!--") => s.find("-->")? + 3,
        '<' => {
            let inner = &s[1..s.find('>')?];
            // An autolink shows its address: only the brackets go.
            let autolink = !inner.contains(char::is_whitespace) && inner.contains([':', '@']);
            if autolink { 1 } else { inner.len() + 2 }
        }
        ':' if !c.is_ascii() => {
            // An emoji shortcode.
            let window = &s.as_bytes()[1..s.len().min(65)];
            #[cfg(test)]
            SCANNED.with(|n| n.set(n.get() + window.len()));
            let end = window.iter().position(|&b| b == b':')? + 2;
            s[1..end - 1].chars().all(|x| x.is_ascii_alphanumeric() || "_+-".contains(x)).then_some(end)?
        }
        _ => return None,
    })
}

/// Where each drawn place in `wanted` (sorted, from `t` on) is written in `source`, walking the
/// drawn `text` and `source` together from a mark that says `t` is written at `s`. The walk skips
/// what the parser consumed (code and emphasis marks, link addresses and titles, images, HTML,
/// escapes); a character the parser made (from an entity or a shortcode) is written nowhere, and
/// where the walk loses its way the places after it are not known: `None`.
fn walk(source: &str, mut s: usize, text: &str, mut t: usize, wanted: &[usize], out: &mut Vec<Option<usize>>) {
    let mut w = 0;
    // The length of the backtick run that opened the code span the walk is in.
    let mut code: Option<usize> = None;
    let ticks = |at: usize| source[at..].len() - source[at..].trim_start_matches('`').len();
    while w < wanted.len() {
        #[cfg(test)]
        WALKED.with(|n| n.set(n.get() + 1));
        while w < wanted.len() && wanted[w] < t {
            out.push(None);
            w += 1;
        }
        let (Some(c), Some(sc)) = (text[t..].chars().next(), source[s..].chars().next()) else { break };
        if w == wanted.len() {
            break;
        }
        if code.is_none()
            && let Some(n) = entity(&source[s..])
            && !text[t..].starts_with(&source[s..s + n])
        {
            // Made by the parser: written nowhere as drawn.
            s += n;
            t += c.len_utf8();
            continue;
        }
        if sc == c && (code.is_some() || sc != '\\' || markup(&source[s..], c).is_none()) {
            if wanted[w] == t {
                out.push(Some(s));
                w += 1;
            }
            s += c.len_utf8();
            t += c.len_utf8();
            continue;
        }
        if c.is_whitespace() {
            t += text[t..].len() - text[t..].trim_start().len();
            let rest = &source[s..];
            s +=
                rest.len() - rest.trim_start_matches(|x: char| x.is_whitespace() || (code.is_none() && x == '|')).len();
            continue;
        }
        if sc.is_whitespace() {
            s += sc.len_utf8();
            continue;
        }
        if sc == '`' {
            let n = ticks(s);
            match code {
                None => code = Some(n),
                Some(open) if open == n => code = None,
                Some(_) => break,
            }
            s += n;
            continue;
        }
        if code.is_some() {
            break;
        }
        match markup(&source[s..], c) {
            Some(n) if sc == ':' => {
                // Exactly the emoji the shortcode became, nothing drawn after it.
                let emoji = mdshared_md_core::emoji::replace(&source[s..s + n]);
                if emoji == source[s..s + n] || !text[t..].starts_with(&*emoji) {
                    break;
                }
                s += n;
                t += emoji.len();
            }
            Some(n) => s += n,
            None => break,
        }
    }
    out.resize(out.len() + wanted.len() - w, None);
}

/// Where each drawn place in `wanted` (sorted) of `doc.text` is written in `source`, walking from
/// the renderer's source mark before it; each stretch between two marks is walked once.
fn written_at(doc: &Document, source: &str, wanted: &[usize]) -> Vec<Option<usize>> {
    let lines: Vec<usize> = std::iter::once(0).chain(source.match_indices('\n').map(|(at, _)| at + 1)).collect();
    let mut out = Vec::with_capacity(wanted.len());
    let mut at = 0;
    while at < wanted.len() {
        let mark = doc.marks.partition_point(|m| m.text as usize <= wanted[at]);
        let next = doc.marks.get(mark).map_or(usize::MAX, |m| m.text as usize);
        let group = at + wanted[at..].partition_point(|&p| p < next);
        let from = mark.checked_sub(1).map(|i| &doc.marks[i]).and_then(|m| {
            let p = lines.get(m.line.checked_sub(1)? as usize)? + m.col as usize;
            (p <= source.len() && source.is_char_boundary(p)).then_some((p, m.text as usize))
        });
        match from {
            Some((s, t)) => walk(source, s, &doc.text, t, &wanted[at..group], &mut out),
            None => out.resize(group, None),
        }
        at = group;
    }
    out
}

/// Which tags `doc`, the renderer's reading of `source`, hides, and how `source` reads without
/// them; `None` when it hides none. A tag is hidden where the drawing shows it as ordinary text
/// (not in code, inline code, an autolink or HTML) and it is written there as drawn (not made
/// from entities, not in a link's address), so the drawing and every copy leave out the same
/// tags. One still arriving waits only when `source` itself ends in what can still become a tag.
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
    // The runs of text each block holds itself, outside code and HTML, and the tags in each.
    let mut runs = Vec::new();
    let mut prose = |a: usize, b: usize| {
        if a < b && text[a..b].contains(['§', '[']) {
            let tags = candidates(&text[a..b], open_drawn.filter(|&end| a < end && end <= b).map(|end| end - a));
            if !tags.is_empty() {
                runs.push((a, b, tags));
            }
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
    // Where each tag shown as text is written.
    let mut wanted: Vec<usize> = runs
        .iter()
        .flat_map(|(a, _, tags)| tags.iter().map(move |t| a + t.start..a + t.end))
        .filter(|at| !meets(&literal, at))
        .map(|at| at.start)
        .collect();
    wanted.sort_unstable();
    let places = written_at(doc, source, &wanted);
    let spans_of = |kind: fn(&SpanKind) -> bool| {
        let mut spans: Vec<Range<usize>> =
            doc.spans.iter().filter(|s| kind(&s.kind)).map(|s| s.start as usize..s.end as usize).collect();
        spans.sort_unstable_by_key(|r| (r.start, r.end));
        spans
    };
    let links = spans_of(|k| matches!(k, SpanKind::Link(_)));
    let emphasis =
        spans_of(|k| matches!(k, SpanKind::Emphasis | SpanKind::Strong | SpanKind::Strike | SpanKind::Underline));
    let mut ends: Vec<usize> = emphasis.iter().map(|r| r.end).collect();
    ends.sort_unstable();
    // Each written tag that is hidden: where it is drawn.
    let mut taken: Vec<Option<Range<usize>>> = vec![None; written.len()];
    let mut drawn = Vec::new();
    for (a, b, tags) in &runs {
        let found = |t: &Range<usize>| -> Option<usize> {
            let at = a + t.start..a + t.end;
            if meets(&literal, &at) {
                return None;
            }
            // The tag still arriving is the source's own unfinished tail: the raw text decides.
            if open_drawn.is_some_and(|end| at.start < end && at.end >= end) {
                return open.map(|_| written.len() - 1);
            }
            let tag = text[at.clone()].trim_end();
            let place = places[wanted.binary_search(&at.start).ok()?]?;
            let w = written.binary_search_by_key(&place, |w| w.start).ok()?;
            // A shortcut or collapsed reference link's label is its key too: taking the tag out
            // would part it from its definition, so it stays, drawn and copied.
            if meets(&links, &at) && keyed_label(&source[place..]) {
                return None;
            }
            source[place..].starts_with(tag).then_some(w)
        };
        let found: Vec<Option<usize>> = tags.iter().map(found).collect();
        // A space inside inline code is the code's own.
        let removed = strip(
            &text[*a..*b],
            tags,
            |i| found[i].inspect(|&w| taken[w] = Some(a + tags[i].start..a + tags[i].end)).is_some(),
            |p| !meets(&literal, &(a + p..a + p + 1)),
            |_| None,
        );
        drawn.extend(removed.into_iter().map(|(_, r)| a + r.start..a + r.end));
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
    // What the parse says about the emphasis around each hidden tag: whether a mark right before it
    // opens a span and one right after it closes one, and whether a span held nothing but the tag.
    let shapes: Vec<Option<Shape>> = taken
        .iter()
        .map(|at| {
            let at = at.as_ref()?;
            let closes = ends.binary_search(&at.end).is_ok();
            let first = emphasis.partition_point(|r| r.start < at.start);
            let opens = emphasis.get(first).is_some_and(|r| r.start == at.start);
            let emptied = emphasis[first..].iter().take_while(|r| r.start < at.end).any(|r| r.end <= at.end);
            Some(Shape { opens, closes, emptied })
        })
        .collect();
    let lines = copied(source, &written, &shapes, &firsts);
    let blank = |s: &str| s.chars().all(|c| c.is_whitespace() || SPACER.contains(c));
    let mut from = 0;
    let mut empty = doc.images.is_empty();
    for r in &drawn {
        empty &= blank(&text[from..r.start]);
        from = r.end;
    }
    empty &= blank(&text[from..]);
    Some(Hidden { drawn, lines, empty })
}

/// How the lines of `source` read without the `taken` tags: each changed line's new text, or
/// `None` for a line left with nothing but them, which no copy has. The copy reads as the drawing
/// does: where a tag no longer stands before a line's content, `~~~`, `#`, `>` or `- ` there would
/// start a block the drawing does not have, so they get a backslash; the line after a dropped
/// first line of a paragraph takes that line's indentation, so it does not become code.
fn copied(
    source: &str,
    written: &[Range<usize>],
    shapes: &[Option<Shape>],
    firsts: &[u32],
) -> Vec<(u32, Option<String>)> {
    let removed = strip(source, written, |i| shapes[i].is_some(), |_| true, |i| shapes[i]);
    let emptied = |i: usize| shapes[i].is_some_and(|s| s.emptied);
    let mut removed = without_empty_marks(source, removed, emptied).into_iter().peekable();
    let mut out = Vec::new();
    // The quote marks and indentation of a paragraph's first line that only held tags.
    let mut carry: Option<String> = None;
    let mut at = 0;
    for (i, line) in source.split_inclusive('\n').enumerate() {
        let n = i as u32 + 1;
        let body = line.trim_end_matches(['\n', '\r']);
        let end = at + body.len();
        let mut kept = String::new();
        let mut cut = None;
        let mut from = at;
        while let Some(r) = removed.next_if(|r| r.start < at + line.len()) {
            let start = r.start.clamp(from, end);
            kept.push_str(&source[from..start]);
            cut.get_or_insert(kept.len());
            from = r.end.clamp(start, end);
        }
        let line_start = at;
        at += line.len();
        let kept = match cut {
            None if body.trim().is_empty() => {
                carry = None;
                continue;
            }
            None => match carry.take() {
                Some(prefix) => carried(&prefix, body),
                None => continue,
            },
            Some(_) => {
                kept.push_str(&source[from..end]);
                if kept.chars().all(|c| c.is_whitespace() || c == '>') {
                    out.push((n, None));
                    if carry.is_none() && firsts.binary_search(&n).is_ok() {
                        carry = Some(kept);
                    }
                    continue;
                }
                let cut = cut.unwrap_or_default();
                let kept = if container(&kept[..cut]) {
                    let rest = kept[cut..].trim_start_matches([' ', '\t']);
                    with_escape(&kept[..cut], rest, opens_block(rest))
                } else {
                    kept
                };
                match carry.take() {
                    Some(prefix) => carried(&prefix, &kept),
                    None => kept,
                }
            }
        };
        if kept != source[line_start..end] {
            out.push((n, Some(kept)));
        }
    }
    out
}

/// What the parse says about the emphasis around a hidden tag.
#[derive(Clone, Copy)]
struct Shape {
    /// An emphasis or strike span starts with the tag: the mark before it opens that span.
    opens: bool,
    /// An emphasis or strike span ends right after the tag: the mark there closes it.
    closes: bool,
    /// A span held nothing but the tag: its marks are left empty without it.
    emptied: bool,
}

/// `removed` sorted and apart, each widened by the emphasis or strike marks a span that held
/// nothing but its tag leaves around it (`**§1§**`, `emptied`), and a space beside them, as
/// [`strip`] takes one beside a tag.
fn without_empty_marks(
    source: &str,
    removed: Vec<(usize, Range<usize>)>,
    emptied: impl Fn(usize) -> bool,
) -> Vec<Range<usize>> {
    const MARKS: [char; 3] = ['*', '_', '~'];
    let mut out: Vec<Range<usize>> = Vec::with_capacity(removed.len());
    for (i, mut r) in removed {
        let before = &source[..r.start];
        let after = &source[r.end..];
        let open = &before[before.trim_end_matches(MARKS).len()..];
        let close = &after[..after.len() - after.trim_start_matches(MARKS).len()];
        if emptied(i) && !open.is_empty() && open.len() == close.len() && open.chars().rev().eq(close.chars()) {
            r = r.start - open.len()..r.end + close.len();
            let (before, after) = (&source[..r.start], &source[r.end..]);
            if before.ends_with(' ')
                && (after.is_empty() || after.starts_with(['\n', '\r', '.', ',', ':', ';', '!', '?']))
            {
                r.start -= 1;
            } else if (before.is_empty() || before.ends_with(char::is_whitespace)) && after.starts_with(' ') {
                r.end += 1;
            }
        }
        out.push(r);
    }
    // Widened ranges may meet: one range each, in order.
    out.sort_unstable_by_key(|r| r.start);
    let mut apart: Vec<Range<usize>> = Vec::with_capacity(out.len());
    for r in out {
        match apart.last_mut() {
            Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
            _ => apart.push(r),
        }
    }
    apart
}

/// Whether the link label that goes on at the start of `s` (just after a tag in it) is a
/// reference's key: a shortcut `[label]` or collapsed `[label][]` link. An inline link's
/// `[label](…)` and a full reference's `[text][key]` are only text. Unknown is a key.
fn keyed_label(s: &str) -> bool {
    let mut depth = 0;
    let mut escaped = false;
    for (i, c) in s.char_indices().take(1000) {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '[' => depth += 1,
            ']' if depth > 0 => depth -= 1,
            ']' => {
                let rest = &s[i + 1..];
                return !(rest.starts_with('(') || rest.starts_with('[') && !rest.starts_with("[]"));
            }
            _ => {}
        }
    }
    true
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

/// Whether nothing of the reply `raw` is left to draw; `slot` is its decision, when it may hide
/// something.
pub(in crate::view) fn empty(raw: &str, slot: Option<&Slot>) -> bool {
    let Some(slot) = slot else { return raw.trim().is_empty() };
    // Most answers start with words, possibly after a label. Avoid reading the reply just to
    // decide visibility in that common case.
    let start = raw.trim_start();
    let rest = &start[label(start).unwrap_or(0)..];
    if rest.trim_start().starts_with(char::is_alphanumeric) {
        return false;
    }
    let hidden = slot.get(raw, || super::reply_decision(raw, slot.streaming));
    hidden.map_or_else(|| raw.trim().is_empty(), |hidden| hidden.empty)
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
        let copy = hidden.copy_lines(raw).flat_map(|(_, body, eol)| [body, eol]).collect();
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
        let slot = Slot::new(raw, false).unwrap();
        assert!(!empty(raw, Some(&slot)));
        let widths = [(&LIGHT, 1.0, 400.0), (&LIGHT, 1.0, 300.0), (&LIGHT, 2.0, 300.0), (&DARK, 1.5, 500.0)];
        for (pal, scale, width) in widths {
            let p = Preview::with_code_headers(raw, pal, scale, width, 16.0, None, Some(&slot));
            assert_eq!(
                p.text().trim_start_matches(|c: char| c.is_whitespace() || c == '\u{200b}').get(..6),
                Some("Reused")
            );
            assert_eq!(p.copy_all().as_deref(), Some("Reused\n\n```sh\necho §2§\n```"));
        }
        assert_eq!(count() - before, 1, "one decision for the reply, whatever its layout");
        // Another stream state is another slot, and another decision.
        Preview::with_code_headers(raw, &LIGHT, 1.0, 400.0, 16.0, None, Some(&Slot::new(raw, true).unwrap()));
        assert_eq!(count() - before, 2);
    }

    #[test]
    fn tags_after_markup_are_found_where_they_are_written() {
        for raw in [
            "`foo` done §1§",
            "**bold** and _it_ §1§",
            "[docs](https://example.org/a_(b)) §1§",
            "\\*not bold\\* §1§",
            "x &amp; y §1§",
            "a ![picture](p.png) b §1§",
            "<span>q</span> §1§ <!-- note --> z",
            "a :smile: §1§",
            "~~gone~~ `a` *b* [c][d] §1§\n\n[d]: https://example.org",
            "| `a` | **b** §1§ |\n|---|---|\n| [c](https://e.test) §2§ | d |",
        ] {
            let (doc, copy) = read(raw, false);
            assert!(!doc.text.contains('§'), "{raw:?}: {:?}", doc.text);
            assert_eq!(copy, raw.replace(" §1§", "").replace(" §2§", ""), "{raw:?}");
        }
    }

    #[test]
    fn a_tag_made_by_entities_or_in_an_address_is_not_taken_from_the_source() {
        let raw = "See [x](https://e.test/§1§) &#167;1&#167;";
        let (doc, copy) = read(raw, false);
        assert_eq!(doc.text.trim_end(), "See x §1§");
        assert_eq!(copy, raw);
    }

    #[test]
    fn a_pending_tag_after_a_link_waits_by_the_raw_tail() {
        for (raw, drawn) in [("See [docs](url) [", "See docs"), ("See [a](u) [dropped §1", "See a"), ("`x` §12", "x")]
        {
            let (doc, copy) = read(raw, true);
            assert_eq!(doc.text.trim_end(), drawn, "{raw:?}");
            assert!(!copy.ends_with(['[', '2', '1']), "{raw:?}: {copy:?}");
        }
    }

    #[test]
    fn a_decision_keeps_only_what_changes() {
        let raw = format!("§1§ Start\n{}", "long line of text\n".repeat(60_000));
        let doc = safe_document(&raw);
        let hidden = decide(&doc, &raw, false).unwrap();
        assert!(hidden.stored() < 1024, "{} bytes kept for a {} byte reply", hidden.stored(), raw.len());
    }

    #[test]
    fn many_tags_on_one_line_are_found_in_one_walk() {
        let line: String = (0..4000).map(|i| format!("w **§{}§** ", i % 3)).collect();
        let doc = safe_document(&line);
        let walked = || WALKED.with(std::cell::Cell::get);
        let before = walked();
        decide(&doc, &line, false).unwrap();
        assert!(walked() - before <= line.len(), "{} steps for {} bytes", walked() - before, line.len());
        assert!(!read(&line, false).0.text.contains('§'));
    }

    #[test]
    fn empty_emphasis_around_a_tag_goes_from_copy() {
        for (raw, copy) in [
            ("Please **§1§** retry", "Please retry"),
            ("Done ~~§1§~~.", "Done."),
            ("**_§1§_** next", "next"),
            ("Keep **§1§ bold**", "Keep **bold**"),
            ("a *§1§* b *§2§*", "a b"),
            ("**§1§** §2§.", "."),
            ("Try **§1§bold**", "Try **bold**"),
            ("Try §1§**bold**", "Try **bold**"),
            ("**bold §1§** rest", "**bold** rest"),
            // A mark that closes a span before the tag opens nothing: the space after the tag stays.
            ("Use **Git**§1§ for this.", "Use **Git** for this."),
            ("Use _Git_§1§ and ~~old~~§2§ now", "Use _Git_ and ~~old~~ now"),
            ("Use **§1§ Git** for this.", "Use **Git** for this."),
            // Not emphasis: the marks and the space are drawn, so they stay.
            ("Keep **§1§ **", "Keep ** **"),
        ] {
            let (doc, copied) = read(raw, false);
            assert_eq!(copied, copy, "{raw:?}");
            assert_eq!(safe_document(&copied).text, doc.text, "{raw:?}: copy reads as drawn");
        }
    }

    #[test]
    fn a_bracket_inside_an_address_or_title_does_not_end_it() {
        for raw in ["See [x](<https://e.test/a)§1§>) done §1§", "See [x](https://e.test \"t)§1§\") done §1§"] {
            let (doc, copy) = read(raw, false);
            assert_eq!(doc.text.trim_end(), "See x done", "{raw:?}");
            assert_eq!(copy, raw.strip_suffix(" §1§").unwrap(), "{raw:?}");
        }
    }

    #[test]
    fn a_shortcode_stands_for_its_emoji_only() {
        for (raw, drawn, copy) in
            [(":smile:§1§done", "😄done", ":smile:done"), (":smile: 日本§1§語", "😄 日本語", ":smile: 日本語")]
        {
            let (doc, copied) = read(raw, false);
            assert_eq!((doc.text.trim_end(), copied.as_str()), (drawn, copy), "{raw:?}");
        }
    }

    #[test]
    fn a_reference_label_keeps_its_tag() {
        let raw = "[Docs §1§] and §2§ more\n\n[Docs §1§]: https://example.org";
        let (doc, copy) = read(raw, false);
        assert!(doc.text.contains("Docs §1§") && !doc.text.contains("§2§"), "{:?}", doc.text);
        assert_eq!(copy, raw.replace(" §2§", ""));
        // An inline link's label is only text, and so is a full reference's.
        assert_eq!(copied("[Docs §1§](https://e.test)"), "[Docs](https://e.test)");
        let raw = "[Docs §1§][ref]\n\n[ref]: /x\n[Other §1§]: /y";
        assert_eq!(copied(raw), raw.replacen(" §1§]", "]", 1));
        // A definition-shaped line in code is no definition.
        let raw = "[Docs §1§](/u)\n\n```\n[Docs §1§]: /x\n```";
        assert_eq!(copied(raw), raw.replacen(" §1§]", "]", 1));
    }

    #[test]
    fn a_long_run_of_ampersands_is_read_once() {
        assert_eq!(entity("&amp; x"), Some(5));
        assert_eq!(entity(&format!("&{};", "a".repeat(40))), None);
        // Every tag is walked to past ampersands with no `;` anywhere after them, and past
        // colons with no shortcode's end after them: each search looks a bounded way ahead.
        let scanned = || SCANNED.with(std::cell::Cell::get);
        for unit in ["&&&& §1§ ", "a :smile: §1§ "] {
            for reps in [2_000, 8_000] {
                let raw = unit.repeat(reps);
                let before = scanned();
                let (doc, _) = read(&raw, false);
                assert!(!doc.text.contains('§'), "{unit:?}");
                let looked = scanned() - before;
                assert!(
                    looked > 0 && looked <= 64 * raw.len(),
                    "{unit:?} x{reps}: {looked} bytes looked at for {}",
                    raw.len()
                );
            }
        }
    }

    #[test]
    fn any_mix_of_tags_and_markup_reads_without_panic_and_keeps_its_words() {
        const PIECES: [&str; 37] = [
            "§1§",
            "§12§",
            "[dropped §3§]",
            "§",
            "**§2§**",
            ".",
            "!",
            "*",
            "**",
            "_",
            "~~",
            "`",
            "[",
            "]",
            "(",
            ")",
            "<",
            ">",
            "&",
            "&amp;",
            ":",
            ":smile:",
            "#",
            " ",
            "  ",
            "\n",
            "\r\n",
            "\n\n",
            "日本",
            "é",
            "x",
            "word",
            "- ",
            "> ",
            "1. ",
            "|",
            "\\",
        ];
        // Words outside tags, in order: what no copy may lose.
        let words = |s: &str| {
            let mut out = String::new();
            let mut rest = s;
            while let Some(c) = rest.chars().next() {
                if let Some(n) = label(rest) {
                    rest = &rest[n..];
                    continue;
                }
                if c.is_alphanumeric() && c != '§' {
                    out.push(c);
                }
                rest = &rest[c.len_utf8()..];
            }
            out
        };
        let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        // Half the cases from a few pieces only, so tags meet marks, spaces and stops often.
        const DENSE: [&str; 12] = ["§1§", "**§2§**", " ", ".", "**", "*", "_", "`", "[", "](u)", "x", "\n"];
        for case in 0..20_000 {
            let pieces: &[&str] = if case % 2 == 0 { &DENSE } else { &PIECES };
            let raw: String = (0..1 + next(12)).map(|_| pieces[next(pieces.len())]).collect();
            for streaming in [false, true] {
                let mut doc = safe_document(&raw);
                let Some(hidden) = decide(&doc, &raw, streaming) else { continue };
                hidden.hide(&mut doc);
                let copy: String = hidden.copy_lines(&raw).flat_map(|(_, body, eol)| [body, eol]).collect();
                if !streaming {
                    assert_eq!(words(&copy), words(&raw), "{raw:?} copied as {copy:?}");
                }
            }
        }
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
