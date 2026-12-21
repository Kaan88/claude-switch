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

    pub(crate) fn set_native_goal(&mut self, id: u64, text: &str) {
        self.start_native_goal(id, text, false);
    }

    pub(crate) fn native_goal_exhausted(&self, id: u64) -> bool {
        self.native_lives.get(&id).is_some_and(|l| l.meter.goal.lock().unwrap().as_ref().is_some_and(Goal::exhausted))
    }

    /// Clears a native tab's in-memory goal and strip ring (e.g. after carrying it to a handover).
    pub(crate) fn clear_native_tab_goal(&mut self, id: u64) {
        if let Some(live) = self.native_lives.get(&id) {
            *live.meter.goal.lock().unwrap() = None;
        }
        if let Some(tab) = self.tabs.get_mut(id) {
            tab.native_goal_ring = None;
        }
    }

    fn start_native_goal(&mut self, id: u64, text: &str, fresh: bool) {
        let Some(native) = self.tabs.get(id).and_then(|t| t.native.clone()) else { return };
        let Some(live) = self.native_lives.get(&id) else { return };
        let Some(session) = live.meter.session() else { return };
        let changed = if let Some(text) = claude_switch_core::goal::clean(&session.mask_text(text)) {
            if live.writing() {
                self.toast("Wait for the summary to finish.".into(), std::time::Instant::now());
                return;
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
                    return;
                }
            };
            if let Err(why) = session.writer_status() {
                self.error("Could not start the goal", why);
                return;
            }
            let text = session.mask_text(&text);
            if !session.request_goal(fresh) {
                return;
            }
            live.meter.limit.lock().unwrap().clear();
            *live.meter.goal.lock().unwrap() = Some(Goal::start(&text, self.config.chat.goal_nudges, reviewer));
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
