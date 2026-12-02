//! The same agent cards in the Session view and Chat's Background section.

use std::cmp::Reverse;
use std::time::{SystemTime, UNIX_EPOCH};

use claude_switch_core::transcript::{Subagent, timestamp_ms};
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::theme::Palette;

use super::agent_status::{State, Status};
use super::model::Model;

pub(super) const HEAD: f32 = 31.0;
pub(super) const INSET: f32 = 12.0;
pub(super) const BOTTOM: f32 = 12.0;
pub(super) const GAP: f32 = 7.0;
pub(super) const DETAIL_SIZE: f32 = 14.0;

fn timestamp(raw: Option<&str>) -> Option<i64> {
    raw.and_then(timestamp_ms)
}

/// Keep the original indices for Chat's hit targets. Unknown starts come last within each group.
pub(super) fn ordered(model: &Model) -> Vec<(usize, &Subagent, Status)> {
    let mut agents: Vec<_> =
        model.agents.iter().enumerate().map(|(i, agent)| (i, agent, model.agent_status(agent))).collect();
    agents.sort_by_cached_key(|(_, a, status)| (!status.active(), Reverse(timestamp(a.started_at.as_deref()))));
    agents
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
    title: String,
    pub detail: String,
    status: Status,
    start: Option<i64>,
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
        let mut detail = info.join(" · ");
        if let Some(tool) = &agent.last_tool_summary {
            detail.push('\n');
            detail.push_str(&last_call(tool));
        }
        if status.state == State::Unknown {
            detail.push('\n');
            detail.push_str(status.why);
        }
        let title = agent.description.as_deref().unwrap_or(&agent.id).to_owned();
        Self { title, detail, status, start }
    }

    pub fn has_timer(&self) -> bool {
        self.status.active() && self.start.is_some()
    }

    pub fn detail_rect(frame: Rect) -> Rect {
        let inset = INSET.min(frame.w * 0.20);
        Rect::new(frame.x + inset, frame.y + HEAD, (frame.w - 2.0 * inset).max(1.0), frame.h - HEAD - BOTTOM)
    }

    pub fn paint_heading(&self, p: &mut Painter, pal: &Palette, frame: Rect, hot: bool, opens: bool) {
        p.frame(frame, 7.0, if hot { pal.hover } else { pal.pane }, pal.line);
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
        assert_eq!(ordered(&model).into_iter().map(|(i, _, _)| i).collect::<Vec<_>>(), [2, 5, 4, 3, 1, 0]);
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
        let order = ordered(&model);
        assert_eq!(order.iter().map(|(i, _, _)| *i).collect::<Vec<_>>(), [2, 0, 1]);
        assert_eq!(order[1].2.word, "Waiting");
        assert!(Card::new(order[1].1, order[1].2).has_timer(), "a waiting agent still counts its time");
    }
}
