//! Messages waiting in Claude Code's queue. A message sent while a turn runs goes into Claude
//! Code's input, and Claude Code keeps it queued ("Queued · ctrl+x ctrl+s to send now" under it)
//! until it hands it to the running turn at its next step (a `queued_command` record, a prompt
//! "during a turn"), or sends it as the next prompt once the turn ends or is stopped (Esc). Until
//! the transcript shows it, Chat shows it as a quiet bubble at the end of the conversation, in the
//! order it was sent.
//!
//! **Send now** is Claude Code's own: its `chat:sendNow` key, Ctrl+X Ctrl+S, which it names on
//! the screen under its queued messages (Claude Code 2.1.332, `recorder compat` script
//! `queued-now`). With its input empty it hands every queued message to the running turn at once,
//! moving a running command to the background if one holds the turn (the call's result says so),
//! and does not stop the turn. Chat writes those two keys and nothing else, and only while the
//! screen names them, the input reads empty (with text on it the same key would send that text
//! too) and nothing else is on its way: no message is typed twice, and none is taken off the
//! queue by Chat.
use std::time::{Duration, Instant};

use claude_switch_core::transcript::{ItemId, ItemKind};

use super::submission::{self, screen};
use super::{Chat, Gate};
use crate::state::AppState;
use crate::tabs::Tab;
use crate::view::model::Model;

/// Claude Code's `chat:sendNow`: Ctrl+X, then Ctrl+S.
pub(super) const SEND_NOW: &[u8] = b"\x18\x13";
/// How long Send now stays dimmed after its keys went, waiting for the transcript.
const SENDING: Duration = Duration::from_secs(5);
pub(super) const NOT_OFFERED: &str = "Claude Code is not offering to send its queued messages now. Check the terminal.";
pub(super) const INPUT_BUSY: &str =
    "Claude Code's input holds text, which its Send now would send too. Send or clear it in the terminal.";
pub(super) const NOT_NOW: &str = "Send now waits for what is on its way to the terminal. Try again in a moment.";

/// A message in Claude Code's queue, as Chat sent it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Queued {
    /// The draft's text, as the bubble shows it.
    pub text: String,
    pub picture: bool,
    /// The session it went to, and the transcript's length when its Enter went: only a record
    /// written after it can be this message.
    generation: u64,
    floor: u64,
    /// Its `Entered` (by `seq`), paired with the prompt the bubble is taken off by.
    entry: u64,
}

impl Queued {
    pub(super) fn new(text: String, picture: bool, generation: u64, floor: u64) -> Self {
        Self { text, picture, generation, floor, entry: 0 }
    }
}

/// A message entered into a running turn (a terminal tab's queue, or a JSON tab's message sent
/// while a turn ran): the session and transcript generation it went to, its text, the
/// transcript's length when its Enter went, and the prompt it was recorded as once that is known.
/// Claude Code may record it only once that turn is over; a goal asks when the prompt it reads was
/// entered (`Chat::entered_at`), so a message queued into a BLOCKED turn is not taken for the
/// answer.
///
/// Each entry is paired with exactly one prompt, as the bubbles are (`reconcile_queued`): the
/// first prompt after its Enter that reads the same and that no earlier entry took. A later
/// prompt with the same words (a "continue" typed again at rest) is not the entry's. Entries
/// belong to one session and one reading of its transcript: following another session (`/clear`,
/// a handover's `/clear`, a JSON tab's reset) forgets them all (`Chat::followed`), and an entry
/// of another session or generation is never paired (review of `round3`, 2026-12-02: the new
/// session's reader starts at the same generation, and old offsets paired with its prompts).
/// Nothing is paired while a subagent's conversation is open: the model then holds that agent's
/// records.
///
/// Entries are kept until paired, or until Chat knows the message will never be recorded (a JSON
/// message Stop put back); paired ones are kept for the goal's look, the oldest of them going
/// first past [`ENTERED_KEPT`]. Decided: an unpaired entry is not dropped because the input
/// rested (the screen may rest between a turn's end and the queued prompt's record). Past
/// [`ENTERED_MOST`] unpaired entries the oldest goes, conservatively: until an entry entered after
/// it is paired (Claude Code releases its queue in order), a prompt no entry pairs with reads as
/// entered where the dropped one was, so it is no answer to a blocked goal (Resume is). The cost
/// the other way: a terminal message Esc gave back and sent again later with the same words pairs
/// with its entry, and does not answer either.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Entered {
    seq: u64,
    session: Option<String>,
    generation: u64,
    text: String,
    at: u64,
    paired: Option<u64>,
    /// Pairing has looked at the prompts before this offset: the next look starts here.
    scanned: u64,
}

/// The oldest unpaired entry, dropped for room: its prompt may still come.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Dropped {
    session: Option<String>,
    generation: u64,
    at: u64,
    /// The first prompt an entry entered after it was paired with: the dropped one's came before.
    until: Option<u64>,
}

/// The messages a tab entered into running turns (see [`Entered`]).
#[derive(Debug, Default)]
pub(super) struct Entries {
    list: Vec<Entered>,
    seq: u64,
    dropped: Option<Dropped>,
}

/// How many paired entries are kept for the goal's look.
const ENTERED_KEPT: usize = 16;
/// The bound on unpaired entries.
const ENTERED_MOST: usize = 32;

/// Whether `prompt` may be `text` as Chat sent it: their last words agree (the prompt's may have a
/// picture's marker in front, with no space). Compares plain words without allocating, others with
/// their accents composed; [`same`] decides.
fn may_be(prompt: &str, text: &str) -> bool {
    use unicode_normalization::UnicodeNormalization;
    match (prompt.split_whitespace().next_back(), text.split_whitespace().next_back()) {
        (Some(prompt), Some(text)) => {
            prompt.ends_with(text)
                || !text.is_ascii() && prompt.nfc().collect::<String>().ends_with(&text.nfc().collect::<String>())
        }
        (prompt, text) => prompt == text,
    }
}

/// What the conversation shows for the queue: each message, and whether Send now's keys went.
#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::view) struct Shown {
    pub messages: Vec<(String, bool)>,
    pub sending: bool,
    /// JSON mode: each message's own controls, in the order of `messages` (empty for a terminal
    /// tab, whose one Send now hands every queued message in).
    pub each: Vec<Each>,
    /// Still in Switch, in submission order: a stable Cancel target, bubble text and whether
    /// Cancel is available (an interrupted draft is already waiting to return to the box).
    pub pending: Vec<(u64, String, bool)>,
}

/// Per-message controls (JSON submissions and requests still local to Switch).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::view) struct Each {
    /// Send now is offered (the running version lists it).
    pub send_now: bool,
    /// A cancel or a Send now for it is on its way: it offers neither.
    pub asked: bool,
}

/// A JSON tab's queued message as the last drain saw it (`stream::sync_queued`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StreamQueued {
    pub uuid: String,
    pub text: String,
    pub picture: bool,
    pub asked: bool,
}

/// An entry entered after the dropped one was paired at `offset`: the dropped one's prompt, which
/// Claude Code released first, came before it.
fn note_pairing(dropped: &mut Option<Dropped>, at: u64, offset: u64) {
    if let Some(d) = dropped
        && at > d.at
    {
        d.until = Some(d.until.map_or(offset, |until| until.min(offset)));
    }
}

/// Claude Code releases its queue in order, so the dropped one's prompt, if it comes, is the first
/// prompt after its Enter that no kept entry took: the window ends there. Without this, 33 or more
/// entries that are never recorded (given back, Esc) left it open until a later entry paired.
fn close_dropped(entries: &mut Entries, model: &Model) {
    let Some(d) = entries.dropped.as_mut().filter(|d| d.until.is_none()) else { return };
    let from = ItemId { offset: d.at, block: 0 };
    let first = model.items.range(from..).find_map(|(id, item)| match &item.kind {
        ItemKind::Prompt { synthetic: false, .. }
            if id.offset > d.at && !entries.list.iter().any(|e| e.paired == Some(id.offset)) =>
        {
            Some(id.offset)
        }
        _ => None,
    });
    if let Some(offset) = first {
        d.until = Some(offset.saturating_add(1));
    }
}

/// Text compared without its spacing: the transcript keeps a message's lines, the screen and a
/// paste may not. Its accents are composed, as Claude Code saves them (2.1.355: `e` and `U+0301`
/// typed are `é` in the transcript).
fn squash(text: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_ascii() { text } else { text.nfc().collect() }
}

/// The transcript's prompt is this message: its text (after any attached paths), or a picture
/// with no text.
fn same(prompt: &str, pictures: usize, queued: &Queued) -> bool {
    same_as(prompt, pictures, &queued.text, queued.picture)
}

/// `same` for a message's text and whether it carried a picture.
fn same_as(prompt: &str, pictures: usize, text: &str, picture: bool) -> bool {
    let (prompt, text) = (squash(prompt), squash(text));
    if text.is_empty() {
        return picture && pictures > 0;
    }
    same_text(&prompt, &text)
}

fn same_text(prompt: &str, text: &str) -> bool {
    if prompt == text {
        return true;
    }
    // Claude Code writes a picture's marker before the text, often with no space between
    // ("[Image #3]sorting and …", 2.1.332 to 2.1.335, the owner's transcripts): a message with a
    // pasted picture never matched, and its bubble stayed queued (owner, 2026-12-04).
    let bare = without_picture_markers(prompt);
    if bare.len() != prompt.len() && (bare == text || same_text(bare, text)) {
        return true;
    }
    // Attached files go before the text as paths (quoted when they hold spaces), a picture as
    // its marker: only such a beginning counts.
    let Some(before) = prompt.strip_suffix(&format!(" {text}")) else { return false };
    let mut chars = before.chars();
    let (first, second) = (chars.next(), chars.next());
    matches!(first, Some('"' | '\'' | '/' | '\\' | '~' | '.' | '@' | '['))
        || first.is_some_and(|c| c.is_ascii_alphabetic()) && second == Some(':')
}

/// `prompt` without the picture markers ("[Image #n]") it begins with, and the spaces among them.
fn without_picture_markers(prompt: &str) -> &str {
    let mut rest = prompt.trim_start();
    while let Some(after) = rest.strip_prefix("[Image #")
        && let Some((digits, tail)) = after.split_once(']')
        && !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
    {
        rest = tail.trim_start();
    }
    rest
}

impl Chat {
    /// A message went into Claude Code's input while a turn ran and its Enter went, into
    /// `session`'s transcript of `generation`.
    pub(super) fn note_queued(
        &mut self,
        text: String,
        picture: bool,
        session: Option<&str>,
        generation: u64,
        floor: u64,
    ) {
        if text.trim().is_empty() && !picture {
            return;
        }
        let entry = self.note_entered(&text, session, generation, floor);
        let mut queued = Queued::new(text, picture, generation, floor);
        queued.entry = entry.unwrap_or(0);
        self.queued.push(queued);
    }

    /// A message of the user's was entered while a turn ran, where `session`'s transcript of
    /// `generation` ended at `at`; its entry's number.
    pub(super) fn note_entered(&mut self, text: &str, session: Option<&str>, generation: u64, at: u64) -> Option<u64> {
        if text.trim().is_empty() {
            return None;
        }
        let entries = &mut self.entered;
        entries.seq += 1;
        let seq = entries.seq;
        let session = session.map(str::to_owned);
        entries.list.push(Entered { seq, session, generation, text: text.to_owned(), at, paired: None, scanned: at });
        // Room: the oldest paired entries first; an unpaired one only past the bound, remembered.
        while entries.list.iter().filter(|e| e.paired.is_some()).count() > ENTERED_KEPT {
            let oldest = entries.list.iter().position(|e| e.paired.is_some()).unwrap();
            entries.list.remove(oldest);
        }
        while entries.list.iter().filter(|e| e.paired.is_none()).count() > ENTERED_MOST {
            let oldest = entries.list.iter().position(|e| e.paired.is_none()).unwrap();
            let gone = entries.list.remove(oldest);
            entries.dropped =
                Some(Dropped { session: gone.session, generation: gone.generation, at: gone.at, until: None });
        }
        Some(seq)
    }

    /// Another session is followed: every entry and the dropped one's mark go.
    pub(super) fn forget_entered(&mut self) {
        let seq = self.entered.seq;
        self.entered = Entries { seq, ..Entries::default() };
    }

    /// Pairs the entries not paired yet with the prompts `model` shows for `session`: each with the
    /// first prompt after its Enter that reads the same and that no other entry took, in the order
    /// they were entered. Each looks on from where it last stopped, and compares without allocating
    /// until the last words agree. Entries of another session or generation go; nothing is paired
    /// while a subagent's conversation is open (its records are not the session's).
    pub(super) fn pair_entered(&mut self, model: &Model, session: Option<&str>) {
        if model.agent.is_some() {
            return;
        }
        let generation = model.chat.generation;
        let entries = &mut self.entered;
        entries.list.retain(|e| e.generation == generation && e.session.as_deref() == session);
        if entries.dropped.as_ref().is_some_and(|d| d.generation != generation || d.session.as_deref() != session) {
            entries.dropped = None;
        }
        if entries.list.iter().all(|e| e.paired.is_some()) {
            return;
        }
        let end = model.items.keys().next_back().map_or(0, |id| id.offset.saturating_add(1));
        for i in 0..entries.list.len() {
            if entries.list[i].paired.is_some() {
                continue;
            }
            let from = ItemId { offset: entries.list[i].scanned, block: 0 };
            let found = model.items.range(from..).find_map(|(id, item)| match &item.kind {
                ItemKind::Prompt { text, pictures, synthetic: false, .. }
                    if may_be(text, &entries.list[i].text)
                        && !entries.list.iter().any(|e| e.paired == Some(id.offset))
                        && same_as(text, pictures.len(), &entries.list[i].text, false) =>
                {
                    Some(id.offset)
                }
                _ => None,
            });
            let entry = &mut entries.list[i];
            match found {
                Some(offset) => {
                    entry.paired = Some(offset);
                    entry.scanned = offset.saturating_add(1);
                    let at = entry.at;
                    note_pairing(&mut entries.dropped, at, offset);
                }
                None => entry.scanned = entry.scanned.max(end),
            }
        }
        close_dropped(entries, model);
    }

    /// The bubble of entry `seq` was taken off by the prompt at `offset`: that is its pair. Not
    /// while a subagent's conversation is open.
    fn pair_entry(&mut self, seq: u64, offset: u64) {
        let entries = &mut self.entered;
        let taken = entries.list.iter().any(|e| e.paired == Some(offset) && e.seq != seq);
        if let Some(entry) = entries.list.iter_mut().find(|e| e.seq == seq && e.paired.is_none())
            && !taken
        {
            entry.paired = Some(offset);
            entry.scanned = offset.saturating_add(1);
            let at = entry.at;
            note_pairing(&mut entries.dropped, at, offset);
        }
    }

    /// Messages Claude Code gave back (a JSON tab's Stop cancelled them): their entries go, the
    /// newest unpaired one for each text (which may carry attachment paths in front, as a prompt
    /// does).
    pub(super) fn drop_entered_texts(&mut self, texts: &[String]) {
        for text in texts {
            let list = &mut self.entered.list;
            if let Some(at) = list.iter().rposition(|e| e.paired.is_none() && same_as(text, 0, &e.text, false)) {
                list.remove(at);
            }
        }
    }

    /// Where `session`'s transcript of `generation` ended when the message recorded at `offset`
    /// was entered, when Chat entered it into a running turn and paired that entry with exactly
    /// this prompt; for a prompt no entry pairs with that may be the dropped one's (after it,
    /// before the first prompt of an entry entered later), where that one was entered; `None`
    /// otherwise (typed at rest, or in the terminal).
    pub(super) fn entered_at(&self, session: Option<&str>, generation: u64, offset: u64) -> Option<u64> {
        let entries = &self.entered;
        let ours = |s: &Option<String>, g: u64| g == generation && s.as_deref() == session;
        if let Some(entry) = entries.list.iter().find(|e| ours(&e.session, e.generation) && e.paired == Some(offset)) {
            return Some(entry.at);
        }
        entries
            .dropped
            .as_ref()
            .filter(|d| ours(&d.session, d.generation) && offset > d.at && d.until.is_none_or(|until| offset < until))
            .map(|d| d.at)
    }

    /// Takes off the bubbles of messages the transcript now shows (handed to the turn, or sent as
    /// a prompt), each by the first prompt after it that reads the same, in order. At an idle
    /// input Claude Code's queue is empty: what is left goes too. True when something changed.
    pub(super) fn reconcile_queued(&mut self, model: &Model, idle: bool, now: Instant) -> bool {
        let before = (self.queued.len(), self.send_now.is_some());
        if self.send_now.is_some_and(|at| now.saturating_duration_since(at) >= SENDING) {
            self.send_now = None;
        }
        if self.queued.is_empty() {
            self.send_now = None;
            return before != (self.queued.len(), self.send_now.is_some());
        }
        let generation = model.chat.generation;
        self.queued.retain(|q| q.generation == generation);
        let mut next_floor = 0;
        let mut kept = Vec::with_capacity(self.queued.len());
        let mut pairs = Vec::new();
        for mut queued in std::mem::take(&mut self.queued) {
            queued.floor = queued.floor.max(next_floor);
            let from = ItemId { offset: queued.floor, block: 0 };
            let found = model.items.range(from..).find_map(|(id, item)| match &item.kind {
                ItemKind::Prompt { text, pictures, synthetic: false, .. } if same(text, pictures.len(), &queued) => {
                    Some(*id)
                }
                _ => None,
            });
            match found {
                Some(id) => {
                    next_floor = id.offset.saturating_add(1);
                    pairs.push((queued.entry, id.offset));
                }
                None => kept.push(queued),
            }
        }
        // A subagent's conversation open: its records are not the session's.
        if model.agent.is_none() {
            for (seq, offset) in pairs {
                self.pair_entry(seq, offset);
            }
        }
        self.queued = if idle { Vec::new() } else { kept };
        if self.queued.is_empty() {
            self.send_now = None;
        }
        before != (self.queued.len(), self.send_now.is_some())
    }

    /// The bubbles the conversation shows. A JSON tab's come from its session, by uuid.
    pub(in crate::view) fn queued_shown(&self) -> Shown {
        if !self.stream_queued.is_empty() {
            return Shown {
                messages: self.stream_queued.iter().map(|q| (q.text.clone(), q.picture)).collect(),
                sending: false,
                pending: Vec::new(),
                each: self
                    .stream_queued
                    .iter()
                    .map(|q| Each { send_now: self.stream_send_now, asked: q.asked })
                    .collect(),
            };
        }
        Shown {
            messages: self.queued.iter().map(|q| (q.text.clone(), q.picture)).collect(),
            sending: self.send_now.is_some(),
            pending: self.outbox.bubbles(),
            each: Vec::new(),
        }
    }

    /// The session changed or its program ended: what was queued is not shown any more. True when
    /// there was something.
    pub(super) fn forget_queued(&mut self) -> bool {
        let had = !self.queued.is_empty() || self.send_now.is_some();
        self.queued.clear();
        self.send_now = None;
        had
    }
}

/// Why Send now cannot go; `None` when it can.
pub(super) fn send_now_blocked(tab: &Tab, now: Instant) -> Option<&'static str> {
    let pane = tab.pane.as_ref()?;
    let chat = &pane.chat;
    let term = &tab.term;
    if chat.queued.is_empty() || chat.send_now.is_some() {
        return Some(NOT_NOW);
    }
    // Something of Chat's is on its way: keys of a message, or a command it typed (its own, as a
    // handover's `/rename`) that is followed until Claude Code takes it.
    if chat.waiting().is_some() || chat.enter_only() || chat.image_wait.is_some() || chat.command_in_flight() {
        return Some(NOT_NOW);
    }
    let (gate, reason) = chat.decision(&pane.model.chat, term, &tab.program_title, now);
    if let Some(reason) = reason {
        return Some(reason.label());
    }
    if term.screen.modes().alt_screen || gate != Gate::Running {
        return Some(NOT_OFFERED);
    }
    if !screen::send_now_offered(&term.screen) {
        return Some(NOT_OFFERED);
    }
    if !screen::clean_prompt(&term.screen) {
        return Some(INPUT_BUSY);
    }
    None
}

impl AppState {
    /// Send now on a queued message: Claude Code's own key for it, once, under the checks above.
    pub(super) fn chat_send_queued(tab: &mut Tab, now: Instant) {
        if let Some(error) = send_now_blocked(tab, now) {
            let chat = &mut tab.pane.as_mut().unwrap().chat;
            chat.error = Some(error);
            chat.send_now_refused = Some(error);
            return;
        }
        tab.pane.as_mut().unwrap().note_composer_input_into_turn(true);
        match submission::write(tab, SEND_NOW, "") {
            Ok(()) => {
                let chat = &mut tab.pane.as_mut().unwrap().chat;
                chat.send_now = Some(now);
                // The refusal an earlier click got is over.
                if chat.send_now_refused.take().is_some_and(|refused| chat.error == Some(refused)) {
                    chat.error = None;
                }
            }
            Err(error) => tab.pane.as_mut().unwrap().chat.error = Some(error),
        }
    }
}

#[cfg(test)]
mod tests;

#[test]
fn a_message_is_its_transcripts_prompt_with_the_accents_composed() {
    assert!(same_as("caf\u{e9} \u{1f44d}\u{1f3fd}", 0, "cafe\u{301} \u{1f44d}\u{1f3fd}", false));
    assert!(!same_as("cafe", 0, "cafe\u{301}", false));
    // The first look, at the last words alone, lets it through.
    assert!(may_be("look at caf\u{e9}", "look at cafe\u{301}") && may_be("[Image #1]caf\u{e9}", "cafe\u{301}"));
    assert!(!may_be("look at cafe", "look at cafe\u{301}") && !may_be("caf\u{e9}s", "cafe\u{301}"));
}
