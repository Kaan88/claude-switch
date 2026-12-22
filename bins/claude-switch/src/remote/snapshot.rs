use std::collections::HashSet;
use std::sync::{Arc, Weak};

use claude_switch_agent::{Session, shown::ShownKind};
use serde::Serialize;

use crate::opencode_chat::types::{Ask, FieldKind, LinkState, RunState, Status};
use crate::tabs;

use super::render;

pub(super) const MAX_RESPONSE: usize = 512 * 1024;
const PAGE_ITEMS: usize = 100;
const MAX_TEXT: usize = 32 * 1024;
type ItemKey = (usize, usize);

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
        let live = live
            .iter()
            .rev()
            .take(8)
            .rev()
            .map(|(id, text, thought)| (id.clone(), prefix(text, MAX_TEXT).into(), *thought))
            .collect();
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
            .map(|model| prefix(&model.id, 256).into())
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
        self.session()
            .and_then(|session| session.title())
            .map(|title| prefix(&title, 1024).to_owned())
            .unwrap_or_else(|| {
                let title = self.mask(&self.title, 1024);
                if title.is_empty() { "Native tab".into() } else { title }
            })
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
        let mut items = self.parent.as_ref().map(Parent::items).unwrap_or_default();
        let status_items = items.last().map_or(1, |item| item.key.0 + 1);
        if let Some(text) = &self.notice {
            items.push(Item::new((status_items, 0), "Notice", self.mask(text, MAX_TEXT)));
        }
        for (i, card) in self.cards.iter().enumerate() {
            items.push(Item::new((status_items, i + 1), card.label, self.mask(&card.text, MAX_TEXT)));
        }
        encode_page(&items, before, generation, self.mask_revision())
    }
}

fn encode_page(items: &[Item], before: Option<ItemKey>, generation: &str, mask: usize) -> Vec<u8> {
    let mut page = Vec::new();
    let mut bytes = 256;
    let mut earlier = None;
    let mut candidates = items.iter().rev().filter(|item| before.is_none_or(|before| item.key < before));
    for item in candidates.by_ref().take(PAGE_ITEMS) {
        let encoded = serde_json::to_vec(&item.render()).expect("item serializes");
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
    let mut json = format!(
        "{{\"generation\":\"{generation}\",\"mask\":{mask},\"earlier\":{},\"items\":[",
        earlier.map_or_else(|| "null".into(), |(message, block)| format!("\"{message}.{block}\"")),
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
            let key = (item.message + 1, item.block);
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
            let text = if text.len() > MAX_TEXT {
                let mut clipped = session.mask_stream_text(prefix(&text, MAX_TEXT - 4));
                clipped.push_str("\n…");
                clipped
            } else {
                text
            };
            items.push(Item::new(key, label, text));
        }
        if hidden.is_none() {
            for (i, (id, text, thought)) in self.live.iter().enumerate() {
                if !known.contains(id.as_str()) {
                    items.push(Item::new(
                        (end + 1, i),
                        if *thought { "Reasoning" } else { "Assistant" },
                        session.mask_stream_text(text),
                    ));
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
                items.push(Item::new(
                    (offset, usize::MAX / 4 + i),
                    if piece.thought { "Reasoning" } else { "Assistant" },
                    session.mask_stream_text(prefix(&piece.text, MAX_TEXT)),
                ));
            }
        }
        for (i, (at, notice)) in self.notices.iter().enumerate() {
            let at = at.map_or(end, |at| at as usize);
            if hidden.is_none_or(|start| at <= start) {
                items.push(Item::new((at, usize::MAX / 2 + i), "Notice", session.mask_stream_text(notice)));
            }
        }
        items.sort_by_key(|item| item.key);
        items
    }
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

pub(super) fn list(tabs: &[Tab]) -> Vec<u8> {
    let mut tabs: Vec<_> = tabs.iter().filter(|tab| !tab.closed()).collect();
    tabs.sort_by_key(|tab| match tab.state {
        "Waiting" => 0,
        "Running" => 1,
        _ => 2,
    });
    let mut json = vec![b'['];
    for tab in tabs {
        let revision = tab.mask_revision();
        let tab_json = serde_json::to_vec(&tab.summary()).expect("summary serializes");
        if tab.mask_revision() != revision {
            continue;
        }
        if json.len() + tab_json.len() + 2 > MAX_RESPONSE {
            break;
        }
        if json.len() > 1 {
            json.push(b',');
        }
        json.extend(tab_json);
    }
    json.push(b']');
    json
}

#[derive(Clone, PartialEq)]
struct Item {
    key: ItemKey,
    label: &'static str,
    text: String,
}

impl Item {
    fn new(key: ItemKey, label: &'static str, text: String) -> Self {
        Self { key, label, text }
    }

    fn render(&self) -> Rendered<'_> {
        let text = prefix(&self.text, MAX_TEXT);
        let tokens = if matches!(self.label, "Assistant" | "You" | "Compacted") {
            render::markdown(text)
        } else {
            vec![render::Token::Text(text.into())]
        };
        Rendered { key: format!("{}.{}", self.key.0, self.key.1), label: self.label, tokens }
    }
}

#[derive(Serialize)]
struct Rendered<'a> {
    key: String,
    label: &'static str,
    tokens: Vec<render::Token<'a>>,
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
    Item::new((0, 0), label, text)
}

fn prefix(text: &str, bytes: usize) -> &str {
    &text[..text.floor_char_boundary(bytes.min(text.len()))]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latest_hundred_and_earlier_page_use_exclusive_cursors() {
        let items: Vec<_> = (1..=202).map(|n| Item::new((n, 0), "Assistant", format!("Message {n}"))).collect();
        let page: serde_json::Value = serde_json::from_slice(&encode_page(&items, None, "first", 0)).unwrap();
        let latest = page["items"].as_array().unwrap();
        assert_eq!(latest.len(), 100);
        assert_eq!(latest[0]["key"], "103.0");
        assert_eq!(latest[99]["key"], "202.0");
        assert_eq!(page["earlier"], "103.0");
        let page: serde_json::Value = serde_json::from_slice(&encode_page(&items, Some((103, 0)), "first", 0)).unwrap();
        assert_eq!(page["items"][0]["key"], "3.0");
        assert_eq!(page["items"][99]["key"], "102.0");
        assert_eq!(page["earlier"], "3.0");
    }

    #[test]
    fn encoded_page_respects_byte_limit_even_with_json_escaping() {
        let items: Vec<_> = (1..=100).map(|n| Item::new((n, 0), "Tool", "\u{1}".repeat(MAX_TEXT))).collect();
        let body = encode_page(&items, None, "first", 0);
        assert!(body.len() <= MAX_RESPONSE);
        let page: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(!page["earlier"].is_null());
        assert!(!page["items"].as_array().unwrap().is_empty());
        assert!(page["items"].as_array().unwrap().len() < PAGE_ITEMS);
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
        assert!(String::from_utf8(list(std::slice::from_ref(&tab))).unwrap().contains("\"7\""));
        drop(session);
        assert!(tab.page(None, "test").is_empty());
        assert_eq!(list(&[tab]), b"[]");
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

        let mut tab = Tab { title: "fixture-secret-12345".into(), ..Tab::sample(1) };
        tab.parent = Some(Parent::new(
            &session,
            &[("m".into(), "hello fixture-sec".into(), false)],
            std::iter::empty(),
        ));
        let partial = String::from_utf8(tab.page(None, "test")).unwrap();
        assert!(partial.contains("hello "));
        assert!(!partial.contains("fixture"));
        tab.parent = Some(Parent::new(
            &session,
            &[("m".into(), "hello fixture-secret-12345 world".into(), false)],
            std::iter::empty(),
        ));
        let full = String::from_utf8(tab.page(None, "test")).unwrap();
        assert!(full.contains("world"));
        assert!(!full.contains("fixture"));
        assert!(!String::from_utf8(list(&[tab])).unwrap().contains("fixture"));
    }
}
