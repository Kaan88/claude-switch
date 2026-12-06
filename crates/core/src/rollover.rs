//! Rollover: when a tab whose Claude Code compaction is off moves on to a fresh session with a
//! handover (owner, 2026-12-01: "Rollover", since the same agent carries on; internal names stay
//! "handover").
//!
//! Two ways to choose the moment (Settings › Handovers, `compact.auto.trigger`):
//! - [`Mode::Fixed`], the default and the behaviour before the redesign: an ended turn at or past
//!   the threshold rolls over.
//! - [`Mode::Agent`]: the agent ends a turn with [`MARKER`] at a natural break inside the window
//!   (90 to 100% of the threshold) and its own note goes on top of the generated handover; at or
//!   past the threshold an ended turn rolls over without a marker as before, after the agent was
//!   asked once for its note; a turn that does not end is stopped at the forced point.
//!
//! Nothing here reads a file or writes to a terminal: the window gathers the [`Facts`], [`decide`]
//! says what is due, and the window acts (as `goal::Goal::step`).
use std::time::{Duration, Instant};

/// The line an agent ends its turn with to say "roll over now". Plain ASCII: models may rewrite
/// fancy brackets. Read like the goal's status line (`goal::signal`): the last line, literal, in a
/// top-level paragraph.
pub const MARKER: &str = "ROLLOVER: READY";
/// The window opens at this share of the threshold; a marker before it is ignored.
pub const OPEN_PERCENT: u64 = 90;
/// A turn that does not end is stopped at this share of the threshold...
pub const FORCE_PERCENT: u64 = 110;
/// ...or this far below the context window, whichever comes first (the default threshold is 95%
/// of the window, so 110% of it would be past the window).
pub const FORCE_ROOM: u64 = 40_000;
/// The agent's note is cut to this many characters, so the whole rollover stays one inline paste.
pub const NOTE_CHARS: usize = 8_000;
/// Loop guard: after a rollover a marker counts only once the new session has grown by this many
/// tokens since it was first seen.
pub const REGROW: u64 = 20_000;
/// Loop guard: this many rollovers in one tab within [`CHAIN_SPAN`] and the next one asks first.
pub const CHAIN_MAX: usize = 2;
pub const CHAIN_SPAN: Duration = Duration::from_secs(30 * 60);

/// Who chooses the moment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// The threshold alone, as before the redesign (the default until the owner switches).
    #[default]
    Fixed,
    /// The agent, inside the window around the threshold.
    Agent,
}

impl Mode {
    pub const OPTIONS: [(Self, &'static str, &'static str); 2] =
        [(Self::Fixed, "fixed", "At the threshold"), (Self::Agent, "agent", "Chosen by the agent")];

    pub fn index(self) -> usize {
        Self::OPTIONS.iter().position(|(mode, _, _)| *mode == self).unwrap_or(0)
    }

    pub fn key(self) -> &'static str {
        Self::OPTIONS[self.index()].1
    }

    pub fn parse(key: &str) -> Self {
        Self::OPTIONS.iter().find(|(_, k, _)| *k == key).map_or(Self::Fixed, |(mode, _, _)| *mode)
    }
}

/// The points that matter for one context window and threshold, in tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Band {
    pub window: u64,
    /// The window opens: a marker from here on brings the rollover forward.
    pub open: u64,
    /// The threshold: an ended turn rolls over here, marker or not.
    pub at: u64,
    /// A turn that does not end is stopped here. Never below the threshold: where the window
    /// leaves no room past it, the band collapses onto the threshold.
    pub force: u64,
}

impl Band {
    /// Whether the band has room past the threshold. Where it collapses (a 200K window: Opus up
    /// to 4.6, Sonnet 4.x, Haiku before 5.5, or a 1M window switched off or configured smaller),
    /// the agent has no window to choose in and a forced stop would hit at the threshold itself
    /// (owner, 2026-12-01).
    pub fn has_room(&self) -> bool {
        self.force > self.at
    }
}

/// The mode a tab runs in for this band: the agent mode only where the band has room; otherwise
/// the fixed rule, with no hooks, hints or forced stop (owner, 2026-12-01).
pub fn effective(mode: Mode, band: &Band) -> Mode {
    if mode == Mode::Agent && !band.has_room() { Mode::Fixed } else { mode }
}

/// The notice a tab gets once when the agent mode is chosen but its window is too small.
pub const SMALL_WINDOW: &str = "Automatic handover: this model's context is too small for the agent to choose the moment; this tab hands over at the fixed point.";

pub fn band(window: u64, threshold: u64) -> Band {
    let at = threshold;
    let force = (at * FORCE_PERCENT / 100).min(window.saturating_sub(FORCE_ROOM)).max(at);
    Band { window, open: at * OPEN_PERCENT / 100, at, force }
}

/// A marker found at the end of an answer, with the agent's note above it (cut to
/// [`NOTE_CHARS`]); `None` when nothing but the marker was written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Marked {
    pub note: Option<String>,
}

/// The marker an answer (the turn's last text) ends with, if any. Only its last non-empty line is
/// read, and only as literal text of a top-level paragraph (not code, a quote or a list), as for
/// the goal's status. A marker under a goal status that ends the work (met or blocked) is not
/// one: the owner's rule is never both.
pub fn marker(markdown: &str) -> Option<Marked> {
    let text = markdown.trim_end();
    let line = text.rsplit('\n').next()?;
    if line.trim_end() != MARKER {
        return None;
    }
    let at = text.len() - line.len();
    if !crate::goal::top_level_text(text, at) {
        return None;
    }
    let above = text[..at].trim_end();
    if matches!(crate::goal::signal(above), Some(crate::goal::Signal::Met | crate::goal::Signal::Blocked(_))) {
        return None;
    }
    Some(Marked { note: note(above) })
}

/// `text` as a note: trimmed, `None` when empty, cut to [`NOTE_CHARS`] at a line break where one
/// is near.
pub fn note(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if text.chars().count() <= NOTE_CHARS {
        return Some(text.to_owned());
    }
    let end = text.char_indices().nth(NOTE_CHARS).map_or(text.len(), |(i, _)| i);
    let head = &text[..end];
    // Prefer a whole line when one ends in the last fifth.
    let head = head.rfind('\n').filter(|&i| i >= end * 4 / 5).map_or(head, |i| &head[..i]);
    Some(format!("{}\n\n[The note was cut at {NOTE_CHARS} characters.]", head.trim_end()))
}

/// The rollover's first message: the agent's own note (labelled as such and unverified) above the
/// generated handover, and one closing line to check the state and go on. Without a note the
/// handover goes as it is: no automatic continue (owner, 2026-12-01).
pub fn compose(note: Option<&str>, handover: &str) -> String {
    let Some(note) = note.map(str::trim).filter(|n| !n.is_empty()) else { return handover.to_owned() };
    format!("{NOTE_HEADING}\n\n{note}\n\n---\n\n{}\n\n---\n\n{CLOSING}\n", handover.trim_end())
}

pub const NOTE_HEADING: &str = "## The previous session's own handover note (unverified)";
pub const CLOSING: &str = "This is an automatic handover: the same work goes on in a fresh session. Check the state first \
     (git status, re-read the files the note names), then continue with the note's next step.";

const JOBS: &str = "List each running background job, its purpose and its task or job ID. For MCP workers jobs, \
    tell the next session it can fetch the result with the workers result tool by job ID. \
    Once you have given the note, a later job report does not need another copy.";

fn readiness(new_tab: bool) -> &'static str {
    if new_tab {
        "Wait until background work you started has finished before writing the ready line."
    } else {
        "Background jobs continue after /clear. Write the ready line even if they are still running."
    }
}

/// The Stop hook and composer ask for the same note at the threshold.
pub fn ask(percent: u8, new_tab: bool) -> String {
    format!(
        "Claude Switch: the context is at {percent}% of its window and this session will now roll over to a fresh \
         one that continues the same work. Do not start anything new. Write your rollover note for the next \
         session. Include what is done, what is in progress, what remains, and the next step. {JOBS} {} \
         When ready, end your answer with a line that says only {MARKER}",
        readiness(new_tab)
    )
}

/// Whether `prompt` is the ask of [`ask`], whatever percentage it named.
pub fn is_ask(prompt: &str) -> bool {
    prompt.trim_start().starts_with("Claude Switch: the context is at ") && prompt.trim_end().ends_with(MARKER)
}

/// The rollovers of one tab, for the loop guard.
#[derive(Clone, Debug, Default)]
pub struct Chain {
    times: Vec<Instant>,
    /// The session rolled over from: its samples do not set the base.
    from: Option<String>,
    /// The session that followed and its context when first seen.
    base: Option<(String, u64)>,
}

impl Chain {
    /// A rollover of `from` was started now. A second start for the same session (its summary
    /// was dropped and made again) is the same rollover: it counts once for the loop guard.
    pub fn rolled(&mut self, from: &str, now: Instant) {
        self.times.retain(|t| now.saturating_duration_since(*t) < CHAIN_SPAN);
        if self.from.as_deref().is_some_and(|f| f.eq_ignore_ascii_case(from)) && !self.times.is_empty() {
            return;
        }
        self.times.push(now);
        self.from = Some(from.to_owned());
        self.base = None;
    }

    /// A sample of `session` at `context`: the first one after a rollover sets the base.
    pub fn observe(&mut self, session: &str, context: u64) {
        if self.from.as_deref().is_some_and(|from| !from.eq_ignore_ascii_case(session))
            && self.base.as_ref().is_none_or(|(s, _)| !s.eq_ignore_ascii_case(session))
        {
            self.base = Some((session.to_owned(), context));
        }
    }

    fn recent(&self, now: Instant) -> usize {
        self.times.iter().filter(|t| now.saturating_duration_since(**t) < CHAIN_SPAN).count()
    }

    /// Whether a marker of `session` at `context` may count: the session grew enough since it
    /// followed a rollover (always, for a session no rollover started).
    pub fn grown(&self, session: &str, context: u64) -> bool {
        match &self.base {
            Some((s, base)) if s.eq_ignore_ascii_case(session) => context >= base.saturating_add(REGROW),
            _ => true,
        }
    }
}

/// What the watcher knows of one sample of a tab's session.
#[derive(Clone, Copy, Debug)]
pub struct Facts<'a> {
    pub mode: Mode,
    pub session: &'a str,
    pub context: u64,
    pub band: Band,
    /// The turn has ended, with no tool pending.
    pub ended: bool,
    /// The soft point in tokens ([`Mode::Fixed`]): an ended turn rolls over from here when the
    /// session has also been `quiet` for the configured spell. `None`: off.
    pub soft: Option<u64>,
    /// Nothing was typed in the window and nothing written to the transcript for the quiet spell.
    pub quiet: bool,
    /// The final text of the latest ended turn of the main transcript, past the point this
    /// process attached; `None` otherwise.
    pub text: Option<&'a str>,
    /// A usable note from this session is waiting for its handover.
    pub note_received: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Wait,
    /// Roll over now; `note` is the agent's own, from its marker.
    Roll {
        percent: u8,
        note: Option<String>,
    },
    /// At or past the threshold without a marker ([`Mode::Agent`]): ask the agent once for its
    /// note, then roll over.
    AskNote {
        percent: u8,
    },
    /// A turn that does not end reached the forced point ([`Mode::Agent`]).
    Force {
        percent: u8,
    },
    /// The loop guard: too many rollovers in a row, ask the user first.
    AskUser {
        percent: u8,
    },
}

/// Whether the sample is past the soft point (below the threshold) and quiet: an ended turn
/// there rolls over in [`Mode::Fixed`].
pub fn soft_due(f: &Facts<'_>) -> bool {
    f.soft.is_some_and(|soft| soft < f.band.at && f.context >= soft) && f.quiet
}

/// What is due for a sample. In [`Mode::Fixed`] the rule before the redesign, an ended turn at or
/// past the threshold (the hard point) rolls over with no note, and earlier from the soft point
/// when the session is quiet (owner, 2026-12-01).
pub fn decide(f: &Facts<'_>, chain: &Chain, now: Instant) -> Decision {
    let percent = (f.context * 100 / f.band.window.max(1)).min(100) as u8;
    match f.mode {
        Mode::Fixed => {
            if f.ended && (f.context >= f.band.at || soft_due(f)) {
                Decision::Roll { percent, note: None }
            } else {
                Decision::Wait
            }
        }
        Mode::Agent if !f.ended => {
            if f.context >= f.band.force {
                Decision::Force { percent }
            } else {
                Decision::Wait
            }
        }
        Mode::Agent => {
            let in_window = f.context >= f.band.open && chain.grown(f.session, f.context);
            let marked = f.text.filter(|_| in_window).and_then(marker);
            if f.context < f.band.at && marked.is_none() && !(in_window && f.note_received) {
                return Decision::Wait;
            }
            if chain.recent(now) >= CHAIN_MAX {
                return Decision::AskUser { percent };
            }
            match marked {
                Some(Marked { note }) => Decision::Roll { percent, note },
                None if f.note_received => Decision::Roll { percent, note: None },
                None => Decision::AskNote { percent },
            }
        }
    }
}

/// The standing rule a tab gets with `--append-system-prompt` in the agent mode (static, so the
/// cached prefix stays: the numbers come only in the hook's line). Claude Code cannot tell a model
/// its token count.
pub fn rule(new_tab: bool) -> String {
    format!(
        "Claude Switch rolls this session over to a fresh one before its context fills up. The same \
     work then continues there from a handover with your own note on top. A short line from Claude Switch after a \
     tool call tells you when the rollover window opens. From then on, at the next natural break (a step finished \
     and committed, say), end your turn with your rollover note. Include what is done, what is in progress, \
     what remains, and the next step. {JOBS} {} The last line says only {MARKER}. Never write that line before \
     the window opens, in a subagent, in an answer that asks the user something, or together with a goal status line.",
        readiness(new_tab)
    )
}

/// A message for the agent from the PostToolUse hook, as a share of the window.
pub fn hook_line(context: u64, band: &Band, new_tab: bool) -> String {
    let share = |tokens: u64| tokens * 100 / band.window.max(1);
    let (now, limit) = (share(context), share(band.force));
    let ready = readiness(new_tab);
    if context >= band.at {
        format!(
            "Claude Switch: context at {now}%, past the rollover threshold; hard limit {limit}%. Finish the current \
             step, then end your turn with your rollover note and the line {MARKER}. {ready}"
        )
    } else {
        format!(
            "Claude Switch: context at {now}%, rollover window open, hard limit {limit}%. At the next natural \
             break, end your turn with your rollover note and the line {MARKER}. {ready}"
        )
    }
}

/// What the watcher leaves for a session's hooks: one small file each, consumed by the hook that
/// acts on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Hint {
    /// A line for the agent after its next tool call (PostToolUse).
    Line,
    /// Stop the turn after its next tool call (PostToolUse, `continue: false`): the forced point.
    Force,
    /// Ask once for the note when the turn would stop (Stop hook, `decision: block`).
    Ask,
}

impl Hint {
    pub const ALL: [Self; 3] = [Self::Line, Self::Force, Self::Ask];

    /// The state file's extension.
    pub fn extension(self) -> &'static str {
        match self {
            Hint::Line => "line",
            Hint::Force => "force",
            Hint::Ask => "ask",
        }
    }
}

/// The hook events Switch registers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookEvent {
    PostToolUse,
    Stop,
}

/// What a hook prints for Claude Code's `input` (its JSON on stdin), taking what the watcher left
/// with `take` (which reads and removes that signal's file, for the session named). `None`: print
/// nothing. Silent inside a subagent (`agent_id`), for an input that names no valid session, and
/// in a Stop hook that already sent Claude back (`stop_hook_active`).
pub fn hook_reply(
    event: HookEvent,
    input: &serde_json::Value,
    mut take: impl FnMut(&str, Hint) -> Option<String>,
) -> Option<String> {
    use serde_json::json;
    if !input["agent_id"].is_null() {
        return None;
    }
    let session = input["session_id"].as_str().filter(|id| crate::launch::validate_session_id(id).is_ok())?;
    match event {
        HookEvent::PostToolUse => {
            if take(session, Hint::Force).is_some() {
                return Some(
                    json!({"continue": false, "stopReason": "Automatic handover: Claude Switch stopped the turn at the hard limit."})
                        .to_string(),
                );
            }
            let line = take(session, Hint::Line)?;
            let line: String = line.trim().chars().take(400).collect();
            (!line.is_empty()).then(|| {
                json!({"hookSpecificOutput": {"hookEventName": "PostToolUse", "additionalContext": line}}).to_string()
            })
        }
        HookEvent::Stop => {
            if input["stop_hook_active"] == true {
                return None;
            }
            let hint = take(session, Hint::Ask)?;
            let hint = hint.trim();
            // A plain percentage is also understood by hooks already running from an older release.
            let percent = hint.strip_suffix(" in-place").unwrap_or(hint).parse::<u8>().ok()?;
            Some(json!({"decision": "block", "reason": ask(percent, !hint.ends_with(" in-place"))}).to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: &str = "aaaaaaaa-0000-4000-8000-000000000001";
    const T: &str = "bbbbbbbb-0000-4000-8000-000000000002";

    fn facts(mode: Mode, context: u64, ended: bool, text: Option<&str>) -> Facts<'_> {
        Facts {
            mode,
            session: S,
            context,
            band: band(1_000_000, 400_000),
            ended,
            text,
            soft: None,
            quiet: false,
            note_received: false,
        }
    }

    /// Verification V1-N1 (2026-12-01): a lost line continuation left a run of spaces mid-sentence.
    #[test]
    fn the_small_window_notice_has_one_space_between_words() {
        assert!(!SMALL_WINDOW.contains("  "), "{SMALL_WINDOW}");
    }

    #[test]
    fn the_band_opens_at_90_forces_at_110_and_collapses_at_the_200k_default() {
        // The owner's example: a 400k threshold in a 1M window.
        assert_eq!(band(1_000_000, 400_000), Band { window: 1_000_000, open: 360_000, at: 400_000, force: 440_000 });
        // 110% would be past the window minus its room: the room wins.
        assert_eq!(band(1_000_000, 950_000).force, 960_000);
        // The 200k default (95% of the window): no room past the threshold, so the band collapses
        // onto it; the window still opens at 90% of it.
        assert_eq!(band(200_000, 190_000), Band { window: 200_000, open: 171_000, at: 190_000, force: 190_000 });
        // A low threshold in a 200k window keeps its 110%.
        assert_eq!(band(200_000, 100_000).force, 110_000);
        // Clamped by the room, not by 110%.
        assert_eq!(band(200_000, 150_000).force, 160_000);
    }

    #[test]
    fn the_marker_is_the_literal_last_line_in_plain_prose() {
        assert_eq!(
            marker("Done with the parser.\n\nROLLOVER: READY"),
            Some(Marked { note: Some("Done with the parser.".into()) })
        );
        assert_eq!(marker("ROLLOVER: READY  \n\n"), Some(Marked { note: None }));
        for text in [
            "rollover: ready",
            "ROLLOVER: READY now",
            "ROLLOVER: READY\nThen more.",
            "```\nROLLOVER: READY\n```",
            "    ROLLOVER: READY",
            "> ROLLOVER: READY",
            "- ROLLOVER: READY",
            "- step\n  ROLLOVER: READY",
            "<!-- example\nROLLOVER: READY",
            "`ROLLOVER: READY`",
            "⟦ROLLOVER: READY⟧",
        ] {
            assert_eq!(marker(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_marker_under_a_goal_status_that_ends_the_work_is_not_one() {
        assert_eq!(marker("All done.\nGOAL STATUS: MET\nROLLOVER: READY"), None);
        assert_eq!(marker("Stuck.\nGOAL STATUS: BLOCKED - no key\nROLLOVER: READY"), None);
        // Waiting is no end of the work.
        assert!(marker("Tests run.\nGOAL STATUS: WAITING - CI\nROLLOVER: READY").is_some());
    }

    #[test]
    fn a_long_note_is_cut_at_a_line_near_the_cap() {
        let long = format!("{}\n{}", "a".repeat(NOTE_CHARS - 100), "b".repeat(500));
        let cut = note(&long).unwrap();
        assert!(cut.starts_with(&"a".repeat(NOTE_CHARS - 100)));
        assert!(!cut.contains('b'));
        assert!(cut.ends_with("characters.]"));
        let one_line = "é".repeat(NOTE_CHARS + 10);
        assert_eq!(note(&one_line).unwrap().chars().filter(|c| *c == 'é').count(), NOTE_CHARS);
        assert_eq!(note("  \n "), None);
    }

    #[test]
    fn fixed_mode_is_the_old_rule() {
        let now = Instant::now();
        let chain = Chain::default();
        for (context, ended, due) in
            [(399_999, true, false), (400_000, false, false), (400_000, true, true), (900_000, false, false)]
        {
            let got = decide(&facts(Mode::Fixed, context, ended, Some("x\n\nROLLOVER: READY")), &chain, now);
            let want = if due { Decision::Roll { percent: 40, note: None } } else { Decision::Wait };
            assert_eq!(got, want, "{context} {ended}");
        }
        // A marker inside the window says nothing in fixed mode.
        assert_eq!(decide(&facts(Mode::Fixed, 380_000, true, Some("ROLLOVER: READY")), &chain, now), Decision::Wait);
    }

    #[test]
    fn the_soft_point_rolls_an_ended_turn_over_only_when_quiet() {
        let now = Instant::now();
        let chain = Chain::default();
        let at = |context, ended, quiet| {
            let f = Facts { soft: Some(300_000), quiet, ..facts(Mode::Fixed, context, ended, None) };
            decide(&f, &chain, now)
        };
        assert_eq!(at(299_999, true, true), Decision::Wait, "below the soft point");
        assert_eq!(at(300_000, true, false), Decision::Wait, "not quiet: waits for the hard point");
        assert_eq!(at(300_000, false, true), Decision::Wait, "a turn that runs");
        assert_eq!(at(300_000, true, true), Decision::Roll { percent: 30, note: None });
        assert_eq!(
            at(400_000, true, false),
            Decision::Roll { percent: 40, note: None },
            "the hard point ignores quiet"
        );
        // A soft point at or past the hard point is no soft point.
        let late = Facts { soft: Some(450_000), quiet: true, ..facts(Mode::Fixed, 420_000, true, None) };
        assert!(!soft_due(&late));
        // The agent mode chooses its own moment: the soft point does not apply there.
        let agent = Facts { soft: Some(100_000), quiet: true, ..facts(Mode::Agent, 200_000, true, Some("n")) };
        assert_eq!(decide(&agent, &chain, now), Decision::Wait);
    }

    #[test]
    fn an_ended_turn_at_the_threshold_without_a_marker_asks_for_the_note() {
        let now = Instant::now();
        let f = facts(Mode::Agent, 400_000, true, Some("Done."));
        assert_eq!(decide(&f, &Chain::default(), now), Decision::AskNote { percent: 40 });
        let f = facts(Mode::Agent, 400_000, true, Some("Done.\nROLLOVER: READY"));
        assert_eq!(decide(&f, &Chain::default(), now), Decision::Roll { percent: 40, note: Some("Done.".into()) });
    }

    #[test]
    fn a_marker_counts_only_inside_the_window_and_on_an_ended_turn() {
        let now = Instant::now();
        let chain = Chain::default();
        let text = Some("Parser done; next the writer.\n\nROLLOVER: READY");
        assert_eq!(decide(&facts(Mode::Agent, 359_999, true, text), &chain, now), Decision::Wait);
        assert_eq!(
            decide(&facts(Mode::Agent, 360_000, true, text), &chain, now),
            Decision::Roll { percent: 36, note: Some("Parser done; next the writer.".into()) }
        );
        assert_eq!(decide(&facts(Mode::Agent, 380_000, false, text), &chain, now), Decision::Wait);
        assert_eq!(decide(&facts(Mode::Agent, 380_000, true, Some("Parser done.")), &chain, now), Decision::Wait);
    }

    #[test]
    fn a_turn_that_does_not_end_is_forced_at_the_forced_point() {
        let now = Instant::now();
        let chain = Chain::default();
        assert_eq!(decide(&facts(Mode::Agent, 439_999, false, None), &chain, now), Decision::Wait);
        assert_eq!(decide(&facts(Mode::Agent, 440_000, false, None), &chain, now), Decision::Force { percent: 44 });
    }

    #[test]
    fn the_loop_guard_waits_for_growth_and_asks_after_two_rollovers_in_half_an_hour() {
        let now = Instant::now();
        let mut chain = Chain::default();
        chain.rolled(S, now);
        // The old session's samples set no base.
        chain.observe(S, 370_000);
        chain.observe(T, 365_000);
        let marked = |context| Facts { session: T, ..facts(Mode::Agent, context, true, Some("n\n\nROLLOVER: READY")) };
        // A new session that starts inside the window (a big handover) cannot roll over at once.
        assert_eq!(decide(&marked(370_000), &chain, now), Decision::Wait);
        assert_eq!(decide(&marked(385_000), &chain, now), Decision::Roll { percent: 38, note: Some("n".into()) });
        // Past the threshold it rolls over anyway (the goal would stall otherwise)...
        let plain = Facts { session: T, ..facts(Mode::Agent, 400_000, true, Some("n")) };
        assert_eq!(decide(&plain, &chain, now), Decision::AskNote { percent: 40 });
        // ...until two rollovers came within half an hour: then the user is asked.
        chain.rolled(T, now + Duration::from_secs(600));
        let later = now + Duration::from_secs(900);
        assert_eq!(decide(&plain, &chain, later), Decision::AskUser { percent: 40 });
        assert_eq!(
            decide(&plain, &chain, now + CHAIN_SPAN + Duration::from_secs(1)),
            Decision::AskNote { percent: 40 }
        );
    }

    #[test]
    fn a_window_that_leaves_the_band_no_room_runs_the_fixed_rule() {
        // The 200K default: 95% threshold, force clamped onto it.
        let small = band(200_000, 190_000);
        assert!(!small.has_room());
        assert_eq!(effective(Mode::Agent, &small), Mode::Fixed);
        let large = band(1_000_000, 950_000);
        assert!(large.has_room());
        assert_eq!(effective(Mode::Agent, &large), Mode::Agent);
        assert_eq!(effective(Mode::Fixed, &large), Mode::Fixed);
    }

    #[test]
    fn a_rollover_whose_summary_is_made_again_counts_once_for_the_loop_guard() {
        // Review F4: a dropped summary starts the same rollover again; that is no second one.
        let now = Instant::now();
        let mut chain = Chain::default();
        chain.rolled(S, now);
        chain.rolled(S, now + Duration::from_secs(60));
        chain.rolled(S, now + Duration::from_secs(120));
        let plain = Facts { session: T, ..facts(Mode::Agent, 400_000, true, Some("n")) };
        assert_eq!(decide(&plain, &chain, now + Duration::from_secs(180)), Decision::AskNote { percent: 40 });
        // The next session's own rollover is the second one.
        chain.rolled(T, now + Duration::from_secs(600));
        assert_eq!(decide(&plain, &chain, now + Duration::from_secs(700)), Decision::AskUser { percent: 40 });
    }

    #[test]
    fn the_hook_line_gives_the_numbers_as_shares_of_the_window() {
        let b = band(1_000_000, 400_000);
        assert!(
            hook_line(370_000, &b, false)
                .starts_with("Claude Switch: context at 37%, rollover window open, hard limit 44%.")
        );
        assert!(hook_line(400_000, &b, true).starts_with("Claude Switch: context at 40%, past the rollover threshold"));
        assert!(rule(false).contains(MARKER) && !rule(false).contains('%'), "no numbers in the system prompt");
    }

    #[test]
    fn hooks_print_what_was_left_once_and_stay_silent_in_subagents() {
        use serde_json::json;
        let mut left: std::collections::HashMap<Hint, String> = [
            (Hint::Line, "Claude Switch: window open".to_owned()),
            (Hint::Force, String::new()),
            (Hint::Ask, "97".into()),
        ]
        .into();
        let input = json!({"session_id": S, "hook_event_name": "PostToolUse"});
        let mut take = |session: &str, hint: Hint| {
            assert_eq!(session, S);
            left.remove(&hint)
        };
        // A subagent's call takes nothing.
        let sub = json!({"session_id": S, "agent_id": "a1", "agent_type": "Explore"});
        assert_eq!(hook_reply(HookEvent::PostToolUse, &sub, &mut take), None);
        assert_eq!(hook_reply(HookEvent::Stop, &sub, &mut take), None);
        // The force goes first, then the line, each once.
        let force = hook_reply(HookEvent::PostToolUse, &input, &mut take).unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&force).unwrap()["continue"], false);
        let line = hook_reply(HookEvent::PostToolUse, &input, &mut take).unwrap();
        let line: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(line["hookSpecificOutput"]["additionalContext"], "Claude Switch: window open");
        assert_eq!(hook_reply(HookEvent::PostToolUse, &input, &mut take), None);
        // A Stop hook already continuing asks nothing; otherwise it asks once.
        let active = json!({"session_id": S, "stop_hook_active": true});
        assert_eq!(hook_reply(HookEvent::Stop, &active, &mut take), None);
        let stop = hook_reply(HookEvent::Stop, &input, &mut take).unwrap();
        let stop: serde_json::Value = serde_json::from_str(&stop).unwrap();
        assert_eq!(stop["decision"], "block");
        assert!(is_ask(stop["reason"].as_str().unwrap()));
        assert_eq!(hook_reply(HookEvent::Stop, &input, &mut take), None);
        // A session ID that is no UUID names no file.
        let bad = json!({"session_id": "../x"});
        assert_eq!(hook_reply(HookEvent::PostToolUse, &bad, |_, _| Some("x".into())), None);
    }

    #[test]
    fn the_stop_hook_and_system_prompt_describe_the_destination_and_open_jobs() {
        let input = serde_json::json!({"session_id": S});
        for (hint, new_tab) in [("50 in-place", false), ("50", true)] {
            let reply = hook_reply(HookEvent::Stop, &input, |_, _| Some(hint.into())).unwrap();
            let reply: serde_json::Value = serde_json::from_str(&reply).unwrap();
            assert_eq!(reply["reason"], ask(50, new_tab));
            for text in [rule(new_tab), ask(50, new_tab)] {
                assert!(text.contains("each running background job, its purpose and its task or job ID"));
                assert!(text.contains("workers result tool by job ID"));
                assert_eq!(text.contains("even if they are still running"), !new_tab);
                assert_eq!(text.contains("Wait until background work you started has finished"), new_tab);
            }
        }
    }

    #[test]
    fn the_note_goes_on_top_and_the_closing_line_last_only_with_a_note() {
        assert_eq!(compose(None, "# Handover\n"), "# Handover\n");
        assert_eq!(compose(Some("  "), "# Handover\n"), "# Handover\n");
        let text = compose(Some("Next: the writer."), "# Handover\n");
        assert!(text.starts_with(NOTE_HEADING));
        assert!(text.find("Next: the writer.").unwrap() < text.find("# Handover").unwrap());
        assert!(text.trim_end().ends_with(CLOSING));
        assert!(is_ask(&ask(97, false)));
        assert!(!is_ask("Continue toward the goal: x"));
    }
}
