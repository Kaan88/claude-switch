//! Read only the marked turn in the selected session, including notifications
//! and follow-ups. Terminal paint, queue admission and model text cannot ACK input.
use serde_json::Value;
use std::collections::HashSet;

#[derive(Default)]
pub struct Turn {
    pub started: bool,
    pub answer: String,
    message_id: String,
    background: HashSet<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    Ignore,
    Progress,
    Delivered,
    Complete,
}

impl Turn {
    pub fn background_count(&self) -> usize {
        self.background.len()
    }

    pub fn read(&mut self, ev: &Value, sid: &str, marker: &str, pending: Option<&str>) -> Result<Event, String> {
        let kind = ev["type"].as_str().unwrap_or_default();
        if ev["sessionId"] != sid
            || ev["isSidechain"] == true
            || !(matches!(kind, "assistant" | "system" | "user")
                || kind == "attachment" && ev["attachment"]["type"] == "queued_command")
        {
            return Ok(Event::Ignore);
        }
        if ev["entrypoint"] != "cli" {
            return Err("Expected an interactive Claude CLI transcript".into());
        }
        let msg = &ev["message"];
        let content = &msg["content"];
        let text = content
            .as_str()
            .or_else(|| content.as_array()?.iter().find(|b| b["type"] == "text")?["text"].as_str())
            .unwrap_or_default();
        if !self.started {
            self.started = kind == "user" && text.starts_with(marker);
            return Ok(if self.started { Event::Progress } else { Event::Ignore });
        }
        match kind {
            "attachment" => {
                let a = &ev["attachment"];
                let prompt = super::queued_prompt(a, false).and_then(Value::as_str);
                if a["humanTurn"] == true && pending.is_some() && prompt == pending {
                    self.answer.clear();
                    return Ok(Event::Delivered);
                }
            }
            "user" => {
                self.answer.clear();
                let result = &ev["toolUseResult"];
                if ev["isMeta"] != true && result.is_null() && pending == Some(text) {
                    return Ok(Event::Delivered);
                }
                if let Some(id) = result["backgroundTaskId"]
                    .as_str()
                    .or_else(|| (result["status"] == "async_launched").then(|| result["agentId"].as_str()).flatten())
                {
                    self.background.insert(id.to_owned());
                }
                if let Some(notice) = text.strip_prefix("<task-notification>") {
                    if let Some((_, rest)) = notice.split_once("<task-id>") {
                        if let Some((id, _)) = rest.split_once("</task-id>") {
                            self.background.remove(id);
                        }
                    }
                } else if !text.is_empty() && ev["isMeta"] != true && !text.starts_with("Stop hook feedback:") {
                    return Err("Unexpected second prompt in Claude worker session".into());
                }
            }
            "assistant" => {
                if ev["isApiErrorMessage"] == true || !ev["error"].is_null() {
                    return Err(format!("Claude Code API error: {}", text.chars().take(500).collect::<String>()));
                }
                let id = msg["id"].as_str().unwrap_or_default();
                if id != self.message_id {
                    self.answer.clear();
                    self.message_id = id.into();
                }
                if msg["stop_reason"] == "end_turn" {
                    for block in content.as_array().into_iter().flatten() {
                        if block["type"] == "text" {
                            self.answer.push_str(block["text"].as_str().unwrap_or_default());
                        }
                    }
                }
            }
            "system" if ev["subtype"] == "stop_hook_summary" && ev["preventedContinuation"] == true => {
                return Err("Claude Code stopped by a hook".into());
            }
            "system" if ev["subtype"] == "turn_duration" && self.background.is_empty() => {
                if self.answer.trim().is_empty() {
                    return Err("Claude turn ended without a complete answer".into());
                }
                return Ok(Event::Complete);
            }
            _ => {}
        }
        Ok(Event::Progress)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn resume_waits_for_this_prompt_and_background_completion() {
        let mut turn = Turn::default();
        let mut read = |mut ev: Value| {
            ev["sessionId"] = json!("id");
            ev["entrypoint"] = json!("cli");
            turn.read(&ev, "id", "marker", None)
        };
        let end = json!({"type":"system","subtype":"turn_duration"});
        let answer = json!({"type":"assistant","message":{"id":"a","stop_reason":"end_turn","content":[{"type":"text","text":"final"}]}});
        assert_eq!(read(answer.clone()).unwrap(), Event::Ignore);
        assert_eq!(read(end.clone()).unwrap(), Event::Ignore);
        read(json!({"type":"user","message":{"content":"marker\nprompt"}})).unwrap();
        read(json!({"type":"user","toolUseResult":{"backgroundTaskId":"job"}})).unwrap();
        read(answer.clone()).unwrap();
        assert_eq!(read(end.clone()).unwrap(), Event::Progress);
        read(json!({"type":"user","message":{"content":"<task-notification><task-id>job</task-id>"}})).unwrap();
        read(answer).unwrap();
        assert_eq!(read(end).unwrap(), Event::Complete);
        assert_eq!(turn.answer, "final");
    }

    #[test]
    fn receipts_require_the_right_source_and_payload() {
        let mut t = Turn { started: true, ..Default::default() };
        let mut ev = json!({"sessionId":"s","type":"attachment","entrypoint":"cli","attachment":{
            "type":"queued_command","commandMode":"prompt","origin":{"kind":"human"},"humanTurn":true,"prompt":"next"}});
        assert_eq!(t.read(&ev, "s", "marker", Some("other")).unwrap(), Event::Progress);
        assert_eq!(t.read(&ev, "s", "marker", Some("next")).unwrap(), Event::Delivered);
        ev["attachment"]["origin"]["kind"] = json!("peer");
        assert_eq!(t.read(&ev, "s", "marker", Some("next")).unwrap(), Event::Progress);
        ev["isSidechain"] = json!(true);
        assert_eq!(t.read(&ev, "s", "marker", Some("next")).unwrap(), Event::Ignore);
    }
}
