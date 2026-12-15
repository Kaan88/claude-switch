//! Outgoing prompt lifecycle: ID generation, ordered sending, `NotSent`/`Lost`/`Refused`
//! handling, `TakeBack`/`Resend`, and reconciliation against `GET /inbox` and `GET /message/{id}`.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::opencode_chat::types::{Outgoing, RequestError, SendState, Unsent};

pub(super) const MAX_PROMPT_BYTES: usize = 1024 * 1024;
pub(super) const RETRY_DELAY: Duration = Duration::from_secs(1);
pub(super) const MAX_CONNECTED_RETRIES: u8 = 3;

/// Status of one half (`GET /message/{id}` or `GET /inbox`) of a `LostNeedCheck` verification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CheckStatus {
    /// Not started yet, or the previous check request itself failed (`Lost`/`NotSent`/etc.).
    Needed,
    /// A check request with this ticket is currently in flight.
    InFlight(u64),
    /// Server confirmed the ID is absent from this collection.
    Absent,
}

/// User action remembered while a message's server state is still being verified.
/// Storing a single optional wish guarantees the last click (`TakeBack` vs `Resend`) wins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PendingWish {
    Cancel,
    Resend,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum OutPhase {
    /// Waiting for `CreateSession` before sending `Prompt`.
    WaitingForSession,
    /// Eligible to be sent (or re-sent after `NotSent`) once connected and no earlier prompt is
    /// currently `InFlight`.
    WaitingToSend { retry_at: Option<Instant>, retries: u8 },
    /// `Request::Prompt` is currently in flight; preserves `retries` so repeated `NotSent` replies
    /// while connected stay bounded by [`MAX_CONNECTED_RETRIES`].
    InFlight { ticket: u64, generation: u64, retries: u8 },
    /// Server accepted the prompt (200, `session.inbox.enqueued`, or `GET /inbox`).
    Queued { external: bool },
    /// `TakeBack` issued `CancelInbox`; waiting for 204 or `session.inbox.cancelled`.
    Cancelling { ticket: Option<u64> },
    /// Answer was `Lost` (or loaded from `Attach.unsent`): must check server `Message` + `Inbox`
    /// before declaring absent or carrying out a remembered `Resend`/`TakeBack`.
    LostNeedCheck { message: CheckStatus, inbox: CheckStatus },
    /// Confirmed in neither `Message` nor `Inbox` (or no session exists yet for `Attach.unsent`).
    /// Only an explicit `Command::Resend` sends it again.
    UncertainConfirmed,
    /// Server explicitly refused the prompt (`Refused`), or connected retries were exhausted.
    Failed(String),
}

#[derive(Clone, Debug)]
pub(super) struct OutboxEntry {
    pub id: String,
    pub text: String,
    pub phase: OutPhase,
    /// Pending user wish while an HTTP call or verification check is still open.
    pub wish: Option<PendingWish>,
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

    fn wants_cancel(&self) -> bool {
        self.wish == Some(PendingWish::Cancel)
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
    pub retries: u8,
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
                    OutPhase::LostNeedCheck { message: CheckStatus::Needed, inbox: CheckStatus::Needed }
                } else {
                    OutPhase::UncertainConfirmed
                },
                wish: None,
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
        self.entries.push(OutboxEntry { id, text, phase, wish: None });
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
                entry.wish = None;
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
            let retries = match entry.phase {
                OutPhase::WaitingToSend { retries, .. } => retries,
                _ => 0,
            };
            entry.phase = OutPhase::InFlight { ticket, generation, retries };
        }
    }

    pub(super) fn mark_message_check_in_flight(&mut self, id: &str, ticket: u64) {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.id == id)
            && let OutPhase::LostNeedCheck { message, .. } = &mut entry.phase
            && *message == CheckStatus::Needed
        {
            *message = CheckStatus::InFlight(ticket);
        }
    }

    pub(super) fn mark_inbox_check_in_flight(&mut self, ticket: u64) {
        for entry in &mut self.entries {
            if let OutPhase::LostNeedCheck { inbox, .. } = &mut entry.phase
                && *inbox == CheckStatus::Needed
            {
                *inbox = CheckStatus::InFlight(ticket);
            }
        }
    }

    /// Clears in-flight check statuses on disconnect so they do not stay stuck after link loss.
    pub(super) fn on_disconnected(&mut self) {
        for entry in &mut self.entries {
            if let OutPhase::LostNeedCheck { message, inbox } = &mut entry.phase {
                if matches!(message, CheckStatus::InFlight(_)) {
                    *message = CheckStatus::Needed;
                }
                if matches!(inbox, CheckStatus::InFlight(_)) {
                    *inbox = CheckStatus::Needed;
                }
            }
        }
    }

    /// Called on `Connected` for a new generation:
    /// - Any `InFlight` prompt from an earlier generation becomes `LostNeedCheck` (never auto-resent).
    /// - Any `WaitingToSend` clears its backoff timer and connected-retry count.
    /// - Any `Cancelling` clears its old ticket so it re-checks or cancels once inbox settles.
    /// - Any `UncertainConfirmed` or `LostNeedCheck` is reset to `LostNeedCheck` to verify against
    ///   the server's fresh snapshots.
    /// - Any pending `CreateSession` resets its connected-retry count and timer.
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
                    entry.phase = OutPhase::LostNeedCheck { message: CheckStatus::Needed, inbox: CheckStatus::Needed };
                    if has_session {
                        to_check.push(entry.id.clone());
                    }
                }
                OutPhase::LostNeedCheck { message, inbox } => {
                    *message = CheckStatus::Needed;
                    *inbox = CheckStatus::Needed;
                    if has_session {
                        to_check.push(entry.id.clone());
                    }
                }
                OutPhase::UncertainConfirmed if has_session => {
                    entry.phase = OutPhase::LostNeedCheck { message: CheckStatus::Needed, inbox: CheckStatus::Needed };
                    to_check.push(entry.id.clone());
                }
                OutPhase::Cancelling { ticket } => {
                    *ticket = None;
                }
                _ => {}
            }
        }
        if let Some(creating) = &mut self.creating_session {
            creating.ticket = None;
            creating.retry_at = None;
            creating.retries = 0;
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
        let in_flight_retries = match self.entries[pos].phase {
            OutPhase::InFlight { ticket: t, retries, .. } if t == ticket => Some(retries),
            _ => None,
        };
        match result {
            Ok(_) => {
                if already_in_conversation {
                    let removed = self.entries.remove(pos);
                    if removed.wants_cancel() {
                        actions.notice = Some("That message was already delivered to OpenCode.".to_owned());
                    }
                    return actions;
                }
                if self.entries[pos].wants_cancel() {
                    self.entries[pos].phase = OutPhase::Cancelling { ticket: None };
                    actions.cancel_on_server.push(id.to_owned());
                } else {
                    self.entries[pos].wish = None;
                    self.entries[pos].phase = OutPhase::Queued { external: false };
                }
            }
            Err(RequestError::NotSent) => {
                let Some(prev_retries) = in_flight_retries else {
                    return actions;
                };
                if self.entries[pos].wants_cancel() {
                    let removed = self.entries.remove(pos);
                    actions.put_back.push(removed.text);
                    return actions;
                }
                // `NotSent`: never left this computer, so retry up to `MAX_CONNECTED_RETRIES` while
                // connected, or wait for the next connection when disconnected.
                if connected {
                    let next_retries = prev_retries.saturating_add(1);
                    if next_retries > MAX_CONNECTED_RETRIES {
                        self.entries[pos].wish = None;
                        self.entries[pos].phase =
                            OutPhase::Failed("Could not send the message to OpenCode.".to_owned());
                    } else {
                        self.entries[pos].phase =
                            OutPhase::WaitingToSend { retry_at: Some(now + RETRY_DELAY), retries: next_retries };
                    }
                } else {
                    self.entries[pos].phase = OutPhase::WaitingToSend { retry_at: None, retries: 0 };
                }
            }
            Err(RequestError::Lost | RequestError::Unreadable(_)) => {
                if in_flight_retries.is_none() {
                    return actions;
                }
                // `Lost` (or unreadable response): NEVER auto-resend. Check Message + Inbox.
                self.entries[pos].phase =
                    OutPhase::LostNeedCheck { message: CheckStatus::Needed, inbox: CheckStatus::Needed };
                if connected {
                    actions.check_messages.push(id.to_owned());
                    actions.check_inbox = true;
                }
            }
            Err(RequestError::Refused { status, tag, message }) => {
                if in_flight_retries.is_none() {
                    return actions;
                }
                if self.entries[pos].wants_cancel() {
                    let removed = self.entries.remove(pos);
                    actions.put_back.push(removed.text);
                    return actions;
                }
                self.entries[pos].wish = None;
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
            if entry.wants_cancel() {
                if !matches!(entry.phase, OutPhase::Cancelling { ticket: Some(_) }) {
                    entry.phase = OutPhase::Cancelling { ticket: None };
                    actions.cancel_on_server.push(inbox_id.to_owned());
                }
            } else if !matches!(entry.phase, OutPhase::Cancelling { .. }) {
                // Found in inbox: drop any pending Resend wish and show as Queued.
                entry.wish = None;
                entry.phase = OutPhase::Queued { external: false };
            }
        } else {
            // Message sent from another app or the terminal into this same session.
            self.entries.push(OutboxEntry {
                id: inbox_id.to_owned(),
                text,
                phase: OutPhase::Queued { external: true },
                wish: None,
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
            if entry.wants_cancel() || matches!(entry.phase, OutPhase::Cancelling { .. }) {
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
        if entry.wants_cancel() || matches!(entry.phase, OutPhase::Cancelling { .. }) {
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
                if entry.wants_cancel() || matches!(entry.phase, OutPhase::Cancelling { .. }) {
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
                if entry.wants_cancel() {
                    if !matches!(entry.phase, OutPhase::Cancelling { ticket: Some(_) }) {
                        entry.phase = OutPhase::Cancelling { ticket: None };
                        actions.cancel_on_server.push(id.to_owned());
                    }
                } else if !matches!(entry.phase, OutPhase::Cancelling { .. }) {
                    // Found in inbox: drop any pending Resend wish and show as Queued.
                    entry.wish = None;
                    entry.phase = OutPhase::Queued { external: false };
                }
            } else {
                self.entries.push(OutboxEntry {
                    id: id.to_owned(),
                    text,
                    phase: OutPhase::Queued { external: true },
                    wish: None,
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
                    self.entries[i].phase =
                        OutPhase::LostNeedCheck { message: CheckStatus::Needed, inbox: CheckStatus::Absent };
                    actions.check_messages.push(id);
                    i += 1;
                }
                OutPhase::Cancelling { ticket: None } => {
                    // Was being cancelled across reconnect and is no longer in inbox: verify
                    // whether it was delivered before putting text back.
                    self.entries[i].phase =
                        OutPhase::LostNeedCheck { message: CheckStatus::Needed, inbox: CheckStatus::Absent };
                    actions.check_messages.push(id);
                    i += 1;
                }
                OutPhase::LostNeedCheck { message, inbox } => {
                    *inbox = CheckStatus::Absent;
                    let msg_status = *message;
                    if msg_status == CheckStatus::Absent {
                        if self.resolve_absent_entry(i, &mut actions) {
                            continue;
                        }
                    } else if msg_status == CheckStatus::Needed && self.entries[i].wish.is_some() {
                        // Inbox answered absent while the message check had already failed: clear
                        // the wish with a notice so it cannot hang silently.
                        self.entries[i].wish = None;
                        actions.notice = Some("Could not check message status with OpenCode. Try again.".to_owned());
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
        if let OutPhase::LostNeedCheck { message, inbox } = &mut self.entries[pos].phase {
            *message = CheckStatus::Absent;
            let inbox_status = *inbox;
            if inbox_status == CheckStatus::Absent {
                self.resolve_absent_entry(pos, &mut actions);
            } else if inbox_status == CheckStatus::Needed && self.entries[pos].wish.is_some() {
                self.entries[pos].wish = None;
                actions.notice = Some("Could not check message status with OpenCode. Try again.".to_owned());
            }
        }
        actions
    }

    /// Called when `GET /api/session/{id}/message/{msg_id}` fails with a non-404 error (`Lost`,
    /// `NotSent`, `Unreadable`, `5xx`). Clears `InFlight` back to `Needed` so the check never
    /// hangs forever.
    pub(super) fn on_message_check_failed(&mut self, msg_id: &str, ticket: u64) -> OutboxActions {
        let mut actions = OutboxActions::default();
        let Some(entry) = self.entries.iter_mut().find(|e| e.id == msg_id) else {
            return actions;
        };
        if let OutPhase::LostNeedCheck { message, inbox } = &mut entry.phase
            && *message == CheckStatus::InFlight(ticket)
        {
            *message = CheckStatus::Needed;
            if !matches!(inbox, CheckStatus::InFlight(_)) && entry.wish.is_some() {
                entry.wish = None;
                actions.notice = Some("Could not check message status with OpenCode. Try again.".to_owned());
            }
        }
        actions
    }

    /// Called when `GET /api/session/{id}/inbox` fails (`Lost`, `NotSent`, `Unreadable`, `5xx`).
    /// Clears `InFlight` back to `Needed` so no `LostNeedCheck` entry hangs forever.
    pub(super) fn on_inbox_check_failed(&mut self, ticket: u64) -> OutboxActions {
        let mut actions = OutboxActions::default();
        for entry in &mut self.entries {
            if let OutPhase::LostNeedCheck { message, inbox } = &mut entry.phase
                && *inbox == CheckStatus::InFlight(ticket)
            {
                *inbox = CheckStatus::Needed;
                if !matches!(message, CheckStatus::InFlight(_)) && entry.wish.is_some() {
                    entry.wish = None;
                    actions.notice = Some("Could not check message status with OpenCode. Try again.".to_owned());
                }
            }
        }
        actions
    }

    /// Finalizes a `LostNeedCheck` entry once confirmed absent from BOTH `Message` and `Inbox`.
    /// Returns `true` if the entry was removed from `self.entries`.
    fn resolve_absent_entry(&mut self, pos: usize, actions: &mut OutboxActions) -> bool {
        match self.entries[pos].wish.take() {
            Some(PendingWish::Cancel) => {
                let removed = self.entries.remove(pos);
                actions.put_back.push(removed.text);
                true
            }
            Some(PendingWish::Resend) => {
                self.entries[pos].phase = OutPhase::WaitingToSend { retry_at: None, retries: 0 };
                false
            }
            None => {
                self.entries[pos].phase = OutPhase::UncertainConfirmed;
                false
            }
        }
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
                self.entries[pos].wish = Some(PendingWish::Cancel);
                if connected && has_session {
                    self.entries[pos].phase = OutPhase::Cancelling { ticket: None };
                    actions.cancel_on_server.push(id.to_owned());
                } else {
                    actions.notice = Some("Waiting to reconnect before cancelling that queued message.".to_owned());
                }
            }
            OutPhase::Cancelling { .. } => {
                self.entries[pos].wish = Some(PendingWish::Cancel);
            }
            OutPhase::InFlight { .. } => {
                // Wait for the HTTP reply before deciding whether to drop or cancel.
                self.entries[pos].wish = Some(PendingWish::Cancel);
            }
            OutPhase::LostNeedCheck { message, inbox } => {
                if !has_session {
                    let removed = self.entries.remove(pos);
                    actions.put_back.push(removed.text);
                } else {
                    // Last click wins: overwrites any prior `Resend` wish.
                    self.entries[pos].wish = Some(PendingWish::Cancel);
                    if connected {
                        if message == CheckStatus::Needed {
                            actions.check_messages.push(id.to_owned());
                        }
                        if inbox == CheckStatus::Needed {
                            actions.check_inbox = true;
                        }
                    } else {
                        actions.notice =
                            Some("Will check with OpenCode when connected before taking this message back.".to_owned());
                    }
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
                    self.entries[pos].phase =
                        OutPhase::LostNeedCheck { message: CheckStatus::Needed, inbox: CheckStatus::Absent };
                    actions.check_messages.push(id.to_owned());
                } else {
                    self.entries[pos].phase =
                        OutPhase::LostNeedCheck { message: CheckStatus::Needed, inbox: CheckStatus::Needed };
                }
            }
            Err(RequestError::NotSent | RequestError::Lost | RequestError::Unreadable(_)) => {
                // Not certain it won't run: keep it in outbox without PutBack.
                self.entries[pos].phase = OutPhase::Queued { external: false };
                actions.notice = Some("Could not confirm cancellation of the queued message.".to_owned());
            }
            Err(RequestError::Refused { status, tag, message }) => {
                self.entries[pos].wish = None;
                self.entries[pos].phase = OutPhase::Queued { external: false };
                actions.notice = Some(format_refusal(*status, tag, message));
            }
        }
        actions
    }

    /// Handles `Command::Resend(id)`: explicit user click to send the exact same ID and text
    /// again for an `Uncertain` or `Failed` message.
    ///
    /// On `LostNeedCheck` with an existing session, remembers the wish instead of sending at once
    /// and carries it out only if the check confirms the ID is in neither `Message` nor `Inbox`
    /// (starting any missing check if none is under way).
    pub(super) fn resend(&mut self, id: &str, connected: bool, has_session: bool) -> OutboxActions {
        let mut actions = OutboxActions::default();
        let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) else {
            return actions;
        };
        match entry.phase {
            OutPhase::UncertainConfirmed | OutPhase::Failed(_) => {
                entry.wish = None;
                entry.phase = if has_session {
                    OutPhase::WaitingToSend { retry_at: None, retries: 0 }
                } else {
                    OutPhase::WaitingForSession
                };
            }
            OutPhase::LostNeedCheck { message, inbox } => {
                if !has_session {
                    entry.wish = None;
                    entry.phase = OutPhase::WaitingForSession;
                } else {
                    // Last click wins: overwrites any prior `Cancel` wish.
                    entry.wish = Some(PendingWish::Resend);
                    if connected {
                        if message == CheckStatus::Needed {
                            actions.check_messages.push(id.to_owned());
                        }
                        if inbox == CheckStatus::Needed {
                            actions.check_inbox = true;
                        }
                    } else {
                        actions.notice =
                            Some("Will check with OpenCode when connected before resending this message.".to_owned());
                    }
                }
            }
            _ => {}
        }
        actions
    }

    /// Clears retry timers that have become due on `Input::Tick`.
    pub(super) fn on_tick(&mut self, now: Instant) -> bool {
        let mut ready = false;
        for entry in &mut self.entries {
            if let OutPhase::WaitingToSend { retry_at, .. } = &mut entry.phase
                && retry_at.is_some_and(|at| now >= at)
            {
                *retry_at = None;
                ready = true;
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
