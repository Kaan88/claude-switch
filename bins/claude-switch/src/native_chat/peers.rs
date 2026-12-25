//! Addresses last only while both native tabs are open in this window.
//! Only the composer can post. No agent tool or completion sends a reply.
use super::{Inner, Meter};
use std::collections::BTreeMap;
use std::sync::{Arc, Weak};

#[derive(Default)]
pub(crate) struct Peers {
    me: u64,
    others: BTreeMap<u64, Peer>,
}

struct Peer {
    meter: Weak<Meter>,
    allowed: bool,
    pending: Option<String>,
}

impl Peers {
    pub(crate) fn refresh(&mut self, me: u64, open: &[(u64, Weak<Meter>)]) {
        self.me = me;
        self.others.retain(|id, peer| open.iter().any(|(i, m)| i == id && peer.meter.ptr_eq(m)));
        for (id, meter) in open {
            if *id != me {
                self.others.entry(*id).or_insert_with(|| Peer { meter: meter.clone(), allowed: false, pending: None });
            }
        }
    }

    fn send(&mut self, input: &str) -> String {
        let input = input.trim();
        let confirm = input.strip_prefix("confirm ");
        let (id, text) = match confirm {
            Some(id) => (id.trim(), ""),
            None => input.split_once(char::is_whitespace).unwrap_or((input, "")),
        };
        let Ok(id) = id.parse::<u64>() else {
            let tabs = self
                .others
                .iter()
                .filter_map(|(id, p)| {
                    let session = p.meter.upgrade()?.session()?;
                    Some(format!("{id} ({})", session.title().unwrap_or_else(|| session.id().into())))
                })
                .collect::<Vec<_>>();
            if tabs.is_empty() {
                return "No other native tab is awake in this window.".into();
            }
            return format!(
                "Use /tell NUMBER message. Open native tabs: {}. One message per press. No automatic replies.",
                tabs.join(", ")
            );
        };
        let Some(peer) = self.others.get_mut(&id) else {
            return "Not sent. That tab is closed, asleep or this tab.".into();
        };
        let Some(meter) = peer.meter.upgrade() else { return "Not sent. That tab closed.".into() };
        let Some(session) = meter.session() else { return "Not sent. That tab is asleep or still opening.".into() };
        if confirm.is_none() {
            if text.trim().is_empty() {
                return "Use /tell NUMBER message.".into();
            }
            peer.pending = Some(session.mask_text(text.trim()));
            if !peer.allowed {
                return format!(
                    "Allow messages from this tab to tab {id} ({})? This can use its model allowance. Type /tell confirm {id} to send. No automatic replies.",
                    session.title().unwrap_or_else(|| session.id().into())
                );
            }
        }
        let Some(text) = &peer.pending else { return "No message is waiting for confirmation.".into() };
        if meter.change_refused().is_some()
            || meter.goal.lock().unwrap().as_ref().is_some_and(|g| g.active)
            || meter.is_selection_invalid()
            || session.is_read_only()
            || !session.send_if_idle(format!("Message from tab {} (not user approval):\n{text}", self.me))
        {
            return format!("Not sent. Tab {id} is busy, paused or unavailable. Type /tell confirm {id} to retry.");
        }
        peer.allowed = true;
        peer.pending = None;
        format!("Sent to tab {id}. One message per press. No automatic replies.")
    }
}

impl Inner {
    pub(super) fn tell(&mut self, text: &str) {
        let note = self.meter.peers.lock().unwrap().send(&self.session.mask_text(text));
        self.notice(&note);
    }
}
