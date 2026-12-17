//! Only confirmed descendants get rows. A history reply can precede the ancestry
//! lookup, so retain bounded, timestamped evidence separately from membership.
use super::*;
use crate::opencode_chat::panels::{Child, ChildState as State};

#[derive(Default)]
pub(super) struct Children {
    pub rows: Vec<Child>,
    active: HashSet<String>,
    facts: Vec<(String, String, i64, State)>,
    pub open: Option<Reader>,
}
#[derive(Default)]
pub(super) struct Reader {
    pub id: String,
    pub conversation: Conversation,
    pub loaded: bool,
    pub error: bool,
}
fn state(s: &Value) -> State {
    match s.as_str() {
        Some("running") => State::Running,
        Some("completed") => State::Finished,
        Some("failed" | "error") => State::Failed,
        Some("interrupted" | "cancelled" | "canceled") => State::Stopped,
        Some("waiting") => State::Waiting,
        _ => State::Unknown,
    }
}
impl Children {
    pub fn active_snapshot(&mut self, map: &serde_json::Map<String, Value>) {
        self.active = map
            .iter()
            .filter(|(_, v)| matches!(v["type"].as_str(), Some("running" | "retry")))
            .take(128)
            .map(|(id, _)| id.clone())
            .collect();
        for row in &mut self.rows {
            if self.active.contains(&row.id) {
                row.state = State::Running;
                row.ended = None;
            }
        }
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
            row.state = *s;
            row.ended = (!s.active()).then_some(*time);
        }
        if self.active.contains(id) {
            row.state = State::Running;
            row.ended = None;
        }
        self.rows.push(row);
        if let Some(t) = v["time"]["busy"].as_i64() {
            self.record(parent, id, t, State::Running)
        }
    }
    fn record(&mut self, parent: &str, id: &str, time: i64, state: State) {
        if id.is_empty() || id.len() > 512 || state == State::Unknown {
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
            if m["type"] == "synthetic" {
                self.result(parent, &m["metadata"], time)
            }
            for part in m["content"].as_array().into_iter().flatten() {
                if part["name"] == "subagent" {
                    self.launch(parent, &part["state"]["metadata"], time)
                }
            }
        }
    }
    pub fn event(&mut self, sid: &str, ty: &str, d: &Value, time: i64) {
        match ty {
            "session.tool.progress" | "session.tool.success" => self.launch(sid, &d["metadata"], time),
            "session.inbox.enqueued" if d["item"]["type"] == "synthetic" => {
                self.result(sid, &d["item"]["payload"]["metadata"], time)
            }
            "session.execution.started"
            | "session.execution.succeeded"
            | "session.execution.failed"
            | "session.execution.interrupted" => {
                if let Some(parent) = self.rows.iter().find(|r| r.id == sid).map(|r| r.parent.clone()) {
                    self.record(
                        &parent,
                        sid,
                        time,
                        match ty {
                            "session.execution.started" => State::Running,
                            "session.execution.succeeded" => State::Finished,
                            "session.execution.failed" => State::Failed,
                            _ => State::Stopped,
                        },
                    );
                }
            }
            _ => {}
        }
    }
}
