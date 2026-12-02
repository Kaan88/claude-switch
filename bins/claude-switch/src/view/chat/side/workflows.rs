//! Workflow runs in the Agents page and Chat's Background section: one expandable row per run,
//! as the desktop app lists them (owner, 2026-12-01). The run's agents are in its row and nowhere
//! else; the files they come from are described in `claude_switch_core::transcript` (workflow).
//!
//! A run's targets name the run (`Hit::flow`) and, for an agent, the agent (`Part::WfAgent`), never
//! a place in a list: the list moves as runs start and end (review of 2026-12-01, F51).

use std::time::{SystemTime, UNIX_EPOCH};

use claude_switch_core::transcript::{AgentRun, ItemId, WorkflowEnd, WorkflowRun};
use mdshared_ui::gfx::Painter;

use super::paint::{Frame, Line, Lines, ROW};
use super::*;
use crate::view::agent_card::last_call;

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

    fn why(self, run: &WorkflowRun) -> &'static str {
        match self {
            Self::Running => "No end is recorded and the Claude Code that started it is still running.",
            Self::Completed | Self::Failed | Self::Stopped => "From the notification Claude Code wrote when it ended.",
            Self::Unknown if run.end == Some(WorkflowEnd::Reported) => "Its notification came without an outcome.",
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

fn now_ms() -> Option<i64> {
    SystemTime::now().duration_since(UNIX_EPOCH).ok().and_then(|n| i64::try_from(n.as_millis()).ok())
}

/// How long it ran (still running: until now). `None` without a known start.
fn elapsed(run: &WorkflowRun, state: RunState, now: Option<i64>) -> Option<String> {
    let end = match state {
        RunState::Running => now,
        _ => run.end_ms,
    };
    let ms = run.start_ms.zip(end).and_then(|(a, b)| b.checked_sub(a)).filter(|&v| v >= 0)?;
    Some(mdshared_app::fmt::duration((ms / 1000) as u64))
}

/// "3 running · 7 of 12 done · 1 failed": the counts, with the zeros left out.
///
/// Agents with no end in a run nobody is running any more are counted as "unknown", as their mark says.
pub(super) fn counts_text(run: &WorkflowRun, state: RunState) -> String {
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

/// One phase's counts, under its heading.
pub(super) fn phase_note(phase: &claude_switch_core::transcript::WorkflowPhase, state: RunState) -> String {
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
        model
            .workflows
            .iter()
            .filter(|run| self.expanded.contains(&Key::Workflow(run.run_id.clone())))
            .map(|run| run.run_id.clone())
            .collect()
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
            _ => None,
        }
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

    /// The runs that are `running`, or the others, in the model's order. Chat's panel and the
    /// Agents page show the same rows, among the agents' cards and without a heading of their own.
    pub(super) fn workflow_lines(&self, out: &mut Lines, p: &mut Painter, f: &Frame<'_>, width: f32, running: bool) {
        let now = now_ms();
        for run in &f.model.workflows {
            let state = run_state(f.model, run);
            if (state == RunState::Running) != running {
                continue;
            }
            let key = Key::Workflow(run.run_id.clone());
            let expanded = self.expanded.contains(&key);
            let at = run.at;
            let active = state == RunState::Running;
            let name = if run.name.is_empty() { "Workflow".to_owned() } else { run.name.clone() };
            // The whole row expands: a run has nothing of its own to open.
            let head = Line::Header { label: name, index: 0, expanded, active, split: false, opens: false };
            out.push(ROW, Line::Flow(at, Box::new(head)));
            if !run.description.is_empty() {
                let description = Line::ShellMeta(run.description.split_whitespace().collect::<Vec<_>>().join(" "));
                out.push(17.0, description);
            }
            let mut meta = vec![state.word().to_owned()];
            meta.extend(elapsed(run, state, now));
            meta.push(counts_text(run, state));
            if run.resumed {
                meta.push("resumed".into());
            }
            out.push(17.0, Line::ShellMeta(meta.join(" · ")));
            if !expanded {
                continue;
            }
            let top = out.height - 17.0;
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
                    let busy =
                        matches!(agent.state, AgentRun::Running | AgentRun::Waiting) && state != RunState::Unknown;
                    // The model, and a word for the states the mark alone does not say.
                    let mut note = Vec::new();
                    note.extend(agent.model.clone());
                    note.extend(agent.effort.clone());
                    if !matches!(agent.state, AgentRun::Running | AgentRun::Done) {
                        note.push(word.to_owned());
                    }
                    let row = Line::FlowAgent {
                        hash: agent_hash(&agent.id),
                        mark,
                        label: agent.label.clone(),
                        note: note.join(" · "),
                        busy,
                    };
                    out.push(24.0, Line::Flow(at, Box::new(row)));
                    if let Some(tool) = agent.last_tool.as_ref().filter(|_| busy) {
                        out.push(16.0, Line::AgentTool(last_call(tool)));
                    }
                }
            }
            let actions = if run.call.is_some() && f.model.agent.is_none() {
                vec![("Show call", Part::Call)]
            } else {
                Vec::new()
            };
            if !actions.is_empty() {
                out.push(ROW, Line::Flow(at, Box::new(Line::Actions(0, actions))));
            }
            self.reveal(out, &key, top);
        }
    }
}
