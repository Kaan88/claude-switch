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
/// while a turn ran): its transcript's generation, its text, the transcript's length when its
/// Enter went, and the prompt it was recorded as once that is known. Claude Code may record it
/// only once that turn is over; a goal asks when the prompt it reads was entered
/// (`Chat::entered_at`), so a message queued into a BLOCKED turn is not taken for the answer.
///
/// Each entry is paired with exactly one prompt, as the bubbles are (`reconcile_queued`): the
/// first prompt after its Enter that reads the same and that no earlier entry took. A later
/// prompt with the same words (a "continue" typed again at rest) is not the entry's. Entries are
/// kept until paired, for the transcript's generation only, or until Chat knows the message will
/// never be recorded (a JSON message Stop put back); paired ones are kept for the goal's look,
/// the oldest of them going first past [`ENTERED_KEPT`].
/// Decided (review of `round3`, 2026-12-02): no unpaired entry is dropped for room or because the
/// input rested (the screen may rest between a turn's end and the queued prompt's record), so a
/// queued message never counts as typed at rest because Chat forgot it. The cost is the other
/// way: a terminal message Esc gave back that is sent again later with the same words pairs with
/// it, and does not answer a blocked goal (Resume does). Past [`ENTERED_MOST`] unpaired entries
/// (a queue that never reaches the transcript) the oldest goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Entered {
    seq: u64,
    generation: u64,
    text: String,
    at: u64,
    paired: Option<u64>,
}

/// How many paired entries are kept for the goal's look.
const ENTERED_KEPT: usize = 16;
/// The bound on unpaired entries.
const ENTERED_MOST: usize = 256;

/// What the conversation shows for the queue: each message, and whether Send now's keys went.
#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::view) struct Shown {
    pub messages: Vec<(String, bool)>,
    pub sending: bool,
    /// JSON mode: each message's own controls, in the order of `messages` (empty for a terminal
    /// tab, whose one Send now hands every queued message in).
    pub each: Vec<Each>,
}

/// A JSON tab's queued message: what its bubble offers.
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

/// Text compared without its spacing: the transcript keeps a message's lines, the screen and a
/// paste may not.
fn squash(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The transcript's prompt is this message: its text (after any attached paths), or a picture
/// with no text.
fn same(prompt: &str, pictures: usize, queued: &Queued) -> bool {
    let (prompt, text) = (squash(prompt), squash(&queued.text));
    if text.is_empty() {
        return queued.picture && pictures > 0;
    }
    // With Ultracode on the message went with its keyword on a line after the text (submission's
    // `message_bytes`), which the bubble's text does not have (review of 2026-12-01, F15).
    let keyword = format!(" {}", super::submission::ULTRACODE);
    let lower = prompt.to_ascii_lowercase();
    if lower.ends_with(&keyword) && !text.to_ascii_lowercase().ends_with(&keyword) {
        let cut = prompt[..prompt.len() - keyword.len()].to_owned();
        if same_text(&cut, &text) {
            return true;
        }
    }
    same_text(&prompt, &text)
}

fn same_text(prompt: &str, text: &str) -> bool {
    if prompt == text {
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

impl Chat {
    /// A message went into Claude Code's input while a turn ran and its Enter went.
    pub(super) fn note_queued(&mut self, text: String, picture: bool, generation: u64, floor: u64) {
        if text.trim().is_empty() && !picture {
            return;
        }
        let entry = self.note_entered(&text, generation, floor);
        let mut queued = Queued::new(text, picture, generation, floor);
        queued.entry = entry.unwrap_or(0);
        self.queued.push(queued);
    }

    /// A message of the user's was entered while a turn ran, where the transcript of `generation`
    /// ended at `at`; its entry's number.
    pub(super) fn note_entered(&mut self, text: &str, generation: u64, at: u64) -> Option<u64> {
        if text.trim().is_empty() {
            return None;
        }
        self.entered_seq += 1;
        let seq = self.entered_seq;
        self.entered.push(Entered { seq, generation, text: text.to_owned(), at, paired: None });
        // Room: the oldest paired entries first; an unpaired one only past the bound.
        while self.entered.iter().filter(|e| e.paired.is_some()).count() > ENTERED_KEPT {
            let oldest = self.entered.iter().position(|e| e.paired.is_some()).unwrap();
            self.entered.remove(oldest);
        }
        while self.entered.iter().filter(|e| e.paired.is_none()).count() > ENTERED_MOST {
            let oldest = self.entered.iter().position(|e| e.paired.is_none()).unwrap();
            self.entered.remove(oldest);
        }
        Some(seq)
    }

    /// Pairs the entries not paired yet with the prompts `model` shows: each with the first
    /// prompt after its Enter that reads the same and that no other entry took, in the order they
    /// were entered. Entries of another transcript generation go.
    pub(super) fn pair_entered(&mut self, model: &Model) {
        let generation = model.chat.generation;
        self.entered.retain(|e| e.generation == generation);
        if self.entered.iter().all(|e| e.paired.is_some()) {
            return;
        }
        let mut taken: std::collections::BTreeSet<u64> = self.entered.iter().filter_map(|e| e.paired).collect();
        for entry in &mut self.entered {
            if entry.paired.is_some() {
                continue;
            }
            let probe = Queued::new(entry.text.clone(), false, entry.generation, entry.at);
            let found =
                model.items.range(ItemId { offset: entry.at, block: 0 }..).find_map(|(id, item)| match &item.kind {
                    ItemKind::Prompt { text, pictures, synthetic: false, .. }
                        if !taken.contains(&id.offset) && same(text, pictures.len(), &probe) =>
                    {
                        Some(id.offset)
                    }
                    _ => None,
                });
            if let Some(offset) = found {
                entry.paired = Some(offset);
                taken.insert(offset);
            }
        }
    }

    /// The bubble of entry `seq` was taken off by the prompt at `offset`: that is its pair.
    fn pair_entry(&mut self, seq: u64, offset: u64) {
        let taken = self.entered.iter().any(|e| e.paired == Some(offset) && e.seq != seq);
        if let Some(entry) = self.entered.iter_mut().find(|e| e.seq == seq && e.paired.is_none())
            && !taken
        {
            entry.paired = Some(offset);
        }
    }

    /// Messages Claude Code gave back (a JSON tab's Stop cancelled them): their entries go, the
    /// newest unpaired one with each text.
    pub(super) fn drop_entered_texts(&mut self, texts: &[String]) {
        for text in texts {
            let squashed = squash(text);
            if let Some(at) = self.entered.iter().rposition(|e| e.paired.is_none() && squash(&e.text) == squashed) {
                self.entered.remove(at);
            }
        }
    }

    /// Where the transcript of `generation` ended when the message recorded at `offset` was
    /// entered, when Chat entered it into a running turn and paired that entry with exactly this
    /// prompt; `None` otherwise (typed at rest, or in the terminal).
    pub(super) fn entered_at(&self, generation: u64, offset: u64) -> Option<u64> {
        self.entered.iter().find(|e| e.generation == generation && e.paired == Some(offset)).map(|e| e.at)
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
        for (seq, offset) in pairs {
            self.pair_entry(seq, offset);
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
