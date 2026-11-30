//! What Chat says about a subagent: running, finished, or stopped (interrupted, failed), and `?`
//! only when nothing tells. The same everywhere agents show (Details › Background, the subagent
//! view's header, the Agents page).
//!
//! The files tell how an agent ended (`transcript::AgentEnd`: a notification, its call's result,
//! its sidecar, its own transcript's end). While the session runs in a tab, the terminal's list
//! under the input can say it is still running: a row
//! whose status starts with how long it has run is running, "stopped …" stopped. That list shows
//! background agents only. Without a row or a recorded end, recent transcript writes suggest it runs.

use claude_switch_core::transcript::{AgentEnd, EndSource, Subagent};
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
}

/// The three plain states, and `Unknown`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Running,
    Finished,
    /// Stopped, interrupted or failed: it ended without its report.
    Stopped,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    pub state: State,
    /// The word shown with the mark: "Running", "Finished", "Stopped", "Interrupted", "Failed",
    /// "Unknown".
    pub word: &'static str,
    /// Where the state was read, or for `Unknown` why nothing tells; for a tooltip.
    pub why: &'static str,
}

pub const UNKNOWN_WHY: &str = "No end is recorded, the transcript has no recent writes, and the terminal's \
     agent list does not show it. It may still run or have been cut off.";

impl Status {
    pub fn of(agent: &Subagent, listed: Option<Listed>) -> Self {
        let recorded = Self::recorded(agent, listed);
        if recorded.state == State::Unknown && agent.recently_written {
            return Self {
                state: State::Running,
                word: "Running",
                why: "Its transcript was written in the past two minutes, and no end is recorded.",
            };
        }
        recorded
    }

    /// Explicit evidence only, for decisions that should not depend on a file's freshness.
    pub fn recorded(agent: &Subagent, listed: Option<Listed>) -> Self {
        let status = |state, word, why| Status { state, word, why };
        match (listed, agent.end) {
            (Some(Listed::Running), _) => {
                status(State::Running, "Running", "The terminal's agent list shows it running.")
            }
            (Some(Listed::Stopped), _) => {
                status(State::Stopped, "Stopped", "The terminal's agent list shows it stopped.")
            }
            (None, Some((end, source))) => {
                let (state, word) = match end {
                    AgentEnd::Finished => (State::Finished, "Finished"),
                    AgentEnd::Stopped => (State::Stopped, "Stopped"),
                    AgentEnd::Interrupted => (State::Stopped, "Interrupted"),
                    AgentEnd::Failed => (State::Stopped, "Failed"),
                };
                let why = match source {
                    EndSource::Notification => "From the notification Claude Code wrote when it ended.",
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
            State::Finished => "✓",
            State::Stopped => "■",
            State::Unknown => "?",
        }
    }

    pub fn running(self) -> bool {
        self.state == State::Running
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

    #[test]
    fn the_list_wins_then_the_files_and_unknown_only_without_either() {
        let finished = agent(Some((AgentEnd::Finished, EndSource::Sidecar)));
        assert_eq!(Status::of(&finished, None).word, "Finished");
        assert_eq!(Status::of(&finished, Some(Listed::Running)).state, State::Running);
        let stopped = agent(Some((AgentEnd::Interrupted, EndSource::Transcript)));
        assert_eq!(Status::of(&stopped, None).state, State::Stopped);
        assert_eq!(Status::of(&stopped, None).word, "Interrupted");
        assert_eq!(Status::of(&agent(None), Some(Listed::Stopped)).word, "Stopped");
        let unknown = Status::of(&agent(None), None);
        assert_eq!((unknown.state, unknown.mark(), unknown.why), (State::Unknown, "?", UNKNOWN_WHY));
        assert!(!unknown.ended() && !unknown.running());
    }

    #[test]
    fn recent_writes_fill_an_evidence_gap_without_overriding_a_stop_or_end() {
        let mut live = agent(None);
        live.recently_written = true;
        assert_eq!(Status::recorded(&live, None).state, State::Unknown);
        assert_eq!(Status::of(&live, None).state, State::Running);
        assert_eq!(Status::of(&live, Some(Listed::Stopped)).state, State::Stopped);
        live.end = Some((AgentEnd::Finished, EndSource::Notification));
        assert_eq!(Status::of(&live, None).state, State::Finished);
    }
}
