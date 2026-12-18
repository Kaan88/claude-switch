//! The highlighted call's rows in the list of blocked calls, as Claude Code 2.1.352 draws them:
//! not the command but the code the model wrote to make the call, behind a `│` gutter, wrapped
//! to the dialog (the `cc352_blocked_*` fixtures):
//!
//! ```text
//! │ const r = await tools.Bash({command: "mkdir probe_blocked_one", description: "Probe whether
//! │ auto mode blocks mkdir"});
//! │ r
//! ```
//!
//! Approving such a call approves that code. Only when the code is exactly one Bash call with a
//! plain command, and nothing else that acts, is it the command, as older versions drew it; any
//! other code (another tool, a second call, a field that changes how the command runs) stays as
//! drawn, so the card never shows less than what would be approved.

/// The fields of the Bash call that may stand beside its command: what the model says it does.
const QUIET_FIELDS: [&str; 1] = ["description"];

/// The command a 2.1.352 preview's rows hold, one row per line of it; `None` for any other rows.
pub(super) fn command(rows: &[String]) -> Option<Vec<String>> {
    // Every row is the gutter's: `│ text`, or a lone `│` for a blank line.
    let lines: Vec<&str> =
        rows.iter().map(|row| if row == "│" { Some("") } else { row.strip_prefix("│ ") }).collect::<Option<_>>()?;
    // A row the CLI put in place of rows it left out (`… +3 lines (ctrl+o to see more)`, a pager's
    // `↑`): the code is not all there, even when what is left would still read as one call.
    let elided = |line: &&str| {
        let line = line.trim_start();
        line.starts_with('…') || line.starts_with('↑') || line.contains("ctrl+o to")
    };
    lines.iter().all(|line| !elided(line)).then_some(())?;
    // A row break is a line break in the code or the dialog's wrap at a space; between tokens
    // either is blank. Inside a string only the wrap can be, and its lost space is not known.
    let code = lines.join("\n");
    let mut p = Parser { rest: &code };
    p.blank();
    let name = if p.word("const") {
        p.space()?;
        let name = p.ident()?;
        p.blank();
        p.punct('=')?;
        p.blank();
        Some(name)
    } else {
        None
    };
    p.word("await").then_some(())?;
    p.space()?;
    p.word("tools").then_some(())?;
    p.punct('.')?;
    p.word("Bash").then_some(())?;
    p.punct('(')?;
    p.blank();
    p.punct('{')?;
    let mut command = None;
    let mut quiet = Vec::new();
    loop {
        p.blank();
        if p.punct('}').is_some() {
            break;
        }
        let key = p.ident()?;
        p.blank();
        p.punct(':')?;
        p.blank();
        let (value, broken) = p.string()?;
        match key {
            "command" if command.is_none() && !broken => command = Some(value),
            _ if QUIET_FIELDS.contains(&key) && !quiet.contains(&key) => quiet.push(key),
            _ => return None,
        }
        p.blank();
        if p.punct(',').is_none() {
            p.punct('}')?;
            break;
        }
    }
    p.blank();
    p.punct(')')?;
    let before = p.rest;
    p.blank();
    let ended = p.punct(';').is_some();
    p.blank();
    let broken = before[..before.len() - p.rest.len()].contains('\n');
    // `const r = …; r`: the call's result, which does nothing more. Only after a `;` or a line
    // break, as a statement of its own.
    if let Some(name) = name
        && !p.rest.is_empty()
    {
        (ended || broken).then_some(())?;
        (p.ident()? == name).then_some(())?;
        p.blank();
        let _ = p.punct(';');
        p.blank();
    }
    let command = command.filter(|c| !c.trim().is_empty() && p.rest.is_empty())?;
    Some(command.split('\n').map(str::to_owned).collect())
}

struct Parser<'a> {
    rest: &'a str,
}

impl<'a> Parser<'a> {
    fn blank(&mut self) {
        self.rest = self.rest.trim_start_matches([' ', '\n']);
    }

    /// At least one blank.
    fn space(&mut self) -> Option<()> {
        let before = self.rest.len();
        self.blank();
        (self.rest.len() < before).then_some(())
    }

    fn punct(&mut self, c: char) -> Option<()> {
        self.rest = self.rest.strip_prefix(c)?;
        Some(())
    }

    fn ident(&mut self) -> Option<&'a str> {
        let end =
            self.rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$')).unwrap_or(self.rest.len());
        let ident = &self.rest[..end];
        ident.chars().next().filter(|c| !c.is_ascii_digit())?;
        self.rest = &self.rest[end..];
        Some(ident)
    }

    /// The keyword `word`, whole.
    fn word(&mut self, word: &str) -> bool {
        let mut probe = Parser { rest: self.rest };
        if probe.ident() == Some(word) {
            self.rest = probe.rest;
            return true;
        }
        false
    }

    /// A double-quoted string with the plain escapes, and whether a row break fell inside it.
    fn string(&mut self) -> Option<(String, bool)> {
        let mut chars = self.rest.strip_prefix('"')?.char_indices();
        let (mut value, mut broken) = (String::new(), false);
        while let Some((i, c)) = chars.next() {
            match c {
                '"' => {
                    self.rest = &self.rest[1 + i + 1..];
                    return Some((value, broken));
                }
                '\n' => broken = true,
                '\\' => value.push(match chars.next()?.1 {
                    'n' => '\n',
                    c @ ('"' | '\\' | '/' | '\'') => c,
                    // Tabs, other controls, code points: the code as drawn says it better.
                    _ => return None,
                }),
                c => value.push(c),
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::command;

    fn rows(rows: &[&str]) -> Vec<String> {
        rows.iter().map(|&row| row.to_owned()).collect()
    }

    #[test]
    fn one_bash_call_reads_as_its_command_however_the_dialog_wraps_it() {
        let one = Some(vec!["mkdir probe_blocked_one".to_owned()]);
        for drawn in [
            // 2.1.352 as recorded: the description wraps, the result on its own line or not.
            &[
                "│ const r = await tools.Bash({command: \"mkdir probe_blocked_one\", description: \"Probe whether",
                "│ auto mode blocks mkdir\"});",
                "│ r",
            ][..],
            &[
                "│ const r = await tools.Bash({command: \"mkdir probe_blocked_one\", description: \"Probe whether",
                "│ auto mode blocks mkdir\"}); r",
            ],
            &["│ await tools.Bash({command: \"mkdir probe_blocked_one\"})"],
            &["│ const r = await tools.Bash({command: \"mkdir probe_blocked_one\"})", "│ r"],
            &[
                "│ const r = await tools.Bash({",
                "│   description: \"x\",",
                "│   command: \"mkdir probe_blocked_one\",",
                "│ });",
            ],
        ] {
            assert_eq!(command(&rows(drawn)), one, "{drawn:?}");
        }
        let escaped = rows(&["│ await tools.Bash({command: \"echo \\\"a\\\\b\\\"\\nls\"});"]);
        assert_eq!(command(&escaped), Some(vec!["echo \"a\\b\"".to_owned(), "ls".to_owned()]));
    }

    #[test]
    fn any_other_code_stays_as_drawn() {
        for drawn in [
            // The old form: the command itself.
            &["mkdir probe_blocked_one"][..],
            // Another tool, or more than one call.
            &["│ const r = await tools.Read({file_path: \"C:/notes.txt\"});", "│ r"],
            &["│ await tools.Bash({command: \"ls\"});", "│ await tools.Bash({command: \"rm -rf x\"});"],
            &["│ await tools.Bash({command: \"ls\"}); r"],
            &["│ const r = await tools.Bash({command: \"ls\"}); s"],
            // A field that changes how it runs, a repeated or computed one, or no command.
            &["│ await tools.Bash({command: \"ls\", dangerouslyDisableSandbox: true})"],
            &["│ await tools.Bash({command: \"ls\", run_in_background: \"true\"})"],
            &["│ await tools.Bash({command: \"ls\", command: \"rm x\"})"],
            &["│ await tools.Bash({command: \"ls \" + dir})"],
            &["│ await tools.Bash({command: `ls ${dir}`})"],
            &["│ await tools.Bash({command: 'ls'})"],
            &["│ await tools.Bash({description: \"x\"})"],
            &["│ await tools.Bash({command: \"\"})"],
            // The command wraps: the space the dialog dropped is not known.
            &["│ await tools.Bash({command: \"mkdir probe_blocked", "│ _one\"})"],
            // An escape the card cannot show plainly, the CLI's own cut, a row off the gutter.
            &["│ await tools.Bash({command: \"printf \\t\"})"],
            &["│ await tools.Bash({command: \"printf \\u0041\"})"],
            &["│ const r = await tools.Bash({command: \"ls\",", "… +3 lines (ctrl+o to see more)"],
            &["│ const r = await tools.Bash({command: \"ls\"});", "r"],
            &["│ consta = await tools.Bash({command: \"ls\"})"],
            // No `;` and no line break before the result.
            &["│ const r = await tools.Bash({command: \"ls\"}) r"],
            // A cut inside the description, or anywhere: the code is not all there.
            &[
                "│ const r = await tools.Bash({command: \"ls\", description: \"a",
                "│ … +3 lines (ctrl+o to see more)",
                "│ b\"}); r",
            ],
            &["│ const r = await tools.Bash({command: \"ls\", description: \"a", "│ ↑ 2 more", "│ b\"}); r"],
            &["│ const r = await tools.Bash({command: \"ls\"});", "│ r", "│ … +1 line"],
            &["│ const r = tools.Bash({command: \"ls\"})"],
        ] {
            assert_eq!(command(&rows(drawn)), None, "{drawn:?}");
        }
    }
}
