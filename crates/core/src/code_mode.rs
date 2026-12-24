//! Code Mode sessions (Claude Code 2.1.323 and later, experimental and off by default): Claude
//! writes JavaScript that makes its tool calls. Such a session says so itself, in a `repl-mode`
//! record at the start of its transcript and again with every turn.
//!
//! Resumed without [`VAR`], Claude Code moves the session "to the ordinary tools for good" or, where
//! it cannot, refuses it (changelog 2.1.339; the program text of 2.1.354). So a launch that
//! continues such a session carries the variable. It is never set for any other launch.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use serde_json::Value;

pub const VAR: (&str, &str) = ("CLAUDE_CODE_EXPERIMENTAL_CODE_MODE", "1");

const NEEDLE: &[u8] = b"\"repl-mode\"";
/// The first record is among the first lines (at byte 84 to 186 of the sessions looked at).
const HEAD: u64 = 64 * 1024;
const BLOCK: u64 = 256 * 1024;

/// The session is in Code Mode now: its newest `repl-mode` record says on. A transcript that
/// cannot be read counts as not in Code Mode; Claude Code then says itself what it cannot do.
pub fn is_on(transcript: &Path) -> bool {
    newest(transcript).ok().flatten().unwrap_or(false)
}

fn newest(transcript: &Path) -> io::Result<Option<bool>> {
    let mut file = File::open(transcript)?;
    let len = file.metadata()?.len();
    let mut head = Vec::new();
    file.by_ref().take(HEAD).read_to_end(&mut head)?;
    // A session begun without Code Mode never enters it: no need to read the rest.
    if last_mode(&head).is_none() {
        return Ok(None);
    }
    // Back from the end, block by block; `kept` is the start of a line cut by the block's edge.
    let (mut end, mut kept) = (len, Vec::new());
    while end > 0 {
        let start = end.saturating_sub(BLOCK);
        file.seek(SeekFrom::Start(start))?;
        let mut block = Vec::new();
        file.by_ref().take(end - start).read_to_end(&mut block)?;
        block.append(&mut kept);
        let whole =
            if start == 0 { 0 } else { block.iter().position(|b| *b == b'\n').map_or(block.len(), |at| at + 1) };
        if let Some(on) = last_mode(&block[whole..]) {
            return Ok(Some(on));
        }
        block.truncate(whole);
        (end, kept) = (start, block);
    }
    Ok(None)
}

/// The newest `repl-mode` record in these lines.
fn last_mode(lines: &[u8]) -> Option<bool> {
    lines.split(|b| *b == b'\n').rev().filter(|line| line.windows(NEEDLE.len()).any(|w| w == NEEDLE)).find_map(|line| {
        let record: Value = serde_json::from_slice(line).ok()?;
        (record["type"] == "repl-mode").then(|| record["replMode"] == true)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
