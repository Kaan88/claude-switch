//! Waiting marks and notification routing. Transcript reads are bounded and off the UI thread.

use std::path::PathBuf;
use std::time::Instant;

use claude_switch_core::config::Attention;
use claude_switch_core::sessions::{TurnActivity, turn_activity};
use mdshared_app::pool::Pool;
use mdshared_ui::host::Cx;

use crate::state::{AppState, Msg, POLL};
use crate::tabs::{NewTab, Tab};
use crate::tray::{self, Event, Tray};
use crate::tray_menu::{self, Choice};
use crate::usage_warnings::Topic;

use crate::opencode_chat::types::{Ask, RunState, Status};

/// (asking session, request ID, is form) -> seen. No request contents.
pub(crate) type RequestMarks = std::collections::BTreeMap<(String, String, bool), bool>;

#[derive(Default)]
struct OpenCodeAttention {
    turn: u64,
    running: bool,
    deleted: bool,
    requests: RequestMarks,
    suspended: bool,
    // Confirmed child lists can arrive after the root snapshot.
    restoring: RequestMarks,
    restore_mark: bool,
}

pub struct TabAttention {
    opencode: Option<Box<OpenCodeAttention>>,
    pub marked: bool,
    /// A pending terminal signal; true means the user already saw the tab.
    bell: Option<bool>,
    permission_visible: bool,
    pub(crate) working: bool,
    prompt: Option<u64>,
    consumed: bool,
    started: u64,
    transcript: Option<claude_switch_core::Session>,
    stamp: Option<FileStamp>,
}

impl Default for TabAttention {
    fn default() -> Self {
        Self {
            opencode: None,
            marked: false,
            bell: None,
            permission_visible: false,
            working: false,
            prompt: None,
            consumed: false,
            started: claude_switch_core::usage::now_ms(),
            transcript: None,
            stamp: None,
        }
    }
}

impl TabAttention {
    pub(crate) fn pending_signal(&self) -> bool {
        self.bell.is_some() || self.opencode.as_ref().is_some_and(|o| o.restore_mark)
    }

    pub(crate) fn request_marks(&self) -> RequestMarks {
        let Some(o) = &self.opencode else { return RequestMarks::new() };
        let mut marks = o.restoring.clone();
        marks.extend(o.requests.clone());
        marks
    }

    pub(crate) fn restore_requests(&mut self, requests: RequestMarks) {
        self.opencode =
            Some(Box::new(OpenCodeAttention { restoring: requests, suspended: true, ..Default::default() }));
    }

    pub(crate) fn chat_status(&mut self, status: &Status, attended: bool) -> bool {
        let old = self.opencode.get_or_insert_with(Default::default);
        let running = matches!(status.run, RunState::Running | RunState::Stopping);
        let new_turn = old.turn != status.turn_number;
        let ended = !running && (old.running || new_turn);
        let deleted = status.deleted || status.session_missing;
        let mut alert = ended || (deleted && !old.deleted);
        let mut clear = new_turn || (running && !old.running);
        old.turn = status.turn_number;
        old.running = running;
        old.deleted = deleted;

        // Sync temporarily hides cards. A new revision after reconnect is
        // still the same request, and child sessions may reuse a root ID.
        let mut save = false;
        old.suspended = status.session_sync_pending || status.wrong_location || deleted;
        if !old.suspended {
            let requests: RequestMarks = status
                .asks
                .iter()
                .map(|ask| {
                    let key = (ask.key().session.clone(), ask.id().to_owned(), matches!(ask, Ask::Form(_)));
                    let restored = old.restoring.remove(&key);
                    old.restore_mark |= restored == Some(false) && !attended;
                    let seen = old.requests.get(&key).copied().or(restored);
                    alert |= seen.is_none();
                    (key, attended || seen == Some(true))
                })
                .collect();
            save = requests != old.requests;
            let unseen = requests.values().any(|seen| !*seen);
            let was_unseen = old.requests.values().any(|seen| !*seen);
            clear |= was_unseen && !unseen;
            old.restoring.retain(|(session, id, form), _| {
                let lists = &status.request_lists;
                let rows = if *form { &lists.forms } else { &lists.permissions };
                rows.get(session).is_none_or(|list| list.ids.contains(id))
            });
            old.requests = requests;
        }
        // A parent restarting does not answer its child's question.
        clear &= old.requests.values().all(|seen| *seen);
        if clear || alert {
            self.marked = false;
            self.consumed = false;
            self.bell = None;
        }
        if alert {
            self.signal(attended);
        }
        save
    }

    pub fn terminal(&mut self, screen: &mut mdshared_term::Screen, output: bool, attended: bool) -> bool {
        let bell = screen.take_bell();
        let mut waiting = bell;
        if output {
            let permission = screen_permission_prompt(screen) || crate::view::chat::run_anyway_waits(screen);
            waiting |= permission && !self.permission_visible;
            self.permission_visible = permission;
        }
        if waiting {
            self.bell = Some(attended || self.bell == Some(true));
        }
        bell
    }

    /// A stream tab wants the user (a request arrived, a turn ended): the same signal a bell or a
    /// permission prompt on a terminal's screen gives. `attended`: the user sees the tab now.
    pub fn signal(&mut self, attended: bool) {
        self.bell = Some(attended || self.bell == Some(true));
    }

    pub fn transcript(&self) -> Option<&claude_switch_core::Session> {
        self.transcript.as_ref()
    }

    pub fn clear_transcript(&mut self) {
        self.marked = false;
        self.working = false;
        self.prompt = None;
        self.consumed = false;
        self.transcript = None;
        self.stamp = None;
    }

    fn observe(&mut self, sample: Option<(u64, TurnActivity)>, visible: bool, mode: Attention) -> bool {
        let mut waiting = false;
        if let Some((stamp, turn)) = sample {
            if turn.prompt.is_some() && turn.prompt != self.prompt {
                // A bell may have arrived before the first readable record for this tab.
                if self.prompt.is_some() {
                    self.consumed = false;
                    self.marked = false;
                }
                self.prompt = turn.prompt;
            }
            let fresh = turn.waiting_since.map_or(stamp >= self.started, |at| at >= (self.started / 1000) as i64);
            // An old unfinished prompt in a resumed conversation is not a live turn.
            self.working = stamp >= self.started && turn.prompt.is_some() && !turn.waiting;
            waiting = turn.waiting && fresh;
        }
        if let Some(old) = &mut self.opencode {
            self.marked |= std::mem::take(&mut old.restore_mark);
        }
        let bell = self.bell.take();
        waiting |= bell.is_some();
        let seen = visible || bell == Some(true);
        if seen && let Some(old) = self.opencode.as_mut().filter(|old| !old.suspended || self.marked) {
            for seen in old.requests.values_mut() {
                *seen = true;
            }
        }
        if seen || mode == Attention::Off {
            self.marked = false;
        }
        if !waiting || std::mem::replace(&mut self.consumed, true) || seen || mode == Attention::Off {
            return false;
        }
        self.marked = true;
        mode == Attention::ToastAndMark
    }
}

/// How many rows above its footer a permission prompt's choices and question may use.
const PROMPT_ROWS: usize = 24;
/// How many rows one long choice may wrap onto.
const CHOICE_WRAP: usize = 4;

pub(crate) const OUTSIDE_READ_TITLE: &str = "Read outside the working directories";
pub(crate) const OUTSIDE_READ_ASK: &str = "Allow this read outside the working directories?";
pub(crate) const OUTSIDE_READ_CHOICES: [&str; 4] = [
    "Yes, and keep allowing any reads outside the working directories",
    "No, and block reads outside the working directories from now on",
    "No, and ask again next time",
    "Yes, but ask again next time",
];

/// A permission prompt's footer: "Esc to cancel" first ("Esc to cancel · Tab to amend", up to
/// 2.1.336), or "Tab to amend" first and "Esc to cancel" last ("Tab to amend · ctrl+x r to report
/// unwanted prompt · Esc to cancel", 2.1.340; "tab to amend · esc to cancel" in lower case from
/// 2.1.341 on). Only "Esc to cancel" last is not enough: a question's footer ends with it too
/// ("Enter to select · ↑/↓ to navigate · Esc to cancel").
pub(crate) fn prompt_footer(text: &str) -> bool {
    let text = text.to_lowercase();
    let hints: Vec<&str> = text.split('·').map(str::trim).collect();
    hints.first().is_some_and(|first| first.starts_with("esc to cancel"))
        || hints.len() >= 2 && hints[0] == "tab to amend" && hints.last() == Some(&"esc to cancel")
}

pub(crate) fn screen_permission_prompt(screen: &mdshared_term::Screen) -> bool {
    // The footer is the last row with text on the screen; a rule or two under it (left by a
    // redraw) are passed over. A prompt takes the input box's place, so nothing is under its
    // footer: prompt text left in the conversation has the input row and its status rows below
    // it, and is not the last text. The cursor is no guide. Claude Code hides it and leaves it
    // where it last wrote: at the second prompt of two calls made in one message it sat fifteen
    // rows up, on the first call's output row (2.1.332, the `perm_two_after` fixture).
    let rule = |text: &str| text.trim().chars().all(|c| matches!(c, '─' | '━' | '═'));
    let bottom = (0..screen.rows()).rev().find_map(|row| {
        let text = screen.row_text(row);
        (!text.trim().is_empty() && !rule(&text)).then_some((row, text))
    });
    let Some((footer, text)) = bottom else { return false };
    if !prompt_footer(&text) {
        return false;
    }
    // A prompt takes the input box's place: with the box on screen, the rows are the user's own
    // text (a draft, the message as sent) or the conversation.
    if crate::view::chat::input_box_shown(screen) {
        return false;
    }
    let rows: Vec<_> = (footer.saturating_sub(PROMPT_ROWS)..footer)
        .rev()
        .map(|row| screen.row_text(row))
        .filter(|s| !s.trim().is_empty())
        .collect();
    let mut rows = rows.iter().map(|s| s.trim().trim_start_matches(['❯', '>']).trim_start());
    let option = |row: &str, labels: &[&str]| {
        labels.iter().any(|label| {
            row.strip_prefix(label).is_some_and(|rest| rest.chars().next().is_none_or(|ch| !ch.is_alphanumeric()))
        })
    };
    let numbered = |row: &str| {
        row.split_once(". ")
            .is_some_and(|(n, _)| !n.is_empty() && n.len() <= 2 && n.bytes().all(|b| b.is_ascii_digit()))
    };
    // Bottom up: each choice is its numbered row and the rows a long choice wraps onto below it.
    let mut choice = || {
        let mut wrapped = 0;
        for row in rows.by_ref() {
            if numbered(row) {
                return Some(row);
            }
            wrapped += 1;
            if wrapped > CHOICE_WRAP {
                return None;
            }
        }
        None
    };
    let Some(deny) = choice() else { return false };
    // Claude Code's first outside-directory Read in auto mode has a fourth, one-time Yes
    // below both No choices, and uses its own question rather than "Do you want to …".
    if deny.strip_prefix("4. ") == Some(OUTSIDE_READ_CHOICES[3]) {
        let mut matches = |prefix, full: &str| {
            choice().and_then(|row| row.strip_prefix(prefix)).is_some_and(|row| full.starts_with(row))
        };
        return matches("3. ", OUTSIDE_READ_CHOICES[2])
            && matches("2. ", OUTSIDE_READ_CHOICES[1])
            && matches("1. ", OUTSIDE_READ_CHOICES[0])
            && rows.next() == Some(OUTSIDE_READ_ASK);
    }
    // The last choice declines ("N. No…"); the choices above it count down to "1. Yes" or
    // "1. Allow" (two to five choices, such as "Yes, and switch to auto mode").
    let Some(count) = (2..=5).find(|n| option(deny, &[&format!("{n}. No"), &format!("{n}. Deny")])) else {
        return false;
    };
    for n in (1..count).rev() {
        let Some(row) = choice().filter(|r| r.starts_with(&format!("{n}. "))) else { return false };
        if n == 1 && !option(row, &["1. Yes", "1. Allow"]) {
            return false;
        }
    }
    rows.next().is_some_and(|row| row.starts_with("Do you want to ") || row.starts_with("Would you like to "))
}

impl Tab {
    // A predicted path cannot supply activity or corroborate a bell. Stream tabs
    // already have live turns, but may still need the transcript for their title.
    pub(crate) fn watch_file(&self, mode: Attention, need_title: bool) -> Option<&std::path::Path> {
        if mode == Attention::Off && self.stream.is_some() && !need_title {
            return None;
        }
        let file = self.pane.as_ref()?.verified_transcript()?;
        self.term.running().then_some(file)
    }

    pub(crate) fn settle_activity(&mut self, now: Instant) {
        // On an early interrupt the last record can remain an unfinished prompt
        // forever. The CLI may put the text back, so an empty input isn't required.
        if self.attention.working
            && self.stream.is_none()
            && self.pane.as_ref().is_some_and(|pane| pane.chat.screen_resting(&self.term, now))
        {
            self.attention.working = false;
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    modified: std::time::SystemTime,
    size: u64,
}

impl FileStamp {
    fn of(path: &std::path::Path) -> Option<Self> {
        let meta = path.metadata().ok()?;
        Some(Self { modified: meta.modified().ok()?, size: meta.len() })
    }

    fn millis(self) -> u64 {
        self.modified.duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as u64
    }
}

struct Watch {
    id: u64,
    file: PathBuf,
    stamp: Option<FileStamp>,
    need_transcript: bool,
}

impl Watch {
    fn sample(self, read: impl FnOnce(&std::path::Path) -> Option<TurnActivity>) -> Option<Sample> {
        let Self { id, file, stamp: previous, need_transcript } = self;
        let stamp = FileStamp::of(&file);
        if stamp == previous {
            return None;
        }
        // Clear stale activity on disappearance or read failure. Leaving the
        // stamp empty retries a failed read on the next poll of an existing file.
        let turn = stamp.and_then(|_| read(&file));
        let transcript =
            (need_transcript && turn.is_some()).then(|| claude_switch_core::sessions::read_transcript(&file)).flatten();
        Some(Sample { id, file, stamp: turn.and(stamp), activity: turn.unwrap_or_default(), transcript })
    }
}

struct Sample {
    id: u64,
    file: PathBuf,
    stamp: Option<FileStamp>,
    activity: TurnActivity,
    transcript: Option<claude_switch_core::Session>,
}

#[derive(Default)]
pub struct Notifications {
    pub tray: Tray,
    pub hidden: bool,
    pub demo: bool,
    next: Option<Instant>,
    // One batch at a time. Reuse the worker for the five-second metadata checks.
    poller: Option<Pool<(), Vec<Sample>>>,
    // Some (possibly empty) until the outstanding batch has been drained.
    watched_bells: Option<Vec<u64>>,
}

pub(crate) fn tab_name(st: &AppState, tab: &Tab) -> String {
    tab.rename
        .as_deref()
        .or_else(|| tab.session.as_deref().or_else(|| tab.native_session_id()).and_then(|id| st.marks.name(id)))
        .map_or_else(|| tab.title().into_owned(), str::to_owned)
}

impl AppState {
    /// macOS: the toolkit's menu bar in place of winit's, whose Quit ends the process inside
    /// AppKit (no question about running tabs, no flush of the saves, no clean exit). Its Quit,
    /// the Dock's and logging out take the tray menu's Quit path. Elsewhere this does nothing.
    pub fn install_menu_bar(&self) {
        let proxy = self.proxy.clone();
        mdshared_ui::menu_bar::install("Claude Switch", move |command| {
            if let Some(p) = &proxy
                && let Ok(p) = p.lock()
            {
                p.send(Msg::MenuBar(command));
            }
        });
    }

    pub fn menu_bar_command(&mut self, cx: &mut Cx<'_, Msg>, command: mdshared_ui::menu_bar::AppCommand) {
        use mdshared_ui::menu_bar::AppCommand;
        match command {
            AppCommand::Quit => self.tray_chose(cx, Choice::Quit),
            AppCommand::Settings if self.dialog.is_none() => self.command(cx.now(), crate::actions::SETTINGS, None),
            AppCommand::About if self.dialog.is_none() => self.command(cx.now(), crate::actions::ABOUT, None),
            AppCommand::Settings | AppCommand::About => {}
        }
    }

    pub fn setup_notifications(&mut self, cx: &mut Cx<'_, Msg>) {
        let proxy = self.proxy.clone();
        self.notifications.tray.attach(cx.window(), move |event| {
            if let Some(p) = &proxy
                && let Ok(p) = p.lock()
            {
                p.send(Msg::Tray(event));
            }
        });
        if self.notifications.demo {
            self.config.notifications.tray_icon = true;
            self.config.notifications.close_to_tray = true;
            self.usage.seed_notification_demo();
            let previous = self.tabs.active;
            let id = self.tabs.open(
                NewTab {
                    label: "Build notes · Demo".into(),
                    color: self.account_color("work"),
                    session: Some("attention-demo".into()),
                    account: Some("work".into()),
                },
                crate::term::Term::empty(self.grid),
            );
            self.tabs.active = previous;
            if let Some(tab) = self.tabs.get_mut(id) {
                tab.term.feed(b"Claude Code demo\r\nBuild notes are ready.\r\n\x07");
                tab.attention.terminal(&mut tab.term.screen, true, false);
            }
        }
        self.attention_tick(cx);
        if self.notifications.demo {
            self.usage_warning_reading(cx.now(), "main", None);
            self.open_usage(cx.now(), true);
        }
    }

    fn sync_tray(&mut self, cx: &mut Cx<'_, Msg>, force: bool) {
        let enabled = self.config.notifications.tray_icon;
        if enabled {
            self.sync_usage_setting();
        }
        let tip = if enabled { self.usage_tray_tip() } else { String::new() };
        // Never strand a hidden window if the setting is changed or Explorer loses its icon.
        self.notifications.tray.sync(enabled, tip, force);
        if enabled {
            let menu = self.tray_menu();
            self.notifications.tray.set_menu(menu);
        }
        if self.notifications.hidden && !self.notifications.tray.enabled() {
            self.show_from_tray(cx);
        }
    }

    pub fn request_window_close(&mut self, cx: &mut Cx<'_, Msg>) {
        self.sync_tray(cx, self.config.notifications.close_to_tray);
        if self.config.notifications.close_to_tray && self.notifications.tray.enabled() {
            // A Wayland window cannot be hidden, only minimized: it is then not "hidden", since
            // nothing but the tray would bring a hidden one back.
            self.notifications.hidden = tray::hide(cx.window());
            self.term_focus(false);
        } else if self.config.notifications.close_to_tray && self.notifications.tray.pending() {
            // The panel has not answered yet (a slow desktop, just after start): the window goes
            // down instead of the app ending, and the icon shows it again once it is there.
            cx.window().set_minimized(true);
        } else if self.ask_quit() {
            self.quit = true;
        }
    }

    /// A handover whose `/clear` ran is held (`handover_in_place::Held`): said once through the
    /// tray as well, with what lets it go on (a click shows that tab), since the window may be
    /// minimized or behind.
    pub(crate) fn alert_waiting_handovers(&mut self, cx: &mut Cx<'_, Msg>) {
        let waiting = |t: &mut Tab| {
            let seen = &mut t.in_place.as_mut()?.seen;
            std::mem::take(&mut seen.alert).then_some((t.id, seen.noted))
        };
        let ids: Vec<_> = self.tabs.list.iter_mut().filter_map(waiting).collect();
        if self.config.notifications.attention == Attention::Off {
            return;
        }
        for (id, why) in ids {
            // The app's own name is the notice's label: the title names the session.
            let Some(title) = self.tabs.get(id).map(|tab| tab_name(self, tab)) else { continue };
            // What lets it go on: the tab need not be in front for that, unless only its box can.
            let why = why.map_or("", crate::handover_in_place::Held::remedy);
            let text = format!("A handover is waiting. {why}");
            // Where the notice cannot be shown and the taskbar cannot flash (Wayland), an in-app
            // toast says it once the window is in front.
            self.signal_attention(cx, &title, text.trim_end(), Some(id), true);
        }
    }

    /// Signals that something wants the user without taking the focus: a tray notice saying
    /// `title` and `text` when `want_notice` (a click on it shows `tab`), then a taskbar flash.
    /// Where the notice was wanted but could not be shown (no notification server) and the flash
    /// shows nothing (Wayland), nothing would reach the user: an in-app toast says it instead, now
    /// if the window is in front, or once it comes in front (once per tab and text, and not for a
    /// tab closed or looked at by then). True when it was toasted now.
    pub(crate) fn signal_attention(
        &mut self,
        cx: &mut Cx<'_, Msg>,
        title: &str,
        text: &str,
        tab: Option<u64>,
        want_notice: bool,
    ) -> bool {
        let shown = want_notice && self.notifications.tray.notice(title, text, tab);
        let window = cx.window();
        let can_flash = tray::flash_signals(window);
        let in_front = cx.focused() && !self.notifications.hidden && window.is_minimized() != Some(true);
        tray::flash(window);
        let toast = format!("{title}: {text}");
        match unseen_fallback(want_notice && !shown, can_flash, in_front) {
            Fallback::Nothing => false,
            Fallback::ToastNow => {
                self.toast(toast, cx.now());
                cx.request_redraw_all();
                true
            }
            Fallback::ToastLater => {
                let topic = tab.map_or(Topic::Other, Topic::Tab);
                self.usage_warnings.deferred.push(topic, toast);
                false
            }
        }
    }

    fn show_from_tray(&mut self, cx: &mut Cx<'_, Msg>) {
        self.notifications.hidden = false;
        tray::show(cx.window());
    }

    /// The tray menu's model: the running sessions (any with a session in the demo), then the
    /// app's own items.
    fn tray_menu(&self) -> Vec<(Choice, String)> {
        let demo = self.notifications.demo;
        let tabs =
            self.tabs.list.iter().filter(|t| t.term.running() && t.pane.is_some() || demo && t.session.is_some());
        tray_menu::entries(tabs.map(|t| (t.id, tab_name(self, t))).collect::<Vec<_>>())
    }

    pub fn tray_event(&mut self, cx: &mut Cx<'_, Msg>, event: Event) {
        // Linux says only that something waits; the tray turns it into events.
        let events = if event == Event::Pending { self.notifications.tray.events() } else { vec![event] };
        for event in events {
            self.tray_event_one(cx, event);
        }
        self.attention_tick(cx);
        cx.request_redraw_all();
    }

    fn tray_event_one(&mut self, cx: &mut Cx<'_, Msg>, event: Event) {
        match event {
            Event::Open => self.show_from_tray(cx),
            Event::ExplorerRestarted => self.notifications.tray.explorer_restarted(),
            Event::BalloonClick => {
                if let Some(tab) = self.notifications.tray.balloon_done() {
                    self.notice_clicked(cx, tab);
                }
            }
            Event::NoticeClicked(tab) => self.notice_clicked(cx, tab),
            Event::BalloonDone => {
                self.notifications.tray.balloon_done();
            }
            Event::Menu(at) => {
                let menu = self.tray_menu();
                let names = menu.iter().map(|(_, name)| name.clone()).collect::<Vec<_>>();
                if let Some(&(choice, _)) = self.notifications.tray.menu(at, &names).and_then(|i| menu.get(i)) {
                    self.tray_chose(cx, choice);
                }
            }
            Event::Chosen(choice) => self.tray_chose(cx, choice),
            Event::Pending => {}
        }
    }

    fn notice_clicked(&mut self, cx: &mut Cx<'_, Msg>, tab: Option<u64>) {
        if let Some(id) = tab {
            self.show_tab(id);
        }
        self.show_from_tray(cx);
    }

    fn tray_chose(&mut self, cx: &mut Cx<'_, Msg>, choice: Choice) {
        self.show_from_tray(cx);
        match choice {
            Choice::Tab(id) => self.show_tab(id),
            Choice::NewSession if self.dialog.is_none() => {
                self.command(cx.now(), crate::actions::NEW_SESSION, None);
            }
            Choice::Quit if self.ask_quit() => self.quit = true,
            Choice::NewSession | Choice::OpenWindow | Choice::Quit => {}
        }
    }

    pub fn attention_tick(&mut self, cx: &mut Cx<'_, Msg>) {
        self.sync_tray(cx, false);
        self.deferred_toasts_present(cx);
        let mode = self.config.notifications.attention;
        let now = cx.now();
        let present = !self.tabs.workers_shown()
            && cx.focused()
            && !self.notifications.hidden
            && cx.window().is_minimized() != Some(true);
        let mut samples = Vec::new();
        let mut sampled_bells = Vec::new();
        if self.notifications.watched_bells.is_some()
            && let Some(pool) = &self.notifications.poller
            && pool.is_idle()
        {
            samples = pool.drain().pop().map(|(_, batch)| batch).unwrap_or_default();
            sampled_bells = self.notifications.watched_bells.take().unwrap_or_default();
        }
        let mut notices = Vec::new();
        let mut save_seen = false;
        let mut changed = false;
        let mut activity_changed = false;
        for tab in &mut self.tabs.list {
            let visible = present && self.tabs.active == Some(tab.id);
            let was_working = tab.working(self.tabs.active == Some(tab.id));
            if tab.pane.as_ref().and_then(|pane| pane.verified_transcript()).is_none() {
                tab.attention.working = false;
            }
            let sample = samples.iter().position(|s| s.id == tab.id).and_then(|i| {
                let sample = samples.swap_remove(i);
                if tab.pane.as_ref()?.verified_transcript() != Some(sample.file.as_path()) {
                    return None;
                }
                if let Some(transcript) = sample.transcript {
                    tab.attention.transcript = Some(transcript);
                }
                tab.attention.stamp = sample.stamp;
                Some((sample.stamp.map_or(0, FileStamp::millis), sample.activity))
            });
            let before = tab.attention.marked;
            if visible && tab.attention.bell.is_some() {
                tab.attention.bell = Some(true);
            }
            let held = if mode != Attention::Off
                && !self.source.is_demo()
                && tab.watch_file(mode, false).is_some()
                && !sampled_bells.contains(&tab.id)
            {
                tab.attention.bell.take()
            } else {
                None
            };
            save_seen |= visible && before && tab.is_opencode_chat();
            if tab.attention.observe(sample, visible || held == Some(true), mode) {
                notices.push(tab.id);
            }
            if held.is_some() {
                tab.attention.bell = held;
            }
            tab.settle_activity(now);
            changed |= before != tab.attention.marked;
            activity_changed |= was_working != tab.working(self.tabs.active == Some(tab.id));
        }
        if save_seen {
            self.autosave_soon(now);
        }
        let due = self.notifications.next.is_none_or(|at| at <= now);
        let bell = self.tabs.list.iter().any(|tab| tab.attention.bell.is_some());
        // A new JSON session may not be in the list yet. Read its title even with notices off.
        let need_title = |tab: &Tab| {
            tab.program_title.is_empty()
                && tab.attention.transcript.is_none()
                && tab.session.as_ref().is_some_and(|id| !self.by_id.contains_key(id))
        };
        let watching = self.tabs.list.iter().any(|tab| tab.watch_file(mode, need_title(tab)).is_some());
        if watching && self.notifications.watched_bells.is_none() && !self.source.is_demo() && (due || bell) {
            let watch = self
                .tabs
                .list
                .iter()
                .filter_map(|tab| {
                    Some(Watch {
                        id: tab.id,
                        file: tab.watch_file(mode, need_title(tab))?.to_owned(),
                        stamp: tab.attention.stamp,
                        need_transcript: tab.attention.transcript.is_none()
                            && tab.session.as_ref().is_none_or(|id| !self.by_id.contains_key(id)),
                    })
                })
                .collect::<Vec<_>>();
            if !watch.is_empty() {
                self.notifications.next = Some(now + POLL);
                let bells = watch.iter().filter_map(|w| self.tabs.get(w.id)?.attention.bell.map(|_| w.id)).collect();
                let wake = self.wake_fn();
                let pool = self.notifications.poller.get_or_insert_with(|| Pool::new(1, wake));
                if pool
                    .submit((), 0, 0, move |_| watch.into_iter().filter_map(|w| w.sample(turn_activity)).collect())
                    .is_ok()
                {
                    self.notifications.watched_bells = Some(bells);
                } else {
                    // A thread creation failure must not lose a terminal signal.
                    for id in bells {
                        let visible = present && self.tabs.active == Some(id);
                        if let Some(tab) = self.tabs.get_mut(id) {
                            let before = tab.attention.marked;
                            if tab.attention.observe(None, visible, mode) {
                                notices.push(id);
                            }
                            changed |= before != tab.attention.marked;
                        }
                    }
                }
            }
        }
        if changed {
            cx.request_redraw_all();
        } else if activity_changed {
            cx.request_redraw(crate::tabs::strip_rect(mdshared_ui::chrome::TITLE_H, cx.size().0));
        }
        for id in notices {
            let Some(tab) = self.tabs.get(id) else { continue };
            // The app's own name is the notice's label: the title names the session.
            let title = tab_name(self, tab);
            let mut body = "Waiting for you".to_owned();
            let mut title = title;
            if let Some(session) = self.native_session(id)
                && let Some(status) = tab.opencode_chat.as_ref().and_then(|pane| pane.attention_status())
            {
                title = session.mask_ended_text(&title);
                body = native_alert(status, &session, self.config.notifications.native_preview);
            }
            // Where the notice cannot be shown and the taskbar cannot flash (Wayland), an in-app
            // toast says it once the window is in front, unless the tab was closed or shown by then.
            let toasted = self.signal_attention(cx, &title, &body, Some(id), true);
            if self.notifications.demo && !toasted {
                self.toast(format!("{title} · {body}"), now);
            }
        }
        if watching
            && let Some(at) = self.notifications.next
            && at > now
        {
            cx.wake_at(at);
        }
        // A notice queued behind a stuck balloon is shown once that one is let go of (R2-N1).
        if let Some(at) = self.notifications.tray.stuck_wake() {
            cx.wake_at(at.max(now));
        }
    }
}

pub(crate) fn native_alert(status: &Status, session: &claude_switch_agent::Session, show: bool) -> String {
    use claude_switch_agent::subagents::ChildState;
    if !show {
        return "Waiting for you".into();
    }
    let body = match status.asks.first() {
        Some(Ask::Form(form)) => form
            .fields
            .as_deref()
            .and_then(|f| f.first())
            .map_or(&form.title, |field| if field.description.is_empty() { &field.title } else { &field.description })
            .to_owned(),
        Some(Ask::Permission(ask)) => format!("Allow {}?", ask.resources.first().unwrap_or(&ask.action)),
        None => status.native_alert.clone().unwrap_or_default(),
    };
    let clean = session.mask_ended_text(&body);
    let line = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut preview: String = line.chars().take(160).collect();
    if preview.len() < line.len() {
        preview.push('…');
    }
    if preview.is_empty() {
        preview = "Waiting for you".into();
    }
    let running = session.shells().iter().filter(|job| job.ended.is_none()).count()
        + session.children().iter().filter(|c| matches!(c.state, ChildState::Running | ChildState::Waiting)).count()
        + usize::from(session.is_running() && !session.is_asking());
    if running > 0 {
        preview.push_str(&format!("\n{running} still running"));
    }
    preview
}

/// What says an attention signal in the app when nothing outside it can.
#[derive(Debug, PartialEq, Eq)]
enum Fallback {
    /// The notice was shown, was not wanted, or the taskbar flash says it.
    Nothing,
    ToastNow,
    /// A toast once the window comes in front.
    ToastLater,
}

/// The fallback for a signal whose wanted notice was `unshown`, where the taskbar flash shows
/// (`can_flash`, false on Wayland) or not, and the window is `in_front` or not. On every platform
/// where the flash shows, a failed notice still has it, as before.
fn unseen_fallback(unshown: bool, can_flash: bool, in_front: bool) -> Fallback {
    match (unshown && !can_flash, in_front) {
        (false, _) => Fallback::Nothing,
        (true, true) => Fallback::ToastNow,
        (true, false) => Fallback::ToastLater,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waiting(prompt: u64) -> Option<(u64, TurnActivity)> {
        Some((10, TurnActivity { prompt: Some(prompt), waiting: true, waiting_since: None }))
    }

    #[test]
    fn the_tray_menu_lists_open_sessions_by_name_then_the_apps_own_items() {
        let mut st = AppState::new(crate::source::Source::Demo, Some(true), Default::default());
        st.notifications.demo = true;
        let tab = |label: &str, session: Option<&str>| NewTab {
            label: label.into(),
            color: [0; 3],
            session: session.map(Into::into),
            account: None,
        };
        let named = st.tabs.open(tab("Build notes", Some("s1")), crate::term::Term::empty(st.grid));
        st.tabs.get_mut(named).unwrap().rename = Some("Release & docs".into());
        let plain = st.tabs.open(tab("Shell", None), crate::term::Term::empty(st.grid));
        let menu = st.tray_menu();
        assert_eq!(
            menu.iter().map(|(c, _)| *c).collect::<Vec<_>>(),
            [Choice::Tab(named), Choice::NewSession, Choice::OpenWindow, Choice::Quit]
        );
        assert_eq!(menu[0].1, "Release & docs", "the name the tab is shown by");
        assert!(
            !menu.iter().any(|(c, _)| *c == Choice::Tab(plain)),
            "in the demo, a tab with no session is not offered"
        );
        // Outside the demo a tab is offered only while its program runs in a pane: these were
        // never started.
        st.notifications.demo = false;
        assert_eq!(
            st.tray_menu().iter().map(|(c, _)| *c).collect::<Vec<_>>(),
            [Choice::NewSession, Choice::OpenWindow, Choice::Quit]
        );
    }

    #[test]
    fn a_toast_stands_in_only_for_a_notice_that_failed_where_nothing_flashes() {
        use Fallback::*;
        // (notice unshown, can flash, in front)
        for (unshown, can_flash, in_front, want) in [
            (false, false, false, Nothing),
            (false, false, true, Nothing),
            (false, true, false, Nothing),
            (false, true, true, Nothing),
            (true, true, false, Nothing),
            (true, true, true, Nothing),
            (true, false, true, ToastNow),
            (true, false, false, ToastLater),
        ] {
            assert_eq!(unseen_fallback(unshown, can_flash, in_front), want, "{unshown} {can_flash} {in_front}");
        }
    }

    #[test]
    fn a_deferred_attention_toast_is_said_once_in_front_and_dropped_for_a_closed_or_shown_tab() {
        let mut st = AppState::new(crate::source::Source::Demo, Some(true), Default::default());
        let tab = |label: &str| NewTab { label: label.into(), color: [0; 3], session: None, account: None };
        let waiting = st.tabs.open(tab("Waiting"), crate::term::Term::empty(st.grid));
        let closed = st.tabs.open(tab("Closed"), crate::term::Term::empty(st.grid));
        let shown = st.tabs.open(tab("Shown"), crate::term::Term::empty(st.grid));
        let deferred = &mut st.usage_warnings.deferred;
        for id in [waiting, waiting, closed, shown] {
            deferred.push(Topic::Tab(id), format!("{id}: Waiting for you"));
        }
        deferred.push(Topic::Usage, "Main: 80% of the week used".into());
        st.tabs.close(closed);
        st.tabs.activate(shown);
        // Usage warnings turned off take only theirs back.
        st.clear_usage_notices();
        assert!(st.toast_deferred(Instant::now()));
        let said = |st: &AppState, text: &str| st.toasts.find(|t| t == text).is_some();
        assert!(said(&st, &format!("{waiting}: Waiting for you")));
        assert!(!said(&st, &format!("{closed}: Waiting for you")), "its tab is closed");
        assert!(!said(&st, &format!("{shown}: Waiting for you")), "its tab is in front");
        assert!(!said(&st, "Main: 80% of the week used"));
        assert!(st.usage_warnings.deferred.is_empty());
        assert!(!st.toast_deferred(Instant::now()), "said once");
    }

    #[test]
    fn the_same_text_about_a_tab_is_queued_once_and_the_queue_is_bounded() {
        let mut queue = crate::usage_warnings::Deferred::default();
        queue.push(Topic::Tab(1), "a".into());
        queue.push(Topic::Tab(2), "a".into());
        queue.push(Topic::Tab(1), "b".into());
        queue.push(Topic::Tab(1), "a".into());
        queue.push(Topic::Other, "x".into());
        queue.push(Topic::Other, "x".into());
        assert_eq!(queue.take(|_| false), ["a", "b", "a", "x", "x"]);
        for n in 0..20 {
            queue.push(Topic::Other, n.to_string());
        }
        assert_eq!(queue.take(|_| false).first().map(String::as_str), Some("4"));
    }

    #[test]
    fn unchanged_transcript_skips_activity_and_title_reads() {
        let file = crate::testing::unique("activity.jsonl");
        std::fs::write(&file, b"{}").unwrap();
        let stamp = FileStamp::of(&file).unwrap();
        let watch = |stamp| Watch { id: 1, file: file.clone(), stamp: Some(stamp), need_transcript: true };
        assert!(watch(stamp).sample(|_| panic!("read unchanged transcript")).is_none());
        // A change to either field is enough, including growth at the same mtime.
        for old in [FileStamp { size: 1, ..stamp }, FileStamp { modified: std::time::UNIX_EPOCH, ..stamp }] {
            let sample = watch(old).sample(|_| Some(TurnActivity::default())).unwrap();
            assert!(sample.stamp == Some(stamp));
        }
        std::fs::remove_file(&file).unwrap();
        let missing = watch(stamp).sample(|_| panic!("read missing transcript")).unwrap();
        assert!(missing.stamp.is_none() && missing.activity == TurnActivity::default());
    }

    #[test]
    fn activity_is_independent_of_notifications_and_resets_on_identity_change() {
        let mut tab = TabAttention { started: 10, ..Default::default() };
        let turn = TurnActivity { prompt: Some(1), ..Default::default() };
        tab.observe(Some((9, turn)), false, Attention::Off);
        assert!(!tab.working);
        tab.observe(Some((11, turn)), true, Attention::Off);
        assert!(tab.working);
        tab.observe(None, false, Attention::Off);
        assert!(tab.working);
        tab.observe(waiting(1), false, Attention::Off);
        assert!(!tab.working);
        tab.observe(Some((12, turn)), false, Attention::Off);
        tab.clear_transcript();
        assert!(!tab.working);
        tab.observe(Some((13, TurnActivity::default())), false, Attention::Off);
        assert!(!tab.working);
    }

    #[test]
    fn bell_and_transcript_share_one_notice_until_a_new_user_record() {
        let mut tab = TabAttention { started: 0, ..Default::default() };
        let mode = Attention::ToastAndMark;
        tab.observe(Some((1, TurnActivity { prompt: Some(1), ..Default::default() })), true, mode);
        tab.bell = Some(false);
        assert!(tab.observe(None, false, mode));
        assert!(tab.marked);
        assert!(!tab.observe(waiting(1), false, mode));
        tab.observe(None, true, mode);
        assert!(!tab.marked);
        assert!(!tab.observe(waiting(1), false, mode));
        assert!(tab.observe(waiting(2), false, mode));
    }

    #[test]
    fn attended_old_or_disabled_turns_do_not_alert_later() {
        let mut tab = TabAttention { started: 20, ..Default::default() };
        assert!(!tab.observe(waiting(1), false, Attention::ToastAndMark));
        tab.started = 0;
        assert!(!tab.observe(waiting(2), true, Attention::ToastAndMark));
        assert!(!tab.observe(waiting(2), false, Attention::ToastAndMark));
        assert!(!tab.observe(waiting(3), false, Attention::MarkOnly));
        assert!(tab.marked);
        assert!(!tab.observe(waiting(4), false, Attention::Off));
        assert!(!tab.marked);
    }

    #[test]
    fn a_bell_observed_in_the_foreground_does_not_alert_after_switching_tabs() {
        let mut tab = TabAttention { started: 0, ..Default::default() };
        let mode = Attention::ToastAndMark;
        tab.observe(waiting(1), true, mode);
        let mut screen = mdshared_term::Screen::new(90, 12, 20);
        screen.feed(b"\x07");
        tab.terminal(&mut screen, true, true);
        assert!(!tab.observe(waiting(2), false, mode));
        assert!(!tab.marked);
        assert!(tab.observe(waiting(3), false, mode));
    }

    #[test]
    fn permission_requires_a_complete_interactive_prompt_and_signals_its_appearance_once() {
        let mut tab = TabAttention::default();
        let mut screen = mdshared_term::Screen::new(90, 12, 20);
        screen.feed(b"Do you want to proceed?\r\n1. Yes\r\n2. No\r\n");
        tab.terminal(&mut screen, true, false);
        assert!(tab.bell.is_none(), "a question and options alone are not a permission UI");
        screen.feed(b"Esc to cancel");
        tab.terminal(&mut screen, true, false);
        assert_eq!(tab.bell.take(), Some(false));
        tab.terminal(&mut screen, true, false);
        assert!(tab.bell.is_none());
    }

    #[test]
    fn a_permission_prompt_may_offer_up_to_five_consecutive_choices() {
        let prompt = |rows: &[&str]| {
            let mut screen = mdshared_term::Screen::new(90, 14, 0);
            let rows: String = rows.iter().map(|row| format!("{row}\r\n")).collect();
            screen.feed(
                format!(
                    "Bash command\r\n  npm test\r\nDo you want to proceed?\r\n{rows}Esc to cancel and Tab to amend"
                )
                .as_bytes(),
            );
            screen_permission_prompt(&screen)
        };
        assert!(prompt(&[
            "❯ 1. Yes",
            "  2. Yes, and don't ask again for: npm test *",
            "  3. Yes, and switch to auto mode",
            "  4. No"
        ]));
        assert!(prompt(&["❯ 1. Yes", "  2. No"]));
        assert!(!prompt(&["❯ 1. Yes", "  3. No"]), "a missing choice is not the CLI's menu");
        assert!(!prompt(&["❯ 1. Maybe", "  2. No"]));
    }

    #[test]
    fn a_prompt_footer_is_read_in_either_case_and_never_from_a_questions_footer() {
        // Up to 2.1.336, 2.1.340, and 2.1.341 on (lower case, with an agent's hint between).
        assert!(prompt_footer("Esc to cancel · Tab to amend"));
        assert!(prompt_footer("Tab to amend · ctrl+x r to report unwanted prompt · Esc to cancel"));
        assert!(prompt_footer("tab to amend · esc to cancel"));
        assert!(prompt_footer("tab to amend · ctrl+x ctrl+k twice to stop background agents · esc to cancel"));
        assert!(!prompt_footer("↑/↓ to navigate · enter to select · esc to cancel"));
        assert!(!prompt_footer("Enter to select · ↑/↓ to navigate · Esc to cancel"));
    }
}

#[cfg(test)]
mod native_attention_tests {
    use super::*;
    use crate::opencode_chat::types::{AskKey, FormAsk, PermissionAsk};

    fn observe(tab: &mut TabAttention, status: &Status, visible: bool) -> bool {
        tab.chat_status(status, visible);
        tab.observe(None, visible, Attention::ToastAndMark)
    }

    fn question(session: &str, revision: u64) -> Ask {
        Ask::Permission(PermissionAsk {
            preview: Default::default(),
            key: AskKey { session: session.into(), id: "same".into(), revision },
            subagent: None,
            action: "read".into(),
            resources: vec![],
            save: vec![],
            message: None,
            native_scope: None,
            for_session: false,
            covers: Default::default(),
            incomplete: false,
        })
    }

    #[test]
    fn native_attention_requests_are_once_per_kind_session_and_id() {
        let mut tab = TabAttention::default();
        let mut status = Status::default();
        for session in ["root", "child"] {
            let permission = question(session, 1);
            let form = Ask::Form(FormAsk {
                key: permission.key().clone(),
                subagent: None,
                title: "Confirm".into(),
                description: String::new(),
                fields: Some(Vec::new()),
            });
            for ask in [permission, form] {
                status.asks.push(ask);
                assert!(observe(&mut tab, &status, false));
                assert!(!observe(&mut tab, &status, false));
                assert!(tab.marked);
            }
        }
        assert_eq!(tab.request_marks().len(), 4);
        status.asks.clear();
        assert!(!observe(&mut tab, &status, false));
        assert!(!tab.marked);
    }

    #[test]
    fn buffered_turn_notifies_once_even_if_the_pane_missed_the_start() {
        let mut tab = TabAttention::default();
        let status = Status { turn_number: 1, ..Default::default() };
        assert!(observe(&mut tab, &status, false));
        assert!(!observe(&mut tab, &status, false));
        assert!(tab.marked);
    }

    #[test]
    fn native_attention_ends_errors_restart_and_deletion() {
        let mut tab = TabAttention::default();
        let mut status = Status::default();
        assert!(!observe(&mut tab, &status, false));
        for (end, visible) in [(RunState::Idle, false), (RunState::Broken, false), (RunState::Idle, true)] {
            status.turn_number += 1;
            status.run = RunState::Running;
            assert!(!observe(&mut tab, &status, false));
            assert!(!tab.marked);
            status.run = end;
            assert_eq!(observe(&mut tab, &status, visible), !visible);
            assert!(!observe(&mut tab, &status, false));
            assert_eq!(tab.marked, !visible);
        }
        status.deleted = true;
        assert!(observe(&mut tab, &status, false));
        assert!(!observe(&mut tab, &status, false));
        assert!(tab.marked);
        assert!(!observe(&mut tab, &status, true));
        assert!(!tab.marked);
    }

    #[test]
    fn restart_restores_request_acknowledgement_without_another_toast() {
        for (seen, reconnecting) in [(true, false), (true, true), (false, false)] {
            let mut tab = TabAttention::default();
            let mut status = Status { asks: vec![question("child", 1)], ..Default::default() };
            assert!(observe(&mut tab, &status, false));
            if reconnecting {
                status.asks.clear();
                status.session_sync_pending = true;
            }
            assert!(!observe(&mut tab, &status, seen));
            let mut fresh = TabAttention::default();
            fresh.restore_requests(tab.request_marks());
            assert!(!observe(&mut fresh, &Status::default(), false));
            let restored = Status { asks: vec![question("child", 2)], ..Default::default() };
            assert!(!observe(&mut fresh, &restored, false));
            assert_eq!(fresh.marked, !seen);
            assert_eq!(fresh.request_marks().values().copied().collect::<Vec<_>>(), [seen]);
        }
    }
}
