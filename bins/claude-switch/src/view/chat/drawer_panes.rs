//! Split panes in Chat's layout (designed 2026-11-28): the drawer of a split tab shows one pane
//! at a time, picked in a switcher in its header, "Claude · Shell 1 · Shell 2". Keys, paste,
//! the mouse and find in the drawer go to the pane it shows; only pane 0's input counts for
//! Chat, whose gate, cards and screen readers keep reading `Tab::term` whatever the drawer shows.
//!
//! Two rules keep a shell out of Claude's way. Whatever is about Claude Code (a question, a
//! permission, a menu, the shell manager, Press Enter, Stop, a failed card) shows Claude's
//! terminal again first, and a drawer always opens on it; going back from a shell lets go of
//! the keyboard, so keys typed for the shell never land on Claude Code's prompt. And a shell is
//! never resized to the drawer: `Screen::resize` cuts lines and never brings them back (toolkit
//! item 23, no reflow at pin 4969c96), so the shell keeps its pane's size and the drawer is a
//! window on it, following the cursor and scrolled sideways with Shift+wheel.

use std::time::Instant;

use mdshared_term::Screen;
use mdshared_ui::gfx::{Face, Painter, Rect};
use mdshared_ui::termview::Metrics;
use mdshared_ui::theme::Palette;

use super::{Chat, Control, Drawer, Reason};
use crate::panes::{MAIN, PaneId};
use crate::state::{AppState, Target};
use crate::tabs::Tab;

/// Said once a key typed for a shell was swallowed after Claude Code took the drawer back.
pub(super) const SHELL_KEYS_HELD: &str =
    "Claude Code took the terminal back from the shell: what you typed went nowhere. Click to type here.";

/// The switcher's text size, the drawer label's.
const SIZE: f32 = 11.5;
/// A segment's padding beside its label.
const PAD: f32 = 8.0;
/// The room the drawer's own label keeps beside the switcher.
const LABEL_ROOM: f32 = 120.0;
/// A folder name longer than this many characters is cut in a label.
const NAME_CHARS: usize = 18;

impl Chat {
    /// The pane the drawer shows: the shell the user picked, only while the drawer is open by
    /// their hand and Claude Code asks for nothing; otherwise the tab's own.
    pub(crate) fn drawer_pane(&self) -> PaneId {
        if self.drawer == Drawer::Manual && !self.claude_wants_drawer() { self.drawer_pick } else { MAIN }
    }

    /// The pane picked in the switcher, whether or not the drawer shows it now.
    pub(crate) fn drawer_pick(&self) -> PaneId {
        self.drawer_pick
    }

    /// Claude Code asks for something the terminal shows (an ended program asks for nothing).
    pub(super) fn claude_wants_drawer(&self) -> bool {
        self.reason.is_some_and(|r| r != Reason::Ended)
    }

    /// The drawer shows Claude's terminal again. From a shell it lets go of the keyboard: the
    /// user's next key was meant for the shell, and on Claude Code's prompt a digit or Enter
    /// answers. Nor does the message box take it: with the keyboard in the shell, keys are held
    /// until the user clicks (`shell_keys_held`), where Enter would send the rest of a shell
    /// line to Claude. True when it was on a shell.
    pub(crate) fn drawer_back_to_claude(&mut self) -> bool {
        if self.drawer_pick == MAIN {
            return false;
        }
        if self.drawer_focus && self.drawer != Drawer::Closed {
            self.shell_keys_held.get_or_insert(false);
        }
        self.drawer_pick = MAIN;
        self.drawer_scroll_x = None;
        self.drawer_focus = false;
        true
    }

    /// A key, a text or a paste for Chat while keys typed for a shell are held: swallowed, and
    /// the composer says why. True when it was.
    pub(crate) fn hold_shell_key(&mut self) -> bool {
        match &mut self.shell_keys_held {
            Some(noted) => {
                *noted = true;
                true
            }
            None => false,
        }
    }

    /// The user clicked: Chat takes keys again.
    pub(crate) fn release_shell_keys(&mut self) {
        self.shell_keys_held = None;
    }

    /// What the composer says after a key typed for a shell was swallowed.
    pub(super) fn shell_keys_notice(&self) -> Option<&'static str> {
        (self.shell_keys_held == Some(true)).then_some(SHELL_KEYS_HELD)
    }

    /// A key went to the shell the drawer shows: its view follows the cursor again, and the
    /// keyboard does not go to Claude's terminal by itself for a moment (`keeps_keyboard`).
    pub(super) fn note_shell_input(&mut self, now: Instant) {
        self.shell_typed_at = Some(now);
        self.drawer_scroll_x = None;
    }

    /// The first column of the shown shell the user scrolled to; None follows the cursor.
    pub(crate) fn drawer_scroll_x(&self) -> Option<usize> {
        self.drawer_scroll_x
    }
}

/// The switcher's entries for a split tab, Claude's pane first and then the shells in reading
/// order. A shell is named after the folder it was started in, or "Shell n" where two share a
/// name. Empty when the tab is not split.
pub(crate) fn labels(tab: &Tab) -> Vec<(PaneId, String)> {
    if !tab.panes.is_split() {
        return Vec::new();
    }
    let shells: Vec<PaneId> = tab.panes.ids().into_iter().filter(|id| *id != MAIN).collect();
    let name = |id: PaneId| {
        let folder = tab.panes.folders.iter().find(|(p, _)| *p == id).map(|(_, f)| f);
        folder.and_then(|f| f.file_name()).map(|n| n.to_string_lossy().into_owned()).filter(|n| !n.is_empty())
    };
    let names: Vec<Option<String>> = shells.iter().map(|id| name(*id)).collect();
    let mut out = vec![(MAIN, "Claude".to_string())];
    for (i, (id, n)) in shells.iter().zip(&names).enumerate() {
        let unique = n.as_ref().is_some_and(|n| names.iter().filter(|m| m.as_ref() == Some(n)).count() == 1);
        let label = match n {
            Some(n) if unique && n != "Claude" => cut(n),
            _ => format!("Shell {}", i + 1),
        };
        out.push((*id, label));
    }
    out
}

fn cut(name: &str) -> String {
    if name.chars().count() <= NAME_CHARS {
        return name.to_string();
    }
    let head: String = name.chars().take(NAME_CHARS - 1).collect();
    format!("{head}…")
}

/// The switcher laid out at the right of the drawer's header row `grip`, ending at `right`:
/// each entry's rectangle, and whether the shells are numbered for want of room. With no room
/// even then, nothing.
pub(super) fn place(
    p: &mut Painter,
    grip: Rect,
    right: f32,
    entries: &[(PaneId, String)],
) -> (Vec<(PaneId, Rect)>, bool) {
    let room = right - grip.x - 14.0 - LABEL_ROOM;
    let widths = |labels: &[&str], p: &mut Painter| -> Vec<f32> {
        labels.iter().map(|l| (p.measure(Face::Semibold, SIZE, l) + 2.0 * PAD).ceil()).collect()
    };
    let full: Vec<&str> = entries.iter().map(|(_, l)| l.as_str()).collect();
    let short: Vec<String> =
        entries.iter().enumerate().map(|(i, (id, l))| if *id == MAIN { l.clone() } else { i.to_string() }).collect();
    let short: Vec<&str> = short.iter().map(String::as_str).collect();
    let mut w = widths(&full, p);
    let numbered = w.iter().sum::<f32>() > room;
    if numbered {
        w = widths(&short, p);
    }
    if w.iter().sum::<f32>() > room.max(0.0) {
        return (Vec::new(), numbered);
    }
    let mut x = right - w.iter().sum::<f32>();
    let placed = entries
        .iter()
        .zip(w)
        .map(|((id, _), w)| {
            let r = Rect::new(x, grip.y + 5.0, w, (grip.h - 6.0).max(0.0));
            x += w;
            (*id, r)
        })
        .collect();
    (placed, numbered)
}

/// Draws the switcher: the shown pane in a filled pill, the others plain, a shell greyed and
/// without a target while Claude Code asks for the drawer. Pushes the targets into `hits`.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw(
    p: &mut Painter,
    pal: &Palette,
    entries: &[(PaneId, String)],
    placed: &[(PaneId, Rect)],
    numbered: bool,
    shown: PaneId,
    locked: bool,
    hover: Option<Target>,
    hits: &mut Vec<(Rect, Target)>,
) {
    for (i, ((id, r), (_, label))) in placed.iter().zip(entries).enumerate() {
        let target = Target::Chat(Control::DrawerPane(*id));
        let enabled = *id == MAIN || !locked;
        let selected = *id == shown;
        let hot = enabled && hover == Some(target);
        if selected || hot {
            p.rbox(*r, 5.0, if hot { pal.hover } else { pal.on });
        }
        let colour = if selected {
            pal.accent
        } else if enabled {
            pal.text
        } else {
            pal.faint
        };
        let text = if numbered && *id != MAIN { i.to_string() } else { label.clone() };
        p.text_center(Face::Semibold, SIZE, *r, &text, colour);
        if enabled {
            hits.push((*r, target));
        }
    }
}

/// Where a shell's grid sits when the drawer shows it in `view` (the drawer's inner area): at
/// the shell's own size, moved up and left so that the cursor shows, or from the column the
/// user scrolled to (`scroll_x`). Never resized: its lines would be cut for good.
pub(crate) fn shell_grid(m: &Metrics, view: Rect, screen: &Screen, scroll_x: Option<usize>) -> Rect {
    let (shown_cols, shown_rows) = m.grid_size(view);
    let (cols, rows) = (screen.cols(), screen.rows());
    let cursor = screen.cursor();
    let x =
        scroll_x.unwrap_or_else(|| (cursor.col + 1).saturating_sub(shown_cols)).min(cols.saturating_sub(shown_cols));
    let y = (cursor.row + 1).saturating_sub(shown_rows).min(rows.saturating_sub(shown_rows));
    let at = m.cell_rect(view, y, x);
    // Half a cell over the grid, so the toolkit's whole-cell count of it is the screen's.
    Rect::new(
        view.x - (at.x - view.x),
        view.y - (at.y - view.y),
        (cols as f32 + 0.5) * m.cell_w(),
        (rows as f32 + 0.5) * m.cell_h(),
    )
}

/// The first column `grid` (from [`shell_grid`]) shows in `view`.
pub(crate) fn first_column(m: &Metrics, view: Rect, grid: Rect) -> usize {
    ((view.x - grid.x) / m.cell_w()).round().max(0.0) as usize
}

impl AppState {
    /// A click on the switcher: the drawer shows pane `id`, with the keyboard. A shell only
    /// while Claude Code asks for nothing there; programs that asked are told of the focus.
    pub(super) fn pick_drawer_pane(&mut self, id: PaneId) {
        let window_focused = self.window_focused;
        let Some(tab) = self.tabs.shown_mut() else { return };
        if tab.term_of(id).is_none() {
            return;
        }
        let Some(pane) = tab.pane.as_mut().filter(|p| p.chat.enabled) else { return };
        if id != MAIN && pane.chat.claude_wants_drawer() {
            return;
        }
        let before = tab.focused_pane();
        if let Some(t) = tab.term_of_mut(before).filter(|_| before != id) {
            t.stop_pointer();
            // One selection per tab, as between panes in the terminal layout.
            t.selection = None;
            if let Some(find) = &mut t.find {
                find.focused = false;
            }
        }
        let chat = &mut tab.pane.as_mut().unwrap().chat;
        chat.drawer_back_to_claude();
        chat.release_shell_keys();
        chat.drawer_pick = id;
        chat.drawer = Drawer::Manual;
        chat.drawer_focus = true;
        let after = tab.focused_pane();
        if window_focused && before != after {
            for (id, on) in [(before, false), (after, true)] {
                if let Some(t) = tab.term_of(id)
                    && let Some(b) = mdshared_term::input::encode_focus(on, &t.screen.modes())
                {
                    t.write(&b);
                }
            }
        }
    }

    /// Shift+wheel (or a sideways wheel) over a shell the drawer shows wider than itself
    /// scrolls it sideways. True when it was that.
    pub fn drawer_wheel_sideways(&mut self, x: f32, y: f32, dx: f32) -> bool {
        let (region, grid, Some(m)) = (self.term_region, self.term_area, self.metrics) else { return false };
        if dx == 0.0 || !region.contains(x, y) {
            return false;
        }
        let Some(tab) = self.tabs.shown_mut() else { return false };
        let Some(id) = tab.drawer_shell() else { return false };
        let view = crate::termapp::inner(region);
        let Some(t) = tab.panes.get_mut(id) else { return false };
        let most = t.screen.cols().saturating_sub(m.grid_size(view).0);
        let cols = crate::termkeys::wheel_lines(dx, &mut t.wheel_rest);
        let from = first_column(&m, view, grid) as i64;
        let to = (from - i64::from(cols)).clamp(0, most as i64) as usize;
        if let Some(pane) = tab.pane.as_mut() {
            pane.chat.drawer_scroll_x = Some(to);
        }
        true
    }
}

#[cfg(test)]
mod tests;
