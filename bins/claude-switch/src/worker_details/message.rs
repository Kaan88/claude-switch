//! A message to the running job shown, through its bridge (`bridge::message`): the subagents'
//! message box, under the job's page. A draft stays with its job until the bridge took it.

use std::collections::HashMap;

use claude_switch_core::bridge::message::{Outcome, send};
use mdshared_app::job::Job;
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::textfield::{FieldHit, TextField};
use mdshared_ui::theme::Palette;

use super::{BridgeJob, JobKey, PAD, bridge, key};
use crate::fieldmouse::undoable;
use crate::state::{AppState, Target};
use crate::view::message_box;

const NOTE: f32 = 20.;

#[derive(Default)]
pub(crate) struct Message {
    job: Option<JobKey>,
    drafts: HashMap<JobKey, TextField>,
    pub(crate) field: TextField,
    /// Where the text was drawn; `None` while the box is not shown.
    pub(crate) hit: Option<FieldHit>,
    pub(crate) focused: bool,
    pub(crate) caret: bool,
    sending: Option<(JobKey, String, Job<Outcome>)>,
    /// What became of the last one, for the job it was for.
    said: Option<(JobKey, bool, String)>,
}

/// The job runs and its bridge takes messages for it.
fn takes(job: &BridgeJob) -> bool {
    job.live() && job.state == bridge::State::Running && job.takes_messages
}

impl Message {
    fn follow(&mut self, job: &JobKey) {
        if self.job.as_ref() == Some(job) {
            return;
        }
        let next = self.drafts.remove(job).unwrap_or_else(undoable);
        let before = std::mem::replace(&mut self.field, next);
        if let Some(old) = self.job.replace(job.clone())
            && !before.is_empty()
        {
            self.drafts.insert(old, before);
        }
    }

    fn sending(&self, job: &JobKey) -> bool {
        self.sending.as_ref().is_some_and(|(k, ..)| k == job)
    }

    fn said(&self, job: &JobKey) -> Option<(bool, &str)> {
        self.said.as_ref().filter(|(k, ..)| k == job).map(|(_, ok, text)| (*ok, text.as_str()))
    }

    /// The box's height under the page of `job`: none when it cannot take a message and no draft waits.
    fn height(&self, job: &BridgeJob, area: Rect) -> f32 {
        let id = key(job);
        if area.w < message_box::MIN_WIDTH + 2. * PAD || area.h < 200. {
            return 0.;
        }
        let note = if self.said(&id).is_some() { NOTE } else { 0. };
        if takes(job) || !self.field.is_empty() || self.sending(&id) { message_box::HEIGHT + note } else { note }
    }

    /// Takes the bridge's answer: true when there was one.
    pub(super) fn take(&mut self) -> bool {
        if self.sending.as_ref().is_none_or(|(_, _, job)| job.running()) {
            return false;
        }
        let Some((id, text, job)) = self.sending.take() else { return false };
        let (ok, said) = match job.take() {
            Some(Outcome::Sent(how)) => (true, format!("Sent. {how}")),
            Some(Outcome::Refused(why)) => (false, format!("Not sent. {why}")),
            Some(Outcome::Ended) => (false, "Not confirmed: the job has ended.".into()),
            Some(Outcome::Unconfirmed) => {
                (false, "Not confirmed in time. It may have arrived: check the output first.".into())
            }
            None => (false, "Not confirmed: the sending did not finish.".into()),
        };
        if ok {
            // What was typed meanwhile stays.
            if self.job.as_ref() == Some(&id) {
                if self.field.text() == text {
                    self.field = undoable();
                }
            } else if self.drafts.get(&id).is_some_and(|f| f.text() == text) {
                self.drafts.remove(&id);
            }
        }
        self.said = Some((id, ok, said.trim_end().to_owned()));
        true
    }
}

impl AppState {
    pub(crate) fn worker_message_focused(&self) -> bool {
        self.tabs.worker_details && self.workers.message.focused && self.workers.message.hit.is_some()
    }

    /// A key while the box has the keyboard. False: the key is the page's or the window's.
    pub(crate) fn worker_message_key(&mut self, name: &KeyName, mods: Mods, text: Option<&str>, repeat: bool) -> bool {
        if !self.worker_message_focused() {
            return false;
        }
        match name {
            KeyName::Escape => self.workers.message.focused = false,
            KeyName::Enter if mods.none() => {
                if !repeat {
                    self.send_worker_message();
                }
            }
            _ => return self.workers.message.field.handle_key(name, mods, text, true).is_some(),
        }
        true
    }

    pub(crate) fn send_worker_message(&mut self) {
        let Some(job) = self.workers.selected_job() else { return };
        let id = key(job);
        let message = &self.workers.message;
        let draft = message.field.text().to_owned();
        if !takes(job) || message.sending.is_some() || message.job.as_ref() != Some(&id) || draft.trim().is_empty() {
            return;
        }
        if self.workers.demo.is_some() {
            self.workers.message.said = Some((id, false, "Not sent. The demo has no bridge.".into()));
            return;
        }
        let masks = self.workers.output_masks.as_ref().unwrap_or(&self.workers.masks);
        let text = masks.text(&draft).into_owned();
        let approved = self.worker_folder_check();
        let (dir, name) = id.clone();
        self.workers.message.said = None;
        match Job::start(self.wake_fn(), move |_, _| {
            if !approved(&dir) {
                return Outcome::Refused("Its state folder is no longer approved.".into());
            }
            send(&dir, &name, &text)
        }) {
            Ok(sending) => self.workers.message.sending = Some((id, draft, sending)),
            Err(e) => self.workers.message.said = Some((id, false, format!("Not sent. {e}"))),
        }
    }
}

/// Draws the box along the bottom of `area` for the job shown and returns what is left of it.
pub(super) fn draw(st: &mut AppState, p: &mut Painter, pal: &Palette, area: Rect) -> Rect {
    st.workers.message.hit = None;
    let Some(job) = st.workers.selected_job() else { return area };
    let (id, can) = (key(job), takes(job));
    let job = job.clone();
    let message = &mut st.workers.message;
    message.follow(&id);
    let h = message.height(&job, area);
    if h == 0. {
        message.focused = false;
        return area;
    }
    let top = area.bottom() - h;
    p.fill(Rect::new(area.x, top, area.w, h), pal.page);
    p.fill(Rect::new(area.x, top, area.w, p.px()), pal.line);
    let (x, w) = (area.x + PAD, area.w - 2. * PAD);
    let mut y = top;
    if let Some((ok, text)) = message.said(&id) {
        let ink = if ok { pal.muted } else { mdshared_ui::tokens::legible(pal.warn, pal.page, 4.5) };
        p.text(Face::Ui, 12., x, y + 13., text, ink, w);
        y += NOTE;
    }
    if h > NOTE {
        let sending = message.sending(&id);
        let refused = message.said(&id).is_some_and(|(ok, _)| !ok);
        let enabled = can && message.sending.is_none() && !message.field.text().trim().is_empty();
        let action = match (sending, can) {
            (true, _) => "Sending…",
            (_, false) => "Job ended",
            _ if refused => "Retry",
            _ => "Send",
        };
        let target = Target::WorkerSend;
        let placed = message_box::draw(
            p,
            pal,
            Rect::new(x, y, w, message_box::HEIGHT),
            &mut message.field,
            message_box::Look {
                placeholder: "Message this worker job",
                action,
                enabled,
                pressed: enabled && (st.pressed == Some(target) || st.hover == Some(target)),
                focused: message.focused,
                caret: message.caret,
            },
        );
        message.hit = crate::fieldmouse::hit(p, placed.text, 13.);
        st.hits.push((placed.frame, Target::WorkerMessage));
        if enabled {
            st.hits.push((placed.send, target));
        }
    } else {
        message.focused = false;
    }
    Rect::new(area.x, area.y, area.w, area.h - h)
}

#[cfg(test)]
impl Message {
    /// The bridge's answer, as a finished job gives it.
    pub(super) fn answer_for_test(&mut self, id: JobKey, outcome: Outcome) {
        let text = self.field.text().to_owned();
        let job = Job::start(|| {}, move |_, _| outcome).unwrap();
        while job.running() {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        self.sending = Some((id, text, job));
    }

    pub(super) fn said_for_test(&self) -> Option<&str> {
        self.said.as_ref().map(|(_, _, text)| text.as_str())
    }
}
