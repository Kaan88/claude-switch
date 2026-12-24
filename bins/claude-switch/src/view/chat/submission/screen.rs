//! Conservative recognition of the live CLI prompt, never of scrollback or an echoed command.
use crate::view::chat::question::screens::input_box;
use mdshared_term::{Attrs, Cell, Screen};

fn border(c: char) -> bool {
    matches!(c, '│' | '┃' | '║' | '┆' | '┊')
}

fn faint(cell: &Cell) -> bool {
    // Do not guess from RGB: the application/terminal theme may legitimately make typed text gray.
    !cell.attrs.contains(Attrs::INVERSE) && cell.attrs.contains(Attrs::DIM)
}

pub(in crate::view::chat) const QUEUED_HINT: &str = "Press up to edit queued messages";
/// While selecting or taking a message back, the queue still owns the input.
const QUEUE_EDITING: [&str; 3] = [
    "Press Enter to edit the selected message, or up again for history",
    "Press Enter to edit the selected message, or up again for an older one",
    "Taking your message back…",
];

pub(in crate::view::chat) fn queue_placeholder(text: &str) -> bool {
    matches!(
        text,
        QUEUED_HINT
            | "Press up to edit queued messages, Enter to send them now"
            | "Press up to select a queued message, then Enter to edit it"
            | "Press up to select a queued message to edit, or Enter to send them now"
    ) || QUEUE_EDITING.contains(&text)
}

/// The whole input after its mark is dim: a placeholder, not an echo. The same
/// words without that styling can be a perfectly ordinary draft. Claude Code 2.1.336 sometimes
/// dims the hint word by word, the spaces between plain (`recorded::QUEUED_EMPTY`).
fn dim_input(screen: &Screen, row: usize) -> Option<String> {
    let line = screen.line(row)?;
    if !prompt_mark(line.cells().first()?.ch) {
        return None;
    }
    // An accent on a blank is something drawn.
    let empty = |col: usize| matches!(line.cell(col).ch, ' ' | '\u{a0}') && line.marks(col).is_empty();
    let start = (1..line.len()).find(|&col| !empty(col))?;
    let end = (1..line.len()).rfind(|&col| !empty(col))?;
    (start..=end).all(|col| faint(&line.cell(col)) || empty(col)).then(|| {
        let mut text = String::new();
        (start..=end).for_each(|col| crate::term::push_char(&mut text, line, col));
        text
    })
}

fn blank(cell: &Cell) -> bool {
    // Claude Code 2.1.332 draws an empty input as the mark and a no-break space.
    cell.is_spacer() || cell.ch == ' ' || cell.ch == '\u{a0}' || faint(cell)
}

/// The mark before Claude Code's input: `❯`, or `>` where Claude Code takes the terminal for one
/// without Unicode (on Windows: no `TERM`, `WT_SESSION` or the like, as in a tab of a program
/// started from the Start menu; Claude Code 2.1.332). A `>` alone proves little, so readers ask
/// for the input box's rule right above its row as well ([`marks_input`]).
pub(in crate::view) fn prompt_mark(c: char) -> bool {
    matches!(c, '❯' | '>')
}

/// Row `row` starts Claude Code's input: its first character is the input mark, and for the
/// plain `>` the row right above is the input box's rule. A `❯` before a numbered text is a
/// menu's highlighted choice (`❯ 1. Yes`) unless the input box's rule is right above it: a
/// message typed or sent as `1. fix a` is the input all the same.
pub(in crate::view) fn marks_input(screen: &Screen, row: usize) -> bool {
    let text = screen.row_text(row);
    let ruled = || row.checked_sub(1).and_then(|above| screen.line(above)).is_some_and(|line| rule(line.cells()));
    match text.trim_start().chars().next() {
        Some('❯') => !numbered_choice(text.trim_start().trim_start_matches('❯')) || ruled(),
        Some('>') => ruled(),
        _ => false,
    }
}

/// `1. Yes`: a menu's numbered choice after its highlight mark.
fn numbered_choice(text: &str) -> bool {
    let text = text.trim_start();
    let digits = text.chars().take_while(char::is_ascii_digit).count();
    digits > 0 && text[digits..].starts_with(". ")
}

/// A digest of what the CLI draws from the top through its input box's bottom rule (the whole
/// screen when no input box is found). What it draws under that rule (the hints, the list of
/// background agents with their running timers and token counts) is left out: redrawn every
/// second, it would keep the screen from ever going quiet while the CLI is at rest (2.1.332).
pub(in crate::view) fn activity_digest(screen: &Screen) -> u64 {
    use std::hash::{Hash, Hasher};
    // The lowest input mark, right under the box's top rule: an earlier prompt in the history
    // has no rule over it, and a menu (which has no input box) must count whole.
    let end = input_box(screen).map_or(screen.rows(), |(_, bottom)| bottom + 1);
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for row in 0..end {
        screen.row_text(row).hash(&mut hasher);
    }
    hasher.finish()
}

fn footer(line: &str) -> bool {
    crate::view::chat::question::screens::menu_footer(line)
}

pub(in crate::view) fn menu(screen: &Screen) -> bool {
    if crate::view::chat::question::screens::blocked_dialog(screen) || crate::view::chat::run_anyway_waits(screen) {
        return true;
    }
    let cursor = screen.cursor().row;
    if input_box(screen).and_then(|(top, _)| dim_input(screen, top + 1)).is_some_and(|hint| {
        let prefix = hint.trim_end_matches('…');
        let clipped = prefix != hint || hint.chars().count() + 2 >= screen.cols();
        QUEUE_EDITING.contains(&hint.as_str())
            || clipped && !prefix.is_empty() && QUEUE_EDITING.iter().any(|s| s.starts_with(prefix))
    }) {
        return true;
    }
    // Local menu footers are below or adjacent to the input; don't classify old transcript output.
    // With a menu open the CLI may park the cursor below it or in its corner, so a footer as the
    // last row with anything on it counts too.
    // A status line under the idle input box is not a menu, whatever it says.
    let last = (0..screen.rows()).rposition(|row| !screen.row_text(row).trim().is_empty());
    let menu_footer = |row: usize| {
        footer(&screen.row_text(row)) && !crate::view::chat::question::screens::input_box_above(screen, row)
    };
    (cursor.saturating_sub(1)..(cursor + 9).min(screen.rows())).any(menu_footer)
        || last.is_some_and(menu_footer)
        || crate::view::chat::question::screens::live_footer(screen).is_some()
}

/// A row that is only a horizontal rule, as the CLI draws above and below its input, or the
/// rule above it with the session's name ([`named_rule`]).
fn rule(cells: &[Cell]) -> bool {
    let text: String = cells.iter().filter(|c| !c.is_spacer()).map(|c| c.ch).collect();
    claude_cli_compat::rule(&text)
}

/// The rule over the input of a named session: Claude Code writes the name into it near its
/// right end, `──────── Fix the flaky tile cache test ─` (2.1.332; a session is named by
/// `/rename` or `--name`, as this app names its sessions). A run of rule characters, the name
/// between spaces, and the rule again.
pub(in crate::view) fn named_rule(text: &str) -> bool {
    claude_cli_compat::named_rule(text)
}

fn frame(cells: &[Cell], left: usize, right: usize, top: bool) -> bool {
    let pair = (cells.get(left).map(|c| c.ch), cells.get(right).map(|c| c.ch));
    let edge = match (pair, top) {
        ((Some('╭'), Some('╮')) | (Some('┌'), Some('┐')), true)
        | ((Some('╰'), Some('╯')) | (Some('└'), Some('┘')), false) => '─',
        ((Some('┏'), Some('┓')), true) | ((Some('┗'), Some('┛')), false) => '━',
        ((Some('╔'), Some('╗')), true) | ((Some('╚'), Some('╝')), false) => '═',
        _ => return false,
    };
    cells[left + 1..right].iter().all(|c| c.ch == edge)
}

pub(in crate::view::chat) fn prompt(screen: &Screen) -> Option<String> {
    if screen.modes().alt_screen || crate::attention::screen_permission_prompt(screen) || menu(screen) {
        return None;
    }
    let cursor = screen.cursor();
    // Only a whole one-row input. The cursor may be parked on its empty first row with
    // someone else's text below, or on a highlighted choice outside a leftover box.
    if input_box(screen).is_some_and(|(top, bottom)| cursor.row != top + 1 || bottom != cursor.row + 1) {
        return None;
    }
    let line = screen.line(cursor.row)?;
    // A row wrapping onto the prompt row is earlier text, except the input box's top rule: mid-turn
    // the CLI sometimes redraws that full-width rule so that it is marked as wrapping.
    let above = cursor.row.checked_sub(1).and_then(|row| screen.line(row));
    // The prompt row's own wrap mark is a leftover when the row under it is the input box's rule
    // or empty: the CLI redrew the row where a full-width one had been (seen after a declined
    // permission prompt, Claude Code 2.1.332). Input that really wraps goes on in the next row.
    let wraps_on = line.wrapped()
        && screen.line(cursor.row + 1).is_some_and(|next| {
            let cells = next.cells();
            !rule(cells) && cells.iter().any(|c| c.ch != ' ' && !c.is_spacer())
        });
    if wraps_on || above.is_some_and(|above| above.wrapped() && !rule(above.cells())) {
        return None;
    }
    let cells = line.cells();
    let first = cells.iter().position(|c| c.ch != ' ')?;
    let (begin, end) = if border(cells[first].ch) {
        let right = cells.iter().rposition(|c| c.ch != ' ')?;
        if right <= first + 1
            || !border(cells[right].ch)
            || !screen.line(cursor.row.checked_sub(1)?).is_some_and(|line| frame(line.cells(), first, right, true))
        {
            return None;
        }
        let mut closed = false;
        for row in cursor.row + 1..screen.rows() {
            let next = screen.line(row)?.cells();
            if frame(next, first, right, false) {
                closed = true;
                break;
            }
            if !next.get(first).is_some_and(|c| border(c.ch))
                || !next.get(right).is_some_and(|c| border(c.ch))
                || !next.get(first + 1..right)?.iter().all(blank)
            {
                return None;
            }
        }
        if !closed {
            return None;
        }
        (first + 1, right)
    } else {
        (first, cells.len())
    };
    let glyph = begin + cells[begin..end].iter().position(|c| c.ch != ' ')?;
    if !prompt_mark(cells[glyph].ch) || faint(&cells[glyph]) || cursor.col <= glyph || cursor.col >= end {
        return None;
    }
    // The plain `>` is the input's mark only in the input box: right under its rule, with the
    // rule that closes the box somewhere below.
    if cells[glyph].ch == '>'
        && !(above.is_some_and(|above| rule(above.cells()))
            && (cursor.row + 1..screen.rows()).any(|row| screen.line(row).is_some_and(|line| rule(line.cells()))))
    {
        return None;
    }
    let content = &cells[glyph + 1..end];
    if content.first().is_some_and(|c| !blank(c)) {
        return None;
    }
    // Faint placeholders, including the queue hint, are not part of a single-row echo.
    // A no-break space counts as blank above (the empty input is drawn with one) but is kept in the
    // text, so a draft containing one still reads back exactly; `trim` drops it at the ends.
    // What joined a character (an accent, a skin tone) is kept too, as the user typed it.
    let mut text = String::new();
    for (col, c) in content.iter().enumerate().filter(|(_, c)| !c.is_spacer()) {
        if faint(c) {
            text.push(' ');
        } else {
            crate::term::push_char(&mut text, line, glyph + 1 + col);
        }
    }
    Some(text.trim().to_owned())
}

pub(in crate::view) fn clean_prompt(screen: &Screen) -> bool {
    prompt(screen).as_deref() == Some("")
}

/// The input holds exactly `command` (short, ASCII) on one row with the cursor just past it.
/// Used for guarded handover slash commands (`/clear`, `/compact`) and sleeping's `/exit`
/// before its Enter (review V3-N1).
pub(in crate::view::chat) fn exact_command(screen: &Screen, command: &str) -> bool {
    let cursor = screen.cursor();
    if prompt(screen).as_deref() != Some(command) {
        return false;
    }
    let Some(line) = screen.line(cursor.row) else { return false };
    let cells = line.cells();
    let Some(mark) = cells.iter().position(|c| prompt_mark(c.ch)) else { return false };
    if cursor.col != mark + 2 + command.len() || !cells[mark + 2..cursor.col].iter().map(|c| c.ch).eq(command.chars()) {
        return false;
    }
    // The user may have moved the cursor up inside a multiline draft.
    super::super::question::screens::input_box(screen).is_none_or(|(top, bottom)| {
        cursor.row == top + 1 && (cursor.row + 1..bottom).all(|row| screen.row_text(row).trim().is_empty())
    })
}

/// The CLI shows a turn running: its interrupt hint in the rows under the input (Claude Code
/// 2.1.332 puts it in the hint row there, and drops it while the input holds text), or its
/// working line (spinner, word, "…", timer) in the rows right above the input box. Above the
/// input only that line counts, never the words: an answer that mentions "esc to interrupt" is
/// not a running turn.
pub(in crate::view::chat) fn working(screen: &Screen) -> bool {
    let row = screen.cursor().row;
    let (above, below) = input_box(screen).unwrap_or((row, row));
    let hint = |i: usize| {
        let row = screen.row_text(i).to_ascii_lowercase();
        row.contains("esc to interrupt") || row.contains("ctrl+c to interrupt")
    };
    (below + 1..(below + 6).min(screen.rows())).any(hint)
        || (above.saturating_sub(5)..above).any(|i| crate::view::working::working_row(&screen.row_text(i)))
}

/// Claude Code shows messages waiting in its queue and names Ctrl+X Ctrl+S as the key that sends
/// them now: the row under them reads "⎿  Queued · ctrl+x ctrl+s to send now" (2.1.332, also
/// without Unicode), a few rows above the input, over the working line.
pub(in crate::view::chat) fn send_now_offered(screen: &Screen) -> bool {
    let row = screen.cursor().row;
    (row.saturating_sub(10)..row).any(|i| {
        let text = screen.row_text(i);
        let text = text.trim().trim_start_matches(['⎿', ' ']);
        text.trim_end() == "Queued · ctrl+x ctrl+s to send now"
    })
}

/// Local `/compact` error shown directly above Claude Code's resting input box.
/// Requires the newest `❯` prompt echo above the input box to be an exact `❯ /compact` (never a
/// quoted `> /compact`, a `/compact ...` prefix, or an earlier failed `/compact` above a newer
/// prompt/retry) and scans only the rows between that echo and the input box.
pub(in crate::view::chat) fn compact_error(screen: &Screen) -> Option<&'static str> {
    let (top, _) = input_box(screen)?;
    let start = top.saturating_sub(8);
    let newest_prompt = (start..top).rev().find(|&row| screen.row_text(row).trim_start().starts_with('❯'))?;
    if screen.row_text(newest_prompt).trim() != "❯ /compact" {
        return None;
    }
    for row in newest_prompt + 1..top {
        let lower = screen.row_text(row).trim().to_ascii_lowercase();
        if lower.contains("conversation too long") {
            return Some("Claude Code reported that the conversation is too long to compact");
        }
        if lower.contains("error during compaction") || lower.contains("failed to compact") {
            return Some("Claude Code reported an error during compaction");
        }
    }
    None
}

/// The CLI's input box is on the screen with the cursor in it (empty or not) and no working line
/// shows: no permission prompt, menu or alternate screen has its place, and no turn is seen
/// running. The box itself has to show (its rule, the mark under it, the rule that closes it):
/// the cursor readers alone also take an earlier prompt echoed in the conversation for the
/// input, as above a permission prompt too tall for the terminal to show its footer.
pub(in crate::view::chat) fn at_input(screen: &Screen) -> bool {
    !working(screen)
        && input_box(screen).is_some_and(|(top, bottom)| top < screen.cursor().row && screen.cursor().row < bottom)
        && (prompt(screen).is_some() || shows_some_input(screen))
}

/// A composer's key must land in the editor, including on a freshly drawn echo.
/// A legacy framed input has no horizontal rules alone; `prompt` verifies its four edges.
pub(in crate::view::chat) fn editor_cursor(screen: &Screen, shell: bool) -> bool {
    let row = screen.cursor().row;
    let bounds =
        if shell { crate::view::chat::question::screens::marked_box(screen, |c| c == '!') } else { input_box(screen) };
    bounds.is_some_and(|(top, bottom)| top < row && row < bottom)
        || !shell && screen.row_text(row).trim_start().starts_with(border) && prompt(screen).is_some()
}

/// The row Claude Code draws under a call that was cut off, a few rows above the input:
/// "⎿  Interrupted · What should Claude do instead?" (2.1.332 draws a no-break space before the
/// word, which kept this from ever matching).
pub(super) fn interrupted(screen: &Screen) -> bool {
    let row = screen.cursor().row;
    (row.saturating_sub(5)..row).any(|i| {
        screen.row_text(i).trim_start_matches([' ', '\u{a0}', '⎿', '✻', '✽', '·']).starts_with("Interrupted ·")
    })
}

pub(in crate::view::chat) fn idle_slash_prompt(screen: &Screen, quiet: bool) -> bool {
    quiet && clean_prompt(screen) && !working(screen)
}

/// The leading image marker and what follows. Markers may touch one another or the text;
/// a wrapped terminal row can put the number after a line break.
fn image_prefix(text: &str) -> Option<(u32, &str)> {
    let after = text.trim_start().strip_prefix("[Image")?;
    if !after.starts_with(char::is_whitespace) {
        return None;
    }
    let (number, rest) = after.trim_start().strip_prefix('#')?.split_once(']')?;
    let id = number.parse::<u32>().ok()?;
    (id > 0 && number.len() <= 9 && number.bytes().all(|b| b.is_ascii_digit())).then_some((id, rest))
}

fn after_markers<'a>(mut shown: &'a str, ids: &[u32]) -> Option<&'a str> {
    for &expected in ids {
        let (id, rest) = image_prefix(shown)?;
        if id != expected {
            return None;
        }
        shown = rest;
    }
    Some(shown.trim())
}

/// One newly displayed marker, appended to exactly the markers confirmed on previous keys.
pub(super) fn new_image_marker(screen: &Screen, previous: &[u32]) -> Option<u32> {
    let shown = input_rows(screen)?.join("\n");
    let (id, rest) = image_prefix(after_markers(&shown, previous)?)?;
    (rest.trim().is_empty() && !previous.contains(&id)).then_some(id)
}

pub(super) fn shows_image_markers(screen: &Screen, expected: &[u32]) -> bool {
    input_rows(screen).is_some_and(|rows| after_markers(&rows.join("\n"), expected) == Some(""))
}

/// How many rows a multi-line input may take on the screen.
const INPUT_ROWS: usize = 40;
/// How Claude Code shows a long paste on its input line (to confirm in a live session).
const PASTE_MARKER: &str = "[Pasted text #";

/// A collapsed single-line paste, alone on the live input. This confirms a new paste only
/// when the caller owned the empty input before it and no other input intervened.
pub(super) fn single_line_paste(screen: &Screen) -> Option<String> {
    let rows = input_rows(screen)?;
    let [row] = rows.as_slice() else { return None };
    let text = row.trim();
    let number = text.strip_prefix(PASTE_MARKER)?.strip_suffix(']')?;
    (!number.is_empty() && number.len() <= 9 && number.bytes().all(|b| b.is_ascii_digit())).then(|| text.to_owned())
}

/// The live input from its `❯` row down to the cursor row, without box edges.
fn input_rows(screen: &Screen) -> Option<Vec<String>> {
    if screen.modes().alt_screen || crate::attention::screen_permission_prompt(screen) || menu(screen) {
        return None;
    }
    let cursor = screen.cursor().row;
    let bounds = input_box(screen);
    let rows: Vec<String> = (cursor.saturating_sub(INPUT_ROWS)..=cursor)
        .map(|row| {
            let text = screen.row_text(row);
            if bounds.is_some() {
                text.trim().to_owned()
            } else {
                text.trim().trim_start_matches(border).trim_end_matches(border).trim_end().to_owned()
            }
        })
        .collect();
    let first = cursor.saturating_sub(INPUT_ROWS);
    let start = if let Some((top, bottom)) = bounds {
        // All the rows up to the bottom belong to this input, even a continuation
        // that begins with another ❯. Never confirm a prefix above the cursor alone.
        if cursor + 1 != bottom {
            return None;
        }
        (top + 1).checked_sub(first)?
    } else {
        (0..rows.len()).rposition(|i| marks_input(screen, first + i))?
    };
    // A rule between the `❯` row and the cursor is the input box's edge: the cursor is elsewhere.
    if bounds.is_none()
        && rows[start..].iter().any(|row| !row.is_empty() && row.chars().all(|c| matches!(c, '─' | '━' | '═')))
    {
        return None;
    }
    let mut rows = rows[start..].to_vec();
    rows[0] = rows[0].trim_start().strip_prefix(prompt_mark).unwrap_or(&rows[0]).to_owned();
    if dim_input(screen, first + start).is_some() {
        // The placeholder does not have continuation rows. Do not confirm a wrapped echo
        // if the cursor moved below it while the screen was being redrawn.
        if rows.len() > 1 {
            return None;
        }
        rows[0].clear();
    }
    Some(rows)
}

/// Claude Code draws a blank of its own behind `c`: the symbols of one cell that can take a skin tone
/// and are no emoji without `U+FE0F`. All 207 emoji that are text by default were typed into 2.1.355:
/// only these nine got one, no `✓`, `❤` or `⚠`.
pub(in crate::view::chat) fn gets_a_blank(c: char) -> bool {
    matches!(
        c,
        '\u{261d}'
            | '\u{26f9}'
            | '\u{270c}'
            | '\u{270d}'
            | '\u{1f3cb}'
            | '\u{1f3cc}'
            | '\u{1f574}'
            | '\u{1f575}'
            | '\u{1f590}'
    )
}

/// A message as compared with what Claude Code shows of it. Claude Code composes accents (`e` and
/// `U+0301` become `é`), and of an emoji with anything after it draws only the first part: `👍🏽 x`
/// shows as `👍 x`, a family as its first member, a keycap as its digit, a flag as its first half.
/// Behind a symbol that [`gets_a_blank`] it draws one more blank. What it sends is whole (2.1.355).
/// So accents are composed here, and what only joins the character before it is left out: marks
/// without a cell, a skin tone, the emoji after a zero-width joiner, the halves of flags after the
/// first (the halves of two cut flags look like one flag); and blanks after such a symbol. For what
/// the user sends, a message or a slash command with its words: it says that the text is there, not
/// which of two that look alike (`submission::put_back`). A rename and the handover's own commands
/// must read back exactly ([`rename_echo`], [`exact_command`]).
fn as_drawn(text: &str) -> std::borrow::Cow<'_, str> {
    use unicode_normalization::UnicodeNormalization;
    if text.is_ascii() {
        return text.into();
    }
    let mut out = String::with_capacity(text.len());
    let flag = |c: char| matches!(c, '\u{1f1e6}'..='\u{1f1ff}');
    let mut joiner = false;
    for c in text.nfc() {
        let joins = std::mem::replace(&mut joiner, c == '\u{200d}');
        let last = out.chars().next_back();
        let after_symbol = last.is_some_and(|last| !last.is_ascii());
        let part = mdshared_term::char_width(c) == 0
            || flag(c) && last.is_some_and(flag)
            || c == ' ' && last.is_some_and(gets_a_blank)
            || after_symbol && matches!(c, '\u{1f3fb}'..='\u{1f3ff}')
            || after_symbol && joins && !c.is_ascii() && !c.is_alphanumeric();
        if !part {
            out.push(c);
        }
    }
    out.into()
}

/// The input shows `expected`, a message of a single line, on one row or wrapped over several.
pub(in crate::view::chat) fn shows_line(screen: &Screen, expected: &str) -> bool {
    draws_something(expected)
        && (prompt(screen).is_some_and(|shown| as_drawn(&shown) == as_drawn(expected))
            || shows_wrapped(screen, expected))
}

/// The input shows `expected`, a single line too long for one row: its rows from the mark to the
/// cursor read it, wrapping aside.
pub(in crate::view::chat) fn shows_wrapped(screen: &Screen, expected: &str) -> bool {
    let Some(rows) = input_rows(screen) else { return false };
    rows.len() > 1 && !expected.trim().is_empty() && rows_match(&as_drawn(&rows.join("\n")), &as_drawn(expected))
}

/// The input read as Claude Code lays out a single line of text: one row as `prompt` reads it,
/// or the rows of a line too long for one. Claude Code wraps such a line itself, not the terminal
/// (2.1.332, `PLAIN_LONG`), and the terminal's wrap marks say nothing there (the first row has
/// none): it breaks at a space and drops it, and starts each later row with a two-space indent.
/// Each row is returned without its mark or indent, in order. Only a row that is that layout's
/// own reads: the first with the mark and one space, the others with exactly the indent, each
/// row's text starting at once, and each break where Claude Code would break, the next row's
/// first word not fitting after it (so a draft of several lines, `/rename Foo⏎bar`, does not
/// read as `/rename Foo bar`). A full last row can leave the cursor on an empty indented row of
/// its own: that row reads as empty. `None` when the input is not drawn so.
pub(in crate::view::chat) fn line_rows(screen: &Screen) -> Option<Vec<String>> {
    if let Some(text) = prompt(screen) {
        return Some(vec![text]);
    }
    let rows = input_rows(screen).filter(|rows| rows.len() > 1)?;
    let end = screen.cursor().row;
    let start = end + 1 - rows.len();
    // The input ends at the cursor: the box's closing rule is right under it.
    if !screen.line(end + 1).is_some_and(|line| rule(line.cells())) {
        return None;
    }
    let cols = screen.cols();
    let (mut parts, mut widths, mut firsts) = (Vec::new(), Vec::new(), Vec::new());
    for row in start..=end {
        let line = screen.line(row)?;
        let cells = line.cells();
        let text = line.text();
        let text = text.trim_end();
        if row == end && text.trim().is_empty() {
            parts.push(String::new());
            widths.push(0);
            firsts.push(0);
            continue;
        }
        let part = if row == start {
            text.strip_prefix(prompt_mark).and_then(|input| input.strip_prefix([' ', '\u{a0}']))
        } else {
            text.strip_prefix("  ")
        }?;
        if part.is_empty() || part.starts_with(char::is_whitespace) {
            return None;
        }
        // Columns the row takes, and those of its first word (a wide character takes two).
        let width = cells.iter().rposition(|cell| cell.is_spacer() || !matches!(cell.ch, ' ' | '\u{a0}'));
        widths.push(width.map_or(0, |at| at + 1));
        firsts.push(mdshared_term::str_width(part.split(' ').next().unwrap_or_default()));
        parts.push(part.to_owned());
    }
    // A break leaves no room on its row for a space and the next row's first word: the row would
    // have grown past the narrowest width a row is known to take ([`INPUT_ROW_SLACK`]).
    let row = cols.saturating_sub(INPUT_ROW_SLACK);
    let breaks = (0..parts.len() - 1).all(|i| widths[i] + 1 + firsts[i + 1] > row);
    breaks.then_some(parts)
}

/// The rows' text as one line: the dropped space at each break put back.
fn joined(parts: &[String]) -> String {
    let parts = parts.strip_suffix(&[String::new()]).unwrap_or(parts);
    parts.join(" ")
}

/// A managed rename may be submitted or cleared without the user's intervention, so its echo
/// must read back exactly ([`line_rows`]): never a whitespace-normalized match (which could
/// confuse, for example, `My Project` and `MyProject`). A line with a run of spaces, or a space
/// at either end, is ambiguous across rows and never matches there ([`rename_rows_readable`]).
pub(in crate::view::chat) fn rename_echo(screen: &Screen, expected: &str) -> bool {
    rename_layout(screen, expected).is_some()
}

/// The rows the rename's exact line takes on the input ([`rename_echo`]), the empty row a full
/// last row can leave for the cursor left out.
pub(super) fn rename_layout(screen: &Screen, expected: &str) -> Option<Vec<String>> {
    let mut parts = line_rows(screen)?;
    if parts.len() > 1 && !rename_rows_readable(expected) || joined(&parts) != expected {
        return None;
    }
    if parts.len() > 1 && parts.last().is_some_and(String::is_empty) {
        parts.pop();
    }
    Some(parts)
}

/// The input shows the first rows of the rename's line exactly as they were last read (`rows`),
/// and no more: what is left when Ctrl+U clears only the row the cursor is on. Still Switch's own
/// text, never anyone else's, so it may be taken back too.
pub(super) fn rename_prefix(screen: &Screen, rows: &[String]) -> bool {
    let Some(mut parts) = line_rows(screen) else { return false };
    if parts.last().is_some_and(String::is_empty) {
        parts.pop();
    }
    !parts.is_empty() && parts.len() < rows.len() && parts[..] == rows[..parts.len()]
}

/// The input shows `line` or its start up to a space between words, as Claude Code lays it out:
/// what may be left of a rename's line after part of it was taken back.
pub(in crate::view::chat) fn shows_rename_start(screen: &Screen, line: &str) -> bool {
    let Some(parts) = line_rows(screen) else { return false };
    let shown = joined(&parts);
    !shown.is_empty() && (shown == line || line.strip_prefix(shown.as_str()).is_some_and(|rest| rest.starts_with(' ')))
}

/// `line` reads back unambiguously from Claude Code's own wrapping: single plain spaces between
/// words, none at either end, and no other whitespace (where the CLI may break or not).
pub(in crate::view::chat) fn rename_rows_readable(line: &str) -> bool {
    !line.starts_with(' ')
        && !line.ends_with(' ')
        && !line.contains("  ")
        && !line.chars().any(|c| c != ' ' && c.is_whitespace())
}

/// How many of the terminal's columns an input row is known to leave unused at most. Claude
/// Code 2.1.332 at 100 columns (`PLAIN_LONG`) drew a row 95 columns wide (the indent and 93 of
/// text) and broke one that would have taken 101: a row holds at least `cols - 5` columns, and
/// where between that and `cols` the break goes is not recorded. Readers take the narrow end, so
/// that Switch refuses a name rather than types one it may not read back.
pub(in crate::view::chat) const INPUT_ROW_SLACK: usize = 5;

/// The text a row of Claude Code's input surely holds: a row's known width ([`INPUT_ROW_SLACK`])
/// less the mark and its space, or the later rows' two-space indent; `cols - 7`.
pub(in crate::view::chat) fn input_text_width(cols: usize) -> usize {
    cols.saturating_sub(INPUT_ROW_SLACK + 2)
}

/// The cursor is in the CLI's input, whatever it holds.
pub(in crate::view::chat) fn shows_some_input(screen: &Screen) -> bool {
    input_rows(screen).is_some()
}

/// `[Pasted text #n]` or `[Pasted text #n +m lines]`, as the whole input (allowing a line wrap
/// anywhere inside the marker).
fn paste_marker(text: &str) -> bool {
    consume_paste_marker(text.trim()) == Some("")
}

/// Matches a literal marker fragment at the start of `s`, allowing a `\n` wrap at any character
/// boundary and allowing a space in `lit` to appear as a space or as a `\n` wrap.
fn consume_marker_lit<'a>(mut s: &'a str, lit: &str) -> Option<&'a str> {
    for b in lit.bytes() {
        if b == b' ' {
            if let Some(rest) = s.strip_prefix(' ') {
                s = rest.trim_start_matches('\n');
            } else {
                let rest = s.strip_prefix('\n')?;
                s = rest.trim_start_matches([' ', '\n']);
            }
        } else {
            s = s.trim_start_matches('\n');
            if s.as_bytes().first() != Some(&b) {
                return None;
            }
            s = &s[1..];
        }
    }
    Some(s)
}

/// Matches 1 to 9 ASCII digits at the start of `s`, allowing a `\n` wrap before or between digits.
fn consume_marker_digits(mut s: &str) -> Option<&str> {
    s = s.trim_start_matches('\n');
    let mut count = 0;
    while count < 9 {
        let next = s.trim_start_matches('\n');
        if next.as_bytes().first().is_some_and(u8::is_ascii_digit) {
            s = &next[1..];
            count += 1;
        } else {
            break;
        }
    }
    (count > 0).then_some(s)
}

/// Consumes one Claude Code paste marker (`[Pasted text #n]` or `[Pasted text #n +m lines]`) at
/// the start of `s`, returning the unread tail. A line wrap (`\n`) may fall at any point inside
/// the marker (including inside `[Pasted text #` or mid-word).
fn consume_paste_marker(s: &str) -> Option<&str> {
    let s = s.strip_prefix('[')?;
    let s = consume_marker_lit(s, "Pasted text #")?;
    let s = consume_marker_digits(s)?;
    if let Some(rest) = s.trim_start_matches('\n').strip_prefix(']') {
        return Some(rest);
    }
    let s = consume_marker_lit(s, " +")?;
    let s = consume_marker_digits(s)?;
    let s = consume_marker_lit(s, " line")?;
    let s = s.trim_start_matches('\n').strip_prefix('s').unwrap_or(s);
    s.trim_start_matches('\n').strip_prefix(']')
}

/// The input shows `expected`, a text of several lines: as typed (wrapping and indents aside) or
/// as the CLI's paste marker.
pub(in crate::view::chat) fn shows_lines(screen: &Screen, expected: &str) -> bool {
    if expected.trim().is_empty() {
        return false;
    }
    let Some(rows) = input_rows(screen) else { return false };
    shows_text(&rows.join("\n"), expected, true)
}

/// The known attachments must all be there, in order, before comparing the actual caption.
/// In particular a caption that begins with the literal text `[Image #n]` is not an attachment.
pub(super) fn shows_picture_input(screen: &Screen, ids: &[u32], caption: &str, allow_paste_marker: bool) -> bool {
    let Some(rows) = input_rows(screen) else { return false };
    after_markers(&rows.join("\n"), ids).is_some_and(|text| shows_text(text, caption, allow_paste_marker))
}

fn shows_text(shown: &str, expected: &str, allow_paste_marker: bool) -> bool {
    // Compare the visible rendering separately from the bytes written to the terminal.
    let rendered;
    let expected = if expected.contains('\r') {
        rendered = expected.replace("\r\n", "\n").replace('\r', "\n");
        rendered.as_str()
    } else {
        expected
    };
    // The tab goes first: a blank behind a symbol of one cell is left out on both sides.
    let shown = as_drawn(shown);
    let shows = |text: &str| draws_something(text) && shows_rendered_text(&shown, text, allow_paste_marker);
    shows(expected) || expected.contains('\t') && shows(&expected.replace('\t', " "))
}

/// Not a text of invisible characters alone: that one would read as an empty input.
fn draws_something(text: &str) -> bool {
    text.trim().is_empty() || !as_drawn(text).trim().is_empty()
}

/// `shown` is [`as_drawn`] already; `expected` is the text as it was typed.
fn shows_rendered_text(shown: &str, expected: &str, allow_paste_marker: bool) -> bool {
    if expected.contains(PASTES_APART) {
        return shows_parts(shown, expected, allow_paste_marker);
    }
    allow_paste_marker && !expected.trim().is_empty() && paste_marker(shown.trim())
        || rows_match(shown, &as_drawn(expected))
}

/// Before and after each long paste of a draft with cards (`submission::message_bytes`): the
/// message goes as what was typed and each paste in bracketed pastes of their own, and the text
/// the echo waits for keeps the parts apart by this. Every second part is a paste.
pub(in crate::view::chat) const PASTES_APART: &str = "\x1b[201~\x1b[200~";

/// The input shows a message sent in parts, one after the other: what was typed as typed, and
/// each long paste as Claude Code's own marker, `[Pasted text #n +m lines]` (2.1.346, measured:
/// `typed[Pasted text #1][Pasted text #2 +4 lines]`). Each card's marker is matched separately,
/// allowing a wrap at any point inside it. Only a paste card or a typed part long enough to
/// collapse (`pasted::long`) may match a marker; a paste Claude Code shows verbatim is accepted
/// as well. Claude Code judges the length of what was pasted, not of what it draws of it (2.1.355:
/// 798 letters and a thumb with a skin tone, 802 UTF-16 units, became a marker), so only the
/// text compared with the screen is [`as_drawn`].
fn shows_parts(shown: &str, expected: &str, allow_paste_marker: bool) -> bool {
    let parts: Vec<(std::borrow::Cow<'_, str>, bool)> = expected
        .split(PASTES_APART)
        .enumerate()
        .filter_map(|(i, part)| {
            let is_paste = i % 2 == 1;
            if !is_paste && part.trim().is_empty() {
                return None;
            }
            let may_be_marker = allow_paste_marker && (is_paste || super::super::pasted::long(part));
            Some((as_drawn(part), may_be_marker))
        })
        .collect();
    // Both a marker and verbatim text may match the same segment. Try each reachable
    // (segment, offset) once, without using the stack for the number of segments.
    let mut pending = vec![(0, shown)];
    let mut visited = std::collections::HashSet::new();
    while let Some((index, tail)) = pending.pop() {
        let Some((part, may_be_marker)) = parts.get(index) else {
            if tail.trim().is_empty() {
                return true;
            }
            continue;
        };
        if !visited.insert((index, tail.len())) {
            continue;
        }
        if !part.trim().is_empty()
            && let Some(rest) = consume_text(tail, part)
        {
            pending.push((index + 1, rest));
        }
        if *may_be_marker && let Some(rest) = consume_paste_marker(tail.trim_start()) {
            pending.push((index + 1, rest));
        }
    }
    false
}

/// Matches `expected` (trimmed) at the start of `shown`, returning the unread tail. Characters
/// within a visible row match verbatim (including spaces); a `\n` in `shown` may break at
/// whitespace (dropped by wrapping), at a line break of `expected`, or mid-word in a narrow box.
fn consume_text<'a>(shown: &'a str, expected: &str) -> Option<&'a str> {
    let mut exp = expected.trim();
    let mut s = shown.trim_start();
    while !exp.is_empty() {
        if s.starts_with('\n') {
            s = s.trim_start_matches('\n');
            exp = exp.trim_start();
            continue;
        }
        let ec = exp.chars().next()?;
        if ec == '\n' {
            return None;
        }
        let sc = s.chars().next()?;
        if sc != ec {
            return None;
        }
        exp = &exp[ec.len_utf8()..];
        s = &s[sc.len_utf8()..];
    }
    Some(s)
}

/// The input as Claude Code shows a message sent in parts, one marker a row: what the demo
/// echoes.
pub(in crate::view::chat) fn as_shown(expected: &str) -> String {
    if !expected.contains(PASTES_APART) {
        return expected.to_owned();
    }
    let mut out = String::new();
    let mut n = 0;
    for (i, part) in expected.split(PASTES_APART).enumerate() {
        if i % 2 == 0 {
            out.push_str(part);
            continue;
        }
        n += 1;
        let breaks = crate::view::pasted::line_breaks(part);
        out.push('\n');
        out.push_str(&if breaks > 0 {
            format!("{PASTE_MARKER}{n} +{breaks} lines]")
        } else {
            format!("{PASTE_MARKER}{n}]")
        });
    }
    out
}

/// The CLI may drop a space when it wraps and adds an indent to the next row. Neither
/// changes the characters *within* a visible row (including spaces between words).
fn rows_match(shown: &str, expected: &str) -> bool {
    let mut rest = expected.trim();
    for row in shown.lines() {
        let Some(tail) = rest.strip_prefix(row.trim()) else { return false };
        rest = tail.trim_start();
    }
    rest.is_empty()
}

/// Claude Code's input box holding `text` as it draws a line too long for one row (2.1.332,
/// `PLAIN_LONG`): broken at a space that is dropped, later rows indented by two spaces, the
/// cursor after the last character, each row at most the narrowest known row width
/// ([`INPUT_ROW_SLACK`]). Bytes for a terminal `cols` wide.
#[cfg(test)]
pub(in crate::view::chat) fn claude_wrapped_input(cols: usize, text: &str) -> Vec<u8> {
    use mdshared_term::str_width;
    let mut words: Vec<String> = vec![String::new()];
    for word in text.split(' ') {
        let row = words.last_mut().unwrap();
        if row.is_empty() {
            row.push_str(word);
        } else if 2 + str_width(row) + 1 + str_width(word) > cols - INPUT_ROW_SLACK {
            words.push(word.to_owned());
        } else {
            row.push(' ');
            row.push_str(word);
        }
    }
    let rows: Vec<String> =
        words.iter().enumerate().map(|(i, row)| format!("{}{row}", if i == 0 { "❯\u{a0}" } else { "  " })).collect();
    let rule = "─".repeat(cols);
    let mut out = format!("\x1b[?2004h\x1b[H\x1b[2J{rule}\r\n");
    for row in &rows {
        out.push_str(row);
        out.push_str("\r\n");
    }
    out.push_str(&rule);
    let last = str_width(rows.last().unwrap());
    out.push_str(&format!("\x1b[{};{}H", rows.len() + 1, last + 1));
    out.into_bytes()
}

#[test]
fn a_whitespace_only_card_requires_its_marker() {
    let spaces = " ".repeat(801);
    let expected = format!("caption{PASTES_APART}{spaces}{PASTES_APART}");
    assert!(!shows_text("caption", &expected, true));
    assert!(!shows_text("caption ", &expected, true));
    assert!(shows_text("caption[Pasted text #1]", &expected, true));
    assert!(!shows_text("caption[Pasted text #1]", &expected, false));
}

#[test]
fn many_segments_match_without_recursive_stack_frames() {
    let expected = format!("x{PASTES_APART}card{PASTES_APART}").repeat(20_000);
    let shown = "x[Pasted text #1]".repeat(20_000);
    assert!(shows_text(&shown, &expected, true));
    assert!(!shows_text(&shown[..shown.len() - 1], &expected, true));
}

/// A dim hint is read with its accents and by its cells; an accent in plain style is typed text.
#[test]
fn a_dim_hint_is_read_whole() {
    let row = |text: &str| {
        let mut screen = Screen::new(40, 1, 0);
        screen.feed(format!("❯ {text}").as_bytes());
        dim_input(&screen, 0)
    };
    let joined = crate::term::JOINED;
    assert_eq!(row(&format!("\x1b[2m{joined}\x1b[0m")).as_deref(), Some(joined));
    assert_eq!(row("\x1b[2m漢字 x\x1b[0m").as_deref(), Some("漢字 x"));
    assert_eq!(row("\x1b[2mone\x1b[0m \x1b[2mtwo\x1b[0m").as_deref(), Some("one two"));
    assert_eq!(row("\x1b[2mone\x1b[0m \u{301}\x1b[2mtwo\x1b[0m"), None);
}

/// The stand-in for Claude Code's wrapping counts cells, as Claude Code does.
#[test]
fn the_wrapped_input_of_the_tests_reads_back_with_wide_characters() {
    let joined = crate::term::JOINED;
    for text in ["漢字 ".repeat(30), format!("{joined} ").repeat(9), "word ".repeat(40)] {
        let mut screen = Screen::new(60, 12, 0);
        screen.feed(&claude_wrapped_input(60, text.trim()));
        assert!(line_rows(&screen).is_some_and(|rows| rows.len() > 1), "{}", screen.row_text(1));
        assert!(rename_echo(&screen, text.trim()) && shows_wrapped(&screen, text.trim()));
    }
}
