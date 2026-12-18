//! Discovery reads share a small window. The root has its own pagination
//! chain so a busy subtree cannot prevent discovery of newer siblings.
use super::*;

pub(super) const WINDOW: usize = 12;

#[derive(Default)]
pub(super) struct ChildReads {
    // One entry per retained child and read kind. A newer list request
    // supersedes one still queued; an in-flight reply keeps its sequence.
    queue: VecDeque<(PendingCall, u32)>,
    last_served: HashMap<String, u64>,
    turn: u64,
    interrupted: bool,
    pub(super) linked: HashSet<String>,
    pub(super) ancestry: ancestry::Ancestry,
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
        self.child_reads.ancestry = Default::default();
        self.conversation.links_changed = true;
        self.pending_calls.retain(|_, c| c.child_read().is_none());
        // Preserve service order. On repeated reconnects the same first
        // page must not take every slot before older work gets a turn.
    }

    pub(super) fn can_read_child(&self, call: &PendingCall) -> bool {
        let owned = |id: &str| self.asks.is_owned_session(self.session.as_deref(), id);
        match call {
            PendingCall::RecheckChild { session, .. } => self.child_reads.ancestry.loading(session),
            _ => call.child_read().is_none_or(owned),
        }
    }

    pub(super) fn enqueue_read(&mut self, effects: &mut Vec<Effect>, call: PendingCall, attempt: u32) {
        let root = self.session.as_deref();
        let Some(id) = call.child_read().filter(|id| Some(*id) != root) else {
            if let Some(request) = call.retry_read(self.generation, root, &self.folder) {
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
            self.children.wanted.retain(|id| linked.contains(id) || self.children.archived.contains_key(id));
            self.child_reads.linked = linked;
            self.child_reads.review_history = true;
        }
        // On reconnect the old transcript is still visible until sync completes.
        if self.sync.is_none() {
            self.start_ancestry_batch(effects);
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
                self.child_reads.ancestry.forget_child(&id);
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
            let Some(request) = call.retry_read(self.generation, self.session.as_deref(), &self.folder) else {
                continue;
            };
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
