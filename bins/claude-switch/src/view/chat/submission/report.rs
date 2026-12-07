use std::time::Instant;

use claude_switch_core::transcript::ChatInfo;
use mdshared_term::Screen;

use super::{Chat, Drawer, clean_prompt};
use crate::view::chat::QUIET;
use crate::view::chat::effort::{Start, model_default};

#[derive(Default)]
pub(in crate::view::chat) struct CliReport {
    pub model: Option<String>,
    pub effort: Option<&'static str>,
    pub(super) baseline: Vec<(u64, String)>,
    pub(super) epoch: u64,
    pub(super) tracking: bool,
    transcript: Option<(u64, u64)>,
    floor: Option<u64>,
    pub(super) expects: Option<Choice>,
    confirmed: bool,
    pub(super) touched_terminal: bool,
    /// The level the tab started with.
    pub(in crate::view::chat) start: Start,
    /// The model the tab's launch names (`--model`, the account's settings), for the model chip
    /// until a model is reported or the transcript names one: from then on it may be stale.
    start_model: Option<String>,
    /// The model Claude Code's banner names (the header over a new chat: the launch's model or the
    /// plan's default), with the reading it was read in ([`banner_key`]): it speaks for that
    /// reading only, and a new one (`/clear`, another session) reads the banner again.
    banner_model: Option<(BannerKey, String)>,
    /// The reading and output epoch the banner was last looked for at: parsed once per screen
    /// change, not every frame while no model is known.
    banner_tried: Option<(BannerKey, u64)>,
    /// A model was reported (`/model`) or named by a transcript in this tab: the launch's model
    /// no longer says what runs.
    model_seen: bool,
    /// The transcript's reports last applied: generation and the effort and model offsets.
    local: Option<(u64, Option<u64>, Option<u64>)>,
    /// Claude Code's own Ultracode as the screen last said it (`None`: not read yet). It lives
    /// only in the process: a resumed or woken session starts without it.
    pub ultracode: Option<bool>,
    /// The output epoch the screen was last read at for it.
    ultracode_read: Option<u64>,
    /// The count of the JSON session's last `/model` reply applied (`Session::model_set`).
    stream_model: u64,
}

/// One reading of the transcript: its generation and its newest local `/clear`, which Claude Code
/// can write into the same file it goes on in.
type BannerKey = (u64, Option<u64>);

fn banner_key(info: &ChatInfo) -> BannerKey {
    (info.generation, info.local_clear)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Choice {
    Model,
    Effort,
    Ultracode,
}

impl CliReport {
    pub(super) fn begin(
        &mut self,
        baseline: Vec<(u64, String)>,
        epoch: u64,
        demo: bool,
        floor: Option<u64>,
        line: &str,
    ) {
        self.baseline = baseline;
        self.epoch = epoch;
        self.tracking = !demo;
        self.floor = floor;
        self.expects = match line.split_once(' ') {
            Some(("/model", arg)) if !arg.trim().is_empty() => Some(Choice::Model),
            Some(("/effort", arg)) if ultracode_args(arg) => Some(Choice::Ultracode),
            Some(("/effort", arg)) if !arg.trim().is_empty() => Some(Choice::Effort),
            _ => None,
        };
        self.confirmed = false;
        self.touched_terminal = false;
    }
}

// Read only local-command output rows, not arbitrary Markdown, the prompt itself or scrollback.
pub(in crate::view::chat) fn local_reports(screen: &Screen) -> Vec<(u64, String)> {
    let row = screen.cursor().row;
    (row.saturating_sub(12)..(row + 3).min(screen.rows()))
        .filter_map(|i| {
            let line = screen.row_text(i);
            let text = line.trim_start().strip_prefix('⎿')?.trim();
            Some((screen.screen_start() + i as u64, text.to_owned()))
        })
        .collect()
}

pub(super) fn reported_effort(line: &str) -> Option<&'static str> {
    let value = line.strip_prefix("Set effort level to ").or_else(|| line.strip_prefix("Effort level: "))?;
    let word = value.split(|c: char| !c.is_ascii_alphabetic()).next()?;
    crate::view::chat::commands::EFFORT.into_iter().chain(["auto"]).find(|s| word.eq_ignore_ascii_case(s))
}

/// `/effort ultracode`, `/effort ultracode on` or `/effort ultracode off`: Claude Code's own
/// switch for the session (2.1.333), which leaves the effort level as it is.
pub(in crate::view::chat) fn ultracode_args(args: &str) -> bool {
    let mut words = args.split_whitespace();
    words.next().is_some_and(|w| w.eq_ignore_ascii_case("ultracode"))
        && words.next().is_none_or(|w| w.eq_ignore_ascii_case("on") || w.eq_ignore_ascii_case("off"))
        && words.next().is_none()
}

/// Said when Claude Code gave no reply about Ultracode to `/effort ultracode [off]`.
const ULTRACODE_NOT_REPORTED: &str = "Claude Code did not report an Ultracode change. Check the terminal.";

/// The command Chat sends to switch Claude Code's Ultracode `on` or off.
pub(in crate::view::chat) fn ultracode_command(on: bool) -> &'static str {
    if on { "/effort ultracode" } else { "/effort ultracode off" }
}

/// How Claude Code answers about Ultracode (2.1.333, recorded): "Ultracode on (this session
/// only): …", "Ultracode off. Effort stays …", a level set or auto with "· Ultracode off" at
/// its end, and its refusals ("Ultracode needs dynamic workflows turned on …", "Ultracode isn't
/// available on …"), which leave it off. `Some(state)` for a reply about it.
pub(in crate::view::chat) fn reported_ultracode(line: &str) -> Option<bool> {
    if line.starts_with("Ultracode on (") {
        Some(true)
    } else if line.starts_with("Ultracode off")
        || line.starts_with("Ultracode needs ")
        || line.starts_with("Ultracode isn't available")
        || line.contains(" · Ultracode off")
    {
        Some(false)
    } else {
        None
    }
}

/// The model a "Set model to …" line names. Claude Code writes it plain ("Opus 5.5 (default)",
/// "Sonnet 5.5 (this session only)"), quoted in backticks with a tail ("`Opus 5.5` for this session
/// only", "`Opus 5.5` and saved as your default for new sessions"), or with the id beside the alias
/// ("`sonnet (claude-sonnet-5-5)`", 2.1.333 in JSON mode), whose id is then the model.
pub(in crate::view::chat) fn reported_model(line: &str) -> Option<String> {
    let value = line.strip_prefix("Set model to ")?;
    let value = match value.strip_prefix('`') {
        Some(rest) => &rest[..rest.find('`')?],
        None => {
            let value = value.split_once(" (").map_or(value, |(name, _)| name);
            [" for this session", " and saved as"]
                .iter()
                .fold(value, |v, tail| v.split_once(tail).map_or(v, |(n, _)| n))
        }
    };
    let value = match value.split_once(" (") {
        Some((alias, id)) => id.strip_suffix(')').filter(|id| id.starts_with("claude-")).unwrap_or(alias),
        None => value,
    }
    .trim();
    (!value.is_empty()
        && value.len() <= 70
        && value.chars().all(|c| c.is_ascii_alphanumeric() || " .-_:[]".contains(c)))
    .then(|| value.to_owned())
}

impl Chat {
    /// The level the tab's process started with, for the Effort chip.
    pub(crate) fn set_starting_effort(&mut self, start: Start) {
        self.cli_report.start = start;
    }

    /// The model the tab's launch names, for the model chip of a new session.
    pub(crate) fn set_starting_model(&mut self, model: Option<String>) {
        self.cli_report.start_model = model;
    }

    /// A JSON tab's `/model` reply (typed, from the menu or the picker, before the first message
    /// too): the chip follows it at once, as the terminal's does from the screen. `true` if the
    /// chip changed.
    pub(in crate::view::chat) fn observe_stream_model(&mut self, set: Option<&(u64, String)>) -> bool {
        let report = &mut self.cli_report;
        let Some((count, line)) = set.filter(|(count, _)| *count != report.stream_model) else {
            return false;
        };
        report.stream_model = *count;
        let Some(model) = reported_model(line) else {
            return false;
        };
        report.model_seen = true;
        report.confirmed |= report.expects == Some(Choice::Model);
        let changed = report.model.as_ref() != Some(&model);
        report.model = Some(model);
        changed
    }

    /// The model chip's model: a `/model` reported since, else the transcript's, else the one the
    /// banner over a new chat names, else the launch's (owner, 2026-12-02: a new session's chip
    /// read "Model" while the header named the model).
    pub(in crate::view::chat) fn chip_model<'a>(&'a self, info: &'a ChatInfo) -> Option<&'a str> {
        let report = &self.cli_report;
        report
            .model
            .as_deref()
            .or(info.model.as_deref())
            .or(report.banner_model.as_ref().filter(|(key, _)| *key == banner_key(info)).map(|(_, m)| m.as_str()))
            .or(report.start_model.as_deref().filter(|_| !report.model_seen))
    }

    /// The Effort chip's level: the environment's, else the newest report, else the starting one,
    /// else the model's default.
    pub(in crate::view::chat) fn effort_label(&self, info: &ChatInfo) -> String {
        let report = &self.cli_report;
        match (report.start.clone(), report.effort) {
            (Start::Env(level), _) | (_, Some(level)) | (Start::Set(level), None) => level.to_owned(),
            (Start::Default, None) => {
                let model = report.model.as_deref().or(info.model.as_deref());
                model.and_then(model_default).map_or_else(|| "—".to_owned(), |level| format!("{level} (default)"))
            }
        }
    }

    /// The transcript's newest `/effort` and `/model` replies, whoever typed the command.
    fn observe_local(&mut self, info: &ChatInfo) -> bool {
        let report = &mut self.cli_report;
        let key = (info.generation, info.effort_report.as_ref().map(|r| r.0), info.model_report.as_ref().map(|r| r.0));
        let last = report.local.replace(key);
        if last == Some(key) {
            return false;
        }
        // A report counts once: when it first appears, or again in another transcript.
        let same_transcript = last.is_some_and(|l| l.0 == key.0);
        let fresh = |now: Option<u64>, before: Option<u64>| now.is_some() && (!same_transcript || now != before);
        let model_fresh = fresh(key.2, last.and_then(|l| l.2));
        let effort_fresh = fresh(key.1, last.and_then(|l| l.1));
        let mut changed = false;
        let model = info.model_report.as_ref().and_then(|(_, line)| reported_model(line));
        if model_fresh && model.is_some() {
            changed |= report.model != model;
            report.model = model;
            report.confirmed |= report.expects == Some(Choice::Model);
        }
        let effort = info.effort_report.as_ref().and_then(|(_, line)| reported_effort(line));
        let model_newer = key.2.is_some_and(|m| key.1.is_none_or(|e| m > e));
        if model_newer {
            // A model chosen after the newest effort report starts from its own level.
            if model_fresh {
                changed |= report.effort.take().is_some();
            }
        } else if effort_fresh && effort.is_some() {
            changed |= report.effort != effort;
            report.effort = effort;
            report.confirmed |= report.expects == Some(Choice::Effort);
        }
        changed
    }

    pub(in crate::view::chat) fn observe_cli(&mut self, info: &ChatInfo, screen: &Screen, now: Instant) -> bool {
        let mut changed = self.observe_local(info) | self.observe_mode(screen);
        let report = &mut self.cli_report;
        report.model_seen |= info.model.is_some() || report.model.is_some();
        // A new chat: the banner's model is the chip's until the transcript names one. Read only
        // while nothing else names a model, once per reading of the transcript (`/clear` starts
        // another), after the frame (not on a key).
        let key = banner_key(info);
        if info.model.is_none()
            && report.model.is_none()
            && report.banner_model.as_ref().is_none_or(|(read, _)| *read != key)
            && report.banner_tried != Some((key, self.output_epoch))
        {
            report.banner_tried = Some((key, self.output_epoch));
            if let Some(banner) = crate::view::chat::welcome::banner(screen) {
                report.banner_model = Some((key, banner.model));
                changed = true;
            }
        }
        // Claude Code's Ultracode, from the screen whenever it says (once per screen change).
        if report.ultracode_read != Some(self.output_epoch) {
            report.ultracode_read = Some(self.output_epoch);
            if let Some(on) = crate::view::chat::question::screens::ultracode(screen) {
                changed |= report.ultracode.replace(on) != Some(on);
            }
        }
        let usage = info.usage_offset().map(|at| (info.generation, at));
        if let Some((_, offset)) = usage.filter(|u| Some(*u) != report.transcript) {
            report.transcript = usage;
            if report.floor.is_none_or(|floor| offset >= floor) {
                changed |= report.model.take().is_some();
                report.floor = None;
            }
        }
        if report.tracking && self.output_epoch != report.epoch {
            let mut newest_model = None;
            let mut newest_effort = None;
            let mut newest_ultracode = None;
            for (_, line) in local_reports(screen).into_iter().filter(|s| !report.baseline.contains(s)) {
                if let Some(model) = reported_model(&line) {
                    newest_model = Some(model);
                    newest_effort = None;
                }
                newest_effort = reported_effort(&line).or(newest_effort);
                newest_ultracode = reported_ultracode(&line).or(newest_ultracode);
            }
            if let Some(on) = newest_ultracode {
                changed |= report.ultracode != Some(on);
                report.ultracode = Some(on);
                report.confirmed |= report.expects == Some(Choice::Ultracode);
            }
            if let Some(model) = newest_model {
                if report.model.as_ref() != Some(&model) {
                    changed = true;
                    report.model = Some(model);
                    changed |= report.effort.take().is_some();
                }
                report.confirmed |= report.expects == Some(Choice::Model);
            }
            if let Some(effort) = newest_effort {
                changed |= report.effort != Some(effort);
                report.effort = Some(effort);
                report.confirmed |= report.expects == Some(Choice::Effort);
            }
            if !self.identity_unverified
                && clean_prompt(screen)
                && self.last_output.is_some_and(|at| now.saturating_duration_since(at) >= QUIET)
            {
                report.tracking = false;
                self.slash = false;
                self.suppressed = None;
                self.drawer_focus &= report.touched_terminal;
                if let Some(choice) = report.expects.take().filter(|_| !report.confirmed) {
                    self.drawer_back_to_claude();
                    self.drawer = Drawer::Manual;
                    self.error = Some(match choice {
                        Choice::Model => "Claude Code did not report a model change. Check the terminal.",
                        Choice::Effort => "Claude Code did not report an effort change. Check the terminal.",
                        Choice::Ultracode => ULTRACODE_NOT_REPORTED,
                    });
                    self.retry = None;
                }
                changed = true;
            }
        }
        changed
    }
}
