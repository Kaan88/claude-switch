//! Discovery reads share a small window. The root has its own pagination
//! chain so a busy subtree cannot prevent discovery of newer siblings.
use super::*;

const WINDOW: usize = 12;

#[derive(Default)]
pub(super) struct ChildReads {
    // One entry per retained child and read kind. A newer list request
    // supersedes one still queued; an in-flight reply keeps its sequence.
    queue: VecDeque<(PendingCall, u32)>,
    last_served: HashMap<String, u64>,
    turn: u64,
    interrupted: bool,
    linked: HashSet<String>,
    pub(super) review_history: bool,
}

impl PendingCall {
    pub(super) fn child_read(&self) -> Option<&str> {
        match self {
            Self::Children { parent, .. } => Some(parent),
            Self::RecheckChild { session, .. }
            | Self::RefreshPermissions { session, .. }
            | Self::RefreshForms { session, .. } => Some(session),
            _ => None,
        }
    }
}

impl Chat {
    pub(super) fn reset_child_reads(&mut self) {
        self.child_reads.interrupted = !self.child_reads.queue.is_empty();
        self.child_reads.queue.clear();
        self.child_reads.linked.clear();
        self.conversation.links_changed = true;
        self.pending_calls.retain(|_, c| c.child_read().is_none());
        // Preserve service order. On repeated reconnects the same first
        // page must not take every slot before older work gets a turn.
    }

    pub(super) fn can_read_child(&self, call: &PendingCall) -> bool {
        let owned = |id: &str| self.asks.is_owned_session(self.session.as_deref(), id);
        match call {
            PendingCall::RecheckChild { session, .. } => {
                !owned(session)
                    && (self.child_reads.linked.contains(session) || self.children.archived.contains_key(session))
            }
            _ => call.child_read().is_none_or(owned),
        }
    }

    pub(super) fn enqueue_read(&mut self, effects: &mut Vec<Effect>, call: PendingCall, attempt: u32) {
        let root = self.session.as_deref();
        let Some(id) = call.child_read().filter(|id| Some(*id) != root) else {
            if let Some(request) = call.retry_read(self.generation, root) {
                let ticket = self.call(effects, request, call);
                if attempt > 0 {
                    self.read_attempts.insert(ticket, attempt);
                }
            }
            return;
        };
        if !self.can_read_child(&call) {
            return;
        }
        if let Some(slot) = self
            .child_reads
            .queue
            .iter_mut()
            .find(|(c, _)| c.child_read() == Some(id) && std::mem::discriminant(c) == std::mem::discriminant(&call))
        {
            if attempt == 0 && !matches!(call, PendingCall::RecheckChild { .. }) {
                *slot = (call, attempt);
            }
        } else {
            self.child_reads.queue.push_back((call, attempt));
        }
    }

    // Each lookup carries its own unverified chain, leaf first. On a failed
    // read the whole chain drops. Only adopt from a confirmed parent down.
    pub(super) fn check_ancestry(
        &mut self,
        session: String,
        mut path: Vec<Value>,
        mut body: Value,
        effects: &mut Vec<Effect>,
    ) {
        let child = body.get_mut("data").map(Value::take).unwrap_or(body);
        let expected = path.last().map_or(session.as_str(), |v| v["parentID"].as_str().unwrap_or_default());
        let Some(parent) = child["parentID"].as_str().filter(|p| crate::opencode_chat_tab::valid_id(p)) else { return };
        if child["id"] != expected
            || parent == expected
            || path.iter().any(|v| v["id"] == parent)
            || self.children.archived.get(expected).is_some_and(|old| old != parent)
        {
            return;
        }
        if !self.asks.is_owned_session(self.session.as_deref(), parent) {
            // Bound both the number and size of unverified session records.
            if path.len() >= 15 || child.to_string().len() > 16 * 1024 {
                return;
            }
            path.push(child);
            self.enqueue_read(effects, PendingCall::RecheckChild { generation: self.generation, session, path }, 0);
            return;
        }
        path.push(child);
        for row in path.into_iter().rev() {
            let (Some(id), Some(parent)) = (row["id"].as_str(), row["parentID"].as_str()) else { return };
            if self.asks.register_child(self.session.as_deref(), id, parent, row["title"].as_str()) {
                self.children.read_details(id, parent, &row);
                self.panels.register_child(id, row.get("cost").and_then(parse_cost_nanos));
                self.refresh_child(id.to_owned(), effects);
            } else if !self.children.rows.iter().any(|r| r.id == id && r.parent == parent) {
                return;
            }
        }
    }

    pub(super) fn drain_child_reads(&mut self, effects: &mut Vec<Effect>) {
        if !self.connected || self.session_missing || self.wrong_location {
            return;
        }
        // Only rescan the loaded messages when a tool or history changed,
        // never on every text delta or every list reply in a large tree.
        if self.conversation.links_changed || self.children.open.as_ref().is_some_and(|r| r.conversation.links_changed)
        {
            self.conversation.links_changed = false;
            if let Some(reader) = &mut self.children.open {
                reader.conversation.links_changed = false;
            }
            let linked: HashSet<_> = self
                .conversation
                .linked_children()
                .chain(self.children.open.iter().flat_map(|r| r.conversation.linked_children()))
                .filter(|id| crate::opencode_chat_tab::valid_id(id))
                .map(str::to_owned)
                .collect();
            for id in linked.difference(&self.child_reads.linked) {
                if !self.asks.is_owned_session(self.session.as_deref(), id) {
                    self.children.wanted.insert(id.clone());
                }
            }
            self.child_reads.linked = linked;
            self.child_reads.review_history = true;
        }
        for session in std::mem::take(&mut self.children.wanted) {
            if !self
                .pending_calls
                .values()
                .chain(self.read_retries.iter().map(|(_, _, _, c)| c))
                .any(|c| c.child_read() == Some(&session))
            {
                self.enqueue_read(
                    effects,
                    PendingCall::RecheckChild { generation: self.generation, session, path: vec![] },
                    0,
                );
            }
        }
        // Batch protection scans during bursts, then trim the tail as the queue drains.
        let batch = self.child_reads.queue.is_empty() || self.child_reads.turn.is_multiple_of(64);
        if batch && self.sync.is_none() && self.children.needs_trim(&self.asks, self.child_reads.review_history) {
            let busy = self
                .pending_calls
                .values()
                .chain(self.child_reads.queue.iter().map(|(c, _)| c))
                .chain(self.read_retries.iter().map(|(_, _, _, c)| c))
                .filter_map(PendingCall::child_read)
                .map(str::to_owned)
                .chain(self.child_reads.linked.iter().cloned())
                .collect();
            for id in self.children.trim(&self.asks, busy) {
                self.asks.forget_child(&id);
                self.panels.forget_child(&id);
                self.child_reads.last_served.remove(&id);
            }
            while let Some(id) = self.children.expire_oldest() {
                self.panels.expire_child(&id);
            }
        }
        self.child_reads.review_history = self.sync.is_some() || !batch;
        if self.child_reads.queue.is_empty() {
            return;
        }
        let root = self.session.as_deref();
        let busy =
            self.pending_calls.values().filter_map(PendingCall::child_read).filter(|id| Some(*id) != root).count();
        // On reconnect reserve one probe for siblings beyond the first page.
        // Otherwise a succession of short connections can spend every slot
        // repeating reads on that page before the continuation arrives.
        let paging = self.child_reads.interrupted
            && self.pending_calls.values().any(
                |call| matches!(call, PendingCall::Children {parent,cursor:Some(_),..} if Some(parent.as_str())==root),
            );
        let limit = if paging { WINDOW - 3 } else { WINDOW };
        if busy >= limit {
            return;
        }
        let urgent: HashSet<_> = self
            .asks
            .pending_sessions()
            .chain(self.children.rows.iter().filter(|r| r.state.active()).map(|r| r.id.as_str()))
            .map(str::to_owned)
            .collect();
        let mut in_flight = busy;
        while in_flight < limit {
            let reads = &mut self.child_reads;
            // Three priority slots, then one for the least recently served
            // child regardless of activity. Equal priorities drain FIFO.
            let priority = reads.turn % 4 != 3;
            let Some((idx, _)) = reads.queue.iter().enumerate().min_by_key(|(_, (call, _))| {
                let id = call.child_read().unwrap();
                (priority && !urgent.contains(id), reads.last_served.get(id).copied().unwrap_or(0))
            }) else {
                break;
            };
            let (call, attempt) = reads.queue.remove(idx).unwrap();
            if !self.can_read_child(&call) {
                continue;
            }
            let Some(request) = call.retry_read(self.generation, self.session.as_deref()) else { continue };
            let id = call.child_read().unwrap();
            let reads = &mut self.child_reads;
            reads.turn += 1;
            in_flight += 1;
            if !matches!(call, PendingCall::RecheckChild { .. })
                && !reads.queue.iter().any(|(c, _)| c.child_read() == Some(id))
            {
                reads.last_served.insert(id.to_owned(), reads.turn);
            }
            let ticket = self.call(effects, request, call);
            if attempt > 0 {
                self.read_attempts.insert(ticket, attempt);
            }
        }
    }
}
