//! What a native tab and its pane (`crate::view::opencode`) say to each other: [`types`] and
//! [`panels`]. The client for OpenCode's server that shared them was removed with the OpenCode
//! tabs; the module keeps its name until it gets a neutral one.

pub mod panels;
pub(crate) mod session;
pub mod types;

/// A random message id (`msg_<24 hex>`) for the window to save before
/// [`types::Command::Send`].
pub fn new_message_id() -> String {
    session::generate_id("msg_")
}

/// A random session id (`ses_<24 hex>`) for the window to save in
/// [`types::Attach::planned_session`] before the first message creates the session.
pub fn new_session_id() -> String {
    session::generate_id("ses_")
}
