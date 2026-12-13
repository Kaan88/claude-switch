//! The same headless renderer as mdview-preview, embedded without its editor scroll protocol.
//! Only pixels and coordinates cross the two toolkit revisions.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};

use mdshared_ui::gfx::{Painter, Rect};
use mdshared_ui::theme::Palette;
use mdview_core::model::{BlockKind, Document, SpanKind};
use mdview_preview::wire::MAX_SIDE;
use mdview_render::{DARK, DocumentRenderer, Hit, LIGHT, Options, Theme};

use super::links;

/// A paragraph that holds only this is the room kept above a code block for its header.
pub const SPACER: &str = "\u{200b}";

/// A top-level code block of a rendered answer, in logical px from the text's top.
pub struct CodeBlock<'a> {
    pub top: f32,
    pub height: f32,
    pub code: &'a str,
    /// The fence's language; empty when it names none.
    pub lang: &'a str,
    /// The room above the box that was kept for a header; 0 when there is none (a block the
    /// renderer placed without the spacer: an indented one, or one in a file's preview).
    pub room: f32,
}

/// `raw` with room for a header before every fenced code block that starts a line: a paragraph
/// of its own that holds a zero-width space (a no-break space would take no line). The renderer draws a code block as one box with no
/// header and has no setting for one, so the header is drawn in this room, joined to the box.
fn with_header_room(raw: &str) -> (Cow<'_, str>, Vec<u32>) {
    if !raw.contains("```") && !raw.contains("~~~") {
        return (Cow::Borrowed(raw), Vec::new());
    }
    let mut out = String::with_capacity(raw.len() + 16);
    let doc = mdview_core::parse(raw);
    let mut blocks = doc
        .blocks
        .iter()
        .filter(|b| b.parent == mdview_core::model::NONE && matches!(b.kind, BlockKind::CodeBlock { .. }))
        .map(|b| b.line)
        .peekable();
    let mut inserted = Vec::new();
    for (i, line) in raw.split_inclusive('\n').enumerate() {
        let number = i as u32 + 1;
        let start = line.trim_start_matches(' ');
        if blocks.next_if_eq(&number).is_some()
            && line.len() - start.len() <= 3
            && (start.starts_with("```") || start.starts_with("~~~"))
        {
            inserted.push(number + 1 + 3 * inserted.len() as u32);
            out.push('\n');
            out.push_str(SPACER);
            out.push_str("\n\n");
        }
        out.push_str(line);
    }
    (Cow::Owned(out), inserted)
}

pub struct Preview {
    id: u64,
    doc: Document,
    options: Options,
    top: f32,
    end: f32,
    local: Vec<(Range<usize>, String)>,
    underlines: Vec<Range<usize>>,
    spacers: Vec<Range<usize>>,
    code: Vec<CodePosition>,
    /// What the document was parsed from, and the lines of it that [`with_header_room`] inserted:
    /// the Markdown a selection across blocks copies. Empty for a sent message (it is copied as typed).
    source: String,
    inserted: Vec<u32>,
    /// How wide its content is, in logical px: the widest line, or the whole width when a block
    /// fills it (a code box). Measured only for a sent message ([`Preview::sent`]).
    widest: f32,
}

struct CodePosition {
    block: u32,
    top: f32,
    height: f32,
    room: f32,
}

struct Active {
    id: u64,
    renderer: DocumentRenderer,
    rgba: Vec<u8>,
}

thread_local! {
    static MEASURE: RefCell<DocumentRenderer> = RefCell::new(DocumentRenderer::new());
    static VISIBLE: RefCell<VecDeque<Active>> = const { RefCell::new(VecDeque::new()) };
}

fn safe_document(raw: &str) -> Document {
    let mut doc = mdview_core::parse(raw);
    // `base_dir: None` is not a no-I/O policy: the renderer still accepts absolute paths.
    // Keep alt text, but prevent even an attempted local read or remote image lookup.
    for image in &mut doc.images {
        image.src = Default::default();
        image.dark_src = Default::default();
        image.light_src = Default::default();
    }
    // Neither answers nor embedded HTML may auto-launch the viewer's optional engine.
    for block in &mut doc.blocks {
        block.kind = match block.kind {
            BlockKind::Diagram { lang, .. } => BlockKind::CodeBlock { lang },
            BlockKind::Math { .. } => BlockKind::CodeBlock { lang: Default::default() },
            kind => kind,
        };
    }
    for span in &mut doc.spans {
        if matches!(span.kind, SpanKind::Math { .. }) {
            span.kind = SpanKind::Code;
        }
    }
    doc
}

/// The file names an answer or a message names outside links and code: Markdown files, or with
/// `any` every kind of file (the caller keeps those that exist). A sent message links any file
/// its row names, as the plain bubble underlines them.
fn markdown_paths(doc: &Document, any: bool) -> Vec<(Range<usize>, String)> {
    // An answer links Markdown files and folders (owner, 2026-12-04), and any file named by its
    // whole path (owner, 2026-12-07), when they exist.
    let named = |name: &str| {
        links::is_markdown(std::path::Path::new(name)) || links::folder_shaped(name) || links::absolute_shaped(name)
    };
    let mut excluded: Vec<_> = doc
        .spans
        .iter()
        .filter(|s| matches!(s.kind, SpanKind::Link(_)))
        .map(|s| s.start as usize..s.end as usize)
        .collect();
    excluded.extend(
        doc.blocks
            .iter()
            .filter(|b| {
                matches!(b.kind, BlockKind::CodeBlock { .. } | BlockKind::Diagram { .. } | BlockKind::Math { .. })
            })
            .map(|b| b.text.usize()),
    );
    excluded.sort_unstable_by_key(|r| r.start);
    // Excluded ranges can nest. Coalescing gives monotonic ends as well as starts.
    let mut merged: Vec<Range<usize>> = Vec::new();
    for r in excluded {
        if let Some(last) = merged.last_mut().filter(|last| r.start <= last.end) {
            last.end = last.end.max(r.end);
        } else {
            merged.push(r);
        }
    }
    let outside = |r: &Range<usize>| {
        let at = merged.partition_point(|e| e.end <= r.start);
        merged.get(at).is_none_or(|e| r.end <= e.start)
    };
    let mut paths: Vec<_> = doc
        .spans
        .iter()
        .filter(|s| s.kind == SpanKind::Code)
        .map(|s| s.start as usize..s.end as usize)
        .filter_map(|r| {
            let name = doc.text.get(r.clone())?;
            (links::target(name) && !links::url(name) && (any || named(name))).then(|| (r, name.to_owned()))
        })
        .collect();
    paths.retain(|(r, _)| outside(r));
    paths.sort_unstable_by_key(|(r, _)| r.start);
    let code: Vec<_> = paths.iter().map(|(r, _)| r.clone()).collect();
    paths.extend(links::detect(&doc.text).into_iter().filter(|(r, name)| {
        let at = code.partition_point(|e| e.end <= r.start);
        !links::url(name) && (any || named(name)) && outside(r) && code.get(at).is_none_or(|e| r.end <= e.start)
    }));
    paths.sort_unstable_by_key(|(r, _)| r.start);
    paths
}

pub fn markdown_names(raw: &str) -> Vec<String> {
    let doc = mdview_core::parse(raw);
    let mut names: Vec<_> = markdown_paths(&doc, false).into_iter().map(|(_, name)| name).collect();
    names.extend(doc.links.iter().filter(|l| !l.wiki).filter_map(|l| links::markdown_destination(doc.str(l.dest))));
    names
}

/// The colour of the renderer's code box: the conversation draws a code block's header joined to
/// it, in the same colour.
pub fn code_ground(pal: &Palette) -> mdshared_ui::gfx::Rgb {
    pal.field
}

/// A sent message longer than this is shown as typed: a paste of a whole file is read, not
/// rendered.
const MAX_SENT: usize = 64 * 1024;

/// Room past the widest line for a code span's background, which reaches 3 px past its text.
const SENT_SLACK: f32 = 4.0;

/// Room past the widest line for the padding a quote or a table cell keeps after its text.
const QUOTE_ROOM: f32 = 32.0;

/// The most rows a sent message's table may have to be rendered.
const MAX_TABLE_ROWS: usize = 500;

/// The most cells (rows times widest row) a sent message's table may have to be rendered. The
/// pinned renderer scans every cell for each row separator (`mdview-render` `layout/table.rs:391`),
/// which is quadratic in cell count (`~2 * cells^2`) during synchronous layout; capping rows at
/// 500 and cells at 4,000 keeps layout fast on the window thread, and larger tables stay as typed.
const MAX_TABLE_CELLS: usize = 4_000;

/// The widest row the pinned renderer draws: it stops at column 200 (`MAX_COLUMNS` in
/// `mdview-render`'s `layout/table.rs:26`, private there), so a wider row would lose cells.
const MAX_TABLE_COLUMNS: usize = 200;

/// Whether the renderer draws the table block `table` whole and within the synchronous layout cap.
fn table_fits(doc: &Document, table: u32) -> bool {
    let mut rows = 0usize;
    let mut columns = 0usize;
    for row in doc.children(table) {
        rows += 1;
        let cols: usize = doc
            .children(row)
            .map(|cell| match doc.blocks[cell as usize].kind {
                BlockKind::TableCell { colspan, .. } => usize::from(colspan.max(1)),
                _ => 1,
            })
            .sum();
        columns = columns.max(cols);
        if rows > MAX_TABLE_ROWS || columns > MAX_TABLE_COLUMNS {
            return false;
        }
    }
    rows.saturating_mul(columns) <= MAX_TABLE_CELLS
}

/// A sent message renders as the answers do, every block kind and emphasis included (owner,
/// 2026-12-13), when nothing typed would be lost: check the parsed structure first (no HTML, no
/// picture, footnote or math, links only to the web, tables within the renderer's column and size
/// caps), then check what the renderer would show against the source ([`faithful`]). Returns the
/// source with single-word `__name__` runs escaped so they render literally ([`protect_dunders`]).
fn renderable(raw: &str) -> Option<String> {
    let in_code = code_block_lines(raw);
    let source = typed_lines_with(raw, &in_code);
    let protected = protect_dunders(&source, &in_code);
    let doc = safe_document(&protected);
    let mut marked = false;
    for (index, block) in doc.blocks.iter().enumerate() {
        match block.kind {
            BlockKind::Paragraph { .. } => {}
            BlockKind::Table => {
                if !table_fits(&doc, index as u32) {
                    return None;
                }
                marked = true;
            }
            BlockKind::Plain
            | BlockKind::Heading { .. }
            | BlockKind::BlockQuote
            | BlockKind::Alert(_)
            | BlockKind::List { .. }
            | BlockKind::ListItem { .. }
            | BlockKind::CodeBlock { .. }
            | BlockKind::ThematicBreak
            | BlockKind::TableRow { .. }
            | BlockKind::TableCell { .. } => marked = true,
            _ => return None,
        }
    }
    for span in &doc.spans {
        match span.kind {
            SpanKind::Code | SpanKind::Emphasis | SpanKind::Strong | SpanKind::Strike | SpanKind::Checkbox { .. } => {}
            SpanKind::Link(i) => {
                let link = &doc.links[i as usize];
                if doc.text[span.start as usize..span.end as usize].trim().is_empty()
                    || link.wiki
                    || link.title.len != 0
                    || !web_address(doc.str(link.dest))
                {
                    return None;
                }
            }
            _ => return None,
        }
        marked = true;
    }
    (marked && faithful(&source, &doc)).then_some(protected)
}

/// The same web addresses that `build` makes actionable.
fn web_address(dest: &str) -> bool {
    links::url(dest)
}

/// Read both texts in order, allowing only fence lines, block marks (a quote's `>`, a list's
/// bullet or number, a task box, a heading's `#`, a rule, a table's pipes and its delimiter row),
/// emphasis marks that stand at a word's edge ([`line_marks`]), link and code delimiters, link
/// destinations and whitespace to disappear. Path and glob characters must survive.
fn faithful(source: &str, doc: &Document) -> bool {
    let Some((raw, marks)) = without_fences(source, doc) else { return false };
    let shown: Vec<char> = doc.text.chars().collect();
    let (mut i, mut j) = (0, 0);
    while i < raw.len() || j < shown.len() {
        if i < raw.len() && j < shown.len() && raw[i] == shown[j] {
            (i, j) = (i + 1, j + 1);
            continue;
        }
        if let Some(&c) = raw.get(i) {
            let skip = match c {
                _ if c.is_whitespace() => Some(i + 1),
                '`' | '[' => Some(i + 1),
                ']' if raw.get(i + 1) == Some(&'(') => link_target(&raw, i + 1),
                ']' => Some(i + 1),
                _ if marks[i] => Some(i + 1),
                _ => None,
            };
            if let Some(next) = skip {
                i = next;
                continue;
            }
        }
        // A line end or space the renderer put between blocks.
        if shown.get(j).is_some_and(|c| c.is_whitespace()) {
            j += 1;
            continue;
        }
        return false;
    }
    true
}

/// Strip leading quote (`>`) and list-item (`- `, `1. `) prefixes from a non-code line, reusing
/// [`strip_containers`] and [`list_marker_len`]. Returns `(byte_pos, quoted, item)`.
fn strip_line_prefixes(line: &str) -> (usize, bool, bool) {
    let mut pos = 0;
    let mut quoted = false;
    let mut item = false;
    loop {
        let rest = &line[pos..];
        if let Some((used, _, _)) = strip_containers(rest, &[CodeContainer::Quote], 1) {
            pos += used;
            quoted = true;
            continue;
        }
        // Inside nested list items, leading spaces can exceed 3 columns before a quote or bullet.
        let ws = rest.len() - rest.trim_start_matches([' ', '\t']).len();
        let after = &rest[ws..];
        if let Some((used, _, _)) = strip_containers(after, &[CodeContainer::Quote], 1) {
            pos += ws + used;
            quoted = true;
            continue;
        }
        if let Some(marker) = list_marker_len(after.as_bytes(), 0) {
            let after_marker = &after[marker..];
            let sep = after_marker.len() - after_marker.trim_start_matches([' ', '\t']).len();
            pos += ws + marker + sep;
            item = true;
            continue;
        }
        break;
    }
    (pos, quoted, item)
}

/// Which characters of a line outside code may be Markdown's marks rather than text: the quote,
/// list, task box and heading marks at its start (and a heading's closing `#`s, a note's
/// `[!NOTE]`); a line that (after container prefixes) is only a rule, a heading's underline or a
/// table's delimiter row; a table row's pipes; and runs of `*`, `_` and `~` at a word's edge. A
/// run is not a mark beside a `/` or `\` (`src/**/foo`, `~/x`), between two letters or digits
/// (`2*3*4`), or as the `__` of a single-word name (`__init__`, `__init_subclass__`, `__bold__`,
/// kept literal by [`protect_dunders`]).
fn line_marks(raw_line: &str, line: &[char], table_row: bool) -> Vec<bool> {
    let mut marks = vec![false; line.len()];
    let (prefix_bytes, quoted, item) = strip_line_prefixes(raw_line);
    let mut at = raw_line[..prefix_bytes].chars().count();
    marks[..at].fill(true);
    let body = |c: &char| !c.is_whitespace();
    if line[at..].iter().any(body) && line[at..].iter().all(|c| c.is_whitespace() || "|:-=*_".contains(*c)) {
        marks[at..].fill(true);
        return marks;
    }
    let space = |at: usize| line.get(at).is_none_or(|c| c.is_whitespace());
    let rest: String = line[at..].iter().collect();
    let rest = rest.trim_end();
    if item && ["[ ]", "[x]", "[X]"].iter().any(|b| rest.starts_with(b)) && space(at + 3) {
        marks[at..at + 3].fill(true);
        at += 3;
    } else if quoted
        && let Some(kind) = rest.strip_prefix("[!").and_then(|r| r.strip_suffix(']'))
        && !kind.is_empty()
        && kind.chars().all(|c| c.is_ascii_alphabetic())
    {
        marks[at..].fill(true);
        return marks;
    }
    let hashes = line[at..].iter().take_while(|&&c| c == '#').count();
    if (1..=6).contains(&hashes) && space(at + hashes) {
        marks[at..at + hashes].fill(true);
        at += hashes;
        // A closing sequence: `#`s after a space at the line's end.
        let mut end = line.len();
        while end > at && line[end - 1].is_whitespace() {
            end -= 1;
        }
        let mut close = end;
        while close > at && line[close - 1] == '#' {
            close -= 1;
        }
        if close < end && (close == at || line[close - 1].is_whitespace()) {
            marks[close..end].fill(true);
        }
    }
    if table_row {
        for (i, c) in line.iter().enumerate().skip(at) {
            marks[i] |= *c == '|';
        }
    }
    let emphasis = |c: char| matches!(c, '*' | '_' | '~');
    let path = |c: Option<char>| matches!(c, Some('/' | '\\'));
    let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    let opens = |c: Option<char>| c.is_none_or(|c| c.is_whitespace() || "([{\"'\u{201c}\u{2018}\u{ab}-".contains(c));
    let closes = |c: Option<char>| c.is_none_or(|c| c.is_whitespace() || ")]}\"'\u{201d}\u{2019}\u{bb}".contains(c));
    let ends = |c: Option<char>, next: Option<char>| {
        closes(c)
            || c.is_some_and(|c| ".,;:!?-".contains(c)) && (closes(next) || next.is_some_and(|n| ".,;:!?".contains(n)))
    };
    let mut i = at;
    while i < line.len() {
        if !emphasis(line[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < line.len() && emphasis(line[i]) {
            i += 1;
        }
        let before = start.checked_sub(1).filter(|&b| b >= at).map(|b| line[b]);
        let (after, next) = (line.get(i).copied(), line.get(i + 1).copied());
        let mark =
            !path(before) && !path(after) && !(word(before) && word(after)) && (opens(before) || ends(after, next));
        if mark {
            // Keep any opening or closing `__` of a single-word name unmarked (preserved literally
            // by `protect_dunders`), while `*` or `~` wrapping it (`**__init__**`) remains a mark.
            let mut from = start;
            let mut to = i;
            let lead = line[start..i].iter().take_while(|&&c| c == '_').count();
            let trail = line[start..i].iter().rev().take_while(|&&c| c == '_').count();
            if word(before) && is_dunder_run(line, at, start, start + lead) {
                from += lead;
            }
            if word(after) && is_dunder_run(line, at, i - trail, i) {
                to = to.saturating_sub(trail);
            }
            if from < to {
                marks[from..to].fill(true);
            }
        }
    }
    marks
}

/// Whether `line[from..to]` is an opening or closing run of two or more `_`s around a single word
/// of letters, digits and underscores (`__init__`, `__init_subclass__`, `__bold__`).
fn is_dunder_run(line: &[char], at: usize, from: usize, to: usize) -> bool {
    if to - from < 2 || !line[from..to].iter().all(|&c| c == '_') {
        return false;
    }
    let word_char = |c: char| c.is_alphanumeric() || c == '_';
    let mut low = from;
    while low > at && word_char(line[low - 1]) {
        low -= 1;
    }
    let mut high = to;
    while high < line.len() && word_char(line[high]) {
        high += 1;
    }
    (low == from || high == to)
        && line[low..high].starts_with(&['_', '_'])
        && line[low..high].ends_with(&['_', '_'])
        && line[low..high].iter().any(|c| c.is_alphanumeric())
}

/// Find the closing run of exactly `ticks` backticks in `s[from..]`, stopping at a blank line or
/// a code-block line (a paragraph boundary in CommonMark). Returns `(byte_after_close, line_idx)`.
fn closing_backticks(
    s: &str,
    from: usize,
    ticks: usize,
    mut line_idx: usize,
    in_code: &[bool],
) -> Option<(usize, usize)> {
    let bytes = s.as_bytes();
    let mut i = from;
    while i < bytes.len() {
        match bytes[i] {
            b'`' => {
                let start = i;
                while i < bytes.len() && bytes[i] == b'`' {
                    i += 1;
                }
                if i - start == ticks {
                    return Some((i, line_idx));
                }
            }
            b'\n' => {
                i += 1;
                line_idx += 1;
                if in_code.get(line_idx).copied().unwrap_or(false) {
                    return None;
                }
                let mut k = i;
                while k < bytes.len() && matches!(bytes[k], b' ' | b'\t' | b'\r') {
                    k += 1;
                }
                if k == bytes.len() || bytes[k] == b'\n' {
                    return None;
                }
            }
            _ => i += 1,
        }
    }
    None
}

/// How far a bare URL (`http(s)://`, `ftp://`, `www.`) extends in `s` before whitespace or
/// Markdown syntax that ends it (mirroring `mdview-core`'s `autolink::url_extent`).
fn bare_url_len(s: &str) -> usize {
    let (mut parens, mut brackets) = (0i32, 0i32);
    for (i, &b) in s.as_bytes().iter().enumerate() {
        match b {
            b' ' | b'\t' | b'\n' | b'\r' | b'<' | b'>' | b'|' | b'`' | b'\\' | 0x0b | 0x0c => return i,
            b'(' => parens += 1,
            b'[' => brackets += 1,
            b')' if parens == 0 => return i,
            b')' => parens -= 1,
            b']' if brackets == 0 => return i,
            b']' => brackets -= 1,
            _ => {}
        }
    }
    s.len()
}

/// Escape the outer `__` of single-word `__name__` runs (`__init__`, `__init_subclass__`,
/// `__bold__`) outside code blocks, inline code spans, link destinations, bare URLs and tags so
/// they render literally without forcing the rest of the message to plain text. `**bold**`, `_a_`
/// and `__two words__` stay emphasis.
fn protect_dunders(source: &str, in_code: &[bool]) -> String {
    if !source.contains("__") {
        return source.to_owned();
    }
    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len() + 16);
    let mut pos = 0;
    let mut line_idx = 0;
    let mut prev_word_char = false;
    while pos < bytes.len() {
        if in_code.get(line_idx).copied().unwrap_or(false) {
            let end = source[pos..].find('\n').map_or(bytes.len(), |n| pos + n + 1);
            out.push_str(&source[pos..end]);
            if end <= bytes.len() && bytes[end - 1] == b'\n' {
                line_idx += 1;
            }
            pos = end;
            prev_word_char = false;
            continue;
        }
        match bytes[pos] {
            b'\n' => {
                out.push('\n');
                pos += 1;
                line_idx += 1;
                prev_word_char = false;
            }
            b'\\' => {
                // Keep existing backslashes (and the character after them) untouched so user
                // escapes like `\__init__` or Windows paths stay rejected by `faithful`.
                out.push('\\');
                pos += 1;
                if pos < bytes.len() && bytes[pos] != b'\n' {
                    let ch = source[pos..].chars().next().unwrap();
                    out.push(ch);
                    pos += ch.len_utf8();
                    prev_word_char = ch.is_alphanumeric() || ch == '_';
                } else {
                    prev_word_char = false;
                }
            }
            b'`' => {
                let start = pos;
                while pos < bytes.len() && bytes[pos] == b'`' {
                    pos += 1;
                }
                let ticks = pos - start;
                if let Some((end, next_line)) = closing_backticks(source, pos, ticks, line_idx, in_code) {
                    out.push_str(&source[start..end]);
                    pos = end;
                    line_idx = next_line;
                } else {
                    out.push_str(&source[start..pos]);
                }
                prev_word_char = false;
            }
            b']' if bytes.get(pos + 1) == Some(&b'(') => {
                let mut depth = 0usize;
                let mut end = None;
                for (k, &b) in bytes.iter().enumerate().skip(pos + 1) {
                    match b {
                        b'(' => depth += 1,
                        b')' => {
                            depth -= 1;
                            if depth == 0 {
                                end = Some(k + 1);
                                break;
                            }
                        }
                        b'\n' => break,
                        _ => {}
                    }
                }
                if let Some(end) = end {
                    out.push_str(&source[pos..end]);
                    pos = end;
                } else {
                    out.push(']');
                    pos += 1;
                }
                prev_word_char = false;
            }
            b'<' if bytes.get(pos + 1).is_some_and(|b| b.is_ascii_alphabetic() || matches!(b, b'/' | b'!' | b'?')) => {
                let rest = &source[pos..];
                let limit = rest.find('\n').unwrap_or(rest.len());
                if let Some(close) = rest[..limit].find('>') {
                    let end = pos + close + 1;
                    out.push_str(&source[pos..end]);
                    pos = end;
                } else {
                    out.push('<');
                    pos += 1;
                }
                prev_word_char = false;
            }
            b'_' if !prev_word_char && bytes.get(pos + 1) == Some(&b'_') => {
                let mut end = pos;
                for ch in source[pos..].chars() {
                    if ch.is_alphanumeric() || ch == '_' {
                        end += ch.len_utf8();
                    } else {
                        break;
                    }
                }
                let word = &source[pos..end];
                let lead = word.bytes().take_while(|&b| b == b'_').count();
                let trail = word.bytes().rev().take_while(|&b| b == b'_').count();
                if trail >= 2 && lead + trail < word.len() {
                    for _ in 0..lead {
                        out.push_str("\\_");
                    }
                    out.push_str(&word[lead..word.len() - trail]);
                    for _ in 0..trail {
                        out.push_str("\\_");
                    }
                } else {
                    out.push_str(word);
                }
                pos = end;
                prev_word_char = false;
            }
            _ => {
                let rest = &source[pos..];
                if !prev_word_char
                    && (rest.starts_with("https://")
                        || rest.starts_with("http://")
                        || rest.starts_with("ftp://")
                        || rest.starts_with("www."))
                {
                    let len = bare_url_len(rest);
                    out.push_str(&rest[..len]);
                    pos += len;
                    prev_word_char = false;
                    continue;
                }
                let ch = rest.chars().next().unwrap();
                out.push(ch);
                pos += ch.len_utf8();
                prev_word_char = ch.is_alphanumeric() || ch == '_';
            }
        }
    }
    out
}

/// The end of a link's `(target)` that starts at `open`, when it is a web address.
fn link_target(raw: &[char], open: usize) -> Option<usize> {
    let mut depth = 0;
    for (k, &c) in raw.iter().enumerate().skip(open) {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    let inner: String = raw[open + 1..k].iter().collect();
                    let dest = inner.trim();
                    let dest = dest.strip_prefix('<').and_then(|s| s.strip_suffix('>')).unwrap_or(dest);
                    return web_address(dest).then_some(k + 1);
                }
            }
            '\n' => return None,
            _ => {}
        }
    }
    None
}

/// Leading space columns (`' '` = 1, `'\t'` = to the next 4-column tab stop) at `pos`, starting
/// at `col` with `pending` virtual spaces left over from a tab a container already split.
fn leading_indent(bytes: &[u8], pos: usize, col: usize, pending: usize) -> usize {
    let mut indent = pending;
    let mut c = col + pending;
    for &b in &bytes[pos..] {
        match b {
            b' ' => {
                indent += 1;
                c += 1;
            }
            b'\t' => {
                let step = 4 - (c % 4);
                indent += step;
                c += step;
            }
            _ => break,
        }
    }
    indent
}

/// Consume up to `limit` columns of leading spaces/tabs, splitting a tab into `pending` virtual
/// spaces when it reaches past `limit`.
fn take_spaces(bytes: &[u8], pos: &mut usize, col: &mut usize, pending: &mut usize, limit: usize) {
    let mut taken = 0;
    while taken < limit {
        if *pending > 0 {
            let use_now = (*pending).min(limit - taken);
            *pending -= use_now;
            *col += use_now;
            taken += use_now;
            continue;
        }
        match bytes.get(*pos) {
            Some(b' ') => {
                *pos += 1;
                *col += 1;
                taken += 1;
            }
            Some(b'\t') => {
                let step = 4 - (*col % 4);
                *pos += 1;
                let use_now = step.min(limit - taken);
                *col += use_now;
                *pending = step - use_now;
                taken += use_now;
            }
            _ => break,
        }
    }
}

/// Marker, run length and info after up to three leading spaces at `(pos, col, pending)`.
fn fence_marker_at(line: &str, mut pos: usize, mut col: usize, mut pending: usize) -> Option<(u8, usize, &str)> {
    let bytes = line.as_bytes();
    let indent = leading_indent(bytes, pos, col, pending);
    if indent > 3 {
        return None;
    }
    take_spaces(bytes, &mut pos, &mut col, &mut pending, indent);
    let body = &line[pos..];
    let marker = *body.as_bytes().first()?;
    if !matches!(marker, b'`' | b'~') {
        return None;
    }
    let n = body.bytes().take_while(|&b| b == marker).count();
    let info = body[n..].trim();
    (n >= 3 && (marker != b'`' || !info.contains('`'))).then_some((marker, n, info))
}

/// Marker length (`-`/`*`/`+` or `1..=9` digits plus `.`/`)`) at `bytes[pos..]`, when followed
/// by a space, tab or line end (CommonMark's list-item rule).
fn list_marker_len(bytes: &[u8], pos: usize) -> Option<usize> {
    let rest = &bytes[pos..];
    let len = match *rest.first()? {
        b'-' | b'*' | b'+' => 1,
        b if b.is_ascii_digit() => {
            let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
            if digits > 9 || !matches!(rest.get(digits), Some(b'.' | b')')) {
                return None;
            }
            digits + 1
        }
        _ => return None,
    };
    matches!(rest.get(len), None | Some(b' ' | b'\t' | b'\r' | b'\n')).then_some(len)
}

/// An enclosing container block around a code block, in CommonMark order (outermost first).
#[derive(Clone, Copy)]
enum CodeContainer {
    Quote,
    ListItem { indent: usize, line: u32 },
}

/// Strip `containers`'s prefixes from `line` (1-based `line_no`), returning the remaining slice's
/// start position, column and any virtual spaces left from a split tab; `None` once a container
/// ends before this line.
fn strip_containers(line: &str, containers: &[CodeContainer], line_no: u32) -> Option<(usize, usize, usize)> {
    let bytes = line.as_bytes();
    let (mut pos, mut col, mut pending) = (0, 0, 0);
    for &container in containers {
        match container {
            CodeContainer::Quote => {
                let indent = leading_indent(bytes, pos, col, pending);
                if indent > 3 {
                    return None;
                }
                take_spaces(bytes, &mut pos, &mut col, &mut pending, indent);
                if bytes.get(pos) != Some(&b'>') {
                    return None;
                }
                pos += 1;
                col += 1;
                take_spaces(bytes, &mut pos, &mut col, &mut pending, 1);
            }
            CodeContainer::ListItem { indent, line: open_line } => {
                if line_no == open_line {
                    let pre = leading_indent(bytes, pos, col, pending);
                    if pre > 3 {
                        return None;
                    }
                    take_spaces(bytes, &mut pos, &mut col, &mut pending, pre);
                    let marker = list_marker_len(bytes, pos)?;
                    pos += marker;
                    col += marker;
                    take_spaces(bytes, &mut pos, &mut col, &mut pending, indent.saturating_sub(pre + marker));
                } else {
                    let spaces = leading_indent(bytes, pos, col, pending);
                    let (mut after, mut after_col, mut after_pending) = (pos, col, pending);
                    take_spaces(bytes, &mut after, &mut after_col, &mut after_pending, spaces);
                    let blank = bytes[after..].iter().all(|b| matches!(b, b'\r' | b'\n'));
                    if !blank && spaces < indent {
                        return None;
                    }
                    take_spaces(bytes, &mut pos, &mut col, &mut pending, indent);
                }
            }
        }
    }
    Some((pos, col, pending))
}

/// The enclosing quote and list-item containers of block `block_idx`, outermost first, with each
/// list item's CommonMark continuation indent read from its opening line.
fn code_containers(doc: &Document, lines: &[&str], block_idx: usize) -> Option<Vec<CodeContainer>> {
    let mut ancestors = Vec::new();
    let mut parent = doc.blocks[block_idx].parent;
    while parent != mdview_core::model::NONE {
        let b = &doc.blocks[parent as usize];
        if matches!(b.kind, BlockKind::BlockQuote | BlockKind::Alert(_) | BlockKind::ListItem { .. }) {
            ancestors.push(b);
        }
        parent = b.parent;
    }
    ancestors.reverse();
    let mut containers = Vec::with_capacity(ancestors.len());
    for anc in ancestors {
        match anc.kind {
            BlockKind::BlockQuote | BlockKind::Alert(_) => containers.push(CodeContainer::Quote),
            BlockKind::ListItem { .. } => {
                let open = *lines.get(anc.line.checked_sub(1)? as usize)?;
                let (mut pos, mut col, mut pending) = strip_containers(open, &containers, anc.line)?;
                let bytes = open.as_bytes();
                let pre = leading_indent(bytes, pos, col, pending);
                if pre > 3 {
                    return None;
                }
                take_spaces(bytes, &mut pos, &mut col, &mut pending, pre);
                let marker = list_marker_len(bytes, pos)?;
                pos += marker;
                col += marker;
                let post = leading_indent(bytes, pos, col, pending);
                let (mut after, mut after_col, mut after_pending) = (pos, col, pending);
                take_spaces(bytes, &mut after, &mut after_col, &mut after_pending, post);
                let blank = bytes[after..].iter().all(|b| matches!(b, b'\r' | b'\n'));
                let indent = if blank || post == 0 || post >= 5 { pre + marker + 1 } else { pre + marker + post };
                containers.push(CodeContainer::ListItem { indent, line: anc.line });
            }
            _ => {}
        }
    }
    Some(containers)
}

/// Table-row line index used by [`without_fences`]: built in one pass over `doc.blocks` and
/// queried in O(1) per non-code line.
struct TableRows {
    lines: HashSet<u32>,
    #[cfg(test)]
    block_visits: usize,
    #[cfg(test)]
    lookups: std::cell::Cell<usize>,
}

impl TableRows {
    fn new(doc: &Document) -> Self {
        let mut lines = HashSet::new();
        #[cfg(test)]
        let mut block_visits = 0;
        for b in &doc.blocks {
            #[cfg(test)]
            {
                block_visits += 1;
            }
            if matches!(b.kind, BlockKind::TableRow { .. }) {
                lines.insert(b.line);
            }
        }
        Self {
            lines,
            #[cfg(test)]
            block_visits,
            #[cfg(test)]
            lookups: std::cell::Cell::new(0),
        }
    }

    fn contains(&self, line: u32) -> bool {
        #[cfg(test)]
        self.lookups.set(self.lookups.get() + 1);
        self.lines.contains(&line)
    }
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TableRowWork {
    block_visits: usize,
    lookups: usize,
}

/// Remove only a parsed code block's fences (and its enclosing quote/list prefixes on code lines),
/// and mark which characters left may be Markdown's marks ([`line_marks`]; none inside code). The
/// model doesn't distinguish indented code from fenced code, and stores only the first info word,
/// so check the actual opening line as the parser reads it.
fn without_fences(source: &str, doc: &Document) -> Option<(Vec<char>, Vec<bool>)> {
    without_fences_inner(source, doc).map(|(raw, marks, _)| (raw, marks))
}

#[cfg(test)]
fn without_fences_work(source: &str, doc: &Document) -> Option<(Vec<char>, Vec<bool>, TableRowWork)> {
    without_fences_inner(source, doc).map(|(raw, marks, rows)| {
        (raw, marks, TableRowWork { block_visits: rows.block_visits, lookups: rows.lookups.get() })
    })
}

fn without_fences_inner(source: &str, doc: &Document) -> Option<(Vec<char>, Vec<bool>, TableRows)> {
    let lines: Vec<&str> = source.split_inclusive('\n').collect();
    let mut blocks =
        doc.blocks.iter().enumerate().filter(|(_, b)| matches!(b.kind, BlockKind::CodeBlock { .. })).peekable();
    let rows = TableRows::new(doc);
    let mut fence: Option<(u8, usize, Vec<CodeContainer>)> = None;
    let (mut raw, mut marks) = (Vec::new(), Vec::new());
    for (i, &line) in lines.iter().enumerate() {
        let line_no = i as u32 + 1;
        if let Some((idx, _)) = blocks.next_if(|(_, b)| b.line == line_no) {
            let containers = code_containers(doc, &lines, idx)?;
            let (pos, col, pending) = strip_containers(line, &containers, line_no)?;
            let (marker, len, info) = fence_marker_at(line, pos, col, pending)?;
            if info.split_whitespace().nth(1).is_some() {
                return None;
            }
            fence = Some((marker, len, containers));
            continue;
        }
        if let Some((marker, len, containers)) = &fence {
            if let Some((pos, col, pending)) = strip_containers(line, containers, line_no) {
                if fence_marker_at(line, pos, col, pending)
                    .is_some_and(|(c, n, info)| c == *marker && n >= *len && info.is_empty())
                {
                    fence = None;
                } else {
                    raw.extend(line[pos..].chars());
                    marks.resize(raw.len(), false);
                }
                continue;
            }
            // The enclosing quote or list item ended before a closing fence; this line is outside.
            fence = None;
        }
        let chars: Vec<char> = line.chars().collect();
        marks.extend(line_marks(line, &chars, rows.contains(line_no)));
        raw.extend(chars);
    }
    Some((raw, marks, rows))
}

/// Which 0-based lines of `raw` belong to a parsed code block (fenced or indented, top-level or
/// inside quotes/lists), using `mdview_core::parse` so [`typed_lines`] never appends hard-break
/// spaces inside code.
fn code_block_lines(raw: &str) -> Vec<bool> {
    let lines: Vec<&str> = raw.split_inclusive('\n').collect();
    let mut in_code = vec![false; lines.len()];
    let doc = safe_document(raw);
    let mut blocks =
        doc.blocks.iter().enumerate().filter(|(_, b)| matches!(b.kind, BlockKind::CodeBlock { .. })).peekable();
    if blocks.peek().is_none() {
        return in_code;
    }
    enum OpenCode {
        Fenced { marker: u8, len: usize, containers: Vec<CodeContainer> },
        Indented { containers: Vec<CodeContainer> },
    }
    let mut open: Option<OpenCode> = None;
    for (i, &line) in lines.iter().enumerate() {
        let line_no = i as u32 + 1;
        if let Some((idx, _)) = blocks.next_if(|(_, b)| b.line == line_no) {
            in_code[i] = true;
            if let Some(containers) = code_containers(&doc, &lines, idx)
                && let Some((pos, col, pending)) = strip_containers(line, &containers, line_no)
            {
                open = if let Some((marker, len, _)) = fence_marker_at(line, pos, col, pending) {
                    Some(OpenCode::Fenced { marker, len, containers })
                } else {
                    Some(OpenCode::Indented { containers })
                };
            } else {
                open = None;
            }
            continue;
        }
        match &open {
            Some(OpenCode::Fenced { marker, len, containers }) => {
                if let Some((pos, col, pending)) = strip_containers(line, containers, line_no) {
                    in_code[i] = true;
                    if fence_marker_at(line, pos, col, pending)
                        .is_some_and(|(c, n, info)| c == *marker && n >= *len && info.is_empty())
                    {
                        open = None;
                    }
                } else {
                    open = None;
                }
            }
            Some(OpenCode::Indented { containers }) => {
                if let Some((pos, col, pending)) = strip_containers(line, containers, line_no) {
                    let bytes = line.as_bytes();
                    let indent = leading_indent(bytes, pos, col, pending);
                    let (mut after, mut after_col, mut after_pending) = (pos, col, pending);
                    take_spaces(bytes, &mut after, &mut after_col, &mut after_pending, indent);
                    let blank = bytes[after..].iter().all(|b| matches!(b, b'\r' | b'\n'));
                    if blank || indent >= 4 {
                        in_code[i] = true;
                    } else {
                        open = None;
                    }
                } else {
                    open = None;
                }
            }
            None => {}
        }
    }
    in_code
}

/// `raw` with every line end between two lines of a paragraph made a line break (two spaces
/// before it): Markdown joins the lines of a paragraph, and a message keeps the lines it was typed
/// in. Never inside a parsed code block (fenced or indented, including inside lists or quotes) or
/// a quote, whose text would then carry the spaces into a copy.
fn typed_lines_with(raw: &str, in_code: &[bool]) -> String {
    let lines: Vec<&str> = raw.split('\n').collect();
    let mut out = String::with_capacity(raw.len() + 2 * lines.len());
    for (i, line) in lines.iter().enumerate() {
        let (text, cr) = line.strip_suffix('\r').map_or((*line, ""), |text| (text, "\r"));
        let start = text.trim_start_matches(' ');
        let code = in_code.get(i).copied().unwrap_or(false);
        let blank = text.trim().is_empty();
        let paragraph = !code && !blank && !start.starts_with('>');
        out.push_str(text);
        let next = lines.get(i + 1).map(|next| next.trim());
        if paragraph && next.is_some_and(|next| !next.is_empty()) && !text.ends_with("  ") {
            out.push_str("  ");
        }
        out.push_str(cr);
        if next.is_some() {
            out.push('\n');
        }
    }
    out
}

#[cfg(test)]
fn typed_lines(raw: &str) -> String {
    let in_code = code_block_lines(raw);
    typed_lines_with(raw, &in_code)
}

/// The space the renderer keeps under a code box (device px at scale 1).
const BLOCK_GAP: f32 = 16.0;

/// How many trailing [`BLOCK_GAP`]s the renderer leaves under `block` when it ends in a box or
/// rule (`CodeBlock`, `Table`, `BlockQuote`, `Alert`, `ThematicBreak`), including at the end of a
/// list. `None` when the block ends in text (whose lines already measure its bottom).
fn trailing_box_gaps(doc: &Document, mut block: u32) -> Option<u32> {
    let mut gaps = 0;
    loop {
        match doc.blocks[block as usize].kind {
            BlockKind::CodeBlock { .. }
            | BlockKind::Table
            | BlockKind::BlockQuote
            | BlockKind::Alert(_)
            | BlockKind::ThematicBreak => return Some(gaps + 1),
            BlockKind::List { .. } => {
                gaps += 1;
                block = doc.children(block).last()?;
            }
            BlockKind::ListItem { .. } => {
                block = doc.children(block).last()?;
            }
            _ => return None,
        }
    }
}

/// What a laid out message takes: the width it needs, in logical px (its widest line, with room
/// for a code span's background, or the whole width when it has a block that fills it), where
/// its last line, box or rule (a code box, a table, a quote, a thematic break) ends on the page
/// (device px), without the gap the renderer keeps under it, and where its first line starts when
/// it opens with a heading (the room above a heading's text is the page's, not the bubble's).
fn extent(r: &mut DocumentRenderer, doc: &Document, options: &Options) -> (f32, Option<f32>, Option<f32>) {
    let len = u32::try_from(doc.text.len()).unwrap_or(u32::MAX);
    let lines = r.selection_rects(doc, options, 0, len);
    let blocks = r.page_layout().map(|page| page.blocks().to_vec()).unwrap_or_default();
    let text = lines.iter().map(|line| line.y + line.h).reduce(f32::max);
    let gap = (BLOCK_GAP * options.scale).round();
    let block = blocks.last().and_then(|b| trailing_box_gaps(doc, b.block).map(|n| b.y + b.height - n as f32 * gap));
    let bottom = match (text, block) {
        (Some(text), Some(block)) => Some(text.max(block)),
        (text, block) => text.or(block),
    };
    let heading = blocks.first().filter(|b| matches!(doc.blocks[b.block as usize].kind, BlockKind::Heading { .. }));
    let top = heading.and_then(|b| lines.iter().map(|line| line.y).reduce(f32::min).filter(|&y| y > b.y));
    (widest(doc, options, &lines), bottom, top)
}

fn widest(doc: &Document, options: &Options, lines: &[mdview_render::Rect]) -> f32 {
    if doc.blocks.iter().any(|b| matches!(b.kind, BlockKind::CodeBlock { .. })) {
        return options.width;
    }
    let right = lines.iter().fold(0.0_f32, |right, line| right.max(line.x + line.w));
    if right <= 0.0 {
        return options.width;
    }
    (right / options.scale + SENT_SLACK).ceil().min(options.width)
}

fn theme(pal: &Palette, size: f32) -> Theme {
    Theme {
        bg: pal.page,
        text: pal.text,
        heading: pal.text,
        muted: pal.muted,
        accent: pal.accent,
        border: pal.line,
        code_bg: code_ground(pal),
        head_bg: pal.bar,
        tint: pal.on,
        kw: pal.accent,
        string: pal.text,
        body_size: size,
        body_line_height: 1.5,
        margin: 0.0,
        reading_width: f32::MAX,
        ..if pal.dark { DARK } else { LIGHT }
    }
}

impl Preview {
    /// `files` is present for transcript prose, absent for file previews (which cannot open
    /// additional destinations). The renderer still supplies layout, selection, syntax and pixels.
    pub fn new(raw: &str, pal: &Palette, scale: f32, width: f32, size: f32, files: Option<&links::Files>) -> Self {
        Self::build(raw, theme(pal, size), scale, width, files, &[], false)
    }

    /// A message the user sent, rendered as the answers are when it has Markdown in it (owner,
    /// 2026-12-02: a pasted `[title](url)` showed raw; 2026-12-13: every block kind); `None` when
    /// it is plain text or rendering would lose or change anything typed but Markdown's marks
    /// ([`renderable`]), and it is shown as typed. On the bubble's colour (`ground`), with its lines
    /// kept as typed, and as wide as its widest line so the bubble fits it. What it renders is only
    /// the look: copying the message gives what was sent.
    #[allow(clippy::too_many_arguments)] // `new`'s, with the bubble's colour
    pub fn sent(
        raw: &str,
        pal: &Palette,
        ground: mdshared_ui::gfx::Rgb,
        scale: f32,
        width: f32,
        size: f32,
        files: Option<&links::Files>,
    ) -> Option<Self> {
        if raw.len() > MAX_SENT {
            return None;
        }
        let raw = renderable(raw)?;
        let (spaced, inserted) = with_header_room(&raw);
        let theme = Theme { bg: ground, ..theme(pal, size) };
        let wide = Self::build(&spaced, theme, scale, width, files, &inserted, true);
        let used = wide.widest.min(width);
        if used >= width {
            return Some(wide);
        }
        // A quote's or a table's box reaches past its text: when the lines wrap at their own
        // width, give it that room, else the whole width.
        for used in [used, used + QUOTE_ROOM] {
            let fit = Self::build(&spaced, theme, scale, used.min(width), files, &inserted, true);
            if fit.height() <= wide.height() + 0.5 {
                return Some(fit);
            }
        }
        Some(wide)
    }

    /// The width the preview was laid out at.
    pub fn width(&self) -> f32 {
        self.options.width
    }

    /// As [`Preview::new`], for an answer in the conversation: with room above each fenced code
    /// block for the header the conversation draws there (the language and Copy).
    pub fn with_code_headers(
        raw: &str,
        pal: &Palette,
        scale: f32,
        width: f32,
        size: f32,
        files: Option<&links::Files>,
    ) -> Self {
        let (spaced, inserted) = with_header_room(raw);
        Self::build(&spaced, theme(pal, size), scale, width, files, &inserted, false)
    }

    /// `sent`: a message in its bubble: its `widest` is measured, and it ends at its last line or
    /// code box, without the space the renderer keeps under a block ([`extent`]).
    fn build(
        raw: &str,
        theme: Theme,
        scale: f32,
        width: f32,
        files: Option<&links::Files>,
        inserted: &[u32],
        sent: bool,
    ) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let mut doc = safe_document(raw);
        let spacers = doc
            .blocks
            .windows(2)
            .filter(|pair| {
                inserted.binary_search(&pair[0].line).is_ok()
                    && matches!(pair[0].kind, BlockKind::Paragraph { .. })
                    && matches!(pair[1].kind, BlockKind::CodeBlock { .. })
            })
            .map(|pair| pair[0].text.usize().start..pair[1].text.usize().start)
            .collect();
        let mut local = Vec::new();
        if let Some(files) = files {
            local = markdown_paths(&doc, sent);
            local.retain(|(_, name)| files.contains_key(name));
        }
        let underlines = local.iter().map(|(r, _)| r.clone()).collect();
        let targets: Vec<_> = doc
            .links
            .iter()
            .map(|l| {
                if l.wiki {
                    return None;
                }
                let dest = doc.str(l.dest);
                let files = files?;
                if links::url(dest) {
                    Some(None)
                } else {
                    links::markdown_destination(dest).filter(|name| files.contains_key(name)).map(Some)
                }
            })
            .collect();
        for span in &mut doc.spans {
            if let SpanKind::Link(index) = span.kind {
                match targets.get(index as usize).and_then(Option::as_ref) {
                    Some(Some(name)) => local.push((span.start as usize..span.end as usize, name.clone())),
                    Some(None) => continue,
                    // Quote carries no link or styling in the renderer; keep the span structure
                    // intact so any nested emphasis or HTML spans retain their parents.
                    None => span.kind = SpanKind::Quote,
                }
            }
        }
        local.sort_unstable_by_key(|(range, _)| range.start);
        let options = Options { width, scale, theme, max_height: None, base_dir: None };
        let (top, end, code, widest) = MEASURE.with_borrow_mut(|r| {
            let page = r.layout_exact(&doc, &options);
            // Crop the standalone viewer's outer page padding; this surface supplies its own.
            let top = page.blocks().first().map_or(0.0, |s| s.y);
            let end_of_page = page.total_height() - (24.0 * scale).round();
            let blocks = page.blocks();
            let code = blocks
                .iter()
                .enumerate()
                .filter_map(|(i, b)| {
                    let block = doc.blocks.get(b.block as usize)?;
                    if !matches!(block.kind, BlockKind::CodeBlock { .. }) {
                        return None;
                    }
                    let before = i.checked_sub(1).and_then(|i| blocks.get(i));
                    let room = before
                        .filter(|b| inserted.binary_search(&doc.blocks[b.block as usize].line).is_ok())
                        .map_or(0.0, |before| (b.y - before.y) / scale);
                    Some(CodePosition { block: b.block, top: b.y, height: b.height / scale, room })
                })
                .collect::<Vec<_>>();
            let (widest, end, first) = if sent { extent(r, &doc, &options) } else { (width, None, None) };
            let top = first.map_or(top, f32::floor);
            let code = code.into_iter().map(|c| CodePosition { top: (c.top - top) / scale, ..c }).collect();
            (top, end.unwrap_or(end_of_page).ceil().max(top), code, widest)
        });
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let source = if sent { String::new() } else { raw.to_owned() };
        Self {
            id,
            doc,
            options,
            top,
            end,
            local,
            underlines,
            spacers,
            code,
            widest,
            source,
            inserted: inserted.to_vec(),
        }
    }

    fn active<R>(&self, f: impl FnOnce(&mut Active) -> R) -> R {
        VISIBLE.with_borrow_mut(|cache| {
            let index = cache.iter().position(|a| a.id == self.id);
            let active = index.and_then(|i| cache.remove(i)).unwrap_or_else(|| {
                let mut renderer = DocumentRenderer::new();
                renderer.layout_exact(&self.doc, &self.options);
                Active { id: self.id, renderer, rgba: Vec::new() }
            });
            // Only recently visible answers retain raster and hit caches, not each transcript row.
            cache.push_front(active);
            cache.truncate(12);
            f(cache.front_mut().expect("active preview"))
        })
    }

    pub fn height(&self) -> f32 {
        (self.end - self.top) / self.options.scale
    }

    pub fn text(&self) -> &str {
        &self.doc.text
    }

    /// Renderer selection rectangles in the same logical coordinates as `code_blocks`.
    pub(super) fn text_rects(&self, range: Range<usize>) -> Vec<Rect> {
        let scale = self.options.scale;
        self.active(|a| {
            a.renderer
                .selection_rects(&self.doc, &self.options, range.start as u32, range.end as u32)
                .into_iter()
                .map(|r| Rect::new(r.x / scale, (r.y - self.top) / scale, r.w / scale, r.h / scale))
                .collect()
        })
    }

    /// The Markdown source of what `range` of the text covers when it takes in more than one
    /// block (a list, several paragraphs, a heading and what follows): whole lines of the source,
    /// so that lists, bold and code survive a paste. `None` inside one block, where the selected
    /// words are what the user means.
    fn markdown_of(&self, range: &Range<usize>) -> Option<String> {
        if self.source.is_empty() || range.is_empty() {
            return None;
        }
        let blocks = &self.doc.blocks;
        // The blanks between blocks, and the zero-width paragraph kept for a code header, are no text.
        let blank = |c: char| c.is_whitespace() || c == '\u{200b}';
        let at = |offset: usize| {
            blocks.iter().rposition(|b| {
                let t = b.text.usize();
                t.start <= offset && offset < t.end && !self.text().get(t).is_some_and(|text| text.chars().all(blank))
            })
        };
        // Start at the first letter and end at the last.
        let picked = self.text().get(range.clone())?;
        let start = range.start + (picked.len() - picked.trim_start_matches(blank).len());
        let end = range.end - (picked.len() - picked.trim_end_matches(blank).len());
        if start >= end {
            return None;
        }
        let (first, last) = (at(start)?, at(end - 1)?);
        if first == last {
            return None;
        }
        let from = blocks[first].line;
        // Up to the line before the next block that starts on a later line: the cells of a table row
        // (one source line) are one unit, so the row is never cut short.
        let after = blocks[last].end as usize;
        let to = blocks
            .get(after..)
            .and_then(|rest| rest.iter().find(|b| b.line > blocks[last].line))
            .map_or(u32::MAX, |next| next.line.saturating_sub(1));
        let spacer = |n: u32| self.inserted.iter().any(|s| n + 1 >= *s && n <= s + 1);
        let mut lines: Vec<&str> = Vec::new();
        for (i, line) in self.source.split_inclusive('\n').enumerate() {
            let n = i as u32 + 1;
            if n >= from && n <= to && !spacer(n) {
                lines.push(line.trim_end_matches(['\n', '\r']));
            }
        }
        while lines.last().is_some_and(|l| l.trim().is_empty()) {
            lines.pop();
        }
        (!lines.is_empty()).then(|| lines.join("\n"))
    }

    /// What `range` of the text copies: the Markdown it comes from when it takes in several blocks
    /// ([`markdown_of`](Self::markdown_of)), else the selected text without the renderer paragraphs
    /// we inserted ourselves.
    pub fn copy_range(&self, range: Range<usize>) -> String {
        if let Some(markdown) = self.markdown_of(&range) {
            return markdown;
        }
        let mut at = range.start;
        let mut out = String::new();
        for r in self.spacers.iter().filter(|r| r.start < range.end && r.end > range.start) {
            out.push_str(&self.text()[at..at.max(r.start)]);
            at = r.end.min(range.end);
        }
        out.push_str(&self.text()[at..range.end]);
        out
    }

    fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        let scale = self.options.scale;
        self.active(|a| a.renderer.hit_test(&self.doc, &self.options, x * scale, self.top + y * scale))
    }

    fn link_of(&self, hit: Hit) -> Option<&str> {
        if !hit.on_text {
            return None;
        }
        if let Some(link) = hit.link.and_then(|i| self.doc.links.get(i as usize)) {
            let dest = self.doc.str(link.dest);
            if links::url(dest) {
                return Some(dest);
            }
        }
        let offset = hit.offset as usize;
        let at = self.local.partition_point(|(r, _)| r.start <= offset);
        let (range, name) = self.local.get(at.checked_sub(1)?)?;
        range.contains(&offset).then_some(name)
    }

    /// The top-level code blocks, for the header or the Copy button the conversation draws.
    pub fn code_blocks(&self) -> impl Iterator<Item = CodeBlock<'_>> {
        self.code.iter().filter_map(|pos| {
            let block = self.doc.blocks.get(pos.block as usize)?;
            let BlockKind::CodeBlock { lang } = block.kind else { return None };
            let code = self.doc.text.get(block.text.usize())?;
            Some(CodeBlock { top: pos.top, height: pos.height, code, lang: self.doc.str(lang).trim(), room: pos.room })
        })
    }

    pub fn point(&self, x: f32, y: f32) -> (usize, Option<&str>) {
        match self.hit(x, y) {
            Some(hit) => (hit.offset as usize, self.link_of(hit)),
            None if y > self.height() / 2.0 => (self.text().len(), None),
            None => (0, None),
        }
    }

    pub fn draw(&self, p: &mut Painter, area: Rect, clip: Rect, selection: Option<Range<usize>>, pal: &Palette) {
        let scale = self.options.scale;
        let from = (self.top + ((clip.y - area.y).max(0.0) * scale).floor()).min(self.end);
        let to = (self.top + ((clip.bottom() - area.y) * scale).ceil()).min(self.end);
        if to <= from {
            return;
        }
        self.active(|a| {
            let frame = a.renderer.view_frame(&self.doc, &self.options, from, (to - from).min(MAX_SIDE as f32));
            let bitmap = &frame.bitmap;
            if frame.band != Some((0, 0)) || a.rgba.len() != bitmap.pixels.len() {
                a.rgba.clear();
                a.rgba.extend_from_slice(&bitmap.pixels);
                for pixel in a.rgba.as_chunks_mut::<4>().0 {
                    pixel.swap(0, 2); // Opaque BGRA framebuffer → Painter's RGBA input.
                }
            }
            let frame_rect = Rect::new(
                area.x,
                area.y + (frame.top - self.top) / scale,
                bitmap.width as f32 / scale,
                bitmap.height as f32 / scale,
            );
            p.image(&a.rgba, bitmap.width, bitmap.height, frame_rect, 0.0, 1.0);
            if !self.underlines.is_empty()
                && let Some(page) = a.renderer.page_layout()
            {
                let blocks = page.blocks();
                let first = blocks.partition_point(|b| b.y + b.height <= from);
                let end = blocks.partition_point(|b| b.y < to);
                if let Some((first, last)) = blocks.get(first..end).and_then(|b| b.first().zip(b.last())) {
                    let start = self.doc.blocks[first.block as usize].text.start as usize;
                    let stop = self.doc.blocks[last.block as usize].text.end as usize;
                    let lo = self.underlines.partition_point(|r| r.end <= start);
                    let hi = self.underlines.partition_point(|r| r.start < stop);
                    for range in self.underlines.get(lo..hi).unwrap_or_default() {
                        for r in
                            a.renderer.selection_rects(&self.doc, &self.options, range.start as u32, range.end as u32)
                        {
                            let y = area.y + (r.y + r.h - self.top) / scale - p.px();
                            if y >= clip.y && y < clip.bottom() {
                                p.fill(Rect::new(area.x + r.x / scale, y, r.w / scale, p.px()), pal.accent);
                            }
                        }
                    }
                }
            }
            if let Some(range) = selection.filter(|r| !r.is_empty()) {
                for r in a.renderer.selection_rects(&self.doc, &self.options, range.start as u32, range.end as u32) {
                    p.fill_a(
                        Rect::new(area.x + r.x / scale, area.y + (r.y - self.top) / scale, r.w / scale, r.h / scale),
                        pal.selection,
                        0.36,
                    );
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdshared_ui::theme::LIGHT;

    #[test]
    fn a_sent_messages_line_ends_become_line_breaks_outside_fenced_code_only() {
        assert_eq!(typed_lines("one\ntwo\n\nthree"), "one  \ntwo\n\nthree");
        assert_eq!(typed_lines("a\r\nb"), "a  \r\nb");
        assert_eq!(typed_lines("a\n```\nx\ny\n```\nb"), "a  \n```\nx\ny\n```\nb");
        assert_eq!(typed_lines("~~~~\nx\n```\ny\n~~~~\nz\nw"), "~~~~\nx\n```\ny\n~~~~\nz  \nw");
        assert_eq!(typed_lines("kept  \nas is"), "kept  \nas is");
        // Not in an indented code block (after a blank line), nor in a quote or a fence in one.
        assert_eq!(
            typed_lines("text\n\n    let a = 1;\n    let b = 2;\nnext\nline"),
            "text\n\n    let a = 1;\n    let b = 2;\nnext  \nline"
        );
        assert_eq!(typed_lines("\tone\n\ttwo"), "\tone\n\ttwo");
        assert_eq!(typed_lines("> ```\n> x\n> y\n> ```"), "> ```\n> x\n> y\n> ```");
        assert_eq!(typed_lines("a\n    still the paragraph"), "a  \n    still the paragraph");
        assert_eq!(typed_lines("- ~~~sh\n  echo one\n  echo two\n  ~~~"), "- ~~~sh\n  echo one\n  echo two\n  ~~~");
    }

    /// What a sent message would show, or `None` when it is drawn as typed.
    fn shown(raw: &str) -> Option<String> {
        renderable(raw).map(|source| mdview_core::parse(&source).text.trim_end().to_owned())
    }

    #[test]
    fn a_sent_message_is_rendered_only_when_nothing_typed_is_lost_or_changed() {
        // Drawn as typed: a link definition would vanish, an escape would eat a backslash, an entity,
        // an emoji code or a tag would change, stars or underscores inside a word or path would
        // vanish, a link would go elsewhere than the web, a picture, footnote, math or HTML would
        // show something else.
        for raw in [
            "see [the docs](https://example.test)\n\n[1]: https://example.test/one",
            "see [the docs][1]\n\n[1]: https://example.test/one",
            r"the file `x` is C:\Users\x\.claude\my_file.json",
            r"`x` on \\server\share",
            r"`x` and \_x",
            r"**bold** and \*stars\*",
            "`x` &lt;T> and <T>",
            "`x` &lt;T>",
            "Swap <T> for `U`",
            "`x` &amp; more",
            "`x` &copy; 2026",
            "`x` :smile:",
            "**b** 2*3*4",
            "src/**/foo and test/**/bar `x`",
            "- match src/**/foo and test/**/bar",
            "a/~~tmp~~/x `x`",
            "foo**bar** and `x`",
            "[mail](mailto:someone@example.test) `x`",
            "[file](notes.md) `x`",
            "![a picture](https://example.test/a.png) `x`",
            "a footnote[^1] `x`\n\n[^1]: the note",
            "math $x$ and `x`",
            "**a** <b>tag</b>",
            "<details>\n<summary>x</summary>\n\n- y\n</details>",
            "[api](http://my_service:8080/docs) `x`",
            "[api](https://é.test) `x`",
            "[api](https://me@example.test) `x`",
            "[api](<https://a b>) `x`",
            "[x](https://a \"note\")",
            "[](https://a)",
            "[](https://a) and `x`",
            "```see the log below",
            "~~~rust more\ncode\n~~~",
            "`x` then\n\n    let a = 1;\n    let b = 2;",
            "plain words, snake_case_name and a * b",
            "no marks at all",
            "a | b\nc | d",
        ] {
            assert_eq!(shown(raw), None, "{raw:?}");
        }
        let mut wrong = Vec::new();
        // Rendered: only the marks go, every other character stays, in order.
        for (raw, text) in [
            ("See [the docs](https://example.test/a_(b)) now", "See the docs now"),
            ("see https://example.test/x?a=1&b=2", "see https://example.test/x?a=1&b=2"),
            ("see [docs](https://example.com/a(b)) and `x`", "see docs and x"),
            ("[docs](<https://example.test>)", "docs"),
            ("run `cargo test -- --nocapture` then `a\\b`", "run cargo test -- --nocapture then a\\b"),
            (r"the file `x` is C:\Users\x\my_file.json", r"the file x is C:\Users\x\my_file.json"),
            ("first `line`\nsecond line", "first line\nsecond line"),
            ("Swap `<T>` for `U` & co", "Swap <T> for U & co"),
            ("costs $5 and `x`", "costs $5 and x"),
            ("look:\n```rust\nfn main() {}\n```", "look:\nfn main() {}"),
            ("~~~~\n```see the log below\n__init__\n~~~~", "```see the log below\n__init__"),
            // Every block kind and emphasis (owner, 2026-12-13).
            ("**bold**, *it*, _it_ and ~~gone~~.", "bold, it, it and gone."),
            ("This is *important*. And **this**!", "This is important. And this!"),
            ("(**see** below)", "(see below)"),
            ("edit `pkg/__init__.py` **first**", "edit pkg/__init__.py first"),
            ("edit pkg/__init__.py and `x`", "edit pkg/__init__.py and x"),
            ("**Fix** pkg/__init__.py", "Fix pkg/__init__.py"),
            ("- edit pkg/__init__.py", "edit pkg/__init__.py"),
            ("# Rename __init__ to __main__", "Rename __init__ to __main__"),
            ("/tmp/__pycache__/x `x`", "/tmp/__pycache__/x x"),
            ("**Fix** in `src/**/foo`", "Fix in src/**/foo"),
            ("plain snake_case_name and **bold**", "plain snake_case_name and bold"),
            ("cd ~/a and ~/b **now**", "cd ~/a and ~/b now"),
            ("# Title\n\nSome text", "Title\nSome text"),
            ("## Title ##\ntext", "Title\ntext"),
            ("Title\n=====\n\nOther\n-----", "Title\nOther"),
            ("- one\n- two\n  - nested", "one\ntwo\nnested"),
            ("1. first\n2. second", "first\nsecond"),
            ("* [ ] fix `x`\n* [x] done", "fix x\ndone"),
            ("> a quote with `code`", "a quote with code"),
            ("> [!NOTE]\n> read this", "read this"),
            ("`x`\n\n***", "x"),
            ("a\n\n---\n\nb", "a\nb"),
            ("| a | b |\n|---|:-:|\n| 1 | 2 |", "a\nb\n1\n2"),
            ("- run `cargo test`\n- then **clippy**", "run cargo test\nthen clippy"),
        ] {
            if shown(raw).as_deref() != Some(text) {
                wrong.push((raw, shown(raw)));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn single_word_dunders_stay_literal_while_other_markdown_renders() {
        // Standalone single-word __name__ has no other Markdown, so it stays plain text.
        for raw in ["__init__", "__init_subclass__", "__bold__", "__a_b_c__", "__a__b__", "___init_subclass___"] {
            assert_eq!(shown(raw), None, "{raw:?}");
            assert!(Preview::sent(raw, &LIGHT, [235, 235, 235], 1.0, 600.0, 15.0, None).is_none(), "{raw:?}");
        }
        // Mixed with Markdown: single-word __name__ runs render literally (not bold), while
        // **bold**, _a_, and __two words__ stay emphasis and the rest renders as Markdown.
        let mixed = "Use **bold**, _a_, __two words__, __bold__, __init__, __init_subclass__, and `code`";
        let preview = Preview::sent(mixed, &LIGHT, [235, 235, 235], 1.0, 600.0, 15.0, None).unwrap();
        let expected = "Use bold, a, two words, __bold__, __init__, __init_subclass__, and code";
        assert_eq!(preview.text().trim_end(), expected);
        let spans: Vec<(SpanKind, &str)> =
            preview.doc.spans.iter().map(|s| (s.kind, &preview.doc.text[s.start as usize..s.end as usize])).collect();
        assert_eq!(
            spans,
            [
                (SpanKind::Strong, "bold"),
                (SpanKind::Emphasis, "a"),
                (SpanKind::Strong, "two words"),
                (SpanKind::Code, "code"),
            ]
        );
        for name in ["__bold__", "__init__", "__init_subclass__"] {
            let at = preview.text().find(name).unwrap_or_else(|| panic!("missing {name}"));
            assert_eq!(preview.copy_range(at..at + name.len()), name);
        }
        // Also works inside paths, headings, emphasis wrappers, links and bare URLs.
        assert_eq!(shown("**Fix** in pkg/__init_subclass__.py").as_deref(), Some("Fix in pkg/__init_subclass__.py"));
        assert_eq!(shown("*__init_subclass__*").as_deref(), Some("__init_subclass__"));
        let wrapped = Preview::sent("*__init_subclass__*", &LIGHT, [235, 235, 235], 1.0, 600.0, 15.0, None).unwrap();
        assert_eq!(wrapped.doc.spans.len(), 1);
        assert_eq!(wrapped.doc.spans[0].kind, SpanKind::Emphasis);
        assert_eq!(
            shown("[__init__](https://example.test/__init__) and https://example.test/__init_subclass__").as_deref(),
            Some("__init__ and https://example.test/__init_subclass__")
        );
        // Backslash-escaped user input still falls back to plain text so no backslash is eaten.
        assert_eq!(shown(r"**bold** and \__init__"), None);
    }

    #[test]
    fn oversized_and_overwide_tables_fall_back_to_plain_text() {
        let make_table = |rows: usize, cols: usize| {
            let mut raw = String::new();
            let push_row = |out: &mut String, cell: &str| {
                out.push('|');
                for _ in 0..cols {
                    out.push_str(cell);
                    out.push('|');
                }
                out.push('\n');
            };
            push_row(&mut raw, "h");
            push_row(&mut raw, "-");
            for _ in 0..rows.saturating_sub(1) {
                push_row(&mut raw, "x");
            }
            raw
        };
        // Row cap: 500 rows (1 header + 499 body) fits; 501 rows falls back to plain text.
        let at_row_cap = make_table(MAX_TABLE_ROWS, 2);
        assert!(at_row_cap.len() <= MAX_SENT);
        assert!(renderable(&at_row_cap).is_some(), "500x2 table fits");
        let over_row_cap = make_table(MAX_TABLE_ROWS + 1, 2);
        assert!(over_row_cap.len() <= MAX_SENT);
        assert_eq!(renderable(&over_row_cap), None, "501x2 table exceeds row cap");
        assert!(Preview::sent(&over_row_cap, &LIGHT, [235, 235, 235], 1.0, 600.0, 15.0, None).is_none());

        // Cell cap: 200x20 = 4,000 cells fits; 201x20 = 4,020 cells falls back to plain text.
        let at_cell_cap = make_table(200, 20);
        assert!(at_cell_cap.len() <= MAX_SENT);
        assert!(renderable(&at_cell_cap).is_some(), "200x20 table fits");
        let over_cell_cap = make_table(201, 20);
        assert!(over_cell_cap.len() <= MAX_SENT);
        assert_eq!(renderable(&over_cell_cap), None, "201x20 table exceeds cell cap");
        assert!(Preview::sent(&over_cell_cap, &LIGHT, [235, 235, 235], 1.0, 600.0, 15.0, None).is_none());

        // Column cap: 200 columns fits the renderer; 201 columns would drop the 201st column.
        let at_col_cap = make_table(2, MAX_TABLE_COLUMNS);
        assert!(at_col_cap.len() <= MAX_SENT);
        assert!(Preview::sent(&at_col_cap, &LIGHT, [235, 235, 235], 1.0, 600.0, 15.0, None).is_some());
        let over_col_cap = make_table(2, MAX_TABLE_COLUMNS + 1);
        assert!(over_col_cap.len() <= MAX_SENT);
        assert_eq!(renderable(&over_col_cap), None, "201-column table exceeds renderer limit");
        assert!(Preview::sent(&over_col_cap, &LIGHT, [235, 235, 235], 1.0, 600.0, 15.0, None).is_none());
    }

    #[test]
    fn a_list_item_opening_with_a_fenced_code_block_keeps_exact_code_lines() {
        for (raw, expected) in [
            ("- ~~~sh\n  echo one\n  echo two\n  ~~~", "echo one\necho two\n"),
            ("- ```rust\n  let a = 1;\n  let b = 2;\n  ```", "let a = 1;\nlet b = 2;\n"),
            ("1. ~~~sh\n   echo one\n   echo two\n   ~~~", "echo one\necho two\n"),
            ("10. ~~~sh\n    echo one\n    echo two\n    ~~~", "echo one\necho two\n"),
            ("- outer\n  - ~~~sh\n    echo one\n    echo two\n    ~~~", "outer\necho one\necho two\n"),
            (
                "- ~~~sh\n  echo one\n  echo two\n  ~~~\n  after one\n  after two",
                "echo one\necho two\nafter one\nafter two\n",
            ),
        ] {
            let preview = Preview::sent(raw, &LIGHT, [235, 235, 235], 1.0, 600.0, 15.0, None)
                .unwrap_or_else(|| panic!("expected rendered preview for {raw:?}"));
            assert_eq!(preview.text(), expected, "exact untrimmed text for {raw:?}");
            assert_eq!(preview.copy_range(0..preview.text().len()), expected, "exact untrimmed copy for {raw:?}");
        }
    }

    #[test]
    fn quoted_rules_and_quoted_table_delimiters_render_as_markdown() {
        for (raw, expected) in [
            ("> ---", ""),
            ("> before\n>\n> ---\n>\n> after", "before\nafter"),
            ("> > ***", ""),
            ("> | a | b |\n> |---|:-:|\n> | 1 | 2 |", "a\nb\n1\n2"),
            ("> | a | b |\n> |---|:---:|\n> | __init__ | **ok** |", "a\nb\n__init__\nok"),
            ("> > | a | b |\n> > |---|---|\n> > | 1 | 2 |", "a\nb\n1\n2"),
            ("> [!NOTE]\n> | a | b |\n> |---|---|\n> | 1 | 2 |", "a\nb\n1\n2"),
            ("> Title\n> =====", "Title"),
        ] {
            assert_eq!(shown(raw).as_deref(), Some(expected), "{raw:?}");
            let preview = Preview::sent(raw, &LIGHT, [235, 235, 235], 1.0, 600.0, 15.0, None)
                .unwrap_or_else(|| panic!("expected rendered preview for {raw:?}"));
            assert_eq!(preview.text().trim_end(), expected, "{raw:?}");
        }
    }

    #[test]
    fn a_sent_message_ends_below_its_last_rule() {
        let sent = |raw: &str, scale| Preview::sent(raw, &LIGHT, [235, 235, 235], scale, 600.0, 15.0, None).unwrap();
        let text = "above `the rule`";
        let border = LIGHT.line;
        for scale in [1.0_f32, 1.5] {
            let alone = sent(text, scale).height();
            for rule in ["***", "---", "___"] {
                let raw = format!("{text}\n\n{rule}");
                assert_eq!(shown(&raw).as_deref(), Some("above the rule"), "{rule}");
                let with = sent(&raw, scale);
                assert!(with.height() >= alone + 20.0, "{rule}@{scale}: {} after {alone}", with.height());
                // Rasterize the rendered bubble and confirm the rule's border pixels lie inside it.
                let rule_rows = with.active(|a| {
                    let frame = a.renderer.view_frame(&with.doc, &with.options, with.top, with.end - with.top);
                    let w = frame.bitmap.width as usize;
                    let start_y = ((alone * scale).ceil() as usize).min(frame.bitmap.height as usize);
                    (start_y..frame.bitmap.height as usize)
                        .filter(|&y| {
                            let row = &frame.bitmap.pixels[y * w * 4..(y + 1) * w * 4];
                            row.as_chunks::<4>().0.iter().any(|px| [px[2], px[1], px[0]] == border)
                        })
                        .count()
                });
                assert!(rule_rows >= 1, "{rule}@{scale}: horizontal rule cut off below {alone}");
            }
        }
        // A rule at the end of a list item, or a message that is only a rule, is sized too.
        let list_alone = sent("- item", 1.0).height();
        let list_rule = sent("- item\n\n  ---", 1.0);
        assert!(list_rule.height() >= list_alone + 20.0, "{} after {list_alone}", list_rule.height());
        let only_rule = sent("---", 1.0);
        assert!(only_rule.height() >= 8.0, "{}", only_rule.height());
    }

    #[test]
    fn a_sent_code_block_inside_a_quote_renders_as_markdown() {
        for (raw, expected) in [
            ("> ```rust\n> fn main() {}\n> ```", "fn main() {}"),
            ("> before\n>\n> ```rust\n> fn main() {}\n> ```\n>\n> after", "before\nfn main() {}\nafter"),
            ("> > ```rust\n> > fn main() {}\n> > ```", "fn main() {}"),
            ("> [!NOTE]\n> ```rust\n> fn main() {}\n> ```", "fn main() {}"),
            ("> ```sh\n> > out.txt\n> ```", "> out.txt"),
            ("> ```rust\n> fn main() {}\n\n**after**", "fn main() {}\nafter"),
            (">    ```rust\n>    fn main() {}\n>    ```", "fn main() {}"),
            ("> - ```rust\n>   fn main() {}\n>   ```", "fn main() {}"),
            ("- item\n\n  > ```rust\n  > fn main() {}\n  > ```", "item\nfn main() {}"),
            ("- item\n\n  ```rust\n  fn main() {}\n  ```", "item\nfn main() {}"),
        ] {
            assert_eq!(shown(raw).as_deref(), Some(expected), "{raw:?}");
            let preview = Preview::sent(raw, &LIGHT, [235, 235, 235], 1.0, 600.0, 15.0, None).unwrap();
            assert_eq!(preview.text().trim_end(), expected, "{raw:?}");
        }
        // Indented code or multi-word info inside quotes/lists must still fall back to plain text.
        for raw in [
            ">     let a = 1;\n>     let b = 2;",
            ">     ```rust\n>     fn main() {}\n>     ```",
            "> ~~~rust more\n> code\n> ~~~",
            "- item\n\n      let a = 1;",
        ] {
            assert_eq!(shown(raw), None, "{raw:?}");
        }
    }

    #[test]
    fn a_long_table_is_checked_with_one_block_pass_and_one_lookup_per_line() {
        let body_rows = 15_000;
        let mut raw = String::from("|a|\n|-|\n");
        for _ in 0..body_rows {
            raw.push_str("|x|\n");
        }
        raw.push_str("\n```\nignored\n```\n");
        assert!(raw.len() <= MAX_SENT, "within the real sent-message limit");
        let source = typed_lines(&raw);
        let doc = safe_document(&source);
        let (chars, marks, work) = without_fences_work(&source, &doc).unwrap();
        assert!(faithful(&source, &doc));
        let non_code_lines = 2 + body_rows + 1; // header, delimiter, body rows, blank line before fence
        assert_eq!(work.block_visits, doc.blocks.len(), "one visit per block to index table rows");
        assert_eq!(work.lookups, non_code_lines, "one lookup per non-code line");
        assert!(marks.iter().filter(|&&m| m).count() >= 2 * (1 + body_rows));
        let text: String = chars.into_iter().collect();
        assert!(text.contains("|x|\n") && text.contains("ignored\n"));
        assert!(!text.contains("```"));
    }

    #[test]
    fn a_sent_message_is_as_wide_and_tall_as_its_lines_at_every_scale() {
        let sent = |raw: &str, scale| Preview::sent(raw, &LIGHT, [235, 235, 235], scale, 600.0, 15.0, None);
        let line = "See [the page](https://example.test) and `code` now";
        let (one, more) = (sent(line, 1.0).unwrap(), sent(line, 1.5).unwrap());
        assert!(one.width() > 100.0 && one.width() < 400.0, "{}", one.width());
        assert!((one.width() - more.width()).abs() <= 6.0, "{} {}", one.width(), more.width());
        assert!(
            one.height() < 26.0 && (one.height() - more.height()).abs() <= 2.0,
            "{} {}",
            one.height(),
            more.height()
        );
        assert_eq!(one.text().trim_end(), "See the page and code now");
        // Two typed lines are two lines; a code box fills the bubble; plain text is not rendered.
        let two = sent("first `line`\nsecond", 1.0).unwrap();
        assert!(two.height() > 1.8 * one.height() && two.height() < 2.4 * one.height(), "{}", two.height());
        assert_eq!(sent("```\nx\n```", 1.0).unwrap().width(), 600.0);
        assert!(sent("just words", 1.0).is_none());
    }

    #[test]
    fn only_existing_markdown_and_web_links_are_actionable_at_renderer_hit_positions() {
        let demo = crate::demo::Transcript::new().unwrap();
        let files = links::Files::from([(
            "field-notes.md".into(),
            links::resolve("field-notes.md", demo.cwd(), &Default::default()).unwrap(),
        )]);
        let p = Preview::new(
            "[web](https://example.test) [local](field-notes.md#Heading) `field-notes.md` field-notes.md \
             [missing](gone.md) [mail](mailto:example@example.test)",
            &LIGHT,
            1.0,
            800.0,
            14.0,
            Some(&files),
        );
        let found: std::collections::BTreeSet<_> = (0..800).filter_map(|x| p.point(x as f32, 8.0).1).collect();
        assert_eq!(found, ["https://example.test", "field-notes.md"].into());
        assert_eq!(p.local.len(), 3);
        assert_eq!(p.doc.spans.iter().filter(|s| matches!(s.kind, SpanKind::Link(_))).count(), 2);
        assert!(p.text().contains("web local field-notes.md field-notes.md missing mail"));
    }

    #[test]
    fn a_sent_message_links_every_existing_file_it_names_outside_links_and_code_blocks() {
        let scratch = crate::testing::Scratch::created("cs-sent-files");
        std::fs::write(scratch.join("shot.png"), b"x").unwrap();
        std::fs::write(scratch.join("notes.txt"), b"x").unwrap();
        let files: links::Files = ["shot.png", "notes.txt"]
            .into_iter()
            .map(|n| (n.to_owned(), links::resolve(n, &scratch, &Default::default()).unwrap()))
            .collect();
        let raw = "see shot.png and `notes.txt` or [web](https://example.test) and gone.png
```
shot.png
```";
        let sent = Preview::sent(raw, &LIGHT, [235, 235, 235], 1.0, 600.0, 15.0, Some(&files)).unwrap();
        let named: Vec<_> = sent.local.iter().map(|(_, name)| name.as_str()).collect();
        assert_eq!(named, ["shot.png", "notes.txt"], "not the missing file, the web link or the fenced one");
        // An answer still links Markdown files only.
        let answer = Preview::new(raw, &LIGHT, 1.0, 600.0, 15.0, Some(&files));
        assert!(answer.local.is_empty());
    }

    #[test]
    fn a_previewed_file_cannot_supply_new_clickable_destinations() {
        let p = Preview::new("[other](private.md) [web](https://example.test)", &LIGHT, 1.0, 320.0, 14.0, None);
        assert!((0..320).all(|x| p.point(x as f32, 8.0).1.is_none()));
        assert!(!p.doc.spans.iter().any(|s| matches!(s.kind, SpanKind::Link(_))));
    }

    #[test]
    fn prose_paths_and_explicit_destinations_do_not_infer_links_from_labels_or_fences() {
        let raw = "[fake-label.md](https://example.test) [guide](docs/Field%20Guide.md#heading) \
                   `docs/Second Guide.md` or notes.md.\n\n```sh\ncat do-not-link.md\n```";
        assert_eq!(markdown_names(raw), ["docs/Second Guide.md", "notes.md", "docs/Field Guide.md"]);
    }

    #[test]
    fn untrusted_media_and_engine_jobs_become_inert() {
        let source = "![alt](C:/example/private.png)\n\n```mermaid\nA --> B\n```\n\nInline $x$.";
        let original = mdview_core::parse(source);
        assert!(original.blocks.iter().any(|b| matches!(b.kind, BlockKind::Diagram { .. })));
        assert!(original.spans.iter().any(|s| matches!(s.kind, SpanKind::Math { .. })));
        let doc = safe_document(source);
        assert!(!doc.images.is_empty());
        assert!(doc.images.iter().all(|i| i.src.len == 0 && i.dark_src.len == 0 && i.light_src.len == 0));
        assert!(!doc.blocks.iter().any(|b| matches!(b.kind, BlockKind::Diagram { .. } | BlockKind::Math { .. })));
        assert!(!doc.spans.iter().any(|s| matches!(s.kind, SpanKind::Math { .. })));
    }

    #[test]
    fn a_code_header_is_joined_to_the_box_in_the_boxs_own_colour() {
        for pal in [mdshared_ui::theme::DARK, mdshared_ui::theme::LIGHT] {
            assert_eq!(theme(&pal, 14.0).code_bg, code_ground(&pal));
        }
    }

    #[test]
    fn the_room_kept_for_code_headers_is_never_copied() {
        let raw = "Run this:\n\n```\ncargo test\n```\n\nThen this:\n```\ncargo fmt\n```";
        let p = Preview::with_code_headers(raw, &LIGHT, 1.0, 400.0, 16.0, None);
        let plain = Preview::new(raw, &LIGHT, 1.0, 400.0, 16.0, None);
        // Several blocks copy as their Markdown source, which has no header room in it.
        assert_eq!(p.copy_range(0..p.text().len()), raw);
        assert!(!p.copy_range(0..p.text().len()).contains(SPACER));
        // Inside one block it is the selected text, and the renderer's plain text has no header room either.
        assert!(!plain.text().contains(SPACER));
        let one = p.text().find("cargo test").unwrap();
        assert_eq!(p.copy_range(one..one + 10), "cargo test");
    }

    #[test]
    fn redesign_review_selection_keeps_a_literal_zero_width_line_in_code() {
        let raw = format!("```text\nfirst\n{SPACER}\nlast\n```");
        let header = Preview::with_code_headers(&raw, &LIGHT, 1.0, 400.0, 16.0, None);
        let copied = header.copy_range(0..header.text().len());
        assert!(copied.contains(&format!("first\n{SPACER}\nlast")), "{copied:?}");
        assert_eq!(copied.matches(SPACER).count(), 1);
    }

    #[test]
    fn redesign_review_indented_fences_keep_literal_code_and_the_following_header() {
        let raw = "  ```text\n~~~\nexample\n~~~\n```\n\n```sh\necho hi\n```\n";
        let plain = Preview::new(raw, &LIGHT, 1.0, 400.0, 16.0, None);
        let header = Preview::with_code_headers(raw, &LIGHT, 1.0, 400.0, 16.0, None);
        let blocks: Vec<_> = header.code_blocks().collect();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].code, plain.code_blocks().next().unwrap().code);
        assert!(blocks.iter().all(|block| block.room >= 28.0));
    }

    #[test]
    fn reading_code_header_positions_reuses_the_rows_measured_layout() {
        let p = Preview::with_code_headers("```sh\necho hi\n```", &LIGHT, 1.0, 400.0, 16.0, None);
        assert_eq!(p.code_blocks().next().unwrap().lang, "sh");
        assert!(
            !VISIBLE.with_borrow(|cache| cache.iter().any(|active| active.id == p.id)),
            "getting the header geometry should not load and lay out a second renderer"
        );
    }

    #[test]
    fn an_answers_fenced_blocks_get_room_for_a_header_and_say_their_language() {
        let raw =
            "Before:\n```rust\nfn a() {}\n```\nand\n\n~~~\nplain ``` inside\n~~~\n\n- item\n\n      indented code\n";
        let (spaced, _) = with_header_room(raw);
        assert_eq!(spaced.matches(SPACER).count(), 2, "one spacer per fenced block, none for a fence inside one");
        assert!(spaced.contains(&format!("Before:\n\n{SPACER}\n\n```rust\n")), "{spaced:?}");
        assert_eq!(with_header_room("no code here").0, "no code here");
        // An inline run of backticks does not open a fence.
        assert_eq!(with_header_room("```not a fence``` text").0, "```not a fence``` text");
        let p = Preview::with_code_headers(raw, &LIGHT, 1.0, 400.0, 16.0, None);
        let blocks: Vec<_> = p.code_blocks().collect();
        let fenced: Vec<_> = blocks.iter().filter(|b| b.room > 0.0).collect();
        assert_eq!(fenced.iter().map(|b| b.lang).collect::<Vec<_>>(), ["rust", ""]);
        assert!(fenced.iter().all(|b| b.room >= 28.0), "{:?}", fenced.iter().map(|b| b.room).collect::<Vec<_>>());
        assert_eq!(fenced[0].code.trim_end(), "fn a() {}");
        assert_eq!(fenced[1].code.trim_end(), "plain ``` inside");
        // A file's preview has no header room: its blocks are as the renderer draws them.
        let plain = Preview::new(raw, &LIGHT, 1.0, 400.0, 16.0, None);
        assert!(plain.code_blocks().all(|b| b.room == 0.0));
        assert!(plain.height() < p.height());
    }

    #[test]
    fn rust_and_shell_fences_rasterize_with_syntax_colors() {
        for raw in ["```rust\nfn demo() -> &str { \"night\" }\n```", "```sh\nif true; then echo \"night\"; fi\n```"] {
            let p = Preview::new(raw, &LIGHT, 1.0, 320.0, 14.0, None);
            assert!(matches!(p.doc.blocks[0].kind, BlockKind::CodeBlock { .. }));
            p.active(|a| {
                let frame = a.renderer.view_frame(&p.doc, &p.options, p.top, p.height());
                assert!(
                    frame.bitmap.pixels.as_chunks::<4>().0.iter().any(|px| {
                        let (lo, hi) = px[..3].iter().fold((255, 0), |(lo, hi), &v| (lo.min(v), hi.max(v)));
                        hi - lo > 35
                    }),
                    "{raw}"
                );
            });
        }
    }

    #[test]
    fn a_copy_ending_in_a_table_cell_keeps_its_whole_row_and_a_code_header_is_no_text() {
        let raw = "Intro\n\n| a | b |\n|---|---|\n| c | d |\n| e | f |\n\nOutro";
        let p = Preview::with_code_headers(raw, &LIGHT, 1.0, 400.0, 16.0, None);
        let text = p.text().to_owned();
        let from = text.find("Intro").unwrap();
        let to = text.find('c').unwrap() + 1;
        assert_eq!(p.copy_range(from..to), "Intro\n\n| a | b |\n|---|---|\n| c | d |");
        let to = text.find('a').unwrap() + 1;
        assert_eq!(p.copy_range(from..to), "Intro\n\n| a | b |\n|---|---|", "ending in the header keeps its row");
        let (a, b) = (text.find('a').unwrap(), text.find('b').unwrap() + 1);
        assert_eq!(p.copy_range(a..b), "| a | b |\n|---|---|", "two header cells are the row and its rule");
        let (c, d) = (text.find('c').unwrap(), text.find('d').unwrap() + 1);
        assert_eq!(p.copy_range(c..d), "| c | d |", "two cells of a body row are the row");
        // A drag that starts in the header room of a code block does not take what is before it.
        let raw = "Text\n\n```sh\necho hi\n```";
        let p = Preview::with_code_headers(raw, &LIGHT, 1.0, 400.0, 16.0, None);
        let at = p.text().find(SPACER).unwrap();
        let copied = p.copy_range(at..p.text().len());
        assert!(!copied.contains(SPACER) && !copied.contains("Text"), "{copied:?}");
    }
}
