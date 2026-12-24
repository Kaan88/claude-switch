//! A scheduled retry is part of one saved tab, never a global setting.
use super::{AppState, Instant, window_config};
use crate::native_chat::limit;

impl AppState {
    pub(crate) fn choose_native_limit(&mut self, id: u64, item: u32, now: Instant) {
        let Some(live) = self.native_lives.get(&id) else { return };
        if item != limit::CANCEL && live.meter.is_suspended() {
            live.meter.limit.lock().unwrap().ready = false;
            if live.meter.is_selection_invalid() {
                self.toast("Choose a model first.".into(), now);
            }
            self.opencode_chat_wake()();
            return;
        }
        live.meter.limit.lock().unwrap().choose(item);
        self.check_native_limits(now);
        self.opencode_chat_wake()();
    }

    pub(super) fn check_native_limits(&mut self, now: Instant) {
        let mut save = false;
        let mut wake = false;
        let mut changed = false;
        for (&id, live) in &self.native_lives {
            if live.meter.session().is_none() {
                continue;
            }
            let mut limit = live.meter.limit.lock().unwrap();
            let Some(tab) = self.tabs.get(id) else { continue };
            let Some(native) = &tab.native else { continue };
            wake |= limit.expire(limit::now());
            if limit.deadline.is_some_and(|at| now >= at)
                && !live.meter.is_suspended()
                && limit.due(now, limit::now())
                && !live.writing()
                && live.meter.idle.load(super::Ordering::Relaxed)
            {
                let current = self
                    .bound_endpoint(live)
                    .and_then(|e| window_config(&self.source, e, &native.model, native.effort.as_deref()));
                if current.is_ok_and(|mut c| {
                    c.cwd = tab.folder.clone().unwrap_or_default();
                    limit.same_account(&c, native, self.source.is_demo())
                }) {
                    limit.ready = true;
                    limit.deadline = None;
                } else {
                    limit.clear();
                    changed = true;
                }
                wake = true;
            }
            if native.scheduled != limit.scheduled {
                let tab = self.tabs.get_mut(id).unwrap();
                tab.native.as_mut().unwrap().scheduled = limit.scheduled.clone();
                save = true;
            }
        }
        if save {
            self.autosave_soon(now);
        }
        if wake {
            self.opencode_chat_wake()();
        }
        if changed {
            self.toast("The account changed. The tab will not continue.".into(), now);
        }
    }
}
