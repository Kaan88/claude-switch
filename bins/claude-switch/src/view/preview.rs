//! The same headless renderer as the toolkit's mdshared-md-preview, embedded without its editor
//! scroll protocol.
//! The renderer comes from the same toolkit revision as the window; only pixels and coordinates
//! cross between them.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use mdshared_md_core::model::{BlockKind, Document, SpanKind};
use mdshared_md_preview::wire::MAX_SIDE;
use mdshared_md_render::{DARK, DocumentRenderer, Hit, LIGHT, Options, Theme};
use mdshared_ui::gfx::{Painter, Rect};
use mdshared_ui::theme::Palette;

use super::links;

pub(super) mod tags;

#[derive(Clone, Copy)]
enum Mode<'a> {
    Normal,
    Sent,
    /// An OpenCode reply as written, and its decision about Magic Context tags.
    OpenCode(&'a str, &'a tags::Slot),
}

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
    let doc = mdshared_md_core::parse(raw);
    let mut blocks = doc
        .blocks
        .iter()
        .filter(|b| b.parent == mdshared_md_core::model::NONE && matches!(b.kind, BlockKind::CodeBlock { .. }))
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
    /// For an OpenCode reply that hides Magic Context tags: what it hides, decided once for the
    /// drawing and every copy ([`tags::Slot`]).
    tags: Option<Rc<tags::Hidden>>,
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

/// What hiding Magic Context tags takes from an OpenCode reply, read as the conversation draws it
/// (with header room). Kept in the reply's [`tags::Slot`].
fn reply_decision(raw: &str, streaming: bool) -> Option<tags::Hidden> {
    let (spaced, _) = with_header_room(raw);
    tags::decide(&safe_document(&spaced), &spaced, streaming)
}

fn safe_document(raw: &str) -> Document {
    let mut doc = mdshared_md_core::parse(raw);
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
    let doc = mdshared_md_core::parse(raw);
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

/// The most cells (rows times widest row) a sent message's table may have to be rendered. Layout
/// is synchronous on the window thread (the older viewer renderer scanned every cell for each row
/// separator, quadratic in cell count); capping rows at 500 and cells at 4,000 keeps it fast, and
/// larger tables stay as typed.
const MAX_TABLE_CELLS: usize = 4_000;

/// The widest row the pinned renderer draws: it stops at column 200 (`MAX_COLUMNS` in
/// `mdshared-md-render`'s `layout/table.rs`, private there), so a wider row would lose cells.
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

#[cfg(test)]
thread_local! {
    /// How many blocks [`validate_structure`] looked at on this thread, for the test that its
    /// work grows with the message, not with its square.
    static VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Counts a block [`validate_structure`] looks at (tests only).
#[inline]
fn visited() {
    #[cfg(test)]
    VISITS.with(|v| v.set(v.get() + 1));
}

/// Whether `doc` uses only block and span kinds a sent bubble renders safely and completely
/// (no HTML, picture, footnote, math, non-web link, table past the renderer's caps, list item or
/// heading without text, or empty quote).
fn validate_structure(doc: &Document) -> bool {
    for (index, block) in doc.blocks.iter().enumerate() {
        visited();
        // A list item or heading with no text, or a quote with nothing in it, draws only its mark
        // (a number, a bullet, a bar) or nothing, and the bubble is measured by what it holds:
        // "3." sent alone showed a "3" cut off at the foot of a bubble as wide as the column, "#"
        // an empty one (owner, 2026-12-17). Such a message is shown as typed.
        let bare = match block.kind {
            BlockKind::ListItem { .. } | BlockKind::Heading { .. } => {
                doc.text.get(block.text.start as usize..block.text.end as usize).is_none_or(|t| t.trim().is_empty())
            }
            BlockKind::BlockQuote | BlockKind::Alert(_) => {
                doc.children(index as u32).inspect(|_| visited()).next().is_none()
            }
            _ => false,
        };
        if bare {
            return false;
        }
        match block.kind {
            BlockKind::Paragraph { .. }
            | BlockKind::Plain
            | BlockKind::Heading { .. }
            | BlockKind::BlockQuote
            | BlockKind::Alert(_)
            | BlockKind::List { .. }
            | BlockKind::ListItem { .. }
            | BlockKind::CodeBlock { .. }
            | BlockKind::ThematicBreak
            | BlockKind::TableRow { .. }
            | BlockKind::TableCell { .. } => {}
            BlockKind::Table => {
                if !table_fits(doc, index as u32) {
                    return false;
                }
            }
            _ => return false,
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
                    return false;
                }
            }
            _ => return false,
        }
    }
    true
}

/// Whether `doc` carries any Markdown structure beyond plain paragraphs.
fn has_markdown(doc: &Document) -> bool {
    !doc.spans.is_empty() || doc.blocks.iter().any(|b| !matches!(b.kind, BlockKind::Paragraph { .. }))
}

/// Insert `\` before each sorted byte offset in `at` so the parser keeps those delimiters literal.
fn escape_at_bytes(source: &str, at: &[usize]) -> String {
    let mut out = String::with_capacity(source.len() + at.len());
    let mut prev = 0;
    for &byte in at {
        out.push_str(&source[prev..byte]);
        out.push('\\');
        prev = byte;
    }
    out.push_str(&source[prev..]);
    out
}

/// A sent message renders as the answers do, every block kind and emphasis included (owner,
/// 2026-12-13), when nothing typed would be lost: parse the message first, verify its structure
/// (no HTML, picture, footnote, math, non-web link or oversized table), align the parsed document
/// against the source ([`align_and_dunders`]) to locate any single-word `__name__` emphasis spans,
/// and turn only those spans back into literal text while rendering the rest as Markdown.
fn renderable(raw: &str) -> Option<String> {
    let source = typed_lines(raw);
    let doc = safe_document(&source);
    if !validate_structure(&doc) {
        return None;
    }
    let escape_bytes = align_and_dunders(&source, &doc)?;
    if escape_bytes.is_empty() {
        return has_markdown(&doc).then_some(source);
    }
    let escaped = escape_at_bytes(&source, &escape_bytes);
    let doc = safe_document(&escaped);
    if !validate_structure(&doc) || !has_markdown(&doc) {
        return None;
    }
    // Re-verify against the unescaped source: every restored `__name__` now matches `source`
    // character-for-character and no single-word `__name__` emphasis spans remain.
    faithful(&source, &doc).then_some(escaped)
}

/// The same web addresses that `build` makes actionable.
fn web_address(dest: &str) -> bool {
    links::url(dest)
}

/// Classification of a character in [`line_marks`]: block-level Markdown syntax (`>`, list bullets,
/// task boxes, alerts, `#`, rules, underlines, table delimiters/pipes) vs inline emphasis runs.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mark {
    None,
    Block,
    Emphasis,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct AlignWork {
    steps: usize,
    link_target_steps: usize,
    stack_visits: usize,
    delim_inspections: usize,
}

/// Whether `doc` matches `source` without losing typed text (and with no un-restored single-word
/// `__name__` emphasis spans remaining).
fn faithful(source: &str, doc: &Document) -> bool {
    align_and_dunders(source, doc).is_some_and(|escape| escape.is_empty())
}

/// Read `source` (without code fences) and `doc.text` in lockstep, matching every parsed `Strong`
/// and `Emphasis` span to its exact opening and closing delimiters in `source`. Returns `None` if
/// any non-mark character would be lost or changed; otherwise returns the sorted byte offsets in
/// `source` of the `_` delimiters of any single-word `__name__` spans to turn back into literal
/// text. Code, links and URLs produce no emphasis spans and are untouched by construction.
fn align_and_dunders(source: &str, doc: &Document) -> Option<Vec<usize>> {
    align_and_dunders_inner(source, doc).map(|(escape, _)| escape)
}

#[cfg(test)]
fn align_and_dunders_work(source: &str, doc: &Document) -> Option<(Vec<usize>, AlignWork)> {
    align_and_dunders_inner(source, doc)
}

#[cfg(not(test))]
fn align_and_dunders_inner(source: &str, doc: &Document) -> Option<(Vec<usize>, ())> {
    let (mut steps, mut link_steps, mut stack_visits, mut delim_inspections) = (0usize, 0usize, 0usize, 0usize);
    align_and_dunders_core(source, doc, &mut steps, &mut link_steps, &mut stack_visits, &mut delim_inspections)
        .map(|escape| (escape, ()))
}

#[cfg(test)]
fn align_and_dunders_inner(source: &str, doc: &Document) -> Option<(Vec<usize>, AlignWork)> {
    let mut work = AlignWork::default();
    align_and_dunders_core(
        source,
        doc,
        &mut work.steps,
        &mut work.link_target_steps,
        &mut work.stack_visits,
        &mut work.delim_inspections,
    )
    .map(|escape| (escape, work))
}

fn align_and_dunders_core(
    source: &str,
    doc: &Document,
    steps: &mut usize,
    link_steps: &mut usize,
    stack_visits: &mut usize,
    delim_inspections: &mut usize,
) -> Option<Vec<usize>> {
    let Stripped { raw, bytes: raw_bytes, marks, .. } = without_fences_inner(source, doc)?;
    let (shown, shown_bytes): (Vec<char>, Vec<usize>) = doc.text.char_indices().map(|(b, c)| (c, b)).unzip();
    let emph_spans: Vec<usize> = doc
        .spans
        .iter()
        .enumerate()
        .filter(|(_, s)| matches!(s.kind, SpanKind::Emphasis | SpanKind::Strong) && s.start < s.end)
        .map(|(idx, _)| idx)
        .collect();

    struct OpenEmph {
        span_idx: usize,
        end: usize,
        delim: char,
        width: usize,
        open_start: usize,
        open_ok: bool,
    }
    struct MatchedEmph {
        start: usize,
        end: usize,
        delim: char,
        width: usize,
        open_raw: Range<usize>,
        close_raw: Range<usize>,
        marks_ok: bool,
    }

    let mut open_stack: Vec<OpenEmph> = Vec::new();
    let mut active_strong = 0usize;
    let mut rejected_nested_open_end = 0usize;
    let (mut nested_word_end, mut nested_trail_end) = (0usize, 0usize);
    let mut matched: Vec<MatchedEmph> = Vec::new();
    let mut nested_ranges: Vec<Range<usize>> = Vec::new();
    let (mut i, mut j, mut next_emph) = (0usize, 0usize, 0usize);

    while i < raw.len() || j < shown.len() || !open_stack.is_empty() {
        let cur_byte = shown_bytes.get(j).copied().unwrap_or(doc.text.len());
        // 1. Close open emphasis/strong spans ending at `cur_byte` (LIFO: innermost first).
        if !open_stack.is_empty() {
            *stack_visits += 1;
        }
        if let Some(top) = open_stack.pop_if(|s| s.end == cur_byte) {
            if top.width == 2 {
                active_strong -= 1;
            }
            // Skip closing marks of inner non-emphasis spans (`Code`, `Link`, `Strike`).
            while let Some(&c) = raw.get(i) {
                let next = match c {
                    _ if c.is_whitespace() => Some(i + 1),
                    '`' => Some(i + 1),
                    ']' if raw.get(i + 1) == Some(&'(') => link_target(&raw, i + 1, link_steps),
                    ']' => Some(i + 1),
                    _ if marks[i] == Mark::Block || (marks[i] == Mark::Emphasis && c == '~') => Some(i + 1),
                    _ => None,
                };
                match next {
                    Some(n) => {
                        i = n;
                        *steps += 1;
                    }
                    None => break,
                }
            }
            *delim_inspections += top.width;
            if raw.get(i..i + top.width).is_some_and(|s| s.iter().all(|&c| c == top.delim)) {
                let close_ok = marks[i..i + top.width].iter().all(|&m| m == Mark::Emphasis);
                let span = doc.spans[top.span_idx];
                matched.push(MatchedEmph {
                    start: span.start as usize,
                    end: span.end as usize,
                    delim: top.delim,
                    width: top.width,
                    open_raw: top.open_start..top.open_start + top.width,
                    close_raw: i..i + top.width,
                    marks_ok: top.open_ok && close_ok,
                });
                i += top.width;
                *steps += 1;
                continue;
            }
            return None;
        }
        // 2. Open emphasis/strong spans starting at `cur_byte` (preorder: outermost first).
        if let Some(&span_idx) = emph_spans.get(next_emph)
            && doc.spans[span_idx].start as usize == cur_byte
        {
            next_emph += 1;
            // Skip block marks (`>`, `*`, `#`, `***`, `|`) and non-emphasis inline openers (`[`, `` ` ``, `~~`).
            while let Some(&c) = raw.get(i) {
                let next = match c {
                    _ if c.is_whitespace() => Some(i + 1),
                    '`' | '[' => Some(i + 1),
                    ']' if raw.get(i + 1) == Some(&'(') => link_target(&raw, i + 1, link_steps),
                    ']' => Some(i + 1),
                    _ if marks[i] == Mark::Block || (marks[i] == Mark::Emphasis && c == '~') => Some(i + 1),
                    _ => None,
                };
                match next {
                    Some(n) => {
                        i = n;
                        *steps += 1;
                    }
                    None => break,
                }
            }
            let width = if doc.spans[span_idx].kind == SpanKind::Strong { 2 } else { 1 };
            *delim_inspections += width;
            let &delim = raw.get(i).filter(|&&c| matches!(c, '*' | '_'))?;
            if !raw.get(i..i + width).is_some_and(|s| s.iter().all(|&c| c == delim)) {
                return None;
            }
            let open_ok = marks[i..i + width].iter().all(|&m| m == Mark::Emphasis);
            open_stack.push(OpenEmph {
                span_idx,
                end: doc.spans[span_idx].end as usize,
                delim,
                width,
                open_start: i,
                open_ok,
            });
            *stack_visits += 1;
            if width == 2 {
                active_strong += 1;
            }
            i += width;
            *steps += 1;
            continue;
        }
        // 3. Nested `Strong` inside an already-open `Strong` is flattened by `mdshared-md-core`
        // (`parse/inline.rs`, `open_strong`), leaving no inner `Span` for `**__init__**` or
        // `__one __init__ two__`.
        // Wait out synthetic whitespace in `shown` before testing the opener. Every suffix of a
        // rejected opener leads to the same word while `j` is here, so skip rechecking that run.
        if active_strong > 0
            && i >= rejected_nested_open_end
            && raw.get(i..i + 2) == Some(&['_', '_'])
            && shown.get(j).is_some_and(|c| *c != '_' && !c.is_whitespace())
            && !i.checked_sub(1).is_some_and(|p| raw[p].is_alphanumeric())
        {
            let lead = raw[i..]
                .iter()
                .take_while(|&&c| {
                    *delim_inspections += 1;
                    c == '_'
                })
                .count();
            let word_start = i + lead;
            rejected_nested_open_end = word_start;
            // Another opener within the same word can reuse its end and trailing underscores.
            if word_start >= nested_trail_end {
                nested_word_end = word_start;
                nested_trail_end = word_start;
                while let Some(&c) = raw.get(nested_trail_end) {
                    *delim_inspections += 1;
                    if c.is_alphanumeric() {
                        nested_word_end = nested_trail_end + 1;
                    } else if c != '_' {
                        break;
                    }
                    nested_trail_end += 1;
                }
            }
            let inner = &raw[word_start..nested_word_end];
            if nested_trail_end - nested_word_end >= 2
                && !inner.is_empty()
                && shown.get(j..j + inner.len()).is_some_and(|text| {
                    text.iter().zip(inner).all(|(a, b)| {
                        *delim_inspections += 1;
                        a == b
                    })
                })
            {
                nested_ranges.push(i..word_start);
                nested_ranges.push(nested_word_end..nested_trail_end);
                *steps += nested_trail_end - i;
                i = nested_trail_end;
                j += inner.len();
                continue;
            }
        }
        // 4. Normal character matching.
        if i < raw.len() && j < shown.len() && raw[i] == shown[j] {
            (i, j) = (i + 1, j + 1);
            *steps += 1;
            continue;
        }
        if raw.get(i).is_some_and(|c| c.is_whitespace()) {
            i += 1;
            *steps += 1;
            continue;
        }
        // Advance past synthetic block/cell whitespace in `doc.text` before skipping marks in `raw`
        // so emphasis openers on the next cell (`| **a** | **b** |`) stay aligned with their span.
        if shown.get(j).is_some_and(|c| c.is_whitespace()) {
            j += 1;
            *steps += 1;
            continue;
        }
        if let Some(&c) = raw.get(i) {
            let skip = match c {
                '`' | '[' => Some(i + 1),
                ']' if raw.get(i + 1) == Some(&'(') => link_target(&raw, i + 1, link_steps),
                ']' => Some(i + 1),
                _ if marks[i] != Mark::None => Some(i + 1),
                _ => None,
            };
            if let Some(next) = skip {
                i = next;
                *steps += 1;
                continue;
            }
        }
        return None;
    }

    // Decide which matched spans are single-word `__name__` runs to restore to literal text by
    // checking the original source characters between the matched delimiters (so `__*x*__` stays
    // bold italic while `__init__`, `__init_subclass__`, `__bold__` and `___x___` stay literal).
    let is_plain_ident = |m: &MatchedEmph| {
        let between = &raw[m.open_raw.end..m.close_raw.start];
        !between.is_empty()
            && between.iter().all(|c| c.is_alphanumeric() || *c == '_')
            && between.iter().any(|c| c.is_alphanumeric())
    };
    let mut restore = vec![false; matched.len()];
    // For each restored single-word `(start, end)` range, track the contiguous `_` delimiter bounds
    // `(open_lo, open_hi, close_lo, close_hi)` so `___x___` also restores its touching `_` Emph.
    let mut restored_bounds: HashMap<(usize, usize), (usize, usize, usize, usize)> = HashMap::new();
    for (idx, m) in matched.iter().enumerate() {
        if m.delim == '_' && m.width == 2 && is_plain_ident(m) {
            restore[idx] = true;
            restored_bounds
                .entry((m.start, m.end))
                .and_modify(|(ol, oh, cl, ch)| {
                    *ol = (*ol).min(m.open_raw.start);
                    *oh = (*oh).max(m.open_raw.end);
                    *cl = (*cl).min(m.close_raw.start);
                    *ch = (*ch).max(m.close_raw.end);
                })
                .or_insert((m.open_raw.start, m.open_raw.end, m.close_raw.start, m.close_raw.end));
        }
    }
    if !restored_bounds.is_empty() {
        for (idx, m) in matched.iter().enumerate() {
            if !restore[idx]
                && m.delim == '_'
                && let Some(&(ol, oh, cl, ch)) = restored_bounds.get(&(m.start, m.end))
                && (m.open_raw.end == ol || m.open_raw.start == oh)
                && (m.close_raw.start == ch || m.close_raw.end == cl)
                && is_plain_ident(m)
            {
                restore[idx] = true;
            }
        }
    }
    // Every kept emphasis/strong span must have valid emphasis marks (paths/globs stay plain).
    for (idx, m) in matched.iter().enumerate() {
        if !restore[idx] && !m.marks_ok {
            return None;
        }
    }
    // Collect escape byte offsets in source order without sorting.
    let mut escape_bytes = Vec::new();
    if !nested_ranges.is_empty() || !restored_bounds.is_empty() {
        let mut escape_raw = vec![false; raw.len()];
        for range in nested_ranges {
            escape_raw[range].fill(true);
        }
        for (idx, m) in matched.iter().enumerate() {
            if restore[idx] {
                escape_raw[m.open_raw.clone()].fill(true);
                escape_raw[m.close_raw.clone()].fill(true);
            }
        }
        for (r, &esc) in escape_raw.iter().enumerate() {
            if esc {
                escape_bytes.push(raw_bytes[r]);
            }
        }
    }
    Some(escape_bytes)
}

/// The end of a link's `(target)` that starts at `open`, when it is a web address.
fn link_target(raw: &[char], open: usize, steps: &mut usize) -> Option<usize> {
    let mut depth = 0;
    for (k, &c) in raw.iter().enumerate().skip(open) {
        *steps += 1;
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
/// list, task box and heading marks at its start (allowing up to three leading spaces before `#`,
/// plus a heading's closing `#`s and a note's `[!NOTE]`); a line that (after container prefixes)
/// is only a rule, a heading's underline or a table's delimiter row; a table row's pipes; and runs
/// of `*`, `_` and `~` at a word's edge. A run is not a mark beside a `/` or `\` (`src/**/foo`,
/// `~/x`) or between two letters or digits (`2*3*4`).
fn line_marks(raw_line: &str, line: &[char], table_row: bool) -> Vec<Mark> {
    let mut marks = vec![Mark::None; line.len()];
    let (prefix_bytes, quoted, item) = strip_line_prefixes(raw_line);
    let mut at = raw_line[..prefix_bytes].chars().count();
    marks[..at].fill(Mark::Block);
    let body = |c: &char| !c.is_whitespace();
    if line[at..].iter().any(body) && line[at..].iter().all(|c| c.is_whitespace() || "|:-=*_".contains(*c)) {
        marks[at..].fill(Mark::Block);
        return marks;
    }
    let space = |at: usize| line.get(at).is_none_or(|c| c.is_whitespace());
    let rest: String = line[at..].iter().collect();
    let rest = rest.trim_end();
    if item && ["[ ]", "[x]", "[X]"].iter().any(|b| rest.starts_with(b)) && space(at + 3) {
        marks[at..at + 3].fill(Mark::Block);
        at += 3;
    } else if quoted
        && let Some(kind) = rest.strip_prefix("[!").and_then(|r| r.strip_suffix(']'))
        && !kind.is_empty()
        && kind.chars().all(|c| c.is_ascii_alphabetic())
    {
        marks[at..].fill(Mark::Block);
        return marks;
    }
    // CommonMark allows up to three leading spaces before an ATX heading's `#`s.
    let heading_indent = line[at..].iter().take_while(|&&c| c == ' ').count();
    if heading_indent <= 3 {
        let h_start = at + heading_indent;
        let hashes = line[h_start..].iter().take_while(|&&c| c == '#').count();
        if (1..=6).contains(&hashes) && space(h_start + hashes) {
            at = h_start;
            marks[at..at + hashes].fill(Mark::Block);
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
                marks[close..end].fill(Mark::Block);
            }
        }
    }
    if table_row {
        for (i, c) in line.iter().enumerate().skip(at) {
            if *c == '|' {
                marks[i] = Mark::Block;
            }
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
    // In a parsed table row, cell-boundary pipes (`|`) act as word edges.
    let cell_char = |idx: usize| line.get(idx).copied().filter(|&c| !(table_row && c == '|'));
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
        let before = start.checked_sub(1).filter(|&b| b >= at).and_then(cell_char);
        let after = cell_char(i);
        let next = if after.is_some() { cell_char(i + 1) } else { None };
        let mark =
            !path(before) && !path(after) && !(word(before) && word(after)) && (opens(before) || ends(after, next));
        if mark {
            marks[start..i].fill(Mark::Emphasis);
        }
    }
    marks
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
    while parent != mdshared_md_core::model::NONE {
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

struct Stripped {
    raw: Vec<char>,
    bytes: Vec<usize>,
    marks: Vec<Mark>,
    #[cfg(test)]
    rows: TableRows,
}

/// Remove only a parsed code block's fences (and its enclosing quote/list prefixes on code lines),
/// recording each surviving char's byte offset in `source` and its [`Mark`] class (none inside
/// code). The model doesn't distinguish indented code from fenced code, and stores only the first
/// info word, so check the actual opening line as the parser reads it.
#[cfg(test)]
fn without_fences_work(source: &str, doc: &Document) -> Option<(Vec<char>, Vec<Mark>, TableRowWork)> {
    without_fences_inner(source, doc)
        .map(|s| (s.raw, s.marks, TableRowWork { block_visits: s.rows.block_visits, lookups: s.rows.lookups.get() }))
}

fn without_fences_inner(source: &str, doc: &Document) -> Option<Stripped> {
    let lines: Vec<&str> = source.split_inclusive('\n').collect();
    let mut blocks =
        doc.blocks.iter().enumerate().filter(|(_, b)| matches!(b.kind, BlockKind::CodeBlock { .. })).peekable();
    let rows = TableRows::new(doc);
    let mut fence: Option<(u8, usize, Vec<CodeContainer>)> = None;
    let (mut raw, mut raw_bytes, mut marks) = (Vec::new(), Vec::new(), Vec::new());
    let mut line_byte = 0usize;
    for (i, &line) in lines.iter().enumerate() {
        let base = line_byte;
        line_byte += line.len();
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
                    for (off, ch) in line[pos..].char_indices() {
                        raw.push(ch);
                        raw_bytes.push(base + pos + off);
                    }
                    marks.resize(raw.len(), Mark::None);
                }
                continue;
            }
            // The enclosing quote or list item ended before a closing fence; this line is outside.
            fence = None;
        }
        let mut chars = Vec::new();
        for (off, ch) in line.char_indices() {
            chars.push(ch);
            raw_bytes.push(base + off);
        }
        marks.extend(line_marks(line, &chars, rows.contains(line_no)));
        raw.extend(chars);
    }
    Some(Stripped {
        raw,
        bytes: raw_bytes,
        marks,
        #[cfg(test)]
        rows,
    })
}

/// Which 0-based lines of `raw` end with a parsed prose soft break (inside a `Paragraph` or
/// `Plain` block outside blockquotes/alerts, and never inside a code block or inline code span).
/// Only those line ends get two trailing spaces in [`typed_lines`], keeping fenced/indented code
/// blocks and multiline inline code spans untouched.
fn prose_break_lines(raw: &str) -> Vec<bool> {
    let line_count = raw.split('\n').count();
    let mut breaks = vec![false; line_count];
    if line_count <= 1 {
        return breaks;
    }
    let doc = mdshared_md_core::parse(raw);
    let mut in_quote = vec![false; doc.blocks.len()];
    for (idx, b) in doc.blocks.iter().enumerate() {
        in_quote[idx] = matches!(b.kind, BlockKind::BlockQuote | BlockKind::Alert(_))
            || (b.parent != mdshared_md_core::model::NONE && in_quote[b.parent as usize]);
    }
    let mut mark_idx = 0usize;
    for (idx, b) in doc.blocks.iter().enumerate() {
        if !matches!(b.kind, BlockKind::Paragraph { .. } | BlockKind::Plain) || in_quote[idx] {
            continue;
        }
        let (start, end) = (b.text.start, b.text.end);
        while mark_idx < doc.marks.len() && doc.marks[mark_idx].text < start {
            mark_idx += 1;
        }
        let spans = &doc.spans[b.spans.usize()];
        let mut span_idx = 0usize;
        let mut prev_line: Option<u32> = None;
        while mark_idx < doc.marks.len() && doc.marks[mark_idx].text < end {
            let m = doc.marks[mark_idx];
            mark_idx += 1;
            if let Some(prev) = prev_line
                && m.line > prev
                && m.text > start
                && doc.text.as_bytes()[m.text as usize - 1] == b' '
            {
                let space_pos = m.text - 1;
                while span_idx < spans.len()
                    && (!matches!(spans[span_idx].kind, SpanKind::Code | SpanKind::Math { .. })
                        || spans[span_idx].end <= space_pos)
                {
                    span_idx += 1;
                }
                let in_code_span = spans.get(span_idx).is_some_and(|s| s.start <= space_pos && space_pos < s.end);
                if !in_code_span && let Some(slot) = m.line.checked_sub(2).and_then(|i| breaks.get_mut(i as usize)) {
                    *slot = true;
                }
            }
            prev_line = Some(prev_line.map_or(m.line, |p| p.max(m.line)));
        }
    }
    breaks
}

/// `raw` with every parsed prose line break inside a paragraph made a hard break (two spaces
/// before it): Markdown joins the lines of a paragraph, and a message keeps the lines it was typed
/// in. Never inside a code block (fenced or indented, including inside lists or quotes), an inline
/// code span, or a quote, whose text would then carry the extra spaces into a copy.
fn typed_lines(raw: &str) -> String {
    let breaks = prose_break_lines(raw);
    let lines: Vec<&str> = raw.split('\n').collect();
    let mut out = String::with_capacity(raw.len() + 2 * lines.len());
    for (i, line) in lines.iter().enumerate() {
        let (text, cr) = line.strip_suffix('\r').map_or((*line, ""), |text| (text, "\r"));
        out.push_str(text);
        if breaks.get(i).copied().unwrap_or(false) && !text.ends_with("  ") {
            out.push_str("  ");
        }
        out.push_str(cr);
        if i + 1 < lines.len() {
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

fn widest(doc: &Document, options: &Options, lines: &[mdshared_md_render::Rect]) -> f32 {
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
        Self::build(raw, theme(pal, size), scale, width, files, &[], Mode::Normal)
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
        let wide = Self::build(&spaced, theme, scale, width, files, &inserted, Mode::Sent);
        let used = wide.widest.min(width);
        if used >= width {
            return Some(wide);
        }
        // A quote's or a table's box reaches past its text: when the lines wrap at their own
        // width, give it that room, else the whole width.
        for used in [used, used + QUOTE_ROOM] {
            let fit = Self::build(&spaced, theme, scale, used.min(width), files, &inserted, Mode::Sent);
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
        opencode: Option<&tags::Slot>,
    ) -> Self {
        let (spaced, inserted) = with_header_room(raw);
        Self::build(
            &spaced,
            theme(pal, size),
            scale,
            width,
            files,
            &inserted,
            opencode.map_or(Mode::Normal, |slot| Mode::OpenCode(raw, slot)),
        )
    }

    /// The [`Preview::text`] that [`Preview::with_code_headers`] has for `raw`, without laying it out.
    pub fn text_of(raw: &str) -> String {
        safe_document(&with_header_room(raw).0).text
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
        mode: Mode<'_>,
    ) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let mut doc = safe_document(raw);
        let sent = matches!(mode, Mode::Sent);
        // Which tags are hidden is decided once, from this reading of the reply, and kept apart
        // from the layout: the drawing, Copy and a selection across blocks leave out the same ones.
        let tags = match mode {
            Mode::OpenCode(reply, slot) => slot.get(reply, || tags::decide(&doc, raw, slot.streaming)),
            _ => None,
        };
        if let Some(tags) = &tags {
            tags.hide(&mut doc);
        }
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
            tags,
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

    /// The lines of the Markdown a copy has: number, text and line break. Without the room kept
    /// for code headers, and for an OpenCode reply without the tags its drawing hides.
    fn copy_lines(&self) -> Box<dyn Iterator<Item = (u32, &str, &str)> + '_> {
        let lines: Box<dyn Iterator<Item = (u32, &str, &str)>> = match &self.tags {
            Some(tags) => Box::new(tags.copy_lines(&self.source)),
            None => Box::new(self.source.split_inclusive('\n').enumerate().map(|(i, line)| {
                let body = line.trim_end_matches(['\n', '\r']);
                (i as u32 + 1, body, &line[body.len()..])
            })),
        };
        Box::new(lines.filter(|&(n, ..)| !self.spacer(n)))
    }

    /// The lines kept for a code header: no copy has them.
    fn spacer(&self, n: u32) -> bool {
        self.inserted.iter().any(|s| n + 1 >= *s && n <= s + 1)
    }

    /// What Copy gives for a whole OpenCode reply that hides tags: the reply as written without
    /// them, from the same decision as the drawing. `None` when it hides none.
    pub(super) fn copy_all(&self) -> Option<String> {
        self.tags.as_ref()?;
        Some(self.copy_lines().flat_map(|(_, body, eol)| [body, eol]).collect())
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
        let mut lines: Vec<&str> =
            self.copy_lines().filter(|&(n, ..)| n >= from && n <= to).map(|(_, body, _)| body).collect();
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
        assert_eq!(typed_lines("a\n```\nx\ny\n```\nb"), "a\n```\nx\ny\n```\nb");
        assert_eq!(typed_lines("a\nb\n```\nx\ny\n```\nc\nd"), "a  \nb\n```\nx\ny\n```\nc  \nd");
        assert_eq!(typed_lines("~~~~\nx\n```\ny\n~~~~\nz\nw"), "~~~~\nx\n```\ny\n~~~~\nz  \nw");
        assert_eq!(typed_lines("kept  \nas is"), "kept  \nas is");
        // Not in an indented code block (after a blank line), a multiline code span, nor a quote.
        assert_eq!(
            typed_lines("text\n\n    let a = 1;\n    let b = 2;\nnext\nline"),
            "text\n\n    let a = 1;\n    let b = 2;\nnext  \nline"
        );
        assert_eq!(typed_lines("\tone\n\ttwo"), "\tone\n\ttwo");
        assert_eq!(typed_lines("> ```\n> x\n> y\n> ```"), "> ```\n> x\n> y\n> ```");
        assert_eq!(typed_lines("a\n    still the paragraph"), "a  \n    still the paragraph");
        assert_eq!(typed_lines("- ~~~sh\n  echo one\n  echo two\n  ~~~"), "- ~~~sh\n  echo one\n  echo two\n  ~~~");
        assert_eq!(typed_lines("`a\nb`"), "`a\nb`");
        assert_eq!(typed_lines("check `a\nb` now\nnext"), "check `a\nb` now  \nnext");
    }

    /// The check for empty quotes looks at each quote's own first child only: the blocks a
    /// message of many quotes is checked by grow with the message, not with its square (review of
    /// 0d469a1f: a scan of every block per quote made 10,000 quotes 100 million steps).
    #[test]
    fn a_message_of_many_quotes_is_checked_in_linear_work() {
        let visits = |quotes: usize| {
            let doc = safe_document(&">x\n\n".repeat(quotes));
            VISITS.with(|v| v.set(0));
            assert!(validate_structure(&doc));
            (VISITS.with(std::cell::Cell::get), doc.blocks.len())
        };
        for quotes in [1, 10, 1_000, 10_000] {
            let (seen, blocks) = visits(quotes);
            assert!(blocks >= 2 * quotes, "{quotes} quotes: {blocks} blocks");
            assert!(seen <= blocks + quotes, "{quotes} quotes: {seen} blocks looked at for {blocks}");
        }
    }

    /// The rows the list numbers of `raw` are inked on when it is drawn as an answer, in the marker
    /// column (left of where an item's text starts).
    fn answer_marker_rows(raw: &str) -> Vec<u32> {
        let preview = Preview::with_code_headers(raw, &LIGHT, 1.0, 400.0, 16.0, None, None);
        let (w, h) = (400u32, preview.height().ceil() as u32 + 40);
        let mut bmp = mdshared_text::Bitmap::new(w, h);
        bmp.clear([255, 255, 255]);
        let mut gfx = mdshared_ui::gfx::Gfx::new();
        let mut p = mdshared_ui::gfx::Painter::new(&mut bmp, &mut gfx, 1.0);
        let area = Rect::new(0.0, 0.0, w as f32, preview.height());
        preview.draw(&mut p, area, area, None, &LIGHT);
        let inked = |x: u32, y: u32| {
            let i = ((y * w + x) * 4) as usize;
            bmp.pixels[i..i + 3].iter().any(|&c| c < 200)
        };
        let left = (0..w).find(|&x| (0..h).any(|y| inked(x, y))).unwrap_or(0);
        (0..h).filter(|&y| (left..left + 14).any(|x| inked(x, y))).collect()
    }

    /// An answer ending in an empty list item ("2." while the next item streams in) keeps its last
    /// number whole: the renderer gives the item its number's line, which the answer is measured by.
    #[test]
    fn an_answer_ending_in_an_empty_list_item_shows_its_number_whole() {
        assert_eq!(answer_marker_rows("1. a\n2."), answer_marker_rows("1. a\n2. b"));
        assert_eq!(answer_marker_rows("- a\n-"), answer_marker_rows("- a\n- b"));
    }

    /// What a sent message would show, or `None` when it is drawn as typed.
    fn shown(raw: &str) -> Option<String> {
        renderable(raw).map(|source| mdshared_md_core::parse(&source).text.trim_end().to_owned())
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
        // Uppercase URL scheme with a dunder in its path keeps the full URL as the link destination.
        let empty_files = links::Files::new();
        let upper = "See HTTPS://example.test/__init__/docs now";
        let upper_preview =
            Preview::sent(upper, &LIGHT, [235, 235, 235], 1.0, 600.0, 15.0, Some(&empty_files)).unwrap();
        assert_eq!(upper_preview.text().trim_end(), upper);
        let dests: Vec<&str> = upper_preview.doc.links.iter().map(|l| upper_preview.doc.str(l.dest)).collect();
        assert_eq!(dests, ["HTTPS://example.test/__init__/docs"]);
        assert_eq!(upper_preview.doc.spans.iter().map(|s| s.kind).collect::<Vec<_>>(), [SpanKind::Link(0)]);
        let hit_links: std::collections::BTreeSet<&str> =
            (0..600).filter_map(|x| upper_preview.point(x as f32, 8.0).1).collect();
        assert_eq!(hit_links, ["HTTPS://example.test/__init__/docs"].into());
        // Link label with a dunder and uppercase URL destination both stay intact.
        let linked = Preview::sent(
            "See [__init__](HTTPS://example.test/__init__/docs) now",
            &LIGHT,
            [235, 235, 235],
            1.0,
            600.0,
            15.0,
            Some(&empty_files),
        )
        .unwrap();
        assert_eq!(linked.text().trim_end(), "See __init__ now");
        assert_eq!(
            linked.doc.links.iter().map(|l| linked.doc.str(l.dest)).collect::<Vec<_>>(),
            ["HTTPS://example.test/__init__/docs"]
        );
        assert_eq!(linked.doc.spans.iter().map(|s| s.kind).collect::<Vec<_>>(), [SpanKind::Link(0)]);
        // A stray backtick in one list item does not pair across items with inline code in the next.
        let stray = "- a ` b\n- `__init__` and __main__";
        let stray_preview = Preview::sent(stray, &LIGHT, [235, 235, 235], 1.0, 600.0, 15.0, None).unwrap();
        assert_eq!(stray_preview.text().trim_end(), "a ` b\n__init__ and __main__");
        let stray_spans: Vec<(SpanKind, &str)> = stray_preview
            .doc
            .spans
            .iter()
            .map(|s| (s.kind, &stray_preview.doc.text[s.start as usize..s.end as usize]))
            .collect();
        assert_eq!(stray_spans, [(SpanKind::Code, "__init__")]);
        let stray_only_code = "- a ` b\n- `__init__`";
        let stray_only_preview =
            Preview::sent(stray_only_code, &LIGHT, [235, 235, 235], 1.0, 600.0, 15.0, None).unwrap();
        assert_eq!(stray_only_preview.text().trim_end(), "a ` b\n__init__");
        // Non-ASCII before a dunder, asterisk bullets with bold, tables with emphasis/dunders,
        // and dunders nested inside multi-word emphasis all preserve exact text and spans.
        assert_eq!(
            shown("Türkçe __init_subclass__ ve **kalın**").as_deref(),
            Some("Türkçe __init_subclass__ ve kalın")
        );
        assert_eq!(shown("* **a**\n* __init__").as_deref(), Some("a\n__init__"));
        assert_eq!(shown("***\n\n**bold** and __init__").as_deref(), Some("bold and __init__"));
        assert_eq!(shown("| **a** | **b** |\n|---|---|\n| __init__ | _x_ |").as_deref(), Some("a\nb\n__init__\nx"));
        assert_eq!(shown("__one __init__ two__").as_deref(), Some("one __init__ two"));
        assert_eq!(shown("**__init__**").as_deref(), Some("__init__"));
        assert_eq!(shown("**bold pkg/__init_subclass__.py**").as_deref(), Some("bold pkg/__init_subclass__.py"));
        assert_eq!(shown("**bold** and ___init_subclass___").as_deref(), Some("bold and ___init_subclass___"));
        // Backslash-escaped user input still falls back to plain text so no backslash is eaten.
        assert_eq!(shown(r"**bold** and \__init__"), None);
    }

    #[test]
    fn thousands_of_unmatched_link_closers_with_a_dunder_run_in_linear_work() {
        let mut raw = "](".repeat(10_000);
        raw.push_str(" __init_subclass__ and **bold**");
        assert!(raw.len() <= MAX_SENT);
        let source = typed_lines(&raw);
        let doc = safe_document(&source);
        let (escape, work) = align_and_dunders_work(&source, &doc).unwrap();
        assert_eq!(escape.len(), 4, "opening and closing __ of __init_subclass__");
        assert_eq!(work.link_target_steps, 0, "unmatched `](` never triggers link_target scans");
        assert!(
            work.steps <= source.len() + doc.text.len(),
            "alignment steps {} exceeded linear bound {}",
            work.steps,
            source.len() + doc.text.len()
        );
        let preview = Preview::sent(&raw, &LIGHT, [235, 235, 235], 1.0, 600.0, 15.0, None).unwrap();
        assert!(preview.text().ends_with(" __init_subclass__ and bold\n"));
        assert_eq!(preview.doc.spans.len(), 1);
        assert_eq!(preview.doc.spans[0].kind, SpanKind::Strong);
    }

    #[test]
    fn deeply_nested_italics_keep_stack_visits_linear() {
        let depth = 300;
        let mut raw = "*a ".repeat(depth);
        raw.push_str(&"x ".repeat(depth));
        raw.push_str(&" a*".repeat(depth));
        let source = typed_lines(&raw);
        let doc = safe_document(&source);
        // The parser nests inline spans at most `MAX_MD_SPAN_DEPTH` (128) deep; the rest stays text.
        let nested = depth.min(mdshared_md_core::limits::MAX_MD_SPAN_DEPTH);
        assert!(doc.spans.len() >= nested, "expected deep Emphasis nesting, got {}", doc.spans.len());
        let (escape, work) = align_and_dunders_work(&source, &doc).unwrap();
        assert!(escape.is_empty());
        let bound = 2 * (source.len() + doc.text.len());
        assert!(
            work.stack_visits <= bound,
            "stack visits {} exceeded linear bound {bound} for depth {depth}",
            work.stack_visits
        );
        assert!(work.steps <= bound, "alignment steps {} exceeded linear bound {bound}", work.steps);
        assert!(Preview::sent(&raw, &LIGHT, [235, 235, 235], 1.0, 600.0, 15.0, None).is_some());
    }

    #[test]
    fn long_underscore_run_inside_bold_stays_linear() {
        // 30,000 opening and 30,000 closing underscores around two words inside `**...**` stays
        // within MAX_SENT (64 KiB) and must inspect each character only a bounded number of times.
        let run = "_".repeat(30_000);
        let raw = format!("**a {run}two words{run} b**");
        assert!(raw.len() <= MAX_SENT);
        let source = typed_lines(&raw);
        let doc = safe_document(&source);
        let (escape, work) = align_and_dunders_work(&source, &doc).unwrap();
        assert!(escape.is_empty());
        let bound = 4 * source.len();
        assert!(
            (run.len()..=bound).contains(&work.delim_inspections),
            "delimiter inspections {} fell outside {}..={bound}",
            work.delim_inspections,
            run.len()
        );
        assert!(work.steps <= bound, "alignment steps {} exceeded linear bound {bound}", work.steps);
        assert_eq!(shown(&raw).as_deref(), Some("a two words b"));
        // A real nested dunder after a multi-word bold opener is still restored.
        assert_eq!(shown("**a __two __init__ words__ b**").as_deref(), Some("a two __init__ words b"));
    }

    #[test]
    fn bold_italic_with_outer_underscores_and_triple_underscore_dunder() {
        // `__*x*__` is bold italic (source between `__` is `*x*`, not a plain identifier).
        let bi = Preview::sent("__*x*__", &LIGHT, [235, 235, 235], 1.0, 600.0, 15.0, None).unwrap();
        assert_eq!(bi.text().trim_end(), "x");
        assert_eq!(bi.copy_range(0..1), "x");
        let bi_spans: Vec<(SpanKind, &str)> =
            bi.doc.spans.iter().map(|s| (s.kind, &bi.doc.text[s.start as usize..s.end as usize])).collect();
        assert_eq!(bi_spans, [(SpanKind::Strong, "x"), (SpanKind::Emphasis, "x")]);

        // `___x___` is an explicit literal dunder (plain identifier with triple underscores).
        assert_eq!(shown("___x___"), None);
        let mixed = "**bold** and __*x*__ and ___x___ and __`y`__";
        let preview = Preview::sent(mixed, &LIGHT, [235, 235, 235], 1.0, 600.0, 15.0, None).unwrap();
        assert_eq!(preview.text().trim_end(), "bold and x and ___x___ and y");
        let spans: Vec<(SpanKind, &str)> =
            preview.doc.spans.iter().map(|s| (s.kind, &preview.doc.text[s.start as usize..s.end as usize])).collect();
        assert_eq!(
            spans,
            [
                (SpanKind::Strong, "bold"),
                (SpanKind::Strong, "x"),
                (SpanKind::Emphasis, "x"),
                (SpanKind::Strong, "y"),
                (SpanKind::Code, "y"),
            ]
        );
        let x_at = preview.text().find(" x ").unwrap() + 1;
        assert_eq!(preview.copy_range(x_at..x_at + 1), "x");
        let lit_at = preview.text().find("___x___").unwrap();
        assert_eq!(preview.copy_range(lit_at..lit_at + 7), "___x___");
    }

    #[test]
    fn multiline_inline_code_span_keeps_single_space_on_copy() {
        for (raw, expected) in [
            ("`a\nb`", "a b"),
            ("check `a\nb` now", "check a b now"),
            ("check `a\nb` now\nnext", "check a b now\nnext"),
            ("first\n`a\nb`\nlast", "first\na b\nlast"),
        ] {
            let preview = Preview::sent(raw, &LIGHT, [235, 235, 235], 1.0, 600.0, 15.0, None)
                .unwrap_or_else(|| panic!("expected rendered preview for {raw:?}"));
            let trimmed_len = preview.text().trim_end_matches('\n').len();
            assert_eq!(preview.text(), format!("{expected}\n"), "exact text for {raw:?}");
            assert_eq!(preview.copy_range(0..trimmed_len), expected, "exact selection copy for {raw:?}");
        }
    }

    #[test]
    fn compact_table_rows_with_adjacent_pipes_render_emphasis_and_dunders() {
        let compact = "|a|b|\n|-|-|\n|**ok**|__init__|";
        let preview = Preview::sent(compact, &LIGHT, [235, 235, 235], 1.0, 600.0, 15.0, None).unwrap();
        assert_eq!(preview.text().trim_end(), "a\nb\nok\n__init__");
        let spans: Vec<(SpanKind, &str)> =
            preview.doc.spans.iter().map(|s| (s.kind, &preview.doc.text[s.start as usize..s.end as usize])).collect();
        assert_eq!(spans, [(SpanKind::Strong, "ok")]);
        let at = preview.text().find("__init__").unwrap();
        assert_eq!(preview.copy_range(at..at + 8), "__init__");

        for (raw, expected) in [
            ("|a|b|\n|-|-|\n|**ok**.|_it_|", "a\nb\nok.\nit"),
            ("a|b\n-|-\n**ok**|__init__", "a\nb\nok\n__init__"),
            ("> |a|b|\n> |-|-|\n> |**ok**|__init__|", "a\nb\nok\n__init__"),
        ] {
            assert_eq!(shown(raw).as_deref(), Some(expected), "{raw:?}");
            let p = Preview::sent(raw, &LIGHT, [235, 235, 235], 1.0, 600.0, 15.0, None).unwrap();
            assert_eq!(p.text().trim_end(), expected, "{raw:?}");
        }
        // Intraword `*` inside a table cell still falls back to plain text.
        assert_eq!(shown("|a|b|\n|-|-|\n|2*3*4|ok|"), None);
    }

    #[test]
    fn indented_atx_headings_up_to_three_spaces_render_as_markdown() {
        for (raw, expected) in [
            (" # Title", "Title"),
            ("  # Title", "Title"),
            ("   ### Sub ###", "Sub"),
            (">   # Quoted", "Quoted"),
            ("  # Rename __init__ to __main__", "Rename __init__ to __main__"),
        ] {
            assert_eq!(shown(raw).as_deref(), Some(expected), "{raw:?}");
            let preview = Preview::sent(raw, &LIGHT, [235, 235, 235], 1.0, 600.0, 15.0, None).unwrap();
            assert_eq!(preview.text().trim_end(), expected, "{raw:?}");
            assert!(
                preview.doc.blocks.iter().any(|b| matches!(b.kind, BlockKind::Heading { .. })),
                "{raw:?}: expected Heading block"
            );
        }
        // Four leading spaces is an indented code block, not an ATX heading, so it stays plain.
        assert_eq!(shown("    # Not a heading"), None);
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
        assert!(marks.iter().filter(|&&m| m != Mark::None).count() >= 2 * (1 + body_rows));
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
        let original = mdshared_md_core::parse(source);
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
        let p = Preview::with_code_headers(raw, &LIGHT, 1.0, 400.0, 16.0, None, None);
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
        let header = Preview::with_code_headers(&raw, &LIGHT, 1.0, 400.0, 16.0, None, None);
        let copied = header.copy_range(0..header.text().len());
        assert!(copied.contains(&format!("first\n{SPACER}\nlast")), "{copied:?}");
        assert_eq!(copied.matches(SPACER).count(), 1);
    }

    #[test]
    fn redesign_review_indented_fences_keep_literal_code_and_the_following_header() {
        let raw = "  ```text\n~~~\nexample\n~~~\n```\n\n```sh\necho hi\n```\n";
        let plain = Preview::new(raw, &LIGHT, 1.0, 400.0, 16.0, None);
        let header = Preview::with_code_headers(raw, &LIGHT, 1.0, 400.0, 16.0, None, None);
        let blocks: Vec<_> = header.code_blocks().collect();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].code, plain.code_blocks().next().unwrap().code);
        assert!(blocks.iter().all(|block| block.room >= 28.0));
    }

    #[test]
    fn reading_code_header_positions_reuses_the_rows_measured_layout() {
        let p = Preview::with_code_headers("```sh\necho hi\n```", &LIGHT, 1.0, 400.0, 16.0, None, None);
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
        let p = Preview::with_code_headers(raw, &LIGHT, 1.0, 400.0, 16.0, None, None);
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
        let p = Preview::with_code_headers(raw, &LIGHT, 1.0, 400.0, 16.0, None, None);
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
        let p = Preview::with_code_headers(raw, &LIGHT, 1.0, 400.0, 16.0, None, None);
        let at = p.text().find(SPACER).unwrap();
        let copied = p.copy_range(at..p.text().len());
        assert!(!copied.contains(SPACER) && !copied.contains("Text"), "{copied:?}");
    }
}
