//! The same agent cards in the Session view and Chat's Background section.

use std::cmp::Reverse;
use std::time::{SystemTime, UNIX_EPOCH};

use claude_switch_core::transcript::{ItemId, McpStatus, McpTask, Subagent, WorkflowRun, timestamp_ms};
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::theme::Palette;

use super::agent_status::{State, Status};
use super::chat::side::workflows::{RunState, counts_text, run_state};
use super::model::Model;

pub(super) const MCP_TASK: &str = "MCP task";
pub(super) const HEAD: f32 = 31.0;
pub(super) const INSET: f32 = 12.0;
/// How far from the card's left edge a click still expands it: the arrow is 12 px wide to paint, too
/// small to hit.
pub(super) const ARROW_HIT: f32 = 28.0;
pub(super) const BOTTOM: f32 = 12.0;
pub(super) const GAP: f32 = 7.0;
pub(super) const DETAIL_SIZE: f32 = 14.0;
/// The lines an agent card's details always take, whatever they say: its facts (type, model,
/// calls, time) two, its last call two. A card no longer grows and shrinks as its last call
/// changes, moving the cards below (owner, 2026-12-09), and a finished card is as tall as a
/// running one. A line with nothing to say stays blank.
pub(super) const FACT_LINES: usize = 2;
pub(super) const CALL_LINES: usize = 2;
pub(super) const AGENT_LINES: usize = FACT_LINES + CALL_LINES;

fn timestamp(raw: Option<&str>) -> Option<i64> {
    raw.and_then(timestamp_ms)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Entry {
    Agent(usize),
    Mcp(usize),
    /// The index is for drawing within this revision; only `at` goes into hit targets.
    Flow {
        at: ItemId,
        index: usize,
    },
}

pub(super) fn entries(model: &Model) -> Vec<(Entry, Card)> {
    let mut cards = Vec::new();
    for (i, agent) in model.agents.iter().enumerate() {
        cards.push((Entry::Agent(i), Card::new(agent, model.agent_status(agent))));
    }
    for (index, run) in model.workflows.iter().enumerate() {
        cards.push((Entry::Flow { at: run.at, index }, Card::flow(run, run_state(model, run))));
    }
    for (i, task) in model.mcp_tasks.iter().enumerate() {
        cards.push((Entry::Mcp(i), Card::mcp(task, model.mcp_running(task))));
    }
    cards.sort_by_cached_key(|(_, card)| (!card.active(), Reverse(card.start)));
    cards
}

fn ended_duration(detail: &mut String, start: Option<i64>, end: Option<i64>) {
    if let Some(ms) = start.zip(end).and_then(|(a, b)| b.checked_sub(a)).filter(|&ms| ms >= 0) {
        detail.push_str(" · ");
        detail.push_str(&mdshared_app::fmt::duration(ms as u64 / 1000));
    }
}

/// What an open box says, one fact a line: `known`, then the state and the times. What is not
/// known is left out.
pub(super) fn facts(
    known: impl IntoIterator<Item = (&'static str, Option<String>)>,
    status: &str,
    start: Option<i64>,
    end: Option<i64>,
) -> Vec<(&'static str, String)> {
    let mut out: Vec<_> = known.into_iter().filter_map(|(label, value)| Some((label, value?))).collect();
    out.push(("Status", status.to_owned()));
    for (label, time) in [("Started", start), ("Ended", end)] {
        out.extend(time.map(|ms| (label, crate::local_clock::date_time(ms.div_euclid(1000)))));
    }
    if let Some(ms) = start.zip(end).and_then(|(a, b)| b.checked_sub(a)).filter(|&ms| ms >= 0) {
        out.push(("Duration", mdshared_app::fmt::duration(ms as u64 / 1000)));
    }
    out
}

pub(super) fn mcp_status(task: &McpTask, running: bool) -> Status {
    let ended = "From the task outcome recorded in the transcript.";
    let (state, word, why) = match task.status {
        McpStatus::Running if running => (State::Running, "Running", "The task started and no end is recorded."),
        McpStatus::Running => (State::Unknown, "Unknown", "Not reported"),
        McpStatus::Reported => (State::Unknown, "Unknown", "Its notification came without an outcome."),
        McpStatus::Completed => (State::Finished, "Completed", ended),
        McpStatus::Failed => (State::Stopped, "Failed", ended),
        McpStatus::Stopped => (State::Stopped, "Stopped", ended),
    };
    Status { state, word, why }
}

/// The most of an agent's last call a card shows: a whole shell script or heredoc filled the card
/// (owner, 2026-12-01). The agent's transcript, which the card opens, has the call in full.
const LAST_CALL: usize = 140;

/// An agent's last call as its card shows it: the first line, cut at `LAST_CALL` characters, with
/// an ellipsis when anything was left out.
pub(super) fn last_call(tool: &str) -> String {
    let tool = tool.trim();
    let first = tool.lines().next().unwrap_or_default().trim_end();
    let mut shown: String = first.chars().take(LAST_CALL).collect();
    if shown.len() < tool.len() {
        shown = shown.trim_end().to_owned();
        shown.push_str(" …");
    }
    shown
}

pub(super) struct Card {
    kind: Kind,
    title: String,
    pub detail: String,
    /// An agent card's details by part, each with the most lines it may take
    /// (together [`AGENT_LINES`]); `None` for the other cards, whose details take what they need.
    pub parts: Option<Vec<(String, usize)>>,
    status: Status,
    start: Option<i64>,
}

#[derive(PartialEq)]
enum Kind {
    Agent,
    Mcp,
    Flow,
}

impl Card {
    /// Whether the agent is at work or waits (the cards that are listed first).
    pub fn active(&self) -> bool {
        self.status.active()
    }

    pub fn new(agent: &Subagent, status: Status) -> Self {
        let start = timestamp(agent.started_at.as_deref());
        let mut info: Vec<String> = [agent.agent_type.as_deref(), agent.model.as_deref(), agent.effort.as_deref()]
            .into_iter()
            .flatten()
            .map(str::to_owned)
            .collect();
        if let Some(depth) = agent.spawn_depth {
            info.push(format!("depth {depth}"));
        }
        info.push(format!("{} tool call{}", agent.tool_calls, if agent.tool_calls == 1 { "" } else { "s" }));
        if !status.active()
            && let (Some(start), Some(last)) = (start, timestamp(agent.last_activity_at.as_deref()))
            && last >= start
        {
            info.push(mdshared_app::fmt::duration((last - start) as u64 / 1000));
        }
        let facts = info.join(" · ");
        let call = agent.last_tool_summary.as_deref().map(last_call);
        let why = (status.state == State::Unknown).then_some(status.why);
        let detail = [Some(facts.as_str()), call.as_deref(), why].into_iter().flatten().collect::<Vec<_>>().join("\n");
        // An unknown agent's reason takes the last call's second line.
        let call_lines = if why.is_some() && call.is_some() { CALL_LINES - 1 } else { CALL_LINES };
        let why_lines = CALL_LINES - if call.is_some() { call_lines } else { 0 };
        let mut parts = vec![(facts, FACT_LINES)];
        parts.extend(call.map(|call| (call, call_lines)));
        parts.extend(why.map(|why| (why.to_owned(), why_lines)));
        let title = agent.description.as_deref().unwrap_or(&agent.id).to_owned();
        Self { kind: Kind::Agent, title, detail, parts: Some(parts), status, start }
    }

    pub fn mcp(task: &McpTask, running: bool) -> Self {
        let mut fields = Vec::new();
        // A call that names no effort runs at its worker's default, shown by name.
        let effort = task.worker_call.as_deref().and_then(|c| crate::effort_label::worker_job(Some(c), None));
        if let Some(call) = &task.worker_call {
            fields.extend([call.worker.as_deref(), effort.as_deref(), call.label.as_deref()].into_iter().flatten());
        }
        fields.extend([MCP_TASK, &task.id]);
        let mut detail = fields.join(" · ");
        if !running {
            ended_duration(&mut detail, task.start_ms, task.end_ms);
        }
        if task.worker_call.is_none()
            && let Some(line) = task.summary.as_deref().and_then(|s| s.trim().lines().next())
        {
            detail.push('\n');
            detail.push_str(line);
        }
        Self {
            kind: Kind::Mcp,
            title: task.name.clone(),
            detail,
            parts: None,
            status: mcp_status(task, running),
            start: task.start_ms,
        }
    }

    fn flow(run: &WorkflowRun, state: RunState) -> Self {
        let mut detail = format!("Workflow · {}", counts_text(run, state));
        if run.resumed {
            detail.push_str(" · resumed");
        }
        if state != RunState::Running {
            ended_duration(&mut detail, run.start_ms, run.end_ms);
        }
        if !run.description.is_empty() {
            detail.push('\n');
            detail.push_str(&run.description.split_whitespace().collect::<Vec<_>>().join(" "));
        }
        let status = Status {
            state: match state {
                RunState::Running => State::Running,
                RunState::Completed => State::Finished,
                RunState::Failed | RunState::Stopped => State::Stopped,
                RunState::Unknown => State::Unknown,
            },
            word: state.word(),
            why: state.why(run),
        };
        let title = if run.name.is_empty() { "Workflow".into() } else { run.name.clone() };
        Self { kind: Kind::Flow, title, detail, parts: None, status, start: run.start_ms }
    }

    /// A native chat's workflow: the card of [`Self::flow`], with the engine's own word and reason
    /// for where the run stands (it also knows paused, at its limit and interrupted).
    pub(super) fn native_flow(run: &WorkflowRun, state: RunState, status: Status) -> Self {
        Self { status, ..Self::flow(run, state) }
    }

    /// Server-backed cards use an epoch timestamp directly.
    pub(super) fn from_session(
        title: String,
        mut detail: String,
        status: Status,
        start: Option<i64>,
        end: Option<i64>,
    ) -> Self {
        if !status.active() {
            ended_duration(&mut detail, start, end);
        }
        Self { kind: Kind::Agent, title, detail, parts: None, status, start }
    }

    /// A card with the arrow of one that opens in place.
    pub(super) fn expandable(self) -> Self {
        Self { kind: Kind::Mcp, ..self }
    }

    pub fn has_timer(&self) -> bool {
        self.active() && self.start.is_some()
    }

    pub fn detail_rect(frame: Rect) -> Rect {
        let inset = INSET.min(frame.w * 0.20);
        Rect::new(frame.x + inset, frame.y + HEAD, (frame.w - 2.0 * inset).max(1.0), frame.h - HEAD - BOTTOM)
    }

    pub fn paint_heading(&self, p: &mut Painter, pal: &Palette, frame: Rect, hot: bool, opens: bool, expanded: bool) {
        p.frame(frame, 7.0, if hot { pal.hover } else { pal.pane }, pal.line);
        self.paint_title(p, pal, frame, opens, expanded);
    }

    /// The heading's line without the card's frame: an open box frames its body too.
    pub(super) fn paint_title(&self, p: &mut Painter, pal: &Palette, frame: Rect, opens: bool, expanded: bool) {
        let mut label = format!("{}  {}", self.status.mark(), self.status.word);
        if let Some(start) = self.start.filter(|_| self.status.active())
            && let Ok(since_epoch) = SystemTime::now().duration_since(UNIX_EPOCH)
            && let Some(elapsed) = (since_epoch.as_millis() as i64).checked_sub(start).filter(|&ms| ms >= 0)
        {
            label.push_str(&format!(" · {}", mdshared_app::fmt::duration(elapsed as u64 / 1000)));
        }
        let detail = Self::detail_rect(frame);
        let sw = (p.measure(Face::Ui, 11.5, &label) + 10.0).min(detail.w * 0.6);
        let title = if opens { format!("{}  ›", self.title) } else { self.title.clone() };
        let ink = match self.status.state {
            State::Running | State::Waiting => pal.accent,
            State::Finished | State::Stopped => pal.muted,
            State::Unknown => pal.text,
        };
        let y = frame.y + HEAD / 2.0;
        if self.kind != Kind::Agent {
            p.text_center(
                Face::Semibold,
                12.0,
                Rect::new(frame.x, frame.y, INSET, HEAD),
                if expanded { "▾" } else { "▸" },
                ink,
            );
        }
        p.text(Face::Semibold, 13.0, detail.x, y, &title, ink, detail.w - sw);
        p.text(Face::Ui, 11.5, detail.right() - sw, y, &label, pal.muted, sw);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::agent_status::Listed;
    use crate::view::model::Source;
    use claude_switch_core::transcript::{AgentEnd, EndSource};

    #[test]
    fn a_long_last_call_is_cut_to_its_first_line_with_an_ellipsis() {
        assert_eq!(last_call("Read src/lib.rs"), "Read src/lib.rs");
        assert_eq!(last_call("cd x && python - <<'EOF'\nprint(1)\nEOF"), "cd x && python - <<'EOF' …");
        let long = "a".repeat(400);
        assert_eq!(last_call(&long), format!("{} …", "a".repeat(LAST_CALL)));
    }

    #[test]
    fn running_first_then_newest_start_in_each_group_with_missing_dates_last() {
        let mut model = Model::new(Source::File("fixture.jsonl".into()), ".".into(), || {});
        let agent = |id: &str, started: Option<&str>, recently_written| Subagent {
            id: id.into(),
            started_at: started.map(str::to_owned),
            recently_written,
            ..Subagent::default()
        };
        model.agents = vec![
            agent("missing", None, false),
            agent("older", Some("2026-11-30T00:00:00.001Z"), false),
            agent("newer-running", Some("2026-11-29T23:00:00.020-01:00"), true),
            agent("newer", Some("2026-11-30T00:00:00.002Z"), false),
            agent("running-no-date", None, true),
            agent("older-running", Some("2026-11-30T00:00:00.010Z"), false),
        ];
        model.set_listed([("older-running".into(), Listed::Running)].into());
        let cards = entries(&model);
        assert!(!cards.iter().find(|(entry, _)| *entry == Entry::Agent(4)).unwrap().1.has_timer());
        assert_eq!(cards.into_iter().map(|(e, _)| e).collect::<Vec<_>>(), [2, 5, 4, 3, 1, 0].map(Entry::Agent));
    }

    #[test]
    fn a_waiting_agent_is_sorted_with_the_running_not_under_the_finished() {
        let mut model = Model::new(Source::File("fixture.jsonl".into()), ".".into(), || {});
        let agent = |id: &str, started: &str, waiting| Subagent {
            id: id.into(),
            started_at: Some(started.into()),
            waiting,
            recently_written: waiting,
            ..Subagent::default()
        };
        model.agents = vec![
            agent("old-waiting", "2026-11-30T00:00:00.001Z", true),
            agent("newer-done", "2026-11-30T00:00:00.009Z", false),
            agent("running", "2026-11-30T00:00:00.005Z", false),
        ];
        model.agents[1].end = Some((AgentEnd::Finished, EndSource::Notification));
        model.set_listed([("running".into(), Listed::Running)].into());
        let order = entries(&model);
        assert_eq!(order.iter().map(|(e, _)| *e).collect::<Vec<_>>(), [2, 0, 1].map(Entry::Agent));
        assert_eq!(order[1].1.status.word, "Waiting");
        assert!(order[1].1.has_timer(), "a waiting agent still counts its time");
    }

    #[test]
    fn an_agent_card_shows_the_effort_its_records_gave() {
        let mut model = Model::new(Source::File("fixture.jsonl".into()), ".".into(), || {});
        let mut info = Subagent { id: "a1".into(), ..Subagent::default() };
        info.model = Some("opus-5-5".into());
        info.effort = Some("xhigh".into());
        model.agents = vec![info, Subagent { id: "a2".into(), ..Subagent::default() }];
        let cards = entries(&model);
        let detail = |id: usize| cards.iter().find(|(e, _)| *e == Entry::Agent(id)).unwrap().1.detail.clone();
        assert!(detail(0).starts_with("opus-5-5 · xhigh · "), "{}", detail(0));
        assert!(!detail(1).contains("xhigh"));
    }
}
