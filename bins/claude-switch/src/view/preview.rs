//! The same headless renderer as mdview-preview, embedded without its editor scroll protocol.
//! Only pixels and coordinates cross the two toolkit revisions.

use std::cell::RefCell;
use std::collections::VecDeque;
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
fn with_header_room(raw: &str) -> (String, Vec<u32>) {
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
    (out, inserted)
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
    /// How wide its content is, in logical px: the widest line, or the whole width when a block
    /// fills it (a code box, a table). Measured only for a sent message ([`Preview::sent`]).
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

fn markdown_paths(doc: &Document) -> Vec<(Range<usize>, String)> {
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
            (links::target(name) && !links::url(name) && links::is_markdown(std::path::Path::new(name)))
                .then(|| (r, name.to_owned()))
        })
        .collect();
    paths.retain(|(r, _)| outside(r));
    paths.sort_unstable_by_key(|(r, _)| r.start);
    let code: Vec<_> = paths.iter().map(|(r, _)| r.clone()).collect();
    paths.extend(links::detect(&doc.text).into_iter().filter(|(r, name)| {
        let at = code.partition_point(|e| e.end <= r.start);
        !links::url(name)
            && links::is_markdown(std::path::Path::new(name))
            && outside(r)
            && code.get(at).is_none_or(|e| r.end <= e.start)
    }));
    paths.sort_unstable_by_key(|(r, _)| r.start);
    paths
}

pub fn markdown_names(raw: &str) -> Vec<String> {
    let doc = mdview_core::parse(raw);
    let mut names: Vec<_> = markdown_paths(&doc).into_iter().map(|(_, name)| name).collect();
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

/// The source a sent message is rendered from (its lines kept, [`typed_lines`]), when rendering
/// it says more than its text and changes nothing of what was typed; `None` when it is drawn as
/// typed. Rendered: a link (an address alone counts), emphasis, strikethrough, a code span or a
/// code block. And only when the text shown, read in order, is the typed text with nothing taken
/// out but those marks ([`faithful`]), and every link goes to a web address.
fn renderable(raw: &str) -> Option<String> {
    let source = typed_lines(raw);
    let doc = mdview_core::parse(&source);
    let marked = doc.spans.iter().any(|s| {
        matches!(s.kind, SpanKind::Emphasis | SpanKind::Strong | SpanKind::Strike | SpanKind::Code | SpanKind::Link(_))
    }) || doc.blocks.iter().any(|b| matches!(b.kind, BlockKind::CodeBlock { .. }));
    let web = doc.links.iter().all(|l| !l.wiki && web_address(doc.str(l.dest)));
    (marked && web && doc.images.is_empty() && faithful(&source, &doc.text)).then_some(source)
}

/// An `http://` or `https://` address.
fn web_address(dest: &str) -> bool {
    let lower = dest.trim().trim_start_matches('<').to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// Whether `shown`, the text the renderer shows for `source`, is `source` with only the marks it
/// is meant to take out: emphasis and strikethrough marks at a word's edge (`*`, `_`, `~`), a
/// link's brackets and its `(web address)`, a code span's backticks, a fence line, and spaces and
/// line ends. Checked character by character, in order: a backslash an escape took, an entity
/// or an emoji code it decoded (`&lt;`, `&amp;`, `:smile:`), a tag it hid (`<T>`), a link
/// definition line it dropped, or stars inside a word (`2*3*4`) fail it, and the message is drawn
/// as typed.
fn faithful(source: &str, shown: &str) -> bool {
    let raw: Vec<char> = source.chars().collect();
    let shown: Vec<char> = shown.chars().collect();
    let fences = fence_lines(&raw);
    let (mut i, mut j) = (0, 0);
    while i < raw.len() || j < shown.len() {
        if i < raw.len() && j < shown.len() && raw[i] == shown[j] {
            (i, j) = (i + 1, j + 1);
            continue;
        }
        if let Some(&c) = raw.get(i) {
            let skip = match c {
                _ if c.is_whitespace() || fences[i] => Some(i + 1),
                '`' | '[' => Some(i + 1),
                ']' if raw.get(i + 1) == Some(&'(') => link_target(&raw, i + 1),
                ']' => Some(i + 1),
                '*' | '_' | '~' => {
                    let end = raw[i..].iter().position(|&x| x != c).map_or(raw.len(), |n| i + n);
                    let inner = |at: Option<&char>| at.is_some_and(|x| x.is_alphanumeric());
                    let edge = !inner(i.checked_sub(1).and_then(|p| raw.get(p))) || !inner(raw.get(end));
                    edge.then_some(end)
                }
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
                    return web_address(&inner).then_some(k + 1);
                }
            }
            '\n' => return None,
            _ => {}
        }
    }
    None
}

/// Which characters of `raw` are on a code fence's line (its backticks or tildes and its
/// language): the renderer shows none of them.
fn fence_lines(raw: &[char]) -> Vec<bool> {
    let mut out = vec![false; raw.len()];
    let mut start = 0;
    while start < raw.len() {
        let end = raw[start..].iter().position(|&c| c == '\n').map_or(raw.len(), |n| start + n);
        let line: String = raw[start..end].iter().collect();
        let body = line.trim_start_matches(' ');
        if line.len() - body.len() <= 3 && (body.starts_with("```") || body.starts_with("~~~")) {
            out[start..end].fill(true);
        }
        start = end + 1;
    }
    out
}

/// `raw` with every line end between two lines of a paragraph made a line break (two spaces
/// before it): Markdown joins the lines of a paragraph, and a message keeps the lines it was typed
/// in. Never inside code (a fenced block, an indented one) or a quote, whose text would then carry
/// the spaces into a copy.
fn typed_lines(raw: &str) -> String {
    let lines: Vec<&str> = raw.split('\n').collect();
    let mut out = String::with_capacity(raw.len() + 2 * lines.len());
    let mut fence: Option<(char, usize)> = None;
    let mut paragraph = false;
    for (i, line) in lines.iter().enumerate() {
        let (text, cr) = line.strip_suffix('\r').map_or((*line, ""), |text| (text, "\r"));
        let start = text.trim_start_matches(' ');
        let indent = text.len() - start.len();
        let marker = (indent <= 3)
            .then(|| ['`', '~'].into_iter().map(|c| (c, start.chars().take_while(|&x| x == c).count())))
            .and_then(|mut markers| markers.find(|&(_, n)| n >= 3));
        let was_open = fence.is_some();
        fence = match (fence, marker) {
            (None, Some(opened)) => Some(opened),
            (Some((c, n)), Some((closing, m))) if c == closing && m >= n && start[m..].trim().is_empty() => None,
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

/// The space the renderer keeps under a paragraph, a list or a code box (device px at scale 1).
const BLOCK_GAP: f32 = 16.0;

/// What a laid out message takes: the width it needs, in logical px (its widest line, with room
/// for a code span's background, or the whole width when it has a block that fills it), and where
/// its last line or code box ends on the page (device px), without the gap the renderer keeps
/// under it.
fn extent(r: &mut DocumentRenderer, doc: &Document, options: &Options) -> (f32, Option<f32>) {
    let len = u32::try_from(doc.text.len()).unwrap_or(u32::MAX);
    let lines = r.selection_rects(doc, options, 0, len);
    let last = r.page_layout().and_then(|page| page.blocks().last().copied());
    let text = lines.iter().map(|line| line.y + line.h).reduce(f32::max);
    // A block that is more than its lines (a table, a rule, a picture) is kept whole.
    let block = last.and_then(|b| match doc.blocks.get(b.block as usize).map(|d| d.kind)? {
        BlockKind::CodeBlock { .. } => Some(b.y + b.height - (BLOCK_GAP * options.scale).round()),
        BlockKind::Paragraph { .. }
        | BlockKind::Plain
        | BlockKind::Heading { .. }
        | BlockKind::List { .. }
        | BlockKind::BlockQuote
            if doc.images.is_empty() =>
        {
            None
        }
        _ => Some(b.y + b.height),
    });
    let bottom = match (text, block) {
        (Some(text), Some(block)) => Some(text.max(block)),
        (text, block) => text.or(block),
    };
    (widest(doc, options, &lines), bottom)
}

fn widest(doc: &Document, options: &Options, lines: &[mdview_render::Rect]) -> f32 {
    let text_only = doc.blocks.iter().all(|b| {
        matches!(
            b.kind,
            BlockKind::Paragraph { .. }
                | BlockKind::Plain
                | BlockKind::Heading { .. }
                | BlockKind::List { .. }
                | BlockKind::ListItem { .. }
                | BlockKind::BlockQuote
        )
    });
    if !text_only || !doc.images.is_empty() {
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

    /// A message the user sent, rendered as the answers are when it has a link, emphasis or code
    /// in it (owner, 2026-12-02: a pasted `[title](url)` showed raw); `None` when it is plain text
    /// or rendering would lose or change anything typed but those marks ([`renderable`]), and it
    /// is shown as typed. On the bubble's
    /// colour (`ground`), with its lines kept as typed, and as wide as its widest line so the
    /// bubble fits it. What it renders is only the look: copying the message gives what was sent.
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
        let theme = Theme { bg: ground, ..theme(pal, size) };
        let wide = Self::build(&raw, theme, scale, width, files, &[], true);
        let used = wide.widest.min(width);
        if used >= width {
            return Some(wide);
        }
        Some(Self::build(&raw, theme, scale, used, files, &[], true))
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
        if !raw.contains("```") && !raw.contains("~~~") {
            return Self::new(raw, pal, scale, width, size, files);
        }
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
            local = markdown_paths(&doc);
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
                    Some(CodePosition { block: b.block, top: (b.y - top) / scale, height: b.height / scale, room })
                })
                .collect();
            let (widest, end) = if sent { extent(r, &doc, &options) } else { (width, None) };
            (top, end.unwrap_or(end_of_page).ceil().max(top), code, widest)
        });
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        Self { id, doc, options, top, end, local, underlines, spacers, code, widest }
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

    /// Copy the selected bytes except the renderer paragraphs we inserted ourselves.
    pub fn copy_range(&self, range: Range<usize>) -> String {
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
        // an emoji code or a tag would change, stars inside a word would vanish, a link would go
        // elsewhere than the web.
        for raw in [
            "see [the docs](https://example.test)\n\n[1]: https://example.test/one",
            "see [the docs][1]\n\n[1]: https://example.test/one",
            r"the file `x` is C:\Users\x\.claude\my_file.json",
            r"`x` on \\server\share",
            r"`x` and \_x",
            "`x` &lt;T> and <T>",
            "`x` &lt;T>",
            "Swap <T> for `U`",
            "`x` &amp; more",
            "`x` &copy; 2026",
            "`x` :smile:",
            "**b** 2*3*4",
            "[mail](mailto:someone@example.test) `x`",
            "[file](notes.md) `x`",
            "![a picture](https://example.test/a.png) `x`",
            "- a list with `code`",
            "# a heading with `code`",
            "> a quote with `code`",
            "a footnote[^1] `x`\n\n[^1]: the note",
            "plain words, snake_case_name and a * b",
            "no marks at all",
        ] {
            assert_eq!(shown(raw), None, "{raw:?}");
        }
        // Rendered: only the marks go, every other character stays, in order.
        for (raw, text) in [
            ("See [the docs](https://example.test/a_(b)) now", "See the docs now"),
            ("see https://example.test/x?a=1&b=2", "see https://example.test/x?a=1&b=2"),
            ("**bold**, *it*, _it_ and ~~gone~~", "bold, it, it and gone"),
            ("run `cargo test -- --nocapture` then `a\\b`", "run cargo test -- --nocapture then a\\b"),
            (r"the file `x` is C:\Users\x\my_file.json", r"the file x is C:\Users\x\my_file.json"),
            ("first `line`\nsecond line", "first line\nsecond line"),
            ("Swap `<T>` for `U` & co", "Swap <T> for U & co"),
            ("costs $5 and `x`", "costs $5 and x"),
        ] {
            assert_eq!(shown(raw).as_deref(), Some(text), "{raw:?}");
        }
        let fenced = shown("look:\n```rust\nfn main() {}\n```").unwrap();
        assert_eq!(fenced, "look:\nfn main() {}");
        // An indented block's code is the code, without the spaces a line break would add.
        let doc = mdview_core::parse(&renderable("`x` then\n\n    let a = 1;\n    let b = 2;").unwrap());
        let code = doc.blocks.iter().find(|b| matches!(b.kind, BlockKind::CodeBlock { .. })).unwrap();
        assert_eq!(&doc.text[code.text.usize()], "let a = 1;\nlet b = 2;");
    }

    #[test]
    fn a_sent_bubble_keeps_a_last_table_rule_or_picture_whole() {
        let theme = Theme { bg: [235, 235, 235], ..theme(&LIGHT, 15.0) };
        let tall = |raw: &str| {
            let sent = Preview::build(raw, theme, 1.0, 600.0, None, &[], true);
            let page = Preview::build(raw, theme, 1.0, 600.0, None, &[], false);
            (sent.height(), page.height())
        };
        for raw in [
            "`x`\n\n| a | b |\n|---|---|\n| 1 | 2 |\n| 3 | 4 |",
            "`x`\n\n---",
            "`x`\n\n![a picture](https://example.test/a.png)",
        ] {
            let (sent, page) = tall(raw);
            // The page keeps the block's gap and its own padding under it; the bubble keeps the block.
            assert!(sent >= page - BLOCK_GAP - 1.0 && sent <= page + 1.0, "{raw:?}: {sent} beside {page}");
        }
        // A last paragraph ends at its line, without the gap under it.
        let (sent, page) = tall("`x` and text");
        assert!(sent < page - 8.0, "{sent} beside {page}");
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
        assert_eq!(p.copy_range(0..p.text().len()), plain.text());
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
}
