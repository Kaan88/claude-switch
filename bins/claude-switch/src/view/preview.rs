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

/// A sent message renders as the answers do, every block kind and emphasis included (owner,
/// 2026-12-13), when nothing typed would be lost: check the parsed structure first (no HTML, no
/// picture, footnote or math, links only to the web), then check what the renderer would show
/// against the source ([`faithful`]).
fn renderable(raw: &str) -> Option<String> {
    let source = typed_lines(raw);
    let doc = safe_document(&source);
    let mut marked = false;
    for block in &doc.blocks {
        match block.kind {
            BlockKind::Paragraph { .. } => {}
            BlockKind::Plain
            | BlockKind::Heading { .. }
            | BlockKind::BlockQuote
            | BlockKind::Alert(_)
            | BlockKind::List { .. }
            | BlockKind::ListItem { .. }
            | BlockKind::CodeBlock { .. }
            | BlockKind::ThematicBreak
            | BlockKind::Table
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
    (marked && faithful(&source, &doc)).then_some(source)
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

/// Which characters of a line outside code may be Markdown's marks rather than text: a line that
/// is only a rule, a heading's underline or a table's delimiter row; the quote, list, task box and
/// heading marks at its start (and a heading's closing `#`s, a note's `[!NOTE]`); a table row's
/// pipes; and runs of `*`, `_` and `~` at a word's edge. A run is not a mark beside a `/` or `\`
/// (`src/**/foo`, `~/x`), between two letters or digits (`2*3*4`), or as the `__` of a name like
/// `__init__` or `pkg/__init__.py` (where `.py` follows): the renderer taking those would lose
/// what was typed, and the whole message then stays as typed.
fn line_marks(line: &[char], table_row: bool) -> Vec<bool> {
    let mut marks = vec![false; line.len()];
    let body = |c: &char| !c.is_whitespace();
    if line.iter().any(body) && line.iter().all(|c| c.is_whitespace() || "|:-=*_".contains(*c)) {
        return vec![true; line.len()];
    }
    let space = |at: usize| line.get(at).is_none_or(|c| c.is_whitespace());
    let mut at = 0;
    let mut quoted = false;
    let mut item = false;
    loop {
        while line.get(at).is_some_and(|c| c.is_whitespace()) {
            at += 1;
        }
        match line.get(at) {
            Some('>') => {
                marks[at] = true;
                quoted = true;
                at += 1;
            }
            Some('-' | '*' | '+') if space(at + 1) => {
                marks[at] = true;
                item = true;
                at += 1;
            }
            Some(c) if c.is_ascii_digit() => {
                let digits = line[at..].iter().take_while(|c| c.is_ascii_digit()).count();
                if digits > 9 || !matches!(line.get(at + digits), Some('.' | ')')) || !space(at + digits + 1) {
                    break;
                }
                marks[at..=at + digits].fill(true);
                item = true;
                at += digits + 1;
            }
            _ => break,
        }
    }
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
        return marks.iter().enumerate().map(|(i, m)| *m || i >= at).collect();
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
        // Underscores inside a word stay part of it (CommonMark intraword rules), so an opening
        // or closing `__` of a name like `__init__` or `__init_subclass__` belongs to the name.
        let is_dunder = |u_start: usize, u_end: usize| {
            if u_end - u_start < 2 {
                return false;
            }
            let word_char = |c: char| c.is_alphanumeric() || c == '_';
            let mut low = u_start;
            while low > at && word_char(line[low - 1]) {
                low -= 1;
            }
            let mut high = u_end;
            while high < line.len() && word_char(line[high]) {
                high += 1;
            }
            (low == u_start || high == u_end)
                && line[low..high].starts_with(&['_', '_'])
                && line[low..high].ends_with(&['_', '_'])
                && line[low..high].iter().any(|c| c.is_alphanumeric())
        };
        let dunder_edge = || {
            let lead_unders = line[start..i].iter().take_while(|&&c| c == '_').count();
            let trail_unders = line[start..i].iter().rev().take_while(|&&c| c == '_').count();
            (word(before) && is_dunder(start, start + lead_unders)) || (word(after) && is_dunder(i - trail_unders, i))
        };
        let mark = !path(before)
            && !path(after)
            && !(word(before) && word(after))
            && (opens(before) || ends(after, next))
            && !dunder_edge();
        if mark {
            marks[start..i].fill(true);
        }
    }
    marks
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

/// Marker, run length and info after up to three leading spaces.
fn fence_marker(line: &str) -> Option<(u8, usize, &str)> {
    fence_marker_at(line, 0, 0, 0)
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

/// Remove only a parsed code block's fences (and its enclosing quote/list prefixes on code lines),
/// and mark which characters left may be Markdown's marks ([`line_marks`]; none inside code). The
/// model doesn't distinguish indented code from fenced code, and stores only the first info word,
/// so check the actual opening line as the parser reads it.
fn without_fences(source: &str, doc: &Document) -> Option<(Vec<char>, Vec<bool>)> {
    let lines: Vec<&str> = source.split_inclusive('\n').collect();
    let mut blocks =
        doc.blocks.iter().enumerate().filter(|(_, b)| matches!(b.kind, BlockKind::CodeBlock { .. })).peekable();
    let rows: HashSet<u32> =
        doc.blocks.iter().filter(|b| matches!(b.kind, BlockKind::TableRow { .. })).map(|b| b.line).collect();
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
        marks.extend(line_marks(&chars, rows.contains(&line_no)));
        raw.extend(chars);
    }
    Some((raw, marks))
}

/// `raw` with every line end between two lines of a paragraph made a line break (two spaces
/// before it): Markdown joins the lines of a paragraph, and a message keeps the lines it was typed
/// in. Never inside code (a fenced block, an indented one) or a quote, whose text would then carry
/// the spaces into a copy.
fn typed_lines(raw: &str) -> String {
    let lines: Vec<&str> = raw.split('\n').collect();
    let mut out = String::with_capacity(raw.len() + 2 * lines.len());
    let mut fence = None;
    let mut paragraph = false;
    for (i, line) in lines.iter().enumerate() {
        let (text, cr) = line.strip_suffix('\r').map_or((*line, ""), |text| (text, "\r"));
        let start = text.trim_start_matches(' ');
        let indent = text.len() - start.len();
        let marker = fence_marker(text);
        let was_open = fence.is_some();
        fence = match (fence, marker) {
            (None, Some((c, n, _))) => Some((c, n)),
            (Some((c, n)), Some((closing, m, ""))) if c == closing && m >= n => None,
            (open, _) => open,
        };
        let code = was_open || fence.is_some() || marker.is_some();
        let blank = text.trim().is_empty();
        // An indented line starts a code block only where no paragraph runs on.
        let indented = !paragraph && (indent >= 4 || start.starts_with('\t'));
        paragraph = !code && !blank && !indented && !start.starts_with('>');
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
            "edit pkg/__init__.py and `x`",
            "**Fix** pkg/__init__.py",
            "- edit pkg/__init__.py",
            "# Rename __init__ to __main__",
            "/tmp/__pycache__/x `x`",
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
    fn dunder_names_with_intraword_underscores_stay_as_typed() {
        for raw in [
            "__init_subclass__",
            "Rename **it** __init_subclass__ now",
            "See __init_subclass__ and `code`",
            "**Fix** in pkg/__init_subclass__.py",
            "__a_b_c__",
            "__a__b__",
            "___init_subclass___",
            "*__init_subclass__*",
        ] {
            assert_eq!(shown(raw), None, "{raw:?}");
            assert!(Preview::sent(raw, &LIGHT, [235, 235, 235], 1.0, 600.0, 15.0, None).is_none(), "{raw:?}");
        }
        // Double-underscore emphasis across words, or a dunder in inline code, still renders cleanly.
        assert_eq!(shown("__two words__").as_deref(), Some("two words"));
        assert_eq!(shown("__snake_case words__").as_deref(), Some("snake_case words"));
        let coded = "Override `__init_subclass__` in **subclasses**";
        let preview = Preview::sent(coded, &LIGHT, [235, 235, 235], 1.0, 600.0, 15.0, None).unwrap();
        let at = preview.text().find("__init_subclass__").unwrap();
        assert_eq!(preview.copy_range(at..at + "__init_subclass__".len()), "__init_subclass__");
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
    fn a_long_table_is_checked_in_linear_time() {
        use std::time::{Duration, Instant};
        let table = |n: usize| {
            let mut raw = String::from("|a|\n|-|\n");
            for _ in 0..n {
                raw.push_str("|x|\n");
            }
            let source = typed_lines(&raw);
            let doc = safe_document(&source);
            (raw, source, doc)
        };
        let (small_raw, small_src, small_doc) = table(1_000);
        let (big_raw, big_src, big_doc) = table(16_000);
        assert!(small_raw.len() < big_raw.len() && big_raw.len() <= MAX_SENT, "within the real sent-message limit");
        // Same total rows (16 × 1k vs 1 × 16k): linear work stays ~1×; quadratic row rescans grow ~16×.
        let t0 = Instant::now();
        for _ in 0..16 {
            assert!(without_fences(&small_src, &small_doc).is_some());
        }
        let small = t0.elapsed();
        let t1 = Instant::now();
        let (_, marks) = without_fences(&big_src, &big_doc).unwrap();
        let big = t1.elapsed();
        assert!(faithful(&big_src, &big_doc));
        assert!(marks.iter().filter(|&&m| m).count() >= 32_000);
        assert!(
            big < small.max(Duration::from_millis(5)) * 5 && big < Duration::from_secs(1),
            "16k rows took {big:?} vs 16x1k {small:?}"
        );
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
