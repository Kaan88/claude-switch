//! The native agent's side of a chat tab (docs/NATIVE-AGENT-PLAN.md, N7): a [`Port`] over one
//! `claude_switch_agent::Session`, so the OpenCode chat pane draws it unchanged. Commands become
//! session calls; the session's events and its conversation become [`Update`]s.
//!
//! The conversation is rebuilt into items only when the session's version moves, and the items
//! are sent as a diff (a reset only the first time). Streamed text that is not in the stored
//! conversation yet is shown from the events, under its message, until the stored one has it.
//! Commands the agent does not have (models, agents, slash commands, compaction, undo, sessions)
//! are answered with a notice and their text put back, never dropped.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use claude_switch_agent::shown::{Shown, ShownKind};
use claude_switch_agent::{Answer, End, Event, Failure, Session};
use claude_switch_core::transcript::{Item, ItemId, ItemKind, NoticeKind, ToolCard, ToolState};

use crate::attention::Happened;
use crate::opencode_chat::panels::{
    Child, ChildState, DiffLoadState, FileDiffItem, FileDiffStatus, MAX_DIFF_FILES, MAX_PATCH_BYTES, McpLoadState,
    McpServer, McpStatus, Shell, TodoItem, TodoStatus,
};
use crate::opencode_chat::types::{
    Activity, Ask, AskDeadline, AskKey, Choice, Command, CommandInfo, Covers, Decision, Field, FieldKind, FormAsk,
    LinkState, ModelInfo, ModelRef, NativeScope, Outgoing, PermissionAsk, Port, PromptText, RevertBusy, RevertFile,
    RevertInfo, RunState, SendState, SendTarget, SessionCheck, SessionCommand, SessionList, SessionSummary,
    SessionTarget, Status, Step, StepKind, Unsent, Update,
};
use claude_switch_agent::commands::CustomCommand;
use claude_switch_agent::session::{OpeningContext, Typed};
use claude_switch_agent::subagents::ChildState as SubState;
use claude_switch_agent::tools::question::{self, Question};
use claude_switch_agent::tools::shells::Ending;
use claude_switch_agent::undo::{FileChange, Staged};
use claude_switch_core::config::{NativeCommandMatch, NativeRuleKind, shown_model, split_version};
use serde_json::Value;
use std::path::{Path, PathBuf};

mod cards;
mod decoder;
mod notices;
mod peers;
pub(crate) mod review_log;
mod reviewed;

use notices::Notice;
mod command;
mod flows;
pub(crate) mod goal;
mod kept;
pub(crate) mod limit;
mod live;

pub type Wake = Arc<dyn Fn() + Send + Sync>;
/// A written summary with the conversation's version it covers, or why there is none.
pub type Summarized = Result<(claude_switch_agent::compaction::Written, u64), String>;
const CONTEXT_FULL: &str =
    "The conversation still does not fit after compaction and one retry. Hand it over to a new tab.";
/// What the tab says of a turn's text that is on screen and in no file: the advice first, the error after it.
/// Shown where [`End::TurnLimit`] ended a turn.
pub(crate) const TURN_LIMIT: &str = "Switch stopped here: the limit of model calls without a new message from you was reached. Send a message to go on.";
const NOT_SAVED: &str = "Not saved: what the model wrote is still on screen; copy it if you need it.";
#[derive(Debug)]
pub enum CompactionOutcome {
    Applied,
    Discarded,
    /// `refused`: by the service, for good.
    Failed {
        refused: bool,
    },
}

/// A message sent while a model change waits, for the model and effort picked then. Any other pick
/// leaves it held for the user.
pub(crate) struct SwitchSend {
    id: String,
    target: SendTarget,
    /// As [`Waiting::behind`].
    behind: Option<u64>,
}

impl SwitchSend {
    pub(crate) fn id(&self) -> &str {
        &self.id
    }
}

pub const ENDPOINT_CHANGED: &str =
    "This tab's endpoint changed. Choose a model again or restore the endpoint in Settings.";

/// Said when a message is kept because another model, effort or endpoint is chosen by now.
pub const TARGET_CHANGED: &str =
    "Not sent: the message was for another model or effort. Choose Send now to send it to the one selected now.";

/// Said when a handover is asked for while another model or effort is picked and not changed to yet.
pub(crate) const HANDOVER_AFTER_CHANGE: &str =
    "Hand over once the model has changed, after the messages that wait for it.";

/// Said when another model or effort is picked while a handover waits or is being written.
pub(crate) const CHANGE_AFTER_HANDOVER: &str =
    "A handover is under way. Cancel it first to change the model or effort.";

const HANDOVER_HELD: &str = "The model is changing, so the handover was not sent. Choose Send now once it has changed.";

/// A message that goes by itself in this session, in `Inner::line`. Its text stays in the held
/// outgoing record: whoever takes it out of the line leaves it held for the user.
#[derive(Clone)]
struct Waiting {
    id: String,
    /// The undo the user confirmed for it: checked again when it is delivered.
    expected: Option<RevertInfo>,
    /// The goal that was set before it and had not started then: the goal's prompt goes first.
    behind: Option<u64>,
}

/// What the message at the head of the line does now.
enum Turn {
    Go,
    /// It waits, and its row says for what.
    Wait(&'static str),
    /// It cannot go: held for the user, with the reason.
    Unsent(&'static str),
}

const AFTER_CHECK: &str = "Goes in once the picture check is done.";
const AFTER_GOAL: &str = "Goes in once the goal has started.";
const AFTER_STOP: &str = "Goes in once the current step has stopped.";
const AFTER_EARLIER: &str = "Goes in after the message before it.";

/// The version of the page of a subagent that waits for its place.
const WAITING: u64 = u64::MAX - 1;
const CHECKING_PICTURES: &str = "Checking whether this model can take pictures.";
const PICTURES_UNKNOWN: &str =
    "Could not tell if this model can take pictures. Your message and pictures were kept unsent.";
const PICTURES_UNSUPPORTED: &str = "This model can’t take pictures. Your message and pictures were kept unsent.";

pub(crate) type ModelLookupEntry = (String, bool, ModelInfo);
type PendingMcp = (Vec<claude_switch_agent::mcp::ServerSpec>, Vec<(String, String, String)>);

type ModelLookup = mdshared_app::job::Job<Vec<ModelInfo>>;

/// What the tab reads of its chat without the pane: the context in use and how the last turn
/// ended, for the handover point (N8).
/// A saved "Always" approval queued from the agent thread:
/// `(kind, patterns with explicit match kind, optional server fingerprint)`.
pub type PendingRule = (NativeRuleKind, Vec<(String, NativeCommandMatch)>, Option<String>);

#[derive(Default)]
pub struct Meter {
    card_reviews: Mutex<Arc<std::sync::atomic::AtomicUsize>>,
    pub(crate) restore_plan: std::sync::atomic::AtomicBool,
    pub(crate) peers: Mutex<peers::Peers>,
    pub(crate) limit: Mutex<limit::Limit>,
    pub(crate) goal: Mutex<Option<goal::Goal>>,
    /// Carry a finished turn's deferred title through a model switch.
    pub(crate) title_waits: std::sync::atomic::AtomicBool,
    /// Whether next-prompt suggestions are enabled for this native tab (`Settings › Chat`).
    pub prompt_suggestions: std::sync::atomic::AtomicBool,
    /// A finished turn waits for an idle next-prompt suggestion request.
    pub(crate) suggest_waits: std::sync::atomic::AtomicBool,
    pub writer: Mutex<crate::compact_runner::WriterUsage>,
    pub signed_out: std::sync::atomic::AtomicBool,
    pub endpoint_changed: std::sync::atomic::AtomicBool,
    pub history_changed: std::sync::atomic::AtomicBool,
    /// Tokens in the context at the newest model call.
    pub tokens: std::sync::atomic::AtomicU64,
    /// The last turn ended because the conversation no longer fits the model.
    pub full: std::sync::atomic::AtomicBool,
    /// A lower effective context window learned from a provider refusal: `(window, edit_version)`.
    pub lowered_window: Mutex<Option<(u64, u64)>>,
    /// Latest explicit user/Settings context-window edit version applied to this tab.
    pub window_version: std::sync::atomic::AtomicU64,
    /// A new window pushed from Settings or another tab on the same model.
    pub window_override: Mutex<Option<Option<u64>>>,
    /// No turn runs and nothing waits for an answer.
    pub idle: std::sync::atomic::AtomicBool,
    /// The opening job has delivered the port, before its first drain.
    pub opened_for_switch: std::sync::atomic::AtomicBool,
    /// Calls of MCP servers do (a worker's job): a model pick waits for them.
    pub jobs: std::sync::atomic::AtomicBool,
    /// A handover or compaction summary is being written: a model pick waits for it.
    pub(crate) writing: std::sync::atomic::AtomicBool,
    /// A requested handover is waiting for active subagents to finish.
    pub(crate) handover_waiting: std::sync::atomic::AtomicBool,
    /// The summary being written is a requested handover's.
    pub(crate) handover_writing: std::sync::atomic::AtomicBool,
    /// Messages wait in the line or are still being saved: a handover goes after them.
    pub(crate) sends_wait: std::sync::atomic::AtomicBool,
    /// Submission IDs accepted by the send gate (used to settle a handover only when its own
    /// submission id is accepted; survives in-place ModelSwitch/McpRestart/FolderMove replacements).
    pub(crate) accepted_sends: Mutex<Vec<String>>,
    /// Rules saved by "Always" in this tab: `(kind, patterns, optional_mcp_fingerprint)` (B20).
    pub always: Mutex<Vec<PendingRule>>,
    /// Session-only rules granted by "Allow for this session" on non-Bash cards (kept across
    /// Settings syncs in `Live::session_only_rules`, never persisted to Settings).
    pub session_only: Mutex<Vec<PendingRule>>,
    /// Separate "always run outside the sandbox" command prefixes saved from refusal cards (C2).
    pub always_outside: Mutex<Vec<String>>,
    /// Build caches allowed from a card, for the folders of Settings that commands may write to.
    pub allow_folders: Mutex<Vec<std::path::PathBuf>>,
    /// Revisit the next batch even if a switch changed between approval and event delivery.
    pub rules_changed: std::sync::atomic::AtomicBool,
    /// The model and effort the picker chose; the window moves the tab to it once its turn is
    /// over.
    pub switch: Mutex<Option<ModelRef>>,
    /// An explicit pick after sign-out authorizes this sign-in only. Do not keep it alive.
    pub(crate) picked_sign_in: Mutex<Weak<claude_switch_agent::chatgpt::Signed>>,
    /// A removed or replaced pick holds submissions until an explicit new choice.
    pub(crate) selection_invalid: std::sync::atomic::AtomicBool,
    /// What the session runs on, for as long as it is open.
    opened: Option<SendTarget>,
    pub(crate) destinations: Mutex<Vec<claude_switch_core::config::Endpoint>>,
    pub(crate) switch_key: Mutex<Option<crate::native_chat_tab::SwitchKey>>,
    /// Only explicit submissions for the pending destination travel with it, bound to the
    /// endpoint identity they were meant for. The pane's normal held records own the text/pictures.
    pub(crate) switch_sends: Mutex<Vec<SwitchSend>>,
    /// The user pressed Stop: the window ends a handover that waits or is being written.
    pub(crate) stop_asked: std::sync::atomic::AtomicBool,
    /// Servers of the folder's `.mcp.json` that `/mcp allow` let run; the window saves them in
    /// Settings and starts the tab's session again once its turn is over.
    /// Project servers allowed with `/mcp allow`: name and the mark of the entry as shown.
    pub allow_mcp: Mutex<Vec<(String, String)>>,
    /// Updated list of unapproved project `.mcp.json` servers after Settings or `/mcp allow`
    /// changed; applied at the next drain.
    pub mcp_waiting: Mutex<Option<Vec<(String, String, String)>>>,
    /// `/compact` was asked (M5 L1): the window writes the summary once the tab is idle.
    pub compact: std::sync::atomic::AtomicBool,
    /// Access to the session for history reads and close, while the pane owns it.
    session: Mutex<Weak<Session>>,
    // A save may finish between the opening worker's read and publication.
    opening_keys: Mutex<Vec<claude_switch_agent::Secret>>,
    /// Latest MCP tool configuration pushed while the tab was still opening on a worker.
    pending_mcp: Mutex<Option<PendingMcp>>,
    /// Settings may change the primary provider or any fallback while the tab opens.
    pub(crate) search_loading: std::sync::atomic::AtomicBool,
    pending_search: Mutex<Option<crate::native_chat_tab::SearchProviders>>,
    pending_images: Mutex<Option<std::collections::HashMap<String, bool>>>,
    /// The sign-in's list was read again while the tab was still opening.
    pending_versions: Mutex<Option<Vec<claude_switch_core::config::ModelVersion>>>,
    /// Since when the tab is idle, for the cold-cache rule; `None` while a turn runs.
    pub idle_since: Mutex<Option<std::time::Instant>>,
    /// A summary the window wrote and the version it was written from, or why none was, with
    /// whether it is an automatic one, said by its muted line alone. The pane compacts the
    /// session with it at its next drain.
    pub compacted: Mutex<Option<(bool, Summarized)>>,
    pub compaction_outcome: Mutex<Option<CompactionOutcome>>,
    notices: Mutex<TranscriptNotices>,
}

/// How a live native tab is being replaced in place.
pub(crate) enum ReplaceKind {
    /// Model or endpoint switch (including startup switch and credential rebind).
    ModelSwitch { reviewer: Option<Box<claude_switch_agent::Config>> },
    /// Same-endpoint, same-model restart after `/mcp allow`.
    McpRestart,
    /// Moving an open native tab to another working folder (drops folder-scoped pending grants).
    FolderMove { folder: std::path::PathBuf },
    /// Handover into a new session on the same tab.
    Handover,
    /// `/clear` or Clear button: starts a fresh empty session in the same tab.
    Clear,
}

impl Meter {
    pub(crate) fn for_endpoint(
        opened: &claude_switch_core::config::Endpoint,
        model: ModelRef,
        choices: &[claude_switch_core::config::Endpoint],
    ) -> Self {
        let opened = SendTarget { endpoint: opened.clone(), model };
        Self { opened: Some(opened), destinations: Mutex::new(choices.to_vec()), ..Self::default() }
    }

    /// Transfers every piece of `self` to `next` on a live tab replacement.
    /// Exhaustively destructured so any new `Meter` field fails to compile until decided.
    pub(crate) fn transfer_to(&self, next: &Self, kind: ReplaceKind) {
        use std::sync::atomic::Ordering;
        let Self {
            card_reviews,
            restore_plan,          // retry a failed plan decision in the same session
            peers: _,              // consent ends with this pair of live tabs
            limit,                 // carried on McpRestart/FolderMove; dropped on ModelSwitch/Handover/Clear
            goal, // carried on ModelSwitch/McpRestart/FolderMove (with switched reviewer); dropped on Handover/Clear
            title_waits, // carried on ModelSwitch/McpRestart/FolderMove; dropped on Handover/Clear
            prompt_suggestions: _, // set from current chat preference on next
            suggest_waits, // carried on ModelSwitch/McpRestart/FolderMove; dropped on Handover/Clear
            writer, // carried on ModelSwitch/McpRestart/FolderMove; dropped on Handover/Clear
            signed_out: _, // recomputed with the bound endpoint
            endpoint_changed: _, // dropped: recomputed for the new Live's bound endpoint
            history_changed: _, // dropped: verified fresh by prepare_history_read
            tokens, // carried on ModelSwitch/McpRestart/FolderMove; dropped on Handover/Clear
            full: _, // dropped: re-evaluated on the new model's context window
            lowered_window: _, // recorded against the original endpoint/model before replacement; recomputed on next
            window_version: _, // starts fresh for destination endpoint/model
            window_override: _, // recomputed from destination settings
            idle: _, // dropped: recomputed on the new pane's first drain
            opened_for_switch: _, // dropped: startup deferral flag for the replaced Preparing port
            jobs: _, // carried inside Session::reopen_file for ModelSwitch; waited for on FolderMove/Handover
            writing: _, // waited for on switches/handovers; dropped on Clear
            handover_waiting: _, // waited for on switches/handovers; dropped on Clear
            handover_writing: _, // as `writing`
            sends_wait: _, // recomputed on the new pane's first drain
            accepted_sends, // carried on ModelSwitch/McpRestart/FolderMove; dropped on Handover/Clear
            always, // carried defensively (keep_native_always drains beforehand; dropped on FolderMove)
            session_only, // carried on same-folder ModelSwitch/McpRestart; dropped on FolderMove/Handover/Clear
            always_outside, // carried defensively (keep_native_always drains beforehand; dropped on FolderMove)
            allow_folders, // carried: holds for every tab
            rules_changed: _, // dropped: recomputed for the replacement tab's folder & rules
            switch, // carried on non-Clear replacements and synced onto next.session()
            picked_sign_in, // follows the pending explicit choice only
            selection_invalid, // carried on non-Clear replacements and synced onto next.session()
            opened: _, // dropped: next holds the destination endpoint
            destinations, // carried when pending_switch is Some so Settings replacements invalidate it
            switch_key, // carried on non-Clear replacements with switch
            switch_sends, // carried on same-conversation replacements; dropped on Handover/Clear
            stop_asked: _, // dropped: a handover that Stop ends is never replaced meanwhile
            allow_mcp, // carried on same-folder replacements; dropped on FolderMove
            mcp_waiting: _, // rebuilt for the destination folder on next
            compact, // carried on ModelSwitch/McpRestart/FolderMove; dropped on Handover/Clear
            session: _, // dropped: old session is closed by reopen_file/handover_to/Clear
            opening_keys: _, // dropped: already protected on old session and merged into file redactor
            pending_mcp: _, // rebuilt from current settings for destination folder on next
            pending_images: _, // rebuilt for the destination endpoint
            pending_versions: _, // rebuilt for the destination endpoint
            search_loading: _,
            pending_search: _,     // rebuilt from current settings on next
            idle_since,            // carried on ModelSwitch/McpRestart/FolderMove; dropped on Handover/Clear
            compacted: _,          // waited for on switches/handovers; dropped on Clear
            compaction_outcome: _, // waited for on switches/handovers; dropped on Clear
            notices: _,            // carried on ModelSwitch/McpRestart via inherit_notices in native_pane_full_mode
        } = self;
        // A log check can refund a reservation after this replacement.
        *next.card_reviews.lock().unwrap() = card_reviews.lock().unwrap().clone();

        // Carry pending selection and invalid-selection gate under the unified switch -> session lock order.
        let (pending_switch, pending_key, old_destinations, invalid) = if matches!(kind, ReplaceKind::Clear) {
            switch.lock().unwrap().take();
            switch_key.lock().unwrap().take();
            switch_sends.lock().unwrap().clear();
            selection_invalid.store(false, Ordering::Release);
            (None, None, None, false)
        } else {
            let pending_switch = switch.lock().unwrap().take();
            let pending_key = switch_key.lock().unwrap().take();
            let old_destinations = pending_switch.as_ref().map(|_| destinations.lock().unwrap().clone());
            let invalid = self.is_selection_invalid();
            selection_invalid.store(false, Ordering::Release);
            (pending_switch, pending_key, old_destinations, invalid)
        };
        let next_session = {
            let mut next_switch = next.switch.lock().unwrap();
            let slot = next.session.lock().unwrap();
            *next_switch = pending_switch.clone();
            if pending_switch.is_some() {
                *next.picked_sign_in.lock().unwrap() = std::mem::take(&mut *picked_sign_in.lock().unwrap());
            }
            if let Some(old_dests) = old_destinations {
                *next.destinations.lock().unwrap() = old_dests;
            }
            *next.switch_key.lock().unwrap() = pending_key;
            next.selection_invalid.store(invalid, Ordering::Release);
            slot.upgrade()
        };
        if let Some(session) = next_session.as_ref() {
            if invalid {
                session.selection_invalid(true);
            }
            if let Some(pick) = pending_switch.as_ref() {
                next.hold_switch(session, pick);
            }
        }

        next.allow_folders.lock().unwrap().append(&mut *allow_folders.lock().unwrap());
        if !matches!(kind, ReplaceKind::FolderMove { .. }) {
            next.always.lock().unwrap().append(&mut *always.lock().unwrap());
            next.always_outside.lock().unwrap().append(&mut *always_outside.lock().unwrap());
            *next.allow_mcp.lock().unwrap() = std::mem::take(&mut *allow_mcp.lock().unwrap());
        } else {
            // Folder-scoped pending approvals never travel into a different working folder.
            always.lock().unwrap().clear();
            always_outside.lock().unwrap().clear();
            allow_mcp.lock().unwrap().clear();
        }
        if matches!(kind, ReplaceKind::ModelSwitch { .. } | ReplaceKind::McpRestart) {
            next.session_only.lock().unwrap().append(&mut *session_only.lock().unwrap());
        } else {
            session_only.lock().unwrap().clear();
        }

        if !matches!(kind, ReplaceKind::Clear | ReplaceKind::Handover) {
            next.restore_plan.store(restore_plan.swap(false, Ordering::AcqRel), Ordering::Release);
        }
        match kind {
            ReplaceKind::ModelSwitch { reviewer } => {
                if let Some(mut g) = goal.lock().unwrap().take() {
                    g.switched(next_session.as_deref(), reviewer.map(|c| *c));
                    *next.goal.lock().unwrap() = Some(g);
                }
                *next.switch_sends.lock().unwrap() = std::mem::take(&mut *switch_sends.lock().unwrap());
                next.accepted_sends.lock().unwrap().append(&mut *accepted_sends.lock().unwrap());
                next.title_waits.store(title_waits.swap(false, Ordering::AcqRel), Ordering::Release);
                next.suggest_waits.store(suggest_waits.swap(false, Ordering::AcqRel), Ordering::Release);
                let usage = std::mem::take(&mut *writer.lock().unwrap());
                if usage != Default::default() {
                    next.writer.lock().unwrap().add(usage);
                }
                next.tokens.store(tokens.load(Ordering::Relaxed), Ordering::Relaxed);
                *next.idle_since.lock().unwrap() = *idle_since.lock().unwrap();
                next.compact.store(compact.load(Ordering::Relaxed), Ordering::Relaxed);
            }
            ReplaceKind::McpRestart | ReplaceKind::FolderMove { .. } => {
                *next.limit.lock().unwrap() = std::mem::take(&mut *limit.lock().unwrap());
                if let Some(mut g) = goal.lock().unwrap().take() {
                    g.switched(next_session.as_deref(), None);
                    *next.goal.lock().unwrap() = Some(g);
                }
                *next.switch_sends.lock().unwrap() = std::mem::take(&mut *switch_sends.lock().unwrap());
                next.accepted_sends.lock().unwrap().append(&mut *accepted_sends.lock().unwrap());
                next.title_waits.store(title_waits.swap(false, Ordering::AcqRel), Ordering::Release);
                next.suggest_waits.store(suggest_waits.swap(false, Ordering::AcqRel), Ordering::Release);
                let usage = std::mem::take(&mut *writer.lock().unwrap());
                if usage != Default::default() {
                    next.writer.lock().unwrap().add(usage);
                }
                next.tokens.store(tokens.load(Ordering::Relaxed), Ordering::Relaxed);
                *next.idle_since.lock().unwrap() = *idle_since.lock().unwrap();
                next.compact.store(compact.load(Ordering::Relaxed), Ordering::Relaxed);
            }
            ReplaceKind::Handover | ReplaceKind::Clear => {}
        }
    }

    pub(crate) fn is_selection_invalid(&self) -> bool {
        let slot = self.session.lock().unwrap();
        match slot.upgrade() {
            Some(session) => session.is_selection_invalid(),
            None => self.selection_invalid.load(std::sync::atomic::Ordering::Acquire),
        }
    }

    pub(crate) fn is_suspended(&self) -> bool {
        self.switch.lock().unwrap().is_some()
            || self.selection_invalid.load(std::sync::atomic::Ordering::Acquire)
            || self.session().is_some_and(|session| session.is_suspended())
    }

    pub(crate) fn invalidate_selection(&self) {
        self.switch_key.lock().unwrap().take();
        self.switch_sends.lock().unwrap().clear();
        let session = {
            let slot = self.session.lock().unwrap();
            self.selection_invalid.store(true, std::sync::atomic::Ordering::Release);
            slot.upgrade()
        };
        if let Some(session) = session {
            session.selection_invalid(true);
            session.switching(false);
        }
    }

    /// Why no handover may begin now. This and [`Self::change_refused`] keep a handover and a model
    /// change that waits apart: every way to either asks here. Together each would wait for the
    /// other, and what was sent between them would lose its place.
    pub(crate) fn handover_refused(&self) -> Option<&'static str> {
        let changing = self.switch.lock().unwrap().is_some() || !self.switch_sends.lock().unwrap().is_empty();
        changing.then_some(HANDOVER_AFTER_CHANGE)
    }

    /// Why no other model or effort may be picked now.
    pub(crate) fn change_refused(&self) -> Option<&'static str> {
        use std::sync::atomic::Ordering::Acquire;
        (self.handover_waiting.load(Acquire) || self.handover_writing.load(Acquire)).then_some(CHANGE_AFTER_HANDOVER)
    }

    fn hold_switch(&self, session: &Session, pick: &ModelRef) {
        if self.opened.as_ref().is_some_and(|on| on.model.provider == pick.provider)
            && !self.endpoint_changed.load(std::sync::atomic::Ordering::Relaxed)
        {
            session.switching_on_endpoint();
        } else {
            session.switching(true);
        }
    }

    /// False if the pick is refused.
    pub(crate) fn pick_before_ready(&self, model: ModelRef) -> bool {
        if self.change_refused().is_some() {
            return false;
        }
        let session = {
            let mut switch = self.switch.lock().unwrap();
            let slot = self.session.lock().unwrap();
            *switch = Some(model.clone());
            self.selection_invalid.store(false, std::sync::atomic::Ordering::Release);
            slot.upgrade()
        };
        if let Some(session) = session {
            self.hold_switch(&session, &model);
            session.selection_invalid(false);
        }
        true
    }

    /// Where a message sent now goes ([`Port::native_target`]). `None` while no valid model is
    /// chosen.
    pub(crate) fn target(&self, pending: bool) -> Option<SendTarget> {
        if self.is_selection_invalid() {
            return None;
        }
        if pending && let Some(model) = self.switch.lock().unwrap().clone() {
            let endpoint = self.destinations.lock().unwrap().iter().find(|e| e.name == model.provider).cloned()?;
            return Some(SendTarget { endpoint, model });
        }
        self.opened.clone()
    }

    /// Takes the messages out of `switch_sends` that were sent for another target than the tab's
    /// now. They stay held; whether there were any.
    fn drop_other_sends(&self) -> bool {
        // Asked on every drain, and the target holds a copy of the endpoint's model list.
        if self.switch_sends.lock().unwrap().is_empty() {
            return false;
        }
        let now = self.target(true);
        let mut sends = self.switch_sends.lock().unwrap();
        let before = sends.len();
        sends.retain(|sent| now.as_ref().is_some_and(|now| sent.target.same(now)));
        sends.len() != before
    }

    pub(crate) fn session(&self) -> Option<Arc<Session>> {
        self.session.lock().unwrap().upgrade()
    }

    pub(crate) fn protect_key(&self, key: claude_switch_agent::Secret) -> Option<Arc<Session>> {
        let mut pending = self.opening_keys.lock().unwrap();
        let Some(session) = self.session() else {
            pending.push(key);
            return None;
        };
        session.protect_key(&key);
        Some(session)
    }

    /// Applies updated MCP servers to an open session, or queues them for a tab still opening so
    /// its first request picks them up without losing the Settings edit.
    pub(crate) fn update_mcp(
        &self,
        specs: Vec<claude_switch_agent::mcp::ServerSpec>,
        waiting: Vec<(String, String, String)>,
    ) -> bool {
        let mut pending = self.pending_mcp.lock().unwrap();
        let Some(session) = self.session() else {
            *pending = Some((specs, waiting));
            return false;
        };
        drop(pending);
        let changed = session.update_mcp(specs);
        *self.mcp_waiting.lock().unwrap() = Some(waiting);
        changed
    }

    /// Applies an updated WebSearch provider to an open session, or queues it for a tab still
    /// opening so its first request picks it up.
    pub(crate) fn update_search(&self, search: crate::native_chat_tab::SearchProviders) -> bool {
        let mut pending = self.pending_search.lock().unwrap();
        let Some(session) = self.session() else {
            *pending = Some(search);
            return false;
        };
        drop(pending);
        session.set_search_providers(search.0, search.1)
    }

    pub(crate) fn update_model_images(&self, images: std::collections::HashMap<String, bool>) {
        let mut pending = self.pending_images.lock().unwrap();
        let Some(session) = self.session() else {
            *pending = Some(images);
            return;
        };
        drop(pending);
        session.set_model_images(images);
    }

    /// The faster versions the endpoint's list names now, for the session's next request.
    pub(crate) fn update_versions(&self, versions: Vec<claude_switch_core::config::ModelVersion>) {
        let mut pending = self.pending_versions.lock().unwrap();
        let Some(session) = self.session() else {
            *pending = Some(versions);
            return;
        };
        drop(pending);
        session.set_versions(versions);
    }

    pub(crate) fn session_at_rest(&self) -> bool {
        self.session().is_some_and(|session| session.is_at_rest() && !session.has_active_children())
    }

    /// Authoritative check for running background MCP/worker calls: reads the live session's
    /// ledger directly when attached so switches never see a stale cached `jobs` flag.
    pub(crate) fn has_running_calls(&self) -> bool {
        self.session()
            .map_or_else(|| self.jobs.load(std::sync::atomic::Ordering::Relaxed), |session| session.has_running_calls())
    }

    pub(crate) fn inherit_notices(&self, previous: &Self) {
        if let (Some(session), Some(old)) = (self.session(), previous.session()) {
            session.inherit_instruction_notes(&old);
        }
        *self.notices.lock().unwrap() = std::mem::take(&mut *previous.notices.lock().unwrap());
    }

    #[cfg(test)]
    pub(crate) fn instruction_notices(&self) -> Vec<String> {
        self.notices.lock().unwrap().instructions.iter().flatten().map(|notice| notice.text.clone()).collect()
    }
}

#[derive(Debug, Default)]
struct TranscriptNotices {
    instructions: Option<Vec<Notice>>,
    mcp: Vec<Notice>,
}

/// The saved sessions a tab's `/sessions` picker offers, newest first. Run off the window thread.
pub type Lister = Arc<dyn Fn() -> Vec<SessionSummary> + Send + Sync>;
/// A list read off the window thread, by request, until the next drain takes it.
type Listed = Arc<Mutex<Option<(u64, Vec<SessionSummary>)>>>;

/// Prompts, with what follows each, in one page of a long conversation.
pub const PAGE_PROMPTS: usize = 40;

/// The tab's own command: how many subagents run at once (E10: 4 unless set in the chat).
pub const SUBAGENTS: &str = "subagents";

/// The tab's own command: the MCP servers, and `/mcp allow NAME` for a project's (E5).
pub const MCP: &str = "mcp";

/// The built-in slash commands a native tab answers.
pub const CLIENT_COMMANDS: &[&str] = &[
    "clear",
    "compact",
    "context",
    "effort",
    "goal",
    "model",
    "new",
    "permissions",
    "redo",
    "sessions",
    "tasks",
    "undo",
];
pub const BTW: &str = "btw";
/// Said after a Stop that came before the model answered at all.
const STOPPED_UNANSWERED: &str = "Stopped before an answer. The message stays in the conversation.";
const WENT_IN: &str = "That message already went in, so it can't be taken back.";

/// What a native tab says when asked for something only OpenCode does.
pub const NOT_HERE: &str = "The native agent does not do that yet.";
/// Said when `/compact` is taken: the summary is written with the handover writer in Settings.
pub const COMPACTING: &str = "Writing a summary to compact this conversation, with the handover writer in Settings…";
/// Said when a model is picked while a handover or compaction summary is being written.
pub const WAITS_FOR_SUMMARY: &str = "The model changes once the summary finishes.";
/// Said when a model is picked while only background subagents are still running.
pub const WAITS_FOR_CHILDREN: &str = "The model changes once running subagents finish.";
/// Said when a handover is requested while background subagents are still running.
pub const HANDOVER_WAITS_FOR_CHILDREN: &str = "The handover starts once running subagents finish.";
/// Said for both where what they wait for is a paused workflow: that does not finish by itself.
pub const WAITS_FOR_PAUSED_WORKFLOW: &str =
    "The model changes once the paused workflow is resumed or stopped, in the Agents tab.";
pub const HANDOVER_WAITS_FOR_PAUSED_WORKFLOW: &str =
    "The handover starts once the paused workflow is resumed or stopped, in the Agents tab.";
/// Said when a handover is requested while messages sent before it still wait to go in.
pub const HANDOVER_WAITS_FOR_SENDS: &str = "The handover starts once the messages you sent before it have gone in.";
/// Said while a requested handover's summary is being written.
pub const HANDOVER_WRITING: &str = "The chat goes on in a new session once the summary is written.";
/// Said when a handover is requested while the current turn or permission question is still open.
pub const HANDOVER_WAITS_FOR_TURN: &str = "The handover starts once the current turn finishes.";
/// Composer `NativeAction` id for cancelling a pending model switch waiting on a summary.
pub(crate) const CANCEL_SWITCH: u32 = 9;
/// Composer `NativeAction` id for stopping active subagents while a handover waits on them.
pub(crate) const STOP_HANDOVER_CHILDREN: u32 = 10;
/// Composer `NativeAction` id for cancelling a handover waiting on active subagents.
pub(crate) const CANCEL_HANDOVER: u32 = 11;
/// Said once a compaction that was asked for (`/compact` or the menu) has landed. An automatic one
/// is quiet: the muted line alone.
pub const COMPACTED: &str =
    "Compacted: the model goes on from the summary. The earlier conversation stays above and in its file.";

/// The worker jobs that `run` calls of MCP servers started in `shown`, before message `undone`.
fn worker_runs_of(
    shown: &[claude_switch_agent::shown::Shown],
    undone: Option<usize>,
) -> Vec<crate::opencode_chat::panels::WorkerRun> {
    use crate::opencode_chat::panels::WorkerRun;
    use crate::opencode_chat::session::worker_runs::started_jobs;
    let mut runs: Vec<WorkerRun> = Vec::new();
    for s in shown.iter().filter(|s| !s.inherited && undone.is_none_or(|at| s.message < at)) {
        let ShownKind::Tool { id, name, input, result: Some((text, false)), .. } = &s.kind else { continue };
        if !(name.starts_with(claude_switch_agent::mcp::PREFIX) && name.ends_with("__run")) {
            continue;
        }
        let Some((job, worker)) = started_jobs(text).into_iter().next() else { continue };
        if runs.iter().any(|r| r.job == job) {
            continue;
        }
        let mut call = claude_switch_core::bridge::WorkerCall::from_input(input);
        if call.worker.is_none() {
            call.worker = worker;
        }
        runs.push(WorkerRun { job, call: id.clone(), input: call, started: Some(s.created * 1000), state: None });
    }
    runs
}

/// The MCP panel's word for a `.mcp.json` server that waits for `/mcp allow`.
pub const MCP_NOT_ALLOWED: &str = "not allowed yet";

/// What a permission card offers beside "Allow once" and "Reject".
#[derive(Default)]
struct Offer {
    card: CardChoices,
    /// "Always" saves to the list of what may run outside the sandbox.
    outside: bool,
    /// The patterns "Always" saves for a command.
    kinds: Vec<(String, NativeCommandMatch)>,
}

/// The fields of a [`PermissionAsk`] that say so.
#[derive(Default, PartialEq)]
struct CardChoices {
    native_scope: Option<NativeScope>,
    save: Vec<String>,
    for_session: bool,
    covers: Covers,
}

/// The window's end of one native chat.
pub struct NativePort {
    inner: Mutex<Inner>,
    wake: Wake,
}

enum Reverted {
    Staged(Staged, bool),
    /// The files left as they are, and the size with the turns brought back.
    Redone(Vec<PathBuf>, OpeningContext),
}

mod panel;

struct Inner {
    shell_read: Option<panel::Read>,
    #[cfg(test)]
    revert_gate: Option<std::sync::mpsc::Receiver<()>>,
    revert_hold: Option<claude_switch_agent::session::PendingRevert>,
    reverting: Option<mdshared_app::job::Job<Result<Reverted, String>>>,
    /// The size being read again after a takeover, with the conversation's version it is of.
    context_read: Option<mdshared_app::job::Job<(u64, OpeningContext)>>,
    session: Arc<Session>,
    model_lookup: Option<ModelLookup>,
    /// Separate time limits for opening credentials and the picture check.
    search_wait: Option<mdshared_app::job::Job<()>>,
    picture_wait: Option<mdshared_app::job::Job<()>>,
    /// The messages that go by themselves in this session, in the order they were sent: the one
    /// automatic sender beside the session's own queue. A message is in the line, in `switch_sends`
    /// or in that queue, never in two of them. Stop empties the line.
    line: Vec<Waiting>,
    /// The user stopped the turn and its end was not seen yet: the line waits for it.
    stopping: bool,
    /// Submissions the pane still saves before it sends them, each with the goal it stands behind.
    submitting: Vec<(String, Option<u64>)>,
    /// The pane was still saving these when a handover stayed here or Undo changed
    /// the conversation. Keep them held even if the operation failed.
    hold_after_save: Vec<String>,
    /// The messages the notice of a missing picture speaks of.
    refused_without_picture: Vec<String>,
    status: Status,
    status_changed: bool,
    notices_changed: bool,
    endpoint_warning: Option<&'static str>,
    selection_warning: bool,
    history_warning: bool,
    was_read_only: bool,
    /// Lowered context window currently undergoing overflow compaction + retry; promoted to a
    /// success notice only once the retried turn actually produces output or finishes cleanly.
    pending_overflow_notice: Option<u64>,
    items: BTreeMap<ItemId, Item>,
    /// The conversation's version the items were built from; `None` before the first build.
    built: Option<u64>,
    /// Whether a turn ran at the last whole build: a call with no result is running or failed by it,
    /// so the end of a turn builds again though nothing else moved.
    built_running: bool,
    /// What the last full build found, for the streamed pieces meanwhile (`live`).
    kept: live::Kept,
    /// Pieces streamed but not yet in the stored conversation: message id, text, reasoning.
    live: Vec<(String, String, bool)>,
    /// The tool calls shown as running, newest first: read from the items at each whole build,
    /// not looked for again at every drain.
    running: Vec<Step>,
    pictures: decoder::Pictures,
    /// Updates that go out before the next items and status (text put back).
    early: Vec<Update>,
    context_window: Option<u64>,
    meter: Arc<Meter>,
    /// The questions of each call shown as a form, by call id.
    forms: std::collections::HashMap<AskKey, Vec<Question>>,
    /// Active refusal cards whose "Always" saves an outside-sandbox prefix rule (C2), by
    /// `(session, call_id)`: two sessions may use one call id.
    outside_asks: std::collections::HashSet<(String, String)>,
    /// The tool and the input of each permission card, by `(session, call_id)`: what it offers is
    /// worked out again when the rules change.
    ask_calls: std::collections::HashMap<(String, String), (String, Value)>,
    /// Explicit `(pattern, match_kind)` computed for each pending bash permission card, keyed by
    /// `(session, call_id)` so `ask_revision` bumps in `refresh_bash_asks` never lose it (Step 4).
    ask_command_kinds: std::collections::HashMap<(String, String), Vec<(String, NativeCommandMatch)>>,
    /// The Bash sandbox/network policy label shown on each pending permission card, keyed by
    /// `(session, call_id)` so reason text in `PermissionAsk::message` does not interfere with
    /// policy matching in `Session::answer_card`.
    ask_policy: std::collections::HashMap<(String, String), String>,
    /// Short one-line safety reason why a call still asks, keyed by `(session, call_id)`.
    ask_reason: std::collections::HashMap<(String, String), String>,
    /// The rules as they were before the user's last click on a card changed them, until the next
    /// drain looks at the cards that came back with the conversation.
    rules_before: Mutex<Option<claude_switch_agent::rules::Rules>>,
    /// Last `LiveRules::version()` reflected in waiting cards' cached ask reasons.
    rules_version: u64,
    ask_revision: u64,
    comparisons: std::collections::HashMap<AskKey, reviewed::Comparison>,
    /// The custom commands of `~/.claude/commands` and the folder's `.claude/commands`, read when
    /// the tab opens and after each turn.
    custom: Vec<CustomCommand>,
    /// Where `~/.claude` is; `None` reads only the project's commands.
    home: Option<PathBuf>,
    /// The folder's `.mcp.json` servers that wait for `/mcp allow`, by name.
    /// The folder's `.mcp.json` servers not allowed yet: name, what runs, and its mark.
    mcp_waiting: Vec<(String, String, String)>,
    /// The subagent whose conversation the pane shows instead of the tab's.
    viewing: Option<String>,
    /// The subagent and its conversation's version the items were built from.
    child_built: Option<(String, u64)>,
    /// A subagent's record waits to be written: said once.
    children_unsaved: bool,
    /// The conversation of a subagent from before the tab was opened, read from its file.
    past_child: Option<mdshared_app::job::Job<Result<Vec<Shown>, String>>>,
    /// The Task calls whose subagent can be opened, as the items have them.
    subagent_calls: Vec<(String, String, String)>,
    /// How long the turn's model call waits for a busy gateway.
    busy: Option<Duration>,
    /// The notice a failed turn left: the next answer takes it away.
    failure_notice: Option<String>,
    /// An undo asked for while a turn ran: staged once the turn is over.
    pending_undo: Option<(String, bool)>,
    mask_revision: usize,
    /// How many pages of prompts are drawn, from the newest (Earlier adds one).
    pages: usize,
    /// Prompts in a page: `PAGE_PROMPTS`, fewer in tests.
    page: usize,
    lister: Option<Lister>,
    /// A list read for the picker, waiting for the next drain: its request and rows.
    listed: Listed,
    /// The last list given to the picker: a choice is checked against it.
    known: Vec<SessionSummary>,
    wake: Wake,
}

/// A missing current model stays available during restore and in an open tab,
/// except when its configured ChatGPT account has signed out. A gateway may
/// reuse the old account's name and supply models of its own.
pub(crate) fn keep_unlisted_model(cur: &ModelRef, models: &[ModelInfo], note: Option<&str>) -> bool {
    !models.iter().any(|m| m.provider == cur.provider && m.id == cur.id)
        && (note.is_none()
            || models.iter().any(|m| m.provider == cur.provider)
            || !crate::chatgpt_login::signed_out(&cur.provider))
}

/// Applies `models` and `note` from the live config onto `status`, preserving cached picture
/// support per `(provider, id)` and keeping the tab's current model selected (marked unlisted) if
/// it disappeared from its endpoint's list. Returns `true` when anything in `status` changed.
pub(crate) fn apply_models_to_status(status: &mut Status, models: &[ModelLookupEntry], note: Option<String>) -> bool {
    let mut next: Vec<ModelInfo> = models
        .iter()
        .map(|(_, _, info)| {
            let mut m = info.clone();
            if m.images.is_none() {
                m.images = status.catalogue_images.get(&(m.provider.clone(), m.id.clone())).copied();
            }
            m
        })
        .collect();
    let mut unlisted = false;
    if let Some(cur) = &status.model
        && keep_unlisted_model(cur, &next, note.as_deref())
    {
        unlisted = true;
        let images = status.catalogue_images.get(&(cur.provider.clone(), cur.id.clone())).copied();
        next.push(ModelInfo {
            provider: cur.provider.clone(),
            id: cur.id.clone(),
            name: shown_model(&cur.id).into_owned(),
            variants: Vec::new(),
            hidden_alias: false,
            note: None,
            default_variant: None,
            images,
        });
    }
    if status.models == next && status.native_model_unlisted == unlisted && status.native_models_note == note {
        return false;
    }
    status.models = next;
    status.native_model_unlisted = unlisted;
    status.native_models_note = note;
    true
}

impl NativePort {
    fn apply_models(inner: &mut Inner, wake: &Wake, models: Vec<ModelLookupEntry>, note: Option<String>) -> bool {
        let changed = apply_models_to_status(&mut inner.status, &models, note);
        let mut lookup: Vec<ModelLookupEntry> = Vec::new();
        for info in &inner.status.models {
            if info.images.is_some() {
                continue;
            }
            if let Some((catalogue, custom, _)) =
                models.iter().find(|(_, _, m)| m.provider == info.provider && m.id == info.id)
            {
                lookup.push((catalogue.clone(), *custom, info.clone()));
            } else {
                lookup.push((inner.session.catalogue().into(), inner.session.uses_custom_endpoint(), info.clone()));
            }
        }
        if lookup.is_empty() {
            inner.model_lookup = None;
        } else if changed || inner.model_lookup.is_none() {
            let wake = wake.clone();
            inner.model_lookup = ModelLookup::start(
                move || wake(),
                move |_, _| {
                    lookup
                        .into_iter()
                        .map(|(catalogue, custom, mut model)| {
                            // A faster version takes what its model takes.
                            let id = split_version(&model.id).map_or(&*model.id, |(base, _)| base);
                            model.images = claude_switch_agent::probe::picture_support(&catalogue, id, custom);
                            model
                        })
                        .collect()
                },
            )
            .ok();
        }
        changed
    }

    /// The models the picker offers; without it, only the tab's own.
    #[cfg(test)]
    pub fn with_models(self, models: Vec<ModelLookupEntry>) -> NativePort {
        self.with_models_and_note(models, None)
    }

    pub fn with_models_and_note(self, models: Vec<ModelLookupEntry>, note: Option<String>) -> NativePort {
        {
            let mut inner = self.inner.lock().unwrap();
            Self::apply_models(&mut inner, &self.wake, models, note);
            inner.status_changed = true;
        }
        self
    }

    #[cfg(test)]
    fn with_page(self, page: usize) -> NativePort {
        self.inner.lock().unwrap().page = page;
        self
    }

    #[cfg(test)]
    fn with_home(self, home: Option<PathBuf>) -> NativePort {
        {
            let mut inner = self.inner.lock().unwrap();
            inner.home = home;
            inner.load_commands();
        }
        self
    }

    /// The servers of the folder's `.mcp.json` that wait for `/mcp allow`: shown, not run.
    pub fn with_mcp_waiting(self, names: Vec<(String, String, String)>) -> NativePort {
        {
            let mut inner = self.inner.lock().unwrap();
            inner.mcp_waiting = names;
            inner.mcp_panel();
            inner.load_commands();
        }
        self
    }

    /// Where the `/sessions` picker reads the folder's saved sessions; without it, it has none.
    pub fn with_sessions(self, lister: Option<Lister>) -> NativePort {
        self.inner.lock().unwrap().lister = lister;
        self
    }

    pub fn with_unsent(self, unsent: Vec<crate::opencode_chat::types::Unsent>) -> Self {
        {
            let mut inner = self.inner.lock().unwrap();
            for prompt in unsent {
                inner.adopt(prompt);
            }
        }
        self
    }

    /// Carries the accumulated cost snapshot across an in-place model change so cost, writer
    /// usage, and side-question totals survive even for unpersisted in-memory components.
    pub fn with_context_cost(self, cost: crate::opencode_chat::panels::ContextUsage) -> Self {
        {
            let mut inner = self.inner.lock().unwrap();
            let ctx = &mut inner.status.panels.context;
            if cost.total_cost_nanos > ctx.total_cost_nanos
                || (cost.total_cost_nanos == ctx.total_cost_nanos
                    && (cost.descendant_cost_nanos > 0 || cost.descendant_count > 0)
                    && ctx.descendant_cost_nanos == 0
                    && ctx.descendant_count == 0)
            {
                ctx.total_cost_nanos = cost.total_cost_nanos;
                ctx.root_cost_nanos = cost.root_cost_nanos;
                ctx.descendant_cost_nanos = cost.descendant_cost_nanos;
                ctx.descendant_count = cost.descendant_count;
            }
            ctx.estimated = merge_cost_estimates(ctx.estimated, cost.estimated);
            if cost.writer != Default::default() {
                ctx.writer = cost.writer;
            }
            ctx.side_tokens = cost.side_tokens;
            ctx.side_cost_nanos = cost.side_cost_nanos;
            inner.status_changed = true;
        }
        self
    }

    pub fn new(
        session: Session,
        model: ModelRef,
        context_window: Option<u64>,
        meter: Arc<Meter>,
        wake: Wake,
    ) -> NativePort {
        let mut context_window = context_window;
        let session = Arc::new(session);
        {
            let mut pending_keys = meter.opening_keys.lock().unwrap();
            let mut pending_mcp = meter.pending_mcp.lock().unwrap();
            let mut pending_search = meter.pending_search.lock().unwrap();
            let mut pending_images = meter.pending_images.lock().unwrap();
            let mut pending_versions = meter.pending_versions.lock().unwrap();
            if let Some(versions) = pending_versions.take() {
                session.set_versions(versions);
            }
            if let Some(images) = pending_images.take() {
                session.set_model_images(images);
            }
            for key in pending_keys.drain(..) {
                session.protect_key(&key);
            }
            if let Some((specs, waiting)) = pending_mcp.take() {
                session.update_mcp(specs);
                *meter.mcp_waiting.lock().unwrap() = Some(waiting);
            }
            if let Some(search) = pending_search.take() {
                session.set_search_providers(search.0, search.1);
            }
            if let Some(ov) = meter.window_override.lock().unwrap().take() {
                let ver = session.set_context_window(ov);
                meter.window_version.fetch_max(ver, std::sync::atomic::Ordering::AcqRel);
                context_window = ov;
            }
            let switch = meter.switch.lock().unwrap();
            let mut slot = meter.session.lock().unwrap();
            if meter.selection_invalid.load(std::sync::atomic::Ordering::Acquire) {
                session.selection_invalid(true);
            }
            if let Some(pick) = switch.as_ref() {
                meter.hold_switch(&session, pick);
            }
            *slot = Arc::downgrade(&session);
        }
        let mut status = Status {
            link: LinkState::Ready { version: "native".into() },
            loaded: true,
            model: Some(model.clone()),
            models: vec![ModelInfo {
                provider: model.provider.clone(),
                id: model.id.clone(),
                name: shown_model(&model.id).into_owned(),
                variants: Vec::new(),
                hidden_alias: false,
                note: None,
                default_variant: session.default_effort().map(|e| e.wire().to_owned()),
                images: None,
            }],
            ..Status::default()
        };
        status.title = session.title();
        status.notice = session.writer_status().err();
        let was_read_only = status.notice.is_some();
        status.revert = session.staged().map(|s| revert_info(&s, session.cwd(), session.version()));
        if !was_read_only && let Some(notice) = session.unsaved_notice() {
            status.notice = Some(notice);
        }
        status.client_commands = Some(CLIENT_COMMANDS);
        let opened = session.opening_context();
        status.panels.context.tokens = opened.tokens;
        status.panels.context.tokens_estimated = opened.estimated;
        status.panels.context.compacted_waiting = opened.compacted;
        let (root, estimate) = session.opening_cost();
        let children = session.child_cost();
        let context = &mut status.panels.context;
        context.root_cost_nanos = root;
        context.descendant_cost_nanos = children.nanos;
        context.descendant_count = children.count;
        context.total_cost_nanos = root.saturating_add(children.nanos);
        context.estimated = merge_cost_estimates(estimate, children.estimated);
        let home = session.claude_home().map(Path::to_path_buf);
        let rules_version = session.rules().version();
        let mut inner = Inner {
            session,
            model_lookup: None,
            search_wait: None,
            picture_wait: None,
            line: Vec::new(),
            stopping: false,
            submitting: Vec::new(),
            hold_after_save: Vec::new(),
            refused_without_picture: Vec::new(),
            status,
            status_changed: true,
            notices_changed: false,
            endpoint_warning: None,
            selection_warning: false,
            history_warning: false,
            was_read_only,
            pending_overflow_notice: None,
            items: BTreeMap::new(),
            built: None,
            built_running: false,
            kept: live::Kept::default(),
            live: Vec::new(),
            running: Vec::new(),
            pictures: Default::default(),
            forms: Default::default(),
            outside_asks: Default::default(),
            ask_calls: Default::default(),
            ask_command_kinds: Default::default(),
            ask_policy: Default::default(),
            ask_reason: Default::default(),
            rules_before: Mutex::default(),
            rules_version,
            ask_revision: 0,
            comparisons: Default::default(),
            early: Vec::new(),
            context_window,
            meter,
            pages: 1,
            pending_undo: None,
            #[cfg(test)]
            revert_gate: None,
            revert_hold: None,
            reverting: None,
            context_read: None,
            shell_read: None,
            mask_revision: 0,
            mcp_waiting: Vec::new(),
            viewing: None,
            child_built: None,
            children_unsaved: false,
            past_child: None,
            subagent_calls: Vec::new(),
            busy: None,
            failure_notice: None,
            custom: Vec::new(),
            home,
            page: PAGE_PROMPTS,
            lister: None,
            listed: Arc::new(Mutex::new(None)),
            known: Vec::new(),
            wake: wake.clone(),
        };
        inner.turn_diff();
        inner.mcp_panel();
        inner.shells();
        // Those the session's file recorded.
        inner.apply_window(context_window);
        inner.children();
        inner.load_commands();
        NativePort { inner: Mutex::new(inner), wake }
    }
}

impl Port for NativePort {
    fn mask_plan_text(&self, text: &str) -> String {
        self.inner.lock().unwrap().session.mask_text(text)
    }
    fn remote_parent(&self) -> Option<crate::remote::Parent> {
        let inner = self.inner.lock().unwrap();
        let notices = inner.meter.notices.lock().unwrap();
        Some(crate::remote::Parent::new(
            &inner.session,
            &inner.live,
            notices.instructions.iter().flatten().chain(&notices.mcp).map(|notice| (notice.at, notice.text.as_str())),
        ))
    }

    fn native_target(&self, pending: bool) -> Option<SendTarget> {
        self.inner.lock().unwrap().meter.target(pending)
    }

    fn update_native_models(&self, models: Vec<ModelLookupEntry>, note: Option<String>) {
        let mut inner = self.inner.lock().unwrap();
        if Self::apply_models(&mut inner, &self.wake, models, note) {
            inner.status_changed = true;
            drop(inner);
            (self.wake)();
        }
    }

    fn update_native_context_window(&self, window: Option<u64>) {
        let mut inner = self.inner.lock().unwrap();
        if inner.context_window == window && inner.status.panels.context.limit == window {
            return;
        }
        inner.apply_window(window);
        drop(inner);
        (self.wake)();
    }

    fn change_refused(&self) -> Option<&'static str> {
        self.inner.lock().unwrap().meter.change_refused()
    }

    fn send(&self, command: Command) -> bool {
        let mut inner = self.inner.lock().unwrap();
        // The model the tab is on is no change that waits.
        if let Command::Model(picked) = &command
            && (inner.status.model.as_ref() != Some(picked)
                || inner.session.chatgpt_sign_in_ended()
                || inner.meter.endpoint_changed.load(std::sync::atomic::Ordering::Relaxed))
            && inner.meter.change_refused().is_some()
        {
            return false;
        }
        if matches!(command, Command::SavePlan { .. } | Command::RejectPlan { .. }) {
            let result = match command {
                Command::SavePlan { revision, text } => inner.session.edit_plan(revision, text).map(|_| ()),
                Command::RejectPlan { revision, reason } => inner.session.reject_plan(revision, &reason),
                _ => unreachable!(),
            };
            if let Err(why) = &result {
                inner.notice(why);
            }
            drop(inner);
            (self.wake)();
            return result.is_ok();
        }
        if let Command::MessageChild { id, text } = &command {
            if inner.viewing.as_ref() != Some(id) || inner.changing_endpoint() || !inner.session.message_child(id, text)
            {
                inner.notice("Message not sent. Check that the subagent is still running.");
                drop(inner);
                (self.wake)();
                return false;
            }
        } else {
            inner.command(command);
        }
        drop(inner);
        (self.wake)();
        true
    }

    fn drain(&self) -> Vec<Update> {
        self.inner.lock().unwrap().drain()
    }

    fn ask_side_question(&self, question: String) -> Option<crate::opencode_chat::types::SideJob> {
        let work = {
            let inner = self.inner.lock().unwrap();
            if inner.changing_endpoint() {
                return None;
            }
            inner.session.side_question(question)
        };
        let wake = self.wake.clone();
        let cancel = work.cancellation();
        let job = mdshared_app::job::Job::start(move || wake(), move |_, _| work.run()).ok()?;
        Some(crate::opencode_chat::types::SideJob::new(job, cancel))
    }

    fn fork_preview(&self, id: String, prompt: &str) -> Option<Session> {
        self.inner.lock().unwrap().session.fork_preview(id, prompt, self.wake.clone())
    }

    fn submitting(&self, ids: &[String]) {
        let mut inner = self.inner.lock().unwrap();
        inner.submitting.retain(|(waiting, _)| ids.contains(waiting));
        for id in ids {
            if !inner.submitting.iter().any(|(waiting, _)| waiting == id) {
                let behind = inner.goal_first();
                inner.submitting.push((id.clone(), behind));
            }
        }
        inner.note_waits();
    }

    fn hold_back(&self, id: &str) {
        self.inner.lock().unwrap().hold_back(id);
    }

    fn native_unsent(&self) -> Vec<Unsent> {
        self.inner
            .lock()
            .unwrap()
            .status
            .outgoing
            .iter()
            .map(|o| Unsent { id: o.id.clone(), text: o.text.clone(), cancelling: o.state.is_cancelling() })
            .collect()
    }

    fn native_is_held(&self, id: &str) -> bool {
        // One refused for its pictures never left either: it goes along to another model, and is
        // held there.
        self.inner
            .lock()
            .unwrap()
            .status
            .outgoing
            .iter()
            .any(|o| o.id == id && matches!(o.state, SendState::Held | SendState::Draft | SendState::Failed(_)))
    }
}

fn merge_cost_estimates(a: Option<bool>, b: Option<bool>) -> Option<bool> {
    if a == Some(false) || b == Some(false) { Some(false) } else { a.or(b) }
}

impl Inner {
    fn ack(&mut self, operation: u64) {
        if operation > self.status.acknowledged_operation {
            self.status.acknowledged_operation = operation;
            self.status_changed = true;
        }
    }

    fn record_extra_cost(&mut self, nanos: u64) {
        self.session.queue_cost_nanos(nanos);
    }

    fn notice(&mut self, text: &str) {
        self.status.notice = Some(self.session.mask_text(text));
        self.status_changed = true;
    }

    fn apply_window(&mut self, window: Option<u64>) {
        self.context_window = window;
        let context = &mut self.status.panels.context;
        context.limit = window;
        context.percent = match (context.tokens, window.filter(|w| *w > 0)) {
            (Some(tokens), Some(w)) => Some((100.0 * tokens as f64 / w as f64).round() as u32),
            _ => None,
        };
        self.status_changed = true;
    }

    fn refuse(&mut self, operation: u64, id: &str, text: PromptText) {
        self.ack(operation);
        self.notice(NOT_HERE);
        self.early.push(Update::PutBack { id: id.to_owned(), text });
    }

    /// A goal is active and may still ask for a model call: its review, or its next round.
    fn goal_may_call(&self) -> bool {
        self.meter.goal.lock().unwrap().as_ref().is_some_and(|g| g.active)
    }

    fn start_turn(&mut self) {
        if self.status.run != RunState::Running {
            self.status.run = RunState::Running;
            self.status.native_alert = None;
            self.status.turn_number += 1;
            self.status_changed = true;
        }
    }

    fn changing_endpoint(&self) -> bool {
        if self.session.is_selection_invalid() {
            return true;
        }
        self.meter.switch.lock().unwrap().as_ref().is_some_and(|next| {
            self.status.model.as_ref().is_none_or(|old| old.provider != next.provider)
                || self.meter.endpoint_changed.load(std::sync::atomic::Ordering::Relaxed)
                || self.meter.switch_key.lock().unwrap().is_some()
        })
    }

    /// Another endpoint, model or effort is picked and the tab is not on it yet, or the pick is
    /// gone: a message sent now waits, and one sent before stays held.
    fn changing_target(&self) -> bool {
        self.session.is_selection_invalid() || self.meter.switch.lock().unwrap().is_some()
    }

    /// The goal whose first prompt has not gone yet.
    fn goal_first(&self) -> Option<u64> {
        self.meter.goal.lock().unwrap().as_ref().and_then(goal::Goal::unstarted)
    }

    /// The goal that message `id`, sent now, stands behind: as it was when the user sent it, if the
    /// pane saved it first.
    fn sent_behind(&mut self, id: &str) -> Option<u64> {
        match self.submitting.iter().position(|(waiting, _)| waiting == id) {
            Some(i) => self.submitting.remove(i).1,
            None => self.goal_first(),
        }
    }

    fn send_text(&mut self, id: String, text: PromptText, expected: Option<&RevertInfo>) -> bool {
        let behind = self.sent_behind(&id);
        if let Some(i) = self.hold_after_save.iter().position(|w| *w == id) {
            self.hold_after_save.remove(i);
            self.set_outgoing(&id, text, SendState::Held);
            return true;
        }
        if text.unavailable {
            self.picture_unsent(&id, text, crate::opencode_chat::types::PICTURE_GONE);
            if !self.refused_without_picture.contains(&id) {
                self.refused_without_picture.push(id);
            }
            return true;
        }
        self.meter.limit.lock().unwrap().clear();
        if self.changing_target() {
            // Sent again by hand, it has nothing behind it: what waits for the change was sent before.
            let first = !self.status.outgoing.iter().any(|o| o.id == id);
            let generated = text.handover;
            self.set_outgoing(&id, text, SendState::Held);
            if self.session.is_selection_invalid() {
                return true;
            }
            if generated {
                if first {
                    self.summary_stays();
                }
                self.notice(HANDOVER_HELD);
                return true;
            }
            if let Some(target) = self.meter.target(true) {
                self.line.retain(|w| w.id != id);
                let mut sends = self.meter.switch_sends.lock().unwrap();
                sends.retain(|sent| sent.id != id);
                sends.push(SwitchSend { id, target, behind });
            }
            return true;
        }
        self.submit(Waiting { id, expected: expected.cloned(), behind }, text)
    }

    /// The handover's summary did not go in: what the user sent after it does not go without it,
    /// wherever it waits. The session's own queue comes back with the summary.
    fn summary_stays(&mut self) {
        self.line.clear();
        self.meter.switch_sends.lock().unwrap().clear();
        if let Some(goal) = self.meter.goal.lock().unwrap().as_mut().filter(|goal| goal.unstarted().is_some()) {
            goal.pause("Paused");
        }
        self.hold_submitting();
    }

    fn hold_submitting(&mut self) {
        self.hold_after_save = self.submitting.iter().map(|(id, _)| id.clone()).collect();
    }

    /// Sends the message now if nothing sent before it still waits, else at the end of the line.
    fn submit(&mut self, message: Waiting, text: PromptText) -> bool {
        if let Some(waiting) = self.line.iter_mut().find(|w| w.id == message.id) {
            if message.expected.is_some() {
                waiting.expected = message.expected;
            }
            return true;
        }
        self.meter.switch_sends.lock().unwrap().retain(|sent| sent.id != message.id);
        self.take_switch_sends();
        if self.line.is_empty() {
            match self.turn_of(&message, &text) {
                Turn::Go => return self.deliver(message, text),
                Turn::Unsent(why) => {
                    self.picture_unsent(&message.id, text, why);
                    return true;
                }
                Turn::Wait(_) => {}
            }
        }
        self.set_outgoing(&message.id, text, SendState::Held);
        self.line.push(message);
        self.note_waits();
        // The window restarts no idle session under it.
        self.meter.idle.store(false, std::sync::atomic::Ordering::Relaxed);
        true
    }

    /// The model change is done: what was sent for the new model joins the line. A staged undo
    /// keeps it waiting for Redo, and a changed endpoint leaves it held.
    fn take_switch_sends(&mut self) {
        if self.meter.switch_sends.lock().unwrap().is_empty()
            || self.session.is_suspended()
            || self.changing_target()
            || self.session.staged().is_some()
        {
            return;
        }
        // A change that was cancelled leaves what was sent for its model held, also before the next
        // drain has looked.
        if self.meter.drop_other_sends() {
            self.notice(TARGET_CHANGED);
        }
        let endpoint_changed = self.meter.endpoint_changed.load(std::sync::atomic::Ordering::Relaxed);
        for sent in std::mem::take(&mut *self.meter.switch_sends.lock().unwrap()) {
            let held = self.status.outgoing.iter().any(|o| o.id == sent.id && o.state == SendState::Held);
            if held && !endpoint_changed && !self.line.iter().any(|w| w.id == sent.id) {
                self.line.push(Waiting { id: sent.id, expected: None, behind: sent.behind });
            }
        }
    }

    /// Whether the message may go now, were it the first of the line.
    fn turn_of(&mut self, message: &Waiting, text: &PromptText) -> Turn {
        if self.revert_hold.is_some() {
            return Turn::Wait("Waiting for Undo or Redo");
        }
        if self.stopping {
            if self.session.is_running() || self.status.run != RunState::Idle {
                return Turn::Wait(AFTER_STOP);
            }
            self.stopping = false;
        }
        // A goal waits for a staged undo itself: the message says so then, instead of waiting too.
        // Only idle submissions compete with the goal for a new turn.
        // A running turn takes steering at its next step.
        if message.behind.is_some()
            && (text.handover || !self.session.is_running())
            && message.behind == self.goal_first()
            && self.session.staged().is_none()
        {
            return Turn::Wait(AFTER_GOAL);
        }
        // A direct open can receive a prompt (including a handover) before the credential
        // store replies. Wait briefly for its tools, but never strand a prompt on a locked store.
        if self.meter.search_loading.load(std::sync::atomic::Ordering::Acquire) {
            if self.search_wait.is_none() {
                let wake = self.wake.clone();
                self.search_wait = mdshared_app::job::Job::start(
                    move || wake(),
                    |_, _| {
                        std::thread::sleep(Duration::from_secs(2));
                    },
                )
                .ok();
            }
            if self.search_wait.as_ref().is_some_and(|job| job.running()) {
                return Turn::Wait("Loading saved search keys");
            }
            self.meter.search_loading.store(false, std::sync::atomic::Ordering::Release);
        }
        self.search_wait = None;
        if text.pictures.is_empty() {
            return Turn::Go;
        }
        match self.picture_support() {
            Some(true) => Turn::Go,
            Some(false) => Turn::Unsent(PICTURES_UNSUPPORTED),
            None if self.model_lookup.is_some() && self.check_runs() => Turn::Wait(AFTER_CHECK),
            None => Turn::Unsent(PICTURES_UNKNOWN),
        }
    }

    /// Starts the picture check's time limit if none runs. False once it is over.
    fn check_runs(&mut self) -> bool {
        if self.picture_wait.is_none() {
            let wake = self.wake.clone();
            self.picture_wait =
                mdshared_app::job::Job::start(move || wake(), |_, _| std::thread::sleep(Duration::from_secs(2))).ok();
            if self.picture_wait.is_some() {
                self.notice(CHECKING_PICTURES);
            }
        }
        self.picture_wait.as_ref().is_some_and(|job| job.finished().is_none())
    }

    fn end_picture_check(&mut self) {
        self.picture_wait = None;
        if self.status.notice.as_deref() == Some(CHECKING_PICTURES) {
            self.status.notice = None;
            self.status_changed = true;
        }
    }

    /// The line's messages were for the model the tab is leaving: they stay, held.
    fn leave_target(&mut self) {
        if self.line.is_empty() {
            return;
        }
        self.line.clear();
        self.end_picture_check();
        self.note_waits();
        self.notice(TARGET_CHANGED);
    }

    /// Sends the line's messages from the front until one has to wait, and says for each that
    /// waits what it waits for.
    fn advance_line(&mut self) {
        if self.revert_hold.is_some() {
            return;
        }
        if self.changing_target() {
            self.leave_target();
        }
        let mut waits = None;
        while let Some(head) = self.line.first().cloned() {
            let Some(outgoing) = self.status.outgoing.iter().find(|o| o.id == head.id).cloned() else {
                self.line.remove(0);
                continue;
            };
            match outgoing.state {
                // The stopped turn has not given it back yet.
                SendState::Queued => waits = Some(AFTER_STOP),
                SendState::Held => match self.turn_of(&head, &outgoing.text) {
                    Turn::Wait(why) => waits = Some(why),
                    Turn::Unsent(why) => {
                        self.line.remove(0);
                        self.picture_unsent(&head.id, outgoing.text, why);
                        continue;
                    }
                    Turn::Go => {
                        self.line.remove(0);
                        if !self.deliver(head, outgoing.text) {
                            // Nothing may overtake it: the ones behind it stay held too.
                            self.line.clear();
                        }
                        continue;
                    }
                },
                _ => {
                    self.line.remove(0);
                    continue;
                }
            }
            break;
        }
        if waits != Some(AFTER_CHECK) {
            self.end_picture_check();
        }
        let first = self.goal_first();
        let line: Vec<_> = self
            .line
            .iter()
            .enumerate()
            .map(|(i, w)| {
                let why = match waits {
                    Some(why) if i == 0 => why,
                    _ if w.behind.is_some() && w.behind == first => AFTER_GOAL,
                    _ => AFTER_EARLIER,
                };
                (w.id.clone(), why)
            })
            .collect();
        if self.status.native_line != line {
            self.status.native_line = line;
            self.status_changed = true;
        }
    }

    fn sends_wait(&self) -> bool {
        !self.line.is_empty() || !self.submitting.is_empty()
    }

    fn note_waits(&self) {
        self.meter.sends_wait.store(self.sends_wait(), std::sync::atomic::Ordering::Release);
    }

    /// The user pressed Take back, which the pane still saves: nothing sends the message any more.
    /// If it cannot be saved the message stays, held.
    fn hold_back(&mut self, id: &str) {
        self.line.retain(|w| w.id != id);
        self.meter.switch_sends.lock().unwrap().retain(|sent| sent.id != id);
        if let Some(o) = self.status.outgoing.iter_mut().find(|o| o.id == id && o.state == SendState::Queued)
            && self.session.take_back_submission(id)
        {
            o.state = SendState::Held;
            self.status_changed = true;
        }
        self.note_waits();
    }

    /// Whether nothing the user sent before the goal, or before asking the program to go on, still
    /// waits to go.
    fn nothing_before(&self, goal: Option<u64>) -> bool {
        let after = |behind: Option<u64>| behind.is_some() && behind == goal;
        self.line.iter().all(|w| after(w.behind)) && self.submitting.iter().all(|(_, behind)| after(*behind))
    }

    /// Gives the message to the session, whose endpoint, model and effort never change. Only for a
    /// message whose target was found to be this session's right before.
    fn deliver(&mut self, message: Waiting, text: PromptText) -> bool {
        let id = message.id.clone();
        let expected = message.expected.as_ref();
        use claude_switch_agent::session::ActionError;

        let outgoing = self.status.outgoing.iter().any(|o| o.id == id);
        let was_read_only = self.session.writer_status().is_err();
        let idle = !self.session.is_running();
        let pictures =
            text.pictures.iter().filter_map(|p| Some((p.media_type.clone(), STANDARD.encode(p.bytes()?)))).collect();
        let masked = masked_prompt(&self.session, text.clone());
        let typed = match masked.typed {
            Some(line) => Typed { pastes: line.pastes, command: Some(line.full) },
            None => masked.pastes.into(),
        };
        let prompt = claude_switch_agent::Prompt { text: masked.full, pictures };
        let submission = if let Some(expected) = expected {
            self.session.prepare_action().and_then(|_| {
                let boundary = self.session.undo_boundary();
                confirmed_undo(boundary.as_ref().map(|b| &b.staged), expected, &self.session)
                    .map_err(ActionError::Undo)?;
                self.send_as(&id, prompt, typed, boundary.as_ref(), text.handover)
            })
        } else if let Some(goal) = message.behind.filter(|g| Some(*g) == self.goal_first() && !text.handover) {
            match self.session.steer_before_idle(id.clone(), prompt, typed, goal) {
                Ok(None) => {
                    self.set_outgoing(&id, text, SendState::Held);
                    self.line.insert(0, message);
                    self.note_waits();
                    return true;
                }
                Ok(Some(sent)) => Ok(sent),
                Err(e) => Err(e),
            }
        } else {
            self.send_as(&id, prompt, typed, None, text.handover)
        };
        // A preflight for undo can reload the file before the send is attempted.
        if matches!(submission, Ok(false)) || (submission.is_err() && self.session.has_submission(&id)) {
            if was_read_only && self.session.writer_status().is_ok() {
                self.status.notice = None;
                self.status_changed = true;
            }
            self.drop_recorded();
            return true;
        }
        if let Err(why) = submission {
            if text.handover {
                self.summary_stays();
            }
            match why {
                ActionError::Writer(_) if expected.is_none() => self.set_outgoing(&id, text, SendState::Held),
                ActionError::UndoRequired if outgoing => {}
                _ => {
                    self.status.outgoing.retain(|o| o.id != id);
                    self.early.push(Update::PutBack { id, text });
                }
            }
            self.show_staged();
            self.notice(&why.to_string());
            return false;
        }
        if was_read_only {
            self.status.notice = None;
            // A reader that became the writer: the file's title and staged undo are the tab's now.
            self.status.title = self.session.title();
            self.status.revert = self.session.staged().map(|s| revert_info(&s, self.session.cwd(), 0));
            self.status_changed = true;
        }
        if expected.is_some() {
            // The staged undo is final: the context is measured again from this message.
            self.status.revert = None;
            self.undone();
        }
        let state = if idle { SendState::Sending } else { SendState::Queued };
        self.set_outgoing(&id, text, state);
        if idle && (!self.status.asks.is_empty() || !self.forms.is_empty()) {
            // Sending a new prompt while paused on unanswered parent asks interrupts them
            // (`Session::send_with_id` calls `close_asks()` without emitting `Event::Idle`),
            // so clear only stale parent ask cards/forms while keeping active child asks/forms.
            let parent = self.session.id();
            let before_asks = self.status.asks.len();
            let before_forms = self.forms.len();
            self.status.asks.retain(|a| a.key().session != parent);
            self.forms.retain(|k, _| k.session != parent);
            if self.status.asks.len() != before_asks || self.forms.len() != before_forms {
                self.status_changed = true;
            }
        }
        self.meter.accepted_sends.lock().unwrap().push(id);
        self.start_turn();
        true
    }

    fn picture_support(&self) -> Option<bool> {
        crate::opencode_chat::types::image_support(self.status.model.as_ref(), &self.status.models)
    }

    fn picture_unsent(&mut self, id: &str, text: PromptText, why: &str) {
        self.set_outgoing(id, text, SendState::Failed(why.into()));
        self.notice(why);
    }

    fn set_outgoing(&mut self, id: &str, text: PromptText, state: SendState) {
        let text = masked_prompt(&self.session, text);
        match self.status.outgoing.iter_mut().find(|o| o.id == id) {
            Some(o) => o.state = state,
            None => self.status.outgoing.push(Outgoing { id: id.to_owned(), text, state }),
        }
        self.status_changed = true;
    }

    /// "Always" for call `id`: what its card offered to save goes into the session's rules now and
    /// to the window, which keeps it in Settings. Outside-sandbox refusal cards save strictly to
    /// the separate outside-sandbox rule list, never to ordinary allow rules (C2). MCP grants are
    /// bound to the active server's fingerprint (B20), and unconstrained runner prefixes are
    /// rejected (B18).
    fn always(&self, ask: PermissionAsk, wide: bool, outside: bool) {
        if ask.save.is_empty() {
            return;
        }
        *self.rules_before.lock().unwrap() = Some(self.session.rules().read().unwrap().clone());
        if outside {
            let mut saved = Vec::new();
            {
                let mut rules = self.session.rules().write().unwrap();
                for pattern in &ask.save {
                    if rules.add_outside_command(pattern) {
                        saved.push(pattern.clone());
                    }
                }
            }
            if !saved.is_empty() {
                self.meter.always_outside.lock().unwrap().extend(saved);
                self.meter.rules_changed.store(true, std::sync::atomic::Ordering::Release);
            }
            return;
        }
        let mut rules = self.session.rules().write().unwrap();
        let (kind, patterns, fingerprint) = match ask.native_scope {
            Some(NativeScope::Mcp { server, .. }) if wide => {
                let Some(offer) = self.mcp_offer_now(&ask.key).filter(|o| o.server == server) else { return };
                rules.mcp_servers.push((offer.server.clone(), offer.fingerprint.clone()));
                (NativeRuleKind::McpServer, vec![(offer.server, NativeCommandMatch::Prefix)], Some(offer.fingerprint))
            }
            Some(NativeScope::Mcp { server, .. }) => {
                let Some(offer) = self.mcp_offer_now(&ask.key).filter(|o| o.server == server) else { return };
                let items: Vec<_> = ask
                    .save
                    .into_iter()
                    .map(|p| {
                        rules.mcp_tools.push((p.clone(), offer.fingerprint.clone()));
                        (p, NativeCommandMatch::Prefix)
                    })
                    .collect();
                (NativeRuleKind::McpTool, items, Some(offer.fingerprint))
            }
            _ if ask.action.starts_with(claude_switch_agent::mcp::PREFIX) => return,
            Some(NativeScope::Shell) if wide => {
                rules.shell = true;
                (NativeRuleKind::Shell, vec![("*".into(), NativeCommandMatch::Prefix)], None)
            }
            Some(NativeScope::WebFetch { domain }) => {
                let Some(norm) = claude_switch_agent::rules::normalize_web_domain(&domain) else { return };
                if !rules.add_web_domain(&norm) {
                    return;
                }
                (NativeRuleKind::WebDomain, vec![(norm, NativeCommandMatch::Prefix)], None)
            }
            Some(NativeScope::WebSearch) => {
                rules.web_search = true;
                (NativeRuleKind::WebSearch, vec![("*".into(), NativeCommandMatch::Prefix)], None)
            }
            Some(NativeScope::WebResearch) => {
                rules.web_research = true;
                (NativeRuleKind::WebResearch, vec![("*".into(), NativeCommandMatch::Prefix)], None)
            }
            Some(NativeScope::OutsideFolder { folder, .. }) => {
                let Some(canonical) = rules.add_saved_folder(Path::new(&folder)) else { return };
                let text = canonical.to_string_lossy().into_owned();
                (NativeRuleKind::WriteFolder, vec![(text, NativeCommandMatch::Prefix)], None)
            }
            _ if ask.action == "bash" => {
                let pairs: Vec<(String, NativeCommandMatch)> = self
                    .ask_command_kinds
                    .get(&(ask.key.session.clone(), ask.key.id.clone()))
                    .cloned()
                    .unwrap_or_else(|| ask.save.into_iter().map(|p| (p, NativeCommandMatch::Exact)).collect());
                let mut kept = Vec::new();
                for (p, mk) in pairs {
                    if rules.add_command_with_kind(&p, mk) {
                        kept.push((p, mk));
                    }
                }
                if kept.is_empty() {
                    return;
                }
                (NativeRuleKind::Command, kept, None)
            }
            _ => {
                let items: Vec<_> = ask
                    .save
                    .into_iter()
                    .map(|p| {
                        rules.add_path(&p);
                        (p, NativeCommandMatch::Prefix)
                    })
                    .collect();
                (NativeRuleKind::Path, items, None)
            }
        };
        drop(rules);
        self.meter.always.lock().unwrap().push((kind, patterns, fingerprint));
        self.meter.rules_changed.store(true, std::sync::atomic::Ordering::Release);
    }

    /// Lets sandboxed commands write to a build cache: in this chat now, and in every tab once the
    /// window has kept it in Settings.
    fn allow_folder(&self, folder: &Path) {
        let Some(folder) = approved_cache(folder) else { return };
        let mut rules = self.session.rules().write().unwrap();
        if !rules.auto_writable.contains(&folder) {
            rules.auto_writable.push(folder.clone());
        }
        drop(rules);
        self.meter.allow_folders.lock().unwrap().push(folder);
        self.meter.rules_changed.store(true, std::sync::atomic::Ordering::Release);
    }

    /// Session-only grant for non-Bash permission cards (WebFetch, WebSearch, WebResearch) and a command too
    /// long for the settings: applies to the live session rules immediately and records into
    /// `meter.session_only` so Settings syncs keep it for the rest of this session without
    /// persisting it to disk.
    fn for_session_non_bash(&self, ask: PermissionAsk) {
        *self.rules_before.lock().unwrap() = Some(self.session.rules().read().unwrap().clone());
        let mut rules = self.session.rules().write().unwrap();
        let grant = match ask.native_scope {
            Some(NativeScope::WebFetch { domain }) => {
                let Some(norm) = claude_switch_agent::rules::normalize_web_domain(&domain) else { return };
                if !rules.add_web_domain(&norm) {
                    return;
                }
                (NativeRuleKind::WebDomain, vec![(norm, NativeCommandMatch::Prefix)], None)
            }
            Some(NativeScope::WebSearch) => {
                rules.web_search = true;
                (NativeRuleKind::WebSearch, vec![("*".into(), NativeCommandMatch::Prefix)], None)
            }
            Some(NativeScope::WebResearch) => {
                rules.web_research = true;
                (NativeRuleKind::WebResearch, vec![("*".into(), NativeCommandMatch::Prefix)], None)
            }
            Some(NativeScope::OutsideFolder { folder, .. }) => {
                let Some(canonical) = rules.add_saved_folder(Path::new(&folder)) else { return };
                let text = canonical.to_string_lossy().into_owned();
                (NativeRuleKind::WriteFolder, vec![(text, NativeCommandMatch::Prefix)], None)
            }
            // Outside auto mode, a command too long for the settings: the rule is this session's.
            _ if ask.action == "bash" => {
                let call = self.ask_calls.get(&(ask.key.session.clone(), ask.key.id.clone()));
                let Some(command) = call.and_then(|(_, input)| input["command"].as_str()).map(str::trim) else {
                    return;
                };
                if !rules.add_command_with_kind(command, NativeCommandMatch::Exact) {
                    return;
                }
                (NativeRuleKind::Command, vec![(command.to_owned(), NativeCommandMatch::Exact)], None)
            }
            _ => return,
        };
        drop(rules);
        self.meter.session_only.lock().unwrap().push(grant);
        self.meter.rules_changed.store(true, std::sync::atomic::Ordering::Release);
    }

    /// A call that waits for the user, the session's own (`subagent` none) or a subagent's: a
    /// form for questions, else a permission card.
    fn add_ask(&mut self, session: &str, id: String, name: String, input: Value, subagent: Option<String>) {
        if self.status.asks.iter().any(|a| a.session() == session && a.id() == id) {
            return;
        }
        self.ask_revision += 1;
        let subagent = subagent.map(|label| self.session.mask_text(&label));
        let mut input = input;
        let original = input.clone();
        self.session.mask_value(&mut input);
        let key = AskKey { session: session.to_owned(), id: id.clone(), revision: self.ask_revision };
        if name == question::NAME {
            match question::questions(&input) {
                Ok(questions) => {
                    let mut form = form_ask(key.clone(), &questions);
                    form.subagent = subagent;
                    self.status.asks.push(Ask::Form(form));
                    self.forms.insert(key, questions);
                    self.status_changed = true;
                }
                // One that came back with the conversation starts no turn by itself.
                Err(e) if session == self.session.id() && self.session.is_recovered(&id) => {
                    let mut form = form_ask(key.clone(), &[]);
                    form.title = "The agent's questions could not be shown".into();
                    form.description = e;
                    self.status.asks.push(Ask::Form(form));
                    self.forms.insert(key, Vec::new());
                    self.status_changed = true;
                }
                // Questions the form cannot show go back to the model as an error.
                Err(e) => {
                    let answer = Answer::Error(format!("The questions could not be shown: {e}"));
                    if session == self.session.id() {
                        self.session.answer(&id, answer);
                        if self.status.asks.is_empty() {
                            self.start_turn();
                        }
                    } else {
                        self.session.answer_child(session, &id, answer);
                    }
                }
            }
            return;
        }
        let asking = self.asking_session(session);
        let reason = asking.as_deref().and_then(|s| s.ask_reason(&id)).map(|why| self.session.mask_text(&why));
        if let Some(why) = &reason {
            self.ask_reason.insert((key.session.clone(), key.id.clone()), why.clone());
        }
        let (resources, preview) = cards::details(&name, &input);
        if self.status.asks.is_empty() {
            self.rules_version = self.session.rules().version();
        }
        let policy = asking.as_deref().and_then(|s| s.bash_approval_label(&id));
        if let Some(l) = policy {
            self.ask_policy.insert((key.session.clone(), key.id.clone()), l.to_owned());
        }
        let offer = asking
            .as_deref()
            .map(|s| self.offer(s, &key, &name, &original, reason.as_deref(), policy))
            .unwrap_or_default();
        self.note_offer(&key, &offer);
        self.ask_calls.insert((key.session.clone(), key.id.clone()), (name.clone(), original));
        let is_command = name == claude_switch_agent::tools::bash::NAME;
        let message = compose_permission_message(policy, reason.as_deref()).or_else(|| {
            (is_command && offer.card.for_session).then(|| {
                if claude_switch_agent::tools::bash::outside(&input) {
                    "Sandbox mode needs your approval to run this command outside the sandbox.".into()
                } else {
                    "Sandbox mode needs your approval before running this command.".into()
                }
            })
        });
        self.status.asks.push(Ask::Permission(PermissionAsk {
            key: key.clone(),
            subagent,
            native_scope: offer.card.native_scope,
            action: if name.starts_with(claude_switch_agent::mcp::PREFIX) { name.clone() } else { name.to_lowercase() },
            resources,
            preview: Arc::new(preview),
            save: offer.card.save,
            for_session: offer.card.for_session,
            covers: offer.card.covers,
            message,
            incomplete: false,
        }));
        self.status_changed = true;
        if let Some(asking) = asking
            && let Some(comparison) =
                reviewed::observe(&self.meter, asking, &key.id, &name, &input, session != self.session.id())
        {
            self.comparisons.insert(key, comparison);
        }
    }

    /// The MCP server and tool the card of `key` asks about, as the session that asked bound it.
    /// `None` once that server was changed or removed: nothing is saved for it then.
    fn mcp_offer_now(&self, key: &AskKey) -> Option<claude_switch_agent::tools::McpOffer> {
        let asking = self.asking_session(&key.session)?;
        if asking.pending_mcp_is_current(&key.id) != Some(true) {
            return None;
        }
        asking.pending_mcp_offer(&key.id)
    }

    /// The session that asked: the tab's or one of its subagents'.
    fn asking_session(&self, session: &str) -> Option<Arc<Session>> {
        if session == self.session.id() { Some(self.session.clone()) } else { self.session.child(session) }
    }

    /// What the card of a call offers beside "once", as the session will match it: the same for a
    /// subagent's call, whose rules and session approvals are the chat's. `reason` and `policy` are
    /// what the card says. Nothing where a key in the call is masked.
    fn offer(
        &self,
        asking: &Session,
        key: &AskKey,
        name: &str,
        input: &Value,
        reason: Option<&str>,
        policy: Option<&str>,
    ) -> Offer {
        use claude_switch_agent::command_safety::Shell;
        use claude_switch_agent::path_policy::WriteFolderKind;
        use claude_switch_agent::tools::bash;
        let mut shown = input.clone();
        self.session.mask_value(&mut shown);
        if shown != *input {
            return Offer::default();
        }
        let mut offer = Offer::default();
        let card = &mut offer.card;
        // A copy: what follows looks at the disk.
        let rules = asking.rules().read().unwrap().clone();
        if name == bash::NAME {
            if input["command"].as_str().is_none() {
                return offer;
            }
            card.for_session = rules.auto;
            let outside = rules.auto && bash::outside(input);
            // Tightened into the sandbox since it asked: this command only, and in there.
            let tightened = outside && policy.is_some_and(|label| !label.contains("outside the sandbox"));
            if tightened {
                card.covers.session = Some(SessionCommand::Exact { outside: false });
            } else if outside {
                card.covers.cache = asking.refused_folder(&key.id).and_then(|folder| {
                    use claude_switch_agent::sandbox::caches;
                    let found = caches::build_caches();
                    let cache = caches::cache_of(&found, &folder)?;
                    let path = cache.path.to_str()?;
                    (!rules.auto_writable.contains(&cache.path) && self.session.mask_text(path) == path)
                        .then(|| path.to_owned())
                });
                let prefixes = rules.would_save_outside(asking.cwd(), Shell::here(), input);
                card.covers.session = Some(match prefixes.is_empty() {
                    true => SessionCommand::Exact { outside: true },
                    false => SessionCommand::OutsidePrefixes(prefixes.clone()),
                });
                if !prefixes.is_empty() {
                    offer.outside = true;
                    offer.kinds = prefixes.iter().map(|p| (p.clone(), NativeCommandMatch::Prefix)).collect();
                    card.native_scope = Some(NativeScope::OutsideShell { prefixes });
                }
            } else {
                card.covers.session = rules.auto.then_some(SessionCommand::Exact { outside: false });
                offer.kinds = rules.would_save_with_kind(asking.cwd(), Shell::here(), name, input);
                card.native_scope = (!offer.kinds.is_empty()).then_some(NativeScope::Shell);
                // No rule the settings can keep: this session can.
                if !rules.auto && rules.would_keep_for_session(asking.cwd(), Shell::here(), input).is_some() {
                    card.for_session = true;
                    card.covers.session = Some(SessionCommand::Exact { outside: false });
                }
            }
            card.save = offer.kinds.iter().map(|(p, _)| p.clone()).collect();
            card.covers.exact =
                offer.kinds.iter().map(|(p, k)| claude_switch_agent::rules::Rules::matches_exactly(p, *k)).collect();
            return offer;
        }
        match name {
            _ if name.starts_with(claude_switch_agent::mcp::PREFIX) => {
                // Only what the call is bound to: its name alone can fit two servers.
                if let Some(bound) = self.mcp_offer_now(key) {
                    card.save = vec![format!("{}/{}", bound.server, bound.tool)];
                    card.native_scope = Some(NativeScope::Mcp { server: bound.server, tool: bound.tool });
                }
            }
            "WebFetch" => {
                if let Some(domain) = input["url"].as_str().and_then(claude_switch_agent::rules::web_fetch_domain) {
                    card.save = vec![domain.clone()];
                    card.for_session = true;
                    card.native_scope = Some(NativeScope::WebFetch { domain });
                }
            }
            "WebSearch" => {
                card.save = vec!["*".into()];
                card.for_session = true;
                card.native_scope = Some(NativeScope::WebSearch);
            }
            "WebResearch" => {
                card.save = vec!["*".into()];
                card.for_session = true;
                card.native_scope = Some(NativeScope::WebResearch);
            }
            "Write" | "Edit" if reason.is_some_and(|why| why.starts_with("Writes outside the working folder")) => {
                if let Some(folder) =
                    claude_switch_agent::rules::Rules::would_save_outside_folder(asking.cwd(), input, &rules.private)
                {
                    let name = short_folder_name(&folder.path);
                    let display = match folder.kind {
                        WriteFolderKind::Folder => name,
                        WriteFolderKind::Worktree => format!("worktree {name}"),
                        WriteFolderKind::Repository => format!("repository {name}"),
                    };
                    let folder = folder.path.to_string_lossy().into_owned();
                    card.save = vec![folder.clone()];
                    card.for_session = true;
                    card.native_scope = Some(NativeScope::OutsideFolder { folder, display });
                }
            }
            _ => {
                offer.kinds = rules.would_save_with_kind(asking.cwd(), Shell::here(), name, input);
                card.save = offer.kinds.iter().map(|(p, _)| p.clone()).collect();
                card.covers.exact = offer
                    .kinds
                    .iter()
                    .map(|(p, k)| claude_switch_agent::rules::Rules::matches_exactly(p, *k))
                    .collect();
            }
        }
        offer
    }

    /// Keeps what "Always" on the card of `key` saves.
    fn note_offer(&mut self, key: &AskKey, offer: &Offer) {
        let id = (key.session.clone(), key.id.clone());
        if offer.outside {
            self.outside_asks.insert(id.clone());
        } else {
            self.outside_asks.remove(&id);
        }
        if offer.kinds.is_empty() {
            self.ask_command_kinds.remove(&id);
        } else {
            self.ask_command_kinds.insert(id, offer.kinds.clone());
        }
    }

    /// The Agents panel and the subagents' asks, as the session has them now.
    fn children(&mut self) {
        let spend = self.session.child_cost();
        let context = &mut self.status.panels.context;
        let estimate = merge_cost_estimates(context.estimated, spend.estimated);
        if spend.nanos > context.descendant_cost_nanos
            || spend.count > context.descendant_count
            || estimate != context.estimated
        {
            context.descendant_cost_nanos = context.descendant_cost_nanos.max(spend.nanos);
            context.descendant_count = context.descendant_count.max(spend.count);
            context.total_cost_nanos = context.root_cost_nanos.saturating_add(context.descendant_cost_nanos);
            context.estimated = estimate;
            self.status_changed = true;
        }
        let list = self.session.children();
        let endpoint = self.status.model.as_ref().map(|m| m.provider.clone()).unwrap_or_default();
        let rows: Vec<Child> = list
            .iter()
            .map(|c| Child {
                model: Some(ModelRef {
                    provider: endpoint.clone(),
                    id: shown_model(&c.model).into_owned(),
                    variant: c.effort.map(|e| e.wire().to_owned()),
                }),
                id: c.id.clone(),
                parent: self.session.id().to_owned(),
                name: c.kind.clone(),
                workflow_managed: c.workflow_managed,
                title: self.session.mask_text(&c.title),
                state: match c.state {
                    SubState::Waiting => ChildState::Waiting,
                    SubState::Running | SubState::Asking => ChildState::Running,
                    SubState::Done => ChildState::Finished,
                    SubState::Failed => ChildState::Failed,
                    SubState::Stopped => ChildState::Stopped,
                },
                started: c.started_ms,
                ended: c.ended_ms,
                call: c.call.clone(),
                work: crate::opencode_chat::panels::ChildWork {
                    last_tool: c.work.last_tool.clone(),
                    start: c.work.start.clone(),
                    text: c.work.text.clone(),
                    result: c.work.result.clone(),
                    usage: c.work.usage,
                    cost_nanos: c.work.cost_nanos,
                },
            })
            .collect();
        if self.viewing.as_ref().is_some_and(|id| !rows.iter().any(|c| &c.id == id)) {
            self.viewing = None;
            self.status.panels.viewing = None;
            self.child_built = None;
            self.built = None;
        }
        if *self.status.panels.children != rows {
            self.status.panels.children = Arc::new(rows);
            self.status_changed = true;
        }
        // The workflows whose agents some of those are, and whether the agent may start one by itself.
        let flows = flows::rows(&self.session.workflows(), &|text| self.session.mask_text(text));
        if *self.status.panels.flows != flows {
            self.status.panels.flows = Arc::new(flows);
            self.status_changed = true;
        }
        let free = Some(self.session.workflows_free());
        if self.status.native_workflows != free {
            self.status.native_workflows = free;
            self.status_changed = true;
        }
        // The rows of the calls open them.
        let calls = self.session.subagent_calls();
        if calls != self.subagent_calls {
            self.subagent_calls = calls;
            self.built = self.built.map(|_| u64::MAX);
        }
        self.say_busy();
        // Asks of children that no longer wait go; new ones come.
        let own = self.session.id().to_owned();
        let waiting: Vec<(String, String)> =
            list.iter().flat_map(|c| c.asks.iter().map(|a| (c.id.clone(), a.id.clone()))).collect();
        let before = self.status.asks.len();
        self.status.asks.retain(|a| {
            let k = a.key();
            k.session == own || waiting.contains(&(k.session.clone(), k.id.clone()))
        });
        self.forms.retain(|k, _| k.session == own || waiting.contains(&(k.session.clone(), k.id.clone())));
        if self.status.asks.len() != before {
            self.status_changed = true;
        }
        for c in &list {
            for a in &c.asks {
                let shown = self.status.asks.iter().any(|x| match x {
                    Ask::Permission(p) => p.key.session == c.id && p.key.id == a.id,
                    Ask::Form(f) => f.key.session == c.id && f.key.id == a.id,
                });
                if !shown {
                    let who = if c.title.is_empty() { c.kind.clone() } else { c.title.clone() };
                    self.add_ask(&c.id, a.id.clone(), a.name.clone(), a.input.clone(), Some(who));
                }
            }
        }
    }

    /// Gives the user's answer to call `id` of `session` (the tab's or a subagent's) and takes
    /// its card away.
    fn answered(&mut self, session: &str, id: &str, answer: Answer) {
        if session == self.session.id() {
            self.session.answer(id, answer);
        } else {
            self.session.answer_child(session, id, answer);
        }
        self.remove_answered(session, id);
    }

    fn remove_answered(&mut self, session: &str, id: &str) {
        // The user is here: the cards behind this one come up with their whole time.
        self.asking_sessions(|s| s.keep_asks(std::time::Instant::now()));
        let n = self.status.answers.processed;
        self.status.answers.succeeded.push_back(n);
        while self.status.answers.succeeded.len() > 64 {
            self.status.answers.succeeded.pop_front();
        }
        self.drop_card(session, id);
    }

    fn drop_card(&mut self, session: &str, id: &str) {
        self.status.asks.retain(|a| match a {
            Ask::Permission(p) => p.key.id != id || p.key.session != session,
            Ask::Form(f) => f.key.id != id || f.key.session != session,
        });
        self.ask_command_kinds.retain(|(s, i), _| i != id || s != session);
        self.ask_policy.retain(|(s, i), _| i != id || s != session);
        self.ask_reason.retain(|(s, i), _| i != id || s != session);
        self.ask_calls.retain(|(s, i), _| i != id || s != session);
        self.comparisons.retain(|key, _| key.id != id || key.session != session);
        self.outside_asks.retain(|(s, i)| i != id || s != session);
        if session == self.session.id() && !self.session.is_asking() {
            self.start_turn();
        }
        self.status_changed = true;
    }

    fn command(&mut self, command: Command) {
        let handover = matches!(&command, Command::Handover { .. });
        match command {
            Command::Panel(request) => self.panel_request(request),
            Command::Send { operation, id, text } | Command::Handover { operation, id, text } => {
                self.ack(operation);
                if self.status.outgoing.iter().any(|o| o.id == id) {
                    return;
                }
                let mut text = text;
                text.handover |= handover;
                if !text.handover && text.full.starts_with('!') {
                    self.box_command(id, text);
                    return;
                }
                // The pane found it bound to this session's model: a pick on the same endpoint
                // waits until it is through.
                if handover && !self.hold_after_save.contains(&id) && !self.changing_endpoint() {
                    self.meter.limit.lock().unwrap().clear();
                    let behind = self.sent_behind(&id);
                    self.submit(Waiting { id, expected: None, behind }, text);
                } else {
                    self.send_text(id, text, None);
                }
            }
            Command::Resend { operation, id } => {
                self.ack(operation);
                self.send_held(&id);
            }

            Command::MoveForeground { id } => {
                if !self.session.move_foreground(&id) {
                    self.notice("The message waits for the current step to finish.");
                }
            }
            Command::SendNow { id } => {
                if self.status.outgoing.iter().any(|o| o.id == id && o.state == SendState::Held) {
                    self.send_held(&id);
                } else if self.session.is_running()
                    && self.status.outgoing.iter().any(|o| o.id == id && o.state == SendState::Queued)
                {
                    let batch = self
                        .status
                        .outgoing
                        .iter()
                        .filter(|o| o.state == SendState::Queued)
                        .map(|o| Waiting { id: o.id.clone(), expected: None, behind: None })
                        .collect();
                    if !self.session.stop_if_queued(Some(&id)) {
                        self.notice(WENT_IN);
                        return;
                    }
                    self.stop_requested();
                    self.stopped(true);
                    // Only what the session's queue gives back: what waited behind it stays held.
                    self.line = batch;
                }
            }
            Command::TakeBack { operation, id } => {
                self.ack(operation);
                self.refresh_recorded();
                let Some(i) = self.status.outgoing.iter().position(|o| o.id == id) else {
                    if self.session.has_submission(&id) {
                        self.notice(WENT_IN);
                    }
                    return;
                };
                let o = &self.status.outgoing[i];
                // A queued message is still in the session's queue until the step's results are
                // in; one that already went in cannot come back.
                let back = match o.state {
                    SendState::Queued => self.session.take_back_submission(&id),
                    SendState::Sending => false,
                    _ => true,
                };
                if !back {
                    self.notice(WENT_IN);
                    return;
                }
                self.meter.switch_sends.lock().unwrap().retain(|sent| sent.id != id);
                let o = self.status.outgoing.remove(i);
                self.line.retain(|w| w.id != o.id);
                self.early.push(Update::PutBack { id: o.id, text: o.text });
                self.status_changed = true;
            }
            Command::Adopt { operation, unsent } => {
                self.ack(operation);
                self.refresh_recorded();
                for u in unsent {
                    let known = self.status.outgoing.iter().any(|o| o.id == u.id);
                    let summary = u.text.handover && !known && !self.session.has_submission(&u.id);
                    self.sent_behind(&u.id);
                    self.hold_after_save.retain(|id| *id != u.id);
                    self.adopt(u);
                    if summary {
                        self.summary_stays();
                    }
                }
            }
            Command::DiscardDraft { id } => {
                self.status.outgoing.retain(|o| o.id != id || o.state != SendState::Draft);
                self.status_changed = true;
            }
            Command::Stop => self.stop_all(),
            Command::Permission { key, decision, message } => {
                self.status.answers.processed += 1;
                self.status_changed = true;
                self.refresh_bash_asks();
                let Some(card) = self.status.asks.iter().find_map(|ask| match ask {
                    Ask::Permission(p) if p.key == key && (decision != Decision::ForSession || p.for_session) => {
                        Some(p.clone())
                    }
                    _ => None,
                }) else {
                    return;
                };
                // "No, and tell the agent what to do instead": the reason is the call's result.
                let auto = self.session.rules().read().unwrap().auto;
                let bash_for_session = decision == Decision::ForSession && card.action == "bash" && auto;
                let non_bash_for_session = decision == Decision::ForSession && !bash_for_session;
                let cache = card.covers.cache.clone().filter(|_| decision == Decision::AlwaysWide);
                let answer = match message.filter(|m| !m.trim().is_empty()) {
                    _ if cache.is_some() => Answer::Error(format!(
                        "Not run outside the sandbox. The user allowed commands to write to \"{}\" instead: run the \
                         command again in the sandbox, without outside_sandbox.",
                        cache.as_deref().unwrap_or_default()
                    )),
                    _ if bash_for_session => Answer::ForSession,
                    _ if decision != Decision::Reject => Answer::Once,
                    Some(reason) => Answer::RejectWith(reason),
                    None => Answer::Reject,
                };
                let policy = (card.action == "bash")
                    .then(|| self.ask_policy.get(&(key.session.clone(), key.id.clone())).map(String::as_str))
                    .flatten()
                    .or_else(|| (card.action == "bash").then_some(card.message.as_deref()).flatten());
                let is_outside = self.outside_asks.contains(&(key.session.clone(), key.id.clone()));
                let grant = || {
                    if let Some(folder) = &cache {
                        self.allow_folder(Path::new(folder));
                    } else if matches!(decision, Decision::Always | Decision::AlwaysWide) {
                        self.always(card.clone(), decision == Decision::AlwaysWide, is_outside);
                    } else if non_bash_for_session {
                        self.for_session_non_bash(card.clone());
                    }
                };
                let accepted = if key.session == self.session.id() {
                    self.session.answer_card(&key.id, policy, answer, grant)
                } else {
                    self.session.answer_child_card(&key.session, &key.id, policy, answer, grant)
                };
                if accepted {
                    if let Some(comparison) = self.comparisons.remove(&key)
                        && cache.is_none()
                    {
                        comparison.answer(decision != Decision::Reject);
                    }
                    if bash_for_session {
                        // Cards of the chat and its subagents that this covers go too.
                        self.meter.rules_changed.store(true, std::sync::atomic::Ordering::Release);
                    }
                    self.remove_answered(&key.session, &key.id);
                } else {
                    self.refresh_bash_asks();
                }
            }
            Command::FormReply { key, answer } => {
                self.status.answers.processed += 1;
                let questions = self.forms.remove(&key).unwrap_or_default();
                let answers: Vec<Vec<String>> = (0..questions.len())
                    .map(|i| match answer.get(&format!("q{i}")) {
                        Some(serde_json::Value::String(s)) => vec![s.clone()],
                        Some(serde_json::Value::Array(list)) => {
                            list.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()
                        }
                        _ => Vec::new(),
                    })
                    .collect();
                self.answered(&key.session, &key.id, Answer::Reply(question::reply(&questions, &answers)));
            }
            Command::FormCancel { key } => {
                self.status.answers.processed += 1;
                self.forms.remove(&key);
                self.answered(
                    &key.session,
                    &key.id,
                    Answer::Error("The user closed the questions without answering.".into()),
                );
            }
            Command::ListSessions { request } => match self.lister.clone() {
                None => {
                    self.status.sessions =
                        Some(SessionList { request, rows: Err("This tab keeps no saved sessions.") });
                    self.status_changed = true;
                }
                Some(lister) => {
                    let (listed, wake) = (self.listed.clone(), self.wake.clone());
                    std::thread::spawn(move || {
                        let rows = lister();
                        *listed.lock().unwrap() = Some((request, rows));
                        wake();
                    });
                }
            },
            Command::CheckSession { request, session } => {
                let target = if session == self.session.id() {
                    Err("This tab already shows that session.")
                } else if self.known.iter().any(|s| s.id == session) {
                    Ok(SessionTarget { id: session, project: None })
                } else {
                    Err("That session is no longer saved.")
                };
                self.status.session_check = Some(SessionCheck { request, target });
                self.status_changed = true;
            }
            Command::Slash { operation, id, name, text, raw } if name.eq_ignore_ascii_case("tell") => {
                self.ack(operation);
                self.tell(id, &text, raw.into());
            }
            Command::NativeSlash { operation, id, name, text, prompt } if name.eq_ignore_ascii_case("tell") => {
                self.ack(operation);
                self.tell(id, &text, prompt);
            }
            Command::Slash { operation, id, name, text, .. }
            | Command::NativeSlash { operation, id, name, text, .. }
                if name.eq_ignore_ascii_case(SUBAGENTS) =>
            {
                self.ack(operation);
                let _ = id;
                match text.trim().parse::<usize>() {
                    Ok(_) if self.session.is_read_only() => self.notice("This chat is read-only."),
                    Ok(n) if n > 0 => {
                        let set = self.session.set_subagent_limit(n);
                        self.notice(&format!("Up to {set} subagents run at once in this tab."));
                        self.load_commands();
                    }
                    _ => {
                        let now = self.session.subagent_limit();
                        self.notice(&format!(
                            "Up to {now} subagents run at once in this tab. Type /{SUBAGENTS} and a number from 1 to {MAX} to change it.",
                            MAX = claude_switch_agent::subagents::MAX_LIMIT
                        ));
                    }
                }
            }
            Command::Slash { operation, name, text, .. } | Command::NativeSlash { operation, name, text, .. }
                if name.eq_ignore_ascii_case(MCP) =>
            {
                self.ack(operation);
                self.mcp_command(text.trim());
            }
            Command::Slash { operation, id, name, text, raw } => {
                self.dispatch_slash(operation, id, &name, &text, raw.into());
            }
            Command::NativeSlash { operation, id, name, text, prompt } => {
                self.dispatch_slash(operation, id, &name, &text, prompt);
            }
            Command::Compact { operation, .. } => {
                self.ack(operation);
                if self.meter.history_changed.load(std::sync::atomic::Ordering::Relaxed) {
                    return;
                }
                self.meter.compact.store(true, std::sync::atomic::Ordering::Relaxed);
                self.notice(if self.status.revert.is_some() {
                    "Compaction waits for Redo or the next message."
                } else {
                    COMPACTING
                });
            }
            Command::SendCommitRevert { operation, id, text, expected } => {
                self.ack(operation);
                if !text.handover && text.full.starts_with('!') {
                    self.sent_behind(&id);
                    self.notice("Finish Undo or Redo before running a command.");
                    self.early.push(Update::PutBack { id, text });
                    return;
                }
                if let Some(o) = self.status.outgoing.iter().find(|o| o.id == id)
                    && (!matches!(o.state, SendState::Held | SendState::Uncertain | SendState::Failed(_))
                        || o.text != text)
                {
                    self.notice("The message changed. Review it, then send again.");
                } else {
                    self.send_text(id, text, Some(&expected));
                }
            }
            Command::RevertStage { message_id, files } => self.stage_undo(message_id, files),
            Command::RevertClear { expected, restore_files } => {
                if self.revert_hold.is_some() {
                    return;
                }
                self.revert_job(RevertBusy::Clearing, move |session| {
                    session
                        .redo_if(restore_files, |staged| confirmed_undo(staged, &expected, session))
                        .map(|left| Reverted::Redone(left, session.read_context()))
                });
            }
            Command::Model(m) => {
                const WAIT: &str = "The model changes once this turn is over.";
                let shown = self.status.model.as_ref() == Some(&m);
                let ended = self.session.chatgpt_sign_in_ended();
                let rebinding = ended || self.meter.endpoint_changed.load(std::sync::atomic::Ordering::Relaxed);
                let same_endpoint =
                    !rebinding && self.status.model.as_ref().is_some_and(|old| old.provider == m.provider);
                let queued = {
                    let mut pending = self.meter.switch.lock().unwrap();
                    if pending.as_ref().is_some_and(|old| old.provider != m.provider) {
                        self.meter.switch_key.lock().unwrap().take();
                    }

                    // Picking the displayed model can explicitly authorize a different account.
                    if ended {
                        *self.meter.picked_sign_in.lock().unwrap() = crate::chatgpt_login::cached(&m.provider)
                            .ok()
                            .flatten()
                            .as_ref()
                            .map(Arc::downgrade)
                            .unwrap_or_default();
                    }
                    if shown && !ended && (pending.is_some() || !rebinding) {
                        pending.take();
                        false
                    } else {
                        *pending = Some(m);
                        true
                    }
                };
                if queued {
                    self.meter.limit.lock().unwrap().clear();
                    if same_endpoint {
                        self.session.switching_on_endpoint();
                    } else {
                        self.session.switching(true);
                    }
                    self.meter.selection_invalid.store(false, std::sync::atomic::Ordering::Release);
                    self.session.selection_invalid(false);
                    if self.session.is_running() || self.session.is_asking() {
                        self.notice(WAIT);
                    } else if self.meter.writing.load(std::sync::atomic::Ordering::Acquire) {
                        self.notice(WAITS_FOR_SUMMARY);
                    } else if self.session.has_paused_workflow() {
                        self.notice(WAITS_FOR_PAUSED_WORKFLOW);
                    } else if self.session.has_active_children() {
                        self.notice(WAITS_FOR_CHILDREN);
                    }
                    // Now, not at the next drain: another pick may undo this one before.
                    self.leave_target();
                } else {
                    self.meter.switch_key.lock().unwrap().take();

                    self.meter.selection_invalid.store(false, std::sync::atomic::Ordering::Release);
                    self.session.switching(false);
                    self.session.selection_invalid(false);
                    if matches!(
                        self.status.notice.as_deref(),
                        Some(WAIT | WAITS_FOR_SUMMARY | WAITS_FOR_CHILDREN | WAITS_FOR_PAUSED_WORKFLOW)
                    ) {
                        self.status.notice = None;
                        self.status_changed = true;
                    }
                }
                if self.meter.drop_other_sends() {
                    self.notice(TARGET_CHANGED);
                }
            }
            Command::Earlier => {
                if self.status.has_earlier {
                    self.pages += 1;
                    self.built = self.built.map(|_| u64::MAX);
                }
                self.status.earlier_result += 1;
                self.status_changed = true;
            }
            Command::Agent(_) => self.notice(NOT_HERE),
            Command::ViewChild(id) => {
                let id = id.filter(|id| self.status.panels.children.iter().any(|c| c.id == *id));
                if id != self.viewing {
                    self.viewing = id.clone();
                    self.status.panels.viewing = id;
                    self.child_built = None;
                    // Back to the tab's own conversation: drawn whole again.
                    self.built = None;
                    self.status_changed = true;
                }
            }
            Command::Workflow { id, act } => {
                use crate::opencode_chat::panels::FlowAct;
                let done = match act {
                    FlowAct::Pause => self.session.pause_workflow(&id),
                    FlowAct::Stop => self.session.stop_workflow(&id),
                    FlowAct::Resume => self.session.resume_workflow(&id).map_err(|why| self.notice(&why)).is_ok(),
                };
                if done {
                    self.children();
                }
            }
            Command::Workflows(on) => {
                // From the next request: the tool's description says which.
                self.session.set_workflows_free(on);
                self.children();
            }
            Command::AsksShown => self.asking_sessions(|s| s.asks_shown(std::time::Instant::now())),
            Command::KeepAsks => self.asking_sessions(|s| s.keep_asks(std::time::Instant::now())),
            // Nothing to retry, start or refresh.
            _ => {}
        }
    }

    /// Normalizes both `Command::Slash` and `Command::NativeSlash` onto the single `send_text`
    /// submission gate so custom commands and skills share admission, checkpoints and attachments.
    fn dispatch_slash(&mut self, operation: u64, id: String, name: &str, text: &str, mut prompt: PromptText) {
        if let Some(command) = self.custom.iter().find(|c| c.name.eq_ignore_ascii_case(name)) {
            let (full, pastes) = (std::mem::take(&mut prompt.full), std::mem::take(&mut prompt.pastes));
            prompt.typed = Some(Box::new(PromptText { full, pastes, ..Default::default() }));
            prompt.full = claude_switch_agent::commands::expand(command, text);
            self.ack(operation);
            if !self.status.outgoing.iter().any(|o| o.id == id) {
                self.send_text(id, prompt, None);
            }
        } else if self.session.skills().iter().any(|s| s.name.eq_ignore_ascii_case(name)) {
            self.ack(operation);
            if !self.status.outgoing.iter().any(|o| o.id == id) {
                self.send_text(id, prompt, None);
            }
        } else {
            self.refuse(operation, &id, prompt);
        }
    }

    /// A handover's first message goes in as one: its words release what a handover may, and it
    /// keeps the pane's id like any message.
    fn send_as(
        &self,
        id: &str,
        prompt: claude_switch_agent::Prompt,
        typed: Typed,
        confirmed: Option<&claude_switch_agent::session::UndoBoundary>,
        handover: bool,
    ) -> Result<bool, claude_switch_agent::session::ActionError> {
        if handover {
            self.session.try_send_handover_with_id_and_pastes(id.to_owned(), prompt, typed.pastes, confirmed)
        } else {
            self.session.try_send_with_id_and_pastes(id.to_owned(), prompt, typed, confirmed)
        }
    }

    fn send_held(&mut self, id: &str) -> bool {
        // It would overtake what the user sent before this press.
        if !self.submitting.is_empty() {
            self.notice(crate::opencode_chat::types::EARLIER_SAVING);
            return false;
        }
        let Some(o) = self.status.outgoing.iter().find(|o| o.id == id).cloned() else { return false };
        if matches!(o.state, SendState::Held | SendState::Uncertain | SendState::Failed(_)) {
            if !o.text.handover && o.text.full.starts_with('!') {
                self.notice("Take the command back and send it from the message box.");
                return false;
            }
            self.send_text(o.id, o.text, None)
        } else {
            false
        }
    }

    fn adopt(&mut self, mut unsent: Unsent) {
        if self.session.has_submission(&unsent.id) {
            return;
        }
        if let Some(existing) = self.status.outgoing.iter().find(|o| o.id == unsent.id) {
            if existing.text == unsent.text {
                return;
            }
            unsent = Unsent::draft(unsent.text);
        } else if unsent.cancelling && !unsent.is_draft() {
            // A checkpoint may have caught a Take Back before its text returned to the box.
            unsent = Unsent::draft(unsent.text);
        }
        let state = if unsent.is_draft() { SendState::Draft } else { SendState::Held };
        self.set_outgoing(&unsent.id, unsent.text, state);
    }

    fn refresh_recorded(&mut self) {
        if let Some(history) = self.session.history_file() {
            let _ = history.refresh_submissions();
        }
        self.drop_recorded();
    }

    fn drop_recorded(&mut self) {
        let before = self.status.outgoing.len();
        self.status.outgoing.retain(|o| {
            matches!(o.state, SendState::Sending | SendState::Queued) || !self.session.has_submission(&o.id)
        });
        self.status_changed |= before != self.status.outgoing.len();
    }

    /// The user's Stop: also a compaction or a handover asked for earlier starts no more.
    fn stop_all(&mut self) {
        self.stop_requested();
        self.stop();
    }

    fn stop_requested(&self) {
        self.meter.compact.store(false, std::sync::atomic::Ordering::Relaxed);
        self.meter.stop_asked.store(true, std::sync::atomic::Ordering::Release);
    }

    /// Ends the turn and everything that would send by itself. The messages stay, held.
    fn stop(&mut self) {
        let active = self.session.is_running() || self.session.is_asking();
        self.session.stop();
        self.stopped(active);
    }

    fn stopped(&mut self, active: bool) {
        self.meter.switch_sends.lock().unwrap().clear();
        self.line.clear();
        self.end_picture_check();
        self.meter.title_waits.store(false, std::sync::atomic::Ordering::Release);
        self.meter.suggest_waits.store(false, std::sync::atomic::Ordering::Release);
        if self.status.next_prompt.take().is_some() {
            self.status_changed = true;
        }
        self.meter.limit.lock().unwrap().clear();
        if let Some(goal) = self.meter.goal.lock().unwrap().as_mut() {
            goal.pause("Paused");
        }
        self.meter.suggest_waits.store(false, std::sync::atomic::Ordering::Relaxed);
        if self.status.next_prompt.take().is_some() {
            self.status_changed = true;
        }
        if self.status.retry.take().is_some() {
            self.status_changed = true;
        }
        if active {
            self.stopping = true;
            self.status.run = RunState::Stopping;
            self.status_changed = true;
        }
    }

    #[cfg(test)]
    fn event(&mut self, e: Event) {
        let loss = (!self.session.streamed_was_saved()).then(|| claude_switch_agent::session::TurnLoss {
            ids: self.session.unstored(&self.live.iter().map(|l| l.0.clone()).collect::<Vec<_>>()),
            anchor: self.session.last_stored_id().unwrap_or_default(),
        });
        self.turn_event(e, loss);
    }

    /// The model answered: what the last failure said no longer holds.
    fn answers_again(&mut self) {
        if let Some(said) = self.failure_notice.take()
            && self.status.notice.as_ref() == Some(&said)
        {
            self.status.notice = None;
            self.status_changed = true;
        }
        let mut limit = self.meter.limit.lock().unwrap();
        if limit.waiting() {
            limit.clear();
        }
    }

    /// The line about a busy gateway, for the turn's own call or else a subagent's.
    fn say_busy(&mut self) {
        let child = || self.session.children().iter().filter_map(|c| c.busy).min();
        let line = match self.busy {
            Some(wait) => Some(format!("The gateway is busy. Trying again in {} s.", wait.as_secs().max(1))),
            None => child()
                .map(|wait| format!("The gateway is busy. A subagent tries again in {} s.", wait.as_secs().max(1))),
        };
        if self.status.native_busy != line {
            self.status.native_busy = line;
            self.status_changed = true;
        }
    }

    fn transcript_warning(&mut self, text: String) {
        self.take_instruction_notices();
        let mut notices = self.meter.notices.lock().unwrap();
        notices.instructions.get_or_insert_default().push(Notice::new(text));
        drop(notices);
        self.notices_changed = true;
    }

    fn turn_event(&mut self, e: Event, loss: Option<claude_switch_agent::session::TurnLoss>) {
        if matches!(e, Event::Text { .. } | Event::Reasoning { .. } | Event::ToolCall { .. } | Event::Idle(End::Done)) {
            self.answers_again();
        }
        if let Event::Busy(_) | Event::Idle(_) = e {
            self.busy = if let Event::Busy(wait) = e { wait } else { None };
            self.say_busy();
        }
        match e {
            Event::Text { message, text } => {
                if self.status.retry.take().is_some() {
                    self.status_changed = true;
                }
                if let Some(window) = self.pending_overflow_notice.take() {
                    self.notice(&format!(
                        "Prompt exceeded the model's context limit: lowered the effective window to {} tokens, compacted, and continued.",
                        comma_u64(window)
                    ));
                }
                self.stream(message, text, false);
            }
            Event::Reasoning { message, text } => {
                if self.status.retry.take().is_some() {
                    self.status_changed = true;
                }
                self.stream(message, text, true);
            }
            Event::ToolCall { .. } => {
                if self.status.retry.take().is_some() {
                    self.status_changed = true;
                }
            }
            Event::ToolResult { id, .. } => {
                let parent = self.session.id();
                let before_asks = self.status.asks.len();
                let before_forms = self.forms.len();
                self.status.asks.retain(|a| {
                    let k = a.key();
                    k.session != parent || k.id != id
                });
                self.forms.retain(|k, _| k.session != parent || k.id != id);
                if self.status.asks.len() != before_asks || self.forms.len() != before_forms {
                    self.status_changed = true;
                    // Settled without this side (nobody answered in time): the turn goes on.
                    if self.session.is_running() && !self.session.is_asking() {
                        self.start_turn();
                    }
                }
            }
            Event::Taken(id) => {
                self.status.outgoing.retain(|o| o.id != id);
                self.status_changed = true;
            }
            Event::Retry(r) => {
                let next = Some(crate::opencode_chat::types::RetryStatus { attempt: r.attempt, max: r.max });
                if self.status.retry != next {
                    self.status.retry = next;
                    self.status_changed = true;
                }
            }
            Event::Calling => {
                self.meter.suggest_waits.store(false, std::sync::atomic::Ordering::Relaxed);
                if self.status.next_prompt.take().is_some() {
                    self.status_changed = true;
                }
            }
            Event::Declined { .. } => {}
            Event::Warning(text) => self.transcript_warning(text),
            Event::Usage(u) | Event::OtherUsage(u) => {
                if matches!(e, Event::Usage(_)) && self.status.retry.take().is_some() {
                    self.status_changed = true;
                }
                let context = &mut self.status.panels.context;
                if matches!(e, Event::Usage(_)) {
                    let tokens = u.context(self.meter.tokens.load(std::sync::atomic::Ordering::Relaxed));
                    self.meter.tokens.store(tokens, std::sync::atomic::Ordering::Relaxed);
                    context.tokens = Some(tokens);
                    context.tokens_estimated = false;
                    context.compacted_waiting = false;
                    context.limit = self.context_window;
                    context.percent = self
                        .context_window
                        .filter(|w| *w > 0)
                        .map(|w| ((100 * tokens) as f64 / w as f64).round() as u32);
                    // As OpenCode counts a step: input without the cached part, which is apart. The
                    // panel names the cache only when there is something in it, so a count that was not
                    // reported never shows as zero. Of one call, as the context above is: a turn's
                    // counts are shared out over its calls, not shown whole beside a one-call figure.
                    let one = u.per_call();
                    context.step_breakdown = Some(crate::opencode_chat::panels::TokenBreakdown {
                        input: one.uncached(),
                        output: one.output.saturating_sub(one.reasoning.unwrap_or(0)),
                        reasoning: one.reasoning,
                        cache_read: one.cache_read.unwrap_or(0),
                        cache_write: one.cache_write.unwrap_or(0),
                    });
                    context.step_model = self.status.model.clone();
                }
                // An estimate from the catalogue's prices; unpriced calls or failed persistence
                // mark the displayed total incomplete (`Some(false)`).
                let model = self.status.model.as_ref().map(|m| m.id.as_str()).unwrap_or_default();
                let quote = claude_switch_agent::probe::estimate_cost(self.session.catalogue(), model, &u);
                match quote {
                    Some(usd) => {
                        let nanos = (usd * 1e9).round() as u64;
                        context.total_cost_nanos = context.total_cost_nanos.saturating_add(nanos);
                        context.root_cost_nanos = context.root_cost_nanos.saturating_add(nanos);
                        if context.estimated.is_none() {
                            context.estimated = Some(true);
                        }
                    }
                    None => context.estimated = Some(false),
                }
                // Ordinary usage is priced and saved with its assistant record.
                if matches!(e, Event::OtherUsage(_)) {
                    self.session.queue_model_cost(quote.map(|usd| (usd * 1e9).round() as u64));
                }
                self.status_changed = true;
            }
            Event::Ask { id, name, input } => {
                let session = self.session.id().to_owned();
                self.add_ask(&session, id, name, input, None);
            }
            Event::Children => self.children(),
            Event::Unsent(prompts) => {
                // They come in the order they were sent, which need not be that of their rows. What the
                // line has beside them was sent later.
                self.line.sort_by_key(|w| prompts.iter().position(|p| p.id == w.id).unwrap_or(usize::MAX));
                // Given back without a Stop, by a turn that failed: what was sent after them does not
                // pass them. After Stop the line holds only what the user sent, or chose, since.
                if !self.stopping && prompts.iter().any(|p| !self.line.iter().any(|w| w.id == p.id)) {
                    self.line.clear();
                }
                // The queued messages the turn did not take: held for the user.
                let mut summary = false;
                for prompt in prompts {
                    // A tab message has no outgoing row here. If the turn could not
                    // save it, show its text without turning it into a user send.
                    if prompt.id.starts_with("plan-accept-") || prompt.id.starts_with("plan-reject-") {
                        if prompt.id.starts_with("plan-accept-") {
                            self.meter.restore_plan.store(true, std::sync::atomic::Ordering::Release);
                        }
                        let text = self.session.mask_text(&prompt.text);
                        self.transcript_warning(format!("Could not save your plan decision.\n{text}"));
                        continue;
                    }
                    if prompt.id.starts_with("tab-message-") {
                        let text = self.session.mask_text(&prompt.text);
                        self.transcript_warning(format!("Could not deliver this message.\n{text}"));
                        continue;
                    }
                    if let Some(outgoing) = self.status.outgoing.iter_mut().find(|o| o.id == prompt.id) {
                        outgoing.state = SendState::Held;
                        // In the line it goes again, by Stop and send now.
                        summary |= outgoing.text.handover && !self.line.iter().any(|w| w.id == prompt.id);
                        self.status_changed = true;
                    }
                }
                if summary {
                    self.summary_stays();
                }
            }
            Event::Shells => self.shells(),
            Event::Woke => self.start_turn(),
            Event::Mcp => self.mcp_panel(),
            // The gateway took the request: it is not being tried again any more.
            Event::Busy(None) => {
                if self.status.retry.take().is_some() {
                    self.status_changed = true;
                }
            }
            Event::Busy(Some(_)) => {}
            Event::Title(title) => {
                self.status.title = Some(self.session.mask_text(&title));
                self.status_changed = true;
            }
            Event::NextPrompt(text) => {
                if self.meter.prompt_suggestions.load(std::sync::atomic::Ordering::Relaxed)
                    && self.status.run == RunState::Idle
                {
                    let next = Some(self.session.mask_text(&text));
                    if self.status.next_prompt != next {
                        self.status.next_prompt = next;
                        self.status_changed = true;
                    }
                }
            }
            Event::ContextWindowLowered { window, version, .. } => {
                if version >= self.meter.window_version.load(std::sync::atomic::Ordering::Acquire) {
                    self.apply_window(Some(window));
                    let mut slot = self.meter.lowered_window.lock().unwrap();
                    let next = match *slot {
                        Some((old_w, old_v)) if old_v == version => (old_w.min(window), version),
                        Some((_, old_v)) if old_v > version => return,
                        _ => (window, version),
                    };
                    *slot = Some(next);
                    drop(slot);
                    self.pending_overflow_notice = Some(window);
                    self.notice(&format!(
                        "Prompt exceeded the model's context limit: lowered the effective window to {} tokens, compacting and trying again.",
                        comma_u64(window)
                    ));
                }
            }
            Event::Idle(end) => {
                // Steering not taken by the final step belongs back in the
                // line ahead of later sends. A Stop or failure returns it
                // through Unsent instead.
                for (id, behind) in self.session.take_deferred_steering().into_iter().rev() {
                    if let Some(o) = self.status.outgoing.iter_mut().find(|o| o.id == id) {
                        o.state = SendState::Held;
                        self.line.insert(0, Waiting { id, behind, expected: None });
                        self.status_changed = true;
                    }
                }
                if self.status.retry.take().is_some() {
                    self.status_changed = true;
                }
                // The session gave back what waited in it. What the line has was sent later: it is held
                // too, and does not go in before them, into the same failure. After Stop the line has
                // only what the user sends again.
                if end.gives_back() && !self.stopping && !self.line.is_empty() {
                    let outgoing = &self.status.outgoing;
                    let summary = self.line.iter().any(|w| outgoing.iter().any(|o| o.id == w.id && o.text.handover));
                    self.line.clear();
                    if summary {
                        self.summary_stays();
                    }
                    self.status_changed = true;
                }
                // Stop paused the goal of the turn it ended: one that has not started was set since.
                let set_since = |goal: &goal::Goal| self.stopping && goal.unstarted().is_some();
                if let Some(goal) = self.meter.goal.lock().unwrap().as_mut().filter(|g| !set_since(g)) {
                    if end == End::TurnLimit && goal.active {
                        goal.at_limit(&self.session)
                    } else {
                        goal.ended(end == End::Done, &self.session);
                    }
                }
                self.status.run = RunState::Idle;
                if !self.session.is_running() {
                    self.stopping = false;
                } else if self.stopping {
                    self.status.run = RunState::Stopping;
                } else {
                    // The next queued message has its own turn already: Stop must be there for it.
                    self.start_turn();
                }
                self.load_commands();
                self.turn_diff();
                if let Some((message_id, files)) = self.pending_undo.take() {
                    self.stage_undo(message_id, files);
                }
                // Only a completed turn may schedule more work on idle.
                if !matches!(end, End::Done) {
                    self.meter.compact.store(false, std::sync::atomic::Ordering::Relaxed);
                    self.meter.tokens.store(0, std::sync::atomic::Ordering::Relaxed);
                }
                self.meter.full.store(false, std::sync::atomic::Ordering::Relaxed);
                let parent = self.session.id();
                self.status.asks.retain(|a| a.key().session != parent);
                self.forms.retain(|k, _| k.session != parent);
                self.children();
                // What the turn streamed and the conversation does not hold is the model's text only
                // here. The session says whether all of it is stored; an id stored after all is taken
                // out first (text, a tool call, then the next call fails before the window drains). The
                // rest is kept, keyed by its message and anchored to the one it followed (the agent's
                // `unsaved.rs`), and the notice says so. What a turn that saved its text streamed and the
                // conversation does not hold is nothing to keep, but the items still show it, so the next
                // drain builds the conversation again.
                let unsaved: Vec<_> = if let Some(loss) = loss {
                    let unstored = loss.ids;
                    self.live
                        .iter()
                        .filter(|(message, text, _)| unstored.contains(message) && !text.trim().is_empty())
                        .map(|(message, text, thought)| claude_switch_agent::unsaved::Unsaved {
                            id: message.clone(),
                            anchor: loss.anchor.clone(),
                            text: text.clone(),
                            thought: *thought,
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                self.status.native_alert = match &end {
                    End::Done => {
                        let text = self.session.conversation().last().map(|m| {
                            let answer = self.session.mask_ended_text(&m.as_concat_text());
                            let plain = crate::remote::plain_markdown(&answer.chars().take(4096).collect::<String>());
                            self.session.mask_ended_text(&plain).chars().take(300).collect()
                        });
                        Some((Happened::Finished, text.unwrap_or_default()))
                    }
                    End::Stopped => Some((Happened::Stopped, String::new())),
                    End::TurnLimit => Some((Happened::Paused, self.session.budget_notice())),
                    End::Failed { .. } => None,
                };
                let reason = match end {
                    End::Done => {
                        if let Some(window) = self.pending_overflow_notice.take() {
                            self.notice(&format!(
                                "Prompt exceeded the model's context limit: lowered the effective window to {} tokens, compacted, and continued.",
                                comma_u64(window)
                            ));
                        }
                        self.meter.title_waits.store(true, std::sync::atomic::Ordering::Release);
                        if self.meter.prompt_suggestions.load(std::sync::atomic::Ordering::Relaxed) {
                            self.meter.suggest_waits.store(true, std::sync::atomic::Ordering::Release);
                        }
                        None
                    }
                    End::Stopped => {
                        self.pending_overflow_notice = None;
                        // The model reads it with the next message: sent again, it would be there twice.
                        if self.session.shown().last().is_some_and(|s| matches!(s.kind, ShownKind::Prompt(_))) {
                            self.notice(STOPPED_UNANSWERED);
                            self.failure_notice = self.status.notice.clone();
                        }
                        None
                    }
                    End::TurnLimit => {
                        self.pending_overflow_notice = None;
                        self.notice(&format!("{}. Send a message to go on.", self.session.budget_notice()));
                        None
                    }
                    End::Failed { kind, message } => {
                        self.pending_overflow_notice = None;
                        Some(match kind {
                            Failure::Auth => {
                                "The gateway refused the key. Check it in Settings › Native tabs › Models.".to_owned()
                            }
                            Failure::ContextFull => CONTEXT_FULL.to_owned(),
                            Failure::Exhausted => {
                                self.exhausted(&message);
                                "This account is out of usage for now.".to_owned()
                            }
                            Failure::Other => self.session.masked(&message).chars().take(300).collect(),
                        })
                    }
                };
                if let Some(reason) = &reason {
                    self.status.native_alert = Some((Happened::Failed, reason.clone()));
                    self.notice(reason);
                    // A full conversation stays full until it is compacted.
                    self.failure_notice = self.status.notice.clone().filter(|_| reason != CONTEXT_FULL);
                }
                if !unsaved.is_empty() {
                    let pieces = unsaved;
                    // The advice first: it is what to do; the error says why.
                    let notice = match reason {
                        Some(reason) => format!("{NOT_SAVED} {reason}"),
                        None => NOT_SAVED.to_owned(),
                    };
                    self.session.keep_unsaved(pieces, notice);
                    self.status.notice = self.session.unsaved_notice();
                }
                if !self.live.is_empty() {
                    self.live.clear();
                    self.built = self.built.map(|_| u64::MAX);
                }
                self.status_changed = true;
            }
        }
    }

    /// Another window may have gone on with the chat before this one took it over: the size is
    /// unknown until a worker has read it, or until the next answer.
    fn read_context(&mut self) {
        // The message that took it over has its answer already.
        if self.meter.tokens.load(std::sync::atomic::Ordering::Relaxed) > 0 {
            return;
        }
        self.show_context(OpeningContext::default());
        let (session, wake) = (self.session.clone(), self.wake.clone());
        self.context_read =
            mdshared_app::job::Job::start(move || wake(), move |_, _| (session.version(), session.read_context())).ok();
    }

    fn finish_context_read(&mut self) {
        let Some(read) = self.context_read.as_ref().and_then(|job| job.finished()) else { return };
        self.context_read = None;
        if let Some((version, context)) = read
            && version == self.session.version()
        {
            self.show_context(context);
        }
    }

    /// Shows a size read from the conversation. Automatic compaction does not count from it.
    fn show_context(&mut self, read: OpeningContext) {
        let context = &mut self.status.panels.context;
        context.tokens = read.tokens;
        context.tokens_estimated = read.estimated;
        context.compacted_waiting = read.compacted;
        self.apply_window(self.context_window);
    }

    /// An undo took the undone turns out of the conversation, and what was measured of the context
    /// counted them: from nothing again, as after a compaction. Kept, a later turn whose calls
    /// the gateway sums would be held at the old size by it.
    fn undone(&mut self) {
        self.meter.switch_sends.lock().unwrap().clear();
        self.meter.tokens.store(0, std::sync::atomic::Ordering::Relaxed);
        self.meter.full.store(false, std::sync::atomic::Ordering::Relaxed);
        let context = &mut self.status.panels.context;
        context.tokens = None;
        context.tokens_estimated = false;
        context.compacted_waiting = false;
        context.step_breakdown = None;
        context.percent = None;
        self.status_changed = true;
    }

    /// Compacts the session with the summary the window wrote (M5 L1), or says why it did not.
    /// An automatic one (`quiet`) lands as the muted line alone, and a summary of a conversation
    /// that moved on meanwhile, or is not at rest, is dropped without a word: the window writes it
    /// again at the next idle. A failure is said either way.
    fn compacted(&mut self, result: Summarized, quiet: bool) -> CompactionOutcome {
        let applied = match result {
            Ok((summary, basis)) => {
                if quiet
                    && (self.session.automatic().is_err()
                        || self.session.is_running()
                        || self.session.is_asking()
                        || self.session.version() != basis
                        || self.status.revert.is_some())
                {
                    return CompactionOutcome::Discarded;
                }
                self.session.compact_written(&summary, basis)
            }
            // Ended by Stop or by a message sent meanwhile: nothing failed.
            Err(why) if quiet && why.ends_with(": Stopped.") => return CompactionOutcome::Discarded,
            Err(why) if why.ends_with(": Stopped.") => {
                Err("The conversation was not compacted: it moved on while the summary was written.".into())
            }
            Err(why) => Err(why),
        };
        match applied {
            Ok(()) => {
                self.meter.tokens.store(0, std::sync::atomic::Ordering::Relaxed);
                self.meter.full.store(false, std::sync::atomic::Ordering::Relaxed);
                let context = &mut self.status.panels.context;
                context.tokens = None;
                context.tokens_estimated = false;
                context.compacted_waiting = true;
                context.step_breakdown = None;
                context.percent = None;
                if self.status.notice.as_deref() == Some(CONTEXT_FULL) {
                    self.status.notice = None;
                }
                self.status_changed = true;
                if !quiet {
                    self.notice(COMPACTED);
                }
                CompactionOutcome::Applied
            }
            Err(why) => {
                if self.session.history_file().is_some_and(|h| h.is_current().ok() == Some(false)) {
                    self.meter.history_changed.store(true, std::sync::atomic::Ordering::Relaxed);
                } else {
                    self.notice(&why);
                }
                CompactionOutcome::Failed { refused: why.contains(claude_switch_agent::compaction::REFUSED) }
            }
        }
    }

    fn stream(&mut self, message: String, text: String, thought: bool) {
        match self.live.iter_mut().rev().find(|(m, _, t)| *m == message && *t == thought) {
            Some((_, buffer, _)) => buffer.push_str(&text),
            None => self.live.push((message, text, thought)),
        }
        self.status.activity.writing = true;
    }

    fn refresh_bash_asks(&mut self) {
        let current_rules_version = self.session.rules().version();
        let rules_changed = current_rules_version != self.rules_version;
        if rules_changed {
            self.rules_version = current_rules_version;
            if !self.status.asks.is_empty() {
                self.session.refresh_ask_reasons();
                let mut child_ids = std::collections::HashSet::new();
                for ask in &self.status.asks {
                    if let Ask::Permission(p) = ask
                        && p.key.session != self.session.id()
                    {
                        child_ids.insert(p.key.session.clone());
                    }
                }
                for cid in child_ids {
                    if let Some(child) = self.session.child(&cid) {
                        child.refresh_ask_reasons();
                    }
                }
            }
        }
        for i in 0..self.status.asks.len() {
            let Ask::Permission(ask) = &self.status.asks[i] else { continue };
            let k = (ask.key.session.clone(), ask.key.id.clone());
            let Some(asking) = self.asking_session(&k.0) else { continue };
            let label = asking.bash_approval_label(&k.1);
            let fresh_reason = asking.ask_reason(&k.1).map(|why| self.session.mask_text(&why));
            let policy_changed = self.ask_policy.get(&k).map(String::as_str) != label;
            let reason_changed = self.ask_reason.get(&k) != fresh_reason.as_ref();
            let expected = compose_permission_message(label, fresh_reason.as_deref());
            let message_stale =
                (label.is_some() || fresh_reason.is_some() || reason_changed) && ask.message != expected;
            let stale = policy_changed || reason_changed || message_stale;
            if !stale && !rules_changed {
                continue;
            }
            // What the choices cover follows the rules as they are now: a folder approved
            // meanwhile, for one, lets more of a script be covered part by part.
            let offer = self
                .ask_calls
                .get(&k)
                .map(|(name, input)| self.offer(&asking, &ask.key, name, input, fresh_reason.as_deref(), label));
            let choices_changed = offer.as_ref().is_some_and(|offer| {
                offer.card
                    != CardChoices {
                        native_scope: ask.native_scope.clone(),
                        save: ask.save.clone(),
                        for_session: ask.for_session,
                        covers: ask.covers.clone(),
                    }
            });
            if !stale && !choices_changed {
                continue;
            }
            self.ask_revision += 1;
            let revision = self.ask_revision;
            let Ask::Permission(ask) = &mut self.status.asks[i] else { continue };
            self.comparisons.remove(&ask.key);
            ask.key.revision = revision;
            if stale {
                ask.message = expected;
            }
            if let Some(offer) = offer {
                let key = ask.key.clone();
                self.note_offer(&key, &offer);
                let Ask::Permission(ask) = &mut self.status.asks[i] else { continue };
                ask.native_scope = offer.card.native_scope;
                ask.save = offer.card.save;
                ask.for_session = offer.card.for_session;
                ask.covers = offer.card.covers;
            }
            match label {
                Some(l) => {
                    self.ask_policy.insert(k.clone(), l.to_owned());
                }
                None => {
                    self.ask_policy.remove(&k);
                }
            }
            match fresh_reason {
                Some(why) => {
                    self.ask_reason.insert(k, why);
                }
                None => {
                    self.ask_reason.remove(&k);
                }
            }
            self.status_changed = true;
        }
    }

    /// Runs `f` on each session that has a card up: the tab's and its subagents'.
    fn asking_sessions(&self, f: impl Fn(&Session)) {
        let ids: std::collections::BTreeSet<_> = self.status.asks.iter().map(Ask::session).collect();
        for id in ids {
            if id == self.session.id() {
                f(&self.session);
            } else if let Some(child) = self.session.child(id) {
                f(&child);
            }
        }
    }

    /// When each card gives up, for the card to say.
    fn refresh_ask_deadlines(&mut self) {
        let deadlines: Vec<AskDeadline> = self
            .status
            .asks
            .iter()
            .filter_map(|ask| {
                let by = if ask.session() == self.session.id() {
                    self.session.answer_by(ask.id())
                } else {
                    self.session.child(ask.session())?.answer_by(ask.id())
                }?;
                Some(AskDeadline {
                    session: ask.session().to_owned(),
                    id: ask.id().to_owned(),
                    at: match by {
                        claude_switch_agent::AnswerBy::At(at) => Some(at),
                        claude_switch_agent::AnswerBy::OnceShown => None,
                    },
                })
            })
            .collect();
        if self.status.ask_deadlines != deadlines {
            self.status.ask_deadlines = deadlines;
            self.status_changed = true;
        }
    }

    fn drain(&mut self) -> Vec<Update> {
        self.finish_revert();
        let revision = self.session.mask_revision();
        if revision != self.mask_revision {
            self.mask_revision = revision;
            self.status.panels.work.mask_revision = revision;
            self.status.panels.work.output = None;
            self.status_changed = true;
            self.children();
            self.shells();
            self.notices_changed = true;
            self.child_built = None;
            self.built = self.built.map(|_| u64::MAX);
            self.status.notice = self.status.notice.as_deref().map(|text| self.session.mask_text(text));
            for entry in &mut self.status.outgoing {
                entry.text = masked_prompt(&self.session, std::mem::take(&mut entry.text));
            }
            for ask in &mut self.status.asks {
                let label = match ask {
                    Ask::Permission(card) => &mut card.subagent,
                    Ask::Form(card) => &mut card.subagent,
                };
                if let Some(text) = label {
                    *text = self.session.mask_text(text);
                }
                if let Ask::Form(form) = ask
                    && let Some(questions) = self.forms.get_mut(&form.key)
                {
                    for q in questions.iter_mut() {
                        q.header = self.session.mask_text(&q.header);
                        q.question = self.session.mask_text(&q.question);
                        for (label, description) in &mut q.options {
                            *label = self.session.mask_text(label);
                            *description = self.session.mask_text(description);
                        }
                    }
                    form.fields = form_ask(form.key.clone(), questions).fields;
                }
                if let Ask::Permission(card) = ask {
                    // A newly registered key may span several preview lines.
                    if let Some((name, original)) = self.ask_calls.get(&(card.key.session.clone(), card.key.id.clone()))
                    {
                        let mut masked = original.clone();
                        self.session.mask_value(&mut masked);
                        card.preview = Arc::new(cards::details(name, &masked).1);
                    }
                    for resource in &mut card.resources {
                        if let std::borrow::Cow::Owned(clean) = self.session.masked(resource) {
                            *resource = clean;
                            card.save.clear();
                            card.native_scope = None;
                            card.for_session = false;
                        }
                    }
                }
            }
            self.status_changed = true;
        }
        if self.built.is_none() {
            self.take_instruction_notices();
        }
        if let Some(resolved) = self.model_lookup.as_ref().and_then(ModelLookup::finished) {
            self.model_lookup = None;
            if let Some(resolved) = resolved {
                let mut any = false;
                for info in &mut self.status.models {
                    if info.images.is_none()
                        && let Some(found) = resolved.iter().find(|r| r.provider == info.provider && r.id == info.id)
                        && let Some(images) = found.images
                    {
                        self.status.catalogue_images.insert((info.provider.clone(), info.id.clone()), images);
                        info.images = Some(images);
                        any = true;
                    }
                }
                if any {
                    self.status_changed = true;
                }
            }
        }
        if self.meter.drop_other_sends() {
            self.notice(TARGET_CHANGED);
        }
        for (e, loss) in self.session.drain_turns() {
            self.turn_event(e, loss);
        }
        // Only a successful writer transfer gives a new pane these IDs.
        self.take_switch_sends();
        // After the events: a stopped turn gives its messages back before anything goes again.
        self.advance_line();
        if let Some(before) = self.rules_before.lock().unwrap().take() {
            self.session.rules_changed_by_user(&before);
        }
        if !self.status.asks.is_empty() && self.meter.rules_changed.swap(false, std::sync::atomic::Ordering::AcqRel) {
            let keys: Vec<_> = self
                .status
                .asks
                .iter()
                .filter_map(|a| match a {
                    Ask::Permission(p) => Some(p.key.clone()),
                    _ => None,
                })
                .collect();
            for key in keys {
                let accepted = if key.session == self.session.id() {
                    self.session.allow_pending_by_rule(&key.id)
                } else {
                    self.session.allow_child_by_rule(&key.session, &key.id)
                };
                if accepted {
                    self.drop_card(&key.session, &key.id);
                }
            }
        }
        self.refresh_bash_asks();
        self.refresh_ask_deadlines();
        let plan = self.session.current_plan();
        if self.status.native_plan != plan {
            self.status.native_plan = plan;
            self.status_changed = true;
        }
        let movable = self.session.can_move_foreground();
        if self.status.can_move_foreground != movable {
            self.status.can_move_foreground = movable;
            self.status_changed = true;
        }
        let unsaved = self.session.children_unsaved();
        if unsaved && !self.children_unsaved {
            self.notice("Could not save subagent history or settings. Switch tries again with the next message.");
        }
        self.children_unsaved = unsaved;
        if self.session.take_lost_cost() {
            self.status.panels.context.estimated = Some(false);
            self.notice("Could not save extra session cost to history; reopened totals may be incomplete.");
        }
        let writer = std::mem::take(&mut *self.meter.writer.lock().unwrap());
        if writer != Default::default() {
            let ctx = &mut self.status.panels.context;
            ctx.writer.add(writer);
            ctx.total_cost_nanos = ctx.total_cost_nanos.saturating_add(writer.cost_nanos);
            ctx.root_cost_nanos = ctx.root_cost_nanos.saturating_add(writer.cost_nanos);
            self.record_extra_cost(writer.cost_nanos);
            self.status_changed = true;
        }
        // Another action may have refreshed a reader after taking over the file.
        let read_only = self.session.is_read_only();
        if self.was_read_only && !read_only {
            self.drop_recorded();
            self.read_context();
        }
        self.was_read_only = read_only;
        self.finish_context_read();
        self.finish_panel_read();
        // An undo waits for the turn's end, which may come with no event left to say so.
        if self.pending_undo.is_some() && !self.session.is_running() && !self.session.is_asking() {
            let (message_id, files) = self.pending_undo.take().unwrap();
            self.stage_undo(message_id, files);
        }
        let listed = self.listed.lock().unwrap().take();
        if let Some((request, rows)) = listed {
            self.known = rows.clone();
            self.status.sessions = Some(SessionList { request, rows: Ok(rows.into()) });
            self.status_changed = true;
        }
        let extra = self.session.take_review_cost_nanos();
        if extra != 0 {
            let context = &mut self.status.panels.context;
            context.total_cost_nanos = context.total_cost_nanos.saturating_add(extra);
            context.root_cost_nanos = context.root_cost_nanos.saturating_add(extra);
            if context.estimated.is_none() {
                context.estimated = Some(true);
            }
            self.status_changed = true;
        }
        let window_override = self.meter.window_override.lock().unwrap().take();
        if let Some(window) = window_override {
            self.apply_window(window);
        }
        let mcp_waiting = self.meter.mcp_waiting.lock().unwrap().take();
        if let Some(waiting) = mcp_waiting
            && self.mcp_waiting != waiting
        {
            self.mcp_waiting = waiting;
            self.mcp_panel();
            self.load_commands();
        }
        let mut out = std::mem::take(&mut self.early);
        let compacted = self.meter.compacted.lock().unwrap().take();
        if let Some((quiet, result)) = compacted {
            let outcome = self.compacted(result, quiet);
            *self.meter.compaction_outcome.lock().unwrap() = Some(outcome);
        }
        let items = if self.viewing.is_some() { self.build_child() } else { self.build() };
        if let Some(items) = items {
            out.push(items);
        }
        self.activity();
        if !self.history_warning && self.meter.history_changed.load(std::sync::atomic::Ordering::Relaxed) {
            self.history_warning = true;
            self.notice("This conversation has continued in another window. Close and reopen this tab to reload it.");
        }
        let warning = if self.meter.endpoint_changed.load(std::sync::atomic::Ordering::Relaxed) {
            Some(ENDPOINT_CHANGED)
        } else if self.meter.signed_out.load(std::sync::atomic::Ordering::Relaxed) {
            Some("Signed out of ChatGPT. Sign in again in Settings.")
        } else {
            None
        };
        if self.endpoint_warning != warning {
            let old = std::mem::replace(&mut self.endpoint_warning, warning);
            if let Some(message) = warning {
                self.notice(message);
            } else if self.status.notice.as_deref() == old {
                self.status.notice = None;
                self.status_changed = true;
            }
        }
        let invalid = self.session.is_selection_invalid();
        if self.selection_warning != invalid {
            const PICK: &str = "The selected endpoint changed. Choose a model again. Messages are held until then.";
            self.selection_warning = invalid;
            if invalid {
                self.notice(PICK);
            } else if self.status.notice.as_deref() == Some(PICK) {
                self.status.notice = None;
                self.status_changed = true;
            }
        }
        let own_idle = self.status.run == RunState::Idle && self.status.asks.is_empty();
        let children = self.status.panels.children.iter().any(|c| c.state.active());
        let idle = own_idle && !children && self.revert_hold.is_none();
        let switching = self.meter.switch.lock().unwrap().is_some();
        let reports = self.session.waiting_reports();
        if self.status.native_reports != reports {
            self.status.native_reports = reports;
            self.status_changed = true;
        }
        let switch_waiting = switching;
        if self.status.native_switch_waiting != switch_waiting {
            self.status.native_switch_waiting = switch_waiting;
            if !switch_waiting
                && matches!(
                    self.status.notice.as_deref(),
                    Some(WAITS_FOR_SUMMARY | WAITS_FOR_CHILDREN | WAITS_FOR_PAUSED_WORKFLOW)
                )
            {
                self.status.notice = None;
            }
            self.status_changed = true;
        }
        let handover_waiting = self.meter.handover_waiting.load(std::sync::atomic::Ordering::Acquire);
        // A handover goes after what was sent before it. A goal those messages wait for must be able
        // to start then: only once they are gone does the handover hold the session.
        let sends_wait = self.sends_wait();
        if handover_waiting {
            self.session.handing_over(!sends_wait);
        }
        if self.status.native_handover_waiting != handover_waiting {
            self.status.native_handover_waiting = handover_waiting;
            self.status_changed = true;
        }
        let writing = self.meter.writing.load(std::sync::atomic::Ordering::Acquire);
        let handover_writing = self.meter.handover_writing.load(std::sync::atomic::Ordering::Acquire);
        if (self.status.native_writing, self.status.native_handover_writing) != (writing, handover_writing) {
            (self.status.native_writing, self.status.native_handover_writing) = (writing, handover_writing);
            self.status_changed = true;
        }
        let suspended = switching
            || (handover_waiting && !sends_wait)
            || self.meter.writing.load(std::sync::atomic::Ordering::Acquire)
            || self.session.is_suspended();
        self.advance_limit(idle && !suspended && self.nothing_before(None));
        self.advance_goal(
            !suspended
                && own_idle
                && self.status.run == RunState::Idle
                && self.status.native_limit.is_none()
                && self.nothing_before(self.goal_first()),
        );
        // The goal has started, or was paused: what was sent after it follows.
        if !self.line.is_empty() {
            self.advance_line();
        }
        self.note_waits();
        if !self.meter.prompt_suggestions.load(std::sync::atomic::Ordering::Relaxed) {
            self.meter.suggest_waits.store(false, std::sync::atomic::Ordering::Relaxed);
            if self.status.next_prompt.take().is_some() {
                self.status_changed = true;
            }
        }
        if !suspended
            && !self.goal_may_call()
            && self.meter.title_waits.swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            self.session.name_itself();
        }
        if !suspended
            && !invalid
            && idle
            && !self.goal_may_call()
            && self.meter.prompt_suggestions.load(std::sync::atomic::Ordering::Relaxed)
            && self.meter.suggest_waits.swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            self.session.suggest_next_prompt();
        }
        let idle = idle
            && self.status.run == RunState::Idle
            && self.line.is_empty()
            && self.submitting.is_empty()
            && (switching || !self.status.native_goal.as_ref().is_some_and(|g| g.active));
        self.meter.idle.store(idle, std::sync::atomic::Ordering::Relaxed);
        let mut since = self.meter.idle_since.lock().unwrap();
        if !idle {
            *since = None;
        } else if since.is_none() {
            *since = Some(std::time::Instant::now());
        }
        drop(since);
        // Once the change is done, one still here waits for the user: a staged undo is redone, or made
        // final by Send now.
        let sends: Vec<String> = self.meter.switch_sends.lock().unwrap().iter().map(|sent| sent.id.clone()).collect();
        let (waiting, redo) =
            if self.meter.switch.lock().unwrap().is_some() { (sends, Vec::new()) } else { (Vec::new(), sends) };
        if self.status.native_sends_waiting != waiting || self.status.native_sends_redo != redo {
            (self.status.native_sends_waiting, self.status.native_sends_redo) = (waiting, redo);
            self.status_changed = true;
        }
        // The message these speak of was sent or taken back.
        let outgoing = &self.status.outgoing;
        self.refused_without_picture.retain(|id| outgoing.iter().any(|o| o.id == *id));
        let settled = match self.status.notice.as_deref() {
            Some(TARGET_CHANGED | HANDOVER_HELD) => !self.status.outgoing.iter().any(|o| o.state == SendState::Held),
            Some(crate::opencode_chat::types::PICTURE_GONE) => self.refused_without_picture.is_empty(),
            _ => false,
        };
        if settled {
            self.status.notice = None;
            self.status_changed = true;
        }
        if self.status_changed {
            self.status_changed = false;
            out.push(Update::Status(Box::new(self.status.clone())));
        }
        out
    }

    fn activity(&mut self) {
        let activity = if self.status.run == RunState::Running {
            let steps = self.running.clone();
            let mut waits = vec![(None, self.session.silence())];
            for child in self.session.children() {
                if matches!(child.state, SubState::Running)
                    && let Some(session) = self.session.child(&child.id)
                {
                    let name = if child.title.is_empty() { child.kind } else { self.session.mask_text(&child.title) };
                    waits.push((Some(name), session.silence()));
                }
            }
            Activity { writing: steps.is_empty() && !self.live.is_empty(), steps, waits }
        } else {
            Activity::default()
        };
        if activity != self.status.activity {
            self.status.activity = activity;
            self.status_changed = true;
        }
    }

    /// The items again when the conversation or the streamed text changed.
    /// Undo to prompt `message_id`: a turn that runs is stopped first, and the undo is staged
    /// once it is over.
    fn stage_undo(&mut self, message_id: String, files: bool) {
        if self.reverting.is_some() {
            return;
        }
        self.reserve_revert();
        self.meter.limit.lock().unwrap().clear();
        if let Some(goal) = self.meter.goal.lock().unwrap().as_mut() {
            goal.pause("Paused");
        }
        if self.session.is_running() || self.session.is_asking() {
            self.pending_undo = Some((message_id.clone(), files));
            self.status.revert_busy = Some(RevertBusy::Interrupting { message_id });
            self.status_changed = true;
            self.stop();
            return;
        }
        self.revert_job(RevertBusy::Staging { message_id: message_id.clone() }, move |session| {
            session.stage_undo(&message_id, files).map(|staged| Reverted::Staged(staged, files))
        });
    }

    fn reserve_revert(&mut self) {
        self.revert_hold.get_or_insert_with(|| self.session.reserve_revert());
        self.meter.idle.store(false, std::sync::atomic::Ordering::Release);
    }

    // Undo changes which conversation a pending send would go to. Keep the
    // outgoing text for the user, even if the file worker could not start.
    fn release_revert(&mut self, staged_or_failed: bool) {
        if staged_or_failed {
            self.hold_submitting();
            self.line.clear();
            self.status.native_line.clear();
            self.meter.switch_sends.lock().unwrap().clear();
            self.end_picture_check();
            self.note_waits();
        }
        self.revert_hold = None;
    }

    fn revert_job(
        &mut self,
        busy: RevertBusy,
        run: impl FnOnce(&Session) -> Result<Reverted, String> + Send + 'static,
    ) {
        if self.reverting.is_some() {
            return;
        }
        self.reserve_revert();
        let session = self.session.clone();
        let wake = self.wake.clone();
        self.status_changed = true;
        #[cfg(test)]
        let gate = self.revert_gate.take();
        match mdshared_app::job::Job::start(
            move || wake(),
            move |_, _| {
                #[cfg(test)]
                if let Some(gate) = gate {
                    let _ = gate.recv();
                }
                run(&session)
            },
        ) {
            Ok(job) => {
                self.reverting = Some(job);
                self.meter.idle.store(false, std::sync::atomic::Ordering::Relaxed);
                self.status.revert_busy = Some(busy);
            }
            Err(e) => {
                self.release_revert(true);
                self.status.revert_busy = None;
                self.notice(&e.to_string());
            }
        }
    }

    fn finish_revert(&mut self) {
        let Some(result) = self.reverting.as_ref().and_then(|job| job.finished()) else { return };
        self.reverting = None;
        self.status.revert_busy = None;
        self.status_changed = true;
        self.release_revert(!matches!(result, Some(Ok(Reverted::Redone(..)))));
        match result.unwrap_or_else(|| Err("Undo or Redo was interrupted.".into())) {
            Ok(Reverted::Redone(left, context)) => {
                self.give_back(None);
                self.status.revert = None;
                // A reading still under way may be of the conversation without them.
                self.context_read = None;
                self.show_context(context);
                self.built = self.built.map(|_| u64::MAX);
                self.turn_diff();
                self.status_changed = true;
                if !left.is_empty() {
                    self.notice(&format!(
                        "{} changed after the undo and {} left as {}.",
                        files_named(&left, self.session.cwd()),
                        if left.len() == 1 { "was" } else { "were" },
                        if left.len() == 1 { "it is" } else { "they are" },
                    ));
                }
            }
            Ok(Reverted::Staged(staged, files)) => {
                let cwd = self.session.cwd().to_path_buf();
                self.give_back(Some(&staged.message_id));
                self.status.revert = Some(revert_info(&staged, &cwd, self.session.version()));
                self.built = self.built.map(|_| u64::MAX);
                self.turn_diff();
                let kept: Vec<PathBuf> = staged
                    .files
                    .iter()
                    .filter(|f| f.change == FileChange::Kept && !f.intervening_edit)
                    .map(|f| f.path.clone())
                    .collect();
                let intervening: Vec<PathBuf> =
                    staged.files.iter().filter(|f| f.intervening_edit).map(|f| f.path.clone()).collect();
                let mut notice = Vec::new();
                if !intervening.is_empty() {
                    notice.push(format!(
                        "Kept {} because of changes made between tool edits.",
                        files_named(&intervening, &cwd)
                    ));
                }
                if !kept.is_empty() {
                    notice.push(format!(
                        "{} changed after the turn, or could not be put back, and {} left as {}.",
                        files_named(&kept, &cwd),
                        if kept.len() == 1 { "was" } else { "were" },
                        if kept.len() == 1 { "it is" } else { "they are" },
                    ));
                }
                if files {
                    notice.push("Changes made by shell commands are not undone.".into());
                }
                notice.extend(self.session.undo_unsaved());
                if !notice.is_empty() {
                    self.notice(&notice.join(" "));
                }
            }
            Err(e) => {
                self.show_staged();
                self.notice(&e);
            }
        }
    }

    /// The staged undo as the session has it. A Redo that fails has put some files back all the same,
    /// and the undo is confirmed only as it is shown.
    fn show_staged(&mut self) {
        let staged = self.session.staged().map(|s| revert_info(&s, self.session.cwd(), self.session.version()));
        let same = match (&self.status.revert, &staged) {
            (Some(old), Some(new)) => old.same_boundary(new),
            (old, new) => old.is_none() && new.is_none(),
        };
        if !same {
            self.status.revert = staged;
            self.status_changed = true;
            // What it hides is counted, and hidden, anew.
            self.built = self.built.map(|_| u64::MAX);
        }
    }

    /// The message box follows an undo to `undone`, or Redo: what the undo that is still shown
    /// gave back goes for it.
    fn give_back(&mut self, undone: Option<&str>) {
        let taken = self.status.revert.as_ref().and_then(|r| self.undone_message(&r.message_id)).map(|(m, _)| m);
        let (given, note) = undone.and_then(|id| self.undone_message(id)).unzip();
        if let Some(taken) = &taken {
            self.status.outgoing.retain(|o| o.id != taken.id);
        }
        self.early.push(Update::Undone { taken, given, note: note.flatten() });
    }

    /// What the user wrote in the undone prompt `id`, and what of it is lost.
    fn undone_message(&self, id: &str) -> Option<(Unsent, Option<String>)> {
        let undone = self.session.undone_prompt(id)?;
        let mut text = PromptText::from(undone.text);
        if PromptText::valid_pastes(&text.full, &undone.pastes) {
            text.pastes = undone.pastes;
        }
        let mut pictures = Vec::new();
        for (media, data) in &undone.pictures {
            match STANDARD.decode(data) {
                Ok(data) if !data.is_empty() => {
                    pictures.push(claude_switch_core::transcript::Picture::inline(media, data));
                }
                _ => text.unavailable = true,
            }
        }
        text.pictures = pictures.into();
        let lost = undone_lost(undone.masked, text.unavailable).map(str::to_owned);
        (!text.is_empty()).then(|| (Unsent::undone(id, text), lost))
    }

    /// The Agents panel's worker jobs: each workers bridge job a `run` call of an MCP server
    /// started ("started job_… on worker …" in its answer), before a staged undo. The pane reads
    /// each job's state file (roadmap M4 A5).
    fn worker_runs(&mut self, shown: &[claude_switch_agent::shown::Shown], undone: Option<usize>) {
        self.worker_dirs();
        let runs = worker_runs_of(shown, undone);
        let same = runs.len() == self.status.panels.workers.len()
            && runs.iter().zip(&self.status.panels.workers).all(|(a, b)| a.job == b.job && a.call == b.call);
        if !same {
            self.status.panels.workers = runs;
            self.status_changed = true;
        }
    }

    fn worker_dirs(&mut self) {
        let dirs = self.session.worker_state_dirs();
        if dirs != self.status.worker_dirs {
            self.status.worker_dirs = dirs;
            self.status_changed = true;
        }
    }

    /// The MCP panel: the tab's servers as they stand, then the folder's that wait for `/mcp allow`.
    fn mcp_panel(&mut self) {
        self.worker_dirs();
        use claude_switch_agent::mcp::ServerState;
        let mut rows: Vec<McpServer> = self
            .session
            .mcp()
            .into_iter()
            .map(|s| McpServer {
                name: s.name,
                title: None,
                status: match s.state {
                    ServerState::Pending => McpStatus::Pending,
                    ServerState::Ready { .. } => McpStatus::Connected,
                    ServerState::Failed(why) => McpStatus::Failed(why, s.generation),
                },
            })
            .collect();
        rows.extend(self.mcp_waiting.iter().map(|(name, _, _)| McpServer {
            name: name.clone(),
            title: None,
            status: McpStatus::Other(MCP_NOT_ALLOWED.into()),
        }));
        let state = McpLoadState::Ready(rows);
        if self.status.panels.mcp != state {
            self.status.panels.mcp = state;
            self.status_changed = true;
        }
    }

    /// `/mcp` lists servers; `allow NAME` grants access and `retry NAME` retries one that failed.
    fn mcp_command(&mut self, text: &str) {
        use claude_switch_agent::mcp::ServerState;
        if let Some(name) = text.strip_prefix("allow").filter(|_| text.split_whitespace().next() == Some("allow")) {
            let name = name.trim();
            if let Some((name, shown, mark)) = self.mcp_waiting.iter().find(|w| w.0 == name).cloned() {
                self.mcp_waiting.retain(|w| w.0 != name);
                self.meter.allow_mcp.lock().unwrap().push((name.clone(), mark));
                self.mcp_panel();
                self.notice(&format!(
                    "{name} is allowed in this folder to run {shown}, while its .mcp.json entry stays the same. It \
                     starts once this turn is over; if the entry has changed by then, it is not started and waits \
                     to be allowed again."
                ));
            } else {
                self.notice(&format!("No server named \"{name}\" waits in this folder's .mcp.json."));
            }
            return;
        }
        if let Some(name) = text.strip_prefix("retry").filter(|_| text.split_whitespace().next() == Some("retry")) {
            let name = name.trim();
            if self.session.retry_mcp(name, None) {
                self.notice(&format!("Retrying MCP server {name}."));
            } else {
                self.notice(&format!("No allowed MCP server named \"{name}\" has failed."));
            }
            self.mcp_panel();
            return;
        }
        let mut lines: Vec<String> = self
            .session
            .mcp()
            .into_iter()
            .map(|s| match s.state {
                ServerState::Pending => format!("{}: waiting to start.", s.name),
                ServerState::Ready { tools } => format!("{}: running, {tools} tools.", s.name),
                ServerState::Failed(why) => {
                    format!("{}: did not start. {why} Type /{MCP} retry {} to retry.", s.name, s.name)
                }
            })
            .collect();
        for (name, shown, _) in &self.mcp_waiting {
            lines.push(format!(
                "{name}: in this folder's .mcp.json, not allowed yet. It would run: {shown}. Type /{MCP} allow {name} to run it."
            ));
        }
        if lines.is_empty() {
            lines.push(
                "No MCP servers. Add them in Settings › Native tabs › Tools, or in this folder's .mcp.json.".into(),
            );
        }
        self.meter.notices.lock().unwrap().mcp = lines.into_iter().map(Notice::new).collect();
        self.notices_changed = true;
    }

    /// What was cut or left out of the instruction files, read once for the tab.
    fn take_instruction_notices(&self) {
        self.meter.notices.lock().unwrap().instructions.get_or_insert_with(|| {
            self.session.take_instruction_notes().iter().map(|n| Notice::new(n.text())).collect()
        });
    }

    /// Reads the custom commands again; the slash menu offers them.
    fn load_commands(&mut self) {
        self.custom = self.session.commands(self.home.as_deref());
        let mut infos = vec![
            CommandInfo {
                name: "tell".into(),
                description: "Message another open native tab. Type /tell to list tabs.".into(),
            },
            CommandInfo { name: BTW.into(), description: "Ask a side question".into() },
            CommandInfo {
                name: MCP.into(),
                description: if self.mcp_waiting.is_empty() {
                    "The MCP servers of this tab".into()
                } else {
                    format!("The MCP servers of this tab; allow this folder's with /{MCP} allow NAME")
                },
            },
            CommandInfo {
                name: SUBAGENTS.into(),
                description: format!(
                    "How many subagents run at once in this tab, now {}: /{SUBAGENTS} 2",
                    self.session.subagent_limit()
                ),
            },
        ];
        infos.extend(
            self.custom
                .iter()
                .filter(|c| {
                    !c.name.eq_ignore_ascii_case("tell")
                        && c.name != SUBAGENTS
                        && c.name != MCP
                        && !c.name.eq_ignore_ascii_case(BTW)
                })
                .map(|c| CommandInfo { name: c.name.clone(), description: c.description.clone() }),
        );
        for skill in self.session.skills() {
            if !infos.iter().any(|c| c.name.eq_ignore_ascii_case(&skill.name)) {
                infos.push(CommandInfo { name: skill.name.clone(), description: skill.description.clone() });
            }
        }
        if infos != self.status.commands {
            self.status.commands = infos;
            self.status_changed = true;
        }
    }

    /// The Files panel: what the newest prompt's turn changed, from the files kept for undo.
    fn turn_diff(&mut self) {
        let cwd = self.session.cwd().to_path_buf();
        let items: Vec<FileDiffItem> = self
            .session
            .turn_diff()
            .into_iter()
            .take(MAX_DIFF_FILES)
            .map(|f| {
                let more = f.patch.len() > MAX_PATCH_BYTES;
                let mut patch = f.patch;
                if more {
                    let mut end = MAX_PATCH_BYTES;
                    while !patch.is_char_boundary(end) {
                        end -= 1;
                    }
                    patch.truncate(end);
                }
                FileDiffItem {
                    file: f.path.strip_prefix(&cwd).unwrap_or(&f.path).display().to_string(),
                    patch,
                    additions: f.additions,
                    deletions: f.deletions,
                    status: match f.change {
                        FileChange::Recreated => FileDiffStatus::Added,
                        FileChange::Removed => FileDiffStatus::Deleted,
                        _ => FileDiffStatus::Modified,
                    },
                    more,
                }
            })
            .collect();
        let diff = DiffLoadState::Ready(items);
        if diff != self.status.panels.diff {
            self.status.panels.diff = diff;
            self.status_changed = true;
        }
    }

    /// The items of the subagent being viewed, whole when it was just opened.
    fn build_child(&mut self) -> Option<Update> {
        let id = self.viewing.clone()?;
        let child = self.session.child(&id);
        // One that waits for its place has no conversation yet, and none to read from a file.
        let waiting =
            child.is_none() && self.session.children().iter().any(|c| c.id == id && c.state == SubState::Waiting);
        let version = child.as_ref().map_or(if waiting { WAITING } else { u64::MAX }, |c| c.version());
        let built = self.child_built.as_ref().filter(|(built, _)| *built == id);
        let first = built.is_none_or(|(_, v)| *v == WAITING && version == u64::MAX);
        if !first && self.child_built.as_ref().is_some_and(|(_, v)| *v == version) {
            return None;
        }
        let mut message_ids = BTreeMap::new();
        let (shown, running) = match &child {
            Some(child) => (Ok(child.transcript_rows()), child.is_running() || child.is_asking()),
            None if waiting => (Ok(Vec::new()), false),
            None if first => {
                let (session, child, wake) = (self.session.clone(), id.clone(), self.wake.clone());
                let read = move |_: &_, _: &_| session.past_child(&child).unwrap_or_else(|| Ok(Vec::new()));
                self.past_child = mdshared_app::job::Job::start(move || wake(), read).ok();
                let failed = self.past_child.is_none().then(|| Err("it could not be read".to_owned()));
                (failed.unwrap_or_else(|| Ok(Vec::new())), false)
            }
            None => {
                let read = self.past_child.take_if(|job| !job.running())?;
                (read.take().unwrap_or_else(|| Err("it could not be read".into())), false)
            }
        };
        // One read from its file never changes: asked for again only while it is being read.
        let version = if self.past_child.is_some() && child.is_none() { 0 } else { version };
        self.child_built = Some((id, version));
        let mut items = self.decoded(decoder::Conversation::decode(
            shown.as_deref().unwrap_or_default(),
            running,
            0,
            0,
            None,
            &mut Default::default(),
        ));
        for s in shown.as_deref().unwrap_or_default() {
            let id = ItemId { offset: s.message as u64, block: s.block };
            message_ids.insert(id.offset, s.message_id.clone().unwrap_or_else(|| format!("native-{}", s.message)));
        }
        if let Err(why) = &shown {
            let text = format!("The subagent's conversation could not be opened: {why}.");
            let kind = ItemKind::Notice { kind: NoticeKind::ApiError, text };
            items.insert(ItemId { offset: 0, block: 0 }, Item { timestamp: None, kind });
        }
        if waiting {
            let text = "This subagent waits for a place. It starts when another one ends.".into();
            let kind = ItemKind::Notice { kind: NoticeKind::Info, text };
            items.insert(ItemId { offset: 0, block: 0 }, Item { timestamp: None, kind });
        }
        let message_ids = Arc::new(message_ids);
        if first {
            self.items = items.clone();
            self.kept.away();
            return Some(Update::Items {
                message_ids,
                reset: true,
                upsert: items.into_iter().collect(),
                remove: Vec::new(),
            });
        }
        let upsert: Vec<(ItemId, Item)> = items
            .iter()
            .filter(|(id, item)| self.items.get(id) != Some(item))
            .map(|(id, i)| (*id, i.clone()))
            .collect();
        let remove: Vec<ItemId> = self.items.keys().filter(|id| !items.contains_key(id)).copied().collect();
        self.kept.away();
        self.items = items;
        (!upsert.is_empty() || !remove.is_empty()).then_some(Update::Items {
            message_ids,
            reset: false,
            upsert,
            remove,
        })
    }

    /// The Shells panel: the session's background shells, as they stand.
    fn shells(&mut self) {
        let all = self.session.shells();
        self.status.panels.record_shell_calls(&all);
        let running = all.iter().any(|s| s.ended.is_none() && s.is_call);
        self.meter.jobs.store(running, std::sync::atomic::Ordering::Relaxed);
        let shells: Vec<Shell> = all
            .into_iter()
            .map(|s| {
                let (state, ended) = match s.ended {
                    None => (ChildState::Running, None),
                    Some((Ending::Exit(0), at)) => (ChildState::Finished, Some(at)),
                    Some((Ending::Killed | Ending::Lost, at)) => (ChildState::Stopped, Some(at)),
                    Some((Ending::Unread, at)) => (ChildState::Unknown, Some(at)),
                    Some((_, at)) => (ChildState::Failed, Some(at)),
                };
                Shell {
                    id: s.id,
                    state,
                    ended,
                    script: false,
                    is_call: s.is_call,
                    title: self.session.mask_text(&s.title),
                    started: Some(s.started_ms),
                }
            })
            .collect();
        if shells != self.status.panels.shells {
            self.status.panels.shells = shells;
            self.status_changed = true;
        }
    }

    fn build(&mut self) -> Option<Update> {
        let version = self.session.version();
        // A call that waits for the user's answer is still running, not failed.
        let running = self.session.is_running() || self.session.is_asking();
        if self.built == Some(version) && self.live.is_empty() && self.built_running == running && !self.notices_changed
        {
            return None;
        }
        // The conversation as at the last full build, and only new streamed text: the stored
        // items stay as they are (live).
        if !self.notices_changed && self.kept.same(self.built, version, running, self.facing()) {
            return live::update(self);
        }
        let first = self.built.is_none();
        if self.built != Some(version) {
            self.show_staged();
            let title = self.session.title();
            if self.status.title != title {
                self.status.title = title;
                self.status_changed = true;
            }
        }
        self.built = Some(version);
        self.built_running = running;
        let shown = self.session.transcript_rows();
        // Only the last pages of a long conversation are drawn; Earlier adds a page.
        let cutoff = shown
            .iter()
            .filter(|s| matches!(s.kind, ShownKind::Prompt(_)))
            .rev()
            .nth(self.pages * self.page - 1)
            .map_or(0, |s| s.message);
        // A staged undo hides its prompt and all that follows.
        let undone = self.status.revert.as_ref().and_then(|r| {
            shown.iter().find(|s| s.message_id.as_deref() == Some(r.message_id.as_str())).map(|s| s.message)
        });
        let hidden = undone
            .map_or(0, |at| shown.iter().filter(|s| s.message >= at && matches!(s.kind, ShownKind::Prompt(_))).count());
        if let Some(r) = &mut self.status.revert
            && r.hidden_messages != hidden
        {
            r.hidden_messages = hidden;
            self.status_changed = true;
        }
        let has_earlier = cutoff > 0;
        self.worker_runs(&shown, undone);
        if has_earlier != self.status.has_earlier {
            self.status.has_earlier = has_earlier;
            self.status_changed = true;
        }
        let mut message_ids = BTreeMap::new();
        let mut known = std::collections::HashSet::new();
        let mut next = 0;
        for s in &shown {
            if let Some(id) = &s.message_id {
                known.insert(id.clone());
            }
            next = next.max(s.message + 1);
            if s.message < cutoff || undone.is_some_and(|at| s.message >= at) {
                continue;
            }
            let id = ItemId { offset: s.message as u64 + 1, block: s.block };
            message_ids.insert(id.offset, s.message_id.clone().unwrap_or_else(|| format!("native-{}", s.message)));
        }
        // Live and unsaved blocks may share an offset with a stored prompt.
        // Only publish the last answer block of a complete, tool-free message.
        let mut answers = BTreeMap::new();
        for blocks in shown.chunk_by(|a, b| a.message == b.message) {
            if let Some(last) = blocks.last()
                && last.message >= cutoff
                && undone.is_none_or(|at| last.message < at)
                && matches!(last.kind, ShownKind::Answer(_))
                && !blocks.iter().any(|s| matches!(s.kind, ShownKind::Tool { .. }))
                && let Some(message) = &last.message_id
            {
                answers.insert(ItemId { offset: last.message as u64 + 1, block: last.block }, message.clone());
            }
        }
        if *self.status.native_answers != answers {
            self.status.native_answers = Arc::new(answers);
            self.status_changed = true;
        }
        let decoded = decoder::Conversation::decode(&shown, running, 1, cutoff, undone, &mut self.pictures);
        let mut items = self.decoded(decoded);
        let stored = message_ids.clone();
        // Streamed pieces of messages the stored conversation does not have yet.
        self.live.retain(|(m, _, _)| !known.contains(m));
        for (k, (message, text, thought)) in self.live.iter().enumerate() {
            let text = self.session.masked(text);
            let id = ItemId { offset: next as u64 + 1, block: k };
            message_ids.insert(id.offset, message.clone());
            let kind = if *thought {
                ItemKind::Notice { kind: NoticeKind::Thought, text: text.into_owned() }
            } else {
                ItemKind::Assistant { markdown: text.into_owned(), thought: false }
            };
            items.insert(id, Item { timestamp: None, kind });
        }
        // Transferred notices can precede the armed handover's first prompt.
        let session = (shown.iter().any(|s| !matches!(s.kind, ShownKind::Background(_)))
            || !self.live.is_empty()
            || self.status.outgoing.iter().any(|o| !matches!(o.state, SendState::Held | SendState::Draft)))
        .then(|| self.session.id().to_owned());
        // Lists stay in the scrollable transcript, so they never crowd out the composer. A notice
        // keeps the place where it came: after the messages there were then (the first message sits
        // at 1, so one that came before any is at 0), and the messages after it come after it.
        let mut notices = self.meter.notices.lock().unwrap();
        let TranscriptNotices { instructions, mcp } = &mut *notices;
        let instructions = instructions.as_deref_mut().unwrap_or_default();
        let count = instructions.len() + mcp.len();
        for (k, notice) in instructions.iter_mut().chain(mcp).enumerate() {
            let at = *notice.at.get_or_insert(next as u64);
            // Hidden with the message it follows: one before the first message is not, unless
            // even that is hidden.
            if (at <= cutoff as u64 && (at > 0 || cutoff > 0)) || undone.is_some_and(|from| at > from as u64) {
                continue;
            }
            items.insert(
                ItemId { offset: at, block: usize::MAX - (count - 1 - k) },
                Item {
                    timestamp: None,
                    kind: ItemKind::Notice { kind: NoticeKind::Info, text: self.session.mask_text(&notice.text) },
                },
            );
        }
        drop(notices);
        self.notices_changed = false;
        // What a turn streamed and the conversation did not hold is drawn after the message it followed.
        if self.session.has_unsaved() {
            let (pieces, _) = self.session.unsaved();
            if !pieces.is_empty() {
                kept::draw(&pieces, &shown, undone, cutoff, &mut items);
            } else if self.status.notice.as_deref().is_some_and(|notice| notice.starts_with(NOT_SAVED)) {
                // The last kept piece is gone, its anchor undone: what the tab says of it goes too.
                self.status.notice = None;
                self.status_changed = true;
            }
        }
        if session != self.status.session {
            self.status.session = session;
            self.status_changed = true;
        }
        let message_ids = Arc::new(message_ids);
        let beside = self.beside();
        self.kept.has_conversation = shown.iter().any(|s| !matches!(s.kind, ShownKind::Background(_)));
        self.kept.full(known, next + 1, running, beside, (stored, Arc::clone(&message_ids)), &self.live);
        if first {
            self.items = items.clone();
            return Some(Update::Items {
                message_ids,
                reset: true,
                upsert: items.into_iter().collect(),
                remove: Vec::new(),
            });
        }
        let upsert: Vec<(ItemId, Item)> = items
            .iter()
            .filter(|(id, item)| self.items.get(id) != Some(item))
            .map(|(id, i)| (*id, i.clone()))
            .collect();
        let remove: Vec<ItemId> = self.items.keys().filter(|id| !items.contains_key(id)).copied().collect();
        self.items = items;
        (!upsert.is_empty() || !remove.is_empty()).then_some(Update::Items {
            message_ids,
            reset: false,
            upsert,
            remove,
        })
    }
}

/// What of an undone message did not come back: the history keeps no key. One line of a narrow box.
pub(crate) fn undone_lost(key: bool, picture: bool) -> Option<&'static str> {
    match (key, picture) {
        (true, true) => Some("The undone message lost a key and a picture. Add them."),
        (true, false) => Some("The undone message lost its key. Type it again."),
        (false, true) => Some("A picture of the undone message is gone. Add it again."),
        (false, false) => None,
    }
}

/// `text` with the session's keys hidden, as it is sent and shown.
fn masked_prompt(session: &Session, mut text: PromptText) -> PromptText {
    let hide = |text: &mut PromptText| {
        if let std::borrow::Cow::Owned(clean) = session.masked(&text.full) {
            text.full = clean;
            text.pastes.clear();
        }
    };
    hide(&mut text);
    if let Some(typed) = &mut text.typed {
        hide(typed);
    }
    text
}

/// The pane's view of a staged undo: its prompt and what it did to each file.
fn confirmed_undo(staged: Option<&Staged>, expected: &RevertInfo, session: &Session) -> Result<(), String> {
    if staged.is_some_and(|staged| revert_info(staged, session.cwd(), session.version()).same_boundary(expected)) {
        Ok(())
    } else {
        Err(crate::opencode_chat::types::REVERT_CHANGED.into())
    }
}

fn revert_info(staged: &Staged, cwd: &Path, version: u64) -> RevertInfo {
    let mut files: Vec<RevertFile> = Vec::new();
    for f in &staged.files {
        let file = f.path.strip_prefix(cwd).unwrap_or(&f.path).display().to_string();
        let status = f.change.word().to_owned();
        // An undo that went on to an earlier prompt may have put the same file back again. The last
        // undo's comes first, and says what became of it.
        match files.iter_mut().find(|shown| shown.file == file && shown.status != "kept" && status != "kept") {
            Some(shown) => {
                shown.additions += f.additions;
                shown.deletions += f.deletions;
            }
            None => files.push(RevertFile { file, additions: f.additions, deletions: f.deletions, status }),
        }
    }
    RevertInfo {
        message_id: staged.message_id.clone(),
        part_id: None,
        snapshot: Some(version.to_string()),
        files,
        hidden_messages: 0,
    }
}

/// "a.rs", "a.rs and b.rs" or "3 files", as a sentence names them.
fn files_named(paths: &[PathBuf], cwd: &Path) -> String {
    let name = |p: &PathBuf| p.strip_prefix(cwd).unwrap_or(p).display().to_string();
    match paths {
        [one] => name(one),
        [a, b] => format!("{} and {}", name(a), name(b)),
        more => format!("{} files", more.len()),
    }
}

fn short_folder_name(folder: &Path) -> String {
    let raw = folder
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| folder.to_str().unwrap_or("folder"));
    if raw.chars().count() > 28 {
        let cut: String = raw.chars().take(27).collect();
        format!("{cut}…")
    } else {
        raw.to_owned()
    }
}

/// The model's questions as the pane's form: one field per question, keyed `q0`, `q1`, ..., each
/// with its choices and room for the user's own answer.
fn compose_permission_message(policy: Option<&str>, reason: Option<&str>) -> Option<String> {
    match (reason, policy) {
        (Some(why), Some(label)) => Some(format!("{why} {label}")),
        (Some(why), None) => Some(why.to_owned()),
        (None, Some(label)) => Some(label.to_owned()),
        (None, None) => None,
    }
}

fn form_ask(key: AskKey, questions: &[Question]) -> FormAsk {
    let fields = questions
        .iter()
        .enumerate()
        .map(|(i, q)| {
            let options = q
                .options
                .iter()
                .map(|(label, description)| Choice {
                    value: label.clone(),
                    label: label.clone(),
                    description: description.clone(),
                })
                .collect();
            Field {
                key: format!("q{i}"),
                title: if q.header.is_empty() { q.question.clone() } else { q.header.clone() },
                description: if q.header.is_empty() { String::new() } else { q.question.clone() },
                required: true,
                kind: if q.multi {
                    FieldKind::Many { options, custom: true }
                } else {
                    FieldKind::One { options, custom: true }
                },
            }
        })
        .collect();
    let n = questions.len();
    FormAsk {
        key,
        subagent: None,
        title: if n == 1 { "A question for you".into() } else { format!("{n} questions for you") },
        description: String::new(),
        fields: (n > 0).then_some(fields),
    }
}

fn comma_u64(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// A saved or displayed cache path was already resolved. A replacement link does not grant its target.
pub(crate) fn approved_cache(path: &Path) -> Option<std::path::PathBuf> {
    check_saved_folder(path).ok()
}

pub(crate) fn check_saved_folder(path: &Path) -> Result<std::path::PathBuf, String> {
    let valid = claude_switch_agent::sandbox::validate_extra_writable_folder(path)?;
    if valid != path || path.to_str().is_none() {
        return Err("The saved path changed. Choose the folder again.".into());
    }
    Ok(valid)
}

#[cfg(test)]
mod mem;
#[cfg(test)]
mod order_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod undo_text_tests;
