//! OpenCode `/` command menu and dispatch, reusing Claude Chat's slash query/fill helpers
//! (`crate::view::chat::commands`) and popup look (`view/chat/composer.rs`).

use mdshared_ui::cursor::Cursor;
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::host::Button;
use mdshared_ui::keys::{KeyName, Mods};
use mdshared_ui::theme::Palette;

use crate::opencode_chat::types::{LinkState, ModelRef, Status};
use crate::view::chat::commands;

const PICKER_HEADER: f32 = 22.0;
const PICKER_ROW: f32 = 25.0;
const MAX_VISIBLE_ROWS: usize = 8;
const POPUP_GAP: f32 = 4.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ClientAction {
    Compact,
    Clear,
    New,
    Context,
    Permissions,
    Goal,
    Tasks,
    Effort,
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
    Clear,
    OpenContext,
    Permissions(Option<String>),
    Goal(Option<String>),
    OpenTasks,
    Effort(Option<String>),
    Undo,
    Redo,
    Model(Option<String>),
    ModelPicked(ModelRef),
    OpenAgentPicker,
    OpenSessions,
    OpenTerminal,
    ServerCommand { name: String, text: String, raw: String },
}

/// Result of resolving a submitted line against the slash catalogue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SlashResolution {
    NotCommand,
    Dispatch(SlashDispatch),
    Invalid(String),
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

const OPENCODE_DEFAULT_COMMANDS: &[&str] = &["compact", "undo", "redo", "model", "agent", "sessions", "terminal"];

const BUILTIN_CLIENT_COMMANDS: &[(&str, &str, ClientAction)] = &[
    ("compact", "Compact conversation history", ClientAction::Compact),
    ("clear", "Start a fresh conversation", ClientAction::Clear),
    ("new", "Start a fresh conversation", ClientAction::New),
    ("context", "Show context usage", ClientAction::Context),
    ("permissions", "Choose permission mode", ClientAction::Permissions),
    ("goal", "Set or edit a goal for this tab", ClientAction::Goal),
    ("tasks", "Show the Tasks panel", ClientAction::Tasks),
    ("effort", "Set reasoning effort", ClientAction::Effort),
    ("undo", "Undo last message and restore files", ClientAction::Undo),
    ("redo", "Redo last undone message", ClientAction::Redo),
    ("model", "Choose model", ClientAction::Model),
    ("agent", "Choose agent", ClientAction::Agent),
    ("sessions", "Find or start a project session", ClientAction::Sessions),
    ("terminal", "Open session in terminal", ClientAction::Terminal),
];

/// Whether the chat answers built-in command `name` (OpenCode answers its original 7; native tabs
/// answer what `status.client_commands` lists).
fn answers(status: &Status, name: &str) -> bool {
    match status.client_commands {
        Some(names) => names.contains(&name),
        None => OPENCODE_DEFAULT_COMMANDS.contains(&name),
    }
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
        let clashes =
            BUILTIN_CLIENT_COMMANDS.iter().any(|(b, _, _)| b.eq_ignore_ascii_case(&cmd.name) && answers(status, b));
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
    match resolve_line_for(draft, status, false) {
        SlashResolution::Dispatch(d) => Some(d),
        SlashResolution::NotCommand | SlashResolution::Invalid(_) => None,
    }
}

/// Resolves a submitted draft for either OpenCode (`native == false`) or a native agent tab
/// (`native == true`). In native mode, built-ins accept arguments where supported, a leading space
/// before `/` escapes literal text, real filesystem paths pass through, and malformed or unknown
/// `/command` lines return [`SlashResolution::Invalid`] instead of falling through to the model.
pub(super) fn resolve_line_for(draft: &str, status: &Status, native: bool) -> SlashResolution {
    if native {
        // Leading whitespace before `/` is the explicit escape to send literal text.
        if draft.starts_with(char::is_whitespace) {
            return SlashResolution::NotCommand;
        }
        let trimmed = draft.trim_end();
        let Some(rest) = trimmed.strip_prefix('/') else {
            return SlashResolution::NotCommand;
        };
        if rest.is_empty() {
            return SlashResolution::Invalid(
                "Type a command name after /, or start with a space to send \"/\" as text.".into(),
            );
        }
        if rest.starts_with(char::is_whitespace) {
            let after = rest.trim_start();
            let word = after.split_whitespace().next().unwrap_or("");
            let msg = if word.is_empty() {
                "Type a command name after /, or start with a space before / to send it as text.".into()
            } else {
                format!("Remove the space after / to run /{word}, or start with a space before / to send it as text.")
            };
            return SlashResolution::Invalid(msg);
        }
        let split = rest.find(char::is_whitespace);
        let (raw_name, raw_args) = match split {
            Some(idx) => (&rest[..idx], rest[idx..].trim()),
            None => (rest, ""),
        };
        if let Some((head, tail)) = raw_name.split_once('/') {
            if head.is_empty() {
                return SlashResolution::NotCommand;
            }
            let head_lookup = if head.eq_ignore_ascii_case("reset") { "clear" } else { head };
            let known_builtin = BUILTIN_CLIENT_COMMANDS
                .iter()
                .any(|(name, _, _)| head_lookup.eq_ignore_ascii_case(name) && answers(status, name));
            let known_server = status.commands.iter().any(|c| c.name.eq_ignore_ascii_case(head));
            if known_builtin || known_server {
                let msg = if tail.is_empty() {
                    format!("Remove the trailing / to run /{head}, or start with a space to send it as text.")
                } else {
                    format!(
                        "Use a space instead of / (for example: /{head} {tail}), or start with a space to send it as text."
                    )
                };
                return SlashResolution::Invalid(msg);
            }
            // Real path starting with `/` (e.g. `/usr/local/bin/foo`, `/tmp/report.txt`).
            return SlashResolution::NotCommand;
        }
        let lookup_name = if raw_name.eq_ignore_ascii_case("reset") { "clear" } else { raw_name };
        for &(name, _, action) in BUILTIN_CLIENT_COMMANDS {
            if lookup_name.eq_ignore_ascii_case(name) && answers(status, name) {
                let takes_args = matches!(
                    action,
                    ClientAction::Model | ClientAction::Effort | ClientAction::Permissions | ClientAction::Goal
                );
                if !raw_args.is_empty() && !takes_args {
                    return SlashResolution::Invalid(format!(
                        "/{name} does not take arguments. Remove the extra text or add a space before / to send as text."
                    ));
                }
                let arg = (!raw_args.is_empty()).then(|| raw_args.to_owned());
                return SlashResolution::Dispatch(client_dispatch(action, arg));
            }
        }
        if let Some(cmd) = status.commands.iter().find(|c| c.name.eq_ignore_ascii_case(raw_name)) {
            return SlashResolution::Dispatch(SlashDispatch::ServerCommand {
                name: cmd.name.clone(),
                text: raw_args.to_owned(),
                raw: trimmed.to_owned(),
            });
        }
        let entries = catalog_for(status, true, &[]);
        let suggestion = closest_command(raw_name, &entries);
        let msg = match suggestion {
            Some(best) => {
                format!("Unknown command \"/{raw_name}\". Did you mean /{best}? Type / to see available commands.")
            }
            None => format!(
                "Unknown command \"/{raw_name}\". Type / to see available commands, or start with a space to send it as text."
            ),
        };
        return SlashResolution::Invalid(msg);
    }

    let trimmed = draft.trim();
    let Some(rest) = trimmed.strip_prefix('/') else {
        return SlashResolution::NotCommand;
    };
    if rest.is_empty() {
        return SlashResolution::NotCommand;
    }
    let split = rest.find(char::is_whitespace);
    let (raw_name, raw_args) = match split {
        Some(idx) => (&rest[..idx], rest[idx..].trim()),
        None => (rest, ""),
    };
    if raw_name.is_empty() || raw_name.contains('/') {
        return SlashResolution::NotCommand;
    }
    for &(name, _, action) in BUILTIN_CLIENT_COMMANDS {
        if raw_name.eq_ignore_ascii_case(name) && answers(status, name) {
            if !raw_args.is_empty() {
                return SlashResolution::NotCommand;
            }
            return SlashResolution::Dispatch(client_dispatch(action, None));
        }
    }
    if let Some(cmd) = status.commands.iter().find(|c| c.name.eq_ignore_ascii_case(raw_name)) {
        return SlashResolution::Dispatch(SlashDispatch::ServerCommand {
            name: cmd.name.clone(),
            text: raw_args.to_owned(),
            raw: trimmed.to_owned(),
        });
    }
    SlashResolution::NotCommand
}

fn closest_command(typed: &str, entries: &[SlashEntry]) -> Option<String> {
    let q = typed.to_ascii_lowercase();
    let mut best: Option<(usize, &str)> = None;
    for entry in entries {
        let cand = entry.name.to_ascii_lowercase();
        let dist = edit_distance(&q, &cand);
        let max_dist = if q.len() <= 3 { 1 } else { 2 };
        if (dist <= max_dist || cand.starts_with(&q)) && best.is_none_or(|(d, _)| dist < d) {
            best = Some((dist, entry.name.as_str()));
        }
    }
    best.map(|(_, name)| name.to_owned())
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ArgValue {
    Text(String),
    Model(ModelRef),
}

#[derive(Default)]
pub(super) struct SlashMenu {
    pub open: bool,
    toolbar: bool,
    selected: usize,
    moved: bool,
    hover: Option<usize>,
    hover_star: Option<usize>,
    hover_arg: Option<(usize, usize)>,
    pressed: Option<usize>,
    pressed_star: Option<usize>,
    /// What the held shortcut stands for: a refresh can put another one in its place.
    pressed_arg: Option<(ClientAction, ArgValue)>,
    bounds: Rect,
    row_hits: Vec<(Rect, usize)>,
    star_hits: Vec<(Rect, usize)>,
    arg_hits: Vec<(Rect, usize, usize, ClientAction, ArgValue)>,
}

impl SlashMenu {
    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn is_toolbar(&self) -> bool {
        self.toolbar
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
        self.hover_arg = None;
        self.pressed = None;
        self.pressed_star = None;
        self.pressed_arg = None;
        self.bounds = Rect::default();
        self.row_hits.clear();
        self.star_hits.clear();
        self.arg_hits.clear();
    }

    pub fn cancel(&mut self) -> bool {
        let had = self.pressed.take().is_some();
        let had_star = self.pressed_star.take().is_some();
        self.pressed_arg.take().is_some() || had_star || had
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
        if self.hit_arg(x, y).is_some() || self.hit_star(x, y).is_some() || self.hit_row(x, y).is_some() {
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

    fn hit_arg(&self, x: f32, y: f32) -> Option<(usize, usize)> {
        self.arg_hits.iter().rev().find(|(r, _, _, _, _)| r.contains(x, y)).map(|(_, n, k, _, _)| (*n, *k))
    }

    fn arg_at(&self, x: f32, y: f32) -> Option<(ClientAction, ArgValue)> {
        self.arg_hits.iter().rev().find(|(r, ..)| r.contains(x, y)).map(|(.., action, value)| (*action, value.clone()))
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
        sandbox_available: bool,
    ) {
        self.row_hits.clear();
        self.star_hits.clear();
        self.arg_hits.clear();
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
            if native { "Commands · loading…" } else { "Commands · loading from OpenCode…" }
        } else {
            "Commands · ↑↓ choose · Tab/Enter completes · Enter on exact name runs"
        };
        p.text(Face::Ui, 11.0, r.x + 10.0, r.y + 11.0, heading, pal.muted, (r.w - 20.0).max(0.0));

        if matches.is_empty() {
            let empty_msg = if native {
                "No matching command. Fix the name or press Esc."
            } else {
                "No matching commands. Enter sends as a message."
            };
            p.text(
                Face::Ui,
                12.0,
                r.x + 10.0,
                r.y + PICKER_HEADER + PICKER_ROW / 2.0,
                empty_msg,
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
            if native && let EntryKind::Client(action) = entry.kind {
                let choices = native_arg_choices(action, status, sandbox_available);
                for (k, (label, value)) in choices.into_iter().enumerate().rev() {
                    let w = (p.measure(Face::Semibold, 11.0, &label) + 12.0).max(33.0);
                    if right - w <= row.x + 160.0 {
                        break;
                    }
                    right -= w;
                    let btn = Rect::new(right, row.y + 2.0, w, row.h - 4.0);
                    crate::view::chat::paint::button(p, pal, btn, &label, self.hover_arg == Some((n, k)), false);
                    self.arg_hits.push((btn, n, k, action, value));
                    right -= 4.0;
                }
            }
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
            let hit_rect = if native { Rect::new(x - 5.0, row.y, (right - (x - 5.0)).max(0.0), row.h) } else { row };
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
        let prev_arg = self.hover_arg;
        self.hover_arg = self.hit_arg(x, y);
        self.hover_star = if self.hover_arg.is_some() { None } else { self.hit_star(x, y) };
        self.hover = if self.hover_arg.is_some() || self.hover_star.is_some() { None } else { self.hit_row(x, y) };
        if self.hover != prev || self.hover_star != prev_star || self.hover_arg != prev_arg {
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
            if let Some(arg) = self.arg_at(x, y) {
                self.pressed_arg = Some(arg);
                self.pressed_star = None;
                self.pressed = None;
                return SlashOutcome::Redraw;
            }
            self.pressed_arg = None;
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
        if let Some(pressed) = self.pressed_arg.take() {
            if button == Button::Left && self.arg_at(x, y).as_ref() == Some(&pressed) {
                let (action, value) = pressed;
                self.close();
                return SlashOutcome::Dispatch(match value {
                    ArgValue::Text(arg) => client_dispatch(action, Some(arg)),
                    ArgValue::Model(model) => SlashDispatch::ModelPicked(model),
                });
            }
            return SlashOutcome::Redraw;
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
                    SlashOutcome::Dispatch(client_dispatch(action, None))
                } else if draft.is_empty() || (typed && !self.toolbar) {
                    SlashOutcome::Fill(complete_entry(entry, draft))
                } else {
                    SlashOutcome::Redraw
                }
            }
            EntryKind::Client(action) => SlashOutcome::Dispatch(client_dispatch(action, None)),
            EntryKind::Server => {
                if draft.is_empty() || (typed && !self.toolbar) {
                    SlashOutcome::Fill(complete_entry(entry, draft))
                } else {
                    SlashOutcome::Redraw
                }
            }
        }
    }

    pub fn wheel(
        &mut self,
        pos: (f32, f32),
        dy: f32,
        draft: &str,
        status: &Status,
        native: bool,
        pins: &[String],
    ) -> SlashOutcome {
        if !self.contains(pos.0, pos.1) {
            return SlashOutcome::Unused;
        }
        // A sideways turn moves nothing.
        if dy == 0.0 {
            return SlashOutcome::Redraw;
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
            // Nothing to choose from, as for a path: the keys are the message box's.
            KeyName::Up | KeyName::Down if !mods.shift && !self.toolbar && matches.is_empty() => {
                self.close();
                SlashOutcome::Unused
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
                    if let SlashResolution::Dispatch(dispatch) = resolve_line_for(trimmed, status, native) {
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
                            SlashOutcome::Dispatch(client_dispatch(action, None))
                        }
                        _ => SlashOutcome::Redraw,
                    };
                }

                // Unknown `/...`: close and let Composer handle (OpenCode sends as text; native refuses).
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

    #[cfg(test)]
    pub fn test_arg_rect(&self, row: usize, arg_index: usize) -> Option<Rect> {
        self.arg_hits.iter().find_map(|(r, n, k, _, _)| (*n == row && *k == arg_index).then_some(*r))
    }
}

fn native_arg_choices(action: ClientAction, status: &Status, sandbox_available: bool) -> Vec<(String, ArgValue)> {
    match action {
        ClientAction::Effort => super::composer::current_model_variants(status)
            .iter()
            .take(5)
            .map(|v| (v.clone(), ArgValue::Text(v.clone())))
            .collect(),
        ClientAction::Model => {
            let short_of =
                |m: &crate::opencode_chat::types::ModelInfo| super::composer::short_model_name(&m.id, &m.name);
            super::composer::picker_models(status)
                .take(4)
                .map(|m| {
                    let short = short_of(m);
                    let duplicate = super::composer::picker_models(status).any(|other| {
                        other.provider != m.provider
                            && (other.id.eq_ignore_ascii_case(&m.id) || short_of(other).eq_ignore_ascii_case(&short))
                    });
                    let label = if duplicate { format!("{} · {short}", m.provider) } else { short };
                    (label, ArgValue::Model(super::composer::model_with_effort(status, m)))
                })
                .collect()
        }
        ClientAction::Permissions => {
            let mut list = vec![
                ("ask".into(), ArgValue::Text("ask".into())),
                ("edits".into(), ArgValue::Text("edits".into())),
                ("open".into(), ArgValue::Text("open".into())),
            ];
            if sandbox_available {
                list.push(("sandbox".into(), ArgValue::Text("sandbox".into())));
            }
            list
        }
        _ => Vec::new(),
    }
}

fn is_destructive_builtin(action: ClientAction) -> bool {
    matches!(
        action,
        ClientAction::Compact | ClientAction::Clear | ClientAction::New | ClientAction::Undo | ClientAction::Redo
    )
}

fn complete_entry(entry: &SlashEntry, draft: &str) -> String {
    match entry.kind {
        EntryKind::Server => commands::fill(&entry.name, draft),
        EntryKind::Client(
            ClientAction::Model | ClientAction::Effort | ClientAction::Permissions | ClientAction::Goal,
        ) => commands::fill(&entry.name, draft),
        EntryKind::Client(_) => format!("/{}", entry.name),
    }
}

fn client_dispatch(action: ClientAction, arg: Option<String>) -> SlashDispatch {
    match action {
        ClientAction::Compact => SlashDispatch::Compact,
        ClientAction::Clear | ClientAction::New => SlashDispatch::Clear,
        ClientAction::Context => SlashDispatch::OpenContext,
        ClientAction::Permissions => SlashDispatch::Permissions(arg),
        ClientAction::Goal => SlashDispatch::Goal(arg),
        ClientAction::Tasks => SlashDispatch::OpenTasks,
        ClientAction::Effort => SlashDispatch::Effort(arg),
        ClientAction::Undo => SlashDispatch::Undo,
        ClientAction::Redo => SlashDispatch::Redo,
        ClientAction::Model => SlashDispatch::Model(arg),
        ClientAction::Agent => SlashDispatch::OpenAgentPicker,
        ClientAction::Sessions => SlashDispatch::OpenSessions,
        ClientAction::Terminal => SlashDispatch::OpenTerminal,
    }
}

#[cfg(test)]
mod model_choice_tests {
    use super::*;
    use crate::opencode_chat::types::ModelInfo;

    #[test]
    fn a_shortened_name_keeps_its_whole_version_and_its_backend() {
        let model = |id: &str, name: &str| ModelInfo {
            note: None,
            provider: "gw".into(),
            id: id.into(),
            name: name.into(),
            variants: Vec::new(),
            default_variant: None,
            hidden_alias: false,
            images: None,
        };
        let status = Status {
            models: vec![
                model("claude-opus-5-5", "claude-opus-5-5 · Claude"),
                model("claude-opus-5-1", "claude-opus-5-1 · Antigravity"),
                model("named-gpt", "named-gpt · Codex"),
                model("claude-sonnet-5-5", "claude-sonnet-5-5"),
            ],
            ..Status::default()
        };
        let labels: Vec<_> =
            native_arg_choices(ClientAction::Model, &status, false).into_iter().map(|(label, _)| label).collect();
        assert_eq!(labels, ["Opus 5.5 · Claude", "Opus 5.1 · Antigravity", "named-gpt · Codex", "Sonnet 5.5"]);
    }
}

#[cfg(test)]
mod wheel_tests {
    use super::*;

    #[test]
    fn a_sideways_wheel_keeps_the_chosen_command() {
        let mut menu = SlashMenu::default();
        menu.sync_from_draft("/");
        menu.bounds = Rect::new(0.0, 0.0, 100.0, 100.0);
        let status = Status { client_commands: Some(crate::native_chat::CLIENT_COMMANDS), ..Status::default() };
        let mut turn = |dy: f32| {
            menu.wheel((50.0, 50.0), dy, "/", &status, true, &[]);
            menu.selected
        };
        turn(-40.0);
        let chosen = turn(-40.0);
        assert!(chosen > 0);
        assert_eq!(turn(0.0), chosen);
    }
}
