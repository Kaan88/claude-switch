//! What Claude Code itself says a running session does: `claude agents --json --all`, the documented
//! way to read it from outside (agent view, "List sessions as JSON"). It needs no usage and took
//! about 0.2 s with 2.1.355.
//!
//! The fields are the documented ones; an entry of a running interactive session was not recorded.

use crate::Account;
use crate::mcp_edit::Call;
use crate::util::str_field;
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// Claude works: nobody is waited for.
    Busy,
    /// The session is blocked on what Claude Code names here ("permission prompt", "input needed" ...).
    Waiting(String),
    Idle,
}

/// The call that lists an account's sessions.
pub fn call(account: &Account) -> Call {
    Call::new(account, &["agents", "--json", "--all"])
}

/// The status of `session` in the list. `None` when it is not listed with a running process, is
/// listed twice with different ones, or says something else than is documented.
pub fn status(list: &str, session: &str) -> Option<Status> {
    let list: Vec<Value> = serde_json::from_str(list.trim()).ok()?;
    let mut found = list
        .iter()
        .filter(|entry| str_field(entry, "sessionId") == Some(session) && entry["pid"].is_u64())
        .map(|entry| match str_field(entry, "status")? {
            "busy" => Some(Status::Busy),
            "idle" => Some(Status::Idle),
            "waiting" => Some(Status::Waiting(str_field(entry, "waitingFor").unwrap_or_default().to_owned())),
            _ => None,
        });
    let first = found.next()??;
    found.all(|other| other.as_ref() == Some(&first)).then_some(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sessions_status_is_read_as_documented_and_anything_else_is_unknown() {
        let list = r#"[
            {"cwd":"C:/x","kind":"interactive","startedAt":1,"pid":10,"status":"busy","sessionId":"a","name":"x-1"},
            {"cwd":"C:/x","kind":"interactive","startedAt":1,"pid":11,"status":"waiting",
             "waitingFor":"permission prompt","sessionId":"b"},
            {"cwd":"C:/x","kind":"interactive","startedAt":1,"pid":12,"status":"idle","sessionId":"c"},
            {"id":"d1","cwd":"C:/x","kind":"background","startedAt":1,"state":"done","sessionId":"d"},
            {"cwd":"C:/x","kind":"interactive","startedAt":1,"pid":13,"status":"new","sessionId":"e"},
            {"cwd":"C:/x","kind":"interactive","startedAt":1,"pid":14,"status":"busy","sessionId":"f"},
            {"cwd":"C:/x","kind":"interactive","startedAt":1,"pid":15,"status":"waiting","sessionId":"f"}
        ]"#;
        assert_eq!(status(list, "a"), Some(Status::Busy));
        assert_eq!(status(list, "b"), Some(Status::Waiting("permission prompt".into())));
        assert_eq!(status(list, "c"), Some(Status::Idle));
        for unknown in ["d", "e", "f", "g", ""] {
            assert_eq!(status(list, unknown), None, "{unknown}");
        }
        assert_eq!(status("error: unknown option", "a"), None);
    }

    #[test]
    fn a_missing_session_or_a_background_entry_does_not_hide_the_question() {
        let list = r#"[{"sessionId":"a","pid":0,"kind":"interactive","status":"busy"},
                   {"sessionId":"b","pid":9,"kind":"background","status":"busy"},
                   {"sessionId":"c","pid":8,"kind":"interactive","status":"busy"},
                   {"sessionId":"c","pid":9,"kind":"interactive","status":"busy"}]"#;
        for id in ["a", "b", "c"] {
            assert_eq!(status(list, id), None);
        }
    }
}
