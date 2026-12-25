//! The native agent (docs/NATIVE-AGENT-PLAN.md): a model client over the owner's gateway in two
//! wire formats, oi-kit's step machine, and a blocking front for the window. No tokio, oi-kit or
//! rmcp type crosses this crate's public face except through `Session::conversation`.

// Checking that the tools can be shared between threads goes deeper than the default through
// workflows and their subagents; the compiler will make passing the limit an error.
#![recursion_limit = "256"]

pub mod agents;
mod approval;
mod bash_approval;
mod btw;
mod budget;
pub mod chatgpt;
pub mod command_safety;
pub mod commands;
pub mod compaction;
pub mod config;
pub mod diff;
pub mod event;
#[cfg(any(test, feature = "fake"))]
pub mod fake;
#[cfg(feature = "fake")]
pub mod fixture;
pub mod history;
pub mod instructions;
pub mod keys;
mod machine;
pub mod mcp;
mod news;
pub mod orphans;
#[doc(hidden)]
pub mod panics;
pub mod path_policy;
pub mod pdf_worker;
mod pictures;
pub mod plan;
pub mod probe;
pub mod prompt;
pub mod provider;
pub mod providers;
pub mod redact;
pub mod retry;
pub mod rules;
pub mod runtime;
pub mod sandbox;
pub mod session;
pub mod shown;
pub mod skills;
pub mod steer;
mod store;
pub mod subagents;
pub mod tools;
pub mod undo;
pub mod unsaved;
pub mod workflows;

pub use approval::REFUSED;
pub use btw::{SideAnswer, SideCancel, SideRequest};
pub use budget::is_limit;
pub use config::{Config, Effort, Format, RequestGuard, Secret};
pub use event::{End, Event, Failure, Usage};
pub use session::{
    ANSWER_WITHIN, Answer, AnswerBy, KeyLoader, Prompt, Session, WAITS_FOR_USER, Wake, declined_with, was_unanswered,
};
pub use tokio_util::sync::CancellationToken;
