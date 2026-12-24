//! "Blocked by auto mode: Run anyway?", the prompt Claude Code (2.1.347 and later) puts over its
//! input box when it stopped without a call that auto mode blocked.
//!
//! NOT RECORDED YET. This is built from what Claude Code documents (keybindings reference, "Review
//! denials", changelog 2.1.347 to 2.1.353), not from a screen: Ctrl+X Y chooses `always allow` or
//! `allow for this session`, whichever the prompt offers, Ctrl+X O `allow once`, Ctrl+X D denies.
//! So nothing is assumed about the rest of its look. Chat answers only when
//! - every key the prompt names is one of these with the words documented for it,
//! - its rows hold, whole, the command of a call the transcript says auto mode blocked this turn,
//! - and the card showed exactly these rows for a moment.
//!
//! Anything else is shown as it is, with the terminal as the only way to answer.
use claude_switch_core::transcript::DenialKind;

use super::*;

const TITLE: &str = "Blocked by auto mode: Run anyway?";
/// Rows of the prompt looked at, and the most rows of it the card shows.
const ROWS: usize = 24;
const SHOWN_ROWS: usize = 12;
const NOT_READ: &str = "Chat cannot read this prompt for certain. Answer it in the terminal.";
const GONE: &str = "The prompt changed in the terminal. Look at it again, then choose.";
const NOT_TAKEN: &str = "Claude Code did not close the prompt. Check the terminal.";
const EXPLAIN: &str = "Claude Code lets Claude retry this call.";

/// An answer the prompt offers, in the order the card shows them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Answer {
    Once,
    Session,
    Always,
    Deny,
}

impl Answer {
    const ALL: [Self; 4] = [Self::Once, Self::Session, Self::Always, Self::Deny];

    /// The prompt's own words for it, and its key as the prompt names it.
    fn hint(self) -> (&'static str, &'static str) {
        match self {
            Self::Once => ("allow once", "ctrl+x o"),
            Self::Session => ("allow for this session", "ctrl+x y"),
            Self::Always => ("always allow", "ctrl+x y"),
            Self::Deny => ("deny", "ctrl+x d"),
        }
    }

    fn keys(self) -> &'static [u8] {
        match self {
            Self::Once => b"\x18o",
            Self::Session | Self::Always => b"\x18y",
            Self::Deny => b"\x18d",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Once => "Allow once",
            Self::Session => "Allow this session",
            Self::Always => "Always allow",
            Self::Deny => "Deny",
        }
    }

    /// One hint: the key and its words in either order, "to" and brackets aside.
    fn read(piece: &str) -> Option<Self> {
        let plain: String = piece.to_lowercase().replace(['(', ')', '[', ']', ':'], " ");
        let plain = collapse(&plain);
        Self::ALL.into_iter().find(|answer| {
            let (words, key) = answer.hint();
            plain == format!("{key} {words}")
                || plain == format!("{key} to {words}")
                || plain == format!("{words} {key}")
        })
    }
}

/// The prompt as the screen has it: its rows under the title, and what its keys do (`None` when
/// a key or its words are not the documented ones).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Prompt {
    rows: Vec<String>,
    answers: Option<Vec<Answer>>,
}

fn names_key(row: &str) -> bool {
    let row = row.to_lowercase();
    row.contains("ctrl") || row.contains("alt+") || row.contains("shift+")
}

/// The prompt over the input box. Its last row names a key: the title quoted in the conversation
/// has other text, or nothing of the kind, between itself and the box.
fn read(screen: &Screen) -> Option<Prompt> {
    let (bottom, _) = screens::input_box(screen)?;
    // A shell command can depend on spaces and punctuation. Do not collapse whitespace
    // or strip what looks like a menu marker from it.
    let text = |row: usize| screen.row_text(row).trim().to_owned();
    let (title, beside, exact) = (bottom.saturating_sub(ROWS)..bottom).rev().find_map(|at| {
        let row = text(at);
        // Keep a prompt with a leading symbol visible, but leave that unverified layout
        // to the terminal. A message bullet or quoted title is not a prompt.
        let title = row.trim_start_matches(|ch: char| !ch.is_alphanumeric() && !matches!(ch, '●' | '⏺' | '"' | '`'));
        // What stands beside the title is a row of the prompt like those under it.
        let beside = title.strip_prefix(TITLE).filter(|rest| rest.is_empty() || rest.starts_with(' '))?;
        Some((at, beside.trim().to_owned(), title == row))
    })?;
    let rows: Vec<String> = std::iter::once(beside)
        .chain((title + 1..bottom).map(text))
        .filter(|row| !row.is_empty() && !screens::is_rule(row))
        .collect();
    rows.last().filter(|row| names_key(row))?;
    let first_hint = rows.iter().position(|row| names_key(row))?;
    let mut answers = exact.then(Vec::new);
    for piece in rows[first_hint..].iter().flat_map(|row| row.split('·')) {
        match (Answer::read(piece), &mut answers) {
            (Some(answer), Some(all)) if !all.contains(&answer) => all.push(answer),
            _ => answers = None,
        }
    }
    // Ctrl+X Y means one of the two, and a prompt that allows nothing is not the one described.
    let answers = answers.filter(|all| {
        let both = all.contains(&Answer::Session) && all.contains(&Answer::Always);
        !both && all.iter().any(|answer| *answer != Answer::Deny)
    });
    let answers = answers.map(|mut all| {
        all.sort();
        all
    });
    let end = if answers.is_some() { first_hint } else { rows.len() };
    Some(Prompt { rows: rows[..end].to_vec(), answers })
}

/// Claude Code waits for an answer to this prompt, readable or not: the tab needs the user.
pub(in crate::view::chat) fn waits(screen: &Screen) -> bool {
    read(screen).is_some()
}

/// The prompt as the card shows it. No answers: only the terminal can answer it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Shown {
    pub rows: Vec<String>,
    pub answers: Vec<Answer>,
}

/// Require the full command first. A reason quoting a different blocked command, a clipped
/// command or a change to spacing must not identify a call. Only join rows at a single space.
fn holds(rows: &[String], command: &str) -> bool {
    if command.is_empty() || command.ends_with('…') || command.chars().any(char::is_control) {
        return false;
    }
    let mut rest = command;
    for row in rows {
        let Some(tail) = rest.strip_prefix(row.as_str()) else { return false };
        if tail.is_empty() {
            return true;
        }
        let Some(tail) = tail.strip_prefix(' ') else { return false };
        rest = tail;
    }
    false
}

pub(super) fn shown(model: &Model, screen: &Screen) -> Option<Shown> {
    let prompt = read(screen)?;
    let denials = denials::current(model);
    let mut blocked = denials.iter().filter(|d| d.denial.kind == DenialKind::AutoMode);
    let known = blocked.next().is_some_and(|denied| {
        matches!(model.items.get(&denied.item).map(|item| &item.kind),
            Some(ItemKind::Tool { name, card: Some(ToolCard::Shell { command, .. }), .. })
                if matches!(name.as_str(), "Bash" | "PowerShell") && holds(&prompt.rows, command))
    });
    let readable = known && blocked.next().is_none() && prompt.rows.len() <= SHOWN_ROWS;
    Some(Shown { answers: prompt.answers.filter(|_| readable).unwrap_or_default(), rows: prompt.rows })
}

impl Card {
    pub(in crate::view::chat) fn retry_shown(&self) -> bool {
        self.run_anyway.is_some()
    }
}

/// What the card last painted and since when, and the answer on its way.
#[derive(Clone, Debug, Default)]
pub(super) struct View {
    painted: Option<(Shown, Instant)>,
    step: Option<Instant>,
}

impl View {
    pub(super) fn changed(&mut self) {
        // A returning prompt must earn a fresh viewing delay. A changed one ends a pending
        // answer even if the new prompt will not be drawn before the next poll.
        self.painted = None;
        self.step = None;
    }

    pub(super) fn sending(&self) -> bool {
        self.step.is_some()
    }

    pub(super) fn due(&self) -> Option<Instant> {
        self.step
    }

    /// Stops waiting for the answer on its way; true when there was one.
    pub(super) fn stop(&mut self) -> bool {
        self.step.take().is_some()
    }
}

/// A click on one of the answers: its keys go once, only for the prompt the card has shown.
pub(super) fn press(tab: &mut Tab, now: Instant, answer: Answer) -> bool {
    let sendable = ready(tab);
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    if chat.question.run_view.sending() {
        return false;
    }
    let shown = chat.question.run_anyway.as_ref();
    let seen = chat.question.run_view.painted.as_ref().filter(|(painted, _)| Some(painted) == shown);
    let refused = match (shown, seen) {
        (Some(shown), Some(_)) if !shown.answers.contains(&answer) => Some(NOT_READ),
        (Some(_), Some((_, at))) if now.saturating_duration_since(*at) < prompt::SEEN => Some(prompt::NOT_SEEN),
        (Some(_), Some(_)) if !sendable => Some(BLOCKED),
        (Some(_), Some(_)) => None,
        _ => Some(GONE),
    };
    if let Some(refused) = refused {
        chat.question.error = Some(refused);
        return true;
    }
    let result = write(tab, answer.keys());
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    match result {
        Ok(()) => {
            chat.question.error = None;
            chat.question.run_view.step = Some(now + STEP);
        }
        Err(error) => chat.question_failed(error),
    }
    true
}

/// The original prompt still shows after the deadline. Never send a second answer.
pub(super) fn advance(tab: &mut Tab, now: Instant) -> bool {
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    if chat.question.run_view.due().is_some_and(|due| now >= due) {
        chat.question.run_view.stop();
        chat.question.error = Some(NOT_TAKEN);
        return true;
    }
    false
}

/// The prompt's rows as the card draws them.
fn lines(shown: &Shown, width: f32) -> Vec<cards::WellLine> {
    let rows: Vec<String> = shown.rows.iter().take(SHOWN_ROWS).cloned().collect();
    cards::wrap_well_lines(&rows, width, 0.0)
}

pub(super) fn height(card: &Card, width: f32) -> Option<f32> {
    let shown = card.run_anyway.as_ref()?;
    Some(cards::HEAD + 10.0 + lines(shown, width).len() as f32 * LINE + 6.0 + LINE + 6.0 + cards::FOOT)
}

impl Draw<'_> {
    pub(super) fn run_anyway(&self, p: &mut Painter, chat: &mut Chat, inner: Rect, hits: &mut Vec<(Rect, Target)>) {
        let pal = self.pal;
        let Some(shown) = chat.question.run_anyway.clone() else { return };
        let mut y = inner.y;
        let head = Rect::new(inner.x, y, inner.w, cards::HEAD);
        self.head(p, hits, head, "Blocked by auto mode", ("Run anyway?", ""), "", false);
        y += cards::HEAD + 10.0;
        for line in lines(&shown, inner.w) {
            p.text(Face::Mono, 11.5, inner.x, y + LINE / 2.0, &line.text, pal.text, inner.w);
            y += LINE;
        }
        y += 6.0;
        // Do not offer to approve a command the user could see only in part.
        let whole = chat.question.natural <= chat.question.rect.h;
        let fallback = if shown.answers.is_empty() || !whole { NOT_READ } else { EXPLAIN };
        let status = chat.question.error.or_else(|| chat.question_notice()).unwrap_or(fallback);
        let ink = if chat.question.error.is_some() { pal.warn } else { pal.muted };
        p.text(Face::Ui, 12.0, inner.x, y + LINE / 2.0, status, ink, inner.w);
        y += LINE + 6.0;
        let view = &mut chat.question.run_view;
        if !whole {
            view.painted = None;
        } else if view.painted.as_ref().map(|(painted, _)| painted) != Some(&shown) {
            view.painted = Some((shown.clone(), self.now));
        }
        let left: Vec<(&str, Hit)> = match view.sending() || !whole {
            true => Vec::new(),
            false => shown.answers.iter().map(|answer| (answer.label(), Hit::RunAnyway(*answer))).collect(),
        };
        let foot = Rect::new(inner.x, y, inner.w, cards::FOOT);
        self.foot(p, hits, foot, &left, "", &[("Open terminal", Hit::Open)]);
    }
}

#[cfg(test)]
pub(in crate::view::chat) mod tests;
