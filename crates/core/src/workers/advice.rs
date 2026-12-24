//! Which worker and effort to consider for a job that is about to start, from the usage readings
//! Switch already has. A suggestion only: nothing is asked of a provider, started or switched for
//! it, and a plan without a reading is said to have none.
//!
//! The marks are the owner's working rules (2026-12-20), not a provider's: at 60% of a plan's week
//! start nothing new, at 80% one thing at a time, at 95% stop.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{Runs, Worker};
use crate::usage::{Limit, Reading, Slot};

/// Stale readings can still warn about use, but cannot establish spare room.
pub const OLD_MS: u64 = 60 * 60_000;

/// The severity of a window its provider refused a request over.
const REFUSED: &str = "rejected";
/// How long such a refusal counts, as the bridge has it.
const REFUSED_MS: u64 = 15 * 60_000;

/// The readings of the workers' own plans, which the bridge keeps in `quota.json` beside its jobs:
/// `{"codex/pro": {readAt, windows: [{name, remaining, resetsAt, rejected}]}, "antigravity/gemini":
/// ...}`, taken from what the CLIs report while a job runs. Each state folder has a file of its
/// own, so a plan may be here more than once: its newest reading counts ([`Plans::of`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plans(Vec<(String, Reading)>);

impl Plans {
    /// Reads `quota.json` in each of the bridge's state folders `dirs`. `codex_home` is where Codex
    /// keeps its sign-in: a reading older than the sign-in's file may be another account's, and is
    /// left out, as the bridge does.
    pub fn read(dirs: &[PathBuf], codex_home: &Path, now_ms: u64) -> Self {
        let signed_in = std::fs::metadata(codex_home.join("auth.json")).and_then(|m| m.modified()).ok();
        let signed_in = signed_in.map_or(0, crate::bridge::unix_ms);
        let mut plans = Vec::new();
        for dir in dirs.iter().filter(|dir| crate::bridge::folders::local_dir(dir)) {
            let bytes = crate::util::read_regular_bounded(&dir.join("quota.json"), 256 * 1024);
            let Some(file) = bytes.ok().and_then(|(bytes, _)| serde_json::from_slice(&bytes).ok()) else { continue };
            plans.extend(Self::parse(&file, signed_in, now_ms).0);
        }
        Self(plans)
    }

    fn parse(file: &Value, codex_since: u64, now_ms: u64) -> Self {
        let mut plans = Vec::new();
        for (key, plan) in file.as_object().into_iter().flatten() {
            let Some(read_at) = plan["readAt"].as_u64().filter(|&at| at > 0) else { continue };
            if is_codex(key) && read_at < codex_since {
                continue;
            }
            let limits = plan["windows"].as_array().into_iter().flatten().filter_map(|w| {
                let left = w["remaining"].as_f64().filter(|left| (0.0..=1.0).contains(left))?;
                let (slot, label) = match w["name"].as_str()? {
                    "weekly" => (Slot::Week, "Week"),
                    "5-hour" => (Slot::Session, "Session"),
                    _ => return None,
                };
                let refused = w["rejected"] == true && now_ms.saturating_sub(read_at) <= REFUSED_MS;
                Some(Limit {
                    label: label.into(),
                    slot,
                    used: (1.0 - left) * 100.0,
                    reset: w["resetsAt"].as_f64().map(|at| at as i64),
                    severity: if refused { REFUSED.into() } else { String::new() },
                })
            });
            let limits: Vec<_> = limits.collect();
            // It says nothing, and being newer it would hide a reading that does.
            if !limits.is_empty() {
                plans.push((key.clone(), Reading { read_at, limits, breakdown: Vec::new(), extra: false }));
            }
        }
        Self(plans)
    }

    /// The reading of the plan `worker`'s jobs go on; `None` for a Claude worker (its account's own
    /// reading counts) and for OpenCode, whose provider reports none.
    pub fn of(&self, worker: &Worker) -> Option<&Reading> {
        let newest = |test: &dyn Fn(&str) -> bool| {
            self.0.iter().filter(|(key, _)| test(key)).map(|(_, r)| r).max_by_key(|r| r.read_at)
        };
        match worker.runs {
            Runs::Codex => newest(&is_codex),
            Runs::Antigravity => {
                // Its plan counts Gemini and the other makers' models apart.
                let gemini = worker.model.as_deref().is_none_or(|m| m.starts_with("gemini-"));
                newest(&|key| match key.strip_prefix("antigravity/") {
                    Some("gemini" | "gemini-models") => gemini,
                    Some("3p" | "claude-and-gpt-models") => !gemini,
                    _ => false,
                })
            }
            Runs::Claude | Runs::OpenCode | Runs::Other(_) => None,
        }
    }
}

fn is_codex(key: &str) -> bool {
    key == "codex" || key.starts_with("codex/")
}

/// What the job is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Task {
    /// Work with a clear description.
    Build,
    /// A review, or a problem that is hard to find.
    Review,
}

impl Task {
    pub const ALL: [Self; 2] = [Self::Build, Self::Review];

    pub fn label(self) -> &'static str {
        match self {
            Self::Build => "Routine build",
            Self::Review => "Review or hard problem",
        }
    }

    /// The effort to try. `None` for OpenCode, whose agents name their own levels, and for a
    /// runner Switch does not know: a level they do not have would fail the job.
    fn effort(self, worker: &Worker) -> Option<&'static str> {
        match (&worker.runs, self) {
            (Runs::OpenCode | Runs::Other(_), _) => None,
            (_, Self::Build) => Some("medium"),
            (_, Self::Review) => Some("high"),
        }
    }
}

/// How far a plan's week is used, as far as Switch can say.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Room {
    /// Below every mark.
    Free,
    /// No reading, or none that still counts.
    Unknown,
    /// 60%: finish what is open first.
    Finish,
    /// 80%: one job at a time.
    Single,
    /// 95%, or the short window is used up: start nothing.
    Hold,
}

impl Room {
    pub fn advice(self) -> &'static str {
        match self {
            Self::Free => "Room for a job.",
            Self::Unknown => "Look at the plan's own page first.",
            Self::Finish => "Finish open work before starting more.",
            Self::Single => "One job at a time.",
            Self::Hold => "Start nothing on it until it resets.",
        }
    }
}

fn counts(limit: &Limit, model: Option<&str>, now_ms: u64) -> bool {
    let of_model = || {
        // "Week, Opus 5": the name decides, not the number after it.
        let label = limit.label.to_ascii_lowercase();
        let model = model.unwrap_or("").to_ascii_lowercase();
        let name = |word: &str| word.len() > 2 && word.bytes().all(|b| b.is_ascii_alphabetic()) && model.contains(word);
        label.split_once(',').is_some_and(|(_, of)| of.split_whitespace().any(name))
    };
    // A window that has reset since it was read says nothing of the one that runs now.
    limit.reset.is_none_or(|at| at > (now_ms / 1000) as i64)
        && match limit.slot {
            Slot::Session | Slot::Week => true,
            Slot::Model => of_model(),
            Slot::Other => false,
        }
}

/// The room a reading leaves a worker that runs `model`, and the limit that says so.
pub fn room<'a>(reading: Option<&'a Reading>, model: Option<&str>, now_ms: u64) -> (Room, Option<&'a Limit>) {
    let Some(reading) = reading.filter(|r| r.read_at <= now_ms) else {
        return (Room::Unknown, None);
    };
    let of = |limit: &Limit| match (limit.slot, limit.used) {
        _ if limit.severity == REFUSED => Room::Hold,
        (_, used) if used >= 95.0 => Room::Hold,
        // The short window comes back in hours: only when it is full does it hold a job.
        (Slot::Session, _) => Room::Free,
        (_, used) if used >= 80.0 => Room::Single,
        (_, used) if used >= 60.0 => Room::Finish,
        _ => Room::Free,
    };
    let limits = reading.limits.iter().filter(|l| counts(l, model, now_ms));
    // Without the week's own window nothing is known of the week.
    let week = |l: &&Limit| l.slot != Slot::Session || of(l) == Room::Hold;
    limits.filter(week).max_by(|a, b| of(a).cmp(&of(b)).then(a.used.total_cmp(&b.used))).map_or(
        (Room::Unknown, None),
        |limit| {
            let mut room = of(limit);
            if room == Room::Free && now_ms - reading.read_at > OLD_MS {
                room = Room::Unknown;
            }
            (room, Some(limit))
        },
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Advice<'a> {
    pub task: Task,
    pub worker: &'a Worker,
    pub effort: Option<&'static str>,
    pub room: Room,
}

/// The worker to consider: the user's default, unless its plan is known to be past a mark and
/// another worker's is less so; then the first such one in the file's order. A plan that merely has
/// no reading never loses to one that has, so the user's choice of default stands.
pub fn suggest<'a>(task: Task, workers: &'a [Worker], room: impl Fn(&Worker) -> Room) -> Option<Advice<'a>> {
    suggest_available(task, workers.iter(), room)
}

/// Like [`suggest`], after the window has excluded workers whose runner is missing.
pub fn suggest_available<'a>(
    task: Task,
    workers: impl Iterator<Item = &'a Worker>,
    room: impl Fn(&Worker) -> Room,
) -> Option<Advice<'a>> {
    let fits = |w: &&Worker| (task == Task::Review || !w.read_only) && !matches!(w.runs, Runs::Other(_));
    workers
        .filter(fits)
        .map(|w| (w, room(w)))
        // `min_by_key` keeps the first of equals: the file's order.
        .min_by_key(|(w, room)| {
            let model = w.model.as_deref().unwrap_or(&w.name).to_ascii_lowercase();
            let preferred = match task {
                Task::Build => model.rsplit('/').next().is_some_and(|m| m.starts_with("glm-")),
                Task::Review => model.contains("astra"),
            } && *room == Room::Free;
            ((*room).max(Room::Unknown), !preferred, !w.is_default)
        })
        .map(|(worker, room)| Advice { task, worker, effort: task.effort(worker), room })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workers::list;
    use serde_json::json;

    const NOW: u64 = 1_000_000_000;

    fn reading(limits: &[(&str, f64, i64)]) -> Reading {
        let limits =
            limits.iter().map(|&(key, used, reset)| Limit::legacy(key, used, Some(1_000_000 + reset))).collect();
        Reading { read_at: NOW, limits, breakdown: Vec::new(), extra: false }
    }

    #[test]
    fn the_marks_follow_the_week_and_a_window_that_reset_says_nothing() {
        let of = |limits: &[(&str, f64, i64)], model| room(Some(&reading(limits)), model, NOW).0;
        for (used, expected) in
            [(59.9, Room::Free), (60.0, Room::Finish), (80.0, Room::Single), (95.0, Room::Hold), (100.0, Room::Hold)]
        {
            assert_eq!(of(&[("five_hour", 10.0, 9), ("seven_day", used, 9)], None), expected, "{used}");
        }
        assert_eq!(of(&[("seven_day", 99.0, -1)], None), Room::Unknown, "reset since it was read");
        assert_eq!(of(&[("seven_day", 99.0, 0)], None), Room::Unknown, "resetting this second");
        assert_eq!(of(&[("five_hour", 85.0, 9), ("seven_day", 10.0, 9)], None), Room::Free);
        assert_eq!(of(&[("five_hour", 97.0, 9), ("seven_day", 10.0, 9)], None), Room::Hold);
        assert_eq!(of(&[("five_hour", 10.0, 9)], None), Room::Unknown, "no week in it");
        assert_eq!(room(None, None, NOW), (Room::Unknown, None));
        let opus = [("seven_day", 30.0, 9), ("seven_day_opus", 90.0, 9)];
        assert_eq!(of(&opus, Some("claude-opus-5-5")), Room::Single);
        assert_eq!(of(&opus, Some("sonnet")), Room::Free);
        let numbered = [("seven_day", 30.0, 9), ("seven_day_opus_5", 90.0, 9)];
        assert_eq!(of(&numbered, Some("claude-sonnet-5-5")), Room::Free, "a number is not a name");
    }

    #[test]
    fn the_bridges_readings_are_the_plans_own_and_an_older_sign_in_drops_codexs() {
        let window = |name: &str, left: f64, rejected: bool| json!({"name": name, "remaining": left, "resetsAt": 1_000_009.0, "rejected": rejected, "resetLabel": "x"});
        let file = json!({
            "antigravity": {"readAt": NOW, "windows": [window("weekly", 0.01, false)]},
            "antigravity/gemini": {"readAt": NOW, "windows": [window("weekly", 0.95, false), window("5-hour", 1.0, false)]},
            "antigravity/3p": {"readAt": NOW, "windows": [window("weekly", 0.15, false)]},
            "codex/plus": {"readAt": 5, "windows": [window("weekly", 0.9, false)]},
            "codex/pro": {"readAt": NOW - 60_000, "windows": [window("weekly", 0.38, false), window("plan", 0.0, false)]},
            "broken": 7
        });
        let workers = list(&json!({"workers": {
            "astra": {"runs": "codex"},
            "neon": {"runs": "agy", "model": "gemini-4-neon"},
            "opus": {"runs": "agy", "model": "claude-opus-5-5"},
            "glm": {"runs": "opencode"},
            "sonnet": {"runs": "claude"}
        }}));
        let rooms =
            |plans: &Plans| workers.iter().map(|w| room(plans.of(w), w.model.as_deref(), NOW).0).collect::<Vec<_>>();
        use Room::{Finish, Free, Hold, Single, Unknown};
        let plans = Plans::parse(&file, 0, NOW);
        assert_eq!(rooms(&plans), [Finish, Free, Single, Unknown, Unknown]);
        assert_eq!(plans.of(&workers[0]).unwrap().limits[0].used.round(), 62.0);
        assert_eq!(rooms(&Plans::parse(&file, NOW, NOW))[0], Unknown, "signed in since it was read");
        let refused = |age: u64| json!({"codex": {"readAt": NOW - age, "windows": [window("weekly", 0.5, true)]}});
        assert_eq!(rooms(&Plans::parse(&refused(60_000), 0, NOW))[0], Hold);
        assert_eq!(rooms(&Plans::parse(&refused(REFUSED_MS + 1), 0, NOW))[0], Free, "an old refusal");
        assert_eq!(Plans::parse(&Value::Null, 0, NOW), Plans::default());
    }

    #[test]
    fn a_plans_newest_reading_counts_whichever_folder_has_it() {
        use crate::util::testing::{TempDir, put};
        let t = TempDir::new("advice-folders");
        let dirs = ["default", "one", "two"].map(|name| t.0.join(name));
        let workers = list(&json!({"workers": {"astra": {"runs": "codex"}}}));
        let quota = |at: u64, left: &[f64]| {
            let windows: Vec<_> = left.iter().map(|left| json!({"name": "weekly", "remaining": left})).collect();
            json!({"codex/pro": {"readAt": at, "windows": windows}}).to_string()
        };
        let used = |dirs: &[PathBuf]| {
            let plans = Plans::read(dirs, &t.0.join("codex"), NOW);
            plans.of(&workers[0]).map(|r| r.limits[0].used.round())
        };
        // The default folder has no file.
        put(&dirs[1].join("quota.json"), &quota(NOW - 9 * OLD_MS, &[0.01]));
        assert_eq!(used(&dirs), Some(99.0));
        put(&dirs[2].join("quota.json"), &quota(NOW - 60_000, &[0.81]));
        assert_eq!(used(&dirs), Some(19.0));
        assert_eq!(used(&[dirs[2].clone(), dirs[1].clone()]), Some(19.0), "in any order");
        // A newer entry without a window hides nothing.
        put(&dirs[0].join("quota.json"), &quota(NOW, &[]));
        assert_eq!(used(&dirs), Some(19.0));
        assert_eq!(used(&dirs[..1]), None);
    }

    #[test]
    fn the_default_stands_unless_its_plan_is_known_to_be_past_a_mark() {
        let workers = list(&json!({"default": "astra", "workers": {
            "glm-read": {"runs": "opencode", "model": "zai/glm-5.4", "readOnly": true},
            "sonnet": {"runs": "claude", "model": "sonnet"},
            "astra": {"runs": "codex", "model": "gpt-6.3-astra"},
            "odd": {"runs": "something"},
            "off": {"runs": "claude", "disabled": true}
        }}));
        let pick = |task, claude, codex| {
            let a = suggest(task, &workers, |w| match w.runs {
                Runs::Claude => claude,
                Runs::Codex => codex,
                _ => Room::Unknown,
            })
            .unwrap();
            (a.worker.name.as_str(), a.effort, a.room)
        };
        use Room::{Finish, Free, Hold, Single, Unknown};
        assert_eq!(pick(Task::Build, Free, Unknown), ("astra", Some("medium"), Unknown), "the default stands");
        assert_eq!(pick(Task::Review, Free, Unknown), ("astra", Some("high"), Unknown));
        assert_eq!(pick(Task::Build, Free, Finish), ("sonnet", Some("medium"), Free));
        assert_eq!(pick(Task::Build, Hold, Single), ("astra", Some("medium"), Single), "the less used of two");
        assert_eq!(pick(Task::Build, Hold, Hold), ("astra", Some("medium"), Hold), "a read-only worker builds nothing");
        assert_eq!(pick(Task::Review, Hold, Hold), ("glm-read", None, Unknown), "no level OpenCode may not have");
        assert_eq!(suggest(Task::Build, &[], |_| Free), None);
    }

    #[test]
    fn an_old_or_future_reading_cannot_promise_room() {
        let mut r = reading(&[("seven_day", 10.0, 20000)]);
        r.read_at = NOW - 2 * 3_600_000;
        assert_eq!(room(Some(&r), None, NOW).0, Room::Unknown);
        r.read_at = NOW + 1_000;
        assert_eq!(room(Some(&r), None, NOW).0, Room::Unknown);
    }

    #[test]
    fn only_a_healthy_plan_can_prefer_glm_for_builds_or_astra_for_review() {
        let workers = list(&json!({"default":"ordinary","workers":{
            "ordinary":{"runs":"claude"},
            "glm":{"runs":"opencode","model":"zai/glm-5.4"},
            "astra":{"runs":"codex","model":"gpt-6.3-astra"}
        }}));
        let pick = |task, room| suggest(task, &workers, |_| room).unwrap().worker.name.as_str();
        assert_eq!(pick(Task::Build, Room::Free), "glm");
        assert_eq!(pick(Task::Review, Room::Free), "astra");
        assert_eq!(pick(Task::Build, Room::Unknown), "ordinary");
    }
}
