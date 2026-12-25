//! A handover that continues in place: in the tab and CLI process that run the session, Switch
//! sends `/clear` at an idle prompt, waits until the tab has followed the CLI to its new session,
//! then sends the handover as that session's first message, always through the Chat view's gate
//! (`view::chat::in_place`). The new session is linked as the old one's continuation and the old
//! one is marked handed over. Every step has a deadline; a step that does not happen in time
//! stops the handover with its reason. The handover file is kept either way.
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use claude_switch_core::Session;
use claude_switch_core::marks::ContinuationMarks;

use crate::handover_progress::{Card, Phase};
use crate::state::AppState;

/// From the start until Claude Code takes `/clear` (waiting for an idle prompt included).
pub const CLEAR_WAIT: Duration = Duration::from_secs(90);
/// From `/clear` until the tab has followed the CLI to the new session.
pub const FOLLOW_WAIT: Duration = Duration::from_secs(30);
/// From `/compact` until the transcript records a `compact_boundary` when the screen is not
/// visibly working.
pub const COMPACT_WAIT: Duration = Duration::from_secs(300);
/// Hard cap for `/compact` while Claude Code still shows a working indicator on screen (large
/// 600K–1M contexts can take several minutes to compact).
pub const COMPACT_MAX_WAIT: Duration = Duration::from_secs(20 * 60);
/// Past [`COMPACT_WAIT`], how long the working indicator must stay away before the Follow stops:
/// one frame without it (a redraw, a spinner between words) is no end of the compaction.
pub const COMPACT_IDLE_GRACE: Duration = Duration::from_secs(5);
/// From the moment Switch has typed `/clear` until Claude Code has taken it. The Enter follows the
/// echo within a second; a `/clear` still waiting after this is taken back off the input and the
/// handover stops (the session is untouched then).
pub const ENTER_WAIT: Duration = Duration::from_secs(20);
/// From following until the first message is taken.
pub const PROMPT_WAIT: Duration = Duration::from_secs(60);
/// How long a handover that stopped after its `/clear` (`Offer`) waits for its tab to show the
/// new, empty session before it no longer puts its first message in the message box.
pub const OFFER_WAIT: Duration = Duration::from_secs(300);
/// How long "Delete the original afterwards" waits for the tab to show that it follows the new
/// session (`DeleteAfter`) before the original is kept with a notice.
pub const DELETE_WAIT: Duration = Duration::from_secs(600);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Clear,
    Follow,
    Prompt,
    /// The gate took the first message and is staging it (a message of several lines waits for
    /// the input line to show it before Enter); done once it has been entered.
    Sending,
}

#[derive(Debug)]
pub struct InPlace {
    pub from_session: String,
    pub from_name: String,
    pub name: String,
    pub prompt: String,
    pub saved: PathBuf,
    pub file_prompt: bool,
    pub cwd: PathBuf,
    /// The transcript's length when the handover was made: a prompt recorded at or past it means
    /// the user sent something since, and the handover no longer covers the session.
    pub basis: u64,
    /// An unattended summary is still in memory until the tab can take `/clear`.
    pub(crate) pending_auto: Option<PendingAuto>,
    /// An automatic summary once saved: the session's transcript as the summary saw it. Every
    /// try of `/clear` checks it, since a refused one leaves the job waiting for the gate.
    pub(crate) auto_basis: Option<(PathBuf, crate::auto_handover::Stamp)>,
    /// The summary was kept from an earlier automatic try (`Kept`), nothing paid for it again: one
    /// gone stale before `/clear` is sampled again, as a summary not yet saved is (review round 2,
    /// H3), rather than stopping and asking with the dialog from then on.
    pub(crate) reused: bool,
    pub stage: Stage,
    pub since: Instant,
    /// The handover dialog's "Delete the original session afterwards": once the first message
    /// is taken and the tab follows the new session, the old one is deleted (`delete`).
    pub delete_original: bool,
    /// The goal the handover's document names (`goal::handover_goal`): only that wording's goal
    /// may take a status from the new session's first turn.
    pub goal: Option<String>,
    /// Tells this job's own `/clear` in the gate from any other (`ClearGuard`).
    pub(crate) token: u64,
    pub(crate) seen: Seen,
    /// The new session was linked when the tab followed it (`in_place_link`): its id, and the
    /// session the old one was marked handed over to before, for taking the link back.
    pub linked: Option<EarlyLink>,
}

#[derive(Debug)]
pub struct EarlyLink {
    pub(crate) new: String,
    earlier: Option<String>,
    earlier_coverage: Option<claude_switch_core::handed_over::Coverage>,
    before: ContinuationMarks,
    after: ContinuationMarks,
}

/// What a job's steps have seen so far.
#[derive(Debug, Default)]
pub(crate) struct Seen {
    pub progress: Option<Card>,
    /// Set only by the successful Enter write, never by typing or by an identity change.
    pub clear_entered: bool,
    /// First verified destination observed after that Enter, even between two handover ticks.
    pub destination: Option<String>,
    /// The gate wrote the Enter of the handover's own first message: only that ends the job as
    /// handed over, never a box that is merely empty again (a cancelled send, text removed).
    pub entered: bool,
    /// Since when the step has not been able to run (`Held`, for whichever reason, also when
    /// the reason changes). That time does not count against the step's deadline.
    pub held: Option<Instant>,
    /// An automatic one goes on although the window takes no writes (`release_automatic`).
    pub unattended: bool,
    /// An accepted idle offer still requires an attended window for its writes.
    pub user_requested: bool,
    pub dialog_since: Option<Instant>,
    /// Whether the tab was in front at the job's last tick (`None` until the job was readied in
    /// its tab): a tab the user comes back to while the job runs gets the keyboard out of its
    /// drawer (`in_place_front`), where it may have stayed since the handover's skill was typed.
    pub front: Option<bool>,
    /// When the gate last refused this job's `/clear` with a notice it does not retry by itself
    /// (the session could not be checked): the step tries again, but not every tick.
    pub refused: Option<Instant>,
    /// When the gate typed this job's `/clear` (not yet known to be entered): the clock of
    /// `ENTER_WAIT`, which, like the step's deadline, does not run while the step is held.
    pub typed: Option<Instant>,
    /// How often this job's `/clear` was typed again after it did not show on the input in
    /// time and was taken back exactly (`WITHHELD_NOT_SHOWN`); never after an Enter.
    pub clear_tries: u8,
    /// Since when the last of those `/clear`s waits to be typed again (`CLEAR_SETTLE`).
    pub not_shown: Option<Instant>,
    /// That last refusal was the gate's own check of the session right before writing.
    pub unchecked: bool,
    /// The lasting notice is up that this job, whose `/clear` ran, waits to be let on, and the
    /// reason it names: a new reason while it is up puts up its own text.
    pub noted: Option<Held>,
    /// The notice is still to be said through the tray (the window may be minimized): once per
    /// reason while it is up (`told`).
    pub alert: bool,
    /// The reasons already said through the tray while the notice is up.
    pub told: Vec<Held>,
    /// The step that sends the first message after `/clear` ran out of time once and was given
    /// its time again: a cleared session is not left empty for one slow moment.
    pub prompt_retried: bool,
    /// The same for following the new session once `/clear` was entered: a slow live record
    /// does not end the handover at once, with the session already cleared.
    pub follow_retried: bool,
    /// The original's transcript when the handover stopped and was kept for the message box
    /// (`Offer`): its later Send deletes the original only if it is still that, since the offer
    /// waits with no time limit while its text stays in the box and the original may have gone
    /// on elsewhere meanwhile (verification V2-N1, 2026-12-01).
    pub original: Option<crate::auto_handover::Stamp>,
    /// Pre-captured content digest of the source transcript prefix read when building the summary,
    /// carried from the handover dialog so equal-length mutations before deletion are caught.
    pub source_digest: Option<claude_switch_core::handed_over::SourceDigest>,
    /// True when this job compacts in place (`/compact`, keeping the session ID) instead of
    /// `/clear` + handover note.
    pub compact_in_place: bool,
    /// True when a `compact_in_place` job was started automatically (vs manually).
    pub automatic_compact: bool,
    /// For `compact_in_place`: transcript offset when `/compact` was typed; a `compact_boundary`
    /// system record at or past this offset completes the compaction.
    pub compact_floor: u64,
    /// For `compact_in_place`: the transcript offset when `/compact` was typed, kept as it was
    /// after `compact_floor` moves past the compaction's own records. Any message the user typed
    /// at or past it (`message_prompt`, which leaves out the `/compact` command record) holds
    /// back the continue message: Claude Code queues a message typed during compaction and
    /// submits it right after `compact_boundary`, so both may be read in one poll.
    pub compact_typed_floor: u64,
    /// For `compact_in_place`: when `/compact`'s Enter was written. Terminal input after it may be
    /// a message Claude Code queued during compaction: the continue message is then not sent.
    pub compact_entered: Option<Instant>,
    /// For `compact_in_place`: since when, past the idle cap, Claude Code has shown no working
    /// indicator. The Follow stops only once that lasted [`COMPACT_IDLE_GRACE`].
    pub compact_idle_since: Option<Instant>,
    /// For `compact_in_place`: when `Stage::Follow` started (adjusted for held time), bounding
    /// working extensions to [`COMPACT_MAX_WAIT`].
    pub compact_started: Option<Instant>,
}

/// A handover that stopped after its `/clear` ran, or may have (`in_place_failed`): an empty
/// session is no use, so its first message waits in the message box of the new, empty session
/// `/clear` started, for one Send by the user (never sent by itself). That Send, of exactly this
/// text and entered by the gate in that session, finishes it as the handover it was: linked,
/// named, the goal carried, the original deleted when that was asked for. The links were taken
/// back when it stopped and are made again only then.
#[derive(Debug)]
pub struct Offer {
    pub(crate) job: InPlace,
    pub(crate) since: Instant,
    /// The session the job had followed, when it got that far: only that one takes it.
    pub(crate) expected: Option<String>,
    /// The new, empty session the text was put in the message box for.
    pub(crate) put: Option<String>,
    /// The gate entered exactly this text, in that session (`submit_enter_kind`).
    pub(crate) entered: bool,
    /// The old session's continuation as marked when the offer was made: one marked since (it was
    /// handed over elsewhere) is not overwritten by this offer's Send.
    pub(crate) handed_over: Option<String>,
}

impl Offer {
    /// `text`, as the gate enters it, is this offer's handover, in the session it was put for.
    pub(crate) fn is_prompt(&self, text: &str, pinned: Option<&str>) -> bool {
        let put = self.put.as_deref();
        put.zip(pinned).is_some_and(|(put, pin)| put.eq_ignore_ascii_case(pin))
            && !self.job.prompt.is_empty()
            && text == self.job.prompt
    }
}

/// "Delete the original afterwards" for a handover that continued in place, waiting for the tab
/// to show that it follows the new session: Claude Code may write the new transcript only after
/// the first message, later than the Enter that finished the handover.
#[derive(Debug)]
pub struct DeleteAfter {
    pub(crate) old: String,
    pub(crate) title: String,
    pub(crate) new: String,
    /// The original's transcript when the handover finished: one that changed since is kept.
    pub(crate) stamp: Option<crate::auto_handover::Stamp>,
    /// Verified coverage and successor delivery proof, rechecked under the delete lock.
    pub(crate) proof: Option<crate::delete::HandoverDeleteProof>,
    pub(crate) since: Instant,
}

/// What became of a stopped handover's first message (`offer_after_clear`).
pub(crate) enum Offered {
    /// Put in the message box of the new, empty session the tab shows.
    InBox,
    /// Kept for that box until the tab shows that session (`OFFER_WAIT`).
    Later,
    No,
}

/// Why a handover stops when its tab is closed: nothing is offered in a box that is gone.
pub(crate) const TAB_CLOSED: &str = "the tab was closed";

/// Sent once after an automatic in-place `/compact` finishes so the agent resumes without waiting
/// for the user.
pub(crate) const COMPACT_CONTINUE: &str = "Compaction finished. Continue where you left off.";

/// The title of the notice for a handover held after its `/clear`.
pub(crate) const HELD_TITLE: &str = "Handover waiting";

/// Why a handover's step cannot go on by itself for now (`in_place_held`): what the notice, the
/// tab's mark and the tray say to let it go on. A tab merely behind another is no reason: the
/// handover runs in its tab wherever that tab is (owner, 2026-12-03: a handover moved the user
/// from the tab they were working in).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Held {
    /// The window takes no writes: minimized, or a dialog or menu over it.
    Window,
    /// The tab shows its terminal instead of the Chat view, through which every write goes.
    Terminal,
    /// After `/clear`, the keyboard is in Claude Code's terminal drawer of the tab in front (the
    /// user clicked there): the gate writes nothing to that tab meanwhile.
    Drawer,
    /// The handover is on Claude Code's input and only its Enter could not be written: the
    /// message box of its tab, not in front, offers Press Enter.
    Enter,
}

impl Held {
    /// What lets the handover go on, for the notice and the tray.
    pub(crate) fn remedy(self) -> &'static str {
        match self {
            Held::Window => {
                "It goes on by itself once Switch's window is not minimized and has no dialog or menu open."
            }
            Held::Terminal => "Show its tab in the Chat view to continue.",
            Held::Drawer => "The keyboard is in Claude Code's terminal: click the message box of its tab to continue.",
            Held::Enter => "Its Enter could not be written: show its tab and use Press Enter in the message box.",
        }
    }

    /// The same on its tab's mark.
    pub(crate) fn tip(self) -> &'static str {
        match self {
            Held::Window => "Handover waiting · It goes on once the window has no dialog or menu open",
            Held::Terminal => "Handover waiting · Show this tab in the Chat view to continue",
            Held::Drawer => "Handover waiting · Click the message box to continue",
            Held::Enter => "Handover waiting · Use Press Enter in this tab's message box",
        }
    }
}

/// A fresh job token.
pub(crate) fn token() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// An automatic summary of `file` as it was at `stamp`, not yet saved.
#[derive(Debug)]
pub(crate) struct PendingAuto {
    pub file: PathBuf,
    pub stamp: crate::auto_handover::Stamp,
    pub text: String,
}

impl PendingAuto {
    /// The session's transcript is as the summary saw it.
    pub(crate) fn current(&self) -> bool {
        crate::auto_handover::covers(&self.file, self.stamp)
    }

    /// The same, telling a change from a record still being written.
    pub(crate) fn cover(&self) -> crate::auto_handover::Cover {
        crate::auto_handover::coverage(&self.file, self.stamp)
    }
}

/// The first message as the Chat gate takes it: line breaks as LF. A handover edited or read
/// from a file can carry CRLF, which `validate_prompt` allows and the gate's paste refuses.
fn sendable(prompt: String) -> String {
    if prompt.contains('\r') { prompt.replace("\r\n", "\n").replace('\r', "\n") } else { prompt }
}

impl InPlace {
    /// Whether this job may be the one that moves its tab to `session`: its new session is that
    /// one, or not known yet. A job put back for another handover, whose new session is known and
    /// another, holds nothing for `session` (a rename waits only behind its own job).
    pub(crate) fn may_target(&self, session: &str) -> bool {
        let new = self.linked.as_ref().map(|l| l.new.as_str()).or(self.seen.destination.as_deref());
        new.is_none_or(|new| new.eq_ignore_ascii_case(session))
    }

    /// Whether `text`, as the gate enters it, is this job's own first message.
    pub(crate) fn is_prompt(&self, text: &str) -> bool {
        self.stage == Stage::Sending && !self.prompt.is_empty() && text == self.prompt
    }

    /// The step could not run at `now` (`held`), or can again: time held is added to the deadline.
    pub(crate) fn hold(&mut self, held: bool, now: Instant) {
        match (held, self.seen.held) {
            (true, None) => self.seen.held = Some(now),
            (false, Some(since)) => {
                let held = now.saturating_duration_since(since);
                self.since += held;
                self.seen.typed = self.seen.typed.map(|at| at + held);
                self.seen.compact_started = self.seen.compact_started.map(|at| at + held);
                self.seen.compact_idle_since = None;
                self.seen.held = None;
            }
            _ => {}
        }
    }

    /// What closing its tab or the window does to this handover, for the confirmation.
    pub(crate) fn close_note(&self) -> String {
        if self.seen.compact_in_place {
            return match self.stage {
                Stage::Clear => "A compaction has not started in its tab yet.".into(),
                Stage::Follow => "Switch is waiting for /compact to finish in its tab.".into(),
                Stage::Prompt | Stage::Sending => {
                    "Compaction finished; Switch is about to send the continue message in its tab.".into()
                }
            };
        }
        if self.saved.as_os_str().is_empty() {
            return "An automatic handover has not started in its tab yet. Switch will keep the summary if the session has not changed."
                .into();
        }
        let saved = self.saved.display();
        if self.stage == Stage::Clear {
            format!("A handover has not started in its tab yet. It stays saved at {saved}.")
        } else if self.stage == Stage::Follow {
            format!("Switch is waiting for /clear. The handover stays saved at {saved}.")
        } else {
            format!(
                "A tab's conversation was cleared and its handover has not been sent. It stays saved at {saved}; open it from the old session's Handovers list."
            )
        }
    }

    pub(crate) fn save_auto(&mut self, roots: &claude_switch_core::Roots) -> Result<(), String> {
        let Some(PendingAuto { file, stamp, text }) = &self.pending_auto else { return Ok(()) };
        self.saved = claude_switch_core::compact::save_unopened(roots, &self.from_session, text)
            .map_err(|e| format!("the handover could not be saved: {e}"))?;
        self.auto_basis = Some((file.clone(), *stamp));
        let prompt = crate::compact_open::in_place_prompt(text, &self.saved);
        if let Some(card) = &mut self.seen.progress {
            card.advance(Phase::Fresh, Instant::now());
        }
        self.pending_auto = None;
        self.prompt = sendable(prompt?);
        Ok(())
    }

    pub fn deadline(&self) -> Instant {
        self.since
            + match self.stage {
                Stage::Clear => CLEAR_WAIT,
                Stage::Follow if self.seen.compact_in_place => COMPACT_WAIT,
                Stage::Follow => FOLLOW_WAIT,
                Stage::Prompt | Stage::Sending => PROMPT_WAIT,
            }
    }

    /// Why this step stopped, for the notice.
    pub fn timeout_reason(&self) -> &'static str {
        match self.stage {
            Stage::Clear if self.seen.compact_in_place => {
                "Claude Code's prompt did not become idle for /compact in time"
            }
            Stage::Clear => "Claude Code's prompt did not become idle for /clear in time",
            Stage::Follow if self.seen.compact_in_place => "Claude Code did not finish compacting in time",
            Stage::Follow => "the tab did not follow Claude Code to its new session after /clear",
            Stage::Prompt if self.seen.compact_in_place => {
                "Claude Code's prompt did not settle in time, so Switch did not send the continue message"
            }
            Stage::Prompt => "the handover could not be sent as the new session's first message in time",
            Stage::Sending if self.seen.compact_in_place => "Claude Code did not take the continue message in time",
            Stage::Sending => "Claude Code did not show the handover on its input line in time, so it was not entered",
        }
    }
}

pub fn failure_text(reason: &str, saved: &std::path::Path) -> String {
    if saved.as_os_str().is_empty() {
        return format!("Stopped because {reason}. No handover was saved and nothing was sent.");
    }
    format!(
        "Stopped because {reason}. Nothing else was sent. The handover is saved at {}; open it from the session's Handovers list.",
        saved.display()
    )
}

enum Message<'a> {
    Saved(PathBuf, &'a str),
    Automatic(crate::auto_handover::Stamp, &'a str),
}

impl crate::tabs::Tab {
    pub(crate) fn can_continue_in_place(&self, session: &str) -> bool {
        self.resume_id.as_deref() == Some(session)
            && self.term.running()
            && self.pane.is_some()
            && self.stream.as_ref().is_none_or(|st| st.waiting.is_none() && !st.ended)
            && self.in_place.is_none()
    }

    /// Whether this tab runs in JSON/stream mode (awake or asleep), where compact-in-place via
    /// the terminal slash-command gate is unavailable.
    pub(crate) fn is_stream_tab(&self) -> bool {
        self.stream.is_some() || self.memory.asleep().is_some_and(|a| a.json)
    }

    /// Effective "Where it continues" choice for this tab. JSON/stream tabs fall back from
    /// "This tab, same session" to "This tab, fresh session" because compact-in-place uses the
    /// terminal slash-command gate.
    pub(crate) fn effective_continue_in(
        &self,
        global: claude_switch_core::compact::ContinueIn,
    ) -> claude_switch_core::compact::ContinueIn {
        use claude_switch_core::compact::ContinueIn;
        match self.auto.effective_continue_in(global) {
            ContinueIn::SameSession if self.is_stream_tab() => ContinueIn::FreshSession,
            other => other,
        }
    }
}

impl AppState {
    fn in_place_candidate(
        &self,
        session: &str,
        account: Option<&str>,
        source: Option<u64>,
    ) -> Option<(u64, claude_switch_core::compact::ContinueIn)> {
        use claude_switch_core::compact::ContinueIn;
        let global = self.config.compact.continue_in();
        if let Some(tab) = source.and_then(|id| self.tabs.get(id))
            && tab.resume_id.as_deref() == Some(session)
            && tab.effective_continue_in(global) == ContinueIn::NewTab
        {
            return None;
        }
        let fits = |tab: &crate::tabs::Tab| {
            tab.effective_continue_in(global) != ContinueIn::NewTab
                && tab.can_continue_in_place(session)
                && account.is_none_or(|a| tab.account.as_deref() == Some(a))
        };
        source
            .and_then(|id| self.tabs.get(id))
            .filter(|tab| fits(tab))
            .or_else(|| self.tabs.list.iter().find(|tab| fits(tab)))
            .map(|tab| (tab.id, tab.effective_continue_in(global)))
    }

    /// The tab a handover of `session` continues in with `/clear` + handover note ("This tab,
    /// fresh session"): one that runs it (verified), with the Chat view's pane, as `account` when
    /// one is named; none when the tab's effective choice is "A new tab" or "This tab, same
    /// session". `source` (the tab the handover was asked from) comes first when it can take it.
    pub fn in_place_target(&self, session: &str, account: Option<&str>, source: Option<u64>) -> Option<u64> {
        self.in_place_candidate(session, account, source)
            .filter(|&(_, mode)| mode == claude_switch_core::compact::ContinueIn::FreshSession)
            .map(|(id, _)| id)
    }

    /// The tab a handover of `session` should compact in place (keeping the same session ID), if
    /// its effective choice is "This tab, same session" (and it is not a JSON/stream tab).
    pub(crate) fn compact_in_place_target(
        &self,
        session: &str,
        account: Option<&str>,
        source: Option<u64>,
    ) -> Option<u64> {
        self.in_place_candidate(session, account, source)
            .filter(|&(_, mode)| mode == claude_switch_core::compact::ContinueIn::SameSession)
            .map(|(id, _)| id)
    }

    /// The tab a handover of `session` was asked from when the request does not say (a session's
    /// own skill through the pipe): the one holding a card for it, else the shown tab if it runs it.
    pub(crate) fn handover_source_tab(&self, session: &str) -> Option<u64> {
        let of = |id: &str| id.eq_ignore_ascii_case(session);
        self.tabs
            .list
            .iter()
            .find(|t| t.handover_card.as_ref().is_some_and(|c| of(&c.source)))
            .or_else(|| self.tabs.shown().filter(|t| t.resume_id.as_deref().is_some_and(of)))
            .map(|t| t.id)
    }

    /// Why a second handover of `session` must not start now, if it must not: one is already
    /// continuing in place in a tab (its `/clear` still to come or done, its first message on its
    /// way), its first message is offered in a tab's message box after it stopped (`Offer`), or
    /// an automatic one is being made for it that still covers it (`auto_making_of`; one the
    /// session moved past gives way, `auto_give_way`). Two would give the session two
    /// continuations, the second's link overwriting the first's (review C2, 2026-12-03).
    pub(crate) fn handover_continuing(&self, session: &str) -> Option<String> {
        let of = |id: &str| id.eq_ignore_ascii_case(session);
        let in_place = self.tabs.list.iter().any(|t| {
            t.in_place.as_ref().is_some_and(|job| of(&job.from_session))
                || t.in_place.is_some() && t.resume_id.as_deref().is_some_and(of)
        });
        if in_place {
            return Some(
                "A handover of this session is already continuing in its tab. Wait until it has finished or stopped."
                    .into(),
            );
        }
        // The offer has no time limit while its text stays in the box: say where it is.
        if let Some(t) =
            self.tabs.list.iter().find(|t| t.handover_offer.as_ref().is_some_and(|o| of(&o.job.from_session)))
        {
            let name = crate::attention::tab_name(self, t);
            return Some(format!(
                "A handover of this session is waiting in the message box of the tab \"{name}\". Send it, or clear the box, first."
            ));
        }
        if self.auto_making_of(session) {
            return Some(
                "An automatic handover of this session is being made and continues by itself. Wait until it has finished or stopped."
                    .into(),
            );
        }
        if self.codex_openings.iter().any(|o| o.review.as_ref().is_some_and(|r| of(r.session_id()))) {
            return Some("A handover of this session is already opening in Codex.".into());
        }
        None
    }

    /// Starts a handover in `tab`, which must still run `session`.
    pub fn continue_in_place(
        &mut self,
        tab: u64,
        session: &Session,
        (from, name): (String, String),
        text: &str,
        (saved, basis): (PathBuf, u64),
    ) -> Result<(), String> {
        self.begin_in_place(tab, session, (from, name), basis, Message::Saved(saved, text))
    }

    pub(crate) fn continue_auto_in_place(
        &mut self,
        tab: u64,
        session: &Session,
        names: (String, String),
        text: &str,
        basis: u64,
        stamp: crate::auto_handover::Stamp,
    ) -> Result<(), String> {
        self.begin_in_place(tab, session, names, basis, Message::Automatic(stamp, text))
    }

    /// Starts an in-place `/compact` in `tab`, keeping the same session ID without writing a
    /// handover summary or typing `/clear`.
    pub(crate) fn start_compact_in_place(
        &mut self,
        tab: u64,
        session: &Session,
        how: &str,
        automatic: bool,
        percent: Option<u8>,
    ) -> Result<(), String> {
        if let Some(why) = self.handover_continuing(&session.id) {
            return Err(why);
        }
        if self.recheck_tab_identity(tab).as_deref() != Some(session.id.as_str()) {
            return Err("The tab no longer runs this session, or it could not be verified.".into());
        }
        let Some(t) = self.tabs.get(tab) else { return Err("The tab was closed.".into()) };
        if t.stream.is_some() {
            return Err("Compact in place is not supported in JSON tabs.".into());
        }
        if t.in_place.is_some() {
            return Err("Another handover is already continuing in this tab.".into());
        }
        let from_name = self.title_of(session).to_owned();
        let account = t.account.clone();
        let set = t.auto.effective_point(self.config.compact.auto_point);
        let decided = self.tabs.get_mut(tab).and_then(|t| t.auto.take_decided(&session.id));
        if let crate::source::Source::Real(roots) = &self.source {
            match &decided {
                Some(decided) => crate::auto_handover::log_decided(roots, how, decided, set),
                None => {
                    let cli_dir = account
                        .as_deref()
                        .and_then(|slug| claude_switch_core::account(&self.config, slug).ok())
                        .map(|a| a.cli_dir.clone());
                    crate::auto_handover::log_handover(roots, how, session, cli_dir.as_deref(), set);
                }
            }
        }
        let now = Instant::now();
        let mut card = Card::new(&session.id, Phase::Compact, now);
        card.percent = percent;
        let Some(t) = self.tabs.get_mut(tab) else { return Err("The tab was closed.".into()) };
        t.handover_card = None;
        t.in_place = Some(InPlace {
            from_session: session.id.clone(),
            from_name: from_name.clone(),
            name: from_name,
            prompt: String::new(),
            saved: PathBuf::new(),
            file_prompt: false,
            cwd: session.cwd.clone(),
            basis: u64::MAX,
            pending_auto: None,
            auto_basis: None,
            reused: false,
            stage: Stage::Clear,
            since: now,
            delete_original: false,
            goal: None,
            token: token(),
            seen: Seen {
                progress: Some(card),
                compact_in_place: true,
                automatic_compact: automatic,
                ..Seen::default()
            },
            linked: None,
        });
        self.ready_in_place_tab(tab);
        let text = if self.tabs.active == Some(tab) {
            "Compacting here: Claude Code compacts the conversation in the same session."
        } else {
            "Compacting in its tab: Claude Code compacts the conversation in the same session."
        };
        self.toast(text.into(), now);
        Ok(())
    }

    fn begin_in_place(
        &mut self,
        tab: u64,
        session: &Session,
        (from, name): (String, String),
        basis: u64,
        message: Message<'_>,
    ) -> Result<(), String> {
        // The handover itself, pasted, up to `IN_PLACE_INLINE` (Claude Code shows a paste as its
        // marker; `recorder compat`'s `long-paste` checks one within the gate's echo wait). The
        // running session has no rule for the handover folder, so a file to read made it ask in
        // manual mode and left the new session waiting on that question (owner, 2026-12-01).
        // Only a longer one is read from its file (the Chat gate can approve exactly that Read).
        let (saved, prompt, pending_auto, text) = match message {
            Message::Saved(file, text) => {
                let prompt = sendable(crate::compact_open::in_place_prompt(text, &file)?);
                (file, prompt, None, text)
            }
            Message::Automatic(stamp, text) => {
                // Checked now, as a saved one is: never `/clear` for a message that cannot be sent.
                crate::compact_open::validate_prompt(text)?;
                let pending = PendingAuto { file: session.file.clone(), stamp, text: text.to_owned() };
                (PathBuf::new(), String::new(), Some(pending), text)
            }
        };
        if self.marks_read_only {
            return Err("Repair marks.json before starting a handover session.".into());
        }
        if let Some(why) = self.handover_continuing(&session.id) {
            return Err(why);
        }
        if self.recheck_tab_identity(tab).as_deref() != Some(session.id.as_str()) {
            return Err("The tab no longer runs this session, or it could not be verified.".into());
        }
        // Each tab's handover runs by itself, side by side with any in another tab: none takes the
        // front, and each writes only to its own tab through that tab's gate (see DESIGN.md,
        // "Decided: handovers in several tabs run side by side").
        let Some(t) = self.tabs.get_mut(tab) else { return Err("The tab was closed.".into()) };
        if t.in_place.is_some() {
            return Err("Another handover is already continuing in this tab.".into());
        }
        // Kept already, and from here until the first message is taken (or the handover stops
        // with a notice) marked as not yet opened: a crash in between offers it at the next
        // start instead of leaving it unmentioned among the kept ones.
        if pending_auto.is_none()
            && let crate::source::Source::Real(roots) = &self.source
        {
            claude_switch_core::compact::mark_unopened(roots, &saved)
                .map_err(|e| format!("Could not keep {} for recovery: {e}", saved.display()))?;
        }
        let now = Instant::now();
        let automatic = pending_auto.is_some();
        let target_card = t.handover_card.take();
        // With two tabs on one session the card (its checks and percent) may sit in the tab the
        // handover was asked from: it moves here, and no hidden copy stays behind there.
        let moved = target_card.filter(|c| c.source == session.id).or_else(|| {
            self.tabs
                .list
                .iter_mut()
                .filter(|o| o.id != tab)
                .find_map(|o| o.handover_card.take_if(|c| c.source == session.id))
        });
        for other in self.tabs.list.iter_mut().filter(|o| o.id != tab) {
            other.handover_card.take_if(|c| c.source == session.id);
        }
        let percent = moved.as_ref().and_then(|c| c.percent);
        let mut card = moved
            .filter(|c| automatic && c.failure.is_none() && c.current == Phase::Save)
            .unwrap_or_else(|| Card::new(&session.id, Phase::Save, now));
        card.percent = card.percent.or(percent);
        let Some(t) = self.tabs.get_mut(tab) else { return Err("The tab was closed.".into()) };
        if pending_auto.is_none() {
            card.saved_before_start(now);
        }
        t.in_place = Some(InPlace {
            from_session: session.id.clone(),
            from_name: from,
            name,
            prompt,
            saved,
            file_prompt: crate::compact_open::in_place_uses_file(text),
            cwd: session.cwd.clone(),
            basis,
            pending_auto,
            auto_basis: None,
            reused: false,
            stage: Stage::Clear,
            since: Instant::now(),
            // Automatic handovers keep the original at handover time so the new session can read
            // its transcript; periodic cleanup recycles it once the successor ends or hands over
            // again (owner, 2026-12-14). Manual handovers follow the dialog's box (default on).
            delete_original: !automatic,
            goal: claude_switch_core::goal::handover_goal(text),
            token: token(),
            seen: Seen { progress: Some(card), ..Seen::default() },
            linked: None,
        });
        self.ready_in_place_tab(tab);
        let text = if self.tabs.active == Some(tab) {
            "Continuing here: Claude Code clears the conversation, then gets the handover."
        } else {
            "Continuing in its tab: Claude Code clears the conversation, then gets the handover."
        };
        self.toast(text.into(), Instant::now());
        Ok(())
    }

    /// Readies the tab of a starting handover, wherever that tab is: the handover runs in it as a
    /// JSON tab's or a goal's reminder does, and the tab the user is working in stays in front
    /// (owner, 2026-12-03: a handover moved the user from the tab they were working in).
    pub(crate) fn ready_in_place_tab(&mut self, tab: u64) {
        // A JSON tab writes to its process: it needs neither Chat nor the front.
        if self.tabs.get(tab).is_some_and(|t| t.stream.is_some()) {
            return;
        }
        // Every write goes through the Chat gate, so Chat is on for this tab only, shown or not;
        // the saved default for new tabs stays as it was.
        self.set_tab_chat(tab, true);
        // In the tab in front, the keyboard may still be in the terminal drawer, where the skill
        // that started this handover was typed (Chat was already showing, so the call above
        // changed nothing): the gate writes nothing to that tab, not even the Enter of `/clear`,
        // while the drawer has it. A tab behind has no keyboard to take: the gate writes to it
        // whatever its drawer last had, and the user finds that drawer as they left it.
        // A tab behind gets the same once the user comes back to it while the job runs.
        let shown = self.tabs.active == Some(tab);
        let Some(t) = self.tabs.get_mut(tab) else { return };
        if let Some(job) = t.in_place.as_mut() {
            job.seen.front = Some(shown);
        }
        if shown && let Some(pane) = t.pane.as_mut() {
            pane.chat.release_drawer_focus();
        }
    }

    /// The notice title of a handover in tab `tab` that did not continue: "here" in the tab in
    /// front, its session's name otherwise (the user is in another tab).
    pub(crate) fn not_continued_title(&self, tab: u64, from_name: &str) -> String {
        if self.tabs.active == Some(tab) {
            "The handover did not continue here".into()
        } else {
            format!("The handover of \"{from_name}\" did not continue in its tab")
        }
    }

    /// What closing the window does to handovers continuing in tabs (`tab`: that tab's only).
    pub(crate) fn in_place_close_notes(&self, tab: Option<u64>) -> Vec<String> {
        let tabs = self.tabs.list.iter().filter(|t| tab.is_none_or(|id| t.id == id));
        tabs.filter_map(|t| t.in_place.as_ref()).map(InPlace::close_note).collect()
    }

    /// The handover's kept file is no longer one to offer at the next start: it was delivered,
    /// or it stopped and the notice names the file.
    pub(crate) fn in_place_settled(&self, job: &InPlace) {
        if let crate::source::Source::Real(roots) = &self.source {
            claude_switch_core::compact::mark_opened(roots, &job.saved);
        }
    }

    pub(crate) fn in_place_failed(&mut self, tab: u64, reason: &str) {
        let Some(mut job) = self.tabs.get_mut(tab).and_then(|t| t.in_place.take()) else { return };
        if job.seen.compact_in_place && matches!(job.stage, Stage::Prompt | Stage::Sending) {
            // Compaction already finished and re-armed the watcher; closing the tab or stopping
            // here only skips the follow-up continue message.
            return;
        }
        let mut card = job.seen.progress.clone().unwrap_or_else(|| Card::for_job(&job));
        let job_name = job.from_name.clone();
        let given = reason;
        // The gate can withdraw its own exact /clear without moving the user's keyboard focus.
        // Linked early (`in_place_link`) and stopped before the handover went on: the links go,
        // as if never made, and so does the `/rename` waiting for its first turn.
        if let Some(EarlyLink { new, earlier, earlier_coverage, before, after }) = &job.linked {
            if let Err(e) = self.refresh_marks() {
                self.error("Could not read session marks", e);
            }
            self.marks.undo_continuation(new, before, after);
            if self.marks.handed_over_to(&job.from_session).is_some_and(|to| to.eq_ignore_ascii_case(new)) {
                match earlier {
                    Some(to) => {
                        let _ = self.marks.set_handed_over_to(&job.from_session, to);
                        match earlier_coverage {
                            Some(cov) => {
                                let _ = self.marks.set_handed_over_coverage(&job.from_session, cov);
                            }
                            None => self.marks.clear_handed_over_coverage(&job.from_session),
                        }
                    }
                    None => self.marks.clear_handed_over_to(&job.from_session),
                }
            }
            self.marks_retries = crate::session_marks::MARKS_RETRIES + 1;
            self.save_marks();
            if let Some(t) = self.tabs.get_mut(tab)
                && t.cli_rename.as_ref().is_some_and(|r| r.after_handover && r.session.eq_ignore_ascii_case(new))
            {
                t.cli_rename = None;
                t.cli_rename_status = None;
            }
            self.rebuild_view();
        }
        // An automatic handover that stopped here asks next time (compaction is still off). One
        // that stopped before `/clear` only for something its tab behind showed (a draft, a
        // subagent's view, its terminal) is watched again instead, and the next waits for that
        // before a summary is paid for: the user, in another tab, could not see it (review C1).
        // One that stopped only because a JSON tab's Claude Code stayed busy waits for rest the
        // same way, in front too: its card already says where the handover is, and the dialog
        // on top of it was unwanted (owner, 2026-12-04).
        let automatic = job.pending_auto.is_some() || job.auto_basis.is_some() || job.seen.automatic_compact;
        let behind = self.tabs.active != Some(tab);
        let blocker = crate::view::chat::visible_blocker(given)
            .filter(|_| automatic && behind)
            .or_else(|| crate::view::chat::rest_blocker(given).filter(|_| automatic));
        // The user's own Cancel: nothing to ask about or retry by itself (it would pop straight back).
        // A destination change cancels in-flight work and re-arms immediately for the new choice
        // without downgrading the tab to ask-first.
        let dest_changed = given == crate::handover_progress::DESTINATION_CHANGED;
        let cancelled = dest_changed
            || given == crate::handover_progress::CANCELLED
            || given == crate::handover_progress::COMPACT_CANCELLED;
        if automatic {
            self.log_not_landed(tab, &job.from_session, given, Instant::now());
        }
        match blocker {
            Some((why, chat_off)) => self.auto_wait_after_blocker(tab, &job.from_session, why, chat_off),
            None if dest_changed => self.auto_retry(tab, &job.from_session),
            // An automatic one the user cancelled is watched again, asking first, but only once
            // the context has grown (`rollover::REGROW`): not at once (review M1).
            None if cancelled && automatic => self.auto_rearm_after_cancel(tab, &job.from_session),
            None if cancelled => {}
            None => self.auto_ask_again(tab, &job.from_session),
        }
        let mut reason = reason.to_owned();
        // A summary still in memory was paid for: keep it while it still covers the session,
        // unless the handover was cancelled because the user changed where it continues.
        if !dest_changed && let Some(pending) = &job.pending_auto {
            if !pending.current() {
                reason.push_str(", and the session changed after the summary was made, so it was not kept");
            } else if let crate::source::Source::Real(roots) = &self.source
                && let Err(why) = job.save_auto(roots)
            {
                if let Some(pending) = job.pending_auto.take() {
                    self.compact.unsaved.push((job.from_session.clone(), pending.text));
                    reason = format!("{reason}, and {why}; Switch will retry the save on exit");
                } else {
                    reason = format!("{reason}, and {why}");
                }
            }
        }
        self.in_place_settled(&job);
        // Stopped only for what its tab behind showed: the summary just saved is the next try's,
        // as long as the session stays as it saw it (review of C1: no second summary paid for).
        let kept = blocker.is_some() && !job.saved.as_os_str().is_empty();
        if let Some((file, stamp)) = job.auto_basis.clone().filter(|_| kept)
            && let Some(t) = self.tabs.get_mut(tab)
        {
            t.auto.kept = Some(crate::auto_handover::Kept {
                session: job.from_session.clone(),
                file,
                stamp,
                saved: job.saved.clone(),
                basis: job.basis,
                names: (job.from_name.clone(), job.name.clone()),
            });
        }
        let compact_in_place = job.seen.compact_in_place;
        let mut text = if dest_changed {
            "Cancelled: you changed where it continues.".to_owned()
        } else if compact_in_place {
            format!("Stopped because {reason}.")
        } else {
            failure_text(&reason, &job.saved)
        };
        // `/clear` ran, or may have: an empty session is no use, so the handover's first message
        // waits in the new session's message box for one Send (never sent by itself), now when
        // the tab shows that session, or once it does (`Offer`). That Send finishes it as the
        // handover (owner, 2026-12-01: no empty window after a handover).
        let may_have_cleared =
            !compact_in_place && (job.seen.clear_entered || crate::view::chat::clear_may_have_run(given));
        if compact_in_place
            && job.seen.clear_entered
            && !cancelled
            && let Some(t) = self.tabs.get_mut(tab)
        {
            // `/compact` already ran and may still finish after our timeout; watch for a late
            // `compact_boundary` so the watcher still re-arms and cleans up hook files.
            t.auto.late_compact = Some((job.from_session.clone(), job.seen.compact_floor));
        }
        let stopped = &mut self.compact.auto.stopped_after_clear;
        if automatic && may_have_cleared && !stopped.iter().any(|s| s.eq_ignore_ascii_case(&job.from_session)) {
            stopped.push(job.from_session.clone());
        }
        // The card's Open handover and Try again: the kept file, and a new start of it only while
        // the session was never cleared (nothing typed after a /clear can be sent twice so).
        card.saved = (!job.saved.as_os_str().is_empty()).then(|| job.saved.clone());
        // Never for an automatic summary (its coverage check lives in the automatic path only) nor
        // for one that no longer covers the session: /clear would lose the newer work.
        card.retry = (card.saved.is_some()
            && !may_have_cleared
            && !automatic
            && blocker.is_none()
            && given != TAB_CLOSED
            && !crate::view::chat::no_longer_covers(given))
        .then(|| crate::handover_progress::Retry {
            names: (job.from_name.clone(), job.name.clone()),
            basis: job.basis,
            delete: job.delete_original,
            transcript: self
                .by_id
                .get(&job.from_session)
                .and_then(|&i| self.sessions.get(i))
                .map(|s| s.file.clone())
                .or_else(|| {
                    let pane = self.tabs.get(tab)?.pane.as_ref()?;
                    let file = pane.verified_transcript()?;
                    (pane.pinned_id() == Some(job.from_session.as_str())).then(|| file.to_owned())
                })
                .and_then(|file| crate::auto_handover::stamp(&file).map(|at| (file, at))),
        });
        if !job.prompt.is_empty() && may_have_cleared && given != TAB_CLOSED {
            match self.offer_after_clear(tab, job) {
                Offered::InBox => text.push_str(
                    " The handover is in the message box: press Send to continue from it, as the handover.",
                ),
                Offered::Later => text.push_str(
                    " If the tab goes on to the new, empty session that /clear started, the handover waits in its message box for one Send. The original session is unchanged: reopen it from the session list to go back to it.",
                ),
                Offered::No => {}
            }
        }
        if blocker.is_some() {
            text.push_str(if kept {
                " Switch rolls this tab over by itself again once that is gone, with this handover while the session has not changed since; only then is a new summary made."
            } else {
                " Switch rolls this tab over by itself again once that is gone, and pays for no summary before."
            });
        }
        card.destination = self.tabs.get(tab).and_then(|t| t.pane.as_ref()?.pinned_id()).map(str::to_owned);
        card.stop(&text);
        if let Some(t) = self.tabs.get_mut(tab) {
            t.handover_card = Some(card);
        }
        if cancelled {
            let text = if dest_changed {
                "Cancelled: you changed where it continues."
            } else if compact_in_place {
                if automatic {
                    "Compaction cancelled. Switch will ask again later, once the context has grown."
                } else {
                    "Compaction cancelled."
                }
            } else if automatic {
                "Handover cancelled. Nothing was cleared. Switch will ask again later, once the context has grown."
            } else {
                "Handover cancelled. Nothing was cleared."
            };
            self.toast(text.into(), Instant::now());
            return;
        }
        let title = self.not_continued_title(tab, &job_name);
        self.warn(&title, text);
    }

    /// The tab followed Claude Code to the new session after `/clear`: the new session is linked
    /// as the old one's continuation and named, and its `/rename` waits for its first turn, now
    /// rather than once the first message is taken, so a crash in between keeps the chain (the
    /// links are saved in marks.json, the `/rename` with the saved tabs). A handover that stops
    /// before it goes on takes them back (`in_place_failed`).
    pub(crate) fn in_place_link(&mut self, tab: u64, new: &str) {
        let Some(job) = self.tabs.get(tab).and_then(|t| t.in_place.as_ref()) else { return };
        if job.linked.is_some() {
            return;
        }
        let (from_session, from_name, name) = (job.from_session.clone(), job.from_name.clone(), job.name.clone());
        if let Err(e) = self.refresh_marks() {
            self.error("Could not read session marks", e);
        }
        let earlier = self.marks.handed_over_to(&from_session).map(str::to_owned);
        let earlier_coverage = self.marks.handed_over_coverage(&from_session);
        let before = self.marks.continuation_marks(new);
        let (after, _) = self.link_continuation(tab, new, (&from_session, &from_name, &name), false);
        if let Some(job) = self.tabs.get_mut(tab).and_then(|t| t.in_place.as_mut()) {
            if let Some(card) = &mut job.seen.progress {
                card.advance(Phase::Send, Instant::now());
                card.destination = Some(new.to_owned());
            }
            job.linked = Some(EarlyLink { new: new.to_owned(), earlier, earlier_coverage, before, after });
        }
    }

    /// Marks `new` as the continuation of `from`, named `name`, saves marks.json, and queues
    /// Claude Code's own `/rename` for the new session's first turn (once). With `move_pin`
    /// (the handover is done) a pin of `from` moves to `new` in the same save.
    fn link_continuation(
        &mut self,
        tab: u64,
        new: &str,
        (from, from_name, name): (&str, &str, &str),
        move_pin: bool,
    ) -> (ContinuationMarks, Option<crate::delete::HandoverDeleteProof>) {
        let account = self.tabs.get(tab).and_then(|t| t.account.clone());
        let cwd = self.tabs.get(tab).and_then(|t| t.in_place.as_ref()).map(|j| j.cwd.clone());
        // Where the tab found or awaits it: the session's records may name another folder than
        // the one Claude Code runs in, whose project folder it writes to (owner, 2026-12-07).
        let found = self.tabs.get(tab).and_then(|t| t.pane.as_ref()?.transcript_of(new));
        let file = found.or_else(|| self.by_id.get(new).map(|&i| self.sessions[i].file.clone())).or_else(|| {
            let acct = account.as_deref().unwrap_or(self.config.current.as_str());
            claude_switch_core::account(&self.config, acct)
                .ok()
                .zip(cwd)
                .map(|(a, cwd)| crate::view::handover_transcript(&a.cli_dir, &cwd, new))
        });
        // The pin is judged as saved, not as this window last saw it: another window may have
        // pinned or unpinned the old session since. A file that cannot be read is reported by
        // the save below as well.
        if move_pin && let Err(e) = self.refresh_marks() {
            self.error("Could not save session marks", e);
        }
        self.marks.set_handover_from(new, from_name);
        self.marks.set_parent(new, from);
        if move_pin {
            let percent = self.tabs.get(tab).and_then(|t| t.in_place.as_ref()?.seen.progress.as_ref()?.percent);
            self.marks.complete_handover(new, from, percent);
        }
        let (coverage, prompt_nonempty) = self
            .tabs
            .get(tab)
            .and_then(|t| t.in_place.as_ref())
            .map(|job| {
                let skill_tail = job.seen.original.is_some_and(|s| s.allows_skill_tail());
                let cov = job
                    .seen
                    .source_digest
                    .as_ref()
                    .filter(|d| d.covered_bytes == job.basis)
                    .map(|d| d.bind(new, skill_tail))
                    .or_else(|| {
                        if job.seen.source_digest.is_some() {
                            None
                        } else {
                            let from_file = job
                                .auto_basis
                                .as_ref()
                                .map(|(f, _)| f.as_path())
                                .or_else(|| self.by_id.get(from).map(|&i| self.sessions[i].file.as_path()))?;
                            claude_switch_core::handed_over::Coverage::capture(from_file, job.basis, new, skill_tail)
                        }
                    })
                    .map(|c| c.for_prompt(&job.prompt));
                (cov, !job.prompt.is_empty())
            })
            .unwrap_or((None, false));
        self.marks.set_handed_over_to(from, new);
        match &coverage {
            Some(cov) => {
                let _ = self.marks.set_handed_over_coverage(from, cov);
            }
            None => self.marks.clear_handed_over_coverage(from),
        }
        if let Some(file) = &file {
            let given = self.hands_on_given_name(from, from_name, name);
            self.marks.carry_name(new, file, name, given);
        }
        // A pinned session's pin moves to its continuation, whether or not the old one is
        // deleted: with the link, never without it, and in the same save (the file never has
        // the pin on neither session). Only when the handover is done: a link made earlier
        // (`in_place_link`) that is taken back has moved no pin.
        if move_pin && self.marks.handed_over_to(from).is_some_and(|to| to.eq_ignore_ascii_case(new)) {
            self.move_pin(from, new, file.as_deref().unwrap_or(Path::new("")));
        }
        // The session is continued: nothing would set these links again, so a failed save keeps
        // them and tries again (and any later save writes them).
        self.marks_retries = crate::session_marks::MARKS_RETRIES + 1;
        // A save may take a concurrent window's edit. Only the values we wrote are ours to undo.
        let installed = self.marks.continuation_marks(new);
        self.save_marks();
        // Claude Code's own name follows (item 39): `/rename` at the next idle prompt, through the
        // Chat view's slash gate, once the first message has gone.
        if let Some(t) = self.tabs.get_mut(tab)
            && !t.cli_rename.as_ref().is_some_and(|r| r.session.eq_ignore_ascii_case(new))
        {
            t.cli_rename = Some(crate::tabs::CliRename::after_handover(new, name));
            t.cli_rename_status = Some("Waiting for the handover's first turn.");
        }
        let proof = if prompt_nonempty
            && let (Some(coverage), Some(successor_file)) = (coverage, file)
            && let Some(expected_prompt_digest) = coverage.prompt_digest.clone()
        {
            Some(crate::delete::HandoverDeleteProof {
                coverage,
                successor_id: new.to_owned(),
                successor_file,
                expected_prompt_digest,
            })
        } else {
            None
        };
        (installed, proof)
    }

    /// The first message was taken: link the new session as the old one's continuation.
    pub(crate) fn in_place_done(&mut self, tab: u64, new: &str) {
        let Some(job) = self.tabs.get(tab).and_then(|t| t.in_place.as_ref()) else { return };
        let (from_session, from_name, name) = (job.from_session.clone(), job.from_name.clone(), job.name.clone());
        let (_, proof) = self.link_continuation(tab, new, (&from_session, &from_name, &name), true);
        let Some(job) = self.tabs.get_mut(tab).and_then(|t| t.in_place.take()) else { return };
        if let Some(t) = self.tabs.get_mut(tab) {
            t.handover_card.take_if(|c| c.source == job.from_session);
        }
        // The goal Switch keeps for the old session goes on in the new one, counter at nought.
        let told = claude_switch_core::goal::Handover { goal: job.goal.clone(), prompt: job.prompt.clone() };
        self.carry_goal(&job.from_session, new, tab, Some(&told));
        self.in_place_settled(&job);
        self.rebuild_view();
        let text = if self.tabs.active == Some(tab) {
            "Handed over: this tab continues from the summary.".to_owned()
        } else {
            format!("Handed over: \"{}\" continues from the summary in its tab.", job.from_name)
        };
        self.toast(text, Instant::now());
        if job.delete_original {
            // What the summary covered at most: turns past its basis keep the original.
            let covered = job.seen.original.or(Some(crate::auto_handover::Stamp::covered_to(job.basis)));
            self.delete_after_in_place(tab, (&job.from_session, covered), &job.from_name, new, proof);
        }
    }

    /// In-place `/compact` finished (`compact_boundary` recorded in the same session's JSONL):
    /// no successor, divider, or link applies; re-arm the auto-handover watcher for this session.
    /// Automatic compactions then send one short continue message through the usual Chat gate;
    /// manual compactions finish here without sending anything.
    pub(crate) fn in_place_compacted(&mut self, tab: u64, now: Instant) {
        let Some((from_session, from_name, automatic, prev_floor, token)) = self.tabs.get(tab).and_then(|t| {
            let job = t.in_place.as_ref()?;
            Some((
                job.from_session.clone(),
                job.from_name.clone(),
                job.seen.automatic_compact,
                job.seen.compact_floor,
                job.token,
            ))
        }) else {
            return;
        };
        let post_context = self.tabs.get(tab).and_then(|t| t.pane.as_ref()?.chat_info().effective_context());
        let floor = self
            .tabs
            .get(tab)
            .and_then(|t| t.pane.as_ref())
            .map(crate::view::chat::goal::transcript_end)
            .unwrap_or(prev_floor);
        if let Some(t) = self.tabs.get_mut(tab) {
            if let Some(pane) = t.pane.as_mut() {
                pane.chat.finish_job_compact(token);
            }
            t.auto.rearm_after_compact(&from_session, floor, post_context);
        }
        // Remove any outstanding rollover hook files (line/ask/force) written before `/compact` so
        // an old instruction cannot fire inside the freshly compacted session (also covers manual
        // compaction, which bypasses `auto_handover_for`).
        self.forget_rollover_hints(&from_session);
        if automatic {
            if let Some(job) = self.tabs.get_mut(tab).and_then(|t| t.in_place.as_mut()) {
                job.stage = Stage::Prompt;
                job.since = now;
                job.prompt = COMPACT_CONTINUE.to_owned();
                job.seen.compact_floor = floor;
                job.seen.entered = false;
                job.seen.prompt_retried = true;
                if let Some(card) = &mut job.seen.progress {
                    card.advance(crate::handover_progress::Phase::Continue, now);
                }
            }
            return;
        }
        self.finish_compact_in_place(tab, &from_session, &from_name, now);
    }

    fn finish_compact_in_place(&mut self, tab: u64, from_session: &str, from_name: &str, now: Instant) {
        if let Some(t) = self.tabs.get_mut(tab) {
            t.in_place = None;
            t.handover_card.take_if(|c| c.source == from_session);
        }
        let text = if self.tabs.active == Some(tab) {
            "Compacted: this tab continues in the same session.".to_owned()
        } else {
            format!("Compacted: \"{from_name}\" continues in the same session.")
        };
        self.toast(text, now);
    }

    /// The follow-up continue message after an automatic compaction was entered through the gate.
    pub(crate) fn in_place_compact_continued(&mut self, tab: u64, now: Instant) {
        let Some((from_session, from_name)) = self
            .tabs
            .get(tab)
            .and_then(|t| t.in_place.as_ref())
            .map(|job| (job.from_session.clone(), job.from_name.clone()))
        else {
            return;
        };
        self.finish_compact_in_place(tab, &from_session, &from_name, now);
    }

    /// Compaction finished and the watcher is already re-armed, but the follow-up continue message
    /// could not be sent (user typed something, or the gate refused/failed). Note it on the card
    /// and do not retry in a loop or downgrade the tab to ask-first.
    pub(crate) fn in_place_compact_continue_skipped(&mut self, tab: u64, reason: &str) {
        let Some(job) = self.tabs.get_mut(tab).and_then(|t| t.in_place.take()) else { return };
        let mut card = job.seen.progress.clone().unwrap_or_else(|| Card::for_job(&job));
        card.destination = self.tabs.get(tab).and_then(|t| t.pane.as_ref()?.pinned_id()).map(str::to_owned);
        card.stop(&format!("Compacted in place, but {reason}."));
        if let Some(t) = self.tabs.get_mut(tab) {
            t.handover_card = Some(card);
        }
    }

    /// The original of a handover that continued here, once the tab follows the new session:
    /// deleted, unless it is not the one the tab left (or still runs, is open, is pinned).
    /// Claude Code may write the new transcript only after the first message, later than the
    /// Enter that finished the handover: until the tab shows it, the request waits on the tab
    /// (`DeleteAfter`, `delete_after_tick`). `original`: the old transcript as the handover last
    /// covered it, when that was taken earlier (an `Offer`'s); one that changed since is kept.
    pub(crate) fn delete_after_in_place(
        &mut self,
        tab: u64,
        (old, original): (&str, Option<crate::auto_handover::Stamp>),
        title: &str,
        new: &str,
        proof: Option<crate::delete::HandoverDeleteProof>,
    ) {
        if old.eq_ignore_ascii_case(new) {
            let why = "the tab does not show that it follows the new session.".into();
            self.report_delete(Instant::now(), title, crate::delete::Deleted::Kept(why), Some(AFTER));
            return;
        }
        let current = self.original_stamp(old);
        let stamp = original.or(current);
        if stamp.is_none() || proof.is_none() {
            let why = "its transcript could not be verified.".into();
            self.report_delete(Instant::now(), title, crate::delete::Deleted::Kept(why), Some(AFTER));
            return;
        }
        let delivered = proof.as_ref().is_some_and(|p| {
            p.successor_file.is_file()
                && claude_switch_core::handed_over::prompt_delivered(&p.successor_file, &p.expected_prompt_digest)
        });
        let ready_now = self.tabs.get(tab).is_some_and(|t| follows(t, new) && (delivered || !t.term.running()));
        if ready_now {
            let (old, title, new) = (old.to_owned(), title.to_owned(), new.to_owned());
            // The same check as a waiting request's, at once (V2-N1).
            return self
                .finish_delete_after(DeleteAfter { old, title, new, stamp, proof, since: Instant::now() }, Ok(()));
        }
        let (old, title, new) = (old.to_owned(), title.to_owned(), new.to_owned());
        let request = DeleteAfter { old, title, new, stamp, proof, since: Instant::now() };
        match self.tabs.get_mut(tab) {
            Some(t) => t.delete_after = Some(request),
            None => self.finish_delete_after(request, Err("its tab was closed.".into())),
        }
    }

    /// The transcript of the listed session `id`, as it is now.
    pub(crate) fn original_stamp(&self, id: &str) -> Option<crate::auto_handover::Stamp> {
        self.by_id.get(id).and_then(|&i| crate::auto_handover::stamp(&self.sessions[i].file))
    }

    /// The listed session `id` holds no more conversation than at `stamp`: unchanged, or only
    /// bookkeeping appended (Claude Code writes a `cost-state` record to the old transcript at
    /// `/clear`, which made every in-place original "changed" and kept it as a duplicate).
    pub(crate) fn original_unchanged(&self, id: &str, stamp: crate::auto_handover::Stamp) -> bool {
        self.by_id.get(id).is_some_and(|&i| {
            let file = &self.sessions[i].file;
            if stamp.allows_skill_tail() {
                crate::auto_handover::covers_skill_tail(file, stamp)
            } else {
                crate::auto_handover::covers(file, stamp)
            }
        })
    }

    /// A waiting "Delete the original afterwards" (`DeleteAfter`): done once the tab shows that it
    /// follows the new session and the original is unchanged since the handover finished; kept,
    /// with a notice, when the tab ends or goes on elsewhere first, or after `DELETE_WAIT`.
    pub(crate) fn delete_after_tick(&mut self, now: Instant) -> bool {
        let demo = self.source.is_demo();
        let mut due = Vec::new();
        for t in &self.tabs.list {
            let Some(request) = &t.delete_after else { continue };
            let pin = t.pane.as_ref().and_then(|pane| pane.pinned_id());
            let outcome = if follows(t, &request.new) {
                let waiting_for_delivery = t.term.running()
                    && now < request.since + DELETE_WAIT
                    && request.proof.as_ref().is_some_and(|p| {
                        !p.successor_file.is_file()
                            || !claude_switch_core::handed_over::prompt_delivered(
                                &p.successor_file,
                                &p.expected_prompt_digest,
                            )
                    });
                if waiting_for_delivery {
                    continue;
                }
                Ok(())
            } else if !t.term.running() && !demo {
                Err("the tab's program ended before it showed the new session.")
            } else if pin.is_some_and(|pin| !pin.eq_ignore_ascii_case(&request.new)) {
                Err("the tab went on to another session.")
            } else if now >= request.since + DELETE_WAIT {
                Err("the tab does not show that it follows the new session.")
            } else {
                continue;
            };
            due.push((t.id, outcome));
        }
        let changed = !due.is_empty();
        for (id, outcome) in due {
            let Some(request) = self.tabs.get_mut(id).and_then(|t| t.delete_after.take()) else { continue };
            self.finish_delete_after(request, outcome.map_err(str::to_owned));
        }
        changed
    }

    /// The tab of a waiting "Delete the original afterwards" is closed: the original is kept.
    pub(crate) fn delete_after_dropped(&mut self, tab: u64) {
        if let Some(request) = self.tabs.get_mut(tab).and_then(|t| t.delete_after.take()) {
            self.finish_delete_after(request, Err("its tab was closed before it showed the new session.".into()));
        }
    }

    fn finish_delete_after(&mut self, request: DeleteAfter, outcome: Result<(), String>) {
        let DeleteAfter { old, title, stamp, proof, .. } = request;
        let now = Instant::now();
        match outcome {
            Ok(()) => {
                let (Some(stamp), Some(proof)) = (stamp, proof) else {
                    self.report_delete(
                        now,
                        &title,
                        crate::delete::Deleted::Kept("its transcript could not be verified.".into()),
                        Some(AFTER),
                    );
                    return;
                };
                if !self.original_unchanged(&old, stamp) {
                    self.report_delete(
                        now,
                        &title,
                        crate::delete::Deleted::Kept("the original changed after the handover.".into()),
                        Some(AFTER),
                    );
                    return;
                }
                let canonical = self.by_id.get(&old).and_then(|&i| std::fs::canonicalize(&self.sessions[i].file).ok());
                let guard = crate::delete::DeleteGuard {
                    canonical,
                    coverage: Some(stamp),
                    handover_proof: Some(proof),
                    ..Default::default()
                };
                self.start_delete_guarded(now, &old, title, true, Some(AFTER), guard);
            }
            Err(why) => self.report_delete(now, &title, crate::delete::Deleted::Kept(why), Some(AFTER)),
        }
    }
}

/// The lead of the notice about the original's deletion.
const AFTER: &str = "The handover continued here.";

/// The tab shows, verified, that it runs `new`.
fn follows(t: &crate::tabs::Tab, new: &str) -> bool {
    t.resume_id.as_deref().or(t.session.as_deref()).is_some_and(|id| id.eq_ignore_ascii_case(new))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crash_review_automatic_summary_is_recoverable_when_prepared_for_clear() {
        let folder = crate::testing::Scratch::created("auto-save-before-clear");
        let roots = claude_switch_core::Roots { home: folder.join("home"), appdata: folder.join("appdata") };
        let snapshot = folder.join("transcript.jsonl");
        std::fs::write(&snapshot, "{}\n").unwrap();
        let now = Instant::now();
        let text = format!("## Goal\n\n{}", "Keep the evidence. ".repeat(6000));
        let mut job = InPlace {
            from_session: "old".into(),
            from_name: "Old".into(),
            name: "Old".into(),
            prompt: String::new(),
            saved: PathBuf::new(),
            file_prompt: true,
            cwd: folder.to_path_buf(),
            basis: 0,
            pending_auto: Some(PendingAuto {
                file: snapshot.clone(),
                stamp: crate::auto_handover::stamp(&snapshot).unwrap(),
                text: text.clone(),
            }),
            auto_basis: None,
            reused: false,
            stage: Stage::Clear,
            since: now,
            delete_original: false,
            goal: None,
            token: token(),
            seen: Seen::default(),
            linked: None,
        };
        assert!(claude_switch_core::compact::list(&roots, "old").unwrap().is_empty());
        assert!(!failure_text("the prompt was busy", &job.saved).contains("is saved at"));
        job.save_auto(&roots).unwrap();
        assert_eq!(claude_switch_core::compact::unopened(&roots).unwrap(), [("old".into(), job.saved.clone())]);
        claude_switch_core::compact::release_owner(&roots);
        assert_eq!(std::fs::read_to_string(&job.saved).unwrap(), text);
        assert_eq!(claude_switch_core::compact::unopened(&roots).unwrap(), [("old".into(), job.saved.clone())]);
        assert!(job.prompt.starts_with("Read the handover file"));
        job.save_auto(&roots).unwrap();
        assert_eq!(claude_switch_core::compact::list(&roots, "old").unwrap(), [job.saved]);
    }

    #[test]
    fn a_job_holds_a_rename_only_for_its_own_new_session() {
        let mut job = InPlace {
            from_session: "old".into(),
            from_name: "Old".into(),
            name: "Old".into(),
            prompt: String::new(),
            saved: PathBuf::new(),
            file_prompt: true,
            cwd: PathBuf::new(),
            basis: 0,
            pending_auto: None,
            auto_basis: None,
            reused: false,
            stage: Stage::Clear,
            since: Instant::now(),
            delete_original: false,
            goal: None,
            token: token(),
            seen: Seen::default(),
            linked: None,
        };
        assert!(job.may_target("new"), "not known yet: it may be");
        job.seen.destination = Some("other".into());
        assert!(!job.may_target("new"), "another handover's job");
        assert!(job.may_target("OTHER"));
    }

    #[test]
    fn each_step_has_its_own_deadline_and_reason() {
        let now = Instant::now();
        let mut job = InPlace {
            from_session: "a".into(),
            from_name: "A".into(),
            name: "A · continued".into(),
            prompt: "## Goal".into(),
            saved: PathBuf::from("h.md"),
            file_prompt: false,
            cwd: PathBuf::from("."),
            basis: 0,
            pending_auto: None,
            auto_basis: None,
            reused: false,
            stage: Stage::Clear,
            since: now,
            delete_original: false,
            goal: None,
            token: token(),
            seen: Seen::default(),
            linked: None,
        };
        assert_eq!(job.deadline(), now + CLEAR_WAIT);
        job.stage = Stage::Follow;
        assert_eq!(job.deadline(), now + FOLLOW_WAIT);
        assert!(job.timeout_reason().contains("follow"));
        job.stage = Stage::Prompt;
        assert_eq!(job.deadline(), now + PROMPT_WAIT);
    }

    #[test]
    fn a_handover_in_place_is_its_own_first_message_up_to_the_limit_and_read_from_its_file_above() {
        use crate::{source::Source, tabs::NewTab, term::Term};
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        st.apply_scan(crate::demo::scan(&st.config));
        let session = st.sessions[0].clone();
        let new = NewTab { label: "t".into(), color: [0; 3], session: Some(session.id.clone()), account: None };
        let tab = st.tabs.open(new, Term::empty((8, 4)));
        st.tabs.get_mut(tab).unwrap().resume_id = Some(session.id.clone());
        let saved = PathBuf::from("C:/handover/a-1.md");
        let mut start = |text: &str| {
            st.tabs.get_mut(tab).unwrap().in_place = None;
            let names = ("Old".to_owned(), "Old".to_owned());
            st.continue_in_place(tab, &session, names, text, (saved.clone(), 0))?;
            Ok::<_, String>(st.tabs.get(tab).unwrap().in_place.as_ref().unwrap().prompt.clone())
        };
        // Up to the in-place limit, the text itself goes through the input, also above a new
        // process's command-line limit: a file would need a Read the session may ask for.
        let fits = "## Goal\n\nKeep going.\n".repeat(2000);
        assert!(crate::compact_open::uses_file(&fits) && !crate::compact_open::in_place_uses_file(&fits));
        assert_eq!(start(&fits).unwrap(), fits);
        // Longer still, the file is read instead.
        let long = "## Goal\n\nKeep going.\n".repeat(5000);
        assert!(crate::compact_open::in_place_uses_file(&long));
        let prompt = start(&long).unwrap();
        assert!(prompt.starts_with("Read the handover file at") && prompt.contains("a-1.md"), "{prompt}");
        assert!(start("/clear").is_err());
    }

    #[test]
    fn a_failed_save_keeps_the_continuation_marks_and_tries_again() {
        use crate::{source::Source, tabs::NewTab, term::Term};
        use claude_switch_core::{Roots, marks::Marks};
        let scratch = crate::testing::Scratch::new("cs-in-place-marks");
        let root = scratch.to_path_buf();
        let _ = std::fs::remove_dir_all(&root);
        let roots = Roots { home: root.join("home"), appdata: root.join("appdata") };
        let mut st = AppState::new(Source::Real(roots.clone()), None, Default::default());
        let file = roots.config_file().with_file_name("marks.json");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        // Another window leaves the file unreadable: the save refuses.
        std::fs::write(&file, b"{\"sessions\":1}").unwrap();
        let (old, new) = ("aaaaaaaa-0000-4000-8000-000000000001", "bbbbbbbb-0000-4000-8000-000000000002");
        let blank = NewTab { label: "t".into(), color: [0; 3], session: None, account: None };
        let tab = st.tabs.open(blank, Term::empty((8, 4)));
        let now = Instant::now();
        st.tabs.get_mut(tab).unwrap().in_place = Some(InPlace {
            from_session: old.into(),
            from_name: "Old".into(),
            name: "Old · continued".into(),
            prompt: "## Goal".into(),
            saved: PathBuf::from("h.md"),
            file_prompt: false,
            cwd: PathBuf::from("."),
            basis: 0,
            pending_auto: None,
            auto_basis: None,
            reused: false,
            stage: Stage::Sending,
            since: now,
            delete_original: false,
            goal: None,
            token: token(),
            seen: Seen::default(),
            linked: None,
        });
        st.in_place_done(tab, new);
        assert!(st.info.is_some(), "the failure is reported");
        assert_eq!(st.marks.handed_over_to(old), Some(new), "kept in memory, not rolled back");
        assert_eq!(st.marks.parent(new), Some(old));
        assert!(st.marks_flush_at.is_some(), "and tried again");
        // Each retry that fails schedules the next, a bounded number of times.
        for _ in 0..crate::session_marks::MARKS_RETRIES {
            assert!(!st.save_marks());
            assert!(st.marks_flush_at.is_some());
        }
        assert!(!st.save_marks());
        assert!(st.marks_flush_at.is_none(), "then it waits for the next save or the exit");
        assert_eq!(st.marks.handed_over_to(old), Some(new), "still kept for that save");
        std::fs::write(&file, b"{\"otherWindow\":true}").unwrap();
        assert!(st.save_marks(), "the next save writes them, merged with the other window's");
        let disk = Marks::load(&roots).unwrap();
        assert_eq!((disk.handed_over_to(old), disk.parent(new)), (Some(new), Some(old)));
        assert_eq!(disk.handover_from(new), Some("Old"));
        assert!(std::fs::read_to_string(&file).unwrap().contains("otherWindow"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_handover_continuing_in_place_stays_marked_unopened_until_it_is_delivered_or_stops() {
        use crate::{source::Source, tabs::NewTab, term::Term};
        use claude_switch_core::{Roots, compact};
        let scratch = crate::testing::Scratch::new("cs-in-place-unopened");
        let root = scratch.to_path_buf();
        let roots = Roots { home: root.join("home"), appdata: root.join("appdata") };
        let mut st = AppState::new(Source::Real(roots.clone()), None, Default::default());
        let (old, new) = ("aaaaaaaa-0000-4000-8000-000000000001", "bbbbbbbb-0000-4000-8000-000000000002");
        let blank = NewTab { label: "t".into(), color: [0; 3], session: None, account: None };
        let tab = st.tabs.open(blank, Term::empty((8, 4)));
        let start = |st: &mut AppState, text: &str| {
            // As `continue_in_place` leaves it: kept, marked, and the tab's job names the file.
            let saved = compact::save(&roots, old, text).unwrap();
            compact::mark_unopened(&roots, &saved).unwrap();
            st.tabs.get_mut(tab).unwrap().in_place = Some(InPlace {
                from_session: old.into(),
                from_name: "Old".into(),
                name: "Old · continued".into(),
                prompt: text.into(),
                saved: saved.clone(),
                file_prompt: false,
                cwd: PathBuf::from("."),
                basis: 0,
                pending_auto: None,
                auto_basis: None,
                reused: false,
                stage: Stage::Sending,
                since: Instant::now(),
                delete_original: false,
                linked: None,
                goal: None,
                token: crate::handover_in_place::token(),
                seen: Default::default(),
            });
            saved
        };
        // A crash now (nothing below runs) finds it at the next start.
        let first = start(&mut st, "## Goal\n\nFirst.");
        assert_eq!(compact::unopened(&roots).unwrap(), [(old.to_owned(), first.clone())]);
        // The first message was taken: delivered, kept, no longer offered.
        st.in_place_done(tab, new);
        assert!(compact::unopened(&roots).unwrap().is_empty() && first.is_file());
        // One that stops says where the file is and is not offered again either.
        let second = start(&mut st, "## Goal\n\nSecond.");
        assert_eq!(compact::unopened(&roots).unwrap(), [(old.to_owned(), second.clone())]);
        st.in_place_failed(tab, "it did");
        assert!(compact::unopened(&roots).unwrap().is_empty() && second.is_file());
        // One that ends with its tab being closed (the window goes on) is kept, not left marked
        // for a start that never comes while this window runs.
        let third = start(
            &mut st,
            "## Goal

Third.",
        );
        assert_eq!(compact::unopened(&roots).unwrap(), [(old.to_owned(), third.clone())]);
        st.close_tab_now(tab);
        assert!(compact::unopened(&roots).unwrap().is_empty() && third.is_file());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn continue_in_place_itself_marks_the_kept_handover_unopened_only_once_it_goes_on() {
        use crate::{source::Source, tabs::NewTab, term::Term};
        use claude_switch_core::{Roots, compact};
        let scratch = crate::testing::Scratch::new("cs-in-place-marks-unopened");
        let root = scratch.to_path_buf();
        let roots = Roots { home: root.join("home"), appdata: root.join("appdata") };
        let mut st = AppState::new(Source::Real(roots.clone()), None, Default::default());
        let session = crate::demo::scan(&st.config).sessions[0].clone();
        // A tab that really runs a program (a shell), so that its identity can be rechecked.
        let shell = claude_switch_core::launch::shell(&std::env::temp_dir());
        std::fs::create_dir_all(&root).unwrap();
        let term = Term::spawn(&crate::term::command(&shell), (80, 24), || {}).unwrap();
        let new = NewTab { label: "t".into(), color: [0; 3], session: Some(session.id.clone()), account: None };
        let tab = st.tabs.open(new, term);
        st.tabs.get_mut(tab).unwrap().resume_id = Some(session.id.clone());
        let names = || ("Old".to_owned(), "Old".to_owned());
        // Kept and opened (as a saved handover is once reviewed): not offered at the next start.
        let saved = compact::save(&roots, &session.id, "## Goal\n\nKeep going.").unwrap();
        compact::mark_opened(&roots, &saved);
        assert!(compact::unopened(&roots).unwrap().is_empty());
        // One that is refused before it starts is not marked.
        assert!(st.continue_in_place(tab, &session, names(), "/clear", (saved.clone(), 0)).is_err());
        assert!(compact::unopened(&roots).unwrap().is_empty());
        let marker = saved.with_extension("unopened");
        std::fs::create_dir(&marker).unwrap();
        assert!(st.continue_in_place(tab, &session, names(), "## Goal", (saved.clone(), 0)).is_err());
        assert!(st.tabs.get(tab).unwrap().in_place.is_none(), "no /clear without crash recovery");
        std::fs::remove_dir(marker).unwrap();
        // It starts: `continue_in_place` itself marks the file, so a crash from here finds it.
        st.continue_in_place(tab, &session, names(), "## Goal\n\nKeep going.", (saved.clone(), 0)).unwrap();
        assert_eq!(compact::unopened(&roots).unwrap(), [(session.id.clone(), saved)]);
        st.tabs.list.clear();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_new_tab_setting_or_another_account_means_no_in_place_target() {
        use crate::{source::Source, tabs::NewTab, term::Term};
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        let new = NewTab { label: "t".into(), color: [0; 3], session: Some("s".into()), account: Some("main".into()) };
        let tab = st.tabs.open(new, Term::empty((8, 4)));
        assert_eq!(st.in_place_target("s", None, None), None, "no Chat pane, not running");
        let _ = tab;
        st.config.compact.new_tab = true;
        assert_eq!(st.in_place_target("s", Some("main"), None), None);
    }

    /// Two tabs on one session (review of the progress card, 2026-12-04): the handover continues in
    /// the tab it was asked from when that tab can take it, and wherever it continues the card with
    /// its checks and percent moves there, with no hidden copy left in the other tab. Nothing is
    /// deleted on the way: the original stays until the tab follows the new session.
    #[test]
    fn two_tabs_on_one_session_continue_from_the_source_and_move_its_card() {
        use std::sync::Arc;

        use claude_switch_stream::child::Link;
        use claude_switch_stream::fake::Fake;

        use crate::{source::Source, tabs::NewTab, term::Term};
        let mut st = AppState::new(Source::Demo, Some(false), Default::default());
        st.apply_scan(crate::demo::scan(&st.config));
        let session = st.sessions[0].clone();
        let root = crate::testing::unique("cs-two-tabs-in-place");
        let open = |st: &mut AppState| {
            let mut term = Term::empty((8, 4));
            let link: Arc<dyn Link + Sync> = Arc::new(Fake::new());
            term.program = Some(link);
            let new = NewTab { label: "t".into(), color: [0; 3], session: Some(session.id.clone()), account: None };
            let id = st.tabs.open(new, term);
            let pane = st.new_session_pane(crate::view::model::Source::File(root.join("t.jsonl")), root.clone());
            let tab = st.tabs.get_mut(id).unwrap();
            tab.pane = Some(pane);
            tab.resume_id = Some(session.id.clone());
            id
        };
        let first = open(&mut st);
        let source = open(&mut st);
        assert_eq!(st.in_place_target(&session.id, None, None), Some(first), "without a source: the first tab");
        assert_eq!(st.in_place_target(&session.id, None, Some(source)), Some(source));
        // A source that cannot take it gives way to one that can.
        assert_eq!(st.in_place_target(&session.id, None, Some(999)), Some(first));

        // The source tab holds the automatic card: its checks and percent.
        let card = |phase| {
            let mut card = Card::new(&session.id, Phase::Summary, Instant::now());
            card.percent = Some(71);
            card.done.push((Phase::Background, None));
            card.advance(phase, Instant::now());
            card
        };
        st.tabs.get_mut(source).unwrap().handover_card = Some(card(Phase::Save));
        assert_eq!(st.handover_source_tab(&session.id), Some(source), "the tab with the card");
        let names = || ("Old".to_owned(), "Old".to_owned());
        let stamp = crate::auto_handover::Stamp::covered_to(0);
        // Continued in the other tab (as a pipe request may land): the card moves with everything.
        st.continue_auto_in_place(
            first,
            &session,
            names(),
            "## Goal

Keep going.",
            0,
            stamp,
        )
        .unwrap();
        assert!(st.tabs.get(source).unwrap().handover_card.is_none(), "no hidden card left in the source");
        let job = st.tabs.get(first).unwrap().in_place.as_ref().unwrap();
        let moved = job.seen.progress.as_ref().unwrap();
        assert_eq!(moved.percent, Some(71));
        assert!(moved.done.iter().any(|(p, _)| *p == Phase::Background), "the earlier checks stay");
        assert_eq!(moved.current, Phase::Save);
        assert!(
            !job.delete_original && job.stage == Stage::Clear,
            "automatic handover keeps the original until successor is done"
        );
        assert!(st.sessions.iter().any(|s| s.id == session.id));
        // Only one handover of the session: the source tab cannot start a second one.
        st.tabs.get_mut(source).unwrap().handover_card = Some(card(Phase::Save));
        let saved = PathBuf::from("C:/handover/a-1.md");
        assert!(st.continue_in_place(source, &session, names(), "## Goal", (saved.clone(), 0)).is_err());
        assert!(st.tabs.get(source).unwrap().in_place.is_none());

        // A manual one keeps the percent of a card moved from the source, with its own steps.
        st.tabs.get_mut(first).unwrap().in_place = None;
        st.continue_in_place(
            first,
            &session,
            names(),
            "## Goal

Keep going.",
            (saved, 0),
        )
        .unwrap();
        assert!(st.tabs.get(source).unwrap().handover_card.is_none());
        let job = st.tabs.get(first).unwrap().in_place.as_ref().unwrap();
        let moved = job.seen.progress.as_ref().unwrap();
        assert_eq!((moved.percent, moved.current), (Some(71), Phase::Fresh));
        assert!(st.sessions.iter().any(|s| s.id == session.id));
        st.tabs.list.clear();
    }

    /// Phase 2 item 4: same-tab Claude Code handover (`in_place_done` with `delete_original`)
    /// must verify original content digest and successor prompt delivery before deleting, just
    /// like the ordinary handover path; unverified or mutated originals are kept with a notice.
    #[test]
    fn same_tab_claude_handover_verifies_original_content_and_successor_before_deleting() {
        use claude_switch_core::delete::FolderBin;
        use std::sync::Arc;

        const OLD_ID: &str = "aaaaaaaa-1111-4000-8000-000000000001";
        const NEW_ID: &str = "bbbbbbbb-2222-4000-8000-000000000002";
        const PROMPT: &str = "## Goal\n\nContinue verified work.";

        let setup = |tag: &str, orig_text: &str, succ_text: Option<&str>, mutate_orig: Option<&str>| {
            let root = crate::testing::unique(&format!("cs-in-place-verify-{tag}"));
            let _ = std::fs::remove_dir_all(&root);
            let roots = claude_switch_core::Roots { home: root.join("home"), appdata: root.join("appdata") };
            let cwd = root.join("work");
            std::fs::create_dir_all(&cwd).unwrap();
            let cli_dir = roots.primary_cli_dir();
            let orig_file = crate::view::handover_transcript(&cli_dir, &cwd, OLD_ID);
            let succ_file = crate::view::handover_transcript(&cli_dir, &cwd, NEW_ID);
            std::fs::create_dir_all(orig_file.parent().unwrap()).unwrap();
            std::fs::write(&orig_file, orig_text).unwrap();
            if let Some(s) = succ_text {
                std::fs::write(&succ_file, s).unwrap();
            }
            let basis = orig_text.len() as u64;
            let cov = claude_switch_core::handed_over::Coverage::capture(&orig_file, basis, NEW_ID, false).unwrap();
            let source_digest = claude_switch_core::handed_over::SourceDigest {
                file: cov.file,
                covered_bytes: cov.covered_bytes,
                digest: cov.digest,
            };
            if let Some(mutated) = mutate_orig {
                assert_eq!(mutated.len(), orig_text.len(), "equal-length mutation");
                std::fs::write(&orig_file, mutated).unwrap();
            }
            let mut st = AppState::new(crate::source::Source::Real(roots.clone()), None, Default::default());
            st.config.accounts = vec![claude_switch_core::Account {
                slug: "main".into(),
                name: "Main".into(),
                color: [0; 3],
                primary: true,
                cli_dir: cli_dir.clone(),
                desktop_dir: root.join("desktop"),
            }];
            let mut session = crate::demo::scan(&st.config).sessions[0].clone();
            session.id = OLD_ID.into();
            session.file = orig_file.clone();
            session.cwd = cwd.clone();
            session.title = "Old".into();
            session.desktop_id = None;
            session.desktop_account = None;
            st.sessions = vec![session];
            st.by_id = [(OLD_ID.to_owned(), 0)].into_iter().collect();
            st.rebuild_view();
            let bin = Arc::new(FolderBin::new(root.join("bin"), root.clone()));
            st.recycle = bin;
            let new =
                crate::tabs::NewTab { label: "t".into(), color: [0; 3], session: None, account: Some("main".into()) };
            let tab = st.tabs.open(new, crate::term::Term::empty((8, 4)));
            let seen = Seen { source_digest: Some(source_digest), ..Default::default() };
            {
                let t = st.tabs.get_mut(tab).unwrap();
                t.resume_id = Some(NEW_ID.into());
                t.in_place = Some(InPlace {
                    from_session: OLD_ID.into(),
                    from_name: "Old".into(),
                    name: "Old".into(),
                    prompt: PROMPT.into(),
                    saved: root.join("saved.md"),
                    file_prompt: false,
                    cwd: cwd.clone(),
                    basis,
                    pending_auto: None,
                    auto_basis: None,
                    reused: false,
                    stage: Stage::Prompt,
                    since: Instant::now(),
                    delete_original: true,
                    goal: None,
                    token: token(),
                    seen,
                    linked: None,
                });
            }
            st.in_place_done(tab, NEW_ID);
            let deadline = Instant::now() + Duration::from_secs(5);
            while !st.delete_jobs.is_empty() {
                st.take_delete_jobs(Instant::now());
                assert!(Instant::now() < deadline, "delete worker timed out");
                std::thread::sleep(Duration::from_millis(5));
            }
            (root, orig_file, st)
        };

        let orig_line = format!(
            "{{\"type\":\"user\",\"uuid\":\"u1\",\"sessionId\":\"{OLD_ID}\",\"message\":{{\"role\":\"user\",\"content\":\"AAAA\"}}}}\n"
        );
        let mutated_line = format!(
            "{{\"type\":\"user\",\"uuid\":\"u1\",\"sessionId\":\"{OLD_ID}\",\"message\":{{\"role\":\"user\",\"content\":\"ZZZZ\"}}}}\n"
        );
        let good_succ = format!(
            "{}\n{}\n",
            serde_json::json!({
                "type": "user",
                "uuid": "u2",
                "sessionId": NEW_ID,
                "message": { "role": "user", "content": PROMPT },
            }),
            serde_json::json!({
                "type": "assistant",
                "uuid": "a2",
                "sessionId": NEW_ID,
                "message": { "role": "assistant", "stop_reason": "end_turn", "content": [{ "type": "text", "text": "Continuing." }] },
            })
        );
        let wrong_succ = format!(
            "{}\n{}\n",
            serde_json::json!({
                "type": "user",
                "uuid": "u2",
                "sessionId": NEW_ID,
                "message": { "role": "user", "content": "unrelated prompt" },
            }),
            serde_json::json!({
                "type": "assistant",
                "uuid": "a2",
                "sessionId": NEW_ID,
                "message": { "role": "assistant", "stop_reason": "end_turn", "content": [{ "type": "text", "text": "Continuing." }] },
            })
        );

        // 1. Equal-length content mutation of the original transcript must keep the original and say so.
        let (root1, orig1, st1) = setup("mutated", &orig_line, Some(&good_succ), Some(&mutated_line));
        assert!(orig1.is_file(), "mutated original must NOT be deleted");
        let (title1, body1) = st1.info.as_ref().map(|i| (i.title(), i.message())).unwrap_or_default();
        assert_eq!(title1, "The original session was kept", "{title1}: {body1}");
        assert!(body1.contains("changed"), "{body1}");
        let _ = std::fs::remove_dir_all(&root1);

        // 2. Unverified successor prompt delivery must keep the original and say so.
        let (root2, orig2, st2) = setup("wrong-succ", &orig_line, Some(&wrong_succ), None);
        assert!(orig2.is_file(), "original with unverified successor prompt must NOT be deleted");
        let (title2, body2) = st2.info.as_ref().map(|i| (i.title(), i.message())).unwrap_or_default();
        assert_eq!(title2, "The original session was kept", "{title2}: {body2}");
        assert!(body2.contains("could not be verified"), "{body2}");
        let _ = std::fs::remove_dir_all(&root2);

        // 3. Unchanged original with verified delivered prompt in successor deletes the original.
        let (root3, orig3, st3) = setup("verified", &orig_line, Some(&good_succ), None);
        assert!(!orig3.is_file(), "verified original should be deleted; info={:?}", st3.info);
        assert!(st3.info.is_none(), "{:?}", st3.info);
        let _ = std::fs::remove_dir_all(&root3);

        // 4. B3: after an API error on the continuation prompt, answering a DIFFERENT prompt must
        // keep the original; an exact retry of the continuation prompt deletes it.
        let err_then_wrong_succ = format!(
            "{}\n{}\n{}\n{}\n",
            serde_json::json!({
                "type": "user",
                "uuid": "u2",
                "sessionId": NEW_ID,
                "message": { "role": "user", "content": PROMPT },
            }),
            serde_json::json!({
                "type": "assistant",
                "uuid": "e2",
                "isApiErrorMessage": true,
                "sessionId": NEW_ID,
                "message": { "role": "assistant", "content": [{ "type": "text", "text": "API error" }] },
            }),
            serde_json::json!({
                "type": "user",
                "uuid": "u3",
                "sessionId": NEW_ID,
                "message": { "role": "user", "content": "Different prompt after error" },
            }),
            serde_json::json!({
                "type": "assistant",
                "uuid": "a3",
                "sessionId": NEW_ID,
                "message": { "role": "assistant", "stop_reason": "end_turn", "content": [{ "type": "text", "text": "Done." }] },
            })
        );
        let (root4, orig4, st4) = setup("b3-wrong-after-err", &orig_line, Some(&err_then_wrong_succ), None);
        assert!(orig4.is_file(), "different prompt answered after API error must NOT delete original");
        let (title4, body4) = st4.info.as_ref().map(|i| (i.title(), i.message())).unwrap_or_default();
        assert_eq!(title4, "The original session was kept", "{title4}: {body4}");
        let _ = std::fs::remove_dir_all(&root4);

        let err_then_exact_retry = format!(
            "{}\n{}\n{}\n{}\n",
            serde_json::json!({
                "type": "user",
                "uuid": "u2",
                "sessionId": NEW_ID,
                "message": { "role": "user", "content": PROMPT },
            }),
            serde_json::json!({
                "type": "assistant",
                "uuid": "e2",
                "isApiErrorMessage": true,
                "sessionId": NEW_ID,
                "message": { "role": "assistant", "content": [{ "type": "text", "text": "API error" }] },
            }),
            serde_json::json!({
                "type": "user",
                "uuid": "u3",
                "sessionId": NEW_ID,
                "message": { "role": "user", "content": PROMPT },
            }),
            serde_json::json!({
                "type": "assistant",
                "uuid": "a3",
                "sessionId": NEW_ID,
                "message": { "role": "assistant", "stop_reason": "end_turn", "content": [{ "type": "text", "text": "Continuing." }] },
            })
        );
        let (root5, orig5, st5) = setup("b3-exact-retry", &orig_line, Some(&err_then_exact_retry), None);
        assert!(
            !orig5.is_file(),
            "exact continuation retry after API error should delete original; info={:?}",
            st5.info
        );
        assert!(st5.info.is_none(), "{:?}", st5.info);
        let _ = std::fs::remove_dir_all(&root5);
    }
}
