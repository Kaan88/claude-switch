//! Session action state for OpenCode v2:
//! - Slash command catalog (`GET /api/command`, `command.updated`) and dispatch (`POST /command`)
//! - Compaction (`POST /compact`, `session.compaction.{started,delta,ended,failed}`)
//! - Staged undo/redo (`POST /revert/stage`, `DELETE /revert`, `POST /revert/commit`,
//!   `session.revert.{staged,cleared,committed}`)

use std::collections::{HashSet, VecDeque};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::opencode_chat::types::{CommandInfo, CompactionState, RevertBusy, RevertFile, RevertInfo};

pub(super) const MAX_COMMAND_CATALOG_RETRIES: u8 = 2;
pub(super) const REVERT_IDLE_TIMEOUT: Duration = Duration::from_secs(10);

const MAX_COMMANDS: usize = 256;
const MAX_COMMAND_NAME_CHARS: usize = 96;
const MAX_COMMAND_DESC_CHARS: usize = 160;
const MAX_COMPACTION_PREVIEW_BYTES: usize = 16 * 1024;
const MAX_COMPACTION_INBOX_IDS: usize = 64;
const MAX_REVERT_FILES: usize = 256;

#[derive(Clone, Debug)]
pub(super) struct PendingSlashCommand {
    pub id: String,
    pub name: String,
    pub text: String,
    pub raw: String,
    pub in_flight: bool,
}

#[derive(Clone, Debug)]
pub(super) struct PendingRevertStage {
    pub message_id: String,
    pub files: bool,
    pub restore_text: Option<String>,
    pub waiting_for_idle: bool,
    pub wait_deadline: Option<Instant>,
}

/// Holds action-related state for a single OpenCode chat session.
#[derive(Default)]
pub(super) struct ActionsState {
    pub commands: Vec<CommandInfo>,
    pub commands_retries: u8,
    pub commands_retry_at: Option<Instant>,
    pub pending_command: Option<PendingSlashCommand>,

    pub compaction: CompactionState,
    compaction_inbox_ids: VecDeque<String>,

    pub revert: Option<RevertInfo>,
    pub revert_busy: Option<RevertBusy>,
    pub pending_revert_stage: Option<PendingRevertStage>,
    /// Tracks a `RevertStage` we initiated so `Update::PutBack` is emitted strictly once whether
    /// `session.revert.staged` or the HTTP 200 arrives first.
    staged_put_back: Option<(String, String)>,
}

/// Outcome of disconnecting while action state is active.
#[derive(Default)]
pub(super) struct DisconnectOutcome {
    pub notice: Option<String>,
    pub put_back: Option<(String, String)>,
}

impl ActionsState {
    /// Resets transient per-connection state and returns text from any unsettled slash command.
    pub(super) fn on_connected(&mut self) -> Option<(String, String)> {
        self.commands_retries = 0;
        self.commands_retry_at = None;
        // Never auto-retry a slash command or revert across reconnects.
        let put_back = self.pending_command.take().map(|cmd| (cmd.id, cmd.raw));
        self.compaction = CompactionState::Idle;
        self.revert_busy = None;
        self.pending_revert_stage = None;
        self.staged_put_back = None;
        put_back
    }

    pub(super) fn on_disconnected(&mut self) -> DisconnectOutcome {
        self.commands_retry_at = None;
        self.compaction = CompactionState::Idle;
        let mut out = DisconnectOutcome::default();
        if let Some(cmd) = self.pending_command.take() {
            out.put_back = Some((cmd.id, cmd.raw));
            if cmd.in_flight {
                out.notice = Some(format!(
                    "Lost connection while running /{} — check the conversation after reconnecting.",
                    cmd.name
                ));
            } else {
                out.notice = Some(format!("Lost connection before /{} could be sent.", cmd.name));
            }
        }
        if self.revert_busy.take().is_some() || self.pending_revert_stage.take().is_some() {
            out.notice = Some("Lost connection during undo/redo — resyncing after reconnect.".to_owned());
        }
        self.staged_put_back = None;
        out
    }

    pub(super) fn take_unsent_command(&mut self) -> Option<PendingSlashCommand> {
        if self.pending_command.as_ref().is_some_and(|c| !c.in_flight) { self.pending_command.take() } else { None }
    }

    pub(super) fn needs_session(&self) -> bool {
        self.pending_command.as_ref().is_some_and(|c| !c.in_flight)
    }

    pub(super) fn has_in_flight_revert(&self) -> bool {
        self.revert_busy.is_some() || self.pending_revert_stage.is_some()
    }

    pub(super) fn next_deadline(&self) -> Option<Instant> {
        let revert_due = self.pending_revert_stage.as_ref().and_then(|p| p.wait_deadline);
        [self.commands_retry_at, revert_due].into_iter().flatten().min()
    }

    pub(super) fn remember_compaction_inbox_id(&mut self, id: &str) {
        if id.is_empty() || self.compaction_inbox_ids.iter().any(|s| s == id) {
            return;
        }
        self.compaction_inbox_ids.push_back(id.to_owned());
        if self.compaction_inbox_ids.len() > MAX_COMPACTION_INBOX_IDS {
            self.compaction_inbox_ids.pop_front();
        }
    }

    pub(super) fn is_compaction_inbox_id(&self, id: &str) -> bool {
        self.compaction_inbox_ids.iter().any(|s| s == id)
    }

    pub(super) fn on_compaction_started(&mut self, data: &Value) {
        if let Some(input_id) = data.get("inputID").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            self.remember_compaction_inbox_id(input_id);
        }
        let reason = data.get("reason").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
        self.compaction = CompactionState::Running { reason, preview: String::new() };
    }

    pub(super) fn on_compaction_delta(&mut self, data: &Value) {
        let Some(delta) = data.get("text").or_else(|| data.get("delta")).and_then(Value::as_str) else {
            return;
        };
        if delta.is_empty() {
            return;
        }
        if !matches!(self.compaction, CompactionState::Running { .. }) {
            self.compaction = CompactionState::Running { reason: None, preview: String::new() };
        }
        if let CompactionState::Running { preview, .. } = &mut self.compaction
            && preview.len() < MAX_COMPACTION_PREVIEW_BYTES
        {
            let room = MAX_COMPACTION_PREVIEW_BYTES.saturating_sub(preview.len());
            if delta.len() <= room {
                preview.push_str(delta);
            } else {
                let mut end = room.min(delta.len());
                while end > 0 && !delta.is_char_boundary(end) {
                    end -= 1;
                }
                preview.push_str(&delta[..end]);
            }
        }
    }

    pub(super) fn on_compaction_ended(&mut self, data: &Value) -> String {
        self.compaction = CompactionState::Idle;
        ["summary", "description", "text"]
            .into_iter()
            .filter_map(|key| data.get(key).and_then(Value::as_str).map(str::trim))
            .find(|s| !s.is_empty())
            .unwrap_or("Conversation compacted.")
            .to_owned()
    }

    pub(super) fn on_compaction_failed(&mut self, error_text: Option<String>) -> String {
        self.compaction = CompactionState::Idle;
        match error_text.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(err) => format!("Compaction failed: {err}"),
            None => "Compaction failed.".to_owned(),
        }
    }

    pub(super) fn arm_put_back(&mut self, message_id: String, text: String) {
        if !text.is_empty() {
            self.staged_put_back = Some((message_id, text));
        }
    }

    pub(super) fn take_put_back_for(&mut self, message_id: &str) -> Option<String> {
        if self.staged_put_back.as_ref().is_some_and(|(id, _)| id == message_id) {
            self.staged_put_back.take().map(|(_, text)| text)
        } else {
            None
        }
    }

    pub(super) fn clear_put_back(&mut self) {
        self.staged_put_back = None;
    }
}

/// Parses `GET /api/command` response into a bounded, deduplicated, sorted catalog.
pub(super) fn parse_commands(body: &Value) -> Vec<CommandInfo> {
    let Some(arr) = body.get("data").and_then(Value::as_array).or_else(|| body.as_array()) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in arr.iter().take(MAX_COMMANDS * 2) {
        if out.len() >= MAX_COMMANDS {
            break;
        }
        let Some(raw_name) = item.get("name").and_then(Value::as_str) else { continue };
        let name = raw_name.trim().trim_start_matches('/');
        if name.is_empty()
            || name.chars().count() > MAX_COMMAND_NAME_CHARS
            || name.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            continue;
        }
        let key = name.to_ascii_lowercase();
        if !seen.insert(key) {
            continue;
        }
        let description = item.get("description").and_then(Value::as_str).map(sanitize_one_line).unwrap_or_default();
        out.push(CommandInfo { name: name.to_owned(), description });
    }
    out.sort_by_key(|a| a.name.to_ascii_lowercase());
    out
}

/// Parses a `Session.Revert` JSON object (`{messageID, partID?, snapshot?, files?}`).
pub(crate) fn parse_revert(value: &Value) -> Option<RevertInfo> {
    let obj = value.as_object()?;
    let message_id = obj.get("messageID").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_owned();
    let optional_string = |key| match obj.get(key).filter(|value| !value.is_null()) {
        Some(value) => value.as_str().filter(|s| !s.is_empty()).map(|s| Some(s.to_owned())),
        None => Some(None),
    };
    let part_id = optional_string("partID")?;
    let snapshot = optional_string("snapshot")?;
    let mut files = Vec::new();
    if let Some(value) = obj.get("files").filter(|value| !value.is_null()) {
        let arr = value.as_array()?;
        if arr.len() > MAX_REVERT_FILES {
            return None;
        }
        for f in arr {
            let path = f.get("file").and_then(Value::as_str).filter(|s| !s.is_empty())?;
            let additions = f.get("additions").and_then(Value::as_u64).unwrap_or(0).min(u32::MAX as u64) as u32;
            let deletions = f.get("deletions").and_then(Value::as_u64).unwrap_or(0).min(u32::MAX as u64) as u32;
            let status = f.get("status").and_then(Value::as_str).unwrap_or("modified").to_owned();
            files.push(RevertFile { file: path.to_owned(), additions, deletions, status });
        }
    }
    files.sort_by(|a, b| a.file.cmp(&b.file));
    Some(RevertInfo { message_id, part_id, snapshot, files, hidden_messages: 0 })
}

/// Validates both the session ID and the shape of the revert field before treating it as known.
pub(crate) fn session_revert(body: &Value, session: &str) -> Result<Option<RevertInfo>, ()> {
    let data = body.get("data").unwrap_or(body);
    if data.get("id").and_then(Value::as_str) != Some(session) {
        return Err(());
    }
    match data.get("revert").filter(|v| !v.is_null()) {
        Some(value) => parse_revert(value).map(Some).ok_or(()),
        None => Ok(None),
    }
}

fn sanitize_one_line(raw: &str) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    let mut last_space = true;
    for ch in raw.chars() {
        if count >= MAX_COMMAND_DESC_CHARS {
            break;
        }
        if ch.is_control() || ch.is_whitespace() {
            if !last_space {
                out.push(' ');
                count += 1;
                last_space = true;
            }
        } else {
            out.push(ch);
            count += 1;
            last_space = false;
        }
    }
    out.trim().to_owned()
}
