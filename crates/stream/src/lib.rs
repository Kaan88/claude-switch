//! Claude Code's JSON mode for Claude Switch's Chat: `claude -p --input-format stream-json
//! --output-format stream-json`, held over pipes, one JSON object per line both ways. The design
//! is docs/JSON-MODE.md. No dependence on the window or on `claude-switch-core`: the recorder
//! (`tools/screen-recorder`, `recorder stream`) and the app read the same lines with the same code.
//!
//! - [`wire`]: the lines, read and written.
//! - [`session`]: the state of one process, from its lines and the host's commands (no I/O).
//! - [`child`]: the process, its pipes and threads, and [`child::Link`], what a tab holds.
//! - [`caps`]: the versions recorded, the flags, the features gated on capabilities.
//! - [`log`]: the protocol log (names and sizes, never content).
//! - [`fake`]: a [`child::Link`] without a process, for tests.
//! - [`compat`]: the compatibility check: the names Chat depends on, and recordings replayed.
//! - [`spare`]: what a hung tab's end may take with it (never a program with a window).
pub mod caps;
pub mod child;
pub mod compat;
pub mod fake;
pub mod log;
pub mod session;
pub mod spare;
pub mod wire;
