//! An effort level chosen in Chat applies to this session only (owner, 2026-12-02: "Chat's effort
//! choices apply to this session only"). Claude Code 2.1.333 saves a typed `/effort <level>` as
//! the account's default for new sessions ("saved as your default for new sessions", writing
//! `effortLevel` into the account's `settings.json`); its `/effort` panel sets the level for the
//! session with `s` ("Set effort level to high (this session only)", nothing written; recorded
//! 2026-12-02, `effort-session`). So Chat types `/effort` itself once the gate lets a command go
//! (as any command: echoed, then entered), moves the panel's marker one level per Left or Right
//! while reading the screen, presses `s` once the marker is at the level, and waits for Claude
//! Code's reply. Anything else closes the panel with Esc, changes nothing, and says why.
//!
//! A JSON tab needs none of this: in print mode a typed `/effort <level>` is answered "(this
//! session only)" (recorded with 2.1.333, fixture `commands`), so it goes as text there.
use std::time::{Duration, Instant};

use mdshared_term::{Key, Mods, Screen};

use super::{Intent, blocked, local_reports};
use crate::state::AppState;
use crate::tabs::Tab;
use crate::view::chat::commands::EFFORT;
use crate::view::chat::question::panel_key;
use crate::view::chat::question::screens::{effort_panel, effort_panel_shown};

/// How long `/effort` may wait for the gate (a prompt that settles, another command still going),
/// the panel to open once it was entered, a press to move the marker, and the reply once `s` went.
const QUEUE_WAIT: Duration = Duration::from_secs(10);
const OPEN_WAIT: Duration = Duration::from_secs(8);
const STEP_WAIT: Duration = Duration::from_secs(3);
/// More presses than the panel has levels: something else moves the marker.
const MAX_PRESSES: u8 = 8;

const SESSION: &[u8] = b"s";
const ESC: &[u8] = b"\x1b";

/// No panel Chat can read, and nothing on the screen like one: it may not have opened, or look
/// otherwise. Nothing is pressed (Esc could act on another screen).
pub(in crate::view::chat) const UNREADABLE: &str = "Chat could not read Claude Code's effort panel. If it is open in the terminal, press Esc there; nothing was changed.";
/// Something with the panel's title or footer that Chat cannot read: closed with Esc.
pub(in crate::view::chat) const UNREADABLE_CLOSED: &str =
    "Chat could not read Claude Code's effort panel, so it was closed without a change.";
pub(in crate::view::chat) const NO_SESSION_KEY: &str =
    "Claude Code's effort panel offered no choice for this session only, so it was closed without a change.";
pub(in crate::view::chat) const NOT_MOVED: &str =
    "The effort could not be moved in Claude Code's panel, so it was closed without a change.";
pub(in crate::view::chat) const NOT_CONFIRMED: &str =
    "Claude Code did not confirm the effort for this session. Check the terminal.";
pub(in crate::view::chat) const ESC_REFUSED: &str =
    "Chat could not close Claude Code's effort panel. Press Esc in the terminal; nothing was changed.";
/// `/effort <word>` for a word the panel has no level for (`auto`, say): typed, Claude Code would
/// save it as the account's default for new sessions.
pub(in crate::view::chat) const SAVES_DEFAULT: &str = "That /effort would change the account's default for new sessions. Choose a level from the Effort menu, which sets it for this session only.";
/// `/effort <level>` with attachments, which it would take as its argument.
pub(in crate::view::chat) const NO_ATTACHMENTS: &str =
    "/effort takes no attachments. Remove them to set the effort for this session.";
pub(in crate::view::chat) const IN_PROGRESS: &str = "An effort change is already on its way to Claude Code.";

/// A level being set in the panel: its index in `EFFORT`, where it stands, until when.
#[derive(Clone, Debug)]
pub(in crate::view::chat) struct EffortStep {
    level: usize,
    stage: Stage,
    due: Instant,
    presses: u8,
    /// Where the marker was when the last arrow went: the next waits for it to move.
    pressed: Option<usize>,
    /// The replies on screen when `s` went: the confirmation is a new one.
    baseline: Vec<(u64, String)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// `/effort` is still to be typed: the step types it once the gate lets a command go (never
    /// parked in the gate's own command wait, which the step's lock would then refuse).
    Queued,
    /// `/effort` was typed; its echo, Enter and the panel are waited for.
    Opening,
    /// An arrow went; the marker is waited for.
    Moving,
    /// `s` went; Claude Code's reply is waited for.
    Applying,
    /// Ending with this notice once the window takes writes again: the panel still shows and
    /// Esc closes it first.
    Closing(&'static str),
}

impl EffortStep {
    pub(in crate::view::chat) fn due(&self) -> Instant {
        self.due
    }

    /// The step holds the box and the gate (it counts in `waiting` and `locked`): from the moment
    /// `/effort` was typed. A queued step does not: it waits behind the gate's own parked command
    /// and the queue, and the box stays free for typing (review of 2026-12-02).
    pub(in crate::view::chat) fn holds(&self) -> bool {
        self.stage != Stage::Queued
    }

    /// What the box says while it waits.
    pub(in crate::view::chat) fn notice(&self) -> &'static str {
        match self.stage {
            Stage::Queued => "Waiting for Claude Code's prompt to set the effort for this session…",
            Stage::Closing(_) => "Closing Claude Code's effort panel…",
            _ => "Setting the effort for this session in Claude Code's panel…",
        }
    }
}

/// `/effort <level>` typed in Chat's box or filled from its choices: the level. The command's
/// name in any case, the words split on any whitespace, as Claude Code reads them.
pub(in crate::view::chat) fn level_line(line: &str) -> Option<&'static str> {
    let mut words = line.split_whitespace();
    let (name, arg) = (words.next()?, words.next()?);
    (name.eq_ignore_ascii_case("/effort") && words.next().is_none()).then_some(())?;
    EFFORT.iter().copied().find(|level| arg.eq_ignore_ascii_case(level))
}

/// `/effort <word>` from Chat's box that is neither a level of the panel (`level_line`) nor Claude
/// Code's own session switches (`/effort ultracode [on|off]`, `/effort` alone, its panel): in a
/// terminal tab it would save the account's default (`/effort auto` clears it), so it is refused.
pub(in crate::view::chat) fn saves_default(line: &str) -> bool {
    let mut words = line.split_whitespace();
    if !words.next().is_some_and(|name| name.eq_ignore_ascii_case("/effort")) {
        return false;
    }
    let rest: Vec<&str> = words.collect();
    !rest.is_empty() && level_line(line).is_none() && !super::report::ultracode_args(&rest.join(" "))
}

/// Claude Code's reply to `s` at `level` (2.1.333): "Set effort level to high (this session
/// only): …"; and "Kept effort level as high" when it was already there.
fn confirms(line: &str, level: &str) -> bool {
    let set = line.strip_prefix("Set effort level to ").and_then(|rest| rest.strip_prefix(level));
    set.is_some_and(|rest| rest.starts_with(" (this session only)"))
        || line.strip_prefix("Kept effort level as ").and_then(|rest| rest.strip_prefix(level)).is_some()
}

/// One Left or Right as the terminal's modes want it encoded.
fn arrow(right: bool, screen: &Screen) -> Vec<u8> {
    let key = if right { Key::Right } else { Key::Left };
    mdshared_term::input::encode_key(key, Mods::NONE, &screen.modes())
}

impl AppState {
    /// An effort level for this session only: from the effort menu, or `/effort <level>` sent from
    /// the box (`from_editor`). The step types `/effort` itself once the gate lets it (`advance`).
    pub(in crate::view::chat) fn chat_effort(tab: &mut Tab, now: Instant, level: &'static str, from_editor: bool) {
        if tab.stream.is_some() {
            return crate::view::chat::stream::slash(tab, now, &format!("/effort {level}"), from_editor);
        }
        let Some(index) = EFFORT.iter().position(|l| *l == level) else { return };
        let Some(pane) = tab.pane.as_mut() else { return };
        let chat = &mut pane.chat;
        if chat.effort_step.is_some() {
            return chat.refused(IN_PROGRESS, None);
        }
        if from_editor {
            // The line goes this way: off the box (and out of the queue, when it was the queued
            // draft). Nothing else of the chat is touched, its notice included.
            chat.editor.set(String::new());
            chat.editor.clear_history();
            chat.commands.open = false;
            chat.recall.end();
            chat.queue = None;
        }
        chat.effort_step = Some(EffortStep {
            level: index,
            stage: Stage::Queued,
            due: now + QUEUE_WAIT,
            presses: 0,
            pressed: None,
            baseline: Vec::new(),
        });
    }
}

/// Moves a level being set one step on; true when anything changed. `may_write`: the window
/// takes writes now (a step that cannot write waits, and its deadline decides).
pub(super) fn advance(tab: &mut Tab, now: Instant, may_write: bool) -> bool {
    let Some(step) = tab.pane.as_ref().and_then(|pane| pane.chat.effort_step.clone()) else { return false };
    let keep = |tab: &mut Tab, step: EffortStep| tab.pane.as_mut().unwrap().chat.effort_step = Some(step);
    match step.stage {
        Stage::Queued => queued(tab, step, now, may_write),
        Stage::Closing(why) => {
            if !may_write {
                return false;
            }
            close(tab, why);
            true
        }
        Stage::Opening | Stage::Moving => {
            let chat = &tab.pane.as_ref().unwrap().chat;
            // `/effort` still waits for its echo or its Enter: the panel has time.
            if step.stage == Stage::Opening && (chat.staging.echo.is_some() || chat.staging.command.is_some()) {
                keep(tab, EffortStep { due: now + OPEN_WAIT, ..step });
                return false;
            }
            let Some(panel) = effort_panel(&tab.term.screen) else {
                if now >= step.due {
                    let why = if effort_panel_shown(&tab.term.screen) { UNREADABLE_CLOSED } else { UNREADABLE };
                    fail(tab, why, may_write);
                    return true;
                }
                return false;
            };
            if !panel.session_key {
                fail(tab, NO_SESSION_KEY, may_write);
                return true;
            }
            let waiting = step.pressed == Some(panel.at);
            if waiting && now < step.due || !may_write {
                return false; // The last press is not shown yet, or no key may go now.
            }
            if waiting || step.presses >= MAX_PRESSES {
                fail(tab, NOT_MOVED, may_write);
                return true;
            }
            if panel.at == step.level {
                let baseline = local_reports(&tab.term.screen);
                if let Err(why) = panel_key(tab, SESSION) {
                    fail(tab, why, may_write);
                    return true;
                }
                keep(tab, EffortStep { stage: Stage::Applying, due: now + STEP_WAIT, baseline, ..step });
                return true;
            }
            let key = arrow(step.level > panel.at, &tab.term.screen);
            if let Err(why) = panel_key(tab, &key) {
                fail(tab, why, may_write);
                return true;
            }
            let presses = step.presses + 1;
            keep(
                tab,
                EffortStep { stage: Stage::Moving, due: now + STEP_WAIT, presses, pressed: Some(panel.at), ..step },
            );
            true
        }
        Stage::Applying => {
            let level = EFFORT[step.level];
            let reply = effort_panel(&tab.term.screen).is_none()
                && local_reports(&tab.term.screen)
                    .iter()
                    .filter(|report| !step.baseline.contains(report))
                    .any(|(_, line)| confirms(line, level));
            let chat = &mut tab.pane.as_mut().unwrap().chat;
            if reply {
                chat.effort_step = None;
                chat.cli_report.effort = Some(level);
                return true;
            }
            if now >= step.due {
                fail(tab, NOT_CONFIRMED, may_write);
                return true;
            }
            false
        }
    }
}

/// `/effort` still to be typed. The step waits behind whatever else of the chat goes first: a
/// command the gate parked for a settling prompt, a queued message, any send or command still
/// going, a command's reply still being read, a running turn; its deadline runs only while none of
/// these holds it and the gate still refuses (a screen it cannot read). Then `/effort` goes through
/// the gate as any command. A line the gate would park after all is taken back and tried again,
/// and a notice of someone else's in the box is left as it was.
fn queued(tab: &mut Tab, step: EffortStep, now: Instant, may_write: bool) -> bool {
    let chat = &tab.pane.as_ref().unwrap().chat;
    let behind = chat.staging.command.is_some()
        || chat.queue.is_some()
        || chat.locked()
        || chat.cli_report.tracking
        || chat.last_gate == Some(crate::view::chat::Gate::Running);
    let keep = |tab: &mut Tab, step: EffortStep| tab.pane.as_mut().unwrap().chat.effort_step = Some(step);
    if behind || !may_write {
        keep(tab, EffortStep { due: now + QUEUE_WAIT, ..step });
        return false;
    }
    if let Some(why) = blocked(tab, now, Intent::Slash) {
        if now >= step.due {
            let chat = &mut tab.pane.as_mut().unwrap().chat;
            chat.effort_step = None;
            chat.refused(why, None);
            return true;
        }
        keep(tab, step);
        return false;
    }
    let before = tab.pane.as_ref().unwrap().chat.error;
    AppState::submit_slash(tab, now, "/effort", false);
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    if chat.take_parked_command() {
        // The prompt went busy in between: not typed, tried again.
        chat.error = before;
        chat.effort_step = Some(step);
        return false;
    }
    if chat.error.is_some() && chat.error != before {
        return true; // Refused by the gate, and said: nothing was typed.
    }
    // A notice that was up before (a refused command of the user's, say) stays.
    if chat.error.is_none() {
        chat.error = before;
    }
    chat.effort_step = Some(EffortStep { stage: Stage::Opening, due: now + OPEN_WAIT, ..step });
    true
}

/// Ends the step with `why`. A panel still on the screen is closed with Esc first; when no key may
/// go now, the step waits to close it (`Closing`) rather than leave it open.
fn fail(tab: &mut Tab, why: &'static str, may_write: bool) {
    if !may_write && effort_panel_shown(&tab.term.screen) {
        let chat = &mut tab.pane.as_mut().unwrap().chat;
        if let Some(step) = chat.effort_step.take() {
            chat.effort_step = Some(EffortStep { stage: Stage::Closing(why), ..step });
        }
        return;
    }
    close(tab, why);
}

fn close(tab: &mut Tab, why: &'static str) {
    // An Esc the screen refuses (a dialog came over it, the terminal ended) leaves the panel
    // open: then the box says so, not that it was closed.
    let refused = effort_panel_shown(&tab.term.screen) && panel_key(tab, ESC).is_err();
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    chat.effort_step = None;
    chat.refused(if refused { ESC_REFUSED } else { why }, None);
}

#[cfg(test)]
mod tests;
