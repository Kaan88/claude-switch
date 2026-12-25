//! Drives an in-place handover (`handover_in_place`) through the Chat view's own gate: `/clear`
//! via `chat_confirm_slash_in_tab`, then the first message via the composer's send. Nothing here
//! writes to the terminal itself, and nothing goes around the gate's checks. The tab need not be
//! in front: the gate writes into a tab behind as it does for a goal's reminder.
use std::path::PathBuf;
use std::time::{Duration, Instant};

use claude_switch_core::transcript::ItemKind;

use super::Chat;
use crate::auto_handover::Cover;
use crate::handover_in_place::Stage;
use crate::state::AppState;
use crate::tabs::Tab;

mod stream;

/// The user sent something after the handover was made: clearing now would lose that exchange.
const STALE: &str = "a message was sent in this session after the handover was made, so it would leave that \
    out (make the handover again)";

/// The gate refuses every send while Claude Code draws its full-screen view; waiting cannot help.
const FULLSCREEN: &str = "Claude Code draws its full-screen view in this tab, where Chat cannot send \
    (type /tui default there, or set Where it continues to A new tab)";

/// A saved automatic handover whose session changed before `/clear` ran: clearing would lose it.
const SAVED_CHANGING: &str = "the old session changed while saving the handover";
const SAVED_CHANGED: &str = "the old session changed after the handover was saved";

/// The tab's session could not be verified until the deadline: `/clear` was never sent.
const UNVERIFIED: &str = "the tab's session could not be verified before /clear";
const COMPACT_UNVERIFIED: &str = "the tab's session could not be verified before /compact";

/// The message box held the user's draft, or a send of theirs, until the deadline.
const BOX_BUSY: &str = "the message box held a draft or a send in progress, so /clear was not sent";
const COMPACT_BOX_BUSY: &str = "the message box held a draft or a send in progress, so /compact was not sent";

/// The gate no longer holds the handover's first message and never entered it.
const SEND_CANCELLED: &str = "the handover's send was cancelled before Switch entered it";

/// The keyboard stayed in Claude Code's terminal drawer: the gate writes nothing then, so `/clear`
/// was never sent.
const DRAWER: &str = "the keyboard stayed in Claude Code's terminal, so /clear was not sent (click the message box)";
const COMPACT_DRAWER: &str =
    "the keyboard stayed in Claude Code's terminal, so /compact was not sent (click the message box)";

/// `/clear` was typed and Claude Code did not take it in time: it was taken back off the input.
const NOT_ENTERED: &str =
    "Claude Code did not take /clear in time. Switch will take it back if the input still shows its exact line";
const COMPACT_NOT_ENTERED: &str =
    "Claude Code did not take /compact in time. Switch will take it back if the input still shows its exact line";

/// How long a job is held after its `/clear` before it says so.
const HELD_NOTE: Duration = Duration::from_secs(5);
/// How long a dialog or menu left open holds an automatic handover: whoever opened it may still be
/// at it. A minimized window does not hold one at all.
const UNATTENDED: Duration = Duration::from_secs(120);
const LAND_LATER: &str = "Claude Code was not at rest long enough for /clear; it is tried again";

/// The tab showed its terminal instead of the Chat view until the deadline: every write goes
/// through Chat, so `/clear` was never sent. (A tab merely behind another is written to as it is.)
const CHAT_OFF: &str = "the tab showed its terminal instead of the Chat view, so /clear was not sent";
const COMPACT_CHAT_OFF: &str = "the tab showed its terminal instead of the Chat view, so /compact was not sent";

/// A subagent's conversation stayed open in the tab until the deadline: `/clear` belongs in the
/// main conversation, so it was never sent. Named, since the tab may not be in front.
const AGENT_OPEN: &str = "a subagent's conversation stayed open in the tab, so /clear was not sent";
const COMPACT_AGENT_OPEN: &str = "a subagent's conversation stayed open in the tab, so /compact was not sent";

/// The records of a tab behind could not be read as they are on disk until the deadline: the
/// check that nothing was sent after the handover was made needs them, so `/clear` was never sent.
const RECORDS_UNREAD: &str = "the tab's latest records could not be read, so /clear was not sent";
const COMPACT_RECORDS_UNREAD: &str = "the tab's latest records could not be read, so /compact was not sent";

/// What only the tab shows and would hold an automatic in-place handover before `/clear`, said
/// on its mark and in its notice (`AppState::in_place_blocker`, review C1).
const WAITS_BOX: &str = "its message box holds a draft, a picture or a send; it starts once the box is empty";
const WAITS_AGENT: &str = "a subagent's conversation is open in the tab; it starts once the main conversation is shown";
const WAITS_TERMINAL: &str = "the tab shows its terminal; it starts once the tab shows the Chat view";
/// A JSON tab's Claude Code stayed busy until `/clear`'s deadline (owner, 2026-12-04: the stop
/// card said where the handover was saved, and the dialog opened on top of it as well). Waited
/// for in front as behind: the summary is kept and the tab rolls over by itself once at rest.
const WAITS_REST: &str =
    "Claude Code is busy (a turn, a request or a queued message); it starts once Claude Code is at rest";

/// How often in all a handover types its `/clear` when it does not show on the input in time.
pub(crate) const CLEAR_TRIES: u8 = 3;
/// How long after a `/clear` that did not show the input must stay quiet and empty before it is
/// typed again: a late echo of the first shows within it.
pub(crate) const CLEAR_SETTLE: Duration = Duration::from_secs(3);
const CLEAR_NOT_SHOWN: &str = "Claude Code did not take /clear: it did not show on its input line after 3 tries, and nothing was cleared: check the terminal's input line and clear anything left on it";
const COMPACT_NOT_SHOWN: &str = "Claude Code did not take /compact: it did not show on its input line after 3 tries: check the terminal's input line and clear anything left on it";
const CLEAR_LATE: &str = "/clear did not show on Claude Code's input in time, and text appeared there afterwards, so Switch typed nothing more and nothing was cleared: check the terminal and clear its input";
const COMPACT_LATE: &str = "/compact did not show on Claude Code's input in time, and text appeared there afterwards, so Switch typed nothing more: check the terminal and clear its input";
/// While the tab waits to follow the CLI, the running records are read this often.
const FOLLOW_POLL: Duration = Duration::from_secs(1);
const READ_WAIT: Duration = Duration::from_secs(120);

/// Only a successfully submitted, file-based first message of Switch's own in-place handover
/// creates one of these. Neither the same message typed by hand nor a Read after its turn ended
/// qualifies. The file can take several Reads: Claude Code gives out about 130,000 characters in
/// one, and asks for each (seen in 2.1.355 with a file of 150 KB).
#[cfg_attr(test, derive(Clone))]
pub(super) struct FirstRead {
    session: String,
    saved: PathBuf,
    prompt: String,
    epoch: u64,
    /// The end of the wait for its first Read; the later ones end with the turn.
    due: Instant,
    /// The Read whose Yes went last: that one is not answered again.
    pub(super) answered: Option<claude_switch_core::transcript::ItemId>,
    /// Since when the window has taken no writes: that time is added to `due`.
    held: Option<Instant>,
    /// Of an automatic handover, which nobody has to be there for.
    automatic: bool,
    /// The Yes goes although the window takes no writes (`AppState::release_automatic`).
    unattended: bool,
    dialog_since: Option<Instant>,
    blocker: &'static str,
}

/// `/clear` was typed and taken back, and the reason says it may have run all the same: Claude
/// Code may have read the Enter later, or the user's own Enter in the terminal may have run it.
const FOLLOW_NOT_SHOWN: &str =
    "Claude Code did not show in time that it took /clear after its Enter, though it may still have run it";
const COMPACT_FOLLOW_NOT_SHOWN: &str =
    "Claude Code did not show in time that it took /compact after its Enter, though it may still have run it";

/// The message the gate is about to enter (the box's text) is the tab's in-place handover's own
/// first message, sent by its step, or the first message of one that stopped after its `/clear`,
/// offered in the message box and sent by the user as it is (`Offer`).
pub(super) fn own_first_message(tab: &Tab) -> bool {
    let Some(pane) = tab.pane.as_ref() else { return false };
    let text = pane.chat.editor.text.as_str();
    tab.in_place.as_ref().is_some_and(|job| job.is_prompt(text))
        || tab.handover_offer.as_ref().is_some_and(|offer| offer.is_prompt(text, pane.pinned_id()))
}

/// A handover stopped before `/clear` only for something its tab showed and the user, in another
/// tab, may not have seen (`in_place_failed`): what the next automatic one waits for (its mark's
/// text), and whether that was the terminal view. Not the drawer: it holds only the tab in front.
pub(crate) fn visible_blocker(reason: &str) -> Option<(&'static str, bool)> {
    match reason {
        BOX_BUSY | COMPACT_BOX_BUSY => Some((WAITS_BOX, false)),
        AGENT_OPEN | COMPACT_AGENT_OPEN => Some((WAITS_AGENT, false)),
        CHAT_OFF | COMPACT_CHAT_OFF => Some((WAITS_TERMINAL, true)),
        _ => None,
    }
}

/// An automatic handover stopped before `/clear` only because Claude Code was not at rest: waited
/// for in a tab in front as well as behind (`in_place_failed`), never asked with the dialog.
pub(crate) fn rest_blocker(reason: &str) -> Option<(&'static str, bool)> {
    (reason == stream::NOT_AT_REST).then_some((WAITS_REST, false))
}

/// The reason a handover stopped for says that its `/clear` may have run (`in_place_failed`).
/// The handover stopped because its summary no longer covers the session (something happened
/// after it was made): it must not be started again as it is.
pub(crate) fn no_longer_covers(reason: &str) -> bool {
    [STALE, SAVED_CHANGED, SAVED_CHANGING, super::submission::WITHHELD_CHANGED].contains(&reason)
}

/// An automatic handover that stopped with its session untouched, for something that passes by
/// itself: it is tried again with the same summary, never asked about. `kept`: the tab still has
/// that summary; without it the handover stops, and its file is kept and named.
fn passes(job: &crate::handover_in_place::InPlace, kept: bool, reason: &str) -> Option<&'static str> {
    if !kept || !automatic(job) || job.seen.clear_entered || clear_may_have_run(reason) || job.stage == Stage::Prompt {
        return None;
    }
    if no_longer_covers(reason) {
        return Some(crate::auto_handover::WENT_ON);
    }
    ([UNVERIFIED, RECORDS_UNREAD, NOT_ENTERED].contains(&reason)
        || job.stage == Stage::Clear && reason == job.timeout_reason())
    .then_some(LAND_LATER)
}

fn automatic(job: &crate::handover_in_place::InPlace) -> bool {
    !job.seen.user_requested && !job.seen.compact_in_place && (job.pending_auto.is_some() || job.auto_basis.is_some())
}

pub(crate) fn clear_may_have_run(reason: &str) -> bool {
    use super::submission::{
        WITHHELD_ENTER_UNSURE, WITHHELD_TERMINAL, WITHHELD_TERMINAL_ENTER_FAILED, WITHHELD_TERMINAL_NOT_SHOWN,
        WITHHELD_TERMINAL_NOT_TAKEN,
    };
    [
        FOLLOW_NOT_SHOWN,
        WITHHELD_ENTER_UNSURE,
        WITHHELD_TERMINAL,
        WITHHELD_TERMINAL_ENTER_FAILED,
        WITHHELD_TERMINAL_NOT_TAKEN,
        // Still counted: the user's own Enter in the terminal could have run it.
        WITHHELD_TERMINAL_NOT_SHOWN,
    ]
    .contains(&reason)
}

/// After an automatic `/compact`: the user sent something of their own since its Enter. Terminal
/// input after the Enter may be a message Claude Code queued and submits right after
/// `compact_boundary`, and a message record at or past where `/compact` was typed is one (the
/// floor moved past the compaction's records may already be past it, when both were read in one
/// poll). The continue message must not go on top of their instruction.
fn compact_user_sent(pane: &crate::view::Pane, job: &crate::handover_in_place::InPlace) -> bool {
    job.seen.compact_entered.zip(pane.chat.last_terminal_input).is_some_and(|(entered, input)| input > entered)
        || pane.model.chat.message_prompt.is_some_and(|at| at >= job.seen.compact_typed_floor)
}

/// The gate runs before the handover step. Check the destination again before releasing its
/// queued paste or Enter, including the manual retry of an Enter whose write failed.
pub(super) fn first_target_changed(tab: &Tab) -> bool {
    let Some(job) = tab.in_place.as_ref().filter(|j| j.stage == Stage::Sending && !j.seen.entered) else {
        return false;
    };
    let Some(pane) = &tab.pane else { return true };
    if job.seen.compact_in_place {
        return pane.model.agent.is_some()
            || pane.chat.question.cli_agent.is_some()
            || super::question::screens::agent_shown(&tab.term.screen)
            || pane.chat.identity_unverified
            || tab.resume_id.as_deref() != Some(job.from_session.as_str())
            || pane.model.chat.prompt.is_some_and(|at| at >= job.seen.compact_floor)
            || compact_user_sent(pane, job);
    }
    pane.model.agent.is_some()
        || pane.chat.question.cli_agent.is_some()
        || super::question::screens::agent_shown(&tab.term.screen)
        || pane.chat.identity_unverified
        || job
            .linked
            .as_ref()
            .is_some_and(|link| followed(pane, tab.resume_id.as_deref(), &job.from_session).as_ref() != Some(&link.new))
        || pane.chat.first_sent
        || pane.model.has_earlier
        || real_prompts(&pane.model).next().is_some()
}

impl FirstRead {
    /// For the handover's own first message (`own_first_message`), as its Enter goes.
    pub(super) fn submitted(tab: &Tab) -> Option<Self> {
        let h = tab.in_place.as_ref()?;
        if !h.file_prompt || h.stage != Stage::Sending {
            return None;
        }
        let pane = tab.pane.as_ref()?;
        if pane.chat.first_sent
            || pane.model.has_earlier
            || pane.model.agent.is_some()
            || pane.model.chat.prompt.is_some_and(|at| Some(at) != pane.model.chat.local_clear)
            || real_prompts(&pane.model).next().is_some()
        {
            read_gave_up(&h.saved, "the handover would not be the first message");
            return None;
        }
        let Some(session) = followed(pane, tab.resume_id.as_deref(), &h.from_session) else {
            read_gave_up(&h.saved, "the tab had not followed /clear to the new session");
            return None;
        };
        let Ok(saved) = std::path::absolute(&h.saved) else {
            read_gave_up(&h.saved, "the file path could not be resolved");
            return None;
        };
        Some(Self {
            session,
            saved,
            prompt: h.prompt.clone(),
            epoch: pane.chat.output_epoch,
            due: Instant::now() + READ_WAIT,
            answered: None,
            held: None,
            automatic: automatic(h),
            unattended: h.seen.unattended,
            dialog_since: h.seen.dialog_since,
            blocker: "the submitted first message was not yet recorded",
        })
    }

    #[cfg(test)]
    pub(crate) fn for_test(session: &str, saved: &std::path::Path, prompt: &str) -> Self {
        Self {
            session: session.to_owned(),
            saved: std::path::absolute(saved).unwrap(),
            prompt: prompt.to_owned(),
            epoch: 0,
            due: Instant::now() + READ_WAIT,
            answered: None,
            held: None,
            automatic: false,
            unattended: false,
            dialog_since: None,
            blocker: "",
        }
    }

    /// A JSON tab's request to read `path` in `session` is this handover's Read of its saved file.
    pub(super) fn stream_matches(&self, session: Option<&str>, path: &str) -> bool {
        // Elsewhere names keep their case and `\` is no separator: only the same path counts.
        #[cfg(not(windows))]
        let same = |a: &std::path::Path, b: &std::path::Path| a == b;
        #[cfg(windows)]
        let same = |a: &std::path::Path, b: &std::path::Path| {
            let norm = |p: &std::path::Path| p.to_string_lossy().replace('/', "\\").to_lowercase();
            norm(a) == norm(b)
        };
        session.is_some_and(|s| s.eq_ignore_ascii_case(&self.session))
            && std::path::absolute(path).is_ok_and(|p| same(&p, &self.saved))
    }

    fn is_first_prompt(&self, model: &crate::view::model::Model) -> bool {
        let mut prompts = real_prompts(model);
        !model.has_earlier
            && model.agent.is_none()
            && prompts.next().is_some_and(|(at, text)| Some(at) == model.chat.prompt && text == self.prompt)
            && prompts.next().is_none()
    }
}

/// `/clear` itself can already be in the new transcript, before any model turn. Skip only a
/// single leading record with the CLI's local command envelope, not a user message that says it.
fn real_prompts(model: &crate::view::model::Model) -> impl Iterator<Item = (u64, &str)> {
    let mut prompts = model
        .items
        .iter()
        .filter_map(|(id, item)| match &item.kind {
            ItemKind::Prompt { text, synthetic: false, queued: false, .. } => Some((id.offset, text.as_str())),
            _ => None,
        })
        .peekable();
    if prompts.peek().is_some_and(|&(at, text)| Some(at) == model.chat.local_clear && text == "/clear") {
        prompts.next();
    }
    prompts
}

pub(super) fn read_gave_up(saved: &std::path::Path, why: &str) {
    let name = saved.file_name().unwrap_or_default();
    let line = format!("Claude Switch: automatic handover Read gave up for {name:?}: {why}\n");
    #[cfg(windows)]
    {
        let line: Vec<u16> = line.encode_utf16().chain([0]).collect();
        // SAFETY: the UTF-16 string is NUL-terminated and lives through the call.
        unsafe { windows_sys::Win32::System::Diagnostics::Debug::OutputDebugStringW(line.as_ptr()) };
    }
    #[cfg(not(windows))]
    eprint!("{line}");
}

impl super::Chat {
    /// Puts a stopped handover's first message in an empty message box, for one Send. False
    /// when the box already holds something of the user's.
    pub(crate) fn offer_handover(&mut self, prompt: &str) -> bool {
        if self.has_draft() {
            return false;
        }
        self.editor.set(prompt.to_owned());
        true
    }

    pub(super) fn drop_handover_read(&mut self, why: &str) {
        if let Some(read) = self.handover_read.take() {
            read_gave_up(&read.saved, why);
        }
    }
}

enum Step {
    Wait,
    Fail(&'static str),
    SaveFailed(String),
    /// An automatic one is tried again with the same summary, for this reason.
    RetryAuto(&'static str),
    /// The tab followed the CLI to this new session: link it now (`in_place_link`).
    Followed(String),
    Done(String),
    /// In-place `/compact` finished (`compact_boundary` recorded in the same session's JSONL).
    Compacted,
    /// The follow-up continue message after an automatic compaction was entered through the gate.
    CompactContinued,
    /// Compaction finished, but the follow-up continue message could not be sent (user typed
    /// something or the gate could not send it). Shown on the card with no retry loop.
    CompactContinueSkipped(&'static str),
}

// Only an uninterrupted wait behind a dialog or menu earns this exception.
// A minimized window does not contribute to that wait.
fn unattended(now: Instant, automatic: bool, writable: bool, minimized: bool, since: &mut Option<Instant>) -> bool {
    if writable || minimized || !automatic {
        *since = None;
        return automatic && !writable && minimized;
    }
    now.saturating_duration_since(*since.get_or_insert(now)) >= UNATTENDED
}

fn update_read_window(chat: &mut Chat, now: Instant, writable: bool, minimized: bool) {
    let can = chat.handover_read.as_mut().is_some_and(|read| {
        read.unattended = unattended(now, read.automatic, writable, minimized, &mut read.dialog_since);
        read.unattended
    });
    super::question::handover_read_unattended(chat, can);
}

impl AppState {
    #[cfg(test)]
    pub(super) fn handover_reads_tick(&mut self, now: Instant, may_write: bool) -> bool {
        self.handover_reads_tick_in(now, may_write, false)
    }

    /// `only_minimized`: that alone keeps the window from taking writes.
    pub(super) fn handover_reads_tick_in(
        &mut self,
        now: Instant,
        window_allows_writes: bool,
        only_minimized: bool,
    ) -> bool {
        let mut candidates = Vec::new();
        let mut changed = false;
        for tab in &mut self.tabs.list {
            let Some(pane) = &mut tab.pane else { continue };
            if pane.chat.handover_read.is_none() {
                continue;
            }
            update_read_window(&mut pane.chat, now, window_allows_writes, only_minimized);
            let may_write = window_allows_writes || pane.chat.handover_read.as_ref().is_some_and(|r| r.unattended);
            if let Some(st) = &mut tab.stream {
                if may_write {
                    changed |= super::stream::allow_handover_reads(st, &pane.chat, tab.resume_id.as_deref());
                }
                continue;
            }
            match pane.chat.handover_read.as_mut() {
                Some(read) if !may_write => read.held = read.held.or(Some(now)),
                Some(read) => {
                    if let Some(since) = read.held.take() {
                        read.due += now.saturating_duration_since(since);
                    }
                }
                None => {}
            }
            let Some(read) = pane.chat.handover_read.as_ref() else { continue };
            let first_prompt = read.is_first_prompt(&pane.model);
            let ended = pane.model.chat.latest.is_some_and(|(_, phase)| phase == super::ChatPhase::EndTurn);
            let abandon = if tab.term.ended.is_some() {
                Some("the tab's program ended")
            } else if pane.pinned_id() != Some(read.session.as_str()) {
                Some("the tab no longer shows the handover session")
            } else if pane.model.has_earlier {
                Some("the first message was outside the transcript read limit")
            } else if real_prompts(&pane.model).next().is_some() && !first_prompt {
                Some("the transcript did not show this handover as its first message")
            } else if first_prompt && (ended || pane.model.chat.delivery > pane.model.chat.prompt) {
                Some("the first turn ended")
            } else {
                None
            };
            if let Some(why) = abandon {
                pane.chat.drop_handover_read(why);
                continue;
            }
            let blocker = if !may_write {
                "the window did not allow writes"
            } else if !first_prompt {
                "the submitted first message was not yet recorded"
            } else if pane.chat.output_epoch == read.epoch || !pane.chat.quiet(now) {
                "the terminal had not drawn a fresh, quiet screen"
            } else if pane.chat.question_notice().is_some() {
                "another answer was in progress"
            } else {
                match super::question::handover_read_blocker(&pane.model, &tab.term.screen, &read.saved, read.answered)
                {
                    Some(why) => why,
                    None if now < read.due || read.answered.is_some() => {
                        candidates.push((tab.id, read.session.clone()));
                        "the live session or permission could not be rechecked"
                    }
                    None => read.blocker,
                }
            };
            if may_write && now >= read.due && read.answered.is_none() {
                pane.chat.drop_handover_read(blocker);
            } else {
                pane.chat.handover_read.as_mut().unwrap().blocker = blocker;
            }
        }
        for (id, session) in candidates {
            if self.recheck_tab_identity(id).as_deref() != Some(session.as_str()) {
                continue;
            }
            let Some(tab) = self.tabs.get_mut(id) else { continue };
            let Some(pane) = &tab.pane else { continue };
            let Some(read) = pane.chat.handover_read.as_ref().filter(|read| read.is_first_prompt(&pane.model)) else {
                continue;
            };
            let (saved, unattended) = (read.saved.clone(), read.unattended);
            if super::question::approve_handover_read(tab, now, &saved) {
                let chat = &mut tab.pane.as_mut().unwrap().chat;
                if let Some(read) = &mut chat.handover_read {
                    read.epoch = chat.output_epoch;
                }
                super::question::handover_read_unattended(chat, unattended);
                changed = true;
            }
        }
        changed
    }

    /// What only tab `tab` shows and would hold an in-place handover of `session` before its
    /// `/clear` (a draft, a picture or a send in its box, a subagent's conversation open in it,
    /// or, after one stopped for it, its terminal view), if anything: checked before an automatic
    /// summary is paid for (review C1, 2026-12-03). Chat off alone is no reason: the handover
    /// turns Chat on in its tab.
    pub(crate) fn in_place_blocker(&self, tab: u64, session: &str) -> Option<&'static str> {
        let t = self.tabs.get(tab)?;
        let pane = t.pane.as_ref()?;
        let chat = &pane.chat;
        if t.stream.is_some() {
            // A JSON tab writes to its process: only a draft in its box holds it, and Claude Code
            // still busy after a try stopped for that (`rest_blocker`).
            if chat.has_draft() {
                return Some(WAITS_BOX);
            }
            let waited =
                t.auto.blocked.as_ref().is_some_and(|(of, why)| of.eq_ignore_ascii_case(session) && *why == WAITS_REST);
            let busy = t.stream.as_ref().is_some_and(|st| !st.session.at_rest() || st.session.hold().is_some());
            return (waited && busy).then_some(WAITS_REST);
        }
        if pane.model.agent.is_some() || chat.question.cli_agent.is_some() {
            return Some(WAITS_AGENT);
        }
        if chat.has_draft() || chat.locked() || !chat.outbox.is_empty() {
            return Some(WAITS_BOX);
        }
        let stopped_for_it = t.auto.chat_off.as_deref().is_some_and(|of| of.eq_ignore_ascii_case(session));
        (!chat.enabled && stopped_for_it).then_some(WAITS_TERMINAL)
    }

    /// As `in_place_tick_in`, in a window that takes writes.
    #[cfg(test)]
    pub(super) fn in_place_tick(&mut self, now: Instant) -> bool {
        self.in_place_tick_in(now, true)
    }

    /// One step for every tab with an in-place handover. True when something changed.
    /// `may_write`: the window takes writes (not minimized, no dialog or menu over it).
    pub(super) fn in_place_tick_in(&mut self, now: Instant, may_write: bool) -> bool {
        // A job's /clear still in the gate's hands checks the job itself before its Enter, so a
        // job that ends needs nothing here: its line is taken back off, never entered.
        for tab in self.tabs.list.iter_mut().filter(|t| t.in_place.is_none()) {
            if let Some(pane) = tab.pane.as_mut() {
                pane.chat.end_job_clear();
            }
        }
        let ids: Vec<u64> = self.tabs.list.iter().filter(|t| t.in_place.is_some()).map(|t| t.id).collect();
        let mut changed = false;
        let mut held = Vec::new();
        for id in ids {
            self.in_place_front(id);
            if let Some(why) = self.in_place_held(id, now, may_write) {
                changed |= self.in_place_note_held(id, now, why);
                held.push(id);
                continue;
            }
            let step = match self.in_place_step(id, now) {
                Step::Fail(reason) => {
                    let again = self.tabs.get(id).and_then(|t| {
                        let job = t.in_place.as_ref()?;
                        passes(job, t.auto.keeps_summary(&job.from_session), reason)
                    });
                    again.map_or(Step::Fail(reason), Step::RetryAuto)
                }
                step => step,
            };
            match step {
                Step::Wait => {}
                Step::Fail(reason) => {
                    self.unqueue_handover(id);
                    self.in_place_failed(id, reason);
                    changed = true;
                }
                Step::SaveFailed(reason) => {
                    self.in_place_failed(id, &reason);
                    changed = true;
                }
                Step::RetryAuto(why) => {
                    let retry = if why == LAND_LATER {
                        "Automatic handover will retry: Claude Code was not at rest long enough for /clear."
                    } else {
                        "Automatic handover will retry: the old session changed before /clear."
                    };
                    if let Some(job) = self.tabs.get_mut(id).and_then(|t| t.in_place.take()) {
                        // The next try saves its own, with what came in since: this one goes, unless
                        // the file is the only copy of its summary.
                        if !job.saved.as_os_str().is_empty() {
                            let kept = self.tabs.get(id).is_some_and(|t| t.auto.keeps_summary(&job.from_session));
                            let gone = kept
                                && matches!(&self.source, crate::source::Source::Real(roots)
                                    if claude_switch_core::compact::discard_unopened(roots, &job.saved).is_ok());
                            if !gone {
                                self.in_place_settled(&job);
                            }
                        }
                        if let Some(t) = self.tabs.get_mut(id) {
                            let mut card = job
                                .seen
                                .progress
                                .clone()
                                .unwrap_or_else(|| crate::handover_progress::Card::for_job(&job));
                            card.stop(retry);
                            t.handover_card = Some(card);
                        }
                        let after = if why == LAND_LATER { UNATTENDED } else { crate::auto_handover::LAND_AGAIN };
                        self.auto_land_again(id, &job.from_session, why, after);
                        changed = true;
                    }
                }
                Step::Followed(new) => {
                    self.in_place_link(id, &new);
                    changed = true;
                }
                Step::Done(new) => {
                    self.in_place_done(id, &new);
                    changed = true;
                }
                Step::Compacted => {
                    self.in_place_compacted(id, now);
                    changed = true;
                }
                Step::CompactContinued => {
                    if let Some(pane) = self.tabs.get_mut(id).and_then(|t| t.pane.as_mut()) {
                        let _ = pane.chat.take_goal_outcome();
                    }
                    self.in_place_compact_continued(id, now);
                    changed = true;
                }
                Step::CompactContinueSkipped(reason) => {
                    self.unqueue_handover(id);
                    self.in_place_compact_continue_skipped(id, reason);
                    changed = true;
                }
            }
        }
        changed |= self.handover_offers_tick(now);
        changed |= self.late_compact_tick();
        changed |= self.delete_after_tick(now);
        changed |= self.adopt_account_copies();
        changed |= self.shell_open_failures();
        changed |= self.delete_left_originals();
        self.in_place_clear_held_notice(&held) | changed
    }

    /// A handover stopped after its `/clear` ran, or may have (`in_place_failed`): its first
    /// message goes into the message box now when the tab shows the new, empty session and the
    /// box is free (or already holds exactly it: the gate keeps the draft of a send it could not
    /// finish), and is kept for that box otherwise (`Offer`).
    pub(crate) fn offer_after_clear(
        &mut self,
        id: u64,
        job: crate::handover_in_place::InPlace,
    ) -> crate::handover_in_place::Offered {
        use crate::handover_in_place::{Offer, Offered};
        let demo = self.source.is_demo();
        let original = self.original_stamp(&job.from_session);
        // The links were taken back: what the old session is marked handed over to now.
        let handed_over = self.marks.handed_over_to(&job.from_session).map(str::to_owned);
        let Some(tab) = self.tabs.get_mut(id) else { return Offered::No };
        let simulated = demo || tab.pane.as_ref().is_some_and(|pane| pane.chat.demo);
        if !tab.term.running() && !simulated {
            return Offered::No;
        }
        // The session this job followed, when it got that far: only that one takes it.
        let expected = job.linked.as_ref().map(|link| link.new.clone()).or_else(|| job.seen.destination.clone());
        let mut job = job;
        (job.linked, job.seen.entered) = (None, false);
        // What the Send may delete, when that was asked for: the original as it is now (V2-N1).
        job.seen.original = job.seen.original.or(original);
        let mut offer = Offer { job, since: Instant::now(), expected, put: None, entered: false, handed_over };
        let put = tab.pane.as_mut().and_then(|pane| {
            let pin = pane.pinned_id().filter(|pin| !pin.eq_ignore_ascii_case(&offer.job.from_session))?.to_owned();
            if offer.expected.as_deref().is_some_and(|new| !new.eq_ignore_ascii_case(&pin)) {
                return None;
            }
            if destination_not_ready(pane, &pin, &offer.job.from_session).is_some() {
                return None;
            }
            let prompt = &offer.job.prompt;
            (pane.chat.editor.text == *prompt || pane.chat.offer_handover(prompt)).then_some(pin)
        });
        let offered = if put.is_some() { Offered::InBox } else { Offered::Later };
        offer.put = put;
        tab.handover_offer = Some(offer);
        offered
    }

    /// Observes a late `compact_boundary` arriving after an in-place `/compact` timed out:
    /// re-arms the watcher (undoing the ask-first downgrade), removes leftover hook files, and
    /// clears the timeout card.
    fn late_compact_tick(&mut self) -> bool {
        let mut completed = Vec::new();
        for tab in &mut self.tabs.list {
            // A handover or compaction started in the tab since owns its boundary and re-arming
            // (`rearm_after_compact` clears this once it compacts): acting here as well would
            // re-arm the watcher under it and could type a second `/compact`.
            if tab.in_place.is_some() {
                continue;
            }
            let Some((session, floor)) = tab.auto.late_compact.clone() else { continue };
            if tab.resume_id.as_deref() != Some(session.as_str()) {
                tab.auto.late_compact = None;
                continue;
            }
            let Some(pane) = tab.pane.as_ref() else { continue };
            if pane.model.chat.compact_boundary_at.is_some_and(|at| at >= floor) {
                let post_context = pane.chat_info().effective_context();
                let end_floor = super::goal::transcript_end(pane);
                tab.auto.late_compact = None;
                tab.auto.ask = false;
                tab.auto.rearm_after_compact(&session, end_floor, post_context);
                tab.handover_card.take_if(|c| c.source.eq_ignore_ascii_case(&session));
                completed.push((tab.id, session, tab.label.clone()));
            }
        }
        let changed = !completed.is_empty();
        for (id, session, name) in completed {
            self.forget_rollover_hints(&session);
            let text = if self.tabs.active == Some(id) {
                "Compacted: this tab continues in the same session.".to_owned()
            } else {
                format!("Compacted: \"{name}\" continues in the same session.")
            };
            self.toast(text, Instant::now());
        }
        changed
    }

    /// One step for every stopped handover kept for the message box (`Offer`). True when
    /// something changed.
    fn handover_offers_tick(&mut self, now: Instant) -> bool {
        use crate::handover_in_place::OFFER_WAIT;
        let demo = self.source.is_demo();
        let ids: Vec<u64> = self.tabs.list.iter().filter(|t| t.handover_offer.is_some()).map(|t| t.id).collect();
        let mut changed = false;
        let mut notices = Vec::new();
        if !ids.is_empty() && self.tabs.list.iter().any(|t| t.handover_offer.as_ref().is_some_and(|o| o.entered)) {
            // Handed over elsewhere since, by another window too: the file is read first.
            if let Err(e) = self.refresh_marks() {
                self.error("Could not read session marks", e);
            }
        }
        for id in ids {
            // Handed over elsewhere after the offer was made: its Send must not overwrite that
            // continuation (a second one, `handedOverTo` replaced; review C2, 2026-12-03).
            let elsewhere = self.tabs.get(id).and_then(|t| t.handover_offer.as_ref()).is_some_and(|o| {
                o.entered && self.marks.handed_over_to(&o.job.from_session).map(str::to_owned) != o.handed_over
            });
            // The original went on after the offer was made: the summary no longer covers it. The
            // same rule as the delete's (`original_unchanged`): bookkeeping, and for a handover the
            // session asked for itself the skill's own tail, is no going on (release review 2, 3).
            let went_on = self
                .tabs
                .get(id)
                .and_then(|t| t.handover_offer.as_ref())
                .and_then(|o| o.job.seen.original.map(|stamp| (o.job.from_session.clone(), stamp)))
                .is_some_and(|(from, stamp)| !self.original_unchanged(&from, stamp));
            let Some(tab) = self.tabs.get_mut(id) else { continue };
            let simulated = demo || tab.pane.as_ref().is_some_and(|pane| pane.chat.demo);
            let current = tab.resume_id.clone();
            let (Some(pane), Some(offer)) = (tab.pane.as_mut(), tab.handover_offer.as_mut()) else { continue };
            let from = offer.job.from_session.clone();
            if offer.entered && elsewhere {
                let job = tab.handover_offer.take().unwrap().job;
                self.in_place_settled(&job);
                let text = format!(
                    "\"{}\" was handed over elsewhere after this handover was offered, so the summary was sent as an ordinary message: the original's continuation stays as it is.",
                    job.from_name
                );
                notices.push((id, job.from_name.clone(), text));
                changed = true;
                continue;
            }
            if offer.entered && went_on {
                // Sent late, after the original went on elsewhere: it went as an ordinary message.
                // The original is not marked handed over, keeps its pin and its goal, and is not
                // deleted (verification round 2, W1-N1, 2026-12-01).
                let job = tab.handover_offer.take().unwrap().job;
                self.in_place_settled(&job);
                let text = format!(
                    "\"{}\" changed after the handover was offered, so the summary was sent as an ordinary message: the original is kept as it is, with its pin and goal.",
                    job.from_name
                );
                notices.push((id, job.from_name.clone(), text));
                changed = true;
                continue;
            }
            if offer.entered {
                // The user sent it as it is: it finishes as the handover it was.
                let new = offer.put.clone().unwrap_or_default();
                let mut job = tab.handover_offer.take().unwrap().job;
                (job.stage, job.seen.entered) = (Stage::Sending, true);
                // Finished through the tab's job slot, which another handover started meanwhile
                // may hold: that one is put back as it was (verification V2-N3, 2026-12-01).
                let other = tab.in_place.replace(job);
                self.in_place_done(id, &new);
                if let Some(t) = self.tabs.get_mut(id) {
                    t.in_place = other;
                }
                changed = true;
                continue;
            }
            let keep = if !tab.term.running() && !simulated {
                false
            } else if let Some(put) = &offer.put {
                // Kept while the box holds it (or the gate is sending it) in the session it was
                // put for; the user's own edit, or another session, makes it theirs.
                pane.pinned_id().is_some_and(|pin| pin.eq_ignore_ascii_case(put))
                    && (pane.chat.locked() || pane.chat.editor.text == offer.job.prompt)
            } else if let Some(new) = followed(pane, current.as_deref(), &from) {
                let other = offer.expected.as_deref().is_some_and(|expected| !expected.eq_ignore_ascii_case(&new));
                match destination_not_ready(pane, &new, &from) {
                    _ if other => false,
                    Some(Step::Wait) => now < offer.since + OFFER_WAIT,
                    Some(_) => false,
                    None if pane.chat.has_draft() || pane.chat.locked() => now < offer.since + OFFER_WAIT,
                    None => {
                        pane.chat.editor.set(offer.job.prompt.clone());
                        if let Some(card) = &mut tab.handover_card
                            && card.failure.is_some()
                            && card.source == from
                        {
                            card.destination = Some(new.clone());
                        }
                        offer.put = Some(new);
                        let text = format!(
                            "The conversation of \"{}\" was cleared without its handover. The handover is in the message box: press Send to continue from it, as the handover. It is saved at {}.",
                            offer.job.from_name,
                            offer.job.saved.display()
                        );
                        notices.push((id, offer.job.from_name.clone(), text));
                        changed = true;
                        continue;
                    }
                }
            } else {
                now < offer.since + OFFER_WAIT
            };
            if !keep {
                tab.handover_offer = None;
                changed = true;
            }
        }
        for (id, name, text) in notices {
            let title = self.not_continued_title(id, &name);
            self.warn(&title, text);
        }
        changed
    }

    /// The job's `/clear` did not show on the input in time, and its Enter was never written.
    /// Once the gate is done with that line (taken back, or never seen), the job waits
    /// [`CLEAR_SETTLE`] and types it again from `Stage::Clear`, with every check of the first
    /// try, only if the CLI then shows a quiet, empty input: a late echo of the first `/clear`
    /// (or anything else on the input) stops the job instead, so `/clear` is never typed twice
    /// on one line nor left there unowned. Up to [`CLEAR_TRIES`] in all.
    fn clear_not_shown(tab: &mut crate::tabs::Tab, now: Instant) -> Step {
        let compact = tab.in_place.as_ref().is_some_and(|job| job.seen.compact_in_place);
        let withheld =
            if compact { super::submission::WITHHELD_COMPACT_NOT_SHOWN } else { super::submission::WITHHELD_NOT_SHOWN };
        let keep = |tab: &mut crate::tabs::Tab| {
            if let Some(pane) = tab.pane.as_mut() {
                pane.chat.clear_withheld = Some(withheld);
            }
            Step::Wait
        };
        if tab.pane.as_ref().is_some_and(|pane| pane.chat.job_clear.is_some()) {
            return keep(tab); // Still being taken back: wait for how that ends.
        }
        let Some(job) = tab.in_place.as_mut() else { return Step::Wait };
        if job.seen.clear_tries + 1 >= CLEAR_TRIES {
            return Step::Fail(if compact { COMPACT_NOT_SHOWN } else { CLEAR_NOT_SHOWN });
        }
        let since = *job.seen.not_shown.get_or_insert(now);
        if now < since + CLEAR_SETTLE {
            return keep(tab);
        }
        let demo = tab.pane.as_ref().is_some_and(|pane| pane.chat.demo);
        let input = super::submission::screen::prompt(&tab.term.screen);
        let quiet = demo
            || tab.pane.as_ref().is_some_and(|pane| {
                pane.chat.last_output.is_none_or(|at| now.saturating_duration_since(at) >= super::QUIET)
            });
        match input.as_deref() {
            Some("") if quiet => {}
            // Something arrived on the input after all (the first command, late): not Switch's to
            // type over or take back without seeing it whole.
            Some(text) if !text.is_empty() && !demo => {
                return Step::Fail(if compact { COMPACT_LATE } else { CLEAR_LATE });
            }
            _ => return keep(tab), // Not readable or not quiet yet; the step's deadline decides.
        }
        let job = tab.in_place.as_mut().unwrap();
        job.seen.clear_tries += 1;
        job.seen.not_shown = None;
        job.seen.typed = None;
        job.seen.refused = None;
        job.stage = Stage::Clear;
        job.since = now;
        if let Some(pane) = tab.pane.as_mut() {
            // Only the gate's own notice about that line; anything else in the box stays.
            let chat = &mut pane.chat;
            if chat
                .error
                .is_some_and(|e| e == super::submission::COMMAND_TIMEOUT || e == super::submission::COMMAND_WITHDRAWN)
            {
                chat.error = None;
            }
        }
        Step::Wait
    }

    /// The user came back to the tab of a running job (it was behind at the last tick): the
    /// keyboard leaves its terminal drawer, where it may have stayed since the handover's skill
    /// was typed there, so the gate, which writes nothing to the tab in front while its drawer
    /// has the keyboard, goes on. A click into the drawer after that is the user's, and holds the
    /// job as before (`DRAWER`, `Held::Drawer`).
    fn in_place_front(&mut self, id: u64) {
        let shown = self.tabs.active == Some(id);
        let Some(tab) = self.tabs.get_mut(id) else { return };
        if tab.stream.is_some() {
            return;
        }
        let Some(job) = tab.in_place.as_mut() else { return };
        let back = shown && job.seen.front == Some(false);
        if job.seen.front.is_some() {
            job.seen.front = Some(shown);
        }
        if back && let Some(pane) = tab.pane.as_mut() {
            pane.chat.release_drawer_focus();
        }
    }

    /// A job held after its `/clear` for more than a moment says so, lastingly: the session is
    /// cleared and nothing goes on until what holds it is gone (in the bar, on the tab's mark,
    /// and through the tray), and the notice says what that is. A new reason while the notice is
    /// up puts up its own text; the tray says each reason once. True when the notice went up or
    /// changed now.
    fn in_place_note_held(&mut self, id: u64, now: Instant, why: crate::handover_in_place::Held) -> bool {
        let Some(job) = self.tabs.get_mut(id).and_then(|tab| tab.in_place.as_mut()) else { return false };
        let long = job.seen.held.is_some_and(|since| now.saturating_duration_since(since) >= HELD_NOTE);
        if job.stage == Stage::Clear || job.seen.noted == Some(why) || !long {
            return false;
        }
        job.seen.noted = Some(why);
        if !job.seen.told.contains(&why) {
            job.seen.told.push(why);
            job.seen.alert = true;
        }
        let text = held_text(job, why);
        self.warn(crate::handover_in_place::HELD_TITLE, text);
        true
    }

    /// The notice of `in_place_note_held` goes once no job is held that way any more.
    fn in_place_clear_held_notice(&mut self, held: &[u64]) -> bool {
        let mut changed = false;
        for tab in &mut self.tabs.list {
            if let Some(job) = tab.in_place.as_mut().filter(|job| job.seen.noted.is_some())
                && !held.contains(&tab.id)
            {
                (job.seen.noted, job.seen.alert) = (None, false);
                job.seen.told.clear();
                changed = true;
            }
        }
        // The bar is one for every tab: once the job it may describe goes on, it says the next
        // one still held, if any, so it never speaks of a job that is no longer held (review C3).
        let Some(bar) = self.info.as_ref().filter(|bar| bar.title() == crate::handover_in_place::HELD_TITLE) else {
            return changed;
        };
        let texts: Vec<String> = self
            .tabs
            .list
            .iter()
            .filter_map(|tab| tab.in_place.as_ref())
            .filter_map(|job| Some(held_text(job, job.seen.noted?)))
            .collect();
        if texts.iter().any(|text| text == bar.message()) {
            return changed;
        }
        match texts.into_iter().next() {
            Some(text) => self.warn(crate::handover_in_place::HELD_TITLE, text),
            None => self.info = None,
        }
        true
    }

    /// Why the job's step cannot run now, for a reason that is not Claude Code's: the window
    /// takes no writes (minimized, a dialog or menu over it); once `/clear` has run, the tab shows
    /// its terminal (every write goes through Chat); or the handover's Enter could not be written
    /// and the box that offers Press Enter is in a tab not in front. A tab merely behind another
    /// is no reason: the gate writes into it as into the tab in front (owner, 2026-12-03: a
    /// handover moved the user from the tab they were working in). That time does not count
    /// against the step's deadline: a handover whose `/clear` already ran still goes once the
    /// reason is gone, rather than leaving the session cleared without it. Before `/clear` a tab
    /// showing its terminal still stops at the deadline (the session is untouched then). An ended
    /// program is never held: its step stops the job at once.
    fn in_place_held(&mut self, id: u64, now: Instant, may_write: bool) -> Option<crate::handover_in_place::Held> {
        use crate::handover_in_place::Held;
        let shown = self.tabs.active == Some(id);
        let demo = self.source.is_demo();
        let tab = self.tabs.get_mut(id)?;
        let chat = tab.pane.as_ref().map(|pane| &pane.chat);
        let simulated = demo || chat.is_some_and(|chat| chat.demo);
        let terminal = chat.is_some_and(|chat| !chat.enabled);
        let drawer = shown && chat.is_some_and(Chat::drawer_has_keyboard);
        let asks_enter = !shown && chat.is_some_and(Chat::enter_only);
        let running = tab.term.running() || simulated;
        // A JSON tab writes to its process, not to a screen: neither the window nor its view
        // matters to it.
        let stream = tab.stream.is_some();
        let job = tab.in_place.as_mut()?;
        let held = if !running || stream {
            None
        } else if !may_write && !job.seen.unattended {
            // Once `/compact` was entered, nothing more is written; we only watch for its boundary.
            (!(job.seen.compact_in_place && job.stage == Stage::Follow && job.seen.clear_entered))
                .then_some(Held::Window)
        } else if job.stage == Stage::Prompt && terminal && !job.seen.compact_in_place {
            Some(Held::Terminal)
        } else if job.stage == Stage::Prompt && drawer && !job.seen.compact_in_place {
            // After `/clear` the user's click into the drawer must not run the clock out.
            Some(Held::Drawer)
        } else if job.stage == Stage::Sending && !job.seen.entered && asks_enter && !job.seen.compact_in_place {
            Some(Held::Enter)
        } else {
            None
        };
        job.hold(held.is_some(), now);
        held
    }

    /// An automatic handover runs unattended: a minimized window does not hold it, and a dialog or
    /// menu left open only for a while. Until 2026-12-22 a finished one waited, saying nothing, for
    /// as long as the window was minimized or had a dialog over it (overnight, in three tabs).
    pub(super) fn release_automatic(&mut self, now: Instant, window_allows_writes: bool, only_minimized: bool) {
        for tab in &mut self.tabs.list {
            if let Some(pane) = &mut tab.pane {
                update_read_window(&mut pane.chat, now, window_allows_writes, only_minimized);
            }
            if let Some(job) = &mut tab.in_place {
                job.seen.unattended =
                    unattended(now, automatic(job), window_allows_writes, only_minimized, &mut job.seen.dialog_since);
            }
        }
    }

    /// A handover that stops while its first message still waits in the gate's queue (behind text
    /// on the CLI input, say) must not go by itself later, after the notice said nothing else
    /// was sent: it leaves the queue and stays in the box.
    fn unqueue_handover(&mut self, id: u64) {
        let Some(tab) = self.tabs.get_mut(id) else { return };
        if own_first_message(tab)
            && let Some(pane) = tab.pane.as_mut()
        {
            pane.chat.queue = None;
            if pane.chat.waiting().is_some() || pane.chat.enter_only() {
                pane.chat.interrupt_submission();
            }
        }
    }

    /// Whether an in-place handover waits (the tick then polls), or something left of one: an
    /// offer not yet in the box, a deletion waiting for the tab. One already in the box needs no
    /// poll: its Send runs the tick that finishes it.
    pub(super) fn in_place_waiting(&self) -> bool {
        self.tabs.list.iter().any(|t| {
            t.in_place.is_some()
                || t.handover_offer.as_ref().is_some_and(|offer| offer.put.is_none())
                || t.delete_after.is_some()
        })
    }

    fn in_place_step(&mut self, id: u64, now: Instant) -> Step {
        if self.tabs.get(id).is_some_and(|t| t.stream.is_some()) {
            // A JSON tab: nothing is typed, and the tab need not be in front (`in_place::stream`).
            return self.stream_in_place_step(id, now);
        }
        // The tab need not be in front: the gate writes into a tab behind as into the one in front
        // (owner, 2026-12-03). Only the drawer's keyboard is the shown tab's alone.
        let shown = self.tabs.active == Some(id);
        let demo = self.source.is_demo();
        let Some(tab) = self.tabs.get_mut(id) else { return Step::Wait };
        let Some(job) = &tab.in_place else { return Step::Wait };
        // Demo tabs run no program; their Chat view simulates the writes.
        let simulated = demo || tab.pane.as_ref().is_some_and(|pane| pane.chat.demo);
        if !tab.term.running() && !simulated {
            return if job.seen.compact_in_place && matches!(job.stage, Stage::Prompt | Stage::Sending) {
                Step::CompactContinueSkipped("the tab's program ended before Switch could send the continue message")
            } else {
                Step::Fail("the tab's program ended")
            };
        }
        let unverified = tab.pane.as_ref().is_some_and(|pane| pane.chat.identity_unverified);
        let past = now >= job.deadline();
        // While `/compact` is running, large 600K–1M contexts can exceed the 5-minute idle cap:
        // keep waiting as long as Claude Code still shows a working indicator, or stopped showing
        // it less than `COMPACT_IDLE_GRACE` ago (one frame without it is no end), up to the
        // 20-minute hard cap. The step goes on meanwhile, so a `compact_boundary` that lands then
        // still finishes the compaction (and sends the continue message after an automatic one).
        let hard_cap = job.seen.compact_started.unwrap_or(job.since) + crate::handover_in_place::COMPACT_MAX_WAIT;
        let extended = past
            && job.stage == Stage::Follow
            && job.seen.compact_in_place
            && job.seen.clear_entered
            && now < hard_cap
            && {
                let working = super::submission::screen::working(&tab.term.screen);
                let seen = &mut tab.in_place.as_mut().unwrap().seen;
                if working {
                    seen.compact_idle_since = None;
                    true
                } else {
                    now < *seen.compact_idle_since.get_or_insert(now) + crate::handover_in_place::COMPACT_IDLE_GRACE
                }
            };
        let Some(job) = &tab.in_place else { return Step::Wait };
        if past && !extended {
            let chat = tab.pane.as_ref().map(|pane| &pane.chat);
            let terminal = chat.is_some_and(|chat| !chat.enabled);
            // What this job itself last met, never a notice someone else left in the box.
            let busy = chat.is_some_and(|chat| chat.has_draft() || chat.locked());
            let drawer = shown && chat.is_some_and(|chat| chat.drawer_has_keyboard());
            let agent = tab.pane.as_ref().is_some_and(|pane| pane.model.agent.is_some());
            let unread = !shown && tab.pane.as_ref().is_some_and(|pane| !super::goal::current_sample(pane));
            // Its own Enter went (done below), or the user is asked to press it: no deadline.
            let sending = job.stage == Stage::Sending;
            let waits_enter = sending && (job.seen.entered || chat.is_some_and(Chat::enter_only));
            // After `/clear` the session is empty: a first message that could not go in time
            // gets its time once more before the handover stops (owner, 2026-12-01: a retry a
            // few minutes later went through where the first try left an empty window).
            if job.stage == Stage::Prompt && !job.seen.compact_in_place && !job.seen.prompt_retried {
                let job = tab.in_place.as_mut().unwrap();
                job.seen.prompt_retried = true;
                job.since = now;
                return Step::Wait;
            }
            // The same once `/clear` was entered and the tab has not yet followed it: a live record
            // read late (a slow scan, a record being rewritten) is no reason to stop with the
            // session cleared. Stopped after that, the handover waits for the box (`Offer`).
            if job.stage == Stage::Follow
                && !job.seen.compact_in_place
                && job.seen.clear_entered
                && !job.seen.follow_retried
            {
                let job = tab.in_place.as_mut().unwrap();
                job.seen.follow_retried = true;
                job.since = now;
                return Step::Wait;
            }
            if !waits_enter {
                let compact = job.seen.compact_in_place;
                if compact && matches!(job.stage, Stage::Prompt | Stage::Sending) {
                    if job.stage == Stage::Sending && tab.pane.as_ref().is_some_and(|p| p.chat.goal_withdrawing()) {
                        return Step::Wait;
                    }
                    let reason = job.timeout_reason();
                    if let Some(pane) = tab.pane.as_mut() {
                        pane.chat.cancel_goal_echo(now);
                        if pane.chat.editor.text == crate::handover_in_place::COMPACT_CONTINUE {
                            pane.chat.editor.set(String::new());
                            pane.chat.editor.clear_history();
                        }
                    }
                    return Step::CompactContinueSkipped(reason);
                }
                return Step::Fail(match job.stage {
                    Stage::Clear if unverified || job.seen.unchecked => {
                        if compact {
                            COMPACT_UNVERIFIED
                        } else {
                            UNVERIFIED
                        }
                    }
                    Stage::Clear if agent => {
                        if compact {
                            COMPACT_AGENT_OPEN
                        } else {
                            AGENT_OPEN
                        }
                    }
                    Stage::Clear if terminal => {
                        if compact {
                            COMPACT_CHAT_OFF
                        } else {
                            CHAT_OFF
                        }
                    }
                    Stage::Clear if busy => {
                        if compact {
                            COMPACT_BOX_BUSY
                        } else {
                            BOX_BUSY
                        }
                    }
                    Stage::Clear if drawer => {
                        if compact {
                            COMPACT_DRAWER
                        } else {
                            DRAWER
                        }
                    }
                    Stage::Clear if unread => {
                        if compact {
                            COMPACT_RECORDS_UNREAD
                        } else {
                            RECORDS_UNREAD
                        }
                    }
                    _ => job.timeout_reason(),
                });
            }
        }
        let (stage, from, entered) = (job.stage, job.from_session.clone(), job.seen.entered);
        let current = tab.resume_id.clone();
        let Some(pane) = &tab.pane else { return Step::Fail("the tab has no Chat view") };
        match stage {
            Stage::Clear => {
                if unverified {
                    // The identity is being rechecked (the tab has no session ID meanwhile): no
                    // /clear, no new summary; the deadline says why if it stays so.
                    return Step::Wait;
                }
                if pane.model.agent.is_some() {
                    return Step::Wait;
                }
                if current.as_deref() != Some(from.as_str()) {
                    return Step::Fail(if job.seen.compact_in_place {
                        "the tab started another session before /compact"
                    } else {
                        "the tab started another session before /clear"
                    });
                }
                if pane.chat.error == Some(super::submission::FULLSCREEN) {
                    return Step::Fail(FULLSCREEN);
                }
                // A record Claude Code is still writing is no change yet: the step looks again
                // next tick rather than dropping the summary or stopping for good.
                let auto = job.pending_auto.as_ref().map(|pending| pending.cover());
                match auto {
                    Some(Cover::Changed) => return Step::RetryAuto(crate::auto_handover::WENT_ON),
                    Some(Cover::Unsettled) => return Step::Wait,
                    _ => {}
                }
                match job.auto_basis.as_ref().map(|(file, stamp)| crate::auto_handover::coverage(file, *stamp)) {
                    // Saved, but /clear was refused and the session has moved on since (a task
                    // result the model answered, say): clearing now would lose that. A summary
                    // kept from an earlier try that went stale is sampled again, as one not saved
                    // yet is, never asked about from then on (review round 2, H3).
                    Some(Cover::Changed) if job.reused => {
                        return Step::RetryAuto(crate::auto_handover::WENT_ON);
                    }
                    Some(Cover::Changed) => return Step::Fail(SAVED_CHANGED),
                    Some(Cover::Unsettled) => return Step::Wait,
                    _ => {}
                }
                if !job.seen.compact_in_place && pane.model.chat.prompt.is_some_and(|at| at >= job.basis) {
                    return Step::Fail(STALE);
                }
                // A refusal the gate retries by itself clears once the prompt is idle. Any other
                // notice in the box (an earlier handover's, a taken-back command's, a session
                // check that could not be read) is not waited for: nothing would ever clear it,
                // and the gate checks the screen again for this /clear anyway.
                // Nor while the keyboard is in the terminal drawer of the tab in front: the gate
                // writes nothing then, so a typed `/clear` would never get its Enter.
                if !pane.chat.enabled
                    || pane.chat.locked()
                    || !pane.chat.outbox.is_empty()
                    || pane.chat.gate_retries()
                    || shown && pane.chat.drawer_has_keyboard()
                {
                    return Step::Wait;
                }
                // A tab behind has its records read only while it has work (`has_chat_work`):
                // the check above that nothing was sent after the handover was made waits for
                // the records as they are on disk.
                if !shown && !super::goal::current_sample(pane) {
                    return Step::Wait;
                }
                if pane.chat.has_draft() {
                    // A draft would become the cleared session's first message: never /clear under
                    // it; wait for it to go (the deadline says why if it stays).
                    return Step::Wait;
                }
                if job.seen.refused.is_some_and(|at| now < at + FOLLOW_POLL) {
                    return Step::Wait; // Refused a moment ago (the session check): not every tick.
                }
                if auto.is_some() {
                    if !Self::in_place_clear_ready(tab, now) {
                        return Step::Wait;
                    }
                    let crate::source::Source::Real(roots) = &self.source else {
                        return Step::Fail("there is no handover folder");
                    };
                    let job = tab.in_place.as_mut().unwrap();
                    if let Err(why) = job.save_auto(roots) {
                        return Step::SaveFailed(why);
                    }
                    match job.auto_basis.as_ref().map(|(file, stamp)| crate::auto_handover::coverage(file, *stamp)) {
                        Some(Cover::Changed) => return Step::Fail(SAVED_CHANGING),
                        // Saved now; the next tick checks it again before /clear.
                        Some(Cover::Unsettled) => return Step::Wait,
                        _ => {}
                    }
                }
                // The gate checks it again in the tick that types /clear (or /compact) and in the one of its Enter.
                let compact_in_place = tab.in_place.as_ref().unwrap().seen.compact_in_place;
                if compact_in_place {
                    let floor = super::goal::transcript_end(pane);
                    let seen = &mut tab.in_place.as_mut().unwrap().seen;
                    (seen.compact_floor, seen.compact_typed_floor) = (floor, floor);
                }
                let job = tab.in_place.as_ref().unwrap();
                let command = if compact_in_place { "/compact" } else { "/clear" };
                let guard = super::ClearGuard { job: job.token, basis: job.auto_basis.clone(), compact_in_place };
                if let Some(pane) = tab.pane.as_mut() {
                    pane.chat.clear_guard = Some(guard);
                    pane.chat.clear_withheld = None;
                }
                self.chat_confirm_slash_in_tab(now, id, Some(from), command, false);
                let Some(tab) = self.tabs.get_mut(id) else { return Step::Wait };
                let withheld = tab.pane.as_mut().and_then(|pane| {
                    pane.chat.clear_guard = None; // For that call only.
                    pane.chat.clear_withheld.take()
                });
                if let Some(why) = withheld {
                    return Step::Fail(why);
                }
                let error = tab.pane.as_ref().and_then(|p| p.chat.error);
                let refused = error.is_some();
                if let Some(job) = &mut tab.in_place {
                    job.seen.unchecked = error == Some(Self::SLASH_SESSION_CHANGED);
                    if refused {
                        job.seen.refused = Some(now);
                    } else {
                        job.stage = Stage::Follow;
                        job.since = now;
                        job.seen.typed = Some(now);
                        if job.seen.compact_in_place {
                            job.seen.compact_started = Some(now);
                        }
                    }
                }
                // A refusal (new output since the check, say) waits for the gate's own retry, as
                // for a manual handover; one without a retry (the session could not be checked)
                // is tried again by this step. The saved file is named if the deadline passes.
                Step::Wait
            }
            Stage::Follow => {
                // The gate withheld this job's /clear before its Enter (the session changed) or
                // could not enter it. Any other notice in the box (a refused command of the
                // user's, say) is not about it: once /clear has run, stopping would leave the
                // session cleared with no handover; the deadline covers a /clear never taken.
                if let Some(why) = tab.pane.as_mut().and_then(|pane| pane.chat.clear_withheld.take()) {
                    // Taken back after its Enter was written: Claude Code may still read that
                    // Enter later and run the command, so it is not said that it did not.
                    let (entered, compact) = tab
                        .in_place
                        .as_ref()
                        .map_or((false, false), |job| (job.seen.clear_entered, job.seen.compact_in_place));
                    if (why == super::submission::WITHHELD_NOT_SHOWN
                        || why == super::submission::WITHHELD_COMPACT_NOT_SHOWN)
                        && !entered
                    {
                        return Self::clear_not_shown(tab, now);
                    }
                    if entered
                        && (why == super::submission::WITHHELD_NOT_TAKEN
                            || why == super::submission::WITHHELD_COMPACT_NOT_TAKEN)
                    {
                        return Step::Fail(if compact { COMPACT_FOLLOW_NOT_SHOWN } else { FOLLOW_NOT_SHOWN });
                    }
                    return Step::Fail(why);
                }
                let Some(pane) = &tab.pane else { return Step::Fail("the tab has no Chat view") };
                // Typed and still not entered: whatever holds the gate (the keyboard in the
                // drawer, Chat switched off, a screen it cannot read), the session is untouched
                // until the Enter, so the job stops and the command is taken back off the input.
                let typed = tab.in_place.as_ref().and_then(|job| job.seen.typed);
                if !tab.in_place.as_ref().unwrap().seen.clear_entered
                    && pane.chat.job_clear.is_some()
                    && typed.is_some_and(|at| now >= at + crate::handover_in_place::ENTER_WAIT)
                {
                    let compact = tab.in_place.as_ref().unwrap().seen.compact_in_place;
                    return Step::Fail(if compact { COMPACT_NOT_ENTERED } else { NOT_ENTERED });
                }
                let job = tab.in_place.as_ref().unwrap();
                if job.seen.compact_in_place {
                    if !unverified && current.as_deref() != Some(from.as_str()) {
                        return Step::Fail("the tab started another session while waiting for /compact");
                    }
                    if job.seen.clear_entered
                        && pane.model.chat.compact_boundary_at.is_some_and(|at| at >= job.seen.compact_floor)
                    {
                        return Step::Compacted;
                    }
                    if job.seen.clear_entered
                        && pane.chat.job_clear.is_none()
                        && super::submission::screen::clean_prompt(&tab.term.screen)
                        && !super::submission::screen::working(&tab.term.screen)
                        && (pane.chat.demo || pane.chat.screen_resting(&tab.term, now))
                        && let Some(why) = super::submission::screen::compact_error(&tab.term.screen)
                    {
                        return Step::Fail(why);
                    }
                    return Step::Wait;
                }
                match followed(pane, current.as_deref(), &from) {
                    Some(new) => {
                        if let Some(stop) = destination_not_ready(pane, &new, &from) {
                            return stop;
                        }
                        if let Some(job) = &mut tab.in_place {
                            if !job.seen.clear_entered || job.seen.destination.as_ref().is_some_and(|id| id != &new) {
                                return Step::Fail("the tab changed session outside this handover's /clear");
                            }
                            job.stage = Stage::Prompt;
                            job.since = now;
                        }
                        return Step::Followed(new);
                    }
                    _ => {
                        // Read the CLI's live record sooner than the usual poll.
                        let soon = now + FOLLOW_POLL;
                        self.next_poll = Some(self.next_poll.map_or(soon, |at| at.min(soon)));
                    }
                }
                Step::Wait
            }
            Stage::Prompt | Stage::Sending if job.seen.compact_in_place => {
                if stage == Stage::Sending {
                    if entered {
                        return Step::CompactContinued;
                    }
                    if pane.chat.goal_echo_pending() || pane.chat.goal_withdrawing() {
                        return Step::Wait;
                    }
                    let pane = tab.pane.as_mut().unwrap();
                    let outcome = pane.chat.take_goal_outcome();
                    if pane.chat.editor.text == crate::handover_in_place::COMPACT_CONTINUE {
                        pane.chat.editor.set(String::new());
                        pane.chat.editor.clear_history();
                    }
                    return Step::CompactContinueSkipped(if outcome == Some(super::submission::GoalOutcome::Failed) {
                        "Claude Code did not take the continue message (check the terminal input line)"
                    } else {
                        "Claude Code did not take the continue message"
                    });
                }
                // Stage::Prompt after automatic `/compact` finished: stop immediately with a card
                // note if the user typed something or the view cannot take a message, wait briefly
                // only while the prompt settles right after `compact_boundary`, and never retry in
                // a loop once sent.
                if !unverified && current.as_deref() != Some(from.as_str()) {
                    return Step::CompactContinueSkipped(
                        "the tab started another session before Switch could send the continue message",
                    );
                }
                if pane.model.agent.is_some()
                    || pane.chat.question.cli_agent.is_some()
                    || super::question::screens::agent_shown(&tab.term.screen)
                {
                    return Step::CompactContinueSkipped(
                        "a subagent's conversation is open, so Switch did not send the continue message",
                    );
                }
                if pane.chat.error == Some(super::submission::FULLSCREEN) {
                    return Step::CompactContinueSkipped(
                        "Claude Code is in full-screen view, so Switch did not send the continue message",
                    );
                }
                if !pane.chat.enabled {
                    return Step::CompactContinueSkipped(
                        "the tab shows its terminal instead of Chat, so Switch did not send the continue message",
                    );
                }
                if shown && pane.chat.drawer_has_keyboard() {
                    return Step::CompactContinueSkipped(
                        "the keyboard is in the terminal drawer, so Switch did not send the continue message",
                    );
                }
                if pane.chat.has_draft() {
                    return Step::CompactContinueSkipped(
                        "you already typed in the message box, so Switch did not send the continue message",
                    );
                }
                if compact_user_sent(pane, job) {
                    return Step::CompactContinueSkipped(
                        "you sent something of your own after /compact, so Switch did not send the continue message",
                    );
                }
                if pane.chat.locked()
                    || !pane.chat.outbox.is_empty()
                    || pane.model.chat.prompt.is_some_and(|at| at >= job.seen.compact_floor)
                {
                    return Step::CompactContinueSkipped(
                        "another message is already in progress, so Switch did not send the continue message",
                    );
                }
                if !pane.chat.demo
                    && super::submission::screen::prompt(&tab.term.screen).is_some_and(|text| !text.is_empty())
                {
                    return Step::CompactContinueSkipped(
                        "there is already text on Claude Code's input line, so Switch did not send the continue message",
                    );
                }
                if unverified
                    || pane.chat.gate_retries()
                    || !shown && !super::goal::current_sample(pane)
                    || !pane.chat.demo
                        && (!super::submission::screen::clean_prompt(&tab.term.screen)
                            || super::submission::screen::working(&tab.term.screen)
                            || !pane.chat.screen_resting(&tab.term, now))
                {
                    return Step::Wait;
                }
                let prompt = tab.in_place.as_ref().map(|j| j.prompt.clone()).unwrap_or_default();
                let job = tab.in_place.as_mut().unwrap();
                job.stage = Stage::Sending;
                job.since = now;
                let pane = tab.pane.as_mut().unwrap();
                let before = (pane.chat.error, pane.chat.retry);
                pane.chat.editor.set(prompt);
                pane.chat.echo_first = true;
                pane.chat.own_paste = Some((from, false));
                Self::chat_send(tab, now, false);
                let entered = tab.in_place.as_ref().is_some_and(|job| job.seen.entered);
                let chat = &mut tab.pane.as_mut().unwrap().chat;
                chat.echo_first = false;
                chat.own_paste = None;
                if entered && chat.error.is_none() && chat.editor.text.is_empty() {
                    return Step::CompactContinued;
                }
                if chat.goal_echo_pending() || chat.goal_withdrawing() {
                    return Step::Wait;
                }
                if chat.queue.is_some() {
                    chat.stop_waiting();
                }
                let refused = chat.error;
                chat.editor.set(String::new());
                chat.editor.clear_history();
                (chat.error, chat.retry) = before;
                Step::CompactContinueSkipped(match refused {
                    Some(super::submission::NOT_EMPTY) => {
                        "there is already text on Claude Code's input line, so Switch did not send the continue message"
                    }
                    Some(super::submission::FULLSCREEN) => {
                        "Claude Code is in full-screen view, so Switch did not send the continue message"
                    }
                    _ => "Claude Code was not ready to take the continue message",
                })
            }
            Stage::Prompt | Stage::Sending => {
                let Some(new) = followed(pane, current.as_deref(), &from) else {
                    // The live record went missing for a moment (it is being rewritten, a scan
                    // missed it): the pane still pins the new session and only its identity is
                    // rechecked. Nothing is sent meanwhile, and the step's deadline decides, as
                    // before /clear; an Enter already written for this session ends the job as
                    // handed over (the original's deletion waits for the tab to show it).
                    let pin = pane.pinned_id().filter(|pin| !pin.eq_ignore_ascii_case(&from));
                    let link = job.linked.as_ref().map(|link| link.new.as_str());
                    let same = pin.filter(|pin| link.is_none_or(|new| new.eq_ignore_ascii_case(pin)));
                    match same {
                        Some(pin) if pane.chat.identity_unverified && stage == Stage::Sending && entered => {
                            return Step::Done(pin.to_owned());
                        }
                        Some(_) if pane.chat.identity_unverified => return Step::Wait,
                        _ => return Step::Fail("the tab went back to the old session"),
                    }
                };
                if job.linked.as_ref().is_some_and(|link| link.new != new) {
                    return Step::Fail("the tab left the handover's new session");
                }
                if stage == Stage::Prompt {
                    // Only the new session /clear started takes the handover: not one the user
                    // went on to meanwhile (`/resume`), which already holds a conversation.
                    let model = &pane.model;
                    if model.agent.is_some()
                        || pane.chat.question.cli_agent.is_some()
                        || super::question::screens::agent_shown(&tab.term.screen)
                        || shown && pane.chat.drawer_has_keyboard()
                    {
                        return Step::Wait;
                    }
                    if let Some(stop) = destination_not_ready(pane, &new, &from) {
                        return stop;
                    }
                }
                if stage == Stage::Sending {
                    let chat = &pane.chat;
                    // Done only once the gate wrote the Enter of this very message: a box that
                    // is merely empty again (the queued send cancelled, its text removed) is no
                    // handover, and must not mark the old session handed over (or delete it).
                    if entered {
                        return Step::Done(new);
                    }
                    if chat.enter_only() {
                        // Its Enter could not be written and the text is on Claude Code's input:
                        // the box offers Press Enter. That Enter is this job's own (it ends the
                        // job as handed over), so nothing is ever sent a second time; no
                        // deadline runs while the user is asked.
                        return Step::Wait;
                    }
                    if chat.error.is_some() {
                        // The draft stays in the box for the gate's own recovery.
                        return Step::Fail("Claude Code did not take the handover as its first message");
                    }
                    if !chat.locked() {
                        // The queued or staged send was cancelled: nothing is on its way.
                        return Step::Fail(SEND_CANCELLED);
                    }
                    return Step::Wait;
                }
                let chat = &pane.chat;
                if chat.error == Some(super::submission::FULLSCREEN) {
                    return Step::Fail(FULLSCREEN);
                }
                // As before /clear: only a refusal the gate retries is waited for. A notice
                // nothing clears would otherwise hold the handover until its deadline, with the
                // session already cleared.
                if !chat.enabled || chat.locked() || !chat.outbox.is_empty() || chat.gate_retries() {
                    return Step::Wait;
                }
                if chat.has_draft() {
                    return Step::Wait; // Never replace the user's draft; the deadline says why.
                }
                let prompt = tab.in_place.as_ref().map(|j| j.prompt.clone()).unwrap_or_default();
                // Only the send initiated here (including its staged Enter) can arm a Read.
                let job = tab.in_place.as_mut().unwrap();
                job.stage = Stage::Sending;
                let pane = tab.pane.as_mut().unwrap();
                pane.chat.editor.set(prompt);
                Self::chat_send(tab, now, false);
                let entered = tab.in_place.as_ref().is_some_and(|job| job.seen.entered);
                let chat = &mut tab.pane.as_mut().unwrap().chat;
                if entered && chat.error.is_none() && chat.editor.text.is_empty() {
                    return Step::Done(new);
                }
                if chat.error.is_none() && chat.locked() || chat.enter_only() {
                    // Taken: the gate stages it (or queues it behind a turn) and enters it itself.
                    // Or it is on Claude Code's input and only its Enter could not be written:
                    // the job stays with it (the text stays in the box, with Press Enter), never
                    // back to a second send.
                    if let Some(job) = &mut tab.in_place {
                        job.since = now;
                    }
                    return Step::Wait;
                }
                tab.in_place.as_mut().unwrap().stage = Stage::Prompt;
                chat.editor.set(String::new()); // Refused: leave the box as it was.
                Step::Wait
            }
        }
    }
}

/// What the "Handover waiting" bar says for a job held for `why`.
fn held_text(job: &crate::handover_in_place::InPlace, why: crate::handover_in_place::Held) -> String {
    if job.seen.compact_in_place {
        let what = if matches!(job.stage, Stage::Prompt | Stage::Sending) {
            "is waiting to send the continue message"
        } else {
            "is waiting for /compact"
        };
        return format!("The conversation of \"{}\" {what}. {}", job.from_name, why.remedy());
    }
    let state = if job.stage == Stage::Follow { "is waiting for /clear" } else { "was cleared" };
    format!(
        "The conversation of \"{}\" {state} and its handover has not been sent yet. {} The handover is saved at {}.",
        job.from_name,
        why.remedy(),
        job.saved.display()
    )
}

/// The session the tab followed the CLI to after `/clear`: the pane's pinned ID once it differs
/// from the old one. Until its first message writes the transcript, the pane awaits it and the
/// tab has no resumable ID yet; after that the tab's verified ID must agree.
fn destination_not_ready(pane: &crate::view::Pane, new: &str, from: &str) -> Option<Step> {
    let model = &pane.model;
    if pane.chat.first_sent || model.loaded && (model.has_earlier || real_prompts(model).next().is_some()) {
        return Some(Step::Fail("the tab went on to a session that already holds messages"));
    }
    let started =
        pane.continued.as_ref().is_some_and(|(id, old)| id.eq_ignore_ascii_case(new) && old.eq_ignore_ascii_case(from));
    (!(started || pane.chat.awaiting_transcript || model.loaded)).then_some(Step::Wait)
}

fn followed(pane: &crate::view::Pane, resume: Option<&str>, from: &str) -> Option<String> {
    let pin = pane.pinned_id().filter(|pin| !pin.eq_ignore_ascii_case(from))?;
    let agrees = resume.is_some_and(|id| id.eq_ignore_ascii_case(pin));
    (pane.chat.awaiting_transcript && !pane.chat.identity_unverified || agrees).then(|| pin.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handover_in_place::{FOLLOW_WAIT, InPlace, PROMPT_WAIT};
    use crate::{source::Source, tabs::NewTab, term::Term};
    use std::path::PathBuf;

    fn job(stage: Stage, since: Instant) -> InPlace {
        InPlace {
            from_session: "old".into(),
            from_name: "Old".into(),
            name: "Old · continued".into(),
            prompt: "## Goal\n\nContinue.".into(),
            saved: PathBuf::from("C:/handover/old-1.md"),
            file_prompt: false,
            cwd: PathBuf::from("C:/"),
            basis: u64::MAX,
            pending_auto: None,
            auto_basis: None,
            reused: false,
            stage,
            since,
            delete_original: false,
            goal: None,
            token: crate::handover_in_place::token(),
            seen: crate::handover_in_place::Seen { clear_entered: stage != Stage::Clear, ..Default::default() },
            linked: None,
        }
    }

    fn app() -> (AppState, u64) {
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        let new = NewTab { label: "t".into(), color: [0; 3], session: Some("old".into()), account: None };
        let id = st.tabs.open(new, Term::empty((40, 8)));
        (st, id)
    }

    #[test]
    fn an_ended_program_or_a_missed_deadline_stops_the_handover_and_names_the_saved_file() {
        let (mut st, id) = app();
        let start = Instant::now();
        st.tabs.get_mut(id).unwrap().in_place = Some(job(Stage::Follow, start));
        st.in_place_tick(start + FOLLOW_WAIT);
        assert!(st.tabs.get(id).unwrap().in_place.is_some(), "after /clear, one more try");
        assert!(st.in_place_tick(start + FOLLOW_WAIT * 2));
        assert!(st.tabs.get(id).unwrap().in_place.is_none());
        assert!(st.info.is_some(), "the reason is shown");
        st.tabs.get_mut(id).unwrap().in_place = Some(job(Stage::Clear, start));
        st.tabs.get_mut(id).unwrap().resume_id = Some("other".into());
        assert!(st.in_place_tick(start), "a different session before /clear stops it at once");
        let text = crate::handover_in_place::failure_text("x", &PathBuf::from("C:/handover/old-1.md"));
        assert!(text.contains("old-1.md") && text.contains("Nothing else was sent"), "{text}");
    }

    const OLD: &str = "aaaaaaaa-0000-4000-8000-000000000001";
    const NEW: &str = "bbbbbbbb-0000-4000-8000-000000000002";

    /// A Claude tab on a real transcript, as the session branch's identity tests build it: the
    /// gate, the live-record following and the first-message rules are the real ones; only the
    /// writes are recorded instead of reaching a process.
    struct Real {
        st: AppState,
        root: PathBuf,
        id: u64,
    }

    impl Drop for Real {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    impl Real {
        fn new(name: &str) -> Self {
            let root = crate::testing::unique(&format!("cs-in-place-{name}"));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            let mut st = AppState::new(Source::Demo, Some(false), Default::default());
            st.win_file.chat_default = false;
            let file = Self::transcript_at(&root, OLD);
            let mut pane = st.new_session_pane(crate::view::model::Source::File(file), root.clone());
            pane.chat.demo = true;
            pane.chat.demo_progress = true;
            pane.chat.enabled = true;
            let mut term = Term::empty((80, 12));
            term.feed("\x1b[?2004h❯ ".as_bytes());
            let id = st.tabs.open(NewTab { label: "t".into(), color: [0; 3], session: None, account: None }, term);
            st.tabs.get_mut(id).unwrap().pane = Some(pane);
            st.tabs.active = Some(id);
            let mut real = Self { st, root, id };
            assert!(real.tab().apply_live_identity(Some(OLD)));
            assert_eq!(real.tab().resume_id.as_deref(), Some(OLD));
            real
        }

        fn transcript_at(root: &std::path::Path, id: &str) -> PathBuf {
            let file = crate::view::handover_transcript(root, root, id);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            let record = serde_json::json!({ "type": "user", "cwd": root }).to_string();
            std::fs::write(&file, format!("{record}\n")).unwrap();
            file
        }

        fn tab(&mut self) -> &mut crate::tabs::Tab {
            self.st.tabs.get_mut(self.id).unwrap()
        }

        fn chat(&mut self) -> &mut super::super::Chat {
            &mut self.tab().pane.as_mut().unwrap().chat
        }

        /// What the chat tick does between steps: the gate's own staging, on a quiet screen.
        fn settle(&mut self, now: Instant) {
            self.chat().last_output = Some(now - super::super::QUIET);
            AppState::advance_submission(self.tab(), now, true);
        }

        fn stage(&mut self) -> Option<Stage> {
            self.tab().in_place.as_ref().map(|j| j.stage)
        }
    }

    #[test]
    fn an_early_link_is_taken_back_when_the_handover_stops_before_it_goes_on() {
        let mut r = Real::new("unlink");
        let now = Instant::now();
        let earlier = "cccccccc-0000-4000-8000-000000000003";
        r.st.marks.set_handed_over_to(OLD, earlier);
        let mut follow = job(Stage::Follow, now);
        follow.from_session = OLD.into();
        follow.cwd = r.root.clone();
        r.tab().in_place = Some(follow);
        assert!(r.tab().apply_live_identity(Some(NEW)));
        r.st.in_place_tick(now);
        assert_eq!(r.stage(), Some(Stage::Prompt));
        assert_eq!(r.st.marks.handed_over_to(OLD), Some(NEW));
        r.st.marks.pin(NEW, &r.root.join("new.jsonl"), true);
        // The first message is never taken: the deadline gives it its time once more, then
        // stops it, and the links go back. The cleared session is not left empty: the handover
        // waits in the message box for one Send.
        r.st.marks.pin(NEW, &r.root, true);
        r.st.marks.rename(NEW, &r.root, "My own title");
        let late = now + PROMPT_WAIT;
        r.st.in_place_tick(late);
        assert_eq!(r.stage(), Some(Stage::Prompt), "one more try after the first deadline");
        assert!(r.st.in_place_tick(late + crate::handover_in_place::PROMPT_WAIT));
        assert!(r.tab().in_place.is_none());
        assert_eq!(r.tab().pane.as_ref().unwrap().chat.editor.text, "## Goal\n\nContinue.");
        assert_eq!(r.st.marks.handed_over_to(OLD), Some(earlier), "the earlier handover's mark is back");
        assert_eq!(r.st.marks.parent(NEW), None);
        assert!(r.st.marks.pinned(NEW), "rolling back a link must not unpin the user's session");
        assert_eq!(r.st.marks.name(NEW), Some("My own title"));
        assert!(r.tab().cli_rename.is_none(), "no /rename for a session the handover never reached");
    }

    #[test]
    fn review_close_rolls_back_the_early_link() {
        let mut r = Real::new("close-unlink");
        let now = Instant::now();
        let mut h = job(Stage::Follow, now);
        h.from_session = OLD.into();
        r.tab().in_place = Some(h);
        r.tab().apply_live_identity(Some(NEW));
        r.st.in_place_tick(now);
        assert_eq!(r.st.marks.handed_over_to(OLD), Some(NEW));
        r.st.close_tab_now(r.id);
        assert_eq!(r.st.marks.handed_over_to(OLD), None);
    }

    #[test]
    fn review_a_second_identity_after_follow_is_not_the_destination() {
        let mut r = Real::new("second-identity");
        let now = Instant::now();
        let mut h = job(Stage::Follow, now);
        h.from_session = OLD.into();
        r.tab().in_place = Some(h);
        r.tab().apply_live_identity(Some(NEW));
        r.st.in_place_tick(now);
        assert_eq!(r.stage(), Some(Stage::Prompt));
        Real::transcript_at(&r.root, OTHER);
        r.tab().apply_live_identity(Some(OTHER));
        r.tab().pane.as_mut().unwrap().model.loaded = true;
        r.chat().last_output = Some(now - super::super::QUIET);
        r.st.in_place_tick(now);
        assert!(r.chat().writes.is_empty() && r.stage().is_none());
    }

    #[test]
    fn review_follow_needs_the_enter_of_this_clear() {
        let mut r = Real::new("follow-before-enter");
        let now = Instant::now();
        let mut h = job(Stage::Clear, now);
        h.from_session = OLD.into();
        r.tab().in_place = Some(h);
        r.chat().last_output = Some(now - super::super::QUIET);
        r.st.in_place_tick(now);
        assert_eq!(r.chat().writes, [b"/clear".to_vec()]);
        r.tab().apply_live_identity(Some(OTHER));
        r.st.in_place_tick(now);
        assert!(r.st.marks.handed_over_to(OLD).is_none());
        assert!(r.stage().is_none());
    }

    #[test]
    fn review_whitespace_is_a_draft() {
        held_composer("whitespace");
    }
    #[test]
    fn review_drawer_owns_the_input_before_the_paste() {
        held_composer("drawer");
    }
    #[test]
    fn review_agent_view_cannot_take_the_handover() {
        held_composer("agent");
    }
    fn held_composer(blocker: &str) {
        let mut r = Real::new(blocker);
        let now = Instant::now();
        let mut h = job(Stage::Prompt, now);
        h.from_session = OLD.into();
        r.tab().in_place = Some(h);
        r.tab().apply_live_identity(Some(NEW));
        r.chat().last_output = Some(now - super::super::QUIET);
        match blocker {
            "whitespace" => r.chat().editor.set("  \n  ".into()),
            "drawer" => r.chat().drawer_focus = true,
            _ => r.tab().pane.as_mut().unwrap().model.agent = Some("helper".into()),
        }
        r.st.in_place_tick(now);
        assert_eq!(r.stage(), Some(Stage::Prompt), "{blocker}");
        assert!(r.chat().writes.is_empty(), "{blocker}");
        assert_eq!(r.chat().editor.text, if blocker == "whitespace" { "  \n  " } else { "" });
        assert!(r.chat().error.is_none(), "{blocker}: the composer was never asked to send");
    }

    #[test]
    fn review_notice_does_not_claim_clear_ran_before_enter() {
        let mut r = Real::new("notice-before-enter");
        let now = Instant::now();
        let mut h = job(Stage::Clear, now);
        h.from_session = OLD.into();
        r.tab().in_place = Some(h);
        r.chat().last_output = Some(now - super::super::QUIET);
        r.st.in_place_tick(now);
        r.st.in_place_tick_in(now, false);
        r.st.in_place_tick_in(now + HELD_NOTE, false);
        assert!(!r.notice().is_empty() && !r.notice().contains("was cleared"), "{}", r.notice());
        assert!(!r.tab().handover_waiting().unwrap().contains("was cleared"));
        assert!(!r.tab().in_place.as_ref().unwrap().close_note().contains("was cleared"));
    }

    #[test]
    fn review_a_staged_message_cannot_enter_after_its_job_failed() {
        let mut r = Real::new("late-staged-enter");
        let now = Instant::now();
        let mut h = job(Stage::Prompt, now);
        h.from_session = OLD.into();
        r.tab().in_place = Some(h);
        r.tab().apply_live_identity(Some(NEW));
        r.chat().last_output = Some(now - super::super::QUIET);
        r.st.in_place_tick(now);
        assert_eq!(r.stage(), Some(Stage::Sending));
        let late = now + PROMPT_WAIT;
        // A staged paste is held while the drawer has the keyboard.
        r.chat().drawer_focus = true;
        r.st.progress_chat_tabs(now, true);
        r.st.in_place_tick(late);
        assert!(r.stage().is_none());
        r.chat().drawer_focus = false;
        r.settle(late);
        assert!(!r.chat().writes.iter().any(|w| w == b"\r"));
    }

    /// A job past its `/clear`, from OLD, as the step leaves it.
    fn cleared(r: &mut Real, stage: Stage, now: Instant) {
        let mut h = job(stage, now);
        h.from_session = OLD.into();
        h.cwd = r.root.clone();
        r.tab().in_place = Some(h);
    }

    /// Sends what the message box holds, as the user's Send does, through to its Enter.
    fn user_sends(r: &mut Real, now: Instant) {
        r.chat().last_output = Some(now - super::super::QUIET);
        AppState::chat_send(r.tab(), now, false);
        r.settle(now);
        let error = r.chat().error;
        assert!(r.chat().writes.iter().any(|w| w == b"\r"), "{error:?}");
    }

    /// Review F7 and F9: `/clear` was entered and the tab follows the new session only after the
    /// deadline (a slow live record). The step gives it its time once more; stopped after that, the
    /// handover still goes into the new, empty session's message box once the tab shows it, and
    /// the user's Send of it finishes it as the handover: linked, never a plain message.
    #[test]
    fn a_follow_after_the_deadline_still_gets_the_handover_and_its_send_finishes_it() {
        let mut r = Real::new("late-follow");
        let now = Instant::now();
        cleared(&mut r, Stage::Follow, now);
        let late = now + FOLLOW_WAIT;
        r.st.in_place_tick(late);
        assert_eq!(r.stage(), Some(Stage::Follow), "one more try after the first deadline");
        assert!(r.st.in_place_tick(late + FOLLOW_WAIT));
        assert!(r.tab().in_place.is_none());
        let notice = r.notice();
        assert!(notice.contains("old-1.md") && notice.contains("waits in its message box"), "{notice}");
        assert!(r.chat().editor.text.is_empty(), "never in the old session's box");
        // The tab follows the new, empty session at last.
        assert!(r.tab().apply_live_identity(Some(NEW)));
        r.st.in_place_tick(late + FOLLOW_WAIT);
        assert_eq!(r.chat().editor.text, "## Goal\n\nContinue.");
        assert!(r.notice().contains("press Send"), "{}", r.notice());
        assert!(r.st.marks.handed_over_to(OLD).is_none(), "not linked before the Send");
        assert!(r.chat().writes.is_empty(), "never sent by itself");
        user_sends(&mut r, now);
        r.st.in_place_tick(now);
        assert!(r.tab().handover_offer.is_none() && r.tab().in_place.is_none());
        assert_eq!(r.st.marks.handed_over_to(OLD), Some(NEW));
        assert_eq!(r.st.marks.parent(NEW), Some(OLD));
        assert!(r.tab().cli_rename.as_ref().is_some_and(|c| c.session == NEW), "named as the handover");
    }

    /// Lists OLD, on its transcript, as the window's scan would.
    fn list_old(r: &mut Real) -> PathBuf {
        let file = crate::view::handover_transcript(&r.root, &r.root, OLD);
        let mut session = crate::demo::scan(&r.st.config).sessions[0].clone();
        (session.id, session.file) = (OLD.into(), file.clone());
        r.st.sessions.push(session);
        r.st.by_id.insert(OLD.into(), r.st.sessions.len() - 1);
        file
    }

    /// A handover stopped after `/clear`, with "Delete the original afterwards", offered in the new
    /// session's box.
    fn offered_with_delete(r: &mut Real, now: Instant) {
        cleared(r, Stage::Follow, now);
        let old_len =
            r.st.by_id
                .get(OLD)
                .and_then(|&i| std::fs::metadata(&r.st.sessions[i].file).ok())
                .map_or(u64::MAX, |m| m.len());
        let job = r.tab().in_place.as_mut().unwrap();
        job.basis = old_len;
        job.delete_original = true;
        r.st.in_place_tick(now + FOLLOW_WAIT);
        assert!(r.st.in_place_tick(now + FOLLOW_WAIT * 2));
        assert!(r.tab().apply_live_identity(Some(NEW)));
        r.st.in_place_tick(now + FOLLOW_WAIT * 2);
        assert_eq!(r.chat().editor.text, "## Goal\n\nContinue.");
    }

    /// Claude Code wrote the new session's transcript with its first message: the tab shows it,
    /// and a waiting "Delete the original afterwards" is decided.
    fn shows_new(r: &mut Real, now: Instant) {
        Real::transcript_at(&r.root, NEW);
        r.tab().apply_live_identity(Some(NEW));
        assert_eq!(r.tab().resume_id.as_deref(), Some(NEW));
        r.st.in_place_tick(now);
        assert!(r.tab().delete_after.is_none());
    }

    /// Verification V2-N1 and round 2 W1-N1: the offer waits in the box with no time limit. The
    /// original went on elsewhere meanwhile: the late Send is an ordinary message, so the original
    /// is neither deleted nor marked handed over (its pin and goal stay).
    #[test]
    fn an_offered_handover_sent_late_keeps_an_original_that_went_on() {
        let mut r = Real::new("offer-original-went-on");
        let file = list_old(&mut r);
        let now = Instant::now();
        offered_with_delete(&mut r, now);
        let mut log = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
        std::io::Write::write_all(&mut log, b"{\"type\":\"user\"}\n").unwrap();
        user_sends(&mut r, now);
        r.st.in_place_tick(now);
        assert!(r.st.marks.handed_over_to(OLD).is_none() && r.st.marks.parent(NEW).is_none());
        assert!(r.tab().delete_after.is_none());
        let notice = r.notice();
        assert!(notice.contains("ordinary message") && notice.contains("original is kept"), "{notice}");

        // Unchanged, it goes (here, the demo's stand-in for the Recycle Bin).
        let mut r = Real::new("offer-original-unchanged");
        list_old(&mut r);
        offered_with_delete(&mut r, now);
        user_sends(&mut r, now);
        r.st.in_place_tick(now);
        shows_new(&mut r, now);
        assert!(!r.notice().contains("was not deleted"), "{}", r.notice());
        assert!(r.st.toasts.find(|t| t.contains("not deleted") && t.starts_with("Demo")).is_some());
    }

    /// Release review 2, 3: a /switch-compact handover that stopped after /clear and is finished
    /// from the box: the skill's own records after its summary are no going on, so it finishes as
    /// the handover it was (link, pin and goal); a user's own turn still makes it ordinary.
    #[test]
    fn an_offered_skill_handover_is_finished_as_a_handover_despite_the_skills_own_tail() {
        for (user_turn, handed_over) in [(false, true), (true, false)] {
            let mut r = Real::new("offer-skill-tail");
            let file = list_old(&mut r);
            let now = Instant::now();
            offered_with_delete(&mut r, now);
            let basis = std::fs::metadata(&file).unwrap().len();
            r.tab().handover_offer.as_mut().unwrap().job.seen.original =
                Some(crate::auto_handover::Stamp::skill_tail(basis));
            let mut log = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
            let tail = crate::auto_handover::skill_tail_fixture(OLD);
            std::io::Write::write_all(&mut log, tail.as_bytes()).unwrap();
            if user_turn {
                std::io::Write::write_all(&mut log, b"{\"type\":\"user\",\"message\":{\"content\":\"more\"}}\n")
                    .unwrap();
            }
            user_sends(&mut r, now);
            r.st.in_place_tick(now);
            assert_eq!(r.st.marks.handed_over_to(OLD).is_some(), handed_over, "user turn {user_turn}");
        }
    }

    /// Verification V2-N3: another handover started in the tab while the offer waited is not lost
    /// when the offer's Send finishes it.
    #[test]
    fn finishing_an_offer_keeps_another_handover_of_the_tab() {
        let mut r = Real::new("offer-and-another");
        let now = Instant::now();
        cleared(&mut r, Stage::Follow, now);
        r.st.in_place_tick(now + FOLLOW_WAIT);
        assert!(r.st.in_place_tick(now + FOLLOW_WAIT * 2));
        assert!(r.tab().apply_live_identity(Some(NEW)));
        r.st.in_place_tick(now + FOLLOW_WAIT * 2);
        let mut other = job(Stage::Clear, now);
        other.from_session = NEW.into();
        other.prompt = "## Goal\n\nAnother.".into();
        r.tab().handover_offer.as_mut().unwrap().entered = true;
        r.tab().in_place = Some(other);
        r.st.handover_offers_tick(now);
        assert_eq!(r.st.marks.handed_over_to(OLD), Some(NEW), "the offer finished");
        let kept = r.tab().in_place.as_ref().map(|j| j.prompt.clone());
        assert_eq!(kept.as_deref(), Some("## Goal\n\nAnother."));
    }

    /// The offered text, changed by the user, is theirs: it is no handover.
    #[test]
    fn an_offered_handover_the_user_changes_is_their_own_message() {
        let mut r = Real::new("offer-edited");
        let now = Instant::now();
        cleared(&mut r, Stage::Follow, now);
        assert!(r.tab().apply_live_identity(Some(NEW)));
        r.st.in_place_tick(now);
        assert_eq!(r.stage(), Some(Stage::Prompt));
        r.chat().editor.set("A draft of mine".into());
        r.st.in_place_tick(now + PROMPT_WAIT);
        r.st.in_place_tick(now + PROMPT_WAIT * 2);
        assert!(r.tab().in_place.is_none());
        assert!(r.tab().handover_offer.is_some(), "kept for the box while the draft is there");
        r.chat().editor.set(String::new());
        r.st.in_place_tick(now + PROMPT_WAIT * 2);
        assert_eq!(r.chat().editor.text, "## Goal\n\nContinue.");
        r.chat().editor.set("## Goal\n\nContinue, but differently.".into());
        r.st.in_place_tick(now + PROMPT_WAIT * 2);
        assert!(r.tab().handover_offer.is_none());
        user_sends(&mut r, now);
        r.st.in_place_tick(now);
        assert!(r.st.marks.handed_over_to(OLD).is_none() && r.st.marks.parent(NEW).is_none());
    }

    /// Review F8: one missed read of the live record after `/clear` (the pane still pins the new
    /// session, only unverified) holds the handover instead of stopping it at once.
    #[test]
    fn a_live_record_missed_once_after_clear_holds_the_handover_instead_of_stopping_it() {
        let mut r = Real::new("missed-record");
        let now = Instant::now();
        cleared(&mut r, Stage::Follow, now);
        assert!(r.tab().apply_live_identity(Some(NEW)));
        r.st.in_place_tick(now);
        assert_eq!(r.stage(), Some(Stage::Prompt));
        r.tab().apply_live_identity(None);
        assert!(r.tab().pane.as_ref().unwrap().chat.identity_unverified);
        r.chat().last_output = Some(now - super::super::QUIET);
        r.st.in_place_tick(now);
        assert_eq!(r.stage(), Some(Stage::Prompt), "{}", r.notice());
        assert!(r.chat().writes.is_empty(), "nothing is sent while the identity is rechecked");
        assert_eq!(r.st.marks.handed_over_to(OLD), Some(NEW), "the early link stays");
        r.tab().apply_live_identity(Some(NEW));
        r.chat().last_output = Some(now - super::super::QUIET);
        r.st.in_place_tick(now);
        assert_eq!(r.stage(), Some(Stage::Sending));
        r.settle(now);
        // Missed again right after the Enter: it was entered in that session, so it is done.
        r.tab().apply_live_identity(None);
        assert!(r.st.in_place_tick(now));
        assert!(r.tab().in_place.is_none());
        assert_eq!(r.st.marks.handed_over_to(OLD), Some(NEW));
        assert!(r.tab().handover_offer.is_none());
    }

    /// Review F29: `/clear` taken back after its Enter was written may still run: the notice does
    /// not say it did not, and the handover waits for the new session's box should it run.
    #[test]
    fn a_clear_taken_back_after_its_enter_may_have_run_and_its_handover_waits_for_the_box() {
        let mut r = Real::new("withdrawn-after-enter");
        let now = Instant::now();
        cleared(&mut r, Stage::Follow, now);
        r.chat().clear_withheld = Some(super::super::submission::WITHHELD_NOT_TAKEN);
        assert!(r.st.in_place_tick(now));
        let notice = r.notice();
        assert!(notice.contains("may still have run") && notice.contains("waits in its message box"), "{notice}");
        assert!(r.tab().apply_live_identity(Some(NEW)));
        r.st.in_place_tick(now);
        assert_eq!(r.chat().editor.text, "## Goal\n\nContinue.");
        // Not entered (typed and never taken): nothing ran, so nothing waits.
        let mut r = Real::new("withdrawn-before-enter");
        cleared(&mut r, Stage::Follow, now);
        r.tab().in_place.as_mut().unwrap().seen.clear_entered = false;
        r.chat().clear_withheld = Some(super::super::submission::WITHHELD_NOT_TAKEN);
        assert!(r.st.in_place_tick(now));
        assert!(r.notice().contains("did not take /clear") && r.tab().handover_offer.is_none());
    }

    /// TODO "Handover stopped: Claude Code did not take /clear" (owner, 2026-12-06): a `/clear`
    /// that did not show on a busy input in time (no Enter written) is typed again once taken back
    /// exactly, up to `CLEAR_TRIES`; never while the take-back runs, and never after an Enter.
    #[test]
    fn a_clear_that_did_not_show_is_typed_again_once_taken_back_and_stops_after_its_tries() {
        let mut r = Real::new("not-shown-retry");
        let now = Instant::now();
        cleared(&mut r, Stage::Follow, now);
        r.tab().in_place.as_mut().unwrap().seen.clear_entered = false;
        let token = r.tab().in_place.as_ref().unwrap().token;
        // Still being taken back off the input: nothing typed, the reason kept for later.
        r.chat().job_clear = Some(super::super::JobClear {
            guard: super::super::ClearGuard { job: token, basis: None, compact_in_place: false },
            typed: now,
            enter_failed: false,
            entered: false,
        });
        r.chat().clear_withheld = Some(super::super::submission::WITHHELD_NOT_SHOWN);
        r.st.in_place_tick(now);
        assert_eq!(r.stage(), Some(Stage::Follow));
        assert_eq!(r.chat().clear_withheld, Some(super::super::submission::WITHHELD_NOT_SHOWN));
        // Taken back: the job goes back to typing /clear, with every check of a first try.
        r.chat().job_clear = None;
        let mut now = now;
        for tries in 1..CLEAR_TRIES {
            r.tab().in_place.as_mut().unwrap().stage = Stage::Follow;
            r.chat().clear_withheld = Some(super::super::submission::WITHHELD_NOT_SHOWN);
            r.st.in_place_tick(now);
            assert_eq!(r.stage(), Some(Stage::Follow), "waits for a quiet input first");
            now += CLEAR_SETTLE;
            r.st.in_place_tick(now);
            assert_eq!(r.stage(), Some(Stage::Clear), "try {tries}");
            let job = r.tab().in_place.as_ref().unwrap();
            assert_eq!((job.seen.clear_tries, job.seen.typed), (tries, None));
        }
        r.tab().in_place.as_mut().unwrap().stage = Stage::Follow;
        r.chat().clear_withheld = Some(super::super::submission::WITHHELD_NOT_SHOWN);
        assert!(r.st.in_place_tick(now));
        assert!(r.tab().in_place.is_none(), "stops after its tries");
        assert!(r.notice().contains("did not take /clear") && r.notice().contains("3 tries"), "{}", r.notice());
        // After an Enter it may still run: never typed again.
        let mut r = Real::new("not-shown-after-enter");
        cleared(&mut r, Stage::Follow, now);
        r.chat().clear_withheld = Some(super::super::submission::WITHHELD_NOT_SHOWN);
        assert!(r.st.in_place_tick(now));
        assert!(r.tab().in_place.is_none());
    }

    /// Try again is offered only for a manual handover that never cleared and still covers the
    /// session; Cancel works only before /clear is typed, and asks nothing again.
    #[test]
    fn the_stopped_cards_try_again_and_the_running_cards_cancel() {
        let now = Instant::now();
        let retry_after = |reason: &'static str, automatic: bool| {
            let mut r = Real::new("card-retry");
            cleared(&mut r, Stage::Clear, now);
            if automatic {
                let file = r.tab().pane.as_ref().unwrap().verified_transcript().unwrap().to_owned();
                let stamp = crate::auto_handover::stamp(&file).unwrap();
                r.tab().in_place.as_mut().unwrap().auto_basis = Some((file, stamp));
            }
            let id = r.id;
            r.st.in_place_failed(id, reason);
            r.tab().handover_card.as_ref().unwrap().retry.is_some()
        };
        assert!(retry_after("the tab's program ended", false));
        for reason in [STALE, SAVED_CHANGED, SAVED_CHANGING, super::super::submission::WITHHELD_CHANGED] {
            assert!(!retry_after(reason, false), "{reason}");
        }
        assert!(!retry_after("the tab's program ended", true), "automatic: never");
        assert!(!retry_after(FOLLOW_NOT_SHOWN, false), "may have cleared: never");

        // Try again keeps the user's "Delete the original" choice (review of fix/handover-dups, 1).
        for delete in [false, true] {
            let mut r = Real::new("card-retry-delete");
            cleared(&mut r, Stage::Clear, now);
            r.tab().in_place.as_mut().unwrap().delete_original = delete;
            let id = r.id;
            r.st.in_place_failed(id, "the tab's program ended");
            assert_eq!(r.tab().handover_card.as_ref().unwrap().retry.as_ref().unwrap().delete, delete);
        }

        // Try again with the session gone from the list: said, nothing started.
        let mut r = Real::new("card-retry-missing");
        cleared(&mut r, Stage::Clear, now);
        let saved = r.root.join("kept.md");
        std::fs::write(
            &saved,
            "## Goal

Continue.",
        )
        .unwrap();
        r.tab().in_place.as_mut().unwrap().saved = saved;
        let id = r.id;
        r.st.in_place_failed(id, "the tab's program ended");
        let since = r.tab().handover_card.as_ref().unwrap().since;
        r.st.retry_stopped_handover(since);
        assert!(r.tab().in_place.is_none());
        assert!(r.notice().contains("not in the list"), "{}", r.notice());

        // Cancel: only before /clear is typed; it stops with no question asked again.
        let mut r = Real::new("card-cancel");
        cleared(&mut r, Stage::Follow, now);
        r.st.cancel_handover();
        assert!(r.tab().in_place.is_some(), "after /clear was typed: no Cancel");
        let mut r = Real::new("card-cancel-clear");
        cleared(&mut r, Stage::Clear, now);
        r.tab().auto.done = Some(OLD.into());
        r.st.cancel_handover();
        assert!(r.tab().in_place.is_none());
        assert!(!r.tab().auto.ask, "a user's cancel does not ask again");
        let card = r.tab().handover_card.as_ref().unwrap();
        assert!(card.failure.as_deref().is_some_and(|f| f.contains("cancelled")));

        // An automatic one cancelled: watched again, asking first, once the context has grown.
        let mut r = Real::new("card-cancel-auto");
        cleared(&mut r, Stage::Clear, now);
        let file = r.tab().pane.as_ref().unwrap().verified_transcript().unwrap().to_owned();
        let stamp = crate::auto_handover::stamp(&file).unwrap();
        r.tab().in_place.as_mut().unwrap().auto_basis = Some((file, stamp));
        r.tab().auto.done = Some(OLD.into());
        r.st.cancel_handover();
        let auto = &r.tab().auto;
        assert!(auto.done.is_none() && auto.ask, "re-armed, asking first");
        assert_eq!(auto.regrow, Some((OLD.into(), None)), "not before the context grew");
        assert!(r.st.toasts.find(|t| t.contains("ask again later")).is_some());
    }

    /// Owner, 2026-12-07: an automatic handover that stopped after `/clear` started again in each
    /// reopened tab of the session, leaving another empty session each time. The window keeps it:
    /// stopped after `/clear` asks from then on, in any tab; one stopped before `/clear` does not.
    #[test]
    fn an_automatic_handover_stopped_after_clear_is_remembered_by_the_window() {
        let now = Instant::now();
        let stopped = |stage: Stage, reason: &str| {
            let mut r = Real::new("auto-stopped-clear");
            cleared(&mut r, stage, now);
            let file = r.tab().pane.as_ref().unwrap().verified_transcript().unwrap().to_owned();
            let stamp = crate::auto_handover::stamp(&file).unwrap();
            r.tab().in_place.as_mut().unwrap().auto_basis = Some((file, stamp));
            let id = r.id;
            r.st.in_place_failed(id, reason);
            r.st.compact.auto.stopped_after_clear.clone()
        };
        assert_eq!(stopped(Stage::Follow, FOLLOW_NOT_SHOWN), [OLD.to_owned()]);
        assert!(stopped(Stage::Clear, "the tab's program ended").is_empty(), "never cleared");
    }

    /// Try again is refused once the session went on after the handover stopped (review L2).
    #[test]
    fn try_again_is_refused_when_the_transcript_changed_since_the_stop() {
        let now = Instant::now();
        let mut r = Real::new("card-retry-changed");
        cleared(&mut r, Stage::Clear, now);
        let saved = r.root.join("kept.md");
        std::fs::write(&saved, "## Goal\n\nContinue.").unwrap();
        r.tab().in_place.as_mut().unwrap().saved = saved;
        let file = r.tab().pane.as_ref().unwrap().verified_transcript().unwrap().to_owned();
        let id = r.id;
        r.st.in_place_failed(id, "the tab's program ended");
        let card = r.tab().handover_card.as_ref().unwrap();
        assert!(card.retry.as_ref().is_some_and(|retry| retry.transcript.is_some()));
        let since = card.since;
        let mut text = std::fs::read_to_string(&file).unwrap();
        text.push_str(&format!(
            "{}\n",
            serde_json::json!({"type":"user","sessionId":OLD,"uuid":"later","message":{"role":"user","content":"more work"}})
        ));
        std::fs::write(&file, text).unwrap();
        r.st.retry_stopped_handover(since);
        assert!(r.tab().in_place.is_none());
        assert!(r.notice().contains("went on"), "{}", r.notice());
    }

    #[test]
    fn review_closing_a_tab_keeps_its_paid_automatic_summary() {
        let (mut r, _) = Real::auto("close-automatic", Instant::now());
        r.st.close_tab_now(r.id);
        assert_eq!(r.saved().len(), 1);
    }

    #[test]
    fn review_window_exit_keeps_the_pending_summary_for_next_start() {
        let (mut r, _) = Real::auto("exit-automatic", Instant::now());
        assert!(r.st.exit_saves().is_ok());
        let saved = r.saved();
        assert_eq!(saved.len(), 1);
        assert!(saved[0].with_extension("unopened").is_file());
    }

    #[test]
    fn exit_keeps_a_finished_worker_even_before_the_tab_takes_the_summary() {
        let (mut r, file) = Real::auto("finished-on-exit", Instant::now());
        r.tab().in_place = None;
        let session = session_of(&mut r, &file);
        let stamp = crate::auto_handover::stamp(&file).unwrap();
        r.st.finished_auto_summary(r.id, session, "Keep the worker result.", stamp);
        assert!(r.st.exit_saves().is_ok());
        assert!(r.chat().writes.is_empty());
        let saved = r.saved();
        assert_eq!(saved.len(), 1);
        assert_eq!(std::fs::read_to_string(&saved[0]).unwrap(), "Keep the worker result.");
        assert!(saved[0].with_extension("unopened").is_file());
    }

    #[test]
    fn a_failed_save_leaves_the_reason_on_the_save_step() {
        let now = Instant::now();
        let (mut r, _) = Real::auto("progress-save-fail", now);
        let Source::Real(roots) = &r.st.source else { unreachable!() };
        let folder = roots.config_file().parent().unwrap().join("handover");
        std::fs::create_dir_all(folder.parent().unwrap()).unwrap();
        std::fs::write(&folder, "blocks the handover folder").unwrap();
        assert!(r.st.in_place_tick(now));
        let card = r.st.progress_card(r.st.tabs.get(r.id).unwrap()).unwrap();
        assert_eq!(card.current, crate::handover_progress::Phase::Save);
        assert!(card.done.is_empty());
        assert_eq!(card.failure.as_deref(), Some(r.notice().as_str()));
        assert!(r.notice().contains("could not be saved"));
        assert!(r.tab().in_place.is_none() && r.chat().writes.is_empty());
    }

    #[test]
    fn review_a_busy_handover_folder_at_tab_close_does_not_destroy_the_paid_summary() {
        let (mut r, _) = Real::auto("busy-on-close", Instant::now());
        let Source::Real(roots) = &r.st.source else { unreachable!() };
        let folder = roots.config_file().parent().unwrap().join("handover");
        std::fs::create_dir_all(&folder).unwrap();
        let lock = std::fs::File::create(folder.join("retention.lock")).unwrap();
        lock.try_lock().unwrap();
        r.st.close_tab_now(r.id);
        assert!(r.saved().is_empty());
        drop(lock);
        assert!(r.st.exit_saves().is_ok());
        assert_eq!(r.saved().len(), 1);
        assert_eq!(std::fs::read_to_string(&r.saved()[0]).unwrap(), "## Goal\n\nA good summary.");
    }

    #[test]
    fn review_switching_to_an_agent_between_the_paste_and_enter_writes_no_enter() {
        let mut r = Real::new("agent-after-paste");
        let now = Instant::now();
        let mut h = job(Stage::Prompt, now);
        h.from_session = OLD.into();
        r.tab().in_place = Some(h);
        r.tab().apply_live_identity(Some(NEW));
        r.chat().last_output = Some(now - super::super::QUIET);
        r.st.in_place_tick(now);
        assert_eq!(r.stage(), Some(Stage::Sending));
        r.tab().pane.as_mut().unwrap().model.agent = Some("helper".into());
        r.settle(now);
        assert!(!r.chat().writes.iter().any(|w| w == b"\r"));
    }

    #[test]
    fn clear_then_follow_then_the_handover_as_first_message_all_through_the_gate() {
        let mut r = Real::new("flow");
        r.chat().cli_report.ultracode = Some(true);
        let now = Instant::now();
        let mut first = job(Stage::Clear, now);
        first.from_session = OLD.into();
        first.cwd = r.root.clone();
        let mut card = crate::handover_progress::Card::for_job(&first);
        card.saved_before_start(now);
        card.percent = Some(46);
        first.seen.progress = Some(card);
        r.tab().in_place = Some(first);
        r.chat().last_output = Some(now - super::super::QUIET);

        // 1. `/clear` through the slash gate, which re-checks the session right before writing.
        r.st.in_place_tick(now);
        let error = r.chat().error;
        assert_eq!(r.chat().writes.first().map(Vec::as_slice), Some(b"/clear".as_slice()), "{error:?}");
        assert_eq!(r.stage(), Some(Stage::Follow));
        r.settle(now);
        assert!(r.chat().writes.iter().any(|w| w == b"\r"), "entered once the input line shows it");

        // 2. The CLI names a new session whose transcript it has yet to write: the real follow.
        assert!(!r.st.in_place_tick(now), "still the old session");
        assert!(r.tab().apply_live_identity(Some(NEW)));
        let tab = r.tab();
        assert_eq!(tab.resume_id, None, "nothing to resume before the first message");
        assert!(tab.pane.as_ref().unwrap().chat.awaiting_transcript);
        // identify_tabs consumes the continuation hint to update Threads in this very poll.
        let (child, parent) = tab.pane.as_mut().unwrap().continued.take().unwrap();
        r.st.marks.set_parent(&child, &parent);
        r.st.in_place_tick(now);
        assert_eq!(r.stage(), Some(Stage::Prompt));
        let progress = r.st.progress_card(r.st.tabs.get(r.id).unwrap()).unwrap();
        use crate::handover_progress::Phase;
        assert_eq!(progress.current, Phase::Send);
        assert_eq!(progress.done.iter().map(|(p, _)| *p).collect::<Vec<_>>(), [Phase::Save, Phase::Fresh]);
        assert!(progress.done[1].1.is_some());
        assert_eq!(r.st.marks.completed_handover(NEW), None);
        // Linked and named as soon as the new id is known, before the first message, so a crash
        // from here on keeps the chain; the `/rename` waits for the first turn.
        assert_eq!(r.st.marks.handed_over_to(OLD), Some(NEW));
        assert_eq!(r.st.marks.parent(NEW), Some(OLD));
        let rename = r.tab().cli_rename.clone().unwrap();
        assert!(rename.after_handover && rename.session == NEW && !rename.sent);

        assert_eq!(r.chat().writes, [b"/clear".to_vec(), b"\r".to_vec()]);

        // A draft of the user's own is never replaced.
        r.chat().editor.set("A draft of mine".into());
        r.chat().writes.clear();
        assert!(!r.st.in_place_tick(now));
        assert_eq!(r.chat().editor.text, "A draft of mine");
        assert!(r.chat().writes.is_empty());
        r.chat().editor.set(String::new());
        // Nor is shell mode turned on with no command yet: the handover would have gone as a
        // shell command, refused as several lines, with the session already cleared.
        r.chat().shell_mode = true;
        assert!(!r.st.in_place_tick(now));
        assert!(r.chat().editor.text.is_empty() && r.chat().writes.is_empty() && r.chat().shell_mode);
        r.chat().shell_mode = false;

        // 3. The handover as the new session's genuine first message: an ordinary Send of several
        // lines, staged until the input line shows them, then entered by the gate.
        r.chat().last_output = Some(now - super::super::QUIET);
        let taken = r.st.in_place_tick(now);
        let error = r.chat().error;
        assert!(!taken, "{error:?}");
        assert_eq!(r.stage(), Some(Stage::Sending));
        assert!(String::from_utf8_lossy(&r.chat().writes[0]).contains("## Goal"));
        assert!(!r.chat().writes.iter().any(|w| w == b"\r"), "no Enter before the input line shows it");
        r.settle(now);
        let error = r.chat().error;
        assert!(r.chat().writes.iter().any(|w| w == b"\r"), "{error:?}");
        assert!(r.chat().first_sent, "the gate counts it as the new chat's first message");
        assert!(r.chat().ultracode_on(), "the same process keeps Ultracode over /clear");
        assert_eq!(r.chat().writes.len(), 2, "just the handover paste and its Enter");
        assert!(r.st.in_place_tick(now));
        assert_eq!(r.st.marks.completed_handover(NEW), Some((OLD, Some(46))));
        assert!(r.st.progress_card(r.st.tabs.get(r.id).unwrap()).is_none());
        let tab = r.tab();
        assert!(tab.in_place.is_none(), "done");
        let rename = tab.cli_rename.clone().unwrap();
        assert!(rename.after_handover, "waits for the new session's first turn");
        let rename = crate::tabs::CliRename { after_handover: false, ..rename };
        assert_eq!(rename, crate::tabs::CliRename::new(NEW, "Old · continued"));

        // 4. `/rename` waits while the new transcript does not exist yet, then goes through the gate.
        r.chat().writes.clear();
        r.chat().last_output = Some(now - super::super::QUIET);
        assert!(!r.st.send_cli_rename(now));
        assert!(r.tab().cli_rename.is_some(), "kept, not dropped, while the session awaits its transcript");
        Real::transcript_at(&r.root.clone(), NEW);
        r.tab().apply_live_identity(Some(NEW));
        assert_eq!(r.tab().session.as_deref(), Some(NEW));
        r.chat().last_output = Some(now - super::super::QUIET);
        // Not before Chat has read a completion: even after the first prompt is recorded the
        // CLI may still look idle before it draws the working line.
        assert!(!r.st.send_cli_rename(now));
        assert!(r.chat().writes.is_empty());
        let model = &mut r.tab().pane.as_mut().unwrap().model;
        (model.loaded, model.chat.prompt) = (true, Some(1));
        model.chat.latest = Some((2, super::super::ChatPhase::EndTurn));
        let sent = r.st.send_cli_rename(now);
        let error = r.chat().error;
        assert!(sent, "{error:?}");
        assert_eq!(r.chat().writes.first().map(Vec::as_slice), Some(b"/rename Old \xc2\xb7 continued".as_slice()));
        assert!(r.tab().cli_rename.as_ref().is_some_and(|c| c.sent), "followed until Claude Code took it");
        r.settle(now);
        assert!(r.chat().writes.iter().any(|w| w == b"\r"));
        assert!(!r.st.send_cli_rename(now));
        assert!(r.tab().cli_rename.is_none(), "taken");
        list_old(&mut r);
        let index = r.st.by_id[OLD];
        // A source no longer at that row (gone, or the list moved): nothing opens.
        let before = r.st.selected.clone();
        r.st.open_handover_source(index + 1000);
        assert_eq!((r.st.selected.clone(), r.st.details_scroll.conversation), (before, false));
        r.st.open_handover_source(index);
        assert_eq!(r.st.selected.as_deref(), Some(OLD));
        assert!(r.st.details_shown() && r.st.details_scroll.conversation);
        assert_eq!(r.st.details_reader.as_ref().unwrap().id, OLD);
    }

    /// A handover the skill `/switch-handover:switch-compact` started, typed in the terminal drawer
    /// of a tab that already shows Chat: the keyboard is still in the drawer, where the gate writes
    /// nothing, not even the Enter of `/clear`. Started the way a request starts it
    /// (`ready_in_place_tab`), `/clear` goes through.
    #[test]
    fn a_handover_started_from_the_terminal_drawer_takes_the_keyboard_and_goes_through() {
        use crate::handover_in_place::CLEAR_WAIT;
        let start = |r: &mut Real, now: Instant| {
            let mut first = job(Stage::Clear, now);
            first.from_session = OLD.into();
            first.cwd = r.root.clone();
            r.tab().in_place = Some(first);
            r.chat().last_output = Some(now - super::super::QUIET);
        };
        let mut r = Real::new("drawer-start");
        let now = Instant::now();
        r.chat().drawer_focus = true;
        start(&mut r, now);
        r.st.ready_in_place_tab(r.id);
        assert!(!r.chat().drawer_has_keyboard(), "the handover takes Chat's side");
        r.st.in_place_tick(now);
        assert_eq!(r.chat().writes.first().map(Vec::as_slice), Some(b"/clear".as_slice()));
        r.settle(now);
        assert!(r.chat().writes.iter().any(|w| w == b"\r"), "entered");
        assert_eq!(r.stage(), Some(Stage::Follow));

        // The keyboard moved into the drawer after the start: nothing is typed, and the reason says so.
        let mut r = Real::new("drawer-later");
        start(&mut r, now);
        r.chat().drawer_focus = true;
        assert!(!r.st.in_place_tick(now));
        assert!(r.chat().writes.is_empty());
        assert!(r.st.in_place_tick(now + CLEAR_WAIT));
        assert!(r.notice().contains("the keyboard stayed in Claude Code's terminal"), "{}", r.notice());
        assert!(r.chat().writes.is_empty() && r.tab().in_place.is_none());
    }

    /// `/clear` typed and the gate then held for good (the keyboard went into the drawer): within
    /// `ENTER_WAIT` the job stops and names the saved file; nothing is entered, the session is
    /// untouched. (The line coming off the input is checked with the gate, in `ready_tests`: the
    /// demo has nothing to take off.)
    #[test]
    fn a_clear_typed_and_never_entered_stops_the_handover_within_a_bounded_time() {
        use crate::handover_in_place::ENTER_WAIT;
        let mut r = Real::new("never-entered");
        let now = Instant::now();
        let mut first = job(Stage::Clear, now);
        first.from_session = OLD.into();
        first.cwd = r.root.clone();
        r.tab().in_place = Some(first);
        r.chat().last_output = Some(now - super::super::QUIET);
        r.st.in_place_tick(now);
        assert_eq!(r.chat().writes, [b"/clear".to_vec()]);
        r.chat().drawer_focus = true;
        r.chat().last_output = Some(now - super::super::QUIET);
        r.st.progress_chat_tabs(now, true);
        assert!(!r.st.in_place_tick(now));
        assert_eq!(r.chat().writes, [b"/clear".to_vec()], "nothing entered while the gate is held");
        let almost = now + ENTER_WAIT - Duration::from_secs(1);
        r.st.progress_chat_tabs(almost, true);
        assert!(!r.st.in_place_tick(almost) && r.tab().in_place.is_some());
        let late = now + ENTER_WAIT;
        assert!(r.st.in_place_tick(late), "stopped");
        assert!(r.tab().in_place.is_none());
        let notice = r.notice();
        assert!(notice.contains("did not take /clear") && notice.contains("old-1.md"), "{notice}");
        assert!(!r.chat().writes.iter().any(|w| w == b"\r"), "never entered");
        assert!(r.chat().drawer_has_keyboard(), "withdrawing the command does not take focus");
    }

    #[test]
    fn a_handover_the_gate_could_not_enter_stops_and_leaves_the_draft_for_recovery() {
        let mut r = Real::new("lines-timeout");
        let now = Instant::now();
        r.tab().apply_live_identity(Some(NEW));
        let mut sending = job(Stage::Prompt, now);
        sending.from_session = OLD.into();
        r.tab().in_place = Some(sending);
        r.chat().last_output = Some(now - super::super::QUIET);
        r.st.in_place_tick(now);
        assert_eq!(r.stage(), Some(Stage::Sending));
        // The input line never shows the paste: the gate times out without Enter.
        r.tab().term.feed("\x1b[2J\x1b[H\x1b[?2004h❯ ".as_bytes());
        AppState::advance_submission(r.tab(), now + std::time::Duration::from_secs(10), true);
        assert!(r.chat().error.is_some());
        assert!(r.st.in_place_tick(now));
        assert!(r.tab().in_place.is_none(), "stopped with the reason");
        assert!(r.chat().editor.text.contains("## Goal"), "the gate keeps the draft for its recovery");
        assert!(!r.chat().writes.iter().any(|w| w == b"\r"), "never entered");
        // Review F24: the box does hold the handover, and the notice says so; its Send is the
        // handover's.
        assert!(r.notice().contains("is in the message box"), "{}", r.notice());
        assert!(r.tab().handover_offer.as_ref().is_some_and(|offer| offer.put.as_deref() == Some(NEW)));
    }

    #[test]
    fn only_the_file_handover_first_turn_can_answer_its_read() {
        use crate::view::chat::question::screens::recorded::recorded;

        let (mut r, settled) = prepared_read("first-read", &handover_path());
        set_pending_read(&mut r, &handover_path());
        let now = settled - super::super::QUIET;
        r.tab().term.screen = recorded(&read_outside().replace("h.md)", "g.md)"));
        r.chat().output(now, true, false);
        assert!(!r.st.handover_reads_tick(settled, true), "a different path never gets a key");
        r.tab().term.screen = recorded(&read_outside());
        r.chat().output(now, true, false);
        assert!(!r.st.handover_reads_tick(settled, false), "window veto");

        // Put a card answer in flight, then re-arm as if the first-message state had survived.
        let scope = r.chat().handover_read.take().unwrap();
        assert!(super::super::question::press(r.tab(), settled, super::super::question::Hit::Escape));
        assert_eq!(r.chat().writes, [b"\x1b".to_vec()]);
        // Even if an earlier snapshot is still on screen, don't write over a card in flight.
        r.chat().handover_read = Some(scope);
        assert!(!r.st.handover_reads_tick(settled, true));
        r.chat().interrupt_card();
        super::super::question::press(r.tab(), settled, super::super::question::Hit::Option(2));
        assert!(r.chat().handover_read.is_none(), "a user's No revokes authorization before any repaint");
        assert!(!r.st.handover_reads_tick(settled, true));
    }

    const RECORDED_PATH: &str = r"C:\Users\user1\AppData\Local\Temp\cs-hand\data\handover\one\h.md";

    /// The recorded prompt's file, as this system spells it.
    fn handover_path() -> String {
        crate::testing::native(RECORDED_PATH)
    }

    /// The recorded outside-read prompt, asking for [`handover_path`].
    fn read_outside() -> String {
        use crate::view::chat::question::screens::recorded::PERM_READ_OUTSIDE;
        PERM_READ_OUTSIDE.replace(&format!("Read({RECORDED_PATH})"), &format!("Read({})", handover_path()))
    }

    #[cfg(windows)]
    #[test]
    fn first_read_accepts_the_reconstructed_two_choice_box_with_a_verbatim_drive_path() {
        first_read_accepts_the_reconstructed_two_choice_box(
            r"\\?\C:\Users\user1\AppData\Roaming\claude-switch\handover\aaaaaaaa-0000-4000-8000-000000000001-01795914157162215000.md",
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn first_read_accepts_the_reconstructed_two_choice_box_with_an_absolute_path() {
        first_read_accepts_the_reconstructed_two_choice_box(
            "/home/user1/.config/claude-switch/handover/aaaaaaaa-0000-4000-8000-000000000001-01795914157162215000.md",
        );
    }

    fn first_read_accepts_the_reconstructed_two_choice_box(saved: &str) {
        use serde_json::json;

        for clear_seen_before_send in [true, false] {
            let mut r = Real::new("read-verbatim");
            let now = Instant::now();
            let mut handover = job(Stage::Follow, now);
            handover.from_session = OLD.into();
            handover.saved = saved.into();
            handover.file_prompt = true;
            handover.prompt = crate::compact_open::first_prompt(&"long ".repeat(4000), &handover.saved).unwrap();
            let file = crate::view::handover_transcript(&r.root, &r.root, NEW);
            let clear = json!({"type":"user","cwd":r.root,"message":{"role":"user","content":
                "<command-name>/clear</command-name>\n<command-message>clear</command-message>\n<command-args></command-args>"}});
            let initial = format!("{clear}\n");
            if clear_seen_before_send {
                Real::transcript_at(&r.root, NEW);
                std::fs::write(&file, &initial).unwrap();
            }
            let snapshot = |r: &mut Real| {
                let model = &mut r.tab().pane.as_mut().unwrap().model;
                model.poll();
                let until = Instant::now() + Duration::from_secs(3);
                while !model.collect() {
                    assert!(Instant::now() < until, "transcript update");
                    std::thread::sleep(Duration::from_millis(1));
                }
                assert!(model.error.is_none(), "{:?}", model.error);
            };
            let first = json!({"type":"user","cwd":r.root,"message":{"role":"user","content":handover.prompt}});
            let request = json!({"type":"api-request-blob","data":"x".repeat(270 * 1024)});
            let call = json!({"type":"assistant","message":{"stop_reason":"tool_use","content":[
                {"type":"tool_use","id":"one-read","name":"Read","input":{"file_path":saved}}]}});
            r.tab().in_place = Some(handover);
            r.tab().apply_live_identity(Some(NEW));
            if clear_seen_before_send {
                snapshot(&mut r);
                assert_eq!(r.tab().pane.as_ref().unwrap().model.chat.local_clear, Some(0));
            }
            r.chat().last_output = Some(now - super::super::QUIET);
            r.st.in_place_tick(now); // Follow -> Prompt.
            assert!(r.st.in_place_tick(now));
            assert!(r.chat().handover_read.is_some(), "a local /clear is not an earlier message");
            std::fs::write(&file, format!("{initial}{first}\n{request}\n{call}\n")).unwrap();
            r.tab().apply_live_identity(Some(NEW));
            snapshot(&mut r);
            assert!(!r.tab().pane.as_ref().unwrap().model.has_earlier, "the initial read kept the first message");

            let mut screen = mdshared_term::Screen::new(150, 12, 0);
            let dash = "╌".repeat(149);
            screen.feed(
                format!(
                    " Read file\r\n{dash}\r\n Read({saved})\r\n{dash}\r\n Do you want to proceed?\r\n ❯ 1. Yes\r\n   2. No\r\n\r\n Esc to cancel · Tab to amend"
                )
                .as_bytes(),
            );
            r.tab().term.screen = screen;
            r.chat().output(now, true, false);
            r.chat().writes.clear();
            let settled = now + super::super::QUIET;
            assert!(r.st.handover_reads_tick(settled, true));
            assert_eq!(r.chat().writes, [b"\r".to_vec()]);
            assert!(!r.st.handover_reads_tick(settled, true));
        }
    }

    fn prepared_read(tag: &str, saved: &str) -> (Real, Instant) {
        use crate::view::chat::question::screens::recorded::recorded;
        use claude_switch_core::transcript::{Item, ItemId};

        let mut r = Real::new(tag);
        let now = Instant::now();
        let mut handover = job(Stage::Prompt, now);
        handover.from_session = OLD.into();
        handover.saved = saved.into();
        handover.file_prompt = true;
        handover.prompt = crate::compact_open::first_prompt(&"long ".repeat(4000), &handover.saved).unwrap();
        let text = handover.prompt.clone();
        r.tab().apply_live_identity(Some(NEW));
        r.tab().in_place = Some(handover);
        r.chat().last_output = Some(now - super::super::QUIET);
        assert!(r.st.in_place_tick(now));
        assert!(r.chat().handover_read.is_some(), "armed only by the submitted first message");
        Real::transcript_at(&r.root.clone(), NEW);
        r.tab().apply_live_identity(Some(NEW));
        let pane = r.tab().pane.as_mut().unwrap();
        // Drain the file reader's initial reset before staging the prompt and
        // pending Read. Otherwise it can erase them between the arrow and Enter.
        pane.model.poll();
        let until = Instant::now() + Duration::from_secs(3);
        while !pane.model.loaded {
            pane.model.collect();
            assert!(Instant::now() < until, "initial handover transcript");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(pane.model.error.is_none(), "{:?}", pane.model.error);
        pane.model.items.insert(
            ItemId { offset: 1, block: 0 },
            Item {
                kind: ItemKind::Prompt {
                    text,
                    uuid: None,
                    pastes: Vec::new(),
                    synthetic: false,
                    queued: false,
                    pictures: vec![],
                },
                timestamp: None,
            },
        );
        pane.model.chat.prompt = Some(1);
        r.tab().term.screen = recorded(&read_outside());
        r.chat().output(now, true, false);
        r.chat().writes.clear();
        (r, now + super::super::QUIET)
    }

    #[test]
    fn a_saved_file_under_a_long_path_still_arms_the_automatic_yes() {
        // The gate reports the message it entered cut to 400 characters; the file request for a
        // long path is longer, and compared that way it never armed the Yes.
        let saved = format!(r"C:\Users\user1\{}h.md", r"a-long-folder-name\".repeat(24));
        let (mut r, _) = prepared_read("read-long-path", &saved);
        let read = r.chat().handover_read.clone().unwrap();
        assert!(read.prompt.chars().count() > 400 && read.prompt.contains("a-long-folder-name"));
        assert!(r.tab().in_place.is_none(), "and the handover is done");
    }

    fn set_pending_read(r: &mut Real, path: &str) {
        use claude_switch_core::transcript::{Item, ItemId, ToolState};

        let model = &mut r.tab().pane.as_mut().unwrap().model;
        model.chat.pending = Some(2);
        model.items.insert(
            ItemId { offset: 2, block: 0 },
            Item {
                kind: ItemKind::Tool {
                    id: "read".into(),
                    name: "Read".into(),
                    summary: path.into(),
                    file_path: Some(path.into()),
                    state: ToolState::Running,
                    duration_ms: None,
                    pictures: vec![],
                    subagent: None,
                    denial: None,
                    card: None,
                },
                timestamp: None,
            },
        );
    }

    #[test]
    fn a_handover_read_scope_is_ended_by_terminal_input_and_one_read_gets_one_yes() {
        let (mut r, settled) = prepared_read("read-once", &handover_path());
        // A raw terminal key disarms the scope even if its bytes have not changed the screen.
        let scope = r.chat().handover_read.take().unwrap();
        r.chat().handover_read = Some(scope.clone());
        r.tab().pane.as_mut().unwrap().note_terminal_input();
        assert!(r.chat().handover_read.is_none());
        r.chat().handover_read = Some(scope.clone());
        r.st.term_key(
            settled,
            &mdshared_ui::host::KeyPress {
                name: Some(mdshared_ui::keys::KeyName::PageUp),
                mods: mdshared_ui::keys::Mods { shift: true, ..Default::default() },
                text: None,
                repeat: false,
            },
        );
        assert!(r.chat().handover_read.is_none(), "a terminal key need not reach the PTY to disarm approval");
        r.chat().handover_read = Some(scope);
        assert!(!r.st.handover_reads_tick(settled, true), "wait for transcript evidence before sending anything");
        let later = settled + Duration::from_secs(10);
        assert!(!r.st.handover_reads_tick(later, true), "waiting never authorizes approval from the screen alone");
        assert!(r.chat().writes.is_empty());
        set_pending_read(&mut r, &handover_path());
        assert!(r.st.handover_reads_tick(later, true));
        assert_eq!(r.chat().writes, [b"\r".to_vec()], "one-time Yes is already highlighted");
        assert!(!r.st.handover_reads_tick(later, true));
    }

    /// Claude Code reads a long file in parts and asks for each: seen on 2026-12-23 with one of
    /// 150 KB. Every Read of that file is answered once, until the first turn ends.
    #[test]
    fn a_long_handovers_further_reads_are_answered_until_its_turn_ends() {
        use crate::view::chat::question::screens::recorded::recorded;
        let (mut r, settled) = prepared_read("read-parts", &handover_path());
        set_pending_read(&mut r, &handover_path());
        assert!(r.st.handover_reads_tick(settled, true));
        assert_eq!(r.chat().writes, [b"\r".to_vec()]);
        let mut now = settled;
        let show = |r: &mut Real, now: Instant, call: &str| {
            r.tab().term.screen = recorded(&read_outside().replace("h.md)", call));
            r.chat().output(now, true, false);
            // The answer before it is over once its prompt is gone.
            r.st.progress_chat_tabs(now, true);
        };
        // The answered call, still on screen, gets no second Enter.
        for _ in 0..3 {
            now += Duration::from_secs(10);
            show(&mut r, now, "h.md)");
            assert!(!r.st.handover_reads_tick(now + super::super::QUIET, true));
        }
        assert_eq!(r.chat().writes.len(), 1);
        // Its next part, long after the wait for the first: a new call.
        let next = |r: &mut Real, at: u64, path: &str| {
            set_pending_read(r, path);
            let model = &mut r.tab().pane.as_mut().unwrap().model;
            let first = claude_switch_core::transcript::ItemId { offset: 2, block: 0 };
            let call = model.items.remove(&first).unwrap();
            model.items.retain(|id, _| id.offset < 2);
            model.items.insert(claude_switch_core::transcript::ItemId { offset: at, block: 0 }, call);
            model.chat.pending = Some(at);
        };
        now += READ_WAIT * 3;
        next(&mut r, 5, &handover_path());
        show(&mut r, now, "h.md · lines 1541-1830)");
        assert!(r.st.handover_reads_tick(now + super::super::QUIET, true));
        assert_eq!(r.chat().writes.len(), 2);
        // Another file never, nor this one once the turn has ended.
        next(&mut r, 7, &handover_path().replace("h.md", "g.md"));
        now += Duration::from_secs(10);
        show(&mut r, now, "g.md)");
        assert!(!r.st.handover_reads_tick(now + super::super::QUIET, true));
        next(&mut r, 9, &handover_path());
        r.tab().pane.as_mut().unwrap().model.chat.latest = Some((9, super::super::ChatPhase::EndTurn));
        show(&mut r, now, "h.md)");
        assert!(!r.st.handover_reads_tick(now + super::super::QUIET, true));
        assert!(r.chat().handover_read.is_none() && r.chat().writes.len() == 2);
    }

    /// Review F6: the window goes after the highlight moved and before the Enter.
    #[test]
    fn a_yes_on_its_way_when_the_window_is_minimized_gets_its_enter() {
        for automatic in [true, false] {
            let (mut r, settled) = prepared_read("read-minimized", &handover_path());
            set_pending_read(&mut r, &handover_path());
            r.chat().handover_read.as_mut().unwrap().automatic = automatic;
            r.tab().term.screen = yes_no_prompt(' ', '❯');
            assert!(r.st.handover_reads_tick(settled, true));
            let moved = r.chat().writes.len();
            r.tab().term.screen = yes_no_prompt('❯', ' ');
            r.chat().output(settled, true, false);
            r.st.handover_reads_tick_in(settled, false, true);
            r.st.progress_chat_tabs_with_reader(settled + super::super::QUIET, false, true, false, false);
            let entered = r.chat().writes[moved..].contains(&b"\r".to_vec());
            assert_eq!(entered, automatic, "only an automatic handover goes on with nobody there");
        }
        // Nor is a new prompt of one the user asked for answered in a minimized window.
        let (mut r, settled) = prepared_read("read-asked", &handover_path());
        set_pending_read(&mut r, &handover_path());
        assert!(!r.st.handover_reads_tick_in(settled, false, true) && r.chat().writes.is_empty());
    }

    fn yes_no_prompt(yes: char, no: char) -> mdshared_term::Screen {
        let mut screen = mdshared_term::Screen::new(150, 12, 0);
        let (dash, path) = ("╌".repeat(149), handover_path());
        let text = format!(
            " Read file\r\n{dash}\r\n Read({path})\r\n{dash}\r\n Do you want to proceed?\r\n {yes} 1. Yes\r\n {no} 2. No\r\n\r\n Esc to cancel · Tab to amend"
        );
        screen.feed(text.as_bytes());
        screen
    }

    #[test]
    fn the_exact_transcript_read_still_needs_its_path_on_screen() {
        let saved = handover_path().replace("h.md", "h\u{200b}.md");
        let (mut r, now) = prepared_read("read-hidden-char", &saved);
        set_pending_read(&mut r, &saved);
        assert!(!r.st.handover_reads_tick(now, true));
        assert!(r.chat().writes.is_empty());
    }

    #[test]
    fn visually_identical_paths_cannot_override_the_pending_read() {
        for hidden in ['\u{0301}', '\u{200b}', '\u{fe0f}'] {
            let (mut r, now) = prepared_read("read-transcript-evidence", &handover_path());
            let other = handover_path().replace("h.md", &format!("h{hidden}.md"));
            set_pending_read(&mut r, &other);
            assert!(!r.st.handover_reads_tick(now, true));
            r.tab().pane.as_mut().unwrap().model.chat.pending = None;
            assert!(!r.st.handover_reads_tick(now + Duration::from_secs(10), true));
            assert!(r.chat().writes.is_empty(), "a stale screen cannot override contradictory transcript evidence");
        }
    }

    #[test]
    fn a_draft_in_the_composer_holds_the_clear_so_the_session_is_never_cleared_without_the_handover() {
        // The reviewer's case: a draft, then a tick. Before, /clear went out and the send stage
        // then waited on the draft until its deadline, leaving the session cleared.
        let mut r = Real::new("draft-before-clear");
        let now = Instant::now();
        let mut first = job(Stage::Clear, now);
        first.from_session = OLD.into();
        r.tab().in_place = Some(first);
        r.chat().last_output = Some(now - super::super::QUIET);
        r.chat().editor.set("my next question".into());
        assert!(!r.st.in_place_tick(now));
        assert!(r.chat().writes.is_empty(), "no /clear under a draft");
        assert_eq!(r.stage(), Some(Stage::Clear));
        assert!(r.st.in_place_tick(now + crate::handover_in_place::CLEAR_WAIT), "stops at the deadline");
        assert!(r.chat().writes.is_empty() && r.tab().in_place.is_none());
        assert_eq!(r.chat().editor.text, "my next question", "the draft is the user's");
        assert_eq!(r.tab().resume_id.as_deref(), Some(OLD), "the session was never cleared");
    }

    #[test]
    fn a_message_sent_after_the_handover_was_made_stops_it_before_clear() {
        let mut r = Real::new("stale");
        let now = Instant::now();
        let mut first = job(Stage::Clear, now);
        first.from_session = OLD.into();
        first.basis = 500;
        r.tab().in_place = Some(first);
        r.chat().last_output = Some(now - super::super::QUIET);
        // The newest prompt starts before the handover's basis: it is covered.
        r.tab().pane.as_mut().unwrap().model.chat.prompt = Some(120);
        r.st.in_place_tick(now);
        assert_eq!(r.chat().writes.first().map(Vec::as_slice), Some(b"/clear".as_slice()));

        let mut r = Real::new("stale-newer");
        let mut first = job(Stage::Clear, now);
        first.from_session = OLD.into();
        first.basis = 500;
        r.tab().in_place = Some(first);
        r.chat().last_output = Some(now - super::super::QUIET);
        r.tab().pane.as_mut().unwrap().model.chat.prompt = Some(500);
        assert!(r.st.in_place_tick(now), "stops at once");
        assert!(r.chat().writes.is_empty(), "never clears with a stale handover");
        assert!(r.tab().in_place.is_none());
        assert!(r.st.info.is_some() || r.st.dialog.is_some(), "says why");
    }

    #[test]
    fn an_automatic_handover_resamples_activity_after_its_snapshot_without_sending_clear() {
        use std::io::Write as _;

        let mut r = Real::new("auto-resample");
        let now = Instant::now();
        let file = r.tab().pane.as_ref().unwrap().verified_transcript().unwrap().to_owned();
        let mut job = job(Stage::Clear, now);
        job.from_session = OLD.into();
        job.saved = PathBuf::new();
        job.pending_auto = Some(crate::handover_in_place::PendingAuto {
            file: file.clone(),
            stamp: crate::auto_handover::stamp(&file).unwrap(),
            text: "A good summary.".into(),
        });
        r.tab().in_place = Some(job);
        r.tab().auto.done = Some(OLD.into());
        // Activity need not be a human prompt: an older turn can deliver a result or a task.
        let mut file = std::fs::OpenOptions::new().append(true).open(file).unwrap();
        writeln!(file, r#"{{"type":"system","subtype":"task_notification","status":"completed","task_id":"task1"}}"#)
            .unwrap();
        r.chat().last_output = Some(now - super::super::QUIET);
        assert!(r.st.in_place_tick(now));
        assert!(r.chat().writes.is_empty());
        assert!(r.tab().in_place.is_none() && r.tab().auto.done.is_none());
        assert!(!r.tab().auto.ask, "resume automatic watching, not a permanent downgrade");
    }

    impl Real {
        /// An automatic job with its summary still in memory, saved under a real handover folder.
        fn auto(name: &str, now: Instant) -> (Self, PathBuf) {
            let mut r = Self::new(name);
            let roots = claude_switch_core::Roots { home: r.root.join("home"), appdata: r.root.join("appdata") };
            r.st.source = Source::Real(roots);
            let file = r.tab().pane.as_ref().unwrap().verified_transcript().unwrap().to_owned();
            let mut job = job(Stage::Clear, now);
            job.from_session = OLD.into();
            job.saved = PathBuf::new();
            job.prompt = String::new();
            job.pending_auto = Some(crate::handover_in_place::PendingAuto {
                file: file.clone(),
                stamp: crate::auto_handover::stamp(&file).unwrap(),
                text: "## Goal\n\nA good summary.".into(),
            });
            job.seen.progress = Some(crate::handover_progress::Card::for_job(&job));
            r.tab().in_place = Some(job);
            r.tab().auto.done = Some(OLD.into());
            r.chat().last_output = Some(now - super::super::QUIET);
            (r, file)
        }

        fn notice(&self) -> String {
            self.st.info.as_ref().map(|i| i.message().to_owned()).unwrap_or_default()
        }

        fn saved(&self) -> Vec<PathBuf> {
            let crate::source::Source::Real(roots) = &self.st.source else { return Vec::new() };
            claude_switch_core::compact::list(roots, OLD).unwrap_or_default()
        }
    }

    fn append(file: &std::path::Path) {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new().append(true).open(file).unwrap();
        writeln!(file, r#"{{"type":"system","subtype":"task_notification","status":"completed","task_id":"t"}}"#)
            .unwrap();
    }

    #[test]
    fn a_failed_automatic_handover_keeps_its_summary_while_it_still_covers_the_session() {
        let now = Instant::now();
        let (mut r, _) = Real::auto("auto-fail-keep", now);
        gate_refuses(&mut r);
        assert!(!r.st.in_place_tick(now), "a menu holds the /clear");
        assert!(r.saved().is_empty(), "still in memory while it waits");
        assert!(r.st.in_place_tick(now + crate::handover_in_place::CLEAR_WAIT));
        let saved = r.saved();
        assert_eq!(saved.len(), 1, "the paid summary is kept");
        assert_eq!(std::fs::read_to_string(&saved[0]).unwrap(), "## Goal\n\nA good summary.");
        let notice = r.notice();
        assert!(notice.contains("is saved at") && notice.contains(&saved[0].display().to_string()), "{notice}");
        assert!(r.chat().writes.is_empty());
        assert!(r.tab().auto.ask, "asks next time");

        // Once the session has moved on, the summary no longer covers it: not kept, and said so.
        let (mut r, file) = Real::auto("auto-fail-stale", now);
        gate_refuses(&mut r);
        r.tab().in_place.as_mut().unwrap().since = now - crate::handover_in_place::CLEAR_WAIT;
        append(&file);
        assert!(r.st.in_place_tick(now));
        assert!(r.saved().is_empty());
        let notice = r.notice();
        assert!(notice.contains("changed after the summary was made") && notice.contains("No handover was saved"));
    }

    #[test]
    fn an_automatic_handover_waits_out_a_refusal_after_saving_like_a_manual_one() {
        let now = Instant::now();
        let (mut r, _) = Real::auto("auto-refused", now);
        // The gate refuses /clear right before writing (here: the tab's session record moved).
        r.tab().session = Some("someone-else".into());
        assert!(!r.st.in_place_tick(now));
        assert!(r.chat().writes.is_empty());
        assert!(r.chat().error.is_some(), "the gate said why");
        let saved = r.saved();
        assert_eq!(saved.len(), 1, "saved right before /clear");
        let job = r.tab().in_place.as_ref().unwrap();
        assert_eq!((job.stage, job.pending_auto.is_none(), &job.saved), (Stage::Clear, true, &saved[0]));
        assert!(job.prompt.contains("A good summary."));
        let card = job.seen.progress.as_ref().unwrap();
        assert_eq!(card.current, crate::handover_progress::Phase::Fresh);
        assert_eq!(card.done[0].0, crate::handover_progress::Phase::Save);
        assert!(!r.st.in_place_tick(now + Duration::from_secs(1)), "still waiting for the gate's retry");
        assert!(r.tab().in_place.is_some());
        assert!(r.st.in_place_tick(now + crate::handover_in_place::CLEAR_WAIT), "the deadline stops it");
        assert!(r.notice().contains(&saved[0].display().to_string()), "and names the saved file");
        assert_eq!(r.saved().len(), 1, "no second revision");
    }

    #[test]
    fn an_unverified_tab_waits_and_session_changes_are_tried_again_without_asking() {
        let now = Instant::now();
        let (mut r, file) = Real::auto("auto-unverified", now);
        // The live record goes missing for a moment: the tab loses its session ID while the
        // identity is rechecked. The session's own file changed, but no new summary yet.
        r.tab().apply_live_identity(None);
        assert_eq!(r.tab().resume_id, None);
        assert!(r.tab().pane.as_ref().unwrap().chat.identity_unverified);
        append(&file);
        assert!(!r.st.in_place_tick(now));
        assert!(r.tab().in_place.is_some() && r.tab().auto.done.is_some(), "waits, does not retry or fail");
        assert!(!r.tab().auto.ask);
        assert!(r.chat().writes.is_empty());
        assert!(r.tab().apply_live_identity(Some(OLD)));
        assert!(r.st.in_place_tick(now));
        assert!(r.tab().in_place.is_none() && r.tab().auto.done.is_none(), "now the change retries");
        assert!(!r.tab().auto.ask);

        for retry in 2..=6 {
            let (stamp, text) = (crate::auto_handover::stamp(&file).unwrap(), "## Goal\n\nAgain.".to_owned());
            let mut next = job(Stage::Clear, now);
            next.from_session = OLD.into();
            next.saved = PathBuf::new();
            next.pending_auto = Some(crate::handover_in_place::PendingAuto { file: file.clone(), stamp, text });
            r.tab().in_place = Some(next);
            r.tab().auto.done = Some(OLD.into());
            append(&file);
            assert!(r.st.in_place_tick(now));
            assert!(r.tab().in_place.is_none());
            assert!(!r.tab().auto.ask, "retry {retry}");
        }
        assert_eq!(r.st.auto_lands_later(r.id), Some(crate::auto_handover::WENT_ON), "the tab says why");
        assert!(r.saved().is_empty(), "dropped summaries leave no revisions");
    }

    #[test]
    fn following_a_clear_in_the_same_process_carries_the_left_sessions_background_watch() {
        let mut r = Real::new("carry-follow");
        let old = r.tab().pane.as_ref().unwrap().verified_transcript().unwrap().to_owned();
        r.tab().auto.managed = true;
        r.tab().apply_live_identity(Some(OLD));
        assert!(r.tab().auto.carries_from().is_empty(), "the first attachment carries nothing");
        assert!(r.tab().apply_live_identity(Some(NEW)));
        assert_eq!(r.tab().auto.carries_from(), [old], "the process left OLD; its work goes on");
    }

    #[test]
    fn a_saved_handover_whose_clear_was_refused_stops_if_the_session_changes_meanwhile() {
        let now = Instant::now();
        let (mut r, file) = Real::auto("auto-refused-changed", now);
        r.tab().session = Some("someone-else".into());
        assert!(!r.st.in_place_tick(now), "refused, waiting for the gate");
        let saved = r.saved();
        assert_eq!(saved.len(), 1);
        // The model answers a task notification meanwhile: not a human prompt, but a change.
        append(&file);
        r.chat().error = None;
        r.tab().session = Some(OLD.into());
        assert!(r.st.in_place_tick(now + Duration::from_secs(1)));
        assert!(r.tab().in_place.is_none());
        assert!(r.chat().writes.is_empty(), "never /clear");
        let notice = r.notice();
        assert!(notice.contains("changed after the handover was saved"), "{notice}");
        assert!(notice.contains(&saved[0].display().to_string()), "names the file");
        assert_eq!(r.saved().len(), 1);
    }

    #[test]
    fn an_identity_that_stays_unverified_stops_at_the_deadline_with_the_summary_kept() {
        let now = Instant::now();
        let (mut r, _) = Real::auto("auto-unverified-deadline", now);
        r.tab().apply_live_identity(None);
        assert!(!r.st.in_place_tick(now + Duration::from_secs(10)));
        assert!(r.st.in_place_tick(now + crate::handover_in_place::CLEAR_WAIT));
        let notice = r.notice();
        assert!(notice.contains("could not be verified before /clear"), "{notice}");
        assert_eq!(r.saved().len(), 1, "the session did not change: the summary is kept");
        assert!(r.chat().writes.is_empty());
    }

    fn session_of(r: &mut Real, file: &std::path::Path) -> claude_switch_core::Session {
        let mut session = crate::demo::scan(&r.st.config).sessions.into_iter().next().unwrap();
        (session.id, session.file, session.cwd) = (OLD.into(), file.to_owned(), r.root.clone());
        session
    }

    #[test]
    fn a_report_after_the_summary_lands_with_it_once_and_nothing_is_written_anew() {
        let now = Instant::now();
        let (mut r, file) = Real::auto("auto-lands", now);
        let id = r.id;
        r.tab().in_place = None;
        r.tab().term.program = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
        let session = session_of(&mut r, &file);
        r.st.try_landing(id, &session, Some("## Goal\n\nThe kept summary."));
        // Each time the summary is ready to go a report has woken the chat.
        for n in 1..=5 {
            note(
                &file,
                &format!(
                    r#"{{"type":"user","origin":{{"kind":"task-notification"}},"message":{{"role":"user","content":"Report {n} of the worker."}}}}"#
                ),
            );
            r.st.take_auto_handover(now);
            assert!(r.stage().is_none() && r.chat().writes.is_empty() && !r.tab().auto.ask, "wake {n}");
            assert_eq!(r.st.auto_lands_later(id), Some(crate::auto_handover::WENT_ON));
            r.st.try_landing(id, &session, None);
        }
        r.st.take_auto_handover(now);
        assert_eq!(r.stage(), Some(Stage::Clear), "{}", r.notice());
        let now = Instant::now();
        r.st.in_place_tick(now);
        assert_eq!(r.chat().writes.first().map(Vec::as_slice), Some(b"/clear".as_slice()));
        let prompt = r.tab().in_place.as_ref().unwrap().prompt.clone();
        assert!(prompt.contains("The kept summary."));
        for n in 1..=5 {
            assert_eq!(prompt.matches(&format!("Report {n} of the worker.")).count(), 1, "report {n}");
        }
        assert_eq!(r.saved().len(), 1, "one handover");
    }

    #[test]
    fn a_clear_that_met_no_rest_in_time_is_tried_again_with_the_summary_the_tab_still_has() {
        for kept in [true, false] {
            let now = Instant::now();
            let (mut r, file) = Real::auto(&format!("auto-no-rest-{kept}"), now);
            if kept {
                r.st.keep_summary(r.id, OLD, &file, "## Goal\n\nA good summary.");
            }
            // The gate refuses /clear until the deadline: nothing was typed, the session is as it was.
            r.tab().session = Some("someone-else".into());
            assert!(!r.st.in_place_tick(now));
            assert_eq!(r.saved().len(), 1);
            assert!(r.st.in_place_tick(now + crate::handover_in_place::CLEAR_WAIT));
            assert!(r.tab().in_place.is_none() && r.chat().writes.is_empty(), "never /clear");
            // Without the summary in the tab the file is the only copy: it stays, and is named.
            assert_eq!((r.saved().len(), r.tab().auto.ask), if kept { (0, false) } else { (1, true) });
            assert_eq!(r.tab().auto.keeps_summary(OLD), kept);
            assert_eq!(r.st.auto_lands_later(r.id), kept.then_some(LAND_LATER));
            assert!(r.tab().auto.done.is_none(), "watched again");
        }
    }

    #[test]
    fn an_automatic_handover_goes_on_behind_a_minimized_window_and_past_a_dialog_left_open() {
        for minimized in [true, false] {
            let now = Instant::now();
            let (mut r, _) = Real::auto("auto-unattended", now);
            r.tab().term.program = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
            r.st.release_automatic(now, false, minimized);
            r.st.in_place_tick_in(now, false);
            assert_eq!(!r.chat().writes.is_empty(), minimized, "a dialog just opened holds it");
            let later = now + UNATTENDED;
            r.chat().last_output = Some(later - super::super::QUIET);
            r.st.release_automatic(later, false, minimized);
            r.st.in_place_tick_in(later, false);
            assert_eq!(r.chat().writes.first().map(Vec::as_slice), Some(b"/clear".as_slice()));
        }
        // One the user asked for waits for them, as before.
        let now = Instant::now();
        let mut r = Real::new("manual-attended");
        let mut first = job(Stage::Clear, now);
        first.from_session = OLD.into();
        r.tab().in_place = Some(first);
        for at in [now, now + UNATTENDED * 10] {
            r.st.release_automatic(at, false, true);
            r.st.in_place_tick_in(at, false);
        }
        assert!(r.chat().writes.is_empty() && r.stage() == Some(Stage::Clear));
    }

    #[test]
    fn reports_during_automatic_summaries_still_finish_the_handover_in_place() {
        use serde_json::json;

        let mut now = Instant::now();
        let (mut r, file) = Real::auto("auto-job-reports", now);
        let id = r.id;
        r.tab().in_place = None;
        r.tab().term.program = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
        let session = session_of(&mut r, &file);
        for n in 1..=3 {
            let call = format!("c{n}");
            let launch = json!({"type":"assistant","message":{"content":[
                {"type":"tool_use","id":call,"name":"Agent","input":{"run_in_background":true}}
            ]}});
            let launched = json!({"type":"user","toolUseResult":{"status":"async_launched","agentId":format!("a{n}")},
                "message":{"content":[{"type":"tool_result","tool_use_id":call,"content":"Async agent launched"}]}});
            note(&file, &launch.to_string());
            note(&file, &launched.to_string());
        }
        for n in 1..=3 {
            assert!(r.tab().auto.in_place_background_ready(OLD, &file, now));
            r.tab().auto.done = Some(OLD.into());
            let sampled = crate::auto_handover::stamp(&file).unwrap();
            r.st.finished_auto_summary(id, session.clone(), "An outdated summary.", sampled);
            // The first report arrives after the summary is accepted but before /clear.
            // The next two arrive before the watcher can accept the summary.
            if n == 1 {
                r.st.take_auto_handover(now);
                assert_eq!(r.stage(), Some(Stage::Clear), "{}", r.notice());
            }
            let report =
                json!({"type":"system","subtype":"task_notification","task_id":format!("a{n}"),"status":"completed"});
            note(&file, &report.to_string());
            if n == 1 {
                r.st.in_place_tick(now);
                // The job's own retry before /clear: its card says it will retry.
                let card = r.tab().handover_card.clone().expect("the RetryAuto card");
                assert_eq!(
                    card.failure.as_deref(),
                    Some("Automatic handover will retry: the old session changed before /clear.")
                );
            } else {
                r.st.take_auto_handover(now);
                assert!(r.tab().handover_card.is_none(), "a harmless sample again shows no stopped card");
            }
            assert!(r.stage().is_none() && r.chat().writes.is_empty());
            assert!(r.tab().auto.done.is_none() && !r.tab().auto.ask);
            assert_eq!(r.st.auto_lands_later(id), Some(crate::auto_handover::WENT_ON));
            now += Duration::from_secs(30);
        }
        // Once the last job has reported, a new prompt during the next attempt is waited for too.
        assert!(r.tab().auto.in_place_background_ready(OLD, &file, now));
        r.tab().auto.done = Some(OLD.into());
        let sampled = crate::auto_handover::stamp(&file).unwrap();
        r.st.finished_auto_summary(id, session.clone(), "After the reports.", sampled);
        note(&file, r#"{"type":"user","message":{"role":"user","content":"Include the results."}}"#);
        r.st.take_auto_handover(now);
        assert_eq!(r.st.auto_lands_later(id), Some(crate::auto_handover::WENT_ON));
        assert!(r.tab().auto.in_place_background_ready(OLD, &file, now));
        r.tab().auto.done = Some(OLD.into());
        let sampled = crate::auto_handover::stamp(&file).unwrap();
        let summary = "## Results\n\nAll three agents reported.";
        r.st.finished_auto_summary(id, session, summary, sampled);
        r.st.take_auto_handover(now);
        // The fake terminal echoes /clear and then takes the rebuilt summary in the fresh session.
        let now = Instant::now();
        r.st.in_place_tick(now);
        assert_eq!(r.chat().writes.first().map(Vec::as_slice), Some(b"/clear".as_slice()));
        r.settle(now);
        assert!(r.tab().apply_live_identity(Some(NEW)));
        r.st.in_place_tick(now);
        r.chat().last_output = Some(now - super::super::QUIET);
        r.st.in_place_tick(now);
        assert!(r.chat().writes.iter().any(|w| String::from_utf8_lossy(w).contains("All three agents reported.")));
        r.settle(now);
        r.st.in_place_tick(now);
        assert!(r.st.marks.completed_handover(NEW).is_some());
        assert_eq!(r.saved().len(), 1);
    }

    #[test]
    fn a_finished_summary_waits_for_the_identity_and_is_kept_when_it_cannot_go_on() {
        let now = Instant::now();
        let (mut r, file) = Real::auto("auto-making", now);
        r.tab().in_place = None;
        let session = session_of(&mut r, &file);
        let stamp = crate::auto_handover::stamp(&file).unwrap();
        let id = r.id;

        // Finished while the tab's identity is rechecked: held, not dropped or counted.
        r.tab().apply_live_identity(None);
        r.st.finished_auto_summary(id, session.clone(), "## Goal\n\nHeld summary.", stamp);
        assert!(r.st.take_auto_handover(now).is_some());
        assert!(r.st.take_auto_handover(now + Duration::from_secs(60)).is_some());
        assert!(r.st.auto_summary_pending() && r.saved().is_empty());
        use crate::handover_progress::Phase;
        let card = r.st.rollover_card(r.st.tabs.get(id).unwrap(), OLD).unwrap();
        assert_eq!(card.current, Phase::Summary);
        assert!(card.done.is_empty() && card.waiting.is_some());
        // The identity never settles: at the end of the hold it is saved and named.
        assert_eq!(r.st.take_auto_handover(now + Duration::from_secs(90)), None);
        assert!(!r.st.auto_summary_pending());
        let saved = r.saved();
        assert_eq!(saved.len(), 1);
        assert!(r.notice().contains("could not be verified") && r.notice().contains(&saved[0].display().to_string()));
        assert_eq!(r.st.auto_lands_later(id), None);
        assert!(r.tab().auto.ask);
        let reason = r.notice();
        let card = r.tab().handover_card.as_ref().unwrap();
        assert_eq!(card.done.iter().map(|(phase, _)| *phase).collect::<Vec<_>>(), [Phase::Summary, Phase::Save]);
        assert_eq!(card.current, Phase::Fresh);
        assert_eq!(card.failure.as_deref(), Some(reason.as_str()));

        // The tab closed (here: moved on) with the session unchanged: saved and named, too.
        r.tab().apply_live_identity(Some(OLD));
        r.tab().resume_id = Some("another".into());
        r.st.finished_auto_summary(id, session.clone(), "## Goal\n\nSecond.", stamp);
        assert_eq!(r.st.take_auto_handover(now), None);
        assert_eq!(r.saved().len(), 2);
        assert!(r.notice().contains("went on to another session"));
        assert_eq!(r.st.auto_lands_later(id), None);

        // Only an actual change drops it, and counts.
        append(&file);
        r.st.finished_auto_summary(id, session, "## Goal\n\nStale.", stamp);
        assert_eq!(r.st.take_auto_handover(now), None);
        assert_eq!(r.saved().len(), 2, "a stale summary is not kept");
        assert_eq!(r.st.auto_lands_later(id), Some(crate::auto_handover::WENT_ON));
    }

    #[test]
    fn a_clear_the_gate_withheld_before_its_enter_stops_the_handover_naming_the_saved_file() {
        let now = Instant::now();
        let (mut r, file) = Real::auto("auto-guard-tripped", now);
        r.st.keep_summary(r.id, OLD, &file, "## Goal\n\nA good summary.");
        let crate::source::Source::Real(roots) = &r.st.source else { unreachable!() };
        let roots = roots.clone();
        let job = r.tab().in_place.as_mut().unwrap();
        job.save_auto(&roots).unwrap();
        job.stage = Stage::Follow;
        let saved = job.saved.clone();
        r.chat().error = Some("Cancel the queued or pending send before running a command.");
        assert!(!r.st.in_place_tick(now), "another command's refusal is not about /clear: it waits");
        assert!(r.tab().in_place.is_some());
        assert!(crate::auto_handover::covers(&file, crate::auto_handover::stamp(&file).unwrap()));
        r.chat().clear_withheld = Some(super::super::submission::WITHHELD_CHANGED);
        assert!(r.st.in_place_tick(now));
        assert!(r.tab().in_place.is_none() && r.chat().clear_withheld.is_none());
        // Tried again with the same summary: nobody is asked, and the outdated file goes.
        assert_eq!(r.st.auto_lands_later(r.id), Some(crate::auto_handover::WENT_ON));
        assert!(!r.tab().auto.ask && !saved.exists());
    }

    fn note(file: &std::path::Path, record: &str) {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new().append(true).open(file).unwrap();
        writeln!(f, "{record}").unwrap();
    }

    #[test]
    fn an_automatic_in_place_start_that_fails_its_recheck_keeps_the_paid_summary() {
        let now = Instant::now();
        let (mut r, file) = Real::auto("auto-start-fails", now);
        r.tab().in_place = None;
        let session = session_of(&mut r, &file);
        let sampled = crate::auto_handover::stamp(&file).unwrap();
        let id = r.id;
        let names = ("Old".to_owned(), "Old · continued".to_owned());
        // Claude Code wrote bookkeeping since the summary, which still covers the session. The
        // identity recheck at the start fails (here: the tab's program is not running).
        note(&file, r#"{"type":"last-prompt","lastPrompt":"x"}"#);
        note(&file, r#"{"type":"cost-state","costUSD":1}"#);
        r.st.auto_in_place_or_keep(id, &session, names.clone(), "## Goal\n\nKept.", (0, sampled));
        assert!(r.tab().in_place.is_none());
        let saved = r.saved();
        assert_eq!(saved.len(), 1, "saved, not lost");
        let notice = r.notice();
        assert!(notice.contains("could not continue in that tab"), "{notice}");
        assert!(notice.contains(&saved[0].display().to_string()));
        assert!(r.tab().auto.ask);
        // A conversation record since the summary: not kept.
        let stale = crate::auto_handover::stamp(&file).unwrap();
        append(&file);
        r.st.auto_in_place_or_keep(id, &session, names, "## Goal\n\nStale.", (0, stale));
        assert_eq!(r.saved().len(), 1);
        assert_eq!(r.st.auto_lands_later(id), Some(crate::auto_handover::WENT_ON));
    }

    #[test]
    fn bookkeeping_written_while_idle_does_not_resample_an_automatic_handover() {
        let now = Instant::now();
        let (mut r, file) = Real::auto("auto-bookkeeping", now);
        note(&file, r#"{"type":"last-prompt","lastPrompt":"x"}"#);
        note(&file, r#"{"type":"system","subtype":"away_summary","content":"While you were away"}"#);
        gate_refuses(&mut r);
        assert!(!r.st.in_place_tick(now));
        assert!(r.tab().in_place.as_ref().is_some_and(|job| job.pending_auto.is_some()), "not retried");
        assert!(r.tab().auto.done.is_some());
    }

    #[test]
    fn the_handover_goes_only_into_the_new_session_clear_started_not_one_resumed_meanwhile() {
        let mut r = Real::new("resumed-meanwhile");
        let now = Instant::now();
        // The user went on to an existing conversation (`/resume`) after /clear was entered.
        let other = Real::transcript_at(&r.root, NEW);
        // Even a single local /effort belongs to the user in that conversation.
        let effort = "<command-name>/effort</command-name>\n<command-message>effort</command-message>\n\
                      <command-args>ultracode off</command-args>";
        let record = serde_json::json!({"type":"user","cwd":r.root,"message":{"role":"user","content":effort}});
        std::fs::write(&other, format!("{record}\n")).unwrap();
        let mut job = job(Stage::Follow, now);
        job.from_session = OLD.into();
        r.tab().in_place = Some(job);
        assert!(r.tab().apply_live_identity(Some(NEW)));
        assert!(r.tab().pane.as_ref().unwrap().continued.is_none(), "an existing transcript");
        // Not read yet: it waits rather than sending into it.
        r.tab().pane.as_mut().unwrap().model.loaded = false;
        assert!(!r.st.in_place_tick(now));
        assert_eq!(r.stage(), Some(Stage::Follow));
        assert!(r.st.marks.handed_over_to(OLD).is_none(), "don't link or rename a resumed conversation");
        assert!(r.chat().writes.is_empty());
        // Read: it holds messages, so the handover stops without a word sent into it.
        let pane = r.tab().pane.as_mut().unwrap();
        for _ in 0..400 {
            pane.model.poll();
            pane.model.collect();
            if pane.model.loaded && pane.model.chat.prompt.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(pane.model.loaded && real_prompts(&pane.model).next().is_some());
        assert!(r.st.in_place_tick(now));
        assert!(r.tab().in_place.is_none());
        assert!(r.chat().writes.is_empty() && r.chat().editor.text.is_empty());
        assert!(r.notice().contains("already holds messages"), "{}", r.notice());
    }

    /// A refusal as the gate leaves it: the notice, and its own retry of the check.
    fn gate_refuses(r: &mut Real) {
        let chat = r.chat();
        chat.error = Some(super::super::Reason::Menu.label());
        chat.retry = Some(super::super::submission::Intent::Slash);
    }

    #[test]
    fn a_notice_nothing_clears_does_not_hold_the_clear_or_the_handover_until_the_deadline() {
        // What an earlier handover that stopped leaves in the box (so does a command taken back,
        // or a session check that could not be read): no retry of the gate's ever clears it.
        // Before, the next handover waited on it for 90 seconds and then stopped, saying the
        // prompt had not become idle; after /clear, the session stayed cleared with no handover.
        let mut r = Real::new("stale-notice");
        let now = Instant::now();
        let mut first = job(Stage::Clear, now);
        first.from_session = OLD.into();
        r.tab().in_place = Some(first);
        r.chat().last_output = Some(now - super::super::QUIET);
        r.chat().error = Some(super::super::submission::CLEAR_STOPPED);
        r.st.in_place_tick(now);
        assert_eq!(r.chat().writes.first().map(Vec::as_slice), Some(b"/clear".as_slice()));
        assert_eq!(r.stage(), Some(Stage::Follow));
        assert!(r.chat().error.is_none(), "the command replaced the old notice");

        // The same after /clear: the handover still goes as the new session's first message.
        let mut r = Real::new("stale-notice-after-clear");
        r.tab().apply_live_identity(Some(NEW));
        let mut second = job(Stage::Prompt, now);
        second.from_session = OLD.into();
        r.tab().in_place = Some(second);
        r.chat().last_output = Some(now - super::super::QUIET);
        r.chat().error = Some(super::super::submission::CLEAR_STOPPED);
        r.st.in_place_tick(now);
        assert_eq!(r.stage(), Some(Stage::Sending));
        assert!(String::from_utf8_lossy(&r.chat().writes[0]).contains("## Goal"));

        // A refusal the gate checks again by itself is still waited for, in both steps.
        for stage in [Stage::Clear, Stage::Prompt] {
            let mut r = Real::new("gate-retry");
            if stage == Stage::Prompt {
                r.tab().apply_live_identity(Some(NEW));
            }
            let mut held = job(stage, now);
            held.from_session = OLD.into();
            r.tab().in_place = Some(held);
            r.chat().last_output = Some(now - super::super::QUIET);
            gate_refuses(&mut r);
            assert!(!r.st.in_place_tick(now));
            assert!(r.chat().writes.is_empty() && r.stage() == Some(stage));
        }
    }

    #[test]
    fn a_session_check_that_could_not_be_read_once_is_tried_again_not_left_to_the_deadline() {
        let mut r = Real::new("recheck-once");
        let now = Instant::now();
        let mut first = job(Stage::Clear, now);
        first.from_session = OLD.into();
        r.tab().in_place = Some(first);
        r.chat().last_output = Some(now - super::super::QUIET);
        // The gate's recheck right before writing does not see the session (its records were
        // being written): it refuses with a notice that has no retry of its own.
        r.tab().session = None;
        assert!(!r.st.in_place_tick(now));
        assert!(r.chat().writes.is_empty() && r.chat().error.is_some());
        assert_eq!(r.stage(), Some(Stage::Clear));
        // Not tried every tick, but a second later it is read: /clear goes, not never.
        r.tab().session = Some(OLD.into());
        assert!(!r.st.in_place_tick(now + Duration::from_millis(250)));
        assert!(r.chat().writes.is_empty());
        r.st.in_place_tick(now + FOLLOW_POLL);
        assert_eq!(r.chat().writes.first().map(Vec::as_slice), Some(b"/clear".as_slice()));
        assert_eq!(r.stage(), Some(Stage::Follow));

        // A check that never passes stops at the deadline, saying so (not that the prompt was busy).
        let mut r = Real::new("recheck-never");
        let mut first = job(Stage::Clear, now);
        first.from_session = OLD.into();
        r.tab().in_place = Some(first);
        r.chat().last_output = Some(now - super::super::QUIET);
        r.tab().session = None;
        assert!(!r.st.in_place_tick(now));
        assert!(r.st.in_place_tick(now + crate::handover_in_place::CLEAR_WAIT));
        assert!(r.chat().writes.is_empty() && r.tab().in_place.is_none());
        assert!(r.notice().contains("could not be verified"), "{}", r.notice());
    }

    #[test]
    fn a_window_that_takes_no_writes_holds_the_handover_without_using_up_its_deadline() {
        use crate::handover_in_place::{CLEAR_WAIT, PROMPT_WAIT};
        // Minimized (or a dialog over it) when the handover is ready: nothing is typed, and the
        // wait for the prompt does not run out meanwhile.
        let mut r = Real::new("held-clear");
        let now = Instant::now();
        let mut first = job(Stage::Clear, now);
        first.from_session = OLD.into();
        r.tab().in_place = Some(first);
        assert!(!r.st.in_place_tick_in(now, false));
        let back = now + CLEAR_WAIT * 40;
        assert!(!r.st.in_place_tick_in(back, false), "an hour later it still waits");
        assert!(r.chat().writes.is_empty() && r.stage() == Some(Stage::Clear));
        r.chat().last_output = Some(back - super::super::QUIET);
        r.st.in_place_tick_in(back, true);
        assert_eq!(r.chat().writes.first().map(Vec::as_slice), Some(b"/clear".as_slice()), "back: it goes on");
        assert_eq!(r.stage(), Some(Stage::Follow));

        // The clock goes on from where it stopped: ten seconds were used before the window was
        // minimized, so the step has the rest of its ninety once the window is back, no more.
        let mut r = Real::new("held-clock");
        let mut first = job(Stage::Clear, now);
        first.from_session = OLD.into();
        r.tab().in_place = Some(first);
        gate_refuses(&mut r);
        let used = Duration::from_secs(10);
        assert!(!r.st.in_place_tick_in(now + used, false));
        assert!(!r.st.in_place_tick_in(back, true), "back, and the gate still refuses: it waits");
        assert_eq!(r.tab().in_place.as_ref().unwrap().since, back - used);
        assert!(!r.st.in_place_tick_in(back + CLEAR_WAIT - used - Duration::from_millis(1), true));
        assert!(r.st.in_place_tick_in(back + CLEAR_WAIT - used, true), "its own deadline still ends it");
        assert!(r.tab().in_place.is_none() && r.chat().writes.is_empty());

        // After /clear the same, and also while the tab shows its terminal (the user switched it
        // off Chat, through which every write goes): the session is cleared, so the handover must
        // still go once Chat is back, not stop at a deadline. (A tab merely behind another is no
        // reason to wait: `a_handover_runs_to_the_end_in_a_tab_behind_and_the_tab_in_front_stays`.)
        for terminal in [false, true] {
            let mut r = Real::new("held-prompt");
            r.tab().apply_live_identity(Some(NEW));
            let mut second = job(Stage::Prompt, now);
            second.from_session = OLD.into();
            r.tab().in_place = Some(second);
            r.chat().enabled = !terminal;
            assert!(!r.st.in_place_tick_in(now, terminal));
            let back = now + PROMPT_WAIT * 60;
            r.st.in_place_tick_in(back, terminal);
            assert!(r.chat().writes.is_empty() && r.stage() == Some(Stage::Prompt), "terminal: {terminal}");
            r.chat().enabled = true;
            r.chat().last_output = Some(back - super::super::QUIET);
            r.st.in_place_tick_in(back, true);
            assert_eq!(r.stage(), Some(Stage::Sending), "terminal: {terminal}");
            assert!(String::from_utf8_lossy(&r.chat().writes[0]).contains("## Goal"));
        }

        // Before /clear, a tab showing its terminal still stops at the deadline (the session is
        // untouched), and the notice says that, not that the prompt was busy.
        let mut r = Real::new("terminal-clear");
        let mut first = job(Stage::Clear, now);
        first.from_session = OLD.into();
        r.tab().in_place = Some(first);
        r.chat().enabled = false;
        assert!(!r.st.in_place_tick(now));
        assert!(r.st.in_place_tick(now + CLEAR_WAIT));
        assert!(r.chat().writes.is_empty() && r.tab().in_place.is_none());
        assert!(r.notice().contains("showed its terminal"), "{}", r.notice());

        // An ended program is never held: the job stops at once, whatever the window does.
        let (mut r, _file) = Real::auto("held-ended", now);
        r.chat().demo = false;
        assert!(r.st.in_place_tick_in(now, false));
        assert!(r.tab().in_place.is_none());
        assert!(r.notice().contains("program ended"), "{}", r.notice());
    }

    #[test]
    fn only_the_gates_own_enter_ends_the_handover_as_handed_over() {
        // The handover waits in the gate (queued behind text on the CLI input, say); the user
        // cancels that send and empties the box. Before, the empty box alone read as "sent":
        // the old session was marked handed over (and deleted, when that was asked for) with no
        // handover in the new one.
        let mut r = Real::new("not-entered");
        let now = Instant::now();
        r.tab().apply_live_identity(Some(NEW));
        let mut sending = job(Stage::Sending, now);
        sending.from_session = OLD.into();
        sending.delete_original = true;
        r.tab().in_place = Some(sending);
        assert!(r.chat().editor.text.is_empty() && !r.chat().locked());
        // Nothing is on its way any more: it stops now, saying so (not a minute later, saying
        // that Claude Code did not show the handover).
        assert!(r.st.in_place_tick(now), "an empty box is not a handover");
        assert!(r.tab().in_place.is_none() && r.tab().cli_rename.is_none());
        assert_eq!(r.st.marks.handed_over_to(OLD), None, "never marked handed over");
        assert!(r.notice().contains("send was cancelled"), "{}", r.notice());
        let stopped = r.st.progress_card(r.st.tabs.get(r.id).unwrap()).unwrap();
        assert_eq!(stopped.current, crate::handover_progress::Phase::Send);
        assert_eq!(stopped.failure.as_deref(), Some(r.notice().as_str()));
        assert!(r.st.marks.completed_handover(NEW).is_none());

        // A handover still queued when its job stops leaves the queue and stays in the box: it
        // must not go by itself after the notice said nothing else was sent.
        let mut r = Real::new("unqueued");
        r.tab().apply_live_identity(Some(NEW));
        let mut queued = job(Stage::Sending, now);
        queued.from_session = OLD.into();
        let prompt = queued.prompt.clone();
        r.tab().in_place = Some(queued);
        r.chat().editor.set(prompt.clone());
        let generation = r.tab().pane.as_ref().unwrap().model.chat.generation;
        r.chat().queue_draft(generation);
        assert!(r.chat().locked());
        assert!(!r.st.in_place_tick(now), "queued: it waits");
        assert!(r.st.in_place_tick(now + PROMPT_WAIT));
        assert!(r.tab().in_place.is_none());
        assert!(!r.chat().locked(), "no longer queued");
        assert_eq!(r.chat().editor.text, prompt, "the text stays for the user");
        assert!(r.chat().writes.is_empty());
    }

    #[test]
    fn a_handover_with_windows_line_breaks_is_sent_not_refused_after_clear() {
        // CRLF passes the prompt's own validation but not the gate's paste: before, /clear ran
        // and the handover was then refused ("unsupported control characters") until the
        // deadline, the session left cleared.
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        st.apply_scan(crate::demo::scan(&st.config));
        let session = st.sessions[0].clone();
        let new = NewTab { label: "t".into(), color: [0; 3], session: Some(session.id.clone()), account: None };
        let tab = st.tabs.open(new, Term::empty((8, 4)));
        st.tabs.get_mut(tab).unwrap().resume_id = Some(session.id.clone());
        let names = ("Old".to_owned(), "Old".to_owned());
        let text = "## Goal\r\n\r\nKeep going.\rNext line.\r\n";
        st.continue_in_place(tab, &session, names, text, (PathBuf::from("C:/handover/a-1.md"), 0)).unwrap();
        let prompt = st.tabs.get(tab).unwrap().in_place.as_ref().unwrap().prompt.clone();
        assert_eq!(prompt, "## Goal\n\nKeep going.\nNext line.\n");
        assert!(super::super::submission::send_bytes(&[], &prompt).is_some(), "the gate takes it");
        assert_eq!(
            super::super::submission::send_bytes(&[], text).unwrap(),
            format!("\x1b[200~{text}\x1b[201~").as_bytes(),
            "the gate also takes the original bytes"
        );

        // Through the gate: sent as the first message, and done.
        let mut r = Real::new("crlf");
        let now = Instant::now();
        r.tab().apply_live_identity(Some(NEW));
        let mut job = job(Stage::Prompt, now);
        (job.from_session, job.prompt) = (OLD.into(), prompt);
        r.tab().in_place = Some(job);
        r.chat().last_output = Some(now - super::super::QUIET);
        r.st.in_place_tick(now);
        assert_eq!(r.stage(), Some(Stage::Sending));
        r.settle(now);
        assert!(r.chat().writes.iter().any(|w| w == b"\r"), "{:?}", r.chat().error);
        assert!(r.st.in_place_tick(now));
        assert!(r.tab().in_place.is_none() && r.tab().cli_rename.is_some(), "handed over");
    }

    #[test]
    fn the_automatic_yes_waits_out_a_window_that_takes_no_writes_and_gives_up_only_with_one_that_does() {
        // The window is minimized while Claude Code asks: no key goes, but the two minutes do
        // not run out meanwhile, and the Yes still goes when the window is back.
        let (mut r, settled) = prepared_read("read-held", &handover_path());
        set_pending_read(&mut r, &handover_path());
        let long = settled + READ_WAIT * 30;
        assert!(!r.st.handover_reads_tick(settled, false));
        assert!(!r.st.handover_reads_tick(long, false), "an hour later, still no key");
        assert!(r.chat().handover_read.is_some(), "and still armed");
        assert!(r.chat().writes.is_empty());
        assert!(r.st.handover_reads_tick(long + Duration::from_secs(1), true));
        assert_eq!(r.chat().writes, [b"\r".to_vec()]);

        // With a window that does take writes, a prompt that never matches ends the wait.
        let (mut r, settled) = prepared_read("read-gave-up", &handover_path());
        assert!(!r.st.handover_reads_tick(settled + READ_WAIT + Duration::from_secs(1), true));
        assert!(r.chat().handover_read.is_none() && r.chat().writes.is_empty());
    }

    #[test]
    fn an_automatic_handovers_read_is_answered_past_a_dialog_left_open_and_nothing_else_is() {
        use crate::view::chat::question::screens::recorded::recorded;
        for (automatic, unattended) in [(true, true), (true, false), (false, false)] {
            let (mut r, settled) = prepared_read("read-dialog", &handover_path());
            set_pending_read(&mut r, &handover_path());
            let read = r.chat().handover_read.as_mut().unwrap();
            // As the handover's last step left it.
            (read.automatic, read.unattended) = (automatic, unattended);
            // Another file's prompt gets no key, whoever is there.
            r.tab().term.screen = recorded(&read_outside().replace("h.md)", "g.md)"));
            assert!(!r.st.handover_reads_tick(settled, false) && r.chat().writes.is_empty());
            r.tab().term.screen = recorded(&read_outside());
            assert!(!r.st.handover_reads_tick(settled, false), "a dialog just opened holds it");
            let later = settled + UNATTENDED;
            assert_eq!(r.st.handover_reads_tick(later, false), automatic);
            assert_eq!(r.chat().writes, if automatic { vec![b"\r".to_vec()] } else { vec![] });
        }
    }

    /// The highlight is moved to Yes first: the Enter that follows is let through as well.
    #[test]
    fn an_unattended_read_whose_highlight_has_to_move_gets_its_enter_too() {
        let (mut r, settled) = prepared_read("read-dialog-moves", &handover_path());
        set_pending_read(&mut r, &handover_path());
        r.chat().handover_read.as_mut().unwrap().automatic = true;
        r.tab().term.screen = yes_no_prompt(' ', '❯');
        assert!(r.st.handover_reads_tick_in(settled, false, true));
        let moved = r.chat().writes.len();
        assert!(moved > 0 && !r.chat().writes.contains(&b"\r".to_vec()), "{:?}", r.chat().writes);
        r.tab().term.screen = yes_no_prompt('❯', ' ');
        r.chat().output(settled, true, false);
        let now = settled + super::super::QUIET;
        r.st.release_automatic(now, false, false);
        r.st.progress_chat_tabs(now, false);
        assert_eq!(r.chat().writes.len(), moved, "a new dialog holds the Enter");
        r.st.progress_chat_tabs_with_reader(now, false, true, true, true);
        assert_eq!(r.chat().writes[moved..], [b"\r".to_vec()]);
    }

    /// Text appended as it is: a record Claude Code is in the middle of writing has no line end.
    fn write_raw(file: &std::path::Path, text: &str) {
        use std::io::Write as _;
        std::fs::OpenOptions::new().append(true).open(file).unwrap().write_all(text.as_bytes()).unwrap();
    }

    const OTHER: &str = "cccccccc-0000-4000-8000-000000000003";

    impl Real {
        /// A second tab like the first, running `session`, behind it.
        fn second(&mut self, session: &str) -> u64 {
            let file = Self::transcript_at(&self.root, session);
            let mut pane = self.st.new_session_pane(crate::view::model::Source::File(file), self.root.clone());
            (pane.chat.demo, pane.chat.demo_progress, pane.chat.enabled) = (true, true, true);
            let mut term = Term::empty((80, 12));
            term.feed("\x1b[?2004h❯ ".as_bytes());
            let tab = NewTab { label: "u".into(), color: [0; 3], session: None, account: None };
            let id = self.st.tabs.open(tab, term);
            let tab = self.st.tabs.get_mut(id).unwrap();
            tab.pane = Some(pane);
            assert!(tab.apply_live_identity(Some(session)));
            self.st.tabs.active = Some(self.id);
            id
        }
    }

    #[test]
    fn a_handover_held_after_clear_says_so_until_its_tab_is_back() {
        use crate::handover_in_place::{HELD_TITLE, Held, PROMPT_WAIT};
        // The session is cleared and the window takes no writes (minimized, a dialog left open),
        // or the user switched the tab to its terminal: the handover waits without a deadline,
        // so it has to say so, and what lets it go on. A tab behind another is no such reason
        // (owner, 2026-12-03), so the notice does not ask for the tab to be shown unless only
        // that helps.
        for terminal in [false, true] {
            let mut r = Real::new("held-notice");
            let now = Instant::now();
            r.tab().apply_live_identity(Some(NEW));
            let mut job = job(Stage::Prompt, now);
            job.from_session = OLD.into();
            r.tab().in_place = Some(job);
            r.chat().enabled = !terminal;
            assert!(!r.st.in_place_tick_in(now, terminal));
            assert!(!r.st.in_place_tick_in(now + HELD_NOTE - Duration::from_millis(1), terminal));
            assert!(r.tab().handover_waiting().is_none() && r.st.info.is_none(), "a moment is not said");
            assert!(r.st.in_place_tick_in(now + HELD_NOTE, terminal), "held for longer: the notice goes up");
            let bar = r.st.info.as_ref().unwrap();
            assert_eq!(bar.title(), HELD_TITLE);
            let notice = r.notice();
            let why = if terminal { Held::Terminal } else { Held::Window };
            assert!(notice.contains("was cleared") && notice.contains(why.remedy()), "{notice}");
            if terminal {
                assert!(notice.contains("Show its tab in the Chat view"), "{notice}");
            } else {
                assert!(!notice.contains("Show its tab") && notice.contains("no dialog or menu"), "{notice}");
            }
            assert!(notice.contains("old-1.md"), "it names the saved file: {notice}");
            assert_eq!(r.tab().handover_waiting(), Some(why.tip()), "and the tab is marked");
            assert!(r.tab().in_place.as_ref().unwrap().seen.alert, "the tray says it once, too");
            assert_eq!(r.tab().in_place.as_ref().unwrap().seen.noted, Some(why), "with the same reason");
            // Said once; an hour later it still waits, with the notice up and nothing typed.
            let back = now + PROMPT_WAIT * 60;
            assert!(!r.st.in_place_tick_in(back, terminal));
            assert!(r.chat().writes.is_empty() && r.stage() == Some(Stage::Prompt));
            assert!(r.st.info.is_some());
            // Let go: the handover goes, and the notice and the mark go with it.
            r.chat().enabled = true;
            r.chat().last_output = Some(back - super::super::QUIET);
            assert!(r.st.in_place_tick_in(back, true));
            assert_eq!(r.stage(), Some(Stage::Sending), "terminal: {terminal}");
            assert!(r.st.info.is_none() && r.tab().handover_waiting().is_none());
        }

        // Before /clear nothing is lost by waiting, and nothing is said.
        let mut r = Real::new("held-notice-clear");
        let now = Instant::now();
        let mut first = job(Stage::Clear, now);
        first.from_session = OLD.into();
        r.tab().in_place = Some(first);
        assert!(!r.st.in_place_tick_in(now, false));
        assert!(!r.st.in_place_tick_in(now + HELD_NOTE * 100, false));
        assert!(r.st.info.is_none() && r.tab().handover_waiting().is_none());

        // The notice of a job that ends while held (its tab's program ended) gives way to the
        // reason it stopped, and a notice of somebody else's is never taken down.
        let (mut r, _file) = Real::auto("held-notice-ended", now);
        r.tab().in_place.as_mut().unwrap().stage = Stage::Follow;
        assert!(!r.st.in_place_tick_in(now, false));
        assert!(r.st.in_place_tick_in(now + HELD_NOTE, false));
        r.chat().demo = false;
        assert!(r.st.in_place_tick_in(now + HELD_NOTE, false));
        assert!(r.tab().in_place.is_none());
        assert!(r.notice().contains("program ended"), "{}", r.notice());
        assert!(!r.st.in_place_tick_in(now + HELD_NOTE, true));
        assert!(r.notice().contains("program ended"), "still there: {}", r.notice());
    }

    #[test]
    fn handovers_in_two_tabs_run_side_by_side_and_none_takes_the_front_from_the_tab_in_use() {
        // Starting: neither takes the front from the tab the user is in (owner, 2026-12-03: a
        // handover moved the user from the tab they were working in), and neither waits for the
        // other (review C3, 2026-12-03: a job held without limit no longer holds every other tab).
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        st.apply_scan(crate::demo::scan(&st.config));
        let sessions = [st.sessions[0].clone(), st.sessions[1].clone()];
        let tabs = sessions.clone().map(|session| {
            let new = NewTab { label: "t".into(), color: [0; 3], session: Some(session.id.clone()), account: None };
            let tab = st.tabs.open(new, Term::empty((8, 4)));
            st.tabs.get_mut(tab).unwrap().resume_id = Some(session.id);
            tab
        });
        let names = || ("Old".to_owned(), "Old".to_owned());
        let saved = || (PathBuf::from("C:/handover/a-1.md"), 0);
        st.show_tab(crate::tabs::SESSIONS);
        let front = st.tabs.active;
        st.continue_in_place(tabs[0], &sessions[0], names(), "## Goal", saved()).unwrap();
        assert_eq!(st.tabs.active, front, "the tab in use stays in front");
        assert!(st.toasts.find(|t| t.contains("Continuing in its tab")).is_some());
        st.continue_in_place(tabs[1], &sessions[1], names(), "## Goal", saved()).unwrap();
        assert_eq!(st.tabs.active, front, "and stays there for the second");
        assert!(st.toasts.find(|t| t.contains("follows in its own tab")).is_none(), "nothing waits");

        // One job is past /clear and held by its gate; the other goes on in its own tab all the
        // same, behind the one in front, and writes only there.
        let mut r = Real::new("side-by-side");
        let now = Instant::now();
        r.tab().apply_live_identity(Some(NEW));
        let mut first = job(Stage::Prompt, now);
        first.from_session = OLD.into();
        r.tab().in_place = Some(first);
        gate_refuses(&mut r);
        let (a, b) = (r.id, r.second(OTHER));
        let mut next = job(Stage::Clear, now);
        next.from_session = OTHER.into();
        r.st.tabs.get_mut(b).unwrap().in_place = Some(next);
        r.st.tabs.get_mut(b).unwrap().pane.as_mut().unwrap().chat.last_output = Some(now - super::super::QUIET);
        catch_up(&mut r.st, b);
        r.chat().writes.clear();
        r.st.in_place_tick(now);
        assert_eq!(r.st.tabs.active, Some(a), "the front stays");
        assert_eq!(r.stage(), Some(Stage::Prompt), "the first still waits on its gate");
        assert!(r.chat().writes.is_empty(), "nothing typed in the first job's tab for the second");
        let tab = r.st.tabs.get(b).unwrap();
        assert_eq!(tab.in_place.as_ref().map(|job| job.stage), Some(Stage::Follow), "the second's /clear went");
        assert_eq!(tab.pane.as_ref().unwrap().chat.writes.first().map(Vec::as_slice), Some(b"/clear".as_slice()));
    }

    #[test]
    fn closing_the_tab_or_the_window_says_what_becomes_of_a_handover_continuing_there() {
        let mut r = Real::new("close-note");
        let now = Instant::now();
        assert!(r.st.in_place_close_notes(None).is_empty());
        assert_eq!(r.st.handover_close_note(), None);
        // Before /clear: nothing was cleared, the file stays.
        let mut first = job(Stage::Clear, now);
        first.from_session = OLD.into();
        r.tab().in_place = Some(first);
        let note = r.st.handover_close_note().unwrap();
        assert!(note.contains("has not started") && note.contains("old-1.md"), "{note}");
        // After /clear: the session is cleared and the handover not in it.
        r.tab().in_place.as_mut().unwrap().stage = Stage::Prompt;
        let id = r.id;
        let note = r.st.in_place_close_notes(Some(id)).join(" ");
        assert!(note.contains("was cleared") && note.contains("has not been sent"), "{note}");
        assert!(note.contains("old-1.md") && note.contains("Handovers list"), "{note}");
        assert!(r.st.in_place_close_notes(Some(id + 1)).is_empty(), "another tab's close says nothing of it");
        assert!(!r.st.ask_quit(), "the window asks first");
        let Some(crate::dialogs::Dialog::Confirm { text, .. }) = &r.st.dialog else { panic!("a confirmation") };
        assert!(text.contains("was cleared") && text.contains("old-1.md"), "{text}");
        // An automatic summary still in memory is lost with the window: said, too.
        let (r, _file) = Real::auto("close-note-auto", now);
        let note = r.st.handover_close_note().unwrap();
        assert!(note.contains("keep the summary"), "{note}");
    }

    #[test]
    fn a_failed_enter_of_the_handover_waits_for_press_enter_and_never_sends_it_twice() {
        // The paste went and its Enter could not be written: the handover is on Claude Code's
        // input. Before, the job went back a step with the box emptied, the user's Press Enter
        // was not counted as the job's own, and the handover was then pasted and sent again.
        // One line goes with its Enter in the same call; several lines wait for the input to
        // show them first.
        for prompt in [
            "## Goal: one line",
            "## Goal

Continue.",
        ] {
            a_failed_enter(prompt);
        }
    }

    fn a_failed_enter(prompt: &str) {
        let mut r = Real::new("enter-failed");
        let now = Instant::now();
        r.tab().apply_live_identity(Some(NEW));
        let mut job = job(Stage::Prompt, now);
        (job.from_session, job.prompt) = (OLD.into(), prompt.into());
        r.tab().in_place = Some(job);
        r.chat().last_output = Some(now - super::super::QUIET);
        r.chat().fail_enter_once = true;
        r.st.in_place_tick(now);
        r.settle(now);
        assert!(!r.st.in_place_tick(now));
        let pastes =
            |r: &mut Real| r.chat().writes.iter().filter(|w| String::from_utf8_lossy(w).contains("## Goal")).count();
        assert_eq!(pastes(&mut r), 1);
        assert_eq!(r.stage(), Some(Stage::Sending), "the job stays with the text on the input");
        assert!(r.chat().enter_only() && r.chat().error.is_some(), "the box offers Press Enter");
        assert_eq!(r.chat().editor.text, prompt, "and keeps the text");
        // However long the user takes: no second paste, and no deadline while they are asked.
        let mut later = now;
        for seconds in [1, 30, 600] {
            later = now + Duration::from_secs(seconds);
            r.settle(later);
            assert!(!r.st.in_place_tick(later));
        }
        assert_eq!(pastes(&mut r), 1);
        assert!(r.tab().in_place.is_some());
        // Press Enter: that Enter is the job's own, so the handover is done, sent once.
        let enters = |r: &mut Real| r.chat().writes.iter().filter(|w| *w == b"\r").count();
        let before = enters(&mut r);
        if !prompt.contains('\n') {
            // Claude Code's input shows the pasted line (the fixture's echo is its transcript).
            r.tab().term = Term::empty((80, 12));
            r.tab().term.feed(format!("\x1b[?2004h\u{276f} {prompt}").as_bytes());
        }
        AppState::retry_enter(r.tab(), later);
        assert_eq!(enters(&mut r), before + 1, "{prompt:?}: {:?}", r.chat().error);
        assert!(r.st.in_place_tick(later));
        let notice = r.notice();
        assert!(r.tab().in_place.is_none() && r.tab().cli_rename.is_some(), "handed over: {prompt:?} {notice}");
        assert_eq!(r.st.marks.handed_over_to(OLD), Some(NEW));
        r.settle(later);
        r.st.in_place_tick(later);
        assert_eq!(pastes(&mut r), 1, "never pasted again");
    }

    #[test]
    fn a_record_still_being_written_holds_an_automatic_handover_instead_of_dropping_its_summary() {
        // In the job's own step, before /clear.
        let now = Instant::now();
        let (mut r, file) = Real::auto("auto-unsettled", now);
        let id = r.id;
        write_raw(&file, r#"{"type":"last-prompt""#);
        assert!(!r.st.in_place_tick(now));
        assert!(!r.st.in_place_tick(now + Duration::from_secs(1)));
        assert!(r.tab().in_place.as_ref().is_some_and(|job| job.pending_auto.is_some()), "kept, not retried");
        assert!(r.chat().writes.is_empty() && r.saved().is_empty());
        assert_eq!(r.st.auto_lands_later(id), None);
        write_raw(&file, ",\"lastPrompt\":\"x\"}\n");
        // Complete, and bookkeeping only: the step goes on (it saves right before /clear; this
        // fixture's gate then refuses the command itself, as in the tests above).
        r.st.in_place_tick(now + Duration::from_secs(2));
        assert_eq!(r.saved().len(), 1, "complete: it goes on");
        assert!(r.tab().in_place.as_ref().is_some_and(|job| job.pending_auto.is_none()));
        assert_eq!(r.st.auto_lands_later(id), None);

        // When the summary has just finished.
        let (mut r, file) = Real::auto("making-unsettled", now);
        r.tab().in_place = None;
        let session = session_of(&mut r, &file);
        let stamp = crate::auto_handover::stamp(&file).unwrap();
        r.tab().apply_live_identity(None);
        r.st.finished_auto_summary(id, session, "## Goal\n\nHeld summary.", stamp);
        assert!(r.st.take_auto_handover(now - Duration::from_secs(12)).is_some());
        r.tab().apply_live_identity(Some(OLD));
        write_raw(&file, r#"{"type":"last-prompt""#);
        assert_eq!(r.st.take_auto_handover(now), None);
        assert_eq!(r.st.auto_lands_later(id), Some(crate::auto_handover::WENT_ON), "tried again, not asked about");
        assert!(!r.tab().auto.ask && r.saved().is_empty());
        // The next try: nothing is written while the record is not complete, and then the
        // summary from before goes on, paid for once.
        let session = session_of(&mut r, &file);
        write_raw(&file, "}\n");
        r.st.try_landing(id, &session, Some("## Goal\n\nHeld summary."));
        write_raw(&file, r#"{"type":"last-prompt""#);
        r.st.take_auto_handover(now);
        r.st.try_landing(id, &session, None);
        r.st.take_auto_handover(now);
        assert!(r.stage().is_none() && r.saved().is_empty() && !r.tab().auto.ask, "{}", r.notice());
        write_raw(&file, "}\n");
        r.st.try_landing(id, &session, None);
        r.st.take_auto_handover(now);
        assert!(r.stage() == Some(Stage::Clear) || r.saved().len() == 1, "{}", r.notice());
    }

    #[test]
    fn a_tab_closed_while_its_handover_is_made_keeps_what_was_paid_for() {
        let now = Instant::now();
        let (mut r, file) = Real::auto("making-closed", now);
        let id = r.id;
        let crate::source::Source::Real(roots) = &r.st.source else { panic!() };
        std::fs::create_dir_all(roots.config_file().parent().unwrap()).unwrap();
        r.tab().in_place = None;
        let session = session_of(&mut r, &file);
        r.st.try_landing(id, &session, Some("## Goal\n\nThe kept summary."));
        r.st.tabs.list.clear();
        assert_eq!(r.st.take_auto_handover(now), None);
        let saved = r.saved();
        assert_eq!(saved.len(), 1, "{}", r.notice());
        assert!(std::fs::read_to_string(&saved[0]).unwrap().contains("The kept summary."));
        assert!(r.notice().contains("the tab was closed"), "{}", r.notice());
        let crate::source::Source::Real(roots) = &r.st.source else { panic!() };
        let log = roots.config_file().parent().unwrap().join("handover-starts.log");
        assert!(std::fs::read_to_string(log).unwrap().contains("why=the tab was closed"));
    }

    #[test]
    fn a_clear_stage_timeout_names_what_this_job_met_not_a_notice_left_in_the_box() {
        use crate::handover_in_place::CLEAR_WAIT;
        // A notice from the user's own command says the session changed; the handover is held up
        // by their draft. The reason is the draft, not a session that "could not be verified".
        let mut r = Real::new("stale-notice-reason");
        let now = Instant::now();
        let mut first = job(Stage::Clear, now);
        first.from_session = OLD.into();
        r.tab().in_place = Some(first);
        r.chat().error = Some(AppState::SLASH_SESSION_CHANGED);
        r.chat().editor.set("my own draft".into());
        assert!(!r.st.in_place_tick(now));
        assert!(r.st.in_place_tick(now + CLEAR_WAIT));
        assert!(r.chat().writes.is_empty() && r.tab().in_place.is_none());
        let notice = r.notice();
        assert!(notice.contains("held a draft") && !notice.contains("could not be verified"), "{notice}");
        assert_eq!(r.chat().editor.text, "my own draft");
    }

    #[test]
    fn a_cli_menu_holds_the_clear_until_it_is_closed() {
        let mut r = Real::new("menu");
        let now = Instant::now();
        let mut first = job(Stage::Clear, now);
        first.from_session = OLD.into();
        r.tab().in_place = Some(first);
        gate_refuses(&mut r);
        assert!(!r.st.in_place_tick(now));
        assert_eq!(r.stage(), Some(Stage::Clear), "waits for the gate's own retry");
        assert!(r.chat().writes.is_empty());
    }

    #[test]
    fn a_tab_in_claude_codes_full_screen_view_stops_at_once() {
        let mut st = super::super::tests::demo();
        let id = st.tabs.shown().unwrap().id;
        let start = Instant::now();
        let tab = st.tabs.get_mut(id).unwrap();
        tab.resume_id = Some("old".into());
        tab.in_place = Some(job(Stage::Clear, start));
        tab.pane.as_mut().unwrap().chat.error = Some(super::super::submission::FULLSCREEN);
        assert!(st.in_place_tick(start), "no waiting for the deadline");
        assert!(st.tabs.get(id).unwrap().in_place.is_none());
        assert!(st.tabs.get(id).unwrap().pane.as_ref().unwrap().chat.writes.is_empty());
    }

    #[test]
    fn chat_for_the_handover_tab_only_leaves_the_saved_default_and_the_front_alone() {
        let mut st = super::super::tests::demo();
        let id = st.tabs.shown().unwrap().id;
        st.win_file.chat_default = false;
        st.tabs.get_mut(id).unwrap().pane.as_mut().unwrap().chat.enabled = false;
        st.show_tab(crate::tabs::SESSIONS);
        let front = st.tabs.active;
        st.ready_in_place_tab(id);
        assert!(st.tabs.get(id).unwrap().pane.as_ref().unwrap().chat.enabled, "Chat on in the tab behind");
        assert_eq!(st.tabs.active, front, "which stays behind");
        assert!(!st.win_file.chat_default, "new tabs still open as the user chose");
        assert!(!st.set_tab_chat(id, true), "already in Chat");
    }

    /// A tab behind a page of the window (the Sessions list here) is written to as the tab in
    /// front would be: its `/clear` goes, and the page stays in front (owner, 2026-12-03).
    #[test]
    fn a_tab_behind_the_sessions_page_gets_its_clear_and_stays_behind() {
        let mut r = Real::new("behind-sessions");
        let now = Instant::now();
        let mut first = job(Stage::Clear, now);
        first.from_session = OLD.into();
        r.tab().in_place = Some(first);
        r.st.show_tab(crate::tabs::SESSIONS);
        let front = r.st.tabs.active;
        assert_ne!(front, Some(r.id));
        catch_up(&mut r.st, r.id);
        r.chat().last_output = Some(now - super::super::QUIET);
        r.st.in_place_tick(now);
        assert_eq!(r.st.tabs.active, front, "the page stays in front");
        assert_eq!(r.stage(), Some(Stage::Follow));
        assert_eq!(r.chat().writes.first().map(Vec::as_slice), Some(b"/clear".as_slice()));
    }

    /// Every write goes through Chat: a tab that shows its terminal gets nothing typed.
    #[test]
    fn nothing_is_typed_while_the_tab_shows_its_terminal() {
        let mut st = super::super::tests::demo();
        let id = st.tabs.shown().unwrap().id;
        let start = Instant::now();
        let tab = st.tabs.get_mut(id).unwrap();
        tab.resume_id = Some("old".into());
        tab.in_place = Some(job(Stage::Clear, start));
        tab.pane.as_mut().unwrap().chat.enabled = false;
        assert!(!st.in_place_tick(start));
        let tab = st.tabs.get(id).unwrap();
        assert_eq!(tab.in_place.as_ref().map(|j| j.stage), Some(Stage::Clear));
        assert!(tab.pane.as_ref().unwrap().chat.writes.is_empty());
    }

    /// The records of tab `id` read as they are on disk, as the chat tick reads a tab behind
    /// with a handover (`has_chat_work`).
    fn catch_up(st: &mut AppState, id: u64) {
        let pane = st.tabs.get_mut(id).unwrap().pane.as_mut().unwrap();
        for _ in 0..400 {
            pane.model.poll();
            pane.model.collect();
            if super::super::goal::current_sample(pane) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the records were never read");
    }

    /// The owner's report (2026-12-03): a handover moved the user from the tab they were working
    /// in. It now runs from `/clear` to its first message's Enter in a tab behind, through the
    /// same gate, and the tab in front stays in front.
    #[test]
    fn a_handover_runs_to_the_end_in_a_tab_behind_and_the_tab_in_front_stays() {
        let mut r = Real::new("behind");
        let now = Instant::now();
        let other = r.second(OTHER);
        r.st.tabs.active = Some(other);
        // The tab behind showed its terminal: the start turns Chat on there, and only there.
        r.chat().enabled = false;
        let mut first = job(Stage::Clear, now);
        first.from_session = OLD.into();
        first.cwd = r.root.clone();
        r.tab().in_place = Some(first);
        r.st.ready_in_place_tab(r.id);
        assert_eq!(r.st.tabs.active, Some(other), "nothing moves the user");
        assert!(r.chat().enabled && !r.st.win_file.chat_default);
        assert!(AppState::has_chat_work(r.st.tabs.get(r.id).unwrap()), "the tab behind is read and driven");

        // Its records are read before `/clear`: nothing sent after the handover was made is missed.
        r.chat().last_output = Some(now - super::super::QUIET);
        assert!(!super::super::goal::current_sample(r.tab().pane.as_ref().unwrap()), "never read yet");
        assert!(!r.st.in_place_tick(now));
        assert!(r.chat().writes.is_empty(), "not before the records are read");
        catch_up(&mut r.st, r.id);

        // 1. `/clear`, typed and entered in the tab behind.
        r.st.in_place_tick(now);
        let error = r.chat().error;
        assert_eq!(r.chat().writes.first().map(Vec::as_slice), Some(b"/clear".as_slice()), "{error:?}");
        assert_eq!(r.stage(), Some(Stage::Follow));
        r.settle(now);
        assert!(r.chat().writes.iter().any(|w| w == b"\r"), "entered");

        // 2. The tab follows the new session.
        assert!(r.tab().apply_live_identity(Some(NEW)));
        let (child, parent) = r.tab().pane.as_mut().unwrap().continued.take().unwrap();
        r.st.marks.set_parent(&child, &parent);
        r.st.in_place_tick(now);
        assert_eq!(r.stage(), Some(Stage::Prompt));

        // 3. The handover as the new session's first message, pasted and entered by the gate
        // through the chat tick's own pass over the tabs behind.
        r.chat().writes.clear();
        r.chat().last_output = Some(now - super::super::QUIET);
        r.st.in_place_tick(now);
        assert_eq!(r.stage(), Some(Stage::Sending));
        assert!(String::from_utf8_lossy(&r.chat().writes[0]).contains("## Goal"));
        r.chat().last_output = Some(now - super::super::QUIET);
        r.st.progress_chat_tabs(now, true);
        let error = r.chat().error;
        assert!(r.chat().writes.iter().any(|w| w == b"\r"), "{error:?}");
        assert!(r.st.in_place_tick(now));
        assert!(r.tab().in_place.is_none(), "done");
        assert_eq!(r.st.marks.handed_over_to(OLD), Some(NEW));
        let pastes = r.chat().writes.iter().filter(|w| String::from_utf8_lossy(w).contains("## Goal")).count();
        assert_eq!(pastes, 1, "sent once");
        assert_eq!(r.st.tabs.active, Some(other), "and the user is where they were");
        assert!(r.st.toasts.find(|t| t.contains("\"Old\" continues from the summary in its tab")).is_some());
        let shown = r.st.tabs.get(other).unwrap().pane.as_ref().unwrap();
        assert!(shown.chat.writes.is_empty(), "nothing typed in the tab in front");
    }

    /// The handover's Enter could not be written in a tab behind: only its box offers Press
    /// Enter, so here, and only here, the notice asks for the tab to be shown.
    #[test]
    fn a_failed_enter_in_a_tab_behind_asks_for_press_enter_there() {
        use crate::handover_in_place::Held;
        let prompt = "## Goal: one line";
        let mut r = Real::new("enter-behind");
        let now = Instant::now();
        r.tab().apply_live_identity(Some(NEW));
        let mut job = job(Stage::Prompt, now);
        (job.from_session, job.prompt) = (OLD.into(), prompt.into());
        r.tab().in_place = Some(job);
        let (a, b) = (r.id, r.second(OTHER));
        r.st.tabs.active = Some(b);
        r.chat().last_output = Some(now - super::super::QUIET);
        r.chat().fail_enter_once = true;
        r.st.in_place_tick(now);
        r.settle(now);
        assert!(r.chat().enter_only(), "the box offers Press Enter");
        assert!(!r.st.in_place_tick(now));
        assert!(r.st.in_place_tick(now + HELD_NOTE), "the notice goes up");
        let notice = r.notice();
        assert!(notice.contains(Held::Enter.remedy()) && notice.contains("Press Enter"), "{notice}");
        assert_eq!(r.tab().handover_waiting(), Some(Held::Enter.tip()));
        assert_eq!(r.st.tabs.active, Some(b), "said, not done: the tab stays behind");
        // The user shows the tab: its box offers Press Enter, and the notice goes.
        r.st.tabs.active = Some(a);
        assert!(r.st.in_place_tick(now + HELD_NOTE));
        assert!(r.st.info.is_none() && r.tab().handover_waiting().is_none());
        r.tab().term = Term::empty((80, 12));
        r.tab().term.feed(format!("\x1b[?2004h\u{276f} {prompt}").as_bytes());
        AppState::retry_enter(r.tab(), now + HELD_NOTE);
        assert!(r.st.in_place_tick(now + HELD_NOTE));
        assert!(r.tab().in_place.is_none());
        assert_eq!(r.st.marks.handed_over_to(OLD), Some(NEW));
        let pastes = r.chat().writes.iter().filter(|w| String::from_utf8_lossy(w).contains("## Goal")).count();
        assert_eq!(pastes, 1, "never pasted again");
    }

    /// The skill was typed in this tab's drawer, then the user went to another tab, and came
    /// back while the job ran: the keyboard leaves the drawer, so the gate goes on rather than
    /// the job stopping (review of 3d0bbf0f). After `/clear`, a click into the drawer holds the
    /// job without running its clock out, and the notice says what lets it go on.
    #[test]
    fn coming_back_to_a_running_handovers_tab_takes_the_keyboard_out_of_its_drawer() {
        use crate::handover_in_place::{Held, PROMPT_WAIT};
        let mut r = Real::new("drawer-back");
        let now = Instant::now();
        let other = r.second(OTHER);
        r.chat().drawer_focus = true;
        r.st.tabs.active = Some(other);
        let mut first = job(Stage::Clear, now);
        first.from_session = OLD.into();
        first.cwd = r.root.clone();
        r.tab().in_place = Some(first);
        r.st.ready_in_place_tab(r.id);
        assert!(r.chat().drawer_has_keyboard(), "a tab behind keeps its drawer as the user left it");
        catch_up(&mut r.st, r.id);
        r.st.in_place_tick(now);
        let id = r.id;
        r.st.tabs.active = Some(id);
        r.chat().last_output = Some(now - super::super::QUIET);
        r.st.in_place_tick(now);
        assert!(!r.chat().drawer_has_keyboard(), "back in front: the keyboard leaves the drawer");
        assert_eq!(r.chat().writes.first().map(Vec::as_slice), Some(b"/clear".as_slice()));
        assert_eq!(r.stage(), Some(Stage::Follow));
        r.settle(now);
        assert!(r.chat().writes.iter().any(|w| w == b"\r"), "entered");

        // After /clear the user clicks into the drawer of the tab in front: held, not stopped.
        let mut r = Real::new("drawer-after-clear");
        r.tab().apply_live_identity(Some(NEW));
        let mut second = job(Stage::Prompt, now);
        second.from_session = OLD.into();
        r.tab().in_place = Some(second);
        r.st.ready_in_place_tab(r.id);
        r.chat().drawer_focus = true;
        assert!(!r.st.in_place_tick(now));
        let late = now + PROMPT_WAIT * 3;
        assert!(r.st.in_place_tick(late), "the notice goes up");
        assert_eq!(r.stage(), Some(Stage::Prompt), "no deadline ran out");
        assert!(r.notice().contains(Held::Drawer.remedy()), "{}", r.notice());
        assert!(r.chat().writes.is_empty());
        r.chat().drawer_focus = false;
        r.chat().last_output = Some(late - super::super::QUIET);
        assert!(r.st.in_place_tick(late));
        assert_eq!(r.stage(), Some(Stage::Sending));
        assert!(r.st.info.is_none());
    }

    /// A tab behind that cannot get its `/clear` says why at the deadline, since the user cannot
    /// see it: a subagent's conversation left open, records never read, a draft in its box. The
    /// notice names the session, not "here".
    #[test]
    fn a_tab_behind_that_cannot_clear_says_why_at_the_deadline() {
        use crate::handover_in_place::CLEAR_WAIT;
        for case in ["agent", "records", "draft"] {
            let mut r = Real::new(case);
            let now = Instant::now();
            let other = r.second(OTHER);
            r.st.tabs.active = Some(other);
            let mut first = job(Stage::Clear, now);
            first.from_session = OLD.into();
            r.tab().in_place = Some(first);
            r.st.ready_in_place_tab(r.id);
            r.chat().last_output = Some(now - super::super::QUIET);
            match case {
                "agent" => {
                    catch_up(&mut r.st, r.id);
                    r.tab().pane.as_mut().unwrap().model.agent = Some("helper".into());
                }
                "records" => {}
                _ => {
                    catch_up(&mut r.st, r.id);
                    r.chat().editor.set("A draft of mine".into());
                }
            }
            assert!(!r.st.in_place_tick(now), "{case}");
            assert!(r.st.in_place_tick(now + CLEAR_WAIT), "{case}");
            assert!(r.tab().in_place.is_none() && r.chat().writes.is_empty(), "{case}: uncleared");
            let want = match case {
                "agent" => "a subagent's conversation stayed open",
                "records" => "latest records could not be read",
                _ => "held a draft",
            };
            assert!(r.notice().contains(want), "{case}: {}", r.notice());
            let title = r.st.info.as_ref().unwrap().title().to_owned();
            assert_eq!(title, "The handover of \"Old\" did not continue in its tab", "{case}");
        }
    }

    /// The window took no writes, then the user switched the tab to its terminal, then back: the
    /// bar names the reason that holds the job now, and the tray says each reason once.
    #[test]
    fn a_held_notice_follows_a_change_of_reason_and_the_tray_says_each_once() {
        use crate::handover_in_place::Held;
        let mut r = Real::new("held-change");
        let now = Instant::now();
        r.tab().apply_live_identity(Some(NEW));
        let mut job = job(Stage::Prompt, now);
        job.from_session = OLD.into();
        r.tab().in_place = Some(job);
        let seen = |r: &mut Real| {
            (r.tab().in_place.as_ref().unwrap().seen.noted, r.tab().in_place.as_ref().unwrap().seen.alert)
        };
        let at = now + HELD_NOTE;
        assert!(!r.st.in_place_tick_in(now, false));
        assert!(r.st.in_place_tick_in(at, false));
        assert!(r.notice().contains(Held::Window.remedy()), "{}", r.notice());
        assert_eq!(seen(&mut r), (Some(Held::Window), true));
        r.tab().in_place.as_mut().unwrap().seen.alert = false; // The tray took it.
        r.chat().enabled = false;
        assert!(r.st.in_place_tick_in(at, true), "a new reason: its own text at once");
        assert!(r.notice().contains(Held::Terminal.remedy()), "{}", r.notice());
        assert_eq!(r.tab().handover_waiting(), Some(Held::Terminal.tip()));
        assert_eq!(seen(&mut r), (Some(Held::Terminal), true));
        r.tab().in_place.as_mut().unwrap().seen.alert = false;
        r.chat().enabled = true;
        assert!(r.st.in_place_tick_in(at, false));
        assert!(r.notice().contains(Held::Window.remedy()), "{}", r.notice());
        assert_eq!(seen(&mut r), (Some(Held::Window), false), "the tray said this one already");
        assert!(!r.st.in_place_tick_in(at, false), "said once");
    }

    /// The watcher's settings for an automatic rollover with a recorded consent.
    fn automatic(st: &mut AppState) {
        st.config.compact.auto = claude_switch_core::compact::AutoHandover::Automatic;
        st.config.compact.model = "fake/model".into();
        st.config.compact.consents.insert("fake".into());
    }

    /// Review C1: an automatic rollover in a tab behind would have paid for its summary and then
    /// waited at `/clear` for a draft only that tab shows. It waits before the summary instead,
    /// says so once (naming the session, since the tab is behind) and on the tab's mark, and goes
    /// on once the box is empty.
    #[test]
    fn an_automatic_rollover_waits_for_a_draft_in_its_tab_before_paying_for_a_summary() {
        let mut r = Real::new("auto-draft-first");
        list_old(&mut r);
        let other = r.second(OTHER);
        r.st.tabs.active = Some(other);
        r.tab().account = Some("main".into());
        automatic(&mut r.st);
        r.chat().editor.set("half a thought".into());
        r.st.auto_handover_due(r.id, OLD, 96, true);
        assert!(r.tab().auto.done.is_none() && !r.tab().auto.ask, "nothing started, nothing given up");
        let (status, why) = r.tab().auto.waiting_status(Some(OLD)).expect("the tab's mark says it waits");
        assert!(status.contains("waiting") && why.contains("draft"), "{why}");
        let notice = r.notice();
        assert!(notice.contains("waits in its tab") && notice.contains("draft"), "{notice}");
        r.st.info = None;
        r.st.auto_handover_due(r.id, OLD, 96, true);
        assert!(r.st.info.is_none(), "said once per reason");
        // A subagent's conversation open in the tab is another reason, said too.
        r.chat().editor.set(String::new());
        r.tab().pane.as_mut().unwrap().model.agent = Some(Default::default());
        r.st.auto_handover_due(r.id, OLD, 96, true);
        assert!(r.notice().contains("subagent"), "{}", r.notice());
        // Nothing holds it any more: it goes on, and the mark goes.
        r.tab().pane.as_mut().unwrap().model.agent = None;
        r.st.info = None;
        r.st.auto_handover_due(r.id, OLD, 96, true);
        assert!(r.tab().auto.waiting_status(Some(OLD)).is_none());
        assert!(r.st.info.is_none());
    }

    /// Review C1: an automatic handover that stopped before `/clear` only for a draft in its tab
    /// behind does not turn the tab to asking first for good: it is watched again, says so, and
    /// the next waits for the box before it is paid for. In the tab in front it asks, as before.
    #[test]
    fn an_automatic_handover_stopped_by_a_draft_in_a_tab_behind_is_tried_again_not_asked() {
        use crate::handover_in_place::CLEAR_WAIT;
        for front in [false, true] {
            let now = Instant::now();
            let (mut r, _) = Real::auto(&format!("auto-draft-behind-{front}"), now);
            let other = r.second(OTHER);
            r.st.tabs.active = Some(if front { r.id } else { other });
            catch_up(&mut r.st, r.id);
            r.chat().editor.set("half a thought".into());
            assert!(r.st.in_place_tick(now + CLEAR_WAIT));
            assert!(r.tab().in_place.is_none());
            assert!(r.chat().writes.is_empty(), "no /clear under the draft");
            let auto = &r.tab().auto;
            if front {
                assert!(auto.ask, "the tab in front asks first, as before");
                continue;
            }
            assert!(!auto.ask && auto.done.is_none(), "watched again, automatically");
            let (_, why) = auto.waiting_status(Some(OLD)).expect("the mark names it");
            assert!(why.contains("draft"), "{why}");
            let notice = r.notice();
            assert!(notice.contains("by itself again") && notice.contains("draft"), "{notice}");
        }
    }

    /// Review C1: stopped only because the tab behind showed its terminal, the next automatic
    /// handover waits until the tab shows Chat again (a tab merely in the terminal view does not).
    #[test]
    fn a_tab_that_stopped_a_handover_with_its_terminal_view_is_waited_for_until_it_shows_chat() {
        use crate::handover_in_place::CLEAR_WAIT;
        let now = Instant::now();
        let (mut r, _) = Real::auto("auto-terminal-behind", now);
        list_old(&mut r);
        let other = r.second(OTHER);
        r.st.tabs.active = Some(other);
        r.tab().account = Some("main".into());
        automatic(&mut r.st);
        assert!(r.st.in_place_blocker(r.id, OLD).is_none());
        r.chat().enabled = false;
        assert!(r.st.in_place_blocker(r.id, OLD).is_none(), "the handover turns Chat on itself");
        assert!(r.st.in_place_tick(now + CLEAR_WAIT));
        assert!(!r.tab().auto.ask);
        assert!(r.st.in_place_blocker(r.id, OLD).is_some_and(|why| why.contains("terminal")));
        r.st.info = None;
        r.st.auto_handover_due(r.id, OLD, 96, true);
        assert!(r.tab().auto.done.is_none(), "nothing paid for while it shows its terminal");
        r.chat().enabled = true;
        r.st.auto_handover_due(r.id, OLD, 96, true);
        assert!(r.tab().auto.waiting_status(Some(OLD)).is_none(), "it goes on");
        assert!(r.st.in_place_blocker(r.id, OLD).is_none());
    }

    /// Review C5: with a stopped handover's offer in the box and another handover started in the
    /// tab meanwhile, the user's Send of the offer finishes the offer, never counts for the other.
    #[test]
    fn sending_an_offer_while_another_handover_waits_in_the_tab_finishes_the_offer_only() {
        let mut r = Real::new("offer-beside-job");
        let now = Instant::now();
        cleared(&mut r, Stage::Follow, now);
        r.st.in_place_tick(now + FOLLOW_WAIT);
        assert!(r.st.in_place_tick(now + FOLLOW_WAIT * 2));
        assert!(r.tab().apply_live_identity(Some(NEW)));
        r.st.in_place_tick(now + FOLLOW_WAIT * 2);
        assert_eq!(r.chat().editor.text, "## Goal\n\nContinue.");
        let mut other = job(Stage::Clear, now);
        other.from_session = NEW.into();
        other.prompt = "## Goal\n\nAnother.".into();
        r.tab().in_place = Some(other);
        user_sends(&mut r, now);
        assert!(r.tab().handover_offer.as_ref().is_some_and(|offer| offer.entered), "the offer's own Send");
        assert!(r.tab().in_place.as_ref().is_some_and(|job| !job.seen.entered), "never the other job's");
    }

    /// Review C2: a second handover of a session whose handover is still continuing in its tab
    /// is refused, whichever way it comes, with the reason.
    #[test]
    fn a_second_handover_of_a_session_continuing_in_its_tab_is_refused() {
        let mut r = Real::new("second-handover");
        let now = Instant::now();
        cleared(&mut r, Stage::Clear, now);
        assert!(r.st.handover_continuing(OLD).is_some_and(|why| why.contains("already continuing")));
        assert!(r.st.handover_continuing(OTHER).is_none());
        let other = r.second(OTHER);
        let mut session = crate::demo::scan(&r.st.config).sessions[0].clone();
        session.id = OLD.into();
        r.tab().in_place = None;
        let saved = (PathBuf::from("C:/handover/old-2.md"), 0);
        let names = ("Old".to_owned(), "Old".to_owned());
        cleared(&mut r, Stage::Clear, now);
        let refused = r.st.continue_in_place(other, &session, names, "## Goal", saved).unwrap_err();
        assert!(refused.contains("already continuing"), "{refused}");
        assert!(r.st.tabs.get(other).unwrap().in_place.is_none());
        // The dialog does not open for it either, and says why.
        r.st.ask_compact_for(session, None, false);
        assert!(r.st.dialog.is_none());
        assert!(r.notice().contains("already continuing"), "{}", r.notice());
    }

    /// Review of C3: two jobs held at once share one bar. Once the one it speaks of goes on, it
    /// speaks of the other, still held; once none is held, it goes.
    #[test]
    fn the_held_bar_always_speaks_of_a_job_that_is_still_held() {
        use crate::handover_in_place::HELD_TITLE;
        let mut r = Real::new("two-held");
        let now = Instant::now();
        r.tab().apply_live_identity(Some(NEW));
        let b = r.second(OTHER);
        for (id, name) in [(r.id, "Alpha"), (b, "Bravo")] {
            let mut job = job(Stage::Prompt, now);
            job.from_name = name.into();
            let tab = r.st.tabs.get_mut(id).unwrap();
            tab.in_place = Some(job);
            tab.pane.as_mut().unwrap().chat.enabled = false;
        }
        r.st.in_place_tick(now);
        assert!(r.st.in_place_tick(now + HELD_NOTE));
        assert!(r.notice().contains("Bravo"), "{}", r.notice());
        // Bravo's handover is over: the bar speaks of Alpha's, which still waits.
        r.st.tabs.get_mut(b).unwrap().in_place = None;
        assert!(r.st.in_place_tick(now + HELD_NOTE));
        assert_eq!(r.st.info.as_ref().map(|bar| bar.title()), Some(HELD_TITLE));
        assert!(r.notice().contains("Alpha"), "{}", r.notice());
        assert!(!r.st.in_place_tick(now + HELD_NOTE), "said once");
        // Alpha's too: the bar goes.
        r.tab().in_place = None;
        r.st.in_place_tick(now + HELD_NOTE);
        assert!(r.st.info.as_ref().is_none_or(|bar| bar.title() != HELD_TITLE));
    }

    /// Review of C1: the summary of a rollover that stopped only for a draft in its tab behind is
    /// kept, and the next try continues with it while the session has not moved past it; only a
    /// session that changed since gets a new (paid) summary.
    #[test]
    fn a_rollover_stopped_by_a_draft_behind_goes_on_later_with_the_summary_it_paid_for() {
        use crate::handover_in_place::CLEAR_WAIT;
        for changed in [false, true] {
            let now = Instant::now();
            let (mut r, file) = Real::auto(&format!("kept-summary-{changed}"), now);
            list_old(&mut r);
            let other = r.second(OTHER);
            r.st.tabs.active = Some(other);
            r.tab().account = Some("main".into());
            automatic(&mut r.st);
            catch_up(&mut r.st, r.id);
            r.chat().editor.set("half a thought".into());
            assert!(r.st.in_place_tick(now + CLEAR_WAIT));
            let saved = r.saved();
            assert_eq!(saved.len(), 1, "the paid summary is saved");
            assert!(r.notice().contains("with this handover"), "{}", r.notice());
            assert!(r.tab().auto.kept.is_some());
            r.chat().editor.set(String::new());
            if changed {
                append(&file);
            }
            r.st.source = Source::Demo; // The tab's identity is checked as in the demo.
            r.st.auto_handover_due(r.id, OLD, 96, true);
            let job = r.tab().in_place.as_ref();
            if changed {
                assert!(job.is_none(), "a new summary is made instead (none in the demo)");
                assert!(r.tab().auto.kept.is_none());
                continue;
            }
            let job = job.expect("it continues with the kept summary");
            assert_eq!(job.saved, saved[0]);
            assert!(job.pending_auto.is_none() && job.auto_basis.is_some(), "checked as a saved automatic one");
            assert!(job.reused);
            assert!(r.st.toasts.find(|t| t.contains("nothing paid again")).is_some());
            // Review round 2, H3: the session moves on before its `/clear`. The kept summary is
            // dropped and the tab sampled again, as for a summary not yet saved: never asked
            // about with the dialog from then on.
            append(&file);
            r.st.in_place_tick(Instant::now());
            assert!(r.tab().in_place.is_none(), "{}", r.notice());
            assert!(r.chat().writes.is_empty(), "never /clear");
            let auto = &r.tab().auto;
            assert!(!auto.ask && auto.done.is_none() && auto.kept.is_none(), "watched again, automatically");
            assert_eq!(r.st.auto_lands_later(r.id), Some(crate::auto_handover::WENT_ON));
        }
    }

    /// Review round 2, H1: a handover asked for while an automatic summary of its session is
    /// being made. While the session is as the automatic one saw it, the request is refused (that
    /// one goes on). Once it moved past it (the skill that asked wrote to the transcript), the
    /// automatic one would be dropped when it finishes: it gives way, and the request goes on.
    #[test]
    fn a_handover_asked_for_goes_before_an_automatic_one_the_session_moved_past() {
        let now = Instant::now();
        let (mut r, file) = Real::auto("auto-gives-way", now);
        r.tab().in_place = None;
        let session = session_of(&mut r, &file);
        let sampled = crate::auto_handover::stamp(&file).unwrap();
        let id = r.id;
        r.st.making_auto_summary(id, session.clone(), sampled);
        let why = r.st.handover_continuing(OLD).expect("refused while the automatic one covers it");
        assert!(why.contains("automatic handover"), "{why}");
        r.st.auto_give_way(OLD);
        assert!(r.st.auto_summary_pending(), "a request refused takes nothing away");
        // The skill's call is in the transcript now.
        append(&file);
        assert!(r.st.handover_continuing(OLD).is_none());
        r.st.auto_give_way(OLD);
        assert!(!r.st.auto_summary_pending(), "the automatic one is dropped");
        let card = r.tab().handover_card.as_ref().expect("its card says why");
        assert!(card.failure.as_deref().is_some_and(|f| f.contains("a handover was asked for")), "{card:?}");
        assert!(r.tab().auto.done.is_none() && !r.tab().auto.ask, "the tab is watched again");
        // The asked-for one continues in the tab.
        r.st.source = Source::Demo; // The tab's identity is checked as in the demo.
        let names = ("Old".to_owned(), "Old".to_owned());
        let saved = (PathBuf::from("C:/handover/old-2.md"), 0);
        r.st.continue_in_place(
            id,
            &session,
            names,
            "## Goal

Asked for.",
            saved,
        )
        .unwrap();
        assert!(r.tab().in_place.is_some());
    }

    /// Review of C2: a stopped handover's first message waiting in a box blocks a second
    /// handover of its session, saying which tab holds it; once the box is cleared it does not.
    /// And its Send, after the session was handed over elsewhere, leaves that continuation alone.
    #[test]
    fn an_offer_waiting_in_a_box_blocks_a_second_handover_and_never_overwrites_one() {
        let mut r = Real::new("offer-blocks");
        let now = Instant::now();
        cleared(&mut r, Stage::Follow, now);
        r.st.in_place_tick(now + FOLLOW_WAIT);
        assert!(r.st.in_place_tick(now + FOLLOW_WAIT * 2));
        assert!(r.tab().apply_live_identity(Some(NEW)));
        r.st.in_place_tick(now + FOLLOW_WAIT * 2);
        assert_eq!(r.chat().editor.text, "## Goal\n\nContinue.");
        let why = r.st.handover_continuing(OLD).expect("refused while the offer waits");
        assert!(why.contains("message box of the tab") && why.contains("clear the box"), "{why}");
        // Handed over elsewhere meanwhile (another tab, another window): its Send is a message.
        r.st.marks.set_handed_over_to(OLD, OTHER);
        user_sends(&mut r, now);
        r.st.in_place_tick(now);
        assert_eq!(r.st.marks.handed_over_to(OLD), Some(OTHER), "not overwritten");
        assert!(r.st.marks.parent(NEW).is_none());
        assert!(r.notice().contains("handed over elsewhere"), "{}", r.notice());
        assert!(r.st.handover_continuing(OLD).is_none(), "the offer is over");

        // Cleared from the box: the refusal ends with it.
        let mut r = Real::new("offer-cleared");
        cleared(&mut r, Stage::Follow, now);
        r.st.in_place_tick(now + FOLLOW_WAIT);
        r.st.in_place_tick(now + FOLLOW_WAIT * 2);
        assert!(r.tab().apply_live_identity(Some(NEW)));
        r.st.in_place_tick(now + FOLLOW_WAIT * 2);
        assert!(r.st.handover_continuing(OLD).is_some());
        r.chat().editor.set(String::new());
        r.st.in_place_tick(now + FOLLOW_WAIT * 2);
        assert!(r.st.handover_continuing(OLD).is_none());
    }

    #[test]
    fn compact_in_place_types_compact_completes_on_boundary_without_session_change_and_rearms_watcher() {
        use claude_switch_core::compact::ContinueIn;
        use std::io::Write;

        let mut r = Real::new("compact-in-place");
        let now = Instant::now();
        let file = crate::view::handover_transcript(&r.root, &r.root, OLD);
        // Seed an earlier compact_boundary before the command is typed so we verify only a
        // subsequent boundary completes this compaction.
        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
            writeln!(
                f,
                r#"{{"type":"system","subtype":"compact_boundary","compactMetadata":{{"trigger":"manual","preTokens":100000,"postTokens":20000}}}}"#
            )
            .unwrap();
            writeln!(
                f,
                r#"{{"type":"assistant","message":{{"role":"assistant","model":"claude-opus-5-5","stop_reason":"end_turn","usage":{{"input_tokens":260000}}}}}}"#
            )
            .unwrap();
        }
        catch_up(&mut r.st, r.id);
        r.st.config.compact.set_continue_in(ContinueIn::SameSession);
        r.tab().auto.managed = true;
        r.tab().auto.done = Some(OLD.into());
        let session = claude_switch_core::sessions::read_transcript(&file).unwrap();
        r.st.start_compact_in_place(r.id, &session, "automatic, compact in place", true, Some(26)).unwrap();
        assert_eq!(r.stage(), Some(Stage::Clear));
        let card = r.st.progress_card(r.st.tabs.get(r.id).unwrap()).expect("compacting card");
        assert_eq!(card.current, crate::handover_progress::Phase::Compact);
        assert_eq!(card.current.label(), "Compacting");

        // Tick 1: types `/compact` (never `/clear`, no handover note).
        r.chat().last_output = Some(now - super::super::QUIET);
        r.st.in_place_tick(now);
        assert_eq!(r.chat().writes, [b"/compact".to_vec()]);
        assert_eq!(r.stage(), Some(Stage::Follow));

        // Let the gate confirm the echoed `/compact` on the CLI screen and press Enter.
        r.settle(now);
        assert_eq!(r.chat().writes, [b"/compact".to_vec(), b"\r".to_vec()]);
        assert!(r.tab().in_place.as_ref().unwrap().seen.clear_entered);

        // Before a new compact_boundary is written, the earlier one must NOT complete the job.
        assert!(!r.st.in_place_tick(now));
        assert!(r.tab().in_place.is_some());

        // Claude Code finishes compacting and writes a new compact_boundary in the same session.
        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
            writeln!(
                f,
                r#"{{"type":"system","subtype":"compact_boundary","compactMetadata":{{"trigger":"manual","preTokens":260000,"postTokens":22000}}}}"#
            )
            .unwrap();
        }
        catch_up(&mut r.st, r.id);
        assert!(r.st.in_place_tick(now));
        assert_eq!(r.stage(), Some(Stage::Prompt), "automatic compaction advances to sending the continue message");
        assert_eq!(r.tab().auto.done, None, "auto-handover watcher re-armed for the same session");
        assert!(r.tab().auto.regrow.is_some(), "growth guard prevents firing again immediately");
        assert!(r.st.in_place_tick(now), "sends the continue message once");
        assert!(r.tab().in_place.is_none(), "compaction completed");
        let pasted = format!("\x1b[200~{}\x1b[201~", crate::handover_in_place::COMPACT_CONTINUE);
        assert_eq!(r.chat().writes, [b"/compact".to_vec(), b"\r".to_vec(), pasted.into_bytes(), b"\r".to_vec()]);
        // Subsequent ticks never send the continue message a second time.
        assert!(!r.st.in_place_tick(now + Duration::from_secs(5)));
        assert_eq!(r.chat().writes.len(), 4);
        assert_eq!(r.tab().resume_id.as_deref(), Some(OLD), "session ID stayed the same");
        assert!(r.st.marks.handed_over_to(OLD).is_none(), "no successor link recorded");
        assert!(r.st.marks.parent(OLD).is_none(), "no parent link recorded");
        assert!(
            !r.tab().auto.regrown(OLD, 22_000, (1_000_000, 250_000)),
            "does not fire again immediately at post-compaction size"
        );
        assert!(
            r.tab().auto.regrown(OLD, 250_000, (1_000_000, 250_000)),
            "fires again once context grows back to threshold"
        );

        // JSON/stream tabs fall back from SameSession to FreshSession.
        let mut tab = r.st.tabs.list.remove(0);
        assert_eq!(tab.effective_continue_in(ContinueIn::SameSession), ContinueIn::SameSession);
        let link: std::sync::Arc<dyn claude_switch_stream::child::Link + Sync> =
            std::sync::Arc::new(claude_switch_stream::fake::Fake::new());
        tab.stream = Some(crate::stream_tab::StreamTab::new(link, None, None));
        assert_eq!(tab.effective_continue_in(ContinueIn::SameSession), ContinueIn::FreshSession);
        r.st.tabs.list.push(tab);
    }

    #[test]
    fn handover_requested_v4_on_same_session_tab_refuses_without_clearing_or_compacting_reply() {
        use claude_switch_core::compact::ContinueIn;
        let mut r = Real::new("pipe-same-session");
        r.st.config.compact.set_continue_in(ContinueIn::SameSession);
        r.tab().account = Some("main".into());
        r.tab().term.program = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
        let file = crate::view::handover_transcript(&r.root, &r.root, OLD);
        let session = claude_switch_core::sessions::read_transcript(&file).unwrap();
        let saved = r.root.join("handover.md");
        std::fs::write(&saved, "summary").unwrap();
        let req = crate::compact_cli::Loaded {
            session,
            from: "Old".into(),
            name: "New".into(),
            text: "summary".into(),
            file: saved,
            account: "main".into(),
            explicit_account: false,
            agent: None,
            basis: Some(10),
            skill: true,
            marks: None,
        };
        let err = r.st.handover_requested(req).unwrap_err();
        assert!(err.contains("same session"), "refuses with a v4-compatible shown error: {err}");
        assert!(r.tab().in_place.is_none(), "never clears or starts /clear on a SameSession tab");
    }

    #[test]
    fn handover_compact_probe_starts_compacting_for_same_session_and_uses_summary_otherwise() {
        use claude_switch_core::compact::ContinueIn;
        let mut r = Real::new("pipe-probe");
        r.tab().account = Some("main".into());
        r.tab().term.program = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));

        let probe = || crate::compact_cli::CompactProbe {
            id: OLD.into(),
            account: "main".into(),
            explicit_account: false,
            skill: true,
        };
        // FreshSession: probe says UseSummary without starting anything.
        r.st.config.compact.set_continue_in(ContinueIn::FreshSession);
        assert_eq!(r.st.handover_compact_requested(probe()).unwrap(), crate::handover_pipe::Outcome::UseSummary);
        assert!(r.tab().in_place.is_none());

        // SameSession: probe starts /compact directly and returns Compacting (skipping summary writer).
        r.st.config.compact.set_continue_in(ContinueIn::SameSession);
        assert_eq!(r.st.handover_compact_requested(probe()).unwrap(), crate::handover_pipe::Outcome::Compacting);
        let job = r.tab().in_place.as_ref().expect("compact-in-place job started");
        assert!(job.seen.compact_in_place);
    }

    #[test]
    fn destination_change_during_auto_summary_cancels_silently_without_downgrade_and_rearms_for_new_destination() {
        use claude_switch_core::compact::ContinueIn;
        let mut r = Real::new("cancel-during-summary");
        let now = Instant::now();
        let file = crate::view::handover_transcript(&r.root, &r.root, OLD);
        let session = claude_switch_core::sessions::read_transcript(&file).unwrap();
        let stamp = crate::auto_handover::stamp(&file).unwrap();
        r.st.config.compact.set_continue_in(ContinueIn::FreshSession);
        r.tab().auto.managed = true;
        r.tab().auto.done = Some(OLD.into());
        r.st.finished_auto_summary(r.id, session.clone(), "## Goal\n\nContinue.", stamp);
        assert!(r.st.auto_summary_pending());

        // Changing destination cancels the in-flight summary cleanly: no /clear, no downgrade to ask-first.
        r.st.set_tab_continue_in(now, r.id, Some(ContinueIn::SameSession));
        assert!(!r.st.auto_summary_pending(), "in-flight summary dropped");
        assert!(r.tab().in_place.is_none(), "no /clear started");
        assert!(r.chat().writes.is_empty(), "nothing typed");
        assert!(!r.tab().auto.ask, "must not downgrade to ask-first");
        assert_eq!(r.tab().auto.done, None, "watcher re-armed for the next handover");
        let stopped = r.tab().handover_card.as_ref().and_then(|c| c.failure.as_deref()).unwrap_or("");
        assert_eq!(stopped, "Cancelled: you changed where it continues.");

        // Polling finished summaries afterwards is a silent no-op (no auto_failed, no downgrade).
        r.st.take_auto_handover(now);
        assert!(!r.tab().auto.ask);
        assert!(r.tab().in_place.is_none());

        // Next handover uses the new destination (`SameSession`).
        r.st.start_compact_in_place(r.id, &session, "automatic, compact in place", true, Some(40)).unwrap();
        assert!(r.tab().in_place.as_ref().unwrap().seen.compact_in_place);
    }

    #[test]
    fn destination_change_after_clear_typed_before_enter_withdraws_and_never_enters() {
        use claude_switch_core::compact::ContinueIn;
        let mut r = Real::new("cancel-typed-clear");
        let now = Instant::now();
        let file = crate::view::handover_transcript(&r.root, &r.root, OLD);
        let session = claude_switch_core::sessions::read_transcript(&file).unwrap();
        let saved = r.root.join("handover.md");
        std::fs::write(&saved, "## Goal\n\nContinue.").unwrap();
        r.st.config.compact.set_continue_in(ContinueIn::FreshSession);
        r.tab().auto.managed = true;
        r.tab().auto.done = Some(OLD.into());
        // Use a non-demo scripted terminal so echo + Ctrl+U withdrawal runs through the real gate.
        r.tab().term.program = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
        r.chat().demo = false;
        r.chat().scripted = true;
        let rule = "─".repeat(80);
        let idle = format!("\x1b[?2004h\x1b[2J\x1b[H{rule}\r\n❯ \r\n{rule}\x1b[2;3H");
        r.tab().term.feed(idle.as_bytes());
        r.chat().last_output = Some(now - super::super::QUIET);

        r.st.continue_in_place(r.id, &session, ("Old".into(), "New".into()), "## Goal\n\nContinue.", (saved, 1000))
            .unwrap();
        // Tick 1: types `/clear` into the PTY and waits for its echo before Enter.
        r.st.in_place_tick(now);
        assert_eq!(r.chat().writes, [b"/clear".to_vec()]);
        assert_eq!(r.stage(), Some(Stage::Follow));
        assert!(!r.tab().in_place.as_ref().unwrap().seen.clear_entered);

        // Claude Code echoes `/clear` on its input line (not entered yet).
        let echoed = format!("\x1b[2J\x1b[H{rule}\r\n❯ /clear\r\n{rule}\x1b[2;9H");
        r.tab().term.feed(echoed.as_bytes());
        r.chat().output_epoch = r.chat().output_epoch.wrapping_add(1);
        r.chat().last_output = Some(now);

        // User switches destination to SameSession BEFORE Enter is pressed!
        let later = now + super::super::QUIET;
        r.st.set_tab_continue_in(later, r.id, Some(ContinueIn::SameSession));
        assert!(r.tab().in_place.is_none(), "in-place job cancelled");
        assert!(!r.tab().auto.ask, "no downgrade to ask-first");
        assert_eq!(r.tab().auto.done, None, "watcher re-armed");
        let stopped = r.tab().handover_card.as_ref().and_then(|c| c.failure.as_deref()).unwrap_or("");
        assert_eq!(stopped, "Cancelled: you changed where it continues.");

        // Advance the gate: it MUST withdraw `/clear` with Ctrl+U and NEVER write Enter (`\r`).
        AppState::advance_submission(r.tab(), later, true);
        let settled = later + super::super::QUIET;
        AppState::advance_submission(r.tab(), settled, true);
        assert!(
            !r.chat().writes.iter().any(|w| w == b"\r"),
            "Enter must never be sent after destination change: {:?}",
            r.chat().writes
        );
        assert!(
            r.chat().writes.iter().any(|w| w == b"\x15"),
            "typed /clear must be withdrawn with Ctrl+U: {:?}",
            r.chat().writes
        );
    }

    #[test]
    fn retry_stopped_handover_rechecks_destination_for_same_session() {
        use claude_switch_core::compact::ContinueIn;
        let mut r = Real::new("retry-recheck-dest");
        let now = Instant::now();
        let file = crate::view::handover_transcript(&r.root, &r.root, OLD);
        let session = claude_switch_core::sessions::read_transcript(&file).unwrap();
        r.st.sessions.push(session.clone());
        r.st.by_id.insert(OLD.into(), r.st.sessions.len() - 1);
        let saved = r.root.join("handover.md");
        std::fs::write(&saved, "## Goal\n\nContinue.").unwrap();
        r.st.config.compact.set_continue_in(ContinueIn::FreshSession);
        r.st.continue_in_place(r.id, &session, ("Old".into(), "New".into()), "## Goal\n\nContinue.", (saved, 1000))
            .unwrap();
        // Cancel before /clear so a stopped card with `retry` is left on the tab.
        r.st.cancel_handover();
        let since = r.tab().handover_card.as_ref().expect("stopped card").since;
        assert!(r.tab().handover_card.as_ref().unwrap().retry.is_some());

        // Switch to SameSession, then click Try again on the stopped card.
        r.tab().auto.set_continue_in(Some(ContinueIn::SameSession));
        r.st.retry_stopped_handover(since);
        let job = r.tab().in_place.as_ref().expect("retry started compact-in-place");
        assert!(job.seen.compact_in_place, "retry must compact in place, never /clear");
        let _ = now;
    }

    #[test]
    fn cancelling_same_session_compaction_uses_compact_reason() {
        use claude_switch_core::compact::ContinueIn;
        let mut r = Real::new("cancel-compact-reason");
        let file = crate::view::handover_transcript(&r.root, &r.root, OLD);
        let session = claude_switch_core::sessions::read_transcript(&file).unwrap();
        r.st.config.compact.set_continue_in(ContinueIn::SameSession);
        r.st.start_compact_in_place(r.id, &session, "dialog, compact in place", false, None).unwrap();

        r.st.cancel_handover();
        assert!(r.tab().in_place.is_none());
        let failure = r.tab().handover_card.as_ref().and_then(|c| c.failure.as_deref()).unwrap_or("");
        assert!(failure.contains("you cancelled it before /compact"), "{failure}");
        assert!(!failure.contains("/clear"), "{failure}");
    }

    #[test]
    fn destination_change_and_manual_compaction_remove_pending_hook_files_and_reset_told() {
        use claude_switch_core::compact::ContinueIn;
        use claude_switch_core::rollover::Hint;
        let scratch = crate::testing::Scratch::created("cs-hook-cleanup");
        let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        let mut r = Real::new("hook-cleanup");
        r.st.source = crate::source::Source::Real(roots.clone());
        let dir = crate::rollover_hook::state_dir(&roots).unwrap();

        // 1. Per-tab destination change removes pending hook files and resets `told`.
        crate::rollover_hook::leave(&dir, OLD, Hint::Line, "old fresh line").unwrap();
        crate::rollover_hook::leave(&dir, OLD, Hint::Ask, "40 in-place").unwrap();
        r.tab().auto.set_stamp_and_told_for_test(OLD, 200, 2);
        r.st.set_tab_continue_in(Instant::now(), r.id, Some(ContinueIn::SameSession));
        assert!(!crate::rollover_hook::waiting(&dir, OLD, Hint::Line), "old line removed on switch");
        assert!(!crate::rollover_hook::waiting(&dir, OLD, Hint::Ask), "old ask removed on switch");
        assert_eq!(r.tab().auto.told_stage_for_test(), None, "told reset so new destination's line can be written");

        // 2. Manual compaction completing removes any outstanding hook files from before /compact.
        let file = crate::view::handover_transcript(&r.root, &r.root, OLD);
        let session = claude_switch_core::sessions::read_transcript(&file).unwrap();
        r.st.source = crate::source::Source::Demo;
        r.st.start_compact_in_place(r.id, &session, "dialog, compact in place", false, None).unwrap();
        r.st.source = crate::source::Source::Real(roots);
        crate::rollover_hook::leave(&dir, OLD, Hint::Line, "stale pre-compact line").unwrap();
        crate::rollover_hook::leave(&dir, OLD, Hint::Force, "").unwrap();
        r.st.in_place_compacted(r.id, Instant::now());
        assert!(!crate::rollover_hook::waiting(&dir, OLD, Hint::Line), "line removed after manual compact");
        assert!(!crate::rollover_hook::waiting(&dir, OLD, Hint::Force), "force removed after manual compact");
    }

    #[test]
    fn compact_error_matches_only_newest_exact_compact_echo() {
        let rule = "─".repeat(80);
        let feed = |above: &str| {
            let mut term = Term::empty((80, 12));
            let s = format!("\x1b[2J\x1b[H{above}\r\n{rule}\r\n❯ \r\n{rule}");
            term.feed(s.as_bytes());
            super::super::submission::screen::compact_error(&term.screen)
        };
        // Earlier failed /compact above a newer /compact retry: must NOT fail the retry.
        assert_eq!(feed("❯ /compact\r\n  ⎿  Error during compaction: Conversation too long\r\n❯ /compact"), None);
        // Earlier failed /compact above a newer user prompt: must NOT match.
        assert_eq!(feed("❯ /compact\r\n  ⎿  Error during compaction\r\n❯ hello\r\n  hi"), None);
        // Markdown quote `> /compact` with error prose: must NOT match.
        assert_eq!(feed("> /compact\r\n  Error during compaction: Conversation too long"), None);
        // Command prefix `❯ /compact focus` (not exact `❯ /compact`): must NOT match.
        assert_eq!(feed("❯ /compact focus on tests\r\n  ⎿  Error during compaction"), None);
        // Newest exact `❯ /compact` followed by error before the resting prompt: MUST match.
        assert!(feed("❯ /compact\r\n  ⎿  Error during compaction: Conversation too long").is_some());
    }

    #[test]
    fn ask_tab_compact_defaults_to_tab_account_and_sets_compact_in_place() {
        use claude_switch_core::compact::ContinueIn;
        let mut r = Real::new("dialog-tab-account");
        // Add a second account and switch Switch's current account away from the tab's account ("main").
        let other_dir = r.root.join("other-cli");
        std::fs::create_dir_all(&other_dir).unwrap();
        let mut other = r.st.config.accounts[0].clone();
        other.slug = "b".into();
        other.name = "Other".into();
        other.cli_dir = other_dir;
        other.primary = false;
        r.st.config.accounts.push(other);
        r.st.config.current = "b".into();
        r.st.config.compact.set_continue_in(ContinueIn::SameSession);
        let file = crate::view::handover_transcript(&r.root, &r.root, OLD);
        let session = claude_switch_core::sessions::read_transcript(&file).unwrap();
        r.st.sessions.push(session);
        r.st.by_id.insert(OLD.into(), r.st.sessions.len() - 1);
        r.tab().account = Some("main".into());
        r.tab().term.program = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));

        r.st.ask_tab_compact(r.id, None);
        let Some(crate::dialogs::Dialog::Compact(dialog)) = &r.st.dialog else {
            panic!("expected Compact dialog");
        };
        assert_eq!(dialog.account_slug(), Some("main"), "defaults to the tab's own account");
        assert!(dialog.is_compact_in_place(), "recognizes SameSession on the tab's own account");
    }

    #[test]
    fn failed_compact_in_place_uses_compact_wording_and_never_marks_stopped_after_clear() {
        use claude_switch_core::compact::ContinueIn;
        let mut r = Real::new("compact-fail-wording");
        let now = Instant::now();
        r.st.config.compact.set_continue_in(ContinueIn::SameSession);
        let file = crate::view::handover_transcript(&r.root, &r.root, OLD);
        let session = claude_switch_core::sessions::read_transcript(&file).unwrap();
        r.st.start_compact_in_place(r.id, &session, "automatic, compact in place", true, Some(30)).unwrap();

        // Type and enter `/compact`.
        r.chat().last_output = Some(now - super::super::QUIET);
        r.st.in_place_tick(now);
        r.settle(now);
        assert!(r.tab().in_place.as_ref().unwrap().seen.clear_entered);

        // Timeout waiting for compact_boundary: fails with `/compact` wording, never adds to stopped_after_clear.
        let later = now + crate::handover_in_place::COMPACT_WAIT + Duration::from_secs(1);
        assert!(!r.st.in_place_tick(later), "the indicator must stay away for the grace first");
        assert!(r.st.in_place_tick(later + crate::handover_in_place::COMPACT_IDLE_GRACE));
        assert!(r.tab().in_place.is_none());
        let stopped = r.tab().handover_card.as_ref().and_then(|c| c.failure.as_deref()).unwrap_or("");
        assert!(!stopped.contains("/clear"), "must not mention /clear: {stopped}");
        assert!(
            r.st.compact.auto.stopped_after_clear.is_empty(),
            "timed-out /compact must not be recorded in stopped_after_clear"
        );
    }

    #[test]
    fn compact_in_place_fails_fast_on_screen_compaction_error() {
        use claude_switch_core::compact::ContinueIn;
        let mut r = Real::new("compact-screen-error");
        let now = Instant::now();
        r.st.config.compact.set_continue_in(ContinueIn::SameSession);
        let file = crate::view::handover_transcript(&r.root, &r.root, OLD);
        let session = claude_switch_core::sessions::read_transcript(&file).unwrap();
        r.st.start_compact_in_place(r.id, &session, "dialog, compact in place", false, None).unwrap();

        r.chat().last_output = Some(now - super::super::QUIET);
        r.st.in_place_tick(now);
        r.settle(now);
        assert!(r.tab().in_place.as_ref().unwrap().seen.clear_entered);
        assert!(r.chat().job_clear.is_none(), "gate finished tracking /compact");

        // Claude Code prints a compaction error above a clean resting prompt and writes no boundary.
        let rule = "─".repeat(80);
        let screen = format!(
            "\x1b[2J\x1b[H❯ /compact\r\n  ⎿  Error during compaction: Conversation too long\r\n{rule}\r\n❯ \r\n{rule}\x1b[4;3H"
        );
        r.tab().term.feed(screen.as_bytes());
        assert!(r.st.in_place_tick(now), "detects screen error immediately without waiting 5 minutes");
        assert!(r.tab().in_place.is_none());
        let stopped = r.tab().handover_card.as_ref().and_then(|c| c.failure.as_deref()).unwrap_or("");
        assert!(stopped.contains("too long to compact"), "{stopped}");
    }

    #[test]
    fn compact_waits_while_working_up_to_hard_cap_and_late_boundary_rearms_and_cleans_hooks() {
        use claude_switch_core::compact::ContinueIn;
        use claude_switch_core::rollover::Hint;
        use std::io::Write as _;

        let scratch = crate::testing::Scratch::created("cs-compact-working-cap");
        let roots = claude_switch_core::Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        let dir = crate::rollover_hook::state_dir(&roots).unwrap();

        let mut r = Real::new("compact-working-cap");
        let now = Instant::now();
        r.st.config.compact.set_continue_in(ContinueIn::SameSession);
        r.tab().auto.managed = true;
        r.tab().auto.done = Some(OLD.into());
        let file = crate::view::handover_transcript(&r.root, &r.root, OLD);
        let session = claude_switch_core::sessions::read_transcript(&file).unwrap();
        r.st.start_compact_in_place(r.id, &session, "automatic, compact in place", true, Some(60)).unwrap();

        // Type and enter `/compact`.
        r.chat().last_output = Some(now - super::super::QUIET);
        r.st.in_place_tick(now);
        r.settle(now);
        assert!(r.tab().in_place.as_ref().unwrap().seen.clear_entered);

        // Claude Code is visibly working (`esc to interrupt` below input box): keeps waiting past 300s.
        let rule = "─".repeat(80);
        let working = format!("\x1b[2J\x1b[H{rule}\r\n❯ \r\n{rule}\r\n  esc to interrupt\x1b[2;3H");
        r.tab().term.feed(working.as_bytes());
        let past_idle = now + crate::handover_in_place::COMPACT_WAIT + Duration::from_secs(60);
        assert!(!r.st.in_place_tick(past_idle), "must keep waiting past 300s while working");
        assert!(r.tab().in_place.is_some());

        // At the 20-minute hard cap, it times out and records `late_compact`.
        let at_cap = now + crate::handover_in_place::COMPACT_MAX_WAIT;
        assert!(r.st.in_place_tick(at_cap), "times out at 20-minute hard cap");
        assert!(r.tab().in_place.is_none());
        assert!(r.tab().auto.ask, "downgraded to ask-first on timeout");
        assert!(r.tab().auto.late_compact.is_some(), "watches for a late compact_boundary");

        // Switch to Real roots so hook cleanup is verified on disk; leave stale hooks.
        r.st.source = crate::source::Source::Real(roots);
        crate::rollover_hook::leave(&dir, OLD, Hint::Line, "stale line").unwrap();
        crate::rollover_hook::leave(&dir, OLD, Hint::Force, "").unwrap();

        // A late `compact_boundary` arrives after the timeout: re-arms watcher, undoes ask-first,
        // clears the timeout card, and deletes stale hook files.
        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
            writeln!(
                f,
                r#"{{"type":"system","subtype":"compact_boundary","compactMetadata":{{"trigger":"manual","preTokens":600000,"postTokens":30000}}}}"#
            )
            .unwrap();
        }
        catch_up(&mut r.st, r.id);
        assert!(r.st.in_place_tick(at_cap + Duration::from_secs(5)), "late boundary handled");
        assert!(r.tab().auto.late_compact.is_none());
        assert!(!r.tab().auto.ask, "ask-first downgrade undone when late boundary arrives");
        assert_eq!(r.tab().auto.done, None, "watcher re-armed");
        assert!(r.tab().auto.regrow.is_some(), "regrow guard armed");
        assert!(r.tab().handover_card.is_none(), "stale timeout card cleared");
        assert!(!crate::rollover_hook::waiting(&dir, OLD, Hint::Line), "stale line hook cleaned");
        assert!(!crate::rollover_hook::waiting(&dir, OLD, Hint::Force), "stale force hook cleaned");
    }

    #[test]
    fn automatic_compact_sends_continue_message_once_after_exact_echo() {
        use claude_switch_core::compact::ContinueIn;
        use std::io::Write;

        let mut r = Real::new("compact-auto-continue");
        let mut now = Instant::now();
        r.st.config.compact.set_continue_in(ContinueIn::SameSession);
        r.tab().auto.managed = true;
        r.tab().auto.done = Some(OLD.into());
        let file = crate::view::handover_transcript(&r.root, &r.root, OLD);
        let session = claude_switch_core::sessions::read_transcript(&file).unwrap();
        r.st.start_compact_in_place(r.id, &session, "automatic, compact in place", true, Some(40)).unwrap();

        // Use the real non-demo gate (with bracketed paste enabled, as Claude Code runs) so
        // exact echo is required before Enter.
        let rule = "─".repeat(80);
        let idle = format!("\x1b[?2004h\x1b[2J\x1b[H{rule}\r\n❯ \r\n{rule}\r\n\x1b[2;3H");
        r.tab().term.feed(idle.as_bytes());
        r.chat().demo = false;
        r.chat().scripted = true;
        r.chat().last_output = Some(now - super::super::QUIET);

        // Type `/compact`, echo it, and enter it.
        r.st.in_place_tick(now);
        assert_eq!(r.chat().writes, [b"/compact".to_vec()]);
        let echoed_cmd = format!("\x1b[2J\x1b[H{rule}\r\n❯ /compact\r\n{rule}\r\n\x1b[2;11H");
        r.tab().term.feed(echoed_cmd.as_bytes());
        r.chat().output_epoch += 1;
        now += super::super::QUIET;
        AppState::advance_submission(r.tab(), now, true);
        assert_eq!(r.chat().writes, [b"/compact".to_vec(), b"\r".to_vec()]);
        assert!(r.tab().in_place.as_ref().unwrap().seen.clear_entered);

        // Claude Code finishes compacting and writes `compact_boundary`, returning to an idle prompt.
        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
            writeln!(
                f,
                r#"{{"type":"system","subtype":"compact_boundary","compactMetadata":{{"trigger":"manual","preTokens":400000,"postTokens":25000}}}}"#
            )
            .unwrap();
        }
        catch_up(&mut r.st, r.id);
        r.tab().term.feed(idle.as_bytes());
        r.chat().output_epoch += 1;
        r.chat().last_output = Some(now);
        assert!(r.st.in_place_tick(now), "boundary observed");
        assert_eq!(r.stage(), Some(Stage::Prompt));

        // While the screen is not yet quiet, nothing is written.
        assert!(!r.st.in_place_tick(now));
        assert_eq!(r.chat().writes.len(), 2);

        // Once quiet, Switch pastes the continue message and waits for exact echo before Enter.
        let pasted = format!("\x1b[200~{}\x1b[201~", crate::handover_in_place::COMPACT_CONTINUE);
        now += super::super::QUIET;
        r.st.in_place_tick(now);
        assert_eq!(r.stage(), Some(Stage::Sending));
        assert_eq!(r.chat().writes, [b"/compact".to_vec(), b"\r".to_vec(), pasted.as_bytes().to_vec()]);
        assert!(!r.tab().in_place.as_ref().unwrap().seen.entered, "must wait for exact echo before Enter");

        // Exact echo arrives on the CLI input line -> gate presses Enter once.
        let echoed_msg =
            format!("\x1b[2J\x1b[H{rule}\r\n❯ {}\r\n{rule}\r\n\x1b[2;55H", crate::handover_in_place::COMPACT_CONTINUE);
        r.tab().term.feed(echoed_msg.as_bytes());
        r.chat().output_epoch += 1;
        r.chat().last_output = Some(now);
        now += super::super::QUIET;
        AppState::advance_submission(r.tab(), now, true);
        assert!(r.tab().in_place.as_ref().unwrap().seen.entered);
        assert_eq!(r.chat().writes, [b"/compact".to_vec(), b"\r".to_vec(), pasted.into_bytes(), b"\r".to_vec()]);

        // Next tick finishes cleanly and never sends again.
        assert!(r.st.in_place_tick(now));
        assert!(r.tab().in_place.is_none());
        assert!(r.tab().handover_card.is_none());
        assert_eq!(r.tab().auto.done, None, "watcher re-armed");
        assert!(!r.st.in_place_tick(now + Duration::from_secs(10)));
        assert_eq!(r.chat().writes.len(), 4, "never sent twice");
    }

    #[test]
    fn manual_compact_sends_no_continue_message() {
        use claude_switch_core::compact::ContinueIn;
        use std::io::Write;

        let mut r = Real::new("compact-manual-no-continue");
        let now = Instant::now();
        r.st.config.compact.set_continue_in(ContinueIn::SameSession);
        r.tab().auto.managed = true;
        r.tab().auto.done = Some(OLD.into());
        let file = crate::view::handover_transcript(&r.root, &r.root, OLD);
        let session = claude_switch_core::sessions::read_transcript(&file).unwrap();
        r.st.start_compact_in_place(r.id, &session, "dialog, compact in place", false, None).unwrap();

        r.chat().last_output = Some(now - super::super::QUIET);
        r.st.in_place_tick(now);
        r.settle(now);
        assert_eq!(r.chat().writes, [b"/compact".to_vec(), b"\r".to_vec()]);

        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
            writeln!(
                f,
                r#"{{"type":"system","subtype":"compact_boundary","compactMetadata":{{"trigger":"manual","preTokens":200000,"postTokens":20000}}}}"#
            )
            .unwrap();
        }
        catch_up(&mut r.st, r.id);
        assert!(r.st.in_place_tick(now));
        assert!(r.tab().in_place.is_none(), "manual compaction finishes right after boundary");
        assert!(r.tab().handover_card.is_none());
        assert_eq!(r.tab().auto.done, None, "watcher still re-arms");
        assert_eq!(r.chat().writes, [b"/compact".to_vec(), b"\r".to_vec()], "manual compaction sends nothing after");
    }

    #[test]
    fn automatic_compact_with_draft_skips_continue_and_notes_on_card() {
        use claude_switch_core::compact::ContinueIn;
        use std::io::Write;

        let mut r = Real::new("compact-auto-draft");
        let now = Instant::now();
        r.st.config.compact.set_continue_in(ContinueIn::SameSession);
        r.tab().auto.managed = true;
        r.tab().auto.done = Some(OLD.into());
        let file = crate::view::handover_transcript(&r.root, &r.root, OLD);
        let session = claude_switch_core::sessions::read_transcript(&file).unwrap();
        r.st.start_compact_in_place(r.id, &session, "automatic, compact in place", true, Some(40)).unwrap();

        r.chat().last_output = Some(now - super::super::QUIET);
        r.st.in_place_tick(now);
        r.settle(now);
        assert_eq!(r.chat().writes, [b"/compact".to_vec(), b"\r".to_vec()]);

        // User starts typing in the message box while `/compact` runs.
        r.chat().editor.set("Wait, check the other branch first.".into());

        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
            writeln!(
                f,
                r#"{{"type":"system","subtype":"compact_boundary","compactMetadata":{{"trigger":"manual","preTokens":400000,"postTokens":24000}}}}"#
            )
            .unwrap();
        }
        catch_up(&mut r.st, r.id);
        assert!(r.st.in_place_tick(now));
        assert!(r.st.in_place_tick(now));
        assert!(r.tab().in_place.is_none(), "stopped without retrying in a loop");
        assert_eq!(r.chat().writes, [b"/compact".to_vec(), b"\r".to_vec()], "no continue message sent");
        assert_eq!(r.chat().editor.text, "Wait, check the other branch first.", "user's draft untouched");
        assert!(!r.tab().auto.ask, "compaction succeeded so tab is not downgraded to ask-first");
        assert_eq!(r.tab().auto.done, None, "watcher stays re-armed");
        let card = r.tab().handover_card.as_ref().expect("card explains why continue was skipped");
        assert_eq!(card.current, crate::handover_progress::Phase::Continue);
        let note = card.failure.as_deref().unwrap_or("");
        assert!(note.contains("message box") && note.contains("continue message"), "{note}");
    }

    #[test]
    fn automatic_compact_cli_input_text_skips_continue_without_retry_loop() {
        use claude_switch_core::compact::ContinueIn;
        use std::io::Write;

        let mut r = Real::new("compact-auto-cli-input");
        let mut now = Instant::now();
        r.st.config.compact.set_continue_in(ContinueIn::SameSession);
        r.tab().auto.managed = true;
        r.tab().auto.done = Some(OLD.into());
        let file = crate::view::handover_transcript(&r.root, &r.root, OLD);
        let session = claude_switch_core::sessions::read_transcript(&file).unwrap();
        r.st.start_compact_in_place(r.id, &session, "automatic, compact in place", true, Some(40)).unwrap();

        let rule = "─".repeat(80);
        let idle = format!("\x1b[2J\x1b[H{rule}\r\n❯ \r\n{rule}\r\n\x1b[2;3H");
        r.tab().term.feed(idle.as_bytes());
        r.chat().demo = false;
        r.chat().scripted = true;
        r.chat().last_output = Some(now - super::super::QUIET);

        r.st.in_place_tick(now);
        let echoed_cmd = format!("\x1b[2J\x1b[H{rule}\r\n❯ /compact\r\n{rule}\r\n\x1b[2;11H");
        r.tab().term.feed(echoed_cmd.as_bytes());
        r.chat().output_epoch += 1;
        now += super::super::QUIET;
        AppState::advance_submission(r.tab(), now, true);
        assert_eq!(r.chat().writes, [b"/compact".to_vec(), b"\r".to_vec()]);

        // User typed directly into Claude Code's terminal input line before compaction finished.
        let typed = format!("\x1b[2J\x1b[H{rule}\r\n❯ next step\r\n{rule}\r\n\x1b[2;12H");
        r.tab().term.feed(typed.as_bytes());
        r.chat().output_epoch += 1;
        r.chat().last_output = Some(now - super::super::QUIET);
        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
            writeln!(
                f,
                r#"{{"type":"system","subtype":"compact_boundary","compactMetadata":{{"trigger":"manual","preTokens":400000,"postTokens":24000}}}}"#
            )
            .unwrap();
        }
        catch_up(&mut r.st, r.id);
        assert!(r.st.in_place_tick(now));
        assert!(r.st.in_place_tick(now));
        assert!(r.tab().in_place.is_none(), "stopped immediately, no retry loop");
        assert_eq!(r.chat().writes, [b"/compact".to_vec(), b"\r".to_vec()], "nothing typed over CLI input");
        assert!(!r.tab().auto.ask, "not downgraded to ask-first");
        let card = r.tab().handover_card.as_ref().expect("card explains why continue was skipped");
        let note = card.failure.as_deref().unwrap_or("");
        assert!(note.contains("input line") && note.contains("continue message"), "{note}");
        // Further ticks do nothing.
        assert!(!r.st.in_place_tick(now + Duration::from_secs(5)));
        assert_eq!(r.chat().writes.len(), 2);
    }

    #[test]
    fn automatic_compact_send_refusal_notes_on_card_without_retry_loop() {
        use claude_switch_core::compact::ContinueIn;
        use std::io::Write;

        let mut r = Real::new("compact-auto-refused");
        let mut now = Instant::now();
        r.st.config.compact.set_continue_in(ContinueIn::SameSession);
        r.tab().auto.managed = true;
        r.tab().auto.done = Some(OLD.into());
        let file = crate::view::handover_transcript(&r.root, &r.root, OLD);
        let session = claude_switch_core::sessions::read_transcript(&file).unwrap();
        r.st.start_compact_in_place(r.id, &session, "automatic, compact in place", true, Some(40)).unwrap();

        let rule = "─".repeat(80);
        let idle = format!("\x1b[?2004h\x1b[2J\x1b[H{rule}\r\n❯ \r\n{rule}\r\n\x1b[2;3H");
        r.tab().term.feed(idle.as_bytes());
        r.chat().demo = false;
        r.chat().scripted = true;
        r.chat().last_output = Some(now - super::super::QUIET);

        r.st.in_place_tick(now);
        let echoed_cmd = format!("\x1b[2J\x1b[H{rule}\r\n❯ /compact\r\n{rule}\r\n\x1b[2;11H");
        r.tab().term.feed(echoed_cmd.as_bytes());
        r.chat().output_epoch += 1;
        now += super::super::QUIET;
        AppState::advance_submission(r.tab(), now, true);
        assert_eq!(r.chat().writes, [b"/compact".to_vec(), b"\r".to_vec()]);

        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
            writeln!(
                f,
                r#"{{"type":"system","subtype":"compact_boundary","compactMetadata":{{"trigger":"manual","preTokens":400000,"postTokens":24000}}}}"#
            )
            .unwrap();
        }
        catch_up(&mut r.st, r.id);
        // Turn bracketed paste mode off after compaction so the gate refuses the continue paste.
        let no_paste = format!("\x1b[?2004l\x1b[2J\x1b[H{rule}\r\n❯ \r\n{rule}\r\n\x1b[2;3H");
        r.tab().term.feed(no_paste.as_bytes());
        r.chat().output_epoch += 1;
        r.chat().last_output = Some(now);
        now += super::super::QUIET;
        assert!(r.st.in_place_tick(now));
        assert!(r.st.in_place_tick(now));
        assert!(r.tab().in_place.is_none(), "send failure stops without a retry loop");
        assert_eq!(r.chat().writes, [b"/compact".to_vec(), b"\r".to_vec()]);
        assert!(r.chat().editor.text.is_empty(), "editor cleared after refused send");
        assert!(!r.tab().auto.ask, "compaction succeeded so tab is not downgraded to ask-first");
        assert_eq!(r.tab().auto.done, None, "watcher stays re-armed");
        let card = r.tab().handover_card.as_ref().expect("card explains the send failure");
        assert_eq!(card.current, crate::handover_progress::Phase::Continue);
        let note = card.failure.as_deref().unwrap_or("");
        assert!(note.contains("Compacted in place") && note.contains("continue message"), "{note}");
        // Further ticks do not retry.
        assert!(!r.st.in_place_tick(now + Duration::from_secs(5)));
        assert_eq!(r.chat().writes.len(), 2);
    }

    /// An automatic `/compact` typed and entered through the real gate; returns the transcript,
    /// the idle screen and the time after the Enter.
    fn compact_entered_for_test(r: &mut Real, label: &str) -> (PathBuf, String, Instant) {
        use claude_switch_core::compact::ContinueIn;
        let mut now = Instant::now();
        r.st.config.compact.set_continue_in(ContinueIn::SameSession);
        r.tab().auto.managed = true;
        r.tab().auto.done = Some(OLD.into());
        let file = crate::view::handover_transcript(&r.root, &r.root, OLD);
        let session = claude_switch_core::sessions::read_transcript(&file).unwrap();
        r.st.start_compact_in_place(r.id, &session, label, true, Some(40)).unwrap();
        let rule = "─".repeat(80);
        let idle = format!("\x1b[?2004h\x1b[2J\x1b[H{rule}\r\n❯ \r\n{rule}\r\n\x1b[2;3H");
        r.tab().term.feed(idle.as_bytes());
        r.chat().demo = false;
        r.chat().scripted = true;
        r.chat().last_output = Some(now - super::super::QUIET);
        r.st.in_place_tick(now);
        let echoed_cmd = format!("\x1b[2J\x1b[H{rule}\r\n❯ /compact\r\n{rule}\r\n\x1b[2;11H");
        r.tab().term.feed(echoed_cmd.as_bytes());
        r.chat().output_epoch += 1;
        now += super::super::QUIET;
        AppState::advance_submission(r.tab(), now, true);
        assert_eq!(r.chat().writes, [b"/compact".to_vec(), b"\r".to_vec()]);
        assert!(r.tab().in_place.as_ref().unwrap().seen.compact_entered.is_some());
        (file, idle, now)
    }

    fn append_lines(file: &std::path::Path, lines: &[&str]) {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().append(true).open(file).unwrap();
        for line in lines {
            writeln!(f, "{line}").unwrap();
        }
    }

    const BOUNDARY: &str = r#"{"type":"system","subtype":"compact_boundary","compactMetadata":{"trigger":"manual","preTokens":400000,"postTokens":24000}}"#;

    /// Review blocker (2026-12-18): a message the user typed during compaction, which Claude Code
    /// submits right behind `compact_boundary`, read in the same poll as the boundary. The moved
    /// floor is past it; the continue message must still not go on top of it.
    #[test]
    fn automatic_compact_skips_continue_after_a_queued_user_prompt_read_with_the_boundary() {
        let mut r = Real::new("compact-auto-queued-prompt");
        let (file, idle, mut now) = compact_entered_for_test(&mut r, "automatic, compact in place");
        append_lines(
            &file,
            &[
                BOUNDARY,
                r#"{"type":"user","message":{"role":"user","content":"Now run the migration."}}"#,
                r#"{"type":"assistant","message":{"role":"assistant","model":"claude-opus-5-5","stop_reason":"end_turn","content":[{"type":"text","text":"Done."}],"usage":{"input_tokens":30000}}}"#,
            ],
        );
        catch_up(&mut r.st, r.id);
        r.tab().term.feed(idle.as_bytes());
        r.chat().output_epoch += 1;
        r.chat().last_output = Some(now - super::super::QUIET);
        assert!(r.st.in_place_tick(now), "boundary observed");
        for _ in 0..3 {
            now += super::super::QUIET;
            r.st.in_place_tick(now);
            AppState::advance_submission(r.tab(), now, true);
        }
        assert!(r.tab().in_place.is_none(), "stopped, no retry loop");
        assert_eq!(r.chat().writes, [b"/compact".to_vec(), b"\r".to_vec()], "no continue message written");
        let note = r.tab().handover_card.as_ref().and_then(|c| c.failure.as_deref()).unwrap_or("").to_owned();
        assert!(note.contains("of your own after /compact"), "{note}");
        assert_eq!(r.tab().auto.done, None, "watcher stays re-armed");
    }

    /// The same, seen from the terminal: keys the user sent after `/compact`'s Enter hold the
    /// continue message back even before their message is recorded.
    #[test]
    fn automatic_compact_skips_continue_after_terminal_input_since_its_enter() {
        let mut r = Real::new("compact-auto-terminal-input");
        let (file, idle, mut now) = compact_entered_for_test(&mut r, "automatic, compact in place");
        let entered = r.tab().in_place.as_ref().unwrap().seen.compact_entered.unwrap();
        r.chat().last_terminal_input = Some(entered + Duration::from_millis(1));
        append_lines(&file, &[BOUNDARY]);
        catch_up(&mut r.st, r.id);
        r.tab().term.feed(idle.as_bytes());
        r.chat().output_epoch += 1;
        r.chat().last_output = Some(now - super::super::QUIET);
        assert!(r.st.in_place_tick(now), "boundary observed");
        now += super::super::QUIET;
        r.st.in_place_tick(now);
        assert!(r.tab().in_place.is_none());
        assert_eq!(r.chat().writes, [b"/compact".to_vec(), b"\r".to_vec()], "no continue message written");
        let note = r.tab().handover_card.as_ref().and_then(|c| c.failure.as_deref()).unwrap_or("").to_owned();
        assert!(note.contains("of your own after /compact"), "{note}");
    }

    /// Terminal input after `/compact` also stops a continue message already pasted, before its
    /// Enter (`first_target_changed`).
    #[test]
    fn terminal_input_after_compact_counts_as_a_changed_target_for_the_continue_enter() {
        let mut r = Real::new("compact-auto-target-changed");
        let (_file, _idle, _now) = compact_entered_for_test(&mut r, "automatic, compact in place");
        let job = r.tab().in_place.as_mut().unwrap();
        job.stage = Stage::Sending;
        let entered = job.seen.compact_entered.unwrap();
        assert!(!first_target_changed(r.tab()));
        r.chat().last_terminal_input = Some(entered + Duration::from_millis(1));
        assert!(first_target_changed(r.tab()));
    }

    /// Review (2026-12-18): a late boundary of a timed-out `/compact` is left to a compaction the
    /// user started since in the same tab: no re-arm under it, nothing typed for it.
    #[test]
    fn late_compact_waits_while_another_job_runs_in_the_tab() {
        use claude_switch_core::compact::ContinueIn;
        let mut r = Real::new("late-compact-new-job");
        let now = Instant::now();
        r.st.config.compact.set_continue_in(ContinueIn::SameSession);
        r.tab().auto.managed = true;
        r.tab().auto.done = Some(OLD.into());
        let file = crate::view::handover_transcript(&r.root, &r.root, OLD);
        let session = claude_switch_core::sessions::read_transcript(&file).unwrap();
        r.st.start_compact_in_place(r.id, &session, "automatic, compact in place", true, Some(30)).unwrap();
        r.chat().last_output = Some(now - super::super::QUIET);
        r.st.in_place_tick(now);
        r.settle(now);
        assert!(r.tab().in_place.as_ref().unwrap().seen.clear_entered);
        let later = now + crate::handover_in_place::COMPACT_WAIT + Duration::from_secs(1);
        let gone = later + crate::handover_in_place::COMPACT_IDLE_GRACE;
        r.st.in_place_tick(later);
        assert!(r.st.in_place_tick(gone), "timed out");
        assert!(r.tab().auto.late_compact.is_some());
        assert!(r.tab().auto.ask);

        // The user compacts by hand meanwhile: a new job in the tab.
        r.st.start_compact_in_place(r.id, &session, "dialog, compact in place", false, None).unwrap();
        append_lines(&file, &[BOUNDARY]);
        catch_up(&mut r.st, r.id);
        assert!(!r.st.late_compact_tick(), "the running job owns the boundary");
        assert!(r.tab().auto.late_compact.is_some());
        assert!(r.tab().auto.ask, "not re-armed under the running job");

        // Once no job runs, the late boundary is taken up as before.
        r.tab().in_place = None;
        assert!(r.st.late_compact_tick());
        assert!(r.tab().auto.late_compact.is_none());
        assert!(!r.tab().auto.ask);
    }

    /// Past the 5-minute cap, one frame without the working indicator does not end the Follow: it
    /// must stay away for `COMPACT_IDLE_GRACE`; a boundary landing meanwhile still completes it.
    #[test]
    fn compact_past_the_idle_cap_needs_the_indicator_gone_for_the_grace_and_still_completes() {
        use crate::handover_in_place::{COMPACT_IDLE_GRACE, COMPACT_WAIT};
        let mut r = Real::new("compact-idle-grace");
        let (file, idle, now) = compact_entered_for_test(&mut r, "automatic, compact in place");
        let rule = "─".repeat(80);
        let working = format!("\x1b[2J\x1b[H{rule}\r\n❯ \r\n{rule}\r\n  esc to interrupt\x1b[2;3H");
        let started = r.tab().in_place.as_ref().unwrap().seen.compact_started.unwrap();
        let past = started + COMPACT_WAIT + Duration::from_secs(30);
        r.tab().term.feed(working.as_bytes());
        assert!(!r.st.in_place_tick(past));
        // A frame without the indicator, then it is back, then gone again: still waiting.
        r.tab().term.feed(idle.as_bytes());
        assert!(!r.st.in_place_tick(past + Duration::from_secs(1)));
        r.tab().term.feed(working.as_bytes());
        assert!(!r.st.in_place_tick(past + Duration::from_secs(2)));
        r.tab().term.feed(idle.as_bytes());
        let gone = past + Duration::from_secs(3);
        assert!(!r.st.in_place_tick(gone));
        assert!(!r.st.in_place_tick(gone + COMPACT_IDLE_GRACE - Duration::from_millis(1)));
        assert_eq!(r.stage(), Some(Stage::Follow));
        // The boundary lands within the grace: compacted, the continue message follows.
        append_lines(&file, &[BOUNDARY]);
        catch_up(&mut r.st, r.id);
        assert!(r.st.in_place_tick(gone + COMPACT_IDLE_GRACE - Duration::from_millis(1)));
        assert_eq!(r.stage(), Some(Stage::Prompt), "completed, not timed out");
        assert!(!r.tab().auto.ask);
        let _ = now;
    }

    /// Without a boundary, the Follow stops once the indicator stayed away for the grace.
    #[test]
    fn compact_past_the_idle_cap_stops_after_the_grace_without_a_boundary() {
        use crate::handover_in_place::{COMPACT_IDLE_GRACE, COMPACT_WAIT};
        let mut r = Real::new("compact-idle-grace-stop");
        let (_file, idle, _now) = compact_entered_for_test(&mut r, "automatic, compact in place");
        r.tab().term.feed(idle.as_bytes());
        let started = r.tab().in_place.as_ref().unwrap().seen.compact_started.unwrap();
        let past = started + COMPACT_WAIT + Duration::from_secs(1);
        assert!(!r.st.in_place_tick(past), "one tick without the indicator is not enough");
        assert!(r.tab().in_place.is_some());
        assert!(r.st.in_place_tick(past + COMPACT_IDLE_GRACE));
        assert!(r.tab().in_place.is_none());
        assert!(r.tab().auto.late_compact.is_some());
    }
}
