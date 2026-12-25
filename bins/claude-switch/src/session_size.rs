//! Selected-session statistics worker and its bounded, in-memory cache.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use claude_switch_core::Session;
use claude_switch_core::stats::{self, Cached, Stats};
use mdshared_app::job::Job;

enum ResultKind {
    Real(Cached),
    Demo(Stats),
    Unavailable,
}

/// How often a growing transcript is counted again. A count reads the whole file (0.5 to 1.5 s
/// on a 120 to 167 MB transcript, 2026-11-29) and was started every 5 s while it grew, each new
/// one cancelling the one before.
pub const RECOUNT: Duration = Duration::from_secs(30);

#[derive(Default)]
pub struct Size {
    pub current: Option<Stats>,
    pub pending: bool,
    worker: Option<(PathBuf, Job<ResultKind>)>,
    cached: HashMap<PathBuf, Cached>,
    /// The file last counted and when that count started.
    started: Option<(PathBuf, Instant)>,
    /// That file grew since its count started: counted again when [`Size::recount_due`].
    stale: bool,
}

impl Size {
    pub fn cancel(&mut self) {
        if let Some((_, job)) = self.worker.take() {
            job.cancel();
        }
        self.current = None;
        self.pending = false;
        self.started = None;
        self.stale = false;
    }

    /// Counts a newly selected session, forgetting what was shown.
    pub fn start(&mut self, session: &Session, demo: bool, wake: impl Fn() + Send + Sync + 'static) {
        self.cancel();
        self.count(session, demo, wake);
    }

    /// The selected session's transcript grew (or was scanned again). The same file keeps its
    /// shown counts and is counted again only when `shown` (the details panel is on screen), no
    /// count of it is on its way, and its last count began [`RECOUNT`] ago; otherwise it is
    /// marked stale for [`Size::recount_due`]. Another file is counted at once, as by `start`.
    pub fn refresh(
        &mut self,
        session: &Session,
        demo: bool,
        wake: impl Fn() + Send + Sync + 'static,
        now: Instant,
        shown: bool,
    ) {
        if self.started.as_ref().is_none_or(|(path, _)| *path != session.file) {
            return self.start(session, demo, wake);
        }
        self.stale = true;
        if self.recount_due(&session.file, now, shown) {
            self.count(session, demo, wake);
        }
    }

    /// Whether the stale counts of `file` are to be made again now.
    pub fn recount_due(&self, file: &Path, now: Instant, shown: bool) -> bool {
        self.stale
            && shown
            && self.worker.is_none()
            && self
                .started
                .as_ref()
                .is_some_and(|(path, at)| path == file && now.saturating_duration_since(*at) >= RECOUNT)
    }

    /// Starts a count of the session, keeping what is shown until it ends.
    pub fn count(&mut self, session: &Session, demo: bool, wake: impl Fn() + Send + Sync + 'static) {
        if let Some((_, job)) = self.worker.take() {
            job.cancel();
        }
        self.stale = false;
        self.started = Some((session.file.clone(), Instant::now()));
        let path = session.file.clone();
        let file = path.clone();
        let cached = self.cached.get(&path).copied();
        let prompt = demo.then(|| session.last_prompt.clone());
        self.worker = Job::start(wake, move |cancel, _| {
            if let Some(prompt) = prompt {
                let json = crate::conversation_demo::transcript(&file, &prompt);
                let Ok(mut stats) = stats::collect(json.as_bytes(), || cancel.cancelled()) else {
                    return ResultKind::Unavailable;
                };
                stats.subagents = usize::from(file.file_stem().is_some_and(|stem| stem == "0"));
                ResultKind::Demo(stats)
            } else {
                stats::read(&file, cached, || cancel.cancelled())
                    .ok()
                    .flatten()
                    .map_or(ResultKind::Unavailable, ResultKind::Real)
            }
        })
        .ok()
        .map(|job| (path, job));
        self.pending = self.worker.is_some();
    }

    pub fn take(&mut self, selected: Option<&Path>) -> bool {
        let Some((path, job)) = &self.worker else { return false };
        // A count can finish between checking for a result and checking the running flag.
        let Some(result) = job.finished() else { return false };
        let result = result.unwrap_or(ResultKind::Unavailable);
        if selected == Some(path.as_path()) {
            // A count again of a growing file races its appends and gives nothing: the counts
            // shown stay, marked stale to be made again later.
            if matches!(result, ResultKind::Unavailable) && self.current.is_some() {
                self.stale = true;
                self.pending = false;
                self.worker = None;
                return true;
            }
            self.current = match result {
                ResultKind::Real(cached) => {
                    if self.cached.len() >= 128 && !self.cached.contains_key(path) {
                        self.cached.clear();
                    }
                    self.cached.insert(path.clone(), cached);
                    Some(cached.stats)
                }
                ResultKind::Demo(stats) => Some(stats),
                ResultKind::Unavailable => None,
            };
        }
        self.pending = false;
        self.worker = None;
        true
    }
}

impl Drop for Size {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait(size: &mut Size, file: &Path) {
        let until = Instant::now() + Duration::from_secs(10);
        while !size.take(Some(file)) {
            assert!(Instant::now() < until, "the count ends");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_growing_transcript_is_counted_again_only_while_shown_and_at_most_every_recount() {
        let dir = crate::testing::Scratch::created("cs-session-size");
        let st = crate::state::AppState::new(crate::source::Source::Demo, Some(false), Default::default());
        let mut session = crate::demo::scan(&st.config).sessions[0].clone();
        session.file = dir.join("s.jsonl");
        let user = "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"hello\"}}\n";
        std::fs::write(&session.file, user).unwrap();
        let mut size = Size::default();
        size.start(&session, false, || {});
        wait(&mut size, &session.file);
        assert_eq!(size.current.map(|s| s.turns), Some(1));

        std::fs::write(&session.file, format!("{user}{user}")).unwrap();
        let now = Instant::now();
        size.refresh(&session, false, || {}, now, true);
        assert!(size.worker.is_none() && size.stale, "counted less than RECOUNT ago: later");
        assert_eq!(size.current.map(|s| s.turns), Some(1), "the counts shown stay");
        assert!(!size.recount_due(&session.file, now + RECOUNT, false), "not while the panel is hidden");
        assert!(size.recount_due(&session.file, now + RECOUNT, true));
        size.refresh(&session, false, || {}, now + RECOUNT, true);
        assert!(size.worker.is_some() && !size.stale);
        assert_eq!(size.current.map(|s| s.turns), Some(1), "kept while the new count runs");
        wait(&mut size, &session.file);
        assert_eq!(size.current.map(|s| s.turns), Some(2));

        // Another session is counted at once, from nothing.
        let mut other = session.clone();
        other.file = dir.join("o.jsonl");
        std::fs::write(&other.file, user).unwrap();
        size.refresh(&other, false, || {}, now, false);
        assert!(size.worker.is_some() && size.current.is_none());
    }
}
