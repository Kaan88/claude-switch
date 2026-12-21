//! OpenCode `/` command menu and dispatch, reusing Claude Chat's slash query/fill helpers
//! (`crate::view::chat::commands`) and popup look (`view/chat/composer.rs`).

use mdshared_ui::cursor::Cursor;
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::host::Button;
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::theme::Palette;

use crate::opencode_chat::types::{LinkState, Status};
use crate::view::chat::commands;

const PICKER_HEADER: f32 = 22.0;
const PICKER_ROW: f32 = 25.0;
const MAX_VISIBLE_ROWS: usize = 8;
const POPUP_GAP: f32 = 4.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ClientAction {
    Compact,
    Undo,
    Redo,
    Model,
    Agent,
    Sessions,
    Terminal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum EntryKind {
    Client(ClientAction),
    Server,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SlashEntry {
    pub name: String,
    pub description: String,
    pub kind: EntryKind,
}

/// How a submitted composer draft should be dispatched as a slash command (if at all).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SlashDispatch {
    Compact,
    Undo,
    Redo,
    OpenModelPicker,
    OpenAgentPicker,
    OpenSessions,
    OpenTerminal,
    ServerCommand { name: String, text: String, raw: String },
}

/// What a slash-menu interaction asks the composer to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SlashOutcome {
    Unused,
    Taken,
    Redraw,
    Fill(String),
    Dispatch(SlashDispatch),
    TogglePin(String),
}

const BUILTIN_CLIENT_COMMANDS: &[(&str, &str, ClientAction)] = &[
    ("compact", "Compact conversation history", ClientAction::Compact),
    ("undo", "Undo last message and restore files", ClientAction::Undo),
    ("redo", "Redo last undone message", ClientAction::Redo),
    ("model", "Choose model", ClientAction::Model),
    ("agent", "Choose agent", ClientAction::Agent),
    ("sessions", "Find or start a project session", ClientAction::Sessions),
    ("terminal", "Open session in terminal", ClientAction::Terminal),
];

/// Whether the chat answers built-in command `name` (a native tab answers only some).
fn answers(status: &Status, name: &str) -> bool {
    status.client_commands.is_none_or(|names| names.contains(&name))
}

/// Builds the merged OpenCode command catalog (built-in client actions + server commands from
/// `GET /api/command`), matching how OpenCode TUI and Desktop merge client actions with server
/// commands.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn catalog(status: &Status) -> Vec<SlashEntry> {
    catalog_for(status, false, &[])
}

pub(super) fn catalog_for(status: &Status, native: bool, pins: &[String]) -> Vec<SlashEntry> {
    let mut out = Vec::with_capacity(BUILTIN_CLIENT_COMMANDS.len() + status.commands.len());
    for &(name, description, action) in BUILTIN_CLIENT_COMMANDS {
        if !answers(status, name) {
            continue;
        }
        out.push(SlashEntry {
            name: name.to_owned(),
            description: description.to_owned(),
            kind: EntryKind::Client(action),
        });
    }
    for cmd in &status.commands {
        let clashes = BUILTIN_CLIENT_COMMANDS
            .iter()
            .any(|(b, _, _)| b.eq_ignore_ascii_case(&cmd.name) && (!native || answers(status, b)));
        if clashes {
            continue;
        }
        out.push(SlashEntry { name: cmd.name.clone(), description: cmd.description.clone(), kind: EntryKind::Server });
    }
    if native {
        out.sort_by(|a, b| {
            let ap = !pins.iter().any(|p| p.eq_ignore_ascii_case(&a.name));
            let bp = !pins.iter().any(|p| p.eq_ignore_ascii_case(&b.name));
            (ap, a.name.to_ascii_lowercase()).cmp(&(bp, b.name.to_ascii_lowercase()))
        });
    } else {
        out.sort_by_key(|a| a.name.to_ascii_lowercase());
    }
    out
}

/// Filters `entries` against the `/` query in `draft`: prefix matches first, then substring matches.
pub(super) fn matching_indices(entries: &[SlashEntry], draft: &str) -> Vec<usize> {
    let q = commands::query(draft).to_ascii_lowercase();
    if q.is_empty() {
        return (0..entries.len()).collect();
    }
    let mut prefix = Vec::new();
    let mut contains = Vec::new();
    for (i, entry) in entries.iter().enumerate() {
        let lower = entry.name.to_ascii_lowercase();
        if lower.starts_with(&q) {
            prefix.push(i);
        } else if lower.contains(&q) {
            contains.push(i);
        }
    }
    prefix.extend(contains);
    prefix
}

/// Resolves a submitted draft into an OpenCode slash command dispatch, or `None` if it should be
/// sent as a normal user prompt (matching OpenCode's own dispatch: only known built-in client
/// commands with no trailing text or commands present in `GET /api/command` are dispatched as
/// commands; built-ins with extra text are never treated as built-in commands so no text is lost).
pub(super) fn resolve_line(draft: &str, status: &Status) -> Option<SlashDispatch> {
    let trimmed = draft.trim();
    let rest = trimmed.strip_prefix('/')?;
    if rest.is_empty() {
        return None;
    }
    let split = rest.find(char::is_whitespace);
    let (raw_name, raw_args) = match split {
        Some(idx) => (&rest[..idx], rest[idx..].trim()),
        None => (rest, ""),
    };
    if raw_name.is_empty() {
        return None;
    }
    for &(name, _, action) in BUILTIN_CLIENT_COMMANDS {
        if raw_name.eq_ignore_ascii_case(name) && answers(status, name) {
            // Built-in client commands take no arguments; if the user wrote additional text after
            // the command name (e.g. `/model explain ...` or `/compact\nnotes`), never discard it.
            if !raw_args.is_empty() {
                return None;
            }
            return Some(client_dispatch(action));
        }
    }
    if let Some(cmd) = status.commands.iter().find(|c| c.name.eq_ignore_ascii_case(raw_name)) {
        return Some(SlashDispatch::ServerCommand {
            name: cmd.name.clone(),
            text: raw_args.to_owned(),
            raw: trimmed.to_owned(),
        });
    }
    None
}

#[derive(Default)]
pub(super) struct SlashMenu {
    pub open: bool,
    toolbar: bool,
    selected: usize,
    moved: bool,
    hover: Option<usize>,
    hover_star: Option<usize>,
    pressed: Option<usize>,
    pressed_star: Option<usize>,
    bounds: Rect,
    row_hits: Vec<(Rect, usize)>,
    star_hits: Vec<(Rect, usize)>,
}

impl SlashMenu {
    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn close(&mut self) {
        self.open = false;
        self.reset();
    }

    fn reset(&mut self) {
        self.selected = 0;
        self.moved = false;
        self.hover = None;
        self.hover_star = None;
        self.pressed = None;
        self.pressed_star = None;
        self.bounds = Rect::default();
        self.row_hits.clear();
        self.star_hits.clear();
    }

    pub fn cancel(&mut self) -> bool {
        let had = self.pressed.take().is_some();
        self.pressed_star.take().is_some() || had
    }

    pub fn toggle(&mut self) {
        if self.open {
            self.close();
        } else {
            self.open = true;
            self.toolbar = true;
            self.selected = 0;
            self.moved = false;
        }
    }

    /// Opens or closes the slash menu automatically as the draft changes: open on single-line
    /// `/<token>` before whitespace, closed once arguments start or `/` is removed.
    pub fn sync_from_draft(&mut self, draft: &str) {
        let should_open = draft.starts_with('/') && !draft.contains('\n') && !draft.contains(char::is_whitespace);
        if should_open {
            self.toolbar = false;
            self.open = true;
            self.selected = 0;
            self.moved = false;
        } else if self.open {
            self.close();
        }
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        self.open && self.bounds.h > 0.0 && self.bounds.contains(x, y)
    }

    pub fn cursor(&self, x: f32, y: f32) -> Option<Cursor> {
        if !self.contains(x, y) {
            return None;
        }
        if self.hit_star(x, y).is_some() || self.hit_row(x, y).is_some() {
            Some(Cursor::Hand)
        } else {
            Some(Cursor::Default)
        }
    }

    fn hit_row(&self, x: f32, y: f32) -> Option<usize> {
        self.row_hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, i)| *i)
    }

    fn hit_star(&self, x: f32, y: f32) -> Option<usize> {
        self.star_hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, i)| *i)
    }

    fn step(&mut self, len: usize, down: bool) {
        if len == 0 {
            return;
        }
        self.selected = if !self.moved && down {
            0
        } else if down {
            (self.selected + 1) % len
        } else {
            (self.selected + len - 1) % len
        };
        self.moved = true;
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        p: &mut Painter,
        pal: &Palette,
        anchor_box: Rect,
        window: Rect,
        draft: &str,
        status: &Status,
        native: bool,
        pins: &[String],
    ) {
        self.row_hits.clear();
        self.star_hits.clear();
        self.bounds = Rect::default();
        if !self.open || anchor_box.w < 80.0 {
            return;
        }
        let entries = catalog_for(status, native, pins);
        let matches = matching_indices(&entries, if self.toolbar { "" } else { draft });
        let avail_h = (anchor_box.y - window.y - POPUP_GAP - 8.0).max(0.0);
        let max_rows = ((avail_h - PICKER_HEADER - 4.0) / PICKER_ROW).floor().max(0.0) as usize;
        if max_rows == 0 {
            return;
        }
        let visible = matches.len().max(1).min(max_rows.min(MAX_VISIBLE_ROWS));
        let selected = self.selected.min(matches.len().saturating_sub(1));
        let first = selected.saturating_sub(visible - 1);
        let h = PICKER_HEADER + PICKER_ROW * visible as f32 + 4.0;
        let r = Rect::new(anchor_box.x, (anchor_box.y - POPUP_GAP - h).max(window.y + 4.0), anchor_box.w, h);
        self.bounds = r;

        p.rbox(r, 8.0, pal.popup_line);
        p.rbox(r.inset(1.0), 7.0, pal.popup);
        let clip = p.clip(r);
        let heading = if matches!(status.link, LinkState::Connecting | LinkState::Starting) {
            if native { "Commands · opening the native agent…" } else { "Commands · loading from OpenCode…" }
        } else {
            "Commands · ↑↓ choose · Tab/Enter completes · Enter on exact name runs"
        };
        p.text(Face::Ui, 11.0, r.x + 10.0, r.y + 11.0, heading, pal.muted, (r.w - 20.0).max(0.0));

        if matches.is_empty() {
            p.text(
                Face::Ui,
                12.0,
                r.x + 10.0,
                r.y + PICKER_HEADER + PICKER_ROW / 2.0,
                "No matching commands. Enter sends as a message.",
                pal.muted,
                (r.w - 20.0).max(0.0),
            );
            p.restore(clip);
            return;
        }

        for (n, &idx) in matches.iter().enumerate().skip(first).take(visible) {
            let entry = &entries[idx];
            let row = Rect::new(
                r.x + 4.0,
                r.y + PICKER_HEADER + (n - first) as f32 * PICKER_ROW,
                r.w - 8.0,
                PICKER_ROW - 1.0,
            );
            let is_sel = n == selected;
            let is_hot = self.hover == Some(n);
            if is_sel || is_hot {
                p.rbox(row, 5.0, if is_sel { pal.on } else { pal.hover });
            }

            let tag = match entry.kind {
                EntryKind::Server if !native => Some("Server"),
                EntryKind::Server => None,
                EntryKind::Client(ClientAction::Redo) if status.revert.is_none() => Some("Nothing to redo"),
                EntryKind::Client(_) => None,
            };
            let mut right = row.right() - 8.0;
            if let Some(tag_label) = tag {
                let tw = p.measure(Face::Ui, 10.5, tag_label);
                if right - tw > row.x + 120.0 {
                    right -= tw;
                    p.text(Face::Ui, 10.5, right, row.cy(), tag_label, pal.faint, tw + 1.0);
                    right -= 10.0;
                }
            }

            let x = if native {
                let star = Rect::new(row.x, row.y, 27.0, row.h);
                let pinned = pins.iter().any(|pin| pin.eq_ignore_ascii_case(&entry.name));
                crate::view::chat::paint::button(
                    p,
                    pal,
                    star,
                    if pinned { "★" } else { "☆" },
                    self.hover_star == Some(n),
                    pinned,
                );
                self.star_hits.push((star, n));
                star.right() + 5.0
            } else {
                row.x + 8.0
            };

            let name = format!("/{}", entry.name);
            let name_w = p.measure(Face::Semibold, 12.0, &name).min(((right - x) * 0.55).max(0.0));
            p.text(Face::Semibold, 12.0, x, row.cy(), &name, pal.text, name_w + 1.0);
            let desc_x = x + name_w + 11.0;
            if !entry.description.is_empty() && right > desc_x + 12.0 {
                p.text(Face::Ui, 11.5, desc_x, row.cy(), &entry.description, pal.muted, (right - desc_x).max(0.0));
            }
            let hit_rect = if native { Rect::new(x - 5.0, row.y, (row.right() - (x - 5.0)).max(0.0), row.h) } else { row };
            self.row_hits.push((hit_rect, n));
        }
        p.restore(clip);
    }

    pub fn pointer_move(&mut self, x: f32, y: f32) -> SlashOutcome {
        if !self.open {
            return SlashOutcome::Unused;
        }
        let prev = self.hover;
        let prev_star = self.hover_star;
        self.hover_star = self.hit_star(x, y);
        self.hover = if self.hover_star.is_some() { None } else { self.hit_row(x, y) };
        if self.hover != prev || self.hover_star != prev_star {
            SlashOutcome::Redraw
        } else if self.contains(x, y) {
            SlashOutcome::Taken
        } else {
            SlashOutcome::Unused
        }
    }

    pub fn pointer_press(&mut self, x: f32, y: f32, button: Button) -> SlashOutcome {
        if !self.open {
            return SlashOutcome::Unused;
        }
        if !self.contains(x, y) {
            self.close();
            return SlashOutcome::Redraw;
        }
        if button == Button::Left {
            if let Some(star) = self.hit_star(x, y) {
                self.pressed_star = Some(star);
                self.pressed = None;
                return SlashOutcome::Redraw;
            }
            self.pressed_star = None;
            self.pressed = self.hit_row(x, y);
            if let Some(row) = self.pressed {
                self.selected = row;
                self.moved = true;
            }
            return SlashOutcome::Redraw;
        }
        SlashOutcome::Taken
    }

    #[allow(clippy::too_many_arguments)]
    pub fn pointer_release(
        &mut self,
        x: f32,
        y: f32,
        button: Button,
        draft: &str,
        status: &Status,
        native: bool,
        pins: &[String],
    ) -> SlashOutcome {
        if !self.open {
            return SlashOutcome::Unused;
        }
        if let Some(star) = self.pressed_star.take() {
            if button == Button::Left && self.hit_star(x, y) == Some(star) {
                let entries = catalog_for(status, native, pins);
                let matches = matching_indices(&entries, if self.toolbar { "" } else { draft });
                if let Some(&idx) = matches.get(star) {
                    return SlashOutcome::TogglePin(entries[idx].name.clone());
                }
            }
            return SlashOutcome::Redraw;
        }
        let Some(pressed) = self.pressed.take() else {
            return if self.contains(x, y) { SlashOutcome::Taken } else { SlashOutcome::Unused };
        };
        if button != Button::Left || self.hit_row(x, y) != Some(pressed) {
            return SlashOutcome::Redraw;
        }
        let entries = catalog_for(status, native, pins);
        let matches = matching_indices(&entries, if self.toolbar { "" } else { draft });
        let Some(&idx) = matches.get(pressed) else {
            return SlashOutcome::Redraw;
        };
        let entry = &entries[idx];
        let trimmed = draft.trim();
        let typed = draft.starts_with('/') && !draft.contains(char::is_whitespace);
        let q = commands::query(trimmed);
        let exact = typed && !q.is_empty() && entry.name.eq_ignore_ascii_case(q);
        self.close();
        match entry.kind {
            EntryKind::Client(action) if is_destructive_builtin(action) => {
                if exact {
                    SlashOutcome::Dispatch(client_dispatch(action))
                } else if draft.is_empty() || (typed && !self.toolbar) {
                    SlashOutcome::Fill(complete_entry(entry, draft))
                } else {
                    SlashOutcome::Redraw
                }
            }
            EntryKind::Client(action) => SlashOutcome::Dispatch(client_dispatch(action)),
            EntryKind::Server => {
                if draft.is_empty() || (typed && !self.toolbar) {
                    SlashOutcome::Fill(complete_entry(entry, draft))
                } else {
                    SlashOutcome::Redraw
                }
            }
        }
    }

    pub fn wheel(&mut self, x: f32, y: f32, dy: f32, draft: &str, status: &Status, native: bool, pins: &[String]) -> SlashOutcome {
        if !self.contains(x, y) {
            return SlashOutcome::Unused;
        }
        let entries = catalog_for(status, native, pins);
        let len = matching_indices(&entries, if self.toolbar { "" } else { draft }).len();
        self.step(len, dy < 0.0);
        SlashOutcome::Redraw
    }

    #[allow(clippy::too_many_arguments)]
    pub fn key(
        &mut self,
        name: &KeyName,
        mods: Mods,
        repeat: bool,
        draft: &str,
        status: &Status,
        native: bool,
        pins: &[String],
    ) -> SlashOutcome {
        if !self.open {
            return SlashOutcome::Unused;
        }
        if mods.ctrl || mods.alt {
            return SlashOutcome::Unused;
        }
        let entries = catalog_for(status, native, pins);
        let matches = matching_indices(&entries, if self.toolbar { "" } else { draft });
        match name {
            KeyName::Escape => {
                self.close();
                SlashOutcome::Redraw
            }
            KeyName::Up if !mods.shift => {
                self.step(matches.len(), false);
                SlashOutcome::Redraw
            }
            KeyName::Down if !mods.shift => {
                self.step(matches.len(), true);
                SlashOutcome::Redraw
            }
            KeyName::Tab if !mods.shift => {
                let typed = draft.starts_with('/') && !draft.contains(char::is_whitespace);
                if (draft.is_empty() || (typed && !self.toolbar))
                    && let Some(&idx) = matches.get(self.selected.min(matches.len().saturating_sub(1)))
                {
                    let filled = complete_entry(&entries[idx], draft);
                    self.close();
                    SlashOutcome::Fill(filled)
                } else {
                    self.close();
                    SlashOutcome::Redraw
                }
            }
            KeyName::Enter if !mods.shift => {
                if repeat {
                    return SlashOutcome::Taken;
                }
                let trimmed = draft.trim();
                let typed = draft.starts_with('/') && !draft.contains(char::is_whitespace);
                let q = commands::query(trimmed);
                let chosen = matches.get(self.selected.min(matches.len().saturating_sub(1))).map(|&i| &entries[i]);

                // Only run a command directly on Enter when the typed token is an exact match for
                // the highlighted command. Partial tokens (e.g. `/re`, `/act`) ONLY complete into
                // the box and never run — especially destructive built-ins (undo, redo, compact).
                let exact_chosen = typed && !q.is_empty() && chosen.is_some_and(|e| e.name.eq_ignore_ascii_case(q));
                if exact_chosen {
                    self.close();
                    if let Some(dispatch) = resolve_line(trimmed, status) {
                        return SlashOutcome::Dispatch(dispatch);
                    }
                    return SlashOutcome::Unused;
                }

                if let Some(entry) = chosen {
                    self.close();
                    if draft.is_empty() || (typed && !self.toolbar) {
                        return SlashOutcome::Fill(complete_entry(entry, draft));
                    }
                    // Opened via `/ …` while non-slash draft text is in the box: never overwrite
                    // the draft and never run destructive built-ins on non-exact text.
                    return match entry.kind {
                        EntryKind::Client(action) if !is_destructive_builtin(action) => {
                            SlashOutcome::Dispatch(client_dispatch(action))
                        }
                        _ => SlashOutcome::Redraw,
                    };
                }

                // Unknown `/...`: close and let Composer send as a normal prompt.
                self.close();
                SlashOutcome::Unused
            }
            _ => SlashOutcome::Unused,
        }
    }

    #[cfg(test)]
    pub fn test_bounds(&self) -> Rect {
        self.bounds
    }

    #[cfg(test)]
    pub fn test_row_rect(&self, index: usize) -> Option<Rect> {
        self.row_hits.iter().find_map(|(r, i)| (*i == index).then_some(*r))
    }

    #[cfg(test)]
    pub fn test_star_rect(&self, index: usize) -> Option<Rect> {
        self.star_hits.iter().find_map(|(r, i)| (*i == index).then_some(*r))
    }
}

fn is_destructive_builtin(action: ClientAction) -> bool {
    matches!(action, ClientAction::Compact | ClientAction::Undo | ClientAction::Redo)
}

fn complete_entry(entry: &SlashEntry, draft: &str) -> String {
    match entry.kind {
        EntryKind::Server => commands::fill(&entry.name, draft),
        EntryKind::Client(_) => format!("/{}", entry.name),
    }
}

fn client_dispatch(action: ClientAction) -> SlashDispatch {
    match action {
        ClientAction::Compact => SlashDispatch::Compact,
        ClientAction::Undo => SlashDispatch::Undo,
        ClientAction::Redo => SlashDispatch::Redo,
        ClientAction::Model => SlashDispatch::OpenModelPicker,
        ClientAction::Agent => SlashDispatch::OpenAgentPicker,
        ClientAction::Sessions => SlashDispatch::OpenSessions,
        ClientAction::Terminal => SlashDispatch::OpenTerminal,
    }
}
