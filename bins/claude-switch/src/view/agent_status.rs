//! What Chat says about a subagent: running, waiting on its own background work, finished, or
//! stopped (interrupted, failed), and `?` only when nothing tells. The same everywhere agents
//! show (Details › Background, the subagent view's header, the Agents page).
//!
//! The files tell how an agent ended (`transcript::AgentEnd`: a notification, its call's result,
//! its sidecar, its own transcript's end). While the session runs in a tab, the terminal's list
//! under the input can say it is still running: a row
//! whose status starts with how long it has run is running, "stopped …" stopped. That list shows
//! background agents only. A pending tool call or an unanswered model call, made since the tab's
//! Claude Code started, also shows an agent is running while that process runs (a model call only
//! one made since it attached to the session, `Model::request_floor`);
//! if neither tells, recent transcript writes suggest it. An exited parent rules out running.

use claude_switch_core::transcript::{AgentEnd, EndSource, Subagent, WaitSource};
use mdshared_ui::gfx::Rgb;

/// Claude Code's colours for subagents, as its own theme draws them (2.1.332's bundle).
const COLOURS: [(&str, Rgb); 8] = [
    ("red", [220, 38, 38]),
    ("blue", [106, 155, 204]),
    ("green", [22, 163, 74]),
    ("yellow", [202, 138, 4]),
    ("purple", [130, 125, 189]),
    ("orange", [217, 119, 87]),
    ("pink", [196, 102, 134]),
    ("cyan", [8, 145, 178]),
];

/// The agent's colour: the one Claude Code gave it, or one of its colours picked by its type, so
/// an agent keeps its colour.
pub fn colour(agent: &Subagent) -> Rgb {
    if let Some((_, rgb)) = agent.color.as_deref().and_then(|c| COLOURS.iter().find(|(name, _)| *name == c)) {
        return *rgb;
    }
    let key = agent.agent_type.as_deref().unwrap_or(&agent.id);
    let sum = key.bytes().fold(0usize, |sum, b| sum.wrapping_mul(31).wrapping_add(b.into()));
    COLOURS[sum % COLOURS.len()].1
}

/// An agent's row in the terminal's agent list, as last read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Listed {
    Running,
    Stopped,
    /// The list showed it stopped, its row was cleared since, and it wrote nothing newer
    /// (`Model::listed_state`; never read from the screen).
    StoppedEarlier,
}

/// The process behind a tab attached to this session, not a guess from its transcript.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Parent {
    #[default]
    Unverified,
    /// Running since this time (Unix ms): the process's start.
    Running(i64),
    Exited,
}

/// The plain states, and `Unknown`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Running,
    /// It stopped with background work of its own still running and may resume (Claude Code's
    /// "is waiting on its own background work"). Sorted and grouped with the running agents, and
    /// it can be messaged like one (owner, 2026-12-01).
    Waiting,
    Finished,
    /// Stopped, interrupted or failed: it ended without its report.
    Stopped,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    pub state: State,
    /// The word shown with the mark: "Running", "Finished", "Stopped", "Interrupted", "Failed",
    /// "Waiting", "Unknown".
    pub word: &'static str,
    /// Where the state was read, or for `Unknown` why nothing tells; for a tooltip.
    pub why: &'static str,
}

pub const WAITING_WHY: &str = "Its notification says it is waiting on its own background work.";
const WAITING_OWN_WHY: &str =
    "Its own transcript started background work that has not reported, after its final answer.";
const WAITING_EXITED_WHY: &str = "Claude Code exited while it waited on its own background work.";
const WAITING_STALE_WHY: &str = "It was waiting on its own background work when last recorded; no running Claude Code is \
     known for this session.";

pub const UNKNOWN_WHY: &str = "No end is recorded, the transcript has no recent writes, and the terminal's \
     agent list does not show it. It may still run or have been cut off.";

/// What says it waits, for the tooltip.
fn waiting_why(agent: &Subagent) -> &'static str {
    match agent.wait_source {
        Some(WaitSource::OwnFile) => WAITING_OWN_WHY,
        _ => WAITING_WHY,
    }
}

impl Status {
    #[cfg(test)]
    pub(super) fn of(agent: &Subagent, listed: Option<Listed>, parent: Parent) -> Self {
        Self::with_floor(agent, listed, parent, i64::MIN)
    }

    /// `of`, counting only a model call sent at or after `floor` (`Model::request_floor`).
    pub(super) fn with_floor(agent: &Subagent, listed: Option<Listed>, parent: Parent, floor: i64) -> Self {
        let listed = listed.filter(|&state| parent != Parent::Exited || state != Listed::Running);
        let mut recorded = Self::recorded(agent, listed);
        if agent.waiting && recorded.state == State::Running && listed == Some(Listed::Running) {
            // Shown as waiting over the list's Running; the gates read `recorded`, which keeps
            // Running here (a message goes through that list, and the goal holds for it).
            recorded = Self { state: State::Waiting, word: "Waiting", why: waiting_why(agent) };
        }
        // Nothing will report any more when the process that held the work is gone: the tab's
        // Claude Code exited, or the session was resumed in a new process after the agent's last
        // record (the old process held its shells and monitors).
        let resumed_since = |start: i64| {
            agent
                .last_activity_at
                .as_deref()
                .and_then(claude_switch_core::transcript::timestamp_ms)
                .is_some_and(|at| at < start)
        };
        if recorded.state == State::Waiting
            && (parent == Parent::Exited || matches!(parent, Parent::Running(start) if resumed_since(start)))
        {
            return Self { state: State::Unknown, word: "Unknown", why: WAITING_EXITED_WHY };
        }
        // With no tab and no list to confirm it, a notice alone does not show the work still runs
        // (a session opened from history, or run outside Switch): it needs fresh writes, as every
        // other active state without a known process does.
        if recorded.state == State::Waiting
            && listed.is_none()
            && parent == Parent::Unverified
            && !agent.recently_written
        {
            return Self { state: State::Unknown, word: "Unknown", why: WAITING_STALE_WHY };
        }
        if recorded.state != State::Unknown {
            return recorded;
        }
        if parent == Parent::Exited {
            return Self { why: "Claude Code exited without recording how the agent ended.", ..recorded };
        }
        let since = |at: Option<i64>| matches!(parent, Parent::Running(start) if at.is_some_and(|at| at >= start));
        let why = if since(agent.pending_call_ms) {
            "Its transcript shows a tool call without a result, and the tab's Claude Code process is still running."
        } else if since(agent.request_ms.filter(|&at| at >= floor)) {
            // The model may think for minutes before the answer's first write (Opus at high effort).
            "Its transcript shows a model call with no answer yet, and the tab's Claude Code process is still running."
        } else if agent.recently_written {
            "Its transcript was written in the past two minutes, and no end is recorded."
        } else {
            return recorded;
        };
        Self { state: State::Running, word: "Running", why }
    }

    /// Explicit evidence only, for decisions that should not depend on a file's freshness.
    pub fn recorded(agent: &Subagent, listed: Option<Listed>) -> Self {
        let status = |state, word, why| Status { state, word, why };
        match (listed, agent.end) {
            (Some(Listed::Stopped), _) => {
                status(State::Stopped, "Stopped", "The terminal's agent list shows it stopped.")
            }
            (Some(Listed::StoppedEarlier), _) => status(
                State::Stopped,
                "Stopped",
                "The terminal's agent list showed it stopped, and it has written nothing since.",
            ),
            (Some(Listed::Running), _) => {
                status(State::Running, "Running", "The terminal's agent list shows it running.")
            }
            // Unlisted only: the gates see a listed waiting agent as running, as before.
            (None, _) if agent.waiting => status(State::Waiting, "Waiting", waiting_why(agent)),
            (None, Some((end, source))) => {
                let (state, word) = match end {
                    AgentEnd::Finished => (State::Finished, "Finished"),
                    AgentEnd::Stopped => (State::Stopped, "Stopped"),
                    AgentEnd::Interrupted => (State::Stopped, "Interrupted"),
                    AgentEnd::Failed => (State::Stopped, "Failed"),
                };
                let why = match source {
                    EndSource::Notification => "From the notification Claude Code wrote when it ended.",
                    EndSource::Stop => "From the result of the TaskStop that stopped it.",
                    EndSource::Result => "From the result of the call that ran it.",
                    EndSource::Sidecar => "From the end Claude Code recorded beside its transcript.",
                    EndSource::Transcript => "From the end of its own transcript.",
                };
                status(state, word, why)
            }
            (None, None) => status(State::Unknown, "Unknown", UNKNOWN_WHY),
        }
    }

    pub fn mark(self) -> &'static str {
        match self.state {
            State::Running => "◉",
            State::Waiting => "◐",
            State::Finished => "✓",
            State::Stopped => "■",
            State::Unknown => "?",
        }
    }

    /// Running now. With a live wait (`Model::agent_holds`), what the goal, handover and send gates read.
    pub fn running(self) -> bool {
        self.state == State::Running
    }

    /// Running, or waiting on its own work: for what is shown only (sorting, timer, ink, count).
    pub fn active(self) -> bool {
        matches!(self.state, State::Running | State::Waiting)
    }

    /// Ended one way or another: no message can reach it.
    pub fn ended(self) -> bool {
        matches!(self.state, State::Finished | State::Stopped)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(end: Option<(AgentEnd, EndSource)>) -> Subagent {
        Subagent { id: "a".into(), end, ..Subagent::default() }
    }

    fn shown(agent: &Subagent, listed: Option<Listed>) -> Status {
        Status::of(agent, listed, Parent::Unverified)
    }

    #[test]
    fn review_a_resumed_process_does_not_inherit_an_old_pending_call() {
        use claude_switch_core::transcript::Reader;
        use std::{
            fs,
            time::{Duration, SystemTime},
        };
        let demo = crate::demo::Transcript::new_empty().unwrap();
        let dir = demo.path().with_extension("").join("subagents");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("agent-scout.jsonl");
        fs::write(&path, concat!(
            r#"{"type":"assistant","timestamp":"2020-01-01T00:00:00Z","message":{"content":[{"type":"tool_use","name":"Bash","id":"old","input":{}}]}}"#, "\n"
        )).unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(600))
            .unwrap();
        let reader = Reader::open(demo.path(), 4096).unwrap();
        let child = reader.subagents().next().unwrap();
        assert!(!child.recently_written);
        let call = claude_switch_core::transcript::timestamp_ms("2020-01-01T00:00:00Z").unwrap();
        assert_eq!(Status::of(child, None, Parent::Running(call - 1)).state, State::Running);
        assert_eq!(Status::of(child, None, Parent::Running(call + 1)).state, State::Unknown);
    }

    /// An agent whose transcript ends with a tool result and a model call with no answer (Claude
    /// Code's `api-request` record; its keys as 2.1.340 writes them, synthetic values), silent for
    /// ten minutes while the model thinks (owner, 2026-12-16: it showed "? Unknown").
    #[test]
    fn a_model_call_in_flight_keeps_its_agent_running_while_its_claude_code_runs() {
        use claude_switch_core::transcript::{Reader, timestamp_ms};
        use std::{
            fs,
            time::{Duration, SystemTime},
        };
        const SENT: &str = "2026-12-16T10:00:00.000Z";
        let call = r#"{"type":"assistant","timestamp":"2026-12-16T09:59:00.000Z","message":{"id":"m1","content":[{"type":"tool_use","name":"Bash","id":"t1","input":{}}]}}"#;
        let result = r#"{"type":"user","timestamp":"2026-12-16T09:59:30.000Z","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]}}"#;
        let request = r#"{"agentId":"scout","base":"b","cacheControl":[],"id":"0123abcd-001","keep":0,"params":{"betas":[],"context_management":{},"max_tokens":1,"model":"claude-opus","output_config":{},"thinking":{}},"querySource":"agent:builtin:general-purpose","requestDigest":"d","sessionId":"s","shapeHash":"h","tail":[],"timestamp":"2026-12-16T10:00:00.000Z","type":"api-request","version":"2.1.340"}"#;
        let answer = r#"{"type":"assistant","timestamp":"2026-12-16T10:03:00.000Z","requestRef":"0123abcd-001","message":{"id":"m2","content":[{"type":"text","text":"Still at it."}]}}"#;
        let finished = r#"{"type":"assistant","timestamp":"2026-12-16T10:03:00.000Z","requestRef":"0123abcd-001","message":{"id":"m2","content":[{"type":"text","text":"Done."}],"stop_reason":"end_turn"}}"#;
        let read = |records: &[&str], quiet: bool| {
            let demo = crate::demo::Transcript::new_empty().unwrap();
            let dir = demo.path().with_extension("").join("subagents");
            fs::create_dir_all(&dir).unwrap();
            let path = dir.join("agent-scout.jsonl");
            fs::write(&path, records.iter().map(|r| format!("{r}\n")).collect::<String>()).unwrap();
            if quiet {
                let file = fs::File::options().write(true).open(&path).unwrap();
                file.set_modified(SystemTime::now() - Duration::from_secs(600)).unwrap();
            }
            let reader = Reader::open(demo.path(), 4096).unwrap();
            reader.subagents().next().unwrap().clone()
        };
        let sent = timestamp_ms(SENT).unwrap();
        let before = Parent::Running(sent - 60_000);

        // Past the two minutes, its parent running since before the call: running.
        let thinking = read(&[call, result, request], true);
        assert!(!thinking.recently_written && !thinking.tool_pending && thinking.end.is_none());
        assert_eq!(thinking.request_ms, Some(sent));
        let status = Status::of(&thinking, None, before);
        assert_eq!((status.state, status.word), (State::Running, "Running"));
        assert!(status.why.contains("model call"), "{}", status.why);
        assert!(!Status::recorded(&thinking, None).running(), "display only, as a pending tool call");
        // A call sent before the tab's Claude Code started was another process's: nothing answers it.
        assert_eq!(Status::of(&thinking, None, Parent::Running(sent + 1)).state, State::Unknown);
        assert_eq!(Status::of(&thinking, None, Parent::Exited).state, State::Unknown);
        // No process known: only the two-minute rule.
        assert_eq!(Status::of(&thinking, None, Parent::Unverified).state, State::Unknown);
        let fresh = read(&[call, result, request], false);
        assert!(fresh.recently_written);
        assert_eq!(Status::of(&fresh, None, Parent::Unverified).state, State::Running);

        // An answered call does not count.
        let answered = read(&[call, result, request, answer], true);
        assert_eq!(answered.request_ms, None);
        assert_eq!(Status::of(&answered, None, before).state, State::Unknown);
        // A finished agent stays finished.
        let done = read(&[call, result, request, finished], true);
        assert_eq!(done.end.map(|(end, _)| end), Some(AgentEnd::Finished));
        assert_eq!(Status::of(&done, None, before).state, State::Finished);
        let ended = Subagent { request_ms: Some(sent), ..agent(Some((AgentEnd::Finished, EndSource::Notification))) };
        assert_eq!(Status::of(&ended, None, before).state, State::Finished);
    }

    #[test]
    fn the_list_wins_then_the_files_and_unknown_only_without_either() {
        let finished = agent(Some((AgentEnd::Finished, EndSource::Sidecar)));
        assert_eq!(shown(&finished, None).word, "Finished");
        assert_eq!(shown(&finished, Some(Listed::Running)).state, State::Running);
        let stopped = agent(Some((AgentEnd::Interrupted, EndSource::Transcript)));
        assert_eq!(shown(&stopped, None).state, State::Stopped);
        assert_eq!(shown(&stopped, None).word, "Interrupted");
        assert_eq!(shown(&agent(None), Some(Listed::Stopped)).word, "Stopped");
        let unknown = shown(&agent(None), None);
        assert_eq!((unknown.state, unknown.mark(), unknown.why), (State::Unknown, "?", UNKNOWN_WHY));
        assert!(!unknown.ended() && !unknown.running());
    }

    #[test]
    fn waiting_is_its_own_word_counted_with_the_running_and_open_to_messages() {
        let waiting = Subagent { waiting: true, recently_written: true, ..agent(None) };
        let status = shown(&waiting, None);
        assert_eq!((status.state, status.word, status.mark()), (State::Waiting, "Waiting", "\u{25d0}"));
        assert_eq!(status.why, WAITING_WHY);
        assert!(status.active() && !status.running() && !status.ended(), "shown with the running, gates unchanged");
        // The list's Running does not hide it (a message goes through that list); its Stopped wins.
        assert_eq!(shown(&waiting, Some(Listed::Running)).state, State::Waiting);
        // The gates read `recorded`, which still says Running for a listed one (goal, handover).
        assert!(Status::recorded(&waiting, Some(Listed::Running)).running());
        assert_eq!(shown(&waiting, Some(Listed::Stopped)).state, State::Stopped);
    }

    #[test]
    fn a_wait_read_only_from_its_own_file_does_not_cite_a_notification() {
        let own =
            Subagent { waiting: true, wait_source: Some(WaitSource::OwnFile), recently_written: true, ..agent(None) };
        let status = shown(&own, None);
        assert_eq!(status.state, State::Waiting);
        assert_eq!(status.why, WAITING_OWN_WHY);
        assert!(!status.why.contains("notification"));
    }

    #[test]
    fn a_waiting_agent_whose_claude_code_exited_is_unknown_with_the_reason() {
        let waiting = Subagent { waiting: true, recently_written: true, ..agent(None) };
        let status = Status::of(&waiting, None, Parent::Exited);
        assert_eq!((status.state, status.word), (State::Unknown, "Unknown"));
        assert_eq!(status.why, "Claude Code exited while it waited on its own background work.");
        assert_eq!(Status::of(&waiting, None, Parent::Running(1)).state, State::Waiting);
        assert_eq!(Status::of(&waiting, None, Parent::Unverified).state, State::Waiting);
    }

    #[test]
    fn a_waiting_notice_with_no_tab_and_no_fresh_writes_is_unknown_not_waiting() {
        let old = Subagent { waiting: true, last_activity_at: Some("2026-11-21T02:00:00.000Z".into()), ..agent(None) };
        let status = Status::of(&old, None, Parent::Unverified);
        assert_eq!((status.state, status.word, status.why), (State::Unknown, "Unknown", WAITING_STALE_WHY));
        // A list that shows it running is fresh evidence; so is a live tab.
        assert_eq!(Status::of(&old, Some(Listed::Running), Parent::Unverified).state, State::Waiting);
        assert_eq!(Status::of(&old, None, Parent::Running(1)).state, State::Waiting);
    }

    #[test]
    fn a_waiting_agent_from_before_a_resume_is_unknown() {
        let at = |t: &str| Subagent { waiting: true, last_activity_at: Some(t.into()), ..agent(None) };
        let start = claude_switch_core::transcript::timestamp_ms("2026-11-21T03:00:00.000Z").unwrap();
        let old = Status::of(&at("2026-11-21T02:00:00.000Z"), None, Parent::Running(start));
        assert_eq!((old.state, old.why), (State::Unknown, WAITING_EXITED_WHY));
        assert_eq!(Status::of(&at("2026-11-21T03:00:01.000Z"), None, Parent::Running(start)).state, State::Waiting);
    }

    #[test]
    fn recent_writes_fill_an_evidence_gap_without_overriding_a_stop_or_end() {
        let mut live = agent(None);
        live.recently_written = true;
        assert_eq!(Status::recorded(&live, None).state, State::Unknown);
        assert_eq!(shown(&live, None).state, State::Running);
        assert_eq!(shown(&live, Some(Listed::Stopped)).state, State::Stopped);
        live.end = Some((AgentEnd::Finished, EndSource::Notification));
        assert_eq!(shown(&live, None).state, State::Finished);
    }

    #[test]
    fn an_old_pending_call_keeps_its_agent_running_only_with_a_live_parent() {
        let mut quiet = Subagent { tool_pending: true, pending_call_ms: Some(100), ..agent(None) };
        assert_eq!(shown(&quiet, None).state, State::Unknown);
        assert_eq!(Status::of(&quiet, None, Parent::Running(90)).state, State::Running);
        quiet.tool_pending = false;
        quiet.pending_call_ms = None;
        assert_eq!(Status::of(&quiet, None, Parent::Running(90)).state, State::Unknown);
    }

    #[test]
    fn a_live_wait_holds_the_gates_and_one_whose_claude_code_is_gone_does_not() {
        use crate::view::model::{Model, Source};
        let mut model = Model::new(Source::File("fixture.jsonl".into()), ".".into(), || {});
        let start = claude_switch_core::transcript::timestamp_ms("2026-11-21T03:00:00.000Z").unwrap();
        let waiting = Subagent {
            waiting: true,
            recently_written: true,
            last_activity_at: Some("2026-11-21T03:00:01.000Z".into()),
            ..agent(None)
        };
        model.set_agent_parent(Parent::Running(start));
        assert!(model.agent_holds(&waiting), "waiting with its Claude Code running: held like a running agent");
        let finished = agent(Some((AgentEnd::Finished, EndSource::Notification)));
        assert!(!model.agent_holds(&finished));
        assert!(!model.agent_holds(&agent(None)), "a fresh write alone is display only");
        // Resumed in a new process since its notice: nothing will report.
        let old = Subagent { last_activity_at: Some("2026-11-21T02:00:00.000Z".into()), ..waiting.clone() };
        assert!(!model.agent_holds(&old));
        model.set_agent_parent(Parent::Exited);
        assert!(!model.agent_holds(&waiting), "its Claude Code exited");
    }

    /// Review (2026-12-17): an agent stopped with a model call outstanding may leave no end mark.
    /// The stop the list showed stands once its row is cleared, until the agent writes a newer
    /// record; the unanswered call alone must not make it Running again for its parent's life.
    #[test]
    fn a_cleared_stopped_row_stays_stopped_until_a_newer_record() {
        use crate::view::model::{Model, Source};
        let mut model = Model::new(Source::File("fixture.jsonl".into()), ".".into(), || {});
        let start = claude_switch_core::transcript::timestamp_ms("2026-12-16T09:00:00.000Z").unwrap();
        let mut stopped = Subagent {
            request_ms: Some(start + 60_000),
            last_activity_at: Some("2026-12-16T09:00:59.000Z".into()),
            ..agent(None)
        };
        model.agents.push(stopped.clone());
        model.set_agent_parent(Parent::Running(start));
        assert_eq!(model.agent_status(&stopped).state, State::Running, "its call is unanswered");
        let seen = start + 90_000;
        assert!(model.set_listed_at([(stopped.id.clone(), Listed::Stopped)].into(), seen));
        assert_eq!(model.agent_status(&stopped).state, State::Stopped);
        // Its row cleared ("x to clear"): the list no longer names it.
        assert!(model.set_listed_at(Default::default(), seen + 1_000));
        let status = model.agent_status(&stopped);
        assert_eq!((status.state, status.word), (State::Stopped, "Stopped"), "{}", status.why);
        assert!(status.why.contains("showed it stopped"), "{}", status.why);
        assert!(!model.agent_holds(&stopped));
        // An end recorded since tells how it ended.
        let ended = Subagent { end: Some((AgentEnd::Interrupted, EndSource::Stop)), ..stopped.clone() };
        assert_eq!(model.agent_status(&ended).word, "Interrupted");
        // Resumed: a newer record and a new call.
        stopped.last_activity_at = Some("2026-12-16T09:05:00.000Z".into());
        stopped.request_ms = Some(start + 300_000);
        assert_eq!(model.agent_status(&stopped).state, State::Running);
    }

    /// Re-check of 94c80dfa (2026-12-17): newer activity ends a stop the list showed, both while
    /// the row still shows (the list covered, so not read again) and once it was cleared, and a new
    /// model call alone is such activity (an `api-request` does not move the newest record's time).
    #[test]
    fn newer_activity_ends_a_shown_or_remembered_stop() {
        use crate::view::model::{Model, Source};
        let start = claude_switch_core::transcript::timestamp_ms("2026-12-16T09:00:00.000Z").unwrap();
        let stopped = Subagent {
            request_ms: Some(start + 60_000),
            last_activity_at: Some("2026-12-16T09:00:59.000Z".into()),
            ..agent(None)
        };
        let resumed = [
            Subagent { last_activity_at: Some("2026-12-16T09:05:00.000Z".into()), ..stopped.clone() },
            Subagent { request_ms: Some(start + 300_000), ..stopped.clone() },
        ];
        for cleared in [false, true] {
            let mut model = Model::new(Source::File("fixture.jsonl".into()), ".".into(), || {});
            model.agents.push(stopped.clone());
            model.set_agent_parent(Parent::Running(start));
            let seen = start + 90_000;
            model.set_listed_at([(stopped.id.clone(), Listed::Stopped)].into(), seen);
            if cleared {
                model.set_listed_at(Default::default(), seen + 1_000);
            }
            assert_eq!(model.agent_status(&stopped).state, State::Stopped);
            for agent in &resumed {
                assert_eq!(model.agent_status(agent).state, State::Running, "cleared {cleared}: {agent:?}");
            }
            // Re-check of a2bc7d4c: a reader that idled while the list showed the stop catches up
            // with a call and a record written before it was seen: no resumption.
            let late = Subagent {
                request_ms: Some(seen - 5_000),
                last_activity_at: Some("2026-12-16T09:01:20.000Z".into()),
                ..stopped.clone()
            };
            assert_eq!(model.agent_status(&late).state, State::Stopped, "cleared {cleared}");
        }
    }

    /// Re-check of a2bc7d4c (2026-12-17): an end is told by its record, not its kind alone. A
    /// resumed agent's Running row is first read while its earlier completion is still recorded;
    /// the reader clears that end, and the agent completes again the same way while the list is
    /// covered: that second completion, after newer records, outranks the row.
    #[test]
    fn a_second_end_of_the_same_kind_outranks_a_running_row() {
        use crate::view::model::{Model, Source};
        let start = claude_switch_core::transcript::timestamp_ms("2026-12-16T09:00:00.000Z").unwrap();
        let done = Some((AgentEnd::Finished, EndSource::Notification));
        let first = Subagent { end: done, last_activity_at: Some("2026-12-16T09:01:00.000Z".into()), ..agent(None) };
        let mut model = Model::new(Source::File("fixture.jsonl".into()), ".".into(), || {});
        model.agents.push(first.clone());
        model.set_agent_parent(Parent::Running(start));
        model.set_listed_at([(first.id.clone(), Listed::Running)].into(), start + 120_000);
        assert_eq!(model.agent_status(&first).state, State::Running, "the row is newer than the old end");
        let working =
            Subagent { end: None, last_activity_at: Some("2026-12-16T09:02:30.000Z".into()), ..first.clone() };
        assert_eq!(model.agent_status(&working).state, State::Running);
        let again = Subagent { end: done, last_activity_at: Some("2026-12-16T09:04:00.000Z".into()), ..first.clone() };
        assert_eq!(model.agent_status(&again).state, State::Finished);
        assert!(!model.agent_holds(&again));
    }

    /// Re-check of 79b6a388 (2026-12-17): an old end the files still hold (a sidecar's finished
    /// mark, the notification not read) is no second end while the agent's own newer records show
    /// it working (a call or a model request open). And a call already there when the stop was
    /// seen is no resumption, even dated after it (a clock set back).
    #[test]
    fn an_old_end_or_an_old_call_is_no_new_evidence() {
        use crate::view::model::{Model, Source};
        let start = claude_switch_core::transcript::timestamp_ms("2026-12-16T09:00:00.000Z").unwrap();
        let old = Some((AgentEnd::Finished, EndSource::Sidecar));
        let resumed = Subagent { end: old, last_activity_at: Some("2026-12-16T09:01:00.000Z".into()), ..agent(None) };
        let mut model = Model::new(Source::File("fixture.jsonl".into()), ".".into(), || {});
        model.agents.push(resumed.clone());
        model.set_agent_parent(Parent::Running(start));
        model.set_listed_at([(resumed.id.clone(), Listed::Running)].into(), start + 120_000);
        let newer = Some("2026-12-16T09:03:00.000Z".into());
        for working in [
            Subagent { last_activity_at: newer.clone(), request_ms: Some(start + 180_000), ..resumed.clone() },
            Subagent { last_activity_at: newer.clone(), tool_pending: true, ..resumed.clone() },
        ] {
            assert_eq!(model.agent_status(&working).state, State::Running, "{working:?}");
        }

        let ahead = Subagent {
            request_ms: Some(start + 300_000),
            last_activity_at: Some("2026-12-16T09:05:00.000Z".into()),
            ..agent(None)
        };
        let mut model = Model::new(Source::File("fixture.jsonl".into()), ".".into(), || {});
        model.agents.push(ahead.clone());
        model.set_agent_parent(Parent::Running(start));
        model.set_listed_at([(ahead.id.clone(), Listed::Stopped)].into(), start + 180_000);
        assert_eq!(model.agent_status(&ahead).state, State::Stopped);
        model.set_listed_at(Default::default(), start + 181_000);
        assert_eq!(model.agent_status(&ahead).state, State::Stopped, "its row cleared");
    }

    #[test]
    fn a_parent_exit_invalidates_the_display_even_with_a_pending_call_and_a_stale_list() {
        use crate::view::model::{Model, Source};
        let mut model = Model::new(Source::File("fixture.jsonl".into()), ".".into(), || {});
        let mut busy = Subagent { tool_pending: true, recently_written: true, ..agent(None) };
        model.set_agent_parent(Parent::Running(90));
        model.set_listed([(busy.id.clone(), Listed::Running)].into());
        assert!(model.agent_status(&busy).running());
        let revision = model.revision;
        assert!(model.set_agent_parent(Parent::Exited));
        assert_ne!(model.revision, revision, "both panes must repaint on exit without another transcript write");
        let status = model.agent_status(&busy);
        assert_eq!(status.state, State::Unknown);
        assert!(status.why.contains("exited"));
        busy.end = Some((AgentEnd::Finished, EndSource::Notification));
        assert_eq!(model.agent_status(&busy).state, State::Finished);
    }
}
