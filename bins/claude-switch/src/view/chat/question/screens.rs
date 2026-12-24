//! Every piece of Claude Code screen text the Chat cards rely on, in one place. None of it is a
//! protocol: each pattern is a conservative reading of the classic renderer, to be confirmed in a
//! live session. A screen that does not match exactly is not answered.
use mdshared_term::Screen;

use crate::view::chat::submission::screen::prompt_mark;

/// Footer hints under a CLI menu, picker or dialog (the last non-empty row), lower case.
const MENU_FOOTERS: [&str; 10] = [
    "esc to cancel",
    "escape to cancel",
    "esc to close",
    "esc to go back",
    "esc to exit",
    "enter to select",
    "enter to confirm",
    "enter to continue",
    // The plan approval's only hint; it wraps onto the plan file's path (Claude Code 2.1.332).
    "ctrl+g to edit",
    // /permissions › Recently blocked once a call is marked: "r to retry · Enter to approve · Esc
    // to approve 1 blocked" (no arrows, and Esc no longer closes without acting).
    "enter to approve",
];
/// The row the CLI shows under a running shell command that can move to the background.
const BACKGROUND_HINT: &str = "(ctrl+b to run in background)";
/// How the call's block reads once the command runs in the background.
const BACKGROUNDED: &str = "Running in the background";
/// How far above the input row the Ctrl+B hint may be (the working line comes between), how many
/// rows of output above it its call's row may be, and how far up a backgrounded call is looked for.
const HINT_ROWS: usize = 8;
const BLOCK_ROWS: usize = 12;
const MOVED_ROWS: usize = 24;
/// The rewind list and its choices for one prompt.
const REWIND_TITLE: &str = "Rewind";
const REWIND_LIST: &str = "Restore the code and/or conversation to the point before…";
const REWIND_LIST_FOOTER: &str = "Enter to continue · Esc to cancel";
/// The same footer from Claude Code 2.1.340 on, with the arrows' hint first; 2.1.341 writes the
/// hints in lower case ("↑/↓ to navigate · enter to continue · esc to cancel"), so both are
/// compared in lower case.
const REWIND_LIST_ARROWS: &str = "↑/↓ to navigate · ";
const REWIND_CURRENT: &str = "(current)";
const REWIND_ACTIONS: &str = "Restore to the point before you sent this message:";
/// The hints under the input box about the agent list: its entry in the input's hint row, and
/// the list's own hints while it has the keys.
const LIST_MANAGE: &str = "↓ to manage";
const LIST_SELECT: &str = "↑/↓ to select";
/// With the highlight on an agent: "enter to view · x to stop" (or "x to clear" once it ended),
/// with "ctrl+x ctrl+k to stop all agents" after them when there are several.
const LIST_VIEW: &str = "enter to view";
const LIST_STOP: &str = "x to stop";
const LIST_CLEAR: &str = "x to clear";
/// The input's hint row after an agent was stopped (2.1.332, `agents_closed`), with the list
/// under it: read for the agents' states, never driven.
const LIST_RESUME: &str = "↓ to resume subagent";
/// The empty input's placeholder while Claude Code shows an agent, before its name.
const VIEWING: &str = "Message @";
/// How many rows above its footer a panel's card copies when it cannot tell where the panel
/// starts.
const PANEL_ROWS: usize = 14;

/// A menu footer: one of the hints, or arrows with a word for moving or choosing.
pub(in crate::view::chat) fn menu_footer(line: &str) -> bool {
    let text = line.trim().to_ascii_lowercase();
    MENU_FOOTERS.iter().any(|f| text.contains(f))
        || (text.contains('↑') || text.contains('↓'))
            && (text.contains("navigate") || text.contains("select") || text.contains("choose"))
}
/// The free-text row after an `AskUserQuestion`'s options.
/// From Claude Code 2.1.340 on it reads "Type something else"; this prefix matches both.
pub(super) const OTHER: &str = "Type something";
/// The single question's free-text row from Claude Code 2.1.340 on, holding no text.
pub(super) const OTHER_ELSE: &str = "Type something else";
/// A single question's header row from Claude Code 2.1.340 on ("Ask · Colour"), and the word a
/// form's tab row starts with.
const ASK_HEADER: &str = "Ask · ";
const ASK: &str = "Ask";
/// The row that leaves an `AskUserQuestion` to talk about it.
pub(super) const CHAT_ABOUT: &str = "Chat about this";
/// How a permission prompt asks (the row above its first choice).
pub(super) const PERMISSION_ASKS: [&str; 2] = ["Do you want to ", "Would you like to "];
/// The decline choice that lets the user tell Claude what to do instead.
pub(super) const TELL_CLAUDE: &str = "tell Claude";
/// A footer hint that Tab opens a comment on the highlighted choice, lower case.
pub(super) const AMEND: &str = "tab to amend";
/// How the comment field Tab opens shows on its choice's row: the choice, this mark, then the text
/// typed so far. Without it the row is still a menu row, where digits pick choices.
pub(super) const COMMENT_MARK: &str = ":";
/// Rows only a permission prompt shows, lower case. A menu with one of them among its own rows
/// (below the nearest rule above its footer) is never offered as a generic menu card, even when
/// the prompt itself is not recognised.
const PERMISSION_LOOKS: [&str; 5] =
    ["do you want to ", "would you like to ", "tab to amend", "don't ask again", "tell claude what to do"];
/// How many rows above its footer a prompt's look is searched.
const LOOK_ROWS: usize = 24;
/// The plan approval question shown for `ExitPlanMode`.
pub(super) const PLAN_ASKS: &str = "Would you like to proceed?";
/// The plan approval choice that declines (keeps planning), in older and newer wording
/// ("Tell Claude what to change" in Claude Code 2.1.332).
pub(super) const PLAN_KEEP: [&str; 2] = ["keep planning", "Tell Claude what to change"];
/// The permission mode indicators under the input box, lower case, with the chip's names.
const MODES: [(&str, &str); 6] = [
    ("accept edits on", "Accept edits"),
    ("plan mode on", "Plan"),
    ("auto mode on", "Auto"),
    ("don't ask on", "Don't ask"),
    ("bypass permissions on", "Bypass"),
    ("manual mode on", "Manual"),
];
/// How far below the input row the mode indicator may be.
const MODE_ROWS: usize = 4;
/// How far above a menu's footer its rows may start.
const MENU_ROWS: usize = 60;
/// How many rows above its first choice a question's tab row and text may use.
const FORM_ABOVE: usize = 20;
/// How many rows above a permission question its tool description may use.
const BODY_ROWS: usize = 16;

fn border(c: char) -> bool {
    matches!(c, '│' | '┃' | '║' | '┆' | '┊')
}

pub(super) fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The hint Claude Code 2.1.340 draws at the right end of a permission prompt's title row
/// ("Bash command · from the general-purpose agent      ctrl+x r to report unwanted prompt").
const REPORT_HINT: &str = "ctrl+x r to report unwanted prompt";

/// A row without the report hint at its right end: what is left, when wide space parts them.
pub(super) fn without_report_hint(row: &str) -> &str {
    match row.trim_end().strip_suffix(REPORT_HINT) {
        Some(rest) if rest.ends_with("  ") && !rest.trim().is_empty() => rest.trim_end(),
        _ => row,
    }
}

/// What marks the highlighted row.
const HIGHLIGHT: [char; 2] = ['❯', '>'];

/// A row without its box edges.
fn unboxed(row: &str) -> &str {
    without_report_hint(row.trim().trim_matches(border).trim())
}

/// A row without its box edges and highlight mark; whether it was highlighted.
pub(super) fn clean(row: &str) -> (bool, String) {
    let row = unboxed(row);
    (row.starts_with(HIGHLIGHT), collapse(row.trim_start_matches(HIGHLIGHT)))
}

/// A box's top or bottom edge, or a rule (dashed ones frame a command or diff inside a prompt):
/// never part of a prompt's text.
fn rule(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|c| matches!(c, '─' | '━' | '═' | '╌' | '┄' | '╭' | '╮' | '╰' | '╯' | '┌' | '┐' | '└' | '┘'))
}

/// The solid rule the CLI draws over a prompt or menu: above it is the conversation.
fn solid_rule(text: &str) -> bool {
    text.chars().count() >= 20 && text.chars().all(|c| matches!(c, '─' | '━' | '═'))
}

/// How many rows with text under a menu's footer are passed over to find it.
const UNDER_FOOTER: usize = 6;

/// Find the start of a complete selection footer even if the last line ("Esc to cancel")
/// also looks like a footer on its own. It is one contiguous block, at most three rows.
fn select_footer(rows: &[String], at: usize) -> Option<usize> {
    const MAX_ROWS: usize = 3;
    let starts = |row: &str| row.to_ascii_lowercase().starts_with("enter to select");
    for start in (at.saturating_sub(MAX_ROWS - 1)..=at).rev().filter(|&row| starts(&rows[row])) {
        let mut compact = String::new();
        for (i, text) in rows[start..].iter().take(MAX_ROWS).enumerate() {
            if text.is_empty() || i > 0 && starts(text) {
                break;
            }
            compact.extend(text.chars().filter(|c| !c.is_whitespace()).map(|c| c.to_ascii_lowercase()));
            if compact.ends_with("esctocancel") {
                if start + i >= at {
                    return Some(start);
                }
                break;
            }
        }
    }
    None
}

/// The footer of whatever the CLI draws at the bottom: the last non-empty row, or the row right
/// above it when the footer wrapped (it then ends with its `·` separator). `rows` are the screen's
/// cleaned rows; the last row is found on the screen itself, where an empty input (`❯`) counts.
/// A menu takes the input box's place, so while no input row is under it a footer a few rows up
/// still counts, whatever the CLI or a redraw left under it (a rule, a notice): the
/// conversation's own words are above the input row, never under it. While the live input box
/// shows there is no menu at all: above it is the conversation (the user's message as sent, a
/// numbered list of Claude's), in it the user's own text, under it the input's status lines.
fn footer_row(screen: &Screen, rows: &[String]) -> Option<usize> {
    if input_box(screen).is_some() {
        return None;
    }
    let last = (0..screen.rows()).rposition(|row| !screen.row_text(row).trim().is_empty())?;
    let footer = if menu_footer(&rows[last]) {
        last
    } else {
        let prev = last.checked_sub(1)?;
        if menu_footer(&rows[prev]) && rows[prev].ends_with('·') {
            prev
        } else {
            let mut texts = (0..last).rev().filter(|&row| !rows[row].is_empty()).take(UNDER_FOOTER);
            let footer = texts.find(|&row| menu_footer(&rows[row]))?;
            let input = |row| crate::view::chat::submission::screen::marks_input(screen, row);
            if (footer + 1..=last).any(input) {
                return None;
            }
            footer
        }
    };
    // A footer wrapped onto two or three rows starts at its first (each row but the last ends
    // with its `·` separator).
    let mut footer = footer;
    for _ in 0..2 {
        match footer.checked_sub(1) {
            Some(prev) if rows[prev].ends_with('·') && menu_footer(&rows[prev]) => footer = prev,
            _ => break,
        }
    }
    Some(select_footer(rows, footer).unwrap_or(footer))
}

/// The row of the footer of a menu, picker or dialog that has the screen, if one shows.
pub(in crate::view) fn live_footer(screen: &Screen) -> Option<usize> {
    let rows: Vec<String> = (0..screen.rows()).map(|row| clean(&screen.row_text(row)).1).collect();
    footer_row(screen, &rows)
}

/// How many rows the input box's text may take between its rules.
const INPUT_BOX_ROWS: usize = 40;

/// The CLI's live input box, the lowest on the screen: its top rule (plain or with the session's
/// name), a row starting with the input mark right under it, the rows of a longer input, and the
/// solid rule closing it (rows of the top and the bottom rule). Its shape does not depend on
/// whether it holds a draft (`❯ 1. fix a`) or a placeholder: a menu takes the input box's place and
/// is never drawn inside it. The box's own shape tells it from a dialog or the conversation: the
/// mark in the first column, and down to the closing rule only the input's further rows, blank or
/// indented under its text (2.1.332). A question's highlighted `❯ 5. Chat about this` under its
/// inner rule has the footer under it, whatever rule the CLI left below that; a `>` quoted in
/// the conversation is indented, and has the conversation under it.
pub(in crate::view::chat) fn input_box(screen: &Screen) -> Option<(usize, usize)> {
    marked_box(screen, prompt_mark)
}

pub(in crate::view::chat) fn marked_box(screen: &Screen, glyph: fn(char) -> bool) -> Option<(usize, usize)> {
    let text = |r: usize| screen.row_text(r).trim().to_owned();
    let solid = |s: &str| {
        solid_rule(s)
            || screen.cols() < 20
                && s.chars().count() == screen.cols()
                && s.chars().all(|c| matches!(c, '─' | '━' | '═'))
    };
    let top_rule = |r: usize| solid(&text(r)) || crate::view::chat::submission::screen::named_rule(&text(r));
    let mark = |r: usize| screen.row_text(r).starts_with(glyph);
    let input_row = |r: usize| {
        let raw = screen.row_text(r);
        raw.trim().is_empty() || raw.starts_with("  ") && !menu_footer(&raw)
    };
    (1..screen.rows()).rev().filter(|&r| mark(r) && top_rule(r - 1)).find_map(|r| {
        let end = (r + 1 + INPUT_BOX_ROWS).min(screen.rows());
        // The closing edge starts at the left margin. A pasted diagram may have an
        // indented horizontal rule of its own among the continuation rows.
        let bottom = (r + 1..end).find(|&b| !screen.row_text(b).starts_with(' ') && rule(&text(b)))?;
        (solid(&text(bottom)) && (r + 1..bottom).all(input_row)).then_some((r - 1, bottom))
    })
}

/// `row` is inside the CLI's input box or under it: there it is the user's own text or a status
/// line under the input (a custom status line or a tip that happens to read like a menu hint,
/// the agent list's hints), never a menu's row or footer.
pub(in crate::view::chat) fn input_box_above(screen: &Screen, row: usize) -> bool {
    input_box(screen).is_some_and(|(top, _)| row > top)
}

pub(super) fn numbered(text: &str) -> Option<(usize, &str)> {
    let (n, rest) = text.split_once(". ")?;
    (!n.is_empty() && n.len() <= 2 && n.chars().all(|c| c.is_ascii_digit())).then_some(())?;
    Some((n.parse().ok()?, rest))
}

/// A menu entry as the screen shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Entry {
    pub row: usize,
    pub highlighted: bool,
    pub text: String,
}

/// The numbered menu above the screen's last row, which must be a menu footer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Menu {
    pub entries: Vec<Entry>,
    /// Cleaned rows of the screen, for the text around the entries.
    pub lines: Vec<String>,
    pub footer: usize,
}

impl Menu {
    pub fn highlight(&self) -> Option<usize> {
        let mut marked = self.entries.iter().enumerate().filter(|(_, e)| e.highlighted);
        let (first, _) = marked.next()?;
        marked.next().is_none().then_some(first)
    }

    pub fn texts(&self) -> Vec<String> {
        self.entries.iter().map(|e| e.text.clone()).collect()
    }

    /// Non-empty rows above the first entry, nearest last, without box rules, from the prompt's
    /// own top rule down: never the conversation above it.
    pub fn above_box(&self, rows: usize) -> Vec<&str> {
        let first = self.entries.first().map_or(0, |e| e.row);
        let start = first.saturating_sub(rows);
        let lines = self.lines.get(start..first).unwrap_or_default();
        let top = lines.iter().rposition(|text| solid_rule(text)).map_or(0, |at| at + 1);
        lines[top..].iter().map(String::as_str).filter(|text| !text.is_empty() && !rule(text)).collect()
    }

    /// Non-empty rows above the first entry, nearest last, without box rules.
    pub fn above(&self, rows: usize) -> Vec<&str> {
        let first = self.entries.first().map_or(0, |e| e.row);
        self.lines
            .get(first.saturating_sub(rows)..first)
            .unwrap_or_default()
            .iter()
            .map(String::as_str)
            .filter(|text| !text.is_empty() && !rule(text))
            .collect()
    }

    /// Rows from entry `i` to the footer, joined.
    /// `None` for an entry the menu does not have: never an index out of bounds.
    pub fn rows_from(&self, i: usize) -> Option<String> {
        let rows = self.lines.get(self.entries.get(i)?.row..self.footer)?;
        Some(collapse(&rows.join(" ")))
    }

    /// The text in the comment field open on entry `i`, whose choice reads `choice`: its row and
    /// the rows it wraps onto, up to the next entry. `None` while the row shows no field.
    pub fn comment(&self, i: usize, choice: &str) -> Option<String> {
        let entry = self.entries.get(i)?;
        let end = self.entries.get(i + 1).map_or(self.footer, |e| e.row);
        let wrapped = self.lines.get(entry.row + 1..end)?.join(" ");
        let rows = collapse(&format!("{} {wrapped}", entry.text));
        let rest = rows.strip_prefix(choice)?.strip_prefix(COMMENT_MARK)?;
        Some(rest.trim().to_owned())
    }

    /// The footer row, lower case.
    pub fn footer_text(&self) -> String {
        self.lines.get(self.footer).map(|s| s.to_lowercase()).unwrap_or_default()
    }
}

pub(super) fn menu(screen: &Screen) -> Option<Menu> {
    let rows: Vec<_> = (0..screen.rows()).map(|row| clean(&screen.row_text(row))).collect();
    let texts: Vec<String> = rows.iter().map(|(_, text)| text.clone()).collect();
    let footer = footer_row(screen, &texts)?;
    let mut entries: Vec<Entry> = Vec::new();
    // The CLI draws a menu under a full-width rule; a question draws another between its choices
    // ("5. Chat about this" under it). The menu starts under the lowest such rule over its first
    // choice: up from the footer, a rule is passed only while the first numbered row under it
    // goes on from a choice above it. Above that is the conversation, where the user's own
    // message (`❯ 1. fix a` / `2. fix b`, echoed as sent) and Claude's numbered lists are no
    // choices, whatever rules the conversation has above them.
    let window = footer.saturating_sub(MENU_ROWS);
    let full = |row: usize| {
        let text = screen.row_text(row);
        let text = text.trim_end();
        text.chars().count() >= screen.cols() && solid_rule(text.trim_start())
    };
    let first_number = |from: usize| (from..footer).find_map(|row| numbered(&rows[row].1).map(|(n, _)| n));
    // Under the rule of a question whose options have previews there is only an unnumbered
    // "Chat about this" (Claude Code 2.1.332, recorded `preview_*`): the choices are above it.
    let only_chat = |from: usize| {
        let mut texts = (from..footer).map(|row| rows[row].1.as_str()).filter(|t| !t.is_empty());
        texts.next() == Some(CHAT_ABOUT) && texts.next().is_none()
    };
    let mut first = window;
    let mut below = footer;
    while let Some(top) = (window..below).rev().find(|&row| full(row)) {
        first = top + 1;
        let passed = first_number(first).is_none() && only_chat(first);
        if !passed && first_number(first).is_none_or(|n| n == 1) {
            break;
        }
        first = window;
        below = top;
    }
    for (row, (highlighted, text)) in rows.iter().enumerate().take(footer).skip(first) {
        let Some((n, rest)) = numbered(text) else { continue };
        if n == 1 {
            entries.clear();
        }
        if n == entries.len() + 1 {
            entries.push(Entry { row, highlighted: *highlighted, text: rest.to_owned() });
        } else {
            entries.clear();
        }
    }
    // That unnumbered "Chat about this" is the menu's last row the arrow keys reach.
    if let Some(last) = entries.last().map(|e| e.row)
        && let Some(row) = (last + 1..footer).find(|&row| rows[row].1 == CHAT_ABOUT)
        && only_chat(row)
    {
        // With the highlight on it, Claude Code 2.1.332 leaves the option last highlighted marked
        // too, in the same colours and weight (recorded `preview_chat`); the mark on this row is
        // only drawn while it is current, so it is the highlight.
        if rows[row].0 {
            entries.iter_mut().for_each(|e| e.highlighted = false);
        }
        entries.push(Entry { row, highlighted: rows[row].0, text: CHAT_ABOUT.to_owned() });
    }
    if entries.is_empty() {
        entries = trust_choices(&rows, footer);
    }
    let first = entries.first()?.row;
    let mut lines = texts;
    // The highlight mark stands left of the choices' numbers. In the text under a choice the same
    // character is the text's own.
    let column = |row: usize, of: fn(char) -> bool| screen.row_text(row).chars().position(of);
    if numbered(&lines[first]).is_some()
        && let Some(number) = column(first, |c| c.is_ascii_digit())
    {
        for row in (first + 1..footer).filter(|&row| rows[row].0 && entries.iter().all(|e| e.row != row)) {
            if column(row, |c| HIGHLIGHT.contains(&c)).is_some_and(|mark| mark >= number) {
                lines[row] = collapse(unboxed(&screen.row_text(row)));
            }
        }
    }
    Some(Menu { entries, lines, footer })
}

/// The folder trust dialog a new folder opens with: its two choices carry no numbers (`❯ No,
/// exit`, `Yes, I trust this folder`, right above `Enter to confirm · Esc to cancel`; Claude
/// Code 2.1.332, older ones say `Yes, proceed`). Only this dialog: an unnumbered list elsewhere
/// is never read as choices.
fn trust_choices(rows: &[(bool, String)], footer: usize) -> Vec<Entry> {
    if !rows[footer].1.to_lowercase().contains("enter to confirm") {
        return Vec::new();
    }
    let end = (0..footer).rev().find(|&row| !rows[row].1.is_empty()).map_or(0, |row| row + 1);
    let start = (0..end).rev().take_while(|&row| !rows[row].1.is_empty()).last().unwrap_or(end);
    let block = &rows[start..end];
    let no = |text: &str| text == "No, exit";
    let yes = |text: &str| text == "Yes, I trust this folder" || text == "Yes, proceed";
    let fits = block.len() == 2
        && block.iter().filter(|(highlighted, _)| *highlighted).count() == 1
        && block.iter().any(|(_, text)| no(text))
        && block.iter().any(|(_, text)| yes(text));
    if !fits {
        return Vec::new();
    }
    block
        .iter()
        .enumerate()
        .map(|(i, (highlighted, text))| Entry { row: start + i, highlighted: *highlighted, text: text.clone() })
        .collect()
}

/// A permission prompt as the screen shows it: the question row right above its choices and the
/// tool description above that (including warnings such as a countdown).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Permission {
    pub menu: Menu,
    pub question: String,
    pub body: Vec<String>,
    /// The decline choice that asks what to do instead.
    pub tell: Option<usize>,
}

pub(super) fn permission(screen: &Screen) -> Option<Permission> {
    if !crate::attention::screen_permission_prompt(screen) {
        return None;
    }
    let mut menu = menu(screen)?;
    let above = menu.above_box(BODY_ROWS);
    let (&question, body) = above.split_last()?;
    (question == crate::attention::OUTSIDE_READ_ASK || PERMISSION_ASKS.iter().any(|ask| question.starts_with(ask)))
        .then_some(())?;
    let question = question.to_owned();
    let body = body.iter().map(|s| (*s).to_owned()).collect();
    // A long choice wraps onto the rows under it ("Yes, and always allow access to <path> from
    // this project"); a permission choice has no description rows, so they are its text.
    for i in 0..menu.entries.len() {
        let end = menu.entries.get(i + 1).map_or(menu.footer, |e| e.row);
        let rest: Vec<&str> = menu.lines[menu.entries[i].row + 1..end]
            .iter()
            .map(String::as_str)
            .filter(|text| !text.is_empty() && !rule(text))
            .collect();
        if !rest.is_empty() {
            let text = collapse(&format!("{} {}", menu.entries[i].text, rest.join(" ")));
            menu.entries[i].text = text;
        }
    }
    let tell = menu.entries.iter().position(|e| e.text.contains(TELL_CLAUDE));
    Some(Permission { question, body, tell, menu })
}

/// Every row of a permission prompt from its own top rule down to its question, as the CLI draws
/// them (Claude Code 2.1.332, the `perm_agent_*` and `perm_two_*` fixtures): what is asked for and,
/// when the screen says so, by whom ("Bash command · from the general-purpose agent"), then the
/// tip, the description and the command or file between its dashed rules. The one column of margin
/// is removed and blank rows are left out; a dashed rule stays a row of its own.
///
/// The top rule is the full-width solid rule over the prompt: no row of the prompt itself can be
/// one, since every one of them starts after the margin. `None` when it is not on the screen (the
/// prompt is taller than the terminal) or the rows do not end in the prompt's question: what
/// cannot be read whole is not shown as whole.
pub(super) fn permission_rows(screen: &Screen, prompt: &Permission) -> Option<Vec<String>> {
    let rows: Vec<_> = permission_body(screen, prompt)?.filter_map(|row| permission_row(screen, row)).collect();
    (!rows.is_empty()).then_some(rows)
}

/// Physical rows of the body, including blanks, for checks that need the original row boundaries.
pub(super) fn permission_body(screen: &Screen, prompt: &Permission) -> Option<std::ops::Range<usize>> {
    let first = prompt.menu.entries.first()?.row;
    // A strictly framed two-choice Read file prompt also proves the complete request when the
    // solid separator above its title is absent. This variant is reconstructed, not recorded.
    if let Some(body) = two_choice_read_body(screen, prompt, first) {
        return Some(body);
    }
    let top_rule = |row: usize| {
        let text = screen.row_text(row);
        let text = text.trim_end();
        text.chars().count() >= screen.cols() && solid_rule(text)
    };
    let top = (0..first).rev().find(|&row| top_rule(row))?;
    let question = (top + 1..first).rev().find(|&row| !screen.row_text(row).trim().is_empty())?;
    (collapse(&screen.row_text(question)) == prompt.question).then_some(top + 1..question)
}

/// The two-choice Read prompt's footer, lower case: "esc to cancel · tab to amend" (up to 2.1.336),
/// or 2.1.340's "tab to amend · … · esc to cancel" with hints of its own between ("ctrl+x r to report
/// unwanted prompt").
fn read_prompt_footer(footer: &str) -> bool {
    let hints: Vec<&str> = footer.split('·').map(str::trim).collect();
    hints == ["esc to cancel", "tab to amend"]
        || hints.len() >= 2 && hints.first() == Some(&"tab to amend") && hints.last() == Some(&"esc to cancel")
}

fn two_choice_read_body(screen: &Screen, prompt: &Permission, first: usize) -> Option<std::ops::Range<usize>> {
    if prompt.question != "Do you want to proceed?"
        || !prompt.menu.entries.iter().map(|entry| entry.text.as_str()).eq(["Yes", "No"])
        || !read_prompt_footer(&prompt.menu.footer_text())
    {
        return None;
    }
    let text = |row| screen.row_text(row).trim().to_owned();
    let question = (first.saturating_sub(BODY_ROWS)..first).rev().find(|&row| !text(row).is_empty())?;
    (text(question) == prompt.question).then_some(())?;
    let close = question.checked_sub(1)?;
    let rule = text(close);
    (rule.chars().count() >= 20 && rule.chars().all(|c| matches!(c, '╌' | '┄'))).then_some(())?;
    let open = (close.saturating_sub(BODY_ROWS)..close).rev().find(|&row| text(row) == rule)?;
    let title = open.checked_sub(1)?;
    (close > open + 1 && text(title) == "Read file" && text(open + 1).starts_with("Read(")).then_some(title..question)
}

pub(super) fn permission_row(screen: &Screen, row: usize) -> Option<String> {
    let text = screen.row_text(row);
    let text = without_report_hint(text.trim_end()).trim_end();
    (!text.is_empty()).then(|| text.strip_prefix(' ').unwrap_or(text).to_owned())
}

/// A dashed or solid rule row, as `permission_rows` keeps them.
pub(super) fn is_rule(text: &str) -> bool {
    rule(text.trim())
}

/// How Claude Code's warning about a file tool's real target starts: "This will modify <path>
/// (outside working directory) via a symlink" (2.1.332, a further account's memory file, whose
/// `projects` is a link to the first account's).
const WARNING_START: &str = "This will modify ";
/// How that warning ends, lower case.
const SYMLINK: &str = "via a symlink";
const WARNING_ENDS: [&str; 3] = [SYMLINK, "(outside working directory)", "(outside working directories)"];
/// How many rows the warning may wrap onto.
const WARNING_ROWS: usize = 4;

/// The rows of a permission prompt that hold Claude Code's warning about where a file tool really
/// writes, from the row it starts on to the row it ends on. Only above the prompt's first rule
/// (above the file's contents, whose rows start with their line number) and never the first row
/// (what is asked for). `rows` are the prompt's rows as `permission_rows` or its body give them.
pub(super) fn warning(rows: &[String]) -> Option<std::ops::Range<usize>> {
    let end = rows.iter().position(|row| is_rule(row)).unwrap_or(rows.len());
    let start = (1..end).find(|&i| rows[i].trim_start().starts_with(WARNING_START))?;
    let mut text = String::new();
    for (i, row) in rows.iter().enumerate().take(end.min(start + WARNING_ROWS)).skip(start) {
        text.push_str(row.trim());
        text.push(' ');
        let joined = collapse(&text).to_lowercase();
        if WARNING_ENDS.iter().any(|ending| joined.ends_with(ending)) {
            // "(outside working directory)" may end a row with "via a symlink" on the next one.
            let symlink = !joined.ends_with(SYMLINK)
                && rows.get(i + 1).is_some_and(|next| i + 1 < end && next.trim().to_lowercase() == SYMLINK);
            return Some(start..i + 1 + usize::from(symlink));
        }
    }
    None
}

/// The permission mode the indicator under the input row names, if any.
pub(in crate::view::chat) fn mode(screen: &Screen) -> Option<&'static str> {
    let row = screen.cursor().row;
    (row + 1..(row + 1 + MODE_ROWS).min(screen.rows())).find_map(|i| {
        let text = clean(&screen.row_text(i)).1.to_lowercase().replace('’', "'");
        MODES.iter().find(|(indicator, _)| text.contains(indicator)).map(|(_, name)| *name)
    })
}

/// Claude Code's own Ultracode, as the screen shows it (2.1.333, recorded 2026-12-02,
/// `effort_ultracode_*` fixtures): `Some(true)` on, `Some(false)` off, `None` when the screen does
/// not say. Two places say it. The effort indicator at the right end of a row under the input
/// (`◐ medium · ultracode · /effort`, `● high · /effort` when off), shown whenever no notice
/// stands in its place; and, at a clean prompt, the input's top rule, which carries the word
/// (`──── ultracode ─`) for a session without a name and is plain when Ultracode is off. A named
/// session shows its name on the rule either way, so there only the indicator tells.
pub(in crate::view::chat) fn ultracode(screen: &Screen) -> Option<bool> {
    let row = screen.cursor().row;
    let below = row + 1..(row + 1 + MODE_ROWS).min(screen.rows());
    if let Some(on) = below.into_iter().find_map(|i| effort_indicator(&screen.row_text(i))) {
        return Some(on);
    }
    if !crate::view::chat::submission::screen::clean_prompt(screen) {
        return None;
    }
    let (top, _) = input_box(screen)?;
    rule_ultracode(screen.row_text(top).trim())
}

/// Claude Code's `/effort` panel as the screen shows it (2.1.333, recorded 2026-12-02): the five
/// levels on one row, the marker `▲` on the slider row above them under the level it is at, and
/// whether its footer offers `s` for this session only (it does unless Ultracode was toggled in
/// the panel). One Left or Right moves the marker one level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::view::chat) struct EffortPanel {
    /// The level the marker is at (an index into `commands::EFFORT`).
    pub at: usize,
    pub session_key: bool,
}

/// The `/effort` panel's title, on a row of its own.
const EFFORT_TITLE: &str = "Effort";
/// How its footer's hints begin and end, lower case: "←/→ to adjust · s to use this session only ·
/// Enter to save · Esc to cancel" (2.1.333 to 2.1.340; no `s` once Ultracode is toggled in it), in
/// lower case from 2.1.341 on.
const EFFORT_FOOTER_FIRST: &str = "←/→ to adjust";
const EFFORT_FOOTER_LAST: &str = "esc to cancel";

/// A row is the `/effort` panel's footer: `·`-separated hints starting with `"←/→ to adjust"` and
/// ending with `"esc to cancel"` (in either case).
fn effort_footer(text: &str) -> bool {
    let lower = text.to_lowercase();
    let hints: Vec<&str> = lower.split('·').map(str::trim).collect();
    hints.len() >= 2
        && hints.len() <= FOOTER_HINTS
        && hints.first() == Some(&EFFORT_FOOTER_FIRST)
        && hints.last() == Some(&EFFORT_FOOTER_LAST)
        && hints.iter().all(|hint| footer_hint(hint))
}

/// The `/effort` panel's footer ending at the screen's last non-empty row `last`, also when a
/// narrow terminal wraps it onto up to three contiguous rows: its first row and joined text.
fn effort_footer_at(lines: &[String], last: usize) -> Option<(usize, String)> {
    const MAX_ROWS: usize = 3;
    for n in 1..=MAX_ROWS.min(last + 1) {
        let start = last + 1 - n;
        if lines[start].is_empty() || rule(&lines[start]) {
            break;
        }
        if n > 1 && start > 0 && !lines[start - 1].is_empty() && !rule(&lines[start - 1]) {
            continue;
        }
        let joined = collapse(&lines[start..=last].join(" "));
        if effort_footer(&joined) {
            return Some((start, joined));
        }
    }
    None
}

/// Where the `/effort` panel sits on `screen`, when its own frame is clearly on screen: a visible
/// full-width solid rule directly above its title `"Effort"`, the first row of its footer (at the
/// bottom of the screen, beginning with `"←/→ to adjust"` and ending with `"Esc to cancel"`), and
/// that footer's joined text. `None` while the input box or a permission prompt shows, or when any
/// of those pieces is missing.
fn effort_frame(screen: &Screen) -> Option<(usize, usize, String)> {
    if input_box(screen).is_some() || crate::attention::screen_permission_prompt(screen) || permission_like(screen) {
        return None;
    }
    let rows: Vec<(bool, String)> = (0..screen.rows()).map(|r| clean(&screen.row_text(r))).collect();
    let lines: Vec<String> = rows.iter().map(|(_, text)| text.clone()).collect();
    let last = (0..screen.rows()).rposition(|r| !screen.row_text(r).trim().is_empty())?;
    let (footer, footer_text) = effort_footer_at(&lines, last)?;
    if rows[footer..=last].iter().any(|(marked, _)| *marked) {
        return None;
    }
    let top_rule = |r: usize| {
        let text = screen.row_text(r);
        let text = text.trim_end();
        text.chars().count() >= screen.cols() && solid_rule(text)
    };
    let rule_row = (0..footer).rev().find(|&r| top_rule(r))?;
    let title = rule_row + 1;
    (title < footer && !rows[title].0 && lines[title] == EFFORT_TITLE).then_some((title, footer, footer_text))
}

pub(in crate::view::chat) fn effort_panel(screen: &Screen) -> Option<EffortPanel> {
    use crate::view::chat::commands::EFFORT;
    let (title, footer, footer_text) = effort_frame(screen)?;
    let rows: Vec<String> = (0..screen.rows()).map(|r| screen.row_text(r)).collect();
    let (levels_row, centres) = (title + 1..footer).rev().find_map(|r| {
        let chars: Vec<char> = rows[r].chars().collect();
        let mut words = Vec::new();
        let mut col = 0;
        while col < chars.len() {
            if chars[col].is_whitespace() {
                col += 1;
                continue;
            }
            let start = col;
            while col < chars.len() && !chars[col].is_whitespace() {
                col += 1;
            }
            words.push((chars[start..col].iter().collect::<String>(), start, col));
        }
        let levels: Vec<&str> = words.iter().take(EFFORT.len()).map(|(w, _, _)| w.as_str()).collect();
        (levels == EFFORT)
            .then(|| (r, words.iter().take(EFFORT.len()).map(|(_, a, b)| (a + b) as f32 / 2.0).collect::<Vec<_>>()))
    })?;
    let slider = levels_row.checked_sub(1).filter(|&r| r > title)?;
    let marker = rows[slider].chars().position(|c| c == '▲')? as f32;
    let at = (0..centres.len()).min_by(|&a, &b| (centres[a] - marker).abs().total_cmp(&(centres[b] - marker).abs()))?;
    Some(EffortPanel { at, session_key: footer_text.to_lowercase().contains("s to use this session only") })
}

/// Something on the screen with the `/effort` panel's own shape, read or not: a panel Chat opened
/// and may close with Esc. Only the panel counts, by what no other screen draws together: no live
/// input box or permission prompt, a visible full-width solid rule directly above its title
/// `"Effort"`, and, as the last non-empty row on the screen, a footer beginning with
/// `"←/→ to adjust"` and ending with `"Esc to cancel"`. Shared words alone are not enough: a
/// permission prompt shows the command or file it asks for, which can hold those words above the
/// prompt's own footer, and a `/model` panel has `"←/→ to adjust"` on a row of its own.
pub(in crate::view::chat) fn effort_panel_shown(screen: &Screen) -> bool {
    effort_frame(screen).is_some()
}

/// The effort indicator at the end of a row under the input: whether it names Ultracode.
pub(in crate::view::chat) fn effort_indicator(row: &str) -> Option<bool> {
    let rest = row.trim_end().strip_suffix("/effort")?.trim_end().strip_suffix('·')?;
    // Right-aligned: the group after the last run of spaces that sets it apart.
    let group = rest.trim_end().rsplit("  ").next()?.trim();
    let level = |part: &str| {
        let mut words = part.split_whitespace();
        let (glyph, word) = (words.next(), words.next());
        words.next().is_none()
            && glyph.is_some_and(|g| g.chars().count() == 1 && !g.chars().all(char::is_alphanumeric))
            && word.is_some_and(|w| crate::view::chat::commands::EFFORT.iter().chain(&["auto"]).any(|l| *l == w))
    };
    match group.split(" · ").collect::<Vec<_>>().as_slice() {
        [part, "ultracode"] if level(part) => Some(true),
        [part] if level(part) => Some(false),
        _ => None,
    }
}

/// The input's top rule: plain (off), with the word `ultracode` (on), or with a session's name
/// (the rule does not say).
fn rule_ultracode(text: &str) -> Option<bool> {
    if solid_rule(text) {
        return Some(false);
    }
    if !crate::view::chat::submission::screen::named_rule(text) {
        return None;
    }
    let label = text.trim_matches(|c| matches!(c, '─' | '━' | '═')).trim();
    (label == "ultracode").then_some(true)
}

/// Any CLI menu, picker or dialog near the input: its title row, its numbered choices when it has
/// them, else its rows to show read-only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Panel {
    pub title: String,
    pub menu: Option<Menu>,
    pub rows: Vec<String>,
    /// The footer offers Esc.
    pub esc: bool,
    /// For a question Claude asks: what the screen shows under each choice (its description),
    /// one text per menu entry; empty for any other menu.
    pub notes: Vec<String>,
    /// The menu is a question of Claude's (`AskUserQuestion`), known by its tab row.
    pub question: bool,
    /// A question's own header (" ☐ Colour" reads "Colour"); empty for a form's row of tabs and
    /// for any other menu.
    pub header: String,
    pub form: Option<FormTabs>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FormTabs {
    /// The question headers and whether the CLI marks them answered.
    pub questions: Vec<(String, bool)>,
    /// The highlighted tab, when it can be read (Submit is after the questions).
    pub current: Option<usize>,
    /// True when `current` came directly from terminal highlight styling (or the review panel),
    /// false when it was inferred from answered tick marks on a colourless screen.
    pub current_exact: bool,
    /// The terminal's review, not a reconstruction of answers on unseen pages.
    pub answers: Vec<(String, String)>,
}

/// The cells of `line`, one for each `char` of its text: the cell of a character comes again for
/// each mark that joined it (an accent, a skin tone), so a place in the text is a place here.
fn cells_by_char(line: &mdshared_term::Line) -> Vec<mdshared_term::Cell> {
    let cells = line.cells().iter().enumerate().filter(|(_, c)| !c.is_spacer());
    cells.flat_map(|(col, c)| std::iter::repeat_n(*c, 1 + line.marks(col).chars().count())).collect()
}

/// Read the tab labels from raw cells: `clean` would lose the tab separators and the selected
/// tab's background. The outer arrows and the final Submit marker are part of the shape.
fn form_tabs(screen: &Screen, row: usize) -> Option<FormTabs> {
    let raw = screen.row_text(row);
    let raw = raw.trim_end();
    if let Some(questions) = ask_tabs(raw.trim_start()) {
        return Some(ask_form_tabs(screen, row, raw, questions));
    }
    let inside = raw.strip_prefix("←  ")?.strip_suffix("  →")?;
    let tabs: Vec<_> = inside.split("  ").collect();
    let (submit, questions) = tabs.split_last()?;
    if !matches!(*submit, "✔ Submit" | "√ Submit") || !(1..=4).contains(&questions.len()) {
        return None;
    }
    let questions: Vec<(String, bool)> = questions
        .iter()
        .map(|tab| {
            let (label, answered) = [("☐ ", false), ("☒ ", true), ("[ ] ", false), ("[×] ", true), ("[x] ", true)]
                .into_iter()
                .find_map(|(marker, answered)| tab.strip_prefix(marker).map(|label| (label.trim(), answered)))?;
            (!label.is_empty()).then(|| (label.to_owned(), answered))
        })
        .collect::<Option<_>>()?;
    let line = screen.line(row)?;
    let normal = screen.cell(row, 0);
    let mut cells = cells_by_char(line).into_iter().skip(3);
    let selected: Vec<_> = tabs
        .iter()
        .enumerate()
        .filter_map(|(i, tab)| {
            let c = cells.next()?;
            let _ = cells.nth(tab.chars().count());
            (c.bg != normal.bg || c.attrs.contains(mdshared_term::Attrs::INVERSE)).then_some(i)
        })
        .collect();
    let current = if let [at] = selected.as_slice() { Some(*at) } else { None };
    Some(FormTabs { questions, current, current_exact: current.is_some(), answers: Vec::new() })
}

/// The 2.1.340 tab row's tabs, with the current one where exactly one tab is in reverse video
/// (Submit after the questions).
fn ask_form_tabs(screen: &Screen, row: usize, raw: &str, questions: Vec<(String, bool)>) -> FormTabs {
    let chars: Vec<char> = raw.chars().collect();
    let normal = screen.cell(row, 0);
    let cells = screen.line(row).map(cells_by_char).unwrap_or_default();
    let marked =
        |at: usize| cells.get(at).is_some_and(|c| c.bg != normal.bg || c.attrs.contains(mdshared_term::Attrs::INVERSE));
    let labels = questions.iter().map(|q| q.0.as_str()).chain(["Submit"]);
    // Each label is found after the one before it, past the leading "Ask" (after the row's indent).
    let ask: Vec<char> = ASK.chars().collect();
    let mut from = (0..chars.len()).find(|&at| chars[at..].starts_with(&ask)).map_or(0, |at| at + ask.len());
    let mut selected = Vec::new();
    for (i, label) in labels.enumerate() {
        let want: Vec<char> = label.chars().collect();
        let Some(at) = (from..chars.len()).find(|&at| chars[at..].starts_with(&want)) else { break };
        if marked(at) {
            selected.push(i);
        }
        from = at + want.len();
    }
    let current = if let [at] = selected.as_slice() { Some(*at) } else { None };
    FormTabs { questions, current, current_exact: current.is_some(), answers: Vec::new() }
}

/// The form header immediately under a rule, above this menu's entries. Search up to the
/// footer so a cut-off choice list still gets a question notice rather than a permission notice.
fn form_header(screen: &Screen, footer: usize) -> Option<(usize, FormTabs)> {
    (1.max(footer.saturating_sub(MENU_ROWS))..footer).rev().find_map(|row| {
        let raw = screen.row_text(row - 1);
        let rule = raw.trim();
        let named = crate::view::chat::submission::screen::named_rule(rule);
        ((solid_rule(rule) && rule.chars().count() >= screen.cols()) || named)
            .then(|| form_tabs(screen, row))
            .flatten()
            .map(|tabs| (row, tabs))
    })
}

fn form_page_waits(screen: &Screen) -> bool {
    live_footer(screen).is_some_and(|footer| {
        let hint = screen.row_text(footer).to_ascii_lowercase();
        let rows: Vec<String> = (0..screen.rows()).map(|row| clean(&screen.row_text(row)).1).collect();
        (hint.contains("enter to select") || ask_footer_at(&rows, footer)) && form_header(screen, footer).is_some()
    })
}

/// A recognisable question form even if the options or the review aren't readable in full.
pub(in crate::view::chat) fn form_waits(screen: &Screen) -> bool {
    !screen.modes().alt_screen && (form_page_waits(screen) || review(screen).is_some())
}

/// A question's header without its box, or after "Ask · " (Claude Code 2.1.340).
fn header_text(first: &str) -> String {
    ["☐ ", "☒ ", "[ ] ", "[×] ", "[x] "]
        .iter()
        .find_map(|b| first.strip_prefix(b))
        .or_else(|| ask_header(first))
        .map(|rest| rest.trim().to_owned())
        .unwrap_or_default()
}

/// The first row of a question Claude asks: its header with a box (" ☐ Colour") or after "Ask · "
/// (2.1.340), or a form's row of tabs. Boxes are drawn `[ ]` and `[×]` where Claude Code draws
/// without Unicode.
fn question_tabs(text: &str) -> bool {
    tab_bar(text)
        || ask_header(text).is_some()
        || ["☐ ", "☒ ", "[ ] ", "[×] ", "[x] "].iter().any(|b| text.starts_with(b))
}

/// A single question's header row from Claude Code 2.1.340 on: "Ask · Colour".
fn ask_header(text: &str) -> Option<&str> {
    text.strip_prefix(ASK_HEADER).filter(|rest| !rest.trim().is_empty())
}

/// A form's row of tabs from Claude Code 2.1.340 on: "Ask  Fruits ✔   Size   Submit", each
/// question's header with a tick once answered, then Submit; no arrows and no boxes. The current
/// tab is drawn in reverse video. The headers and whether each is answered.
pub(super) fn ask_tabs(text: &str) -> Option<Vec<(String, bool)>> {
    let rest = text.strip_prefix(ASK)?;
    rest.starts_with("  ").then_some(())?;
    let tabs: Vec<&str> = rest.split("  ").map(str::trim).filter(|tab| !tab.is_empty()).collect();
    let (submit, questions) = tabs.split_last()?;
    (*submit == "Submit" && (1..=4).contains(&questions.len())).then_some(())?;
    questions
        .iter()
        .map(|tab| {
            let ticked = tab.strip_suffix(" ✔").or_else(|| tab.strip_suffix(" √"));
            let label = ticked.unwrap_or(tab).trim();
            (!label.is_empty() && !label.contains('·')).then(|| (label.to_owned(), ticked.is_some()))
        })
        .collect()
}

/// A footer under a question from Claude Code 2.1.340 on: "↑/↓ to navigate · … · Esc to cancel".
fn ask_footer(text: &str) -> bool {
    let text = text.trim().to_lowercase();
    text.starts_with("↑/↓ to navigate") && text.ends_with("esc to cancel")
}

/// `ask_footer` at row `at`, also when a narrow pane wrapped it onto up to three rows (each but
/// the last then ends with its `·` separator) and `at` is any of them.
fn ask_footer_at(rows: &[String], at: usize) -> bool {
    const MAX_ROWS: usize = 3;
    let continued = |row: usize| rows.get(row).is_some_and(|text| text.trim_end().ends_with('·'));
    let mut start = at;
    while start + MAX_ROWS > at + 1 && start > 0 && continued(start - 1) {
        start -= 1;
    }
    let mut text = String::new();
    for row in rows.iter().skip(start).take(MAX_ROWS) {
        let row = row.trim();
        if row.is_empty() {
            break;
        }
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(row);
        if !row.ends_with('·') {
            break;
        }
    }
    ask_footer(&text)
}

/// The numbered menu with the rows the arrow keys also stop on: a multi-select question's
/// unnumbered Submit or Next row, after its "Type something" row.
pub(super) fn walk_menu(screen: &Screen) -> Option<Menu> {
    let mut menu = menu(screen)?;
    // The last row with a box is "Type something", whatever was typed on it since.
    let other = menu.entries.iter().rposition(|e| checkbox(&e.text).is_some());
    if let Some(other) = other
        && let Some(entry) = submit_row(screen, &menu, other)
    {
        menu.entries.insert(other + 1, entry);
    }
    Some(menu)
}

/// The review of a form's answers as a menu of its two entries. It has no footer; it is known by
/// its own rows (`review`).
fn review_panel(screen: &Screen) -> Option<Panel> {
    let ReviewShown { review, bar, first, footer } = review_rows(screen)?;
    let rows: Vec<(bool, String)> = (0..screen.rows()).map(|row| clean(&screen.row_text(row))).collect();
    let entries = (first..first + 2)
        .map(|row| Entry { row, highlighted: rows[row].0, text: numbered(&rows[row].1).map_or("", |n| n.1).to_owned() })
        .collect();
    let mut form = form_tabs(screen, bar)?;
    (form.questions.len() == review.answers.len()).then_some(())?;
    form.current = Some(form.questions.len());
    form.current_exact = true;
    form.answers = review.answers.clone();
    let answers: Vec<String> = review.answers.iter().map(|(q, a)| format!("{q} → {a}")).collect();
    let menu = Menu { entries, lines: rows.into_iter().map(|(_, text)| text).collect(), footer };
    Some(Panel {
        title: format!("{REVIEW}: {}", answers.join("; ")),
        menu: Some(menu),
        rows: Vec::new(),
        esc: false,
        notes: Vec::new(),
        question: true,
        header: String::new(),
        form: Some(form),
    })
}

/// The screen may show a permission prompt: recognised, or a menu with a permission prompt's rows
/// (or Yes and No choices over "Esc to cancel").
pub(in crate::view::chat) fn permission_like(screen: &Screen) -> bool {
    if crate::attention::screen_permission_prompt(screen) {
        return true;
    }
    if form_page_waits(screen) {
        return false;
    }
    let lines: Vec<String> =
        (0..screen.rows()).map(|row| clean(&screen.row_text(row)).1.to_lowercase().replace('’', "'")).collect();
    // The footer at the bottom of what the CLI draws. The cursor is no guide: with a menu open the
    // CLI parks it below the menu or in its corner (Claude Code 2.1.332).
    let Some(footer) = footer_row(screen, &lines) else {
        return false;
    };
    // The CLI draws a prompt or menu under a rule: rows above the nearest one are the conversation,
    // whose words say nothing about the menu. Without a rule every row near the footer counts.
    let first = footer.saturating_sub(LOOK_ROWS);
    let top = lines[first..footer].iter().rposition(|row| rule(row)).map_or(first, |at| first + at);
    let near = &lines[top..=footer];
    let yes_no = menu(screen).is_some_and(|m| {
        let texts = m.texts();
        let first = texts.first().map(|t| t.to_lowercase()).unwrap_or_default();
        (first.starts_with("yes") || first.starts_with("allow"))
            && texts.iter().any(|t| t.starts_with("No") || t.starts_with("Deny"))
    });
    near.iter().any(|row| PERMISSION_LOOKS.iter().any(|look| row.contains(look)))
        || yes_no && lines[footer].contains("esc to cancel")
}

pub(super) fn panel(screen: &Screen) -> Option<Panel> {
    if screen.modes().alt_screen || crate::attention::screen_permission_prompt(screen) {
        return None;
    }
    let lines: Vec<String> = (0..screen.rows()).map(|row| clean(&screen.row_text(row)).1).collect();
    if let Some((footer, BlockedSeen::Dialog)) = blocked_footer(screen, &lines) {
        // A partial list is for reading only. In particular a generic Close button must
        // never deliver Esc to a screen that may apply marks.
        let top = panel_top(screen, &lines, footer);
        return Some(Panel {
            title: BLOCKED_TAB.to_owned(),
            menu: None,
            rows: lines[top..=footer].iter().filter(|row| !row.is_empty() && !rule(row)).cloned().collect(),
            esc: false,
            notes: Vec::new(),
            question: false,
            header: String::new(),
            form: None,
        });
    }
    if let Some(review) = review_panel(screen) {
        return Some(review);
    }
    if form_page_waits(screen) {
        // Don't fall through to a generic numbered menu if the page can't be read in full.
        return form_panel(screen);
    }
    if permission_like(screen) {
        return None;
    }
    // Only a footer at the bottom of what the CLI draws: an old menu left in the output above has
    // the input and its status rows under it. The cursor is no guide (see `permission_like`).
    let footer = footer_row(screen, &lines)?;
    let hint = lines[footer].to_lowercase();
    let approves = blocked_piece(&hint);
    let esc = !approves && (hint.contains("esc") || select_footer(&lines, footer).is_some());
    let menu = if approves { None } else { walk_menu(screen) };
    let mut title = menu.as_ref().and_then(|m| m.above(4).last().map(|s| (*s).to_owned())).unwrap_or_default();
    // A question Claude asks: its text is every row between its tab row and its choices, and
    // each choice has its description under it.
    let (mut notes, mut question, mut header) = (Vec::new(), false, String::new());
    if let Some(menu) = &menu {
        let above = menu.above_box(FORM_ABOVE);
        if let Some((first, text)) = above.split_first().filter(|(first, _)| question_tabs(first)) {
            question = true;
            if !text.is_empty() {
                title = collapse(&text.join(" "));
                // The row over the question is its header, unless it is a form's tabs.
                if !tab_bar(first) {
                    header = header_text(first);
                }
            } else if !tab_bar(first) {
                title = (*first).to_owned();
            }
            notes = choice_notes(menu);
        }
    }
    // Rows of blocked calls are never plain choices, whatever footer Claude Code draws under
    // them: Enter on one marks it, and Esc may then apply the mark. A question Claude asks may
    // word its own choices so.
    let calls = !question
        && menu.as_ref().is_some_and(|menu| menu.entries.iter().any(|entry| entry.text.starts_with(BLOCKED_MARKS)));
    let (menu, esc) = if calls { (None, false) } else { (menu, esc) };
    let top = panel_top(screen, &lines, footer);
    let mut rows: Vec<(usize, &String)> =
        (top..footer).map(|row| (row, &lines[row])).filter(|(_, text)| !text.is_empty() && !rule(text)).collect();
    // The settings dialog's tab row: the selected tab names the panel.
    if menu.is_none()
        && let Some(&(row, text)) = rows.first()
        && settings_tabs(text)
    {
        title = selected(screen, row);
        rows.remove(0);
    }
    let rows = rows.into_iter().map(|(_, text)| text.clone()).collect();
    // With one multi-select, 2.1.346 goes straight to the answer unless no box
    // is checked. Then it shows a review under "Ask · Header", without tabs.
    let form = (question
        && !header.is_empty()
        && hint.contains("← to go back")
        && title == format!("{header}: Not answered")
        && menu.as_ref().is_some_and(|m| m.texts() == REVIEW_ENTRIES))
    .then(|| FormTabs {
        questions: vec![(header.clone(), false)],
        current: Some(1),
        current_exact: true,
        answers: vec![(header.clone(), "Not answered".into())],
    });
    Some(Panel { title, menu, rows, esc, notes, question, header, form })
}

/// Keep one description per choice, even an empty one. Since 2.1.340 the editable row
/// can be last. The echo check masks just that row and its notes before comparing pages.
fn choice_notes(menu: &Menu) -> Vec<String> {
    menu.entries
        .iter()
        .enumerate()
        .map(|(i, entry)| {
            let end = menu.entries.get(i + 1).map_or(menu.footer, |next| next.row);
            rows_between(menu, entry.row + 1, end)
        })
        .collect()
}

fn form_panel(screen: &Screen) -> Option<Panel> {
    let menu = walk_menu(screen)?;
    let (bar, mut tabs) = form_header(screen, menu.footer)?;
    let first = menu.entries.first()?.row;
    // Up to Claude Code 2.1.339 "Chat about this" is last; 2.1.340, known by its tab row, has none.
    let chat = menu.entries.last()?.text == CHAT_ABOUT;
    (chat || ask_tab_row(&menu.lines[bar])).then_some(())?;
    let choices = menu.entries.len() - usize::from(chat);
    (bar < first && choices >= 2).then_some(())?;
    select_footer(&menu.lines, menu.footer)
        .is_some()
        .then_some(())
        .or_else(|| ask_footer_at(&menu.lines, menu.footer).then_some(()))?;
    let text = &menu.lines[bar + 1..first];
    (!text.iter().any(|row| rule(row))).then_some(())?;
    let title = collapse(&text.join(" "));
    (!title.is_empty()).then_some(())?;
    let notes = choice_notes(&menu);
    // Text-only recordings have no selected-tab colours. Sequentially answered forms can still
    // show the next unanswered tab when all the ticks precede it.
    if tabs.current.is_none()
        && let Some(at) = tabs.questions.iter().position(|(_, answered)| !answered)
        && tabs.questions[at..].iter().all(|(_, answered)| !answered)
    {
        tabs.current = Some(at);
    }
    let header = tabs.current.and_then(|at| tabs.questions.get(at)).map(|q| q.0.clone()).unwrap_or_default();
    Some(Panel {
        title,
        menu: Some(menu),
        rows: Vec::new(),
        esc: true,
        notes,
        question: true,
        header,
        form: Some(tabs),
    })
}

/// The rule separating terminal conversation from a waiting card. Prefer the rule above its
/// first choice, not the inner rule above "Chat about this". No guessed start for a clipped card.
pub(in crate::view::chat) fn context_boundary(screen: &Screen) -> Option<usize> {
    let full = |row| {
        let raw = screen.row_text(row);
        let text = raw.trim();
        solid_rule(text) && text.chars().count() >= screen.cols()
            || crate::view::chat::submission::screen::named_rule(text)
    };
    if let Some(shown) = review_rows(screen) {
        return Some(form_header(screen, shown.first)?.0 - 1);
    }
    let footer = live_footer(screen)?;
    if let Some((row, _)) = form_header(screen, footer) {
        return Some(row - 1);
    }
    let view = question_view(screen);
    let first = menu(&view).and_then(|m| m.entries.first().map(|e| e.row)).unwrap_or(footer);
    (first.saturating_sub(MENU_ROWS)..first).rev().find(|&row| full(row))
}

/// Where a panel starts: under the nearest full-width solid rule above its footer. A panel
/// taller than the terminal has none on screen; it then starts at the top of the screen, unless
/// the rows above the footer show conversation (a `❯` prompt, `●` tool or `⎿` result row), in
/// which case only the last rows are taken.
fn panel_top(screen: &Screen, lines: &[String], footer: usize) -> usize {
    let full = |text: &str| solid_rule(text) && text.chars().count() >= screen.cols();
    if let Some(at) = lines[..footer].iter().rposition(|text| full(text)) {
        return at + 1;
    }
    let conversation = (0..footer).any(|row| {
        let text = screen.row_text(row);
        let text = text.trim_start();
        text.starts_with(['❯', '●', '⎿']) || text.starts_with("> ")
    });
    if conversation { footer.saturating_sub(PANEL_ROWS) } else { 0 }
}

/// The tab row of Claude Code's settings dialog ("Settings  Status  Config  Usage  Stats").
fn settings_tabs(text: &str) -> bool {
    let words: Vec<&str> = text.split_whitespace().collect();
    words.first() == Some(&"Settings") && words.contains(&"Config") && words.contains(&"Usage")
}

/// The text of a row's highlighted cells: the selected tab; empty when none is marked. Claude Code
/// draws the selected tab inverse, or, while the tab row itself has the keys (after Up from the
/// first row of the tab), on a background of the dialog's colour (2.1.332's `Tabs`: an inverse
/// `Text`, or a filled one once the header is focused).
fn selected(screen: &Screen, row: usize) -> String {
    selected_tab(screen, row, true)
}

fn selected_tab(screen: &Screen, row: usize, include_focused: bool) -> String {
    let Some(line) = screen.line(row) else { return String::new() };
    let lit = |c: &mdshared_term::Cell| {
        c.attrs.contains(mdshared_term::Attrs::INVERSE) || include_focused && c.bg != mdshared_term::Color::Default
    };
    let mut text = String::new();
    for (col, _) in line.cells().iter().enumerate().filter(|(_, c)| lit(c)) {
        crate::term::push_char(&mut text, line, col);
    }
    collapse(&text)
}

/// Rows a dialog's tab row may take: Claude Code wraps it tab by tab on a narrow terminal.
const TAB_ROWS: usize = 4;

/// The selected tab of the tab row starting at `row`, which a narrow terminal wraps: the
/// highlighted tab can then be on a row under the dialog's title.
fn tab_selected(screen: &Screen, lines: &[String], row: usize) -> String {
    (row..lines.len().min(row + TAB_ROWS))
        .take_while(|&r| !lines[r].is_empty())
        .map(|r| selected(screen, r))
        .find(|text| !text.is_empty())
        .unwrap_or_default()
}

/// The footer's hints only the list of blocked calls shows, lower case.
const BLOCKED_KEYS: [&str; 2] = ["r to retry", "enter to approve"];
/// What Esc does there mid-turn with a call marked to retry, lower case.
const BLOCKED_TELL: &str = "tell claude next prompt";
/// The tab of the /permissions dialog that lists them, as its tab row names it.
const BLOCKED_TAB: &str = "Recently blocked";
const BLOCKED_NOTE: &str = "Commands auto mode recently blocked. Approving adds no rule.";
/// The row under an entry list with marks: "Esc will approve 1 blocked call".
const BLOCKED_PENDING: &str = "Esc will ";
/// The same row as Claude Code 2.1.340 words it: "Esc to approve 1 blocked call".
const BLOCKED_PENDING_TO: &str = "Esc to ";

/// The row under the marked calls, in the words up to 2.1.336 whichever words it shows in: "Esc
/// will approve 1 blocked call". 2.1.340's "Esc to approve 1 blocked call" is told from the footer's
/// "Esc to approve 1 blocked" by the word after "blocked". The key's name in either case (2.1.341
/// writes its hints in lower case).
fn blocked_pending(text: &str) -> Option<String> {
    let after = |prefix: &str| {
        text.get(..prefix.len()).filter(|head| head.eq_ignore_ascii_case(prefix)).map(|_| &text[prefix.len()..])
    };
    if let Some(rest) = after(BLOCKED_PENDING) {
        return Some(format!("{BLOCKED_PENDING}{rest}"));
    }
    let rest = after(BLOCKED_PENDING_TO)?;
    (rest.contains(" blocked call")).then(|| format!("{BLOCKED_PENDING}{rest}"))
}

/// How a blocked call's row starts: not marked, or marked to be approved or retried.
const BLOCKED_MARKS: [char; 2] = ['✘', '✔'];
/// What a row marked for a retry says after the call's description.
const BLOCKED_RETRY_MARK: &str = "(retry)";

/// Rows the list's footer may take: Ink wraps it at any space to the terminal's width, four rows
/// at 20 columns.
const FOOTER_ROWS: usize = 6;

/// The list's footer read from its words, wherever Ink broke its rows.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Footer {
    /// How many rows it takes.
    rows: usize,
    /// It offers `r` and Enter, so a key there marks a call.
    keys: bool,
    /// What it says Esc does, as drawn. Empty when Ctrl+C has replaced the Esc hint.
    esc: String,
}

/// Hints a footer line may hold before its Esc hint.
const FOOTER_HINTS: usize = 6;

/// One hint of a footer line, lower case: its keys, " to ", and what they do ("↑/↓ to navigate",
/// "←/→ to switch", "/ to search", "enter to select").
fn footer_hint(text: &str) -> bool {
    text.split_once(" to ").is_some_and(|(keys, action)| {
        !keys.is_empty() && keys.chars().count() <= 24 && !action.is_empty() && action.split(' ').count() <= 4
    })
}

/// Inside a wrapped reason, even "able to clear" fits the loose shape of a footer
/// hint. Require a key from the dialog, including when only one hint fits the row.
fn blocked_reason_hint(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    footer_closing(&lower)
        || lower.split(" · ").any(|hint| {
            hint.split_once(" to ").is_some_and(|(key, action)| {
                matches!(key, "esc" | "escape" | "enter" | "r" | "↑/↓" | "↑" | "↓" | "←/→" | "/" | "ctrl+g")
                    && !action.is_empty()
            })
        })
}

/// What the dialog shows in its footer's place for a moment after one Ctrl+C or Ctrl+D there:
/// "Press Ctrl-C again to close". Esc still does what it did.
fn footer_closing(lower: &str) -> bool {
    lower
        .strip_prefix("press ")
        .and_then(|rest| rest.strip_suffix(" again to close"))
        .is_some_and(|key| !key.is_empty() && key.chars().count() <= 24)
}

/// The whole text of the dialog's footer, or `None`: whether it offers `r` and Enter, and what it
/// says Esc does. Claude Code 2.1.332 draws one of three lines there. With the keys in the list,
/// the list's own hints: "↑/↓ to navigate" only while nothing is marked, "r to retry" and "Enter
/// to approve" while the highlighted call can be marked, then Esc. With the keys on the tab row
/// (Up from the first call) or on another tab, the hints Claude Code gathers itself, other keys
/// before the same Esc hint ("↓ to navigate · ←/→ to switch · Esc to approve 1 blocked";
/// "←/→ to switch · / to search · Enter to select · Esc to close" was recorded on the Allow tab).
/// And for a moment after one Ctrl+C, "Press Ctrl-C again to close", which says nothing of Esc.
/// Whitespace is already collapsed.
fn footer_words(text: &str) -> Option<(bool, String)> {
    let lower = text.to_ascii_lowercase();
    if footer_closing(&lower) {
        // This says what a second Ctrl+C does, nothing about Esc.
        return Some((false, String::new()));
    }
    let mut hints: Vec<&str> = lower.split(" · ").collect();
    let esc = hints.pop()?.strip_prefix("esc to ")?;
    if hints.len() > FOOTER_HINTS || !hints.iter().all(|hint| footer_hint(hint)) {
        return None;
    }
    let count = |action: &str| {
        esc.strip_prefix(action)
            .and_then(|rest| rest.strip_suffix(" blocked"))
            .is_some_and(|n| !n.is_empty() && n.len() <= 4 && n.bytes().all(|b| b.is_ascii_digit()))
    };
    let known = esc == "close" || esc == BLOCKED_TELL || count("approve ") || count("retry ");
    let keys = BLOCKED_KEYS.iter().all(|key| hints.contains(key));
    // ASCII lower-casing keeps every byte where it was.
    known.then(|| (keys, text[text.len() - esc.len()..].to_owned()))
}

/// The list's footer starting at `row`: its rows joined (a narrow terminal wraps it at any space,
/// mid-hint too) until they read as the whole footer.
fn footer_at(lines: &[String], row: usize) -> Option<Footer> {
    let mut text = String::new();
    for (i, line) in lines[row..].iter().take(FOOTER_ROWS).enumerate() {
        if line.is_empty() {
            break;
        }
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(line);
        if let Some((keys, esc)) = footer_words(&text) {
            return Some(Footer { rows: i + 1, keys, esc });
        }
    }
    None
}

/// The first row of the list's footer whose last row is `end`. While the highlighted call cannot
/// be marked here (its command does not fit, a withheld input, a refusal), or while the tab row
/// has the keys, the footer has no `r` and Enter: it is then the list's by what it offers Esc for
/// (approving, retrying or telling Claude, words no other screen uses), or, offering only to
/// close, by the list's own rows above it. A last line in words Switch does not know is taken
/// for the list's too when it stands alone right under the highlighted call's preview and the
/// list's own rows: whatever a later Claude Code writes there is held as well (as the dialog
/// under its tab row, else as a line that cannot be placed: a reply can show the same rows).
fn footer_ending(screen: &Screen, lines: &[String], end: usize) -> Option<usize> {
    let from = end.saturating_sub(FOOTER_ROWS - 1);
    let known = (from..=end).find(|&row| {
        footer_at(lines, row).is_some_and(|footer| {
            row + footer.rows - 1 == end
                && (footer.keys
                    || !footer.esc.is_empty() && footer.esc != "close"
                    || list_above(screen, lines, row, false)
                    || footer.esc.is_empty() && live_permission_tabs(screen, lines, row).is_some())
        })
    });
    known.or_else(|| {
        let start = (from..=end).rev().take_while(|&row| !lines[row].is_empty()).last()?;
        let alone = start.checked_sub(1).is_some_and(|above| lines[above].is_empty());
        (alone && list_above(screen, lines, start, true)).then_some(start)
    })
}

/// Rows a call's preview takes at most between its dashed rules: eight of its command, the hint
/// that more are hidden, the line saying it cannot be marked here, and some to spare.
const PREVIEW_ROWS: usize = 14;

/// Rows above the preview looked through for one of the list's own: a call's reason wraps in its
/// own column, onto many rows on a narrow terminal, and a list of more calls than fit ends with
/// a row saying how many more there are.
const LIST_ABOVE: usize = 24;

/// The list's own rows are right above `row`: past the highlighted call's preview (the rows
/// between its two dashed rules, whatever the command in them reads), a numbered `✘`/`✔` call,
/// "Esc will …", the note, or a line saying why a call cannot be marked, before any solid rule or
/// row only the conversation draws. With `preview` the preview must be there, right above `row`.
fn list_above(screen: &Screen, lines: &[String], row: usize, preview: bool) -> bool {
    let dashed = |r: usize| dashed_rule(&screen.row_text(r));
    let mut rows = (0..row).rev().filter(|&r| !lines[r].is_empty()).peekable();
    if rows.peek().is_some_and(|&r| dashed(r)) {
        rows.next();
        let mut opened = false;
        for r in rows.by_ref().take(PREVIEW_ROWS) {
            if dashed(r) {
                opened = true;
                break;
            }
            // Claude Code says inside the preview's box why its call cannot be marked.
            if blocked_notice(&lines[r]) {
                return true;
            }
        }
        if !opened {
            return false;
        }
    } else if preview {
        return false;
    }
    for r in rows.filter(|&r| !screen.row_text(r).trim_start().starts_with('│')).take(LIST_ABOVE) {
        if dashed(r) {
            continue;
        }
        if solid_rule(&lines[r]) || conversation_row(screen, r) {
            return false;
        }
        if list_row(screen, &lines[r], r) {
            return true;
        }
    }
    false
}

/// Why no call can be marked here (Claude Code 2.1.332), cut at the edge with `…` or not.
const BLOCKED_NOTICES: [&str; 2] = ["This row can't be approved here:", "Marks cleared: terminal shrank."];

fn blocked_notice(line: &str) -> bool {
    let cut = line.trim_end_matches('…').trim_end();
    BLOCKED_NOTICES.iter().any(|notice| line.starts_with(notice) || cut.chars().count() >= 8 && notice.starts_with(cut))
}

/// Where the live list's footer would end: the last rows with anything on them above the input
/// box (with the rows Claude Code may draw between, [`BLOCKED_GAP`]), or with no input box at the bottom of
/// the screen (whatever a redraw left under it, but no input row). A footer anywhere else is
/// conversation or another screen's.
fn footer_ends(screen: &Screen, lines: &[String]) -> Vec<usize> {
    if let Some((top, _)) = input_box(screen) {
        return (0..top).rev().filter(|&row| !lines[row].is_empty()).take(BLOCKED_GAP + 1).collect();
    }
    let Some(last) = (0..screen.rows()).rposition(|row| !screen.row_text(row).trim().is_empty()) else {
        return Vec::new();
    };
    let input = |row| crate::view::chat::submission::screen::marks_input(screen, row);
    (0..=last)
        .rev()
        .filter(|&row| !lines[row].is_empty())
        .take(UNDER_FOOTER + 1)
        .take_while(|&row| !input(row))
        .collect()
}

/// The first row of a footer of the list where the live one would be.
fn footer_placed(screen: &Screen, lines: &[String]) -> Option<usize> {
    footer_ends(screen, lines).into_iter().find_map(|end| footer_ending(screen, lines, end))
}

/// A footer row, lower case, that is the blocked list's or a wrapped piece of it ("Enter to
/// approve", "Esc to approve", "approve 2 blocked"): it gets no choices and no Esc. Other words of
/// approving (the goal proposal's "↑ to reach the first lines, then approve") keep theirs.
fn blocked_piece(hint: &str) -> bool {
    let count = |at: usize| {
        let rest = &hint[at + "approve ".len()..];
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        digits > 0 && rest[digits..].starts_with(" blocked")
    };
    hint.contains("enter to approve")
        || hint.contains("esc to approve")
        || hint.match_indices("approve ").any(|(at, _)| count(at))
}

fn dashed_rule(line: &str) -> bool {
    let line = line.trim();
    line.chars().count() >= 4 && line.chars().all(|c| matches!(c, '╌' | '┄'))
}

/// Rows besides the footer that may sit between it and a still-visible input box: a notification,
/// or mid-turn the working line with its tip, a few todos or a queued message. None of that is
/// recorded under the list, so the reach is generous: a footer found here is told apart from
/// conversation by [`footer_seen`], and one that cannot be told holds Chat all the same.
const BLOCKED_GAP: usize = 8;

/// What a footer-like row of the blocked list above a visible input box is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::view::chat) enum BlockedSeen {
    /// The list itself: its tab row or its own rows are right above the footer.
    Dialog,
    /// Nothing tells: the list's rows may be in scrollback, or the line is quoted in a reply.
    /// Every key is held all the same, with a word of its own.
    Undecided,
    /// The terminal is too short to tell ([`cut_above_input`]): every row above the input box
    /// may be the end of the list's footer, its first words scrolled off. Held as well.
    Cut,
}

/// Unlike other menus, Recently blocked can leave the input box and agent list visible below
/// its footer. Look just above that box (skipping a row or two Claude Code may draw there), never
/// inside it or among its status rows; the footer is read by its words, wrapped anywhere. Ordinary output
/// right above the input can quote the footer (an answer about this dialog; `clean` drops its
/// indent and `>`): that is told apart by [`footer_seen`]. With no input box, the footer at the
/// bottom of the screen, wrapped or not, is the dialog's.
fn blocked_footer(screen: &Screen, lines: &[String]) -> Option<(usize, BlockedSeen)> {
    let footer = footer_placed(screen, lines)?;
    // A last line in words Switch does not know (see `footer_ending`) proves less: with or without
    // an input box it is the dialog only under the dialog's tab row.
    if input_box(screen).is_none() && footer_at(lines, footer).is_some() {
        return Some((footer, BlockedSeen::Dialog));
    }
    footer_seen(screen, lines, footer).map(|seen| (footer, seen))
}

/// The tab row of the /permissions dialog: "Permissions  Recently blocked   Allow   Ask   Deny …",
/// which a terminal under 80 columns wraps tab by tab onto the rows under it; or its start, cut,
/// with Recently blocked highlighted.
fn permission_tabs(screen: &Screen, lines: &[String], row: usize) -> bool {
    if lines[row].split_whitespace().next() != Some("Permissions") || conversation_row(screen, row) {
        return false;
    }
    let block = lines[row..].iter().take(TAB_ROWS).take_while(|line| !line.is_empty());
    let words: Vec<&str> = block.flat_map(|line| line.split_whitespace()).collect();
    words.contains(&"Allow") && words.contains(&"Deny") || tab_selected(screen, lines, row) == BLOCKED_TAB
}

/// The row is drawn by the conversation, never by the blocked list outside a call's preview: an
/// input mark (the user's earlier prompt), Claude's `●` or a result's `⎿`.
fn conversation_row(screen: &Screen, row: usize) -> bool {
    let raw = screen.row_text(row);
    let text = raw.trim_start();
    text.starts_with(['●', '⎿']) || crate::view::chat::submission::screen::marks_input(screen, row)
}

/// The rows of the highlighted call's preview over `footer`: those between the two dashed rules
/// nearest it (an earlier rule alone, in a reply, says nothing).
fn preview_rows(screen: &Screen, footer: usize) -> std::ops::Range<usize> {
    let mut rules = (0..footer).rev().filter(|&row| dashed_rule(&screen.row_text(row)));
    match (rules.next(), rules.next()) {
        (Some(close), Some(open)) => open..close + 1,
        _ => footer..footer,
    }
}

/// A row of the list's own: a call ("n. ✘ …", highlighted or not), the line under the calls
/// ("Esc will approve 1 blocked call"), a preview's dashed rule, the note, or a line saying why a
/// call cannot be marked.
fn list_row(screen: &Screen, line: &str, row: usize) -> bool {
    // In place of the highlight mark, the first and last rows shown of a longer list have an
    // arrow: more calls that way.
    let line = line.strip_prefix(['↑', '↓']).map_or(line, str::trim_start);
    let call = numbered(line).is_some_and(|(_, rest)| rest.starts_with(BLOCKED_MARKS));
    call || line.starts_with(BLOCKED_PENDING)
        || dashed_rule(&screen.row_text(row))
        || line == BLOCKED_NOTE
        || blocked_notice(line)
}

fn live_permission_tabs(screen: &Screen, lines: &[String], footer: usize) -> Option<usize> {
    (0..footer).rev().take_while(|&row| !full_rule(screen, lines, row)).find(|&row| permission_tabs(screen, lines, row))
}

fn full_rule(screen: &Screen, lines: &[String], row: usize) -> bool {
    solid_rule(&lines[row]) && screen.row_text(row).trim_end().chars().count() + 1 >= screen.cols()
}

/// What the footer-like row at `footer` is, or `None` for conversation text. Conversation only on
/// positive evidence: a row only the conversation draws (an input mark, `●`, `⎿`), or a solid
/// rule, between the footer and the list's tab row, outside the call's preview (the rows between
/// the two dashed rules nearest the footer, and any row drawn after a `│`, which `clean` drops);
/// or a tab row with another tab selected (or none highlighted) and no full-width rule under it,
/// unless a tab is highlighted and the footer offers Esc to apply marks: the marks made in the
/// list wait on the dialog's other tabs too. With no such tab row
/// (a list taller than the screen, a tab row cut on a narrow terminal and not recognised, one
/// quoted above the list's own top) the search stops at the nearest full-width solid rule, which
/// is the dialog's own top as often as the conversation's. The
/// dialog: its tab row, or one of its own rows nearest the footer. Else it cannot be told, and
/// fails closed.
fn footer_seen(screen: &Screen, lines: &[String], footer: usize) -> Option<BlockedSeen> {
    // A tab row with a full-width rule under it, before the footer, is no tab row of this list:
    // quoted higher up, over the live list whose own tab row is cut past knowing.
    let tabs = live_permission_tabs(screen, lines, footer);
    if let Some(selected) = tabs.map(|row| tab_selected(screen, lines, row)).filter(|tab| tab != BLOCKED_TAB) {
        // Another tab of the live dialog has a highlighted tab too, and Esc there still applies
        // the marks made on this one. Hold it if the footer says that, or if Ctrl+C
        // hid the answer. A tab row with no highlight can just be a quotation.
        let may_apply = footer_at(lines, footer).is_some_and(|footer| footer.esc != "close");
        return (may_apply && !selected.is_empty()).then_some(BlockedSeen::Dialog);
    }
    let start = tabs.map_or_else(
        || (0..footer).rev().find(|&row| full_rule(screen, lines, row)).map_or(0, |row| row + 1),
        |row| row + 1,
    );
    let preview = preview_rows(screen, footer);
    let outside = |row: &usize| !preview.contains(row) && !screen.row_text(*row).trim_start().starts_with('│');
    if (start..footer).filter(outside).any(|row| solid_rule(&lines[row]) || conversation_row(screen, row)) {
        return None;
    }
    if tabs.is_some() {
        return Some(BlockedSeen::Dialog);
    }
    let nearest =
        (0..footer).rev().find(|&row| !lines[row].is_empty() && !screen.row_text(row).trim_start().starts_with('│'));
    // Only under a footer in the list's known words: a reply showing the list and going on in
    // prose has the same rows above a line Switch does not know.
    let known = footer_at(lines, footer).is_some();
    Some(if known && nearest.is_some_and(|row| list_row(screen, &lines[row], row)) {
        BlockedSeen::Dialog
    } else {
        BlockedSeen::Undecided
    })
}

/// The dialog's note under its tab row at `tabs`, its rows joined: a narrow terminal wraps it,
/// and the tab row itself, cut or wrapped, can take a row or two above it.
fn blocked_note_under(lines: &[String], tabs: usize) -> bool {
    let Some(start) = (tabs + 1..lines.len().min(tabs + 8)).find(|&row| lines[row].starts_with("Commands ")) else {
        return false;
    };
    // The calls follow the note at once when a line over it says the marks were cleared or the
    // call cannot be marked, so its rows are joined only until they read as the note.
    let mut text = String::new();
    for line in lines[start..].iter().take(FOOTER_ROWS).take_while(|line| !line.is_empty()) {
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(line);
        if text == BLOCKED_NOTE {
            return true;
        }
    }
    false
}

/// What of the blocked list a screen shows, for the interlocks: `None` when nothing does.
pub(in crate::view::chat) fn blocked_seen(screen: &Screen) -> Option<BlockedSeen> {
    let lines: Vec<_> = (0..screen.rows()).map(|row| clean(&screen.row_text(row)).1).collect();
    if let Some((_, seen)) = blocked_footer(screen, &lines) {
        return Some(seen);
    }
    // During a redraw the selected tab and its note can be visible before the footer. They
    // establish the interlock, but never suffice to drive the card.
    let tabs = lines.iter().enumerate().any(|(row, line)| {
        line.starts_with("Permissions")
            && tab_selected(screen, &lines, row) == BLOCKED_TAB
            && blocked_note_under(&lines, row)
    });
    if tabs {
        return Some(BlockedSeen::Dialog);
    }
    cut_above_input(screen, &lines).then_some(BlockedSeen::Cut)
}

/// A terminal so short that what is above the input box cannot be read (review F19, 2026-12-01).
/// A narrow terminal wraps the list's footer onto several rows; when only its last ones fit
/// above the input box ("approve · Esc to close" on a 42-column terminal five rows high, as a
/// closed drawer dragged small keeps it), its words are no footer and the list's own rows are in
/// scrollback, so the screen would read as an empty prompt and a message's Enter would mark a
/// blocked call. Taken as the list's (held, never as an empty prompt) when every row from the
/// top of the screen down to the input box has text, within the reach of a footer and the rows
/// Claude Code draws under it, and none is a row only the conversation draws or a solid rule.
/// The top row must be in the footers' words only (any piece of them, wrapped anywhere); rows
/// under it may be what Claude Code draws between the footer and the box. A screen this short
/// that is the conversation and happens to read so is held too, which costs a send, never a key
/// in the wrong place. Not recorded at this size: laid out from the generator's rows.
fn cut_above_input(screen: &Screen, lines: &[String]) -> bool {
    let Some((top, _)) = input_box(screen) else { return false };
    (1..=FOOTER_ROWS + BLOCKED_GAP).contains(&top)
        && footer_piece(&lines[0])
        && (0..top).all(|row| !lines[row].is_empty() && !solid_rule(&lines[row]) && !conversation_row(screen, row))
}

/// Words the list's footers are made of (`footer_words`), lower case: its keys, its actions,
/// what Esc does, and the moment after one Ctrl+C.
const FOOTER_VOCABULARY: [&str; 26] = [
    "↑/↓", "↑", "↓", "←/→", "/", "·", "to", "navigate", "r", "retry", "enter", "approve", "esc", "close", "switch",
    "search", "select", "tell", "claude", "next", "prompt", "blocked", "press", "ctrl-c", "again", "ctrl-d",
];

/// A row that can be a piece of the list's footer: nothing but its words and counts.
fn footer_piece(line: &str) -> bool {
    let lower = line.to_lowercase();
    let mut words = lower.split_whitespace().peekable();
    words.peek().is_some()
        && words.all(|w| FOOTER_VOCABULARY.contains(&w) || w.len() <= 4 && w.bytes().all(|b| b.is_ascii_digit()))
}

/// A safety interlock independent of parsing the choices, drawing the card or enabling menus.
pub(in crate::view::chat) fn blocked_dialog(screen: &Screen) -> bool {
    blocked_seen(screen).is_some()
}

/// The list's footer, wrapped or not and whoever drew it, is where the live one would be: right
/// above the input box, or at the bottom of a screen without one. Generic card keys (a choice,
/// Enter) never go then, as Enter on a call marks it; only the list's own card, which checks what
/// it painted against the screen, sends keys there. Higher up it is conversation (Claude showing
/// a recorded screen), which no key reaches.
pub(in crate::view::chat) fn blocked_footer_shown(screen: &Screen) -> bool {
    let lines: Vec<_> = (0..screen.rows()).map(|row| clean(&screen.row_text(row)).1).collect();
    footer_placed(screen, &lines).is_some()
}

/// Some rows on screen offer Esc to apply marks in the list's words ("Esc to approve 4 blocked",
/// "Esc to retry 1 blocked", "Esc to tell Claude next prompt"), anywhere, wrapped at any space and
/// whatever surrounds them, or a row says Esc will ("Esc will approve 1 blocked call", the row
/// under the list's calls). Whatever else the screen shows, an Esc from Chat could then apply
/// them: Stop and every other Esc Chat writes on its own refuse.
pub(in crate::view::chat) fn esc_may_apply_marks(screen: &Screen) -> bool {
    let lines: Vec<_> = (0..screen.rows()).map(|row| clean(&screen.row_text(row)).1.to_ascii_lowercase()).collect();
    let offered = (0..lines.len()).any(|row| {
        let text: Vec<&str> =
            lines[row..].iter().take(FOOTER_ROWS).take_while(|l| !l.is_empty()).map(|l| l.as_str()).collect();
        let text = text.join(" ");
        text.match_indices("esc to ").any(|(at, hint)| {
            let rest = &text[at + hint.len()..];
            let count = |action: &str| {
                rest.strip_prefix(action).is_some_and(|rest| {
                    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
                    digits > 0 && rest[digits..].starts_with(" blocked")
                })
            };
            rest.starts_with(BLOCKED_TELL) || count("approve ") || count("retry ")
        })
    });
    offered || lines.iter().any(|line| esc_will_apply(line))
}

/// The row under the list's calls while any is marked, lower case: "Esc will approve 1 blocked
/// call", "Esc will retry 2 blocked calls", "Esc will tell Claude about 1 blocked call at your
/// next prompt", cut at the edge of a narrow terminal with `…` or not. It shows whatever the footer
/// says, also for the moment the footer reads "Press Ctrl-C again to close".
fn esc_will_apply(line: &str) -> bool {
    const WILL: [&str; 3] = ["esc will approve ", "esc will retry ", "esc will tell claude about "];
    // Claude Code ends a line it cut with `…`.
    let cut = line.strip_suffix('…').map(str::trim_end);
    WILL.iter().any(|will| {
        line.starts_with(will) || cut.is_some_and(|cut| cut.len() >= "esc will".len() && will.starts_with(cut))
    })
}

/// What the user marked a blocked call for in the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mark {
    /// `✘`: nothing; the call stays blocked.
    None,
    /// `✔`: Esc tells Claude it may retry the call.
    Approve,
    /// `✔ … (retry)`: Esc tells Claude so and starts the retry at once.
    Retry,
}

/// The "Recently blocked" tab of Claude Code's /permissions dialog (2.1.332, the `blocked_*`
/// fixtures): the calls auto mode's classifier blocked, newest first, each "n. ✘ what  why"; the
/// highlighted one's command between dashed rules under the list. Enter marks the highlighted
/// call to be approved (`✔`) and Enter again unmarks it; `r` marks it to be retried (`✔ … (retry)`)
/// and `r` again turns that into an approval. While anything is marked a row under the list says
/// what Esc will do and the footer reads "Esc to approve 1 blocked" instead of "Esc to close".
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Blocked {
    /// The tab's own words: "Commands auto mode recently blocked. Approving adds no rule."
    pub note: String,
    /// The calls, as the rows read after their number (mark, description, reason).
    pub menu: Menu,
    pub marks: Vec<Mark>,
    /// "Esc will approve 1 blocked call", while anything is marked.
    pub pending: Option<String>,
    /// The highlighted call's own rows (its command), as drawn; from 2.1.352 the code that makes
    /// the call, or its command when that code is one plain Bash call (`blocked_call`).
    pub detail: Vec<String>,
    /// What the footer says Esc does: "close", "approve 1 blocked", "retry 1 blocked".
    pub esc: String,
}

/// The list of blocked calls, only as its own screen: the dialog's top rule, its tab row with
/// "Recently blocked" selected, the tab's note, the numbered calls with exactly one highlighted,
/// the row saying what Esc will do, the highlighted call's rows between two dashed rules, and the
/// footer offering `r`, Enter and Esc. Any other row and it is not read.
pub(super) fn blocked(screen: &Screen) -> Option<Blocked> {
    if screen.modes().alt_screen {
        return None;
    }
    let rows: Vec<(bool, String)> = (0..screen.rows()).map(|row| clean(&screen.row_text(row))).collect();
    let lines: Vec<String> = rows.iter().map(|(_, text)| text.clone()).collect();
    let (footer, BlockedSeen::Dialog) = blocked_footer(screen, &lines)? else { return None };
    // Without `r` and Enter no call can be marked here: read only, through the plain panel.
    let esc = footer_at(&lines, footer).filter(|footer| footer.keys)?.esc;
    let top = (0..footer).rev().find(|&row| {
        let text = screen.row_text(row);
        let text = text.trim_end();
        text.chars().count() >= screen.cols() && solid_rule(text)
    })?;
    let mut at = (top + 1..footer).filter(|&row| !lines[row].is_empty()).peekable();
    let tabs = at.next()?;
    (lines[tabs].starts_with("Permissions") && selected_tab(screen, tabs, false) == BLOCKED_TAB).then_some(())?;
    let note = lines[at.next()?].clone();
    (note == BLOCKED_NOTE).then_some(())?;
    let (mut entries, mut marks) = (Vec::new(), Vec::new());
    let mut pending = None;
    let mut next = at.next()?;
    loop {
        let (highlighted, text) = &rows[next];
        if let Some((n, rest)) = numbered(text) {
            (n == entries.len() + 1 && pending.is_none()).then_some(())?;
            let mark = match rest.strip_prefix(BLOCKED_MARKS)?.strip_prefix(' ')? {
                _ if rest.starts_with(BLOCKED_MARKS[0]) => Mark::None,
                words if words.contains(BLOCKED_RETRY_MARK) => Mark::Retry,
                _ => Mark::Approve,
            };
            let mut entry = Entry { row: next, highlighted: *highlighted, text: rest.to_owned() };
            // The classifier's reason wraps in its own column (2.1.351). Read the column
            // before clean collapses the gap after the label. Only adjacent rows aligned
            // with the reason belong to this call, never a mark, notice or status row.
            if let Some((label, _)) = screen.row_text(next).split_once("  Auto mode:") {
                let column = mdshared_term::str_width(label) + 2;
                while let Some(&row) = at.peek() {
                    let (lit, part) = &rows[row];
                    let raw = screen.row_text(row);
                    if row != next + 1 || raw.find(|c| c != ' ') != Some(column) {
                        break;
                    }
                    if *lit
                        || numbered(part).is_some()
                        || part.starts_with(BLOCKED_MARKS)
                        || list_row(screen, part, row)
                        || blocked_pending(part).is_some()
                        || blocked_reason_hint(part)
                        || rule(part)
                    {
                        return None;
                    }
                    entry.text.push(' ');
                    entry.text.push_str(part);
                    next = at.next()?;
                }
            }
            entries.push(entry);
            marks.push(mark);
        } else if let Some(will) = blocked_pending(text).filter(|_| pending.is_none() && !highlighted) {
            pending = Some(will);
        } else {
            break;
        }
        next = at.next()?;
    }
    // The highlighted call's rows, between two dashed rules; nothing after them but the footer.
    dashed_rule(&screen.row_text(next)).then_some(())?;
    let rest: Vec<usize> = at.collect();
    let (&close, detail) = rest.split_last()?;
    (dashed_rule(&screen.row_text(close))
        && !detail.is_empty()
        && detail.iter().all(|&row| !dashed_rule(&screen.row_text(row))))
    .then_some(())?;
    // Use the physical rows inside the preview. In particular a blank command line is drawn
    // as a lone `│` and disappears from the cleaned nonblank rows.
    let detail = (next + 1..close)
        .filter(|&row| !screen.row_text(row).trim().is_empty())
        .map(|row| {
            let text = screen.row_text(row);
            // The dialog's indent and the row's own column of margin.
            let text = text.trim_end();
            let text = text.strip_prefix("  ").unwrap_or(text);
            text.strip_prefix(' ').unwrap_or(text).to_owned()
        })
        .collect::<Vec<_>>();
    // 2.1.352 draws the code that makes the call; one plain Bash call reads as its command.
    let detail = blocked_call::command(&detail).unwrap_or(detail);
    let menu = Menu { entries, lines, footer };
    menu.highlight()?;
    // The footer and the status below the calls redraw separately. Only act on their
    // agreement with the visible marks. When retries exist the CLI reports their count.
    let retries = marks.iter().filter(|&&m| m == Mark::Retry).count();
    let approvals = marks.iter().filter(|&&m| m == Mark::Approve).count();
    let (n, action) = if retries > 0 { (retries, "retry") } else { (approvals, "approve") };
    let calls = if n == 1 { "call" } else { "calls" };
    let consistent = if n == 0 {
        // Close writes Esc directly. Even a hint split across reason rows must veto it.
        esc == "close" && pending.is_none() && !esc_may_apply_marks(screen)
    } else if retries > 0 && esc.eq_ignore_ascii_case(BLOCKED_TELL) {
        pending == Some(format!("Esc will tell Claude about {n} blocked {calls} at your next prompt"))
    } else {
        esc == format!("{action} {n} blocked") && pending == Some(format!("Esc will {action} {n} blocked {calls}"))
    };
    consistent.then_some(())?;
    Some(Blocked { note, menu, marks, pending, detail, esc })
}

/// The live input row: a `❯` row between two solid rules, the lowest on the screen. It is found
/// without the cursor, which the CLI parks in its agent list while that has the keys.
pub(super) fn input_row(screen: &Screen) -> Option<usize> {
    let text = |r: usize| screen.row_text(r).trim().to_owned();
    (1..screen.rows().saturating_sub(1)).rev().find(|&r| {
        let top = text(r - 1);
        text(r).starts_with(prompt_mark)
            && (solid_rule(&top) || crate::view::chat::submission::screen::named_rule(&top))
            && solid_rule(&text(r + 1))
    })
}

/// The row that opens a tool call's block, `Tool(summary)`, with or without its bullet (it blinks
/// while the call runs): whether it names this shell command (cut with "…" when long).
fn names_command(row: &str, tool: &str, command: &str) -> bool {
    let row = collapse(row.trim().trim_start_matches('●'));
    let Some(inner) = row.strip_prefix(tool).and_then(|r| r.strip_prefix('(')) else { return false };
    let command = collapse(command.lines().next().unwrap_or_default());
    match inner.strip_suffix(')') {
        Some(whole) if whole == command => true,
        _ => {
            inner.trim_end_matches(')').strip_suffix('…').is_some_and(|cut| !cut.is_empty() && command.starts_with(cut))
        }
    }
}

/// The CLI offers Ctrl+B for this running shell command: its "(ctrl+b to run in background)" row
/// ends the call's own block, whose `Tool(command)` row is above it, a few rows over the input box
/// (Claude Code 2.1.332, `bg_hint`).
pub(super) fn background_hint(screen: &Screen, tool: &str, command: &str) -> bool {
    let Some(input) = input_row(screen) else { return false };
    let hint =
        (input.saturating_sub(HINT_ROWS)..input).rev().find(|&r| clean(&screen.row_text(r)).1 == BACKGROUND_HINT);
    let Some(hint) = hint else { return false };
    (hint.saturating_sub(BLOCK_ROWS)..hint).rev().any(|r| names_command(&screen.row_text(r), tool, command))
}

/// The call's block says the command now runs in the background (`bg_moved`).
pub(super) fn backgrounded(screen: &Screen, tool: &str, command: &str) -> bool {
    let Some(input) = input_row(screen) else { return false };
    (input.saturating_sub(MOVED_ROWS)..input).any(|r| {
        names_command(&screen.row_text(r), tool, command)
            && clean(&screen.row_text(r + 1)).1.trim_start_matches('⎿').trim_start().starts_with(BACKGROUNDED)
    })
}

/// Where the CLI's agent list has the keys, by the hint row under the input box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ListKeys {
    /// The input has them; its hint row offers "↓ to manage".
    Input,
    /// The list has them, its highlight on the main session ("↑/↓ to select").
    Select,
    /// The highlight is on a running agent ("enter to view · x to stop").
    Stop,
    /// The highlight is on an agent that has ended ("enter to view · x to clear").
    Clear,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AgentState {
    /// Its status starts with how long it has run ("5s · ↓ 37.8k tokens").
    Running,
    Stopped,
    /// Anything else (and the main session): Chat does not stop it.
    Other,
}

/// One row of the agent list: `● main` first, then `◯ type  description  status`. The filled mark
/// is on the row Claude Code shows: main, or the agent picked with Enter (`◯ main`, `● type …`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct AgentRow {
    pub name: String,
    pub description: String,
    pub state: AgentState,
    /// Its mark is filled: Claude Code shows this one.
    pub shown: bool,
}

/// The agent list the CLI draws under its input box while background agents exist (Claude Code
/// 2.1.332, the `agents_*` fixtures).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct AgentList {
    pub keys: ListKeys,
    /// The main session first.
    pub rows: Vec<AgentRow>,
    pub highlight: Option<usize>,
}

impl AgentList {
    /// The rows without their states, to tell that the list is still the same one.
    pub fn names(&self) -> Vec<(&str, &str)> {
        self.rows.iter().map(|r| (r.name.as_str(), r.description.as_str())).collect()
    }
}

fn agent_row(row: &str) -> Option<(bool, AgentRow)> {
    let row = row.trim();
    let highlighted = row.starts_with(prompt_mark);
    let row = row.trim_start_matches(prompt_mark).trim_start();
    let shown = row.starts_with('●');
    let rest = row.strip_prefix(['●', '◯'])?.strip_prefix(' ')?;
    if rest == "main" {
        let main = AgentRow { name: "main".into(), description: String::new(), state: AgentState::Other, shown };
        return Some((highlighted, main));
    }
    let parts: Vec<&str> = rest.split("  ").map(str::trim).filter(|p| !p.is_empty()).collect();
    let [name, description, status] = parts[..] else { return None };
    let state = if status.starts_with(|c: char| c.is_ascii_digit()) {
        AgentState::Running
    } else if status.starts_with("stopped ") {
        AgentState::Stopped
    } else {
        AgentState::Other
    };
    Some((highlighted, AgentRow { name: name.into(), description: description.into(), state, shown }))
}

/// The agent list under the input box, and where its keys are; `None` for anything else.
pub(super) fn agent_list(screen: &Screen) -> Option<AgentList> {
    list_under_input(screen, false)
}

/// The agent list as read for its rows' states only: also under the hint row offering to resume
/// a stopped agent, which Chat never drives the list from (`agent_list` says `None` there).
pub(super) fn agent_list_states(screen: &Screen) -> Option<AgentList> {
    list_under_input(screen, true)
}

fn list_under_input(screen: &Screen, resume: bool) -> Option<AgentList> {
    let (_, bottom) = input_box(screen)?;
    // The hint row ends with the effort ("◐ medium · /effort") after a gap, also while the list
    // has the keys (2.1.332, `agent-message`): only what comes before the gap is the hint.
    let row = screen.row_text(bottom + 1);
    let hint = row.trim().split("   ").next().unwrap_or_default().trim().to_owned();
    let parts: Vec<String> = hint.split(" · ").map(collapse).collect();
    let has = |part: &str| parts.iter().any(|p| p == part);
    let keys = match () {
        // With the highlight on main; "· enter to view" after it while Claude Code shows an agent.
        _ if hint == LIST_SELECT || parts.len() == 2 && parts[0] == LIST_SELECT && parts[1] == LIST_VIEW => {
            ListKeys::Select
        }
        _ if parts.first().is_some_and(|p| p == LIST_VIEW) && has(LIST_STOP) => ListKeys::Stop,
        _ if parts.first().is_some_and(|p| p == LIST_VIEW) && has(LIST_CLEAR) => ListKeys::Clear,
        // The input's hint row ends with the effort, after a gap.
        _ if parts.iter().any(|p| p == LIST_MANAGE || p.starts_with(&format!("{LIST_MANAGE} "))) => ListKeys::Input,
        // Manual mode replaces the manage hint while editing an agent message.
        _ if has("esc to stop") && hint.contains("manual mode on") => ListKeys::Input,
        _ if resume && has(LIST_RESUME) => ListKeys::Input,
        _ => return None,
    };
    // A notice (usage, a tip) may sit between the hint row and the list.
    let first = (bottom + 2..(bottom + 5).min(screen.rows()))
        .find(|&r| agent_row(&screen.row_text(r)).is_some_and(|(_, row)| row.name == "main"))?;
    let mut rows = Vec::new();
    let mut highlight = None;
    for r in first..screen.rows() {
        let text = screen.row_text(r);
        if text.trim().is_empty() {
            break;
        }
        let (highlighted, row) = agent_row(&text)?;
        if highlighted {
            if highlight.is_some() {
                return None;
            }
            highlight = Some(rows.len());
        }
        rows.push(row);
    }
    let fits = match keys {
        ListKeys::Input => highlight.is_none(),
        // On main, or right after Enter on the agent Claude Code now shows.
        ListKeys::Select => highlight.is_some_and(|h| h == 0 || rows[h].shown),
        ListKeys::Stop => highlight.is_some_and(|h| h > 0 && rows[h].state == AgentState::Running),
        ListKeys::Clear => highlight.is_some_and(|h| h > 0),
    };
    (fits && rows.len() > 1).then_some(AgentList { keys, rows, highlight })
}

/// The agent Claude Code shows instead of the main session, by the name its empty input's
/// placeholder gives ("Message @general-purpose…": the agent's name or type, cut to 20 columns);
/// `None` when the input is not empty or shows no such placeholder. From Claude Code 2.1.332's
/// bundle; the `agent-message` compat script records it.
pub(in crate::view::chat) fn viewing_agent(screen: &Screen) -> Option<String> {
    let input = input_row(screen)?;
    let row = screen.row_text(input);
    let rest = row.trim().trim_start_matches(prompt_mark).trim();
    let name = rest.strip_prefix(VIEWING)?.trim_end_matches('…').trim();
    (!name.is_empty() && !name.contains("  ")).then(|| name.to_owned())
}

/// The placeholder's name is this agent type's, whole or cut.
pub(in crate::view::chat) fn names_agent(shown: &str, agent_type: &str) -> bool {
    shown == agent_type || agent_type.starts_with(shown) && shown.chars().count() >= 8
}

/// The agent list under the input has the keys: a row of it is highlighted (`❯ ● …`, `❯ ◯ …`),
/// whatever its hint row says. Keys then go to the list, and Enter to its highlighted row.
pub(in crate::view::chat) fn list_has_keys(screen: &Screen) -> bool {
    if let Some(list) = agent_list(screen) {
        return list.keys != ListKeys::Input;
    }
    let Some(input) = input_row(screen) else { return false };
    (input + 3..screen.rows()).any(|r| agent_row(&screen.row_text(r)).is_some_and(|(highlighted, _)| highlighted))
}

/// Claude Code shows an agent instead of the main session: its empty input's placeholder names
/// one, or its agent list's `main` row is not the filled one.
pub(in crate::view::chat) fn agent_shown(screen: &Screen) -> bool {
    viewing_agent(screen).is_some() || agent_list(screen).is_some_and(|list| !list.rows[0].shown)
}

/// The input shows and no agent list is under it: its hint row offers no "↓ to manage" and no
/// `● main` row follows (Claude Code draws the list only while background agents exist).
pub(super) fn no_agent_list(screen: &Screen) -> bool {
    let Some(input) = input_row(screen) else { return false };
    let hint = collapse(&screen.row_text(input + 2));
    !hint.contains(LIST_MANAGE)
        && !hint.starts_with(LIST_SELECT)
        && !hint.starts_with(LIST_VIEW)
        && !(input + 3..(input + 6).min(screen.rows()))
            .any(|r| agent_row(&screen.row_text(r)).is_some_and(|(_, row)| row.name == "main"))
}

/// The rewind list Esc Esc opens at an idle prompt (Claude Code 2.1.332, `rewind_*`): its prompts
/// oldest first, each over a row naming its code changes, then "(current)".
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RewindList {
    /// Each prompt as the list shows it (its first line, cut with "…"), then "(current)".
    pub entries: Vec<String>,
    pub highlight: usize,
}

/// The last row reading `title` with `next` under it (blank rows between): the row after `next`.
fn titled(screen: &Screen, title: &str, next: &str) -> Option<usize> {
    // The rewind's screens take the input box's place: with it on screen, a title is text.
    input_box(screen).is_none().then_some(())?;
    let text = |r: usize| clean(&screen.row_text(r)).1;
    let under = |r: usize| (r + 1..screen.rows()).find(|&n| !text(n).is_empty());
    let top = (0..screen.rows()).rev().find(|&r| text(r) == title && under(r).is_some_and(|n| text(n) == next))?;
    under(top).map(|n| n + 1)
}

pub(super) fn rewind_list(screen: &Screen) -> Option<RewindList> {
    let start = titled(screen, REWIND_TITLE, REWIND_LIST)?;
    // Match the footer only on the last non-empty line of the screen: a prompt in the list can
    // itself read "enter to continue · esc to cancel", which must not hide the real footer.
    let last = (start..screen.rows()).rev().find(|&r| !screen.row_text(r).trim().is_empty())?;
    let (footer_marked, footer_text) = clean(&screen.row_text(last));
    let footer_lower = footer_text.to_lowercase();
    if footer_marked
        || footer_lower.strip_prefix(REWIND_LIST_ARROWS).unwrap_or(&footer_lower) != REWIND_LIST_FOOTER.to_lowercase()
    {
        return None;
    }
    // Blank rows part the entries; they carry nothing.
    let rows: Vec<(bool, String)> =
        (start..last).map(|r| clean(&screen.row_text(r))).filter(|(_, text)| !text.is_empty()).collect();
    let (current, rest) = rows.split_last()?;
    if current.1 != REWIND_CURRENT || rest.len() % 2 != 0 {
        return None;
    }
    let mut entries = Vec::new();
    let mut marked = Vec::new();
    for (i, pair) in rest.chunks(2).enumerate() {
        let [(mark, prompt), (summary_marked, summary)] = pair else { return None };
        if *summary_marked || prompt.is_empty() || summary.is_empty() {
            return None;
        }
        if *mark {
            marked.push(i);
        }
        entries.push(prompt.clone());
    }
    if current.0 {
        marked.push(entries.len());
    }
    entries.push(REWIND_CURRENT.to_owned());
    let [highlight] = marked[..] else { return None };
    Some(RewindList { entries, highlight })
}

/// The rewind's choices for one prompt, after Enter on it in the list (`rewind_actions*`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct RewindActions {
    /// The quoted prompt, its rows joined (without the "(… ago)" row).
    pub quoted: String,
    /// What each choice does to the conversation and the code, and any warning under the choices.
    pub body: Vec<String>,
    pub choices: Vec<String>,
    pub highlight: Option<usize>,
}

pub(super) fn rewind_actions(screen: &Screen) -> Option<RewindActions> {
    let start = titled(screen, REWIND_TITLE, REWIND_ACTIONS)?;
    let raw: Vec<String> =
        (start..screen.rows()).map(|r| screen.row_text(r).trim().to_owned()).filter(|row| !row.is_empty()).collect();
    let quote: Vec<String> =
        raw.iter().take_while(|row| row.starts_with('│')).map(|row| collapse(row.trim_start_matches('│'))).collect();
    let (ago, quote) = quote.split_last()?;
    if !(ago.starts_with('(') && ago.ends_with(" ago)")) || quote.is_empty() {
        return None;
    }
    let mut actions = RewindActions { quoted: collapse(&quote.join(" ")), ..RewindActions::default() };
    for row in &raw[quote.len() + 1..] {
        let (marked, text) = clean(row);
        match numbered(&text) {
            Some((n, choice)) if n == actions.choices.len() + 1 => {
                if marked {
                    if actions.highlight.is_some() {
                        return None;
                    }
                    actions.highlight = Some(actions.choices.len());
                }
                actions.choices.push(choice.to_owned());
            }
            Some(_) => return None,
            None if marked => return None,
            None if !text.is_empty() => actions.body.push(text),
            None => {}
        }
    }
    (!actions.choices.is_empty()).then_some(actions)
}

/// The rewind list shows `prompt` on this row: its first line, whole, or cut with "…" (a prompt of
/// several lines always is).
pub(super) fn rewind_row_is(row: &str, prompt: &str) -> bool {
    let first = collapse(prompt.trim().lines().next().unwrap_or_default());
    let several = prompt.trim().lines().nth(1).is_some();
    match row.strip_suffix('…').map(str::trim_end) {
        Some(cut) => !cut.is_empty() && first.starts_with(cut),
        None => !several && row == first,
    }
}

/// The plan approval menu: its question right above the choices, one of which keeps planning.
pub(super) fn plan(screen: &Screen) -> Option<Menu> {
    let menu = menu(screen)?;
    let asks = menu.above_box(4).last().is_some_and(|q| q.ends_with(PLAN_ASKS));
    (asks && plan_keep(&menu).is_some()).then_some(menu)
}

/// The plan approval's choice that keeps planning.
pub(super) fn plan_keep(menu: &Menu) -> Option<usize> {
    menu.entries.iter().position(|e| PLAN_KEEP.iter().any(|keep| e.text.contains(keep)))
}

/// The block characters a /usage bar is drawn with; its empty part is coloured cells, so a 0%
/// bar shows no characters at all (Claude Code 2.1.332).
const BAR_BLOCKS: [char; 8] = ['█', '▉', '▊', '▋', '▌', '▍', '▎', '▏'];

/// A usage bar row: block characters (none at 0%), then "N% used" (or "left"). The percentage
/// and the words after the bar.
pub(in crate::view::chat) fn usage_bar(row: &str) -> Option<(u8, &str)> {
    let rest = row.trim().trim_start_matches(BAR_BLOCKS).trim_start();
    let (digits, after) = rest.split_once('%')?;
    (!digits.is_empty() && digits.len() <= 3 && digits.chars().all(|c| c.is_ascii_digit())).then_some(())?;
    let percent: u8 = digits.parse().ok().filter(|p| *p <= 100)?;
    matches!(after.trim(), "used" | "left").then_some((percent, rest))
}

/// The row a multi-select question draws, unnumbered, under "Type something": "Next" while another
/// question follows, "Submit" on the last (Claude Code 2.1.332).
pub(super) const SUBMIT_ROWS: [&str; 2] = ["Submit", "Next"];
/// The free-text row of a multi-select question while it holds no text.
pub(super) const OTHER_BOX: &str = "[ ] Type something";
/// The same from Claude Code 2.1.340 on.
pub(super) const OTHER_BOX_ELSE: &str = "[ ] Type something else";
/// The heading of the step after a form's last question.
pub(super) const REVIEW: &str = "Review your answers";
const REVIEW_ENTRIES: [&str; 2] = ["Submit answers", "Cancel"];

/// A multi-select entry's box and the text after it.
pub(super) fn checkbox(text: &str) -> Option<(bool, &str)> {
    // The tick is `√` where Claude Code draws without Unicode.
    let ticked = text.strip_prefix("[✔] ").or_else(|| text.strip_prefix("[√] "));
    ticked.map(|rest| (true, rest)).or_else(|| text.strip_prefix("[ ] ").map(|rest| (false, rest)))
}

/// The row of question tabs over a form: "←  ☐ Size  ☐ Speed  ✔ Submit  →".
/// From Claude Code 2.1.340 on, "Ask Fruits ✔ Size Submit" as `clean` leaves it (its tabs are
/// told apart only on the raw row: `ask_tabs`).
pub(super) fn tab_bar(text: &str) -> bool {
    text.starts_with('←') && text.ends_with('→') || ask_tab_row(text)
}

/// The 2.1.340 tab row as `clean` leaves it.
pub(super) fn ask_tab_row(text: &str) -> bool {
    text.strip_prefix("Ask ").is_some_and(|rest| rest.ends_with(" Submit") && !rest.starts_with('·'))
}

/// A multi-select question's Submit or Next row, drawn without a number between entry `other`
/// ("Type something") and the next entry: the last non-empty row there that is not a rule. Rows
/// between `other` and it are the typed text wrapping on.
pub(super) fn submit_row(screen: &Screen, menu: &Menu, other: usize) -> Option<Entry> {
    let start = menu.entries.get(other)?.row + 1;
    let end = menu.entries.get(other + 1).map_or(menu.footer, |e| e.row);
    let row = (start..end).rev().find(|&row| {
        let text = &menu.lines[row];
        !text.is_empty() && !rule(text)
    })?;
    let (highlighted, text) = clean(&screen.row_text(row));
    SUBMIT_ROWS.contains(&text.as_str()).then_some(Entry { row, highlighted, text })
}

/// Rows from `start` up to `end` that are neither empty nor rules, joined.
pub(super) fn rows_between(menu: &Menu, start: usize, end: usize) -> String {
    let rows = menu.lines.get(start..end).unwrap_or_default();
    collapse(&rows.iter().filter(|t| !t.is_empty() && !rule(t)).cloned().collect::<Vec<_>>().join(" "))
}

/// The review a form shows after its last question, as the CLI draws it with no footer: the tab
/// row, "Review your answers", a "● question" and "→ answer" pair per question (each may wrap
/// onto the rows under it), then "1. Submit answers" and "2. Cancel" as the last rows drawn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Review {
    pub answers: Vec<(String, String)>,
    /// 0 on "Submit answers", 1 on "Cancel"; `None` unless exactly one of them is highlighted.
    pub highlight: Option<usize>,
}

/// The last row the review draws: under "Cancel" Claude Code may leave blank rows and the input
/// box's rule, plain or with the session's name (2.1.332).
fn review_last(rows: &[(bool, String)]) -> Option<usize> {
    rows.iter().rposition(|(_, text)| {
        !text.is_empty() && !rule(text) && !crate::view::chat::submission::screen::named_rule(text)
    })
}

pub(super) fn review(screen: &Screen) -> Option<Review> {
    review_rows(screen).map(|shown| shown.review)
}

/// A review as the screen shows it: the review, its tab row, its two entries' rows and the row
/// under them (the footer, or the row after the last one drawn).
struct ReviewShown {
    review: Review,
    bar: usize,
    first: usize,
    footer: usize,
}

fn review_rows(screen: &Screen) -> Option<ReviewShown> {
    classic_review(screen).or_else(|| ask_review(screen))
}

/// The review from Claude Code 2.1.340 on: the tab row with Submit current, a "Header:  answer"
/// row per question (the answer may wrap onto the rows under it), "1. Submit answers" and "2.
/// Cancel", then the question footer. The answers are paired with the questions' headers.
fn ask_review(screen: &Screen) -> Option<ReviewShown> {
    let rows: Vec<(bool, String)> = (0..screen.rows()).map(|row| clean(&screen.row_text(row))).collect();
    let texts: Vec<String> = rows.iter().map(|(_, text)| text.clone()).collect();
    let footer = footer_row(screen, &texts)?;
    ask_footer_at(&texts, footer).then_some(())?;
    // A blank row comes between "Cancel" and the footer.
    let last = (0..footer).rev().find(|&row| !texts[row].is_empty())?;
    let first = last.checked_sub(1)?;
    let entry = |at: usize, n: usize| numbered(&rows[at].1) == Some((n + 1, REVIEW_ENTRIES[n]));
    (entry(first, 0) && entry(last, 1)).then_some(())?;
    let raw = |row: usize| screen.row_text(row).trim().to_owned();
    let bar = (first.saturating_sub(MENU_ROWS)..first).rev().find(|&row| ask_tabs(&raw(row)).is_some())?;
    let headers = ask_tabs(&raw(bar))?;
    // The review comes once every question is answered: each tab has its tick.
    headers.iter().all(|(_, answered)| *answered).then_some(())?;
    let mut answers: Vec<(String, String)> = Vec::new();
    for (highlighted, text) in &rows[bar + 1..first] {
        if *highlighted {
            return None;
        }
        if text.is_empty() {
            continue;
        }
        let next = headers.get(answers.len()).and_then(|(header, _)| text.strip_prefix(&format!("{header}:")));
        match next {
            Some(answer) if answer.is_empty() || answer.starts_with(' ') => {
                answers.push((headers[answers.len()].0.clone(), answer.trim().to_owned()));
            }
            _ => answers.last_mut()?.1.push_str(&format!(" {text}")),
        }
    }
    (answers.len() == headers.len() && answers.iter().all(|(_, answer)| !answer.is_empty())).then_some(())?;
    let highlight = match (rows[first].0, rows[last].0) {
        (true, false) => Some(0),
        (false, true) => Some(1),
        _ => None,
    };
    Some(ReviewShown { review: Review { answers, highlight }, bar, first, footer })
}

fn classic_review(screen: &Screen) -> Option<ReviewShown> {
    let rows: Vec<(bool, String)> = (0..screen.rows()).map(|row| clean(&screen.row_text(row))).collect();
    let last = review_last(&rows)?;
    let first = last.checked_sub(1)?;
    let entry = |at: usize, n: usize| numbered(&rows[at].1) == Some((n + 1, REVIEW_ENTRIES[n]));
    (entry(first, 0) && entry(last, 1)).then_some(())?;
    // With the input box on screen these rows are the user's text or the conversation.
    input_box(screen).is_none().then_some(())?;
    let anchor = rows[..first].iter().rposition(|(_, text)| text == REVIEW)?;
    let above = rows[..anchor].iter().rev().find(|(_, text)| !text.is_empty())?;
    (tab_bar(&above.1) && !rows[anchor].0).then_some(())?;
    let mut answers: Vec<(String, String)> = Vec::new();
    for (highlighted, text) in &rows[anchor + 1..first] {
        if *highlighted {
            return None;
        }
        if text.is_empty() {
            continue;
        }
        if let Some(question) = text.strip_prefix("● ") {
            answers.push((question.to_owned(), String::new()));
            continue;
        }
        let pair = answers.last_mut()?;
        match text.strip_prefix("→ ") {
            Some(answer) if pair.1.is_empty() => pair.1 = answer.to_owned(),
            Some(_) => return None,
            None if pair.1.is_empty() => pair.0 = format!("{} {text}", pair.0),
            None => pair.1 = format!("{} {text}", pair.1),
        }
    }
    (!answers.is_empty() && answers.iter().all(|(_, answer)| !answer.is_empty())).then_some(())?;
    let highlight = match (rows[first].0, rows[last].0) {
        (true, false) => Some(0),
        (false, true) => Some(1),
        _ => None,
    };
    let bar = (0..anchor).rev().find(|&row| !rows[row].1.is_empty())?;
    Some(ReviewShown { review: Review { answers, highlight }, bar, first, footer: last + 1 })
}

/// The row under a question's preview box about notes (Claude Code 2.1.332).
const NOTES: &str = "Notes:";

/// How far right a box beside a question's choices starts at least: the choices' own column
/// (`❯ 1. `) and a short label come first.
const SIDE_BOX_LEFT: usize = 12;

/// A box Claude Code draws beside a question's choices: the highlighted option's `preview`
/// (recorded from 2.1.332, fixtures `preview_*`: column 34 of 100). Its column and its rows, top
/// and bottom edges included, and the "Notes: press n to add notes" row under it when there is
/// one: a top-left corner (`┌` or `╭`) followed by a rule at column [`SIDE_BOX_LEFT`] or further
/// right, the same column's side (`│`) on every row down to a bottom-left corner (`└` or `╰`),
/// text left of it on one of those rows, and a menu footer under it. The lowest such box counts.
pub(super) fn side_box(screen: &Screen) -> Option<(usize, std::ops::Range<usize>)> {
    let footer = (0..screen.rows()).rposition(|r| menu_footer(&screen.row_text(r)))?;
    let ch = |r: usize, c: usize| screen.cell(r, c).ch;
    let mut found = None;
    for top in 0..footer {
        for col in SIDE_BOX_LEFT..screen.cols().saturating_sub(2) {
            if !matches!(ch(top, col), '┌' | '╭') || ch(top, col + 1) != '─' {
                continue;
            }
            let mut bottom = None;
            for r in top + 1..footer {
                match ch(r, col) {
                    '│' | '┃' => {}
                    '└' | '╰' => {
                        bottom = Some(r);
                        break;
                    }
                    _ => break,
                }
            }
            let Some(bottom) = bottom.filter(|&b| b > top + 1) else { continue };
            let beside = (top..=bottom).any(|r| (0..col).any(|c| !ch(r, c).is_whitespace()));
            // Under the box, in its column, a row about the notes the terminal takes with the
            // answer ("Notes: press n to add notes"): the box's too.
            let from_col = |r: usize| (col..screen.cols()).map(|c| ch(r, c)).collect::<String>();
            let notes = (bottom + 1..(bottom + 3).min(footer))
                .find(|&r| !screen.row_text(r).trim().is_empty())
                .filter(|&r| from_col(r).trim_start().starts_with(NOTES) && (0..col).all(|c| ch(r, c) == ' '));
            if beside {
                found = Some((col, top..notes.unwrap_or(bottom) + 1));
            }
            break;
        }
    }
    found
}

/// The screen as a question is read from it: without the box [`side_box`] finds beside the
/// choices, whose rows would otherwise run into the choices' and the question's text. Every
/// other cell, the cursor and the modes the keys are encoded for are as they were.
pub(in crate::view::chat) fn question_view(screen: &Screen) -> std::borrow::Cow<'_, Screen> {
    use crate::view::chat::terminal_card::sgr;
    let Some((col, rows)) = side_box(screen) else { return std::borrow::Cow::Borrowed(screen) };
    let modes = screen.modes();
    let mut feed = String::new();
    if modes.app_cursor {
        feed.push_str("\x1b[?1h");
    }
    if modes.bracketed_paste {
        feed.push_str("\x1b[?2004h");
    }
    for r in 0..screen.rows() {
        let Some(line) = screen.line(r) else { continue };
        let end = if rows.contains(&r) { col } else { screen.cols() };
        let used = crate::term::used_cols(line, |c| c.ch == ' ' && c.bg == mdshared_term::Color::Default);
        let cells = &line.cells()[..end.min(used)];
        feed.push_str(&format!("\x1b[{};1H", r + 1));
        let mut pen = None;
        for (col, cell) in cells.iter().enumerate().filter(|(_, c)| !c.is_spacer()) {
            let look = (cell.fg, cell.bg, cell.attrs);
            if pen != Some(look) {
                feed.push_str(&sgr(look));
                pen = Some(look);
            }
            feed.push(if cell.ch.is_control() { ' ' } else { cell.ch });
            feed.push_str(line.marks(col));
        }
        feed.push_str("\x1b[0m");
    }
    let cursor = screen.cursor();
    feed.push_str(&format!("\x1b[{};{}H", cursor.row + 1, cursor.col + 1));
    if !modes.cursor_visible {
        feed.push_str("\x1b[?25l");
    }
    let mut view = Screen::new(screen.cols(), screen.rows(), 0);
    view.feed(feed.as_bytes());
    std::borrow::Cow::Owned(view)
}

mod blocked_call;
#[cfg(test)]
mod compat;
#[cfg(test)]
pub(in crate::view::chat) mod recorded;

#[cfg(test)]
mod tests {
    #[test]
    fn a_selected_tab_and_a_question_beside_a_box_keep_their_accents() {
        let mut screen = mdshared_term::Screen::new(60, 10, 0);
        screen.feed("  One  \x1b[7m Re\u{301}sume\u{301} 漢字 \x1b[0m  Two".as_bytes());
        assert_eq!(super::selected(&screen, 0), "Re\u{301}sume\u{301} 漢字");
        let mut screen = mdshared_term::Screen::new(60, 10, 0);
        let rows = [
            "Which one? \u{301}",
            "❯ 1. Cafe\u{301}       ┌──────────┐",
            "  2. Other      │ preview  │",
            "                └──────────┘",
            "",
            "Enter to select · ↑/↓ to navigate · Esc to cancel",
        ];
        screen.feed(rows.join("\r\n").as_bytes());
        let view = super::question_view(&screen);
        assert!(matches!(view, std::borrow::Cow::Owned(_)), "the box is found");
        assert_eq!(view.row_text(1), "❯ 1. Cafe\u{301}");
        assert_eq!(view.line(0), screen.line(0), "an accent on the row's last blank");
    }

    #[test]
    fn the_row_under_marked_calls_is_read_with_the_key_in_either_case() {
        let will = Some("Esc will approve 1 blocked call".to_owned());
        assert_eq!(super::blocked_pending("Esc will approve 1 blocked call"), will);
        assert_eq!(super::blocked_pending("Esc to approve 1 blocked call"), will);
        assert_eq!(super::blocked_pending("esc will approve 1 blocked call"), will);
        assert_eq!(super::blocked_pending("esc to approve 1 blocked call"), will);
        assert_eq!(super::blocked_pending("esc to approve 1 blocked"), None, "the footer's words");
        assert_eq!(super::blocked_pending("Escape"), None);
    }

    #[test]
    fn the_dialogs_footer_is_read_in_each_of_its_three_forms_and_nothing_else_is() {
        let read = |text: &str| super::footer_words(text);
        let footer = |keys: bool, esc: &str| Some((keys, esc.to_owned()));
        for (text, expected) in [
            // The list's own hints.
            ("↑/↓ to navigate · r to retry · Enter to approve · Esc to close", footer(true, "close")),
            ("r to retry · Enter to approve · Esc to approve 4 blocked", footer(true, "approve 4 blocked")),
            ("r to retry · Enter to approve · Esc to tell Claude next prompt", footer(true, "tell Claude next prompt")),
            ("↑/↓ to navigate · Esc to close", footer(false, "close")),
            ("Esc to retry 12 blocked", footer(false, "retry 12 blocked")),
            // The tab row has the keys, or another tab shows.
            ("↓ to navigate · ←/→ to switch · Esc to approve 1 blocked", footer(false, "approve 1 blocked")),
            ("←/→ to switch · / to search · Enter to select · Esc to close", footer(false, "close")),
            ("Enter to approve · Esc to close", footer(false, "close")),
            // In lower case, as Claude Code 2.1.341 writes its hints.
            ("↑/↓ to navigate · r to retry · enter to approve · esc to close", footer(true, "close")),
            ("r to retry · enter to approve · esc to approve 4 blocked", footer(true, "approve 4 blocked")),
            // A moment after one Ctrl+C.
            ("Press Ctrl-C again to close", footer(false, "")),
            ("Press ctrl+x ctrl+c again to close", footer(false, "")),
            // Not a footer of this dialog.
            ("Press Ctrl-C again to exit", None),
            ("Press again to close", None),
            ("r to retry · Enter to approve · Esc to cancel", None),
            ("Esc to approve blocked", None),
            ("Esc to approve 12345 blocked", None),
            ("Esc to approve 1 blocked calls", None),
            ("the footer said · Esc to close", None),
            ("then press Esc to close", None),
            ("a to b · c to d · e to f · g to h · i to j · k to l · m to n · Esc to close", None),
            ("", None),
        ] {
            assert_eq!(read(text), expected, "{text}");
        }
    }

    #[test]
    fn only_the_blocked_lists_approving_words_withhold_a_panels_choices() {
        for (hint, piece) in [
            ("↑ to reach the first lines, then approve", false),
            ("enter to select · ↑ to reach the first lines, then approve · esc to cancel", false),
            ("make the terminal taller to approve.", false),
            ("enter to approve · esc to close", true),
            ("esc to approve 2 blocked", true),
            ("approve 2 blocked", true),
            ("approve · esc to close", false),
        ] {
            assert_eq!(super::blocked_piece(hint), piece, "{hint}");
        }
    }

    use super::*;

    #[test]
    fn a_permission_prompt_gives_its_question_body_and_choices() {
        let mut screen = Screen::new(80, 16, 0);
        let rows = [
            "────────────────────",
            " Bash command",
            "",
            "   rm -rf build",
            "   Remove the build folder",
            "",
            " Do you want to proceed?",
            " ❯ 1. Yes",
            "   2. Yes, and don't ask again for rm commands",
            "   3. No, and tell Claude what to do differently (esc)",
            "",
            " Esc to cancel · Tab to amend",
        ];
        screen.feed(rows.join("\r\n").as_bytes());
        let p = permission(&screen).expect("a permission prompt");
        assert_eq!(p.question, "Do you want to proceed?");
        assert_eq!(p.body, ["Bash command", "rm -rf build", "Remove the build folder"]);
        assert_eq!(p.menu.texts()[1], "Yes, and don't ask again for rm commands");
        assert_eq!((p.tell, p.menu.highlight()), (Some(2), Some(0)));
    }

    /// The selected tab is looked up in the cells by its place in the row's text, where each
    /// accent is a character of its own.
    #[test]
    fn accents_in_a_tab_do_not_move_the_selected_one() {
        let accents = "e\u{301}".repeat(12);
        for row in [
            format!("←  ☒ {accents}  \x1b[7m☐ Server\x1b[0m  ✔ Submit  →"),
            format!("Ask  {accents} ✔   \x1b[7mServer\x1b[0m   Submit"),
        ] {
            let mut screen = super::Screen::new(80, 2, 0);
            screen.feed(row.as_bytes());
            let tabs = super::form_tabs(&screen, 0).expect("a form's tabs");
            assert_eq!(tabs.questions, [(accents.clone(), true), ("Server".to_owned(), false)]);
            assert_eq!(tabs.current, Some(1), "{row:?}");
        }
    }
}
