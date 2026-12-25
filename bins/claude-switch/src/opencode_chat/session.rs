//! One chat's state: inputs in, effects out (see `types`). No threads, files, network or clock
//! of its own.

pub(crate) mod actions;
mod ancestry;
mod asks;
mod child_reads;
mod children;
mod jobs;
pub(crate) mod listing;
pub(crate) mod reducer;
mod send;
pub(crate) mod send_now;
pub(crate) mod tools;
pub(crate) mod worker_runs;

#[cfg(test)]
mod actions_tests;
#[cfg(test)]
pub(crate) mod tests;

use crate::opencode_chat::types::{MAX_PROMPT_BYTES, PromptText};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::Value;

use self::actions::{
    ActionsState, MAX_COMMAND_CATALOG_RETRIES, PendingRevertStage, PendingSlashCommand, REVERT_IDLE_TIMEOUT,
    parse_commands, parse_revert, session_revert,
};
use self::asks::{
    AsksState, MAX_CATALOG_RETRIES, StartAnswerError, catalog_retry_delay, parse_agents, parse_model_ref, parse_models,
};
use self::reducer::Conversation;
use self::send::{
    CreatingSession, MAX_CONNECTED_RETRIES, Outbox, OutboxActions, RETRY_DELAY, format_refusal, generate_id,
};
use crate::opencode_chat::panels::{
    MagicContextRequest, PanelActions, PanelTracker, parse_cost_nanos, parse_token_breakdown,
};
use crate::opencode_chat::types::{
    AnswerProgress, AskKind, Attach, Command, CompactionState, Decision, Effect, Input, LinkState, Machine, ModelRef,
    REVERT_CHANGED, Request, RequestError, RequestOutcome, RevertBusy, RevertInfo, RevertWriteBlock, RunState, Status,
    Update,
};

pub fn new_message_id() -> String {
    generate_id("msg_")
}

pub fn new_session_id() -> String {
    generate_id("ses_")
}

const MAX_SEEN_EVENT_IDS: usize = 8192;
const MAX_BUFFERED_EVENTS: usize = 4096;
const GAP_POLL_INTERVAL: Duration = Duration::from_secs(1);
/// How long a shell or script may run without OpenCode's list confirming it still runs: its end
/// events can be lost without the stream breaking.
const JOB_CHECK_INTERVAL: Duration = Duration::from_secs(120);
/// The first retry after a failed read of that list; each further failure doubles it, up to
/// [`JOB_CHECK_INTERVAL`].
const JOB_RETRY_DELAY: Duration = Duration::from_secs(5);
const SESSION_METADATA_RETRY: &str = "Could not verify OpenCode session and undo state. Retrying before sending.";
const HISTORY_ATTEMPTS: u32 = 3;
const SESSION_METADATA_RETRY_DELAY: Duration = Duration::from_secs(2);

#[derive(Clone, Debug)]
enum PendingCall {
    Sessions { request: u64 },
    CheckSession { request: u64, session: String },
    CreateSession { id: String },
    ProbePlannedSession { generation: u64, session: String },
    SyncSession { generation: u64 },
    SyncMessages { generation: u64 },
    SyncInbox { generation: u64, sequence: u64 },
    SyncActive { generation: u64 },
    SyncPermissions { generation: u64, snapshot_seq: u64 },
    SyncForms { generation: u64, snapshot_seq: u64 },
    RefreshSession { generation: u64, revert_revision: u64 },
    RefreshMessages { generation: u64, snapshot_seq: u64 },
    Jobs { generation: u64, mark: u64 },
    RefreshInbox { generation: u64, sequence: u64 },
    RefreshActive { generation: u64, run_events: u64 },
    EarlierMessages { generation: u64 },
    FetchMessage { generation: u64, id: String, for_outbox_check: bool, snapshot_seq: u64 },
    ChildHistory { generation: u64, id: String, earlier: bool, seq: u64 },
    RecheckChild { generation: u64, session: String },
    Children { generation: u64, parent: String, cursor: Option<String> },
    RefreshPermissions { generation: u64, session: String, snapshot_seq: u64 },
    RefreshForms { generation: u64, session: String, snapshot_seq: u64 },
    Agents { generation: u64 },
    Models { generation: u64 },
    Commands { generation: u64 },
    Prompt { id: String },
    CancelInbox { id: String },
    Interrupt,
    SendNow,
    SetAgent { agent: String },
    SetModel { model: ModelRef },
    Answer { seq: u64, kind: AskKind, session: String, id: String, decision: Option<Decision>, success: RequestOutcome },
    Mcp { generation: u64 },
    SessionDiff { generation: u64 },
    RunCommand { id: String, name: String, raw: String },
    Compact { id: String, raw: Option<String> },
    RevertStage { message_id: String, restore_text: Option<PromptText> },
    RevertClear,
}

/// A shell or script still in its call's foreground: its call still runs, or, for a script's
/// inner shell, that script's Code Mode job does (a script moved to the background keeps its
/// shells). OpenCode lists only background jobs; the call or the script says this one runs.
fn in_foreground(conversation: &Conversation, jobs: &jobs::Jobs, job: &jobs::Job) -> bool {
    let Some(call) = job.call.as_deref() else { return false };
    let Some(tool) = conversation.tool_call(call) else { return false };
    if !tool.is_settled() {
        return true;
    }
    !job.script && tool.is_codemode() && jobs.running().any(|j| j.script && j.call.as_deref() == Some(call))
}

fn children_request(parent: &str, cursor: Option<String>) -> Request {
    match cursor {
        Some(cursor) => Request::ChildrenPage { parent: parent.into(), cursor },
        None => Request::Children { parent: parent.into() },
    }
}

impl PendingCall {
    fn retry_read(&self, current: u64, root: Option<&str>, folder: &Path) -> Option<Request> {
        match self {
            Self::SyncActive { generation } if *generation == current => Some(Request::Active),
            Self::Mcp { generation } if *generation == current => Some(Request::Mcp { folder: folder.to_owned() }),
            Self::SyncPermissions { generation, .. } if *generation == current => {
                Some(Request::Permissions { session: root?.to_owned() })
            }
            Self::SyncForms { generation, .. } if *generation == current => {
                Some(Request::Forms { session: root?.to_owned() })
            }
            Self::RecheckChild { generation, session } if *generation == current => {
                Some(Request::Session { session: session.clone() })
            }
            Self::Children { generation, parent, cursor } if *generation == current => {
                Some(children_request(parent, cursor.clone()))
            }
            Self::RefreshPermissions { generation, session, .. } if *generation == current => {
                Some(Request::Permissions { session: session.clone() })
            }
            Self::RefreshForms { generation, session, .. } if *generation == current => {
                Some(Request::Forms { session: session.clone() })
            }
            _ => None,
        }
    }
    fn answer(&self) -> Option<(AskKind, &str, &str)> {
        match self {
            Self::Answer { kind, session, id, .. } => Some((*kind, session, id)),
            _ => None,
        }
    }
}

struct SyncState {
    generation: u64,
    pending_session: bool,
    history_failures: u32,
    history_retry_at: Option<Instant>,
    pending_inbox: bool,
    pending_active: bool,
    pending_permissions: bool,
    pending_forms: bool,
    session_body: Option<Value>,
    messages_body: Option<Value>,
    inbox_snapshot: Option<(u64, u64, Vec<Value>)>,
    active_body: Option<Value>,
    permissions_body: Option<Value>,
    permissions_snapshot_seq: u64,
    forms_body: Option<Value>,
    forms_snapshot_seq: u64,
    buffered_events: Vec<Value>,
    overflowed: bool,
}

impl SyncState {
    fn new(generation: u64, preloaded_session: Option<Value>, perm_seq: u64, form_seq: u64) -> Self {
        Self {
            generation,
            pending_session: preloaded_session.is_none(),
            history_failures: 0,
            history_retry_at: None,
            pending_inbox: true,
            pending_active: true,
            pending_permissions: true,
            pending_forms: true,
            session_body: preloaded_session,
            messages_body: None,
            inbox_snapshot: None,
            active_body: None,
            permissions_body: None,
            permissions_snapshot_seq: perm_seq,
            forms_body: None,
            forms_snapshot_seq: form_seq,
            buffered_events: Vec::new(),
            overflowed: false,
        }
    }

    fn all_settled(&self) -> bool {
        !self.pending_session
            && self.messages_body.is_some()
            && !self.pending_inbox
            && !self.pending_active
            && !self.pending_permissions
            && !self.pending_forms
    }
}

pub struct Chat {
    listing: Option<listing::Listing>,
    sessions: Option<super::types::SessionList>,
    checking: Option<u64>,
    session_check: Option<super::types::SessionCheck>,
    wrong_location: bool,
    session_missing: bool,
    folder: PathBuf,
    session: Option<String>,
    /// Client-chosen session ID for a not-yet-created chat. Used by `CreateSession` and probed
    /// on reconnect after a crash/restart before offering Resend/TakeBack or creating a session.
    planned_session: Option<String>,
    /// True once `planned_session` was confirmed 404 on the server (or no planned session exists).
    planned_session_absent: bool,
    probing_planned_session: bool,
    planned_probe_retry_at: Option<Instant>,
    project: Option<String>,
    title: Option<String>,
    /// Server-confirmed agent (or pre-creation choice before a session exists).
    agent: Option<String>,
    /// Server-confirmed model (or pre-creation choice before a session exists).
    model: Option<ModelRef>,
    /// Pre-creation agent/model choice, passed into `CreateSession`.
    desired_agent: Option<String>,
    desired_model: Option<ModelRef>,
    /// Serialized post-creation agent/model change state.
    in_flight_agent: Option<String>,
    queued_agent: Option<String>,
    in_flight_model: Option<ModelRef>,
    queued_model: Option<ModelRef>,

    agents: Vec<crate::opencode_chat::types::AgentInfo>,
    models: Vec<crate::opencode_chat::types::ModelInfo>,
    agents_retries: u8,
    models_retries: u8,
    agents_retry_at: Option<Instant>,
    models_retry_at: Option<Instant>,

    link: LinkState,
    connected: bool,
    generation: u64,
    run: RunState,
    earlier_result: u64,
    earlier_failed: bool,
    turn_number: u64,
    deleted: bool,
    loaded: bool,
    notice: Option<String>,

    children: children::Children,
    child_reads: child_reads::ChildReads,
    read_retries: Vec<(Instant, u32, Request, PendingCall)>,
    /// The first wait before a failed read (history among them) is tried again; each further
    /// failure doubles it. Half a second; a test that floods the queue on purpose shortens it.
    read_retry_unit: Duration,
    read_attempts: HashMap<u64, u32>,
    conversation: Conversation,
    /// OpenCode's shells and Code Mode scripts for this session (`shell.*`, `experimental.job.*`).
    jobs: jobs::Jobs,
    /// When OpenCode's list of running jobs is read next: while a background job runs, or
    /// after a failed read.
    jobs_check_at: Option<Instant>,
    /// A reason to read that list came while a read was in flight: read once more after it.
    jobs_again: bool,
    /// Failed list reads in a row, for the retry's back-off.
    jobs_failures: u32,
    /// This server has no list of jobs (404 or 405).
    jobs_unsupported: bool,
    /// A call still open at its step's or turn's end came while a history read was in flight,
    /// which can predate that end: read the history once more after it.
    unsettled_again: bool,
    outbox: Outbox,
    asks: AsksState,
    panels: PanelTracker,
    actions: ActionsState,

    sync: Option<SyncState>,
    replaying_sync: bool,
    session_metadata_unknown: bool,
    session_metadata_retry_at: Option<Instant>,
    revert_revision: u64,
    next_ticket: u64,
    pending_calls: HashMap<u64, PendingCall>,

    seen_events: HashSet<String>,
    seen_event_order: VecDeque<String>,

    gap_poll_at: Option<Instant>,
    scheduled_wake: Option<Instant>,
    last_status: Option<Status>,
    answer_commands: u64,
    successful_answers: VecDeque<u64>,
    acknowledged_operation: u64,
    handover_id: Option<String>,
    /// A "Stop and send now" on its way.
    send_now: Option<send_now::SendNow>,
    /// The session stands still with what waits in its inbox: the last run was cut off, or the
    /// session was read idle, and nothing that starts a run has gone out since. OpenCode does not
    /// send waiting messages by itself then (checked on 2.5.1), nor does Switch, as the user
    /// stopped the turn. Every waiting message shows as held while it holds and nothing runs.
    stalled: bool,
    /// The notice a Send now gave up with, and the messages it was about: it goes once they do.
    send_now_warning: Option<(&'static str, Vec<String>)>,
    /// The interrupt of a Send now that set Stopping: its answer settles the run state even when
    /// the Send now itself is gone.
    send_now_stop: Option<u64>,
    /// Counts the main session's run starts and ends, so a run-state read older than one is not
    /// applied over it.
    run_events: u64,
}

impl Chat {
    /// With `unit` as the first wait before a failed read is tried again.
    #[cfg(test)]
    pub fn with_read_retry_unit(mut self, unit: Duration) -> Self {
        self.read_retry_unit = unit;
        self
    }

    pub fn new(attach: Attach) -> Self {
        let session = attach.session.filter(|s| !s.is_empty());
        let planned_session = if session.is_some() { None } else { attach.planned_session.filter(|s| !s.is_empty()) };
        let has_session = session.is_some();
        let may_have_session = has_session || planned_session.is_some();
        let planned_session_absent = planned_session.is_none();
        let loaded = !has_session && (planned_session.is_none() || attach.unsent.is_empty());
        let outbox = Outbox::from_unsent(attach.unsent, may_have_session);
        let panels = PanelTracker::new(&attach.folder);
        Self {
            listing: None,
            sessions: None,
            checking: None,
            session_check: None,
            wrong_location: false,
            session_missing: false,
            folder: attach.folder,
            session,
            planned_session,
            planned_session_absent,
            probing_planned_session: false,
            planned_probe_retry_at: None,
            project: attach.project,
            title: None,
            agent: None,
            model: None,
            desired_agent: None,
            desired_model: None,
            in_flight_agent: None,
            queued_agent: None,
            in_flight_model: None,
            queued_model: None,
            agents: Vec::new(),
            models: Vec::new(),
            agents_retries: 0,
            models_retries: 0,
            agents_retry_at: None,
            models_retry_at: None,
            link: LinkState::Connecting,
            connected: false,
            generation: 0,
            run: RunState::Idle,
            earlier_result: 0,
            earlier_failed: false,
            turn_number: 0,
            deleted: false,
            loaded,
            notice: None,
            children: Default::default(),
            child_reads: Default::default(),
            read_retries: vec![],
            read_retry_unit: Duration::from_millis(500),
            read_attempts: HashMap::new(),
            conversation: Conversation::default(),
            jobs: jobs::Jobs::default(),
            jobs_check_at: None,
            jobs_again: false,
            jobs_failures: 0,
            jobs_unsupported: false,
            unsettled_again: false,
            outbox,
            asks: AsksState::default(),
            panels,
            actions: ActionsState::default(),
            sync: None,
            replaying_sync: false,
            session_metadata_unknown: has_session,
            session_metadata_retry_at: None,
            revert_revision: 0,
            next_ticket: 1,
            pending_calls: HashMap::new(),
            seen_events: HashSet::new(),
            seen_event_order: VecDeque::new(),
            gap_poll_at: None,
            scheduled_wake: None,
            last_status: None,
            answer_commands: 0,
            successful_answers: VecDeque::new(),
            acknowledged_operation: 0,
            handover_id: None,
            send_now: None,
            stalled: false,
            send_now_warning: None,
            send_now_stop: None,
            run_events: 0,
        }
    }

    fn may_have_session(&self) -> bool {
        self.session.is_some() || (self.planned_session.is_some() && !self.planned_session_absent)
    }

    #[cfg(test)]
    pub(super) fn conversation_bytes(&self) -> usize {
        self.conversation.total_bytes()
    }

    fn call(&mut self, effects: &mut Vec<Effect>, request: Request, kind: PendingCall) -> u64 {
        let ticket = self.next_ticket;
        self.next_ticket = self.next_ticket.wrapping_add(1).max(1);
        self.pending_calls.insert(ticket, kind);
        // Each of these starts a run that takes the inbox first.
        if matches!(
            request,
            Request::Prompt { .. }
                | Request::CommitRevertPrompt { .. }
                | Request::RunCommand { .. }
                | Request::InterruptResume { .. }
        ) {
            self.stalled = false;
        }
        effects.push(Effect::Call { ticket, request });
        ticket
    }

    /// A waiting message shows as held: nothing runs and nothing will start a run by itself.
    fn holding(&self) -> bool {
        self.stalled && matches!(self.run, RunState::Idle | RunState::Broken)
    }

    /// A call that would have started a run did not reach OpenCode.
    fn wake_failed(&mut self, result: &Result<Value, RequestError>) {
        // Another call on its way may still start a run.
        let other_wake = self.outbox.has_in_flight_prompt()
            || self.send_now.is_some()
            || self.actions.pending_command.as_ref().is_some_and(|c| c.in_flight);
        if matches!(result, Err(RequestError::NotSent | RequestError::Refused { .. }))
            && matches!(self.run, RunState::Idle | RunState::Broken)
            && !other_wake
        {
            self.stalled = true;
        }
    }

    fn session_sync_pending(&self) -> bool {
        (self.session.is_some() && !self.loaded)
            || self.sync.is_some()
            || self.replaying_sync
            || self.session_metadata_unknown
            || (self.planned_session.is_some() && !self.planned_session_absent)
    }

    fn mutation_blocked_reason(&self) -> Option<String> {
        if self.wrong_location {
            return Some(listing::WRONG_LOCATION.into());
        }
        if let LinkState::Unsupported { why, .. } = &self.link {
            return Some(if why.is_empty() {
                "Sending is disabled for this OpenCode version.".to_owned()
            } else {
                format!("Sending is disabled: {why}")
            });
        }
        if self.connected && self.session_sync_pending() {
            return Some(if self.notice.as_deref() == Some(SESSION_METADATA_RETRY) {
                SESSION_METADATA_RETRY.to_owned()
            } else {
                "Waiting for OpenCode to synchronize the session and staged undo.".to_owned()
            });
        }
        if self.actions.has_in_flight_revert() {
            return Some("Wait for the current undo/redo to finish before sending.".to_owned());
        }
        None
    }

    fn sending_blocked_reason(&self) -> Option<String> {
        if let Some(reason) = self.mutation_blocked_reason() {
            return Some(reason);
        }
        if self.actions.revert.is_some() {
            return Some(
                "An undo is staged — confirm sending a new prompt to keep the undo, or Redo to restore the hidden messages."
                    .to_owned(),
            );
        }
        None
    }

    fn dispatch_panel_actions(&mut self, actions: PanelActions, effects: &mut Vec<Effect>) {
        if !self.connected {
            return;
        }
        let generation = self.generation;
        if actions.fetch_mcp {
            self.call(effects, Request::Mcp { folder: self.folder.clone() }, PendingCall::Mcp { generation });
        }
        if actions.fetch_diff
            && let Some(session) = self.session.clone()
        {
            self.call(effects, Request::SessionDiff { session }, PendingCall::SessionDiff { generation });
        }
        for (parent, cursor) in actions.fetch_children {
            self.read_children(parent, cursor, effects);
        }
        if let Some(seq) = actions.fetch_magic_sidebar
            && let Some(session) = self.session.clone()
        {
            effects.push(Effect::MagicContext {
                seq,
                request: MagicContextRequest::Sidebar { folder: self.folder.clone(), session },
            });
        }
        if let Some(seq) = actions.fetch_magic_detail
            && let Some(session) = self.session.clone()
        {
            let model_key = self.model.as_ref().map(|m| format!("{}/{}", m.provider, m.id));
            effects.push(Effect::MagicContext {
                seq,
                request: MagicContextRequest::StatusDetail { folder: self.folder.clone(), session, model_key },
            });
        }
    }

    fn handle_connected(&mut self, now: Instant, generation: u64, version: String, effects: &mut Vec<Effect>) {
        if generation < self.generation {
            return;
        }
        self.end_listing_on_disconnect();
        // A reconnect cancels old page requests. Let a parked reader retry
        // against the new cursor when synchronization completes.
        self.earlier_result += 1;
        self.earlier_failed = false;
        self.generation = generation;
        self.connected = true;
        self.session_metadata_retry_at = None;
        if !matches!(self.link, LinkState::Unsupported { .. }) {
            self.link = LinkState::Ready { version };
        }
        if self.session_missing {
            return;
        }
        self.agents_retries = 0;
        self.models_retries = 0;
        self.agents_retry_at = None;
        self.models_retry_at = None;
        self.probing_planned_session = false;
        self.planned_probe_retry_at = None;
        self.reset_child_reads();
        self.read_retries.clear();
        self.read_attempts.clear();
        self.children.reconnecting(&self.asks);
        self.asks.on_connected();
        if let Some(reader) = self.children.open.as_mut() {
            reader.poll_at = None;
            reader.conversation.loading_earlier = false;
        }
        if let Some((id, raw)) = self.actions.on_connected() {
            self.return_prompt(id, raw, effects);
        }
        self.conversation.loading_earlier = false;
        // Exits sent while the stream was down are lost; do not show those shells as running
        // until OpenCode's list says they still do.
        self.jobs.on_reconnect();
        self.jobs_check_at = None;
        self.jobs_again = false;
        self.jobs_failures = 0;
        self.jobs_unsupported = false;
        self.unsettled_again = false;
        self.in_flight_agent = None;
        self.in_flight_model = None;

        // Always fetch agents, models, and slash commands for the folder.
        self.call(effects, Request::Agents { folder: self.folder.clone() }, PendingCall::Agents { generation });
        self.call(effects, Request::Models { folder: self.folder.clone() }, PendingCall::Models { generation });
        let panel_actions = self.panels.on_connected();
        self.dispatch_panel_actions(panel_actions, effects);
        self.call(effects, Request::Commands { folder: self.folder.clone() }, PendingCall::Commands { generation });

        if let Some(session) = self.session.clone() {
            self.start_session_sync(generation, session, None, effects);
            return;
        }

        self.sync = None;
        self.outbox.on_connected(generation, false);

        // If the window supplied a planned session ID that hasn't been confirmed absent yet,
        // probe whether it already exists on the server before offering anything or creating one.
        if self.planned_session.is_some() && !self.planned_session_absent {
            self.ensure_planned_session_probe(effects);
            return;
        }

        self.loaded = true;
        let actions = self.outbox.resolve_cancelling_without_session();
        self.apply_outbox_actions(actions, effects);
        // If the user already sent a message before connecting, create the session now.
        self.maybe_create_session(now, effects);
    }

    fn ensure_planned_session_probe(&mut self, effects: &mut Vec<Effect>) {
        if self.session.is_some() || !self.connected || self.planned_session_absent || self.probing_planned_session {
            return;
        }
        let Some(session) = self.planned_session.clone() else { return };
        let generation = self.generation;
        self.probing_planned_session = true;
        self.planned_probe_retry_at = None;
        self.call(
            effects,
            Request::Session { session: session.clone() },
            PendingCall::ProbePlannedSession { generation, session },
        );
    }

    // Discard replies from the previous attempt even when Retry uses the same connection.
    fn abandon_snapshot(&mut self) {
        self.reset_child_reads();
        self.children.reconnecting(&self.asks);
        self.read_retries.clear();
        self.read_attempts.clear();
        self.sync = None;
        self.clear_metadata_notice();
        self.session_metadata_unknown = true;
        self.pending_calls.retain(|_, call| {
            !matches!(
                call,
                PendingCall::SyncSession { .. }
                    | PendingCall::SyncMessages { .. }
                    | PendingCall::SyncInbox { .. }
                    | PendingCall::SyncActive { .. }
                    | PendingCall::SyncPermissions { .. }
                    | PendingCall::SyncForms { .. }
                    | PendingCall::Children { .. }
                    | PendingCall::RefreshSession { .. }
                    | PendingCall::RefreshMessages { .. }
            )
        });
    }

    fn start_session_sync(
        &mut self,
        generation: u64,
        session: String,
        preloaded_session: Option<Value>,
        effects: &mut Vec<Effect>,
    ) {
        let perm_seq = self.asks.next_refresh_seq();
        let form_seq = self.asks.next_refresh_seq();
        let need_session_call = preloaded_session.is_none();

        // Start a synchronized snapshot cycle for this generation; events arriving meanwhile are
        // buffered and replayed over the snapshots by identity.
        self.sync = Some(SyncState::new(generation, preloaded_session, perm_seq, form_seq));
        self.session_metadata_unknown = true;
        if need_session_call {
            self.call(effects, Request::Session { session: session.clone() }, PendingCall::SyncSession { generation });
        }
        self.request_history(effects);
        let sequence = self.outbox.next_inbox_sequence();
        let sync_inbox_ticket = self.call(
            effects,
            Request::Inbox { session: session.clone() },
            PendingCall::SyncInbox { generation, sequence },
        );
        self.call(effects, Request::Active, PendingCall::SyncActive { generation });
        self.call(
            effects,
            Request::Permissions { session: session.clone() },
            PendingCall::SyncPermissions { generation, snapshot_seq: perm_seq },
        );
        self.call(
            effects,
            Request::Forms { session: session.clone() },
            PendingCall::SyncForms { generation, snapshot_seq: form_seq },
        );
        self.read_children(session, None, effects);

        // Reconcile uncertain / `Attach.unsent` / previously-in-flight prompts against the server:
        // Inbox is read FIRST (`sync_inbox_ticket`), and only IDs absent from both `SyncMessages`
        // and `SyncInbox` trigger `Request::Message { id }` in phase 2.
        self.outbox.on_connected(generation, true);
        self.outbox.mark_inbox_check_in_flight(sync_inbox_ticket);
    }

    fn handle_link(&mut self, link: LinkState, effects: &mut Vec<Effect>) {
        self.connected = matches!(link, LinkState::Ready { .. });
        if !self.connected {
            self.end_listing_on_disconnect();
            self.sync = None;
            self.session_metadata_unknown = self.session.is_some();
            self.session_metadata_retry_at = None;
            self.conversation.loading_earlier = false;
            self.gap_poll_at = None;
            self.agents_retry_at = None;
            self.models_retry_at = None;
            self.probing_planned_session = false;
            self.planned_probe_retry_at = None;
            self.scheduled_wake = None;
            self.asks.on_disconnected();
            self.outbox.on_disconnected();
            // Its answer comes from a connection that is gone. What became of the messages is
            // read again on reconnect, as for any queued message.
            self.send_now = None;
            // Whether an interrupt landed is unknown now: the snapshots on reconnect say whether
            // the turn still runs, and Stop must be usable if it does.
            if self.run == RunState::Stopping {
                self.run = RunState::Running;
            }
            self.send_now_stop = None;
            self.panels.on_disconnected();
            let disc = self.actions.on_disconnected();
            if let Some(msg) = disc.notice {
                self.notice = Some(msg);
            }
            if let Some((id, raw)) = disc.put_back {
                self.return_prompt(id, raw, effects);
            }
        }
        self.link = link;
    }

    fn handle_resync(&mut self) {
        self.visible().request_full_resync();
        self.last_status = None;
    }

    fn refresh_inbox(&mut self, session: String, effects: &mut Vec<Effect>) {
        let generation = self.generation;
        let sequence = self.outbox.next_inbox_sequence();
        let ticket = self.call(effects, Request::Inbox { session }, PendingCall::RefreshInbox { generation, sequence });
        self.outbox.mark_inbox_check_in_flight(ticket);
    }

    // The stream is server-wide. During sync keep arrival order: creation
    // and parent lookup can still make a buffered event relevant.
    fn unrelated_event(&self, event: &Value) -> bool {
        if self.sync.is_some() {
            return false;
        }
        let ty = event["type"].as_str().unwrap_or_default();
        let data = &event["data"];
        let sid = match ty {
            "form.created" => &data["form"]["sessionID"],
            ty if ty.starts_with("session.") || ty.starts_with("permission.") || ty.starts_with("form.") => {
                &data["sessionID"]
            }
            _ => return false,
        };
        let owned = |id| self.asks.is_owned_session(self.session.as_deref(), id);
        let Some(sid) = sid.as_str() else { return false };
        if owned(sid) || self.children.archived.contains_key(sid) {
            return false;
        }
        match ty {
            "session.created" => {
                !data["parentID"].as_str().is_some_and(|id| owned(id) || self.children.archived.contains_key(id))
            }
            ty if ty.starts_with("session.execution.") => !self.children.tracks(sid),
            _ => true,
        }
    }

    fn handle_event(&mut self, now: Instant, generation: u64, event: Value, effects: &mut Vec<Effect>) {
        if self.session_missing || !self.connected || generation != self.generation {
            return;
        }
        // Record the change on arrival even when the event itself has to wait for sync.
        if matches!(
            event.get("type").and_then(Value::as_str),
            Some("session.inbox.enqueued" | "session.inbox.cancelled" | "session.inbox.delivered")
        ) && let Some(data) = event.get("data")
            && self.is_main_session(data.get("sessionID").and_then(Value::as_str))
            && let Some(id) = data.get("inboxID").and_then(Value::as_str).filter(|s| !s.is_empty())
            && !event.get("id").and_then(Value::as_str).is_some_and(|id| self.seen_events.contains(id))
        {
            self.outbox.record_inbox_event(id);
        }
        if let Some(sync) = self.sync.as_mut()
            && sync.generation == generation
        {
            if sync.buffered_events.len() < MAX_BUFFERED_EVENTS {
                sync.buffered_events.push(event);
            } else {
                sync.overflowed = true;
            }
            return;
        }
        self.apply_event(now, &event, effects);
    }

    // A single snapshot reply can replay both edges of a run.
    fn start_run(&mut self) {
        if self.run != RunState::Running {
            self.turn_number += 1;
            self.deleted = false;
            self.run = RunState::Running;
        }
    }

    fn apply_event(&mut self, now: Instant, event: &Value, effects: &mut Vec<Effect>) {
        let Some(obj) = event.as_object() else { return };
        if let Some(id) = obj.get("id").and_then(Value::as_str).filter(|s| !s.is_empty())
            && !self.record_seen_event(id)
        {
            return;
        }
        let Some(ev_type) = obj.get("type").and_then(Value::as_str) else { return };
        let created_ms = obj.get("created").and_then(Value::as_i64);
        let data = obj.get("data").unwrap_or(&Value::Null);

        let sid = data["sessionID"].as_str().unwrap_or_default();
        if ev_type == "form.created" {
            self.children.request_path(data["form"]["sessionID"].as_str().unwrap_or_default());
        } else if ev_type == "session.created" {
            self.children.request_path(data["parentID"].as_str().unwrap_or_default());
        } else {
            self.children.request_path(sid);
        }
        if ev_type.starts_with("session.execution.") || self.asks.is_owned_session(self.session.as_deref(), sid) {
            self.children.event(sid, ev_type, data, created_ms.unwrap_or_default());
        }
        let root = self.is_main_session(Some(sid));
        let child = self.children.open.as_mut().filter(|r| r.id == sid);
        let selected = child.is_some();
        let stream = selected || root;
        let transcript = child.map(|r| &mut r.conversation).unwrap_or(&mut self.conversation);
        match ev_type {
            "provider.updated" | "model.updated" => {
                if self.connected {
                    let generation = self.generation;
                    self.call(
                        effects,
                        Request::Models { folder: self.folder.clone() },
                        PendingCall::Models { generation },
                    );
                }
            }
            "command.updated" => {
                if self.connected {
                    let generation = self.generation;
                    self.call(
                        effects,
                        Request::Commands { folder: self.folder.clone() },
                        PendingCall::Commands { generation },
                    );
                }
            }
            "session.created" => {
                let sid = data.get("sessionID").and_then(Value::as_str).unwrap_or("");
                if let Some(parent) = data.get("parentID").and_then(Value::as_str) {
                    let label = data
                        .get("title")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| data.get("agent").and_then(Value::as_str).filter(|s| !s.trim().is_empty()));
                    if self.asks.register_child(self.session.as_deref(), sid, parent, label) && self.connected {
                        self.children.confirm(sid, parent, data, created_ms);
                        self.panels.register_child(sid, data.get("cost").and_then(parse_cost_nanos));
                        self.refresh_child(sid.to_owned(), effects);
                    }
                } else if self.session.as_deref() == Some(sid) {
                    if let Some(proj) = data.get("projectID").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                        self.project = Some(proj.to_owned());
                    }
                    if let Some(model) = data.get("model").and_then(parse_model_ref) {
                        self.model = Some(model);
                    }
                    if let Some(agent) = data.get("agent").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                        self.agent = Some(agent.to_owned());
                    }
                }
            }
            "session.renamed" => {
                if self.is_main_session(data.get("sessionID").and_then(Value::as_str))
                    && let Some(title) = data.get("title").and_then(Value::as_str)
                {
                    self.title = Some(title.to_owned());
                }
            }
            "session.deleted" => {
                if self.is_main_session(data.get("sessionID").and_then(Value::as_str)) {
                    self.deleted = true;
                    self.run = RunState::Idle;
                    self.notice = Some("This session was deleted on the OpenCode server.".to_owned());
                }
            }
            "session.agent.selected" => {
                if self.is_main_session(data.get("sessionID").and_then(Value::as_str))
                    && let Some(agent) = data.get("agent").and_then(Value::as_str).filter(|s| !s.is_empty())
                {
                    self.agent = Some(agent.to_owned());
                }
            }
            "session.model.selected" => {
                if self.is_main_session(data.get("sessionID").and_then(Value::as_str))
                    && let Some(model) = data.get("model").and_then(parse_model_ref)
                {
                    self.model = Some(model);
                }
            }
            "session.execution.started" => {
                if self.is_main_session(data.get("sessionID").and_then(Value::as_str)) {
                    self.run_events += 1;
                    if self.run == RunState::Broken {
                        self.notice = None;
                    }
                    if self.run != RunState::Stopping {
                        self.start_run();
                    }
                    // A run takes what waits in the inbox first.
                    self.stalled = false;
                }
            }
            "session.execution.succeeded" | "session.execution.failed" | "session.execution.interrupted" => {
                if selected {
                    self.fetch_child(false, effects);
                }
                if self.is_main_session(data.get("sessionID").and_then(Value::as_str)) {
                    self.run_events += 1;
                    self.run = RunState::Idle;
                    self.gap_poll_at = None;
                    // A run cut off leaves the inbox waiting. After a failed step OpenCode goes on
                    // with what waits (checked on 2.5.1), and a finished run has taken it.
                    if ev_type == "session.execution.interrupted" {
                        self.stalled = true;
                    }
                    if self.actions.compaction.is_active() {
                        self.actions.compaction = CompactionState::Idle;
                    }
                    let outcome = match ev_type {
                        "session.execution.succeeded" => "succeeded",
                        "session.execution.interrupted" => "interrupted",
                        _ => "failed",
                    };
                    if outcome != "succeeded" {
                        let step_err = data.get("error").filter(|v| !v.is_null()).map(|e| reducer::StepError {
                            aborted: outcome == "interrupted"
                                || e.get("type").and_then(Value::as_str) == Some("aborted"),
                            message: tools::extract_error_text(e).unwrap_or_else(|| {
                                if outcome == "interrupted" {
                                    "Turn interrupted".to_owned()
                                } else {
                                    "Turn failed".to_owned()
                                }
                            }),
                        });
                        let synthetic_id = obj
                            .get("id")
                            .and_then(Value::as_str)
                            .map(|id| format!("idle_{id}"))
                            .unwrap_or_else(|| format!("idle_{outcome}"));
                        self.conversation.record_execution_end_notice(synthetic_id, outcome, step_err, created_ms);
                    }
                    // A call whose own shell (by its shell ID) has exited no longer counts as
                    // running; the history read below says how it ended.
                    for job in self.jobs.all().iter().filter(|j| !j.script && j.ended_for_good()) {
                        self.conversation.mark_shell_gone(&job.id);
                    }
                    if self.conversation.has_unsettled_tools(None) {
                        self.refresh_unsettled_tools(effects);
                    }
                    // A shell can run on after the turn; OpenCode's list says which still do.
                    if self.jobs.running().next().is_some() {
                        self.read_jobs(effects);
                    }
                    // If a resent already-delivered prompt stayed Queued during a no-op run
                    // (contract §9), reconcile Inbox + Messages now.
                    if self.outbox.has_queued()
                        && self.connected
                        && let Some(session) = self.session.clone()
                    {
                        let generation = self.generation;
                        let snapshot_seq = self.conversation.mutation_seq();
                        self.refresh_inbox(session.clone(), effects);
                        self.call(
                            effects,
                            Request::Messages { session, cursor: None },
                            PendingCall::RefreshMessages { generation, snapshot_seq },
                        );
                    }
                    self.maybe_continue_pending_revert(effects);
                }
            }
            "session.retry.scheduled" => {
                if self.is_main_session(data.get("sessionID").and_then(Value::as_str)) {
                    let attempt = data.get("attempt").and_then(Value::as_u64);
                    let msg = data.get("error").and_then(tools::extract_error_text);
                    self.notice = Some(match (attempt, msg) {
                        (Some(n), Some(m)) => format!("Retrying after error (attempt {n}): {m}"),
                        (Some(n), None) => format!("Retrying after provider error (attempt {n})."),
                        (None, Some(m)) => format!("Retrying after error: {m}"),
                        (None, None) => "Retrying after provider error.".to_owned(),
                    });
                    if self.run != RunState::Stopping {
                        self.start_run();
                    }
                }
            }
            "session.compaction.started" => {
                if self.is_main_session(data.get("sessionID").and_then(Value::as_str)) {
                    self.actions.on_compaction_started(data);
                    if self.run != RunState::Stopping {
                        self.start_run();
                    }
                }
            }
            "session.compaction.delta" => {
                if self.is_main_session(data.get("sessionID").and_then(Value::as_str)) {
                    self.actions.on_compaction_delta(data);
                }
            }
            "session.compacted" | "session.compaction.completed" | "session.compaction.ended" => {
                if self.is_main_session(data.get("sessionID").and_then(Value::as_str)) {
                    let summary = self.actions.on_compaction_ended(data);
                    let id = obj
                        .get("id")
                        .and_then(Value::as_str)
                        .map(|s| format!("compact_{s}"))
                        .unwrap_or_else(|| "compact_notice".to_owned());
                    self.conversation.append_compaction_notice(id, summary, created_ms);
                    if self.connected
                        && let Some(session) = self.session.clone()
                    {
                        let generation = self.generation;
                        let snapshot_seq = self.conversation.mutation_seq();
                        self.call(
                            effects,
                            Request::Messages { session: session.clone(), cursor: None },
                            PendingCall::RefreshMessages { generation, snapshot_seq },
                        );
                        if self.actions.revert.is_some() {
                            self.refresh_session(effects);
                            self.refresh_inbox(session, effects);
                        }
                    }
                }
            }
            "session.compaction.failed" => {
                if self.is_main_session(data.get("sessionID").and_then(Value::as_str)) {
                    let err = data.get("error").and_then(tools::extract_error_text);
                    self.notice = Some(self.actions.on_compaction_failed(err));
                }
            }
            "session.revert.staged" => {
                if self.is_main_session(data.get("sessionID").and_then(Value::as_str)) {
                    if let Some(rev) = data.get("revert").and_then(parse_revert) {
                        let mid = rev.message_id.clone();
                        self.set_revert(Some(rev));
                        if let Some(text) = self.actions.take_put_back_for(&mid) {
                            self.return_prompt(new_message_id(), text, effects);
                        }
                    } else {
                        self.session_metadata_unknown = true;
                        self.revert_revision += 1;
                        self.refresh_session(effects);
                    }
                }
            }
            "session.revert.cleared" | "session.revert.committed" => {
                if self.is_main_session(data.get("sessionID").and_then(Value::as_str)) {
                    self.set_revert(None);
                    self.actions.clear_put_back();
                    self.refresh_after_revert_change(effects, false);
                    self.dispatch_pending_sends(now, effects);
                }
            }
            "session.inbox.enqueued" => {
                if self.is_main_session(data.get("sessionID").and_then(Value::as_str))
                    && let Some(inbox_id) = data.get("inboxID").and_then(Value::as_str).filter(|s| !s.is_empty())
                {
                    let item = data.get("item").unwrap_or(&Value::Null);
                    let already = self.conversation.has_message(inbox_id);
                    let actions = self.outbox.on_inbox_enqueued(inbox_id, item, already);
                    self.apply_outbox_actions(actions, effects);
                    self.dispatch_pending_sends(now, effects);
                }
            }
            "session.inbox.delivered" => {
                if self.is_main_session(data.get("sessionID").and_then(Value::as_str))
                    && let Some(inbox_id) = data.get("inboxID").and_then(Value::as_str).filter(|s| !s.is_empty())
                {
                    let (user_text, synth_item, actions) = self.outbox.on_inbox_delivered(inbox_id);
                    self.apply_outbox_actions(actions, effects);
                    if let Some(text) = user_text {
                        self.conversation.upsert_user_message(inbox_id.to_owned(), text, created_ms);
                    } else if let Some(synth) = synth_item {
                        self.conversation.upsert_synthetic_message(inbox_id.to_owned(), &synth, created_ms);
                    } else if !self.conversation.has_message(inbox_id)
                        && !self.actions.is_compaction_inbox_id(inbox_id)
                        && self.connected
                        && let Some(session) = self.session.clone()
                    {
                        // Delivered an ID whose enqueue we never saw: fetch that message directly.
                        let generation = self.generation;
                        let snapshot_seq = self.conversation.mutation_seq();
                        self.call(
                            effects,
                            Request::Message { session, id: inbox_id.to_owned() },
                            PendingCall::FetchMessage {
                                generation,
                                id: inbox_id.to_owned(),
                                for_outbox_check: false,
                                snapshot_seq,
                            },
                        );
                    }
                    self.dispatch_pending_sends(now, effects);
                }
            }
            "session.inbox.cancelled" => {
                if self.is_main_session(data.get("sessionID").and_then(Value::as_str))
                    && let Some(inbox_id) = data.get("inboxID").and_then(Value::as_str).filter(|s| !s.is_empty())
                {
                    let actions = self.outbox.on_inbox_cancelled(inbox_id);
                    self.apply_outbox_actions(actions, effects);
                    self.dispatch_pending_sends(now, effects);
                }
            }
            "session.step.started" => {
                if stream
                    && let Some(mid) = data.get("assistantMessageID").and_then(Value::as_str).filter(|s| !s.is_empty())
                {
                    let started_ms = data.get("started").and_then(Value::as_i64).or(created_ms);
                    let step_model = data.get("model").and_then(parse_model_ref);
                    transcript.on_step_started(mid, step_model.clone(), started_ms);
                    if !selected {
                        if let Some(agent) = data.get("agent").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                            self.agent = Some(agent.to_owned());
                        }

                        if let Some(model) = step_model {
                            self.model = Some(model);
                        }
                        if self.run == RunState::Idle || self.run == RunState::Broken {
                            self.start_run();
                            self.notice = None;
                        }
                    }
                }
            }
            "session.step.ended" => {
                if stream
                    && let Some(mid) = data.get("assistantMessageID").and_then(Value::as_str).filter(|s| !s.is_empty())
                {
                    let tokens = data.get("tokens").and_then(parse_token_breakdown);
                    let cost = data.get("cost").and_then(parse_cost_nanos);
                    transcript.on_step_ended(mid, tokens, cost);
                    if !selected && self.conversation.has_unsettled_tools(Some(mid)) {
                        self.refresh_unsettled_tools(effects);
                    }
                }
            }
            "session.step.failed" => {
                if stream
                    && let Some(mid) = data.get("assistantMessageID").and_then(Value::as_str).filter(|s| !s.is_empty())
                {
                    transcript.on_step_failed(mid, data.get("error").unwrap_or(&Value::Null));
                }
            }
            "session.text.started" | "session.reasoning.started" => {
                if stream
                    && let Some(mid) = data.get("assistantMessageID").and_then(Value::as_str).filter(|s| !s.is_empty())
                {
                    let ordinal = data.get("ordinal").and_then(Value::as_u64).unwrap_or(0) as usize;
                    let is_reasoning = ev_type == "session.reasoning.started";
                    transcript.on_text_started(mid, ordinal, is_reasoning, self.generation, created_ms);
                }
            }
            "session.text.delta" | "session.reasoning.delta" => {
                if stream
                    && let Some(mid) = data.get("assistantMessageID").and_then(Value::as_str).filter(|s| !s.is_empty())
                    && let Some(delta) = data.get("delta").and_then(Value::as_str)
                {
                    let ordinal = data.get("ordinal").and_then(Value::as_u64).unwrap_or(0) as usize;
                    let is_reasoning = ev_type == "session.reasoning.delta";
                    let gapped =
                        transcript.on_text_delta(mid, ordinal, is_reasoning, delta, self.generation, created_ms);
                    if gapped && let Some(reader) = self.children.open.as_mut().filter(|_| selected) {
                        reader.poll_at.get_or_insert(now + GAP_POLL_INTERVAL);
                    } else if gapped {
                        self.ensure_gap_poll_scheduled(now);
                    }
                }
            }
            "session.text.ended" | "session.reasoning.ended" => {
                if stream
                    && let Some(mid) = data.get("assistantMessageID").and_then(Value::as_str).filter(|s| !s.is_empty())
                    && let Some(text) = data.get("text").and_then(Value::as_str)
                {
                    let ordinal = data.get("ordinal").and_then(Value::as_u64).unwrap_or(0) as usize;
                    let is_reasoning = ev_type == "session.reasoning.ended";
                    transcript.on_text_ended(mid, ordinal, is_reasoning, text, created_ms);
                    if transcript.open_gapped_assistant_ids().is_empty() {
                        if let Some(reader) = self.children.open.as_mut().filter(|_| selected) {
                            reader.poll_at = None;
                        } else {
                            self.gap_poll_at = None;
                        }
                    }
                }
            }
            "session.tool.input.started" => {
                if stream
                    && let Some(mid) = data.get("assistantMessageID").and_then(Value::as_str).filter(|s| !s.is_empty())
                    && let Some(call_id) = data.get("id").and_then(Value::as_str).filter(|s| !s.is_empty())
                {
                    let name = data.get("name").and_then(Value::as_str).unwrap_or("tool");
                    transcript.on_tool_input_started(mid, call_id, name, created_ms);
                }
            }
            "session.tool.input.delta" => {
                if stream
                    && let Some(mid) = data.get("assistantMessageID").and_then(Value::as_str).filter(|s| !s.is_empty())
                    && let Some(call_id) = data.get("id").and_then(Value::as_str).filter(|s| !s.is_empty())
                    && let Some(delta) = data.get("delta").and_then(Value::as_str)
                {
                    transcript.on_tool_input_delta(mid, call_id, delta);
                }
            }
            "session.tool.input.ended" => {
                if stream
                    && let Some(mid) = data.get("assistantMessageID").and_then(Value::as_str).filter(|s| !s.is_empty())
                    && let Some(call_id) = data.get("id").and_then(Value::as_str).filter(|s| !s.is_empty())
                    && let Some(text) = data.get("text").and_then(Value::as_str)
                {
                    transcript.on_tool_input_ended(mid, call_id, text);
                }
            }
            "session.tool.called" => {
                if stream
                    && let Some(mid) = data.get("assistantMessageID").and_then(Value::as_str).filter(|s| !s.is_empty())
                    && let Some(call_id) = data.get("id").and_then(Value::as_str).filter(|s| !s.is_empty())
                {
                    transcript.on_tool_called(mid, call_id, data.get("input"), created_ms);
                }
            }
            "session.tool.progress" => {
                if stream
                    && let Some(mid) = data.get("assistantMessageID").and_then(Value::as_str).filter(|s| !s.is_empty())
                    && let Some(call_id) = data.get("id").and_then(Value::as_str).filter(|s| !s.is_empty())
                {
                    transcript.on_tool_progress(mid, call_id, data.get("metadata"), created_ms);
                }
            }
            "session.tool.success" => {
                if stream
                    && let Some(mid) = data.get("assistantMessageID").and_then(Value::as_str).filter(|s| !s.is_empty())
                    && let Some(call_id) = data.get("id").and_then(Value::as_str).filter(|s| !s.is_empty())
                {
                    transcript.on_tool_success(mid, call_id, data.get("content"), data.get("metadata"), created_ms);
                }
            }
            "session.tool.failed" => {
                if stream
                    && let Some(mid) = data.get("assistantMessageID").and_then(Value::as_str).filter(|s| !s.is_empty())
                    && let Some(call_id) = data.get("id").and_then(Value::as_str).filter(|s| !s.is_empty())
                {
                    transcript.on_tool_failed(
                        mid,
                        call_id,
                        data.get("error"),
                        data.get("content"),
                        data.get("metadata"),
                        created_ms,
                    );
                }
            }
            "permission.asked" => {
                self.asks.upsert_permission_value(self.session.as_deref(), data);
            }
            "form.created" => {
                let form = data.get("form").unwrap_or(data);
                self.asks.upsert_form_value(self.session.as_deref(), form);
            }
            "permission.replied"
            | "permission.rejected"
            | "permission.cancelled"
            | "permission.expired"
            | "form.replied"
            | "form.rejected"
            | "form.cancelled"
            | "form.expired" => {
                let sid = data.get("sessionID").and_then(Value::as_str).unwrap_or("");
                let (kind, id) = if ev_type.starts_with("permission.") {
                    (AskKind::Permission, data.get("requestID").or_else(|| data.get("id")))
                } else {
                    (AskKind::Form, data.get("id"))
                };
                let outcome = match ev_type {
                    // Granting permission cannot confirm a previously typed rejection reason.
                    "permission.replied" if matches!(data["reply"].as_str(), Some("once" | "always")) => {
                        RequestOutcome::Closed
                    }
                    "form.replied" | "permission.replied" => RequestOutcome::Answered,
                    "form.rejected" | "permission.rejected" => RequestOutcome::Rejected,
                    "form.expired" | "permission.expired" => RequestOutcome::Expired,
                    _ => RequestOutcome::Cancelled,
                };
                if let Some(id) = id.and_then(Value::as_str).filter(|id| !id.is_empty())
                    && !sid.is_empty()
                    && self.asks.is_owned_session(self.session.as_deref(), sid)
                {
                    self.asks.mark_settled(kind, sid, id, outcome);
                }
            }
            "shell.created" | "shell.exited" | "shell.deleted" | "experimental.job.updated" => {
                let main = self.session.clone();
                self.jobs.on_event(ev_type, data, created_ms, |sid| main.as_deref() == Some(sid));
            }
            // A Code Mode call names the run (the script's job) it started.
            "session.tool.durable" => {
                if self.is_main_session(data.get("sessionID").and_then(Value::as_str))
                    && let (Some(call), Some(run)) =
                        (data.get("id").and_then(Value::as_str), data["data"]["runID"].as_str())
                {
                    self.jobs.link_run(run, call);
                }
            }
            // Unknown or non-conversation events (instructions, tool.durable,
            // step.first-token, step.streamed, etc.) are safely ignored by the conversation
            // reducer.
            _ => {}
        }
        if matches!(ev_type, "session.tool.success" | "session.tool.failed" | "session.tool.durable")
            || ev_type.starts_with("shell.")
            || ev_type == "experimental.job.updated"
        {
            self.reconcile_jobs(now, effects);
        }
        self.panels.on_event(now, ev_type, event, self.session.as_deref(), &self.conversation, self.model.as_ref());
    }

    fn handle_reply(
        &mut self,
        now: Instant,
        ticket: u64,
        result: Result<Value, RequestError>,
        effects: &mut Vec<Effect>,
    ) {
        let Some(call) = self.pending_calls.remove(&ticket) else { return };
        self.child_reads.review_history |= call.child_read().is_some();
        let attempt = self.read_attempts.remove(&ticket).unwrap_or_default();
        // A failed root ask list stays unconfirmed without holding up history.
        // Only retry these initial lists if the request never left the queue.
        let initial_asks = matches!(call, PendingCall::SyncPermissions { .. } | PendingCall::SyncForms { .. });
        // Preserve the original cursor and ask sequence. A delayed read must never
        // outrank a newer refresh, even if the local queue stays full for seconds.
        if let Err(error) = &result
            && self.connected
            && !self.session_missing
            && (matches!(error, RequestError::NotSent) || (attempt + 1 < HISTORY_ATTEMPTS && !initial_asks))
            // The MCP list has no later refresh of its own: retry a failed transport, show a refusal.
            && (!matches!(call, PendingCall::Mcp { .. }) || matches!(error, RequestError::NotSent | RequestError::Lost))
            // Only retry an ancestry GET if it never left the local queue.
            && (!matches!(call, PendingCall::RecheckChild { .. }) ||
                (matches!(error, RequestError::NotSent) && attempt + 1 < HISTORY_ATTEMPTS))
            && self.can_read_child(&call)
            && let Some(request) = call.retry_read(self.generation, self.session.as_deref(), &self.folder)
        {
            let delay = self.read_retry_unit * (1 << attempt.min(3));
            self.read_retries.retain(|(_, _, r, _)| *r != request);
            self.read_retries.push((now + delay, attempt + 1, request, call));
            return;
        }
        // A planned ID is a creation probe. Only an established session can be gone.
        if let PendingCall::SyncSession { generation }
        | PendingCall::SyncMessages { generation }
        | PendingCall::RefreshSession { generation, .. }
        | PendingCall::RefreshMessages { generation, .. } = &call
            && *generation == self.generation
            && self.connected
            && self.session.is_some()
            && matches!(result, Err(RequestError::Refused { status: 404, .. }))
        {
            self.abandon_snapshot();
            self.session_missing = true;
            self.loaded = false;
            self.scheduled_wake = None;
            effects.push(Effect::CancelWake);
            return;
        }
        // A list or a previous connection can be stale. Until the current snapshot
        // proves ownership, no buffered content or pending write may become live.
        if let PendingCall::ProbePlannedSession { generation, .. }
        | PendingCall::SyncSession { generation }
        | PendingCall::RefreshSession { generation, .. } = &call
            && *generation == self.generation
            && self.connected
            && let Ok(body) = &result
            && let Some(id) = self.session.as_deref().or(self.planned_session.as_deref())
            && session_revert(body, id).is_ok()
        {
            if !listing::in_folder(body.get("data").unwrap_or(body), &self.folder, self.project.as_deref()) {
                self.wrong_location = true;
                self.session_metadata_unknown = true;
                self.session_metadata_retry_at = None;
                self.notice = Some(listing::WRONG_LOCATION.into());
                return;
            }
            self.wrong_location = false;
            if self.notice.as_deref() == Some(listing::WRONG_LOCATION) {
                self.notice = None;
            }
        }
        match call {
            PendingCall::CheckSession { request, session } => self.session_checked(request, session, result),
            PendingCall::Sessions { request } => self.session_page(request, result, effects),
            PendingCall::CreateSession { id } => {
                self.handle_create_session_reply(now, id, ticket, result, effects);
            }
            PendingCall::ProbePlannedSession { generation, session } => {
                if generation != self.generation {
                    return;
                }
                self.probing_planned_session = false;
                if self.session.is_some() {
                    return;
                }
                match result {
                    Ok(body) if session_revert(&body, &session).is_ok() => {
                        self.clear_metadata_notice();
                        self.planned_probe_retry_at = None;
                        self.session = Some(session.clone());
                        self.loaded = false;
                        self.planned_session = None;
                        self.planned_session_absent = false;
                        self.apply_session_info(&body);
                        self.outbox.session_ready();
                        self.start_session_sync(generation, session, Some(body), effects);
                    }
                    Err(RequestError::Refused { status: 404, .. }) => {
                        self.clear_metadata_notice();
                        self.planned_probe_retry_at = None;
                        self.planned_session_absent = true;
                        self.loaded = true;
                        let actions = self.outbox.on_planned_session_absent();
                        self.apply_outbox_actions(actions, effects);
                        self.maybe_create_session(now, effects);
                    }
                    _ => {
                        if self.connected {
                            self.notice = Some(SESSION_METADATA_RETRY.to_owned());
                            self.planned_probe_retry_at = Some(now + SESSION_METADATA_RETRY_DELAY);
                        }
                    }
                }
            }
            PendingCall::SyncSession { generation } => {
                if generation != self.generation {
                    return;
                }
                if let Some(sync) = self.sync.as_mut()
                    && sync.generation == generation
                {
                    if let Ok(body) = result
                        && self.session.as_deref().is_some_and(|id| session_revert(&body, id).is_ok())
                    {
                        sync.pending_session = false;
                        sync.session_body = Some(body);
                        self.clear_metadata_notice();
                        self.maybe_finish_sync(now, effects);
                    } else {
                        self.retry_session_metadata(now);
                    }
                }
            }
            PendingCall::SyncMessages { generation } => {
                if generation != self.generation {
                    return;
                }
                if let Some(sync) = self.sync.as_mut()
                    && sync.generation == generation
                {
                    match result {
                        Ok(body) if reducer::valid_history(&body) => {
                            sync.messages_body = Some(body);
                            self.maybe_finish_sync(now, effects);
                        }
                        failure => {
                            sync.history_failures += 1;
                            // NotSent includes queue saturation. Keep retrying automatically
                            // even when the user can already choose Retry.
                            if sync.history_failures < HISTORY_ATTEMPTS || matches!(failure, Err(RequestError::NotSent))
                            {
                                let delay = self.read_retry_unit * (1 << (sync.history_failures - 1));
                                sync.history_retry_at = Some(now + delay);
                            }
                        }
                    }
                }
            }
            PendingCall::SyncInbox { generation, sequence } => {
                let items = result.ok().and_then(inbox_items);
                if generation != self.generation {
                    return;
                }
                if let Some(sync) = self.sync.as_mut()
                    && sync.generation == generation
                {
                    sync.pending_inbox = false;
                    match items {
                        Some(items) => sync.inbox_snapshot = Some((sequence, ticket, items)),
                        None => {
                            let actions = self.outbox.on_inbox_check_failed(ticket);
                            self.apply_outbox_actions(actions, effects);
                        }
                    }
                    self.maybe_finish_sync(now, effects);
                }
            }
            PendingCall::SyncActive { generation } => {
                if generation != self.generation {
                    return;
                }
                if let Some(sync) = self.sync.as_mut()
                    && sync.generation == generation
                {
                    sync.pending_active = false;
                    if let Ok(body) = result {
                        sync.active_body = Some(body);
                    }
                    self.maybe_finish_sync(now, effects);
                }
            }
            PendingCall::SyncPermissions { generation, snapshot_seq } => {
                if generation != self.generation {
                    return;
                }
                if let Some(sync) = self.sync.as_mut()
                    && sync.generation == generation
                {
                    sync.pending_permissions = false;
                    sync.permissions_snapshot_seq = snapshot_seq;
                    if let Ok(body) = result {
                        sync.permissions_body = Some(body);
                    }
                    self.maybe_finish_sync(now, effects);
                }
            }
            PendingCall::SyncForms { generation, snapshot_seq } => {
                if generation != self.generation {
                    return;
                }
                if let Some(sync) = self.sync.as_mut()
                    && sync.generation == generation
                {
                    sync.pending_forms = false;
                    sync.forms_snapshot_seq = snapshot_seq;
                    if let Ok(body) = result {
                        sync.forms_body = Some(body);
                    }
                    self.maybe_finish_sync(now, effects);
                }
            }
            PendingCall::RefreshSession { generation, revert_revision } => {
                if generation != self.generation || !self.connected || self.sync.is_some() {
                    return;
                }
                if revert_revision != self.revert_revision {
                    if self.session_metadata_unknown {
                        self.refresh_session(effects);
                    }
                    return;
                }
                if let (Ok(body), Some(id)) = (result, self.session.as_deref())
                    && session_revert(&body, id).is_ok()
                {
                    self.apply_session_info(&body);
                    self.session_metadata_unknown = false;
                    self.clear_metadata_notice();
                    self.dispatch_pending_selections(effects);
                    self.dispatch_pending_sends(now, effects);
                    self.dispatch_pending_actions(effects);
                } else if self.session_metadata_unknown {
                    self.retry_session_metadata(now);
                }
            }
            PendingCall::RefreshMessages { generation, snapshot_seq } => {
                if generation != self.generation {
                    return;
                }
                if let Ok(body) = result {
                    self.children.history(self.session.as_deref().unwrap_or_default(), &body);
                    self.conversation.apply_newest_snapshot(&body, generation, Some(snapshot_seq));
                    self.panels.recompute_from_conversation(&self.conversation, self.model.as_ref());
                    let actions = self.outbox.mark_delivered_ids(&self.conversation.message_ids());
                    self.apply_outbox_actions(actions, effects);
                    self.reconcile_jobs(now, effects);
                }
                // An end this read may predate: read once more, now that it is done.
                if std::mem::take(&mut self.unsettled_again) && self.conversation.has_unsettled_tools(None) {
                    self.refresh_unsettled_tools(effects);
                }
            }
            PendingCall::Jobs { generation, mark } => {
                if generation != self.generation {
                    return;
                }
                self.jobs_check_at = None;
                match result {
                    Ok(body) => {
                        let main = self.session.clone();
                        self.jobs.apply_list(&body, mark, |sid| main.as_deref() == Some(sid));
                        self.jobs_failures = 0;
                    }
                    // This server has no list: a background job can no longer be known to run.
                    Err(RequestError::Refused { status: 404 | 405, .. }) => self.jobs_unsupported = true,
                    // A passing failure: keep the jobs as they are and ask again, backing off.
                    Err(_) => {
                        self.jobs_failures = self.jobs_failures.saturating_add(1);
                        let doublings = self.jobs_failures.saturating_sub(1).min(5);
                        let delay = JOB_RETRY_DELAY.saturating_mul(1 << doublings);
                        self.jobs_check_at = Some(now + delay.min(JOB_CHECK_INTERVAL));
                    }
                }
                if std::mem::take(&mut self.jobs_again) {
                    self.read_jobs(effects);
                }
                self.reconcile_jobs(now, effects);
            }
            PendingCall::RefreshInbox { generation, sequence } => {
                if generation == self.generation {
                    match result.ok().and_then(inbox_items) {
                        Some(items) => {
                            let ids = self.conversation.message_ids();
                            let actions = self.outbox.apply_inbox_snapshot(&items, &ids, sequence, ticket);
                            self.apply_outbox_actions(actions, effects);
                            self.dispatch_pending_sends(now, effects);
                        }
                        None => {
                            let actions = self.outbox.on_inbox_check_failed(ticket);
                            self.apply_outbox_actions(actions, effects);
                        }
                    }
                }
            }
            PendingCall::RefreshActive { generation, run_events } => {
                if generation == self.generation
                    && let Ok(body) = result
                {
                    // A run that started or ended after the read went out is newer than it.
                    let current = run_events == self.run_events;
                    self.apply_active_snapshot(&body, current, effects);
                }
            }
            PendingCall::EarlierMessages { generation } => {
                self.conversation.loading_earlier = false;
                if generation != self.generation {
                    return;
                }
                self.earlier_result += 1;
                self.earlier_failed = result.is_err();
                match result {
                    Ok(body) => {
                        self.children.history(self.session.as_deref().unwrap_or_default(), &body);
                        self.conversation.apply_earlier_page(&body, generation);
                        self.panels.recompute_from_conversation(&self.conversation, self.model.as_ref());
                        let actions = self.outbox.mark_delivered_ids(&self.conversation.message_ids());
                        self.apply_outbox_actions(actions, effects);
                        self.reconcile_jobs(now, effects);
                    }
                    Err(RequestError::Refused { status, tag, message }) => {
                        self.notice = Some(format_refusal(status, &tag, &message));
                    }
                    Err(_) => {}
                }
            }
            PendingCall::FetchMessage { generation, id, for_outbox_check, snapshot_seq } => {
                if generation != self.generation {
                    return;
                }
                match result {
                    Ok(body) => {
                        if let Some(mid) = self.conversation.apply_single_message(&body, generation, snapshot_seq) {
                            self.reconcile_jobs(now, effects);
                            self.panels.recompute_from_conversation(&self.conversation, self.model.as_ref());
                            let mut set = HashSet::new();
                            set.insert(mid);
                            let actions = self.outbox.mark_delivered_ids(&set);
                            self.apply_outbox_actions(actions, effects);
                            self.dispatch_pending_sends(now, effects);
                        } else if for_outbox_check {
                            let actions = self.outbox.on_message_check_failed(&id, ticket);
                            self.apply_outbox_actions(actions, effects);
                        }
                        if !self.conversation.open_gapped_assistant_ids().is_empty() && self.run == RunState::Running {
                            self.ensure_gap_poll_scheduled(now);
                        } else {
                            self.gap_poll_at = None;
                        }
                    }
                    Err(RequestError::Refused { status: 404, .. }) if for_outbox_check => {
                        let actions = self.outbox.on_message_absent(&id, ticket);
                        self.apply_outbox_actions(actions, effects);
                        // Neither in the inbox nor the history: it never reached OpenCode, so it
                        // started no run either.
                        self.wake_failed(&Err(RequestError::NotSent));
                        self.dispatch_pending_sends(now, effects);
                    }
                    Err(_) if for_outbox_check => {
                        let actions = self.outbox.on_message_check_failed(&id, ticket);
                        self.apply_outbox_actions(actions, effects);
                    }
                    Err(_) => {}
                }
            }

            PendingCall::ChildHistory { generation, id, earlier, seq } => {
                if generation != self.generation {
                    return;
                }
                let Some(reader) = self.children.open.as_mut().filter(|r| r.id == id) else { return };
                reader.conversation.loading_earlier = false;
                reader.loaded = true;
                if let Ok(ref body) = result
                    && reducer::valid_history(body)
                {
                    reader.error = false;
                    if earlier {
                        reader.conversation.apply_earlier_page(body, generation)
                    } else {
                        reader.conversation.apply_newest_snapshot(body, generation, Some(seq));
                        reader.poll_at = (!reader.conversation.open_gapped_assistant_ids().is_empty()
                            && self.children.rows.iter().any(|c| c.id == id && c.state.active()))
                        .then_some(now + GAP_POLL_INTERVAL);
                    }
                    self.children.history(&id, body);
                } else {
                    reader.error = true;
                    if !earlier && matches!(result, Err(RequestError::NotSent)) {
                        reader.poll_at = Some(now + GAP_POLL_INTERVAL);
                    }
                }
            }
            PendingCall::RecheckChild { generation, session } => {
                if generation == self.generation {
                    self.finish_ancestry_lookup(session, result.as_ref().ok(), effects);
                }
            }
            PendingCall::Children { generation, parent, cursor } => {
                if generation != self.generation {
                    return;
                }
                if let Ok(body) = result
                    && self.asks.is_owned_session(self.session.as_deref(), &parent)
                {
                    let child_ids = self.asks.apply_children_snapshot(self.session.as_deref(), &parent, &body);
                    let panel_actions = self.panels.apply_children_page(&parent, &body);
                    let mut refresh = self.children.read_page(&parent, cursor.is_none(), &body, &child_ids);
                    if self.is_main_session(Some(&parent)) && panel_actions.fetch_children.is_empty() {
                        refresh.extend(self.children.unfinished(&self.asks));
                    }
                    self.dispatch_panel_actions(panel_actions, effects);
                    for id in refresh {
                        self.refresh_child(id, effects);
                    }
                }
            }
            PendingCall::RefreshPermissions { generation, session, snapshot_seq } => {
                if generation == self.generation
                    && let Ok(body) = result
                {
                    self.asks.apply_permissions_snapshot(self.session.as_deref(), &session, &body, snapshot_seq);
                }
            }
            PendingCall::RefreshForms { generation, session, snapshot_seq } => {
                if generation == self.generation
                    && let Ok(body) = result
                {
                    self.asks.apply_forms_snapshot(self.session.as_deref(), &session, &body, snapshot_seq);
                }
            }
            PendingCall::Agents { generation } => {
                if generation != self.generation {
                    return;
                }
                if let Ok(body) = result {
                    let parsed = parse_agents(&body);
                    if parsed.is_empty() && self.agents_retries < MAX_CATALOG_RETRIES {
                        let delay = catalog_retry_delay(self.agents_retries);
                        self.agents_retries += 1;
                        self.agents_retry_at = Some(now + delay);
                    } else {
                        self.agents = parsed;
                        self.agents_retry_at = None;
                    }
                }
            }
            PendingCall::Models { generation } => {
                if generation != self.generation {
                    return;
                }
                if let Ok(body) = result {
                    self.panels.apply_models_body(&body, &self.conversation, self.model.as_ref());
                    let parsed = parse_models(&body);
                    if parsed.is_empty() && self.models_retries < MAX_CATALOG_RETRIES {
                        let delay = catalog_retry_delay(self.models_retries);
                        self.models_retries += 1;
                        self.models_retry_at = Some(now + delay);
                    } else {
                        self.models = parsed;
                        self.models_retry_at = None;
                    }
                }
            }
            PendingCall::Commands { generation } => {
                if generation != self.generation {
                    return;
                }
                if let Ok(body) = result {
                    let parsed = parse_commands(&body);
                    if parsed.is_empty() && self.actions.commands_retries < MAX_COMMAND_CATALOG_RETRIES {
                        let delay = catalog_retry_delay(self.actions.commands_retries);
                        self.actions.commands_retries += 1;
                        self.actions.commands_retry_at = Some(now + delay);
                    } else {
                        self.actions.commands = parsed;
                        self.actions.commands_retry_at = None;
                    }
                }
            }
            PendingCall::Prompt { id } => {
                let already = self.conversation.has_message(&id);
                let was_commit_revert = self.outbox.is_commit_revert(&id);
                let actions = self.outbox.on_prompt_reply(&id, ticket, result.as_ref(), already, self.connected, now);
                self.apply_outbox_actions(actions, effects);
                self.note_revert_write_block(&result, effects);
                self.wake_failed(&result);
                if was_commit_revert {
                    match &result {
                        Ok(_) if self.actions.revert.is_some() => {
                            self.refresh_after_revert_change(effects, true);
                        }
                        Err(RequestError::Lost | RequestError::Unreadable(_)) => {
                            self.resync_after_ambiguous_action(effects);
                        }
                        _ => {}
                    }
                }
                self.dispatch_pending_sends(now, effects);
            }
            PendingCall::CancelInbox { id } => {
                let already = self.conversation.has_message(&id);
                let actions = self.outbox.on_cancel_reply(&id, ticket, result.as_ref(), already, self.connected);
                self.apply_outbox_actions(actions, effects);
            }
            PendingCall::Interrupt => self.interrupt_answered(&result, effects),
            PendingCall::SendNow => {
                // Dropped before dispatch (`validate_dispatch`): say why, as things stand now.
                let why = match &result {
                    Err(RequestError::NotSent) if self.send_now.as_ref().is_some_and(|s| s.ticket() == ticket) => {
                        self.send_now_unsafe().err().flatten()
                    }
                    _ => None,
                };
                // Any answer but "interrupted" leaves the turn as it was, or unknown: Stop must be
                // usable while it runs, even if the Send now itself is gone meanwhile.
                if self.send_now_stop == Some(ticket) {
                    self.send_now_stop = None;
                    // Only an explicit `interrupted: true` confirms it.
                    let interrupted =
                        matches!(&result, Ok(body) if body.get("interrupted").and_then(Value::as_bool) == Some(true));
                    if !interrupted && self.run == RunState::Stopping {
                        self.run = RunState::Running;
                    }
                }
                // Only the answer to the Send now on its way settles it.
                if let Some(send_now) = self.send_now.as_mut().filter(|s| s.ticket() == ticket) {
                    match &result {
                        Ok(_) => send_now.answered(now, false),
                        Err(RequestError::Lost | RequestError::Unreadable(_)) => send_now.answered(now, true),
                        Err(RequestError::NotSent | RequestError::Refused { .. }) => {
                            // Nothing happened on the server: the turn goes on, the messages wait.
                            self.send_now = None;
                            self.wake_failed(&result);
                            if let Some(why) = why {
                                self.notice = Some(why.to_owned());
                            } else if matches!(result, Err(RequestError::NotSent)) {
                                self.notice = Some(send_now::NOT_SENT.to_owned());
                            }
                        }
                    }
                }
                // Even a settled one's answer says whether the run state needs reading again.
                self.interrupt_answered(&result, effects);
            }
            PendingCall::SetAgent { agent } => {
                self.in_flight_agent = None;
                match result {
                    Ok(_) => {
                        if self.queued_agent.is_some() {
                            self.dispatch_pending_selections(effects);
                        } else if self.agent.as_deref() != Some(agent.as_str()) && self.connected {
                            self.refresh_session(effects);
                        }
                    }
                    Err(RequestError::Refused { status, tag, message }) => {
                        self.notice = Some(format_refusal(status, &tag, &message));
                        self.dispatch_pending_selections(effects);
                    }
                    Err(_) => {
                        self.notice = Some("Could not change agent on the OpenCode server.".to_owned());
                    }
                }
            }
            PendingCall::SetModel { model } => {
                self.in_flight_model = None;
                match result {
                    Ok(_) => {
                        if self.queued_model.is_some() {
                            self.dispatch_pending_selections(effects);
                        } else if self.model.as_ref() != Some(&model) && self.connected {
                            self.refresh_session(effects);
                        }
                    }
                    Err(RequestError::Refused { status, tag, message }) => {
                        self.notice = Some(format_refusal(status, &tag, &message));
                        self.dispatch_pending_selections(effects);
                    }
                    Err(_) => {
                        self.notice = Some("Could not change model on the OpenCode server.".to_owned());
                    }
                }
            }
            PendingCall::Answer { seq, kind, session, id, decision, success } => {
                // Keep HTTP receipts across coalesced statuses. Events and lists
                // cannot identify which client (or which version) answered.
                if success == RequestOutcome::Answered && result.is_ok() {
                    self.successful_answers.push_back(seq);
                    if self.successful_answers.len() > 128 {
                        self.successful_answers.pop_front();
                    }
                }
                self.handle_ask_reply(now, kind, &session, &id, decision, success, result, effects);
            }
            PendingCall::Mcp { generation } => {
                if generation == self.generation {
                    match &result {
                        Ok(body) => self.panels.apply_mcp_reply(Ok(body)),
                        Err(RequestError::Refused { status, tag, message }) => {
                            self.panels.apply_mcp_reply(Err(&format_refusal(*status, tag, message)));
                        }
                        Err(_) => self.panels.apply_mcp_reply(Err("Could not load MCP server status.")),
                    }
                }
            }
            PendingCall::SessionDiff { generation } => {
                if generation == self.generation {
                    match &result {
                        Ok(body) => self.panels.apply_diff_reply(Ok(body)),
                        Err(RequestError::Refused { status, tag, message }) => {
                            self.panels.apply_diff_reply(Err(&format_refusal(*status, tag, message)));
                        }
                        Err(_) => self.panels.apply_diff_reply(Err("Could not load changed files.")),
                    }
                }
            }
            PendingCall::RunCommand { id, name, raw } => {
                if self.actions.pending_command.as_ref().is_some_and(|cmd| cmd.id == id) {
                    self.actions.pending_command = None;
                }
                self.note_revert_write_block(&result, effects);
                match result {
                    Ok(_) => {
                        if self.actions.revert.is_some() {
                            self.refresh_after_revert_change(effects, true);
                        }
                    }
                    Err(RequestError::NotSent) => {
                        self.notice = Some(format!("Could not send /{name} to OpenCode."));
                        self.return_prompt(id, raw, effects);
                        self.wake_failed(&Err(RequestError::NotSent));
                    }
                    Err(RequestError::Refused { status, tag, message }) => {
                        self.notice = Some(format_refusal(status, &tag, &message));
                        self.return_prompt(id, raw, effects);
                        self.wake_failed(&Err(RequestError::NotSent));
                    }
                    Err(RequestError::Lost | RequestError::Unreadable(_)) => {
                        self.notice = Some(format!(
                            "Could not confirm whether /{name} ran on OpenCode — check the conversation before running it again."
                        ));
                        self.return_prompt(id, raw, effects);
                        self.resync_after_ambiguous_action(effects);
                    }
                }
            }
            PendingCall::Compact { id, raw } => {
                self.note_revert_write_block(&result, effects);
                match result {
                    Ok(body) => {
                        let data = body.get("data").filter(|v| v.is_object()).unwrap_or(&body);
                        if let Some(id) = data.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                            self.actions.remember_compaction_inbox_id(id);
                        }
                        if self.actions.revert.is_some() {
                            self.refresh_after_revert_change(effects, true);
                        }
                    }
                    Err(RequestError::NotSent) => {
                        self.actions.compaction = CompactionState::Idle;
                        self.notice = Some("Could not send /compact to OpenCode.".to_owned());
                        if let Some(raw) = raw {
                            self.return_prompt(id, raw, effects);
                        }
                    }
                    Err(RequestError::Refused { status, tag, message }) => {
                        self.actions.compaction = CompactionState::Idle;
                        self.notice = Some(format_refusal(status, &tag, &message));
                        if let Some(raw) = raw {
                            self.return_prompt(id, raw, effects);
                        }
                    }
                    Err(RequestError::Lost | RequestError::Unreadable(_)) => {
                        self.actions.compaction = CompactionState::Idle;
                        self.notice = Some(
                            "Could not confirm whether compaction started on OpenCode — refreshing session.".to_owned(),
                        );
                        self.resync_after_ambiguous_action(effects);
                    }
                }
            }
            PendingCall::RevertStage { message_id, restore_text } => {
                self.actions.revert_busy = None;
                self.actions.pending_revert_stage = None;
                match result {
                    Ok(body) => {
                        let data = body.get("data").filter(|v| v.is_object()).unwrap_or(&body);
                        let rev = parse_revert(data).unwrap_or(crate::opencode_chat::types::RevertInfo {
                            message_id: message_id.clone(),
                            part_id: None,
                            snapshot: None,
                            files: Vec::new(),
                            hidden_messages: 0,
                        });
                        let file_count = rev.files.len();
                        let mid = rev.message_id.clone();
                        self.set_revert(Some(rev));
                        if let Some(text) =
                            self.actions.take_put_back_for(&mid).or_else(|| self.actions.take_put_back_for(&message_id))
                        {
                            self.return_prompt(new_message_id(), text, effects);
                        }
                        let _ = restore_text;
                        self.notice = Some(if file_count == 1 {
                            "Undone (1 file restored). Edit and send to keep, or Redo.".to_owned()
                        } else if file_count > 1 {
                            format!("Undone ({file_count} files restored). Edit and send to keep, or Redo.")
                        } else {
                            "Undone to before that message. Edit and send to keep, or Redo.".to_owned()
                        });
                        if self.connected
                            && let Some(session) = self.session.clone()
                        {
                            self.refresh_inbox(session, effects);
                        }
                    }
                    Err(RequestError::NotSent) => {
                        self.actions.clear_put_back();
                        self.notice = Some("Could not reach OpenCode to undo — nothing changed.".to_owned());
                    }
                    Err(RequestError::Refused { status, tag, message }) => {
                        self.actions.clear_put_back();
                        self.notice = Some(format_refusal(status, &tag, &message));
                        if status == 409 {
                            self.resync_after_ambiguous_action(effects);
                        }
                    }
                    Err(RequestError::Lost | RequestError::Unreadable(_)) => {
                        self.actions.clear_put_back();
                        self.notice = Some(
                            "Could not confirm undo with OpenCode — resyncing boundary, messages and inbox.".to_owned(),
                        );
                        self.resync_after_ambiguous_action(effects);
                    }
                }
            }
            PendingCall::RevertClear => {
                self.actions.revert_busy = None;
                match result {
                    Ok(_) => {
                        self.set_revert(None);
                        self.actions.clear_put_back();
                        self.notice = Some("Redo complete — restored conversation and files.".to_owned());
                        self.refresh_after_revert_change(effects, true);
                    }
                    Err(RequestError::NotSent) => {
                        self.notice = Some("Could not reach OpenCode to redo.".to_owned());
                    }
                    Err(RequestError::Refused { status, tag, message }) => {
                        self.notice = Some(if tag == "RevertChanged" {
                            REVERT_CHANGED.to_owned()
                        } else {
                            format_refusal(status, &tag, &message)
                        });
                        self.resync_after_ambiguous_action(effects);
                    }
                    Err(RequestError::Lost | RequestError::Unreadable(_)) => {
                        self.notice = Some(
                            "Could not confirm redo with OpenCode — resyncing boundary, messages and inbox.".to_owned(),
                        );
                        self.resync_after_ambiguous_action(effects);
                    }
                }
            }
        }
    }

    fn handle_create_session_reply(
        &mut self,
        now: Instant,
        requested_id: String,
        ticket: u64,
        result: Result<Value, RequestError>,
        effects: &mut Vec<Effect>,
    ) {
        if self.session.is_some() {
            return;
        }
        let is_current = self.outbox.creating_session.as_ref().is_some_and(|c| c.ticket == Some(ticket));
        match result {
            Ok(body) => {
                let data = body.get("data").filter(|v| v.is_object()).unwrap_or(&body);
                let sid = data
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&requested_id)
                    .to_owned();
                self.session = Some(sid);
                self.planned_session = None;
                self.planned_session_absent = false;
                self.loaded = true;
                if self.session.as_deref().is_some_and(|id| session_revert(&body, id).is_ok()) {
                    self.apply_session_info(&body);
                } else {
                    self.session_metadata_unknown = true;
                    self.retry_session_metadata(now);
                }
                self.outbox.session_ready();
                let panel_actions = self.panels.on_session_created();
                self.dispatch_panel_actions(panel_actions, effects);
                self.dispatch_pending_sends(now, effects);
                self.dispatch_pending_selections(effects);
                self.dispatch_pending_actions(effects);
            }
            Err(err @ (RequestError::NotSent | RequestError::Lost | RequestError::Unreadable(_))) => {
                if !is_current {
                    return;
                }
                if matches!(err, RequestError::Lost | RequestError::Unreadable(_)) {
                    // The server may have created `requested_id`; on reconnect, probe first.
                    self.planned_session_absent = false;
                }
                // `POST /api/session` with a client-made `ses_` ID is idempotent (contract §2).
                // Bound connected retries the same way as `Prompt` so it cannot loop forever.
                if let Some(creating) = &mut self.outbox.creating_session {
                    if self.connected {
                        let next_retries = creating.retries.saturating_add(1);
                        if next_retries > MAX_CONNECTED_RETRIES {
                            let reason = "Could not create a session on the OpenCode server.".to_owned();
                            self.notice = Some(reason.clone());
                            self.outbox.session_create_failed(reason);
                            if let Some(cmd) = self.actions.take_unsent_command() {
                                self.return_prompt(cmd.id, cmd.raw, effects);
                            }
                        } else {
                            creating.ticket = None;
                            creating.retries = next_retries;
                            creating.retry_at = Some(now + RETRY_DELAY);
                        }
                    } else {
                        creating.ticket = None;
                        creating.retries = 0;
                        creating.retry_at = None;
                        if let Some(cmd) = self.actions.take_unsent_command() {
                            self.return_prompt(cmd.id, cmd.raw, effects);
                        }
                    }
                }
            }
            Err(RequestError::Refused { status, tag, message }) => {
                if !is_current {
                    return;
                }
                let reason = format_refusal(status, &tag, &message);
                self.notice = Some(reason.clone());
                self.outbox.session_create_failed(reason);
                if let Some(cmd) = self.actions.take_unsent_command() {
                    self.return_prompt(cmd.id, cmd.raw, effects);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_ask_reply(
        &mut self,
        now: Instant,
        kind: AskKind,
        session: &str,
        id: &str,
        decision: Option<Decision>,
        success: RequestOutcome,
        result: Result<Value, RequestError>,
        effects: &mut Vec<Effect>,
    ) {
        match result {
            Ok(_) => {
                // Wait for the settlement event, or ask again after `ASK_CONFIRM_DELAY`.
                self.asks.write_succeeded(kind, session, id, success, now);
                // `Always` or `Reject` can settle sibling permissions on the server.
                if matches!(decision, Some(Decision::Always | Decision::Reject)) && self.connected {
                    let generation = self.generation;
                    let snapshot_seq = self.asks.next_refresh_seq();
                    self.enqueue_read(
                        effects,
                        PendingCall::RefreshPermissions { generation, session: session.to_owned(), snapshot_seq },
                        0,
                    );
                }
            }
            Err(RequestError::Refused { status: 404 | 409, .. }) => {
                // 404 / 409 means it was already settled elsewhere.
                self.asks.mark_settled(kind, session, id, RequestOutcome::Closed);
                self.notice = Some("That request was already settled elsewhere.".to_owned());
            }
            Err(RequestError::Refused { status, tag, message }) => {
                self.asks.answer_refused(kind, session, id);
                self.notice = Some(format_refusal(status, &tag, &message));
            }
            Err(RequestError::NotSent | RequestError::Lost | RequestError::Unreadable(_)) => {
                // Never repeat an approval automatically; lock answering until a fresh list
                // issued after this failure confirms the request is still pending.
                self.asks.answer_lost(kind, session, id);
                self.notice = Some("Could not confirm the answer with OpenCode.".to_owned());
                if self.connected {
                    let generation = self.generation;
                    let snapshot_seq = self.asks.next_refresh_seq();
                    match kind {
                        AskKind::Permission => {
                            self.enqueue_read(
                                effects,
                                PendingCall::RefreshPermissions {
                                    generation,
                                    session: session.to_owned(),
                                    snapshot_seq,
                                },
                                0,
                            );
                        }
                        AskKind::Form => {
                            self.enqueue_read(
                                effects,
                                PendingCall::RefreshForms { generation, session: session.to_owned(), snapshot_seq },
                                0,
                            );
                        }
                    }
                }
            }
        }
    }

    fn maybe_finish_sync(&mut self, now: Instant, effects: &mut Vec<Effect>) {
        let ready = self.sync.as_ref().is_some_and(SyncState::all_settled);
        if !ready {
            return;
        }
        let Some(sync) = self.sync.take() else { return };
        let generation = sync.generation;
        self.replaying_sync = true;
        self.session_metadata_unknown = sync.overflowed;

        if let Some(body) = &sync.session_body {
            self.apply_session_info(body);
        }
        if let Some(body) = &sync.messages_body {
            self.children.history(self.session.as_deref().unwrap_or_default(), body);
            self.conversation.apply_newest_snapshot(body, generation, None);
            self.fetch_child(false, effects);
            self.panels.recompute_from_conversation(&self.conversation, self.model.as_ref());
            self.loaded = true;
        }
        let delivered_ids = self.conversation.message_ids();
        let actions = self.outbox.mark_delivered_ids(&delivered_ids);
        self.apply_outbox_actions(actions, effects);

        if let Some((sequence, ticket, items)) = &sync.inbox_snapshot {
            let actions = self.outbox.apply_inbox_snapshot(items, &delivered_ids, *sequence, *ticket);
            self.apply_outbox_actions(actions, effects);
        }
        if let Some(body) = &sync.active_body {
            self.apply_active_snapshot(body, true, effects);
        }
        if let Some(body) = &sync.permissions_body
            && let Some(session) = self.session.as_deref()
        {
            self.asks.apply_permissions_snapshot(self.session.as_deref(), session, body, sync.permissions_snapshot_seq);
        }
        if let Some(body) = &sync.forms_body
            && let Some(session) = self.session.as_deref()
        {
            self.asks.apply_forms_snapshot(self.session.as_deref(), session, body, sync.forms_snapshot_seq);
        }

        // Replay all events of this generation that arrived during snapshot fetching.
        for event in &sync.buffered_events {
            self.apply_event(now, event, effects);
        }
        self.replaying_sync = false;

        if sync.overflowed
            && self.connected
            && let Some(session) = self.session.clone()
        {
            // Buffer overflowed during sync: refresh the state the dropped events can affect.
            self.refresh_session(effects);
            self.refresh_inbox(session.clone(), effects);
            let snapshot_seq = self.conversation.mutation_seq();
            self.call(
                effects,
                Request::Messages { session: session.clone(), cursor: None },
                PendingCall::RefreshMessages { generation, snapshot_seq },
            );
            self.refresh_active(effects);
        }

        if !self.conversation.open_gapped_assistant_ids().is_empty() && self.run == RunState::Running {
            self.ensure_gap_poll_scheduled(now);
        }
        // Background jobs started before this chat opened, or that ran on through an outage.
        self.read_jobs(effects);
        self.reconcile_jobs(now, effects);
        self.dispatch_pending_selections(effects);
        let sync_panel_actions = self.panels.on_session_sync();
        self.dispatch_panel_actions(sync_panel_actions, effects);
        self.dispatch_pending_sends(now, effects);
        self.dispatch_pending_actions(effects);
    }

    fn apply_session_info(&mut self, body: &Value) {
        let data = body.get("data").filter(|v| v.is_object()).unwrap_or(body);
        let Some(obj) = data.as_object() else { return };
        if let Some(proj) = obj.get("projectID").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            self.project = Some(proj.to_owned());
        }
        if let Some(title) = obj.get("title").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            self.title = Some(title.to_owned());
        }
        if let Some(agent) = obj.get("agent").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            self.agent = Some(agent.to_owned());
        }
        if let Some(model) = obj.get("model").and_then(parse_model_ref) {
            self.model = Some(model);
        }
        let revert = obj.get("revert").and_then(parse_revert);
        self.set_revert(revert);
        self.panels.apply_session_info(body, &self.conversation, self.model.as_ref());
        // Intentionally NEVER inspect `time.busy`: it stays stale after a server crash (contract §11).
    }

    fn set_revert(&mut self, revert: Option<RevertInfo>) {
        if self.actions.revert != revert {
            self.revert_revision += 1;
            self.conversation.set_revert_boundary(revert.as_ref().map(|r| r.message_id.as_str()));
            self.actions.revert = revert;
        }
    }

    fn request_history(&mut self, effects: &mut Vec<Effect>) {
        if let Some(session) = self.session.clone()
            && let Some(sync) = &mut self.sync
        {
            sync.history_retry_at = None;
            if sync.history_failures >= HISTORY_ATTEMPTS {
                sync.history_failures = 0;
            }
            self.call(
                effects,
                Request::Messages { session, cursor: None },
                PendingCall::SyncMessages { generation: self.generation },
            );
        }
    }

    fn retry_session_metadata(&mut self, now: Instant) {
        self.notice = Some(SESSION_METADATA_RETRY.to_owned());
        // SESSION_METADATA_RETRY_DELAY in the app, where the unit is half a second.
        self.session_metadata_retry_at = Some(now + self.read_retry_unit * 4);
    }

    fn clear_metadata_notice(&mut self) {
        self.session_metadata_retry_at = None;
        if self.notice.as_deref() == Some(SESSION_METADATA_RETRY) {
            self.notice = None;
        }
    }

    fn refresh_session(&mut self, effects: &mut Vec<Effect>) {
        if let Some(session) = self.session.clone() {
            self.call(
                effects,
                Request::Session { session },
                PendingCall::RefreshSession { generation: self.generation, revert_revision: self.revert_revision },
            );
        }
    }

    fn read_children(&mut self, parent: String, cursor: Option<String>, effects: &mut Vec<Effect>) {
        self.enqueue_read(effects, PendingCall::Children { generation: self.generation, parent, cursor }, 0);
    }
    fn refresh_child_asks(&mut self, sid: &str, effects: &mut Vec<Effect>) {
        let generation = self.generation;
        let perm_seq = self.asks.next_refresh_seq();
        let form_seq = self.asks.next_refresh_seq();
        self.enqueue_read(
            effects,
            PendingCall::RefreshPermissions { generation, session: sid.to_owned(), snapshot_seq: perm_seq },
            0,
        );
        self.enqueue_read(
            effects,
            PendingCall::RefreshForms { generation, session: sid.to_owned(), snapshot_seq: form_seq },
            0,
        );
    }
    fn refresh_child(&mut self, id: String, effects: &mut Vec<Effect>) {
        self.children.rediscover(&id);
        self.refresh_child_asks(&id, effects);
        self.read_children(id, None, effects);
    }

    /// What Stop's and Send now's interrupt answers have in common: the run state is read again
    /// when the answer leaves it open.
    fn interrupt_answered(&mut self, result: &Result<Value, RequestError>, effects: &mut Vec<Effect>) {
        let refresh = match result {
            // Anything but an explicit `interrupted: true` leaves it open.
            Ok(body) => body.get("interrupted").and_then(Value::as_bool) != Some(true),
            Err(RequestError::Refused { status, tag, message }) => {
                self.notice = Some(format_refusal(*status, tag, message));
                if !self.connected {
                    self.run = RunState::Idle;
                }
                true
            }
            Err(_) => true,
        };
        if refresh && self.connected {
            self.refresh_active(effects);
        }
    }

    /// "Stop and send now": cut off the current step and let OpenCode start the next turn with
    /// every waiting message (`send_now` says why this is the whole of it).
    fn send_now(&mut self, id: String, effects: &mut Vec<Effect>) {
        if self.send_now.is_some() || !self.connected {
            return;
        }
        // Only a message OpenCode holds in its inbox goes in this way.
        if !self.outbox.entries.iter().any(|e| e.id == id && send::is_waiting(e)) {
            return;
        }
        let Some(session) = self.session.clone() else { return };
        // While a step runs it is cut off; a message held after a Stop needs no stop. Anything
        // else (Stop on its way, or a message that is about to go in by itself) waits.
        let idle = self.holding();
        if self.run != RunState::Running && !idle {
            self.notice = Some(send_now::NOTHING_RUNS.to_owned());
            return;
        }
        if let Some(reason) = self.send_now_blocked(idle) {
            self.notice = Some(reason.to_owned());
            return;
        }
        if let Some(reason) = self.sending_blocked_reason() {
            self.notice = Some(reason);
            return;
        }
        let ids = self.outbox.entries.iter().filter(|e| send::is_waiting(e)).map(|e| e.id.clone()).collect();
        let running = self.run == RunState::Running;
        if running {
            self.run = RunState::Stopping;
        }
        // On an idle session the same call starts a turn with what waits (checked on 2.5.1). The
        // hub keeps later prompts behind it, so it never cuts off a turn they start.
        let ticket = self.call(effects, Request::InterruptResume { session }, PendingCall::SendNow);
        self.send_now_stop = running.then_some(ticket);
        self.send_now = Some(send_now::SendNow::new(ids, ticket, !running, self.run_events));
        if let Some((text, _)) = self.send_now_warning.take()
            && self.notice.as_deref() == Some(text)
        {
            self.notice = None;
        }
    }

    /// Whether the Send now on its way may still go, checked again right before the hub sends it:
    /// it may have waited behind an earlier write. `Err(None)`: drop it quietly (nothing is left
    /// to send); `Err(Some(why))`: drop it and say why.
    fn send_now_unsafe(&self) -> Result<(), Option<&'static str>> {
        let Some(send_now) = &self.send_now else { return Err(None) };
        if !self.outbox.entries.iter().any(|e| send::is_waiting(e) && send_now.covers(&e.id)) {
            return Err(None);
        }
        if let Some(why) = self.send_now_blocked(send_now.idle()) {
            return Err(Some(why));
        }
        // The same run as when it was asked: a step still being cut off, or still nothing running.
        let same_run = send_now.run_events() == self.run_events;
        let fits = if send_now.idle() { self.run != RunState::Running } else { self.run == RunState::Stopping };
        if !same_run || !fits {
            return Err(Some(send_now::RUN_CHANGED));
        }
        Ok(())
    }

    /// Why Send now must wait, beyond a step to stop: OpenCode resumes its whole inbox, and
    /// stopping a step would cancel what it asks.
    fn send_now_blocked(&self, idle: bool) -> Option<&'static str> {
        if !self.asks.snapshot().is_empty() {
            return Some(send_now::ASKS_WAIT);
        }
        if self.outbox.entries.iter().any(send::is_taking_back) {
            return Some(send_now::TAKE_BACK_WAIT);
        }
        // A message on its way starts the turn itself and takes the held ones first.
        if idle && self.outbox.entries.iter().any(send::is_on_its_way) {
            return Some(send_now::ON_ITS_WAY);
        }
        None
    }

    fn settle_send_now(&mut self, now: Instant, effects: &mut Vec<Effect>) {
        let outbox = &self.outbox;
        let waiting = |id: &str| outbox.entries.iter().any(|e| e.id == id);
        // A warning is news only while its messages still wait.
        if let Some((text, ids)) = &mut self.send_now_warning {
            ids.retain(|id| waiting(id));
            if ids.is_empty() {
                if self.notice.as_deref() == Some(*text) {
                    self.notice = None;
                }
                self.send_now_warning = None;
            }
        }
        let Some(send_now) = &mut self.send_now else { return };
        match send_now.settle(now, waiting) {
            send_now::Settled::Waiting => {}
            send_now::Settled::Done => self.send_now = None,
            send_now::Settled::GaveUp(why, ids) => {
                self.send_now = None;
                self.notice = Some(why.to_owned());
                self.send_now_warning = Some((why, ids));
                // The step may still run, or nothing does: read it again, with Stop usable.
                if self.run == RunState::Stopping {
                    self.run = RunState::Running;
                }
                if matches!(self.run, RunState::Idle | RunState::Broken) {
                    self.stalled = true;
                }
                if self.connected {
                    self.refresh_active(effects);
                }
            }
        }
    }

    /// Asks whether the session runs; the answer is applied only if no run started or ended since.
    fn refresh_active(&mut self, effects: &mut Vec<Effect>) {
        let (generation, run_events) = (self.generation, self.run_events);
        self.call(effects, Request::Active, PendingCall::RefreshActive { generation, run_events });
    }

    fn apply_active_snapshot(&mut self, body: &Value, current: bool, effects: &mut Vec<Effect>) {
        let Some(session) = self.session.clone() else { return };
        let active_map = body.get("data").and_then(Value::as_object).or_else(|| body.as_object());
        if let Some(map) = active_map {
            for id in self.children.active_snapshot(map) {
                self.refresh_child(id, effects);
            }
        }
        let is_active = active_map
            .and_then(|map| map.get(&session))
            .and_then(|entry| entry.get("type").and_then(Value::as_str))
            .is_some_and(|t| matches!(t, "running" | "retry"));

        if !current {
            return;
        }
        if is_active {
            if self.run == RunState::Broken {
                self.notice = None;
            }
            if self.run != RunState::Stopping {
                self.start_run();
            }
        } else if self.conversation.has_open_turn() {
            // Reconnected to an open turn that is no longer active (server stopped/crashed):
            // report `RunState::Broken` and never auto-resume (contract §11).
            self.run = RunState::Broken;
            self.stalled = true;
            self.actions.compaction = CompactionState::Idle;
            self.gap_poll_at = None;
            self.notice = Some(if self.outbox.has_queued() {
                "The previous turn ended when the OpenCode server stopped. Nothing goes on by itself, including messages waiting in the inbox."
                    .to_owned()
            } else {
                "The previous turn ended when the OpenCode server stopped. Nothing goes on by itself.".to_owned()
            });
            self.maybe_continue_pending_revert(effects);
        } else {
            self.run = RunState::Idle;
            self.stalled = true;
            self.actions.compaction = CompactionState::Idle;
            self.gap_poll_at = None;
            self.maybe_continue_pending_revert(effects);
        }
    }

    fn visible(&mut self) -> &mut Conversation {
        self.children.open.as_mut().map(|r| &mut r.conversation).unwrap_or(&mut self.conversation)
    }
    fn fetch_child(&mut self, earlier: bool, effects: &mut Vec<Effect>) {
        let Some(reader) = self.children.open.as_mut() else { return };
        if !self.connected || self.wrong_location {
            return;
        }
        let id = reader.id.clone();
        let cursor = if earlier {
            if reader.conversation.loading_earlier {
                return;
            }
            let Some(cursor) = reader.conversation.earlier_cursor.clone() else { return };
            reader.conversation.loading_earlier = true;
            Some(cursor)
        } else {
            None
        };
        if !earlier {
            reader.poll_at = None;
        }
        let seq = reader.conversation.mutation_seq();
        self.pending_calls.retain(|_, call| !matches!(call,PendingCall::ChildHistory{earlier:e,..} if *e==earlier));
        self.call(
            effects,
            Request::Messages { session: id.clone(), cursor },
            PendingCall::ChildHistory { generation: self.generation, id, earlier, seq },
        );
    }
    fn handle_command(&mut self, now: Instant, command: Command, effects: &mut Vec<Effect>) {
        // Ask replies use the urgent queue and bypass ordered mutation validation.
        let answer = match &command {
            Command::Permission { key, .. } => Some((AskKind::Permission, key)),
            Command::FormReply { key, .. } | Command::FormCancel { key } => Some((AskKind::Form, key)),
            _ => None,
        };
        if let Some((kind, key)) = answer {
            // Acknowledge even a command rejected before HTTP dispatch. A reconnect
            // can change a card's revision while the old write is still outstanding.
            self.answer_commands += 1;
            if self.wrong_location
                || self.session_sync_pending()
                || self
                    .pending_calls
                    .values()
                    .any(|call| call.answer() == Some((kind, key.session.as_str(), key.id.as_str())))
            {
                return;
            }
        }
        let handover = matches!(command, Command::Handover { .. });
        match command {
            Command::RetryHistory => {
                if self.connected
                    && (self.session_missing
                        || self.sync.as_ref().is_some_and(|sync| sync.history_failures >= HISTORY_ATTEMPTS))
                    && let Some(session) = self.session.clone()
                {
                    self.abandon_snapshot();
                    self.session_missing = false;
                    self.start_session_sync(self.generation, session, None, effects);
                }
            }
            Command::CheckSession { request, session } => self.check_session(request, session, effects),
            Command::ListSessions { request } => self.list_sessions(request, effects),
            Command::Send { operation, id, text } | Command::Handover { operation, id, text } => {
                self.acknowledged_operation = operation;
                if id.is_empty() || (text.trim().is_empty() && text.pictures.is_empty()) {
                    return;
                }
                // A Send with an ID already known in the outbox or conversation does nothing.
                if self.outbox.has_id(&id) || self.conversation.has_message(&id) {
                    return;
                }
                if text.len() > MAX_PROMPT_BYTES {
                    self.notice = Some("Message is too long to send (limit is 1 MiB).".to_owned());
                    self.return_prompt(id, text, effects);
                    return;
                }
                if let Some(reason) = self.sending_blocked_reason() {
                    self.notice = Some(reason);
                    self.return_prompt(id, text, effects);
                    return;
                }
                let has_session = self.session.is_some();
                if handover {
                    self.handover_id = Some(id.clone());
                }
                self.outbox.enqueue_new(id, text, has_session);
                if has_session {
                    self.dispatch_pending_sends(now, effects);
                } else {
                    self.maybe_create_session(now, effects);
                }
            }
            Command::SendCommitRevert { operation, id, text, expected } => {
                self.acknowledged_operation = operation;
                if id.is_empty() || (text.trim().is_empty() && text.pictures.is_empty()) {
                    return;
                }
                if self.outbox.has_id(&id) || self.conversation.has_message(&id) {
                    return;
                }
                if text.len() > MAX_PROMPT_BYTES {
                    self.notice = Some("Message is too long to send (limit is 1 MiB).".to_owned());
                    self.return_prompt(id, text, effects);
                    return;
                }
                let reason = self.mutation_blocked_reason().or_else(|| {
                    if !self.connected {
                        Some("OpenCode is not connected right now.".to_owned())
                    } else if self.actions.revert.as_ref().is_none_or(|current| !current.same_boundary(&expected)) {
                        Some(REVERT_CHANGED.to_owned())
                    } else {
                        None
                    }
                });
                if let Some(reason) = reason {
                    self.notice = Some(reason);
                    self.return_prompt(id, text, effects);
                    return;
                }
                if let Some(reason) = self.picture_error(&text) {
                    self.notice = Some(reason.into());
                    self.return_prompt(id, text, effects);
                    return;
                }
                if self.outbox.has_in_flight_prompt() {
                    self.notice = Some("Wait for the current send to finish before committing undo.".to_owned());
                    self.return_prompt(id, text, effects);
                    return;
                }
                let Some(session) = self.session.clone() else {
                    self.notice = Some("No active session to send to.".to_owned());
                    self.return_prompt(id, text, effects);
                    return;
                };
                let generation = self.generation;
                let ticket = self.call(
                    effects,
                    Request::CommitRevertPrompt { session, id: id.clone(), text: text.clone(), expected },
                    PendingCall::Prompt { id: id.clone() },
                );
                self.outbox.enqueue_commit_revert_in_flight(id, text, ticket, generation);
            }
            Command::DiscardDraft { .. } => {}
            Command::Adopt { operation, unsent } => {
                self.acknowledged_operation = operation;
                let delivered = self.conversation.message_ids();
                let has_session = self.session.is_some();
                let (needs_check, actions) =
                    self.outbox.adopt(unsent, &delivered, self.may_have_session(), self.connected, has_session);
                self.apply_outbox_actions(actions, effects);
                if needs_check && self.connected {
                    if let Some(session) = self.session.clone() {
                        if self.sync.is_none() {
                            self.refresh_inbox(session, effects);
                        }
                    } else if self.planned_session.is_some() && !self.planned_session_absent {
                        self.ensure_planned_session_probe(effects);
                    }
                }
            }
            Command::Resend { operation, id } => {
                self.acknowledged_operation = operation;
                if id.starts_with(crate::opencode_chat::types::ACTION_ID_PREFIX) {
                    self.notice =
                        Some("Check the conversation and take back the command before running it again.".to_owned());
                    return;
                }
                if self.outbox.entries.iter().any(|e| e.id == id && e.text.unavailable) {
                    let why = crate::opencode_chat::types::PICTURE_GONE;
                    self.notice = Some(why.to_owned());
                    self.send_now_warning = Some((why, vec![id]));
                    return;
                }
                if let Some(reason) = self.sending_blocked_reason() {
                    self.notice = Some(reason);
                    return;
                }
                let has_session = self.session.is_some();
                let may_have_session = self.may_have_session();
                let actions = self.outbox.resend(&id, self.connected, has_session, may_have_session);
                self.apply_outbox_actions(actions, effects);
                if has_session {
                    self.dispatch_pending_sends(now, effects);
                } else if !self.planned_session_absent && self.planned_session.is_some() {
                    self.ensure_planned_session_probe(effects);
                } else {
                    self.maybe_create_session(now, effects);
                }
            }
            Command::TakeBack { operation, id } => {
                self.acknowledged_operation = operation;
                let has_session = self.session.is_some();
                let may_have_session = self.may_have_session();
                let actions = self.outbox.take_back(&id, self.connected, has_session, may_have_session);
                self.apply_outbox_actions(actions, effects);
                if !has_session && self.planned_session.is_some() && !self.planned_session_absent {
                    self.ensure_planned_session_probe(effects);
                }
                self.dispatch_pending_sends(now, effects);
            }
            Command::Stop => {
                // Stop owns Stopping from here.
                self.send_now_stop = None;
                if let Some(session) = self.session.clone()
                    && self.connected
                    && self.run != RunState::Stopping
                {
                    self.run = RunState::Stopping;
                    self.call(effects, Request::Interrupt { session }, PendingCall::Interrupt);
                }
            }
            Command::SendNow { id } => self.send_now(id, effects),
            Command::SavePlan { .. }
            | Command::RejectPlan { .. }
            | Command::MoveForeground { .. }
            | Command::StopChild(_)
            | Command::MessageChild { .. } => {}

            Command::ViewChild(id) => {
                if let Some(id) = id {
                    if self.wrong_location
                        || self.session_sync_pending()
                        || !self.connected
                        || !self.children.rows.iter().any(|r| r.id == id)
                    {
                        return;
                    }
                    self.pending_calls.retain(|_, call| !matches!(call, PendingCall::ChildHistory { .. }));
                    self.children.open = Some(children::Reader { id, ..Default::default() });
                    self.fetch_child(false, effects);
                } else {
                    self.children.open = None;
                }
                self.conversation.links_changed = true;
                self.visible().request_full_resync();
            }
            Command::Earlier if self.children.open.is_some() => self.fetch_child(true, effects),
            Command::Earlier => {
                if let Some(session) = self.session.clone()
                    && self.connected
                    && !self.conversation.loading_earlier
                    && let Some(cursor) = self.conversation.earlier_cursor.clone()
                {
                    let generation = self.generation;
                    self.conversation.loading_earlier = true;
                    self.call(
                        effects,
                        Request::Messages { session, cursor: Some(cursor) },
                        PendingCall::EarlierMessages { generation },
                    );
                }
            }
            Command::Agent(agent) => {
                if agent.is_empty() {
                    return;
                }
                if self.session.is_none() {
                    self.desired_agent = Some(agent.clone());
                    self.agent = Some(agent);
                } else {
                    self.queued_agent = Some(agent);
                    self.dispatch_pending_selections(effects);
                }
            }
            Command::Model(model) => {
                if self.session.is_none() {
                    self.desired_model = Some(model.clone());
                    self.model = Some(model);
                } else {
                    self.queued_model = Some(model);
                    self.dispatch_pending_selections(effects);
                }
            }
            Command::Permission { key, decision, message } => {
                if !self.connected || matches!(self.link, LinkState::Unsupported { .. }) {
                    self.notice = Some("Cannot answer permission request while disconnected.".to_owned());
                    return;
                }
                match self.asks.start_answer(AskKind::Permission, &key, Some(decision)) {
                    Ok(()) => {
                        let message = message
                            .filter(|_| decision == Decision::Reject)
                            .map(|m| m.trim().to_owned())
                            .filter(|m| !m.is_empty());
                        let success = if message.is_some() { RequestOutcome::Answered } else { RequestOutcome::Closed };
                        self.call(
                            effects,
                            Request::PermissionReply {
                                session: key.session.clone(),
                                id: key.id.clone(),
                                decision,
                                message,
                            },
                            PendingCall::Answer {
                                seq: self.answer_commands,
                                kind: AskKind::Permission,
                                session: key.session,
                                id: key.id,
                                decision: Some(decision),
                                success,
                            },
                        );
                    }
                    Err(err) => self.note_ask_rejected(err),
                }
            }
            Command::FormReply { key, answer } => {
                if !self.connected || matches!(self.link, LinkState::Unsupported { .. }) {
                    self.notice = Some("Cannot answer form while disconnected.".to_owned());
                    return;
                }
                match self.asks.start_answer(AskKind::Form, &key, None) {
                    Ok(()) => {
                        self.call(
                            effects,
                            Request::FormReply { session: key.session.clone(), id: key.id.clone(), answer },
                            PendingCall::Answer {
                                seq: self.answer_commands,
                                kind: AskKind::Form,
                                session: key.session,
                                id: key.id,
                                success: RequestOutcome::Answered,
                                decision: None,
                            },
                        );
                    }
                    Err(err) => self.note_ask_rejected(err),
                }
            }
            Command::FormCancel { key } => {
                if !self.connected || matches!(self.link, LinkState::Unsupported { .. }) {
                    self.notice = Some("Cannot cancel form while disconnected.".to_owned());
                    return;
                }
                match self.asks.start_answer(AskKind::Form, &key, None) {
                    Ok(()) => {
                        self.call(
                            effects,
                            Request::FormCancel { session: key.session.clone(), id: key.id.clone() },
                            PendingCall::Answer {
                                seq: self.answer_commands,
                                kind: AskKind::Form,
                                session: key.session,
                                id: key.id,
                                success: RequestOutcome::Cancelled,
                                decision: None,
                            },
                        );
                    }
                    Err(err) => self.note_ask_rejected(err),
                }
            }
            Command::StartServer => {
                effects.push(Effect::StartServer);
            }
            // Its server's cards wait for ever.
            Command::AsksShown | Command::KeepAsks => {}
            // A native chat's: OpenCode runs no workflows of Switch's.
            Command::Workflow { .. } | Command::Workflows(_) => {}
            Command::RefreshDiff => {
                if self.connected && self.session.is_some() {
                    let actions = PanelActions { fetch_diff: true, ..PanelActions::default() };
                    self.dispatch_panel_actions(actions, effects);
                }
            }
            Command::RefreshMcp => {
                if self.connected {
                    let actions = PanelActions { fetch_mcp: true, ..PanelActions::default() };
                    self.dispatch_panel_actions(actions, effects);
                }
            }
            Command::RefreshMagicContext => {
                if self.connected && self.session.is_some() {
                    let seq = self.panels.request_magic_sidebar();
                    let actions = PanelActions { fetch_magic_sidebar: Some(seq), ..PanelActions::default() };
                    self.dispatch_panel_actions(actions, effects);
                }
            }
            Command::OpenMagicContextDetail => {
                if self.connected && self.session.is_some() {
                    let seq = self.panels.request_magic_detail();
                    let actions = PanelActions { fetch_magic_detail: Some(seq), ..PanelActions::default() };
                    self.dispatch_panel_actions(actions, effects);
                }
            }
            Command::Slash { operation, id, name, text, raw } => {
                self.acknowledged_operation = operation;
                let name = name.trim().trim_start_matches('/').to_owned();
                if name.is_empty() {
                    return;
                }
                if let Some(reason) = self.sending_blocked_reason() {
                    self.notice = Some(reason);
                    self.return_prompt(id, raw, effects);
                    return;
                }
                if !self.connected {
                    self.notice = Some("OpenCode is not connected right now.".to_owned());
                    self.return_prompt(id, raw, effects);
                    return;
                }
                if self.actions.pending_command.is_some() {
                    self.notice = Some("Wait for the current command to finish.".to_owned());
                    self.return_prompt(id, raw, effects);
                    return;
                }
                self.actions.pending_command = Some(PendingSlashCommand { id, name, text, raw, in_flight: false });
                if self.session.is_some() {
                    self.dispatch_pending_actions(effects);
                } else {
                    self.maybe_create_session(now, effects);
                }
            }
            Command::NativeSlash { operation, .. } => {
                self.acknowledged_operation = operation;
            }
            Command::Compact { operation, id, raw } => {
                self.acknowledged_operation = operation;
                let reason = self.sending_blocked_reason().or_else(|| {
                    if !self.connected {
                        Some("OpenCode is not connected right now.".to_owned())
                    } else if self.actions.compaction.is_active() {
                        Some("Compaction is already running.".to_owned())
                    } else {
                        None
                    }
                });
                match (reason, self.session.clone()) {
                    (None, Some(session)) => {
                        self.actions.compaction = CompactionState::Requested;
                        self.call(effects, Request::Compact { session }, PendingCall::Compact { id, raw });
                    }
                    (reason, _) => {
                        self.notice =
                            reason.or_else(|| Some("Nothing to compact yet — send a message first.".to_owned()));
                        if let Some(raw) = raw {
                            self.return_prompt(id, raw, effects);
                        }
                    }
                }
            }
            Command::RevertStage { message_id, files } => {
                if message_id.is_empty() {
                    return;
                }
                if !self.connected || matches!(self.link, LinkState::Unsupported { .. }) {
                    self.notice = Some("Cannot undo while disconnected from OpenCode.".to_owned());
                    return;
                }
                if let Some(reason) = self.mutation_blocked_reason() {
                    self.notice = Some(reason);
                    return;
                }
                let Some(session) = self.session.clone() else {
                    self.notice = Some("No active session to undo.".to_owned());
                    return;
                };
                let Ok(restore_text) =
                    self.conversation.user_message_text(&message_id).map(PromptText::recover).transpose()
                else {
                    self.notice =
                        Some("Could not recover the pictures. Reopen the chat before undoing this message.".into());
                    return;
                };
                if matches!(self.run, RunState::Running | RunState::Stopping) || self.actions.compaction.is_active() {
                    self.actions.revert_busy = Some(RevertBusy::Interrupting { message_id: message_id.clone() });
                    self.actions.pending_revert_stage = Some(PendingRevertStage {
                        message_id,
                        files,
                        restore_text,
                        waiting_for_idle: true,
                        wait_deadline: Some(now + REVERT_IDLE_TIMEOUT),
                    });
                    if self.run != RunState::Stopping {
                        self.run = RunState::Stopping;
                        self.call(effects, Request::Interrupt { session }, PendingCall::Interrupt);
                    }
                } else {
                    self.begin_revert_stage(session, message_id, files, restore_text, effects);
                }
            }
            Command::RevertClear { expected, restore_files } => {
                if !self.connected || matches!(self.link, LinkState::Unsupported { .. }) {
                    self.notice = Some("Cannot redo while disconnected from OpenCode.".to_owned());
                    return;
                }
                let Some(session) = self.session.clone() else {
                    return;
                };
                if let Some(reason) = self.mutation_blocked_reason() {
                    self.notice = Some(reason);
                    return;
                }
                let Some(current) = self.actions.revert.as_ref() else { return };
                if !current.same_boundary(&expected) {
                    self.notice = Some(REVERT_CHANGED.to_owned());
                    return;
                }
                if !current.files.is_empty() && !restore_files {
                    self.notice = Some("Confirm restoring workspace files before redoing this undo.".to_owned());
                    return;
                }
                self.actions.revert_busy = Some(RevertBusy::Clearing);
                self.call(effects, Request::RevertClear { session, expected }, PendingCall::RevertClear);
            }
        }
    }

    fn handle_tick(&mut self, now: Instant, effects: &mut Vec<Effect>) {
        self.scheduled_wake = None;
        if self.session_missing || !self.connected {
            return;
        }
        let generation = self.generation;

        for (at, attempt, request, call) in std::mem::take(&mut self.read_retries) {
            if now >= at {
                self.enqueue_read(effects, call, attempt);
            } else {
                self.read_retries.push((at, attempt, request, call));
            }
        }
        if let Some(reader) = self.children.open.as_mut()
            && reader.poll_at.is_some_and(|at| now >= at)
        {
            // Deltas arriving during a slow read must not repeatedly supersede it.
            reader.poll_at = None;
            if !self.pending_calls.values().any(|c|matches!(c,PendingCall::ChildHistory{generation:g,id,earlier:false,..} if *g==generation && *id==reader.id)){
 self.fetch_child(false,effects);
 }
        }
        if self.jobs_check_at.is_some_and(|at| now >= at) {
            self.jobs_check_at = None;
            self.read_jobs(effects);
        }
        // 1. Poll open gapped assistant messages while the session is still running.
        if self.gap_poll_at.is_some_and(|at| now >= at) {
            self.gap_poll_at = None;
            if self.run == RunState::Running
                && let Some(session) = self.session.clone()
            {
                let gapped = self.conversation.open_gapped_assistant_ids();
                if !gapped.is_empty() {
                    let snapshot_seq = self.conversation.mutation_seq();
                    for id in gapped {
                        self.call(
                            effects,
                            Request::Message { session: session.clone(), id: id.clone() },
                            PendingCall::FetchMessage { generation, id, for_outbox_check: false, snapshot_seq },
                        );
                    }
                    self.gap_poll_at = Some(now + GAP_POLL_INTERVAL);
                }
            }
        }

        // 2. Cold-start empty model / agent list retries.
        if self.agents_retry_at.is_some_and(|at| now >= at) {
            self.agents_retry_at = None;
            self.call(effects, Request::Agents { folder: self.folder.clone() }, PendingCall::Agents { generation });
        }
        if self.models_retry_at.is_some_and(|at| now >= at) {
            self.models_retry_at = None;
            self.call(effects, Request::Models { folder: self.folder.clone() }, PendingCall::Models { generation });
        }
        if self.actions.commands_retry_at.is_some_and(|at| now >= at) {
            self.actions.commands_retry_at = None;
            self.call(effects, Request::Commands { folder: self.folder.clone() }, PendingCall::Commands { generation });
        }
        if self.actions.pending_revert_stage.as_ref().is_some_and(|p| p.wait_deadline.is_some_and(|at| now >= at)) {
            self.actions.pending_revert_stage = None;
            self.actions.revert_busy = None;
            self.notice = Some("OpenCode did not become idle in time — undo cancelled.".to_owned());
            self.resync_after_ambiguous_action(effects);
        }

        // 3. Confirm settled asks if the SSE event didn't arrive within `ASK_CONFIRM_DELAY`.
        for (kind, session) in self.asks.take_due_confirmations(now) {
            let snapshot_seq = self.asks.next_refresh_seq();
            match kind {
                AskKind::Permission => {
                    self.enqueue_read(
                        effects,
                        PendingCall::RefreshPermissions { generation, session, snapshot_seq },
                        0,
                    );
                }
                AskKind::Form => {
                    self.enqueue_read(effects, PendingCall::RefreshForms { generation, session, snapshot_seq }, 0);
                }
            }
        }

        // 4. Retry planned-session existence probe after a transient error.
        if self.planned_probe_retry_at.is_some_and(|at| now >= at) {
            self.planned_probe_retry_at = None;
            self.ensure_planned_session_probe(effects);
        }
        if self.session_metadata_retry_at.is_some_and(|at| now >= at) {
            self.session_metadata_retry_at = None;
            if let Some(session) = self.session.clone() {
                if self.sync.is_some() {
                    self.call(effects, Request::Session { session }, PendingCall::SyncSession { generation });
                } else {
                    self.refresh_session(effects);
                }
            }
        }

        if self.sync.as_ref().and_then(|sync| sync.history_retry_at).is_some_and(|at| now >= at) {
            self.request_history(effects);
        }

        // 5. Retry `NotSent` prompts or `CreateSession`.
        if self.outbox.on_tick(now) {
            if self.session.is_none() {
                self.maybe_create_session(now, effects);
            } else {
                self.dispatch_pending_sends(now, effects);
            }
        }

        // 6. Coalesced side-panel refreshes (MCP, diff, Magic Context).
        let panel_actions = self.panels.on_tick(now, self.session.is_some());
        self.dispatch_panel_actions(panel_actions, effects);
    }

    fn note_ask_rejected(&mut self, err: StartAnswerError) {
        match err {
            StartAnswerError::Stale => {
                self.notice = Some("That request changed or is no longer pending.".to_owned());
            }
            StartAnswerError::AlreadyAnswering => {}
            StartAnswerError::AwaitingConfirm => {
                self.notice = Some("Waiting to confirm whether that request is still pending.".to_owned());
            }
            StartAnswerError::IncompleteScope => {
                self.notice = Some(
                    "This permission request could not be shown in full; open it in OpenCode or reject it here."
                        .to_owned(),
                );
            }
        }
    }

    fn maybe_create_session(&mut self, now: Instant, effects: &mut Vec<Effect>) {
        if self.session.is_some() || !self.connected {
            return;
        }
        // Resolve an earlier uncertain create before sending or starting another create.
        if self.planned_session.is_some() && !self.planned_session_absent {
            self.ensure_planned_session_probe(effects);
            return;
        }
        if let Some(reason) = self.sending_blocked_reason() {
            if let Some(cmd) = self.actions.take_unsent_command() {
                self.notice = Some(reason);
                self.return_prompt(cmd.id, cmd.raw, effects);
            }
            return;
        }
        let needs_session = self.outbox.entries.iter().any(|e| matches!(e.phase, send::OutPhase::WaitingForSession))
            || self.actions.needs_session();
        if !needs_session {
            return;
        }
        if let Some(creating) = &self.outbox.creating_session
            && (creating.ticket.is_some() || creating.retry_at.is_some_and(|at| now < at))
        {
            return;
        }
        let (ses_id, retries) = if let Some(creating) = &self.outbox.creating_session {
            (creating.id.clone(), creating.retries)
        } else if let Some(planned) = &self.planned_session {
            (planned.clone(), 0)
        } else {
            let fresh = generate_id("ses_");
            // Remember the generated session ID so retries or later resends never make a second one.
            self.planned_session = Some(fresh.clone());
            self.planned_session_absent = true;
            (fresh, 0)
        };
        let req = Request::CreateSession {
            id: ses_id.clone(),
            folder: self.folder.clone(),
            agent: self.desired_agent.clone(),
            model: self.desired_model.clone(),
        };
        let ticket = self.call(effects, req, PendingCall::CreateSession { id: ses_id.clone() });
        self.outbox.creating_session =
            Some(CreatingSession { id: ses_id, ticket: Some(ticket), retry_at: None, retries });
    }

    fn picture_error(&self, text: &PromptText) -> Option<&'static str> {
        if !text.pictures.is_empty() && (self.in_flight_model.is_some() || self.queued_model.is_some()) {
            return Some("Wait for the model change to finish before sending pictures.");
        }
        text.picture_error(self.model.as_ref(), &self.models)
    }

    fn dispatch_pending_sends(&mut self, now: Instant, effects: &mut Vec<Effect>) {
        let Some(session) = self.session.clone() else { return };
        if !self.connected || self.sending_blocked_reason().is_some() {
            return;
        }
        while let Some((id, text)) = self.outbox.next_to_send(now) {
            // A retry, or a send waiting for session creation, can now be
            // targeting a different model than the one in the composer.
            if let Some(reason) = self.picture_error(&text) {
                let actions = self.outbox.take_back(&id, true, true, true);
                self.apply_outbox_actions(actions, effects);
                self.notice = Some(reason.into());
                continue;
            }
            let generation = self.generation;
            let ticket = self.call(
                effects,
                Request::Prompt { session, id: id.clone(), text },
                PendingCall::Prompt { id: id.clone() },
            );
            self.outbox.mark_in_flight(&id, ticket, generation);
            break;
        }
    }

    fn dispatch_pending_selections(&mut self, effects: &mut Vec<Effect>) {
        let Some(session) = self.session.clone() else { return };
        if !self.connected || matches!(self.link, LinkState::Unsupported { .. }) {
            return;
        }
        if self.session_sync_pending() || self.wrong_location {
            return;
        }
        if self.in_flight_agent.is_none()
            && let Some(agent) = self.queued_agent.take()
        {
            self.in_flight_agent = Some(agent.clone());
            self.call(
                effects,
                Request::SetAgent { session: session.clone(), agent: agent.clone() },
                PendingCall::SetAgent { agent },
            );
        }
        if self.in_flight_model.is_none()
            && let Some(model) = self.queued_model.take()
        {
            self.in_flight_model = Some(model.clone());
            self.call(effects, Request::SetModel { session, model: model.clone() }, PendingCall::SetModel { model });
        }
    }

    fn return_prompt(&mut self, id: String, text: impl Into<PromptText>, effects: &mut Vec<Effect>) {
        if self.outbox.record_return(&id) {
            effects.push(Effect::Update(Update::PutBack { id, text: text.into() }));
        }
    }

    fn apply_outbox_actions(&mut self, actions: OutboxActions, effects: &mut Vec<Effect>) {
        if let Some(notice) = actions.notice {
            self.notice = Some(notice);
        }
        for (id, text) in actions.put_back {
            self.return_prompt(id, text, effects);
        }
        if self.connected
            && let Some(session) = self.session.clone()
        {
            let generation = self.generation;
            for id in actions.cancel_on_server {
                let ticket = self.call(
                    effects,
                    Request::CancelInbox { session: session.clone(), id: id.clone() },
                    PendingCall::CancelInbox { id: id.clone() },
                );
                self.outbox.mark_cancel_ticket(&id, ticket);
            }
            for id in actions.check_messages {
                let snapshot_seq = self.conversation.mutation_seq();
                let ticket = self.call(
                    effects,
                    Request::Message { session: session.clone(), id: id.clone() },
                    PendingCall::FetchMessage { generation, id: id.clone(), for_outbox_check: true, snapshot_seq },
                );
                self.outbox.mark_message_check_in_flight(&id, ticket);
            }
            if actions.check_inbox {
                self.refresh_inbox(session, effects);
            }
        }
    }

    fn ensure_gap_poll_scheduled(&mut self, now: Instant) {
        if self.gap_poll_at.is_none() && self.connected {
            self.gap_poll_at = Some(now + GAP_POLL_INTERVAL);
        }
    }

    fn is_main_session(&self, sid: Option<&str>) -> bool {
        matches!((self.session.as_deref(), sid), (Some(a), Some(b)) if a == b)
    }

    /// A tool call outlived its step or turn: its end event was missed. Read the history again
    /// (once at a time) so the call shows how it really ended.
    fn refresh_unsettled_tools(&mut self, effects: &mut Vec<Effect>) {
        if !self.connected {
            return;
        }
        // The read in flight may predate the end that was missed: one more read follows it.
        let generation = self.generation;
        if self
            .pending_calls
            .values()
            .any(|c| matches!(c, PendingCall::RefreshMessages { generation: g, .. } if *g == generation))
        {
            self.unsettled_again = true;
            return;
        }
        let Some(session) = self.session.clone() else { return };
        let snapshot_seq = self.conversation.mutation_seq();
        self.call(
            effects,
            Request::Messages { session, cursor: None },
            PendingCall::RefreshMessages { generation, snapshot_seq },
        );
    }

    /// Reads OpenCode's list of this session's running jobs, one read at a time
    /// (`PendingCall::Jobs` holds the [`jobs::Jobs::mark`] it was sent at).
    fn read_jobs(&mut self, effects: &mut Vec<Effect>) {
        if !self.connected || self.jobs_unsupported {
            return;
        }
        let generation = self.generation;
        if self.pending_calls.values().any(|c| matches!(c, PendingCall::Jobs { generation: g, .. } if *g == generation))
        {
            self.jobs_again = true;
            return;
        }
        let Some(session) = self.session.clone() else { return };
        let mark = self.jobs.mark();
        self.call(effects, Request::Jobs { session }, PendingCall::Jobs { generation, mark });
    }

    /// A running job must not outlive the evidence of its end. One in its call's foreground runs
    /// while the call does, and a direct shell whose call ended with the shell's exit has ended.
    /// Any other job is in the background, where OpenCode's list is the authority: it is read
    /// when a job gets there and at least every [`JOB_CHECK_INTERVAL`] while one runs there.
    fn reconcile_jobs(&mut self, now: Instant, effects: &mut Vec<Effect>) {
        // A Code Mode job whose run no call named: the script call that started with it.
        let unlinked: Vec<(String, i64)> = self
            .jobs
            .running()
            .filter(|j| j.script && j.call.is_none())
            .filter_map(|j| Some((j.id.clone(), j.started?)))
            .collect();
        for (run, started) in unlinked {
            let taken: Vec<&str> =
                self.jobs.all().iter().filter(|j| j.script).filter_map(|j| j.call.as_deref()).collect();
            if let Some(call) = self.conversation.script_call_near(started, &taken) {
                self.jobs.infer_call(&run, &call);
            }
        }
        let mut ask = false;
        // A reconnect left a shell Unknown; its call then said it moved to the background.
        let revived: Vec<String> = self
            .jobs
            .all()
            .iter()
            .filter(|j| !j.script && j.state == super::panels::ChildState::Unknown && !j.in_background())
            .filter(|j| {
                j.call.as_deref().and_then(|c| self.conversation.tool_call(c)).is_some_and(|t| {
                    t.is_settled()
                        && t.shell_status.as_deref() == Some("running")
                        && t.shell_id.as_deref().is_none_or(|s| s == j.id)
                })
            })
            .map(|j| j.id.clone())
            .collect();
        for id in revived {
            self.jobs.revive(false, &id);
        }
        let running: Vec<(bool, String)> = self.jobs.running().map(|j| (j.script, j.id.clone())).collect();
        for (script, id) in running {
            let Some(job) = self.jobs.all().iter().find(|j| j.script == script && j.id == id) else { continue };
            if in_foreground(&self.conversation, &self.jobs, job) {
                continue;
            }
            // The call's end speaks for this shell only when it is this shell's call (a provider
            // can reuse a call ID in a retried message).
            let ended = job
                .call
                .as_deref()
                .and_then(|c| self.conversation.tool_call(c))
                .filter(|t| t.shell_id.as_deref().is_none_or(|s| s == job.id))
                .and_then(|t| Some((t.shell_ended()?, t.completed_ms)));
            match ended {
                Some((failed, at)) if !script => {
                    let state =
                        if failed { super::panels::ChildState::Failed } else { super::panels::ChildState::Finished };
                    self.jobs.end_shell(&id, state, at);
                }
                _ => ask |= self.jobs.set_background(script, &id),
            }
        }
        if self.jobs_unsupported {
            self.jobs.forget_background();
        } else if ask {
            self.read_jobs(effects);
        }
        // Nothing in the background: nothing to check or retry.
        if !self.jobs.running().any(|j| j.in_background()) {
            (self.jobs_check_at, self.jobs_failures) = (None, 0);
        } else if self.jobs_check_at.is_none() {
            self.jobs_check_at = Some(now + JOB_CHECK_INTERVAL);
        }
    }

    fn record_seen_event(&mut self, id: &str) -> bool {
        if !self.seen_events.insert(id.to_owned()) {
            return false;
        }
        self.seen_event_order.push_back(id.to_owned());
        if self.seen_event_order.len() > MAX_SEEN_EVENT_IDS
            && let Some(old) = self.seen_event_order.pop_front()
        {
            self.seen_events.remove(&old);
        }
        true
    }

    fn dispatch_pending_actions(&mut self, effects: &mut Vec<Effect>) {
        let Some(session) = self.session.clone() else { return };
        if !self.connected {
            if let Some(cmd) = self.actions.take_unsent_command() {
                self.notice = Some(format!("Lost connection before /{} could be sent.", cmd.name));
                self.return_prompt(cmd.id, cmd.raw, effects);
            }
            return;
        }
        if let Some(reason) = self.sending_blocked_reason() {
            if let Some(cmd) = self.actions.take_unsent_command() {
                self.notice = Some(reason);
                self.return_prompt(cmd.id, cmd.raw, effects);
            }
            return;
        }
        if let Some(cmd) = self.actions.pending_command.as_mut()
            && !cmd.in_flight
        {
            cmd.in_flight = true;
            let name = cmd.name.clone();
            let text = cmd.text.clone();
            let raw = cmd.raw.clone();
            let id = cmd.id.clone();
            self.call(
                effects,
                Request::RunCommand { session, name: name.clone(), text },
                PendingCall::RunCommand { id, name, raw },
            );
        }
    }

    fn begin_revert_stage(
        &mut self,
        session: String,
        message_id: String,
        files: bool,
        restore_text: Option<PromptText>,
        effects: &mut Vec<Effect>,
    ) {
        if let Some(text) = &restore_text {
            self.actions.arm_put_back(message_id.clone(), text.clone());
        }
        self.actions.revert_busy = Some(RevertBusy::Staging { message_id: message_id.clone() });
        self.call(
            effects,
            Request::RevertStage { session, message_id: message_id.clone(), files },
            PendingCall::RevertStage { message_id, restore_text },
        );
    }

    fn maybe_continue_pending_revert(&mut self, effects: &mut Vec<Effect>) {
        if matches!(self.run, RunState::Running | RunState::Stopping) || self.actions.compaction.is_active() {
            return;
        }
        let Some(pending) = self.actions.pending_revert_stage.take() else {
            return;
        };
        if !pending.waiting_for_idle {
            return;
        }
        if !self.connected {
            self.actions.revert_busy = None;
            return;
        }
        let Some(session) = self.session.clone() else {
            self.actions.revert_busy = None;
            return;
        };
        self.begin_revert_stage(session, pending.message_id, pending.files, pending.restore_text, effects);
    }

    fn refresh_after_revert_change(&mut self, effects: &mut Vec<Effect>, include_session: bool) {
        if !self.connected {
            return;
        }
        let Some(session) = self.session.clone() else { return };
        let generation = self.generation;
        let snapshot_seq = self.conversation.mutation_seq();
        if include_session {
            self.refresh_session(effects);
        }
        self.call(
            effects,
            Request::Messages { session: session.clone(), cursor: None },
            PendingCall::RefreshMessages { generation, snapshot_seq },
        );
        self.refresh_inbox(session, effects);
    }

    fn resync_after_ambiguous_action(&mut self, effects: &mut Vec<Effect>) {
        if !self.connected {
            return;
        }
        self.session_metadata_unknown = true;
        self.refresh_after_revert_change(effects, true);
        self.refresh_active(effects);
    }

    fn note_revert_write_block(&mut self, result: &Result<Value, RequestError>, effects: &mut Vec<Effect>) {
        let Err(RequestError::Refused { tag, .. }) = result else { return };
        let Some(reason) = RevertWriteBlock::from_tag(tag) else { return };
        self.notice = Some(reason.message().to_owned());
        let refresh = match reason {
            RevertWriteBlock::Unverified => !self.session_sync_pending() && !self.actions.has_in_flight_revert(),
            RevertWriteBlock::Staged => self.actions.revert.is_none(),
            RevertWriteBlock::Changed => true,
        };
        if refresh {
            self.resync_after_ambiguous_action(effects);
        }
    }

    fn current_status(&mut self) -> Status {
        let revert = self.actions.revert.as_ref().map(|r| {
            let mut copy = r.clone();
            copy.hidden_messages = self.conversation.count_reverted_user_messages(&r.message_id);
            copy
        });
        Status {
            streaming: self.visible().streaming.clone(),
            link: self.link.clone(),
            run: self.run.clone(),
            retry: None,
            turn_number: self.turn_number,
            deleted: self.deleted,
            session: self.session.clone(),
            project: self.project.clone(),
            title: self.title.clone(),
            agent: self.agent.clone(),
            model: self.model.clone(),
            agents: self.agents.clone(),
            models: self.models.clone(),
            commands: self.actions.commands.clone(),
            native_limit: None,
            native_workflows: None,
            ask_deadlines: Vec::new(),
            native_goal: None,
            next_prompt: None,
            native_switch_waiting: false,
            native_reports: None,
            native_alert: None,
            native_sends_waiting: Vec::new(),
            native_sends_redo: Vec::new(),
            native_line: Vec::new(),
            native_handover_waiting: false,
            native_handover_writing: false,
            native_writing: false,
            native_model_unlisted: false,
            native_models_note: None,
            native_busy: None,
            client_commands: None,
            sessions: self.sessions.clone(),
            session_check: self.session_check.clone(),
            wrong_location: self.wrong_location,
            session_missing: self.session_missing,
            compaction: self.actions.compaction.clone(),
            revert,
            revert_busy: self.actions.revert_busy.clone(),
            outgoing: self
                .outbox
                .snapshot()
                .into_iter()
                .map(|mut o| {
                    // While a Send now goes its rows say so: held ones still, when nothing runs (an idle
                    // Send now stops nothing).
                    let idle_send_now =
                        self.send_now.as_ref().is_some_and(send_now::SendNow::idle) && self.run != RunState::Running;
                    if o.state == crate::opencode_chat::types::SendState::Queued
                        && ((self.holding() && self.send_now.is_none()) || idle_send_now)
                    {
                        o.state = crate::opencode_chat::types::SendState::Held;
                    }
                    o
                })
                .chain(self.actions.pending_command.as_ref().map(|cmd| crate::opencode_chat::types::Outgoing {
                    id: cmd.id.clone(),
                    text: cmd.raw.clone().into(),
                    state: crate::opencode_chat::types::SendState::Sending,
                }))
                .chain(self.pending_calls.values().filter_map(|call| match call {
                    PendingCall::Compact { id, raw } => Some(crate::opencode_chat::types::Outgoing {
                        id: id.clone(),
                        text: raw.clone().unwrap_or_else(|| "/compact".to_owned()).into(),
                        state: crate::opencode_chat::types::SendState::Sending,
                    }),
                    _ => None,
                }))
                .collect(),
            sending_now: self.send_now.is_some(),
            can_move_foreground: false,
            native_plan: None,
            answers: AnswerProgress {
                processed: self.answer_commands,
                succeeded: self.successful_answers.clone(),
                in_flight: self
                    .pending_calls
                    .values()
                    .filter_map(PendingCall::answer)
                    .map(|(kind, session, id)| (kind, session.to_owned(), id.to_owned()))
                    .collect(),
            },
            request_lists: self.asks.lists.clone(),
            asks: if self.wrong_location || self.session_sync_pending() { Vec::new() } else { self.asks.snapshot() },
            earlier_result: self.earlier_result,
            earlier_failed: self.earlier_failed,
            has_earlier: self
                .children
                .open
                .as_ref()
                .map_or_else(|| self.conversation.has_earlier(), |r| r.conversation.has_earlier()),
            loaded: self.children.open.as_ref().map_or(self.loaded, |r| r.loaded),
            history_failed: self.sync.as_ref().is_some_and(|sync| sync.history_failures >= HISTORY_ATTEMPTS),
            session_sync_pending: self.session_sync_pending(),
            notice: if self.wrong_location { Some(listing::WRONG_LOCATION.into()) } else { self.notice.clone() },
            acknowledged_operation: self.acknowledged_operation,
            activity: if self.run == RunState::Running && !self.wrong_location {
                self.conversation.activity(&self.jobs)
            } else {
                Default::default()
            },
            panels: {
                let mut panel = self.panels.snapshot();
                panel.viewing = self.children.open.as_ref().map(|r| r.id.clone());
                panel.child_error = self.children.open.as_ref().is_some_and(|r| r.error);
                if !self.wrong_location {
                    panel.children = self.children.snapshot(&self.asks);
                    panel.shells = self.conversation.shells(&self.jobs);
                    panel.workers = self.conversation.worker_runs();
                    // Interrupted history can retain the last running part indefinitely.
                    if self.run == RunState::Broken {
                        for shell in &mut panel.shells {
                            if shell.state.active() {
                                shell.state = super::panels::ChildState::Stopped;
                            }
                        }
                    }
                }
                panel
            },
        }
    }

    fn next_wake(&self) -> Option<Instant> {
        if self.session_missing || !self.connected {
            return None;
        }
        [
            self.read_retries.iter().map(|r| r.0).min(),
            self.children.open.as_ref().and_then(|r| r.poll_at),
            self.gap_poll_at,
            self.jobs_check_at,
            self.agents_retry_at,
            self.models_retry_at,
            self.planned_probe_retry_at,
            self.session_metadata_retry_at,
            self.sync.as_ref().and_then(|sync| sync.history_retry_at),
            self.asks.next_deadline(),
            self.outbox.next_deadline(),
            self.panels.next_deadline(),
            self.actions.next_deadline(),
            self.send_now.as_ref().and_then(send_now::SendNow::deadline),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn flush_updates(&mut self, effects: &mut Vec<Effect>) {
        if let Some(update) = self.visible().take_update() {
            effects.push(Effect::Update(update));
        }
        // A first prompt that definitely failed belongs in the composer. A lost
        // reply is still an outbox operation and must be reconciled under its ID.
        if let Some(id) = &self.handover_id {
            if let Some(pos) = self.outbox.entries.iter().position(|e| &e.id == id) {
                if let send::OutPhase::Failed(reason) = &self.outbox.entries[pos].phase {
                    self.notice = Some(reason.clone());
                    let entry = self.outbox.entries.remove(pos);
                    self.handover_id = None;
                    self.return_prompt(entry.id, entry.text, effects);
                }
            } else {
                self.handover_id = None;
            }
        }
        let status = self.current_status();
        if self.last_status.as_ref() != Some(&status) {
            self.last_status = Some(status.clone());
            effects.push(Effect::Update(Update::Status(Box::new(status))));
        }
        if let Some(wake) = self.next_wake()
            && self.scheduled_wake.is_none_or(|prev| wake < prev)
        {
            self.scheduled_wake = Some(wake);
            effects.push(Effect::WakeAt(wake));
        }
    }
}

impl Machine for Chat {
    fn write_location(&self) -> Option<(PathBuf, Option<String>)> {
        Some((self.folder.clone(), self.project.clone()))
    }

    fn validate_dispatch(&self, ticket: u64, request: &Request) -> Result<(), RequestError> {
        if self.wrong_location {
            return Err(RevertWriteBlock::Unverified.error());
        }
        // Only the current Send now's own interrupt may go, and only while it is still safe.
        if matches!(request, Request::InterruptResume { .. })
            && (self.send_now.as_ref().is_none_or(|s| s.ticket() != ticket) || self.send_now_unsafe().is_err())
        {
            return Err(RequestError::NotSent);
        }
        let Some((session, precondition)) = request.revert_precondition() else { return Ok(()) };
        if self.session_sync_pending()
            || self.session.as_deref() != Some(session)
            || (self.actions.has_in_flight_revert()
                && !matches!(request, Request::RevertClear { .. } | Request::RevertStage { .. }))
        {
            return Err(RevertWriteBlock::Unverified.error());
        }
        precondition.check(self.actions.revert.as_ref())
    }

    fn handle(&mut self, now: Instant, input: Input) -> Vec<Effect> {
        let mut effects = Vec::new();
        match input {
            Input::Connected { generation, version } => self.handle_connected(now, generation, version, &mut effects),
            Input::Link(link) => self.handle_link(link, &mut effects),
            Input::Event { generation, event } => {
                if self.unrelated_event(&event) {
                    return effects;
                }
                self.handle_event(now, generation, event, &mut effects);
            }
            Input::Reply { ticket, result } => self.handle_reply(now, ticket, result, &mut effects),
            Input::Command(cmd) => self.handle_command(now, cmd, &mut effects),
            Input::Tick => self.handle_tick(now, &mut effects),
            Input::Resync => self.handle_resync(),
            Input::MagicContextReply { seq, reply } => self.panels.apply_magic_reply(seq, reply),
        }
        let oldest_snapshot = self
            .pending_calls
            .values()
            .filter_map(|call| match call {
                PendingCall::SyncInbox { generation, sequence }
                | PendingCall::RefreshInbox { generation, sequence }
                    if *generation == self.generation =>
                {
                    Some(*sequence)
                }
                _ => None,
            })
            .chain(self.sync.as_ref().and_then(|sync| sync.inbox_snapshot.as_ref().map(|(sequence, _, _)| *sequence)))
            .min();
        self.outbox.prune_inbox_changes(oldest_snapshot);
        self.settle_send_now(now, &mut effects);
        self.drain_child_reads(&mut effects);
        self.flush_updates(&mut effects);
        effects
    }
}

fn inbox_items(mut body: Value) -> Option<Vec<Value>> {
    if let Value::Array(items) = if body.is_array() { body } else { body.get_mut("data")?.take() }
        && items.iter().all(|item| item.get("id").and_then(Value::as_str).is_some_and(|id| !id.is_empty()))
    {
        Some(items)
    } else {
        None
    }
}
