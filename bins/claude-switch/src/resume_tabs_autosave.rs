//! Crash safety: the saved tabs (`terminal-tabs.json`) and `window.ini` follow the window while
//! it runs, not only at a clean close, so a frozen PC or a killed process reopens the tabs of
//! that run rather than those of the run before.
//!
//! Nothing is written on a timer by itself: an event that may have changed what is saved (input,
//! a finished job such as the poll that learns a tab's session, a window move) asks for a check
//! [`SETTLE`] later, and a slow check every [`SAFETY`] catches whatever came another way. A check
//! encodes what would be saved and writes only when that differs from what this window last
//! wrote. It never scans processes: the running poll (every five seconds) already keeps each
//! tab's session id current, and a running tab whose live record is missing for the moment
//! keeps the id it was opened with (`rows`).

use std::time::{Duration, Instant};

use claude_switch_core::Refusal;

use super::{RestoreTabs, encode, path, rows};
use crate::state::AppState;

/// How long after a change the check runs: a burst of changes (a drag, a restore) is one write.
pub const SETTLE: Duration = Duration::from_millis(1500);
/// The slow check, for changes no event announced.
pub const SAFETY: Duration = Duration::from_secs(10);

#[derive(Default)]
pub struct Autosave {
    /// When the next check is due.
    pub due: Option<Instant>,
    /// window.ini as this window last read or wrote it.
    window: Option<String>,
    tabs_reported: bool,
    window_reported: bool,
}

impl Autosave {
    pub fn window_written(&mut self, text: String) {
        self.window = Some(text);
    }
}

impl AppState {
    /// After the window opened: window.ini as read is the baseline, and the slow check starts.
    pub fn autosave_start(&mut self, now: Instant) {
        if self.source.window_file().is_none() {
            return;
        }
        self.autosave.window = Some(self.window_text());
        self.autosave.due = Some(now + SAFETY);
    }

    /// Something that is saved may have changed: check soon. Only a time is set here.
    pub fn autosave_soon(&mut self, now: Instant) {
        if self.source.window_file().is_none() {
            return;
        }
        let at = now + SETTLE;
        if self.autosave.due.is_none_or(|due| due > at) {
            self.autosave.due = Some(at);
        }
    }

    /// Runs the check when it is due. True when an error was shown (the window redraws).
    pub fn autosave_tick(&mut self, now: Instant) -> bool {
        if self.autosave.due.is_none_or(|due| due > now) {
            return false;
        }
        self.autosave.due = Some(now + SAFETY);
        // The exit writes both itself, with its own checks and messages.
        if self.quit {
            return false;
        }
        let mut shown = false;
        if let Err(error) = self.autosave_tabs()
            && !std::mem::replace(&mut self.autosave.tabs_reported, true)
        {
            self.error("Could not save terminal tabs", format!("{error} Trying again while Switch runs."));
            shown = true;
        }
        if let Err(error) = self.autosave_window()
            && !std::mem::replace(&mut self.autosave.window_reported, true)
        {
            self.error("Could not save window settings", format!("{error} Trying again while Switch runs."));
            shown = true;
        }
        shown
    }

    /// The saved tabs as they would be written now; `None` when this window must not write them.
    fn tabs_to_save(&self) -> Option<String> {
        // A second window never replaces the first window's tabs; an unreadable file is kept.
        if self.restore.second_window || self.restore.save_failed {
            return None;
        }
        if self.win_file.restore_tabs == RestoreTabs::Never {
            return Some("[]".into());
        }
        // Offered or being reopened: the open tabs are only part of the saved ones.
        if !self.restore.pending.is_empty() || self.restore.waiting.is_some() {
            return None;
        }
        let rows = rows(&self.tabs, true);
        if rows.is_empty() && self.restore.inherited {
            return None;
        }
        Some(encode(rows))
    }

    /// Writes the saved tabs if they changed. True when written.
    pub(crate) fn autosave_tabs(&mut self) -> Result<bool, Refusal> {
        let Some(file) = path(&self.source) else { return Ok(false) };
        let Some(text) = self.tabs_to_save() else { return Ok(false) };
        let unchanged = match &self.restore.baseline {
            Some(baseline) => *baseline == text,
            // No file yet and nothing to save: nothing to write either.
            None => text == "[]",
        };
        if unchanged {
            return Ok(false);
        }
        self.restore.write(&file, text)?;
        Ok(true)
    }

    /// Writes window.ini if it changed. True when written.
    pub(crate) fn autosave_window(&mut self) -> Result<bool, Refusal> {
        if self.source.window_file().is_none() || self.restore.window_save_failed {
            return Ok(false);
        }
        let text = self.window_text();
        if self.autosave.window.as_ref() == Some(&text) {
            return Ok(false);
        }
        self.write_window()?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Entry, decode};
    use super::*;
    use crate::source::Source;
    use crate::tabs::NewTab;
    use crate::term::Term;

    const A: &str = "11111111-0000-0000-0000-000000000000";
    const B: &str = "22222222-0000-0000-0000-000000000000";

    struct Fixture {
        _scratch: crate::testing::Scratch,
        app: AppState,
        file: std::path::PathBuf,
    }

    fn fixture(name: &str) -> Fixture {
        let scratch = crate::testing::Scratch::new(name);
        let root = scratch.to_path_buf();
        let disk = Source::Real(claude_switch_core::Roots { home: root.clone(), appdata: root });
        let file = path(&disk).unwrap();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let mut app = AppState::new(Source::Demo, None, Default::default());
        app.source = disk;
        app.restore.load_snapshot(&file).unwrap();
        Fixture { _scratch: scratch, app, file }
    }

    fn open_tab(app: &mut AppState, id: &str) -> u64 {
        let new = NewTab { label: "t".into(), color: [0; 3], session: None, account: Some("main".into()) };
        let tab = app.tabs.open(new, Term::empty((8, 4)));
        let t = app.tabs.get_mut(tab).unwrap();
        t.resume_id = Some(id.into());
        t.cwd = Some(std::env::temp_dir());
        tab
    }

    fn saved(file: &std::path::Path) -> Vec<String> {
        decode(&std::fs::read_to_string(file).unwrap()).into_iter().map(|e| e.id).collect()
    }

    #[test]
    fn a_change_is_written_after_the_settle_time_and_the_exit_save_still_succeeds() {
        let Fixture { _scratch: _keep, mut app, file } = fixture("cs-autosave-change");
        let now = Instant::now();
        app.autosave_start(now);
        open_tab(&mut app, A);
        app.win_file.w += 10.0;
        app.autosave_soon(now);
        assert!(!app.autosave_tick(now + SETTLE / 2));
        assert!(!file.exists(), "not before the settle time");
        assert!(!app.autosave_tick(now + SETTLE));
        assert_eq!(saved(&file), [A]);
        assert_eq!(app.autosave.due, Some(now + SETTLE + SAFETY), "the slow check follows");
        // The slow check alone picks up a change no event announced.
        open_tab(&mut app, B);
        app.autosave_tick(now + SETTLE + SAFETY);
        assert_eq!(saved(&file), [A, B]);
        // window.ini followed too, and the exit's own save is not refused by the earlier writes.
        assert!(app.source.window_file().unwrap().is_file());
        app.tabs.list.remove(0);
        app.save_tab_restore().unwrap();
        assert_eq!(saved(&file), [B]);
    }

    #[test]
    fn nothing_is_written_when_nothing_changed() {
        let Fixture { _scratch: _keep, mut app, file } = fixture("cs-autosave-same");
        // No file and no tabs: nothing to write.
        assert!(!app.autosave_tabs().unwrap());
        assert!(!file.exists());
        open_tab(&mut app, A);
        assert!(app.autosave_tabs().unwrap());
        assert!(!app.autosave_tabs().unwrap(), "the same snapshot is not written again");
        assert!(app.autosave_window().unwrap());
        assert!(!app.autosave_window().unwrap());
        app.win_file.w += 10.0;
        assert!(app.autosave_window().unwrap(), "a new size is written");
        assert!(!app.autosave_window().unwrap());
    }

    #[test]
    fn a_second_window_writes_no_tabs() {
        let Fixture { _scratch: _keep, mut app, file } = fixture("cs-autosave-second");
        let first = super::super::encode([Entry {
            id: A.into(),
            account: "main".into(),
            cwd: "C:/a".into(),
            active: true,
            chat: None,
            opencode: false,
            panes: None,
        }]);
        std::fs::write(&file, &first).unwrap();
        app.restore.load_snapshot(&file).unwrap();
        app.restore.second_window = true;
        open_tab(&mut app, B);
        assert!(!app.autosave_tabs().unwrap());
        app.tabs.list.clear();
        assert!(!app.autosave_tabs().unwrap());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), first);
    }

    #[test]
    fn a_snapshot_another_window_wrote_is_refused_not_overwritten() {
        let Fixture { _scratch: _keep, mut app, file } = fixture("cs-autosave-conflict");
        open_tab(&mut app, A);
        assert!(app.autosave_tabs().unwrap());
        let other = r#"[{"id":"33333333-0000-0000-0000-000000000000","account":"main","folder":"C:/c","active":true}]"#;
        std::fs::write(&file, other).unwrap();
        open_tab(&mut app, B);
        assert!(app.autosave_tabs().is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), other);
        // Reported once, then retried quietly.
        let now = Instant::now();
        app.autosave.due = Some(now);
        assert!(app.autosave_tick(now));
        app.info = None;
        app.autosave.due = Some(now);
        assert!(!app.autosave_tick(now));
        assert!(app.info.is_none());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), other);
    }

    #[test]
    fn a_restore_in_progress_is_not_replaced_by_the_tabs_open_so_far() {
        let Fixture { _scratch: _keep, mut app, file } = fixture("cs-autosave-restore");
        let row = |id: &str| Entry {
            id: id.into(),
            account: "main".into(),
            cwd: "C:/a".into(),
            active: false,
            chat: None,
            opencode: false,
            panes: None,
        };
        let text = super::super::encode([row(A), row(B)]);
        std::fs::write(&file, &text).unwrap();
        app.restore.load_snapshot(&file).unwrap();
        app.restore.pending = decode(&text);
        // Offered and not yet answered, or with A reopened and B still to come.
        assert!(!app.autosave_tabs().unwrap());
        open_tab(&mut app, A);
        app.restore.pending.pop_front();
        assert!(!app.autosave_tabs().unwrap());
        app.restore.waiting = app.restore.pending.pop_front();
        assert!(!app.autosave_tabs().unwrap());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
        // Finished: the open tabs are saved again.
        app.restore.waiting = None;
        assert!(app.autosave_tabs().unwrap());
        assert_eq!(saved(&file), [A]);
    }

    #[test]
    fn never_clears_the_saved_tabs_once() {
        let Fixture { _scratch: _keep, mut app, file } = fixture("cs-autosave-never");
        open_tab(&mut app, A);
        assert!(app.autosave_tabs().unwrap());
        app.win_file.restore_tabs = RestoreTabs::Never;
        assert!(app.autosave_tabs().unwrap());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "[]");
        assert!(!app.autosave_tabs().unwrap());
    }

    #[test]
    fn a_tab_whose_program_is_not_running_keeps_no_launched_id() {
        let mut tabs = crate::tabs::Tabs::default();
        let new = NewTab { label: "t".into(), color: [0; 3], session: Some(A.into()), account: Some("main".into()) };
        let tab = tabs.open(new, Term::empty((8, 4)));
        let t = tabs.get_mut(tab).unwrap();
        t.cwd = Some(std::env::temp_dir());
        t.resume_id = None;
        // Not running (no program): no claim to keep, as at exit.
        assert!(rows(&tabs, true).is_empty());
        assert!(rows(&tabs, false).is_empty());
    }
}
