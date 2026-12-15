//! Pending permissions and typed forms (main session + confirmed subagents), plus agent and
//! model catalog filtering and selection tracking.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::opencode_chat::types::{
    AgentInfo, Ask, Choice, Field, FieldKind, FormAsk, ModelInfo, ModelRef, PermissionAsk,
};

const MAX_CHILDREN: usize = 64;
const MAX_ASKS: usize = 128;
const MAX_SETTLED_REMEMBERED: usize = 512;
const MAX_RESOURCES: usize = 256;
const MAX_FIELDS: usize = 64;
const MAX_OPTIONS: usize = 128;
pub(super) const MAX_CATALOG_RETRIES: u8 = 5;
pub(super) const ASK_CONFIRM_DELAY: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum AskKind {
    Permission,
    Form,
}

#[derive(Clone, Debug)]
struct PendingAsk {
    kind: AskKind,
    session: String,
    id: String,
    ask: Ask,
    answering: bool,
    confirm_at: Option<Instant>,
}

#[derive(Default)]
pub(super) struct AsksState {
    /// Confirmed descendant sessions: `child_session_id -> display_label`.
    children: HashMap<String, String>,
    /// Oldest first.
    entries: Vec<PendingAsk>,
    /// Bounded recent settled `(kind, session, id)` so late child snapshots cannot resurrect
    /// an ask already settled by an event in this generation.
    settled: HashSet<(AskKind, String, String)>,
    settled_order: VecDeque<(AskKind, String, String)>,
}

impl AsksState {
    pub(super) fn reset_settled_for_generation(&mut self) {
        self.settled.clear();
        self.settled_order.clear();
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
        if child_id.is_empty() || root == Some(child_id) || !self.is_owned_session(root, parent_id) {
            return false;
        }
        let clean_label = label.filter(|s| !s.trim().is_empty()).unwrap_or(child_id).to_owned();
        if let Some(existing) = self.children.get_mut(child_id) {
            if !clean_label.is_empty() && *existing == child_id && clean_label != child_id {
                *existing = clean_label.clone();
                self.refresh_subagent_labels(child_id, &clean_label);
            }
            return false;
        }
        if self.children.len() >= MAX_CHILDREN {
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
        for item in arr.iter().take(MAX_CHILDREN) {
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

    pub(super) fn child_ids(&self) -> Vec<String> {
        self.children.keys().cloned().collect()
    }

    fn refresh_subagent_labels(&mut self, child_id: &str, label: &str) {
        for entry in &mut self.entries {
            if entry.session == child_id {
                match &mut entry.ask {
                    Ask::Permission(p) => p.subagent = Some(label.to_owned()),
                    Ask::Form(f) => f.subagent = Some(label.to_owned()),
                }
            }
        }
    }

    pub(super) fn upsert_permission_value(&mut self, root: Option<&str>, value: &Value) -> bool {
        let Some(perm) = parse_permission(root, self, value) else { return false };
        let key = (AskKind::Permission, perm.session.clone(), perm.id.clone());
        if self.settled.contains(&key) {
            return false;
        }
        self.upsert_entry(AskKind::Permission, perm.session.clone(), perm.id.clone(), Ask::Permission(perm))
    }

    pub(super) fn upsert_form_value(&mut self, root: Option<&str>, value: &Value) -> bool {
        // Ignore forms whose state is already answered or cancelled.
        if let Some(status) = value.get("state").and_then(|s| s.get("status")).and_then(Value::as_str)
            && status != "pending"
        {
            return false;
        }
        let Some(form) = parse_form(root, self, value) else { return false };
        let key = (AskKind::Form, form.session.clone(), form.id.clone());
        if self.settled.contains(&key) {
            return false;
        }
        self.upsert_entry(AskKind::Form, form.session.clone(), form.id.clone(), Ask::Form(form))
    }

    fn upsert_entry(&mut self, kind: AskKind, session: String, id: String, ask: Ask) -> bool {
        if let Some(existing) = self.entries.iter_mut().find(|e| e.kind == kind && e.session == session && e.id == id) {
            if existing.ask != ask {
                existing.ask = ask;
                return true;
            }
            return false;
        }
        if self.entries.len() >= MAX_ASKS {
            return false;
        }
        self.entries.push(PendingAsk { kind, session, id, ask, answering: false, confirm_at: None });
        true
    }

    /// Replaces all pending permissions for `session` with the server snapshot (keeping any that
    /// were not settled and preserving oldest-first order for already-known entries).
    pub(super) fn apply_permissions_snapshot(&mut self, root: Option<&str>, session: &str, body: &Value) {
        let Some(arr) = extract_data_array(body) else { return };
        let mut live_ids: HashSet<String> = HashSet::new();
        for item in arr.iter().take(MAX_ASKS) {
            if let Some(perm) = parse_permission(root, self, item) {
                if perm.session != session {
                    continue;
                }
                let key = (AskKind::Permission, perm.session.clone(), perm.id.clone());
                if self.settled.contains(&key) {
                    continue;
                }
                live_ids.insert(perm.id.clone());
                self.upsert_entry(AskKind::Permission, perm.session.clone(), perm.id.clone(), Ask::Permission(perm));
            }
        }
        self.entries.retain(|e| !(e.kind == AskKind::Permission && e.session == session && !live_ids.contains(&e.id)));
    }

    /// Replaces all pending forms for `session` with the server snapshot.
    pub(super) fn apply_forms_snapshot(&mut self, root: Option<&str>, session: &str, body: &Value) {
        let Some(arr) = extract_data_array(body) else { return };
        let mut live_ids: HashSet<String> = HashSet::new();
        for item in arr.iter().take(MAX_ASKS) {
            if let Some(status) = item.get("state").and_then(|s| s.get("status")).and_then(Value::as_str)
                && status != "pending"
            {
                continue;
            }
            if let Some(form) = parse_form(root, self, item) {
                if form.session != session {
                    continue;
                }
                let key = (AskKind::Form, form.session.clone(), form.id.clone());
                if self.settled.contains(&key) {
                    continue;
                }
                live_ids.insert(form.id.clone());
                self.upsert_entry(AskKind::Form, form.session.clone(), form.id.clone(), Ask::Form(form));
            }
        }
        self.entries.retain(|e| !(e.kind == AskKind::Form && e.session == session && !live_ids.contains(&e.id)));
    }

    pub(super) fn mark_settled(&mut self, kind: AskKind, session: &str, id: &str) -> bool {
        let key = (kind, session.to_owned(), id.to_owned());
        if self.settled.insert(key.clone()) {
            self.settled_order.push_back(key);
            if self.settled_order.len() > MAX_SETTLED_REMEMBERED
                && let Some(old) = self.settled_order.pop_front()
            {
                self.settled.remove(&old);
            }
        }
        let before = self.entries.len();
        self.entries.retain(|e| !(e.kind == kind && e.session == session && e.id == id));
        self.entries.len() != before
    }

    /// Begins answering an ask by ID. Returns its owning session if eligible (exists and not
    /// already being answered).
    pub(super) fn start_answer(&mut self, kind: AskKind, id: &str) -> Option<String> {
        let entry = self.entries.iter_mut().find(|e| e.kind == kind && e.id == id)?;
        if entry.answering {
            return None;
        }
        entry.answering = true;
        entry.confirm_at = None;
        Some(entry.session.clone())
    }

    /// Called when an answer HTTP request returned 204/200: if the ask is still present (the
    /// settlement event hasn't arrived yet), schedule a confirmation poll at `now + ASK_CONFIRM_DELAY`.
    pub(super) fn answer_accepted(&mut self, kind: AskKind, session: &str, id: &str, now: Instant) -> Option<Instant> {
        let entry = self.entries.iter_mut().find(|e| e.kind == kind && e.session == session && e.id == id)?;
        let at = now + ASK_CONFIRM_DELAY;
        entry.confirm_at = Some(at);
        Some(at)
    }

    /// Called when an answer HTTP request failed (non-404/409). Clears `answering` so the user
    /// can retry manually; never automatically repeats an approval.
    pub(super) fn answer_failed(&mut self, kind: AskKind, session: &str, id: &str) {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.kind == kind && e.session == session && e.id == id) {
            entry.answering = false;
            entry.confirm_at = None;
        }
    }

    /// Returns due `(kind, session)` pairs whose settlement confirmation timer has elapsed,
    /// clearing those timers.
    pub(super) fn take_due_confirmations(&mut self, now: Instant) -> Vec<(AskKind, String)> {
        let mut due = Vec::new();
        for entry in &mut self.entries {
            if entry.confirm_at.is_some_and(|at| now >= at) {
                entry.confirm_at = None;
                let pair = (entry.kind, entry.session.clone());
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
        self.entries.iter().map(|e| e.ask.clone()).collect()
    }
}

fn parse_permission(root: Option<&str>, state: &AsksState, value: &Value) -> Option<PermissionAsk> {
    let obj = value.as_object()?;
    let id = obj.get("id").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_owned();
    let session = obj.get("sessionID").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_owned();
    if !state.is_owned_session(root, &session) {
        return None;
    }
    let action = obj.get("action").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_owned();
    // Resources and save patterns are kept whole (never truncated; types.rs invariant).
    let resources: Vec<String> = obj
        .get("resources")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().take(MAX_RESOURCES).filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default();
    let save: Vec<String> = obj
        .get("save")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().take(MAX_RESOURCES).filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default();
    let message = obj.get("message").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
    let subagent = state.subagent_label(root, &session);
    Some(PermissionAsk { id, session, subagent, action, resources, save, message })
}

fn parse_form(root: Option<&str>, state: &AsksState, value: &Value) -> Option<FormAsk> {
    let obj = value.as_object()?;
    let id = obj.get("id").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_owned();
    let session = obj.get("sessionID").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_owned();
    if !state.is_owned_session(root, &session) {
        return None;
    }
    let title = obj.get("title").and_then(Value::as_str).unwrap_or("Form").to_owned();
    let subagent = state.subagent_label(root, &session);
    let fields = parse_form_fields(obj);
    Some(FormAsk { id, session, subagent, title, fields })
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
            Some(ModelInfo { provider, id, name, variants })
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
