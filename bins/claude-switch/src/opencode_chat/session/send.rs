//! Outgoing prompt lifecycle: ID generation, ordered sending, `NotSent`/`Lost`/`Refused`
//! handling, `TakeBack`/`Resend`, and reconciliation against `GET /inbox` and `GET /message/{id}`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::opencode_chat::types::{Outgoing, PromptText, RequestError, SendState, Unsent};

pub(super) const RETRY_DELAY: Duration = Duration::from_secs(1);
pub(super) const MAX_CONNECTED_RETRIES: u8 = 3;
const MAX_EXTERNAL_INBOX: usize = 256;
const MAX_RECENT_RETURNS: usize = 512;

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
    pub text: PromptText,
    pub phase: OutPhase,
    /// Pending user wish while an HTTP call or verification check is still open.
    pub wish: Option<PendingWish>,
    /// True after a `CancelInbox` attempt has already been issued in this connection/run, so a
    /// lost cancel reply does not trigger an automatic cancel loop when inbox still holds the item.
    pub cancel_attempted: bool,
    /// True only for an explicit user-confirmed `SendCommitRevert` prompt sent while a revert was
    /// staged; never auto-retried on `NotSent` and put back on refusal so no automatic path can
    /// commit a staged revert.
    pub commit_revert: bool,
}

impl OutboxEntry {
    pub(super) fn send_state(&self) -> SendState {
        if self.wants_cancel() && self.cancel_attempted && matches!(self.phase, OutPhase::Queued { .. }) {
            return SendState::CancelUnconfirmed;
        }
        if self.wants_cancel()
            && matches!(self.phase, OutPhase::LostNeedCheck { message, inbox }
                if !matches!(message, CheckStatus::InFlight(_)) && !matches!(inbox, CheckStatus::InFlight(_)))
        {
            return SendState::CancelUnconfirmed;
        }
        if matches!(self.phase, OutPhase::Cancelling { .. }) || self.wants_cancel() {
            return SendState::Cancelling;
        }
        match &self.phase {
            OutPhase::WaitingForSession | OutPhase::WaitingToSend { .. } | OutPhase::InFlight { .. } => {
                SendState::Sending
            }
            OutPhase::Queued { .. } => SendState::Queued,
            OutPhase::Cancelling { .. } => SendState::Cancelling,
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

/// In OpenCode's inbox, with no Take back on its way.
pub(super) fn is_waiting(entry: &OutboxEntry) -> bool {
    matches!(entry.phase, OutPhase::Queued { .. }) && entry.wish.is_none()
}

/// A Take back that OpenCode has not settled yet.
pub(super) fn is_taking_back(entry: &OutboxEntry) -> bool {
    entry.wants_cancel() || matches!(entry.phase, OutPhase::Cancelling { .. })
}

/// Not in OpenCode's inbox yet, but going there.
pub(super) fn is_on_its_way(entry: &OutboxEntry) -> bool {
    matches!(entry.phase, OutPhase::WaitingForSession | OutPhase::WaitingToSend { .. } | OutPhase::InFlight { .. })
}

/// Result of resolving or mutating an outbox entry.
#[derive(Default)]
pub(super) struct OutboxActions {
    pub put_back: Vec<(String, PromptText)>,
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
    /// Recently returned IDs can still arrive in an inbox snapshot taken before cancellation.
    returned: VecDeque<String>,
    inbox_sequence: u64,
    inbox_changes: HashMap<String, u64>,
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
    pub(super) fn from_unsent(unsent: Vec<Unsent>, may_have_session: bool) -> Self {
        let mut entries: Vec<OutboxEntry> = Vec::new();
        let mut by_id: HashMap<String, usize> = HashMap::new();
        for u in unsent {
            if u.id.is_empty() {
                continue;
            }
            if let Some(&idx) = by_id.get(&u.id) {
                if u.cancelling {
                    entries[idx].wish = Some(PendingWish::Cancel);
                }
                continue;
            }
            by_id.insert(u.id.clone(), entries.len());
            entries.push(OutboxEntry {
                id: u.id,
                text: u.text,
                phase: if may_have_session {
                    OutPhase::LostNeedCheck { message: CheckStatus::Needed, inbox: CheckStatus::Needed }
                } else {
                    OutPhase::UncertainConfirmed
                },
                wish: u.cancelling.then_some(PendingWish::Cancel),
                cancel_attempted: false,
                commit_revert: false,
            });
        }
        Self { entries, ..Self::default() }
    }

    pub(super) fn has_id(&self, id: &str) -> bool {
        self.was_returned(id) || self.entries.iter().any(|e| e.id == id)
    }

    pub(super) fn next_inbox_sequence(&mut self) -> u64 {
        self.inbox_sequence += 1;
        self.inbox_sequence
    }

    pub(super) fn record_inbox_change(&mut self, id: &str) {
        let seq = self.next_inbox_sequence();
        self.inbox_changes.insert(id.to_owned(), seq);
    }

    pub(super) fn record_inbox_event(&mut self, id: &str) {
        self.record_inbox_change(id);
        // A message lookup based on earlier inbox absence must not settle this ID.
        // During startup the event may still be waiting for the rest of the snapshot.
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.id == id)
            && matches!(entry.phase, OutPhase::LostNeedCheck { inbox: CheckStatus::Absent, .. })
        {
            entry.phase = OutPhase::LostNeedCheck { message: CheckStatus::Needed, inbox: CheckStatus::Needed };
        }
    }

    /// Keep removals as well as updates until the last snapshot that needs them has settled.
    pub(super) fn prune_inbox_changes(&mut self, oldest_snapshot: Option<u64>) {
        if let Some(seq) = oldest_snapshot {
            self.inbox_changes.retain(|_, change| *change > seq);
        } else {
            self.inbox_changes.clear();
        }
    }

    fn was_returned(&self, id: &str) -> bool {
        self.returned.iter().any(|previous| previous == id)
    }

    pub(super) fn record_return(&mut self, id: &str) -> bool {
        if self.was_returned(id) {
            return false;
        }
        if self.returned.len() == MAX_RECENT_RETURNS {
            self.returned.pop_front();
        }
        self.record_inbox_change(id);
        self.returned.push_back(id.to_owned());
        true
    }

    /// Adopts saved messages from another row of the same session into this outbox under their
    /// own IDs, deduplicating against already-delivered and already-tracked IDs. Never sends by
    /// itself. Returns `(needs_server_check, immediate_actions)`.
    pub(super) fn adopt(
        &mut self,
        unsent: Vec<Unsent>,
        in_conversation: &HashSet<String>,
        may_have_session: bool,
        connected: bool,
        has_session: bool,
    ) -> (bool, OutboxActions) {
        let mut needs_check = false;
        let mut actions = OutboxActions::default();
        for u in unsent {
            if u.id.is_empty() || in_conversation.contains(&u.id) || self.was_returned(&u.id) {
                continue;
            }
            if let Some(existing) = self.entries.iter_mut().find(|e| e.id == u.id) {
                if u.cancelling && !existing.wants_cancel() && !matches!(existing.phase, OutPhase::Cancelling { .. }) {
                    let sub = self.take_back(&u.id, connected, has_session, may_have_session);
                    actions.put_back.extend(sub.put_back);
                    if actions.notice.is_none() {
                        actions.notice = sub.notice;
                    }
                    actions.cancel_on_server.extend(sub.cancel_on_server);
                    actions.check_messages.extend(sub.check_messages);
                    actions.check_inbox |= sub.check_inbox;
                }
                continue;
            }
            if u.cancelling && !may_have_session {
                actions.put_back.push((u.id, u.text));
                continue;
            }
            let phase = if may_have_session {
                needs_check = true;
                OutPhase::LostNeedCheck { message: CheckStatus::Needed, inbox: CheckStatus::Needed }
            } else {
                OutPhase::UncertainConfirmed
            };
            self.entries.push(OutboxEntry {
                id: u.id,
                text: u.text,
                phase,
                wish: u.cancelling.then_some(PendingWish::Cancel),
                cancel_attempted: false,
                commit_revert: false,
            });
        }
        (needs_check, actions)
    }

    /// Resolves any restored `UncertainConfirmed` entries carrying a persisted Take Back intent
    /// when no session exists on the server.
    pub(super) fn resolve_cancelling_without_session(&mut self) -> OutboxActions {
        let mut actions = OutboxActions::default();
        let mut i = 0;
        while i < self.entries.len() {
            if matches!(self.entries[i].phase, OutPhase::UncertainConfirmed) && self.entries[i].wants_cancel() {
                let removed = self.entries.remove(i);
                actions.put_back.push((removed.id, removed.text));
            } else {
                i += 1;
            }
        }
        actions
    }

    /// Resolves all `LostNeedCheck` entries when the planned session is confirmed not to exist
    /// on the server (404).
    pub(super) fn on_planned_session_absent(&mut self) -> OutboxActions {
        let mut actions = OutboxActions::default();
        let mut i = 0;
        while i < self.entries.len() {
            if matches!(self.entries[i].phase, OutPhase::LostNeedCheck { .. })
                && self.resolve_absent_entry(i, &mut actions, false)
            {
                continue;
            }
            i += 1;
        }
        actions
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

    pub(super) fn enqueue_new(&mut self, id: String, text: PromptText, has_session: bool) {
        let phase = if has_session {
            OutPhase::WaitingToSend { retry_at: None, retries: 0 }
        } else {
            OutPhase::WaitingForSession
        };
        self.entries.push(OutboxEntry { id, text, phase, wish: None, cancel_attempted: false, commit_revert: false });
    }

    /// Records an explicit user-confirmed `SendCommitRevert` prompt already dispatched in flight.
    pub(super) fn enqueue_commit_revert_in_flight(
        &mut self,
        id: String,
        text: PromptText,
        ticket: u64,
        generation: u64,
    ) {
        self.entries.push(OutboxEntry {
            id,
            text,
            phase: OutPhase::InFlight { ticket, generation, retries: 0 },
            wish: None,
            cancel_attempted: false,
            commit_revert: true,
        });
    }

    pub(super) fn is_commit_revert(&self, id: &str) -> bool {
        self.entries.iter().any(|e| e.id == id && e.commit_revert)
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

    /// Returns the earliest pending `(id, text)` ready to send as `Request::Prompt`, preserving
    /// strict order: never dispatches while an earlier `Prompt` is `InFlight`, and never
    /// overtakes an earlier `WaitingToSend` whose retry deadline has not yet elapsed.
    pub(super) fn next_to_send(&self, now: Instant) -> Option<(String, PromptText)> {
        if self.has_in_flight_prompt() {
            return None;
        }
        let first_waiting = self.entries.iter().find(|e| matches!(e.phase, OutPhase::WaitingToSend { .. }))?;
        match first_waiting.phase {
            OutPhase::WaitingToSend { retry_at, .. } if retry_at.is_none_or(|t| now >= t) => {
                Some((first_waiting.id.clone(), first_waiting.text.clone()))
            }
            _ => None,
        }
    }

    pub(super) fn mark_in_flight(&mut self, id: &str, ticket: u64, generation: u64) {
        self.record_inbox_change(id);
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

    /// Clears in-flight check statuses and connected-only retry timers on disconnect so they do
    /// not stay stuck or spin while disconnected.
    pub(super) fn on_disconnected(&mut self) {
        for entry in &mut self.entries {
            match &mut entry.phase {
                OutPhase::LostNeedCheck { message, inbox } => {
                    if matches!(message, CheckStatus::InFlight(_)) {
                        *message = CheckStatus::Needed;
                    }
                    if matches!(inbox, CheckStatus::InFlight(_)) {
                        *inbox = CheckStatus::Needed;
                    }
                }
                OutPhase::WaitingToSend { retry_at, .. } => {
                    *retry_at = None;
                }
                _ => {}
            }
        }
        if let Some(creating) = &mut self.creating_session {
            creating.retry_at = None;
        }
    }

    /// Called on `Connected` for a new generation:
    /// - Any `InFlight` prompt from an earlier generation becomes `LostNeedCheck` (never auto-resent).
    /// - Any `WaitingToSend` clears its backoff timer and connected-retry count.
    /// - Any `Cancelling` clears its old ticket so it re-checks or cancels once inbox settles.
    /// - Any `UncertainConfirmed` or `LostNeedCheck` is reset to `LostNeedCheck` to verify against
    ///   the server's fresh inbox snapshot first, and only then `GET /message/{id}`.
    /// - Any pending `CreateSession` resets its connected-retry count and timer.
    pub(super) fn on_connected(&mut self, new_generation: u64, has_session: bool) {
        for entry in &mut self.entries {
            match &mut entry.phase {
                OutPhase::WaitingToSend { retry_at, retries } => {
                    *retry_at = None;
                    *retries = 0;
                }
                OutPhase::InFlight { generation, .. } if *generation < new_generation => {
                    entry.phase = OutPhase::LostNeedCheck { message: CheckStatus::Needed, inbox: CheckStatus::Needed };
                }
                OutPhase::LostNeedCheck { message, inbox } => {
                    *message = CheckStatus::Needed;
                    *inbox = CheckStatus::Needed;
                }
                OutPhase::UncertainConfirmed if has_session => {
                    entry.phase = OutPhase::LostNeedCheck { message: CheckStatus::Needed, inbox: CheckStatus::Needed };
                }
                OutPhase::Cancelling { .. } => {
                    entry.phase = OutPhase::LostNeedCheck { message: CheckStatus::Needed, inbox: CheckStatus::Needed };
                    entry.cancel_attempted = false;
                }
                _ => {}
            }
        }
        if let Some(creating) = &mut self.creating_session {
            creating.ticket = None;
            creating.retry_at = None;
            creating.retries = 0;
        }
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
        if in_flight_retries.is_some() {
            self.record_inbox_change(id);
        }
        match result {
            Ok(_) => {
                if already_in_conversation {
                    let removed = self.entries.remove(pos);
                    if removed.wants_cancel() || matches!(removed.phase, OutPhase::Cancelling { .. }) {
                        actions.notice = Some("That message was already delivered to OpenCode.".to_owned());
                    }
                    return actions;
                }
                // If SSE already moved this entry to `Queued`, `Cancelling`, etc., do not
                // re-transition or issue a second `CancelInbox`.
                if in_flight_retries.is_none() {
                    return actions;
                }
                if self.entries[pos].wants_cancel() {
                    self.entries[pos].phase = OutPhase::Cancelling { ticket: None };
                    self.entries[pos].cancel_attempted = true;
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
                if self.entries[pos].wants_cancel() || self.entries[pos].commit_revert {
                    let removed = self.entries.remove(pos);
                    let notify = removed.commit_revert && !removed.wants_cancel();
                    actions.put_back.push((removed.id, removed.text));
                    if notify {
                        actions.notice =
                            Some("Could not send the message to OpenCode — undo is still staged.".to_owned());
                    }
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
                // `Lost` (or unreadable response): NEVER auto-resend. Check Inbox FIRST, and only
                // check `GET /message/{id}` if Inbox confirms absent (prevents delivery-between-reads).
                self.entries[pos].phase =
                    OutPhase::LostNeedCheck { message: CheckStatus::Needed, inbox: CheckStatus::Needed };
                if connected {
                    actions.check_inbox = true;
                }
            }
            Err(RequestError::Refused { status, tag, message }) => {
                if in_flight_retries.is_none() {
                    return actions;
                }
                if self.entries[pos].wants_cancel() || self.entries[pos].commit_revert {
                    let removed = self.entries.remove(pos);
                    let notify = removed.commit_revert && !removed.wants_cancel();
                    actions.put_back.push((removed.id, removed.text));
                    if notify {
                        actions.notice = Some(format_refusal(*status, tag, message));
                    }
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
        if item_type == "compaction" {
            return actions;
        }
        if item_type != "user" {
            self.synthetic_inbox.insert(inbox_id.to_owned(), item.clone());
            return actions;
        }
        if already_in_conversation || self.was_returned(inbox_id) {
            return actions;
        }
        let text = PromptText::read(&item["payload"]);
        if let Some(entry) = self.entries.iter_mut().find(|e| e.id == inbox_id) {
            if !text.is_empty() && entry.text.is_empty() {
                entry.text = text;
            }
            if entry.wants_cancel() {
                // Enqueue events can trail an ambiguous DELETE. Wait for its inbox check.
                if !entry.cancel_attempted && !matches!(entry.phase, OutPhase::Cancelling { ticket: Some(_) }) {
                    entry.phase = OutPhase::Cancelling { ticket: None };
                    entry.cancel_attempted = true;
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
                cancel_attempted: false,
                commit_revert: false,
            });
        }
        actions
    }

    /// Handles `session.inbox.delivered` SSE event. Returns `(delivered_user_text, synthetic_item, actions)`.
    pub(super) fn on_inbox_delivered(&mut self, inbox_id: &str) -> (Option<PromptText>, Option<Value>, OutboxActions) {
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
            actions.put_back.push((entry.id, entry.text));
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
    /// Searches the entire bounded response for IDs already in our outbox, capping only how many
    /// foreign/external rows are added and displayed.
    pub(super) fn apply_inbox_snapshot(
        &mut self,
        arr: &[Value],
        in_conversation: &HashSet<String>,
        sequence: u64,
        ticket: u64,
    ) -> OutboxActions {
        let mut actions = OutboxActions::default();
        let mut live_user_ids: HashSet<String> = HashSet::new();
        let mut external_seen = 0usize;
        for item in arr {
            let Some(id) = item.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) else { continue };
            if self.inbox_changes.get(id).is_some_and(|&change| change > sequence) {
                continue;
            }
            let item_type = item.get("type").and_then(Value::as_str).unwrap_or("user");
            if item_type == "compaction" {
                continue;
            }
            if item_type != "user" {
                if self.synthetic_inbox.len() < MAX_EXTERNAL_INBOX || self.synthetic_inbox.contains_key(id) {
                    self.synthetic_inbox.insert(id.to_owned(), item.clone());
                    self.inbox_changes.insert(id.to_owned(), sequence);
                }
                continue;
            }
            if in_conversation.contains(id) || self.was_returned(id) {
                continue;
            }
            let text = PromptText::read(&item["payload"]);
            if let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) {
                live_user_ids.insert(id.to_owned());
                self.inbox_changes.insert(id.to_owned(), sequence);
                if !text.is_empty() && entry.text.is_empty() {
                    entry.text = text;
                }
                if entry.wants_cancel() {
                    if entry.cancel_attempted {
                        if matches!(entry.phase, OutPhase::LostNeedCheck { .. }) {
                            // Offer an explicit retry while still honoring a late cancellation event.
                            entry.phase = OutPhase::Queued { external: false };
                        }
                    } else {
                        // Restored Take Back intent (or reconnect while Cancelling): cancel once
                        // on the server now that inbox confirms the prompt is still queued.
                        entry.phase = OutPhase::Cancelling { ticket: None };
                        entry.cancel_attempted = true;
                        actions.cancel_on_server.push(id.to_owned());
                    }
                } else if !matches!(entry.phase, OutPhase::Cancelling { .. }) {
                    // Found in inbox: drop any pending Resend wish and show as Queued.
                    entry.wish = None;
                    entry.phase = OutPhase::Queued { external: false };
                }
            } else if external_seen < MAX_EXTERNAL_INBOX {
                external_seen += 1;
                live_user_ids.insert(id.to_owned());
                self.inbox_changes.insert(id.to_owned(), sequence);
                self.entries.push(OutboxEntry {
                    id: id.to_owned(),
                    text,
                    phase: OutPhase::Queued { external: true },
                    wish: None,
                    cancel_attempted: false,
                    commit_revert: false,
                });
            }
        }

        // Reconcile entries NOT present in the inbox snapshot.
        let mut i = 0;
        while i < self.entries.len() {
            let id = self.entries[i].id.clone();
            if live_user_ids.contains(&id) || self.inbox_changes.get(&id).is_some_and(|&change| change > sequence) {
                i += 1;
                continue;
            }
            match &mut self.entries[i].phase {
                OutPhase::Queued { external: true } => {
                    self.inbox_changes.insert(id, sequence);
                    self.entries.remove(i);
                }
                OutPhase::Queued { external: false } => {
                    // Was queued on the server, now absent from inbox and not in the loaded page:
                    // verify via `GET /message/{id}` whether it was delivered or cancelled elsewhere.
                    self.entries[i].phase =
                        OutPhase::LostNeedCheck { message: CheckStatus::Needed, inbox: CheckStatus::Absent };
                    self.inbox_changes.insert(id.clone(), sequence);
                    actions.check_messages.push(id);
                    i += 1;
                }
                OutPhase::Cancelling { ticket: None } => {
                    // Was being cancelled across reconnect and is no longer in inbox: verify
                    // whether it was delivered before putting text back.
                    self.entries[i].phase =
                        OutPhase::LostNeedCheck { message: CheckStatus::Needed, inbox: CheckStatus::Absent };
                    self.inbox_changes.insert(id.clone(), sequence);
                    actions.check_messages.push(id);
                    i += 1;
                }
                OutPhase::LostNeedCheck { message, inbox } => {
                    self.inbox_changes.insert(id.clone(), sequence);
                    *inbox = CheckStatus::Absent;
                    if *message == CheckStatus::Needed {
                        // Phase 2: inbox confirmed absent, now check `GET /message/{id}` so
                        // delivery between the two reads cannot appear absent from both.
                        actions.check_messages.push(id);
                    }
                    i += 1;
                }
                _ => {
                    i += 1;
                }
            }
        }
        // A superseded snapshot may still own a check. Release only that ticket.
        for entry in &mut self.entries {
            if let OutPhase::LostNeedCheck { inbox, .. } = &mut entry.phase
                && *inbox == CheckStatus::InFlight(ticket)
            {
                *inbox = CheckStatus::Needed;
            }
        }
        actions
    }

    /// Called when `GET /api/session/{id}/message/{msg_id}` returns 404 (confirmed NOT delivered).
    pub(super) fn on_message_absent(&mut self, msg_id: &str, ticket: u64) -> OutboxActions {
        let mut actions = OutboxActions::default();
        let Some(pos) = self.entries.iter().position(|e| e.id == msg_id) else {
            return actions;
        };
        if let OutPhase::LostNeedCheck { message, inbox } = &self.entries[pos].phase
            && *message == CheckStatus::InFlight(ticket)
            && *inbox == CheckStatus::Absent
        {
            self.resolve_absent_entry(pos, &mut actions, true);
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
                // Keep `PendingWish::Cancel` if we are confirming a cancellation so the text stays
                // marked as Cancelling until confirmed; clear a pending `Resend` wish so the user
                // sees the failure and can click again.
                if entry.wish == Some(PendingWish::Resend) {
                    entry.wish = None;
                }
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
                    if entry.wish == Some(PendingWish::Resend) {
                        entry.wish = None;
                    }
                    actions.notice = Some("Could not check message status with OpenCode. Try again.".to_owned());
                }
            }
        }
        actions
    }

    /// Finalizes a `LostNeedCheck` entry once confirmed absent from BOTH `Inbox` and `Message`
    /// (or once a planned session is confirmed 404).
    /// Returns `true` if the entry was removed from `self.entries`.
    fn resolve_absent_entry(&mut self, pos: usize, actions: &mut OutboxActions, has_session: bool) -> bool {
        match self.entries[pos].wish.take() {
            Some(PendingWish::Cancel) => {
                let removed = self.entries.remove(pos);
                actions.put_back.push((removed.id, removed.text));
                true
            }
            Some(PendingWish::Resend) => {
                self.entries[pos].phase = if has_session {
                    OutPhase::WaitingToSend { retry_at: None, retries: 0 }
                } else {
                    OutPhase::WaitingForSession
                };
                false
            }
            None => {
                self.entries[pos].phase = OutPhase::UncertainConfirmed;
                false
            }
        }
    }

    /// Handles `Command::TakeBack(id)`.
    pub(super) fn take_back(
        &mut self,
        id: &str,
        connected: bool,
        has_session: bool,
        may_have_session: bool,
    ) -> OutboxActions {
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
                actions.put_back.push((removed.id, removed.text));
            }
            OutPhase::Queued { .. } => {
                self.entries[pos].wish = Some(PendingWish::Cancel);
                if connected && has_session {
                    self.entries[pos].phase = OutPhase::Cancelling { ticket: None };
                    self.entries[pos].cancel_attempted = true;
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
                if !may_have_session {
                    let removed = self.entries.remove(pos);
                    actions.put_back.push((removed.id, removed.text));
                } else {
                    // Last click wins: overwrites any prior `Resend` wish.
                    self.entries[pos].wish = Some(PendingWish::Cancel);
                    if connected && has_session {
                        // Read Inbox before Message when checking absence.
                        if inbox == CheckStatus::Needed {
                            actions.check_inbox = true;
                        } else if inbox == CheckStatus::Absent && message == CheckStatus::Needed {
                            actions.check_messages.push(id.to_owned());
                        }
                    } else if !connected {
                        actions.notice =
                            Some("Will check with OpenCode when connected before taking this message back.".to_owned());
                    }
                }
            }
        }
        actions
    }

    pub(super) fn mark_cancel_ticket(&mut self, id: &str, ticket: u64) {
        self.record_inbox_change(id);
        if let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) {
            entry.phase = OutPhase::Cancelling { ticket: Some(ticket) };
            entry.cancel_attempted = true;
        }
    }

    /// Handles `Reply` to `Request::CancelInbox`.
    pub(super) fn on_cancel_reply(
        &mut self,
        id: &str,
        ticket: u64,
        result: Result<&Value, &RequestError>,
        already_in_conversation: bool,
        connected: bool,
    ) -> OutboxActions {
        let mut actions = OutboxActions::default();
        let Some(pos) = self.entries.iter().position(|e| e.id == id) else {
            return actions;
        };
        // Only the active cancellation ticket owns this transition.
        if !matches!(self.entries[pos].phase, OutPhase::Cancelling { ticket: Some(t) } if t == ticket) {
            return actions;
        }
        self.record_inbox_change(id);
        match result {
            Ok(_) => {
                let removed = self.entries.remove(pos);
                actions.put_back.push((removed.id, removed.text));
            }
            Err(RequestError::Refused { status: 404 | 409, .. }) => {
                if already_in_conversation {
                    self.entries.remove(pos);
                    actions.notice = Some("That message was already delivered to OpenCode.".to_owned());
                } else if connected {
                    // Server confirmed absent from inbox (404/409); check `GET /message/{id}`
                    // before PutBack, keeping `PendingWish::Cancel` so `Status` stays `Cancelling`.
                    self.entries[pos].wish = Some(PendingWish::Cancel);
                    self.entries[pos].phase =
                        OutPhase::LostNeedCheck { message: CheckStatus::Needed, inbox: CheckStatus::Absent };
                    actions.check_messages.push(id.to_owned());
                } else {
                    self.entries[pos].wish = Some(PendingWish::Cancel);
                    self.entries[pos].phase =
                        OutPhase::LostNeedCheck { message: CheckStatus::Needed, inbox: CheckStatus::Needed };
                }
            }
            Err(RequestError::NotSent | RequestError::Lost | RequestError::Unreadable(_)) => {
                // Not certain it won't run: keep ID, text, and pending cancellation (`Cancelling`)
                // in `Status.outgoing` until reconciliation confirms delivery or cancellation.
                self.entries[pos].wish = Some(PendingWish::Cancel);
                self.entries[pos].cancel_attempted = true;
                self.entries[pos].phase =
                    OutPhase::LostNeedCheck { message: CheckStatus::Needed, inbox: CheckStatus::Needed };
                actions.notice = Some("Could not confirm cancellation of the queued message.".to_owned());
                if connected {
                    actions.check_inbox = true;
                }
            }
            Err(RequestError::Refused { status, tag, message }) => {
                self.entries[pos].wish = None;
                self.entries[pos].cancel_attempted = false;
                self.entries[pos].phase = OutPhase::Queued { external: false };
                actions.notice = Some(format_refusal(*status, tag, message));
            }
        }
        actions
    }

    /// Handles `Command::Resend(id)`: explicit user click to send the exact same ID and text
    /// again for an `Uncertain` or `Failed` message.
    ///
    /// On `LostNeedCheck` with an existing or planned session, remembers the wish instead of
    /// sending at once and carries it out only if the check confirms the ID is absent.
    pub(super) fn resend(
        &mut self,
        id: &str,
        connected: bool,
        has_session: bool,
        may_have_session: bool,
    ) -> OutboxActions {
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
                if !may_have_session {
                    entry.wish = None;
                    entry.phase = OutPhase::WaitingForSession;
                } else {
                    // Last click wins: overwrites any prior `Cancel` wish.
                    entry.wish = Some(PendingWish::Resend);
                    if connected && has_session {
                        // Read Inbox before Message when checking absence.
                        if inbox == CheckStatus::Needed {
                            actions.check_inbox = true;
                        } else if inbox == CheckStatus::Absent && message == CheckStatus::Needed {
                            actions.check_messages.push(id.to_owned());
                        }
                    } else if !connected {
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

/// Formats an HTTP refusal into local UI text with status and safe `_tag` only, never echoing
/// arbitrary server `message` text (which could reflect credentials or untrusted content).
pub(super) fn format_refusal(status: u16, tag: &str, _message: &str) -> String {
    if let Some(reason) = crate::opencode_chat::types::RevertWriteBlock::from_tag(tag) {
        return reason.message().to_owned();
    }
    let safe_tag: String =
        tag.trim().chars().take(64).filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')).collect();
    if status == 409 || safe_tag == "ConflictError" {
        return "OpenCode rejected the request because its ID conflicts with an existing record (HTTP 409).".to_owned();
    }
    let base = match status {
        400 => "OpenCode could not accept the request",
        401 => "OpenCode rejected the credentials",
        403 => "OpenCode denied permission for the request",
        404 => "OpenCode could not find the requested item",
        413 => "The request was too large for OpenCode",
        422 => "OpenCode rejected the request parameters",
        429 => "OpenCode is rate-limiting requests",
        500..=599 => "The OpenCode server returned an internal error",
        _ => "OpenCode refused the request",
    };
    if safe_tag.is_empty() {
        format!("{base} (HTTP {status}).")
    } else {
        format!("{base} (HTTP {status}, {safe_tag}).")
    }
}

/// Generates a cryptographically random OpenCode ID (`msg_<24 hex>` or `ses_<24 hex>`).
pub(crate) fn generate_id(prefix: &str) -> String {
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
