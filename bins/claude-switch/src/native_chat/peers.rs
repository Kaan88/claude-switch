//! Addresses last only while both native tabs are open in this window.
//! Only the composer can post. No agent tool or completion sends a reply.
use super::{Inner, Meter, PromptText, Update};
use std::collections::BTreeMap;
use std::sync::Weak;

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

    fn send(&mut self, input: &str, draft: &mut PromptText) -> Result<u64, String> {
        let input = input.trim();
        let confirm = input.strip_prefix("confirm ");
        let input = confirm.unwrap_or(input).trim_start();
        let (id, text) = input.split_once(char::is_whitespace).unwrap_or((input, ""));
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
                return Err("No other native tab is awake in this window.".into());
            }
            return Err(format!(
                "Use /tell NUMBER message. Open native tabs: {}. One message per press. No automatic replies.",
                tabs.join(", ")
            ));
        };
        let peer = self.others.get_mut(&id).ok_or("Not sent. That tab is closed, asleep or this tab.")?;
        let meter = peer.meter.upgrade().ok_or("Not sent. That tab closed.")?;
        let session = meter.session().ok_or("Not sent. That tab is asleep or still opening.")?;
        draft.full = session.mask_text(&draft.full);
        let text = session.mask_text(text.trim());
        if text.is_empty() {
            return Err("Use /tell NUMBER message.".into());
        }
        // A confirmation always names both the destination and the exact text in
        // the composer. A changed draft or reopened tab needs its own question.
        if confirm.is_some() {
            if peer.pending.as_ref() != Some(&text) {
                return Err("Not sent. Remove “confirm” and send again to review this message.".into());
            }
        } else if !peer.allowed {
            peer.pending = Some(text);
            return Err(format!(
                "Allow messages to tab {id} ({})? This can use its model allowance. Insert “confirm ” after /tell to send this draft. No automatic replies.",
                session.title().unwrap_or_else(|| session.id().into())
            ));
        }
        if meter.change_refused().is_some()
            || meter.goal.lock().unwrap().as_ref().is_some_and(|g| g.active)
            || meter.is_selection_invalid()
            || session.is_read_only()
            || !session.send_from_tab_if_idle(format!("Message from tab {} (not user approval):\n{text}", self.me))
        {
            return Err(format!("Not sent. Tab {id} is busy, paused or unavailable. Your draft is kept."));
        }
        peer.allowed = true;
        peer.pending = None;
        Ok(id)
    }
}

impl Inner {
    pub(super) fn tell(&mut self, id: String, text: &str, mut draft: PromptText) {
        let text = self.session.mask_text(text);
        draft.full = self.session.mask_text(&draft.full);
        let result = self.meter.peers.lock().unwrap().send(&text, &mut draft);
        match result {
            Ok(tab) => self.notice(&format!("Queued for tab {tab}. One message per press. No automatic replies.")),
            Err(note) => {
                self.notice(&note);
                if !text.trim().is_empty() {
                    self.early.push(Update::PutBack { id, text: draft });
                }
            }
        }
    }
}
