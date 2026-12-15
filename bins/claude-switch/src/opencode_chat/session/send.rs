//! Outgoing prompt lifecycle: ID generation, ordered sending, `NotSent`/`Lost`/`Refused`
//! handling, `TakeBack`/`Resend`, and reconciliation against `GET /inbox` and `GET /message/{id}`.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::opencode_chat::types::{Outgoing, RequestError, SendState, Unsent};

pub(super) const MAX_PROMPT_BYTES: usize = 1024 * 1024;
pub(super) const RETRY_DELAY: Duration = Duration::from_secs(1);
const MAX_CONNECTED_RETRIES: u8 = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum OutPhase {
    /// Waiting for `CreateSession` before sending `Prompt`.
    WaitingForSession,
    /// Eligible to be sent (or re-sent after `NotSent`) once connected and no earlier prompt is
    /// currently `InFlight`.
    WaitingToSend { retry_at: Option<Instant>, retries: u8 },
    /// `Request::Prompt` is currently in flight.
    InFlight { ticket: u64, generation: u64 },
    /// Server accepted the prompt (200, `session.inbox.enqueued`, or `GET /inbox`).
    Queued { external: bool },
    /// `TakeBack` issued `CancelInbox`; waiting for 204 or `session.inbox.cancelled`.
    Cancelling { ticket: Option<u64> },
    /// Answer was `Lost` (or loaded from `Attach.unsent`): must check server `Message` + `Inbox`
    /// before declaring absent. Never automatically sent again.
    LostNeedCheck { message_checked: bool, inbox_checked: bool },
    /// Confirmed in neither `Message` nor `Inbox` (or no session exists yet for `Attach.unsent`).
    /// Only an explicit `Command::Resend` sends it again.
    UncertainConfirmed,
    /// Server explicitly refused the prompt (`Refused`).
    Failed(String),
}

#[derive(Clone, Debug)]
pub(super) struct OutboxEntry {
    pub id: String,
    pub text: String,
    pub phase: OutPhase,
    /// User asked to `TakeBack` while the entry's fate on the server was not yet certain.
    pub want_cancel: bool,
}

impl OutboxEntry {
    pub(super) fn send_state(&self) -> SendState {
        match &self.phase {
            OutPhase::WaitingForSession | OutPhase::WaitingToSend { .. } | OutPhase::InFlight { .. } => {
                SendState::Sending
            }
            OutPhase::Queued { .. } | OutPhase::Cancelling { .. } => SendState::Queued,
            OutPhase::LostNeedCheck { .. } | OutPhase::UncertainConfirmed => SendState::Uncertain,
            OutPhase::Failed(why) => SendState::Failed(why.clone()),
        }
    }

    pub(super) fn to_outgoing(&self) -> Outgoing {
        Outgoing { id: self.id.clone(), text: self.text.clone(), state: self.send_state() }
    }
}

/// Result of resolving or mutating an outbox entry.
#[derive(Default)]
pub(super) struct OutboxActions {
    pub put_back: Vec<String>,
    pub notice: Option<String>,
    /// Prompts that should now be cancelled on the server (`CancelInbox`).
    pub cancel_on_server: Vec<String>,
    /// Message IDs that need a `GET /message/{id}` verification call.
    pub check_messages: Vec<String>,
    /// Whether `GET /inbox` should also be requested to complete a `Lost` check.
    pub check_inbox: bool,
}

#[derive(Default)]
pub(super) struct Outbox {
    /// Strictly ordered by creation/arrival order.
    pub entries: Vec<OutboxEntry>,
    /// Pending `CreateSession` ID (kept immutable across retries so `POST /session` is idempotent).
    pub creating_session: Option<CreatingSession>,
    /// Non-user inbox payloads (`type: "synthetic"`, e.g. subagent completion results) kept out
    /// of `Status.outgoing` so they can be materialized immediately on `session.inbox.delivered`.
    pub synthetic_inbox: HashMap<String, Value>,
}

#[derive(Clone, Debug)]
pub(super) struct CreatingSession {
    pub id: String,
    pub ticket: Option<u64>,
    pub retry_at: Option<Instant>,
}

impl Outbox {
    pub(super) fn from_unsent(unsent: Vec<Unsent>, has_session: bool) -> Self {
        let entries = unsent
            .into_iter()
            .filter(|u| !u.id.is_empty())
            .map(|u| OutboxEntry {
                id: u.id,
                text: u.text,
                phase: if has_session {
                    OutPhase::LostNeedCheck { message_checked: false, inbox_checked: false }
                } else {
                    OutPhase::UncertainConfirmed
                },
                want_cancel: false,
            })
            .collect();
        Self { entries, creating_session: None, synthetic_inbox: HashMap::new() }
    }

    pub(super) fn snapshot(&self) -> Vec<Outgoing> {
        self.entries.iter().map(OutboxEntry::to_outgoing).collect()
    }

    pub(super) fn has_queued(&self) -> bool {
        self.entries.iter().any(|e| matches!(e.phase, OutPhase::Queued { .. } | OutPhase::Cancelling { .. }))
    }

    pub(super) fn has_in_flight_prompt(&self) -> bool {
        self.entries.iter().any(|e| matches!(e.phase, OutPhase::InFlight { .. }))
    }

    pub(super) fn enqueue_new(&mut self, id: String, text: String, has_session: bool) {
        let phase = if has_session {
            OutPhase::WaitingToSend { retry_at: None, retries: 0 }
        } else {
            OutPhase::WaitingForSession
        };
        self.entries.push(OutboxEntry { id, text, phase, want_cancel: false });
    }

    /// Transitions all `WaitingForSession` entries to `WaitingToSend` once the session exists.
    pub(super) fn session_ready(&mut self) {
        self.creating_session = None;
        for entry in &mut self.entries {
            if matches!(entry.phase, OutPhase::WaitingForSession) {
                entry.phase = OutPhase::WaitingToSend { retry_at: None, retries: 0 };
            }
        }
    }

    pub(super) fn session_create_failed(&mut self, reason: String) {
        self.creating_session = None;
        for entry in &mut self.entries {
            if matches!(entry.phase, OutPhase::WaitingForSession) {
                entry.phase = OutPhase::Failed(reason.clone());
            }
        }
    }

    /// Returns the next `(id, text)` ready to send as `Request::Prompt`, preserving strict order
    /// (never dispatches a second `Prompt` while an earlier `Prompt` HTTP POST is still `InFlight`).
    pub(super) fn next_to_send(&self, now: Instant) -> Option<(String, String)> {
        if self.has_in_flight_prompt() {
            return None;
        }
        self.entries.iter().find_map(|e| match e.phase {
            OutPhase::WaitingToSend { retry_at, .. } if retry_at.is_none_or(|t| now >= t) => {
                Some((e.id.clone(), e.text.clone()))
            }
            _ => None,
        })
    }

    pub(super) fn mark_in_flight(&mut self, id: &str, ticket: u64, generation: u64) {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) {
            entry.phase = OutPhase::InFlight { ticket, generation };
        }
    }

    /// Called on `Connected` for a new generation:
    /// - Any `InFlight` prompt from an earlier generation becomes `LostNeedCheck` (never auto-resent).
    /// - Any `WaitingToSend` clears its backoff timer so it dispatches immediately.
    /// - Any `Cancelling` clears its old ticket so it re-checks or cancels once inbox settles.
    /// - Any `UncertainConfirmed` or `LostNeedCheck` is reset to `LostNeedCheck` to verify against
    ///   the server's fresh snapshots.
    ///
    /// Returns message IDs that should be checked with `Request::Message { id }`.
    pub(super) fn on_connected(&mut self, new_generation: u64, has_session: bool) -> Vec<String> {
        let mut to_check = Vec::new();
        for entry in &mut self.entries {
            match &mut entry.phase {
                OutPhase::WaitingToSend { retry_at, retries } => {
                    *retry_at = None;
                    *retries = 0;
                }
                OutPhase::InFlight { generation, .. } if *generation < new_generation => {
                    entry.phase = OutPhase::LostNeedCheck { message_checked: false, inbox_checked: false };
                    if has_session {
                        to_check.push(entry.id.clone());
                    }
                }
                OutPhase::LostNeedCheck { message_checked, inbox_checked } => {
                    *message_checked = false;
                    *inbox_checked = false;
                    if has_session {
                        to_check.push(entry.id.clone());
                    }
                }
                OutPhase::UncertainConfirmed if has_session => {
                    entry.phase = OutPhase::LostNeedCheck { message_checked: false, inbox_checked: false };
                    to_check.push(entry.id.clone());
                }
                OutPhase::Cancelling { ticket } => {
                    *ticket = None;
                }
                _ => {}
            }
        }
        if let Some(creating) = &mut self.creating_session {
            creating.retry_at = None;
        }
        to_check
    }

    /// Handles `Reply` to `Request::Prompt`.
    pub(super) fn on_prompt_reply(
        &mut self,
        id: &str,
        ticket: u64,
        result: Result<&Value, &RequestError>,
        already_in_conversation: bool,
        connected: bool,
        now: Instant,
    ) -> OutboxActions {
        let mut actions = OutboxActions::default();
        let Some(pos) = self.entries.iter().position(|e| e.id == id) else {
            return actions;
        };
        // Ignore stale replies if the entry already moved past this ticket (e.g. via SSE).
        let is_this_ticket = matches!(self.entries[pos].phase, OutPhase::InFlight { ticket: t, .. } if t == ticket);
        match result {
            Ok(_) => {
                if already_in_conversation {
                    let removed = self.entries.remove(pos);
                    if removed.want_cancel {
                        actions.notice = Some("That message was already delivered to OpenCode.".to_owned());
                    }
                    return actions;
                }
                if self.entries[pos].want_cancel {
                    self.entries[pos].phase = OutPhase::Cancelling { ticket: None };
                    actions.cancel_on_server.push(id.to_owned());
                } else {
                    self.entries[pos].phase = OutPhase::Queued { external: false };
                }
            }
            Err(RequestError::NotSent) => {
                if !is_this_ticket {
                    return actions;
                }
                if self.entries[pos].want_cancel {
                    let removed = self.entries.remove(pos);
                    actions.put_back.push(removed.text);
                    return actions;
                }
                // `NotSent`: never left this computer, so it may be sent again once connected.
                let retries = 1;
                let retry_at = if connected { Some(now + RETRY_DELAY) } else { None };
                self.entries[pos].phase = OutPhase::WaitingToSend { retry_at, retries };
            }
            Err(RequestError::Lost | RequestError::Unreadable(_)) => {
                if !is_this_ticket {
                    return actions;
                }
                // `Lost` (or unreadable response): NEVER auto-resend. Check Message + Inbox.
                self.entries[pos].phase = OutPhase::LostNeedCheck { message_checked: false, inbox_checked: false };
                if connected {
                    actions.check_messages.push(id.to_owned());
                    actions.check_inbox = true;
                }
            }
            Err(RequestError::Refused { status, tag, message }) => {
                if !is_this_ticket {
                    return actions;
                }
                if self.entries[pos].want_cancel {
                    let removed = self.entries.remove(pos);
                    actions.put_back.push(removed.text);
                    return actions;
                }
                self.entries[pos].phase = OutPhase::Failed(format_refusal(*status, tag, message));
            }
        }
        actions
    }

    /// Handles `session.inbox.enqueued` SSE event.
    pub(super) fn on_inbox_enqueued(
        &mut self,
        inbox_id: &str,
        item: &Value,
        already_in_conversation: bool,
    ) -> OutboxActions {
        let mut actions = OutboxActions::default();
        let item_type = item.get("type").and_then(Value::as_str).unwrap_or("user");
        if item_type != "user" {
            self.synthetic_inbox.insert(inbox_id.to_owned(), item.clone());
            return actions;
        }
        if already_in_conversation {
            return actions;
        }
        let text = item.get("payload").and_then(|p| p.get("text")).and_then(Value::as_str).unwrap_or("").to_owned();
        if let Some(entry) = self.entries.iter_mut().find(|e| e.id == inbox_id) {
            if !text.is_empty() && entry.text.is_empty() {
                entry.text = text;
            }
            if entry.want_cancel {
                if !matches!(entry.phase, OutPhase::Cancelling { ticket: Some(_) }) {
                    entry.phase = OutPhase::Cancelling { ticket: None };
                    actions.cancel_on_server.push(inbox_id.to_owned());
                }
            } else if !matches!(entry.phase, OutPhase::Cancelling { .. }) {
                entry.phase = OutPhase::Queued { external: false };
            }
        } else {
            // Message sent from another app or the terminal into this same session.
            self.entries.push(OutboxEntry {
                id: inbox_id.to_owned(),
                text,
                phase: OutPhase::Queued { external: true },
                want_cancel: false,
            });
        }
        actions
    }

    /// Handles `session.inbox.delivered` SSE event. Returns `(delivered_user_text, synthetic_item, actions)`.
    pub(super) fn on_inbox_delivered(&mut self, inbox_id: &str) -> (Option<String>, Option<Value>, OutboxActions) {
        let mut actions = OutboxActions::default();
        if let Some(synth) = self.synthetic_inbox.remove(inbox_id) {
            return (None, Some(synth), actions);
        }
        if let Some(pos) = self.entries.iter().position(|e| e.id == inbox_id) {
            let entry = self.entries.remove(pos);
            if entry.want_cancel || matches!(entry.phase, OutPhase::Cancelling { .. }) {
                actions.notice = Some("That message was already delivered to OpenCode.".to_owned());
            }
            return (Some(entry.text), None, actions);
        }
        (None, None, actions)
    }

    /// Handles `session.inbox.cancelled` SSE event.
    pub(super) fn on_inbox_cancelled(&mut self, inbox_id: &str) -> OutboxActions {
        let mut actions = OutboxActions::default();
        self.synthetic_inbox.remove(inbox_id);
        let Some(pos) = self.entries.iter().position(|e| e.id == inbox_id) else {
            return actions;
        };
        let entry = self.entries.remove(pos);
        if entry.want_cancel || matches!(entry.phase, OutPhase::Cancelling { .. }) {
            actions.put_back.push(entry.text);
        } else {
            actions.notice = Some("A queued message was cancelled in another client.".to_owned());
        }
        actions
    }

    /// Removes any outbox entries that have appeared in the conversation (from `Messages` or `Message`).
    /// Never lets a message exist in both `Status.outgoing` and the conversation.
    pub(super) fn mark_delivered_ids(&mut self, delivered_ids: &HashSet<String>) -> OutboxActions {
        let mut actions = OutboxActions::default();
        let mut i = 0;
        while i < self.entries.len() {
            if delivered_ids.contains(&self.entries[i].id) {
                let entry = self.entries.remove(i);
                if entry.want_cancel || matches!(entry.phase, OutPhase::Cancelling { .. }) {
                    actions.notice = Some("That message was already delivered to OpenCode.".to_owned());
                }
            } else {
                i += 1;
            }
        }
        actions
    }

    /// Reconciles `GET /api/session/{id}/inbox` snapshot against the outbox.
    pub(super) fn apply_inbox_snapshot(&mut self, body: &Value, in_conversation: &HashSet<String>) -> OutboxActions {
        let mut actions = OutboxActions::default();
        let Some(arr) = body.get("data").and_then(Value::as_array).or_else(|| body.as_array()) else {
            return actions;
        };
        let mut live_user_ids: HashSet<String> = HashSet::new();
        for item in arr.iter().take(256) {
            let Some(id) = item.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) else { continue };
            let item_type = item.get("type").and_then(Value::as_str).unwrap_or("user");
            if item_type != "user" {
                self.synthetic_inbox.insert(id.to_owned(), item.clone());
                continue;
            }
            if in_conversation.contains(id) {
                continue;
            }
            live_user_ids.insert(id.to_owned());
            let text = item.get("payload").and_then(|p| p.get("text")).and_then(Value::as_str).unwrap_or("").to_owned();
            if let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) {
                if !text.is_empty() && entry.text.is_empty() {
                    entry.text = text;
                }
                if entry.want_cancel {
                    if !matches!(entry.phase, OutPhase::Cancelling { ticket: Some(_) }) {
                        entry.phase = OutPhase::Cancelling { ticket: None };
                        actions.cancel_on_server.push(id.to_owned());
                    }
                } else if !matches!(entry.phase, OutPhase::Cancelling { .. }) {
                    entry.phase = OutPhase::Queued { external: false };
                }
            } else {
                self.entries.push(OutboxEntry {
                    id: id.to_owned(),
                    text,
                    phase: OutPhase::Queued { external: true },
                    want_cancel: false,
                });
            }
        }

        // Reconcile entries NOT present in the inbox snapshot.
        let mut i = 0;
        while i < self.entries.len() {
            let id = self.entries[i].id.clone();
            if live_user_ids.contains(&id) {
                i += 1;
                continue;
            }
            match &mut self.entries[i].phase {
                OutPhase::Queued { external: true } => {
                    self.entries.remove(i);
                }
                OutPhase::Queued { external: false } => {
                    // Was queued on the server, now absent from inbox and not in the loaded page:
                    // verify via `GET /message/{id}` whether it was delivered or cancelled elsewhere.
                    self.entries[i].phase = OutPhase::LostNeedCheck { message_checked: false, inbox_checked: true };
                    actions.check_messages.push(id);
                    i += 1;
                }
                OutPhase::Cancelling { ticket: None } => {
                    // Was being cancelled across reconnect and is no longer in inbox: verify
                    // whether it was delivered before putting text back.
                    self.entries[i].phase = OutPhase::LostNeedCheck { message_checked: false, inbox_checked: true };
                    actions.check_messages.push(id);
                    i += 1;
                }
                OutPhase::LostNeedCheck { message_checked, inbox_checked } => {
                    *inbox_checked = true;
                    if *message_checked {
                        if self.entries[i].want_cancel {
                            let removed = self.entries.remove(i);
                            actions.put_back.push(removed.text);
                            continue;
                        }
                        self.entries[i].phase = OutPhase::UncertainConfirmed;
                    }
                    i += 1;
                }
                _ => {
                    i += 1;
                }
            }
        }
        actions
    }

    /// Called when `GET /api/session/{id}/message/{msg_id}` returns 404 (confirmed NOT delivered).
    pub(super) fn on_message_absent(&mut self, msg_id: &str) -> OutboxActions {
        let mut actions = OutboxActions::default();
        let Some(pos) = self.entries.iter().position(|e| e.id == msg_id) else {
            return actions;
        };
        if let OutPhase::LostNeedCheck { message_checked, inbox_checked } = &mut self.entries[pos].phase {
            *message_checked = true;
            if *inbox_checked {
                if self.entries[pos].want_cancel {
                    let removed = self.entries.remove(pos);
                    actions.put_back.push(removed.text);
                } else {
                    self.entries[pos].phase = OutPhase::UncertainConfirmed;
                }
            }
        }
        actions
    }

    /// Handles `Command::TakeBack(id)`.
    pub(super) fn take_back(&mut self, id: &str, connected: bool, has_session: bool) -> OutboxActions {
        let mut actions = OutboxActions::default();
        let Some(pos) = self.entries.iter().position(|e| e.id == id) else {
            return actions;
        };
        match self.entries[pos].phase {
            // Never sent, refused, or confirmed absent on server: certain it will not run.
            OutPhase::WaitingForSession
            | OutPhase::WaitingToSend { .. }
            | OutPhase::Failed(_)
            | OutPhase::UncertainConfirmed => {
                let removed = self.entries.remove(pos);
                actions.put_back.push(removed.text);
            }
            OutPhase::Queued { .. } => {
                self.entries[pos].want_cancel = true;
                if connected && has_session {
                    self.entries[pos].phase = OutPhase::Cancelling { ticket: None };
                    actions.cancel_on_server.push(id.to_owned());
                } else {
                    actions.notice = Some("Waiting to reconnect before cancelling that queued message.".to_owned());
                }
            }
            OutPhase::Cancelling { .. } => {
                self.entries[pos].want_cancel = true;
            }
            OutPhase::InFlight { .. } => {
                // Wait for the HTTP reply before deciding whether to drop or cancel.
                self.entries[pos].want_cancel = true;
            }
            OutPhase::LostNeedCheck { .. } => {
                self.entries[pos].want_cancel = true;
                if !has_session {
                    let removed = self.entries.remove(pos);
                    actions.put_back.push(removed.text);
                } else if connected {
                    actions.check_messages.push(id.to_owned());
                    actions.check_inbox = true;
                } else {
                    actions.notice =
                        Some("Will check with OpenCode when connected before taking this message back.".to_owned());
                }
            }
        }
        actions
    }

    pub(super) fn mark_cancel_ticket(&mut self, id: &str, ticket: u64) {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) {
            entry.phase = OutPhase::Cancelling { ticket: Some(ticket) };
        }
    }

    /// Handles `Reply` to `Request::CancelInbox`.
    pub(super) fn on_cancel_reply(
        &mut self,
        id: &str,
        result: Result<&Value, &RequestError>,
        already_in_conversation: bool,
        connected: bool,
    ) -> OutboxActions {
        let mut actions = OutboxActions::default();
        let Some(pos) = self.entries.iter().position(|e| e.id == id) else {
            return actions;
        };
        match result {
            Ok(_) => {
                let removed = self.entries.remove(pos);
                actions.put_back.push(removed.text);
            }
            Err(RequestError::Refused { status: 404 | 409, .. }) => {
                if already_in_conversation {
                    self.entries.remove(pos);
                    actions.notice = Some("That message was already delivered to OpenCode.".to_owned());
                } else if connected {
                    // Could have been delivered or already cancelled: check before PutBack.
                    self.entries[pos].phase = OutPhase::LostNeedCheck { message_checked: false, inbox_checked: true };
                    actions.check_messages.push(id.to_owned());
                } else {
                    self.entries[pos].phase = OutPhase::LostNeedCheck { message_checked: false, inbox_checked: false };
                }
            }
            Err(RequestError::NotSent | RequestError::Lost | RequestError::Unreadable(_)) => {
                // Not certain it won't run: keep it in outbox without PutBack.
                self.entries[pos].phase = OutPhase::Queued { external: false };
                actions.notice = Some("Could not confirm cancellation of the queued message.".to_owned());
            }
            Err(RequestError::Refused { status, tag, message }) => {
                self.entries[pos].want_cancel = false;
                self.entries[pos].phase = OutPhase::Queued { external: false };
                actions.notice = Some(format_refusal(*status, tag, message));
            }
        }
        actions
    }

    /// Handles `Command::Resend(id)`: explicit user click to send the exact same ID and text
    /// again for an `Uncertain` or `Failed` message.
    pub(super) fn resend(&mut self, id: &str, has_session: bool) -> bool {
        let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) else {
            return false;
        };
        match entry.phase {
            OutPhase::LostNeedCheck { .. } | OutPhase::UncertainConfirmed | OutPhase::Failed(_) => {
                entry.want_cancel = false;
                entry.phase = if has_session {
                    OutPhase::WaitingToSend { retry_at: None, retries: 0 }
                } else {
                    OutPhase::WaitingForSession
                };
                true
            }
            _ => false,
        }
    }

    /// Clears retry timers that have become due on `Input::Tick`.
    pub(super) fn on_tick(&mut self, now: Instant) -> bool {
        let mut ready = false;
        for entry in &mut self.entries {
            if let OutPhase::WaitingToSend { retry_at, retries } = &mut entry.phase
                && retry_at.is_some_and(|at| now >= at)
            {
                if *retries > MAX_CONNECTED_RETRIES {
                    entry.phase = OutPhase::Failed("Could not send the message to OpenCode.".to_owned());
                } else {
                    *retry_at = None;
                    ready = true;
                }
            }
        }
        if let Some(creating) = &mut self.creating_session
            && creating.retry_at.is_some_and(|at| now >= at)
        {
            creating.retry_at = None;
            ready = true;
        }
        ready
    }

    pub(super) fn next_deadline(&self) -> Option<Instant> {
        let prompt_deadline = self.entries.iter().filter_map(|e| match e.phase {
            OutPhase::WaitingToSend { retry_at, .. } => retry_at,
            _ => None,
        });
        let create_deadline = self.creating_session.as_ref().and_then(|c| c.retry_at);
        prompt_deadline.chain(create_deadline).min()
    }
}

pub(super) fn format_refusal(status: u16, tag: &str, message: &str) -> String {
    let msg = message.trim();
    if status == 409 || tag == "ConflictError" {
        return if msg.is_empty() {
            "OpenCode rejected the message because its ID conflicts with an existing record.".to_owned()
        } else {
            format!("Message conflict: {msg}")
        };
    }
    if !msg.is_empty() {
        let mut text: String = msg.chars().take(240).collect();
        if !text.ends_with(['.', '!', '?']) {
            text.push('.');
        }
        return text;
    }
    format!("OpenCode refused the request (HTTP {status}).")
}

/// Generates a cryptographically random OpenCode ID (`msg_<24 hex>` or `ses_<24 hex>`).
pub(super) fn generate_id(prefix: &str) -> String {
    let mut bytes = [0u8; 12];
    if getrandom::fill(&mut bytes).is_err() {
        // Fallback deterministic-free mix only if OS RNG is unavailable (should never happen).
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        bytes[..8].copy_from_slice(&n.to_le_bytes());
    }
    let mut out = String::with_capacity(prefix.len() + 24);
    out.push_str(prefix);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}
