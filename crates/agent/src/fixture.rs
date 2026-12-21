//! Synthetic session files for the memory harness of the window's side (feature `fake`, never
//! packaged). A [`Spec`] says how many prompts, tool calls with results and answers a session has
//! and where it was compacted; [`write`] saves it in the record shape [`History`] writes, so
//! `Session::open_file` reads it like a session the window saved. The text is made up out of a
//! fixed list of words: nothing in it comes from a file, a session or a key of anyone's.

use std::io;
use std::path::Path;

use oi_kit_agent::operation::ConversationEffect;
use oi_kit_provider_types::conversation::message::Message;
use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock};
use serde_json::{Value, json};

use crate::history::History;

/// What a synthetic session holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spec {
    /// Prompts, each with a turn of tool calls and an answer.
    pub prompts: usize,
    /// Tool calls in each turn, each its own call and result.
    pub calls: usize,
    /// After which prompts, counted from 1, the conversation was compacted.
    pub compactions: Vec<usize>,
    /// Characters in a Read result, the largest kind; a Grep result has a third of it.
    pub result_chars: usize,
    /// Characters in each turn's answer, and in a compaction's summary.
    pub answer_chars: usize,
}

impl Default for Spec {
    fn default() -> Self {
        Spec { prompts: 15, calls: 10, compactions: Vec::new(), result_chars: 2_000, answer_chars: 300 }
    }
}

impl Spec {
    /// The "long session" case: 450 calls, compacted twice, about 1.3 MB of text (about 300K
    /// tokens by the rule of four bytes a token).
    pub fn long() -> Self {
        Spec { prompts: 30, calls: 15, compactions: vec![10, 20], result_chars: 14_000, answer_chars: 1_500 }
    }
}

/// What [`write`] wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Written {
    /// The file, in bytes.
    pub file_bytes: u64,
    /// The text in the conversation at the end: prompts, the calls' inputs and results, the
    /// answers and the summaries.
    pub text_bytes: usize,
    /// Messages in the conversation at the end.
    pub messages: usize,
}

/// Saves the session `id` of `cwd` to `file`, in place of what was there.
pub fn write(file: &Path, id: &str, cwd: &Path, model: &str, spec: &Spec) -> io::Result<Written> {
    let _ = std::fs::remove_file(file);
    let (history, _) = History::open(file, id, cwd, model, Default::default())?;
    let mut seed = 0x9E37_79B9_7F4A_7C15;
    let mut messages: Vec<Message> = Vec::new();
    let mut text = 0usize;
    let mut clock = 0i64;
    for p in 1..=spec.prompts {
        let prompt = format!("Prompt {p}: {}.", prose(&mut seed, 200));
        text += prompt.len();
        let mut turn = vec![at(&mut clock, Message::user().with_text(prompt).with_generated_id_if_missing())];
        for c in 1..=spec.calls {
            let (name, input) = call(p, c, c % 7);
            let result = result(&mut seed, spec, c % 7);
            let id = format!("toolu_{p:03}_{c:03}");
            let mut request = CallToolRequestParams::new(name);
            request = request.with_arguments(input.as_object().cloned().unwrap_or_default());
            turn.push(at(
                &mut clock,
                Message::assistant().with_tool_request(&id, Ok(request)).with_generated_id_if_missing(),
            ));
            text += input.to_string().len() + result.len();
            turn.push(at(
                &mut clock,
                Message::user()
                    .with_tool_response(&id, Ok(CallToolResult::success(vec![ContentBlock::text(result)])))
                    .with_generated_id_if_missing(),
            ));
        }
        let answer = prose(&mut seed, spec.answer_chars);
        text += answer.len();
        turn.push(at(&mut clock, Message::assistant().with_text(answer).with_generated_id_if_missing()));
        for m in &turn {
            history.message(m, None)?;
        }
        messages.extend(turn);
        if spec.compactions.contains(&p) {
            let summary = format!("Summary after prompt {p}: {}", prose(&mut seed, spec.answer_chars));
            text += summary.len();
            let compacted = crate::compaction::compacted(&messages, &summary);
            history.change(&ConversationEffect::ReplaceConversation(compacted.clone()))?;
            messages = compacted.messages().to_vec();
            // The summary is dated now, later than anything made up before it: what follows is
            // later still.
            let now =
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
            clock = clock.max(now - BASE + 7);
        }
    }
    Ok(Written {
        file_bytes: std::fs::metadata(file).map_or(0, |m| m.len()),
        text_bytes: text,
        messages: messages.len(),
    })
}

/// The call's tool and input: Read, Grep, Glob, Bash, Edit, Write and TodoWrite in turn, with
/// the inputs Claude Code's tools take.
fn call(p: usize, _c: usize, kind: usize) -> (&'static str, Value) {
    let file = format!("src/module_{p}.rs");
    match kind {
        0 => ("Read", json!({"file_path": file})),
        1 => ("Grep", json!({"pattern": "fn item", "path": "src", "output_mode": "content", "-n": true})),
        2 => ("Glob", json!({"pattern": "src/**/*.rs"})),
        3 => ("Bash", json!({"command": format!("cargo test -p module_{p}"), "description": "Run the module's tests"})),
        4 => ("Edit", json!({"file_path": file, "old_string": "let count = 0;", "new_string": "let count = 1;"})),
        5 => ("Write", json!({"file_path": format!("notes/{p}.md"), "content": "## Notes\n\nA line of notes.\n"})),
        _ => (
            "TodoWrite",
            json!({"todos": [
                {"content": "Read the module", "status": "completed", "activeForm": "Reading the module"},
                {"content": "Change the count", "status": "in_progress", "activeForm": "Changing the count"},
                {"content": "Run the tests", "status": "pending", "activeForm": "Running the tests"}
            ]}),
        ),
    }
}

/// The call's result, as its tool would give it.
fn result(seed: &mut u64, spec: &Spec, kind: usize) -> String {
    match kind {
        0 => prose(seed, spec.result_chars),
        1 => prose(seed, spec.result_chars / 3),
        2 => {
            let mut list = String::with_capacity(220);
            for i in 1..=12 {
                list.push_str("src/module_");
                list.push_str(&i.to_string());
                list.push_str(".rs\n");
            }
            list
        }
        3 => format!("{}\ntest result: ok. 24 passed; 0 failed; 0 ignored\n", prose(seed, 200)),
        4 | 5 => "ok".into(),
        _ => "Todos updated.".into(),
    }
}

/// `chars` of made-up text in lines of about 90 characters: words of a fixed list and a few
/// numbers, from `seed`.
fn prose(seed: &mut u64, chars: usize) -> String {
    const WORDS: [&str; 24] = [
        "fn", "let", "pub", "struct", "impl", "return", "if", "else", "match", "use", "mod", "self", "Some", "None",
        "Ok", "Err", "for", "in", "move", "static", "const", "type", "where", "crate",
    ];
    let mut out = String::with_capacity(chars + 32);
    let mut line = 0usize;
    while out.len() < chars {
        let next = xorshift(seed);
        let word = if next.is_multiple_of(5) {
            format!("item_{}", next % 997)
        } else if next.is_multiple_of(7) {
            format!("{}", next % 10_000)
        } else {
            WORDS[(next >> 8) as usize % WORDS.len()].to_owned()
        };
        if line > 90 {
            out.push_str(";\n");
            line = 0;
        } else if line > 0 {
            out.push(' ');
            line += 1;
        }
        out.push_str(&word);
        line += word.len();
    }
    out
}

fn xorshift(seed: &mut u64) -> u64 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    *seed
}

/// Where the made-up timestamps begin: 2023-11-14, far before any real session.
const BASE: i64 = 1_700_000_000;

/// `message`, a few seconds after the one before: the conversation's order.
fn at(clock: &mut i64, mut message: Message) -> Message {
    *clock += 7;
    message.created = BASE + *clock;
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(dir: &Path) -> crate::Config {
        let mut config =
            crate::Config::new(crate::Format::Anthropic, "http://127.0.0.1:9", crate::Secret::new(""), "m");
        config.cwd = dir.to_path_buf();
        config.claude_home = None;
        config
    }

    /// The file reads back as a session with everything the spec asked for, the compaction too.
    #[test]
    fn a_written_session_reads_back_whole() {
        let dir = std::env::temp_dir().join(format!("cs-agent-fixture-{}", uuid::Uuid::new_v4().simple()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("s.jsonl");
        let spec = Spec { prompts: 3, calls: 7, compactions: vec![2], result_chars: 900, answer_chars: 200 };
        let written = write(&file, "s", &dir, "sonnet", &spec).unwrap();
        assert!(written.text_bytes > 6_000 && written.file_bytes > written.text_bytes as u64, "{written:?}");
        let session = crate::Session::open_file("s", config(&dir), &file, std::sync::Arc::new(|| {})).unwrap();
        let messages = session.conversation().messages().to_vec();
        assert_eq!(messages.len(), written.messages);
        assert_eq!(written.messages, 3 * (2 * 7 + 2) + 2, "three turns and a compaction's two messages");
        assert_eq!(messages.iter().filter(|m| m.is_compaction_summary()).count(), 1);
        assert!(messages.windows(2).all(|w| w[0].created <= w[1].created), "in the order written");
        let shown = session.shown();
        let count = |of: fn(&crate::shown::ShownKind) -> bool| shown.iter().filter(|s| of(&s.kind)).count();
        assert_eq!(count(|k| matches!(k, crate::shown::ShownKind::Prompt(_))), 3);
        assert_eq!(count(|k| matches!(k, crate::shown::ShownKind::Compacted(_))), 1);
        assert_eq!(count(|k| matches!(k, crate::shown::ShownKind::Tool { result: Some(_), .. })), 21);
        assert_eq!(
            shown
                .iter()
                .map(|s| match &s.kind {
                    crate::shown::ShownKind::Prompt(t) => t.len(),
                    crate::shown::ShownKind::Answer(t) => t.len(),
                    crate::shown::ShownKind::Compacted(t) => t.len(),
                    crate::shown::ShownKind::Tool { input, result: Some((t, _)), .. } =>
                        input.to_string().len() + t.len(),
                    _ => 0,
                })
                .sum::<usize>(),
            written.text_bytes,
            "the text counted is the text read"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
