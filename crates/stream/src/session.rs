//! The state of one stream process, from the lines it wrote and the host's commands. No I/O: the
//! host feeds it [`Incoming`] lines, calls its commands, writes what [`Session::take_outbox`]
//! returns to the process, and acts on the [`Event`]s. All of Chat's "may I send, what is asked,
//! what runs" comes from here (docs/JSON-MODE.md, "The state machine").

use crate::wire::{Answer, Ask, Content, Incoming, Outgoing, Refusal, Request, TERMINAL_NO};
use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

/// A request of the host's without a reply in this time is reported once.
pub const REPLY_TIME: Duration = Duration::from_secs(5);
/// The same for a Stop.
pub const STOP_REPLY_TIME: Duration = Duration::from_secs(10);
/// The same for a rewind (restoring files can take a while).
pub const REWIND_REPLY_TIME: Duration = Duration::from_secs(20);
/// A reset without the next `system/init` in this time loses the session's identity.
pub const RESET_TIME: Duration = Duration::from_secs(10);
/// A message still not confirmed this long after the last line, with no turn open, is reported.
pub const UNCONFIRMED_TIME: Duration = Duration::from_secs(30);
/// How many timed-out requests are kept for a reply that comes late.
const LATE_KEPT: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Started; the `initialize` reply has not come.
    Starting,
    Idle,
    /// A turn runs.
    Turn,
    /// Something is asked (the turn waits for it).
    Asking,
    Compacting,
    /// A reset came; the next `system/init` names the new session.
    Resetting,
    /// stdin was closed; the process is on its way out.
    Leaving,
    Ended,
}

/// Why a message cannot be sent now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hold {
    /// Before the `initialize` reply: the message waits in the session and goes out after it.
    Starting,
    Resetting,
    Leaving,
    Ended,
    /// A line named another session: nothing more is sent.
    Identity,
    /// Something is asked; answer it first.
    Asked,
    /// A rewind is on its way: the conversation may be about to change under the message.
    Rewinding,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SentState {
    Written,
    Queued,
    Started,
}

/// A message of the host's not finished yet.
#[derive(Debug, Clone, PartialEq)]
pub struct Sent {
    pub uuid: String,
    /// The text as written, for putting it back into the box when a Stop cancels it.
    pub text: String,
    pub state: SentState,
    /// Reported as not confirmed (`Event::Unconfirmed`); waits for the user to dismiss it.
    pub unconfirmed: bool,
    /// It carried a picture (not put back into the box; the bubble says so).
    pub picture: bool,
    /// A cancel or a Send now for it is on its way: its bubble offers neither again.
    pub asked: bool,
    /// When it was written to the process (`None` while it is held at the start): Claude Code's
    /// confirmation is waited for from then.
    pub written: Option<Instant>,
    /// Switch wrote it by itself (a goal's reminder, a handover's message), not the user: it is
    /// not put back into the box when the process ends before it was taken.
    pub own: bool,
}

/// The open turn.
#[derive(Debug, Clone, PartialEq)]
pub struct Turn {
    /// The host's messages it answers (empty for a turn that started by itself).
    pub uuids: Vec<String>,
    pub began: Instant,
}

/// What the host should act on.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// The `initialize` reply came: the process is up.
    Ready {
        version: Option<String>,
    },
    /// A permission request or question arrived (it is in [`Session::asks`]).
    Asked {
        request_id: String,
    },
    /// A request was withdrawn by the CLI or dropped (a result, a Stop, a reset).
    AskGone {
        request_id: String,
    },
    /// A turn ended.
    TurnEnded {
        error: bool,
        reason: Option<String>,
    },
    /// A turn started that no message of the host's opened (a background task, another session).
    TurnByItself,
    /// After a reset the session is another: the host checks the new transcript's `derived-from`.
    Reset {
        old: Option<String>,
        new: String,
    },
    /// A line named another session than the tab's, outside a reset; or a reset whose new session
    /// never came. Nothing more is sent.
    IdentityLost {
        named: Option<String>,
    },
    /// The CLI wrote a request (or a turn's end) Chat could not read and so cannot answer or
    /// follow: the user is told (docs/JSON-MODE.md, "The state machine").
    Unreadable {
        name: String,
    },
    /// The CLI asked something Chat cannot answer; it was refused (`subtype`, the MCP server for
    /// an elicitation).
    Refused {
        subtype: String,
        server: Option<String>,
    },
    /// A request of the host's got no reply in time.
    NoReply {
        what: &'static str,
    },
    /// A reply to a request of the host's.
    Replied {
        request_id: String,
        what: &'static str,
        ok: bool,
    },
    /// A message Claude Code has not confirmed in time.
    Unconfirmed {
        uuid: String,
    },
    /// The CLI confirmed a message left its queue without running.
    MessageCancelled {
        uuid: String,
    },
    /// A Stop cancelled queued messages: their text goes back into the box (owner, Q9).
    PutBack {
        texts: Vec<String>,
        uuids: Vec<String>,
    },
    /// The title changed.
    Title(String),
    /// The destination accepted the host's in-place handover rename before its request expired.
    HandoverRenamed(ConfirmedRename),
    /// Claude Code's guess at the next prompt, at rest after a turn (never while a message of the
    /// host's is on its way: it would be about the turn before). Shown, never sent by itself.
    Suggestion(String),
    /// The transcript has new lines: read it now.
    Read,
    /// A tool the model called. `sub` means a subagent made the call.
    ToolCall {
        name: String,
        sub: bool,
    },
    /// This process launched an MCP task, as opposed to replaying an old transcript.
    McpStarted,
    /// What the newest `system/init` says of the claude.ai connectors (`missing`: any is not
    /// connected), when that changed.
    Connectors {
        missing: bool,
        state: ConnectorState,
    },
    /// Background tasks changed: read the side files now.
    Tasks,
    Compacting(bool),
    Ended {
        code: Option<i32>,
    },
    /// The reply to a rewind request ([`Session::rewind`]): `what` names which, `result` is the
    /// reply's `response` object or the error text.
    Rewound {
        request_id: String,
        what: &'static str,
        result: Result<serde_json::Value, String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfirmedRename {
    pub session: String,
    pub name: String,
    pub request_id: String,
}

/// What a `get_settings` request is called in [`Event::Replied`] and [`Event::NoReply`].
pub const SETTINGS: &str = "settings";

/// The mode requests are distinguished so a refused Auto can be skipped by the chip.
pub const AUTO_MODE: &str = "auto mode";
pub const PERMISSION_MODE: &str = "permission mode";

fn mode_request(mode: &str) -> &'static str {
    if mode == "auto" { AUTO_MODE } else { PERMISSION_MODE }
}

/// What a rewind request is called in [`Event::Rewound`] and [`Event::NoReply`].
pub const REWIND_PREVIEW: &str = "rewind preview";
pub const REWIND_FILES: &str = "rewind files";
pub const REWIND_CONVERSATION: &str = "rewind conversation";

#[derive(Debug, Clone)]
struct Pending {
    request_id: String,
    what: &'static str,
    deadline: Instant,
    handover_rename: Option<(String, String)>,
    /// For a Stop: the messages it may cancel.
    cancels: bool,
    /// For a Stop: the texts of the messages it may cancel, by uuid, kept here because Claude
    /// Code's `cancelled` frame comes before the Stop's reply (recorded: `stop.jsonl` lines 54-55)
    /// and takes the message out of `sent`.
    texts: Vec<(String, String)>,
    /// For a cancel or a Send now of one queued message: its uuid, and for a cancel its text, kept
    /// here because Claude Code's `cancelled` frame can come before the reply and take it out of
    /// `sent`.
    message: Option<(String, Option<String>)>,
    /// For a Stop: the requests of the main conversation its reply drops, those asked when it was
    /// sent and those that came while the turn it stops ran. A reply that comes late, after the
    /// next turn asked something, never drops that request unanswered (review, 2026-12-03).
    /// `None` (a recording's Stop): every request of the main conversation.
    asks: Option<Vec<String>>,
}

/// The state of one stream process.
#[derive(Debug)]
pub struct Session {
    phase: Phase,
    /// The tab's session: the id it was started with, then the one a reset moved it to.
    session: Option<String>,
    identity_lost: bool,
    /// The session the latest `system/init` named, when it was the tab's own.
    pub named: Option<String>,
    pub model: Option<String>,
    /// The newest "Set model to …" line `/model` printed, with a count that grows with each one.
    pub model_set: Option<(u64, String)>,
    /// A `system/init` came from this process.
    inited: bool,
    pub mode: Option<String>,
    /// Auto was refused because the settings turn it off (`error_code: auto_mode_settings`); a
    /// refusal for another reason (the model) does not set it. Cleared by a new session.
    pub auto_mode_refused: bool,
    /// The newest `get_settings` reply said `permissions.disableAutoMode`.
    pub auto_mode_disabled: bool,
    pub version: Option<String>,
    pub capabilities: Vec<String>,
    pub slash_commands: Vec<String>,
    pub terminal_slash_commands: Vec<String>,
    /// Server names and statuses from the most recent init. Never retain configuration.
    pub mcp_servers: Option<std::sync::Arc<[(String, String)]>>,
    pub mcp_pending: bool,
    /// The newest `system/init` listed claude.ai connectors (`claude.ai …` servers) that were not
    /// connected: their tools (artifacts among them) are missing from that turn.
    pub connectors_missing: bool,
    /// Why they were missing, worded per state by the window.
    pub connectors_state: ConnectorState,
    pub title: Option<String>,
    /// Claude Code's own Ultracode as the newest `get_settings` reply said: in effect, and
    /// whether it can be turned on (dynamic workflows on, a model that has it). `None` until a
    /// reply said it.
    pub ultracode: Option<bool>,
    pub ultracode_available: Option<bool>,
    /// The effort level the same reply says is applied (`applied.effort`).
    pub effort: Option<String>,
    asks: VecDeque<Ask>,
    sent: Vec<Sent>,
    /// Messages written while starting: they go out once the host accepted the version
    /// ([`Session::accept`]), never before.
    held: Vec<Outgoing>,
    /// The `initialize` reply came (the host is to accept or refuse its version).
    answered: bool,
    /// Requests of the host's whose time ran out: a reply that still comes is matched to them
    /// (the newest few).
    late: Vec<Pending>,
    turn: Option<Turn>,
    stopping: bool,
    background: BTreeMap<String, &'static str>,
    compacting: bool,
    reset_since: Option<Instant>,
    last_line: Option<Instant>,
    pending: Vec<Pending>,
    outbox: Vec<Outgoing>,
    next_request: u64,
    retry: Option<u32>,
    /// The newest `rate_limit_event` said the usage limit stopped the run: the reset it named
    /// (Unix seconds; 0 when it named none), its `rateLimitType`, and when it arrived (Unix
    /// seconds). Cleared by the next event that is not `rejected`.
    pub limit_rejected: Option<(i64, Option<String>, i64)>,
}

impl Session {
    /// A session about to start: `id` is the session it was launched with (a new session's id is
    /// chosen before the launch). The `initialize` request is in the outbox.
    pub fn new(id: Option<String>) -> Session {
        let mut s = Session::waiting(id);
        s.start(Instant::now());
        s
    }

    /// A session whose process has not started yet (a restored tab not shown, a folder waiting
    /// for the user's answer): nothing is in the outbox until [`Session::start`]. A message said
    /// meanwhile is held, as while starting.
    pub fn waiting(id: Option<String>) -> Session {
        Session {
            phase: Phase::Starting,
            session: id,
            identity_lost: false,
            named: None,
            model: None,
            model_set: None,
            inited: false,
            mode: None,
            auto_mode_refused: false,
            auto_mode_disabled: false,
            version: None,
            capabilities: Vec::new(),
            slash_commands: Vec::new(),
            terminal_slash_commands: Vec::new(),
            mcp_servers: None,
            mcp_pending: false,
            connectors_missing: false,
            connectors_state: ConnectorState::Fine,
            title: None,
            ultracode: None,
            ultracode_available: None,
            effort: None,
            asks: VecDeque::new(),
            sent: Vec::new(),
            held: Vec::new(),
            answered: false,
            late: Vec::new(),
            turn: None,
            stopping: false,
            background: BTreeMap::new(),
            compacting: false,
            reset_since: None,
            last_line: None,
            pending: Vec::new(),
            outbox: Vec::new(),
            next_request: 0,
            retry: None,
            limit_rejected: None,
        }
    }

    /// The process was started: the `initialize` request goes out (once).
    pub fn start(&mut self, now: Instant) {
        if self.phase == Phase::Starting
            && !self.answered
            && !self.pending.iter().chain(&self.late).any(|p| p.what == "initialize")
        {
            self.request_at(Request::Initialize, "initialize", REPLY_TIME * 6, now);
        }
    }

    /// A message the host wrote by other means (a recording's), noted as sent.
    /// Only after this process's `system/init`: what came before it (a resumed session's history,
    /// if it were replayed) says nothing of the model this launch runs on.
    fn note_model_set(&mut self, line: Option<String>) {
        if let Some(line) = line.filter(|_| self.inited) {
            let count = self.model_set.as_ref().map_or(1, |(n, _)| n + 1);
            self.model_set = Some((count, line));
        }
    }

    pub(crate) fn note_sent(&mut self, uuid: String, text: String) {
        self.sent.push(Sent {
            uuid,
            text,
            state: SentState::Written,
            unconfirmed: false,
            picture: false,
            asked: false,
            written: None,
            own: false,
        });
    }

    /// A request the host wrote by other means (a recording's, `body` its `request` object), noted
    /// as on its way under its own id, so that its reply is matched as one of the session's
    /// would be: a Stop's cancelled messages, a cancel's or a Send now's message, a rewind.
    pub(crate) fn note_request(&mut self, request_id: String, body: &serde_json::Value, now: Instant) {
        let text = |uuid: &str| self.sent.iter().find(|s| s.uuid.eq_ignore_ascii_case(uuid)).map(|s| s.text.clone());
        let uuid = body["message_uuid"].as_str().unwrap_or_default().to_owned();
        let (what, message) = match body["subtype"].as_str().unwrap_or_default() {
            "initialize" => ("initialize", None),
            "interrupt" if body["send_now"] == true => ("send now", Some((uuid, None))),
            "interrupt" => ("stop", None),
            "cancel_async_message" => {
                let put_back = text(&uuid);
                ("cancel a message", Some((uuid, put_back)))
            }
            "stop_task" => ("stop a task", None),
            "background_tasks" => ("run in background", None),
            "rewind_files" if body["dry_run"] == true => (REWIND_PREVIEW, None),
            "rewind_files" => (REWIND_FILES, None),
            "rewind_conversation" => (REWIND_CONVERSATION, None),
            "get_settings" => (SETTINGS, None),
            "set_permission_mode" => (mode_request(body["mode"].as_str().unwrap_or_default()), None),
            _ => ("request", None),
        };
        let cancels = what == "stop" && body["cancel_queued"] == true;
        let texts =
            if cancels { self.sent.iter().map(|s| (s.uuid.clone(), s.text.clone())).collect() } else { Vec::new() };
        self.pending.push(Pending {
            request_id,
            what,
            // A recording is replayed without timeouts.
            deadline: now + Duration::from_secs(86_400),
            handover_rename: None,
            cancels,
            texts,
            message,
            asks: None,
        });
    }

    /// The host checked the version the `initialize` reply named and takes it: the session is
    /// up, and what was said while starting is written now (never before the check).
    pub fn accept(&mut self, now: Instant) {
        self.accept_with(now, None);
    }

    /// [`Session::accept`], with a launch's first message of Switch's own (a handover's) written
    /// before what the user typed while starting: the handover's message opens the conversation
    /// (review, 2026-12-03: the user's message went first).
    pub fn accept_with(&mut self, now: Instant, first: Option<(String, Content)>) {
        if self.phase != Phase::Starting || !self.answered {
            return;
        }
        // A request that came while starting is asked now, as after a reset's init: the phase
        // says so, and `hold` holds the composer for the conversation's own.
        self.phase = if !self.asks.is_empty() {
            Phase::Asking
        } else if self.turn.is_some() {
            Phase::Turn
        } else {
            Phase::Idle
        };
        // The messages held while starting are the ones not written yet.
        let held_from = self.sent.iter().position(|s| s.written.is_none()).unwrap_or(self.sent.len());
        for s in self.sent.iter_mut().filter(|s| s.written.is_none()) {
            s.written = Some(now);
        }
        if let Some((uuid, content)) = first
            && !self.identity_lost
        {
            self.sent.insert(held_from, sent(uuid.clone(), &content, true, Some(now)));
            self.outbox.push(Outgoing::Say { uuid, content, pastes: Vec::new() });
        }
        self.outbox.append(&mut self.held);
    }

    /// `initialize` got no answer in its time (a late one still starts the session): a message is
    /// not held for it any more, it stays in the box (review, 2026-12-03: later Sends were held
    /// with no word).
    pub fn start_overdue(&self) -> bool {
        self.phase == Phase::Starting && !self.answered && self.late.iter().any(|p| p.what == "initialize")
    }

    /// The messages said while starting, taken back unsent (a version the host refuses, a start
    /// that got no answer): their texts, oldest first, for the box.
    pub fn take_held(&mut self) -> Vec<String> {
        let uuids: Vec<String> = self
            .held
            .drain(..)
            .filter_map(|o| match o {
                Outgoing::Say { uuid, .. } => Some(uuid),
                _ => None,
            })
            .collect();
        let texts = self.sent.iter().filter(|s| uuids.contains(&s.uuid) && !s.own).map(|s| s.text.clone()).collect();
        self.sent.retain(|s| !uuids.contains(&s.uuid));
        texts
    }

    /// The process wrote a line at `at` that the host did not hand over (a keep-alive, dropped in
    /// the reader): it is alive.
    pub fn heard(&mut self, at: Instant) {
        if self.last_line.is_none_or(|t| t < at) {
            self.last_line = Some(at);
        }
    }

    /// A line named another session, or the host found the session is not the tab's.
    pub fn identity_lost(&self) -> bool {
        self.identity_lost
    }

    /// The host found the session is not the tab's (a reset whose new transcript does not derive
    /// from the old one): nothing more is sent.
    pub fn lose_identity(&mut self) {
        self.identity_lost = true;
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn session(&self) -> Option<&str> {
        self.session.as_deref()
    }

    pub fn asks(&self) -> impl Iterator<Item = &Ask> {
        self.asks.iter()
    }

    pub fn ask(&self, request_id: &str) -> Option<&Ask> {
        self.asks.iter().find(|a| a.request_id == request_id)
    }

    pub fn sent(&self) -> &[Sent] {
        &self.sent
    }

    /// The messages waiting in Claude Code's queue, oldest first: written while a turn runs (or
    /// confirmed queued) and not started yet. Each is shown as a bubble until its turn takes it.
    pub fn queued(&self) -> impl Iterator<Item = &Sent> {
        let turn = self.turn.is_some();
        self.sent.iter().filter(move |s| match s.state {
            SentState::Queued => true,
            SentState::Written => turn,
            SentState::Started => false,
        })
    }

    /// Whether Send now may be offered: the running version lists it (`interrupt_send_now_v1`,
    /// known from the first `system/init`).
    pub fn can_send_now(&self) -> bool {
        crate::caps::Feature::SendNow.check(&self.capabilities).is_ok()
    }

    /// Takes one queued message back (`cancel_async_message`). Its text comes back as
    /// [`Event::PutBack`] once Claude Code says it was cancelled. `false` when the message is not
    /// waiting any more (a click on a bubble its turn already took sends nothing).
    pub fn cancel_message(&mut self, uuid: &str, now: Instant) -> bool {
        let Some(s) = self.waiting_message(uuid) else { return false };
        s.asked = true;
        let message = Some((s.uuid.clone(), Some(s.text.clone())));
        let message_uuid = s.uuid.clone();
        self.request(Request::CancelMessage { message_uuid }, now);
        if let Some(p) = self.pending.last_mut() {
            p.message = message;
        }
        true
    }

    /// Hands one queued message in now (`interrupt` with `send_now`; Stage 0: Claude Code ends the
    /// running step and the message runs next as its own turn). Only that message: the others stay
    /// queued. `false` when it is not waiting any more or the version does not offer it.
    pub fn send_now(&mut self, uuid: &str, now: Instant) -> bool {
        if !self.can_send_now() {
            return false;
        }
        let Some(s) = self.waiting_message(uuid) else { return false };
        s.asked = true;
        let message_uuid = s.uuid.clone();
        self.request(Request::SendNow { message_uuid: message_uuid.clone() }, now);
        if let Some(p) = self.pending.last_mut() {
            p.message = Some((message_uuid, None));
        }
        true
    }

    fn waiting_message(&mut self, uuid: &str) -> Option<&mut Sent> {
        if self.hold().is_some_and(|h| h != Hold::Asked) {
            return None;
        }
        let turn = self.turn.is_some();
        // Switch's own messages are not the user's to take back or hurry: their bubbles offer
        // neither (review, 2026-12-03).
        self.sent.iter_mut().find(|s| {
            s.uuid.eq_ignore_ascii_case(uuid)
                && !s.own
                && !s.asked
                && (s.state == SentState::Queued || s.state == SentState::Written && turn)
        })
    }

    pub fn turn(&self) -> Option<&Turn> {
        self.turn.as_ref()
    }

    pub fn stopping(&self) -> bool {
        self.stopping
    }

    pub fn background_hold(&self) -> Option<&'static str> {
        self.background.values().next().copied()
    }

    /// A late Stop reply may still put cancelled messages back in the box.
    pub fn awaiting_stop_text(&self) -> bool {
        self.pending.iter().chain(&self.late).any(|p| p.cancels && !p.texts.is_empty())
    }

    pub fn retrying(&self) -> Option<u32> {
        self.retry
    }

    pub fn has_capability(&self, name: &str) -> bool {
        self.capabilities.iter().any(|c| c == name)
    }

    /// Lines to write to the process, oldest first.
    pub fn take_outbox(&mut self) -> Vec<Outgoing> {
        std::mem::take(&mut self.outbox)
    }

    /// Whether the mode chip skips Auto: the settings turn it off, by a refusal or by
    /// `get_settings`.
    pub fn skips_auto(&self) -> bool {
        self.auto_mode_refused || self.auto_mode_disabled
    }

    /// No turn, nothing sent and unfinished, nothing asked, phase idle. Sleep, a move, an automatic
    /// handover and goals wait for it.
    pub fn at_rest(&self) -> bool {
        self.phase == Phase::Idle
            && self.turn.is_none()
            && self.sent.is_empty()
            && self.asks.is_empty()
            && !self.rewinding()
    }

    /// A rewind request of the host's has not been answered yet. One whose time ran out still
    /// counts until its late reply or the process's end, as Claude Code may still be restoring
    /// files or cutting the conversation; a preview (a dry run) changes nothing, so it counts only
    /// while in time.
    pub fn rewinding(&self) -> bool {
        self.pending.iter().any(|p| is_rewind(p.what))
            || self.late.iter().any(|p| matches!(p.what, REWIND_FILES | REWIND_CONVERSATION))
    }

    /// A rewind request (`rewind_files`, `rewind_conversation`), only at rest: never while a turn
    /// runs, something is asked or sent and unfinished, or another rewind is on its way. Its reply
    /// comes as [`Event::Rewound`]. `None` when it was not written.
    pub fn rewind(&mut self, body: Request, now: Instant) -> Option<String> {
        let rewind = matches!(body, Request::RewindFiles { .. } | Request::RewindConversation { .. });
        if !rewind || !self.at_rest() || self.identity_lost {
            return None;
        }
        Some(self.request(body, now))
    }

    /// Why a message cannot go now, if it cannot.
    pub fn hold(&self) -> Option<Hold> {
        if self.identity_lost {
            return Some(Hold::Identity);
        }
        match self.phase {
            Phase::Starting => Some(Hold::Starting),
            Phase::Resetting => Some(Hold::Resetting),
            Phase::Leaving => Some(Hold::Leaving),
            Phase::Ended => Some(Hold::Ended),
            Phase::Asking if self.asks.iter().any(|a| a.agent_id.is_none()) => Some(Hold::Asked),
            _ if self.rewinding() => Some(Hold::Rewinding),
            _ => None,
        }
    }

    /// A user message with the host's uuid. While starting it is held and goes out after the
    /// `initialize` reply; otherwise it is written now, also during a turn (Claude Code queues
    /// it). Refused only for the holds of [`Session::hold`] other than starting.
    pub fn say(&mut self, uuid: String, content: Content, now: Instant) -> Result<(), Hold> {
        self.say_as(uuid, content, Vec::new(), now, false)
    }

    /// [`Session::say`] for a message that holds long pastes, each as it stands in its text.
    pub fn say_pasted(
        &mut self,
        uuid: String,
        content: Content,
        pastes: Vec<String>,
        now: Instant,
    ) -> Result<(), Hold> {
        self.say_as(uuid, content, pastes, now, false)
    }

    /// [`Session::say`] for a message Switch writes by itself (a goal's reminder, a handover's
    /// step): the same, but never put back into the user's box.
    pub fn say_own(&mut self, uuid: String, content: Content, now: Instant) -> Result<(), Hold> {
        self.say_as(uuid, content, Vec::new(), now, true)
    }

    fn say_as(
        &mut self,
        uuid: String,
        content: Content,
        pastes: Vec<String>,
        now: Instant,
        own: bool,
    ) -> Result<(), Hold> {
        match self.hold() {
            Some(Hold::Starting) if self.start_overdue() => return Err(Hold::Starting),
            None | Some(Hold::Starting) => {}
            Some(hold) => return Err(hold),
        }
        let written = (self.phase != Phase::Starting).then_some(now);
        self.sent.push(sent(uuid.clone(), &content, own, written));
        let out = Outgoing::Say { uuid, content, pastes };
        if self.phase == Phase::Starting {
            self.held.push(out);
        } else {
            self.outbox.push(out);
        }
        Ok(())
    }

    /// Stop: ends only the turn (owner, Q10), names its messages so it cannot hit the next turn,
    /// spares background agents and workflows, and cancels queued messages, whose text goes back
    /// into the box (owner, Q9). `None` when no turn runs.
    pub fn stop(&mut self, now: Instant) -> Option<String> {
        if self.turn.is_none() && !self.sent.iter().any(|s| s.state != SentState::Written) || self.stopping {
            return None;
        }
        let turn = self.turn.as_ref().map(|t| t.uuids.clone()).unwrap_or_default();
        self.stopping = true;
        let id = self.request_at(
            Request::Interrupt { turn, spare_background: true, cancel_queued: true },
            "stop",
            STOP_REPLY_TIME,
            now,
        );
        // Only the user's own texts come back into the box; Switch's are cancelled, not given back.
        let texts = self.sent.iter().filter(|s| !s.own).map(|s| (s.uuid.clone(), s.text.clone())).collect();
        let asks = self.asks.iter().filter(|a| a.agent_id.is_none()).map(|a| a.request_id.clone()).collect();
        if let Some(p) = self.pending.last_mut() {
            p.cancels = true;
            p.texts = texts;
            p.asks = Some(asks);
        }
        Some(id)
    }

    /// Any other request of the host's; its id.
    pub fn request(&mut self, body: Request, now: Instant) -> String {
        let what = match &body {
            Request::Initialize => "initialize",
            Request::Interrupt { .. } => "stop",
            Request::SendNow { .. } => "send now",
            Request::CancelMessage { .. } => "cancel a message",
            Request::StopTask { .. } => "stop a task",
            Request::BackgroundTasks { .. } => "run in background",
            Request::SetPermissionMode { mode } => mode_request(mode),
            Request::SetModel { .. } => "model",
            Request::RenameSession { .. } => "rename",
            Request::McpStatus => "MCP status",
            Request::GetSettings => SETTINGS,
            Request::RewindFiles { dry_run: true, .. } => REWIND_PREVIEW,
            Request::RewindFiles { .. } => REWIND_FILES,
            Request::RewindConversation { .. } => REWIND_CONVERSATION,
        };
        let time = match what {
            "stop" => STOP_REPLY_TIME,
            _ if is_rewind(what) => REWIND_REPLY_TIME,
            _ => REPLY_TIME,
        };
        self.request_at(body, what, time, now)
    }

    /// Keep the destination and requested name on this request alone. Title notifications have
    /// no request id and can also come from the user or automatic naming.
    pub fn rename_for_handover(&mut self, session: &str, name: &str, now: Instant) {
        self.request(Request::RenameSession { title: name.to_owned() }, now);
        self.pending.last_mut().expect("just requested").handover_rename = Some((session.to_owned(), name.to_owned()));
    }

    fn request_at(&mut self, body: Request, what: &'static str, time: Duration, now: Instant) -> String {
        self.next_request += 1;
        let request_id = format!("cs-{}", self.next_request);
        self.pending.push(Pending {
            request_id: request_id.clone(),
            what,
            deadline: now + time,
            handover_rename: None,
            cancels: false,
            texts: Vec::new(),
            message: None,
            asks: None,
        });
        self.outbox.push(Outgoing::Request { request_id: request_id.clone(), body });
        request_id
    }

    /// Allow the request as asked; `grant`: the suggestions the user picked, by index. `false`
    /// when it is no longer asked (a click on a dropped card sends nothing).
    pub fn allow(&mut self, request_id: &str, grant: &[usize]) -> bool {
        let Some(at) = self.asks.iter().position(|a| a.request_id == request_id && a.unreadable.is_none()) else {
            return false;
        };
        let ask = self.asks.remove(at).expect("found");
        let grant = grant.iter().filter_map(|&i| ask.suggestions.get(i)).map(|s| s.raw().clone()).collect();
        self.outbox
            .push(Outgoing::Answer { request_id: ask.request_id, answer: Answer::Allow { input: ask.input, grant } });
        self.after_answer();
        true
    }

    /// Allow with another input (a question's answers). `false` when it is no longer asked.
    pub fn allow_with(&mut self, request_id: &str, input: crate::wire::Raw) -> bool {
        let Some(at) = self.asks.iter().position(|a| a.request_id == request_id && a.unreadable.is_none()) else {
            return false;
        };
        let ask = self.asks.remove(at).expect("found");
        self.outbox
            .push(Outgoing::Answer { request_id: ask.request_id, answer: Answer::Allow { input, grant: Vec::new() } });
        self.after_answer();
        true
    }

    /// Deny. Without a reason: exactly what the terminal's "No" sends, and the turn stops
    /// (owner, Q11). With one: the user's text, as typed, and the turn goes on.
    pub fn deny(&mut self, request_id: &str, reason: Option<&str>) -> bool {
        let Some(at) = self.asks.iter().position(|a| a.request_id == request_id) else { return false };
        let ask = self.asks.remove(at).expect("found");
        let answer = match reason {
            Some(text) if !text.trim().is_empty() => Answer::Deny { message: text.to_owned(), interrupt: false },
            // Only this request is answered: an interrupt would end the turn and its running
            // subagents, which is Stop's job (owner, 2026-12-07).
            _ => Answer::Deny { message: TERMINAL_NO.to_owned(), interrupt: false },
        };
        self.outbox.push(Outgoing::Answer { request_id: ask.request_id, answer });
        self.after_answer();
        true
    }

    pub fn decline_on_close(&mut self) -> bool {
        let declined = !self.asks.is_empty();
        self.outbox.extend(
            self.asks.drain(..).map(|ask| Outgoing::Answer { request_id: ask.request_id, answer: Answer::TabClosed }),
        );
        declined
    }

    fn after_answer(&mut self) {
        if self.phase == Phase::Asking && self.asks.is_empty() {
            self.phase = if self.turn.is_some() { Phase::Turn } else { Phase::Idle };
        }
    }

    /// The user dismissed "Claude Code did not confirm this message".
    pub fn dismiss_unconfirmed(&mut self, uuid: &str) {
        self.sent.retain(|s| !(s.uuid == uuid && s.unconfirmed));
    }

    /// stdin is being closed.
    pub fn leave(&mut self) {
        if self.phase != Phase::Ended {
            self.phase = Phase::Leaving;
        }
    }

    /// The process ended. Everything asked is dropped. What the user said that Claude Code had
    /// not taken yet (held while starting, written but not started, queued) comes back into the
    /// box: a message is never lost with the process (review, 2026-12-03). One a turn started
    /// with is in the conversation already; Switch's own messages are not the user's to send.
    pub fn ended(&mut self, code: Option<i32>) -> Vec<Event> {
        let mut events: Vec<Event> = self.asks.drain(..).map(|a| Event::AskGone { request_id: a.request_id }).collect();
        let was_ended = self.phase == Phase::Ended;
        self.phase = Phase::Ended;
        self.turn = None;
        self.stopping = false;
        self.pending.clear();
        self.late.clear();
        self.held.clear();
        let (uuids, texts): (Vec<_>, Vec<_>) =
            self.untaken_messages().map(|s| (s.uuid.clone(), s.text.clone())).unzip();
        self.sent.clear();
        if !texts.is_empty() && !was_ended {
            events.push(Event::PutBack { texts, uuids });
        }
        events.push(Event::Ended { code });
        events
    }

    /// The texts of the user's messages Claude Code has not taken yet, oldest first: held while
    /// starting, written and not started, or queued. What the box gets back when the process ends,
    /// and what a saved tab keeps of them before its end cancels them (review 2, 2026-12-03: quitting
    /// lost them). Not one a turn took (it is in the conversation), not Switch's own, not an empty
    /// text (a picture alone).
    pub fn untaken(&self) -> Vec<String> {
        self.untaken_messages().map(|s| s.text.clone()).collect()
    }

    fn untaken_messages(&self) -> impl Iterator<Item = &Sent> {
        self.sent.iter().filter(|s| !s.own && s.state != SentState::Started && !s.text.is_empty())
    }

    /// Timeouts: requests without a reply, a reset without its init, messages not confirmed.
    pub fn tick(&mut self, now: Instant) -> Vec<Event> {
        let mut events = Vec::new();
        let (late, keep): (Vec<Pending>, Vec<Pending>) = self.pending.drain(..).partition(|p| now >= p.deadline);
        self.pending = keep;
        for p in late {
            events.push(Event::NoReply { what: p.what });
            // Usable again: Stop may be pressed again, the bubble offers its controls again.
            if p.what == "stop" && !self.pending.iter().any(|q| q.what == "stop") {
                self.stopping = false;
            }
            if let Some((uuid, _)) = &p.message
                && let Some(s) = self.sent.iter_mut().find(|s| s.uuid.eq_ignore_ascii_case(uuid))
            {
                s.asked = false;
            }
            self.late.push(p);
        }
        // The oldest go first, a rewind last: it holds the tab until its reply comes.
        while self.late.len() > LATE_KEPT {
            let at = self.late.iter().position(|p| !matches!(p.what, REWIND_FILES | REWIND_CONVERSATION));
            self.late.remove(at.unwrap_or(0));
        }
        if self.phase == Phase::Resetting && self.reset_since.is_some_and(|t| now >= t + RESET_TIME) {
            self.reset_since = None;
            self.identity_lost = true;
            self.phase = if self.turn.is_some() { Phase::Turn } else { Phase::Idle };
            events.push(Event::IdentityLost { named: None });
        }
        if self.turn.is_none() && !matches!(self.phase, Phase::Starting | Phase::Ended) {
            // Counted from the send, or from the last sign of life after it.
            let last = self.last_line;
            for s in self.sent.iter_mut().filter(|s| !s.unconfirmed) {
                let Some(written) = s.written else { continue };
                let since = last.map_or(written, |l| l.max(written));
                if now >= since + UNCONFIRMED_TIME {
                    s.unconfirmed = true;
                    events.push(Event::Unconfirmed { uuid: s.uuid.clone() });
                }
            }
        }
        events
    }

    /// A line from the process.
    pub fn feed(&mut self, line: Incoming, now: Instant) -> Vec<Event> {
        let mut events = Vec::new();
        // Any line is a sign of life, a keep-alive too.
        self.last_line = Some(now);
        self.check_identity(&line, &mut events);
        match line {
            Incoming::Init(init) => {
                if self.phase == Phase::Resetting {
                    let old = self.session.clone();
                    self.reset_since = None;
                    if old.as_deref() != Some(init.session_id.as_str()) {
                        self.auto_mode_refused = false;
                        self.title = None;
                        events.push(Event::Reset { old, new: init.session_id.clone() });
                    }
                    self.session = Some(init.session_id.clone());
                    // A request that came during the reset is asked now.
                    self.phase = if self.asks.is_empty() { Phase::Idle } else { Phase::Asking };
                } else if self.session.is_none() {
                    self.session = Some(init.session_id.clone());
                }
                if !self.identity_lost
                    && self.session.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(&init.session_id))
                {
                    self.named = Some(init.session_id.clone());
                }
                self.model = init.model.or(self.model.take());
                self.mode = init.permission_mode.or(self.mode.take());
                self.version = init.version.or(self.version.take());
                self.inited = true;
                self.capabilities = init.capabilities;
                self.slash_commands = init.slash_commands;
                self.terminal_slash_commands = init.terminal_slash_commands;
                self.mcp_pending = init.mcp_servers.iter().any(|(_, s)| s == "pending");
                let state = connectors_state(&init.mcp_servers);
                self.mcp_servers = Some(init.mcp_servers.clone().into());
                let missing = state != ConnectorState::Fine;
                if state != self.connectors_state {
                    self.connectors_missing = missing;
                    self.connectors_state = state;
                    events.push(Event::Connectors { missing, state });
                }
                self.open_turn(&init.user_message_uuids, now, &mut events);
            }
            Incoming::Status(status) => {
                if let Some(mode) = status.permission_mode {
                    self.mode = Some(mode);
                }
                let compacting = status.status.as_deref() == Some("compacting");
                if compacting != self.compacting {
                    self.compacting = compacting;
                    events.push(Event::Compacting(compacting));
                }
                if self.turn.is_some() || compacting {
                    self.open_turn(&[], now, &mut events);
                }
                if compacting && self.phase == Phase::Turn {
                    self.phase = Phase::Compacting;
                } else if !compacting && self.phase == Phase::Compacting {
                    self.phase = Phase::Turn;
                }
            }
            Incoming::Assistant(note) => {
                self.open_turn(&note.user_message_uuids, now, &mut events);
                self.retry = None;
                let sub = note.parent_tool_use_id.is_some();
                events.extend(note.tool_uses.into_iter().map(|(_, name)| Event::ToolCall { name, sub }));
                events.push(Event::Read);
            }
            Incoming::User(note) => {
                if note.parent_tool_use_id.is_none() {
                    self.note_model_set(note.model_set);
                }
                if note.mcp_start && !note.is_replay {
                    events.push(Event::McpStarted);
                }
                events.push(Event::Read);
            }
            Incoming::Result(result) => {
                for uuid in &result.user_message_uuids {
                    self.sent.retain(|s| !s.uuid.eq_ignore_ascii_case(uuid));
                }
                self.turn = None;
                self.stopping = false;
                self.retry = None;
                self.compacting = false;
                self.drop_main_asks(&mut events);
                if !matches!(self.phase, Phase::Resetting | Phase::Leaving | Phase::Ended | Phase::Starting) {
                    self.phase = if self.asks.is_empty() { Phase::Idle } else { Phase::Asking };
                }
                events.push(Event::TurnEnded { error: result.is_error, reason: result.terminal_reason });
                events.push(Event::Read);
            }
            Incoming::Reset(_) => {
                self.drop_main_asks(&mut events);
                // Only a running session resets. Starting, nothing was said yet; leaving or ended,
                // the tab is on its way out and must stay so (review, 2026-12-03: a reset turned a
                // leaving tab into one that lost its identity 10 s later). A new id that follows
                // is then another session's, and stops sending, never good news.
                if matches!(
                    self.phase,
                    Phase::Idle | Phase::Turn | Phase::Asking | Phase::Compacting | Phase::Resetting
                ) {
                    self.phase = Phase::Resetting;
                    self.reset_since = Some(now);
                }
            }
            Incoming::Lifecycle(l) => {
                if l.is_final() {
                    self.sent.retain(|s| !s.uuid.eq_ignore_ascii_case(&l.command_uuid));
                    if matches!(l.state.as_str(), "cancelled" | "discarded") {
                        events.push(Event::MessageCancelled { uuid: l.command_uuid });
                    }
                } else if let Some(s) = self.sent.iter_mut().find(|s| s.uuid.eq_ignore_ascii_case(&l.command_uuid)) {
                    s.state = match l.state.as_str() {
                        "started" => SentState::Started,
                        _ => SentState::Queued,
                    };
                } else if l.state == "started" && self.turn.is_none() {
                    // A message from elsewhere (another session's) opens a turn the host did not.
                    self.open_turn(&[], now, &mut events);
                }
            }
            Incoming::Compacted => events.push(Event::Read),
            Incoming::TitleChanged(title) => {
                self.title = Some(title.clone());
                events.push(Event::Title(title));
            }
            Incoming::TasksChanged => events.push(Event::Tasks),
            Incoming::Task(note) => {
                if note.subtype == "task_started" && note.task_type.as_deref() == Some("mcp_task") {
                    events.push(Event::McpStarted);
                }
                if let Some(id) = note.task_id {
                    if matches!(note.subtype.as_str(), "task_notification" | "task_updated")
                        && matches!(
                            note.status.as_deref(),
                            Some(
                                "completed"
                                    | "failed"
                                    | "finished"
                                    | "error"
                                    | "stopped"
                                    | "killed"
                                    | "cancelled"
                                    | "canceled"
                            )
                        )
                    {
                        self.background.remove(&id);
                    } else if note.backgrounded {
                        let why = match note.task_type.as_deref() {
                            Some("local_bash") => "a background shell runs",
                            Some("local_agent") => "a subagent runs",
                            _ => "a background task has not reported",
                        };
                        self.background.entry(id).or_insert(why);
                    }
                }
                events.push(Event::Tasks);
            }
            Incoming::Suggestion(text) => {
                if self.turn.is_none() && self.sent.is_empty() {
                    events.push(Event::Suggestion(text));
                }
            }
            Incoming::ApiRetry { attempt } => self.retry = Some(attempt),
            Incoming::RateLimit { rejected_until, kind } => {
                let arrived = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs() as i64);
                self.limit_rejected = rejected_until.map(|r| (r, kind, arrived));
            }
            Incoming::LocalCommand(model_set) => {
                self.note_model_set(model_set);
                events.push(Event::Read);
            }
            Incoming::Quiet | Incoming::Unknown { .. } => {}
            Incoming::Ask(ask) => {
                let request_id = ask.request_id.clone();
                if self.stopping && ask.agent_id.is_none() {
                    self.note_stopped_ask(&request_id);
                }
                self.asks.push_back(*ask);
                if !matches!(self.phase, Phase::Ended | Phase::Leaving | Phase::Resetting | Phase::Starting) {
                    self.phase = Phase::Asking;
                }
                events.push(Event::Asked { request_id });
            }
            Incoming::Request { request_id, subtype, server } => {
                let how = if subtype == "elicitation" { Refusal::Decline } else { Refusal::Unsupported };
                self.outbox.push(Outgoing::Refuse { request_id, how });
                events.push(Event::Refused { subtype, server });
            }
            Incoming::CancelAsk { request_id } => {
                if self.asks.iter().any(|a| a.request_id == request_id) {
                    self.asks.retain(|a| a.request_id != request_id);
                    self.after_answer();
                    events.push(Event::AskGone { request_id });
                }
            }
            Incoming::Reply(reply) => self.replied(reply, now, &mut events),
            Incoming::Malformed { name, why } => {
                if let Some(request_id) = name.strip_prefix("control_request/can_use_tool ") {
                    // A request Chat could not read: offered only Deny, never allowed.
                    if self.stopping {
                        self.note_stopped_ask(request_id);
                    }
                    let ask = Ask::unreadable(request_id.to_owned(), why);
                    self.asks.push_back(ask);
                    // As for a readable one: a reset's wait (or a start, or the end) goes on.
                    if !matches!(self.phase, Phase::Ended | Phase::Leaving | Phase::Resetting | Phase::Starting) {
                        self.phase = Phase::Asking;
                    }
                    events.push(Event::Asked { request_id: request_id.to_owned() });
                } else if name == "result" {
                    // A turn's end Chat could not read is still its end, as an error: the turn
                    // would otherwise run for ever. Its names were not read, so the messages the
                    // turn itself took are closed (they are in the conversation); one still
                    // queued waits for its confirmation as any other. Left open, they kept the
                    // tab from ever being at rest (review 2, 2026-12-03).
                    if let Some(turn) = self.turn.take() {
                        self.sent.retain(|s| {
                            s.state != SentState::Started && !turn.uuids.iter().any(|u| u.eq_ignore_ascii_case(&s.uuid))
                        });
                    }
                    self.stopping = false;
                    self.retry = None;
                    self.compacting = false;
                    self.drop_main_asks(&mut events);
                    if !matches!(self.phase, Phase::Resetting | Phase::Leaving | Phase::Ended | Phase::Starting) {
                        self.phase = if self.asks.is_empty() { Phase::Idle } else { Phase::Asking };
                    }
                    events.push(Event::TurnEnded { error: true, reason: Some("unreadable".into()) });
                    events.push(Event::Unreadable { name });
                } else if name.starts_with("control_request") {
                    // A request without an id cannot be answered, so the turn may wait for it.
                    events.push(Event::Unreadable { name });
                }
            }
        }
        events
    }

    fn check_identity(&mut self, line: &Incoming, events: &mut Vec<Event>) {
        let (Some(named), Some(ours)) = (line.session(), self.session.as_deref()) else { return };
        if named.eq_ignore_ascii_case(ours) || self.phase == Phase::Resetting {
            return;
        }
        // The `result` of a `/clear` names the new session, after the init that moved us there.
        if !self.identity_lost {
            self.identity_lost = true;
            events.push(Event::IdentityLost { named: Some(named.to_owned()) });
        }
    }

    fn open_turn(&mut self, uuids: &[String], now: Instant, events: &mut Vec<Event>) {
        match &mut self.turn {
            Some(turn) => {
                for u in uuids {
                    if !turn.uuids.iter().any(|t| t.eq_ignore_ascii_case(u)) {
                        turn.uuids.push(u.clone());
                    }
                }
            }
            None => {
                if uuids.is_empty() {
                    events.push(Event::TurnByItself);
                }
                self.turn = Some(Turn { uuids: uuids.to_vec(), began: now });
            }
        }
        for u in uuids {
            if let Some(s) = self.sent.iter_mut().find(|s| s.uuid.eq_ignore_ascii_case(u)) {
                s.state = SentState::Started;
            }
        }
        if matches!(self.phase, Phase::Idle) {
            self.phase = Phase::Turn;
        }
    }

    /// A request of the main conversation that came while a Stop is on its way: its turn is the
    /// one stopped, so the Stop's reply drops it. Only the newest Stop on its way: an older one,
    /// timed out and kept for a late reply, stopped an earlier turn, and its reply must not drop
    /// this one (review 2, 2026-12-03).
    fn note_stopped_ask(&mut self, request_id: &str) {
        if let Some(asks) = self.pending.iter_mut().rev().find(|p| p.cancels).and_then(|p| p.asks.as_mut()) {
            asks.push(request_id.to_owned());
        }
    }

    /// Drops the requests of the main conversation named in `named` (a Stop's), and no other.
    fn drop_asks_named(&mut self, named: &[String], events: &mut Vec<Event>) {
        let (gone, kept): (VecDeque<Ask>, VecDeque<Ask>) =
            self.asks.drain(..).partition(|a| a.agent_id.is_none() && named.contains(&a.request_id));
        self.asks = kept;
        events.extend(gone.into_iter().map(|a| Event::AskGone { request_id: a.request_id }));
    }

    fn drop_main_asks(&mut self, events: &mut Vec<Event>) {
        let (main, agents): (VecDeque<Ask>, VecDeque<Ask>) = self.asks.drain(..).partition(|a| a.agent_id.is_none());
        self.asks = agents;
        events.extend(main.into_iter().map(|a| Event::AskGone { request_id: a.request_id }));
    }

    fn replied(&mut self, reply: crate::wire::Reply, now: Instant, events: &mut Vec<Event>) {
        // A reply after its time ran out is still the reply to that request.
        let p = if let Some(at) = self.pending.iter().position(|p| p.request_id == reply.request_id) {
            self.pending.remove(at)
        } else if let Some(at) = self.late.iter().position(|p| p.request_id == reply.request_id) {
            self.late.remove(at)
        } else {
            return;
        };
        if is_rewind(p.what) {
            events.push(Event::Rewound { request_id: reply.request_id, what: p.what, result: reply.result });
            return;
        }
        let ok = reply.result.is_ok();
        if let Some((session, name)) = p.handover_rename
            && ok
            && now < p.deadline
            && !self.identity_lost
            && self.phase != Phase::Resetting
            && self.session() == Some(&session)
        {
            events.push(Event::HandoverRenamed(ConfirmedRename {
                session,
                name,
                request_id: reply.request_id.clone(),
            }));
        }
        if p.what == AUTO_MODE {
            self.auto_mode_refused = !ok && reply.error_code.as_deref() == Some("auto_mode_settings");
        }
        if p.what == SETTINGS
            && let Ok(v) = &reply.result
        {
            let applied = &v["applied"];
            self.ultracode = applied["ultracode"].as_bool();
            self.ultracode_available = applied["ultracodeAvailable"].as_bool();
            self.effort = applied["effort"].as_str().map(str::to_owned);
            self.auto_mode_disabled = v["effective"]["permissions"]["disableAutoMode"].as_str() == Some("disable");
        }
        if p.what == "initialize" {
            if let Ok(v) = &reply.result {
                self.version = v.get("claude_code_version").and_then(|s| s.as_str()).map(str::to_owned);
                self.mode = v.get("current_permission_mode").and_then(|s| s.as_str()).map(str::to_owned);
            }
            // Still starting until the host accepted the version (`accept`): nothing said while
            // starting goes before that check.
            self.answered = true;
            events.push(Event::Ready { version: self.version.clone() });
        }
        if p.cancels
            && let Ok(v) = &reply.result
        {
            // The messages the Stop cancelled leave `sent`; their text goes back into the box.
            let ids: Vec<&str> = v
                .get("cancelled")
                .and_then(|c| c.as_array())
                .map(|a| a.iter().filter_map(|u| u.as_str()).collect())
                .unwrap_or_default();
            // From what the Stop saw when it was asked, else from `sent` (a message written after).
            let texts: Vec<String> = ids
                .iter()
                .filter_map(|id| {
                    p.texts
                        .iter()
                        .map(|(uuid, text)| (uuid, text))
                        .chain(self.sent.iter().filter(|s| !s.own).map(|s| (&s.uuid, &s.text)))
                        .find(|(uuid, _)| uuid.eq_ignore_ascii_case(id))
                        .map(|(_, text)| text.clone())
                })
                .collect();
            self.sent.retain(|s| !ids.iter().any(|i| i.eq_ignore_ascii_case(&s.uuid)));
            if !ids.is_empty() {
                let uuids = ids.into_iter().map(str::to_owned).collect();
                events.push(Event::PutBack { texts, uuids });
            }
            match &p.asks {
                Some(named) => self.drop_asks_named(named, events),
                None => self.drop_main_asks(events),
            }
            if self.phase == Phase::Asking && self.asks.is_empty() {
                self.phase = if self.turn.is_some() { Phase::Turn } else { Phase::Idle };
            }
        }
        if let Some((uuid, put_back)) = &p.message {
            let cancelled =
                reply.result.as_ref().is_ok_and(|v| v.get("cancelled").and_then(|c| c.as_bool()) == Some(true));
            if let (Some(text), true) = (put_back, cancelled) {
                self.sent.retain(|s| !s.uuid.eq_ignore_ascii_case(uuid));
                events.push(Event::PutBack { texts: vec![text.clone()], uuids: vec![uuid.clone()] });
            } else if (put_back.is_some() || !ok)
                && let Some(s) = self.sent.iter_mut().find(|s| s.uuid.eq_ignore_ascii_case(uuid))
            {
                // Not cancelled (its turn took it first) or refused: it stays, and may be asked again.
                s.asked = false;
            }
        }
        if p.what == "stop" && !ok && !self.pending.iter().any(|q| q.what == "stop") {
            self.stopping = false;
        }
        events.push(Event::Replied { request_id: reply.request_id, what: p.what, ok });
    }
}

/// A message as it is kept until Claude Code finishes it: its text for the box, whether it held a
/// picture.
fn sent(uuid: String, content: &Content, own: bool, written: Option<Instant>) -> Sent {
    let picture =
        matches!(content, Content::Parts(parts) if parts.iter().any(|p| matches!(p, crate::wire::Part::Image { .. })));
    let text = match content {
        Content::Text(t) => t.clone(),
        Content::Parts(parts) => parts
            .iter()
            .filter_map(|p| match p {
                crate::wire::Part::Text(t) => Some(t.as_str()),
                crate::wire::Part::Image { .. } => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
    };
    Sent { uuid, text, state: SentState::Written, unconfirmed: false, picture, asked: false, written, own }
}

fn is_rewind(what: &str) -> bool {
    matches!(what, REWIND_PREVIEW | REWIND_FILES | REWIND_CONVERSATION)
}

/// claude.ai connectors among `servers` (`(name, status)` of a `system/init`) that are not
/// connected. A JSON tab does not wait for them unless told to (`MCP_CONNECTION_NONBLOCKING=0` at its
/// launch), and a turn that starts before they connect has none of their tools.
pub fn connectors_missing(servers: &[(String, String)]) -> bool {
    connectors_state(servers) != ConnectorState::Fine
}

/// Why claude.ai connectors are missing from a turn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ConnectorState {
    /// None missing.
    #[default]
    Fine,
    /// Still connecting: the terminal, which waits for them, has them.
    Connecting,
    /// One needs signing in again: neither this tab nor the terminal has it.
    SignIn,
    /// One failed to connect.
    Failed,
}

/// The connectors' state from a `system/init`'s servers: signing in first, then a failure, then
/// still connecting.
pub fn connectors_state(servers: &[(String, String)]) -> ConnectorState {
    let statuses: Vec<&str> = servers
        .iter()
        .filter(|(name, status)| name.starts_with("claude.ai ") && status != "connected" && status != "disabled")
        .map(|(_, status)| status.as_str())
        .collect();
    if statuses.is_empty() {
        ConnectorState::Fine
    } else if statuses.iter().any(|s| s.contains("auth")) {
        ConnectorState::SignIn
    } else if statuses.iter().any(|s| s.contains("fail")) {
        ConnectorState::Failed
    } else {
        ConnectorState::Connecting
    }
}

#[cfg(test)]
mod tests;
