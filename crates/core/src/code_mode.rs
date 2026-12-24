//! Code Mode sessions (Claude Code 2.1.323 and later, experimental and off by default): Claude
//! writes JavaScript that makes its tool calls. Such a session says so itself, in a `repl-mode`
//! record at the start of its transcript and again with every turn.
//!
//! Resumed without [`VAR`], Claude Code moves the session "to the ordinary tools for good" or, where
//! it cannot, refuses it (changelog 2.1.339; the program text of 2.1.354). So a launch that
//! continues such a session carries the variable. It is never set for any other launch.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};

const VAR: &str = "CLAUDE_CODE_EXPERIMENTAL_CODE_MODE";
const BLOCK: u64 = 256 * 1024;

/// Set the mode only on this launch. A branch may cut off a later change of mode.
pub fn set(launch: &mut crate::Launch, on: bool) {
    if on {
        launch.env.insert(VAR.into(), "1".into());
    } else {
        launch.env.remove(VAR);
    }
}

/// The session scan already read these complete lines. Claude Code records its mode at startup
/// and with each turn. Only a Code Mode transcript with a long last turn needs a backwards read.
pub(crate) fn from_scan(file: &mut File, len: u64, head: &[u8], tail: &[u8]) -> io::Result<bool> {
    if let Some(on) = last_mode(tail) {
        return Ok(on);
    }
    let first = last_mode(head);
    if (first.is_none() && !head.is_empty()) || len <= head.len() as u64 {
        return Ok(first.unwrap_or(false));
    }
    scan(file, len)
}

fn scan(file: &mut File, mut end: u64) -> io::Result<bool> {
    let mut kept = Vec::new();
    while end > 0 {
        let start = end.saturating_sub(BLOCK);
        file.seek(SeekFrom::Start(start))?;
        let mut block = vec![0; (end - start) as usize];
        file.read_exact(&mut block)?;
        block.append(&mut kept);
        let whole =
            if start == 0 { 0 } else { block.iter().position(|b| *b == b'\n').map_or(block.len(), |at| at + 1) };
        if let Some(on) = last_mode(&block[whole..]) {
            return Ok(on);
        }
        // A mode record is tiny. Do not keep copying a multi-megabyte image or tool result
        // into each block. An invalid suffix prevents treating its prefix as a complete record.
        if whole > BLOCK as usize {
            kept.push(0xff);
        } else {
            block.truncate(whole);
            kept = block;
        }
        end = start;
    }
    Ok(false)
}

/// A missing or malformed flag cannot cancel an earlier valid one.
pub(crate) fn last_mode(lines: &[u8]) -> Option<bool> {
    lines.rsplit(|b| *b == b'\n').find_map(mode_of)
}

pub(crate) fn mode_of(line: &[u8]) -> Option<bool> {
    if !std::str::from_utf8(line).ok()?.contains("\"repl-mode\"") {
        return None;
    }
    let record: serde_json::Value = serde_json::from_slice(line).ok()?;
    if record["type"] != "repl-mode" {
        return None;
    }
    record["replMode"].as_bool()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn is_on(path: &Path) -> bool {
        File::open(path)
            .and_then(|mut file| {
                let size = file.metadata()?.len();
                scan(&mut file, size)
            })
            .unwrap_or(false)
    }

    const ON: &str = r#"{"type":"repl-mode","replMode":true,"sessionId":"s"}"#;
    const OFF: &str = r#"{"type":"repl-mode","replMode":false,"sessionId":"s"}"#;
    const PROMPT: &str = r#"{"type":"user","message":{"content":"hi"}}"#;

    fn on(lines: &[&str]) -> bool {
        let dir = crate::util::testing::TempDir::new("code-mode");
        let file = dir.0.join("s.jsonl");
        std::fs::write(&file, lines.join("\n")).unwrap();
        is_on(&file)
    }

    #[test]
    fn the_newest_record_decides() {
        assert!(on(&[ON, PROMPT]) && on(&[PROMPT, ON, PROMPT]));
        assert!(!on(&[PROMPT]) && !on(&[]) && !on(&[ON, PROMPT, OFF]));
        assert!(!is_on(Path::new("no such file")));
        // Far apart, with the newest one across a block's edge or in the middle of the file.
        let long = format!(r#"{{"type":"user","message":{{"content":"{}"}}}}"#, "x".repeat(BLOCK as usize - 20));
        assert!(!on(&[ON, &long, OFF, &long, PROMPT]) && on(&[OFF, &long, &long, ON, &long, &long]));
        assert!(on(&[ON, &long, &long, &long]));
    }

    #[test]
    fn the_newest_boolean_mode_wins_even_after_a_large_first_record() {
        let long = format!(r#"{{"type":"user","message":{{"content":"{}"}}}}"#, "x".repeat(BLOCK as usize));
        assert!(on(&[&long, ON, PROMPT]));
        assert!(on(&[ON, PROMPT, r#"{"type":"repl-mode"}"#]));
    }

    #[test]
    fn words_in_the_conversation_are_no_record() {
        let quoted = r#"{"type":"user","message":{"content":"{\"type\":\"repl-mode\",\"replMode\":true}"}}"#;
        let nested = r#"{"type":"user","toolUseResult":{"type":"repl-mode","replMode":true}}"#;
        assert!(!on(&[quoted, nested]) && !on(&[ON, OFF, quoted, nested]));
    }
}
