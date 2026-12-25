//! The Agents page's boxes, opened in place: the facts, the start of the text, and one row of
//! buttons, as the box of a background job in a Claude chat has them.

use mdshared_ui::gfx::Wrap;

use super::order::Key;
use super::*;
use crate::opencode_chat::panels::{Child, WorkAction};
use crate::view::agent_card::facts;

/// What a button of an open box does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Act {
    /// The subagent's conversation, or the worker job's page.
    Open,
    /// The subagent's page.
    Details,
    Result,
    Call,
    Message,
    Stop,
    End,
    Cancel,
}

/// What a worker job's box says from the bridge's file, without the keys the session knows.
#[derive(Clone, Debug, Default)]
pub(in crate::view::opencode) struct WorkerText {
    pub reply: Option<String>,
    pub last_tool: Option<String>,
}

pub(super) struct Body {
    facts: Vec<(&'static str, String)>,
    text: Option<String>,
    acts: Vec<(&'static str, Act)>,
    note: Option<&'static str>,
    /// Which start of the agent or process of the job the buttons are for.
    stamp: i64,
}

const LABEL_W: f32 = 62.;
const FACT: f32 = 11.5;
const TEXT: f32 = 12.;
/// A boxed row's text starts here; its row is already inset by [`super::BOX_INSET`].
const X: f32 = 6.;

/// The start of a text for a box: its first lines, cut.
pub(super) fn preview(text: &str) -> Option<String> {
    let text = text.trim();
    let head = text.lines().filter(|l| !l.trim().is_empty()).take(5).collect::<Vec<_>>().join("\n");
    let mut shown: String = head.chars().take(320).collect();
    if shown.is_empty() {
        return None;
    }
    if shown.len() < head.len() || text.lines().filter(|l| !l.trim().is_empty()).count() > 5 {
        shown.truncate(shown.trim_end().len());
        shown.push('…');
    }
    Some(shown)
}

/// What is known of a subagent, for its box and its page.
pub(in crate::view::opencode) fn child_facts(c: &Child, folder: &Path, native: bool) -> Vec<(&'static str, String)> {
    let model = c.model.as_ref();
    let known = [
        ("Model", model.map(|m| m.id.clone())),
        ("Effort", model.map(|m| m.effort().to_owned())),
        ("Folder", (!folder.as_os_str().is_empty()).then(|| folder.display().to_string())),
    ];
    let state = status(c.state, "Completed", native);
    let mut out = facts(known, state.word, Some(c.started).filter(|&t| t > 0), c.ended.filter(|_| !c.state.active()));
    out.extend(c.work.last_tool.clone().map(|tool| ("Last tool", tool)));
    out.push(("ID", c.id.clone()));
    out
}

pub(super) fn child(
    c: &Child,
    folder: &Path,
    native: bool,
    viewing: bool,
    loaded: bool,
    confirm: Option<&(Key, i64)>,
) -> Body {
    let mut acts = Vec::new();
    if !viewing {
        acts.push(("Open", Act::Open));
    }
    if native {
        acts.push(if c.work.result.is_some() { ("Full result", Act::Result) } else { ("Details", Act::Details) });
    }
    if loaded {
        acts.push(("Show call", Act::Call));
    }
    let mut note = None;
    if native && controllable(c) {
        acts.push(("Message", Act::Message));
        let asked = confirm.is_some_and(|(key, at)| *at == c.started && matches!(key, Key::Child(id) if *id == c.id));
        note = stop_acts(&mut acts, asked, "Stop agent", "Ends this subagent. What it already changed stays.");
    }
    let text = c.work.result.as_deref().or(c.work.start.as_deref()).and_then(preview);
    Body { facts: child_facts(c, folder, native), text, acts, note, stamp: c.started }
}

/// Stop… or its question. Cancel takes the place of Stop…, so that a double click never confirms.
fn stop_acts(
    acts: &mut Vec<(&'static str, Act)>,
    asked: bool,
    end: &'static str,
    note: &'static str,
) -> Option<&'static str> {
    if asked {
        acts.extend([("Cancel", Act::Cancel), (end, Act::End)]);
        return Some(note);
    }
    acts.push(("Stop…", Act::Stop));
    None
}

fn running(run: &WorkerRun) -> Option<&claude_switch_core::bridge::Job> {
    use claude_switch_core::bridge::State;
    run.state.as_deref().filter(|j| j.live() && j.state == State::Running)
}

/// The process a confirmed stop ends: the job's owner and worker.
fn process(run: &WorkerRun) -> Option<(u32, u32)> {
    running(run).and_then(|j| j.owner.zip(j.child_pid))
}

fn worker_facts(run: &WorkerRun, text: Option<&WorkerText>) -> Vec<(&'static str, String)> {
    let state = run.state.as_deref();
    let folder = state
        .map(|j| j.directory.display().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| run.input.directory.clone().filter(|s| !s.is_empty()));
    let known = [
        ("Worker", run.worker().map(str::to_owned)),
        ("Model", state.and_then(|j| j.model.clone())),
        ("Effort", crate::effort_label::worker_job(Some(&run.input), state)),
        ("Folder", folder),
    ];
    let mut out = facts(known, worker_status(run).word, run.started_ms(), run.ended_ms());
    out.extend(text.and_then(|t| t.last_tool.clone()).map(|tool| ("Last tool", tool)));
    out.push(("ID", run.job.clone()));
    out
}

pub(super) fn worker(
    run: &WorkerRun,
    text: Option<&WorkerText>,
    loaded: bool,
    native: bool,
    confirm: Option<&(Key, i64)>,
) -> Body {
    let reply = text.and_then(|t| t.reply.as_deref());
    let mut acts = vec![("Open", Act::Open)];
    if native && reply.is_some() {
        acts.push(("Full result", Act::Result));
    }
    if loaded {
        acts.push(("Show call", Act::Call));
    }
    if native && running(run).is_some_and(|j| j.takes_messages) {
        acts.push(("Message", Act::Message));
    }
    let mut note = None;
    let stamp = process(run).map_or(0, |(_, pid)| i64::from(pid));
    if native && stamp != 0 {
        let asked = confirm.is_some_and(|(key, at)| *at == stamp && matches!(key, Key::Worker(id) if *id == run.job));
        note = stop_acts(
            &mut acts,
            asked,
            "Stop job",
            "Stops the worker and the processes it started. What it already changed stays.",
        );
    }
    Body { facts: worker_facts(run, text), text: reply.and_then(preview), acts, note, stamp }
}

/// Adds the rows of an open box under its head. `width` is the list's.
pub(super) fn push(rows: &mut RailRows, p: &mut Painter, width: f32, key: &Key, body: Body) {
    let inner = (width - 2. * (BOX_INSET + X)).max(40.);
    rows.push(6., RailRow::Gap);
    for (label, value) in body.facts {
        let h = p.paragraph_height_wrapped(Face::Ui, FACT, (inner - LABEL_W).max(30.), &value, Wrap::Anywhere);
        rows.push(h.max(16.) + 3., RailRow::Fact { label, value });
    }
    for (text, muted) in [(body.text, false), (None, true)] {
        if let Some(text) = text {
            let h = p.paragraph_height_wrapped(Face::Ui, TEXT, inner, &text, Wrap::Words);
            rows.push(h + 12., RailRow::BoxText { text, muted });
        }
    }
    let mut placed = Vec::new();
    let (mut x, mut y) = (X, 5.);
    // The question's first button covers the whole of the one that asked it.
    let stop = runs::action_width(p, "Stop…");
    for (label, act) in body.acts {
        let mut w = runs::action_width(p, label);
        if act == Act::Cancel {
            w = w.max(stop);
        }
        if x > X && x + w > X + inner {
            (x, y) = (X, y + 26.);
        }
        placed.push((Rect::new(x, y, w.min(inner), 22.), label, act));
        x += w + 5.;
    }
    if !placed.is_empty() {
        rows.push(y + 25., RailRow::Acts { key: key.clone(), stamp: body.stamp, acts: placed });
    }
    if let Some(note) = body.note {
        let h = p.paragraph_height_wrapped(Face::Ui, FACT, inner, note, Wrap::Words);
        rows.push(h + 8., RailRow::BoxText { text: note.into(), muted: true });
    }
    rows.push(6., RailRow::Gap);
}

pub(super) fn paint_fact(p: &mut Painter, pal: &Palette, r: Rect, label: &str, value: &str) {
    p.text(Face::Ui, FACT, r.x + X, r.y + 8.5, label, pal.muted, LABEL_W - 6.);
    let w = (r.w - 2. * X - LABEL_W).max(30.);
    p.paragraph_wrapped(Face::Ui, FACT, r.x + X + LABEL_W, r.y + 1., w, value, pal.text, Wrap::Anywhere);
}

pub(super) fn paint_text(p: &mut Painter, pal: &Palette, r: Rect, text: &str, muted: bool) {
    let (size, ink) = if muted { (FACT, pal.muted) } else { (TEXT, pal.text) };
    p.paragraph_wrapped(Face::Ui, size, r.x + X, r.y + 4., (r.w - 2. * X).max(40.), text, ink, Wrap::Words);
}

impl SidePanel {
    /// A button of an open box was pressed. The list may have changed since it was drawn: what it
    /// names is looked up again, and a stop needs the same start of it as was confirmed.
    pub(super) fn act(&mut self, key: Key, stamp: i64, act: Act, panels: &PanelSnapshot) -> PanelEvent {
        let asked = self.confirm.take();
        if asked.is_some() || act == Act::Stop {
            self.agent_rows = None;
        }
        if !self.open.contains(&key) {
            return PanelEvent::Redraw;
        }
        match &key {
            Key::Child(id) => {
                let Some(c) = panels.children.iter().find(|c| c.id == *id) else { return PanelEvent::Redraw };
                let control = self.native && c.started == stamp && controllable(c);
                match act {
                    Act::Open => return PanelEvent::Command(Command::ViewChild(Some(id.clone()))),
                    Act::Details | Act::Result => {
                        return PanelEvent::Work(WorkAction::Agent { id: id.clone(), full: act == Act::Result });
                    }
                    Act::Call => return PanelEvent::ShowCall(key),
                    Act::Message if control => return PanelEvent::MessageChild(id.clone()),
                    Act::Stop if control => self.confirm = Some((key, stamp)),
                    Act::End if control && asked == Some((key.clone(), stamp)) => {
                        let request = PanelRequest::StopChild { id: id.clone(), started: stamp };
                        return PanelEvent::Command(Command::Panel(request));
                    }
                    _ => {}
                }
            }
            Key::Worker(job) => {
                let Some(run) = panels.workers.iter().find(|w| w.job == *job) else { return PanelEvent::Redraw };
                let dir = run.state.as_ref().map(|s| s.dir.clone());
                let process = process(run).filter(|(_, pid)| self.native && i64::from(*pid) == stamp);
                match act {
                    Act::Open => return PanelEvent::WorkerJob(job.clone(), dir),
                    Act::Result => return PanelEvent::Work(WorkAction::Result(job.clone(), dir)),
                    Act::Call => return PanelEvent::ShowCall(key),
                    Act::Message if running(run).is_some_and(|j| j.takes_messages) => {
                        return PanelEvent::Work(WorkAction::Message(job.clone(), dir));
                    }
                    Act::Stop if process.is_some() => self.confirm = Some((key, stamp)),
                    Act::End if asked == Some((key.clone(), stamp)) => {
                        if let (Some((owner, pid)), Some(dir)) = (process, dir) {
                            return PanelEvent::Work(WorkAction::Stop { job: job.clone(), dir, owner, pid });
                        }
                    }
                    _ => {}
                }
            }
            Key::Flow(_) | Key::Shell(_) => {}
        }
        PanelEvent::Redraw
    }

    pub(super) fn toggle_box(&mut self, key: Key) {
        if self.confirm.as_ref().is_some_and(|(k, _)| *k == key) {
            self.confirm = None;
        }
        if self.open.remove(&key) {
            self.reveal = None;
        } else {
            self.reveal = Some(key.clone());
            self.open.insert(key);
        }
        self.opened += 1;
        // Its rows come and go with it.
        self.agent_rows = None;
    }

    /// The open boxes, and a number that changes with them.
    pub(in crate::view::opencode) fn open_boxes(&self) -> (&BTreeSet<Key>, u64) {
        (&self.open, self.opened)
    }

    /// The boxes whose call is in the loaded conversation.
    pub(in crate::view::opencode) fn set_loaded(&mut self, loaded: BTreeSet<Key>) {
        if self.loaded != loaded {
            self.loaded = loaded;
            self.agent_rows = None;
        }
    }

    pub(in crate::view::opencode) fn set_worker_texts(&mut self, texts: std::collections::HashMap<String, WorkerText>) {
        self.worker_texts = texts;
        self.agent_rows = None;
    }
}
