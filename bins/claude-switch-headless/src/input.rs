//! What comes in on stdin: one JSON object a line, a user message as Claude Code's
//! `--input-format stream-json` takes it. Anything else ends the job: a message that was not
//! understood must not be lost without a word.

use std::io::{BufRead, Read as _};

use claude_switch_agent::Prompt;
use serde_json::Value;

/// The longest line read: pictures come as base64 in it.
const MAX_LINE: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub uuid: Option<String>,
    pub prompt: Prompt,
}

/// The next line without its end; `None` at the end of the input.
pub fn line(input: &mut impl BufRead) -> Result<Option<String>, String> {
    let mut bytes = Vec::new();
    let read = input.take(MAX_LINE).read_until(b'\n', &mut bytes).map_err(|e| format!("Cannot read stdin: {e}"))?;
    if read == 0 {
        return Ok(None);
    }
    if read as u64 == MAX_LINE && bytes.last() != Some(&b'\n') {
        return Err("A line on stdin is longer than 64 MiB.".into());
    }
    while matches!(bytes.last(), Some(b'\n' | b'\r')) {
        bytes.pop();
    }
    String::from_utf8(bytes).map(Some).map_err(|_| "A line on stdin is not UTF-8.".into())
}

/// The user message of one line; the line itself is never repeated in an error.
pub fn message(line: &str) -> Result<Message, String> {
    let v: Value = serde_json::from_str(line)
        .map_err(|e| format!("A line on stdin is not JSON (it breaks off at column {}).", e.column()))?;
    if !v.is_object() || v["type"] != "user" {
        return Err("A line on stdin is not a user message: only \"type\": \"user\" is taken.".into());
    }
    if v["message"]["role"] != "user" {
        return Err("A user message on stdin has no \"message\" with \"role\": \"user\".".into());
    }
    let mut prompt = Prompt::default();
    match &v["message"]["content"] {
        Value::String(text) => prompt.text = text.clone(),
        Value::Array(blocks) => {
            let mut texts = Vec::new();
            for b in blocks {
                let source = &b["source"];
                let picture = (source["type"] == "base64")
                    .then(|| Some((source["media_type"].as_str()?, source["data"].as_str()?)))
                    .flatten();
                match (b["type"].as_str(), b["text"].as_str(), picture) {
                    (Some("text"), Some(text), _) => texts.push(text),
                    (Some("image"), _, Some((media, data))) => {
                        prompt.pictures.push((media.to_owned(), data.to_owned()))
                    }
                    _ => {
                        return Err(
                            "A user message on stdin has a block that is neither text nor a base64 image.".into()
                        );
                    }
                }
            }
            prompt.text = texts.join("\n");
        }
        _ => return Err("A user message on stdin has no content.".into()),
    }
    if prompt.text.trim().is_empty() && prompt.pictures.is_empty() {
        return Err("A user message on stdin is empty.".into());
    }
    Ok(Message { uuid: v["uuid"].as_str().filter(|u| !u.is_empty()).map(str::to_owned), prompt })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_is_text_or_blocks() {
        let m = message(r#"{"type":"user","uuid":"u1","message":{"role":"user","content":"hi"},"priority":"next"}"#)
            .unwrap();
        assert_eq!((m.uuid.as_deref(), m.prompt.text.as_str()), (Some("u1"), "hi"));
        let m = message(
            r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"a"},{"type":"image","source":{"type":"base64","media_type":"image/png","data":"AA=="}}]}}"#,
        )
        .unwrap();
        assert_eq!(m.prompt.pictures, [("image/png".to_owned(), "AA==".to_owned())]);
    }

    #[test]
    fn anything_else_is_refused_without_repeating_it() {
        for bad in [
            "sk-secret-key",
            "[1]",
            r#"{"type":"control_request"}"#,
            r#"{"type":"user"}"#,
            r#"{"type":"user","message":{"role":"assistant","content":"x"}}"#,
            r#"{"type":"user","message":{"role":"user","content":" "}}"#,
            r#"{"type":"user","message":{"role":"user","content":[{"type":"document"}]}}"#,
        ] {
            let why = message(bad).unwrap_err();
            assert!(!why.contains("sk-secret"), "{why}");
        }
    }

    #[test]
    fn lines_end_with_the_input() {
        let mut input = std::io::Cursor::new(b"a\r\n\nb".to_vec());
        assert_eq!(line(&mut input).unwrap().as_deref(), Some("a"));
        assert_eq!(line(&mut input).unwrap().as_deref(), Some(""));
        assert_eq!(line(&mut input).unwrap().as_deref(), Some("b"));
        assert_eq!(line(&mut input).unwrap(), None);
        assert!(line(&mut std::io::Cursor::new(vec![0xff, b'\n'])).is_err());
    }
}
