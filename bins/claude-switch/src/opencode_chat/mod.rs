//! A native chat over OpenCode's HTTP server (docs/OPENCODE-CHAT.md). Four parts that meet only in
//! [`types`]:
//!
//! - [`link`]: finds the server, signs in, makes the requests and reads the event stream.
//! - [`session`]: one chat's state, without any input or output of its own: what happened goes in
//!   as [`types::Input`], what to do comes out as [`types::Effect`].
//! - [`hub`]: the worker threads that join the two. The window holds a [`types::Port`] and never waits.
//! - `crate::view::opencode`: the pane, drawn from [`types::Update`]s.

#[cfg(test)]
pub mod fake_server;
pub mod hub;
pub mod link;
#[cfg(test)]
mod live_tests;
pub mod magic_context;
pub mod panels;
#[cfg(test)]
mod panels_tests;
pub mod session;
pub mod types;

/// Generates a random OpenCode message ID (`msg_<24 hex>`) for the window to persist before
/// dispatching [`types::Command::Send`].
pub fn new_message_id() -> String {
    session::new_message_id()
}

/// Generates a random OpenCode session ID (`ses_<24 hex>`) for the window to persist in
/// [`types::Attach::planned_session`] before the first message creates the session.
pub fn new_session_id() -> String {
    session::new_session_id()
}
