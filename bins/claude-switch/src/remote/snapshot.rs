use std::collections::HashSet;
use std::sync::{Arc, Weak};

use claude_switch_agent::{Session, shown::ShownKind};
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

#[derive(PartialEq, Eq)]
pub(super) struct Revision {
    history: u64,
    mask: usize,
    pub(super) undo: Option<String>,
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
        let folder = tab.cwd.as_deref().map(|path| prefix(&path.to_string_lossy(), 1024).into()).unwrap_or_default();
        let (state, activity) = activity(status);
        let model = status
            .and_then(|status| status.model.as_ref())
            .map(|model| prefix(&claude_switch_core::config::shown_model(&model.id), 256).into())
            .unwrap_or_default();
        let notice = status.and_then(|status| status.notice.as_deref()).map(|text| prefix(text, MAX_TEXT).into());
        let cards = status.into_iter().flat_map(|status| &status.asks).take(16).map(card).collect();
        Self { id: tab.id, title, folder, model, state, activity, notice, cards, parent }
    }

    fn mask(&self, text: &str, limit: usize) -> String {
        self.session().map_or_else(String::new, |session| {
            if text.len() >= limit - 3 { session.mask_stream_text(text) } else { session.mask_text(text) }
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
    pub(super) fn renamed(id: u64, title: &str) -> Self {
        Self { title: title.into(), ..Self::sample(id) }
    }

    pub(super) fn version(&self) -> Option<Revision> {
        self.session().map(|session| Revision {
            history: session.version(),
            mask: session.mask_revision(),
            undo: session.staged_message_id(),
        })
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
        self.session().and_then(|session| session.title()).map(|title| prefix(&title, 1024).to_owned()).unwrap_or_else(
            || {
                let title = self.mask(&self.title, 1024);
                if title.is_empty() { "Native tab".into() } else { title }
            },
        )
    }

    pub(super) fn page(&self, before: Option<ItemKey>, generation: &str) -> Vec<u8> {
        // Kept for the whole read, so the tab's end cannot leave half a page.
        let session = self.session();
        if self.parent.is_some() && session.is_none() {
            return Vec::new();
        }
        // If new keys were registered during the read, rebuild or let the next request try again.
        for _ in 0..2 {
            let revision = self.mask_revision();
            let page = self.build_page(before, generation);
            if self.mask_revision() == revision {
                return page;
            }
        }
        Vec::new()
    }

    fn build_page(&self, before: Option<ItemKey>, generation: &str) -> Vec<u8> {
        let session = self.session();
        let mut items = self.parent.as_ref().map(Parent::items).unwrap_or_default();
        let status_items = items.last().map_or(1, |item| item.key.0 + 1);
        if let Some(text) = &self.notice {
            items.push(Item::new((status_items, 0, 0), "Notice", self.mask(text, MAX_TEXT)));
        }
        for (i, card) in self.cards.iter().enumerate() {
            let text = session.as_ref().map(|session| clipped(session, &card.text)).unwrap_or_default();
            items.push(Item::new((status_items, i + 1, 0), card.label, text));
        }
        let masked = |text: &str| {
            let clean = session.as_ref()?.mask_ended_text(text);
            (clean != text).then_some(clean)
        };
        encode_page(&items, before, generation, self.mask_revision(), &masked)
    }
}

/// `masked` gives a text without its keys, if it has any. `waiting` in the page names every tool
/// call without a result, also those before it: the phone may still show them that way.
fn encode_page(
    items: &[Item],
    before: Option<ItemKey>,
    generation: &str,
    mask: usize,
    masked: &dyn Fn(&str) -> Option<String>,
) -> Vec<u8> {
    let mut page = Vec::new();
    let mut bytes = 256;
    let mut earlier = None;
    let mut candidates = items.iter().rev().filter(|item| before.is_none_or(|before| item.key < before));
    for item in candidates.by_ref().take(PAGE_ITEMS) {
        let encoded = serde_json::to_vec(&item.render(masked)).expect("item serializes");
        if bytes + encoded.len() + 1 > MAX_RESPONSE {
            earlier = page.last().map(|(key, _)| *key);
            break;
        }
        bytes += encoded.len() + 1;
        page.push((item.key, encoded));
    }
    if earlier.is_none() && candidates.next().is_some() {
        earlier = page.last().map(|(key, _)| *key);
    }
    let waiting: Vec<_> =
        items.iter().filter(|item| item.pending).map(|item| format!("\"{}\"", written(item.key))).collect();
    let mut json = format!(
        "{{\"generation\":\"{generation}\",\"mask\":{mask},\"waiting\":[{}],\"earlier\":{},\"items\":[",
        waiting.join(","),
        earlier.map_or_else(|| "null".into(), |key| format!("\"{}\"", written(key))),
    )
    .into_bytes();
    for (i, (_, item)) in page.into_iter().rev().enumerate() {
        if i > 0 {
            json.push(b',');
        }
        json.extend(item);
    }
    json.extend(b"]}");
    json
}

impl Parent {
    #[cfg(test)]
    pub(crate) fn tool_text(&self) -> Vec<String> {
        self.items().into_iter().filter(|row| row.label == "Tool").map(|row| row.text).collect()
    }

    fn items(&self) -> Vec<Item> {
        let Some(session) = self.session.upgrade() else { return Vec::new() };
        let staged = session.staged_message_id();
        let shown = session.shown_text();
        let hidden = staged.as_ref().and_then(|undo| {
            shown.iter().find(|item| item.message_id.as_deref() == Some(undo.as_str())).map(|item| item.message)
        });
        let known: HashSet<_> = shown.iter().filter_map(|item| item.message_id.as_deref()).collect();
        let end = shown.last().map_or(0, |item| item.message + 1);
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
                ShownKind::Error(text) => error(text),
                ShownKind::Compacted(text) => ("Compacted", text.clone()),
                ShownKind::Background(text) => ("Background", text.clone()),
                ShownKind::Tool { name, input, result, exit_code, .. } => {
                    let mut text = format!("{name}\n{}", serde_json::to_string_pretty(input).unwrap_or_default());
                    if let Some((output, failed)) = result {
                        if let Some(code) = exit_code {
                            text.push_str(&format!("\n\nExit code {code}\n"));
                        } else {
                            text.push_str(if *failed { "\n\nError\n" } else { "\n\nResult\n" });
                        }
                        text.push_str(output);
                    }
                    ("Tool", text)
                }
            };
            let (message, block) = (item.message + 1, item.block);
            if label == "Tool" {
                let pending = matches!(&item.kind, ShownKind::Tool { result: None, .. });
                items.push(Item { pending, ..Item::new((message, block, 0), label, clipped(&session, &text)) });
            } else {
                // Whole keys are masked already, so no cut can fall into one. An answer that was
                // stopped may end inside a key.
                push_whole(&mut items, (message, block), label, session.mask_ended_text(&text));
            }
        }
        if hidden.is_none() {
            for (i, (id, text, thought)) in self.live.iter().enumerate() {
                if !known.contains(id.as_str()) {
                    let label = if *thought { "Reasoning" } else { "Assistant" };
                    push_whole(&mut items, (end + 1, i), label, session.mask_stream_text(text));
                }
            }
        }

        let (unsaved, _) = session.preview_unsaved();
        for (i, piece) in unsaved.into_iter().enumerate() {
            let offset = shown
                .iter()
                .find(|item| item.message_id.as_deref() == Some(piece.anchor.as_str()))
                .map_or(end, |item| item.message + 1);
            if hidden.is_none_or(|start| offset <= start) {
                let label = if piece.thought { "Reasoning" } else { "Assistant" };
                push_whole(&mut items, (offset, usize::MAX / 4 + i), label, session.mask_ended_text(&piece.text));
            }
        }
        for (i, (at, notice)) in self.notices.iter().enumerate() {
            let at = at.map_or(end, |at| at as usize);
            if hidden.is_none_or(|start| at <= start) {
                // `new` may have cut a long one.
                let cut = notice.len() >= MAX_TEXT - 3;
                let text = if cut { session.mask_stream_text(notice) } else { session.mask_ended_text(notice) };
                items.push(Item::new((at, usize::MAX / 2 + i, 0), "Notice", text));
            }
        }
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

/// An error's label and text. The stop at Switch's own limit is none, as in the window.
fn error(text: &str) -> (&'static str, String) {
    if claude_switch_agent::is_limit(text) {
        ("Notice", crate::native_chat::TURN_LIMIT.to_owned())
    } else {
        ("Error", text.to_owned())
    }
}

/// Adds all of a message, a long one in several items.
fn push_whole(items: &mut Vec<Item>, (message, block): (usize, usize), label: &'static str, text: String) {
    for (piece, text) in pieces(text).into_iter().enumerate() {
        items.push(Item::new((message, block, piece), label, text));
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

/// The tab list, with the server's `identity`: another run of Switch numbers its tabs from 1 again.
pub(super) fn list(tabs: &[Tab], identity: &str) -> Vec<u8> {
    let mut tabs: Vec<_> = tabs.iter().filter(|tab| !tab.closed()).collect();
    tabs.sort_by_key(|tab| match tab.state {
        "Waiting" => 0,
        "Running" => 1,
        _ => 2,
    });
    let mut json = format!("{{\"server\":\"{identity}\",\"tabs\":[").into_bytes();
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

#[derive(Clone, PartialEq)]
struct Item {
    key: ItemKey,
    label: &'static str,
    text: String,
    /// A tool call without its result, which is added to this item later.
    pending: bool,
}

impl Item {
    fn new(key: ItemKey, label: &'static str, text: String) -> Self {
        Self { key, label, text, pending: false }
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
        Rendered { key: written(self.key), label: self.label, tokens, pending: self.pending }
    }
}

#[derive(Serialize)]
struct Rendered<'a> {
    key: String,
    label: &'static str,
    tokens: Vec<render::Token<'a>>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pending: bool,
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
        assert_eq!(page["earlier"], "103.0.0");
        let page: serde_json::Value =
            serde_json::from_slice(&encode_page(&items, cursor("103.0.0"), "first", 0, &|_| None)).unwrap();
        assert_eq!(page["items"][0]["key"], "3.0.0");
        assert_eq!(page["items"][99]["key"], "102.0.0");
        assert_eq!(page["earlier"], "3.0.0");
    }

    #[test]
    fn a_page_names_the_calls_that_wait_before_it() {
        let mut items: Vec<_> = (1..=150).map(|n| Item::new((n, 0, 0), "Tool", "Bash".into())).collect();
        items[4].pending = true;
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
        assert!(!page["earlier"].is_null());
        assert!(!page["items"].as_array().unwrap().is_empty());
        assert!(page["items"].as_array().unwrap().len() < PAGE_ITEMS);
    }

    #[test]
    fn the_call_limit_is_a_notice_and_other_errors_stay_errors() {
        let recorded =
            "I've reached the maximum number of actions I can do without user input. Would you like me to continue?";
        assert_eq!(error(recorded), ("Notice", crate::native_chat::TURN_LIMIT.to_owned()));
        assert_eq!(error("overloaded"), ("Error", "overloaded".to_owned()));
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
        let page = Tab { parent: Some(parent), ..Tab::sample(1) }.page(None, "first");
        let page = String::from_utf8(page).unwrap();
        assert!(page.contains("Escaped it is") && !page.contains("fixture"), "{page}");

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
        assert!(String::from_utf8(tab.page(None, "test")).unwrap().contains("still here"));
        assert!(String::from_utf8(list(std::slice::from_ref(&tab), "run")).unwrap().contains("\"7\""));
        drop(session);
        assert!(tab.page(None, "test").is_empty());
        assert_eq!(list(&[tab], "run"), br#"{"server":"run","tabs":[]}"#);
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
        let partial = String::from_utf8(tab.page(None, "test")).unwrap();
        assert!(partial.contains(r#""value":"hello""#), "{partial}");
        assert!(!partial.contains("fixture"));
        tab.parent = Some(Parent::new(
            &session,
            &[("m".into(), "hello fixture-secret-12345 world".into(), false)],
            std::iter::empty(),
        ));
        let full = String::from_utf8(tab.page(None, "test")).unwrap();
        assert!(full.contains("world"));
        assert!(!full.contains("fixture"));
        assert!(!String::from_utf8(list(&[tab], "run")).unwrap().contains("fixture"));
    }
}
