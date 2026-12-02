//! The in-place handover in a JSON tab (docs/JSON-MODE.md, "Handover in place"): `/clear` as a
//! message once the session is at rest, the reset the stream reports followed to the new session
//! (`stream::drain`), then the handover as that session's first message, and the one Read of its
//! saved file answered by the request's own id (`stream::drain`). Nothing is typed and no tab is
//! brought to the front: the steps run in a tab behind as in the one shown.

use std::time::Instant;

use super::{Cover, SAVED_CHANGED, STALE, Step, destination_not_ready, followed};
use crate::handover_in_place::Stage;
use crate::state::AppState;

/// Why `/clear` waited in a JSON tab, said when its deadline passes.
const NOT_AT_REST: &str = "Claude Code was not at rest (a turn, a request or a queued message), so /clear was not sent";
const BACKGROUND: &str = "background work still ran, so /clear was not sent";

impl AppState {
    pub(super) fn stream_in_place_step(&mut self, id: u64, now: Instant) -> Step {
        let Some(tab) = self.tabs.get_mut(id) else { return Step::Wait };
        let Some(job) = &tab.in_place else { return Step::Wait };
        if !tab.term.running() {
            return Step::Fail("the tab's program ended");
        }
        let Some(st) = tab.stream.as_ref() else { return Step::Wait };
        let at_rest = st.session.at_rest() && st.session.hold().is_none();
        let Some(pane) = &tab.pane else { return Step::Fail("the tab has no Chat view") };
        let background = pane.chat.question.background_running();
        if now >= job.deadline() {
            if job.stage == Stage::Prompt && !job.seen.prompt_retried {
                let job = tab.in_place.as_mut().unwrap();
                job.seen.prompt_retried = true;
                job.since = now;
                return Step::Wait;
            }
            if job.stage == Stage::Follow && job.seen.clear_entered && !job.seen.follow_retried {
                let job = tab.in_place.as_mut().unwrap();
                job.seen.follow_retried = true;
                job.since = now;
                return Step::Wait;
            }
            if !(job.stage == Stage::Sending && job.seen.entered) {
                return Step::Fail(match job.stage {
                    Stage::Clear if pane.chat.identity_unverified => super::UNVERIFIED,
                    Stage::Clear if pane.chat.has_draft() => super::BOX_BUSY,
                    Stage::Clear if background => BACKGROUND,
                    Stage::Clear if !at_rest => NOT_AT_REST,
                    _ => job.timeout_reason(),
                });
            }
        }
        let (stage, from) = (job.stage, job.from_session.clone());
        let current = tab.resume_id.clone();
        match stage {
            Stage::Clear => {
                if pane.chat.identity_unverified || st.session.identity_lost() {
                    return Step::Wait;
                }
                if current.as_deref() != Some(from.as_str()) {
                    return Step::Fail("the tab started another session before /clear");
                }
                let auto = job.pending_auto.as_ref().map(|pending| pending.cover());
                match auto {
                    Some(Cover::Changed) => return Step::RetryAuto,
                    Some(Cover::Unsettled) => return Step::Wait,
                    _ => {}
                }
                match job.auto_basis.as_ref().map(|(file, stamp)| crate::auto_handover::coverage(file, *stamp)) {
                    Some(Cover::Changed) => return Step::Fail(SAVED_CHANGED),
                    Some(Cover::Unsettled) => return Step::Wait,
                    _ => {}
                }
                if pane.model.chat.prompt.is_some_and(|at| at >= job.basis) {
                    return Step::Fail(STALE);
                }
                // Never under a draft (it would be the cleared session's first message), never
                // during a turn, a request or a queued message, never while background work runs.
                if pane.chat.has_draft() || !at_rest || background {
                    return Step::Wait;
                }
                if auto.is_some() {
                    let crate::source::Source::Real(roots) = &self.source else {
                        return Step::Fail("there is no handover folder");
                    };
                    let job = tab.in_place.as_mut().unwrap();
                    if let Err(why) = job.save_auto(roots) {
                        return Step::SaveFailed(why);
                    }
                    match job.auto_basis.as_ref().map(|(file, stamp)| crate::auto_handover::coverage(file, *stamp)) {
                        Some(Cover::Changed) => return Step::Fail("the old session changed while saving the handover"),
                        Some(Cover::Unsettled) => return Step::Wait,
                        _ => {}
                    }
                }
                if !crate::view::chat::stream::say_text(tab, now, "/clear".into()) {
                    return Step::Wait;
                }
                let job = tab.in_place.as_mut().unwrap();
                job.seen.clear_entered = true;
                job.seen.typed = Some(now);
                job.stage = Stage::Follow;
                job.since = now;
                Step::Wait
            }
            Stage::Follow => match followed(pane, current.as_deref(), &from) {
                Some(new) => {
                    if let Some(stop) = destination_not_ready(pane, &new, &from) {
                        return stop;
                    }
                    let job = tab.in_place.as_mut().unwrap();
                    job.stage = Stage::Prompt;
                    job.since = now;
                    Step::Followed(new)
                }
                None => Step::Wait,
            },
            Stage::Prompt | Stage::Sending => {
                let Some(new) = followed(pane, current.as_deref(), &from) else {
                    return Step::Fail("the tab went back to the old session");
                };
                if job.linked.as_ref().is_some_and(|link| link.new != new) {
                    return Step::Fail("the tab left the handover's new session");
                }
                if stage == Stage::Sending {
                    return if job.seen.entered { Step::Done(new) } else { Step::Wait };
                }
                if let Some(stop) = destination_not_ready(pane, &new, &from) {
                    return stop;
                }
                if pane.chat.has_draft() || st.session.hold().is_some() {
                    return Step::Wait;
                }
                // No Ultracode on a handover (as in a terminal tab): Claude Code keeps it over
                // `/clear`; `get_settings`, asked after each turn, says when it is off.
                if st.session.ultracode != Some(false) {
                    if job.seen.ultracode_off.is_none() {
                        if !crate::view::chat::stream::say_text(tab, now, super::ULTRACODE_OFF.into()) {
                            return Step::Wait;
                        }
                        tab.in_place.as_mut().unwrap().seen.ultracode_off = Some(now);
                        return Step::Wait;
                    }
                    // Sent: wait for the reply's state; a process that gives none (no
                    // `get_settings` answer) goes on once the command's turn is over.
                    if st.session.ultracode.is_some() || !at_rest {
                        return Step::Wait;
                    }
                }
                let prompt = job.prompt.clone();
                tab.in_place.as_mut().unwrap().stage = Stage::Sending;
                if !crate::view::chat::stream::say_text(tab, now, prompt) {
                    tab.in_place.as_mut().unwrap().stage = Stage::Prompt;
                    return Step::Wait;
                }
                // Only this message arms the one-time Read of its saved file (`FirstRead`).
                let read = super::FirstRead::submitted(tab);
                if let Some(pane) = tab.pane.as_mut() {
                    pane.chat.handover_read = read;
                }
                tab.in_place.as_mut().unwrap().seen.entered = true;
                Step::Done(new)
            }
        }
    }
}
