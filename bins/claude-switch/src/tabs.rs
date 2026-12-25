//! The tab strip under the top bar: the fixed "Sessions" tab, the fixed "Workers" tab while the
//! workers bridge's state folder exists, then one tab a terminal. The model ([`Tabs`]: open,
//! close, switch, which tab holds a session, titles) and the strip's drawing, with the toolkit's
//! `chrome::draw_tab` moved down under the title row. The strip is hidden while there is neither
//! a terminal tab nor the Workers tab.

use std::borrow::Cow;
use std::path::PathBuf;

use mdshared_ui::anim::{Animator, Id, document};
use mdshared_ui::chrome::{self, TITLE_H, TabState};
use mdshared_ui::gfx::{Face, Painter, Rect, Rgb, mix};
use mdshared_ui::glyph;
use mdshared_ui::theme::Palette;

use crate::state::Target;
use crate::term::Term;

pub(crate) mod activity;
#[cfg(test)]
mod shots;

/// The strip's height: as tall as the title row, whose tabs `draw_tab` draws.
pub const STRIP_H: f32 = TITLE_H;
/// The Sessions tab's id in [`Target::Tab`]; terminal tabs count from 1.
pub const SESSIONS: u64 = 0;
/// The Workers tab's id in [`Target::Tab`]: the bridge's jobs (`workers_tab`).
pub const WORKERS: u64 = u64::MAX;
const LEFT: f32 = 12.0;
const ENDED_SUFFIX: &str = " (ended)";
const HANDED_OVER: &str = " · handed over";
/// A tab whose Claude Code sleeps until the tab is shown (`tab_memory`).
const ASLEEP: &str = " · asleep";

/// One terminal tab.
pub struct Tab {
    pub id: u64,
    /// What the launch called it (`Launch::label`).
    pub label: String,
    /// The title the program set (OSC 0 or 2); empty when it set none.
    pub program_title: String,
    pub rename: Option<String>,
    /// A `/rename` for Claude Code's own session name: (session, name), sent through the Chat
    /// view's slash gate when its prompt is idle; dropped if the tab's session changes.
    pub cli_rename: Option<CliRename>,
    pub cli_rename_status: Option<&'static str>,
    /// Transcript generation, byte floor and dedicated polling deadline for a final notice.
    pub(crate) cli_rename_notice_floor: Option<(u64, u64, std::time::Instant)>,
    /// Automatic handover instead of Claude Code's compaction (`auto_handover`).
    pub auto: crate::auto_handover::TabAuto,
    /// A stopped attempt, or the automatic worker's result while it is passed to its destination.
    pub(crate) handover_card: Option<crate::handover_progress::Card>,
    /// A handover continuing in this tab (`handover_in_place`).
    pub in_place: Option<crate::handover_in_place::InPlace>,
    /// A handover that stopped after its `/clear`, its first message offered in the message box
    /// (`handover_in_place::Offer`).
    pub(crate) handover_offer: Option<crate::handover_in_place::Offer>,
    /// "Delete the original afterwards" of a handover that continued here, waiting for the tab to
    /// show the new session (`handover_in_place::DeleteAfter`).
    pub(crate) delete_after: Option<crate::handover_in_place::DeleteAfter>,
    /// The goal Switch keeps for the session this tab runs (`view::chat::goal`).
    pub goal: Option<claude_switch_core::goal::Goal>,
    /// Goal state mirrored from a native tab's live meter (`Some(true)` active, `Some(false)` paused/met).
    pub(crate) native_goal_ring: Option<bool>,
    /// A reminder for the goal is on the CLI's input, waiting to be seen there before Enter:
    /// where the transcript ended when it was typed, and the transcript's generation.
    pub(crate) goal_sending: Option<(u64, u64)>,
    /// Whether Claude was told that the goal ended (`goal::OVER_NOTICE`).
    pub(crate) goal_over: claude_switch_core::goal::Over,
    /// The last time the notice that the goal is over was sent alone, and how many times
    /// (`view::chat::goal`, `goal_over_send`).
    pub(crate) goal_over_tried: Option<(std::time::Instant, u8)>,
    /// What Switch did about a usage limit the session stopped on (`view::chat::limit_wait`).
    pub(crate) limit: claude_switch_core::limit::Tracker,
    /// How long the tab has sat idle, and what Switch did with its memory (`tab_memory`).
    pub memory: crate::tab_memory::Rest,
    pub color: [u8; 3],
    /// Current session for list routing, badges and seen marks; never the pane's pinned identity.
    pub session: Option<String>,
    pub account: Option<String>,
    /// Expected `oauthAccount.accountUuid` when this tab was opened automatically as the session's
    /// owner, persisted across restart so restore refuses to reopen under a different login.
    pub expected_owner: Option<String>,
    pub(crate) resume_approval: Option<crate::resume_tabs::ResumeApproval>,
    pub(crate) resume_withdrawn: bool,
    pub(crate) open_folders: Option<crate::actions::OpenFolders>,
    pub signing_in: bool,
    /// Launch folder for a Claude session; shell and sign-in tabs leave it unset.
    pub cwd: Option<PathBuf>,
    /// A resume argument or a live record matched to this tab's process, not a pane guess.
    pub resume_id: Option<String>,
    /// The last id `resume_id` held: after `/clear` or `/fork` the new session is not verified
    /// until its transcript exists, and the saved tabs keep this one until then (`rows`).
    pub last_verified: Option<String>,
    /// The session this tab moved to that was checked for being a copy to another account
    /// (`account_copy`): checked once.
    pub copy_checked: Option<String>,
    /// A dismissed account notice stays dismissed for this session.
    pub account_notice: Option<String>,
    pub term: Term,
    pub pane: Option<crate::view::Pane>,
    pub attention: crate::attention::TabAttention,
    /// An OpenCode tab: the folder it runs in. Not a Claude session: no account, transcript or pane.
    pub opencode: Option<PathBuf>,
    /// Native chat. During a switch the terminal stays alive until attachment succeeds.
    pub opencode_chat: Option<Box<dyn crate::opencode_chat_tab::ChatPane>>,
    /// A native agent tab (`native_chat_tab`): its chat is drawn by `opencode_chat`'s pane over
    /// the agent's own link, and it is saved as its own row kind.
    pub native: Option<crate::native_chat_tab::NativeTab>,
    /// Session ID of an existing native session currently opening in a background worker on this
    /// placeholder tab (`native_chat_tab`). Gives the tab an explicit native identity before
    /// `native` is populated so no OpenCode-vs-native check misclassifies it.
    pub(crate) native_opening: Option<String>,
    /// True once this native tab was opened from an existing history file or wrote its first turn.
    pub(crate) native_had_history: bool,
    /// Exact history file path owned by this native tab (never rebuilt from folder marks).
    pub(crate) native_history_file: Option<PathBuf>,
    /// Filesystem folder identity (`permission_folder_key`) captured when this native tab opened or moved.
    pub(crate) native_folder_id: Option<String>,
    /// Chat saved behind the terminal. Its session can differ from the launch hint.
    pub parked_chat: Option<(crate::opencode_chat::types::Attach, Option<crate::opencode_chat::types::DraftText>)>,
    /// Chat scroll position belongs only to the session left for the terminal.
    pub chat_anchor: Option<crate::view::ChatAnchor>,
    /// Editable answers only, restored when the matching requests reload.
    pub parked_answers: Option<Box<crate::view::opencode::Asks>>,
    pub flipping: Option<crate::opencode_chat_tab::Transition>,
    /// The terminal launch hint, never proof of the current conversation.
    pub opencode_companion: Option<String>,
    /// A terminal's launch id is evidence for duplicate detection only within its restore batch.
    pub(crate) opencode_batch: Option<u64>,
    pub(crate) opencode_lookup: Option<crate::resume_tabs::TerminalLookup>,
    /// Save the original row while verifying a terminal or waiting for a chat picker choice.
    pub(crate) pending_opencode: Option<Box<crate::resume_tabs::PendingTerminal>>,
    /// A Codex CLI tab (`codex_open`). Its folder is in [`Self::folder`]; not a Claude session.
    pub codex: bool,
    /// The folder the tab's program was started in, whatever it is (new panes start there).
    pub folder: Option<PathBuf>,
    /// Further panes the tab is split into (`panes`); `term` is pane 0.
    pub panes: crate::panes::Panes,
    /// Its terminal ended while the Claude Code it started still runs, with that process id
    /// (`identify_tabs`): the tab is identified all the same, and kept in the saved tabs once its
    /// session is known. Cleared when the process is gone.
    pub lost: Option<u32>,
    /// What the window said about the lost terminal: `Some(true)` that the session is kept,
    /// `Some(false)` that it is not known yet (said again once it is).
    pub lost_told: Option<bool>,
    /// The ended terminal's process was looked for and is gone: not looked for again.
    pub end_checked: bool,
    /// A line about a missing identity was written for this tab (`identify_tabs`).
    pub identity_logged: bool,
    /// A stream tab: Claude Code in JSON mode over pipes, and `term` is empty
    /// (docs/JSON-MODE.md, `stream_tab`). `None` for every other tab.
    pub stream: Option<crate::stream_tab::StreamTab>,
    /// The tab outlives its stream process across sleep, wake and layout switches.
    pub(crate) mcp_warned: bool,
    /// The JSON tab told once that its claude.ai connectors were not connected.
    pub(crate) connectors_warned: bool,
}

#[derive(Default)]
pub(crate) struct OpenCodeWork {
    pub unsent: usize,
    pub drafts: usize,
    pub unsaved_drafts: usize,
    pub answers: bool,
    pub parked: bool,
    pub opencode_tabs: usize,
    pub native_tabs: usize,
}

impl OpenCodeWork {
    pub fn any(&self) -> bool {
        self.unsent > 0 || self.drafts > 0 || self.answers
    }

    pub fn total<'a>(tabs: impl Iterator<Item = &'a Tab>) -> Self {
        tabs.fold(Self::default(), |mut total, tab| {
            let work = tab.opencode_work();
            total.unsent += work.unsent;
            total.drafts += work.drafts;
            total.unsaved_drafts += work.unsaved_drafts;
            total.answers |= work.answers;
            total.parked |= work.parked;
            if work.any() {
                if tab.is_native() {
                    total.native_tabs += 1;
                } else {
                    total.opencode_tabs += 1;
                }
            }
            total
        })
    }

    pub fn close_warning(&self) -> String {
        let native_only = self.native_tabs > 0 && self.opencode_tabs == 0;
        let mut parts = Vec::new();
        match self.unsent {
            0 => {}
            1 if native_only => {
                parts.push("This message has not been sent yet. Closing its tab discards it.".to_string());
            }
            1 => parts.push("This message may not have reached OpenCode. Closing its tab discards it.".to_string()),
            n if native_only => {
                parts.push(format!("These {n} messages have not been sent yet. Closing their tabs discards them."));
            }
            n => parts
                .push(format!("These {n} messages may not have reached OpenCode. Closing their tabs discards them.")),
        }
        if self.answers {
            if native_only {
                parts.push("Closing discards unfinished answers or rejection reasons.".into());
            } else {
                parts.push("Closing discards unfinished OpenCode answers or rejection reasons.".into());
            }
        }
        match self.drafts {
            0 => {}
            1 if native_only => {
                parts.push("A native agent tab holds an unsent draft. Closing its tab discards it.".into());
            }
            1 => parts.push("An OpenCode tab holds an unsent draft. Closing its tab discards it.".into()),
            n if native_only => {
                parts.push(format!("{n} native agent tabs hold unsent drafts. Closing their tabs discards them."));
            }
            n => parts.push(format!("{n} OpenCode tabs hold unsent drafts. Closing their tabs discards them.")),
        }
        parts.join(" ")
    }

    pub fn native_close_warning(&self) -> String {
        let mut parts = Vec::new();
        match self.unsent {
            0 => {}
            1 => parts.push("A message has not been sent yet. Closing its tab discards it.".to_string()),
            n => parts.push(format!("{n} messages have not been sent yet. Closing their tabs discards them.")),
        }
        if self.answers {
            parts.push("Closing discards unfinished answers or rejection reasons.".into());
        }
        match self.drafts {
            0 => {}
            1 => parts.push("A native tab holds an unsent draft. Closing its tab discards it.".into()),
            n => parts.push(format!("{n} native tabs hold unsent drafts. Closing their tabs discards them.")),
        }
        parts.join(" ")
    }

    pub fn native_quit_warning(&self, saved: bool) -> Vec<String> {
        let mut parts = Vec::new();
        match (self.unsent, saved) {
            (0, _) => {}
            (1, true) => parts.push("A message has not been sent yet. It is kept in the saved tab.".into()),
            (1, false) => parts.push("A message has not been sent yet. Closing the window discards it.".into()),
            (m, true) => parts.push(format!("{m} messages have not been sent yet. They are kept in the saved tabs.")),
            (m, false) => parts.push(format!("{m} messages have not been sent yet. Closing the window discards them.")),
        }
        if self.answers {
            parts.push("Closing the window discards unfinished answers or rejection reasons.".into());
        }
        match self.drafts {
            0 => {}
            1 => parts.push("A native tab holds an unsent draft. Closing the window discards it.".into()),
            m => parts.push(format!("{m} native tabs hold unsent drafts. Closing the window discards them.")),
        }
        parts
    }

    pub fn native_restart_summary(&self) -> String {
        let mut items = Vec::new();
        match self.unsent {
            0 => {}
            1 => items.push("an unsent message"),
            _ => items.push("unsent messages"),
        }
        if self.answers {
            items.push("unfinished answers or rejection reasons");
        }
        if self.drafts > 0 {
            items.push("an unsent draft");
        }
        crate::native_chat_tab::work::join_plain(&items)
    }
}

/// Why a tab's mark turns (`Tab::busy`, `activity::Mark`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Busy {
    /// A turn runs: Claude or OpenCode is answering.
    Turn,
    /// No turn, but work the session started runs on: a background shell, a subagent, a monitor,
    /// an MCP task or a launch that has not reported, started by the Claude Code the tab runs
    /// (`goal::mark_background`); for OpenCode a shell or script it runs on.
    /// The mark turns slower and dimmer (docs/DESIGN.md, "Terminal tabs").
    Background,
}

impl Tab {
    pub(crate) fn working(&self, shown: bool) -> bool {
        self.busy(shown).is_some()
    }

    /// Reads only what the tab already holds in memory: cheap enough for every tab on every frame.
    pub(crate) fn busy(&self, shown: bool) -> Option<Busy> {
        if self.codex || self.signing_in || self.memory.asleep().is_some() {
            return None;
        }
        if let Some(chat) = &self.opencode_chat {
            return if chat.running() {
                Some(Busy::Turn)
            } else {
                chat.background_running().then_some(Busy::Background)
            };
        }
        // A parked chat or --session hint does not follow the terminal.
        if self.opencode.is_some() || self.term.ended.is_some() {
            return None;
        }
        let turn = if let Some(stream) = &self.stream {
            if stream.ended {
                return None;
            }
            stream.session.turn().is_some()
        } else if shown && let Some(pane) = self.pane.as_ref().filter(|p| p.chat.enabled) {
            // Background terminal-backed Chat tabs do not continuously tick their gate.
            pane.chat.turn_running()
        } else {
            self.attention.working
        };
        if turn { Some(Busy::Turn) } else { self.background_open().then_some(Busy::Background) }
    }

    /// A JSON tab's own count, live from its process; otherwise what the chat side panel lists from
    /// the transcript and the running Claude Code can still report (`goal::mark_background`).
    fn background_open(&self) -> bool {
        match &self.stream {
            Some(st) => st.session.background_hold().is_some(),
            None => self.pane.as_ref().is_some_and(crate::view::chat::goal::mark_background),
        }
    }

    pub fn flip_label(&self) -> &'static str {
        if self.is_opencode_chat() { "Switch to terminal" } else { "Switch to chat" }
    }

    pub fn is_opencode_chat(&self) -> bool {
        self.opencode_chat.is_some()
    }

    /// Only a terminal started with --session has an exact identity.
    pub fn opencode_chat_action(&self) -> Option<&'static str> {
        self.opencode.as_ref().filter(|_| !self.is_opencode_chat()).map(|_| {
            if self.opencode_companion.is_some() {
                crate::actions::OPEN_CHAT_LABEL
            } else {
                "Browse sessions in Switch's chat…"
            }
        })
    }

    /// True when this tab is a native agent tab (either open or currently opening in a worker).
    pub(crate) fn is_native(&self) -> bool {
        self.native.is_some() || self.native_opening.is_some()
    }

    /// Session ID owned by this native tab, whether open or currently opening.
    pub(crate) fn native_session_id(&self) -> Option<&str> {
        self.native.as_ref().map(|n| n.session.as_str()).or(self.native_opening.as_deref())
    }

    /// The OpenCode session id attached to this chat tab, if known and valid.
    pub fn opencode_chat_session(&self) -> Option<String> {
        if self.is_native() {
            return None;
        }
        self.opencode_chat.as_ref()?.attach().session.filter(|s| crate::opencode_chat_tab::valid_id(s))
    }

    pub(crate) fn owns_opencode_chat(&self, sid: &str) -> bool {
        if self.is_native() {
            return false;
        }
        self.opencode_chat.as_ref().is_some_and(|pane| {
            let attach = pane.attach();
            attach.session.as_deref() == Some(sid) || attach.planned_session.as_deref() == Some(sid)
        })
    }

    /// All exit paths use the same inventory, even during a picker or a pending lookup.
    pub(crate) fn opencode_work(&self) -> OpenCodeWork {
        let live = self.opencode_chat.as_ref();
        let parked = self.parked_chat.as_ref();
        let parked_unsent = parked.map_or(0, |(a, _)| a.unsent.len());
        let parked_draft = parked.and_then(|(_, d)| d.as_ref()).is_some_and(|d| d.has_content());
        let unsaved = live.is_some_and(|p| p.unsaved_pictures());
        let parked_answers = self.parked_answers.as_ref().is_some_and(|a| a.has_drafts());
        let work = OpenCodeWork {
            unsent: live.map_or(0, |p| p.unsent_count()) + parked_unsent,
            drafts: usize::from(
                unsaved || parked_draft || live.and_then(|p| p.draft()).is_some_and(|d| d.has_content()),
            ),
            unsaved_drafts: usize::from(unsaved),
            answers: parked_answers || live.and_then(|p| p.answers()).is_some_and(|a| a.has_drafts()),
            parked: parked_unsent > 0 || parked_draft || parked_answers,
            opencode_tabs: 0,
            native_tabs: 0,
        };
        if work.any() {
            OpenCodeWork {
                native_tabs: usize::from(self.is_native()),
                opencode_tabs: usize::from(!self.is_native()),
                ..work
            }
        } else {
            work
        }
    }

    pub(crate) fn waiting_to_resume(&self) -> bool {
        self.memory.asleep().is_some() || self.stream.as_ref().is_some_and(|stream| stream.waiting.is_some())
    }

    /// A Claude tab whose terminal ended and whose process is still to be looked for, or is
    /// lost and still running: the running poll identifies tabs while one is there.
    pub(crate) fn lost_unsettled(&self) -> bool {
        self.pane.is_some()
            && self.term.pty.is_some()
            && !self.term.running()
            && (self.lost.is_some() || !self.end_checked)
    }

    pub(crate) fn needs_identity(&self) -> bool {
        // Awaiting: the record will not change when the transcript appears, so keep looking.
        self.pane.as_ref().is_some_and(|pane| pane.chat.identity_unverified || pane.chat.awaiting_transcript)
    }

    pub(crate) fn apply_live_identity(&mut self, found: Option<&str>) -> bool {
        self.apply_live_identity_seen(found, Some(claude_switch_core::usage::now_ms() as i64))
    }

    /// As [`apply_live_identity`](Self::apply_live_identity), for a record read at `seen` (Unix
    /// ms): the session it names is known named as of then (`Pane::note_named`).
    pub(crate) fn apply_live_identity_seen(&mut self, found: Option<&str>, seen: Option<i64>) -> bool {
        if let Some(pane) = &mut self.pane {
            pane.note_live_record(found);
        }
        let changed = self.apply_identity(found);
        if let (Some(pane), Some(found), Some(seen)) = (&mut self.pane, found, seen) {
            let named = pane.live_session(Some(found)).unwrap_or_else(|| found.to_owned());
            if pane.pinned_id().is_some_and(|pin| pin.eq_ignore_ascii_case(&named)) {
                pane.note_named(seen);
            }
        }
        changed
    }

    /// A handover whose `/clear` ran is held here for a reason the user can end (`Held`): its
    /// mark's text, which says what lets it go on.
    pub(crate) fn handover_waiting(&self) -> Option<&'static str> {
        self.in_place.as_ref()?.seen.noted.map(crate::handover_in_place::Held::tip)
    }

    /// As [`apply_live_identity`](Self::apply_live_identity), for an id the pane itself followed.
    fn apply_identity(&mut self, found: Option<&str>) -> bool {
        let Some(pane) = &mut self.pane else { return false };
        // A record still naming the session the transcript left stands for the one it went on in.
        let went_on = pane.live_session(found);
        let found = went_on.as_deref().or(found);
        let was_pinned = pane.pinned_id().is_some();
        let following = self.in_place.as_ref().filter(|job| job.stage == crate::handover_in_place::Stage::Follow);
        let pane_changed = pane.update_identity(found, following.is_some_and(|job| job.file_prompt));
        let handover = following.is_some();
        if let Some(job) = self.in_place.as_mut()
            && job.stage == crate::handover_in_place::Stage::Follow
            && job.seen.clear_entered
            && !pane.chat.identity_unverified
            && let Some(id) = pane.pinned_id().filter(|id| !id.eq_ignore_ascii_case(&job.from_session))
        {
            job.seen.destination.get_or_insert_with(|| id.to_owned());
        }
        if !pane.chat.identity_unverified
            && let Some(id) = pane.pinned_id()
        {
            let floor = || if !was_pinned || handover { 0 } else { pane.launch_transcript_offset() };
            // A pane already pinned follows the same process on: the work it launched goes on.
            if let Some(source) = self.auto.attach(id, floor, pane.verified_transcript(), was_pinned) {
                pane.inherit_monitors(source);
            }
        }
        // A session awaiting its first transcript is not yet one to route, mark or resume.
        let verified = found.filter(|_| !pane.chat.identity_unverified && !pane.chat.awaiting_transcript);
        // An absent PID record must not permit a duplicate resume of an already open tab.
        // A conflicting positive record, on the other hand, clears that routing claim.
        let current = if found.is_none() { self.session.as_deref() } else { verified };
        let changed = self.session.as_deref() != current || self.resume_id.as_deref() != verified;
        if changed {
            self.session = current.map(str::to_owned);
            if let Some(old) = self.resume_id.take() {
                self.last_verified = Some(old);
            }
            self.resume_id = verified.map(str::to_owned);
            self.attention.clear_transcript();
        }
        changed || pane_changed
    }

    /// Claude Code wrote in this tab's transcript that the conversation goes on in another session
    /// (`/fork` does, and moves the terminal there): the pane follows it, as for a new id in the
    /// live record, unless that record names a third session (which is then the tab's).
    pub(crate) fn follow_continuation(&mut self) -> bool {
        let Some(pane) = &mut self.pane else { return false };
        let Some(pinned) = pane.pinned_id() else { return false };
        if self.session.as_deref().is_some_and(|live| !live.eq_ignore_ascii_case(pinned)) {
            return false;
        }
        let Some(next) = pane.follow_continuation() else { return false };
        self.apply_identity(Some(&next));
        true
    }

    /// The running program's title or launch label; after exit, identify the original launch.
    pub fn title(&self) -> Cow<'_, str> {
        if let Some(chat) = &self.opencode_chat {
            if let Some(title) = chat.title().map(str::trim).filter(|t| !t.is_empty()) {
                return title.into();
            }
            return self.label.as_str().into();
        }
        if self.term.ended.is_some() {
            return format!("{}{}", self.label, ENDED_SUFFIX).into();
        }
        let t = self.program_title.trim();
        if t.is_empty() { self.label.as_str().into() } else { t.into() }
    }
}

/// A `/rename` Claude Code is to get for the session `session` (`view::chat::rename`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliRename {
    pub session: String,
    pub name: String,
    /// Attempts that were not taken.
    pub tries: u8,
    /// Its keys went; what became of them is still to be seen.
    pub sent: bool,
    /// An in-place handover must not mistake the gap before the first turn for an idle session.
    pub after_handover: bool,
    /// Since when the handover's new session has shown an idle, quiet input without a record
    /// that closed its first turn (`view::chat::rename`'s fallback).
    pub idle_since: Option<std::time::Instant>,
}

impl CliRename {
    pub fn new(session: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            session: session.into(),
            name: name.into(),
            tries: 0,
            sent: false,
            after_handover: false,
            idle_since: None,
        }
    }

    pub fn after_handover(session: impl Into<String>, name: impl Into<String>) -> Self {
        Self { after_handover: true, ..Self::new(session, name) }
    }
}

/// What a new tab is, apart from its terminal.
pub struct NewTab {
    pub label: String,
    pub color: [u8; 3],
    pub session: Option<String>,
    pub account: Option<String>,
}

#[derive(Default)]
pub struct Tabs {
    pub(crate) activity: activity::Activity,
    pub list: Vec<Tab>,
    /// The terminal tab shown: `None` is the Sessions tab, or the Workers tab with `workers`.
    pub active: Option<u64>,
    /// The Workers tab is shown (while `active` is `None`).
    pub workers: bool,
    /// The Workers tab is in the strip: the bridge's state folder exists.
    pub workers_tab: bool,
    next: u64,
    /// Bumped whenever the shown tab changes (switching, opening a focused tab, closing the shown
    /// tab), so a background opening knows not to steal focus even if the user switched away and
    /// back.
    selection_gen: u64,
    pub drag: Option<crate::tabcontrols::Drag>,
}

impl Tabs {
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// Monotonic counter of shown-tab changes.
    pub fn selection_gen(&self) -> u64 {
        self.selection_gen
    }

    /// The strip shows: there is a terminal tab or the Workers tab.
    pub fn strip_shown(&self) -> bool {
        !self.list.is_empty() || self.workers_tab
    }

    /// The Workers tab is the one shown.
    pub fn workers_shown(&self) -> bool {
        self.active.is_none() && self.workers
    }

    /// Puts the Workers tab in the strip or takes it out (showing Sessions if it was shown).
    pub fn set_workers_tab(&mut self, there: bool) {
        let before = self.shown_id();
        self.workers_tab = there;
        if !there {
            self.workers = false;
        }
        if self.shown_id() != before {
            self.selection_gen += 1;
        }
    }

    /// The fixed tabs in strip order.
    fn fixed(&self) -> Vec<u64> {
        if self.workers_tab { vec![SESSIONS, WORKERS] } else { vec![SESSIONS] }
    }

    /// The id of the tab shown, fixed tabs included.
    pub fn shown_id(&self) -> u64 {
        match self.active {
            Some(id) => id,
            None if self.workers => WORKERS,
            None => SESSIONS,
        }
    }

    /// Opens a tab and shows it. Its id.
    pub fn open(&mut self, new: NewTab, term: Term) -> u64 {
        self.open_with_focus(new, term, true)
    }

    /// Opens a tab without switching focus to it. Its id.
    pub fn open_background(&mut self, new: NewTab, term: Term) -> u64 {
        self.open_with_focus(new, term, false)
    }

    fn open_with_focus(&mut self, new: NewTab, term: Term, focus: bool) -> u64 {
        self.next += 1;
        let id = self.next;
        let NewTab { label, color, session, account } = new;
        self.list.push(Tab {
            id,
            label,
            program_title: String::new(),
            rename: None,
            cli_rename: None,
            cli_rename_status: None,
            cli_rename_notice_floor: None,
            auto: Default::default(),
            handover_card: None,
            in_place: None,
            handover_offer: None,
            delete_after: None,
            goal: None,
            native_goal_ring: None,
            goal_sending: None,
            goal_over: Default::default(),
            goal_over_tried: None,
            limit: Default::default(),
            memory: Default::default(),
            color,
            resume_id: session.clone(),
            last_verified: None,
            copy_checked: None,
            account_notice: None,
            session,
            account,
            expected_owner: None,
            resume_approval: None,
            resume_withdrawn: false,
            open_folders: None,
            signing_in: false,
            cwd: None,
            term,
            pane: None,
            opencode: None,
            opencode_chat: None,
            native: None,
            native_opening: None,
            native_had_history: false,
            native_history_file: None,
            native_folder_id: None,
            parked_chat: None,
            chat_anchor: None,
            parked_answers: None,
            flipping: None,
            opencode_companion: None,
            pending_opencode: None,
            opencode_lookup: None,
            opencode_batch: None,
            codex: false,
            attention: Default::default(),
            folder: None,
            panes: Default::default(),
            lost: None,
            lost_told: None,
            end_checked: false,
            identity_logged: false,
            stream: None,
            mcp_warned: false,
            connectors_warned: false,
        });
        if focus {
            self.active = Some(id);
            self.workers = false;
            self.selection_gen += 1;
        }
        id
    }

    pub fn index(&self, id: u64) -> Option<usize> {
        self.list.iter().position(|t| t.id == id)
    }

    pub fn get(&self, id: u64) -> Option<&Tab> {
        self.list.iter().find(|t| t.id == id)
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut Tab> {
        self.list.iter_mut().find(|t| t.id == id)
    }

    /// The terminal tab shown, if one is.
    pub fn shown(&self) -> Option<&Tab> {
        self.active.and_then(|id| self.get(id))
    }

    pub fn shown_mut(&mut self) -> Option<&mut Tab> {
        let id = self.active?;
        self.get_mut(id)
    }

    /// Removes a tab (which ends its program when the tab is dropped). The tab shown next is the
    /// one before it, or the Sessions tab.
    pub fn close(&mut self, id: u64) -> Option<Tab> {
        let i = self.index(id)?;
        let tab = self.list.remove(i);
        if self.active == Some(id) {
            self.active = if i == 0 { None } else { Some(self.list[i - 1].id) };
            if i == 0 {
                self.workers = self.workers_tab;
            }
            self.selection_gen += 1;
        }
        Some(tab)
    }

    /// Shows a tab ([`SESSIONS`] or [`WORKERS`] for the fixed ones). False for an id that is
    /// not there.
    pub fn activate(&mut self, id: u64) -> bool {
        let before = self.shown_id();
        if id == SESSIONS || (id == WORKERS && self.workers_tab) {
            self.active = None;
            self.workers = id == WORKERS;
            if self.shown_id() != before {
                self.selection_gen += 1;
            }
            return true;
        }
        let there = self.index(id).is_some();
        if there {
            self.active = Some(id);
            self.workers = false;
            if self.shown_id() != before {
                self.selection_gen += 1;
            }
        }
        there
    }

    /// Shows the next tab to the right (`forward`) or to the left, round past the ends; the
    /// fixed tabs are among them.
    pub fn step(&mut self, forward: bool) {
        let order: Vec<u64> = self.fixed().into_iter().chain(self.list.iter().map(|t| t.id)).collect();
        let n = order.len();
        let at = order.iter().position(|&id| id == self.shown_id()).unwrap_or(0);
        let to = if forward { (at + 1) % n } else { (at + n - 1) % n };
        self.activate(order[to]);
    }

    pub fn numbered(&self, number: usize) -> Option<u64> {
        let fixed = self.fixed();
        let i = number.checked_sub(1)?;
        fixed.get(i).copied().or_else(|| self.list.get(i - fixed.len()).map(|tab| tab.id))
    }

    pub fn by_session(&self, session: &str, eligible: impl Fn(&Tab) -> bool) -> Option<&Tab> {
        self.list.iter().find(|t| t.session.as_deref() == Some(session) && eligible(t))
    }

    /// Like [`by_session`](Self::by_session), also matching open or opening native agent tabs by their session id.
    pub fn by_any_session(&self, session: &str, eligible: impl Fn(&Tab) -> bool) -> Option<&Tab> {
        self.list
            .iter()
            .find(|t| (t.session.as_deref() == Some(session) || t.native_session_id() == Some(session)) && eligible(t))
    }

    /// Moves tab `id` to just right of `anchor`; false if either is missing.
    pub fn place_after(&mut self, id: u64, anchor: u64) -> bool {
        let (Some(from), Some(_)) = (self.index(id), self.index(anchor)) else { return false };
        if id == anchor {
            return false;
        }
        let tab = self.list.remove(from);
        let to = self.index(anchor).map_or(self.list.len(), |i| i + 1);
        self.list.insert(to, tab);
        true
    }

    /// How many tabs have a program that still runs.
    pub fn running(&self) -> usize {
        self.list.iter().filter(|t| t.any_running()).count()
    }
}

/// The strip's rectangle at `top` in a window `w` wide.
pub fn strip_rect(top: f32, w: f32) -> Rect {
    Rect::new(0.0, top, w, STRIP_H)
}

/// The state that drawing reads.
pub struct Look {
    pub hover: Option<Target>,
    pub pressed: Option<Target>,
    pub terminal: Option<(Rgb, Rgb, Rgb)>,
    pub session_view: Option<bool>,
    pub chat: Option<bool>,
}

/// The Sessions and Workers tabs: always in their place, never closed.
pub fn fixed(id: u64) -> bool {
    id == SESSIONS || id == WORKERS
}

/// Elide the launch label, not its ended marker, when the tab's text area is narrow.
fn fit_ended_title(title: &str, width: f32, mut measure: impl FnMut(&str) -> f32) -> Cow<'_, str> {
    if measure(title) <= width {
        return title.into();
    }
    let label = title.strip_suffix(ENDED_SUFFIX).unwrap_or(title);
    let marker = ENDED_SUFFIX.trim_start();
    if measure("… (ended)") > width {
        return marker.into();
    }
    let ends: Vec<_> = label.char_indices().map(|(i, _)| i).collect();
    let n = ends.partition_point(|&i| measure(&format!("{}…{ENDED_SUFFIX}", &label[..i])) <= width);
    let end = n.checked_sub(1).map_or(0, |i| ends[i]);
    format!("{}…{ENDED_SUFFIX}", label[..end].trim_end()).into()
}

fn glyph_center(width: f32) -> f32 {
    if width < 64. { width / 2. } else { 19. }
}

fn waiting_rect(gx: f32, gy: f32) -> Rect {
    Rect::new(gx + 1.5, gy - 9.5, 8.0, 8.0)
}

fn goal_ring(gx: f32, right: f32, waiting: bool) -> Rect {
    // Keep the ring beyond the badge including its halo. On the very
    // narrowest tabs tuck it above the glyph, away from the next tab.
    let dx = if !waiting {
        13.
    } else if gx + 22. <= right {
        17.
    } else {
        -3.
    };
    Rect::new(gx + dx - 4., 6., 8., 8.)
}

fn waiting_badge(p: &mut Painter, pal: &Palette, under: Rgb, gx: f32, gy: f32) {
    let ink = mdshared_ui::tokens::legible(pal.warn, under, 3.0);
    let badge = waiting_rect(gx, gy);
    p.rbox(badge.inset(-1.5), 5.5, under);
    p.rbox(badge, 4.0, ink);
}

/// Draws the strip at `top` and records its hits. The tabs are the toolkit's title-row tabs
/// drawn with the painter moved down; each one's document glyph is covered by the glyph of the
/// Sessions tab, the terminal glyph or the agent's activity mark.
pub fn draw(
    p: &mut Painter,
    pal: &Palette,
    anim: &mut Animator,
    (tabs, marks): (&mut Tabs, &claude_switch_core::marks::Marks),
    strip: Rect,
    look: &Look,
    hits: &mut Vec<(Rect, Target)>,
) -> bool {
    let (top, w) = (strip.y, strip.w);
    let mut moving = false;
    let mut animated = std::mem::take(&mut tabs.activity.marks);
    animated.clear();
    let phase = tabs.activity.phase(anim.animates());
    p.fill(strip, pal.title);
    p.fill(Rect::new(0.0, strip.bottom() - p.px(), w, p.px()), pal.line);
    let mut labels: Vec<_> = vec![(SESSIONS, Cow::Borrowed("Sessions"), false)];
    if tabs.workers_tab {
        labels.push((WORKERS, Cow::Borrowed("Workers"), false));
    }
    labels.extend(tabs.list.iter().map(|t| {
        let ended = t.term.ended.is_some();
        let sid = t.session.as_deref().or_else(|| t.native_session_id());
        let title = match t.rename.as_deref().or_else(|| sid.and_then(|id| marks.name(id))) {
            Some(name) if ended => format!("{name}{ENDED_SUFFIX}").into(),
            Some(name) => Cow::Borrowed(name),
            None => t.title(),
        };
        let handed = sid.is_some_and(|id| marks.handed_over_to(id).is_some());
        let title = if handed { format!("{title}{HANDED_OVER}").into() } else { title };
        let title = if t.memory.asleep().is_some() { format!("{title}{ASLEEP}").into() } else { title };
        (t.id, title, ended)
    }));
    let natural: Vec<f32> = labels.iter().map(|(_, l, _)| chrome::tab_natural_width(p, l)).collect();
    let oc = tabs.shown().filter(|t| t.opencode.is_some());
    let chat_reserve = if oc.is_some() {
        146.0
    } else if look.chat.is_some() {
        crate::view::chat::STRIP_RESERVE
    } else {
        0.0
    };
    let avail = (w - 2.0 * LEFT - chat_reserve - if look.session_view.is_some() { 112.0 } else { 0.0 }).max(0.0);
    // At its default 36 px floor the toolkit lets the row overflow. Keep all tabs
    // reachable, including the last one, by lowering that floor only when necessary.
    let share = avail / labels.len() as f32;
    let metrics = chrome::Metrics::DEFAULT.with_tab_floor(share.min(chrome::TAB_FLOOR));
    let widths = chrome::tab_widths_with(&metrics, &natural, avail);
    let active = tabs.shown_id();
    let hovered = |id: u64| matches!(look.hover, Some(Target::Tab(t) | Target::TabClose(t)) if t == id);
    let origin = p.offset(0.0, top);
    // The active tab's outward curve can use the gap before Session view.
    let clip = p.clip(Rect::new(0.0, 0.0, LEFT + avail + 7., STRIP_H));
    let mut x = LEFT;
    for (k, (id, label, ended)) in labels.iter().enumerate() {
        if avail == 0. {
            break;
        }
        let tw = widths[k];
        let next_quiet = labels.get(k + 1).is_some_and(|(n, _, _)| *n != active && !hovered(*n));
        let s = TabState {
            active: *id == active,
            hovered: hovered(*id),
            dragging: tabs.drag.is_some_and(|drag| drag.id == *id && drag.started),
            missing: false,
            next_quiet: next_quiet && *id != active && !hovered(*id),
            close_hovered: !fixed(*id) && look.hover == Some(Target::TabClose(*id)),
            close_pressed: !fixed(*id) && look.pressed == Some(Target::TabClose(*id)),
            pinned: false,
        };
        let active_pal = look
            .terminal
            .filter(|_| s.active && !fixed(*id))
            .map(|colors| crate::termtheme::active_tab_palette(pal, colors));
        let pal = active_pal.as_ref().unwrap_or(pal);
        let tab = tabs.get(*id);
        let gx = x + glyph_center(tw);
        let waiting = tab.is_some_and(|t| {
            t.attention.marked
                || t.cli_rename_status.is_some()
                || t.handover_waiting().is_some()
                || t.auto.waiting_status(t.resume_id.as_deref()).is_some()
        });
        let busy = tab.and_then(|t| t.busy(s.active));
        // Below the width of a centred icon and its attention badge, use a
        // static status dot. A moving 16 px mark would repaint adjacent tabs.
        if tw < 28. {
            let r = chrome::tab_rects_with(&metrics, x, tw, &s, &chrome::TabStyle::DEFAULT).tab;
            if s.active || s.hovered || s.dragging {
                p.fill(r, if s.active { pal.bar } else { pal.hover });
            }
            let ink = if waiting {
                pal.warn
            } else if busy.is_some() || s.active {
                pal.accent
            } else {
                pal.muted
            };
            let d = (tw * 0.6).min(8.);
            p.rbox(Rect::new(gx - d / 2., r.cy() - d / 2., d, d), d / 2., ink);
            if s.active {
                p.fill(Rect::new(x, TITLE_H - 5., tw, 2.), pal.accent);
            }
            hits.push((Rect { y: r.y + top, ..r }, Target::Tab(*id)));
            x += tw;
            continue;
        }
        let fitted;
        let label = if *ended && tw >= 64.0 {
            // Match the toolkit's text face and space reserved for the icon and close button.
            let face = if s.active { Face::Semibold } else { Face::Ui };
            let width = tw - if s.active || s.hovered { 64.0 } else { 46.0 };
            fitted = fit_ended_title(label, width, |text| p.measure(face, 12.5, text));
            &fitted
        } else {
            label
        };
        let hover_id = Id::new(("terminal-tab", id));
        let drawn = chrome::draw_tab_animated(p, pal, anim, hover_id, x, tw, w, label, &s);
        let fade = anim.get::<f32>(hover_id.with("hover")).unwrap_or(f32::from(u8::from(s.hovered)));
        moving |= !s.active && fade != f32::from(u8::from(s.hovered));
        let under = if s.active { pal.bar } else { mix(pal.title, pal.hover, fade) };
        let glyph = activity::Mark {
            icon: activity::Icon::of(*id, tab),
            x: gx,
            y: 23.,
            top: 0.,
            under,
            waiting,
            working: busy.is_some(),
            background: busy == Some(Busy::Background),
            ink: if s.active { pal.accent } else { pal.muted },
        };
        glyph.paint(p, pal, phase);
        if glyph.working && anim.animates() {
            animated.push((*id, activity::Mark { top, ..glyph }));
        }
        let mark = anim.toggle(("tab-mark", id), s.active, document::HOVER);
        moving |= mark != f32::from(u8::from(s.active));
        if mark > 0.0 && tw >= 30.0 {
            let color = if s.active { pal.accent } else { mdshared_ui::tokens::legible(pal.accent, under, 3.0) };
            p.rbox_a(Rect::new(x + 12.0, TITLE_H - 5.0, 16.0, 2.0), 1.0, color, mark);
        }
        // A goal Switch keeps for the tab's session: a ring while it runs, a faint one while it
        // is paused or met (the tooltip has the counter and the goal).
        if tw >= 36.0
            && let Some(active) = tabs.get(*id).and_then(|t| t.goal.as_ref().map(|g| g.active()).or(t.native_goal_ring))
        {
            let ink = if active { pal.accent } else { pal.muted };
            let ink = mdshared_ui::tokens::legible(ink, under, 3.0);
            // Keep a gap between the goal and the upper-right waiting badge.
            let ring = goal_ring(gx, x + tw, waiting);
            p.rbox(ring, 4.0, ink);
            p.rbox(ring.inset(1.5), 2.5, under);
            if active {
                p.rbox(ring.inset(3.0), 1.0, ink);
            }
        }
        let tab = Rect::new(drawn.tab.x, drawn.tab.y + top, drawn.tab.w, drawn.tab.h);
        hits.push((tab, Target::Tab(*id)));
        match drawn.close {
            // The fixed tabs cannot be closed: their close button is covered again.
            Some(c) if fixed(*id) => p.fill(c, under),
            Some(c) => hits.push((Rect::new(c.x, c.y + top, c.w, c.h), Target::TabClose(*id))),
            None => {}
        }
        x += tw;
    }
    p.restore(clip);
    p.restore_offset(origin);
    if let Some(open) = look.session_view {
        let r = Rect::new(strip.right() - 117.0 - chat_reserve, strip.y + 7.0, 105.0, strip.h - 14.0);
        let target = Target::SessionToggle;
        let bg = if look.pressed == Some(target) || look.hover == Some(target) {
            pal.hover
        } else if open {
            pal.on
        } else {
            pal.bar
        };
        p.rbox(r, 5.0, bg);
        p.text_center(Face::Semibold, 12.0, r, "Session view", pal.text);
        hits.push((r, target));
    }
    if let Some(tab) = oc {
        let r = Rect::new(strip.right() - 140.0, strip.y + 6.0, 128.0, strip.h - 12.0);
        let target = Target::FlipOpenCode(tab.id);
        p.rbox(r, 5.0, if look.hover == Some(target) || look.pressed == Some(target) { pal.hover } else { pal.on });
        p.text_center(Face::Semibold, 12.0, r, tab.flip_label(), pal.text);
        hits.push((r, target));
    } else if let Some(chat) = look.chat {
        crate::view::chat::strip_button(p, pal, strip, chat, look.hover, hits);
    }
    tabs.activity.marks = animated;
    moving
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new(label: &str, session: Option<&str>) -> NewTab {
        NewTab {
            label: label.into(),
            color: [1, 2, 3],
            session: session.map(str::to_string),
            account: Some("main".into()),
        }
    }

    fn three() -> (Tabs, [u64; 3]) {
        let mut t = Tabs::default();
        let a = t.open(new("a", Some("s-a")), Term::empty((10, 3)));
        let b = t.open(new("b", None), Term::empty((10, 3)));
        let c = t.open(new("c", Some("s-c")), Term::empty((10, 3)));
        (t, [a, b, c])
    }

    #[test]
    fn a_handover_tab_moves_beside_its_source_and_stays_shown() {
        let (mut t, [a, b, c]) = three();
        assert!(t.place_after(c, a));
        assert_eq!(t.list.iter().map(|x| x.id).collect::<Vec<_>>(), [a, c, b]);
        assert_eq!(t.active, Some(c));
        assert!(t.place_after(a, b));
        assert_eq!(t.list.iter().map(|x| x.id).collect::<Vec<_>>(), [c, b, a]);
        assert!(!t.place_after(a, a) && !t.place_after(a, 99) && !t.place_after(99, a));
    }

    #[test]
    fn opening_shows_the_new_tab_and_closing_shows_the_one_before() {
        let (mut t, [a, b, c]) = three();
        assert_eq!(t.active, Some(c));
        assert_eq!(t.close(b).map(|x| x.label), Some("b".into()));
        assert_eq!(t.active, Some(c), "closing a tab not shown leaves the shown one");
        t.close(c);
        assert_eq!(t.active, Some(a));
        t.close(a);
        assert_eq!(t.active, None, "the first tab gives way to Sessions");
        assert!(t.is_empty());
        assert!(t.close(a).is_none());
    }

    #[test]
    fn stepping_goes_round_through_the_sessions_tab() {
        let (mut t, [a, b, c]) = three();
        t.step(true);
        assert_eq!(t.active, None);
        t.step(true);
        assert_eq!(t.active, Some(a));
        t.step(false);
        t.step(false);
        assert_eq!(t.active, Some(c));
        t.step(false);
        assert_eq!(t.active, Some(b));
        assert!(t.activate(SESSIONS));
        assert_eq!(t.active, None);
        assert!(!t.activate(99));
        assert!(t.activate(a));
        assert_eq!(t.shown().map(|x| x.label.as_str()), Some("a"));
    }

    #[test]
    fn a_session_is_found_by_its_tab_until_the_tab_closes() {
        let (mut t, [a, _, c]) = three();
        assert_eq!(t.by_session("s-c", |_| true).map(|x| x.id), Some(c));
        assert_eq!(t.by_session("s-a", |_| true).map(|x| x.id), Some(a));
        assert!(t.by_session("other", |_| true).is_none());
        t.close(c);
        assert!(t.by_session("s-c", |_| true).is_none());
        assert_eq!(t.running(), 0, "terminals without a program do not run");
    }

    #[test]
    fn the_program_title_replaces_the_label_while_it_has_one() {
        let (mut t, [a, ..]) = three();
        let tab = t.get_mut(a).unwrap();
        assert_eq!(tab.title(), "a");
        tab.term.feed(b"\x1b]0;vim notes.md\x07");
        let set = tab.term.screen.take_title();
        assert_eq!(set.as_deref(), Some("vim notes.md"));
        tab.program_title = set.unwrap();
        assert_eq!(tab.title(), "vim notes.md");
        tab.program_title = "  ".into();
        assert_eq!(tab.title(), "a");
    }

    #[test]
    fn an_ended_tab_shows_the_launch_label_even_when_the_program_set_a_title() {
        let (mut t, [a, ..]) = three();
        let tab = t.get_mut(a).unwrap();
        tab.program_title = "a different title".into();
        tab.term.ended = Some(mdshared_pty::Exit { code: Some(0), signal: None });
        assert_eq!(tab.title(), "a (ended)");
    }

    #[test]
    fn a_long_ended_title_keeps_its_marker_as_the_tab_narrows() {
        let measure = |s: &str| s.chars().count() as f32;
        let title = "Çok uzun bir etiket (ended)";
        assert_eq!(fit_ended_title(title, 30.0, measure), title);
        assert_eq!(fit_ended_title(title, 12.0, measure), "Çok… (ended)");
        assert_eq!(fit_ended_title(title, 8.0, measure), "(ended)");
    }

    #[test]
    fn native_tab_uses_scout_icon_reduced_when_motion_off_and_repaints_only_icon_square() {
        use mdshared_text::Bitmap;
        use mdshared_ui::gfx::Gfx;
        use std::time::Instant;

        let pal = mdshared_ui::theme::DARK;
        let under = pal.bar;
        let render = |working: bool, motion: bool, elapsed_ms: u64| -> Bitmap {
            let mut act = activity::Activity::default();
            act.elapsed = std::time::Duration::from_millis(elapsed_ms);
            let phase = act.phase(motion);
            let mark = activity::Mark {
                icon: activity::Icon::Native,
                x: 24.0,
                y: 24.0,
                top: 0.0,
                under,
                ink: pal.accent,
                working,
                background: false,
                waiting: false,
            };
            let mut gfx = Gfx::new();
            let mut bmp = Bitmap::new(48, 48);
            let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
            p.fill(Rect::new(0.0, 0.0, 48.0, 48.0), [10, 20, 30]);
            mark.paint(&mut p, &pal, phase);
            act.marks.push((1, mark));
            // Hidden or paused stops the animation timer completely.
            assert!(act.deadline(Instant::now(), false).is_none());
            act.paused = true;
            assert!(act.deadline(Instant::now(), true).is_none());
            bmp
        };

        let idle = render(false, true, 0);
        let work_a = render(true, true, 400);
        let work_b = render(true, true, 950);
        let reduced = render(true, false, 0);
        let reduced_later = render(true, false, 750);

        assert_ne!(idle.pixels, work_a.pixels, "working Scout differs from idle");
        assert_ne!(work_a.pixels, work_b.pixels, "8-frame Scout animates across 1.5 s loop");
        assert_ne!(idle.pixels, reduced.pixels, "reduced working Scout differs from idle");
        assert_eq!(reduced.pixels, reduced_later.pixels, "reduced Scout is static when Animations are off");

        // Repaint touches ONLY the 16x16 icon square, leaving surrounding sentinel pixels untouched.
        let mut act = activity::Activity::default();
        act.elapsed = std::time::Duration::from_millis(375);
        let mark = activity::Mark {
            icon: activity::Icon::Native,
            x: 24.0,
            y: 24.0,
            top: 0.0,
            under,
            ink: pal.accent,
            working: true,
            background: false,
            waiting: false,
        };
        act.marks.push((1, mark));
        let bounds = act.bounds().unwrap();
        let mut gfx = Gfx::new();
        let mut bmp = Bitmap::new(48, 48);
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
        let sentinel = [11, 22, 33];
        p.fill(Rect::new(0.0, 0.0, 48.0, 48.0), sentinel);
        assert!(act.repaint(&mut p, &pal, bounds, |_| {}));
        // Corner pixel (2, 2) is outside the 16x16 icon square (16..32, 16..32) and must stay untouched (BGRA).
        let corner = (2 * 48 + 2) * 4;
        assert_eq!(&bmp.pixels[corner..corner + 3], &[sentinel[2], sentinel[1], sentinel[0]]);
    }
}
