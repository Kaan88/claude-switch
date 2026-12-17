//! What the working row says a working OpenCode turn is doing now (docs/OPENCODE-CHAT.md): the
//! newest running command, script or tool with its own time, how many more run beside it, or
//! "Thinking" while only the model works.

use crate::opencode_chat::types::{Activity, StepKind};

/// Characters of a command or script line kept, so the time and the count after it still fit
/// a narrow row (the painter elides what is left).
const TITLE_CHARS: usize = 72;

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
pub(super) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opencode_chat::types::Step;

    const NOW: i64 = 1_800_000_000_000;

    fn step(kind: StepKind, title: &str, secs_ago: Option<i64>) -> Step {
        Step { kind, title: title.into(), started: secs_ago.map(|s| NOW - s * 1000) }
    }

    #[test]
    fn names_the_running_command_script_or_tool_with_its_own_time() {
        let one = |s: Step| line(&Activity { steps: vec![s], writing: false }, NOW);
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
            line(&Activity { steps, writing: false }, NOW).as_deref(),
            Some("Running gh run watch 123 · 4s, and 2 more")
        );
    }

    #[test]
    fn thinking_when_nothing_runs_and_nothing_while_the_answer_is_written() {
        assert_eq!(line(&Activity::default(), NOW).as_deref(), Some("Thinking"));
        assert_eq!(line(&Activity { steps: vec![], writing: true }, NOW), None);
    }
}
