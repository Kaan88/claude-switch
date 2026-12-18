//! Only confirmed descendants get rows. A history reply can precede the ancestry
//! lookup, so retain bounded, timestamped evidence separately from membership.
use super::*;
use crate::opencode_chat::panels::{Child, ChildState as State, MAX_CHILDREN_PER_PAGE};
use std::sync::Arc;

// Only fully discovered, unreferenced inactive rows count against history.
const HISTORY: usize = 512;
const ARCHIVE: usize = 4096;

#[derive(Default)]
pub(super) struct Children {
    pub rows: Vec<Child>,
    // A terminal SSE event may precede the child's parentID lookup. Only
    // track unconfirmed IDs already present in the bounded active snapshot.
    active: HashMap<String, (State, Option<i64>)>,
    updated: HashMap<String, i64>,
    discovered: HashSet<String>,
    // Eviction retains only the verified edge, never a row or an ask label.
    pub(super) archived: HashMap<String, String>,
    archive_order: VecDeque<String>,
    pub(super) wanted: HashSet<String>,
    empty_leaves: HashSet<String>,
    reusable: HashSet<String>,
    queried: HashSet<String>,
    snapshot: Option<Arc<Vec<Child>>>,
    waiting: HashSet<String>,
    execution: HashMap<String, i64>,
    facts: Vec<(String, String, i64, State)>,
    pub open: Option<Reader>,
}
#[derive(Default)]
pub(super) struct Reader {
    pub id: String,
    pub conversation: Conversation,
    pub poll_at: Option<Instant>,
    pub loaded: bool,
    pub error: bool,
}
fn state(s: &Value) -> State {
    match s.as_str() {
        Some("running") => State::Running,
        Some("completed" | "succeeded") => State::Finished,
        Some("failed" | "error") => State::Failed,
        Some("interrupted" | "cancelled" | "canceled") => State::Stopped,
        Some("waiting") => State::Waiting,
        _ => State::Unknown,
    }
}
fn bounded_model(v: &Value) -> Option<ModelRef> {
    parse_model_ref(v)
        .filter(|m| m.id.len() <= 512 && m.provider.len() <= 512 && m.variant.as_ref().is_none_or(|s| s.len() <= 512))
}
// Only display fields and timestamp evidence survive parsing a session.
// Unverified rows never enter the panel, cost ledger or request router.
pub(super) struct Details {
    pub row: Child,
    pub cost: Option<u64>,
    busy: Option<i64>,
    terminal: Option<(i64, State)>,
}

impl Details {
    pub fn parse(id: &str, parent: &str, v: &Value) -> Self {
        let model = bounded_model(&v["model"]);
        let busy = v["time"]["busy"].as_i64();
        let terminal = v["time"]["idle"]
            .as_i64()
            .filter(|idle| *idle >= busy.unwrap_or_default())
            .filter(|_| matches!(v["outcome"].as_str(), Some("succeeded" | "failed" | "interrupted")))
            .map(|idle| (idle, state(&v["outcome"])));
        Self {
            row: Child {
                model,
                id: id.into(),
                parent: parent.into(),
                name: v["agent"].as_str().unwrap_or("Subagent").chars().take(80).collect(),
                title: v["title"].as_str().unwrap_or("").chars().take(320).collect(),
                started: v["time"]["created"].as_i64().unwrap_or_default(),
                ..Default::default()
            },
            cost: v.get("cost").and_then(parse_cost_nanos),
            busy,
            terminal,
        }
    }
}

impl Children {
    pub fn snapshot(&mut self, asks: &AsksState) -> Arc<Vec<Child>> {
        let waiting: HashSet<_> = asks.pending_sessions().map(str::to_owned).collect();
        if self.waiting != waiting {
            self.waiting = waiting;
            self.snapshot = None;
        }
        self.snapshot
            .get_or_insert_with(|| {
                let mut rows = self.rows.clone();
                for row in &mut rows {
                    if self.waiting.contains(&row.id) {
                        row.state = State::Waiting;
                    }
                }
                Arc::new(rows)
            })
            .clone()
    }

    pub fn needs_trim(&self, asks: &AsksState, changed: bool) -> bool {
        self.rows.len() > HISTORY
            && self.discovered.len() > HISTORY
            && (changed
                || self.snapshot.is_none()
                || !self.waiting.is_empty() && self.waiting != asks.pending_sessions().map(str::to_owned).collect())
    }

    pub fn trim(&mut self, asks: &AsksState, mut pinned: HashSet<String>) -> HashSet<String> {
        pinned.extend(asks.pending_sessions().map(str::to_owned));
        if let Some(reader) = &self.open {
            pinned.insert(reader.id.clone());
        }
        let mut by_id = HashMap::new();
        let mut counts = HashMap::new();
        for row in &self.rows {
            let id = &row.id;
            by_id.insert(id.as_str(), row);
            *counts.entry(row.parent.as_str()).or_insert(0usize) += 1;
            if row.state.active()
                || self.is_active(id)
                || !self.discovered.contains(id)
                || (self.queried.contains(id)
                    && !self.reusable.contains(id)
                    && !(asks.lists.permissions.contains_key(id) && asks.lists.forms.contains_key(id)))
            {
                pinned.insert(id.clone());
            }
        }
        // Include the whole path, even if a later page is still discovering
        // the branch. Stop at an already protected edge (also guards cycles).
        let mut protected = HashSet::new();
        for id in &pinned {
            let mut current = id.as_str();
            while protected.insert(current) {
                let Some(parent) = by_id
                    .get(current)
                    .map(|r| r.parent.as_str())
                    .or_else(|| self.archived.get(current).map(String::as_str))
                else {
                    break;
                };
                current = parent;
            }
        }
        let history = self.rows.iter().filter(|r| !protected.contains(r.id.as_str()));
        let excess = history.clone().count().saturating_sub(HISTORY);
        if excess == 0 {
            return HashSet::new();
        }
        // Evict leaves first so even retained *settled* children have a
        // complete path if they start running again after this pass.
        use std::cmp::Reverse;
        let mut leaves: std::collections::BinaryHeap<_> = history
            .filter(|r| !counts.contains_key(r.id.as_str()))
            .map(|r| Reverse((r.ended.unwrap_or(r.started), r.id.as_str())))
            .collect();
        let mut removed = HashSet::new();
        while removed.len() < excess {
            let Some(Reverse((_, id))) = leaves.pop() else { break };
            removed.insert(id.to_owned());
            self.archive_order.push_back(id.to_owned());
            let parent = by_id[id].parent.as_str();
            let remaining = counts.get_mut(parent).unwrap();
            *remaining -= 1;
            if *remaining == 0
                && !protected.contains(parent)
                && let Some(row) = by_id.get(parent)
            {
                leaves.push(Reverse((row.ended.unwrap_or(row.started), parent)));
            }
        }
        self.rows.retain(|r| {
            if removed.contains(&r.id) {
                self.archived.insert(r.id.clone(), r.parent.clone());
                return false;
            }
            true
        });
        self.snapshot = None;
        for id in &removed {
            self.discovered.remove(id);
            self.updated.remove(id);
            self.empty_leaves.remove(id);
            self.reusable.remove(id);
            self.queried.remove(id);
            self.execution.remove(id);
            self.active.remove(id);
        }
        removed
    }

    pub fn expire_oldest(&mut self) -> Option<String> {
        if self.archive_order.len() <= ARCHIVE {
            return None;
        }
        let id = self.archive_order.pop_front()?;
        self.archived.remove(&id);
        self.active.remove(&id);
        self.wanted.remove(&id);
        Some(id)
    }

    pub fn rediscover(&mut self, id: &str) {
        self.queried.insert(id.to_owned());
        self.discovered.remove(id);
        self.reusable.remove(id);
        self.empty_leaves.remove(id);
    }

    // Only a known retired id can trigger a lookup from a server-wide event.
    pub fn request_path(&mut self, id: &str) {
        if self.archived.contains_key(id) {
            self.wanted.insert(id.to_owned());
        }
    }

    // Only reuse a complete, unchanged leaf with no pending requests.
    // Branches still need a lookup: a grandchild can change independently.
    pub fn reconnecting(&mut self, asks: &AsksState) {
        self.active.clear();
        // A complete lookup stays complete even if the new first nine pages
        // no longer contain this child. A new probe invalidates it above.
        self.discovered.retain(|id| {
            !self.queried.contains(id)
                || self.reusable.contains(id)
                || (asks.lists.permissions.contains_key(id) && asks.lists.forms.contains_key(id))
        });
        self.queried.clear();
        self.reusable.retain(|id| self.empty_leaves.contains(id));
        let pending: HashSet<_> = asks.pending_sessions().collect();
        for row in &self.rows {
            let id = &row.id;
            if row.state.active() || pending.contains(id.as_str()) {
                self.reusable.remove(id);
            } else if self.empty_leaves.contains(id)
                && asks.lists.permissions.get(id).is_some_and(|l| l.ids.is_empty())
                && asks.lists.forms.get(id).is_some_and(|l| l.ids.is_empty())
            {
                self.reusable.insert(id.clone());
            }
        }
    }
    // A reconnect can move a retained child past the last root page.
    // Finish interrupted probes and reconcile any outstanding requests.
    pub fn unfinished(&self, asks: &AsksState) -> Vec<String> {
        let pending: HashSet<_> = asks.pending_sessions().collect();
        self.rows
            .iter()
            .filter(|r| {
                !self.queried.contains(&r.id)
                    && (!self.discovered.contains(&r.id) || r.state.active() || pending.contains(r.id.as_str()))
            })
            .map(|r| r.id.clone())
            .collect()
    }

    pub fn read_page(&mut self, parent: &str, first: bool, body: &Value, confirmed: &[String]) -> Vec<String> {
        let mut refresh = vec![];
        let Some(data) = body["data"].as_array() else { return refresh };
        if body["cursor"]["next"].as_str().is_none_or(str::is_empty) && data.len() <= MAX_CHILDREN_PER_PAGE {
            self.discovered.insert(parent.to_owned());
        }
        if first && data.is_empty() && !body["cursor"]["next"].is_string() && self.rows.iter().any(|r| r.id == parent) {
            self.empty_leaves.insert(parent.into());
        } else {
            self.empty_leaves.remove(parent);
        }
        for child in data.iter().take(MAX_CHILDREN_PER_PAGE) {
            let Some(id) = child["id"].as_str() else { continue };
            if child["parentID"] != parent || !confirmed.iter().any(|c| c == id) {
                continue;
            }
            self.read_details(id, parent, Details::parse(id, parent, child));
            if !self.queried.insert(id.to_owned()) {
                continue;
            }
            let unchanged = if let Some(t) = child["time"]["updated"].as_i64() {
                self.updated.insert(id.into(), t) == Some(t)
            } else {
                false
            };
            if !unchanged || !self.reusable.contains(id) || self.is_active(id) {
                refresh.push(id.to_owned());
                self.reusable.remove(id);
                self.empty_leaves.remove(id);
            } else {
                self.discovered.insert(id.to_owned());
            }
        }
        refresh
    }
    pub fn read_details(&mut self, id: &str, parent: &str, details: Details) {
        self.confirm_row(details.row);
        if let Some(busy) = details.busy {
            let last = self.execution.entry(id.into()).or_default();
            *last = (*last).max(busy);
            if let Some(row) = self.rows.iter_mut().find(|r| r.id == id && r.ended.is_some_and(|t| t < busy)) {
                row.started = busy;
                row.ended = None;
                row.state = State::Unknown;
                self.snapshot = None;
            }
        }
        // A result can be outside the loaded message page. Only a settled
        // execution is evidence here: busy timestamps survive server crashes.
        if let Some((idle, outcome)) = details.terminal
            && !self.active.contains_key(id)
        {
            self.record(parent, id, idle, outcome);
        }
    }
    pub fn tracks(&self, id: &str) -> bool {
        self.active.contains_key(id)
    }

    fn is_active(&self, id: &str) -> bool {
        self.active.get(id).is_some_and(|(s, _)| s.active())
    }
    pub fn active_snapshot(&mut self, map: &serde_json::Map<String, Value>) -> Vec<String> {
        let mut refresh = vec![];
        // This response is byte-bounded by the transport and covers the entire
        // server. Any ID can turn out to belong to a later child page.
        self.active = map
            .iter()
            .filter(|(_, v)| matches!(v["type"].as_str(), Some("running" | "retry")))
            .filter(|(id, _)| !id.is_empty() && id.len() <= 512)
            .map(|(id, _)| (id.clone(), (State::Running, None)))
            .collect();
        for id in self.active.keys().filter(|id| self.archived.contains_key(*id)).cloned().collect::<Vec<_>>() {
            self.request_path(&id);
        }
        // Busy timestamps and old launch records survive a server crash.
        self.facts.retain(|(_, _, _, s)| !s.active());
        for row in &mut self.rows {
            if self.active.contains_key(&row.id) {
                let reused = self.reusable.remove(&row.id) && self.queried.contains(&row.id);
                if reused {
                    self.empty_leaves.remove(&row.id);
                    refresh.push(row.id.clone());
                }
                if row.state != State::Running {
                    self.snapshot = None;
                }
                row.state = State::Running;
                row.ended = None;
            } else if row.state.active() {
                self.snapshot = None;
                row.state = State::Unknown;
            }
        }
        refresh
    }
    pub fn confirm(&mut self, id: &str, parent: &str, v: &Value, created: Option<i64>) {
        let mut row = Details::parse(id, parent, v).row;
        row.started = created.unwrap_or(row.started);
        self.confirm_row(row);
    }

    fn confirm_row(&mut self, mut row: Child) {
        let id = row.id.as_str();
        let parent = row.parent.as_str();
        if let Some(known) = self.rows.iter_mut().find(|r| r.id == id) {
            // A later body (the child's own read, a child list) can name another model or variant.
            if row.model.is_some() && known.model != row.model {
                known.model = row.model;
                self.snapshot = None;
            }
            return;
        }
        if self.archived.remove(id).is_some() {
            self.archive_order.retain(|old| old != id);
        }
        self.wanted.remove(id);
        if let Some((_, _, time, s)) = self.facts.iter().find(|(p, c, ..)| p == parent && c == id) {
            self.execution.insert(id.into(), *time);
            row.state = *s;
            row.ended = (!s.active()).then_some(*time);
        }
        if let Some(&(state, ended)) = self.active.get(id) {
            row.state = state;
            row.ended = ended;
        }
        self.empty_leaves.remove(parent);
        self.snapshot = None;
        self.rows.push(row);
    }
    fn record(&mut self, parent: &str, id: &str, time: i64, state: State) {
        if id.is_empty() || id.len() > 512 || state == State::Unknown {
            return;
        }
        if self.execution.get(id).is_some_and(|t| *t > time) {
            return;
        }
        if let Some(i) = self.facts.iter().position(|(p, c, ..)| p == parent && c == id) {
            if self.facts[i].2 > time {
                return;
            }
            self.facts.remove(i);
        }
        if self.facts.len() >= 128 {
            self.facts.remove(0);
        }
        self.facts.push((parent.into(), id.into(), time, state));
        if let Some(row) = self.rows.iter_mut().find(|r| r.id == id && r.parent == parent) {
            self.execution.insert(id.into(), time);
            if state == row.state && row.ended == (!state.active()).then_some(time) {
                return;
            }
            self.snapshot = None;
            if state.active() && row.ended.is_some() {
                row.started = time
            }
            row.state = state;
            row.ended = (!state.active()).then_some(time);
        }
    }
    fn result(&mut self, parent: &str, meta: &Value, time: i64) {
        if meta["source"] == "subagent"
            && let Some(id) = meta["childID"].as_str()
        {
            self.record(parent, id, time, state(&meta["state"]));
        }
    }
    fn launch(&mut self, parent: &str, meta: &Value, time: i64) {
        if let Some(id) = meta["sessionID"].as_str() {
            self.record(parent, id, time, state(&meta["status"]));
        }
    }
    pub fn history(&mut self, parent: &str, body: &Value) {
        for m in body["data"].as_array().into_iter().flatten().rev() {
            let time = m["time"]["created"].as_i64().unwrap_or_default();
            // The active endpoint gives no timestamp. A previous turn's
            // result cannot finish the execution it just confirmed.
            if m["type"] == "synthetic" && !m["metadata"]["childID"].as_str().is_some_and(|id| self.is_active(id)) {
                self.result(parent, &m["metadata"], time)
            }
            for part in m["content"].as_array().into_iter().flatten() {
                if part["name"] == "subagent" {
                    let meta = &part["state"]["metadata"];
                    if !state(&meta["status"]).active()
                        && !meta["sessionID"].as_str().is_some_and(|id| self.is_active(id))
                    {
                        self.launch(parent, meta, time);
                    }
                }
            }
        }
    }
    pub fn event(&mut self, sid: &str, ty: &str, d: &Value, time: i64) {
        match ty {
            "session.tool.progress" | "session.tool.success" => self.launch(sid, &d["metadata"], time),
            "session.inbox.enqueued" if d["item"]["type"] == "synthetic" => {
                let meta = &d["item"]["payload"]["metadata"];
                if meta["source"] == "subagent"
                    && let Some(id) = meta["childID"].as_str()
                    && matches!(state(&meta["state"]), State::Stopped | State::Finished | State::Failed)
                {
                    self.active.remove(id);
                }
                self.result(sid, meta, time)
            }
            "session.model.selected" => {
                if let Some(model) = bounded_model(&d["model"])
                    && let Some(row) = self.rows.iter_mut().find(|r| r.id == sid)
                    && row.model.as_ref() != Some(&model)
                {
                    row.model = Some(model);
                    self.snapshot = None;
                }
            }
            "session.execution.started"
            | "session.execution.succeeded"
            | "session.execution.failed"
            | "session.execution.interrupted" => {
                let state = match ty {
                    "session.execution.started" => State::Running,
                    "session.execution.succeeded" => State::Finished,
                    "session.execution.failed" => State::Failed,
                    _ => State::Stopped,
                };
                if self.active.contains_key(sid) || self.archived.contains_key(sid) {
                    self.active.insert(sid.to_owned(), (state, (!state.active()).then_some(time)));
                }
                if let Some(parent) = self.rows.iter().find(|r| r.id == sid).map(|r| r.parent.clone()) {
                    self.record(&parent, sid, time, state);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod effort_tests {
    use super::*;

    /// `GET /api/session/<child>` bodies from OpenCode 2.6.3, trimmed and renamed.
    const FIXTURE: &str = include_str!("../../../../../crates/opencode/tests/fixtures/2.6.3/child-effort.jsonl");

    #[test]
    fn a_childs_effort_is_the_variant_its_session_reports() {
        let effort = |line: &str| {
            let v: Value = serde_json::from_str(line).unwrap();
            let row = Details::parse(v["id"].as_str().unwrap(), "ses_root", &v).row;
            row.model.map(|m| format!("{} · {}", m.id, m.effort()))
        };
        let got: Vec<_> = FIXTURE.lines().map(effort).collect();
        assert_eq!(
            got,
            [
                Some("gpt-6.3-astra · max".to_owned()),
                // OpenCode's `default` and a missing variant are both the model's own default.
                Some("gpt-6.3-astra · default".to_owned()),
                Some("gemini-4-neon · default".to_owned()),
                // A variant that is no effort level keeps OpenCode's name.
                Some("gpt-6.3-astra · persistent".to_owned()),
            ]
        );
        assert_eq!(effort(r#"{"id":"ses_x","agent":"general"}"#), None, "no model, no effort");
    }

    #[test]
    fn a_later_body_or_model_event_changes_a_known_childs_effort() {
        let effort = |c: &Children| c.rows[0].model.as_ref().map(|m| m.effort().to_owned());
        // `session.created`'s data, as OpenCode 2.5.1 recorded it (12-subagent.jsonl), trimmed.
        let created = serde_json::json!({"sessionID":"ses_002","parentID":"ses_001","title":"Child check",
            "agent":"general","model":{"id":"stub-alpha","providerID":"stub","variant":"default"}});
        let mut c = Children::default();
        c.confirm("ses_002", "ses_001", &created, Some(1));
        assert_eq!(effort(&c).as_deref(), Some("default"));
        // The child's own read a moment later names the variant it runs at.
        let mut body = created.clone();
        body["model"]["variant"] = "max".into();
        c.read_details("ses_002", "ses_001", Details::parse("ses_002", "ses_001", &body));
        assert_eq!((c.rows.len(), effort(&c).as_deref()), (1, Some("max")));
        // A body without a model keeps the one known.
        c.read_details("ses_002", "ses_001", Details::parse("ses_002", "ses_001", &serde_json::json!({})));
        assert_eq!(effort(&c).as_deref(), Some("max"));
        // OpenCode's model choice event for the child.
        c.event(
            "ses_002",
            "session.model.selected",
            &serde_json::json!({"sessionID":"ses_002",
            "model":{"id":"stub-alpha","providerID":"stub","variant":"low"}}),
            5,
        );
        assert_eq!(effort(&c).as_deref(), Some("low"));
        assert_eq!(c.rows[0].title, "Child check", "only the model changes");
    }

    #[test]
    fn the_header_keeps_state_model_and_effort_apart_from_a_long_task() {
        let mut row = Child {
            name: "general".into(),
            title: format!("{}\nmore", "Review ".repeat(40)),
            state: State::Running,
            model: Some(ModelRef { provider: "home-gateway".into(), id: "gemini-4-neon".into(), variant: None }),
            ..Default::default()
        };
        let (title, facts) = row.header();
        assert!(title.starts_with("general · Review Review") && title.ends_with("Review…"), "{title}");
        assert_eq!(facts, "Running · gemini-4-neon · default · Read only");
        row.model.as_mut().unwrap().variant = Some("none".into());
        row.title.clear();
        assert_eq!(row.header(), ("general".into(), "Running · gemini-4-neon · no reasoning · Read only".into()));
    }
}
