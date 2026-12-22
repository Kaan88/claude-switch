//! Claude Switch: hearing that a streamed answer goes on. The parsers give nothing for a piece of
//! thinking or of a tool call's arguments, so a model that streams either for minutes would look
//! like one that does not answer.

use std::sync::OnceLock;

use futures::{Stream, StreamExt};

static HEARD: OnceLock<fn()> = OnceLock::new();

/// `heard` is called for every line of an answer, on the task that reads it. The first caller stays.
pub fn listen(heard: fn()) {
    let _ = HEARD.set(heard);
}

/// `stream`, a parser's lines, with [`listen`]'s function told of each that is part of an answer.
pub(crate) fn watched<S>(stream: S) -> futures::stream::Inspect<S, fn(&anyhow::Result<String>)>
where
    S: Stream<Item = anyhow::Result<String>>,
{
    stream.inspect(|line| {
        if line.as_ref().is_ok_and(|line| answers(line)) {
            if let Some(heard) = HEARD.get() {
                heard();
            }
        }
    })
}

/// Whether a line carries part of an answer. What a server or a proxy sends on a timer to keep the
/// connection open does not (a comment, an empty line, a `ping` event): it says that the connection
/// is there, not that anything works on the request.
pub fn answers(line: &str) -> bool {
    let line = line.trim();
    let data = match line.strip_prefix("data:") {
        Some(data) => data.trim(),
        // Ollama and Google may send plain JSON lines.
        None if line.starts_with(['{', '[', ',']) => line,
        None => return false,
    };
    if data.is_empty() {
        return false;
    }
    // Only a short line can be one: a long one is not read twice.
    if data.len() > 200 {
        return true;
    }
    let value: serde_json::Value = match serde_json::from_str(data) {
        Ok(value) => value,
        Err(_) => return true,
    };
    !matches!(
        value.get("type").and_then(|kind| kind.as_str()),
        Some("ping" | "keepalive" | "keep-alive" | "heartbeat")
    ) && value.as_object().is_none_or(|fields| !fields.is_empty())
}
