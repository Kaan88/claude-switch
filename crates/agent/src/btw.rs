//! A side question uses the effective model context in an independent, tool-free request.

use std::collections::HashSet;
use std::io::{self, Write};

use oi_kit_provider_types::conversation::message::{Message, MessageContent};
use oi_kit_provider_types::conversation::{Conversation, fix_conversation, merge_consecutive_messages_for_request};
use oi_kit_provider_types::model::ModelConfig;
use rmcp::model::{ContentBlock, Role};
use tokio_util::sync::CancellationToken;

use crate::Config;

const INSTRUCTIONS: &str =
    "Answer only the following side question about this conversation. Do not continue its task or call tools.";

#[derive(Debug, Default)]
pub struct SideAnswer {
    pub text: String,
    pub context_note: Option<&'static str>,
    pub usage: crate::Usage,
    pub cost_nanos: Option<u64>,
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

/// The endpoint with its saved key, the model with the session's rule for pictures, and what keeps
/// every key the session used out of the answer.
type Settings = (Config, ModelConfig, crate::redact::Redactor);

pub struct SideRequest {
    /// The settings as the turn's own request takes them: the endpoint with its saved key, and
    /// the model with the session's rule for pictures.
    settings: Box<dyn FnOnce() -> Result<Settings, String> + Send>,
    history: Box<dyn FnOnce() -> Conversation + Send>,
    question: String,
    cancel: SideCancel,
}

impl SideRequest {
    pub(crate) fn new(
        question: String,
        settings: impl FnOnce() -> Result<Settings, String> + Send + 'static,
        history: impl FnOnce() -> Conversation + Send + 'static,
    ) -> Self {
        Self { settings: Box::new(settings), history: Box::new(history), question, cancel: SideCancel::default() }
    }

    pub fn cancellation(&self) -> SideCancel {
        self.cancel.clone()
    }

    /// Its answer, or why there is none; never a panic, which nobody would tell the user of.
    pub fn run(self) -> Result<SideAnswer, String> {
        crate::panics::caught_now(|| self.ask()).unwrap_or_else(|_| Err(crate::panics::SIDE.into()))
    }

    fn ask(self) -> Result<SideAnswer, String> {
        crate::runtime::get().block_on(async {
            tokio::select! {
                biased;
                _ = self.cancel.0.cancelled() => Err("The side question was canceled.".into()),
                result = async {
                    let settings = (self.settings)()?;
                    answer(&settings, &(self.history)(), &self.question).await
                } => result,
            }
        })
    }
}

async fn answer(settings: &Settings, history: &Conversation, question: &str) -> Result<SideAnswer, String> {
    let (config, model, redactor) = settings;
    let failed = || "The model could not answer the side question.".to_owned();
    // No conversation header, provider-session state, tool definitions or Session runner.
    let client = crate::provider::build(config).map_err(|_| failed())?;
    let window =
        client.provider.get_context_limit(config.base_model(), config.context_window.map(|w| w as usize)).await;
    let output = model.max_output_tokens().max(0) as usize;
    let question = redactor.text(question);
    let ask = Message::user().with_text(format!("{INSTRUCTIONS}\n\n{question}"));
    // Pictures stay in: the client keeps or omits them by the session's rule, as for the turn.
    let mut messages = model_context(history, client.provider.get_name());
    redactor.messages(&mut messages)?;
    let budget = window.saturating_sub(output + text_tokens(&config.system_prompt) + message_tokens(&ask) + 32);
    let context_note = fit_context(&mut messages, budget)?;
    messages.push(ask);
    let (fixed, _) = fix_conversation(Conversation::new_unvalidated(messages));
    let mut messages = merge_consecutive_messages_for_request(fixed.messages().clone());
    // Asked while the turn's tools run, it holds results the gateway's run still waits for.
    if config.provider.is_none() && config.signed.is_none() {
        messages = crate::provider::detached(&messages, crate::provider::Asker::Aside).into_owned();
    }
    let (reply, usage) = client
        .provider
        .complete(model, &redactor.text(&config.system_prompt), &messages, &[])
        .await
        .map_err(|_| failed())?;
    // One call of its own: never the sum of a turn's calls.
    let usage = crate::Usage::from_provider(&usage, 1);
    let cost_nanos =
        crate::probe::estimate_cost(config.catalogue(), &config.model, &usage).map(|usd| (usd * 1e9).round() as u64);
    let text = reply.as_concat_text();
    let text = if text.trim().is_empty() {
        "The model returned no text for the side question.".to_owned()
    } else {
        redactor.text(&text).into_owned()
    };
    Ok(SideAnswer { text, context_note, usage, cost_nanos })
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

/// A message of the user's that starts a turn. The app's note of the date and the branch follows
/// a message and belongs to its turn, as a tool result does.
fn turn_start(message: &Message) -> bool {
    message.role == Role::User
        && !crate::news::is_news(message)
        && message.get_tool_response_ids().is_empty()
        && !crate::prompt::is_note(message)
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
    fn side_question_reads_the_conversation_on_its_worker() {
        let model = FakeModel::start(vec![anthropic_turn(&["OK"], &[], Tokens::default())]);
        let config = Config::new(Format::Anthropic, &model.url, Secret::new(""), "sonnet");
        // An early answer far beyond the recent messages a summary keeps, and the prompt before it.
        let history = Conversation::new_unvalidated([
            Message::assistant().with_text("early-answer ".repeat(8000)),
            Message::user().with_text("before-compaction"),
        ]);
        let session = Session::open("side-worker", config, history, Arc::new(|| {})).unwrap();
        let work = session.side_question("Question".into());
        session.compact("worker-snapshot", session.version()).unwrap();
        std::thread::spawn(move || work.run()).join().unwrap().unwrap();
        let wire = model.model_requests()[0].json()["messages"].to_string();
        // What the model reads after the summary: the summary and the recent messages it keeps.
        assert!(wire.contains("worker-snapshot") && wire.contains("before-compaction"), "{wire}");
        assert!(!wire.contains("early-answer"), "{wire}");
    }

    #[test]
    fn side_questions_use_session_vision_and_report_provider_usage() {
        let model =
            FakeModel::start(vec![anthropic_turn(&["OK"], &[], Tokens { input: 437, output: 9, ..Tokens::default() })]);
        let config = Config::new(Format::Anthropic, &model.url, Secret::new(""), "claude-sonnet-4-5");
        let history =
            Conversation::new_unvalidated([Message::user().with_text("Image prompt").with_image("AQID", "image/png")]);
        let session = Session::open("side-vision", config, history, Arc::new(|| {})).unwrap();
        let answer = session.side_question("Question".into()).run().unwrap();
        let requests = model.model_requests();
        let request = requests[0].json();
        assert_eq!(request["messages"].to_string().contains("AQID"), session.supports_images());
        assert_eq!(request["max_tokens"], crate::config::MIN_MAX_TOKENS);
        assert_eq!((answer.usage.input, answer.usage.output), (437, 9));
        assert!(answer.cost_nanos.is_some_and(|cost| cost > 0));
    }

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
        let settings = crate::provider::build(&config).unwrap().model;
        let redactor = crate::redact::Redactor::new(&config.api_key);
        let request =
            SideRequest::new("Cancel this".into(), move || Ok((config, settings, redactor)), Conversation::default);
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
        let settings =
            crate::provider::build(&config).unwrap().model.with_max_tokens(Some(512)).with_vision_support(true);
        let redactor = crate::redact::Redactor::new(&config.api_key);
        let request = SideRequest::new(
            "Side prompt".into(),
            move || Ok((config, settings, redactor)),
            move || Conversation::new_unvalidated(messages),
        );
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
            "tool-output-start",
            "recent-answer",
        ] {
            assert!(messages.contains(kept), "{kept}");
        }
        // The last round's call goes under another name ([`crate::provider::detached`]).
        for omitted in ["hidden-by-compaction", "old-turn-", "old-untorn-answer", "tool-output-tail", "test-call"] {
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
        for field in ["model", "max_tokens", "output_config", "system"] {
            assert_eq!(requests[0].json()[field], requests[1].json()[field], "{field}");
        }
        assert_eq!(requests[0].header("anthropic-version"), requests[1].header("anthropic-version"));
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

    /// The note of the date and the branch follows the message it belongs to. When earlier turns
    /// are omitted, a message that went in mid-turn keeps its fresh note, or goes with it.
    #[test]
    fn a_steered_message_keeps_its_fresh_note_when_earlier_turns_are_omitted() {
        use oi_kit_provider_types::conversation::message::MessageMetadata;
        use rmcp::model::{CallToolRequestParams, CallToolResult};

        let folder = std::env::temp_dir().join(format!("cs-btw-note-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(folder.join(".git")).unwrap();
        std::fs::write(folder.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        let told = crate::prompt::note(&folder);
        std::fs::write(folder.join(".git/HEAD"), "ref: refs/heads/feature\n").unwrap();
        let fresh = crate::prompt::note(&folder);
        let _ = std::fs::remove_dir_all(&folder);
        let note = |text: String| Message::user().with_text(text).with_metadata(MessageMetadata::agent_only());
        let steered = Message::user().with_text("and use tabs").with_steer();
        let answer = Message::assistant().with_text("recent-answer");
        let turn = || {
            vec![
                Message::user().with_text(format!("old-turn-{}", "x".repeat(7200))),
                Message::assistant().with_text("old-untorn-answer"),
                Message::user().with_text("recent-prompt"),
                note(told.clone()),
                Message::assistant()
                    .with_content(MessageContent::tool_request("test-call", Ok(CallToolRequestParams::new("Read")))),
                Message::user().with_content(MessageContent::tool_response(
                    "test-call",
                    Ok(CallToolResult::success(vec![ContentBlock::text("tool-output")])),
                )),
                steered.clone(),
                note(fresh.clone()),
                answer.clone(),
            ]
        };
        let said = |messages: &[Message]| messages.iter().map(|m| m.as_concat_text()).collect::<Vec<_>>().join("\n");
        let (fresh_cost, steered_cost) = (message_tokens(&note(fresh.clone())), message_tokens(&steered));
        // Room for the fresh note and the answer alone: the note does not go without its message.
        let mut messages = turn();
        let omitted = fit_context(&mut messages, fresh_cost + message_tokens(&answer) + 4).unwrap();
        assert_eq!(omitted, Some("Some turns were omitted to fit the model's context window."));
        assert!(!said(&messages).contains("feature"), "a note without its message: {}", said(&messages));
        // Room for the message too: the two come together.
        let mut messages = turn();
        assert!(fit_context(&mut messages, fresh_cost + message_tokens(&answer) + 4 + steered_cost).unwrap().is_some());
        let shown = said(&messages);
        assert!(shown.contains("and use tabs") && shown.contains("feature"), "{shown}");
    }
}
