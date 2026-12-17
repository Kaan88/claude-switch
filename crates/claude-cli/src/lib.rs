//! Claude Code's interactive terminal and transcript conventions. No account,
//! process or network access. Switch and the Workers bridge pin the same readers.
pub mod turn;
pub use vt100::Parser;

/// Retained by the bridge's diagnostic command. Switch reads the executable
/// as data; it never runs a command taken from MCP settings.
pub const MARKER: &str = concat!("workers-cli-v1:", env!("CLAUDE_CLI_ID"), ":end");

pub fn queued_prompt(attachment: &serde_json::Value, agent: bool) -> Option<&serde_json::Value> {
    let mode = &attachment["commandMode"];
    let human = attachment["origin"]["kind"] == "human" || agent && attachment["origin"].is_null();
    (attachment["type"] == "queued_command" && (mode == "prompt" || agent && mode.is_null()) && human)
        .then(|| &attachment["prompt"])
}

fn solid(c: char) -> bool {
    matches!(c, '─' | '━' | '═')
}

pub fn named_rule(text: &str) -> bool {
    let text = text.trim();
    let lead = text.chars().take_while(|&c| solid(c)).count();
    let tail = text.chars().rev().take_while(|&c| solid(c)).count();
    let total = text.chars().count();
    if lead < 4 || tail == 0 || lead + tail >= total {
        return false;
    }
    let name: String = text.chars().skip(lead).take(total - lead - tail).collect();
    name.starts_with(' ') && name.ends_with(' ') && !name.trim().is_empty()
}

pub fn rule(text: &str) -> bool {
    let mut chars = text.chars().filter(|&c| c != ' ').peekable();
    chars.peek().is_some() && chars.all(solid) || named_rule(text)
}

/// The worker's normal input box. Claude 2.1.346 also uses the alternate
/// screen for its editor. Never accept an earlier prompt above a dialog.
pub fn composer(screen: &vt100::Screen, expected: &str) -> bool {
    if !screen.bracketed_paste() {
        return false;
    }
    let (_, width) = screen.size();
    let lines: Vec<_> = screen.rows(0, width).collect();
    let (row, col) = screen.cursor_position();
    let row = usize::from(row);
    let Some(footer) = lines.get(row + 2) else { return false };
    let footer = footer.trim();
    if !(footer.starts_with("⏵⏵ don't ask on") || footer.starts_with("⏵⏵ auto mode on"))
        || lines[row + 3..].iter().any(|s| !s.trim().is_empty())
        || !rule(&lines[row + 1])
    {
        return false;
    }
    let Some(top) = lines[..row].iter().rposition(|s| rule(s)) else { return false };
    let Some(first) = lines[top + 1].strip_prefix(['>', '❯']) else { return false };
    if expected.is_empty() {
        return top + 1 == row && col == 2 && first.trim().is_empty();
    }
    first
        .chars()
        .chain(lines[top + 2..=row].iter().flat_map(|l| l.chars()))
        .filter(|c| !c.is_whitespace())
        .eq(expected.chars().filter(|c| !c.is_whitespace()))
}

pub fn paste(text: &str) -> Result<String, &'static str> {
    if text.chars().any(|c| c.is_control() && c != '\n') {
        return Err("invalid terminal control character");
    }
    Ok(format!("\x1b[200~{}\x1b[201~", text.replace('\n', "\r")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_current_composer_and_matching_echo_even_in_fullscreen() {
        let mut parser = Parser::new(40, 120, 0);
        let draw = |text: &str, tail: &str| {
            format!(
                "\x1b[2J\x1b[H──────── Worker 1 ─\r\n>\u{a0}{text}\r\n────────────\r\n  ⏵⏵ auto mode on{tail}\x1b[2;3H"
            )
        };
        parser.process(b"\x1b[?1049h");
        parser.process(draw("", "").as_bytes());
        assert!(!composer(parser.screen(), ""));
        parser.process(b"\x1b[?2004h");
        assert!(composer(parser.screen(), ""));
        parser.process(draw("Worker follow-up abc: test", "").as_bytes());
        assert!(!composer(parser.screen(), ""));
        assert!(!composer(parser.screen(), "Worker follow-up xyz: test"));
        assert!(composer(parser.screen(), "Worker follow-up abc: test"));
        parser.process(draw("Worker follow-up abc: test", "\r\nApprove?").as_bytes());
        assert!(!composer(parser.screen(), "Worker follow-up abc: test"));
        parser.process(b"\x1b[2J\x1b[HTrust this folder?");
        assert!(!composer(parser.screen(), ""));
        assert!(paste("\x1b[201~\r").is_err());
    }
}
