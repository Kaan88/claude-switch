//! The protocol log of a tab: the last 200 lines, each with its direction, name, request id and
//! size. Never content (docs/JSON-MODE.md, "The protocol log"). "Copy protocol log" copies it.

use crate::wire::{Answer, Incoming, Outgoing, Request};
use std::collections::VecDeque;
use std::time::Instant;

pub const LINES: usize = 200;

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub millis: u128,
    pub outgoing: bool,
    pub name: String,
    pub request_id: Option<String>,
    pub bytes: usize,
}

#[derive(Debug)]
pub struct Log {
    start: Instant,
    entries: VecDeque<Entry>,
}

impl Default for Log {
    fn default() -> Self {
        Log { start: Instant::now(), entries: VecDeque::new() }
    }
}

impl Log {
    fn push(&mut self, entry: Entry) {
        if self.entries.len() == LINES {
            self.entries.pop_front();
        }
        self.entries.push_back(entry);
    }

    pub fn incoming(&mut self, line: &Incoming, bytes: usize) {
        let request_id = match line {
            Incoming::Ask(a) => Some(a.request_id.clone()),
            Incoming::Request { request_id, .. } | Incoming::CancelAsk { request_id } => Some(request_id.clone()),
            Incoming::Reply(r) => Some(r.request_id.clone()),
            _ => None,
        };
        let millis = self.start.elapsed().as_millis();
        self.push(Entry { millis, outgoing: false, name: line.name(), request_id, bytes });
    }

    pub fn outgoing(&mut self, line: &Outgoing, bytes: usize) {
        let (name, request_id) = match line {
            Outgoing::Say { .. } => ("user".to_owned(), None),
            Outgoing::Request { request_id, body } => {
                (format!("control_request/{}", request_name(body)), Some(request_id.clone()))
            }
            Outgoing::Answer { request_id, answer } => {
                let name = match answer {
                    Answer::Allow { grant, .. } if !grant.is_empty() => "allow_with_grant",
                    Answer::Allow { .. } => "allow",
                    Answer::Deny { interrupt: true, .. } => "no_interrupt",
                    Answer::Deny { message, .. } if message == crate::wire::TERMINAL_NO => "no",
                    Answer::Deny { .. } => "deny_with_reason",
                    Answer::TabClosed => "deny_tab_closed",
                };
                (format!("control_response/{name}"), Some(request_id.clone()))
            }
            Outgoing::Refuse { request_id, .. } => ("control_response/refuse".to_owned(), Some(request_id.clone())),
        };
        let millis = self.start.elapsed().as_millis();
        self.push(Entry { millis, outgoing: true, name, request_id, bytes });
    }

    pub fn entries(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter()
    }

    /// The log as text, one line per entry: `12345 < system/init 6274B`.
    pub fn text(&self) -> String {
        let mut out = String::new();
        for e in &self.entries {
            out.push_str(&format!("{:>8} {} {}", e.millis, if e.outgoing { '>' } else { '<' }, e.name));
            if let Some(id) = &e.request_id {
                out.push_str(&format!(" {id}"));
            }
            out.push_str(&format!(" {}B\n", e.bytes));
        }
        out
    }
}

fn request_name(body: &Request) -> &'static str {
    match body {
        Request::Initialize => "initialize",
        Request::Interrupt { .. } => "interrupt/stop",
        Request::SendNow { .. } => "interrupt/send_now",
        Request::CancelMessage { .. } => "cancel_async_message",
        Request::StopTask { .. } => "stop_task",
        Request::BackgroundTasks { .. } => "background_tasks",
        Request::SetPermissionMode { .. } => "set_permission_mode",
        Request::SetModel { .. } => "set_model",
        Request::RenameSession { .. } => "rename_session",
        Request::McpStatus => "mcp_status",
        Request::GetSettings => "get_settings",
        Request::RewindFiles { .. } => "rewind_files",
        Request::RewindConversation { .. } => "rewind_conversation",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{Content, parse};

    #[test]
    fn actions_have_distinct_names_without_their_contents() {
        let mut log = Log::default();
        for answer in [Answer::Deny { message: crate::wire::TERMINAL_NO.into(), interrupt: false }, Answer::TabClosed] {
            log.outgoing(&Outgoing::Answer { request_id: "r".into(), answer }, 40);
        }
        for body in [
            Request::Interrupt { turn: vec!["secret".into()], spare_background: true, cancel_queued: true },
            Request::SendNow { message_uuid: "secret".into() },
        ] {
            log.outgoing(&Outgoing::Request { request_id: "r".into(), body }, 40);
        }
        assert_eq!(
            log.entries().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            [
                "control_response/no",
                "control_response/deny_tab_closed",
                "control_request/interrupt/stop",
                "control_request/interrupt/send_now"
            ]
        );
        assert!(!log.text().contains("secret"));
    }

    #[test]
    fn the_log_keeps_names_never_content_and_only_the_last_lines() {
        let mut log = Log::default();
        log.outgoing(
            &Outgoing::Say { uuid: "u".into(), content: Content::Text("a secret prompt".into()), pastes: Vec::new() },
            40,
        );
        log.incoming(&parse(r#"{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"cat secret"}}}"#), 120);
        let text = log.text();
        assert!(!text.contains("secret"), "{text}");
        assert!(text.contains("> user 40B") && text.contains("< control_request/can_use_tool r1 120B"), "{text}");
        for _ in 0..LINES + 10 {
            log.incoming(&Incoming::Quiet, 1);
        }
        assert_eq!(log.entries().count(), LINES);
    }
}
