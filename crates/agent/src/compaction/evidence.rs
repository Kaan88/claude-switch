//! The normal Handover is always safe for the configured outside writer.
//! Only the verified native destination may substitute a private transcript.
use std::ops::Deref;
use std::sync::Arc;

use claude_switch_core::compact::{Handover, excerpt};
use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::conversation::message::MessageContent;
use rmcp::model::Role;

use crate::{Config, redact::Redactor};

pub struct Snapshot {
    owner: Config,
    history: Conversation,
}

impl Snapshot {
    pub(crate) fn new(owner: &Config, history: Conversation) -> Self {
        Self { owner: owner.clone(), history }
    }

    fn matches(&self, writer: &Config) -> bool {
        let owner = &self.owner;
        owner.base_url == writer.base_url
            && owner.format == writer.format
            && owner.model == writer.model
            && owner.api_key == writer.api_key
            && match (&owner.signed, &writer.signed) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b) && !a.is_ended(),
                _ => false,
            }
    }
}

pub struct Evidence {
    pub(super) public: Handover,
    pub(super) source: Snapshot,
}

impl Deref for Evidence {
    type Target = Handover;
    fn deref(&self) -> &Self::Target {
        &self.public
    }
}

impl Evidence {
    /// Resolve after fallback. The immutable destination checked here is
    /// passed to every send, including retries and merges.
    pub fn make_for(
        &self,
        writer: &Config,
        focus: &str,
        mut send: impl FnMut(&Config, &str) -> Result<String, String>,
    ) -> Result<String, String> {
        // Leave room for the more explicit retry request.
        let budget = super::Policy::local_part_chars(writer).saturating_sub(256);
        let send = |input: &str| send(writer, input);
        if !self.source.matches(writer) {
            return self.public.make(focus, budget, send);
        }
        // Leave the other half for the answer, framing and system prompt.
        // Count even a dense byte as a token, including escaped JSON.
        let focus = excerpt(focus, budget / 12);
        let parts = parts(&self.source, budget.saturating_sub(2048 + encoded(&focus)).max(256));
        self.public.make_private(&focus, budget, &parts, send)
    }
}

fn encoded(s: &str) -> usize {
    serde_json::to_string(s).expect("text").len() - 2
}

// Stable boundaries: reserve the larger excerpt for the newest result
// of each part. Once a part closes, later messages cannot change its bytes.
fn parts(source: &Snapshot, budget: usize) -> Vec<String> {
    let redact = Redactor::new(&source.owner.api_key);
    let mut out = Vec::new();
    let mut part = String::new();
    let mut room = budget;
    let mut recent: Option<std::ops::Range<usize>> = None;
    for m in source.history.messages() {
        if !super::visible(m) || m.is_compaction_summary() {
            continue;
        }
        for block in m.agent_visible_content().content {
            let (label, text, result) = match block {
                MessageContent::Text(t) => (
                    if m.role == Role::User { "User" } else { "Assistant" }.to_owned(),
                    crate::steer::unwrap(&t.text).to_owned(),
                    None,
                ),
                MessageContent::ToolRequest(r) => {
                    let Ok(call) = r.tool_call else { continue };
                    (format!("Call {} {}", r.id, call.name), serde_json::json!(call.arguments).to_string(), None)
                }
                MessageContent::ToolResponse(r) => {
                    let (text, failed) = match r.tool_result {
                        Ok(v) => {
                            let mut blocks: Vec<_> = v
                                .content
                                .iter()
                                .map(|b| {
                                    if let Some(t) = b.as_text() {
                                        t.text.clone()
                                    } else if super::picture(b).is_some() {
                                        "[image]".into()
                                    } else {
                                        serde_json::json!(b).to_string()
                                    }
                                })
                                .collect();
                            if let Some(data) = v.structured_content {
                                blocks.push(data.to_string());
                            }
                            (blocks.join("\n"), v.is_error == Some(true))
                        }
                        Err(e) => (e.to_string(), true),
                    };
                    (format!("{} {}", if failed { "Failed" } else { "Result" }, r.id), text, Some(failed))
                }
                MessageContent::Image(_) => ("User".into(), "[image]".into(), None),
                _ => continue,
            };
            let text = redact.debug_text(&format!("{label}: {text}"));
            let mut text = text.as_str();
            // Unlike bulky tool output, split long prompts and arguments
            // across parts so a decision in the middle is not discarded.
            if result.is_none() {
                while text.len() + 2 > budget || encoded(text) + 2 > budget {
                    let mut n = text.floor_char_boundary((budget - 2).min(text.len()));
                    while encoded(&text[..n]) + 2 > budget {
                        n = text.floor_char_boundary(n / 2);
                    }
                    if !part.is_empty() {
                        out.push(std::mem::take(&mut part));
                    }
                    out.push(text[..n].to_owned());
                    text = &text[n..];
                    recent = None;
                    room = budget;
                }
            }
            let cap = match result {
                Some(true) => 6000,
                Some(false) => 4000,
                None => budget,
            };
            let mut line = excerpt(text, cap).into_owned();
            while encoded(&line) + 2 > budget {
                line = excerpt(text, line.len() / 2).into_owned();
            }
            let cost = encoded(&line) + 2;
            if cost > room {
                out.push(std::mem::take(&mut part));
                room = budget;
                recent = None;
            }
            if result == Some(false) {
                if let Some(range) = recent {
                    let shorter = excerpt(&part[range.clone()], 1200).into_owned();
                    part.replace_range(range, &shorter);
                }
                recent = Some(part.len()..part.len() + line.len());
            }
            room -= cost;
            part.push_str(&line);
            part.push('\n');
        }
    }
    out.push(part);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use oi_kit_provider_types::conversation::message::Message;
    use rmcp::model::{CallToolResult, ContentBlock};

    #[test]
    fn old_results_shrink_before_recent_results_and_errors() {
        let result = |id, letter: &str, failed| {
            let content = vec![ContentBlock::text(format!("start{}end", letter.repeat(8000)))];
            let value = if failed { CallToolResult::error(content) } else { CallToolResult::success(content) };
            Message::user().with_tool_response(id, Ok(value))
        };
        let config = Config::new(crate::Format::Anthropic, "", Default::default(), "test");
        let source = Snapshot::new(
            &config,
            Conversation::new_unvalidated([
                result("old", "x", false),
                result("failure", "y", true),
                result("recent", "z", false),
            ]),
        );
        let text = parts(&source, 16_000).join("");
        assert_eq!(text.matches("start").count(), 3);
        assert_eq!(text.matches("end").count(), 3);
        assert!(text.matches('x').count() < 1200);
        assert!(text.matches('y').count() > 5500 && text.matches('z').count() > 3500);
    }

    #[test]
    fn private_evidence_needs_the_same_address_format_model_key_and_live_sign_in() {
        use crate::chatgpt::{Grant, Signed};
        let owner =
            Config::new(crate::Format::Anthropic, "http://gateway", crate::Secret::new("sk-first-key"), "sonnet");
        assert!(Snapshot::new(&owner, Conversation::empty()).matches(&owner.clone()));
        for other in [
            Config::new(crate::Format::Anthropic, "http://gateway", crate::Secret::new("sk-first-key"), "opus"),
            Config::new(crate::Format::OpenAi, "http://gateway", crate::Secret::new("sk-first-key"), "sonnet"),
            Config::new(crate::Format::Anthropic, "http://gateway/v1", crate::Secret::new("sk-first-key"), "sonnet"),
            Config::new(crate::Format::Anthropic, "http://gateway", crate::Secret::new("sk-second-key"), "sonnet"),
        ] {
            assert!(!Snapshot::new(&owner, Conversation::empty()).matches(&other));
        }
        // A sign-in is the same one only while the very same live sign-in is meant.
        let grant = || Grant {
            client_id: String::new(),
            access: String::new(),
            refresh: String::new(),
            id_token: None,
            expires_at: 0,
            scope: String::new(),
            email: None,
        };
        let mut signed = owner.clone();
        signed.signed = Some(Signed::new(grant(), String::new(), |_| {}));
        let snapshot = Snapshot::new(&signed, Conversation::empty());
        assert!(!snapshot.matches(&owner), "a sign-in against a key");
        let live = signed.signed.clone().unwrap();
        signed.signed = Some(live.clone());
        assert!(snapshot.matches(&signed));
        signed.signed = Some(Signed::new(grant(), String::new(), |_| {}));
        assert!(!snapshot.matches(&signed), "another sign-in of the same account");
        live.end();
        signed.signed = Some(live);
        assert!(!snapshot.matches(&signed), "a sign-in that ended");
    }

    #[test]
    fn private_parts_never_carry_the_sessions_key() {
        use rmcp::model::CallToolRequestParams;
        let key = "sk-fixture-key-4701";
        let config = Config::new(crate::Format::Anthropic, "http://gateway", crate::Secret::new(key), "sonnet");
        let mut call = CallToolRequestParams::new("Bash");
        call.arguments = Some(serde_json::json!({"command": format!("echo {key}")}).as_object().unwrap().clone());
        let source = Snapshot::new(
            &config,
            Conversation::new_unvalidated([
                Message::user().with_text(format!("the key is {key}")),
                Message::assistant().with_tool_request("send", Ok(call)),
                Message::user().with_tool_response(
                    "send",
                    Ok(CallToolResult::error(vec![ContentBlock::text(format!("declined for {key}"))])),
                ),
                Message::assistant().with_text(format!("it said {key}")),
            ]),
        );
        let text = parts(&source, 16_000).join("");
        assert!(text.contains("the key is [key removed]"), "{text}");
        assert!(text.contains("echo [key removed]") && text.contains("declined for [key removed]"), "{text}");
        assert!(!text.contains(key) && text.contains("it said [key removed]"), "{text}");
    }
}
