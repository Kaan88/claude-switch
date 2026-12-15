//! A native chat over OpenCode's HTTP server (docs/OPENCODE-CHAT.md). Four parts that meet only in
//! [`types`]:
//!
//! - [`link`]: finds the server, signs in, makes the requests and reads the event stream.
//! - [`session`]: one chat's state, without any input or output of its own: what happened goes in
//!   as [`types::Input`], what to do comes out as [`types::Effect`].
//! - [`hub`]: the worker threads that join the two. The window holds a [`types::Port`] and never waits.
//! - `crate::view::opencode`: the pane, drawn from [`types::Update`]s.

// Built in parts; taken out when the tab uses it.
#![allow(dead_code)]

#[cfg(test)]
pub mod fake_server;
pub mod hub;
pub mod link;
#[cfg(test)]
mod live_tests;
pub mod session;
pub mod types;
