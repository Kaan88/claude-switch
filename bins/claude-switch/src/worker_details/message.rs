//! A message to the running job shown, through its bridge (`bridge::message`): the subagents'
//! message box, under the job's page. A draft stays with its job until the bridge took it.

use std::collections::HashMap;

use claude_switch_core::bridge::message::{Outcome, send};
use mdshared_app::job::Job;
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::textfield::{EditKey, FieldHit, TextField};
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
    /// The sent text was changed while it went out: the whole draft is the user's again, also when
    /// it comes to start with the same words.
    rewritten: bool,
    /// What became of the last one, for the job it was for.
    said: Option<(JobKey, Said, String)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Said {
    Sent,
    /// It did not reach the worker: sending it again is safe.
    Refused,
    /// The worker may have it.
    Unsure,
}

/// What is left of a draft once `sent`, its start, went out: what was typed meanwhile, with the
/// caret where it was. A field of its own, so that no undo brings back what the worker has. None
/// when the draft no longer starts with it: that text is the user's again.
fn rest(field: &TextField, sent: &str) -> Option<TextField> {
    let left = field.text().strip_prefix(sent)?.trim_start();
    let after = field.text().len() - field.caret().0;
    let mut next = undoable();
    next.set_text(left);
    while next.text().len() - next.caret().0 < after && next.caret().0 > 0 {
        next.key(EditKey::Left, false, false);
    }
    next.set_preedit(field.preedit().cloned());
    Some(next)
}

/// The bridge's words as a sentence: some of them start small and have no full stop.
fn sentence(said: &str) -> String {
    let mut rest = said.trim().chars();
    let Some(first) = rest.next() else { return String::new() };
    let stop = if said.trim().ends_with(['.', '!', '?', '…']) { "" } else { "." };
    format!("{}{}{stop}", first.to_uppercase(), rest.as_str())
}

/// The job runs and its bridge takes messages for it.
fn takes(job: &BridgeJob) -> bool {
    job.live() && job.state == bridge::State::Running && job.takes_messages
}

impl Message {
    pub(super) fn follow(&mut self, job: &JobKey) {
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

    /// Looks whether the draft still starts with what is being sent; after each key and each frame.
    pub(super) fn watch(&mut self) {
        if let Some((id, sent, _)) = &self.sending
            && self.job.as_ref() == Some(id)
            && !self.field.text().starts_with(sent.as_str())
        {
            self.rewritten = true;
        }
    }

    fn said(&self, job: &JobKey) -> Option<(Said, &str)> {
        self.said.as_ref().filter(|(k, ..)| k == job).map(|(_, how, text)| (*how, text.as_str()))
    }

    /// What the button says.
    pub(super) fn action(&self, job: &JobKey, can: bool) -> &'static str {
        match (self.sending(job), can) {
            (true, _) => "Sending…",
            (_, false) => "Job ended",
            _ if self.said(job).is_some_and(|(how, _)| how == Said::Refused) => "Retry",
            _ => "Send",
        }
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
        self.watch();
        let Some((id, text, job)) = self.sending.take() else { return false };
        let rewritten = std::mem::take(&mut self.rewritten);
        const UNSURE: &str = "Not confirmed. The worker may have got it: check its output first.";
        let (how, said) = match job.take() {
            Some(Outcome::Sent(how)) => (Said::Sent, format!("Sent. {}", sentence(&how))),
            Some(Outcome::Refused(why)) => (Said::Refused, format!("Not sent. {}", sentence(&why))),
            Some(Outcome::Ended) => (Said::Unsure, "Not confirmed: the job ended. The worker may have got it.".into()),
            Some(Outcome::Unconfirmed(why)) => (Said::Unsure, format!("{UNSURE} {}", sentence(&why))),
            None => (Said::Unsure, UNSURE.into()),
        };
        if how == Said::Sent && !rewritten {
            let shown = self.job.as_ref() == Some(&id);
            let field = if shown { Some(&mut self.field) } else { self.drafts.get_mut(&id) };
            if let Some(field) = field
                && let Some(rest) = rest(field, &text)
            {
                *field = rest;
            }
            self.drafts.retain(|_, draft| !draft.is_empty());
        }
        self.said = Some((id, how, said.trim_end().to_owned()));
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
            _ => {
                let message = &mut self.workers.message;
                let taken = message.field.handle_key(name, mods, text, true).is_some();
                message.watch();
                return taken;
            }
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
            self.workers.message.said = Some((id, Said::Refused, "Not sent. The demo has no bridge.".into()));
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
            Err(e) => self.workers.message.said = Some((id, Said::Refused, format!("Not sent. {e}"))),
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
    message.watch();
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
    if let Some((how, text)) = message.said(&id) {
        let ink = if how == Said::Sent { pal.muted } else { mdshared_ui::tokens::legible(pal.warn, pal.page, 4.5) };
        p.text(Face::Ui, 12., x, y + 13., text, ink, w);
        y += NOTE;
    }
    if h > NOTE {
        let enabled = can && message.sending.is_none() && !message.field.text().trim().is_empty();
        let action = message.action(&id, can);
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
