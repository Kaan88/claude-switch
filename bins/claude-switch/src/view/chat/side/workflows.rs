//! Workflow runs in the Agents page and Chat's Background section: one expandable row per run,
//! as the desktop app lists them (owner, 2026-12-01). The run's agents are in its row and nowhere
//! else; the files they come from are described in `claude_switch_core::transcript` (workflow).
//!
//! A run's targets name the run (`Hit::flow`) and, for an agent, the agent (`Part::WfAgent`), never
//! a place in a list: the list moves as runs start and end (review of 2026-12-01, F51).

use claude_switch_core::transcript::{AgentRun, ItemId, WorkflowAgent, WorkflowEnd, WorkflowRun};
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::theme::Palette;

use super::paint::{Frame, Line, Lines, ROW};
use super::*;
use crate::view::agent_card::last_call;

pub(super) const RESUME_TIP: &str = "Opens Claude Code's list of runs in the terminal. Choose the run there and press p to resume it: \
     agents that finished do not run again. Needs Claude Code 2.1.345 or newer.";

/// What a run is, as the row words it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::view) enum RunState {
    Running,
    Completed,
    Failed,
    Stopped,
    /// No end is recorded and the Claude Code that started it is gone (or never reported one).
    Unknown,
}

impl RunState {
    pub(in crate::view) fn word(self) -> &'static str {
        match self {
            Self::Running => "Running",
            Self::Completed => "Completed",
            Self::Failed => "Failed",
            Self::Stopped => "Stopped",
            Self::Unknown => "Unknown",
        }
    }

    pub(in crate::view) fn why(self, run: &WorkflowRun) -> &'static str {
        match self {
            Self::Running => "No end is recorded and the Claude Code that started it is still running.",
            Self::Completed | Self::Failed | Self::Stopped => "From the notification Claude Code wrote when it ended.",
            Self::Unknown if run.end == Some(WorkflowEnd::Reported) => "Its notification came without an outcome.",
            Self::Unknown if run.stalled => {
                "No end is recorded, and nothing in its folder was written for two minutes: taken as over."
            }
            Self::Unknown => {
                "No end is recorded, and the Claude Code that started it has exited or is not the one running now."
            }
        }
    }
}

pub(in crate::view) fn run_state(model: &Model, run: &WorkflowRun) -> RunState {
    match run.end {
        Some(WorkflowEnd::Completed) => RunState::Completed,
        Some(WorkflowEnd::Failed) => RunState::Failed,
        Some(WorkflowEnd::Stopped) => RunState::Stopped,
        Some(WorkflowEnd::Reported) => RunState::Unknown,
        None if model.workflow_running(run) => RunState::Running,
        None => RunState::Unknown,
    }
}

/// An agent's mark and word in a run: a running one in a run nobody is running any more is `?`.
pub(in crate::view) fn agent_mark(state: AgentRun, run: RunState) -> (&'static str, &'static str) {
    match (state, run) {
        (AgentRun::Running | AgentRun::Waiting, RunState::Unknown) => ("?", "Unknown"),
        (AgentRun::Running, _) => ("◉", "Running"),
        (AgentRun::Waiting, _) => ("◐", "Waiting"),
        (AgentRun::Done, _) => ("✓", "Done"),
        (AgentRun::Failed, _) => ("■", "Failed"),
        (AgentRun::Stopped, _) => ("■", "Stopped"),
    }
}

/// "3 running · 7 of 12 done · 1 failed": the counts, with the zeros left out.
///
/// Agents with no end in a run nobody is running any more are counted as "unknown", as their mark says.
pub(in crate::view) fn counts_text(run: &WorkflowRun, state: RunState) -> String {
    let all = run.agents().count();
    if all == 0 {
        return "no agents yet".into();
    }
    let mut parts = Vec::new();
    let active = run.active();
    if active > 0 {
        parts.push(format!("{active} {}", open_word(state)));
    }
    let done = run.count(AgentRun::Done);
    if done > 0 {
        parts.push(format!("{done} of {all} done"));
    }
    for (state, word) in [(AgentRun::Failed, "failed"), (AgentRun::Stopped, "stopped")] {
        let n = run.count(state);
        if n > 0 {
            parts.push(format!("{n} {word}"));
        }
    }
    parts.join(" · ")
}

/// What agents with no end are called: running, unless the run has no Claude Code behind it.
fn open_word(state: RunState) -> &'static str {
    if state == RunState::Unknown { "unknown" } else { "running" }
}

/// What an agent's line says at its right: its model and effort, and a word for the states its
/// mark alone does not say.
pub(in crate::view) fn agent_note(agent: &WorkflowAgent, word: &str) -> String {
    let mut note = Vec::new();
    note.extend(agent.model.clone());
    note.extend(agent.effort.clone());
    if !matches!(agent.state, AgentRun::Running | AgentRun::Done) {
        note.push(word.to_owned());
    }
    note.join(" · ")
}

/// A phase's heading in an open run: its title from `x`, its note at the right. Claude tabs and
/// native tabs draw their runs with this and [`paint_agent`], so the two look the same.
pub(in crate::view) fn paint_phase(
    p: &mut Painter,
    pal: &Palette,
    r: Rect,
    x: f32,
    title: &str,
    note: &str,
    current: bool,
) {
    let right = r.right() - 6.0;
    let note_w = p.text_right(Face::Ui, 10.5, right, r.cy() + 1.0, note, pal.muted);
    let ink = if current { pal.accent } else { pal.muted };
    p.text(Face::Semibold, 11.5, x, r.cy() + 1.0, title, ink, (right - note_w - x - 8.0).max(0.0));
}

/// An agent's line under its phase, in `row`: its mark, its label and its note at the right.
#[allow(clippy::too_many_arguments)]
pub(in crate::view) fn paint_agent(
    p: &mut Painter,
    pal: &Palette,
    row: Rect,
    hot: bool,
    mark: &str,
    label: &str,
    note: &str,
    busy: bool,
) {
    if hot {
        p.rbox(row, 5.0, pal.hover);
    }
    let ink = if busy { pal.accent } else { pal.muted };
    p.text_center(Face::Ui, 11.5, Rect::new(row.x + 2.0, row.y, 18.0, row.h), mark, ink);
    let right = row.right() - 6.0;
    let note_w =
        if note.is_empty() { 0.0 } else { p.text_right(Face::Ui, 10.5, right, row.cy(), note, pal.muted) + 8.0 };
    let x = row.x + 24.0;
    let text = if busy || hot { pal.text } else { pal.muted };
    p.text(Face::Ui, 11.5, x, row.cy(), label, text, (right - note_w - x).max(0.0));
}

/// The width of a small button under a run or a card, and the button itself.
pub(in crate::view) fn action_width(p: &mut Painter, label: &str) -> f32 {
    p.measure(Face::Semibold, 10.5, label) + 12.0
}

pub(in crate::view) fn paint_action(p: &mut Painter, pal: &Palette, b: Rect, label: &str, hot: bool) {
    p.rbox(b, 4.0, if hot { pal.hover } else { pal.bar });
    p.text_center(Face::Semibold, 10.5, b, label, pal.text);
}

/// One phase's counts, under its heading.
pub(in crate::view) fn phase_note(phase: &claude_switch_core::transcript::WorkflowPhase, state: RunState) -> String {
    if phase.agents.is_empty() {
        return "not started".into();
    }
    let mut parts = Vec::new();
    for (n, word) in [
        (phase.active(), open_word(state)),
        (phase.count(AgentRun::Done), "done"),
        (phase.count(AgentRun::Failed), "failed"),
        (phase.count(AgentRun::Stopped), "stopped"),
    ] {
        if n > 0 {
            parts.push(format!("{n} {word}"));
        }
    }
    parts.join(" · ")
}

/// A stable number for an agent id: a target names it by this, not by where it is in the list.
pub(super) fn agent_hash(id: &str) -> u64 {
    id.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, b| (hash ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

fn run_at(model: &Model, at: ItemId) -> Option<&WorkflowRun> {
    model.workflows.iter().find(|run| run.at == at)
}

/// The agent of a workflow run by its id: its label, mark, word and whether it is at work. For the
/// subagent view's header, when it shows one of these.
pub(in crate::view) fn agent_header(model: &Model, id: &str) -> Option<(String, &'static str, &'static str, bool)> {
    model.workflows.iter().find_map(|run| {
        let agent = run.agents().find(|a| a.id == id)?;
        let (mark, word) = agent_mark(agent.state, run_state(model, run));
        let at_work =
            matches!(agent.state, AgentRun::Running | AgentRun::Waiting) && run_state(model, run) == RunState::Running;
        Some((agent.label.clone(), mark, word, at_work))
    })
}

impl Details {
    /// The runs with a row open: their agents are read for their model and last call.
    pub(super) fn expanded_runs(&self, model: &Model) -> Vec<String> {
        model.workflows.iter().filter(|run| self.workflow_open(&run.run_id)).map(|run| run.run_id.clone()).collect()
    }

    pub(super) fn workflow_action(&self, model: &Model, at: ItemId, part: Part) -> Option<Action> {
        let run = run_at(model, at)?;
        let key = Key::Workflow(run.run_id.clone());
        match part {
            Part::Expand => Some(Action::Expand(key)),
            _ if !self.expanded.contains(&key) => None,
            Part::WfAgent(hash) => {
                let agent = run.agents().find(|a| agent_hash(&a.id) == hash)?;
                (run.found
                    && agent.has_transcript
                    && !agent.id.is_empty()
                    && model.agent.as_deref() != Some(agent.id.as_str()))
                .then(|| Action::AgentTranscript(agent.id.clone()))
            }
            // The call is an item of the main transcript: an agent's view does not hold it.
            Part::Call if model.agent.is_some() => None,
            Part::Call => run.call.map(Action::Jump),
            Part::Resume => self.resumable(model, run).then_some(Action::Command("/workflows")),
            _ => None,
        }
    }

    /// Claude Code's `/workflows` can resume the run: it failed or was stopped, and the Claude Code
    /// that started it is the one in the terminal under this Chat.
    fn resumable(&self, model: &Model, run: &WorkflowRun) -> bool {
        self.panels
            && model.agent.is_none()
            && matches!(run_state(model, run), RunState::Failed | RunState::Stopped)
            && model.workflow_listed(run)
    }

    /// The tooltip of an agent's row: its state and where that was read.
    pub(super) fn workflow_tip(model: &Model, at: ItemId, hash: u64) -> Option<String> {
        let run = run_at(model, at)?;
        let agent = run.agents().find(|a| agent_hash(&a.id) == hash)?;
        let state = run_state(model, run);
        let (_, word) = agent_mark(agent.state, state);
        let why = match (agent.state, state) {
            (AgentRun::Running | AgentRun::Waiting, RunState::Unknown) => state.why(run),
            (AgentRun::Done, _) => "The journal has its result.",
            (AgentRun::Failed, _) => "The journal says it failed (it does not say why).",
            (AgentRun::Stopped, _) => "It started and never reported, and the run is over.",
            (AgentRun::Waiting, _) => {
                "Its own transcript ends with its answer while background work of its own still runs."
            }
            (AgentRun::Running, _) => "The journal has its start and no result yet.",
        };
        Some(format!("{word}. {why}"))
    }

    pub(super) fn flow_body(&self, out: &mut Lines, p: &mut Painter, f: &Frame<'_>, width: f32, run: &WorkflowRun) {
        let state = run_state(f.model, run);
        let key = Key::Workflow(run.run_id.clone());
        let at = run.at;
        let top = out.height;
        if !run.found {
            out.detail(p, width, "The run's folder is not on this machine, so its agents are not listed.".into());
        }
        for phase in &run.phases {
            if phase.title.is_empty() && phase.agents.is_empty() {
                continue;
            }
            let current = phase.active() > 0 && state == RunState::Running;
            let title = if phase.title.is_empty() { "Other".to_owned() } else { phase.title.clone() };
            out.push(22.0, Line::Phase { title, note: phase_note(phase, state), current });
            for agent in &phase.agents {
                let (mark, word) = agent_mark(agent.state, state);
                let busy = matches!(agent.state, AgentRun::Running | AgentRun::Waiting) && state != RunState::Unknown;
                let row = Line::FlowAgent {
                    hash: agent_hash(&agent.id),
                    mark,
                    label: agent.label.clone(),
                    note: agent_note(agent, word),
                    busy,
                };
                out.push(24.0, Line::Flow(at, Box::new(row)));
                if let Some(tool) = agent.last_tool.as_ref().filter(|_| busy) {
                    out.push(16.0, Line::AgentTool(last_call(tool)));
                }
            }
        }
        let mut actions = Vec::new();
        if self.resumable(f.model, run) {
            actions.push(("Resume in /workflows", Part::Resume));
        }
        if run.call.is_some() && f.model.agent.is_none() {
            actions.push(("Show call", Part::Call));
        }
        if !actions.is_empty() {
            out.push(ROW, Line::Flow(at, Box::new(Line::Actions(0, actions))));
        }
        self.reveal(out, &key, top);
    }
}
