//! A native chat's workflows for the Agents tab: each one in the form Claude tabs list Claude
//! Code's own workflows in (`claude_switch_core::transcript::WorkflowRun`), a phase for every step
//! of the plan, so that both kinds of tab draw the same card and the same rows.

#[cfg(test)]
use claude_switch_agent::workflows::Expected;
use claude_switch_agent::workflows::{AgentInfo, FlowInfo, FlowState, StepInfo, StepState};
use claude_switch_core::transcript::{AgentRun, ItemId, WorkflowAgent, WorkflowEnd, WorkflowPhase, WorkflowRun};

use crate::opencode_chat::panels::{FlowRun, FlowRunState};

/// `over`: no engine drives the run, so an agent that never came to an end did not get to.
fn agent(a: &AgentInfo, over: bool, mask: &dyn Fn(&str) -> String) -> WorkflowAgent {
    WorkflowAgent {
        id: a.child.clone().unwrap_or_default(),
        label: mask(&a.label),
        model: (!a.model.is_empty()).then(|| claude_switch_core::config::shown_model(&a.model).into_owned()),
        effort: None,
        state: match a.state {
            StepState::Waiting | StepState::Running if over => AgentRun::Stopped,
            // Before it has a place among the tab's subagents.
            StepState::Waiting => AgentRun::Waiting,
            StepState::Running => AgentRun::Running,
            StepState::Done | StepState::Skipped => AgentRun::Done,
            StepState::Failed => AgentRun::Failed,
            StepState::Stopped => AgentRun::Stopped,
        },
        last_tool: None,
        has_transcript: a.child.is_some(),
    }
}

/// A step as a phase: its id and kind as the title, and in `detail` where it stands, which the
/// row of a step without agents shows in place of their counts.
fn phase(step: &StepInfo, over: bool, mask: &dyn Fn(&str) -> String) -> WorkflowPhase {
    let inside = if step.depth > 0 { "↳ " } else { "" };
    let mut detail = step.state.word().to_owned();
    if let Some(first) = step.detail.lines().next().filter(|l| !l.trim().is_empty()) {
        detail.push_str(" · ");
        detail.push_str(&mask(first));
    }
    // The agents of an earlier round or run after those it has now, marked as such: they are the
    // run's, so its card lists them and they get no card of their own.
    let earlier = step.earlier.iter().map(|a| {
        let mut row = agent(a, true, mask);
        row.label.push_str(" · earlier");
        row
    });
    WorkflowPhase {
        title: format!("{inside}{} · {}", step.id, step.kind),
        detail: Some(detail),
        agents: step.agents.iter().map(|a| agent(a, over, mask)).chain(earlier).collect(),
    }
}

/// The session's workflows as the panel lists them, oldest first. `mask` hides what the session
/// keeps out of its files (keys the model met).
pub(super) fn rows(list: &[FlowInfo], mask: &dyn Fn(&str) -> String) -> Vec<FlowRun> {
    list.iter()
        .enumerate()
        .map(|(index, flow)| {
            let (state, end) = match flow.state {
                FlowState::Running => (FlowRunState::Running, None),
                FlowState::Paused => (FlowRunState::Paused, None),
                FlowState::Done => (FlowRunState::Done, Some(WorkflowEnd::Completed)),
                FlowState::Failed => (FlowRunState::Failed, Some(WorkflowEnd::Failed)),
                FlowState::Stopped => (FlowRunState::Stopped, Some(WorkflowEnd::Stopped)),
                FlowState::Limit => (FlowRunState::Limit, Some(WorkflowEnd::Stopped)),
                FlowState::Interrupted => (FlowRunState::Interrupted, Some(WorkflowEnd::Stopped)),
            };
            FlowRun {
                run: WorkflowRun {
                    // Nothing here is an item of a transcript: the id names the run.
                    at: ItemId { offset: 0, block: index },
                    call: None,
                    task_id: flow.id.clone(),
                    run_id: flow.id.clone(),
                    name: mask(&flow.name),
                    description: String::new(),
                    start_ms: Some(flow.started_ms),
                    end_ms: flow.ended_ms,
                    end,
                    resumed: false,
                    found: true,
                    stalled: false,
                    phases: flow.phases.iter().flatten().map(|step| phase(step, end.is_some(), mask)).collect(),
                },
                state,
                note: mask(&flow.note),
                spent: flow.spent,
                limit: flow.limit_tokens,
                cached: flow.usage.cache_read.unwrap_or(0),
                agents: (flow.counted_agents, flow.limit_agents),
                expected: flow.expected.map(|e| (e.agents, e.most_agents, e.tokens)),
                too_large: flow.too_large,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use claude_switch_agent::Usage;

    fn step(id: &str, kind: &'static str, state: StepState, detail: &str, agents: Vec<AgentInfo>) -> StepInfo {
        StepInfo { id: id.into(), kind, state, depth: 0, detail: detail.into(), agents, earlier: Vec::new() }
    }

    fn worker(label: &str, state: StepState, child: Option<&str>) -> AgentInfo {
        AgentInfo {
            child: child.map(str::to_owned),
            label: label.into(),
            model: "haiku".into(),
            state,
            usage: Usage::default(),
            kept: false,
        }
    }

    #[test]
    fn a_workflow_becomes_a_run_with_a_phase_for_each_step() {
        let flow = FlowInfo {
            id: "flow_1".into(),
            name: "review sk-secret".into(),
            call: "call".into(),
            state: FlowState::Limit,
            note: "It reached its limit of 3000 tokens.".into(),
            started_ms: 10,
            ended_ms: Some(90),
            usage: Usage { input: 5_000, output: 400, cache_read: Some(2_000), ..Usage::default() },
            spent: 3_400,
            limit_tokens: 3_000,
            agents: 2,
            counted_agents: 2,
            limit_agents: 6,
            expected: Some(Expected { agents: 3, most_agents: 6, tokens: 4_200 }),
            too_large: false,
            phases: vec![
                vec![step("files", "glob", StepState::Done, "2 items, 10 characters", Vec::new())],
                vec![step(
                    "review",
                    "agents",
                    StepState::Stopped,
                    "",
                    vec![
                        worker("a.rs", StepState::Done, Some("child-a")),
                        worker("b.rs", StepState::Stopped, Some("child-b")),
                        worker("c.rs", StepState::Waiting, None),
                    ],
                )],
            ],
        };
        let rows = rows(&[flow], &|text| text.replace("sk-secret", "[key]"));
        let row = &rows[0];
        assert_eq!(
            (row.state, row.spent, row.limit, row.cached, row.agents),
            (FlowRunState::Limit, 3_400, 3_000, 2_000, (2, 6))
        );
        assert_eq!((row.expected, row.too_large), (Some((3, 6, 4_200)), false));
        assert_eq!((row.run.run_id.as_str(), row.run.name.as_str()), ("flow_1", "review [key]"));
        assert_eq!((row.run.start_ms, row.run.end_ms, row.run.end), (Some(10), Some(90), Some(WorkflowEnd::Stopped)));
        let phases: Vec<_> = row.run.phases.iter().map(|p| (p.title.as_str(), p.detail.as_deref())).collect();
        assert_eq!(
            phases,
            [("files · glob", Some("done · 2 items, 10 characters")), ("review · agents", Some("stopped"))]
        );
        let agents: Vec<_> = row.run.agents().map(|a| (a.label.as_str(), a.state, a.has_transcript)).collect();
        assert_eq!(
            agents,
            [
                ("a.rs", AgentRun::Done, true),
                ("b.rs", AgentRun::Stopped, true),
                // The run ended before it started.
                ("c.rs", AgentRun::Stopped, false)
            ]
        );
        assert_eq!(row.run.agents().next().unwrap().id, "child-a");
    }

    #[test]
    fn a_workflows_earlier_agents_stay_in_their_steps_phase() {
        let now = vec![worker("a.rs", StepState::Running, Some("new"))];
        let mut fix = step("fix", "agents", StepState::Running, "round 1", now);
        fix.earlier =
            vec![worker("a.rs", StepState::Done, Some("old")), worker("b.rs", StepState::Failed, Some("bad"))];
        let flow = FlowInfo {
            id: "flow_2".into(),
            name: "fix".into(),
            call: "call".into(),
            state: FlowState::Running,
            note: String::new(),
            started_ms: 10,
            ended_ms: None,
            usage: Usage::default(),
            spent: 0,
            limit_tokens: 3_000,
            agents: 3,
            counted_agents: 3,
            limit_agents: 6,
            expected: None,
            too_large: false,
            phases: vec![vec![fix]],
        };
        let rows = rows(&[flow], &|text| text.to_owned());
        // Each has its session, so the Agents tab lists it here and not as a card of its own.
        let agents: Vec<_> =
            rows[0].run.agents().map(|a| (a.id.as_str(), a.label.as_str(), a.state, a.has_transcript)).collect();
        assert_eq!(
            agents,
            [
                ("new", "a.rs", AgentRun::Running, true),
                ("old", "a.rs · earlier", AgentRun::Done, true),
                ("bad", "b.rs · earlier", AgentRun::Failed, true)
            ]
        );
    }
}
