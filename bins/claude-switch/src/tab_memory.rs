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
use crate::stream_tab::LEAVE_WAIT;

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
    /// Sleeping's `/exit`, typed at this time, could not be taken back yet: tried again at each
    /// look while the line still reads exactly `/exit` and nothing was typed since (round 2,
    /// W2-N1). Left otherwise: the line is then someone's.
    take_back: Option<Instant>,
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
    /// Its Claude Code was asked to leave and its program is not yet dropped (review F46).
    leaving: Option<Leaving>,
    /// Not idle: the layout moved the session to the other engine (docs/JSON-MODE.md, "Terminal
    /// view and Chat together"). The tab is shown, so it wakes as soon as the old process is gone,
    /// in the engine its layout now asks for, and the 20-second launch guard is skipped: Switch
    /// ended that process itself and saw it gone.
    pub moving: bool,
    /// Flags the wake adds to the resume: what the ended JSON-mode process had set
    /// (`--permission-mode`).
    pub carry: Vec<String>,
    /// A JSON-mode tab put to sleep where it stands (not moving): Chat has no terminal drawer.
    pub json: bool,
    /// A JSON tab moved before it ever spawned. Its id names a new session.
    fresh_launch: Option<Box<claude_switch_core::Launch>>,
}

/// A gentle end: `/exit` typed at the idle, empty prompt, Enter a moment later (as one write it
/// would be taken for a paste) once the input reads exactly `/exit`, the program dropped once it
/// has gone or after [`LEAVE_GRACE`]. Both keys go through the gate's checks and write (review
/// V3-N1): anything else on the screen and sleeping gives up, the tab staying awake.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Leaving {
    /// When `/exit` was typed, or, once entered, when its Enter went.
    since: Instant,
    /// The screen's epoch when `/exit` was typed: its echo is a later frame.
    epoch: u64,
    entered: bool,
    /// A move's wait for the JSON process was explained on the tab.
    told: bool,
}

/// What a move says on the tab once its JSON process has not left within [`LEAVE_WAIT`].
pub(crate) const MOVE_WAITS: &str =
    "Waiting for Claude Code's background work to end before the terminal starts. Closing the tab ends it.";

/// How long Claude Code has to leave on its own after the Enter before the program is ended as
/// closing the tab ends it (it saves its state, runs its SessionEnd hook and lets its lock go).
const LEAVE_GRACE: Duration = Duration::from_secs(8);
/// The pause between the typed `/exit` and its Enter, and how often a leaving tab is looked at.
const LEAVE_STEP: Duration = Duration::from_secs(1);
/// How long the typed `/exit` may take to show exactly on the input before sleeping gives up.
const LEAVE_ECHO: Duration = Duration::from_secs(3);

impl Asleep {
    /// An unstarted launch being moved has no transcript of its own yet.
    pub(crate) fn has_started(&self) -> bool {
        self.fresh_launch.is_none()
    }
    #[cfg(test)]
    pub(crate) fn for_test(failing_since: Instant) -> Self {
        Self {
            session: String::new(),
            account: String::new(),
            failed: None,
            failing_since: Some(failing_since),
            reported: false,
            leaving: None,
            moving: false,
            carry: Vec::new(),
            json: false,
            fresh_launch: None,
        }
    }

    /// How long a failed wake waits before the next try: soon while the ended process may still be
    /// on its way out, then slower for a session that is open somewhere else (review F45: each try
    /// scans the running sessions on the window's thread).
    pub(crate) fn retry_after(&self, now: Instant) -> Duration {
        match now.saturating_duration_since(self.failing_since.unwrap_or(now)) {
            d if d < STILL_RUNNING => WAKE_RETRY,
            d if d < 6 * STILL_RUNNING => 5 * WAKE_RETRY,
            _ => 15 * WAKE_RETRY,
        }
    }
}

/// How soon a wake that failed is tried again while the tab is wanted (the process that was ended
/// may still be on its way out, and its session counts as running until it is gone).
const WAKE_RETRY: Duration = Duration::from_secs(2);
/// How long the session may still count as running before that is reported: then it is open
/// somewhere else (another window or terminal resumed it while the tab slept).
const STILL_RUNNING: Duration = Duration::from_secs(10);
/// The longest wait between tries of a wake that keeps failing.
const SLOWEST_RETRY: Duration = Duration::from_secs(30);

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

    #[cfg(test)]
    pub(crate) fn put_asleep(&mut self, asleep: Asleep) {
        self.asleep = Some(asleep);
    }

    pub(crate) fn take_asleep(&mut self) -> Option<Asleep> {
        self.asleep.take()
    }

    /// A JSON-mode tab whose process never started moves to the terminal: nothing to end, it
    /// wakes in the engine its layout asks for at the next look (`stream_tab`).
    pub(crate) fn put_asleep_for_move(
        &mut self,
        session: String,
        account: String,
        fresh_launch: Option<claude_switch_core::Launch>,
    ) {
        self.asleep = Some(Asleep {
            session,
            account,
            failed: None,
            failing_since: None,
            reported: false,
            leaving: None,
            moving: true,
            carry: Vec::new(),
            json: false,
            fresh_launch: fresh_launch.map(Box::new),
        });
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
        // A tab shown while its `/exit` waits for the Enter gives up first and stays awake.
        let leaving = self.finish_leaving(now);
        let woken = self.wake_wanted(now);
        if self.memory_look.is_some_and(|at| at > now) && !woken && !leaving {
            return;
        }
        let asleep = self.tabs.list.iter().any(|t| t.memory.asleep.is_some());
        let watched = !self.source.is_demo() && self.tabs.list.iter().any(|t| t.pane.is_some() && t.term.running());
        // A wake that failed is tried again soon; otherwise the next look.
        let retry = self
            .tabs
            .list
            .iter()
            .filter_map(|t| t.memory.asleep.as_ref().filter(|_| self.tab_wanted(t)))
            .map(|a| a.retry_after(now))
            .min();
        let leaving = self
            .tabs
            .list
            .iter()
            .any(|t| t.memory.take_back.is_some() || t.memory.asleep.as_ref().is_some_and(|a| a.leaving.is_some()));
        self.memory_look = match (watched || asleep, retry) {
            _ if leaving => Some(now + LEAVE_STEP),
            (_, Some(after)) => Some(now + after),
            (true, None) => Some(now + LOOK),
            (false, None) => None,
        };
        if !watched {
            return;
        }
        let due = self.memory_due(now, minimized);
        let roots: Vec<u32> = due.trim.iter().filter_map(|id| self.tabs.get(*id)?.term.pid()).collect();
        if !roots.is_empty() {
            // A snapshot of every process and a call per process: off the window's thread.
            let _ = std::thread::Builder::new().name("trim-idle-tabs".into()).spawn(move || {
                for root in roots {
                    trim_tree(root);
                }
            });
        }
        for id in due.sleep {
            self.sleep_tab(id, now);
        }
    }

    /// One look at every tab's idle time: what is to be done now.
    pub(crate) fn memory_due(&mut self, now: Instant, minimized: bool) -> Due {
        let active = self.tabs.active;
        let shown = if minimized { None } else { active };
        let prefs = self.config.idle_tabs;
        let sleep_after = Duration::from_secs(u64::from(prefs.sleep_minutes) * 60);
        let mut due = Due::default();
        let mut followed = false;
        let ids: Vec<u64> = self.tabs.list.iter().map(|t| t.id).collect();
        for id in ids {
            // The tab shown never sleeps, behind a minimized window too: it would wake at once.
            let may_sleep =
                prefs.sleep_minutes > 0 && Some(id) != self.tabs.active && self.sleep_hold(id, now).is_none();
            let Some(tab) = self.tabs.get_mut(id) else { continue };
            if Some(id) != active {
                // Nothing else reads a hidden tab's transcript (review F16).
                followed |= crate::view::chat::goal::refresh_for_memory(tab, now);
            }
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
        if followed {
            // A tab went on in another session: the list shows it so (as the shown tab's read does).
            self.rebuild_view();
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
        if tab.stream.as_ref().is_some_and(|st| st.waiting.is_some()) {
            return Some("Claude Code has not started");
        }
        if let Some(st) = &tab.stream {
            if st.ended || st.leaving.is_some() {
                return Some("Claude Code does not run");
            }
            if let Some(why) = st.session.background_hold() {
                return Some(why);
            }
            if st.session.awaiting_stop_text() {
                return Some("Stop has not been answered");
            }
            if st.session.identity_lost() {
                return Some("Claude Code named another session");
            }
        }
        if let Some(why) = crate::view::chat::goal::unrest_for_memory(tab, now, true) {
            return Some(why);
        }
        if tab.pane.as_ref().is_some_and(|pane| pane.chat.holds_pictures()) {
            return Some("a picture waits in the message box");
        }
        if tab.pane.as_ref().is_some_and(|pane| pane.chat.mode_changed_on(&tab.term.screen)) {
            return Some("a permission mode is set");
        }
        let session = tab.resume_id.as_deref().filter(|id| tab.session.as_deref() == Some(*id));
        let Some(session) = session else { return Some("its session is not verified") };
        if tab.account.is_none() || tab.cwd.is_none() || tab.signing_in || tab.opencode.is_some() {
            return Some("not a session tab");
        }
        if tab.pane.as_ref().is_some_and(|pane| pane.chat.identity_unverified || pane.chat.awaiting_transcript) {
            return Some("its session is not verified");
        }
        if tab.goal.as_ref().is_some_and(claude_switch_core::goal::Goal::active) || tab.goal_over_may_go() {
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
    /// draft until it is wanted again. Read again just before: what would be lost (`sleep_hold`)
    /// and the screen the `/exit` goes to; if either says no, the tab stays awake.
    pub(crate) fn sleep_tab(&mut self, id: u64, now: Instant) {
        if self.tabs.active == Some(id) {
            return;
        }
        self.sleep_tab_as(id, now, false);
    }

    /// Sleeps the tab; `moving`: for a move to the other engine, the tab shown (`stream_tab`).
    /// Whether it went to sleep (its Claude Code asked to leave, or gone).
    pub(crate) fn sleep_tab_as(&mut self, id: u64, now: Instant, moving: bool) -> bool {
        if !moving && self.tabs.get(id).and_then(|t| t.stream.as_ref()).is_some_and(|st| st.switch_when_idle) {
            return false;
        }
        if self.sleep_hold(id, now).is_some() {
            return false;
        }
        let Some(tab) = self.tabs.get(id) else { return false };
        let (Some(session), Some(account)) = (tab.resume_id.clone(), tab.account.clone()) else { return false };
        let approval = if tab.resume_withdrawn {
            None
        } else {
            tab.resume_approval.as_ref().filter(|a| a.account == account).map(|a| {
                let mut approval = a.clone();
                approval.follow_running_session(&session, self.indexed_owner(&session));
                approval
            })
        };
        let Some(tab) = self.tabs.get_mut(id) else { return false };
        tab.resume_approval = approval;
        let mut asleep = Asleep {
            session,
            account,
            failed: None,
            failing_since: None,
            reported: false,
            leaving: None,
            moving,
            carry: Vec::new(),
            json: tab.stream.is_some() && !moving,
            fresh_launch: None,
        };
        if let Some(st) = tab.stream.as_mut() {
            // JSON mode: stdin closed, the process followed until it has gone (`finish_leaving`).
            asleep.carry = crate::stream_tab::carried(&st.session);
            st.leave(now);
            asleep.leaving = Some(Leaving { since: now, epoch: 0, entered: true, told: false });
            tab.memory.asleep = Some(asleep);
            return true;
        }
        use crate::view::chat::goal::{Exit, exit_type};
        match exit_type(tab, now) {
            // Asked to leave first (review F46); the program is dropped when it has, or in time.
            Exit::Typed(epoch) => asleep.leaving = Some(Leaving { since: now, epoch, entered: false, told: false }),
            // Not Claude Code's idle, empty input now (review V3-N1): awake, tried at a later look.
            Exit::Held => return false,
            Exit::NotRunning => drop(tab.term.pty.take()),
        }
        tab.memory.asleep = Some(asleep);
        true
    }

    /// Follows the sleeping tabs that were asked to leave: Enter after the typed `/exit` once the
    /// input reads exactly that (review V3-N1), and the program dropped (ending what shares its
    /// console: MCP servers, shells) once it has gone, or [`LEAVE_GRACE`] after the Enter as
    /// closing the tab ends it. A tab shown, a key typed, anything else on the screen, or no exact
    /// echo within [`LEAVE_ECHO`]: no Enter, the `/exit` taken back while it is still exactly
    /// that, and the tab stays awake. True while some are still leaving.
    pub(crate) fn finish_leaving(&mut self, now: Instant) -> bool {
        use crate::view::chat::goal::{exit_enter, exit_keys_since, exit_runs, exit_still_typed, exit_take_back};
        let active = self.tabs.active;
        let mut any = false;
        for tab in &mut self.tabs.list {
            if let Some(since) = tab.memory.take_back {
                if !exit_runs(tab) || !exit_still_typed(tab, since) || exit_take_back(tab, now, since) {
                    tab.memory.take_back = None;
                } else {
                    any = true;
                }
                continue;
            }
            let Some(mut leaving) = tab.memory.asleep.as_ref().and_then(|a| a.leaving) else { continue };
            let moving = tab.memory.asleep.as_ref().is_some_and(|a| a.moving);
            if let Some(st) = tab.stream.as_mut() {
                // A layout switch waits for a clean exit even if background work delays it.
                if !moving {
                    st.poll_leave(now);
                }
                if st.link.running() {
                    if moving && !leaving.told && now.saturating_duration_since(leaving.since) >= LEAVE_WAIT {
                        // Not a silent wait: the move holds for what still runs in it.
                        tab.term.feed(
                            format!(
                                "[0m[?7h
{MOVE_WAITS}
"
                            )
                            .as_bytes(),
                        );
                        if let Some(asleep) = tab.memory.asleep.as_mut() {
                            asleep.leaving = Some(Leaving { told: true, ..leaving });
                        }
                    }
                    any = true;
                    continue;
                }
                st.ended = true;
                tab.stream = None;
                tab.term.program = None;
                if let Some(asleep) = tab.memory.asleep.as_mut() {
                    asleep.leaving = None;
                }
                continue;
            }
            let waited = now.saturating_duration_since(leaving.since);
            if !exit_runs(tab) || leaving.entered && waited >= LEAVE_GRACE {
                if let Some(asleep) = tab.memory.asleep.as_mut() {
                    asleep.leaving = None;
                }
                drop(tab.term.pty.take());
                continue;
            }
            if !leaving.entered {
                // A move leaves the tab shown: being shown does not keep it awake.
                let shown = active == Some(tab.id) && !moving;
                if !shown && waited >= LEAVE_STEP && exit_enter(tab, now, leaving.epoch, leaving.since) {
                    leaving = Leaving { since: now, entered: true, ..leaving };
                    if let Some(asleep) = tab.memory.asleep.as_mut() {
                        asleep.leaving = Some(leaving);
                    }
                } else if shown || waited >= LEAVE_ECHO || exit_keys_since(tab, leaving.since) {
                    // Awake, its idle time starting again; a refused take-back is tried again
                    // at the next looks rather than leaving `/exit` typed (round 2, W2-N1).
                    let taken = exit_take_back(tab, now, leaving.since);
                    let again = (!taken && exit_still_typed(tab, leaving.since)).then_some(leaving.since);
                    tab.memory = Rest { take_back: again, ..Rest::default() };
                    any |= again.is_some();
                    continue;
                }
            }
            any = true;
        }
        any
    }

    /// The tab is wanted: shown, or something of Switch's is to go to it (a goal resumed while it
    /// slept, a rename or a handover set for it).
    fn tab_wanted(&self, tab: &crate::tabs::Tab) -> bool {
        self.tabs.active == Some(tab.id)
            || tab.memory.asleep().is_some_and(|a| a.moving)
            || tab.goal.as_ref().is_some_and(claude_switch_core::goal::Goal::active)
            || tab.goal_over_may_go()
            || tab.cli_rename.is_some()
            || tab.in_place.is_some()
    }

    /// Wakes the sleeping tabs that are wanted (a failed wake waits [`WAKE_RETRY`]). True when
    /// one woke.
    pub(crate) fn wake_wanted(&mut self, now: Instant) -> bool {
        let wanted: Vec<u64> =
            self.tabs
                .list
                .iter()
                .filter(|t| {
                    // A tab still leaving wakes once its program is dropped: never two at once.
                    t.memory.asleep.as_ref().is_some_and(|a| {
                        a.leaving.is_none() && a.failed.is_none_or(|at| now >= at + a.retry_after(now))
                    }) && self.tab_wanted(t)
                })
                .map(|t| t.id)
                .collect();
        let mut woken = false;
        for id in wanted {
            woken |= self.wake_tab(id, now);
        }
        woken
    }

    /// The user's own "Try again" on a tab whose wake keeps failing: the backoff starts again and
    /// the wake is tried now, with the reopening's launch for the same session (`wake_tab`, with
    /// the safeguard against a session open twice). The message box is untouched.
    ///
    /// There is no "Start fresh" beside it (review V3-N2): the owner's meaning of it, resuming the
    /// same session as a normal reopen, is what this already does, and a new conversation in the
    /// tab would change what the tab is (its session, goal, handover and crash-safety record).
    /// A new conversation is a new tab; "Close tab" is the other way out.
    pub(crate) fn retry_wake(&mut self, id: u64, now: Instant) {
        let Some(tab) = self.tabs.get_mut(id) else { return };
        let Some(asleep) = tab.memory.asleep.as_mut() else { return };
        (asleep.failed, asleep.failing_since, asleep.reported) = (None, None, false);
        if let Some(pane) = tab.pane.as_mut() {
            pane.chat.wake_note = None;
        }
        self.wake_tab(id, now);
        // The next look is soon, not at the end of the idle look.
        self.memory_look = Some(now + WAKE_RETRY);
    }

    /// A JSON wake reached its spawn check, but the session could not be reserved yet.
    pub(crate) fn requeue_stream_wake(
        &mut self,
        id: u64,
        mut asleep: Asleep,
        now: Instant,
        refusal: claude_switch_core::Refusal,
    ) {
        use claude_switch_core::Refusal;

        let Some(tab) = self.tabs.get_mut(id) else { return };
        asleep.failed = Some(now);
        let since = *asleep.failing_since.get_or_insert(now);
        let report = !asleep.reported
            && !(matches!(refusal, Refusal::AlreadyRunning(_) | Refusal::Unverified(_))
                && now.saturating_duration_since(since) < STILL_RUNNING);
        asleep.reported |= report;
        let next = now + asleep.retry_after(now);
        tab.memory.asleep = Some(asleep);
        tab.stream = None;
        self.memory_look = Some(self.memory_look.map_or(next, |at| at.min(next)));
        if report {
            self.error("Could not wake the tab", format!("Claude Code was not started again: {refusal}"));
        }
    }

    /// Resumes a sleeping tab's session in it: the same launch as reopening the
    /// session, so the safeguard against a session open twice applies. The new Claude Code is sent
    /// nothing until its prompt is idle, as for any reopened tab. A wake that fails leaves the tab
    /// asleep with its pane and draft, and is tried again while the tab is wanted; only a refusal
    /// that is not about the old process still ending is reported, once.
    pub(crate) fn wake_tab(&mut self, id: u64, now: Instant) -> bool {
        let Some(account) = self.tabs.get(id).and_then(|tab| tab.memory.asleep()).map(|asleep| asleep.account.clone())
        else {
            return false;
        };
        if !self.launch_ready(Some(&account)) {
            return false;
        }
        let Some(tab) = self.tabs.get_mut(id) else { return false };
        let Some(asleep) = tab.memory.asleep.as_mut() else { return false };
        // Noted before the launch: nothing it calls can start a second one meanwhile.
        asleep.failed = Some(now);
        let since = *asleep.failing_since.get_or_insert(now);
        let asleep = asleep.clone();
        let pending_cwd = tab.open_folders.as_ref().and(tab.cwd.clone());
        let refused = |refusal: claude_switch_core::Refusal| match refusal {
            // The ended process may still be on its way out: said only if it lasts.
            claude_switch_core::Refusal::AlreadyRunning(_) if now.saturating_duration_since(since) < STILL_RUNNING => {
                None
            }
            // A record being written as it was read (the check does not wait for it on the
            // window's thread): the next try reads it.
            claude_switch_core::Refusal::Unverified(_) if now.saturating_duration_since(since) < STILL_RUNNING => None,
            other => Some(other.to_string()),
        };
        let session = self.by_id.get(&asleep.session).and_then(|&i| self.sessions.get(i)).cloned();
        use claude_switch_core::{App, Refusal};
        let prepared = if let Some(folder) = pending_cwd.as_ref().filter(|folder| !folder.is_dir()) {
            Err(Refusal::Invalid(format!(
                "The chosen folder {} is unavailable. Choose a folder before opening again.",
                folder.display()
            )))
        } else if let Some(mut launch) = asleep.fresh_launch.as_deref().cloned() {
            if let Some(at) = launch.args.windows(2).position(|pair| pair[0] == "--session-id") {
                launch.args.drain(at..at + 2);
            }
            // Name the same new conversation and let the pane predict its transcript by that id.
            launch.args.splice(..0, ["--session-id".into(), asleep.session.clone()]);
            Ok(launch)
        } else if let Some(mut session) = session {
            if let Some(folder) = pending_cwd {
                session.cwd = folder;
            }
            self.prepare_resume_mode(&session, &asleep.account, App::Cli, None, asleep.moving)
        } else {
            Err(Refusal::Invalid("its session is no longer listed".into()))
        };
        let result = prepared.map_err(refused).and_then(|mut launch| {
            launch.args.extend(asleep.carry.iter().cloned());
            // A JSON wake can wait for trust or verification, and reserves at spawn.
            if let Some(started) = self.try_relaunch_stream_tab(id, &launch, &asleep.session, &asleep.account) {
                started.map_err(|e| Some(e.to_string()))?;
                return if self.tabs.get(id).is_some_and(|tab| tab.memory.asleep().is_some()) {
                    Err(None)
                } else {
                    Ok(())
                };
            }
            self.relaunch_terminal_tab(id, &launch, &asleep.session, &asleep.account, asleep.fresh_launch.is_some())
                .map_err(refused)
        });
        let Some(tab) = self.tabs.get_mut(id) else { return false };
        match result {
            Ok(()) => {
                tab.memory = Rest::default();
                self.sync_duplicates_dialog();
                true
            }
            Err(why) => {
                // The wake has failed for as long as the slowest backoff: the tab says so and
                // offers a way out (`WakeNote`).
                if let Some(asleep) = tab.memory.asleep.as_mut()
                    && asleep.retry_after(now) >= SLOWEST_RETRY
                    && let Some(pane) = tab.pane.as_mut()
                {
                    pane.chat.wake_note = Some(crate::view::chat::WakeNote::Stuck);
                }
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
