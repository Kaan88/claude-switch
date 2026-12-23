use std::borrow::Borrow;
use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::sync::{Arc, LazyLock, Mutex, PoisonError, Weak};

use claude_switch_agent::{Session, shown::ShownKind, unsaved::Unsaved};
use serde::Serialize;

use crate::opencode_chat::types::{Ask, FieldKind, LinkState, RunState, Status};
use crate::tabs;

use super::render;

pub(super) const MAX_RESPONSE: usize = 512 * 1024;
const PAGE_ITEMS: usize = 100;
/// The most text in one item.
const MAX_TEXT: usize = 32 * 1024;
/// Where a longer message goes on in a next item. The rest is for the fence of a cut code block.
const PIECE: usize = MAX_TEXT - 1024;
/// The newest messages, of which each page says what they are now.
const RECENT: usize = 8;
const CUT: &str = "…\nCut here, read the rest on the PC.";
/// The message, its block, and the piece of a long one.
type ItemKey = (usize, usize, usize);

/// A small copy of the native port's live state, independent of which conversation the pane draws.
/// The tab alone keeps the session: a closed tab's chat ends with the tab, not when the server's
/// thread lets go of its last copy.
#[derive(Clone)]
pub(crate) struct Parent {
    session: Weak<Session>,
    live: Vec<(String, String, bool)>,
    notices: Vec<(Option<u64>, String)>,
}

impl Parent {
    pub(crate) fn new<'a>(
        session: &Arc<Session>,
        live: &[(String, String, bool)],
        notices: impl DoubleEndedIterator<Item = (Option<u64>, &'a str)>,
    ) -> Self {
        let live = live.iter().rev().take(8).rev().cloned().collect();
        let notices = notices
            .rev()
            .take(32)
            .map(|(at, text)| (at, prefix(text, MAX_TEXT).into()))
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        Self { session: Arc::downgrade(session), live, notices }
    }
}

impl PartialEq for Parent {
    fn eq(&self, other: &Self) -> bool {
        Weak::ptr_eq(&self.session, &other.session) && self.live == other.live && self.notices == other.notices
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Revision {
    history: u64,
    mask: usize,
    pub(super) course: Course,
}

/// What has to stay the same for an item's key to mean the same item. Another window can have
/// undone and gone on differently, which this one then reads into the same session.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Course {
    rewrites: u64,
    undo: Option<String>,
}

impl Revision {
    fn of(session: &Session) -> Self {
        let course = Course { rewrites: session.rewrites(), undo: session.staged_message_id() };
        Self { history: session.version(), mask: session.mask_revision(), course }
    }
}

#[derive(Clone, PartialEq)]
pub(super) struct Tab {
    pub(super) id: u64,
    title: String,
    folder: String,
    model: String,
    state: &'static str,
    activity: String,
    notice: Option<String>,
    cards: Vec<Item>,
    parent: Option<Parent>,
}

impl Tab {
    pub(super) fn read(tab: &tabs::Tab) -> Self {
        let pane = tab.opencode_chat.as_deref();
        let status = pane.and_then(|pane| pane.attention_status());
        let parent = pane.and_then(|pane| pane.remote_parent());
        let title = prefix(&tab.title(), 1024).into();
        let folder = tab.folder.as_deref().map(|path| prefix(&path.to_string_lossy(), 1024).into()).unwrap_or_default();
        let (state, activity) = activity(status);
        let model = status
            .and_then(|status| status.model.as_ref())
            .map(|model| prefix(&model.id, 256).into())
            .unwrap_or_default();
        let notice = status.and_then(|status| status.notice.as_deref()).map(|text| prefix(text, MAX_TEXT).into());
        let cards = status.into_iter().flat_map(|status| &status.asks).take(16).map(card).collect();
        Self { id: tab.id, title, folder, model, state, activity, notice, cards, parent }
    }

    /// `text` was cut at `limit`: of a key across that cut nothing is shown, however short the part.
    fn mask(&self, text: &str, limit: usize) -> String {
        self.session().map_or_else(String::new, |session| {
            let clean = session.mask_ended_text(text);
            if text.len() >= limit - 3 { session.mask_stream_text(&clean) } else { clean }
        })
    }

    fn session(&self) -> Option<Arc<Session>> {
        self.parent.as_ref()?.session.upgrade()
    }

    /// Its session is gone, and the window has not said yet that the tab is.
    fn closed(&self) -> bool {
        self.parent.is_some() && self.session().is_none()
    }

    /// An opening tab, before it has a session.
    #[cfg(test)]
    pub(super) fn sample(id: u64) -> Self {
        Self {
            id,
            title: format!("Tab {id}"),
            folder: "folder".into(),
            model: "model".into(),
            state: "Running",
            activity: String::new(),
            notice: None,
            cards: Vec::new(),
            parent: None,
        }
    }

    #[cfg(test)]
    pub(super) fn of(id: u64, session: &Arc<Session>) -> Self {
        Self { parent: Some(Parent::new(session, &[], std::iter::empty())), ..Self::sample(id) }
    }

    #[cfg(test)]
    pub(super) fn renamed(id: u64, title: &str) -> Self {
        Self { title: title.into(), ..Self::sample(id) }
    }

    pub(super) fn version(&self) -> Option<Revision> {
        self.session().map(|session| Revision::of(&session))
    }

    fn mask_revision(&self) -> usize {
        self.session().map_or(0, |session| session.mask_revision())
    }

    pub(super) fn same_session(&self, other: &Self) -> bool {
        match (&self.parent, &other.parent) {
            (Some(a), Some(b)) => Weak::ptr_eq(&a.session, &b.session),
            (None, None) => true,
            _ => false,
        }
    }

    fn summary(&self) -> Summary {
        Summary {
            id: self.id.to_string(),
            title: self.clean_title(),
            folder: self.mask(&self.folder, 1024),
            model: self.mask(&self.model, 256),
            state: self.state,
            activity: self.mask(&self.activity, 512),
        }
    }

    fn clean_title(&self) -> String {
        // The saved title is without whole keys. Made from the first prompt, it can end inside one.
        let saved = |session: Arc<Session>| {
            let title = session.mask_ended_text(&session.title()?);
            Some(prefix(&title, 1024).to_owned())
        };
        let title = self.session().and_then(saved).unwrap_or_else(|| self.mask(&self.title, 1024));
        if title.is_empty() { "Native tab".into() } else { title }
    }

    /// `kept` is this chat's own.
    pub(super) fn page(&self, before: Option<ItemKey>, generation: &str, kept: &Kept) -> Vec<u8> {
        // Kept for the whole read, so the tab's end cannot leave half a page.
        let session = self.session();
        if self.parent.is_some() && session.is_none() {
            return Vec::new();
        }
        // If new keys were registered during the read, rebuild or let the next request try again.
        for _ in 0..2 {
            let revision = self.mask_revision();
            let page = self.build_page(before, generation, kept);
            if self.mask_revision() == revision {
                return page;
            }
        }
        Vec::new()
    }

    fn build_page(&self, before: Option<ItemKey>, generation: &str, kept: &Kept) -> Vec<u8> {
        let session = self.session();
        let chat = self.parent.as_ref().zip(session.as_ref()).map(|(parent, session)| {
            // First, so that the messages read next have what these follow.
            let unsaved = session.kept_unsaved();
            let stored = kept.stored(session);
            let changing = parent.changing(session, &stored, unsaved);
            (stored, changing)
        });
        let mut items: Vec<&Item> =
            chat.iter().flat_map(|(stored, changing)| stored.items.iter().chain(changing)).collect();
        items.sort_by_key(|item| item.key);
        let status_items = items.last().map_or(1, |item| item.key.0 + 1);
        let mut status = Vec::new();
        if let Some(text) = &self.notice {
            status.push(Item::changing((status_items, 0, 0), "Notice", self.mask(text, MAX_TEXT)));
        }
        for (i, card) in self.cards.iter().enumerate() {
            let text = session.as_ref().map(|session| clipped(session, &card.text)).unwrap_or_default();
            status.push(Item::changing((status_items, i + 1, 0), card.label, text));
        }
        items.extend(&status);
        let masked = |text: &str| {
            let clean = session.as_ref()?.mask_ended_text(text);
            (clean != text).then_some(clean)
        };
        encode_page(&items, before, generation, self.mask_revision(), &masked)
    }
}

/// `masked` gives a text without its keys, if it has any. `waiting` in the page has the
/// [`Item::mark`] of every item that can still change, also of those before the page: the phone
/// may still show them as they were. `recent` has the numbers of the final ones among the newest
/// messages: the phone may have them from when they could still change, or not know that they came.
/// `start` is the chat's first item, and `previous` the one before the page.
fn encode_page<I: Borrow<Item>>(
    items: &[I],
    before: Option<ItemKey>,
    generation: &str,
    mask: usize,
    masked: &dyn Fn(&str) -> Option<String>,
) -> Vec<u8> {
    let items = || items.iter().map(Borrow::borrow);
    let list = |marks: Vec<String>| marks.iter().map(|mark| format!("\"{mark}\"")).collect::<Vec<_>>().join(",");
    let waiting = list(items().filter_map(Item::mark).collect());
    let recent = list(items().filter(|item| item.state == State::Recent).map(Item::numbered).collect());
    let mut page = Vec::new();
    let mut bytes = 256 + waiting.len() + recent.len();
    let mut previous = None;
    for item in items().rev().filter(|item| before.is_none_or(|before| item.key < before)) {
        let encoded = (page.len() < PAGE_ITEMS).then(|| serde_json::to_vec(&item.render(masked)));
        match encoded.map(|encoded| encoded.expect("item serializes")) {
            Some(encoded) if bytes + encoded.len() < MAX_RESPONSE => {
                bytes += encoded.len() + 1;
                page.push(encoded);
            }
            _ => {
                previous = Some(item);
                break;
            }
        }
    }
    let key = |item: Option<&Item>| item.map_or_else(|| "null".into(), |item| format!("\"{}\"", written(item.key)));
    let mut json = format!(
        "{{\"generation\":\"{generation}\",\"mask\":{mask},\"waiting\":[{waiting}],\"recent\":[{recent}],\"start\":{},\"previous\":{},\"items\":[",
        key(items().next()),
        key(previous),
    )
    .into_bytes();
    for (i, item) in page.into_iter().rev().enumerate() {
        if i > 0 {
            json.push(b',');
        }
        json.extend(item);
    }
    json.extend(b"]}");
    json
}

/// The stored messages of a chat as the phone shows them. It holds no session: a closed tab's chat
/// ends with the tab.
struct Stored {
    revision: Revision,
    items: Vec<Item>,
    /// The place of each message by its id, counted from 0, also of those not shown.
    places: HashMap<String, usize>,
    /// The places of those shown, in order.
    shown: Vec<usize>,
    /// The first part of the last shown message's keys.
    end: usize,
    /// The first message a staged undo hides, counted from 0: also the key of the one before it.
    hidden: Option<usize>,
}

/// The stored messages of one chat, as they were last built. While an answer streams a phone reads
/// every second, and the stored messages are the same each time: copying them (under the lock the
/// agent writes them with) and masking them again takes longer the longer the chat is.
#[derive(Default)]
pub(super) struct Kept(Mutex<Option<Arc<Stored>>>);

impl Kept {
    /// They are used again only while the messages, the keys to hide and the staged undo are the
    /// same. [`Tab::page`] looks at the keys once more after the read.
    fn stored(&self, session: &Session) -> Arc<Stored> {
        // A read that panicked left what was there before it.
        let mut kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let revision = Revision::of(session);
        if let Some(stored) = kept.as_ref().filter(|stored| stored.revision == revision) {
            return Arc::clone(stored);
        }
        let stored = Arc::new(Stored::read(session, revision));
        // What changed while it was read may be in it or not.
        *kept = (stored.revision == Revision::of(session)).then(|| Arc::clone(&stored));
        stored
    }
}

impl Stored {
    fn read(session: &Session, revision: Revision) -> Self {
        let (shown, ids) = session.shown_text_and_ids();
        let mut places = HashMap::new();
        for (place, id) in ids.into_iter().enumerate() {
            if let Some(id) = id {
                places.entry(id).or_insert(place);
            }
        }
        let hidden = revision.course.undo.as_ref().and_then(|undo| places.get(undo)).copied();
        let mut order: Vec<_> = shown.iter().map(|item| item.message).collect();
        order.dedup();
        let end = order.last().map_or(0, |last| last + 1);
        let recent = order[order.len().saturating_sub(RECENT)..].first().copied().unwrap_or_default();
        let mut items = Vec::new();
        for item in &shown {
            if hidden.is_some_and(|start| item.message >= start) {
                break;
            }
            let (label, text) = match &item.kind {
                ShownKind::Prompt(text) if text.trim().is_empty() => match item.pictures.len() {
                    0 | 1 => ("You", "Picture".into()),
                    n => ("You", format!("{n} pictures")),
                },
                ShownKind::Prompt(text) => ("You", text.clone()),
                ShownKind::Answer(text) => ("Assistant", text.clone()),
                ShownKind::Thought(text) => ("Reasoning", text.clone()),
                ShownKind::Error(text) => ("Error", text.clone()),
                ShownKind::Compacted(text) => ("Compacted", text.clone()),
                ShownKind::Background(text) => ("Background", text.clone()),
                ShownKind::Tool { name, input, result, .. } => {
                    let mut text = format!("{name}\n{}", serde_json::to_string_pretty(input).unwrap_or_default());
                    if let Some((output, failed)) = result {
                        text.push_str(if *failed { "\n\nError\n" } else { "\n\nResult\n" });
                        text.push_str(output);
                    }
                    ("Tool", text)
                }
            };
            let (message, block) = (item.message + 1, item.block);
            let whole = if item.message >= recent { State::Recent } else { State::Done };
            if label == "Tool" {
                let state = match &item.kind {
                    ShownKind::Tool { result: None, .. } => State::Call,
                    _ => whole,
                };
                items.push(Item { key: (message, block, 0), label, text: clipped(session, &text), state });
            } else {
                // The last message can still grow, but not what the user sent.
                let state = if message == end && label != "You" { State::Changing } else { whole };
                // Whole keys are masked already, so no cut can fall into one. An answer that was
                // stopped may end inside a key.
                push_whole(&mut items, (message, block), label, session.mask_ended_text(&text), state);
            }
        }
        Self { revision, items, places, shown: order, end, hidden }
    }

    /// The first part of the keys of what followed the message `id`: that of the last shown message
    /// there was then. `None` when the message is not here any more.
    fn after(&self, id: &str) -> Option<usize> {
        let place = *self.places.get(id)?;
        let shown = self.shown.partition_point(|shown| *shown <= place);
        Some(shown.checked_sub(1).map_or(self.end, |last| self.shown[last] + 1))
    }
}

impl Parent {
    /// What is not a stored message. All of it can still change or move: streamed text goes on and
    /// becomes a message, a kept piece goes when its message is stored, and a notice without a
    /// place stays at the end. One with a place gets another number when notices come or go.
    fn changing(&self, session: &Session, stored: &Stored, unsaved: Vec<Unsaved>) -> Vec<Item> {
        let &Stored { end, hidden, .. } = stored;
        let mut items = Vec::new();
        if hidden.is_none() {
            for (i, (id, text, thought)) in self.live.iter().enumerate() {
                // Between a failed turn's end and the window's next copy a text is in both.
                let kept = unsaved.iter().any(|piece| piece.id == *id && piece.thought == *thought);
                if !stored.places.contains_key(id) && !kept {
                    let label = if *thought { "Reasoning" } else { "Assistant" };
                    push_whole(&mut items, (end + 1, i), label, session.mask_stream_text(text), State::Changing);
                }
            }
        }

        let unsaved = unsaved.into_iter().filter(|piece| !stored.places.contains_key(&piece.id));
        for (i, piece) in unsaved.enumerate() {
            let Some(offset) = stored.after(&piece.anchor) else { continue };
            if hidden.is_none_or(|start| offset <= start) {
                let label = if piece.thought { "Reasoning" } else { "Assistant" };
                let text = session.mask_ended_text(&piece.text);
                push_whole(&mut items, (offset, usize::MAX / 4 + i), label, text, State::Changing);
            }
        }
        for (i, (at, notice)) in self.notices.iter().enumerate() {
            let at = at.map_or(end, |at| at as usize);
            if hidden.is_none_or(|start| at <= start) {
                // `new` may have cut a long one.
                let cut = notice.len() >= MAX_TEXT - 3;
                let text = if cut { session.mask_stream_text(notice) } else { session.mask_ended_text(notice) };
                items.push(Item::changing((at, usize::MAX / 2 + i, 0), "Notice", text));
            }
        }
        items
    }

    /// The whole chat, in order.
    #[cfg(test)]
    fn items(&self) -> Vec<Item> {
        let session = self.session.upgrade().unwrap();
        let stored = Stored::read(&session, Revision::of(&session));
        let mut items = self.changing(&session, &stored, session.kept_unsaved());
        items.extend(stored.items);
        items.sort_by_key(|item| item.key);
        items
    }
}

/// The start of a tool call or a card, with a mark where it is cut.
fn clipped(session: &Session, text: &str) -> String {
    let most = MAX_TEXT - CUT.len();
    if text.len() <= most {
        return session.mask_ended_text(text);
    }
    // Masked first: the cut may fall into a key, or into the mark after a part of one.
    let mut start = prefix(&session.mask_ended_text(text), most).to_owned();
    start.push_str(CUT);
    start
}

/// Adds all of a message, a long one in several items.
fn push_whole(
    items: &mut Vec<Item>,
    (message, block): (usize, usize),
    label: &'static str,
    text: String,
    state: State,
) {
    for (piece, text) in pieces(text).into_iter().enumerate() {
        items.push(Item { key: (message, block, piece), label, text, state });
    }
}

/// Cuts a long text between paragraphs, else between lines, else anywhere. A code block that goes
/// on is closed and opened again. Text added at the end moves no earlier cut.
fn pieces(text: String) -> Vec<String> {
    if text.len() <= MAX_TEXT {
        return vec![text];
    }
    let mut pieces = Vec::new();
    let mut rest = text.as_str();
    let mut opened: Option<&str> = None;
    while !rest.is_empty() {
        let mut piece = opened.map(|line| format!("{line}\n")).unwrap_or_default();
        if rest.len() <= PIECE {
            piece.push_str(rest);
            pieces.push(piece);
            break;
        }
        // The last end of a line, and the last blank line, with the code block open there.
        let (mut line_end, mut paragraph) = (None, None);
        let (mut at, mut open) = (0, opened);
        for line in rest.split_inclusive('\n') {
            if at + line.len() > PIECE {
                break;
            }
            at += line.len();
            open = fence(open, line.trim_end());
            line_end = Some((at, open));
            if open.is_none() && line.trim().is_empty() {
                paragraph = line_end;
            }
        }
        let far_enough = |cut: &(usize, Option<&str>)| cut.0 > PIECE / 2;
        let (cut, open) =
            paragraph.filter(far_enough).or(line_end.filter(far_enough)).unwrap_or((prefix(rest, PIECE).len(), open));
        piece.push_str(&rest[..cut]);
        if let Some(line) = open {
            let mark = line.trim_start();
            let same = mark.chars().next().unwrap_or('`');
            piece.push('\n');
            piece.extend(mark.chars().take_while(|c| *c == same));
        }
        pieces.push(piece);
        (rest, opened) = (&rest[cut..], open);
    }
    pieces
}

/// The line that opened the code block `line` leaves open.
fn fence<'a>(open: Option<&'a str>, line: &'a str) -> Option<&'a str> {
    let run = |line: &str| {
        let mark = line.trim_start();
        let same = mark.chars().next().filter(|c| matches!(c, '`' | '~'))?;
        let length = mark.chars().take_while(|c| *c == same).count();
        (length >= 3).then_some((same, length, mark.len() == length))
    };
    match (open.and_then(run), run(line)) {
        (Some((same, length, _)), Some((mark, long, bare))) if mark == same && long >= length && bare => None,
        (Some(_), _) => open,
        // A line with more than a short name after the mark is not opened again as it stands.
        (None, Some(_)) => Some(line).filter(|line| line.len() <= 256),
        (None, None) => None,
    }
}

/// The place an earlier page ends before, as [`written`].
pub(super) fn cursor(text: &str) -> Option<ItemKey> {
    let mut parts = text.split('.').map(|part| part.parse().ok());
    let key = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(key)
}

fn written(key: ItemKey) -> String {
    format!("{}.{}.{}", key.0, key.1, key.2)
}

#[derive(Serialize)]
struct Summary {
    id: String,
    title: String,
    folder: String,
    model: String,
    state: &'static str,
    activity: String,
}

/// The tab list, with the server's `identity` (another run of Switch numbers its tabs from 1 again)
/// and when the reader's sign-in ends, in Unix seconds.
pub(super) fn list(tabs: &[Tab], identity: &str, expires: u64) -> Vec<u8> {
    let mut tabs: Vec<_> = tabs.iter().filter(|tab| !tab.closed()).collect();
    tabs.sort_by_key(|tab| match tab.state {
        "Waiting" => 0,
        "Running" => 1,
        _ => 2,
    });
    let mut json = format!("{{\"server\":\"{identity}\",\"expires\":{expires},\"tabs\":[").into_bytes();
    let start = json.len();
    for tab in tabs {
        let revision = tab.mask_revision();
        let tab_json = serde_json::to_vec(&tab.summary()).expect("summary serializes");
        if tab.mask_revision() != revision {
            continue;
        }
        if json.len() + tab_json.len() + 2 > MAX_RESPONSE {
            break;
        }
        if json.len() > start {
            json.push(b',');
        }
        json.extend(tab_json);
    }
    json.extend(b"]}");
    json
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    /// The phone may keep it for as long as the chat is the same.
    Done,
    /// The same, but in one of the [`RECENT`] messages.
    Recent,
    /// A tool call without its result, which is added to this item later.
    Call,
    /// Its text can still change, or its key can come to mean another item.
    Changing,
}

#[derive(Clone, PartialEq)]
struct Item {
    key: ItemKey,
    label: &'static str,
    text: String,
    state: State,
}

/// Its own for each run, so that a text's number says nothing about a key that only
/// [`Item::render`] finds in it.
static NUMBERS: LazyLock<RandomState> = LazyLock::new(RandomState::new);

impl Item {
    fn new(key: ItemKey, label: &'static str, text: String) -> Self {
        Self { key, label, text, state: State::Done }
    }

    fn changing(key: ItemKey, label: &'static str, text: String) -> Self {
        Self { state: State::Changing, ..Self::new(key, label, text) }
    }

    /// What names an item that can still change, as it is now. Without its text the phone would
    /// take the start of an answer for the whole of it.
    fn mark(&self) -> Option<String> {
        match self.state {
            State::Done | State::Recent => None,
            State::Call => Some(written(self.key)),
            State::Changing => Some(self.numbered()),
        }
    }

    /// Its key, with a number for its text.
    fn numbered(&self) -> String {
        format!("{}:{:x}", written(self.key), NUMBERS.hash_one((self.label, &self.text)))
    }

    fn render(&self, masked: &dyn Fn(&str) -> Option<String>) -> Rendered<'_> {
        let text = prefix(&self.text, MAX_TEXT);
        let tokens = if matches!(self.label, "Assistant" | "You" | "Compacted") {
            render::markdown(text)
        } else {
            vec![render::Token::Text(text.into())]
        };
        // A key written with Markdown's escapes is whole only now, or without its backslashes.
        let plain = render::plain(&tokens);
        let once = masked(&plain);
        let bare = render::without_escapes(once.as_deref().unwrap_or(&plain));
        let tokens = masked(&bare).or(once).map_or(tokens, |text| vec![render::Token::Text(text.into())]);
        Rendered { key: written(self.key), label: self.label, tokens, pending: self.mark() }
    }
}

#[derive(Serialize)]
struct Rendered<'a> {
    key: String,
    label: &'static str,
    tokens: Vec<render::Token<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pending: Option<String>,
}

fn activity(status: Option<&Status>) -> (&'static str, String) {
    let Some(status) = status else { return ("Opening", String::new()) };
    if !status.asks.is_empty() {
        ("Waiting", String::new())
    } else if matches!(status.run, RunState::Running | RunState::Stopping) {
        let activity = status
            .activity
            .steps
            .first()
            .map(|step| prefix(&step.title, 512))
            .filter(|s| !s.is_empty())
            .unwrap_or(if status.activity.writing { "Writing" } else { "Working" });
        ("Running", activity.into())
    } else if status.panels.children.iter().any(|child| child.state.active()) {
        ("Running", "Background work".into())
    } else if matches!(status.link, LinkState::Connecting | LinkState::Starting) {
        ("Opening", String::new())
    } else {
        ("Finished", String::new())
    }
}

fn card(ask: &Ask) -> Item {
    let mut text = String::new();
    let mut add = |line: &str| {
        if !line.is_empty() && text.len() < MAX_TEXT {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(prefix(line, MAX_TEXT - text.len()));
        }
    };
    let label = match ask {
        Ask::Permission(card) => {
            add(card.subagent.as_deref().unwrap_or_default());
            add(&card.action);
            add(card.message.as_deref().unwrap_or_default());
            for resource in &card.resources {
                add(resource);
            }
            "Permission"
        }
        Ask::Form(form) => {
            add(form.subagent.as_deref().unwrap_or_default());
            add(&form.title);
            add(&form.description);
            if let Some(fields) = &form.fields {
                for field in fields {
                    add(&field.title);
                    add(&field.description);
                    match &field.kind {
                        FieldKind::One { options, .. } | FieldKind::Many { options, .. } => {
                            for choice in options {
                                add(&choice.label);
                                add(&choice.description);
                            }
                        }
                        FieldKind::YesNo => add("Yes / No"),
                        FieldKind::Text => {}
                    }
                }
            }
            "Question"
        }
    };
    Item::new((0, 0, 0), label, text)
}

fn prefix(text: &str, bytes: usize) -> &str {
    &text[..text.floor_char_boundary(bytes.min(text.len()))]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latest_hundred_and_earlier_page_use_exclusive_cursors() {
        let items: Vec<_> = (1..=202).map(|n| Item::new((n, 0, 0), "Assistant", format!("Message {n}"))).collect();
        let page: serde_json::Value =
            serde_json::from_slice(&encode_page(&items, None, "first", 0, &|_| None)).unwrap();
        let latest = page["items"].as_array().unwrap();
        assert_eq!(latest.len(), 100);
        assert_eq!(latest[0]["key"], "103.0.0");
        assert_eq!(latest[99]["key"], "202.0.0");
        assert_eq!((&page["start"], &page["previous"]), (&"1.0.0".into(), &"102.0.0".into()));
        let page: serde_json::Value =
            serde_json::from_slice(&encode_page(&items, cursor("103.0.0"), "first", 0, &|_| None)).unwrap();
        assert_eq!(page["items"][0]["key"], "3.0.0");
        assert_eq!(page["items"][99]["key"], "102.0.0");
        assert_eq!(page["previous"], "2.0.0");
        let page: serde_json::Value =
            serde_json::from_slice(&encode_page(&items, cursor("3.0.0"), "first", 0, &|_| None)).unwrap();
        assert_eq!((&page["start"], &page["previous"]), (&"1.0.0".into(), &serde_json::Value::Null));
    }

    #[test]
    fn a_page_names_the_calls_that_wait_before_it() {
        let mut items: Vec<_> = (1..=150).map(|n| Item::new((n, 0, 0), "Tool", "Bash".into())).collect();
        items[4].state = State::Call;
        let page = encode_page(&items, None, "first", 0, &|_| None);
        let page: serde_json::Value = serde_json::from_slice(&page).unwrap();
        assert_eq!((&page["waiting"], &page["items"][0]["key"]), (&serde_json::json!(["5.0.0"]), &"51.0.0".into()));
    }

    #[test]
    fn encoded_page_respects_byte_limit_even_with_json_escaping() {
        let items: Vec<_> = (1..=100).map(|n| Item::new((n, 0, 0), "Tool", "\u{1}".repeat(MAX_TEXT))).collect();
        let body = encode_page(&items, None, "first", 0, &|_| None);
        assert!(body.len() <= MAX_RESPONSE);
        let page: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(!page["previous"].is_null());
        assert!(!page["items"].as_array().unwrap().is_empty());
        assert!(page["items"].as_array().unwrap().len() < PAGE_ITEMS);
    }

    #[test]
    fn a_long_message_goes_on_in_more_items_with_its_code_block() {
        let prose: String = (0..700).map(|n| format!("Paragraph {n} says something about the work.\n\n")).collect();
        let code: String = (0..1500).map(|n| format!("let line_{n} = {n}; // a line of code\n")).collect();
        let text = format!("{prose}```rust\n{code}```\n\nThe very end.");
        let whole = pieces(text.clone());
        assert!(whole.len() >= 3);
        assert!(whole.iter().all(|piece| piece.len() <= MAX_TEXT));
        assert!(whole.last().unwrap().ends_with("The very end."));
        let all = whole.concat();
        for line in text.lines().filter(|line| line.contains("Paragraph") || line.contains("line_")) {
            assert_eq!(all.lines().filter(|found| *found == line).count(), 1, "{line}");
        }
        for piece in &whole {
            let tokens = serde_json::to_value(render::markdown(piece)).unwrap();
            let outside = tokens.as_array().unwrap().windows(2).any(|pair| {
                pair[0] == serde_json::json!({"kind": "open", "value": "p"})
                    && pair[1]["value"].as_str().is_some_and(|text| text.contains("line_"))
            });
            assert!(!outside, "code outside a code block");
        }
        // More text at the end leaves the pieces before it alone.
        let longer = pieces(format!("{text} And more."));
        assert_eq!(longer[..whole.len() - 1], whole[..whole.len() - 1]);
        // No line ends to cut at.
        let line = "é".repeat(MAX_TEXT);
        assert_eq!(pieces(line.clone()).concat(), line);
        assert_eq!(pieces("short".into()), ["short"]);
    }

    #[test]
    fn long_streaming_text_is_all_there_and_a_key_across_a_cut_stays_masked() {
        use claude_switch_agent::{Config, Format, Secret};

        let scratch = crate::testing::Scratch::created("remote-long");
        let secret = Secret::new("fixture-secret-12345");
        let mut config = Config::new(Format::Anthropic, "http://127.0.0.1:1", secret.clone(), "model");
        config.claude_home = None;
        config.cwd = scratch.to_path_buf();
        let session = Arc::new(Session::open("remote-long", config, Default::default(), Arc::new(|| {})).unwrap());
        session.protect_key(&secret);
        let text = format!("{}fixture-secret-12345{}the newest words", "x".repeat(PIECE - 7), "y".repeat(MAX_TEXT));
        let items = Parent::new(&session, &[("m".into(), text, false)], std::iter::empty()).items();
        assert!(items.len() >= 3);
        assert!(items.iter().all(|item| !item.text.contains("fixture") && !item.text.contains("12345")));
        assert!(items.last().unwrap().text.ends_with("the newest words"));

        let card = clipped(&session, &format!("{}fixture-secret-12345", "z".repeat(MAX_TEXT - CUT.len() - 7)));
        assert!(card.ends_with(CUT) && card.len() <= MAX_TEXT && !card.contains("fixture"));
        assert_eq!(clipped(&session, "git status"), "git status");
    }

    /// A chat with one turn for each of `answers`.
    fn talked(
        folder: &crate::testing::Scratch,
        answers: &[&str],
    ) -> (claude_switch_agent::fake::FakeModel, Arc<Session>) {
        use claude_switch_agent::fake::{self, FakeModel, Tokens};
        use claude_switch_agent::{Config, Format, Secret};

        let turns = answers.iter().map(|answer| fake::anthropic_turn(&[answer], &[], Tokens::default()));
        let model = FakeModel::start(turns.collect());
        let mut config =
            Config::new(Format::Anthropic, format!("{}/v1", model.url), Secret::new("key-of-a-test"), "model");
        config.claude_home = None;
        config.cwd = folder.to_path_buf();
        let session = Arc::new(Session::open("remote-talk", config, Default::default(), Arc::new(|| {})).unwrap());
        for n in 1..=answers.len() {
            say(&session, &format!("Question {n}"));
        }
        (model, session)
    }

    fn say(session: &Session, prompt: &str) {
        use std::time::{Duration, Instant};

        session.send(prompt);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !session.drain().iter().any(|event| matches!(event, claude_switch_agent::Event::Idle(_))) {
            assert!(Instant::now() < deadline, "the turn did not end");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// `app.js` keeps what is not marked for as long as the chat is open, and what is marked only
    /// while `waiting` names it with the same text.
    #[test]
    fn what_can_still_change_is_marked_with_what_it_says_now() {
        let scratch = crate::testing::Scratch::created("remote-marks");
        let (_model, session) = talked(&scratch, &["First.", "Second."]);
        let marks = |live: &str| {
            let notices = [(Some(1), "Placed"), (None, "Not placed")];
            let tab = Tab {
                parent: Some(Parent::new(&session, &[("m".into(), live.into(), false)], notices.into_iter())),
                notice: Some("Busy".into()),
                cards: vec![Item::new((0, 0, 0), "Permission", "Bash".into())],
                ..Tab::sample(1)
            };
            let page: serde_json::Value = serde_json::from_slice(&tab.page(None, "test", &Kept::default())).unwrap();
            let marks: Vec<_> = page["items"].as_array().unwrap().iter().map(|item| item["pending"].clone()).collect();
            let waiting: Vec<_> = marks.iter().filter(|mark| !mark.is_null()).cloned().collect();
            assert_eq!(page["waiting"], serde_json::Value::from(waiting));
            // The final ones of the newest messages: a phone that slept may not know that they came.
            let recent = page["recent"].as_array().unwrap();
            let keys: Vec<_> = recent.iter().map(|mark| mark.as_str().unwrap().split(':').next().unwrap()).collect();
            assert_eq!(keys, ["1.0.0", "3.0.0", "4.0.0"]);
            marks
        };
        let half = marks("Half of");
        // Two questions with their answers, of which the last can still grow. The first notice comes
        // after the first question.
        let marked: Vec<_> = half.iter().map(|mark| !mark.is_null()).collect();
        assert_eq!(marked, [false, true, false, false, true, true, true, true, true]);
        let whole = marks("Half of it");
        let changed: Vec<_> = half.iter().zip(&whole).map(|(half, whole)| half != whole).collect();
        assert_eq!(changed, [false, false, false, false, false, false, true, false, false]);
    }

    #[test]
    fn a_chat_is_built_again_only_when_its_messages_its_keys_or_its_undo_change() {
        let scratch = crate::testing::Scratch::created("remote-kept");
        let (model, session) = talked(&scratch, &["It is fixture-secret-12345", "Second."]);
        let kept = Kept::default();
        let page = |live: &str| {
            let parent = Some(Parent::new(&session, &[("m".into(), live.into(), false)], std::iter::empty()));
            let tab = Tab { parent, ..Tab::sample(1) };
            let page = tab.page(None, "test", &kept);
            assert_eq!(page, tab.page(None, "test", &Kept::default()), "as one built anew");
            (String::from_utf8(page).unwrap(), kept.0.lock().unwrap().clone().unwrap())
        };
        let (first, built) = page("Half");
        assert!(first.contains("fixture-secret-12345"));
        let (longer, again) = page("Half of it");
        assert!(longer.contains("Half of it") && Arc::ptr_eq(&built, &again), "only the answer went on");

        model.push(claude_switch_agent::fake::anthropic_turn(&["Third."], &[], Default::default()));
        say(&session, "Question 3");
        let (more, again) = page("Half of it");
        assert!(more.contains("Third.") && !Arc::ptr_eq(&built, &again));

        session.protect_key(&claude_switch_agent::Secret::new("fixture-secret-12345"));
        let (masked, again) = page("Half of it");
        assert!(!masked.contains("fixture") && again.items.iter().all(|item| !item.text.contains("fixture")));

        let id = session.shown_text()[2].message_id.clone().unwrap();
        session.stage_undo(&id, false).unwrap();
        let (undone, _) = page("Half of it");
        assert!(undone.contains("Question 1") && !undone.contains("Question 2") && !undone.contains("Half"));
    }

    /// The mark an answer had as the last message is among the final ones once more was said.
    #[test]
    fn a_final_answer_is_named_as_the_phone_has_it() {
        let scratch = crate::testing::Scratch::created("remote-final");
        let (model, session) = talked(&scratch, &["First."]);
        let page = || {
            let page = Tab::of(1, &session).page(None, "test", &Kept::default());
            serde_json::from_slice::<serde_json::Value>(&page).unwrap()
        };
        let mark = page()["items"][1]["pending"].clone();
        assert!(mark.is_string());
        model.push(claude_switch_agent::fake::anthropic_turn(&["Second."], &[], Default::default()));
        say(&session, "Question 2");
        let page = page();
        assert!(page["items"][1]["pending"].is_null() && page["recent"].as_array().unwrap().contains(&mark), "{page}");
    }

    fn unsaved(id: &str, anchor: &str, text: &str, thought: bool) -> Unsaved {
        Unsaved { id: id.into(), anchor: anchor.into(), text: text.into(), thought }
    }

    /// The session keeps what a failed turn wrote before the window publishes its next copy.
    #[test]
    fn a_failed_answer_is_shown_once_while_the_windows_copy_has_it_too() {
        let scratch = crate::testing::Scratch::created("remote-twice");
        let (_model, session) = talked(&scratch, &["First."]);
        let anchor = session.shown_text().last().unwrap().message_id.clone().unwrap();
        let live = [("m".into(), "Let me see".into(), true), ("m".into(), "Half of it".into(), false)];
        let parent = Parent::new(&session, &live, std::iter::empty());
        let shown = || {
            let items = parent.items().into_iter().skip(2);
            items.map(|item| (item.key.0, item.label, item.text)).collect::<Vec<_>>()
        };
        let text = |at: usize, label, text: &str| (at, label, text.to_owned());
        assert_eq!(shown(), [text(4, "Reasoning", "Let me see"), text(4, "Assistant", "Half of it")]);
        // Only the reasoning of it: the answer is still the live one.
        session.keep_unsaved(vec![unsaved("m", &anchor, "Let me see", true)], "It failed".into());
        assert_eq!(shown(), [text(3, "Reasoning", "Let me see"), text(4, "Assistant", "Half of it")]);
        session.keep_unsaved(vec![unsaved("m", &anchor, "Half of it", false)], "It failed".into());
        assert_eq!(shown(), [text(3, "Reasoning", "Let me see"), text(3, "Assistant", "Half of it")]);
    }

    #[test]
    fn a_chat_with_an_unsaved_answer_is_not_built_again_for_each_read() {
        let scratch = crate::testing::Scratch::created("remote-unsaved");
        let (model, session) = talked(&scratch, &["First.", "Second."]);
        let ids: Vec<_> = session.shown_text().iter().map(|item| item.message_id.clone().unwrap()).collect();
        let pieces = vec![
            unsaved("half", &ids[1], "Half of it", false),
            unsaved("gone", "undone", "Nowhere", false),
            unsaved(&ids[3], &ids[2], "Stored since", false),
        ];
        session.keep_unsaved(pieces, "It failed".into());
        let kept = Kept::default();
        let read = || {
            let page = Tab::of(1, &session).page(None, "test", &kept);
            let page: serde_json::Value = serde_json::from_slice(&page).unwrap();
            let texts = page["items"].as_array().unwrap().iter();
            let texts: Vec<_> = texts.map(|item| item["tokens"].to_string()).collect();
            (texts, kept.0.lock().unwrap().clone().unwrap())
        };
        let (texts, built) = read();
        let at = |text: &str| texts.iter().position(|tokens| tokens.contains(text));
        assert_eq!((at("First."), at("Half of it"), at("Question 2")), (Some(1), Some(2), Some(3)));
        assert_eq!((texts.len(), at("Nowhere"), at("Stored since")), (5, None, None));
        // What places the pieces is of the same moment as the messages it is kept with.
        assert!(Arc::ptr_eq(&built, &read().1));
        // Nor does such a read ask for the messages, which the agent may be writing.
        std::thread::scope(|scope| {
            let agent = session.hold_conversation();
            let (done, end) = std::sync::mpsc::channel();
            let (tab, kept) = (Tab::of(1, &session), &kept);
            scope.spawn(move || done.send(tab.page(None, "test", kept).len()));
            let page = end.recv_timeout(std::time::Duration::from_secs(5));
            drop(agent);
            assert!(page.expect("it waits for the agent") > 0);
        });
        model.push(claude_switch_agent::fake::anthropic_turn(&["Third."], &[], Default::default()));
        say(&session, "Question 3");
        let (texts, again) = read();
        assert!(!Arc::ptr_eq(&built, &again) && texts.len() == 7 && texts[2].contains("Half of it"));
    }

    #[test]
    fn a_read_that_panicked_leaves_the_chat_readable() {
        let scratch = crate::testing::Scratch::created("remote-panic");
        let (_model, session) = talked(&scratch, &["First."]);
        let kept = Kept::default();
        std::thread::scope(|scope| {
            let read = scope.spawn(|| {
                let _held = kept.0.lock();
                std::panic::resume_unwind(Box::new("while a chat is read"));
            });
            assert!(read.join().is_err());
        });
        assert!(kept.0.is_poisoned());
        let page = String::from_utf8(Tab::of(1, &session).page(None, "test", &kept)).unwrap();
        assert!(page.contains("First."));
    }

    #[test]
    fn the_list_names_the_folder_of_a_native_tab() {
        use crate::{source::Source, state::AppState, tabs::NewTab, term::Term};

        let mut app = AppState::new(Source::Demo, Some(false), Default::default());
        let new = NewTab { label: "native".into(), color: [0; 3], session: None, account: None };
        let id = app.tabs.open(new, Term::empty((8, 4)));
        let tab = app.tabs.get_mut(id).unwrap();
        tab.folder = Some("the-project".into());
        assert!(tab.cwd.is_none());
        assert_eq!(Tab::read(tab).folder, "the-project");
    }

    #[test]
    fn a_prompt_with_only_pictures_says_so() {
        use claude_switch_agent::fake::{self, FakeModel, Tokens};
        use claude_switch_agent::{Config, Event, Format, Prompt, Secret};
        use std::time::{Duration, Instant};

        let scratch = crate::testing::Scratch::created("remote-picture");
        let model = FakeModel::start(vec![fake::anthropic_turn(&["a red dot"], &[], Tokens::default())]);
        let mut config =
            Config::new(Format::Anthropic, format!("{}/v1", model.url), Secret::new("key-of-a-test"), "model");
        config.claude_home = None;
        config.cwd = scratch.to_path_buf();
        let session = Arc::new(Session::open("remote-picture", config, Default::default(), Arc::new(|| {})).unwrap());
        let picture = ("image/png".to_owned(), "iVBORw0KGgo=".to_owned());
        session.send(Prompt { text: String::new(), pictures: vec![picture.clone(), picture] });
        let deadline = Instant::now() + Duration::from_secs(10);
        while !session.drain().iter().any(|event| matches!(event, Event::Idle(_))) {
            assert!(Instant::now() < deadline, "the turn did not end");
            std::thread::sleep(Duration::from_millis(10));
        }
        let items = Parent::new(&session, &[], std::iter::empty()).items();
        assert_eq!((items[0].label, items[0].text.as_str()), ("You", "2 pictures"));
    }

    /// Stop saves what was written so far, and that is what the phone reads from then on.
    #[test]
    fn an_answer_that_ends_inside_a_key_does_not_show_the_part() {
        use claude_switch_agent::fake::{self, FakeModel, Tokens};
        use claude_switch_agent::{Config, Event, Format, Secret};
        use std::time::{Duration, Instant};

        let scratch = crate::testing::Scratch::created("remote-stopped");
        let model = FakeModel::start(vec![
            fake::anthropic_turn(&["The key is fixture-sec"], &[], Tokens::default()),
            fake::anthropic_turn(&[r"Escaped it is fixture\-sec"], &[], Tokens::default()),
        ]);
        let secret = Secret::new("fixture-secret-12345");
        let mut config = Config::new(Format::Anthropic, format!("{}/v1", model.url), secret.clone(), "model");
        config.claude_home = None;
        config.cwd = scratch.to_path_buf();
        let session = Arc::new(Session::open("remote-stopped", config, Default::default(), Arc::new(|| {})).unwrap());
        session.protect_key(&secret);
        for prompt in ["What is it?", "And escaped?"] {
            session.send(prompt);
            let deadline = Instant::now() + Duration::from_secs(10);
            while !session.drain().iter().any(|event| matches!(event, Event::Idle(_))) {
                assert!(Instant::now() < deadline, "the turn did not end");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let parent = Parent::new(&session, &[], std::iter::empty());
        let items = parent.items();
        assert_eq!((items[1].label, items[1].text.as_str()), ("Assistant", "The key is "));
        let page = Tab { parent: Some(parent), ..Tab::sample(1) }.page(None, "first", &Kept::default());
        let page = String::from_utf8(page).unwrap();
        assert!(page.contains("Escaped it is") && !page.contains("fixture"), "{page}");

        // What stands beside the messages can be cut inside the key too, with a mark or without.
        let tab = Tab {
            title: "fixture-sec… and more".into(),
            folder: "/work/fixture-sec".into(),
            model: "fixture-secre".into(),
            activity: "Bash: echo fixture-secr… in the background".into(),
            notice: Some("Not sent: fixture-secret [line cut]".into()),
            parent: Some(Parent::new(&session, &[], std::iter::empty())),
            ..Tab::sample(1)
        };
        let list = String::from_utf8(list(std::slice::from_ref(&tab), "run", 0)).unwrap();
        assert!(list.contains("/work/") && list.contains("in the background"), "{list}");
        assert!(!list.contains("fixture"), "{list}");
        let page = String::from_utf8(tab.page(None, "first", &Kept::default())).unwrap();
        assert!(page.contains("Not sent") && !page.contains("fixture"), "{page}");
        // At this list's own cut not even a few letters of it are left.
        let folder = format!("{}fixt", "x".repeat(1020));
        let shown = Tab { folder, ..tab }.summary().folder;
        assert!(shown.starts_with('x') && !shown.contains('f'), "{shown}");

        // The cut for a long text falls into the mark a tool left after a part of the key.
        let most = MAX_TEXT - CUT.len();
        let text = format!("{}fixture-sec [line cut] and more", "x".repeat(most - 15));
        assert!(!clipped(&session, &text).contains("fixture"));

        // The phone's own cut falls into a key written with Markdown's escapes.
        let text = clipped(&session, &format!(r"{}fixture\-secret\-12345 and more", "x".repeat(most - 13)));
        let hide = |text: &str| Some(session.mask_ended_text(text)).filter(|clean| clean != text);
        let page = encode_page(&[Item::new((1, 0, 0), "Tool", text)], None, "first", 0, &hide);
        let page = String::from_utf8(page).unwrap();
        assert!(page.contains("Cut here") && !page.contains("fixture"), "{}", &page[page.len() - 120..]);
    }

    #[test]
    fn a_key_written_with_markdown_escapes_is_hidden() {
        let hide = |text: &str| text.contains("gsk_abc_12345").then(|| text.replace("gsk_abc_12345", "[key]"));
        for text in [r"It is gsk\_abc\_12345, **really**.", "It is gsk&#95;abc_12345, **really**."] {
            let page = encode_page(&[Item::new((1, 0, 0), "Assistant", text.into())], None, "first", 0, &hide);
            let page: serde_json::Value = serde_json::from_slice(&page).unwrap();
            assert_eq!(
                page["items"][0]["tokens"],
                serde_json::json!([{"kind": "text", "value": "It is [key], really."}])
            );
        }
    }

    /// WebFetch writes a page's text as Markdown, and a tool's text is shown as it is.
    #[test]
    fn a_key_with_markdown_escapes_is_hidden_in_a_tools_text() {
        let hide = |text: &str| text.contains("gsk_abc_12345").then(|| text.replace("gsk_abc_12345", "[key]"));
        let shown = |label, text: &str| {
            let page = encode_page(&[Item::new((1, 0, 0), label, text.into())], None, "first", 0, &hide);
            serde_json::from_slice::<serde_json::Value>(&page).unwrap()["items"][0]["tokens"].clone()
        };
        let text = |text: &str| serde_json::json!([{"kind": "text", "value": text}]);
        assert_eq!(shown("Tool", r"It is gsk\_abc\_12345."), text("It is [key]."));
        assert_eq!(shown("Tool", r#"{"text": "gsk\\_abc\\_12345"}"#), text(r#"{"text": "[key]"}"#));
        assert_eq!(shown("Assistant", r"`gsk\_abc\_12345`"), text("[key]"));
        assert_eq!(shown("Tool", r"C:\_work\-a\b"), text(r"C:\_work\-a\b"), "other text stays as it is");
    }

    #[test]
    fn a_message_keeps_its_lines_when_a_key_is_hidden_in_it() {
        let hide = |text: &str| text.contains("gsk_abc_12345").then(|| text.replace("gsk_abc_12345", "[key]"));
        let text = "First.\n\n- one\n- two\n\nIt is gsk\\_abc\\_12345";
        let page = encode_page(&[Item::new((1, 0, 0), "Assistant", text.into())], None, "first", 0, &hide);
        let page: serde_json::Value = serde_json::from_slice(&page).unwrap();
        assert_eq!(page["items"][0]["tokens"][0]["value"], "First.\none\ntwo\nIt is [key]");
    }

    #[test]
    fn the_phone_does_not_keep_a_closed_tabs_session() {
        use claude_switch_agent::{Config, Format, Secret};

        let scratch = crate::testing::Scratch::created("remote-closed");
        let mut config = Config::new(Format::Anthropic, "http://127.0.0.1:1", Secret::new("key-of-a-test"), "model");
        config.claude_home = None;
        config.cwd = scratch.to_path_buf();
        let session = Arc::new(Session::open("remote-closed", config, Default::default(), Arc::new(|| {})).unwrap());
        let live = [("m".into(), "still here".into(), false)];
        let parent = Some(Parent::new(&session, &live, std::iter::empty()));
        let tab = Tab { parent, ..Tab::sample(7) };
        assert_eq!(Arc::strong_count(&session), 1);
        assert!(String::from_utf8(tab.page(None, "test", &Kept::default())).unwrap().contains("still here"));
        assert!(String::from_utf8(list(std::slice::from_ref(&tab), "run", 9)).unwrap().contains("\"7\""));
        drop(session);
        assert!(tab.page(None, "test", &Kept::default()).is_empty());
        assert_eq!(list(&[tab], "run", 9), br#"{"server":"run","expires":9,"tabs":[]}"#);
    }

    #[test]
    fn partial_keys_are_withheld_from_parent_snapshots_and_full_keys_are_masked() {
        use claude_switch_agent::{Config, Format, Secret};

        let scratch = crate::testing::Scratch::created("remote-mask");
        let secret = Secret::new("fixture-secret-12345");
        let mut config = Config::new(Format::Anthropic, "http://127.0.0.1:1", secret.clone(), "model");
        config.claude_home = None;
        config.cwd = scratch.to_path_buf();
        let session = Arc::new(Session::open("remote-mask", config, Default::default(), Arc::new(|| {})).unwrap());
        session.protect_key(&secret);

        for (notice, shown) in [
            ("Read the file of f", "Read the file of f"),
            ("It was fixture-secret-12345", "It was ********************"),
            ("Stopped at fixture-sec", "Stopped at "),
        ] {
            assert_eq!(Parent::new(&session, &[], std::iter::once((None, notice))).items()[0].text, shown);
        }

        let mut tab = Tab { title: "fixture-secret-12345".into(), ..Tab::sample(1) };
        tab.parent =
            Some(Parent::new(&session, &[("m".into(), "hello fixture-sec".into(), false)], std::iter::empty()));
        assert_eq!(tab.parent.as_ref().unwrap().items()[0].text, "hello ");
        let partial = String::from_utf8(tab.page(None, "test", &Kept::default())).unwrap();
        assert!(partial.contains(r#""value":"hello""#), "{partial}");
        assert!(!partial.contains("fixture"));
        tab.parent = Some(Parent::new(
            &session,
            &[("m".into(), "hello fixture-secret-12345 world".into(), false)],
            std::iter::empty(),
        ));
        let full = String::from_utf8(tab.page(None, "test", &Kept::default())).unwrap();
        assert!(full.contains("world"));
        assert!(!full.contains("fixture"));
        assert!(!String::from_utf8(list(&[tab], "run", 9)).unwrap().contains("fixture"));
    }
}
