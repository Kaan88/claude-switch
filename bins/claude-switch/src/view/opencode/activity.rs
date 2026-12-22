//! What the working row says a working OpenCode turn is doing now (docs/OPENCODE-CHAT.md): the
//! newest running command, script or tool with its own time, how many more run beside it, or
//! "Thinking" while only the model works.

use std::time::{Duration, Instant};

use crate::opencode_chat::types::{Activity, StepKind};

/// Characters of a command or script line kept, so the time and the count after it still fit
/// a narrow row (the painter elides what is left).
const TITLE_CHARS: usize = 72;

/// How long a service may give nothing before the row says so.
const SILENT: Duration = Duration::from_secs(120);

/// The model call that got no answer for the longest, from [`SILENT`] on: whose, and the minutes.
fn silence(activity: &Activity, now: Instant) -> Option<(Option<&str>, u64)> {
    let waits = activity.waits.iter().filter_map(|(who, silence)| {
        let quiet = now.saturating_duration_since(silence.since()?);
        (quiet >= SILENT).then_some((who.as_deref(), quiet))
    });
    waits.max_by_key(|(_, quiet)| *quiet).map(|(who, quiet)| (who, quiet.as_secs() / 60))
}

/// [`line()`], with a service that does not answer first: what the turn waits for then.
fn line_with_silence(activity: &Activity, silence: Option<(Option<&str>, u64)>, now_ms: i64) -> Option<String> {
    let doing = line(activity, now_ms);
    let Some((who, minutes)) = silence else { return doing };
    let none = match who {
        None => format!("No answer for {minutes} minutes"),
        Some(who) => format!("No answer for {minutes} minutes (subagent {})", shorten(who)),
    };
    // The chat's own call is all that runs; a subagent's is beside the chat's steps.
    match doing.filter(|_| who.is_some() && !activity.steps.is_empty()) {
        Some(doing) => Some(format!("{none} · {doing}")),
        None => Some(none),
    }
}

/// The working row's detail, `now_ms` being the wall clock (Unix ms). None while the model
/// writes its answer: the text shows that.
pub(super) fn line(activity: &Activity, now_ms: i64) -> Option<String> {
    let Some(step) = activity.steps.first() else {
        return (!activity.writing).then(|| "Thinking".to_owned());
    };
    let title = shorten(&step.title);
    let mut out = match (&step.kind, title.is_empty()) {
        (StepKind::Command, false) => format!("Running {title}"),
        (StepKind::Command, true) => "Running a command".to_owned(),
        (StepKind::Script, false) => format!("Running script {title}"),
        (StepKind::Script, true) => "Running a script".to_owned(),
        (StepKind::Tool(name), false) => format!("{name} {title}"),
        (StepKind::Tool(name), true) => format!("Using {name}"),
        (StepKind::Worker, false) => format!("Worker job {title}"),
        (StepKind::Worker, true) => "Running a worker job".to_owned(),
    };
    if let Some(started) = step.started {
        let secs = u64::try_from(now_ms.saturating_sub(started) / 1000).unwrap_or(0);
        out.push_str(" · ");
        out.push_str(&super::format_elapsed(secs));
    }
    match activity.steps.len() - 1 {
        0 => {}
        more => out.push_str(&format!(", and {more} more")),
    }
    Some(out)
}

fn shorten(title: &str) -> String {
    let line = title.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    if line.chars().count() <= TITLE_CHARS {
        return line.to_owned();
    }
    let mut out: String = line.chars().take(TITLE_CHARS - 1).collect();
    out.push('…');
    out
}

/// Now on the wall clock, in Unix ms (the clock OpenCode stamps its times with).
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// The working row's detail as last made, kept while the activity and the seconds it shows stay
/// the same: the row is drawn every frame of a turn.
#[derive(Default)]
pub(super) struct Detail {
    activity: Activity,
    /// The wall clock (Unix ms) at an instant, read when the activity last changed; later frames
    /// tell the time from their own instant.
    clock: Option<(Instant, i64)>,
    secs: Option<i64>,
    /// Whose model call was shown as not answered, and for how many minutes.
    silent: Option<(Option<String>, u64)>,
    made: bool,
}

impl Detail {
    /// The detail when it changed since the last call, None while it reads the same.
    pub(super) fn update(&mut self, activity: &Activity, now: Instant) -> Option<Option<String>> {
        let changed = !self.made || self.activity != *activity;
        if changed {
            self.activity.clone_from(activity);
        }
        let now_ms = match self.clock {
            Some((at, ms)) if !changed => {
                ms.saturating_add(i64::try_from(now.saturating_duration_since(at).as_millis()).unwrap_or(i64::MAX))
            }
            _ => {
                let ms = now_ms();
                self.clock = Some((now, ms));
                ms
            }
        };
        let secs = activity.steps.first().and_then(|s| s.started).map(|s| now_ms.saturating_sub(s).max(0) / 1000);
        let quiet = silence(activity, now);
        let silent = quiet.map(|(who, minutes)| (who.map(str::to_owned), minutes));
        if !changed && secs == self.secs && silent == self.silent {
            return None;
        }
        (self.secs, self.silent, self.made) = (secs, silent, true);
        Some(line_with_silence(activity, quiet, now_ms))
    }

    /// The row went away: the next turn's detail is made afresh.
    pub(super) fn reset(&mut self) {
        self.made = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opencode_chat::types::Step;
    use claude_switch_agent::session::Silence;

    const NOW: i64 = 1_800_000_000_000;

    fn step(kind: StepKind, title: &str, secs_ago: Option<i64>) -> Step {
        Step { kind, title: title.into(), started: secs_ago.map(|s| NOW - s * 1000) }
    }

    #[test]
    fn names_the_running_command_script_or_tool_with_its_own_time() {
        let one = |s: Step| line(&Activity { steps: vec![s], writing: false, ..Activity::default() }, NOW);
        assert_eq!(
            one(step(StepKind::Command, "cargo test --workspace\n  --all-targets", Some(12))).as_deref(),
            Some("Running cargo test --workspace · 12s")
        );
        assert_eq!(
            one(step(StepKind::Script, "await cwWrite17('docs/TODO.md')", Some(65))).as_deref(),
            Some("Running script await cwWrite17('docs/TODO.md') · 1m 05s")
        );
        assert_eq!(
            one(step(StepKind::Tool("Read".into()), "src/main.rs", Some(0))).as_deref(),
            Some("Read src/main.rs · 0s")
        );
        assert_eq!(one(step(StepKind::Tool("webfetch".into()), "", None)).as_deref(), Some("Using webfetch"));
        assert_eq!(one(step(StepKind::Command, "", Some(3))).as_deref(), Some("Running a command · 3s"));
        assert_eq!(
            one(step(StepKind::Worker, "Synthetic state fixture roundtrip", Some(125))).as_deref(),
            Some("Worker job Synthetic state fixture roundtrip · 2m 05s")
        );
        let long = format!("gh run watch {}", "x".repeat(200));
        let shown = one(step(StepKind::Command, &long, Some(1))).unwrap();
        assert!(shown.ends_with("… · 1s"), "{shown}");
        assert!(shown.chars().count() < 100, "{shown}");
        // OpenCode's clock a little ahead of this one: no negative time.
        assert_eq!(one(step(StepKind::Command, "ls", Some(-2))).as_deref(), Some("Running ls · 0s"));
    }

    #[test]
    fn several_at_once_name_the_newest_and_count_the_rest() {
        let steps = vec![
            step(StepKind::Command, "gh run watch 123", Some(4)),
            step(StepKind::Command, "gh run watch 122", Some(40)),
            step(StepKind::Script, "return await Promise.allSettled([watch])", Some(90)),
        ];
        assert_eq!(
            line(&Activity { steps, writing: false, ..Activity::default() }, NOW).as_deref(),
            Some("Running gh run watch 123 · 4s, and 2 more")
        );
    }

    #[test]
    fn the_detail_is_made_again_only_when_the_activity_or_its_shown_seconds_change() {
        let start = Instant::now();
        let started = now_ms() - 3_400;
        let running = |title: &str| Activity {
            steps: vec![Step { kind: StepKind::Command, title: title.into(), started: Some(started) }],
            writing: false,
            ..Activity::default()
        };
        let mut detail = Detail::default();
        let first = detail.update(&running("cargo test"), start).expect("made at first");
        assert!(first.as_deref().is_some_and(|l| l.starts_with("Running cargo test · 3s")), "{first:?}");
        assert_eq!(detail.update(&running("cargo test"), start), None, "same frame");
        assert_eq!(detail.update(&running("cargo test"), start + Duration::from_millis(300)), None, "same second");
        let later = detail.update(&running("cargo test"), start + Duration::from_millis(700)).expect("next second");
        assert!(later.as_deref().is_some_and(|l| l.starts_with("Running cargo test · 4s")), "{later:?}");
        assert!(detail.update(&running("npm test"), start + Duration::from_millis(800)).is_some(), "new activity");
        // Thinking has no time: made once.
        assert_eq!(detail.update(&Activity::default(), start), Some(Some("Thinking".into())));
        assert_eq!(detail.update(&Activity::default(), start + Duration::from_secs(5)), None);
        detail.reset();
        assert_eq!(detail.update(&Activity::default(), start), Some(Some("Thinking".into())), "after a reset");
    }

    /// A service that does not answer is said after two minutes, minute by minute, until it does.
    #[test]
    fn a_service_that_does_not_answer_is_said_with_its_minutes() {
        let start = Instant::now();
        let (own, child) = (Silence::default(), Silence::default());
        own.set(Some(start));
        let waits = vec![(None, own.clone()), (Some("Find the parser".to_owned()), child.clone())];
        let mut activity = Activity { waits, ..Activity::default() };
        let mut detail = Detail::default();
        let mut at = |activity: &Activity, secs| detail.update(activity, start + Duration::from_secs(secs));
        assert_eq!(at(&activity, 0), Some(Some("Thinking".into())));
        assert_eq!(at(&activity, 119), None);
        assert_eq!(at(&activity, 121), Some(Some("No answer for 2 minutes".into())));
        assert_eq!(at(&activity, 170), None);
        assert_eq!(at(&activity, 185), Some(Some("No answer for 3 minutes".into())));
        // It answers: no longer said, though nothing else changed.
        own.set(Some(start + Duration::from_secs(190)));
        assert_eq!(at(&activity, 191), Some(Some("Thinking".into())));
        // Tools run: no call is under way. A subagent's is named beside them.
        own.set(None);
        child.set(Some(start));
        activity.steps = vec![step(StepKind::Tool("Task".into()), "Find the parser", None)];
        assert_eq!(
            at(&activity, 600),
            Some(Some("No answer for 10 minutes (subagent Find the parser) · Task Find the parser".into()))
        );
    }

    #[test]
    fn thinking_when_nothing_runs_and_nothing_while_the_answer_is_written() {
        assert_eq!(line(&Activity::default(), NOW).as_deref(), Some("Thinking"));
        assert_eq!(line(&Activity { steps: vec![], writing: true, ..Activity::default() }, NOW), None);
    }
}
