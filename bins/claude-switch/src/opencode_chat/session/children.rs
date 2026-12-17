//! Only confirmed descendants get rows. A history reply can precede the ancestry
//! lookup, so retain bounded, timestamped evidence separately from membership.
use super::*;
use crate::opencode_chat::panels::{Child, ChildState as State, MAX_CHILDREN_PER_PAGE};
use std::sync::Arc;

// Active children, pending questions and the open reader do not count against history.
const HISTORY: usize = 512;

#[derive(Default)]
pub(super) struct Children {
    pub rows: Vec<Child>,
    // A terminal SSE event may precede the child's parentID lookup. Only
    // track unconfirmed IDs already present in the bounded active snapshot.
    active: HashMap<String, (State, Option<i64>)>,
    updated: HashMap<String, i64>,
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

    pub fn trim(&mut self, asks: &AsksState) -> Vec<String> {
        if self.rows.len() <= HISTORY {
            return Vec::new();
        }
        let protected: HashSet<_> = asks.pending_sessions().chain(self.open.iter().map(|r| r.id.as_str())).collect();
        let mut history: Vec<_> = self
            .rows
            .iter()
            .filter(|r| !r.state.active() && !protected.contains(r.id.as_str()))
            // Prefer settled turns over children whose start event is still in flight.
            .map(|r| ((r.ended.is_none(), r.ended.unwrap_or(r.started)), r.id.as_str()))
            .collect();
        let excess = history.len().saturating_sub(HISTORY);
        if excess == 0 {
            return Vec::new();
        }
        history.sort_by_key(|r| r.0);
        let removed: Vec<String> = history.into_iter().take(excess).map(|(_, id)| id.to_owned()).collect();
        self.rows.retain(|r| !removed.contains(&r.id));
        self.snapshot = None;
        for id in &removed {
            self.updated.remove(id);
            self.empty_leaves.remove(id);
            self.reusable.remove(id);
            self.queried.remove(id);
            self.execution.remove(id);
            self.active.remove(id);
        }
        removed
    }

    // Only reuse a complete, unchanged leaf with no pending requests.
    // Branches still need a lookup: a grandchild can change independently.
    pub fn reconnecting(&mut self, asks: &AsksState) {
        self.active.clear();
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
    pub fn read_page(&mut self, parent: &str, first: bool, body: &Value, confirmed: &[String]) -> Vec<String> {
        let mut refresh = vec![];
        let Some(data) = body["data"].as_array() else { return refresh };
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
            self.confirm(id, parent, child, None);
            if let Some(busy) = child["time"]["busy"].as_i64() {
                let last = self.execution.entry(id.into()).or_default();
                *last = (*last).max(busy);
            }
            // A result can be outside the loaded message page. Only a settled
            // execution is evidence here: busy timestamps survive server crashes.
            if let Some(idle) = child["time"]["idle"].as_i64()
                && idle >= child["time"]["busy"].as_i64().unwrap_or_default()
                && !self.active.contains_key(id)
                && matches!(child["outcome"].as_str(), Some("succeeded" | "failed" | "interrupted"))
            {
                self.record(parent, id, idle, state(&child["outcome"]));
            }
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
            }
        }
        refresh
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
        if self.rows.iter().any(|r| r.id == id) {
            return;
        }
        let started = created.or_else(|| v["time"]["created"].as_i64()).unwrap_or_default();
        let mut row = Child {
            model: parse_model_ref(&v["model"]),
            id: id.into(),
            parent: parent.into(),
            name: v["agent"].as_str().unwrap_or("Subagent").chars().take(80).collect(),
            title: v["title"].as_str().unwrap_or("").chars().take(320).collect(),
            started,
            ..Default::default()
        };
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
                if let Some(entry) = self.active.get_mut(sid) {
                    *entry = (state, (!state.active()).then_some(time));
                }
                if let Some(parent) = self.rows.iter().find(|r| r.id == sid).map(|r| r.parent.clone()) {
                    self.record(&parent, sid, time, state);
                }
            }
            _ => {}
        }
    }
}
