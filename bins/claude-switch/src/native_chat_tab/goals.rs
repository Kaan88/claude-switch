//! Claude's tab menu and goal dialog, with the native tab's tool-free reviewer.
use super::AppState;
use crate::native_chat::goal::{END_ACTIVE, END_PAUSED, FRESH, Goal, PAUSE, RESUME};

impl AppState {
    pub(crate) fn native_goal(&self, id: u64) -> Option<String> {
        let live = self.native_lives.get(&id)?;
        let session = live.meter.session()?;
        Some(live.meter.goal.lock().unwrap().as_ref().map(|g| session.mask_text(&g.text)).unwrap_or_default())
    }

    pub(crate) fn native_goal_active(&self, id: u64) -> bool {
        self.native_lives
            .get(&id)
            .is_some_and(|live| live.meter.goal.lock().unwrap().as_ref().is_some_and(|g| g.active))
    }

    pub(crate) fn set_native_goal(&mut self, id: u64, text: &str) -> bool {
        self.start_native_goal(id, text, false)
    }

    pub(crate) fn native_goal_exhausted(&self, id: u64) -> bool {
        self.native_lives.get(&id).is_some_and(|l| l.meter.goal.lock().unwrap().as_ref().is_some_and(Goal::exhausted))
    }

    /// Pauses an active native tab's goal with `note`, without clearing it from the tab or marks.
    pub(crate) fn pause_native_tab_goal(&mut self, id: u64, note: &str) -> bool {
        let Some(live) = self.native_lives.get(&id) else { return false };
        let mut guard = live.meter.goal.lock().unwrap();
        let Some(goal) = guard.as_mut() else { return false };
        if !goal.active {
            return false;
        }
        goal.pause(note);
        drop(guard);
        if let Some(tab) = self.tabs.get_mut(id) {
            tab.native_goal_ring = Some(false);
        }
        self.opencode_chat_wake()();
        true
    }

    /// Copies an active goal onto native tab `id` (after its handover first prompt was accepted by
    /// the send gate). Returns `true` when the copy was installed on the destination tab.
    pub(crate) fn copy_active_goal_to_native_tab(&mut self, id: u64, text: &str) -> bool {
        let Some(native) = self.tabs.get(id).and_then(|t| t.native.clone()) else { return false };
        let Some(live) = self.native_lives.get(&id) else { return false };
        let Some(session) = live.meter.session() else { return false };
        let Some(text) = claude_switch_core::goal::clean(&session.mask_text(text)) else { return false };
        let text = session.mask_text(&text);
        let reviewer = if let Some((name, model)) = &self.config.native_agent.goal_reviewer {
            self.bound_endpoint(live).ok().and_then(|e| {
                (&e.name == name && e.models.iter().any(|m| m.id == *model))
                    .then(|| super::agent_config_at(e, String::new(), model, None))
            })
        } else {
            Some(session.reviewer())
        };
        let active_goal = reviewer
            .filter(|_| !session.is_stopped() && session.writer_status().is_ok() && session.request_goal(false))
            .map(|r| Goal::carried(&text, self.config.chat.goal_nudges, r).with_baseline_shells(&session));
        let (goal, ring) = match active_goal {
            Some(g) => (g, true),
            None => (Goal::restored(&text), false),
        };
        *live.meter.goal.lock().unwrap() = Some(goal);
        if let Some(tab) = self.tabs.get_mut(id) {
            tab.native_goal_ring = Some(ring);
        }
        if self.marks.set_native_goal(&native.session, &text) && !self.marks_read_only {
            self.save_marks();
        }
        self.opencode_chat_wake()();
        true
    }

    #[cfg(test)]
    pub(crate) fn native_goal_note(&self, id: u64) -> Option<String> {
        let live = self.native_lives.get(&id)?;
        live.meter.goal.lock().unwrap().as_ref().map(|g| g.note().to_owned())
    }

    fn start_native_goal(&mut self, id: u64, text: &str, fresh: bool) -> bool {
        let Some(native) = self.tabs.get(id).and_then(|t| t.native.clone()) else { return false };
        let Some(live) = self.native_lives.get(&id) else { return false };
        let Some(session) = live.meter.session() else { return false };
        let changed = if let Some(text) = claude_switch_core::goal::clean(&session.mask_text(text)) {
            if live.writing() {
                self.toast("Wait for the summary to finish.".into(), std::time::Instant::now());
                return false;
            }
            let config = if let Some((name, model)) = &self.config.native_agent.goal_reviewer {
                self.bound_endpoint(live).and_then(|e| {
                    if &e.name != name {
                        return Err("Choose a reviewer on this tab’s endpoint.".into());
                    }
                    if !e.models.iter().any(|m| m.id == *model) {
                        return Err("Choose a goal reviewer in Settings › Native agent.".into());
                    }
                    Ok(super::agent_config_at(e, String::new(), model, None))
                })
            } else {
                live.meter.session().map(|s| s.reviewer()).ok_or_else(|| "The tab was closed.".to_owned())
            };
            let reviewer = match config {
                Ok(config) => config,
                Err(e) => {
                    self.error("Could not start the goal", e);
                    return false;
                }
            };
            if let Err(why) = session.writer_status() {
                self.error("Could not start the goal", why);
                return false;
            }
            let text = session.mask_text(&text);
            if !session.request_goal(fresh) {
                return false;
            }
            live.meter.limit.lock().unwrap().clear();
            *live.meter.goal.lock().unwrap() =
                Some(Goal::start(&text, self.config.chat.goal_nudges, reviewer).with_baseline_shells(&session));
            if let Some(tab) = self.tabs.get_mut(id) {
                tab.native_goal_ring = Some(true);
            }
            self.marks.set_native_goal(&native.session, &text)
        } else {
            *live.meter.goal.lock().unwrap() = None;
            if let Some(tab) = self.tabs.get_mut(id) {
                tab.native_goal_ring = None;
            }
            self.marks.clear_goal(&native.session)
        };
        if changed && !self.marks_read_only {
            self.save_marks();
        }
        self.opencode_chat_wake()();
        true
    }

    pub(crate) fn native_goal_action(&mut self, id: u64, action: u32) {
        let Some(live) = self.native_lives.get(&id) else { return };
        let mut guard = live.meter.goal.lock().unwrap();
        let Some(goal) = guard.as_mut() else { return };
        match (action, goal.active) {
            (END_ACTIVE, true) | (END_PAUSED, false) => {
                drop(guard);
                self.set_native_goal(id, "");
                return;
            }
            (PAUSE, true) => {}
            (RESUME, false) if !goal.exhausted() => {}
            (FRESH, false) if goal.exhausted() => {}
            _ => return,
        }
        if goal.active {
            goal.pause("Paused");
            drop(guard);
            if let Some(tab) = self.tabs.get_mut(id) {
                tab.native_goal_ring = Some(false);
            }
            self.opencode_chat_wake()();
        } else {
            let text = goal.text.clone();
            drop(guard);
            self.start_native_goal(id, &text, action == FRESH);
        }
    }
}
