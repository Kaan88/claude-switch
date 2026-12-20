//! A side question uses the effective model context in an independent, tool-free request.

use std::collections::HashSet;
use std::io::{self, Write};

use oi_kit_provider_types::conversation::message::{Message, MessageContent};
use oi_kit_provider_types::conversation::{Conversation, fix_conversation, merge_consecutive_messages_for_request};
use rmcp::model::{ContentBlock, Role};
use tokio_util::sync::CancellationToken;

use crate::Config;

const INSTRUCTIONS: &str =
    "Answer only the following side question about this conversation. Do not continue its task or call tools.";

#[derive(Debug)]
pub struct SideAnswer {
    pub text: String,
    pub context_note: Option<&'static str>,
}

#[derive(Clone, Default)]
pub struct SideCancel(CancellationToken);

impl SideCancel {
    pub fn cancel(&self) {
        self.0.cancel();
    }

    #[cfg(any(test, feature = "fake"))]
    pub fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }
}

pub struct SideRequest {
    config: Config,
    history: Conversation,
    question: String,
    cancel: SideCancel,
}

impl SideRequest {
    pub(crate) fn new(config: Config, history: Conversation, question: String) -> Self {
        Self { config, history, question, cancel: SideCancel::default() }
    }

    pub fn cancellation(&self) -> SideCancel {
        self.cancel.clone()
    }

    pub fn run(self) -> Result<SideAnswer, String> {
        crate::runtime::get().block_on(async {
            tokio::select! {
                biased;
                _ = self.cancel.0.cancelled() => Err("The side question was canceled.".into()),
                result = answer(&self.config, &self.history, &self.question) => result,
            }
        })
    }
}

async fn answer(config: &Config, history: &Conversation, question: &str) -> Result<SideAnswer, String> {
    let failed = || "The model could not answer the side question.".to_owned();
    // No conversation header, provider-session state, tool definitions or Session runner.
    let client = crate::provider::build(config).map_err(|_| failed())?;
    let window = client.provider.get_context_limit(&config.model, config.context_window.map(|w| w as usize)).await;
    let output = (window / 8).clamp(256, 4096);
    let model = client.model.with_max_tokens(Some(output as i32)).with_vision_support(true);
    let ask = Message::user().with_text(format!("{INSTRUCTIONS}\n\n{question}"));
    let mut messages = model_context(history, client.provider.get_name());
    let budget = window.saturating_sub(output + text_tokens(&config.system_prompt) + message_tokens(&ask) + 32);
    let context_note = fit_context(&mut messages, budget)?;
    messages.push(ask);
    let (fixed, _) = fix_conversation(Conversation::new_unvalidated(messages));
    let messages = merge_consecutive_messages_for_request(fixed.messages().clone());
    let (reply, _) =
        client.provider.complete(&model, &config.system_prompt, &messages, &[]).await.map_err(|_| failed())?;
    let text = reply.as_concat_text();
    if text.trim().is_empty() {
        return Err("The model returned no text for the side question.".into());
    }
    Ok(SideAnswer { text, context_note })
}

fn model_context(history: &Conversation, provider: &str) -> Vec<Message> {
    let mut messages = history.agent_visible_messages();
    let results: HashSet<String> = messages.iter().flat_map(|m| m.get_tool_response_ids()).map(str::to_owned).collect();
    for message in &mut messages {
        let foreign = message.metadata.inference.as_ref().is_some_and(|i| i.provider != provider);
        message.content.retain(|part| match part {
            MessageContent::ToolRequest(call) => results.contains(&call.id),
            MessageContent::Thinking(t) if foreign => t.signature.is_empty(),
            MessageContent::RedactedThinking(_) if foreign => false,
            _ => true,
        });
    }
    messages.retain(|m| !m.content.is_empty());
    messages
}

fn fit_context(messages: &mut Vec<Message>, budget: usize) -> Result<Option<&'static str>, String> {
    if messages.iter().map(message_tokens).sum::<usize>() <= budget {
        return Ok(None);
    }

    let summary_end = messages.iter().rposition(Message::is_compaction_summary).map_or(0, |i| {
        // Preserve the summary and any continuation blocks ahead of the next user turn.
        messages[i + 1..].iter().position(turn_start).map_or(messages.len(), |j| i + 1 + j)
    });
    let summary_cost = messages[..summary_end].iter().map(message_tokens).sum::<usize>();
    if summary_cost > budget {
        return Err("The side question and conversation summary exceed the model's context window.".into());
    }

    // Prefer retaining calls and their results with shortened output to removing those turns.
    let cap = (budget / 16).clamp(64, 2048);
    let mut shortened = false;
    let mut remaining = budget - summary_cost;
    let mut start = messages.len();
    while start > summary_end {
        let first = messages[summary_end..start].iter().rposition(turn_start).map_or(summary_end, |i| summary_end + i);
        let turn = &mut messages[first..start];
        let original_cost = turn.iter().map(message_tokens).sum::<usize>();
        let mut shortened_turn = false;
        if original_cost > remaining {
            for message in turn.iter_mut() {
                shortened_turn |= shorten_tool_results(message, cap);
            }
        }
        let cost = if shortened_turn { turn.iter().map(message_tokens).sum::<usize>() } else { original_cost };
        if cost > remaining {
            break;
        }
        shortened |= shortened_turn;
        remaining -= cost;
        start = first;
    }

    let omitted = start > summary_end;
    messages.drain(summary_end..start);
    Ok(match (omitted, shortened) {
        (true, true) => {
            Some("Some turns were omitted and tool results were shortened to fit the model's context window.")
        }
        (true, false) => Some("Some turns were omitted to fit the model's context window."),
        (false, true) => Some("Some tool results were shortened to fit the model's context window."),
        (false, false) => None,
    })
}

fn turn_start(message: &Message) -> bool {
    message.role == Role::User && message.get_tool_response_ids().is_empty()
}

fn shorten_tool_results(message: &mut Message, cap: usize) -> bool {
    let mut changed = false;
    for part in &mut message.content {
        if let MessageContent::ToolResponse(response) = part
            && let Ok(result) = &mut response.tool_result
        {
            for block in &mut result.content {
                let Some(text) = block.as_text() else { continue };
                if text_tokens(&text.text) <= cap {
                    continue;
                }
                let mut end = (cap * 2).min(text.text.len());
                while !text.text.is_char_boundary(end) {
                    end -= 1;
                }
                let mut excerpt = text.clone();
                excerpt.text.truncate(end);
                excerpt.text.push_str(
                    "
[Tool output shortened for this side question.]",
                );
                *block = ContentBlock::Text(excerpt);
                changed = true;
            }
        }
    }
    changed
}

fn text_tokens(text: &str) -> usize {
    text.len().div_ceil(2)
}

// Estimate with headroom. Image data is priced as an image rather than as its wire base64.
fn message_tokens(message: &Message) -> usize {
    12 + message
        .content
        .iter()
        .map(|part| match part {
            MessageContent::Text(text) => text_tokens(&text.text),
            MessageContent::Image(_) => 2048,
            MessageContent::ToolResponse(response) => response.tool_result.as_ref().map_or_else(
                |error| wire_tokens(|out| serde_json::to_writer(out, error)),
                |result| {
                    16 + result
                        .structured_content
                        .as_ref()
                        .map_or(0, |json| wire_tokens(|out| serde_json::to_writer(out, json)))
                        + result
                            .content
                            .iter()
                            .map(|block| block.as_text().map_or(2048, |s| text_tokens(&s.text)))
                            .sum::<usize>()
                },
            ),
            other => wire_tokens(|out| serde_json::to_writer(out, other)),
        })
        .sum::<usize>()
}

#[derive(Default)]
struct Bytes(usize);

impl Write for Bytes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn wire_tokens(write: impl FnOnce(&mut Bytes) -> serde_json::Result<()>) -> usize {
    let mut bytes = Bytes::default();
    let _ = write(&mut bytes);
    bytes.0.div_ceil(2)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{FakeModel, Reply, Tokens, anthropic_turn};
    use crate::{Format, Secret, Session};
    use std::sync::{Arc, mpsc};
    use std::time::{Duration, Instant};

    #[test]
    fn side_question_keeps_only_the_model_context_before_staged_undo() {
        use oi_kit_provider_types::conversation::message::{Message, MessageMetadata};
        let model = FakeModel::start(vec![anthropic_turn(&["OK"], &[], Tokens::default())]);
        let mut config = Config::new(Format::Anthropic, &model.url, Secret::new(""), "sonnet");
        config.system_prompt = "Test.".into();
        let mut undone = Message::user().with_text("undone-fixture");
        undone.id = Some("undo-here".into());
        let history = Conversation::new_unvalidated([
            Message::user().with_text("visible-fixture"),
            Message::assistant().with_text("hidden-fixture").with_metadata(MessageMetadata::user_only()),
            undone,
        ]);
        let session = Session::open("side-undo", config, history, Arc::new(|| {})).unwrap();
        session.stage_undo("undo-here", false).unwrap();
        let version = session.version();
        session.side_question("Question".into()).run().unwrap();
        let body = model.model_requests()[0].json()["messages"].to_string();
        assert!(body.contains("visible-fixture"));
        assert!(!body.contains("hidden-fixture") && !body.contains("undone-fixture"));
        assert_eq!(session.staged().unwrap().message_id, "undo-here");
        assert_eq!(session.version(), version);
    }

    #[test]
    fn a_side_question_cancels_while_the_provider_is_still_waiting() {
        let (_keep_open, gate) = mpsc::channel();
        let model =
            FakeModel::start(vec![Reply::Gate(gate, Box::new(anthropic_turn(&["Too late"], &[], Tokens::default())))]);
        let mut config = Config::new(Format::Anthropic, &model.url, Secret::new(""), "sonnet");
        config.context_window = Some(100_000);
        let request = SideRequest::new(config, Conversation::default(), "Cancel this".into());
        let cancel = request.cancellation();
        let (done, completed) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(request.run());
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while model.model_requests().is_empty() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        cancel.cancel();
        assert!(completed.recv_timeout(Duration::from_secs(2)).unwrap().unwrap_err().contains("canceled"));
    }

    #[test]
    fn side_context_keeps_compaction_and_whole_recent_turns_and_discloses_changes() {
        use rmcp::model::{CallToolRequestParams, CallToolResult};

        let model = FakeModel::start(vec![anthropic_turn(&["Side answer"], &[], Tokens::default())]);
        let mut config = Config::new(Format::Anthropic, &model.url, Secret::new(""), "sonnet");
        config.context_window = Some(4400);
        let old_turn = Message::user().with_text(format!("old-turn-{}", "x".repeat(7200)));
        let mut messages =
            crate::compaction::compacted(&[Message::user().with_text("hidden-by-compaction")], "summary-fixture")
                .messages()
                .to_vec();
        messages.extend([
            old_turn,
            Message::assistant().with_text("old-untorn-answer"),
            Message::user().with_text("recent-prompt").with_image("AQID", "image/png"),
            Message::assistant()
                .with_content(MessageContent::tool_request("test-call", Ok(CallToolRequestParams::new("Read")))),
            Message::user().with_content(MessageContent::tool_response(
                "test-call",
                Ok(CallToolResult::success(vec![ContentBlock::text(format!(
                    "tool-output-start-{}-tool-output-tail",
                    "y".repeat(6000)
                ))])),
            )),
            Message::assistant().with_text("recent-answer"),
        ]);
        let request = SideRequest::new(config, Conversation::new_unvalidated(messages), "Side prompt".into());
        let reply = request.run().unwrap();
        let note = reply.context_note.unwrap();
        assert!(note.contains("omitted") && note.contains("shortened"), "{note}");
        let requests = model.model_requests();
        let body = requests[0].json();
        assert!(body["tools"].as_array().is_none_or(Vec::is_empty));
        let messages = body["messages"].to_string();
        for kept in [
            "summary-fixture",
            "recent-prompt",
            "AQID",
            "tool_use",
            "tool_result",
            "test-call",
            "tool-output-start",
            "recent-answer",
        ] {
            assert!(messages.contains(kept), "{kept}");
        }
        for omitted in ["hidden-by-compaction", "old-turn-", "old-untorn-answer", "tool-output-tail"] {
            assert!(!messages.contains(omitted), "{omitted}");
        }
    }

    #[test]
    fn a_side_question_leaves_the_running_request_and_its_history_alone() {
        let (finish, gate) = mpsc::channel();
        let (wake, woke) = mpsc::channel();
        let model = FakeModel::start(vec![
            Reply::Gate(gate, Box::new(anthropic_turn(&["Main answer"], &[], Tokens::default()))),
            anthropic_turn(&["Side answer"], &[], Tokens::default()),
            anthropic_turn(&["Next answer"], &[], Tokens::default()),
        ]);
        let dir = std::env::temp_dir().join(format!("cs-btw-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let mut config = Config::new(Format::Anthropic, &model.url, Secret::new(""), "sonnet");
        config.cwd = dir.clone();
        config.claude_home = None;
        let session = Session::open(
            "main-session",
            config,
            Conversation::default(),
            Arc::new(move || {
                let _ = wake.send(());
            }),
        )
        .unwrap();
        session.send("Main prompt");
        let deadline = Instant::now() + Duration::from_secs(5);
        while model.model_requests().is_empty() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        let before = session.version();
        assert_eq!(session.side_question("Side prompt".into()).run().unwrap().text, "Side answer");
        assert!(session.is_running());
        assert_eq!(session.version(), before);
        let requests = model.model_requests();
        assert_eq!(requests[0].header(crate::provider::SESSION_HEADER), Some("main-session"));
        assert_eq!(requests[1].header(crate::provider::SESSION_HEADER), None);
        assert!(requests[1].json()["tools"].as_array().is_none_or(Vec::is_empty));
        assert!(requests[1].json()["messages"].to_string().contains("Main prompt"));
        finish.send(()).unwrap();
        while session.is_running() {
            woke.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        session.send("Next prompt");
        while session.is_running() {
            woke.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        let requests = model.model_requests();
        let first = requests[0].json();
        let next = requests[2].json();
        assert_eq!(requests[2].header(crate::provider::SESSION_HEADER), Some("main-session"));
        assert_eq!(first["system"], next["system"]);
        assert_eq!(first["tools"], next["tools"]);
        assert_eq!(first["messages"][0], next["messages"][0]);
        assert!(!next["messages"].to_string().contains("Side prompt"));
        drop(session);
        std::fs::remove_dir(dir).unwrap();
    }
}
