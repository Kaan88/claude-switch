//! Claude tabs that sit idle give their memory back (owner, 2026-12-01: "memory usage is too high
//! with 4-5 tabs open"; `docs/DESIGN.md`, "Idle tabs and memory"). Every Claude tab runs its own
//! Claude Code, 680-950 MB each and growing, with its MCP servers and shells beside it; one
//! process cannot serve several tabs.
//!
//! A tab is idle while it is not the one shown and its Claude Code is at rest by the same facts a
//! goal's reminder waits for (`view::chat::goal::unrest_for_memory`): no turn, nothing asking, no
//! send on its way, no subagent, background shell or task still to report. Any new transcript
//! record or key starts the idle time again. After [`TRIM_AFTER`] Switch asks Windows to empty
//! the working set of the tab's whole process tree: the memory comes back at once, the processes
//! keep running and page back in when used.
//!
//! With Settings › Sessions › "Sleep idle Claude tabs" on (off by default), a tab idle for that
//! long with nothing that ending it would lose (`sleep_hold`) sleeps: its Claude Code is ended as
//! closing the tab ends it, and the tab keeps its place, transcript view, goal and message box.
//! While it sleeps it holds its session as an open tab does, and nothing is sent to it (Chat's
//! gate reads a tab without a program as ended). Shown again, or wanted by a goal, rename or
//! handover, it wakes: the session is resumed in it with `--resume` by the reopening's launch,
//! with a new pane that sends nothing before Claude Code's prompt is idle.
use std::time::{Duration, Instant};

use crate::state::AppState;

/// How long a tab sits idle before its memory is given back.
pub const TRIM_AFTER: Duration = Duration::from_secs(5 * 60);
/// How often the idle tabs are looked at.
pub const LOOK: Duration = Duration::from_secs(30);

/// A tab's idle time and what was done about it.
#[derive(Debug, Default)]
pub struct Rest {
    /// Since when the tab has been seen idle, with its transcript at `mark`.
    since: Option<Instant>,
    mark: Option<(u64, u64)>,
    /// Its memory was given back during this idle time.
    trimmed: bool,
    /// Its Claude Code was ended to be resumed when the tab is wanted again.
    asleep: Option<Asleep>,
}

/// What a sleeping tab resumes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asleep {
    pub session: String,
    pub account: String,
    /// When waking it was last tried without success: tried again after [`WAKE_RETRY`].
    failed: Option<Instant>,
    /// Since when the wakes have failed, and whether the user was told.
    failing_since: Option<Instant>,
    reported: bool,
}

/// How soon a wake that failed is tried again while the tab is wanted (the process that was ended
/// may still be on its way out, and its session counts as running until it is gone).
const WAKE_RETRY: Duration = Duration::from_secs(2);
/// How long the session may still count as running before that is reported: then it is open
/// somewhere else (another window or terminal resumed it while the tab slept).
const STILL_RUNNING: Duration = Duration::from_secs(10);

impl Rest {
    /// One look at the tab: `idle` with its transcript at `mark` and the last key at `input`, or
    /// not idle (`None`). How long it has been idle since anything happened.
    fn look(&mut self, idle: Option<((u64, u64), Option<Instant>)>, now: Instant) -> Duration {
        let Some((mark, input)) = idle else {
            (self.since, self.mark, self.trimmed) = (None, None, false);
            return Duration::ZERO;
        };
        let since = self.since.filter(|since| self.mark == Some(mark) && input.is_none_or(|at| at <= *since));
        if since.is_none() {
            (self.since, self.mark, self.trimmed) = (Some(now), Some(mark), false);
        }
        now.saturating_duration_since(self.since.unwrap_or(now))
    }

    /// The tab sleeps: its Claude Code was ended, and the session is resumed when it is wanted.
    pub fn asleep(&self) -> Option<&Asleep> {
        self.asleep.as_ref()
    }

    /// The tab's memory is to be given back now (once per idle time).
    fn due_trim(&mut self, idle_for: Duration) -> bool {
        idle_for >= TRIM_AFTER && !std::mem::replace(&mut self.trimmed, true)
    }
}

/// What one look decided for the tabs.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Due {
    /// Tabs whose memory is to be given back.
    pub trim: Vec<u64>,
    /// Tabs whose Claude Code is to be ended until they are wanted again.
    pub sleep: Vec<u64>,
}

impl AppState {
    /// Looks at the Claude tabs every [`LOOK`]: the idle ones' memory is given back, and with the
    /// setting on, the ones idle long enough sleep. A sleeping tab that is wanted wakes first, on
    /// every call. `minimized`: the window is, and its shown tab counts as hidden.
    pub(crate) fn memory_tick(&mut self, now: Instant, minimized: bool) {
        let woken = self.wake_wanted(now);
        if self.memory_look.is_some_and(|at| at > now) && !woken {
            return;
        }
        let asleep = self.tabs.list.iter().any(|t| t.memory.asleep.is_some());
        let watched = !self.source.is_demo() && self.tabs.list.iter().any(|t| t.pane.is_some() && t.term.running());
        // A wake that failed is tried again soon; otherwise the next look.
        let retry = self.tabs.list.iter().any(|t| t.memory.asleep.is_some() && self.tab_wanted(t));
        self.memory_look = match (watched || asleep, retry) {
            (_, true) => Some(now + WAKE_RETRY),
            (true, false) => Some(now + LOOK),
            (false, false) => None,
        };
        if !watched {
            return;
        }
        let due = self.memory_due(now, minimized);
        let roots: Vec<u32> =
            due.trim.iter().filter_map(|id| self.tabs.get(*id)?.term.pty.as_ref().map(|pty| pty.pid())).collect();
        if !roots.is_empty() {
            // A snapshot of every process and a call per process: off the window's thread.
            let _ = std::thread::Builder::new().name("trim-idle-tabs".into()).spawn(move || {
                for root in roots {
                    trim_tree(root);
                }
            });
        }
        for id in due.sleep {
            self.sleep_tab(id);
        }
    }

    /// One look at every tab's idle time: what is to be done now.
    pub(crate) fn memory_due(&mut self, now: Instant, minimized: bool) -> Due {
        let shown = if minimized { None } else { self.tabs.active };
        let prefs = self.config.idle_tabs;
        let sleep_after = Duration::from_secs(u64::from(prefs.sleep_minutes) * 60);
        let mut due = Due::default();
        let ids: Vec<u64> = self.tabs.list.iter().map(|t| t.id).collect();
        for id in ids {
            // The tab shown never sleeps, behind a minimized window too: it would wake at once.
            let may_sleep =
                prefs.sleep_minutes > 0 && Some(id) != self.tabs.active && self.sleep_hold(id, now).is_none();
            let Some(tab) = self.tabs.get_mut(id) else { continue };
            let idle = (Some(tab.id) != shown && crate::view::chat::goal::unrest_for_memory(tab, now, false).is_none())
                .then(|| crate::view::chat::goal::activity(tab))
                .flatten();
            let idle_for = tab.memory.look(idle, now);
            if may_sleep && idle_for >= sleep_after {
                due.sleep.push(id);
            } else if prefs.trim && tab.memory.due_trim(idle_for) {
                due.trim.push(id);
            }
        }
        due
    }

    /// Why the tab may not sleep now, beside its idle time: what ending its Claude Code would
    /// lose or break. Everything that runs, waits or is on its way (`unrest_for_memory`, strict:
    /// an input line holding text too), a goal that may still send, a handover being written for
    /// its session, and a session that is not verified (it could not be resumed for sure).
    pub(crate) fn sleep_hold(&self, id: u64, now: Instant) -> Option<&'static str> {
        let tab = self.tabs.get(id)?;
        if tab.memory.asleep.is_some() {
            return Some("it sleeps");
        }
        if let Some(why) = crate::view::chat::goal::unrest_for_memory(tab, now, true) {
            return Some(why);
        }
        let session = tab.resume_id.as_deref().filter(|id| tab.session.as_deref() == Some(*id));
        let Some(session) = session else { return Some("its session is not verified") };
        if tab.account.is_none() || tab.cwd.is_none() || tab.signing_in || tab.opencode.is_some() {
            return Some("not a session tab");
        }
        if tab.pane.as_ref().is_some_and(|pane| pane.chat.identity_unverified || pane.chat.awaiting_transcript) {
            return Some("its session is not verified");
        }
        if tab.goal.as_ref().is_some_and(claude_switch_core::goal::Goal::active)
            || matches!(tab.goal_over, claude_switch_core::goal::Over::Pending(_))
        {
            return Some("a goal may still send");
        }
        let job = self.compact.jobs.of(session);
        if self.auto_handover_making(id)
            || tab.auto.background_status(Some(session)).is_some()
            || job.is_some_and(|job| !matches!(job.state, crate::handover_jobs::State::Failed(_)))
        {
            return Some("a handover is being written");
        }
        None
    }

    /// Ends the tab's Claude Code (as closing the tab does) and keeps the tab, its pane and its
    /// draft until it is wanted again.
    pub(crate) fn sleep_tab(&mut self, id: u64) {
        let Some(tab) = self.tabs.get_mut(id) else { return };
        let (Some(session), Some(account)) = (tab.resume_id.clone(), tab.account.clone()) else { return };
        tab.memory.asleep = Some(Asleep { session, account, failed: None, failing_since: None, reported: false });
        // Dropping the terminal's program ends it and what shares its console (MCP servers, shells).
        drop(tab.term.pty.take());
    }

    /// The tab is wanted: shown, or something of Switch's is to go to it (a goal resumed while it
    /// slept, a rename or a handover set for it).
    fn tab_wanted(&self, tab: &crate::tabs::Tab) -> bool {
        self.tabs.active == Some(tab.id)
            || tab.goal.as_ref().is_some_and(claude_switch_core::goal::Goal::active)
            || matches!(tab.goal_over, claude_switch_core::goal::Over::Pending(_))
            || tab.cli_rename.is_some()
            || tab.in_place.is_some()
    }

    /// Wakes the sleeping tabs that are wanted (a failed wake waits [`WAKE_RETRY`]). True when
    /// one woke.
    pub(crate) fn wake_wanted(&mut self, now: Instant) -> bool {
        let wanted: Vec<u64> = self
            .tabs
            .list
            .iter()
            .filter(|t| {
                t.memory.asleep.as_ref().is_some_and(|a| a.failed.is_none_or(|at| now >= at + WAKE_RETRY))
                    && self.tab_wanted(t)
            })
            .map(|t| t.id)
            .collect();
        let mut woken = false;
        for id in wanted {
            woken |= self.wake_tab(id, now);
        }
        woken
    }

    /// Resumes a sleeping tab's session in it (`relaunch_tab`): the same launch as reopening the
    /// session, so the safeguard against a session open twice applies. The new Claude Code is sent
    /// nothing until its prompt is idle, as for any reopened tab. A wake that fails leaves the tab
    /// asleep with its pane and draft, and is tried again while the tab is wanted; only a refusal
    /// that is not about the old process still ending is reported, once.
    pub(crate) fn wake_tab(&mut self, id: u64, now: Instant) -> bool {
        let Some(tab) = self.tabs.get_mut(id) else { return false };
        let Some(asleep) = tab.memory.asleep.as_mut() else { return false };
        // Noted before the launch: nothing it calls can start a second one meanwhile.
        asleep.failed = Some(now);
        let since = *asleep.failing_since.get_or_insert(now);
        let asleep = asleep.clone();
        let refused = |refusal: claude_switch_core::Refusal| match refusal {
            // The ended process may still be on its way out: said only if it lasts.
            claude_switch_core::Refusal::AlreadyRunning(_) if now.saturating_duration_since(since) < STILL_RUNNING => {
                None
            }
            other => Some(other.to_string()),
        };
        let session = self.by_id.get(&asleep.session).and_then(|&i| self.sessions.get(i)).cloned();
        let result = match session {
            None => Err(Some("its session is no longer listed".to_owned())),
            Some(session) => {
                self.prepare_resume(&session, &asleep.account, claude_switch_core::App::Cli).map_err(refused).and_then(
                    |launch| {
                        // As every launch of a session: checked and noted under the launch lock.
                        let reservation =
                            self.source.reserve(&self.config, &asleep.session, &asleep.account).map_err(refused)?;
                        let started = self.relaunch_tab(id, &launch, &asleep.session, &asleep.account);
                        if let Some(Err(error)) = reservation.map(|r| r.finish(started.is_ok())) {
                            self.error("Could not finish the launch record", error.to_string());
                        }
                        started.map_err(|e| Some(e.to_string()))
                    },
                )
            }
        };
        let Some(tab) = self.tabs.get_mut(id) else { return false };
        match result {
            Ok(()) => {
                tab.memory = Rest::default();
                true
            }
            Err(why) => {
                if let Some(why) = why
                    && let Some(asleep) = tab.memory.asleep.as_mut()
                    && !std::mem::replace(&mut asleep.reported, true)
                {
                    self.error("Could not wake the tab", format!("Claude Code was not started again: {why}"));
                }
                false
            }
        }
    }
}

/// What giving a process tree's memory back did: how many processes, and their working sets
/// before and after in bytes (those that could be read).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Trimmed {
    pub processes: usize,
    pub before: u64,
    pub after: u64,
}

/// Empties the working set of `root` and every process under it.
#[cfg(not(windows))]
pub fn trim_tree(_root: u32) -> Trimmed {
    Trimmed::default()
}

/// Empties the working set of `root` and every process under it (`SetProcessWorkingSetSizeEx`
/// with both sizes -1: "removes as many pages as possible from the working set"). Nothing is
/// ended or limited: the pages go to the standby list and come back on first use.
#[cfg(windows)]
pub fn trim_tree(root: u32) -> Trimmed {
    let tree = crate::resume_tabs::process::Processes::current().tree(root, win::started);
    let mut out = Trimmed::default();
    for pid in tree {
        let Some(process) = win::Process::open(pid) else { continue };
        out.processes += 1;
        out.before += process.working_set().unwrap_or(0);
        process.trim();
        out.after += process.working_set().unwrap_or(0);
    }
    out
}

#[cfg(windows)]
pub(crate) mod win {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
    use windows_sys::Win32::System::Memory::SetProcessWorkingSetSizeEx;
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA, PROCESS_VM_READ,
    };

    /// A process opened to read and empty its working set; closed when dropped.
    pub struct Process(HANDLE);

    impl Process {
        pub fn open(pid: u32) -> Option<Self> {
            let access = PROCESS_SET_QUOTA | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ;
            // SAFETY: plain call; a null handle means it could not be opened.
            let handle = unsafe { OpenProcess(access, 0, pid) };
            (!handle.is_null()).then_some(Self(handle))
        }

        /// The process's working set in bytes.
        pub fn working_set(&self) -> Option<u64> {
            let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
            let mut counters = PROCESS_MEMORY_COUNTERS { cb: size, ..Default::default() };
            // SAFETY: the handle is open with the rights the call needs; `counters` is as large as `size` says.
            let ok = unsafe { K32GetProcessMemoryInfo(self.0, &mut counters, size) };
            (ok != 0).then_some(counters.WorkingSetSize as u64)
        }

        pub fn trim(&self) -> bool {
            // SAFETY: the handle is open with PROCESS_SET_QUOTA; -1 for both sizes empties the set.
            unsafe { SetProcessWorkingSetSizeEx(self.0, usize::MAX, usize::MAX, 0) != 0 }
        }

        /// When the process was started (100 ns since 1601).
        pub fn started(&self) -> Option<u64> {
            let mut times = [FILETIME::default(); 4];
            let [created, exited, kernel, user] = &mut times;
            // SAFETY: the handle is open with PROCESS_QUERY_LIMITED_INFORMATION; four writable FILETIMEs.
            let ok = unsafe { GetProcessTimes(self.0, created, exited, kernel, user) };
            (ok != 0).then(|| (u64::from(times[0].dwHighDateTime) << 32) | u64::from(times[0].dwLowDateTime))
        }
    }

    impl Drop for Process {
        fn drop(&mut self) {
            // SAFETY: this handle is owned here and closed exactly once.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// When the process `pid` was started, if it can be read.
    pub fn started(pid: u32) -> Option<u64> {
        // SAFETY: plain call; a null handle means it could not be opened.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        (!handle.is_null()).then_some(Process(handle))?.started()
    }
}

#[cfg(test)]
mod tests;
