//! The streamed pieces of a native tab while the stored conversation stays as it is. `build`
//! (native_chat.rs) walks the whole conversation, copies it twice and makes an item of every
//! piece: right once per step, and for each of the 20 to 100 pieces an answer arrives in, all on
//! the window's thread. So a full build remembers what it found ([`Kept`]) and, while nothing
//! else moved, [`update`] redraws the streamed pieces alone: the same update, items and status a
//! full build gives. The tests run both from one long random sequence of events and compare.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use super::*;

#[cfg(test)]
mod tests;

/// What the last full build of the tab's conversation found (`build`), and what was sent since.
#[derive(Clone, Default)]
pub(super) struct Kept {
    pub(super) has_conversation: bool,
    /// The conversation's message ids: a streamed piece whose message is among them is stored
    /// now, so it leaves `live`.
    known: HashSet<String>,
    /// Where the streamed pieces are drawn: after the stored conversation's last message.
    next: usize,
    emitted: usize,
    /// Whether a turn ran at the last full build: a call with no result is running or failed
    /// by it.
    running: bool,
    /// The prompt a staged undo hides, and the pages drawn.
    revert: Option<String>,
    pages: usize,
    page: usize,
    /// The message ids of the stored items alone.
    ids: Ids,
    /// The message ids built last, and the streamed entry they carry (`None` when none): sent
    /// again as they are while the streamed message is the same.
    last_ids: Option<(Ids, Option<String>)>,
    /// `items` shows the tab's conversation as last built, not a subagent's (`build_child`).
    fresh: bool,
    /// For the tests: updates made from the streamed pieces alone.
    #[cfg(test)]
    pub(super) fast: std::cell::Cell<usize>,
    /// For the tests: how often the streamed pieces alone were tried, and why they were not
    /// enough, a count for each of the five things that may have moved.
    #[cfg(test)]
    pub(super) why: std::cell::Cell<[usize; 6]>,
    /// For the tests: the version and the turn `same` judged the last time it said yes, so a
    /// check compares with what the streamed update really was built from (the session's thread
    /// may move the store between two reads).
    #[cfg(test)]
    seen: std::cell::Cell<(u64, bool)>,
    /// For the tests: every build walks the whole conversation, as before this file.
    #[cfg(test)]
    pub(super) always: bool,
    /// For the tests: after an update from the streamed pieces, a full build is made from the
    /// same state and compared with it.
    #[cfg(test)]
    pub(super) check: bool,
}

/// What else `build` reads besides the conversation and the streamed pieces: the prompt a
/// staged undo hides, and the pages drawn.
pub(super) type Facing<'a> = (Option<&'a str>, usize, usize);

/// The message ids of the items, as an update carries them.
type Ids = Arc<BTreeMap<u64, String>>;

impl Inner {
    /// What else `build` reads: the prompt a staged undo hides, and the pages drawn.
    pub(super) fn facing(&self) -> Facing<'_> {
        (self.status.revert.as_ref().map(|r| r.message_id.as_str()), self.pages, self.page)
    }

    /// Whether the session is as it was: its version, and whether a turn runs. For the tests,
    /// which build twice from one state and may see the session's thread move it in between.
    #[cfg(test)]
    fn still(&self) -> (u64, bool) {
        (self.session.version(), self.session.is_running() || self.session.is_asking())
    }

    /// The same, owned: for what a full build keeps.
    pub(super) fn beside(&self) -> (Option<String>, usize, usize) {
        (self.status.revert.as_ref().map(|r| r.message_id.clone()), self.pages, self.page)
    }
}

impl Kept {
    /// Whether the conversation is as at the last full build and nothing else `build` reads
    /// moved: only the streamed pieces can differ.
    pub(super) fn same(&self, built: Option<u64>, version: u64, running: bool, facing: Facing<'_>) -> bool {
        #[cfg(test)]
        {
            if self.always {
                return false;
            }
        }
        #[cfg(test)]
        {
            let mut why = self.why.get();
            why[5] += 1;
            why[0] += usize::from(!self.fresh);
            why[1] += usize::from(built != Some(version));
            why[2] += usize::from(running != self.running);
            why[3] += usize::from(facing.0 != self.revert.as_deref());
            why[4] += usize::from(facing.1 != self.pages || facing.2 != self.page);
            self.why.set(why);
        }
        let same = self.fresh
            && built == Some(version)
            && running == self.running
            && facing.0 == self.revert.as_deref()
            && facing.1 == self.pages
            && facing.2 == self.page;
        #[cfg(test)]
        if same {
            self.seen.set((version, running));
            // Counted here: the check keeps a copy of `self` from after this, to put back.
            self.fast.set(self.fast.get() + 1);
        }
        same
    }

    /// What a full build found and sent: the message ids `known`, `next`, the inputs, the ids
    /// `ids` of the stored items and of all the items sent, and the streamed pieces `live`.
    pub(super) fn full(
        &mut self,
        known: HashSet<String>,
        next: usize,
        running: bool,
        facing: (Option<String>, usize, usize),
        ids: (BTreeMap<u64, String>, Ids),
        live: &[(String, String, bool)],
    ) {
        self.known = known;
        self.next = next;
        self.emitted = live.len();
        self.running = running;
        self.revert = facing.0;
        self.pages = facing.1;
        self.page = facing.2;
        self.ids = Arc::new(ids.0);
        self.last_ids = Some((ids.1, live.last().map(|(message, _, _)| message.clone())));
        self.fresh = true;
    }

    /// The tab's items show a subagent now (`build_child`): the next build walks the whole
    /// conversation again.
    pub(super) fn away(&mut self) {
        self.fresh = false;
    }
}

/// `build` while the conversation is as at the last full pass: the streamed pieces alone.
pub(super) fn update(inner: &mut Inner) -> Option<Update> {
    #[cfg(test)]
    let before = inner.kept.check.then(|| (Touched::of(inner), inner.kept.clone(), inner.kept.seen.get()));
    let update = inner.build_live();
    #[cfg(test)]
    if let Some((before, kept, still)) = before {
        return checked(inner, before, kept, update, still);
    }
    update
}

impl Inner {
    /// The same update, items and status as `build` from the whole conversation, with only the
    /// streamed pieces looked at: a full build left them in `items` over the stored items, and
    /// nothing stored moved since.
    fn build_live(&mut self) -> Option<Update> {
        let next = self.kept.next as u64;
        self.live.retain(|(message, _, _)| !self.kept.known.contains(message));
        let last = self.live.last().map(|(message, _, _)| message.as_str());
        // The ids as sent last, when they carry this streamed message; else the stored ids and it.
        let message_ids = match &self.kept.last_ids {
            Some((ids, sent)) if sent.as_deref() == last => Arc::clone(ids),
            _ => {
                let mut ids = (*self.kept.ids).clone();
                if let Some(message) = last {
                    ids.insert(next, message.to_owned());
                }
                let ids = Arc::new(ids);
                self.kept.last_ids = Some((Arc::clone(&ids), last.map(str::to_owned)));
                ids
            }
        };
        let mut upsert = Vec::new();
        for (block, (_, text, thought)) in self.live.iter().enumerate() {
            let clean = self.session.masked(text);
            let text = clean.as_ref();
            let id = ItemId { offset: next, block };
            // The item of the piece before is appended to, not made again from the whole answer: the
            // one copy of the text a piece costs is the one that goes to the pane.
            let shown = self
                .items
                .get_mut(&id)
                .filter(|item| item.timestamp.is_none() && shows_piece(&item.kind, *thought))
                .and_then(|item| text_of(&mut item.kind, *thought));
            match shown {
                Some(shown) if shown.as_str() == text => continue,
                Some(shown) => {
                    if text.starts_with(shown.as_str()) {
                        shown.push_str(&text[shown.len()..]);
                    } else {
                        *shown = text.to_owned();
                    }
                }
                None => {
                    self.items.insert(id, Item { timestamp: None, kind: piece(text, *thought) });
                }
            }
            upsert.push((id, self.items[&id].clone()));
        }
        // The streamed pieces of the build before that are gone now.
        let remove: Vec<ItemId> =
            (self.live.len()..self.kept.emitted).map(|block| ItemId { offset: next, block }).collect();
        self.kept.emitted = self.live.len();
        for id in &remove {
            self.items.remove(id);
        }
        // As a full build finds: the status names the session while there are items or a
        // message on its way.
        let somewhere = self.kept.has_conversation
            || !self.live.is_empty()
            || self.status.outgoing.iter().any(|o| !matches!(o.state, SendState::Held | SendState::Draft));
        if self.status.session.is_none() && somewhere {
            self.status.session = Some(self.session.id().to_owned());
            self.status_changed = true;
        } else if self.status.session.is_some() && !somewhere {
            self.status.session = None;
            self.status_changed = true;
        }
        (!upsert.is_empty() || !remove.is_empty()).then_some(Update::Items {
            message_ids,
            reset: false,
            upsert,
            remove,
        })
    }
}

/// Whether an item of this kind shows a streamed piece: the answer's text, or a thought.
fn shows_piece(kind: &ItemKind, thought: bool) -> bool {
    matches!(
        (kind, thought),
        (ItemKind::Assistant { thought: false, .. }, false)
            | (ItemKind::Notice { kind: NoticeKind::Thought, .. }, true)
    )
}

/// The text of such an item.
fn text_of(kind: &mut ItemKind, thought: bool) -> Option<&mut String> {
    match kind {
        ItemKind::Assistant { markdown, thought: false } if !thought => Some(markdown),
        ItemKind::Notice { kind: NoticeKind::Thought, text } if thought => Some(text),
        _ => None,
    }
}

/// The item of a streamed piece.
fn piece(text: &str, thought: bool) -> ItemKind {
    if thought {
        ItemKind::Notice { kind: NoticeKind::Thought, text: text.to_owned() }
    } else {
        ItemKind::Assistant { markdown: text.to_owned(), thought: false }
    }
}

/// For the tests: what the two builds touch of the port.
#[cfg(test)]
#[derive(Clone, Debug, PartialEq)]
struct Touched {
    status: Status,
    items: BTreeMap<ItemId, Item>,
    live: Vec<(String, String, bool)>,
    built: Option<u64>,
    built_running: bool,
    status_changed: bool,
    running: Vec<Step>,
}

#[cfg(test)]
impl Touched {
    fn of(inner: &Inner) -> Touched {
        Touched {
            status: inner.status.clone(),
            items: inner.items.clone(),
            live: inner.live.clone(),
            built: inner.built,
            built_running: inner.built_running,
            status_changed: inner.status_changed,
            running: inner.running.clone(),
        }
    }
}

/// For the tests: the port as it was before the update from the streamed pieces builds from the
/// whole conversation; the update and the port must come out the same. The session's own thread
/// may store a step's results between the two builds: then the whole conversation's update is
/// the one to give (it is always right), and nothing is compared.
#[cfg(test)]
fn checked(inner: &mut Inner, before: Touched, kept: Kept, fast: Option<Update>, still: (u64, bool)) -> Option<Update> {
    let after = Touched::of(inner);
    let Touched { status, items, live, built, built_running, status_changed, running } = before;
    inner.status = status;
    inner.items = items;
    inner.live = live;
    inner.built = built;
    inner.built_running = built_running;
    inner.status_changed = status_changed;
    inner.running = running;
    inner.kept = kept;
    inner.kept.always = true;
    let full = inner.build();
    inner.kept.always = false;
    if inner.still() != still {
        return full;
    }
    assert_eq!(fast, full, "the update from the streamed pieces is the one from the whole conversation");
    assert_eq!(after, Touched::of(inner), "the port is the same afterwards");
    full
}
