//! Claude Code's interactive terminal and transcript conventions. No account,
//! process or network access. Switch and the Workers bridge pin the same readers.
pub mod turn;

/// Preserve the integer dimensions used by the Workers bridge across vt100's
/// change to non-zero sizes. A terminal has at least one row and column.
#[derive(Default)]
pub struct Parser(vt100::Parser);

impl Parser {
    pub fn new(rows: u16, columns: u16, scrollback: usize) -> Self {
        use std::num::NonZeroU16;
        let size = |n| NonZeroU16::new(n).unwrap_or(NonZeroU16::MIN);
        Self(vt100::Parser::new(size(rows), size(columns), scrollback))
    }
}

impl std::ops::Deref for Parser {
    type Target = vt100::Parser;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for Parser {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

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
    let lines: Vec<_> = screen.rows(0, width.get()).collect();
    let (row, col) = screen.cursor_position();
    // ConPTY can leave a hidden cursor at the last repaint (spinner or
    // footer). In that case require the named editor at the screen bottom.
    let hidden = cfg!(any(windows, test)) && screen.hide_cursor() && usize::from(row) + 3 != lines.len();
    let row = if hidden {
        let Some(last) = lines.len().checked_sub(3) else { return false };
        last
    } else {
        usize::from(row)
    };
    let Some(footer) = lines.get(row + 2) else { return false };
    let footer = footer.trim();
    if !(footer.starts_with("⏵⏵ don't ask on") || footer.starts_with("⏵⏵ auto mode on"))
        || lines[row + 3..].iter().any(|s| !s.trim().is_empty())
        || !rule(&lines[row + 1])
    {
        return false;
    }
    let Some(top) = lines[..row].iter().rposition(|s| rule(s)) else { return false };
    if hidden && !named_rule(&lines[top]) {
        return false;
    }
    let Some(first) = lines[top + 1].strip_prefix(['>', '❯']) else { return false };
    if expected.is_empty() {
        return top + 1 == row && (hidden || col == 2) && first.trim().is_empty();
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
    fn hidden_conpty_cursor_needs_a_named_bottom_editor_and_matching_input() {
        let mut parser = Parser::new(40, 120, 0);
        let draw = |title: &str, input: &str, cursor: &str| {
            format!("\x1b[2J\x1b[?2004h\x1b[?25l\x1b[37;1H────────{title}─\r\n❯\u{a0}{input}\r\n────────────\r\n  ⏵⏵ don't ask on (shift+tab to cycle)\x1b[{cursor}H")
        };
        parser.process(draw(" Gateway ", " ", "40;120").as_bytes());
        assert!(composer(parser.screen(), ""));
        parser.process(draw(" Worker CI ", " ", "35;7").as_bytes());
        assert!(composer(parser.screen(), ""));
        parser.process(draw(" Worker CI ", "hello", "35;7").as_bytes());
        assert!(!composer(parser.screen(), ""));
        assert!(composer(parser.screen(), "hello"));
        assert!(!composer(parser.screen(), "other"));
        parser.process(b"\x1b[40;1H\x1b[2KApprove?");
        assert!(!composer(parser.screen(), "hello"));
        parser.process(draw("", " ", "40;120").as_bytes());
        assert!(!composer(parser.screen(), ""));
        parser.process(draw(" Worker CI ", " ", "35;7").as_bytes());
        parser.process(b"\x1b[?25h");
        assert!(!composer(parser.screen(), ""));
    }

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
