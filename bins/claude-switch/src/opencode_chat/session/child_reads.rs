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
}

impl PendingCall {
    pub(super) fn child_read(&self) -> Option<&str> {
        match self {
            Self::Children { parent, .. } => Some(parent),
            Self::RefreshPermissions { session, .. } | Self::RefreshForms { session, .. } => Some(session),
            _ => None,
        }
    }
}

impl Chat {
    pub(super) fn reset_child_reads(&mut self) {
        self.child_reads.interrupted = !self.child_reads.queue.is_empty();
        self.child_reads.queue.clear();
        self.pending_calls.retain(|_, c| c.child_read().is_none());
        // Preserve service order. On repeated reconnects the same first
        // page must not take every slot before older work gets a turn.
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
        if !self.asks.is_owned_session(root, id) {
            return;
        }
        if let Some(slot) = self
            .child_reads
            .queue
            .iter_mut()
            .find(|(c, _)| c.child_read() == Some(id) && std::mem::discriminant(c) == std::mem::discriminant(&call))
        {
            if attempt == 0 {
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
        if self.sync.is_none() {
            for id in self.children.trim(&self.asks) {
                self.asks.forget_child(&id);
                self.panels.forget_child(&id);
                self.child_reads.last_served.remove(&id);
                self.child_reads.queue.retain(|(c, _)| c.child_read() != Some(&id));
                self.read_retries.retain(|(_, _, _, c)| c.child_read() != Some(&id));
            }
        }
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
        for _ in busy..limit {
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
            let id = call.child_read().unwrap();
            reads.turn += 1;
            if !reads.queue.iter().any(|(c, _)| c.child_read() == Some(id)) {
                reads.last_served.insert(id.to_owned(), reads.turn);
            }
            let Some(request) = call.retry_read(self.generation, self.session.as_deref()) else { continue };
            let ticket = self.call(effects, request, call);
            if attempt > 0 {
                self.read_attempts.insert(ticket, attempt);
            }
        }
    }
}
