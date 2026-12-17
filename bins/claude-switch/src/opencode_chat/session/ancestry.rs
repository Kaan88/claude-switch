//! Point lookups for linked or retired children outside the session pages.
//! Only the parent edges and negative results last for the whole sync.
use super::*;

const MAX_DEPTH: usize = 16;
const MAX_EDGES: usize = 8192;

enum Edge {
    Unknown(String),
    Verified(String),
    Foreign,
}

#[derive(Default)]
pub(super) struct Ancestry {
    edges: HashMap<String, Edge>,
    // One outstanding GET per missing id. Its waiters are target ids, not paths.
    waiters: HashMap<String, Vec<String>>,
    // Parsed display data for just this batch (at most WINDOW * MAX_DEPTH rows).
    rows: HashMap<String, children::Details>,
}

impl Ancestry {
    pub(super) fn forget_child(&mut self, id: &str) {
        // A verified edge alone cannot reconstruct the evicted display row.
        self.edges.remove(id);
        self.rows.remove(id);
    }

    pub fn loading(&self, id: &str) -> bool {
        self.waiters.contains_key(id)
    }

    #[cfg(test)]
    pub fn counts(&self) -> (usize, usize, usize) {
        (self.waiters.values().map(Vec::len).sum(), self.rows.len(), self.edges.len())
    }
}

impl Chat {
    pub(super) fn start_ancestry_batch(&mut self, effects: &mut Vec<Effect>) {
        // Finish this batch before admitting more targets, including when
        // all the current walks are sharing just one network request.
        while self.child_reads.ancestry.waiters.is_empty() {
            self.child_reads.ancestry.rows.clear();
            if self.children.wanted.is_empty() {
                break;
            }
            let batch: Vec<_> = self.children.wanted.iter().take(child_reads::WINDOW).cloned().collect();
            for target in batch {
                self.children.wanted.remove(&target);
                self.walk_ancestry(target, effects);
            }
        }
    }

    pub(super) fn finish_ancestry_lookup(&mut self, id: String, body: Option<&Value>, effects: &mut Vec<Effect>) {
        let lookup = &mut self.child_reads.ancestry;
        let Some(waiters) = lookup.waiters.remove(&id) else { return };
        let row = body.map(|v| v.get("data").unwrap_or(v)).unwrap_or(&Value::Null);
        let edge = if row["id"] == id
            && let Some(parent) = row["parentID"].as_str()
            && crate::opencode_chat_tab::valid_id(parent)
            && parent != id
            && self.children.archived.get(&id).is_none_or(|old| old == parent)
        {
            lookup.rows.insert(id.clone(), children::Details::parse(&id, parent, row));
            Edge::Unknown(parent.to_owned())
        } else {
            Edge::Foreign
        };
        lookup.edges.insert(id, edge);
        for target in waiters {
            self.walk_ancestry(target, effects);
        }
    }

    fn walk_ancestry(&mut self, target: String, effects: &mut Vec<Effect>) {
        if !self.child_reads.linked.contains(&target) && !self.children.archived.contains_key(&target) {
            return;
        }
        let lookup = &mut self.child_reads.ancestry;
        let mut path = Vec::new();
        let mut id = target.clone();
        while !self.asks.is_owned_session(self.session.as_deref(), &id) {
            if path.len() == MAX_DEPTH || path.contains(&id) {
                return;
            }
            match lookup.edges.get(&id) {
                Some(Edge::Foreign) => return,
                Some(Edge::Unknown(parent) | Edge::Verified(parent)) => {
                    path.push(id);
                    id = parent.clone();
                }
                None => {
                    if let Some(waiters) = lookup.waiters.get_mut(&id) {
                        waiters.push(target);
                        return;
                    }
                    if lookup.edges.len() + lookup.waiters.len() >= MAX_EDGES {
                        return;
                    }
                    lookup.waiters.insert(id.clone(), vec![target]);
                    self.enqueue_read(
                        effects,
                        PendingCall::RecheckChild { generation: self.generation, session: id },
                        0,
                    );
                    return;
                }
            }
        }

        // Only an owned parent can anchor the chain. Publish from it down.
        for child in path.into_iter().rev() {
            let lookup = &mut self.child_reads.ancestry;
            let details =
                lookup.rows.remove(&child).unwrap_or_else(|| children::Details::parse(&child, &id, &Value::Null));
            if !self.asks.register_child(self.session.as_deref(), &child, &id, Some(&details.row.title)) {
                return;
            }
            lookup.edges.insert(child.clone(), Edge::Verified(id.clone()));
            self.panels.register_child(&child, details.cost);
            self.children.read_details(&child, &id, details);
            self.refresh_child(child.clone(), effects);
            id = child;
        }
    }
}
