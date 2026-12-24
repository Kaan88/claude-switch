//! A permission prompt answered from the screen alone: one the transcript's pending call does not
//! cover (a subagent's, one of several calls of a message, a prompt that does not name the call).
//! The card shows the prompt as Claude Code draws it, from its own top rule down to its question:
//! what is asked for and by whom, the command or file, the question and the choices (Claude Code
//! 2.1.332, the `perm_agent_*` and `perm_two_*` fixtures).
//!
//! Nothing is approved that the card did not show. A choice takes a click only once every row has
//! been in view (a long prompt scrolls) for a moment, and each key is written only while the
//! screen still shows exactly those rows, that question and those choices: the arrows first, then
//! Enter once the highlight is on the chosen row. A prompt whose top is above the terminal's
//! screen is shown as far as it can be read and left to the terminal. A decline with text stays in
//! the terminal too: how the comment field looks on the screen is not recorded.
//!
//! A closed drawer's terminal keeps the drawer's size, which a prompt with a file's contents (a
//! Create file of a memory file) easily outgrows. Then the terminal, which nobody sees, gets more
//! rows once ([`Chat::make_room`]), and Claude Code draws the prompt again whole; the card waits for
//! that a moment before it sends the user to the terminal. The terminal keeps those rows while the
//! drawer stays closed. Claude Code's warning about where a
//! file tool really writes ("This will modify … via a symlink") is drawn in the warning colour.
use super::*;

/// How long the card must have shown a prompt before a choice is taken: a second click meant for
/// the prompt before it must not answer the next one.
pub(super) const SEEN: Duration = Duration::from_millis(500);
pub(super) const TOP_HIDDEN: &str =
    "The top of this request is above the terminal's screen, so Chat cannot show all of it. Answer it in the terminal.";
pub(super) const TOO_WIDE: &str = "A row of this request does not fit the card. Answer it in the terminal.";
pub(super) const READ_ALL: &str = "Scroll to the end of the request to answer it.";
pub(super) const NOT_SEEN: &str = "This request has only just appeared. Read it, then answer.";
pub(super) const MAKING_ROOM: &str = "This request is taller than the terminal. Making room to show all of it…";
/// The rows a closed drawer's terminal gets, once, so that a prompt fits.
pub(super) const ROOM_ROWS: usize = 100;
/// How long Claude Code has to draw a prompt again in the taller terminal before the card sends
/// the user to the terminal (or grows it again).
pub(super) const REDRAW: Duration = Duration::from_millis(1500);
/// The rows the wheel and the More button move by.
const WHEEL: usize = 3;
const MONO: f32 = 11.5;
/// A monospace character's width before the first paint measured it.
const MONO_W: f32 = 7.0;
/// The fewest cells a wrapped row holds, whatever the width.
const MIN_CHARS: usize = 24;

/// A permission prompt as last read from the screen.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Prompt {
    /// Its rows above the question, as drawn: all of them from the top rule down when `whole`,
    /// else the last ones the screen shows.
    pub rows: Vec<String>,
    pub question: String,
    pub choices: Vec<String>,
    /// The prompt's own top rule is on the screen: `rows` is all of it.
    pub whole: bool,
    /// The asking subagent's name when known (from Claude Code's prompt header or stream `agent_id`).
    pub subagent: Option<String>,
}

pub(super) fn shown(screen: &Screen) -> Option<Prompt> {
    let prompt = screens::permission(screen)?;
    let rows = screens::permission_rows(screen, &prompt);
    let whole = rows.is_some();
    let choices = prompt.menu.texts();
    let rows = rows.unwrap_or(prompt.body);
    let subagent = rows.first().and_then(|r| cards::split_subagent_title(r).1).map(str::to_owned);
    Some(Prompt { rows, question: prompt.question, choices, whole, subagent })
}

/// The screen shows a permission prompt whose own top rule is above it.
fn top_hidden(screen: &Screen) -> bool {
    crate::attention::screen_permission_prompt(screen) && shown(screen).is_some_and(|prompt| !prompt.whole)
}

impl Chat {
    /// A permission prompt taller than the terminal while the drawer is closed: the terminal, which
    /// nobody sees then, gets [`ROOM_ROWS`] rows, with its width kept so that nothing rewraps.
    /// Claude Code draws its screen again at the new size, and the prompt whole. Once per prompt:
    /// a prompt still cut after that is not grown for again, and the record goes with the prompt
    /// (answered or gone). Nothing is given back while the drawer stays closed: each resize can
    /// make Claude Code draw its conversation again, which the terminal's scrollback would keep
    /// twice. The drawer sizes the terminal itself when it opens. A record whose size the terminal
    /// no longer has (the drawer, or the terminal layout, sized it since) is dropped, so the next
    /// tall prompt grows it again. True when the terminal was resized.
    pub(in crate::view::chat) fn make_room(&mut self, term: &mut crate::term::Term, now: Instant) -> bool {
        let size = (term.screen.cols(), term.screen.rows());
        if self.drawer != Drawer::Closed || self.room.is_some_and(|room| room.to != size) {
            self.room = None;
        }
        if self.drawer != Drawer::Closed {
            return false;
        }
        if self.room.is_some() {
            if !self.making_room(now) && !crate::attention::screen_permission_prompt(&term.screen) {
                self.room = None;
            }
            return false;
        }
        let may = self.enabled && !self.menus_off && !term.screen.modes().alt_screen;
        if !may || size.1 >= ROOM_ROWS || !top_hidden(&term.screen) {
            return false;
        }
        let grown = term.resize(size.0, ROOM_ROWS);
        if grown {
            self.room = Some(super::super::Room { to: (size.0, ROOM_ROWS), at: now });
        }
        grown
    }

    /// The terminal got more rows a moment ago: Claude Code is drawing the prompt again.
    pub(in crate::view::chat) fn making_room(&self, now: Instant) -> bool {
        self.room.is_some_and(|room| now.saturating_duration_since(room.at) < REDRAW)
    }
}

/// The screen still shows this prompt, row for row: its menu, for the highlight.
pub(super) fn still_shown(want: &Prompt, screen: &Screen) -> Option<screens::Menu> {
    if screen.modes().alt_screen {
        return None;
    }
    let prompt = screens::permission(screen)?;
    let rows = screens::permission_rows(screen, &prompt)?;
    (want.whole && rows == want.rows && prompt.question == want.question && prompt.menu.texts() == want.choices)
        .then_some(prompt.menu)
}

/// Normalize only spellings that still name the same absolute Windows path. No basename,
/// substring, `~`, relative path, traversal or directory-grant matching.
fn windows_read_path(path: &str) -> Option<String> {
    let slash = path.replace('\\', "/");
    let path = slash.strip_prefix("//?/").unwrap_or(&slash);
    let (root, rest) = path.split_once(":/")?;
    (root.len() == 1
        && root.as_bytes()[0].is_ascii_alphabetic()
        && rest.split('/').all(|part| !part.is_empty() && !part.ends_with(['.', ' ']))
        && !rest.contains([':', '*', '?', '"', '<', '>', '|', '\u{2026}'])
        && !rest.chars().any(char::is_control))
    .then(|| path.to_owned())
}

#[cfg(windows)]
fn same_path_case(a: &str, b: &str) -> bool {
    use windows_sys::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};

    let a: Vec<_> = a.encode_utf16().collect();
    let b: Vec<_> = b.encode_utf16().collect();
    let (Ok(na), Ok(nb)) = (i32::try_from(a.len()), i32::try_from(b.len())) else { return false };
    // SAFETY: both pointers are valid for the corresponding UTF-16 lengths for the whole call.
    let order = unsafe { CompareStringOrdinal(a.as_ptr(), na, b.as_ptr(), nb, 1) };
    order == CSTR_EQUAL
}

#[cfg(not(windows))]
fn same_path_case(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

pub(super) fn same_read_path(actual: &str, saved: &Path) -> bool {
    windows_read_path(actual)
        .zip(saved.to_str().and_then(windows_read_path))
        .is_some_and(|(a, b)| same_path_case(&a, &b))
        || unix_read_path(actual).is_some_and(|a| saved.to_str() == Some(a))
}

/// Elsewhere the saved file is an absolute `/` path, and only that exact spelling names it: no
/// case folding, repeated separators, `.` or `..`.
#[cfg(not(windows))]
fn unix_read_path(path: &str) -> Option<&str> {
    let rest = path.strip_prefix('/')?;
    (rest.split('/').all(|part| !part.is_empty() && part != "." && part != "..")
        && !rest.contains('\u{2026}')
        && !rest.chars().any(char::is_control))
    .then_some(path)
}

#[cfg(windows)]
fn unix_read_path(_: &str) -> Option<&str> {
    None
}

/// The path of a Read of some lines of its file: `h.md · lines 1541-1830`, `h.md · from line 9`.
/// A row can end at any of the spaces.
fn part_of(shown: &str) -> Option<&str> {
    let (path, lines) = shown.rsplit_once('·')?;
    let lines: String = lines.split_whitespace().collect();
    let numbers = lines.strip_prefix("lines").or_else(|| lines.strip_prefix("fromline"))?;
    let number = |n: &str| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
    numbers.split_once('-').map_or(number(numbers), |(from, to)| number(from) && number(to)).then(|| path.trim_end())
}

/// Ink redraws each continuation with one margin cell. Ignore wrap flags, which can be stale
/// after a redraw. Remove only the margin and end-of-row cell padding; never join with a space.
fn read_path_end(screen: &Screen, rows: std::ops::Range<usize>, saved: &Path) -> Option<usize> {
    let first = rows.start;
    let mut text = String::new();
    for row in rows {
        let cells = screen.row_text(row);
        let cells = cells.trim_end_matches(' ');
        let part = if row == first {
            cells.strip_prefix(' ').unwrap_or(cells).strip_prefix("Read(")?
        } else {
            cells.strip_prefix(' ')?
        };
        if part.is_empty() {
            return None;
        }
        text.push_str(part);
        let same =
            |path: &str| same_read_path(path, saved) || part_of(path).is_some_and(|path| same_read_path(path, saved));
        if text.strip_suffix(')').is_some_and(same) {
            return Some(row);
        }
    }
    None
}

/// The screen half of the handover gate. The caller must independently prove the pending Read.
pub(super) fn handover_read(screen: &Screen, saved: &Path) -> Option<(Prompt, usize)> {
    use crate::attention::{OUTSIDE_READ_ASK, OUTSIDE_READ_CHOICES, OUTSIDE_READ_TITLE};

    if screen.modes().alt_screen {
        return None;
    }
    let permission = screens::permission(screen)?;
    let body = screens::permission_body(screen, &permission)?;
    let rows: Vec<_> = body.clone().filter_map(|row| Some((row, screens::permission_row(screen, row)?))).collect();
    let mut visible = rows.iter().filter(|(_, text)| !screens::is_rule(text));
    let (_, title) = visible.next()?;
    let choices = permission.menu.texts();
    let once = match (title.as_str(), permission.question.as_str()) {
        ("Read file", "Do you want to proceed?")
            if choices.first().is_some_and(|text| text == "Yes") && choices.last().is_some_and(|text| text == "No") =>
        {
            0
        }
        (OUTSIDE_READ_TITLE, OUTSIDE_READ_ASK) if choices == OUTSIDE_READ_CHOICES => 3,
        _ => return None,
    };
    let (row, _) = visible.next()?;
    let end = read_path_end(screen, *row..body.end, saved)?;
    // The outside-read dialog adds fixed explanatory text after the call. In particular, don't
    // accept a second target, a symlink warning, or some other information about the actual Read.
    let rest = screens::collapse(
        &visible.filter(|(row, _)| *row > end).map(|(_, text)| text.as_str()).collect::<Vec<_>>().join(" "),
    );
    if !rest.is_empty()
        && !(once == 3
            && rest.starts_with("Auto mode and the sandbox read outside the working directories without asking. ")
            && rest.ends_with("To undo, remove permissions.blockReadsOutsideWorkingDirectories from your user settings; file tools follow next session, sandboxed commands at once.")
            && !["Read(", "Symlink target:", "via a symlink"].iter().any(|text| rest.contains(text)))
    {
        return None;
    }
    Some((
        Prompt {
            rows: rows.into_iter().map(|(_, text)| text).collect(),
            question: permission.question,
            choices,
            whole: true,
            subagent: None,
        },
        once,
    ))
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Line {
    /// The prompt's first row: what is asked for, and by whom.
    Head(String),
    Text(String),
    /// Claude Code's warning about where a file tool really writes (`screens::warning`).
    Warn(String),
    Rule,
}

/// Layout cache key for [`View::flow`]: keyed by wrapped width, scale, revision, request id and
/// full prompt content so wrapped lines and choice labels always match the request being answered.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FlowKey {
    per: usize,
    text_w: u32,
    list_w: u32,
    scale: u32,
    revision: u64,
    request: Option<String>,
    prompt: Prompt,
}

/// How the card shows the prompt: its rows wrapped at the card's width, how far it is scrolled
/// and what it has shown so far.
#[derive(Clone, Debug, Default)]
pub(super) struct View {
    lines: Vec<Line>,
    scroll: usize,
    /// How many lines the card has room for.
    room: usize,
    /// How many of the lines have been in view.
    revealed: usize,
    /// When the card first painted this prompt.
    painted: Option<Instant>,
    /// A line was wider than the card even after wrapping: part of it was not shown.
    clipped: bool,
    /// The monospace character width the painter measured (0 before the first paint).
    mono: f32,
    /// The card is short: its choices are drawn low, so that they and its foot stay in it.
    tight: bool,
    /// Even one row and the controls do not fit together: scroll the whole card.
    whole_card: bool,
    flow_key: Option<FlowKey>,
    /// Subject identity (`request_id` and full `Prompt`) used to reset scroll/revealed/painted
    /// whenever a different request or prompt replaces the previous one.
    subject_key: Option<(Option<String>, Prompt)>,
    choices: Vec<cards::Choice>,
}

impl View {
    /// Wraps the prompt's rows for a card with inner text width `text_w` and choice-list width `list_w`.
    /// Returns true when the cached layout changed.
    fn flow(
        &mut self,
        prompt: &Prompt,
        text_w: f32,
        list_w: f32,
        scale: f32,
        revision: u64,
        request: Option<&str>,
    ) -> bool {
        let char_w = if self.mono > 0.0 { self.mono } else { MONO_W };
        let per = (((text_w - 2.0).max(1.0) / char_w).floor() as usize).max(MIN_CHARS);
        let key = FlowKey {
            per,
            text_w: text_w.to_bits(),
            list_w: list_w.to_bits(),
            scale: scale.to_bits(),
            revision,
            request: request.map(str::to_owned),
            prompt: prompt.clone(),
        };
        if self.flow_key.as_ref() == Some(&key) {
            return false;
        }
        let geom_changed =
            self.flow_key.as_ref().is_none_or(|k| (k.per, k.text_w, k.scale) != (key.per, key.text_w, key.scale));
        let same_subject = self.subject_key.as_ref().is_some_and(|(r, p)| r.as_deref() == request && p == prompt);
        self.flow_key = Some(key);
        self.choices =
            prompt.choices.iter().enumerate().map(|(i, c)| cards::Choice::permission(i, c, list_w, scale)).collect();
        let mut lines = Vec::new();
        let warning = screens::warning(&prompt.rows).unwrap_or_default();
        for (i, row) in prompt.rows.iter().enumerate() {
            if screens::is_rule(row) {
                lines.push(Line::Rule);
                continue;
            }
            let mut rest = row.as_str();
            while !rest.is_empty() {
                let (part, tail) = rest.split_at(cards::fitting(rest, per as f32 * char_w, char_w));
                rest = tail;
                let text = part.to_owned();
                lines.push(match () {
                    _ if i == 0 => Line::Head(text),
                    _ if warning.contains(&i) => Line::Warn(text),
                    _ => Line::Text(text),
                });
            }
        }
        if !same_subject {
            self.subject_key = Some((request.map(str::to_owned), prompt.clone()));
            self.lines = lines;
            self.scroll = 0;
            self.clipped = false;
            self.revealed = 0;
            self.painted = None;
        } else if self.lines != lines {
            self.lines = lines;
            self.scroll = 0;
            self.clipped = false;
            self.revealed = 0;
        } else if geom_changed {
            self.clipped = false;
        }
        true
    }

    fn last_scroll(&self) -> usize {
        self.lines.len().saturating_sub(self.room)
    }

    fn scroll_by(&mut self, down: bool, rows: usize) {
        let to = if down { self.scroll + rows } else { self.scroll.saturating_sub(rows) };
        self.scroll = to.min(self.last_scroll()).min(self.revealed);
    }

    /// The card has shown every line.
    fn read_all(&self) -> bool {
        !self.lines.is_empty() && self.revealed >= self.lines.len()
    }

    /// True when the prompt has already been painted on screen and cannot be answered yet
    /// (still clipped or not yet scrolled through to the end).
    pub(super) fn painted_unready(&self) -> bool {
        self.painted.is_some() && (self.clipped || !self.read_all())
    }

    /// Why a click on a prompt choice is currently blocked (during cooldown or before reading all).
    pub(super) fn block_reason(&self) -> &'static str {
        if self.clipped {
            TOO_WIDE
        } else if !self.read_all() {
            READ_ALL
        } else {
            NOT_SEEN
        }
    }

    /// The card paints its lines from `scroll` now.
    fn show(&mut self, now: Instant) {
        self.scroll = self.scroll.min(self.last_scroll());
        if !self.whole_card && self.scroll <= self.revealed {
            self.revealed = self.revealed.max((self.scroll + self.room).min(self.lines.len()));
        }
        self.painted.get_or_insert(now);
    }
}

impl Card {
    /// The card answers the permission prompt on the screen from the screen alone.
    pub(in crate::view::chat) fn prompt_answers(&self) -> bool {
        self.prompt.as_ref().is_some_and(|prompt| prompt.whole)
    }

    /// The card shows a permission prompt read from the screen whose top is above the terminal.
    pub(in crate::view::chat) fn prompt_cut(&self) -> bool {
        self.prompt.as_ref().is_some_and(|prompt| !prompt.whole)
    }

    /// Advances a scrolling prompt card by one page (`Hit::More`).
    pub(super) fn prompt_more(&mut self) -> bool {
        if self.prompt.is_none() {
            return false;
        }
        let room = self.prompt_view.room.max(1);
        self.prompt_view.scroll_by(true, room);
        true
    }

    /// The wheel over the card scrolls a prompt longer than the card.
    pub(in crate::view::chat) fn wheel(&mut self, x: f32, y: f32, dy: f32) -> bool {
        if self.prompt.is_none() || self.prompt_view.whole_card || !self.rect.contains(x, y) {
            return false;
        }
        self.prompt_view.scroll_by(dy < 0.0, WHEEL);
        true
    }
}

impl Chat {
    /// The working line's words while the card shows a permission prompt read from the screen:
    /// Claude Code waits for the user whatever the transcript says (a subagent's prompt shows
    /// after the main turn ended).
    pub(in crate::view) fn prompt_waiting(&self) -> Option<&'static str> {
        self.question.prompt_answers().then_some(APPROVING)
    }

    /// The wheel over the card: true when the card took it.
    pub(in crate::view::chat) fn question_wheel(&mut self, x: f32, y: f32, dy: f32) -> bool {
        self.question.previews.wheel(x, y, dy)
            || self.question.wheel_well(x, y, dy)
            || self.question.wheel(x, y, dy)
            || self.question.wheel_card(x, y, dy)
    }
}

/// The padding of the well that holds the prompt's rows.
const WELL: (f32, f32) = (12.0, 8.0);
/// Gutter reserved along the well's right edge for the scrollbar thumb so layout and paint
/// always agree on the text wrapping width.
const SCROLL_GUTTER: f32 = 8.0;

/// The width the prompt's rows are wrapped at in a card `card_w` wide (with the scrollbar
/// gutter already subtracted so wrapped lines fit even when the well scrolls).
pub(super) fn text_width(card_w: f32) -> f32 {
    (card_w - 2.0 * cards::INSET - 2.0 * WELL.0 - SCROLL_GUTTER).max(1.0)
}

/// The choice list's width inside a card `card_w` wide.
pub(super) fn list_width(card_w: f32) -> f32 {
    (card_w - 2.0 * cards::INSET).max(1.0)
}

/// The card's height around the prompt's own rows: its head, optional subagent badge, the well's
/// padding, the question, the choices, a row for a notice and the foot.
fn chrome(view: &View, tight: bool, has_subagent: bool) -> f32 {
    let head = cards::INSET + cards::HEAD + 10.0;
    let subagent = if has_subagent { cards::SUBAGENT_H + cards::SUBAGENT_GAP } else { 0.0 };
    let well = 2.0 * WELL.1 + 12.0;
    let question = LINE + 10.0;
    let density = if tight { cards::Density::Tight } else { cards::Density::Plain };
    let choices = view.choices.iter().map(|c| cards::choice_height(c, density)).sum::<f32>() + 10.0;
    head + subagent + well + question + choices + STATUS + cards::FOOT + cards::INSET - 6.0
}

/// The card's whole height for the prompt in a card `card_w` wide.
pub(super) fn height(card: &mut Card, card_w: f32) -> f32 {
    let Some(prompt) = card.prompt.clone() else { return 0.0 };
    let has_subagent = prompt.subagent.as_deref().is_some_and(|s| !s.is_empty());
    card.prompt_view.flow(
        &prompt,
        text_width(card_w),
        list_width(card_w),
        card.scale(),
        card.revision,
        card.stream_request.as_deref(),
    );
    chrome(&card.prompt_view, false, has_subagent) + card.prompt_view.lines.len() as f32 * LINE
}

/// The card got its rectangle: how many lines fit. A short card draws its choices low first, so
/// that every choice and the foot keep their place in it while the rows scroll.
pub(super) fn fit(card: &mut Card) {
    let Some(prompt) = &card.prompt else {
        return;
    };
    let has_subagent = prompt.subagent.as_deref().is_some_and(|s| !s.is_empty());
    let h = card.rect.h - card.denied_row;
    let tight = h < chrome(&card.prompt_view, false, has_subagent) + 3.0 * LINE;
    let c = chrome(&card.prompt_view, tight, has_subagent);
    let room = (h - c) / LINE;
    card.prompt_view.tight = tight;
    card.prompt_view.whole_card = room < 1.0;
    if room < 1.0 {
        card.prompt_view.room = card.prompt_view.lines.len();
        card.prompt_view.scroll = 0;
        card.natural = c + card.denied_row + card.prompt_view.room as f32 * LINE;
    } else {
        card.prompt_view.room = room.floor() as usize;
    }
}

/// A click in the card. A choice goes only for a prompt the card has shown whole, and only while
/// the screen still shows that prompt.
pub(super) fn press(tab: &mut Tab, now: Instant, hit: Hit, shown: Prompt) -> bool {
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    let target = match hit {
        Hit::More => {
            let room = chat.question.prompt_view.room.max(1);
            chat.question.prompt_view.scroll_by(true, room);
            return true;
        }
        Hit::Option(target) if target < shown.choices.len() => Some(target),
        Hit::Escape => None,
        _ => return false,
    };
    if !shown.whole {
        chat.question.error = Some(if chat.making_room(now) { MAKING_ROOM } else { TOP_HIDDEN });
        return true;
    }
    if target.is_some() {
        let view = &chat.question.prompt_view;
        let seen = view.painted.is_some_and(|at| now.saturating_duration_since(at) >= SEEN);
        let refused = match () {
            _ if view.clipped => Some(TOO_WIDE),
            _ if !view.read_all() => Some(READ_ALL),
            _ if !seen => Some(NOT_SEEN),
            _ => None,
        };
        if let Some(refused) = refused {
            chat.question.error = Some(refused);
            return true;
        }
    }
    if busy(chat) {
        return true;
    }
    let subject = Subject::Prompt(shown);
    let Some(target) = target else { return escape(tab, now, None, subject) };
    if !ready(tab) {
        tab.pane.as_mut().unwrap().chat.question_failed(BLOCKED);
        return true;
    }
    let from = super::read(&subject, &tab.term.screen, None).and_then(|(menu, ..)| menu.highlight());
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    let Some(from) = from else {
        chat.question_failed(CHANGED);
        return true;
    };
    chat.question.error = None;
    let epoch = chat.output_epoch;
    let step = Step { item: None, subject, target, then: Then::Choose, stage: Stage::Moving, due: now + STEP, epoch };
    start(tab, now, step, from)
}

impl Draw<'_> {
    /// A permission prompt read from the screen: its rows word for word in a well, the question,
    /// the choices.
    pub(super) fn prompt(&self, p: &mut Painter, chat: &mut Chat, card: Rect, hits: &mut Vec<(Rect, Target)>) {
        let pal = self.pal;
        let notice = chat
            .question
            .error
            .or_else(|| chat.question_notice())
            .or_else(|| chat.question.guard_notice())
            .or_else(|| chat.question.typed_hint());
        // Esc declines without reading on: the prompt's footer always offers it.
        let close = chat.question.prompt_answers() && chat.question.step.is_none();
        let (x, w) = (card.x + cards::INSET, (card.w - 2.0 * cards::INSET).max(1.0));
        let Some(prompt) = chat.question.prompt.clone() else { return };
        let measured_mono = p.measure(Face::Mono, MONO, "MMMMMMMMMM") / 10.0;
        let mono_changed = (measured_mono - chat.question.prompt_view.mono).abs() > 0.05;
        if mono_changed {
            chat.question.prompt_view.mono = measured_mono;
            chat.question.relayout = true;
        }
        // Always ensure wrapped lines and choice labels match the current prompt, request id and
        // measured monospace width before painting.
        let reflowed = chat.question.prompt_view.flow(
            &prompt,
            text_width(card.w),
            list_width(card.w),
            p.scale,
            chat.question.revision,
            chat.question.stream_request.as_deref(),
        );
        if mono_changed || reflowed {
            fit(&mut chat.question);
        }
        let lift = if chat.question.prompt_view.whole_card {
            chat.question.scroll_parts(chat.question.natural - chat.question.rect.h)
        } else {
            0.0
        };
        let mut y = card.y + cards::INSET - lift;
        let title = ("Claude Code asks for permission", crate::view::look::TERMINAL);
        self.head(p, hits, Rect::new(x, y, w, cards::HEAD), "", title, "", close);
        y += cards::HEAD + 10.0;
        if let Some(sub) = prompt.subagent.as_deref().filter(|s| !s.is_empty()) {
            cards::draw_subagent_badge(p, pal, Rect::new(x, y, w, cards::SUBAGENT_H), sub);
            y += cards::SUBAGENT_H + cards::SUBAGENT_GAP;
        }
        let making_room = chat.making_room(self.now);
        let view = &mut chat.question.prompt_view;
        view.show(self.now);
        let shown = view.lines.len().saturating_sub(view.scroll).min(view.room);
        let viewport_h = shown as f32 * LINE + 2.0 * WELL.1;
        let well = Rect::new(x, y, w, viewport_h);
        let edge = crate::view::look::edge(pal);
        p.frame(well, 8.0, if pal.dark { pal.field } else { pal.bar }, edge);
        let has_scroll = !view.whole_card && view.lines.len() > view.room;
        let inner = Rect::new(
            well.x + WELL.0,
            well.y + WELL.1,
            (well.w - 2.0 * WELL.0 - if has_scroll { SCROLL_GUTTER } else { 0.0 }).max(1.0),
            viewport_h,
        );
        let mut clipped = false;
        let mut ly = inner.y;
        for (index, line) in view.lines.iter().enumerate().skip(view.scroll).take(view.room) {
            let cy = ly + LINE / 2.0;
            ly += LINE;
            if view.whole_card {
                if ly - LINE < card.y || ly > card.bottom() {
                    continue;
                }
                if index == view.revealed {
                    view.revealed += 1;
                }
            }
            let (face, text, size, ink) = match line {
                Line::Rule => {
                    p.fill(Rect::new(inner.x, cy, inner.w, p.px()), pal.line);
                    continue;
                }
                Line::Head(text) => (Face::Semibold, text, 12.5, pal.text),
                Line::Text(text) => (Face::Mono, text, MONO, pal.text),
                Line::Warn(text) => {
                    // A bar in the well's margin marks the warning's rows.
                    p.fill(Rect::new(well.x + 4.0, cy - LINE / 2.0, 3.0, LINE), pal.warn);
                    (Face::Mono, text, MONO, pal.warn)
                }
            };
            clipped |= p.measure(face, size, text) > inner.w;
            p.text(face, size, inner.x, cy, text, ink, inner.w);
        }
        view.clipped |= clipped;
        if has_scroll {
            let track = Rect::new(well.right() - 6.0, well.y + 6.0, 3.0, (viewport_h - 12.0).max(0.0));
            let over = (view.lines.len() - view.room) as f32 * LINE;
            let scroll_px = view.scroll as f32 * LINE;
            if let Some(thumb) = cards::thumb_rect(track, viewport_h, over, scroll_px) {
                p.rbox(thumb, 1.5, pal.thumb);
            }
        }
        let more = view.lines.len().saturating_sub(view.scroll + view.room);
        let can_answer = prompt.whole && view.read_all() && !view.clipped;
        let status = notice.or(match () {
            _ if !prompt.whole && making_room => Some(MAKING_ROOM),
            _ if !prompt.whole => Some(TOP_HIDDEN),
            _ if view.clipped => Some(TOO_WIDE),
            _ if !view.read_all() => Some(READ_ALL),
            _ => None,
        });
        y = well.bottom() + 12.0;
        p.text(Face::Semibold, 14.0, x, y + LINE / 2.0, &prompt.question, pal.text, w);
        y += LINE + 10.0;
        // Nothing is pre-selected: the terminal's highlight is not shown as a choice.
        let focus_target = chat.question.focus_target;
        let density = if view.tight { cards::Density::Tight } else { cards::Density::Plain };
        y += self.choices(
            p,
            hits,
            x,
            y,
            w,
            &view.choices,
            can_answer,
            density,
            cards::ChoiceKind::Plain,
            false,
            focus_target,
        ) + 10.0;
        if let Some(status) = status {
            let ink = if chat.question.error.is_some() { pal.warn } else { pal.muted };
            p.text(Face::Ui, 12.0, x, y + STATUS / 2.0 - 2.0, status, ink, w);
        }
        y += STATUS;
        // Always: a decline with text is given in the terminal.
        let more_label = format!("{more} more ▾");
        if more == 0 && chat.question.focus_target == Some(Hit::More) {
            chat.question.focus_target = None;
        }
        let mut right = Vec::new();
        if more > 0 {
            right.push((more_label.as_str(), Hit::More));
        }
        if !chat.question.json {
            right.push(("Open terminal", Hit::Open));
        }
        if close {
            right.push(("Esc to cancel", Hit::Escape));
        }
        self.foot_focused(p, hits, Rect::new(x, y, w, cards::FOOT), &[], ("", false), &right, focus_target);
        if can_answer {
            for i in 0..prompt.choices.len() {
                chat.question.push_focus_stop(Hit::Option(i), None);
            }
        }
        for (_, hit) in &right {
            chat.question.push_focus_stop(*hit, None);
        }
        if chat.question.prompt_view.whole_card {
            let over = (chat.question.natural - chat.question.rect.h).max(0.0);
            let track = Rect::new(card.right() - 7.0, card.y + 8.0, 3.0, (card.h - 16.0).max(0.0));
            if over > 0.0 && track.h > 0.0 {
                let h = (track.h * card.h / (over + card.h)).max(12.0).min(track.h);
                let y = track.y + (track.h - h) * lift / over;
                p.rbox(Rect::new(track.x, y, track.w, h), 1.5, pal.thumb);
            }
        }
    }
}

#[cfg(test)]
impl Card {
    /// For tests: the card painted its prompt at `at`, with room for every line.
    pub(super) fn prompt_painted(&mut self, at: Instant) {
        if let Some(prompt) = self.prompt.clone() {
            self.prompt_view.flow(
                &prompt,
                text_width(752.0),
                list_width(752.0),
                self.scale(),
                self.revision,
                self.stream_request.as_deref(),
            );
        }
        self.prompt_view.room = self.prompt_view.lines.len();
        self.prompt_view.show(at);
    }

    pub(super) fn prompt_view_choice_labels(&self) -> Vec<String> {
        self.prompt_view.choices.iter().map(|c| c.label.clone()).collect()
    }

    pub(super) fn prompt_view_text(&self) -> String {
        self.prompt_view
            .lines
            .iter()
            .filter_map(|l| match l {
                Line::Head(t) | Line::Text(t) | Line::Warn(t) => Some(t.as_str()),
                Line::Rule => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[cfg(test)]
mod tests;
