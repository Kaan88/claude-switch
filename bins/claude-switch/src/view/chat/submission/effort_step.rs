//! An effort level chosen in Chat applies to this session only (owner, 2026-12-02: "Chat's effort
//! choices apply to this session only"). Claude Code 2.1.333 saves a typed `/effort <level>` as
//! the account's default for new sessions ("saved as your default for new sessions", writing
//! `effortLevel` into the account's `settings.json`); its `/effort` panel sets the level for the
//! session with `s` ("Set effort level to high (this session only)", nothing written; recorded
//! 2026-12-02, `effort-session`). So Chat opens the panel through the send gate (`/effort`, echoed
//! and entered as any command), moves its marker one level per Left or Right while reading the
//! screen, presses `s` once the marker is at the level, and waits for Claude Code's reply. Anything
//! else closes the panel with Esc, changes nothing, and says why.
//!
//! A JSON tab needs none of this: in print mode a typed `/effort <level>` is answered "(this
//! session only)" (recorded with 2.1.333, fixture `commands`), so it goes as text there.
use std::time::{Duration, Instant};

use super::local_reports;
use crate::state::AppState;
use crate::tabs::Tab;
use crate::view::chat::commands::EFFORT;
use crate::view::chat::question::panel_key;
use crate::view::chat::question::screens::effort_panel;

/// How long the panel may take to open after `/effort` was entered, a press to move the marker,
/// and the reply to come once `s` went.
const OPEN_WAIT: Duration = Duration::from_secs(8);
const STEP_WAIT: Duration = Duration::from_secs(3);
/// More presses than the panel has levels: something else moves the marker.
const MAX_PRESSES: u8 = 8;

const RIGHT: &[u8] = b"\x1b[C";
const LEFT: &[u8] = b"\x1b[D";
const SESSION: &[u8] = b"s";
const ESC: &[u8] = b"\x1b";

pub(in crate::view::chat) const NO_PANEL: &str = "Claude Code's effort panel did not open. Check the terminal.";
pub(in crate::view::chat) const NO_SESSION_KEY: &str =
    "Claude Code's effort panel offered no choice for this session only, so it was closed without a change.";
pub(in crate::view::chat) const NOT_MOVED: &str =
    "The effort could not be moved in Claude Code's panel, so it was closed without a change.";
pub(in crate::view::chat) const NOT_CONFIRMED: &str =
    "Claude Code did not confirm the effort for this session. Check the terminal.";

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
    /// `/effort` goes through the gate; the panel is waited for.
    Opening,
    /// An arrow went; the marker is waited for.
    Moving,
    /// `s` went; Claude Code's reply is waited for.
    Applying,
}

impl EffortStep {
    pub(in crate::view::chat) fn due(&self) -> Instant {
        self.due
    }
}

/// `/effort <level>` typed in Chat's box or filled from its choices: the level.
pub(in crate::view::chat) fn level_line(line: &str) -> Option<&'static str> {
    let (name, arg) = line.trim().split_once(' ')?;
    (name == "/effort").then_some(())?;
    EFFORT.iter().copied().find(|level| arg.trim().eq_ignore_ascii_case(level))
}

/// Claude Code's reply to `s` at `level` (2.1.333): "Set effort level to high (this session
/// only): …"; and "Kept effort level as high" when it was already there.
fn confirms(line: &str, level: &str) -> bool {
    let set = line.strip_prefix("Set effort level to ").and_then(|rest| rest.strip_prefix(level));
    set.is_some_and(|rest| rest.starts_with(" (this session only)"))
        || line.strip_prefix("Kept effort level as ").and_then(|rest| rest.strip_prefix(level)).is_some()
}

impl AppState {
    /// An effort level for this session only: from the effort menu, or `/effort <level>` sent from
    /// the box (`from_editor`).
    pub(in crate::view::chat) fn chat_effort(tab: &mut Tab, now: Instant, level: &'static str, from_editor: bool) {
        if tab.stream.is_some() {
            return crate::view::chat::stream::slash(tab, now, &format!("/effort {level}"), from_editor);
        }
        let Some(index) = EFFORT.iter().position(|l| *l == level) else { return };
        let Some(pane) = tab.pane.as_mut() else { return };
        let chat = &mut pane.chat;
        if chat.effort_step.is_some() || chat.mode_step.is_some() {
            return;
        }
        chat.error = None;
        Self::submit_slash(tab, now, "/effort", false);
        let chat = &mut tab.pane.as_mut().unwrap().chat;
        if chat.error.is_some() {
            return; // Refused, and said.
        }
        if from_editor {
            chat.submitted();
        }
        chat.effort_step = Some(EffortStep {
            level: index,
            stage: Stage::Opening,
            due: now + OPEN_WAIT,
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
    let chat = &tab.pane.as_ref().unwrap().chat;
    // `/effort` still waits in the gate (a prompt that settles, its echo): the panel has time.
    let staging = chat.staging.command.is_some() || chat.staging.echo.is_some();
    let panel = effort_panel(&tab.term.screen);
    let keep = |tab: &mut Tab, step: EffortStep| tab.pane.as_mut().unwrap().chat.effort_step = Some(step);
    match step.stage {
        Stage::Opening if staging => {
            keep(tab, EffortStep { due: now + OPEN_WAIT, ..step });
            false
        }
        Stage::Opening | Stage::Moving => {
            let Some(panel) = panel else {
                if now >= step.due {
                    fail(tab, if step.stage == Stage::Opening { NO_PANEL } else { NOT_MOVED }, may_write);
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
                return false; // The last press is not shown yet.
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
            let key = if step.level > panel.at { RIGHT } else { LEFT };
            if let Err(why) = panel_key(tab, key) {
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
            let reply = panel.is_none()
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

/// Ends the step with `why`, closing the panel first when it still shows (nothing was applied).
fn fail(tab: &mut Tab, why: &'static str, may_write: bool) {
    if may_write && effort_panel(&tab.term.screen).is_some() {
        let _ = panel_key(tab, ESC);
    }
    let chat = &mut tab.pane.as_mut().unwrap().chat;
    chat.effort_step = None;
    chat.refused(why, None);
}

#[cfg(test)]
mod tests;
