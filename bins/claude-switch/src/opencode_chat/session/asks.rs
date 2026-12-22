//! Pending permissions and typed forms (main session + confirmed subagents), plus agent and
//! model catalog filtering and selection tracking.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::opencode_chat::panels::MAX_CHILDREN_PER_PAGE;
use crate::opencode_chat::types::{
    AgentInfo, Ask, AskKey, AskKind, Choice, Decision, Field, FieldKind, FormAsk, ModelInfo, ModelRef, PermissionAsk,
    RequestList, RequestLists, RequestOutcome,
};

const MAX_ASKS: usize = 128;
const MAX_SETTLED_REMEMBERED: usize = 512;
const MAX_RESOURCES: usize = 256;
const MAX_PERMISSION_TEXT_BYTES: usize = 64 * 1024;
const MAX_PERMISSION_SCOPE_BYTES: usize = 256 * 1024;
const MAX_FIELDS: usize = 64;
const MAX_OPTIONS: usize = 128;
pub(super) const MAX_CATALOG_RETRIES: u8 = 5;
pub(super) const ASK_CONFIRM_DELAY: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StartAnswerError {
    /// Key (session, id, or revision) no longer matches any pending ask.
    Stale,
    /// An answer HTTP request is already in flight or awaiting settlement confirmation.
    AlreadyAnswering,
    /// A previous reply was lost; waiting for a fresh server list to confirm it is still pending.
    AwaitingConfirm,
    /// Permission scope was incomplete; only `Decision::Reject` is permitted natively.
    IncompleteScope,
}

#[derive(Clone, Debug)]
struct PendingAsk {
    // List reads are sequenced at dispatch. An event received while a read
    // is in flight must survive an older empty list or older request body.
    observed_at: u64,
    kind: AskKind,
    key: AskKey,
    ask: Ask,
    answering: bool,
    /// When `Some(seq)`, the ask cannot be answered again until a list snapshot issued with
    /// `snapshot_seq > seq` still includes it.
    needs_reconfirm_after: Option<u64>,
    confirm_at: Option<Instant>,
}

impl PendingAsk {
    fn settled_in(&self, lists: &RequestLists) -> bool {
        lists.settled.contains_key(&(self.kind, self.key.session.clone(), self.key.id.clone()))
    }
}

#[derive(Default)]
pub(super) struct AsksState {
    /// Confirmed descendant sessions: `child_session_id -> display_label`.
    children: HashMap<String, String>,
    /// Oldest first.
    entries: Vec<PendingAsk>,
    /// Bounded recent settled `(kind, session, id)` so late child snapshots cannot resurrect
    /// an ask already settled by an event in this generation.
    settled_order: VecDeque<(AskKind, String, String)>,
    next_revision: u64,
    refresh_seq: u64,
    pub(super) lists: Arc<RequestLists>,
}

impl AsksState {
    fn alloc_revision(&mut self) -> u64 {
        let rev = self.next_revision.max(1);
        self.next_revision = rev.saturating_add(1);
        rev
    }

    pub(super) fn next_refresh_seq(&mut self) -> u64 {
        self.refresh_seq = self.refresh_seq.saturating_add(1);
        self.refresh_seq
    }

    /// Called on every new `Connected`: clears per-generation settled memory, suspends pending
    /// timers, marks any previously in-flight answers as needing fresh confirmation, and bumps
    /// every pending ask's revision so stale UI clicks from the previous connection cannot fire.
    pub(super) fn on_connected(&mut self) {
        self.entries.retain(|entry| !entry.settled_in(&self.lists));
        self.lists = Arc::default();
        self.settled_order.clear();
        let seq = self.refresh_seq;
        for idx in 0..self.entries.len() {
            let rev = self.alloc_revision();
            let entry = &mut self.entries[idx];
            entry.confirm_at = None;
            if entry.answering {
                entry.answering = false;
                entry.needs_reconfirm_after = Some(seq);
            }
            set_entry_revision(entry, rev);
        }
    }

    /// Called on disconnect: clears connected-only confirmation timers and locks any in-flight
    /// answer behind fresh list confirmation.
    pub(super) fn on_disconnected(&mut self) {
        let seq = self.refresh_seq;
        for entry in &mut self.entries {
            entry.confirm_at = None;
            if entry.answering {
                entry.answering = false;
                entry.needs_reconfirm_after = Some(seq);
            }
        }
    }

    pub(super) fn pending_sessions(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().filter(|e| !e.settled_in(&self.lists)).map(|e| e.key.session.as_str())
    }

    pub(super) fn forget_child(&mut self, id: &str) {
        self.children.remove(id);
        let lists = Arc::make_mut(&mut self.lists);
        lists.permissions.remove(id);
        lists.forms.remove(id);
    }

    pub(super) fn is_owned_session(&self, root: Option<&str>, sid: &str) -> bool {
        root == Some(sid) || self.children.contains_key(sid)
    }

    pub(super) fn subagent_label(&self, root: Option<&str>, sid: &str) -> Option<String> {
        if root == Some(sid) { None } else { self.children.get(sid).cloned() }
    }

    /// Records a child session if `parent_id` is the root session or an already-confirmed child.
    /// Returns `true` if this child is newly known.
    pub(super) fn register_child(
        &mut self,
        root: Option<&str>,
        child_id: &str,
        parent_id: &str,
        label: Option<&str>,
    ) -> bool {
        if child_id.is_empty()
            || child_id.len() > 512
            || root == Some(child_id)
            || !self.is_owned_session(root, parent_id)
        {
            return false;
        }
        let clean_label: String =
            label.filter(|s| !s.trim().is_empty()).unwrap_or(child_id).chars().take(512).collect();
        if let Some(existing) = self.children.get_mut(child_id) {
            if !clean_label.is_empty() && *existing == child_id && clean_label != child_id {
                *existing = clean_label.clone();
                self.refresh_subagent_labels(child_id, &clean_label);
            }
            return false;
        }
        self.children.insert(child_id.to_owned(), clean_label);
        true
    }

    /// Parses a `GET /api/session?parentID=<parent>` reply and registers confirmed children.
    /// Returns the list of all confirmed child IDs from the reply so their asks can be fetched.
    pub(super) fn apply_children_snapshot(
        &mut self,
        root: Option<&str>,
        expected_parent: &str,
        body: &Value,
    ) -> Vec<String> {
        let Some(arr) = extract_data_array(body) else { return Vec::new() };
        let mut child_ids = Vec::new();
        for item in arr.iter().take(MAX_CHILDREN_PER_PAGE) {
            let Some(id) = item.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) else { continue };
            let Some(parent) = item.get("parentID").and_then(Value::as_str) else { continue };
            // Verify ancestry strictly: never adopt an unverified session.
            if parent != expected_parent || !self.is_owned_session(root, parent) {
                continue;
            }
            let label = item
                .get("title")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .or_else(|| item.get("agent").and_then(Value::as_str).filter(|s| !s.trim().is_empty()));
            self.register_child(root, id, parent, label);
            if self.children.contains_key(id) {
                child_ids.push(id.to_owned());
            }
        }
        child_ids
    }

    fn refresh_subagent_labels(&mut self, child_id: &str, label: &str) {
        for idx in 0..self.entries.len() {
            if self.entries[idx].key.session == child_id {
                let changed = match &mut self.entries[idx].ask {
                    Ask::Permission(p) => {
                        if p.subagent.as_deref() != Some(label) {
                            p.subagent = Some(label.to_owned());
                            true
                        } else {
                            false
                        }
                    }
                    Ask::Form(f) => {
                        if f.subagent.as_deref() != Some(label) {
                            f.subagent = Some(label.to_owned());
                            true
                        } else {
                            false
                        }
                    }
                };
                if changed {
                    let rev = self.alloc_revision();
                    set_entry_revision(&mut self.entries[idx], rev);
                }
            }
        }
    }

    pub(super) fn upsert_permission_value(&mut self, root: Option<&str>, value: &Value) -> bool {
        let Some(perm) = parse_permission(root, self, value) else { return false };
        let key = (AskKind::Permission, perm.key.session.clone(), perm.key.id.clone());
        if self.lists.settled.contains_key(&key) {
            return false;
        }
        let session = perm.key.session.clone();
        let id = perm.key.id.clone();
        self.upsert_entry(AskKind::Permission, session, id, Ask::Permission(perm), None)
    }

    pub(super) fn upsert_form_value(&mut self, root: Option<&str>, value: &Value) -> bool {
        // Ignore forms whose state is already answered or cancelled.
        if let Some(status) = value.get("state").and_then(|s| s.get("status")).and_then(Value::as_str)
            && status != "pending"
        {
            return false;
        }
        let Some(form) = parse_form(root, self, value) else { return false };
        let key = (AskKind::Form, form.key.session.clone(), form.key.id.clone());
        if self.lists.settled.contains_key(&key) {
            return false;
        }
        let session = form.key.session.clone();
        let id = form.key.id.clone();
        self.upsert_entry(AskKind::Form, session, id, Ask::Form(form), None)
    }

    fn upsert_entry(
        &mut self,
        kind: AskKind,
        session: String,
        id: String,
        mut ask: Ask,
        snapshot_seq: Option<u64>,
    ) -> bool {
        let observed_at = snapshot_seq.unwrap_or_else(|| self.next_refresh_seq());
        if let Some(idx) =
            self.entries.iter().position(|e| e.kind == kind && e.key.session == session && e.key.id == id)
        {
            if self.entries[idx].observed_at > observed_at {
                return false;
            }
            self.entries[idx].observed_at = observed_at;
            let content_changed = !ask_content_eq(&self.entries[idx].ask, &ask);
            let reconfirmed = snapshot_seq
                .is_some_and(|seq| self.entries[idx].needs_reconfirm_after.is_some_and(|after| seq > after));
            if !content_changed && !reconfirmed {
                return false;
            }
            let rev = self.alloc_revision();
            set_ask_revision(&mut ask, rev);
            let existing = &mut self.entries[idx];
            if content_changed {
                existing.ask = ask;
            }
            if reconfirmed {
                existing.needs_reconfirm_after = None;
            }
            set_entry_revision(existing, rev);
            return true;
        }
        if self.entries.len() >= MAX_ASKS {
            return false;
        }
        let rev = self.alloc_revision();
        set_ask_revision(&mut ask, rev);
        let key = AskKey { session, id, revision: rev };
        self.entries.push(PendingAsk {
            observed_at,
            kind,
            key,
            ask,
            answering: false,
            needs_reconfirm_after: None,
            confirm_at: None,
        });
        true
    }

    /// Record absence only for complete, readable lists. The card queue can be
    /// capped or changed by a subsequent event, so it cannot prove absence.
    fn record_list(&mut self, kind: AskKind, session: &str, rows: &[Value], sequence: u64) {
        if rows.len() > MAX_ASKS {
            return;
        }
        let mut ids = HashSet::new();
        let mut outcomes = HashMap::new();
        for row in rows {
            let Some(id) = row["id"].as_str().filter(|id| !id.is_empty()) else { return };
            if row["sessionID"].as_str() != Some(session) {
                return;
            }
            if !ids.insert(id.to_owned()) {
                return;
            }
            if let Some(outcome) = request_outcome(row) {
                outcomes.insert(id.to_owned(), outcome);
            }
        }
        let lists = Arc::make_mut(&mut self.lists);
        let by_session = match kind {
            AskKind::Form => &mut lists.forms,
            AskKind::Permission => &mut lists.permissions,
        };
        if by_session.get(session).is_none_or(|old| old.sequence < sequence) {
            by_session.insert(session.to_owned(), RequestList { sequence, ids, outcomes });
        }
    }

    /// Replaces all pending permissions for `session` with the server snapshot (keeping any that
    /// were not settled and preserving oldest-first order for already-known entries).
    pub(super) fn apply_permissions_snapshot(
        &mut self,
        root: Option<&str>,
        session: &str,
        body: &Value,
        snapshot_seq: u64,
    ) {
        let Some(arr) = extract_data_array(body) else { return };
        if self.is_owned_session(root, session) && body["more"] != true {
            self.record_list(AskKind::Permission, session, arr, snapshot_seq);
        }
        let mut live_ids: HashSet<String> = HashSet::new();
        for item in arr.iter().take(MAX_ASKS) {
            if request_outcome(item).is_some() {
                continue;
            }
            if let Some(perm) = parse_permission(root, self, item) {
                if perm.key.session != session {
                    continue;
                }
                let key = (AskKind::Permission, perm.key.session.clone(), perm.key.id.clone());
                if self.lists.settled.contains_key(&key) {
                    continue;
                }
                let sid = perm.key.session.clone();
                let id = perm.key.id.clone();
                live_ids.insert(id.clone());
                self.upsert_entry(AskKind::Permission, sid, id, Ask::Permission(perm), Some(snapshot_seq));
            }
        }
        self.entries.retain(|e| {
            e.observed_at > snapshot_seq
                || e.kind != AskKind::Permission
                || e.key.session != session
                || live_ids.contains(&e.key.id)
        });
    }

    /// Replaces all pending forms for `session` with the server snapshot.
    pub(super) fn apply_forms_snapshot(&mut self, root: Option<&str>, session: &str, body: &Value, snapshot_seq: u64) {
        let Some(arr) = extract_data_array(body) else { return };
        if self.is_owned_session(root, session) && body["more"] != true {
            self.record_list(AskKind::Form, session, arr, snapshot_seq);
        }
        let mut live_ids: HashSet<String> = HashSet::new();
        for item in arr.iter().take(MAX_ASKS) {
            if request_outcome(item).is_some() {
                continue;
            }
            if let Some(form) = parse_form(root, self, item) {
                if form.key.session != session {
                    continue;
                }
                let key = (AskKind::Form, form.key.session.clone(), form.key.id.clone());
                if self.lists.settled.contains_key(&key) {
                    continue;
                }
                let sid = form.key.session.clone();
                let id = form.key.id.clone();
                live_ids.insert(id.clone());
                self.upsert_entry(AskKind::Form, sid, id, Ask::Form(form), Some(snapshot_seq));
            }
        }
        self.entries.retain(|e| {
            e.observed_at > snapshot_seq
                || e.kind != AskKind::Form
                || e.key.session != session
                || live_ids.contains(&e.key.id)
        });
    }

    fn remember_settlement(&mut self, kind: AskKind, session: &str, id: &str, outcome: RequestOutcome) {
        let key = (kind, session.to_owned(), id.to_owned());
        let settled = &mut Arc::make_mut(&mut self.lists).settled;
        // A late 404/409 cannot replace a more specific event.
        if let std::collections::hash_map::Entry::Vacant(slot) = settled.entry(key.clone()) {
            slot.insert(outcome);
            self.settled_order.push_back(key);
            if self.settled_order.len() > MAX_SETTLED_REMEMBERED
                && let Some(old) = self.settled_order.pop_front()
            {
                settled.remove(&old);
            }
        }
    }

    pub(super) fn mark_settled(&mut self, kind: AskKind, session: &str, id: &str, outcome: RequestOutcome) -> bool {
        self.remember_settlement(kind, session, id, outcome);
        let before = self.entries.len();
        self.entries.retain(|e| !(e.kind == kind && e.key.session == session && e.key.id == id));
        self.entries.len() != before
    }

    /// Validates an answer against the exact `(session, id, revision)` key, pending-confirmation
    /// state, and permission scope completeness.
    pub(super) fn start_answer(
        &mut self,
        kind: AskKind,
        key: &AskKey,
        decision: Option<Decision>,
    ) -> Result<(), StartAnswerError> {
        let Some(entry) = self.entries.iter_mut().find(|e| e.kind == kind && e.key == *key) else {
            return Err(StartAnswerError::Stale);
        };
        if entry.answering {
            return Err(StartAnswerError::AlreadyAnswering);
        }
        if entry.needs_reconfirm_after.is_some() {
            return Err(StartAnswerError::AwaitingConfirm);
        }
        if kind == AskKind::Permission
            && let Ask::Permission(p) = &entry.ask
            && p.incomplete
            && decision != Some(Decision::Reject)
        {
            return Err(StartAnswerError::IncompleteScope);
        }
        entry.answering = true;
        entry.confirm_at = None;
        Ok(())
    }

    /// Called when an answer HTTP request returned 204/200: if the ask is still present (the
    /// settlement event hasn't arrived yet), schedule a confirmation poll at `now + ASK_CONFIRM_DELAY`.
    pub(super) fn write_succeeded(
        &mut self,
        kind: AskKind,
        session: &str,
        id: &str,
        outcome: RequestOutcome,
        now: Instant,
    ) -> Option<Instant> {
        // Hide the card immediately. The pane checks the outcome before clearing text. The worker still
        // tracks it until its event or confirmation poll as before.
        self.remember_settlement(kind, session, id, outcome);
        let entry = self.entries.iter_mut().find(|e| e.kind == kind && e.key.session == session && e.key.id == id)?;
        let at = now + ASK_CONFIRM_DELAY;
        entry.confirm_at = Some(at);
        Some(at)
    }

    /// Called when an answer HTTP request was explicitly refused by the server (non-404/409).
    /// Clears `answering` so the user can retry manually.
    pub(super) fn answer_refused(&mut self, kind: AskKind, session: &str, id: &str) {
        if let Some(entry) =
            self.entries.iter_mut().find(|e| e.kind == kind && e.key.session == session && e.key.id == id)
        {
            entry.answering = false;
            entry.confirm_at = None;
        }
    }

    /// Called when an answer HTTP request was `NotSent`, `Lost`, or `Unreadable`.
    /// Prevents answering again until a fresh list snapshot confirms the request is still pending.
    pub(super) fn answer_lost(&mut self, kind: AskKind, session: &str, id: &str) {
        let seq = self.refresh_seq;
        if let Some(entry) =
            self.entries.iter_mut().find(|e| e.kind == kind && e.key.session == session && e.key.id == id)
        {
            entry.answering = false;
            entry.confirm_at = None;
            entry.needs_reconfirm_after = Some(seq);
        }
    }

    /// Returns due `(kind, session)` pairs whose settlement confirmation timer has elapsed,
    /// clearing those timers.
    pub(super) fn take_due_confirmations(&mut self, now: Instant) -> Vec<(AskKind, String)> {
        let mut due = Vec::new();
        for entry in &mut self.entries {
            if entry.confirm_at.is_some_and(|at| now >= at) {
                entry.confirm_at = None;
                let pair = (entry.kind, entry.key.session.clone());
                if !due.contains(&pair) {
                    due.push(pair);
                }
            }
        }
        due
    }

    pub(super) fn next_deadline(&self) -> Option<Instant> {
        self.entries.iter().filter_map(|e| e.confirm_at).min()
    }

    pub(super) fn snapshot(&self) -> Vec<Ask> {
        self.entries.iter().filter(|e| !e.settled_in(&self.lists)).map(|e| e.ask.clone()).collect()
    }
}

fn request_outcome(row: &Value) -> Option<RequestOutcome> {
    match row.get("state")?.get("status")?.as_str()? {
        "pending" => None,
        "answered" => Some(RequestOutcome::Answered),
        "cancelled" | "canceled" => Some(RequestOutcome::Cancelled),
        "rejected" => Some(RequestOutcome::Rejected),
        "expired" => Some(RequestOutcome::Expired),
        _ => Some(RequestOutcome::Closed),
    }
}

fn set_ask_revision(ask: &mut Ask, revision: u64) {
    match ask {
        Ask::Permission(p) => p.key.revision = revision,
        Ask::Form(f) => f.key.revision = revision,
    }
}

fn set_entry_revision(entry: &mut PendingAsk, revision: u64) {
    entry.key.revision = revision;
    set_ask_revision(&mut entry.ask, revision);
}

fn ask_content_eq(a: &Ask, b: &Ask) -> bool {
    match (a, b) {
        (Ask::Permission(x), Ask::Permission(y)) => {
            x.key.session == y.key.session
                && x.key.id == y.key.id
                && x.subagent == y.subagent
                && x.action == y.action
                && x.resources == y.resources
                && x.save == y.save
                && x.message == y.message
                && x.incomplete == y.incomplete
        }
        (Ask::Form(x), Ask::Form(y)) => {
            x.key.session == y.key.session
                && x.key.id == y.key.id
                && x.subagent == y.subagent
                && x.title == y.title
                && x.description == y.description
                && x.fields == y.fields
        }
        _ => false,
    }
}

fn parse_scope_list(
    obj: &serde_json::Map<String, Value>,
    field: &str,
    budget: &mut usize,
    incomplete: &mut bool,
) -> Vec<String> {
    let Some(raw) = obj.get(field) else {
        return Vec::new();
    };
    if raw.is_null() {
        return Vec::new();
    }
    let Some(arr) = raw.as_array() else {
        *incomplete = true;
        return Vec::new();
    };
    if arr.len() > MAX_RESOURCES {
        *incomplete = true;
    }
    let mut out = Vec::with_capacity(arr.len().min(MAX_RESOURCES));
    for item in arr.iter().take(MAX_RESOURCES) {
        let Some(s) = item.as_str() else {
            *incomplete = true;
            continue;
        };
        let (bounded, cut) = bound_permission_text(s, (*budget).min(MAX_PERMISSION_TEXT_BYTES));
        if cut {
            *incomplete = true;
        }
        *budget = budget.saturating_sub(bounded.len());
        if !bounded.is_empty() || s.is_empty() {
            out.push(bounded);
        }
    }
    out
}

fn bound_permission_text(raw: &str, max_bytes: usize) -> (String, bool) {
    if raw.len() <= max_bytes {
        return (raw.to_owned(), false);
    }
    let mut end = max_bytes.min(raw.len());
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    (raw[..end].to_owned(), true)
}

fn parse_permission(root: Option<&str>, state: &AsksState, value: &Value) -> Option<PermissionAsk> {
    let obj = value.as_object()?;
    let id = obj.get("id").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_owned();
    let session = obj.get("sessionID").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_owned();
    if !state.is_owned_session(root, &session) {
        return None;
    }
    let raw_action = obj.get("action").and_then(Value::as_str).filter(|s| !s.is_empty())?;
    let mut incomplete = false;
    let (action, action_cut) = bound_permission_text(raw_action, MAX_PERMISSION_TEXT_BYTES);
    if action_cut {
        incomplete = true;
    }
    let mut scope_budget = MAX_PERMISSION_SCOPE_BYTES;
    let resources = parse_scope_list(obj, "resources", &mut scope_budget, &mut incomplete);
    let save = parse_scope_list(obj, "save", &mut scope_budget, &mut incomplete);
    let message = match obj.get("message") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            if s.is_empty() {
                None
            } else {
                let (bounded, cut) = bound_permission_text(s, MAX_PERMISSION_TEXT_BYTES);
                if cut {
                    incomplete = true;
                }
                Some(bounded)
            }
        }
        Some(_) => {
            incomplete = true;
            None
        }
    };
    let subagent = state.subagent_label(root, &session);
    Some(PermissionAsk {
        key: AskKey { session, id, revision: 0 },
        subagent,
        action,
        resources,
        save,
        message,
        native_scope: None,
        for_session: false,
        covers: Default::default(),
        incomplete,
    })
}

fn parse_form(root: Option<&str>, state: &AsksState, value: &Value) -> Option<FormAsk> {
    let obj = value.as_object()?;
    let id = obj.get("id").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_owned();
    let session = obj.get("sessionID").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_owned();
    if !state.is_owned_session(root, &session) {
        return None;
    }
    let title = obj.get("title").and_then(Value::as_str).unwrap_or("Form").to_owned();
    let description = obj.get("description").and_then(Value::as_str).unwrap_or("").to_owned();
    let subagent = state.subagent_label(root, &session);
    let fields = parse_form_fields(obj);
    Some(FormAsk { key: AskKey { session, id, revision: 0 }, subagent, title, description, fields })
}

/// Strictly validates and maps a form's fields. Any unsupported field type (`number`, `integer`,
/// unknown), any `when` condition, any secret/sign-in `metadata.kind`, or invalid structure
/// returns `None` so the pane offers the terminal instead.
pub(super) fn parse_form_fields(form: &serde_json::Map<String, Value>) -> Option<Vec<Field>> {
    if form.get("when").is_some_and(|v| !v.is_null()) {
        return None;
    }
    if let Some(meta) = form.get("metadata").and_then(Value::as_object)
        && let Some(kind) = meta.get("kind").and_then(Value::as_str)
        && is_unsupported_form_kind(kind)
    {
        return None;
    }
    let raw_fields = form.get("fields").and_then(Value::as_array)?;
    if raw_fields.is_empty() || raw_fields.len() > MAX_FIELDS {
        return None;
    }
    let mut seen_keys = HashSet::with_capacity(raw_fields.len());
    let mut fields = Vec::with_capacity(raw_fields.len());
    for raw in raw_fields {
        let f = raw.as_object()?;
        // Any conditional visibility (`when`) or secret/password marker routes to terminal.
        if f.get("when").is_some_and(|v| !v.is_null()) {
            return None;
        }
        for flag in ["secret", "sensitive", "masked", "password"] {
            if f.get(flag).and_then(Value::as_bool) == Some(true) {
                return None;
            }
        }
        if f.get("format").and_then(Value::as_str).is_some_and(|fmt| fmt.eq_ignore_ascii_case("password")) {
            return None;
        }
        let key = f.get("key").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_owned();
        if !seen_keys.insert(key.clone()) {
            return None;
        }
        let title = f.get("title").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or(&key).to_owned();
        let description = f.get("description").and_then(Value::as_str).unwrap_or("").to_owned();
        let required = f.get("required").and_then(Value::as_bool).unwrap_or(false);
        let ty = f.get("type").and_then(Value::as_str)?;
        let kind = match ty {
            "string" => match f.get("options") {
                Some(opts) if !opts.is_null() => {
                    let options = parse_choices(opts)?;
                    let custom = f.get("custom").and_then(Value::as_bool).unwrap_or(false);
                    FieldKind::One { options, custom }
                }
                _ => FieldKind::Text,
            },
            "multiselect" => {
                let options = parse_choices(f.get("options")?)?;
                let custom = f.get("custom").and_then(Value::as_bool).unwrap_or(false);
                FieldKind::Many { options, custom }
            }
            "boolean" => FieldKind::YesNo,
            // number, integer, object, array, unknown -> unsupported.
            _ => return None,
        };
        fields.push(Field { key, title, description, required, kind });
    }
    Some(fields)
}

fn is_unsupported_form_kind(kind: &str) -> bool {
    let lower = kind.to_ascii_lowercase();
    if lower == "question" {
        return false;
    }
    // Secrets, sign-ins, external auth, OAuth, credentials, or any other non-question specialized
    // form kind route to the terminal.
    const SENSITIVE: [&str; 10] =
        ["secret", "auth", "sign", "login", "oauth", "token", "password", "credential", "env", "key"];
    SENSITIVE.iter().any(|needle| lower.contains(needle))
}

fn parse_choices(value: &Value) -> Option<Vec<Choice>> {
    let arr = value.as_array()?;
    if arr.is_empty() || arr.len() > MAX_OPTIONS {
        return None;
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let obj = item.as_object()?;
        let val = obj.get("value").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_owned();
        let label = obj.get("label").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or(&val).to_owned();
        let description = obj.get("description").and_then(Value::as_str).unwrap_or("").to_owned();
        out.push(Choice { value: val, label, description });
    }
    Some(out)
}

/// Filters `GET /api/agent` response: excludes hidden (`hidden: true`) and subagent-only
/// (`mode: "subagent"`) agents.
pub(super) fn parse_agents(body: &Value) -> Vec<AgentInfo> {
    let Some(arr) = extract_data_array(body) else { return Vec::new() };
    arr.iter()
        .take(256)
        .filter_map(|v| {
            let obj = v.as_object()?;
            if obj.get("hidden").and_then(Value::as_bool) == Some(true) {
                return None;
            }
            if obj.get("mode").and_then(Value::as_str) == Some("subagent") {
                return None;
            }
            let id = obj.get("id").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_owned();
            let name = obj.get("name").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or(&id).to_owned();
            Some(AgentInfo { id, name })
        })
        .collect()
}

/// Filters `GET /api/model` response: keeps enabled chat models only.
pub(super) fn parse_models(body: &Value) -> Vec<ModelInfo> {
    let Some(arr) = extract_data_array(body) else { return Vec::new() };
    arr.iter()
        .take(1024)
        .filter_map(|v| {
            let obj = v.as_object()?;
            if obj.get("enabled").and_then(Value::as_bool) != Some(true) {
                return None;
            }
            // Default list is chat models; exclude explicitly non-chat models if tagged.
            if let Some(ty) = obj.get("type").and_then(Value::as_str)
                && ty != "chat"
            {
                return None;
            }
            let provider = obj.get("providerID").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_owned();
            let id = obj
                .get("id")
                .or_else(|| obj.get("modelID"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())?
                .to_owned();
            let name = obj.get("name").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or(&id).to_owned();
            let variants = obj
                .get("variants")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .take(32)
                        .filter_map(|item| {
                            item.as_str()
                                .or_else(|| item.get("id").and_then(Value::as_str))
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned)
                        })
                        .collect()
                })
                .unwrap_or_default();
            let images = v["capabilities"]["input"]
                .as_array()
                .filter(|a| !a.is_empty() && a.iter().all(Value::is_string))
                .map(|a| a.iter().any(|t| t == "image"));
            Some(ModelInfo { provider, id, name, variants, default_variant: None, images, hidden_alias: false })
        })
        .collect()
}

/// Parses OpenCode's `{providerID, id, variant?}` object into `ModelRef`, normalizing `"default"`
/// or empty variants to `None` so `session.model.selected` and `GET /session` stay consistent.
pub(super) fn parse_model_ref(value: &Value) -> Option<ModelRef> {
    let obj = value.as_object()?;
    let provider = obj.get("providerID").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_owned();
    let id = obj.get("id").or_else(|| obj.get("modelID")).and_then(Value::as_str).filter(|s| !s.is_empty())?.to_owned();
    let variant =
        obj.get("variant").and_then(Value::as_str).filter(|s| !s.is_empty() && *s != "default").map(str::to_owned);
    Some(ModelRef { provider, id, variant })
}

pub(super) fn extract_data_array(body: &Value) -> Option<&Vec<Value>> {
    body.get("data").and_then(Value::as_array).or_else(|| body.as_array())
}

/// Exponential backoff for cold-start empty model/agent list retries (250ms, 500ms, 1s, 2s, 4s).
pub(super) fn catalog_retry_delay(attempt: u8) -> Duration {
    Duration::from_millis(250u64.saturating_mul(1u64 << attempt.min(4)))
}
