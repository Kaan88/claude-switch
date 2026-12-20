//! What each record type in a Claude Code transcript is: the one place that says so.
//!
//! Three checks decide from it whether a session may be cleaned up or a summary still holds:
//! whether anything was added past a summary ([`leaves_conversation`], [`tail_covered`]), whether
//! another session holds every record ([`crate::duplicates`]) and whether an account copy is whole
//! ([`crate::transcript::ConversationHistory`]). They ask different things of the same record (a new
//! title adds nothing to the conversation, yet a copy without it is not whole), so [`Kind`] says
//! what a record is and each check says what that means to it.
//!
//! A type missing here is [`Kind::Unknown`]: it counts as a change and keeps the session. The
//! compatibility check (`tools/screen-recorder`) fails on one, so that a new Claude Code's types are
//! found there. Give a type a kind only once it is known what writes it.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Claude Code's own notes: costs, requests, snapshots, modes. Never part of the conversation.
    Bookkeeping,
    /// Shown beside the conversation or kept for resuming (a title, the last prompt, hook output,
    /// context attachments). Adds nothing to the conversation, but a copy without it is not whole.
    Aside,
    /// A tool is at work. The call's own record says the same and more, once it is written; until
    /// then this is the only trace of it, so it is a change, and [`Calls`] looks for that record.
    Running,
    /// Part of the conversation, a change to its history, or new material for the next turn.
    Conversation,
    /// The conversation goes on, or began, in another transcript. Nothing here can tell whether
    /// that one is covered, so a session holding one is kept.
    Elsewhere,
    /// Nobody has looked at this type yet.
    Unknown,
}

pub fn kind(record: &Value) -> Kind {
    match record["type"].as_str().unwrap_or_default() {
        "user" | "assistant" => Kind::Conversation,
        "attachment" => attachment_kind(&record["attachment"]),
        "queue-operation" => match record["operation"].as_str() {
            Some("enqueue") => Kind::Conversation,
            Some("remove" | "dequeue" | "popAll") => Kind::Bookkeeping,
            _ => Kind::Unknown,
        },
        "system" => match record["subtype"].as_str().unwrap_or_default() {
            "turn_duration" => Kind::Bookkeeping,
            "stop_hook_summary" | "away_summary" | "informational" | "local_command" => Kind::Aside,
            "compact_boundary"
            | "microcompact_boundary"
            | "task_notification"
            | "api_error"
            | "permission_retry"
            // A scheduled task's prompt, and the notice with the address of a Remote Control session.
            | "scheduled_task_fire"
            | "bridge_status" => Kind::Conversation,
            _ => Kind::Unknown,
        },
        // Rewind markers can be the only record of turns being taken back.
        "last-prompt" if record["rewound"] == true || record.get("cutUuid").is_some() => Kind::Conversation,
        "custom-title" | "last-prompt" => Kind::Aside,
        // Which agent the session runs as: it changes how the conversation goes on.
        "agent-setting" => Kind::Conversation,
        // `call-started` (2.1.353): a tool call began, with its id and input, mostly before the
        // message that makes it is written. `file-history-delta`: the copy of a file taken just
        // before Claude edits it, naming the message that does. `progress`: a call's output so far.
        "call-started" | "file-history-delta" | "progress" => Kind::Running,
        // `continued-in` names the session that goes on from this one; `fork-context-ref` (agents'
        // transcripts) the one whose conversation an agent started with.
        "continued-in" | "fork-context-ref" => Kind::Elsewhere,
        "cost-state"
        | "data-flow-records"
        | "data-flow-incomplete"
        | "atis-latch"
        | "session-owner"
        | "mode"
        | "permission-mode"
        | "tools-used"
        | "ai-title"
        | "agent-name"
        | "summary"
        | "file-history-snapshot"
        | "pr-link"
        | "artifact-comment-monitor"
        | "artifact-autoreact-ledger"
        | "api-request"
        | "api-request-blob"
        | "api-request-shape"
        | "derived-from"
        | "relocated"
        | "frame-link"
        | "bridge-session"
        // Which provider and kind of sign-in the requests go through (since 2.1.340).
        | "api-request-route"
        // Whether Code Mode is on, written beside `mode` (2.1.353).
        | "repl-mode"
        // Auto mode's counts of refused calls.
        | "denial-counts"
        // Why Remote Control does not send the earlier history.
        | "history-suppression" => Kind::Bookkeeping,
        _ => Kind::Unknown,
    }
}

fn attachment_kind(attachment: &Value) -> Kind {
    match attachment["type"].as_str().unwrap_or_default() {
        "queued_command" => Kind::Conversation, // A queued prompt or delivery.
        "file" | "directory" | "at_mention_reference" => Kind::Conversation, // Supplied contents or references.
        "compact_file_reference" => Kind::Conversation, // File context restored after compaction.
        "edited_text_file" => Kind::Conversation, // Changed file snippets.
        "task_status" | "poll_events" => Kind::Conversation, // Task and event updates.
        "structured_output" => Kind::Conversation, // Structured result payload.
        "hook_additional_context"
        | "hook_success"
        | "hook_system_message"
        | "hook_blocking_error"
        | "hook_non_blocking_error"
        | "hook_stopped_continuation"
        | "hook_cancelled" => Kind::Conversation, // Hook output, errors, or interruption.
        "instructions" | "mcp_instructions_delta" | "nested_memory" => Kind::Conversation, // Loaded instructions or memory.
        "invoked_skills" | "skill_mention" => Kind::Conversation, // Selected skills and restored skill context.
        "plan_file_reference" => Kind::Conversation,              // A plan made available to Claude.
        "goal_status" | "task_reminder" => Kind::Conversation,    // Goal and task state can include work details.
        "session_cron_carry" | "workflow_keyword_request" => Kind::Conversation, // Carried scheduled work or a workflow request.
        "critical_system_reminder" => Kind::Conversation,                        // May carry a substantive instruction.

        "environment" | "date" | "session_context" | "credential_org" | "model" | "remote_session_change" => {
            Kind::Aside
        } // Session environment and routing.
        "deferred_tools_record"
        | "deferred_tools_delta"
        | "skill_listing"
        | "agent_listing_delta"
        | "repl_mcp_servers" => Kind::Aside, // Inventories of available tools, skills, agents and servers.
        "prompt_snapshot" => Kind::Aside, // Snapshot of the generated system prompt.
        "silent_turn_reminder" | "total_tokens_reminder" | "batching_reminder_sent" => Kind::Aside, // Turn and token housekeeping.
        "thinking_drop" | "read_truncation_notice" => Kind::Aside, // Notices about omitted context.
        "auto_mode" | "auto_mode_exit" | "auto_mode_rules" | "command_permissions" => Kind::Aside, // Permission mode and its rules.
        "plan_mode" | "plan_mode_exit" | "ultra_effort_enter" | "ultra_effort_exit" => Kind::Aside, // Plan and effort mode notices.
        "workflow_size_guideline_change" => Kind::Aside, // Workflow sizing guidance.
        _ => Kind::Unknown,
    }
}

/// The name of a record Switch has not classified, including its subtype, operation or attachment
/// type where applicable. Returns `None` for a known record.
pub fn unclassified(record: &Value) -> Option<String> {
    if kind(record) != Kind::Unknown {
        return None;
    }
    let Some(name) = record["type"].as_str() else { return Some("(no type)".to_owned()) };
    let part = match name {
        "system" => &record["subtype"],
        "queue-operation" => &record["operation"],
        "attachment" => &record["attachment"]["type"],
        _ => return Some(name.to_owned()),
    };
    Some(format!("{name}/{}", part.as_str().filter(|part| !part.is_empty()).unwrap_or("(none)")))
}

/// Whether the conversation is the same with `record` appended to it.
pub fn leaves_conversation(record: &Value) -> bool {
    matches!(kind(record), Kind::Bookkeeping | Kind::Aside)
}

/// A turn of the user's or Claude's: what shows that a session was started.
pub fn is_turn(record: &Value) -> bool {
    matches!(record["type"].as_str(), Some("user" | "assistant"))
}

/// The most conversation records a skill's own tail may hold: its tool calls, their results, its
/// closing line. More is the session going on with work.
pub const SKILL_TAIL: usize = 12;

/// Whether the whole records in `bytes`, appended past what a summary read, add nothing to it: they
/// are no conversation or, with `skill_tail` (a handover the session asked for itself), what the
/// skill goes on writing: assistant records and user records made only of tool results, at most
/// [`SKILL_TAIL`], each tool announced as running having its result among them.
pub fn tail_covered(bytes: &[u8], skill_tail: bool) -> bool {
    if !bytes.is_empty() && bytes.last() != Some(&b'\n') {
        return false;
    }
    let mut turns = 0;
    let mut running: HashSet<String> = HashSet::new();
    for line in bytes.split(|&b| b == b'\n').filter(|line| !line.iter().all(u8::is_ascii_whitespace)) {
        let Ok(record) = serde_json::from_slice::<Value>(line) else { return false };
        if leaves_conversation(&record) {
            continue;
        }
        if !skill_tail {
            return false;
        }
        let results = || record["message"]["content"].as_array().filter(|items| !items.is_empty());
        match record["type"].as_str() {
            Some("call-started" | "file-history-delta") => {
                let Some(call) = announced(&record) else { return false };
                running.insert(call.to_owned());
                continue;
            }
            Some("assistant") => {}
            Some("user") if results().is_some_and(|items| items.iter().all(|i| i["type"] == "tool_result")) => {
                for result in results().into_iter().flatten() {
                    running.remove(result["tool_use_id"].as_str().unwrap_or_default());
                }
                running.remove(record["sourceToolAssistantUUID"].as_str().unwrap_or_default());
            }
            _ => return false,
        }
        turns += 1;
        if turns > SKILL_TAIL {
            return false;
        }
    }
    running.is_empty()
}

/// What an announcement of a call names: the call's id, or the message that makes the edit.
fn announced(record: &Value) -> Option<&str> {
    let field = match record["type"].as_str()? {
        "call-started" => "toolUseId",
        "file-history-delta" => "messageId",
        _ => return None,
    };
    record[field].as_str().filter(|id| !id.is_empty())
}

/// Looks up each announced call ([`Kind::Running`]) among a transcript's own records. A call that
/// was announced and whose message never arrived (Claude Code ended in the middle of it) is work
/// only the announcement tells of, and so is one that ran with another input than its message has.
#[derive(Clone, Debug, Default)]
pub struct Calls {
    /// Each recorded call's input, by its id.
    inputs: HashMap<String, [u8; 32]>,
    /// The messages that make a call.
    messages: HashSet<String>,
    started: Vec<(String, [u8; 32])>,
    edits: HashSet<String>,
    unnamed: bool,
}

impl Calls {
    /// Takes each record of a transcript, in any order.
    pub fn add(&mut self, record: &Value) {
        match record["type"].as_str() {
            Some("assistant") => {
                let blocks = record["message"]["content"].as_array().into_iter().flatten();
                let mut calls = false;
                for block in blocks.filter(|b| b["type"] == "tool_use") {
                    calls = true;
                    if let Some(id) = block["id"].as_str() {
                        self.inputs.insert(id.to_owned(), crate::duplicates::value_digest(&block["input"]));
                    }
                }
                if let Some(uuid) = record["uuid"].as_str().filter(|_| calls) {
                    self.messages.insert(uuid.to_owned());
                }
            }
            Some(kind @ ("call-started" | "file-history-delta")) => match announced(record) {
                None => self.unnamed = true,
                Some(id) if kind == "call-started" => {
                    self.started.push((id.to_owned(), crate::duplicates::value_digest(&record["input"])));
                }
                Some(id) => {
                    self.edits.insert(id.to_owned());
                }
            },
            _ => {}
        }
    }

    /// Whether the transcript's own messages hold every call announced in it.
    pub fn all_recorded(&self) -> bool {
        !self.unnamed
            && self.started.iter().all(|(id, input)| self.inputs.get(id) == Some(input))
            && self.edits.is_subset(&self.messages)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn lines(records: &[Value]) -> Vec<u8> {
        records.iter().flat_map(|r| format!("{r}\n").into_bytes()).collect()
    }

    fn call(id: &str, command: &str) -> Value {
        json!({"type":"assistant","uuid":format!("m-{id}"),"message":{"content":[
            {"type":"tool_use","id":id,"name":"Bash","input":{"command":command}}]}})
    }

    fn started(id: &str, command: &str) -> Value {
        json!({"type":"call-started","toolUseId":id,"name":"Bash","input":{"command":command}})
    }

    fn delta(message: &str) -> Value {
        json!({"type":"file-history-delta","messageId":message,"trackingPath":"a.txt","backup":{"version":1}})
    }

    fn result(id: &str) -> Value {
        json!({"type":"user","sourceToolAssistantUUID":format!("m-{id}"),
            "message":{"content":[{"type":"tool_result","tool_use_id":id,"content":"ok"}]}})
    }

    #[test]
    fn a_type_nobody_has_classified_is_a_change_and_is_named() {
        for (record, name) in [
            (json!({"type":"brand-new"}), "brand-new"),
            (json!({"type":"system","subtype":"brand_new"}), "system/brand_new"),
            (json!({"type":"queue-operation","operation":"shuffle"}), "queue-operation/shuffle"),
            (json!({"type":"attachment"}), "attachment/(none)"),
            (json!({"type":"attachment","attachment":{}}), "attachment/(none)"),
            (json!({"type":"attachment","attachment":{"type":""}}), "attachment/(none)"),
            (json!({"type":"attachment","attachment":{"type":"brand_new"}}), "attachment/brand_new"),
            (json!({"no":"type"}), "(no type)"),
            (json!([]), "(no type)"),
        ] {
            assert!(!leaves_conversation(&record), "{record}");
            assert!(!tail_covered(&lines(std::slice::from_ref(&record)), true), "{record}");
            assert_eq!(unclassified(&record).as_deref(), Some(name));
        }
        for known in ["user", "api-request-route", "call-started", "continued-in", "last-prompt"] {
            assert_eq!(unclassified(&json!({"type":known})), None, "{known}");
        }
    }

    #[test]
    fn a_rewind_after_a_summary_changes_the_conversation() {
        for skill_tail in [false, true] {
            assert!(tail_covered(&lines(&[json!({"type":"last-prompt","leafUuid":"m","rewound":false})]), skill_tail));
            for rewind in [
                json!({"type":"last-prompt","rewound":true,"cutUuid":"u"}),
                json!({"type":"last-prompt","rewound":true}),
                json!({"type":"last-prompt","cutUuid":"u"}),
            ] {
                assert!(!tail_covered(&lines(&[rewind]), skill_tail));
            }
        }
    }

    #[test]
    fn attachments_that_carry_content_invalidate_a_summary_on_their_own() {
        for name in [
            "file",
            "directory",
            "at_mention_reference",
            "task_status",
            "poll_events",
            "hook_additional_context",
            "hook_blocking_error",
            "structured_output",
        ] {
            let record = json!({"type":"attachment","attachment":{"type":name}});
            assert_eq!(kind(&record), Kind::Conversation, "{name}");
            let tail = lines(&[record]);
            assert!(!tail_covered(&tail, false), "{name}");
            assert!(!tail_covered(&tail, true), "{name}");
        }
    }

    #[test]
    fn bookkeeping_past_a_summary_adds_nothing_and_a_call_or_a_continuation_does() {
        for kind in ["api-request-route", "repl-mode", "denial-counts", "history-suppression", "last-prompt"] {
            assert!(tail_covered(&lines(&[json!({"type":kind})]), false), "{kind}");
        }
        for record in [started("t", "ls"), delta("m"), json!({"type":"continued-in","continuedInSessionId":"x"})] {
            for skill_tail in [false, true] {
                assert!(!tail_covered(&lines(std::slice::from_ref(&record)), skill_tail), "{record}");
            }
        }
    }

    #[test]
    fn in_a_skills_tail_an_announced_call_needs_its_result() {
        // Announced before its message, as most are, and after it.
        let before = [started("t", "rm x"), delta("m-t"), call("t", "rm x"), result("t")];
        let after = [
            call("t", "rm x"),
            started("t", "rm x"),
            delta("m-t"),
            result("t"),
            json!({"type":"api-request-route"}),
            json!({"type":"repl-mode"}),
            json!({"type":"attachment","attachment":{"type":"environment"}}),
            json!({"type":"attachment","attachment":{"type":"date"}}),
            json!({"type":"attachment","attachment":{"type":"model"}}),
            json!({"type":"attachment","attachment":{"type":"total_tokens_reminder"}}),
        ];
        for tail in [&before[..], &after[..]] {
            assert!(tail_covered(&lines(tail), true));
            assert!(!tail_covered(&lines(tail), false), "the session's own turns");
            assert!(!tail_covered(&lines(&tail[..3]), true), "still running");
        }
        assert!(!tail_covered(&lines(&[call("t", "a"), result("t"), started("u", "b")]), true), "another began");
        assert!(!tail_covered(&lines(&[json!({"type":"call-started"}), call("t", "a"), result("t")]), true));
    }

    #[test]
    fn an_announced_call_is_recorded_only_by_its_own_message_with_the_same_input() {
        let recorded = |records: &[Value]| {
            let mut calls = Calls::default();
            records.iter().for_each(|r| calls.add(r));
            calls.all_recorded()
        };
        assert!(recorded(&[started("t", "ls"), call("t", "ls")]));
        assert!(recorded(&[call("t", "ls"), started("t", "ls"), delta("m-t")]));
        assert!(!recorded(&[started("t", "ls")]), "its message never came");
        assert!(!recorded(&[call("t", "ls"), started("t", "ls -a")]), "ran with another input");
        assert!(!recorded(&[call("t", "ls"), delta("other")]));
        assert!(!recorded(&[json!({"type":"call-started"})]));
    }
}
