//! The native agent without a window (roadmap M6, docs/NATIVE-AGENT-HEADLESS.md): one job, driven by
//! another program over JSON lines in the shape of Claude Code's stream-json. Nobody is there to
//! answer, so whatever would ask is declined at once.

pub mod args;
pub mod input;
pub mod job;
pub mod output;
mod pipe;
pub mod setup;

/// How the program ends. The result event says the same in its `error_kind`.
pub mod exit {
    pub const OK: i32 = 0;
    /// The last turn failed: the model call, the key, or a conversation too long for the model.
    pub const FAILED: i32 = 1;
    /// The job could not start, or its input was not what it takes.
    pub const USAGE: i32 = 2;
    /// The session to resume is missing, belongs to another folder, or is in use.
    pub const SESSION: i32 = 3;
    /// The time limit or the turn limit.
    pub const LIMIT: i32 = 4;
    /// The endpoint's account is out of usage or credits, or kept refusing for its rate limit.
    pub const USAGE_LIMIT: i32 = 5;
    /// Nobody reads stdout any more, or not all of it was taken.
    pub const STDOUT_CLOSED: i32 = 6;
    pub const CANCELLED: i32 = 130;
}

/// Why a job stopped before or without an answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stop {
    /// `error_kind` of the result event.
    pub kind: &'static str,
    pub code: i32,
    pub message: String,
}

impl Stop {
    pub fn new(kind: &'static str, code: i32, message: impl Into<String>) -> Stop {
        Stop { kind, code, message: message.into() }
    }

    pub fn start(message: impl Into<String>) -> Stop {
        Stop::new("start", exit::USAGE, message)
    }

    pub fn input(message: impl Into<String>) -> Stop {
        Stop::new("input", exit::USAGE, message)
    }

    pub fn session(message: impl Into<String>) -> Stop {
        Stop::new("session", exit::SESSION, message)
    }
}
