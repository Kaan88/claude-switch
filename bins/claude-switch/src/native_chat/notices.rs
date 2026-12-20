//! Lines for the user in a native chat's transcript that are not messages: what was cut or left
//! out of the instruction files, what `/mcp` found. Each keeps its place in the conversation: it
//! sits after the messages there were when it came, and the messages after it come after it.

/// A notice and where it came: the number of messages the conversation held then. `None` until
/// the next build places it, so that one that came between two builds lands where it came.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Notice {
    pub at: Option<u64>,
    pub text: String,
}

impl Notice {
    pub fn new(text: String) -> Notice {
        Notice { at: None, text }
    }
}
