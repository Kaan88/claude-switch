//! What the window does: its command table, opening a session (with the safeguard and the carry
//! warning), new sessions, and the command palette's entries.

use crate::text_hint::TextHint;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Instant;

use claude_switch_core::{App, Launch, Place, Refusal};
use mdshared_ui::commands::Command;
use mdshared_ui::gfx::Rect;
use mdshared_ui::menu::{Item, MarkedItem, Menu};
use mdshared_ui::palette::{Entry, Palette};

use crate::archive::{
    ARCHIVE_FOLDER, ARCHIVE_OLD, ARCHIVE_ROW, REPORT, UNARCHIVE_ALL, UNARCHIVE_ROW, UNARCHIVE_SELECTED,
};
use crate::dialogs::{self, Dialog, Pending};
use crate::resume_tabs::ResumeApproval;
use crate::state::{AppState, Focus, MenuKind, Msg};

mod account;
pub use account::AccountCopy;
pub(crate) use account::foreign_resume;

/// [`crate::state::Target::Info`] id of "Check again" after an incomplete running check.
pub const CHECK_AGAIN: u32 = 0x4700_0100;

/// An opening of a session (`open_now`, or `open_json_now` with `json`), kept to try it again
/// from the start after an incomplete running check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OpenIntent {
    pub(crate) id: String,
    pub(crate) account: String,
    pub(crate) app: App,
    pub(crate) json: bool,
    /// The folder chosen for a session whose folder is gone (`None` inside: the home folder),
    /// so trying it again does not ask a second time.
    pub(crate) folder: Option<Option<PathBuf>>,
    /// True for an automatic plain Open (owner → folder default), so retries re-resolve live.
    pub(crate) automatic: bool,
    pub(crate) approval: Option<ResumeApproval>,
}

/// Carries the approved transcript owner to the handoff worker while the index keeps polling.
/// Outcome of launching an external/tab target, keeping asynchronous Windows Desktop launches
/// distinct from real launch failures (B11).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LaunchOutcome {
    Started(Option<u64>),
    PendingDesktop,
}

/// Handover preview state waiting on an asynchronous Windows Desktop launch to complete (B11).
#[derive(Clone, Debug)]
pub(crate) struct DesktopHandoverPending {
    pub(crate) saved: Option<PathBuf>,
    pub(crate) delete_original: bool,
}

#[derive(Clone)]
pub(crate) struct DesktopApproval {
    pub(crate) session: String,
    account: String,
    owner: Option<String>,
    changed: Arc<AtomicBool>,
}

impl DesktopApproval {
    fn new(approval: ResumeApproval) -> Self {
        Self {
            session: approval.session,
            account: approval.account,
            owner: approval.transcript_owner,
            changed: Arc::default(),
        }
    }

    pub(crate) fn observe_owner(&self, owner: Option<&str>) {
        if self.owner.as_deref() != owner {
            self.changed.store(true, Ordering::Release);
        }
    }

    fn check_owner(&self) -> std::io::Result<()> {
        if self.changed.load(Ordering::Acquire) {
            return Err(std::io::Error::other("The session's owner changed. Open the session again to confirm."));
        }
        Ok(())
    }
}

/// Folder changes to save after a resumed session has a process.
pub(crate) struct OpenFolders {
    session: String,
    picked: Option<PathBuf>,
    pub(crate) default: Option<(PathBuf, App, bool)>,
}

impl OpenFolders {
    pub(crate) fn remembers_choice(&self) -> bool {
        self.picked.is_some()
    }

    pub(crate) fn restored(session: &str, cwd: &Path, remember: bool, default: Option<(PathBuf, App, bool)>) -> Self {
        Self { session: session.into(), picked: remember.then(|| cwd.to_owned()), default }
    }
}

pub const NEW_SESSION: u32 = 1;
pub const NEW_DESKTOP: u32 = 2;
pub const REFRESH: u32 = 3;
pub const ACCOUNTS: u32 = 4;
pub const SETTINGS: u32 = 5;
pub const ABOUT: u32 = 6;
pub const PALETTE: u32 = 7;
pub const OPEN_CLI: u32 = 8;
pub const OPEN_DESKTOP: u32 = 9;
pub const OPEN_AS: u32 = 10;
pub const FIND: u32 = 11;
pub const OPEN_LAST: u32 = 12;
pub const NEW_SHELL: u32 = 13;
pub const NEXT_TAB: u32 = 14;
pub const PREV_TAB: u32 = 15;
pub const CLOSE_TAB: u32 = 16;
pub const OPEN_COPY: u32 = 17;
pub const SESSION_VIEW: u32 = 18;
pub const PASTE: u32 = 19;
pub const SWITCHER: u32 = 20;
pub(crate) const RENAME: u32 = 21;
pub(crate) const PIN: u32 = 22;
const SUGGEST: u32 = 23;
const SUGGEST_BATCH: u32 = 24;
pub const HIDE: u32 = 25;
pub(crate) const HIDE_FOLDER: u32 = 26;
const COPY_ID: u32 = 27;
const COPY_PATH: u32 = 28;
const REVEAL: u32 = 29;
const OPEN_FOLDER: u32 = 32;
const MOVE_FOLDER: u32 = 33;
/// Opens the selected session in JSON mode for this opening, as its folder's account
/// (Shift+double-click on a row; owner, 2026-12-03).
pub const OPEN_JSON: u32 = 34;
/// "Open in JSON mode as…": the row menu's "Open as…" while Shift is held (the accounts, each opening
/// the selected session in JSON mode); never a separate entry.
pub const OPEN_JSON_AS: u32 = 35;
/// "Open in JSON mode": the row menu's "Open in CLI" while Shift is held. It opens as the account
/// "Open in CLI" uses (the current one), so Shift changes only the engine.
pub const OPEN_JSON_CLI: u32 = 36;
const CHAT_LAYOUT: u32 = 30;
const SET_TOPIC: u32 = 31;
const SET_GOAL: u32 = 249;
const TAB_HANDOVER_POINT: u32 = 254;
const MEANING_INDEX: u32 = 240;
const MEANING_ASK: u32 = 241;
pub const NEW_OPENCODE: u32 = 242;
pub const OPEN_OPENCODE_TERMINAL: u32 = 255;
pub const FLIP_OPENCODE: u32 = 257;
pub const OPEN_OPENCODE_CHAT: u32 = 256;
pub const OPEN_CHAT_LABEL: &str = "Open in Switch's chat";
pub const NEW_CODEX: u32 = 252;
/// "New native agent tab…", in the main menu and the palette, marked experimental (`native_chat_tab`).
pub const NEW_NATIVE: u32 = 258;
pub const FIND_TERMINAL: u32 = 243;
pub const SPLIT_RIGHT: u32 = 244;
pub const SPLIT_DOWN: u32 = 245;
pub const CLOSE_PANE: u32 = 246;
pub const NEXT_PANE: u32 = 247;
/// The welcome screen (`welcome`), from the "⋯" menu and the palette.
pub const WELCOME: u32 = 248;

/// The confirmation before a session the desktop app still lists is opened in the CLI.
pub const DESKTOP_WARNING: &str =
    "The desktop app still lists this session. Do not continue it there while it is open here, or messages are lost.";

/// Palette ids above these name an account or a session by index.
const ACCOUNT_BASE: u32 = 50_000;
const SESSION_BASE: u32 = 100_000;
/// Menu ids of "Open as…": `OPEN_AS_BASE + account index * 2 + (0 CLI, 1 Desktop)`.
pub(crate) const OPEN_AS_BASE: u32 = 1_000;
/// Menu ids of "Open in JSON mode as…": `OPEN_JSON_AS_BASE + account index`.
pub(crate) const OPEN_JSON_AS_BASE: u32 = 1_200;

/// The commands that act on the selected session (or its row or folder) of the Sessions list.
pub fn on_selected_session(id: u32) -> bool {
    use crate::delete::{COPY_DELETE, DELETE_ROW};
    [
        OPEN_CLI,
        OPEN_DESKTOP,
        OPEN_AS,
        OPEN_JSON,
        OPEN_JSON_AS,
        OPEN_JSON_CLI,
        OPEN_COPY,
        OPEN_LAST,
        MOVE_FOLDER,
        RENAME,
        SET_TOPIC,
        PIN,
        SUGGEST,
        HIDE,
        HIDE_FOLDER,
        COPY_ID,
        COPY_PATH,
        REVEAL,
        OPEN_FOLDER,
        DELETE_ROW,
        COPY_DELETE,
        ARCHIVE_ROW,
        ARCHIVE_FOLDER,
        UNARCHIVE_ROW,
        UNARCHIVE_SELECTED,
    ]
    .contains(&id)
        || (OPEN_AS_BASE..OPEN_AS_BASE + 200).contains(&id)
        || (OPEN_JSON_AS_BASE..OPEN_JSON_AS_BASE + 200).contains(&id)
}

/// What a double-click on a session row runs: the folder's default open, or with Shift held a
/// one-off JSON opening (owner, 2026-12-03).
pub fn row_double_click(shift: bool) -> u32 {
    if shift { OPEN_JSON } else { OPEN_LAST }
}

pub const COMMANDS: &[Command] = &[
    Command::new(NEW_SESSION, "session.new", "New session…").keys("Ctrl+N"),
    Command::new(NEW_DESKTOP, "session.new_desktop", "New session in the desktop app"),
    Command::new(OPEN_CLI, "session.open_cli", "Open in CLI"),
    Command::new(OPEN_DESKTOP, "session.open_desktop", "Open in Desktop"),
    Command::new(OPEN_AS, "session.open_as", "Open as…"),
    Command::new(OPEN_COPY, "session.open_copy", "Open a copy in CLI"),
    Command::new(crate::compact_dialog::COMMAND, "session.compact", crate::compact_dialog::LABEL),
    Command::new(NEW_SHELL, "tab.new_shell", "New shell tab").keys("Ctrl+Shift+T"),
    Command::new(NEW_OPENCODE, "tab.new_opencode", "New OpenCode tab…"),
    Command::new(NEW_CODEX, "tab.new_codex", "New Codex tab…"),
    Command::new(NEXT_TAB, "tab.next", "Next tab").keys("Ctrl+Tab"),
    Command::new(PREV_TAB, "tab.previous", "Previous tab").keys("Ctrl+Shift+Tab"),
    Command::new(CLOSE_TAB, "tab.close", "Close terminal tab").keys("Ctrl+Shift+W"),
    Command::new(REFRESH, "view.refresh", "Refresh").keys("F5"),
    Command::new(FIND, "view.find", "Search sessions").keys("Ctrl+F"),
    Command::new(PALETTE, "view.palette", "Command palette").keys("Ctrl+K"),
    Command::new(SWITCHER, "session.switch", "Quick switcher").keys("Ctrl+P"),
    Command::new(RENAME, "session.rename", "Rename session").keys("F2"),
    Command::new(PIN, "session.pin", "Pin / unpin session").keys("Ctrl+D"),
    Command::new(SUGGEST, "session.suggest", "Suggest names for the selected session"),
    Command::new(SUGGEST_BATCH, "session.suggest_recent", "Suggest names for all unnamed recent sessions"),
    Command::new(MEANING_INDEX, "session.meaning_index", "Summarize sessions for search by meaning…"),
    Command::new(MEANING_ASK, "session.meaning_ask", "Ask about past sessions…"),
    Command::new(ACCOUNTS, "app.accounts", "Accounts…"),
    Command::new(SETTINGS, "app.settings", "Settings…"),
    Command::new(ABOUT, "app.about", "About"),
    Command::new(WELCOME, "app.welcome", "Welcome…"),
    Command::new(ARCHIVE_OLD, "session.archive_old", "Archive older sessions…"),
    Command::new(crate::import_dialog::COMMAND, "session.import", crate::import_dialog::LABEL),
    Command::new(crate::housekeeping::COMMAND, "app.housekeeping", crate::housekeeping::LABEL),
    Command::new(crate::duplicates::COMMAND, "session.clean_duplicates", crate::duplicates::LABEL),
];

/// One file, however it is reached: a further account's transcripts are read through its
/// `projects` junction, the Sessions list names the primary's path (as `share::transcript_reachable`
/// compares them). Paths that cannot be resolved compare as written, in any case.
pub(crate) fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => {
            let norm = |p: &Path| p.to_string_lossy().replace('/', "\\").to_lowercase();
            norm(a) == norm(b)
        }
    }
}

/// A branch on its way: what starts it once its transcript copy is written.
pub struct BranchJob {
    launch: claude_switch_core::Launch,
    account: String,
    session: claude_switch_core::Session,
    /// The transcript Chat reads, which is copied.
    source: std::path::PathBuf,
    new_id: String,
    cut: claude_switch_core::branch::Cut,
}

impl BranchJob {
    fn write(&self) -> Result<(), String> {
        claude_switch_core::branch::write(&self.source, &self.session.id, &self.new_id, self.cut)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

impl AppState {
    /// Runs a command of the table (or a palette entry's id).
    /// Whether a CLI session opens in a tab of this window. Off Windows always: there is no
    /// console window to open it in (the setting is shown on Windows only).
    pub(crate) fn cli_in_tabs(&self) -> bool {
        !cfg!(windows) || self.config.embedded_terminal
    }

    pub fn command(&mut self, now: Instant, id: u32, anchor: Option<Rect>) {
        // On the Workers tab the selected session is hidden: its commands (F2, Ctrl+D, the
        // palette's) do not act on it unseen.
        if self.tabs.workers_shown() && on_selected_session(id) {
            return;
        }
        match id {
            NEW_SESSION => self.ask_new_session(),
            crate::import_dialog::COMMAND => self.ask_import(),
            crate::housekeeping::COMMAND => self.ask_housekeeping(),
            crate::duplicates::COMMAND => self.ask_duplicates(),
            crate::compact_dialog::COMMAND => {
                if let Some(tab) = self.tabs.shown() {
                    self.ask_tab_compact(tab.id, None);
                } else {
                    self.ask_compact(false);
                }
            }
            NEW_DESKTOP if self.desktop_missing() => {
                self.warn("Desktop not installed", Refusal::NoDesktopApp.to_string());
            }
            NEW_DESKTOP => {
                let folder = self.start_folder();
                let account = self.folder_open(&folder, App::Desktop).0.to_owned();
                self.new_session_now(now, App::Desktop, &account, &folder, false);
            }
            crate::delete::DELETE_ROW | crate::delete::COPY_DELETE => self.delete_action(id),
            ARCHIVE_OLD | ARCHIVE_ROW | ARCHIVE_FOLDER | UNARCHIVE_ROW | UNARCHIVE_SELECTED | UNARCHIVE_ALL
            | REPORT => {
                self.archive_action(now, id);
            }
            REFRESH => self.refresh(now),
            ACCOUNTS => self.dialog = Some(dialogs::accounts(self, now)),
            SETTINGS => self.opencode_settings(false),
            ABOUT => self.dialog = Some(Dialog::About),
            WELCOME => self.open_welcome(),
            PALETTE => self.open_palette(),
            SWITCHER => self.quick_switcher(),
            RENAME => self.ask_rename_session(),
            SET_TOPIC => self.ask_set_topic(),
            SUGGEST | SUGGEST_BATCH => self.ask_naming(id == SUGGEST_BATCH),
            MEANING_INDEX => self.ask_meaning_index(),
            MEANING_ASK => self.ask_meaning_question(),
            HIDE_FOLDER if let Some(key) = self.context_folder.take() => self.toggle_group_hidden(now, key),
            HIDE | HIDE_FOLDER => self.toggle_hidden(now, id == HIDE_FOLDER),
            PIN => {
                if let Some(&i) = self.selected.as_ref().and_then(|id| self.by_id.get(id)) {
                    self.toggle_pin(i);
                    self.reveal_selected();
                }
            }
            COPY_ID | COPY_PATH | REVEAL | OPEN_FOLDER => self.session_file_action(now, id),
            SESSION_VIEW => self.toggle_session_view(),
            CHAT_LAYOUT => self.set_chat_layout(!self.chat_active()),
            SET_GOAL => {
                if let Some(id) = self.tabs.shown().map(|t| t.id) {
                    self.goal_dialog(id);
                }
            }
            TAB_HANDOVER_POINT => {
                if let Some(id) = self.tabs.shown().filter(|t| t.pane.is_some() || t.native.is_some()).map(|t| t.id) {
                    let anchor = self
                        .rect_of(crate::state::Target::Chat(crate::view::chat::Control::Context))
                        .or_else(|| self.rect_of(crate::state::Target::Tab(id)))
                        .unwrap_or(Rect::new(200.0, 80.0, 0.0, 0.0));
                    self.tab_handover_point_menu(id, anchor);
                }
            }
            PASTE => self.paste(),
            NEW_SHELL => self.new_shell(now),
            NEW_OPENCODE => self.ask_new_opencode_tab(),
            NEW_NATIVE => self.ask_new_native_tab(),
            FLIP_OPENCODE => {
                if let Some(id) = self.tabs.active {
                    self.flip_opencode(id);
                }
            }
            OPEN_OPENCODE_CHAT => {
                if let Some(id) = self.tabs.active {
                    self.open_terminal_in_chat(id);
                }
            }
            OPEN_OPENCODE_TERMINAL => {
                if let Some(id) = self.tabs.active {
                    self.ask_open_opencode_terminal(id);
                }
            }
            NEW_CODEX => self.ask_new_codex_tab(),
            FIND_TERMINAL => self.open_find(),
            SPLIT_RIGHT | SPLIT_DOWN => {
                if let Some(t) = self.tabs.active {
                    let axis = if id == SPLIT_RIGHT { crate::panes::Axis::Right } else { crate::panes::Axis::Down };
                    self.split_pane(now, t, axis);
                }
            }
            CLOSE_PANE => {
                if let Some(t) = self.tabs.active {
                    self.ask_close_pane(t);
                }
            }
            NEXT_PANE => self.focus_next_pane(),
            NEXT_TAB | PREV_TAB => self.step_tab(id == NEXT_TAB),
            CLOSE_TAB => {
                if let Some(t) = self.tabs.active {
                    self.ask_close_tab(t);
                }
            }
            FIND => {
                self.show_sessions();
                self.focus = Focus::Search;
                self.search.select_all();
            }
            OPEN_CLI | OPEN_DESKTOP => {
                if self.selected_session().is_some_and(claude_switch_core::Session::is_native) {
                    self.warn(
                        "Not available for native sessions",
                        "Open in CLI and Open in Desktop are for Claude Code sessions. Press Enter to open in a native tab.".into(),
                    );
                    return;
                }
                let app = if id == OPEN_CLI { App::Cli } else { App::Desktop };
                let account = self.current().slug.clone();
                if let Some(s) = self.selected.clone() {
                    self.open(now, &s, account, app);
                }
            }
            OPEN_COPY => {
                if let Some(s) = self.selected_session().cloned() {
                    if s.is_native() {
                        self.copy_native_session(now, &s.id);
                    } else {
                        self.open_copy(now, &s.id);
                    }
                }
            }
            MOVE_FOLDER => {
                if let Some(s) = self.selected.clone() {
                    self.pick_session_folder(now, &s, None);
                }
            }
            OPEN_LAST => {
                if let Some(choice) = self.selected_history() {
                    self.open_history(choice);
                } else if let Some(id) = self.selected_session().map(|s| s.id.clone()) {
                    self.open_last(now, &id);
                }
            }
            OPEN_AS => {
                if let Some(s) = self.selected_session().cloned() {
                    if s.is_native() {
                        self.open_last(now, &s.id);
                    } else {
                        let anchor = anchor.unwrap_or(Rect::new(self.mouse.0, self.mouse.1, 0.0, 0.0));
                        self.menu = Some((
                            MenuKind::OpenAs,
                            Menu::new_marked(self.open_as_items(), 0.0, 0.0, false).around(anchor),
                        ));
                    }
                }
            }
            OPEN_JSON => {
                if let Some(s) = self.selected_session() {
                    if s.is_native() {
                        self.warn("Not available for native sessions", "JSON mode is for Claude Code sessions.".into());
                        return;
                    }
                    let id = s.id.clone();
                    let account = self.folder_open(&s.cwd, s.last_app).0.to_owned();
                    self.open_json(now, &id, account);
                }
            }
            OPEN_JSON_CLI => {
                if self.selected_session().is_some_and(claude_switch_core::Session::is_native) {
                    self.warn("Not available for native sessions", "JSON mode is for Claude Code sessions.".into());
                    return;
                }
                let account = self.current().slug.clone();
                if let Some(s) = self.selected.clone() {
                    self.open_json(now, &s, account);
                }
            }
            OPEN_JSON_AS => {
                if self.selected_session().is_some_and(claude_switch_core::Session::is_native) {
                    self.warn("Not available for native sessions", "JSON mode is for Claude Code sessions.".into());
                    return;
                }
                if self.selected.is_some() {
                    let anchor = anchor.unwrap_or(Rect::new(self.mouse.0, self.mouse.1, 0.0, 0.0));
                    self.menu = Some((
                        MenuKind::OpenAs,
                        Menu::new_marked(self.open_json_as_items(), 0.0, 0.0, false).around(anchor),
                    ));
                }
            }
            x if (OPEN_JSON_AS_BASE..OPEN_JSON_AS_BASE + 200).contains(&x) => {
                if self.selected_session().is_some_and(claude_switch_core::Session::is_native) {
                    self.warn("Not available for native sessions", "JSON mode is for Claude Code sessions.".into());
                    return;
                }
                if let (Some(a), Some(s)) =
                    (self.config.accounts.get((x - OPEN_JSON_AS_BASE) as usize), self.selected.clone())
                {
                    let slug = a.slug.clone();
                    self.open_json(now, &s, slug);
                }
            }
            x if (OPEN_AS_BASE..OPEN_AS_BASE + 200).contains(&x) => {
                if self.selected_session().is_some_and(claude_switch_core::Session::is_native) {
                    self.warn(
                        "Not available for native sessions",
                        "Open as account is for Claude Code sessions.".into(),
                    );
                    return;
                }
                let k = ((x - OPEN_AS_BASE) / 2) as usize;
                let app = if (x - OPEN_AS_BASE).is_multiple_of(2) { App::Cli } else { App::Desktop };
                if let (Some(a), Some(s)) = (self.config.accounts.get(k), self.selected.clone()) {
                    let slug = a.slug.clone();
                    self.open(now, &s, slug, app);
                }
            }
            x if (ACCOUNT_BASE..SESSION_BASE).contains(&x) => {
                if let Some(a) = self.config.accounts.get((x - ACCOUNT_BASE) as usize) {
                    self.switch_account(&a.slug.clone());
                }
            }
            x if x >= SESSION_BASE => {
                if let Some(choice) = self.oc_history.palette.get(&x).cloned() {
                    self.open_history(choice);
                } else if let Some(id) = self.palette_session(x).map(str::to_owned) {
                    self.select(&id);
                    self.reveal_selected();
                    self.command(now, OPEN_LAST, None);
                }
            }
            _ => {}
        }
    }

    pub fn switch_account(&mut self, slug: &str) {
        if self.config.current != slug {
            self.config.current = slug.to_string();
            self.save_config();
            self.rebuild_accounts();
        }
    }

    /// The items of "Open as…": every account, in each app, independent of the folder default.
    /// One heading per account over two short rows (toolkit `Item::heading`, 2026-12-01).
    fn open_as_items(&self) -> Vec<MarkedItem<u32>> {
        let mut items: Vec<MarkedItem<u32>> = Vec::new();
        for (k, a) in self.config.accounts.iter().enumerate() {
            let id = OPEN_AS_BASE + k as u32 * 2;
            items.push(Item::new(0, a.name.clone()).heading());
            items.push(Item::new(id, "CLI").into());
            items.push(desktop_item(Item::new(id + 1, "Desktop"), self.desktop_missing()).into());
        }
        if items.is_empty() {
            items.push(Item::new(0, "There is no other account").enabled(false).into());
        }
        items.push(Item::new(crate::compact_dialog::COMMAND, crate::compact_dialog::LABEL).sep().into());
        items
    }

    /// The row menu with Shift held or not (owner, 2026-12-04): while Shift is down the open entries
    /// switch in place to JSON mode ("Open in CLI" opens in JSON mode as the same account, "Open
    /// as…" offers the accounts and opens in JSON mode); "Open in Desktop" has no JSON meaning and
    /// goes quiet. Called when the menu opens and whenever Shift is pressed or released with it open.
    pub fn row_menu_shift(&mut self, shift: bool) {
        let Some((MenuKind::Row, menu)) = &mut self.menu else { return };
        for item in &mut menu.items {
            match (item.id, shift) {
                (OPEN_CLI, true) => (item.id, item.label) = (OPEN_JSON_CLI, "Open in JSON mode".into()),
                (OPEN_JSON_CLI, false) => (item.id, item.label) = (OPEN_CLI, "Open in CLI".into()),
                (OPEN_AS, true) => (item.id, item.label) = (OPEN_JSON_AS, "Open in JSON mode as…".into()),
                (OPEN_JSON_AS, false) => (item.id, item.label) = (OPEN_AS, "Open as…".into()),
                (OPEN_DESKTOP, _) => item.enabled = !shift,
                _ => {}
            }
        }
        // A highlighted row that Shift just greyed out must not stay chosen for Enter or Space.
        if menu.hover.is_some_and(|k| menu.items.get(k).is_none_or(|i| !i.enabled)) {
            menu.hover = None;
        }
    }

    /// The items of "Open in JSON mode as…": every account, independent of the folder default.
    fn open_json_as_items(&self) -> Vec<MarkedItem<u32>> {
        let mut items: Vec<MarkedItem<u32>> = (self.config.accounts.iter().enumerate())
            .map(|(k, a)| Item::new(OPEN_JSON_AS_BASE + k as u32, a.name.clone()).into())
            .collect();
        if items.is_empty() {
            items.push(Item::new(0, "There is no account").enabled(false).into());
        }
        items
    }

    /// Opens a session in JSON mode for this opening only, whatever Settings › Chat says
    /// (owner, 2026-12-03): Claude Code over stream-json in a Chat tab, as `account`. Not
    /// remembered: the saved tab and the folder default do not keep it, and a restart, a wake or
    /// a relaunch follows the setting. A session open in a tab already shows that tab, whatever
    /// its engine. The checks are "Open in CLI"'s (running, cold cache, the desktop app's record).
    pub fn open_json(&mut self, now: Instant, id: &str, account: String) {
        let (target, slug) = (id.to_owned(), account.clone());
        let key = Some(crate::launch_profiles::LaunchKey::Session(target.clone()));
        if self.defer_for_launch(Some(&account), key, move |st, now| st.open_json(now, &target, slug)) {
            return;
        }
        let Some(&i) = self.by_id.get(id) else { return };
        let session = self.sessions[i].clone();
        if self.focus_tab_of(now, id, &account) {
            return;
        }
        if let Some(r) = self.running_of(id) {
            let text = self.already_open_text(r);
            self.warn("Already open", text);
            return;
        }
        match self.resume_warning(&session, &account, App::Cli) {
            Some((title, text)) => {
                let approval = self.resume_approval(id, &account, None);
                if session.desktop_account.is_none()
                    && session.desktop_id.is_none()
                    && self.offer_account_copy(&approval, App::Cli, true, None, Some(&text))
                {
                    return;
                }
                let then = Pending::OpenJson { approval };
                self.dialog = Some(Dialog::Confirm { title, text, ok: "Continue".into(), then });
            }
            None => self.open_json_now(now, id, &account),
        }
    }

    /// [`Self::open_now`] in JSON mode for this opening: the next tab opened is a JSON tab
    /// (`stream_tab::JsonOnce`). Where it cannot be, it opens through the terminal and says why.
    pub fn open_json_now(&mut self, now: Instant, id: &str, account: &str) {
        let (target, slug, folder) = (id.to_owned(), account.to_owned(), self.folder_choice_of(id));
        let key = Some(crate::launch_profiles::LaunchKey::Session(target.clone()));
        if self.defer_for_launch(Some(account), key, move |st, now| {
            st.with_folder_choice(&target, folder, |st| st.open_json_now(now, &target, &slug));
        }) {
            return;
        }
        self.open_json_approved(now, self.resume_approval(id, account, None));
    }

    fn open_json_approved(&mut self, now: Instant, approval: ResumeApproval) {
        let (id, account) = (approval.session.as_str(), approval.account.as_str());
        let Some(&i) = self.by_id.get(id) else { return };
        let session = self.sessions[i].clone();
        if let Err(error) = self.check_resume_approval(&approval) {
            return self.refused("Not opened", error);
        }
        if self.focus_tab_of(now, id, account) {
            return;
        }
        let mut session = session;
        let chosen = self.folder_choice_of(id);
        let keep_folder = chosen.is_some();
        let then = Pending::OpenJson { approval: approval.clone() };
        let Some(picked) = self.folder_gone(&mut session, then) else { return };
        if self.offer_account_copy(&approval, App::Cli, true, chosen.clone(), None) {
            return;
        }
        let refused = self.json_once_refused();
        let launch = match self.prepare_resume(&session, account, App::Cli) {
            Err(Refusal::AlreadyRunning(r)) => {
                let text = self.already_open_text(&r);
                return self.warn("Already open", text);
            }
            Err(r) => return self.refused("Not opened", r),
            Ok(l) => l,
        };
        let (title, name) = (self.title_of(&session).to_owned(), self.account_name(account));
        let done = match refused {
            None => format!("Opened \u{201c}{title}\u{201d} in JSON mode as {name}"),
            Some(why) => format!("{} (not in JSON mode: {why})", resume_status(App::Cli, &title, &name)),
        };
        let intent = OpenIntent {
            id: id.into(),
            account: account.into(),
            app: App::Cli,
            json: true,
            folder: chosen,
            automatic: false,
            approval: Some(approval.clone()),
        };
        self.begin_opening(intent);
        // Not remembered as the folder's default either: a plain double-click goes on as before.
        let started = self.start_json_once(now, refused, |st| {
            st.start_with_result(now, &launch, Some(approval.clone()), Some(account), done, None)
        });
        self.opening = None;
        if let Ok(tab) = started
            && keep_folder
        {
            self.save_open_folders(tab, account, OpenFolders { session: id.into(), picked, default: None });
        }
    }

    /// Runs `start` as a one-off JSON opening (`stream_tab::JsonOnce`): when nothing refused it
    /// (`refused`, [`Self::json_once_refused`]), the next tab opened is a JSON tab in the Chat
    /// layout; a launch that still opened through the terminal says why. Gives `start`'s answer.
    pub(crate) fn start_json_once<T>(
        &mut self,
        now: Instant,
        refused: Option<&'static str>,
        start: impl FnOnce(&mut Self) -> T,
    ) -> T {
        self.streams.json_once = refused.is_none().then_some(crate::stream_tab::JsonOnce::Asked);
        let started = start(self);
        if let Some(crate::stream_tab::JsonOnce::Terminal(why)) = self.streams.json_once.take() {
            self.toast(format!("Not in JSON mode after all: {why}. It runs through the terminal."), now);
        }
        started
    }

    /// Why a one-off JSON opening cannot be one before anything starts; `None` when it can (the
    /// demo pretends, as it does for every launch).
    pub(crate) fn json_once_refused(&self) -> Option<&'static str> {
        if self.source.is_demo() {
            None
        } else if !self.cli_in_tabs() {
            Some("it runs only in a tab of this window (Settings: Open CLI sessions in a tab of this window)")
        } else if self.marks_read_only {
            Some(crate::stream_tab::MARKS_READ_ONLY)
        } else {
            None
        }
    }

    /// Opens a session: asks first for a cold cache or a Desktop record when opening in the CLI.
    pub fn open(&mut self, now: Instant, id: &str, account: String, app: App) {
        self.open_with(now, id, account, app, false, false);
    }

    fn open_last(&mut self, now: Instant, id: &str) {
        if let Some(s) = self.by_id.get(id).and_then(|&i| self.sessions.get(i)).filter(|s| s.is_native()).cloned() {
            if let Some(tab_id) = self.native_tab_of(&s.id).map(|t| t.id) {
                self.show_tab(tab_id);
                return;
            }
            if let Err(why) = self.open_native_session(&s.cwd, s.id, s.model)
                && !self.menu.as_ref().is_some_and(|(k, _)| *k == MenuKind::NativeEndpoint)
            {
                self.error("The session was not opened", why);
            }
            return;
        }
        let target = id.to_owned();
        if self.defer_for_profiles(None, move |st, now| st.open_last(now, &target)) {
            return;
        }
        match self.session_open_live(id) {
            Some(crate::folder_defaults::LiveOpen::Ready(account, app, by_owner)) => {
                self.open_with(now, id, account, app, true, by_owner)
            }
            Some(crate::folder_defaults::LiveOpen::Unverified { fallback, app, accounts }) => {
                self.ask_unverified_owner_open(now, id, fallback, app, &accounts, None)
            }
            Some(crate::folder_defaults::LiveOpen::UnknownOwner { fallback, app, owner_uuid }) => {
                self.ask_unknown_owner_open(now, id, fallback, app, owner_uuid, None)
            }
            None => {}
        }
    }

    pub(crate) fn open_with(
        &mut self,
        now: Instant,
        id: &str,
        account: String,
        app: App,
        automatic: bool,
        by_owner: bool,
    ) {
        let (target, slug) = (id.to_owned(), account.clone());
        let key = Some(crate::launch_profiles::LaunchKey::Session(target.clone()));
        if self.defer_for_launch(Some(&account), key, move |st, now| {
            st.open_with(now, &target, slug, app, automatic, by_owner)
        }) {
            return;
        }
        let Some(&i) = self.by_id.get(id) else { return };
        let session = self.sessions[i].clone();
        let owner = by_owner.then_some(session.owner_uuid.as_deref()).flatten();
        if self.focus_tab_with_approval(
            now,
            id,
            &account,
            owner.map(|owner| self.resume_approval(id, &account, Some(owner))),
        ) {
            return;
        }
        if let Some(r) = self.running_of(id) {
            let text = self.already_open_text(r);
            self.warn("Already open", text);
            return;
        }
        match self.resume_warning(&session, &account, app) {
            Some((title, text)) => {
                let approval = self.resume_approval(id, &account, owner);
                // Fold the cold-cache warning into the account decision. Keep
                // the separate concurrent-use safeguard for sessions in Desktop.
                let desktop_warning =
                    app == App::Cli && (session.desktop_account.is_some() || session.desktop_id.is_some());
                if !automatic && !desktop_warning && self.offer_account_copy(&approval, app, false, None, Some(&text)) {
                    return;
                }
                let then = Pending::Open {
                    id: id.to_string(),
                    account,
                    app,
                    automatic,
                    folder: None,
                    approval: Some(approval),
                };
                self.dialog = Some(Dialog::Confirm { title, text, ok: "Continue".into(), then });
            }
            None => self.open_now(now, id, &account, app, automatic, by_owner),
        }
    }

    fn ask_unverified_owner_open(
        &mut self,
        now: Instant,
        id: &str,
        fallback: String,
        app: App,
        unverified: &[String],
        folder: Option<Option<PathBuf>>,
    ) {
        let Some(&i) = self.by_id.get(id) else { return };
        let session = self.sessions[i].clone();
        if let Some(tab) = self.tab_of_session(id).and_then(|tab| self.tabs.get_mut(tab)) {
            if !tab.waiting_to_resume() {
                self.focus_tab_of(now, id, &fallback);
                return;
            }
            // The probe or a layout switch may complete while this question is on screen.
            tab.resume_approval = None;
            tab.resume_withdrawn = true;
            self.autosave_soon(now);
        }
        if let Some(r) = self.running_of(id) {
            let text = self.already_open_text(r);
            self.warn("Already open", text);
            return;
        }
        let name = self.account_name(&fallback);
        let title = format!("Open as {name}?");
        let lead = format!(
            "Could not verify whether {} owns this session from its Claude Code profile. Open as {name} anyway, or cancel and refresh first?",
            unverified.join(", ")
        );
        let text = match self.resume_warning(&session, &fallback, app) {
            Some((_, warning)) => format!("{lead}\n\n{warning}"),
            None => lead,
        };
        let Some(owner) = session.owner_uuid else { return };
        let Ok(login) = self.resume_login_uuid(&fallback) else { return };
        let (text, ok) = account::fallback_copy(text, "Continue".into(), &login, &owner, app, &name);
        let then = Pending::OpenFallback { id: id.to_string(), account: fallback, app, folder, owner, login };
        self.dialog = Some(Dialog::Confirm { title, text, ok, then });
    }

    fn ask_unknown_owner_open(
        &mut self,
        now: Instant,
        id: &str,
        fallback: String,
        app: App,
        owner_uuid: String,
        folder: Option<Option<PathBuf>>,
    ) {
        let Some(&i) = self.by_id.get(id) else { return };
        let session = self.sessions[i].clone();
        if let Some(tab) = self.tab_of_session(id).and_then(|tab| self.tabs.get_mut(tab)) {
            if !tab.waiting_to_resume() {
                self.focus_tab_of(now, id, &fallback);
                return;
            }
            tab.resume_approval = None;
            tab.resume_withdrawn = true;
            self.autosave_soon(now);
        }
        if let Some(r) = self.running_of(id) {
            let text = self.already_open_text(r);
            self.warn("Already open", text);
            return;
        }
        let msg = claude_switch_core::accounts::owner_missing_message(
            &owner_uuid,
            &self.known_logins,
            &self.config.accounts,
            &fallback,
        );
        let text = match self.resume_warning(&session, &fallback, app) {
            Some((_, warning)) => format!("{}\n\n{warning}", msg.text),
            None => msg.text,
        };
        let Ok(login) = self.resume_login_uuid(&fallback) else { return };
        let (text, fallback_label) =
            account::fallback_copy(text, msg.fallback_label, &login, &owner_uuid, app, &self.account_name(&fallback));
        let then = Pending::UnknownOwner {
            id: id.to_string(),
            fallback,
            fallback_label,
            sign_in_slug: msg.sign_in_slug,
            app,
            folder,
            owner: owner_uuid,
            login,
        };
        self.dialog = Some(Dialog::Confirm { title: msg.title, text, ok: msg.sign_in_label, then });
    }

    fn ask_unverified_owner_copy(
        &mut self,
        id: &str,
        fallback: String,
        delete: bool,
        unverified: &[String],
        folder: Option<Option<PathBuf>>,
    ) {
        let Some(&i) = self.by_id.get(id) else { return };
        let session = self.sessions[i].clone();
        let name = self.account_name(&fallback);
        let title = format!("Open a copy as {name}?");
        let lead = format!(
            "Could not verify whether {} owns this session from its Claude Code profile. Open a copy as {name} anyway, or cancel and refresh first?",
            unverified.join(", ")
        );
        let text = match self.source.carry_warning(&self.config, &session, &fallback) {
            Some(warning) => format!("{lead}\n\n{warning}"),
            None => lead,
        };
        let mut approval = self.resume_approval(id, &fallback, None);
        approval.fallback_for.clone_from(&approval.transcript_owner);
        let then = Pending::Copy {
            id: id.to_string(),
            account: fallback,
            delete,
            automatic: false,
            folder,
            approval: Some(approval),
        };
        self.dialog = Some(Dialog::Confirm { title, text, ok: "Continue".into(), then });
    }

    fn with_folder_choice(&mut self, id: &str, folder: Option<Option<PathBuf>>, f: impl FnOnce(&mut Self)) {
        if let Some(choice) = folder {
            self.gone_folder_choice = Some((id.to_owned(), choice));
        }
        f(self);
        self.gone_folder_choice = None;
    }

    fn take_folder_choice_of(&mut self, id: &str) -> Option<Option<PathBuf>> {
        if self.gone_folder_choice.as_ref().is_some_and(|(of, _)| of == id) {
            self.gone_folder_choice.take().map(|(_, choice)| choice)
        } else {
            None
        }
    }

    /// Resumes an opening after a deferral (confirmation dialog, folder picker, or unverified
    /// retry). For automatic openings, re-resolves the live account and asks for confirmation
    /// again if the target account changed or could not be verified.
    fn resume_deferred_open(&mut self, now: Instant, intent: OpenIntent) {
        let OpenIntent { id, account, app, automatic, folder, approval, .. } = intent;
        let (id, account) = (id.as_str(), account.as_str());
        let Some(&i) = self.by_id.get(id) else { return };
        let folder = folder.or_else(|| self.take_folder_choice_of(id));
        if !automatic {
            let approved = approval.unwrap_or_else(|| self.resume_approval(id, account, None));
            return self.with_folder_choice(id, folder, |st| st.open_now_approved(now, approved, app, false, false));
        }
        match self.session_open_live(id) {
            Some(crate::folder_defaults::LiveOpen::Ready(live_account, _, by_owner)) => {
                let session = &self.sessions[i];
                let owner = by_owner.then_some(session.owner_uuid.as_deref()).flatten();
                let current = self.resume_approval(id, &live_account, owner);
                if live_account != account || approval.as_ref().is_some_and(|previous| *previous != current) {
                    let new_name = self.account_name(&live_account);
                    let old_name = self.account_name(account);
                    let title = format!("Open as {new_name}?");
                    let lead = if live_account != account {
                        format!(
                            "The account for this session changed while waiting. Open it as {new_name} instead of {old_name}?"
                        )
                    } else {
                        format!("The owner or login changed while waiting. Open it as {new_name}?")
                    };
                    let text = match self.resume_warning(session, &live_account, app) {
                        Some((_, warning)) => format!("{lead}\n\n{warning}"),
                        None => lead,
                    };
                    let then = Pending::Open {
                        id: id.to_string(),
                        account: live_account,
                        app,
                        automatic: true,
                        folder,
                        approval: Some(current),
                    };
                    self.dialog = Some(Dialog::Confirm { title, text, ok: "Continue".into(), then });
                    return;
                }
                self.with_folder_choice(id, folder, |st| st.open_now_approved(now, current, app, true, by_owner));
            }
            Some(crate::folder_defaults::LiveOpen::Unverified { fallback, accounts, .. }) => {
                self.ask_unverified_owner_open(now, id, fallback, app, &accounts, folder);
            }
            Some(crate::folder_defaults::LiveOpen::UnknownOwner { fallback, owner_uuid, .. }) => {
                self.ask_unknown_owner_open(now, id, fallback, app, owner_uuid, folder);
            }
            None => {}
        }
    }

    /// Opens a copy of a session (a fork, a new session) in the CLI using the same account choice
    /// as plain Open ([`Self::session_open_live`]: the account that owns it, else the folder's
    /// default): safe while the original runs anywhere. The carry warning applies to it too.
    pub fn open_copy(&mut self, now: Instant, id: &str) {
        let target = id.to_owned();
        if self.defer_for_profiles(None, move |st, now| st.open_copy(now, &target)) {
            return;
        }
        match self.session_open_live(id) {
            Some(crate::folder_defaults::LiveOpen::Ready(account, _, by_owner)) => {
                self.open_copy_with(now, id, account, true, by_owner);
            }
            Some(crate::folder_defaults::LiveOpen::UnknownOwner { fallback, .. }) => {
                self.open_copy_with(now, id, fallback, true, false);
            }
            Some(crate::folder_defaults::LiveOpen::Unverified { fallback, accounts, .. }) => {
                self.ask_unverified_owner_copy(id, fallback, false, &accounts, None);
            }
            None => {}
        }
    }

    pub fn open_copy_as(&mut self, now: Instant, id: &str, account: String) {
        self.open_copy_with(now, id, account, false, false);
    }

    fn open_copy_with(&mut self, now: Instant, id: &str, account: String, automatic: bool, by_owner: bool) {
        let (target, slug) = (id.to_owned(), account.clone());
        let key = Some(crate::launch_profiles::LaunchKey::Session(target.clone()));
        if self.defer_for_launch(Some(&account), key, move |st, now| {
            st.open_copy_with(now, &target, slug, automatic, by_owner)
        }) {
            return;
        }
        let Some(&i) = self.by_id.get(id) else { return };
        let session = self.sessions[i].clone();
        let owner = by_owner.then_some(()).and(session.owner_uuid.as_deref());
        let approval = self.resume_approval(id, &account, owner);
        match self.source.carry_warning(&self.config, &session, &account) {
            Some(text) => {
                let title = format!("Open a copy as {}?", self.account_name(&account));
                let then = Pending::Copy {
                    id: id.to_string(),
                    account,
                    delete: false,
                    automatic,
                    folder: None,
                    approval: Some(approval),
                };
                self.dialog = Some(Dialog::Confirm { title, text, ok: "Continue".into(), then });
            }
            None => self.copy_approved(now, approval, false, automatic, by_owner),
        }
    }

    /// Resumes an Open a copy after a deferral (confirmation dialog or folder picker). For
    /// automatic copies, re-resolves the live account and asks again if the target changed or
    /// could not be verified.
    fn resume_deferred_copy(&mut self, now: Instant, then: Pending) {
        let Pending::Copy { id, account, delete, automatic, folder, approval } = then else { return };
        let (id, account) = (id.as_str(), account.as_str());
        let Some(&i) = self.by_id.get(id) else { return };
        let folder = folder.or_else(|| self.take_folder_choice_of(id));
        if !automatic {
            let approved = approval.unwrap_or_else(|| self.resume_approval(id, account, None));
            return self.with_folder_choice(id, folder, |st| st.copy_approved(now, approved, delete, false, false));
        }
        let live = match self.session_open_live(id) {
            Some(crate::folder_defaults::LiveOpen::Ready(live_account, _, by_owner)) => {
                Some(Ok((live_account, by_owner)))
            }
            Some(crate::folder_defaults::LiveOpen::UnknownOwner { fallback, .. }) => Some(Ok((fallback, false))),
            Some(crate::folder_defaults::LiveOpen::Unverified { fallback, accounts, .. }) => {
                Some(Err((fallback, accounts)))
            }
            None => None,
        };
        match live {
            Some(Ok((live_account, by_owner))) => {
                let session = &self.sessions[i];
                let owner = by_owner.then_some(()).and(session.owner_uuid.as_deref());
                let current = self.resume_approval(id, &live_account, owner);
                if live_account != account || approval.as_ref().is_some_and(|previous| *previous != current) {
                    let new_name = self.account_name(&live_account);
                    let old_name = self.account_name(account);
                    let title = format!("Open a copy as {new_name}?");
                    let lead = if live_account != account {
                        format!(
                            "The account for this session changed while waiting. Open a copy as {new_name} instead of {old_name}?"
                        )
                    } else {
                        format!("The owner or login changed while waiting. Open a copy as {new_name}?")
                    };
                    let text = match self.source.carry_warning(&self.config, session, &live_account) {
                        Some(warning) => format!("{lead}\n\n{warning}"),
                        None => lead,
                    };
                    let then = Pending::Copy {
                        id: id.to_string(),
                        account: live_account,
                        delete,
                        automatic: true,
                        folder,
                        approval: Some(current),
                    };
                    self.dialog = Some(Dialog::Confirm { title, text, ok: "Continue".into(), then });
                    return;
                }
                self.with_folder_choice(id, folder, |st| st.copy_approved(now, current, delete, true, by_owner));
            }
            Some(Err((fallback, accounts))) => {
                self.ask_unverified_owner_copy(id, fallback, delete, &accounts, folder);
            }
            None => {}
        }
    }

    /// Opens a copy; with `delete`, the original is deleted once the copy's transcript is written.
    #[cfg(test)]
    pub fn copy_now_then(
        &mut self,
        now: Instant,
        id: &str,
        account: &str,
        delete: bool,
        automatic: bool,
        by_owner: bool,
    ) {
        let owner = by_owner.then_some(()).and(self.indexed_owner(id));
        self.copy_approved(now, self.resume_approval(id, account, owner), delete, automatic, by_owner);
    }

    fn copy_approved(&mut self, now: Instant, approval: ResumeApproval, delete: bool, automatic: bool, by_owner: bool) {
        let (id, account) = (approval.session.clone(), approval.account.clone());
        let Some(&i) = self.by_id.get(&id) else { return };
        if let Err(error) = self.check_resume_approval(&approval) {
            return self.refused("Not copied", error);
        }
        let mut session = self.sessions[i].clone();
        let then = Pending::Copy {
            id: id.clone(),
            account: account.clone(),
            delete,
            automatic,
            folder: None,
            approval: Some(approval.clone()),
        };
        if self.folder_gone(&mut session, then).is_none() {
            return;
        }
        let copy_id = match crate::compact_open::session_id() {
            Ok(id) => id,
            Err(e) => return self.error("Not opened", e),
        };
        let approval = approval.for_copy(&copy_id);
        match self.prepare_copy(&session, &approval) {
            Err(r) => self.refused("Not opened", r),
            Ok(l) => {
                if !self.source.is_demo() && !self.record_copy(&copy_id, &id) {
                    return;
                }
                let name = self.account_name(&account);
                let done = format!("Opened a copy of \u{201c}{}\u{201d} as {name}", self.title_of(&session));
                if let Ok(tab) = self.start_with_result(
                    now,
                    &l,
                    Some(approval),
                    Some(&account),
                    done,
                    Some((&session.cwd, App::Cli, by_owner)),
                ) {
                    self.save_open_folders(
                        tab,
                        &account,
                        OpenFolders {
                            session: copy_id.clone(),
                            picked: None,
                            default: Some((session.cwd.clone(), App::Cli, by_owner)),
                        },
                    );
                    if delete && self.source.is_demo() {
                        self.toast("Demo: the original was not deleted".into(), now);
                    } else if delete {
                        let tab = self.cli_in_tabs().then_some(self.tabs.active).flatten();
                        self.delete_after_copy(&session, &copy_id, &account, tab);
                    }
                } else if !self.source.is_demo() {
                    self.marks.clear_parent(&copy_id);
                    self.save_marks();
                }
            }
        }
    }

    /// Branch at a message of the conversation in tab `tab`: a new session, as the tab's account,
    /// that continues from a copy of the transcript Chat reads, cut at the end of that message's
    /// turn (`view::model::Model::branch_cut`). The copy is written off the window's thread; the
    /// session starts once it is there ([`Self::branch_written`]).
    pub fn branch_at(&mut self, now: Instant, tab: u64, item: claude_switch_core::transcript::ItemId) {
        let Some(t) = self.tabs.get(tab) else { return };
        let Some(pane) = t.pane.as_ref() else { return };
        let account = t.account.clone().unwrap_or_else(|| self.current().slug.clone());
        let (source, id, cut) = match pane.branch_plan(item) {
            Ok(plan) => plan,
            Err(why) => return self.error("Not branched", why.into()),
        };
        let Some(mut session) = self.by_id.get(&id).map(|&i| self.sessions[i].clone()) else {
            return self
                .error("Not branched", "The session is not in the Sessions list yet. Try again in a moment.".into());
        };
        let target = id.clone();
        let choice = self.folder_choice_of(&id);
        let key = Some(crate::launch_profiles::LaunchKey::Tab(tab));
        if self.defer_for_launch(Some(&account), key, move |st, now| {
            if st
                .tabs
                .get(tab)
                .and_then(|t| t.pane.as_ref())
                .is_some_and(|pane| pane.branch_plan(item).is_ok_and(|(_, current, _)| current == target))
            {
                st.with_folder_choice(&target, choice, |st| st.branch_at(now, tab, item));
            }
        }) {
            return;
        }
        // The launch checks (the account, its login, its folder) are the list's session's; the copy
        // is of the file Chat reads. They must be one file.
        if !self.source.is_demo() && !same_file(&session.file, &source) {
            return self.error(
                "Not branched",
                "The Sessions list has another transcript file for this session than the one Chat reads.".into(),
            );
        }
        if self.folder_gone(&mut session, Pending::Branch { id: id.clone(), tab, item }).is_none() {
            return;
        }
        let new_id = match crate::compact_open::session_id() {
            Ok(id) => id,
            Err(e) => return self.error("Not branched", e),
        };
        let launch = match self
            .source
            .branch_checked(&self.config, &session, &account, &new_id, |a| self.check_launch_login(a, None))
        {
            Ok(launch) => launch,
            Err(r) => return self.refused("Not branched", r),
        };
        let job = BranchJob { launch, account, session, source, new_id, cut };
        if self.source.is_demo() {
            return self.branch_written(now, job, Ok(()));
        }
        match self.proxy.clone() {
            Some(proxy) => {
                self.branch_jobs += 1;
                std::thread::spawn(move || {
                    // Whatever happens, the window hears of it.
                    let written = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job.write()))
                        .unwrap_or_else(|_| Err("the branch's writer stopped unexpectedly".to_owned()));
                    if let Ok(proxy) = proxy.lock() {
                        proxy.send(Msg::BranchWritten(Box::new(job), written));
                    }
                });
            }
            None => {
                let written = job.write();
                self.branch_written(now, job, written);
            }
        }
    }

    /// The branch's copy is written (or could not be): its session starts, marked as a copy of the
    /// original, or nothing is left of it.
    pub fn branch_written(&mut self, now: Instant, job: BranchJob, written: Result<(), String>) {
        if let Err(why) = written {
            return self.error("Not branched", format!("Could not write the branch's transcript: {why}"));
        }
        let BranchJob { launch, account, session, source, new_id, .. } = job;
        let remove = || {
            let _ = std::fs::remove_file(source.with_file_name(format!("{new_id}.jsonl")));
        };
        if !self.source.is_demo() && !self.record_copy(&new_id, &session.id) {
            return remove();
        }
        let name = self.account_name(&account);
        let done = format!("Opened a branch of \u{201c}{}\u{201d} as {name}", self.title_of(&session));
        if self
            .start_with_result(now, &launch, None, Some(&account), done, Some((&session.cwd, App::Cli, false)))
            .is_ok()
        {
            self.remember_folder_open(&session.cwd, &account, App::Cli);
        } else if !self.source.is_demo() {
            self.marks.clear_parent(&new_id);
            self.save_marks();
            remove();
        }
    }

    /// Reads the running sessions again, then resumes and starts.
    pub fn open_now(&mut self, now: Instant, id: &str, account: &str, app: App, automatic: bool, by_owner: bool) {
        let (target, slug, folder) = (id.to_owned(), account.to_owned(), self.folder_choice_of(id));
        let key = Some(crate::launch_profiles::LaunchKey::Session(target.clone()));
        if self.defer_for_launch(Some(account), key, move |st, now| {
            st.with_folder_choice(&target, folder, |st| st.open_now(now, &target, &slug, app, automatic, by_owner));
        }) {
            return;
        }
        let Some(&i) = self.by_id.get(id) else { return };
        let owner = by_owner.then_some(self.sessions[i].owner_uuid.as_deref()).flatten();
        self.open_now_approved(now, self.resume_approval(id, account, owner), app, automatic, by_owner);
    }

    pub(crate) fn open_fallback(
        &mut self,
        now: Instant,
        id: &str,
        account: &str,
        app: App,
        folder: Option<Option<PathBuf>>,
        fallback: (String, claude_switch_core::accounts::LiveUuid),
    ) {
        let (target, slug, held_folder, held_fallback) =
            (id.to_owned(), account.to_owned(), folder.clone(), fallback.clone());
        let key = Some(crate::launch_profiles::LaunchKey::Session(target.clone()));
        if self.defer_for_launch(Some(account), key, move |st, now| {
            st.open_fallback(now, &target, &slug, app, held_folder, held_fallback)
        }) {
            return;
        }
        let (owner, login) = fallback;
        if self.by_id.get(id).and_then(|&i| self.sessions[i].owner_uuid.as_deref()) != Some(owner.as_str()) {
            self.warn("Owner changed", "Open the session again to confirm the account.".into());
            return;
        }
        if self.resume_login_uuid(account).as_ref() != Ok(&login)
            || login == claude_switch_core::accounts::LiveUuid::Unknown
        {
            self.warn(
                "Confirm the account",
                "Refresh and open the session again so Switch can verify the fallback login.".into(),
            );
            return;
        }
        let claude_switch_core::accounts::LiveUuid::Known(uuid) = &login else { return };
        let approval = ResumeApproval {
            session: id.into(),
            source: None,
            account: account.into(),
            owner: uuid.clone(),
            transcript_owner: Some(owner.clone()),
            login,
            fallback_for: Some(owner),
            account_copy: None,
        };
        let waiting_json = self
            .tab_of_session(id)
            .and_then(|tab| self.tabs.get(tab))
            .is_some_and(|t| t.waiting_to_resume() && t.stream.is_some());
        if let Some(copy) = AccountCopy::new(&approval, app, waiting_json, folder.clone()) {
            self.open_account_copy(now, copy);
        } else {
            self.with_folder_choice(id, folder, |st| st.open_now_approved(now, approval, app, false, false));
        }
    }

    fn open_now_approved(&mut self, now: Instant, approval: ResumeApproval, app: App, automatic: bool, by_owner: bool) {
        let id = approval.session.as_str();
        let account = approval.account.as_str();
        let Some(&i) = self.by_id.get(id) else { return };
        let mut session = self.sessions[i].clone();
        if let Err(error) = self.check_resume_approval(&approval) {
            return self.refused("Not opened", error);
        }
        let approved = (approval.owner.is_some() || approval.fallback_for.is_some()).then(|| approval.clone());
        if self.focus_tab_with_approval(now, id, account, approved) {
            return;
        }
        let chosen = self.folder_choice_of(id);
        // The desktop app keeps its own folder for a session.
        let picked = if app == App::Cli {
            let then = if let Some(owner) = &approval.fallback_for {
                Pending::OpenFallback {
                    id: id.into(),
                    account: account.into(),
                    app,
                    folder: None,
                    owner: owner.clone(),
                    login: approval.login.clone(),
                }
            } else {
                Pending::Open {
                    id: id.into(),
                    account: account.into(),
                    app,
                    automatic,
                    folder: None,
                    approval: Some(approval.clone()),
                }
            };
            let Some(picked) = self.folder_gone(&mut session, then) else { return };
            picked
        } else {
            None
        };
        if self.offer_account_copy(&approval, app, false, chosen.clone(), None) {
            return;
        }
        match self.prepare_resume_for_owner(&session, account, app, approval.owner.as_deref()) {
            Err(Refusal::AlreadyRunning(r)) => {
                let text = self.already_open_text(&r);
                self.warn("Already open", text)
            }
            Err(r) => self.refused("Not opened", r),
            Ok(l) => {
                let done = resume_status(app, self.title_of(&session), &self.account_name(account));
                let intent = OpenIntent {
                    id: id.into(),
                    account: account.into(),
                    app,
                    json: false,
                    folder: chosen,
                    automatic,
                    approval: Some(approval.clone()),
                };
                self.begin_opening(intent);
                let started = self.start_with_result(
                    now,
                    &l,
                    Some(approval.clone()),
                    Some(account),
                    done,
                    Some((&session.cwd, app, by_owner)),
                );
                self.opening = None;
                if let Ok(tab) = started {
                    self.save_open_folders(
                        tab,
                        account,
                        OpenFolders { session: id.into(), picked, default: Some((session.cwd, app, by_owner)) },
                    );
                }
            }
        }
    }

    fn save_open_folders(&mut self, tab: Option<u64>, account: &str, folders: OpenFolders) {
        if let Some(tab) = tab.and_then(|id| self.tabs.get_mut(id)).filter(|tab| tab.waiting_to_resume()) {
            tab.open_folders = Some(folders);
        } else {
            self.finish_open_folders(account, folders);
        }
    }

    pub(crate) fn finish_open_folders(&mut self, account: &str, folders: OpenFolders) {
        if let Some(folder) = folders.picked {
            self.set_session_folder(&folders.session, &folder);
        }
        if let Some((cwd, app, by_owner)) = folders.default {
            self.remember_open(&cwd, account, app, by_owner);
        }
    }

    /// Notes the opening about to start, for [`Self::refused_unverified`]: whether the running
    /// check already settled for it ([`Self::reopen`]).
    fn begin_opening(&mut self, intent: OpenIntent) {
        let settled = self.settled_for.take().is_some_and(|id| id == intent.id);
        self.opening = Some((intent, settled));
    }

    /// The opening again from the start (its checks, its warnings, its folder), after the
    /// running check settled (`settled`) or on "Check again".
    pub(crate) fn reopen(&mut self, now: Instant, intent: OpenIntent, settled: bool) {
        let held = intent.clone();
        let account = (!intent.automatic).then_some(intent.account.as_str());
        let key = Some(crate::launch_profiles::LaunchKey::Session(intent.id.clone()));
        if self.defer_for_launch(account, key, move |st, now| st.reopen(now, held, settled)) {
            return;
        }
        self.settled_for = settled.then(|| intent.id.clone());
        if intent.json {
            let approved = intent.approval.unwrap_or_else(|| self.resume_approval(&intent.id, &intent.account, None));
            self.with_folder_choice(&intent.id, intent.folder, |st| st.open_json_approved(now, approved));
        } else {
            self.resume_deferred_open(now, intent);
        }
        self.settled_for = None;
    }

    /// The folder already chosen for `id`'s gone folder, which the opening about to start takes.
    fn folder_choice_of(&self, id: &str) -> Option<Option<PathBuf>> {
        self.gone_folder_choice.as_ref().filter(|(of, _)| of == id).map(|(_, choice)| choice.clone())
    }

    /// The running check settled for an opening it refused: tried again now, or held while
    /// something is over the window, so it never opens under a dialog shown meanwhile. Several
    /// held ones wait in order (the same one once), each run once nothing is over the window.
    pub(crate) fn open_settled(&mut self, now: Instant, intent: OpenIntent) {
        if self.nothing_over() && self.held_open.is_empty() {
            self.reopen(now, intent, true);
        } else if !self.held_open.contains(&intent) {
            self.held_open.push_back(intent);
        }
    }

    /// The held openings (`open_settled`), oldest first, while nothing is over the window: one
    /// that shows a dialog keeps the rest waiting. True when any ran.
    pub(crate) fn release_held_open(&mut self, now: Instant) -> bool {
        let mut ran = false;
        while self.nothing_over() {
            let Some(intent) = self.held_open.pop_front() else { break };
            self.reopen(now, intent, true);
            ran = true;
        }
        ran
    }

    /// An opening refused because the running check could not read everything. The first time,
    /// the check is repeated for about a second off the window's thread and without the lock, then
    /// the opening is tried again (its deciding check under the lock, as always); after that, the
    /// refusal is shown with "Check again".
    fn refused_unverified(&mut self, refusal: Refusal) {
        let text = refusal.to_string();
        let Some((intent, settled)) = self.opening.take() else { return self.error("Not opened", text) };
        if !settled && let (crate::source::Source::Real(roots), Some(proxy)) = (&self.source, self.proxy.clone()) {
            let (roots, config) = (roots.clone(), self.config.clone());
            std::thread::spawn(move || {
                claude_switch_core::running::settle(&roots, &config);
                if let Ok(proxy) = proxy.lock() {
                    proxy.send(Msg::OpenSettled(intent));
                }
            });
            return;
        }
        self.info = Some(
            mdshared_ui::infobar::InfoBar::new(mdshared_ui::infobar::Severity::Error, "Not opened", text)
                .closable(true)
                .action(CHECK_AGAIN, "Check again"),
        );
        self.check_again = Some(intent);
    }

    /// The safeguard for the window's own tabs: a session open in one counts as running at
    /// once, before any file says so. Shows that tab instead. True when there was one.
    fn focus_tab_of(&mut self, now: Instant, id: &str, account: &str) -> bool {
        self.focus_tab_with_approval(now, id, account, None)
    }

    fn focus_tab_with_approval(
        &mut self,
        now: Instant,
        id: &str,
        account: &str,
        approval: Option<ResumeApproval>,
    ) -> bool {
        let Some(tab) = self.tab_of_session(id) else { return false };
        let Some(waiting) = self.tabs.get(tab).filter(|tab| tab.waiting_to_resume()) else {
            self.show_tab(tab);
            self.toast("Already open in a tab".into(), now);
            return true;
        };
        if let Some(waiting_account) = waiting.account.as_deref()
            && waiting_account != account
        {
            let waiting = self.account_name(waiting_account);
            let requested = self.account_name(account);
            self.warn(
                "Session waiting in another account",
                format!("The waiting tab is set to start as {waiting}. This opening requested {requested}."),
            );
            return true;
        }
        let prior = waiting.resume_approval.as_ref();
        let current = !waiting.resume_withdrawn && prior.is_some_and(|a| self.check_resume_approval(a).is_ok());
        if let Some(approved) = approval {
            if approved.fallback_for.is_some()
                || current && (waiting.expected_owner.is_none() || waiting.expected_owner == approved.owner)
            {
                self.approve_waiting_resume(now, tab, approved);
            } else {
                self.ask_waiting_resume(tab, now, approved);
            }
            return true;
        }
        if !current || prior.is_some_and(account::foreign_resume) {
            let approved = self.resume_approval(id, account, None);
            self.ask_waiting_resume(tab, now, approved);
            return true;
        }
        self.show_tab(tab);
        self.toast("Already open in a tab".into(), now);
        true
    }

    fn ask_waiting_resume(&mut self, tab: u64, now: Instant, approval: ResumeApproval) {
        let Some(waiting) = self.tabs.get_mut(tab) else { return };
        waiting.resume_approval = None;
        waiting.resume_withdrawn = true;
        self.autosave_soon(now);
        let name = self.account_name(&approval.account);
        let (text, ok) = if account::foreign_resume(&approval) {
            (
                format!(
                    "This session belongs to another account. Your draft stays in the waiting tab.\n\n{}",
                    account::explanation(App::Cli, &name)
                ),
                "Copy and continue",
            )
        } else {
            ("Use the currently signed-in login for this waiting session?".into(), "Continue")
        };
        self.dialog = Some(Dialog::Confirm {
            title: format!("Open as {name}?"),
            text,
            ok: ok.into(),
            then: Pending::ApproveWaitingResume { tab, approval },
        });
    }

    pub(crate) fn approve_waiting_resume(&mut self, now: Instant, id: u64, approval: ResumeApproval) {
        let held = approval.clone();
        let key = Some(crate::launch_profiles::LaunchKey::Tab(id));
        if self.defer_for_launch(Some(&approval.account), key, move |st, now| st.approve_waiting_resume(now, id, held))
        {
            return;
        }
        if let Err(error) = self.check_resume_approval(&approval) {
            self.refused("Not opened", error);
            return;
        }
        let Some(tab) = self.tabs.get_mut(id).filter(|tab| {
            tab.waiting_to_resume()
                && tab.session.as_deref() == Some(&approval.session)
                && tab.account.as_deref() == Some(&approval.account)
        }) else {
            return;
        };
        if let Some(copy) = AccountCopy::new(&approval, App::Cli, true, None) {
            return self.open_account_copy(now, copy);
        }
        tab.expected_owner.clone_from(&approval.owner);
        tab.resume_approval = Some(approval);
        tab.resume_withdrawn = false;
        if let Some(waiting) = tab.stream.as_mut().and_then(|stream| stream.waiting.as_mut()) {
            waiting.asked = false;
        }
        self.show_tab(id);
        self.autosave_soon(now);
        self.toast("Already open in a tab".into(), now);
    }

    /// "Check again" on a refusal from an incomplete running check: the same opening from the
    /// start, as the same account.
    pub(crate) fn check_again(&mut self, now: Instant) {
        self.info = None;
        let Some(intent) = self.check_again.take() else { return };
        self.reopen(now, intent, false);
    }

    /// Runs a launch; on success notes it and says so. A launch that needs a terminal opens a
    /// tab of the window when the setting says so (the demo starts nothing either way).
    /// `account` gives the tab its colour.
    pub fn start(&mut self, now: Instant, l: &Launch, note: Option<(&str, &str)>, account: Option<&str>, done: String) {
        let _ = self.start_with_result(
            now,
            l,
            note.map(|(id, account)| self.resume_approval(id, account, None)),
            account,
            done,
            None,
        );
    }

    /// Returns the new tab's id when started in a tab. Refusals and pending handoffs return `Err`
    /// so the caller waits to remember the folder preference.
    pub(crate) fn start_with_result(
        &mut self,
        now: Instant,
        l: &Launch,
        approval: Option<ResumeApproval>,
        account: Option<&str>,
        done: String,
        folder: Option<(&Path, App, bool)>,
    ) -> Result<Option<u64>, ()> {
        match self.start_launch_outcome(now, l, approval, account, done, folder) {
            Ok(LaunchOutcome::Started(tab)) => Ok(tab),
            Ok(LaunchOutcome::PendingDesktop) | Err(()) => Err(()),
        }
    }

    pub(crate) fn start_launch_outcome(
        &mut self,
        now: Instant,
        l: &Launch,
        approval: Option<ResumeApproval>,
        account: Option<&str>,
        done: String,
        folder: Option<(&Path, App, bool)>,
    ) -> Result<LaunchOutcome, ()> {
        if !self.source.is_demo() && crate::run::needs_desktop_worker(l) {
            if self.desktop_job.is_some() {
                self.warn("Desktop handoff pending", "Wait for the current handoff to finish.".into());
                return Err(());
            }
            let checked = approval
                .as_ref()
                .map(|a| {
                    self.check_resume_approval(a)?;
                    let account = claude_switch_core::account(&self.config, &a.account)?;
                    Ok((account.clone(), self.launch_profile_stamp(account)?))
                })
                .transpose();
            let stamp = match checked {
                Ok(stamp) => stamp,
                Err(error) => {
                    self.refused("Not opened", error);
                    return Err(());
                }
            };
            self.start_desktop_handoff(
                l.clone(),
                approval.map(DesktopApproval::new),
                done,
                stamp,
                crate::run::native_program_worker,
            );
            if self.desktop_job.is_none() {
                return Err(());
            }
            self.desktop_folder_open = self
                .desktop_job
                .as_ref()
                .and(folder.zip(account))
                .map(|((cwd, app, by_owner), slug)| (cwd.to_owned(), slug.to_owned(), app, by_owner));
            return Ok(LaunchOutcome::PendingDesktop);
        }
        let in_tab = self.cli_in_tabs() && l.place == Place::Terminal;
        self.info = None;
        let (started, history) = match self.start_launch(l, approval, account, in_tab) {
            Ok(outcome) => outcome,
            Err(r @ Refusal::Unverified(_)) => {
                self.refused_unverified(r);
                return Err(());
            }
            Err(r) => {
                self.refused("Not opened", r);
                return Err(());
            }
        };
        let result = match started {
            Ok(tab) => {
                if self.info.is_none() {
                    let done = if self.source.is_demo() { format!("{done} (demo: nothing started)") } else { done };
                    self.toast(done, now);
                }
                Ok(LaunchOutcome::Started(tab))
            }
            Err(e) => {
                self.error("Could not start it", format!("{}: {e}", l.program.display()));
                Err(())
            }
        };
        if let Err(error) = history {
            self.error("Could not finish the launch record", error.to_string());
        }
        result
    }

    /// A refusal as the window says it; an account that is not signed in gets a Sign in button.
    pub fn refused(&mut self, title: &str, r: Refusal) {
        if let Refusal::NotLoggedIn(_, slug) = &r
            && let Some(a) = self.config.accounts.iter().find(|a| &a.slug == slug)
        {
            self.dialog = Some(Dialog::Confirm {
                title: "Sign in first".into(),
                text: r.to_string(),
                ok: "Sign in".into(),
                then: Pending::SignIn { slug: a.slug.clone() },
            });
            return;
        }
        self.error(title, r.to_string());
    }

    fn start_desktop_handoff(
        &mut self,
        launch: Launch,
        approval: Option<DesktopApproval>,
        done: String,
        stamp: Option<(claude_switch_core::Account, claude_switch_core::accounts::ProfileStamp)>,
        resolve_native: impl FnOnce(&Path) -> std::io::Result<PathBuf> + Send + 'static,
    ) {
        let source = self.source.clone();
        let config = self.config.clone();
        self.desktop_approval = approval.clone();
        match mdshared_app::job::Job::start(self.wake_fn(), move |cancel, _| {
            let reservation = approval
                .as_ref()
                .map(|a| source.reserve(&config, &a.session, &a.account))
                .transpose()
                .map_err(|e| e.to_string())?
                .flatten();
            let check_approval = || {
                let changed = stamp.as_ref().is_some_and(|(account, expected)| {
                    source
                        .roots()
                        .is_some_and(|roots| claude_switch_core::accounts::profile_stamp(roots, account) != *expected)
                });
                if let Some(approval) = &approval {
                    approval.check_owner()?;
                }
                if changed {
                    return Err(std::io::Error::other(
                        "The Claude Code profile changed. Open the session again to confirm.",
                    ));
                }
                Ok(())
            };
            let before_spawn = || {
                check_approval()?;
                if cancel.cancelled() {
                    return Err(std::io::ErrorKind::Interrupted.into());
                }
                Ok(())
            };
            let result = check_approval()
                .and_then(|()| {
                    if crate::run::needs_terminal(&launch) {
                        crate::run::run_unseen(&launch, resolve_native, || cancel.cancelled(), before_spawn)
                    } else {
                        crate::run::run_checked(&launch, resolve_native, before_spawn)
                    }
                })
                .map(|()| done);
            let history = reservation
                .map(|r| match &result {
                    Ok(_) => r.finish_desktop(),
                    Err(e) if matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::Interrupted) => {
                        Ok(())
                    }
                    Err(_) => r.finish(false),
                })
                .transpose();
            match (result, history) {
                (Ok(done), Ok(_)) => Ok(done),
                (Err(error), Ok(_)) => Err(error.to_string()),
                (Ok(done), Err(history)) => Err(format!("{done}; could not update launch history: {history}")),
                (Err(error), Err(history)) => Err(format!("{error}; could not roll back launch history: {history}")),
            }
        }) {
            Ok(job) => self.desktop_job = Some(job),
            Err(error) => {
                self.desktop_approval = None;
                self.error("Could not start desktop handoff", error.to_string());
            }
        }
    }

    pub fn take_desktop_job(&mut self, now: Instant) -> bool {
        if !self.desktop_job.as_ref().is_some_and(|job| !job.running()) {
            return false;
        }
        self.desktop_approval = None;
        let folder = self.desktop_folder_open.take();
        let handover = self.desktop_handover.take();
        match self.desktop_job.take().and_then(|job| job.take()) {
            Some(Ok(done)) => {
                if let Some(pending) = handover {
                    if let (crate::source::Source::Real(roots), Some(saved)) = (&self.source, pending.saved.as_deref())
                    {
                        claude_switch_core::compact::mark_opened(roots, saved);
                    }
                    if let Some(Dialog::Compact(dialog)) = &self.dialog
                        && dialog.saved.as_deref() == pending.saved.as_deref()
                        && let Some(Dialog::Compact(mut dialog)) = self.dialog.take()
                    {
                        dialog.settle_desktop_opened(self);
                    }
                    let msg = if pending.delete_original {
                        format!("{done} {}", crate::compact_dialog::DESKTOP_KEEPS)
                    } else {
                        done
                    };
                    self.toast(msg, now);
                } else {
                    self.toast(done, now);
                }
                if let Some((cwd, account, app, by_owner)) = folder {
                    self.remember_open(&cwd, &account, app, by_owner);
                }
            }
            Some(Err(error)) => {
                if handover.is_some()
                    && let Some(Dialog::Compact(dialog)) = &mut self.dialog
                {
                    dialog.set_desktop_error(error.clone());
                }
                self.error("Desktop handoff", error);
            }
            None => {
                let error = "The handoff worker stopped.".to_owned();
                if handover.is_some()
                    && let Some(Dialog::Compact(dialog)) = &mut self.dialog
                {
                    dialog.set_desktop_error(error.clone());
                }
                self.error("Desktop handoff", error);
            }
        }
        true
    }

    /// A plain shell in a tab, in the selected session's folder or the home folder.
    pub fn new_shell(&mut self, now: Instant) {
        let cwd = self.start_folder();
        let l = claude_switch_core::launch::shell(&cwd);
        if self.source.is_demo() {
            self.toast(format!("{} (demo: nothing started)", l.label), now);
            return;
        }
        if let Err(e) = self.open_tab(&l, None, None) {
            self.error("Could not start it", format!("{}: {e}", l.program.display()));
        }
    }

    /// An existing folder for a shell, or the home folder.
    fn start_folder(&self) -> PathBuf {
        self.selected_session()
            .map(|s| s.cwd.clone())
            .filter(|c| !c.as_os_str().is_empty() && (self.source.is_demo() || c.is_dir()))
            .unwrap_or_else(|| self.source.home())
    }

    /// Starts a new session in `cwd` as `account` in `app`. `json`: the New session dialog's "Open
    /// in JSON mode" (CLI only): a one-off JSON opening as [`Self::open_json_now`]'s, whatever
    /// Settings › Chat says, and not remembered; the folder default keeps only account and app.
    pub fn new_session_now(&mut self, now: Instant, app: App, account: &str, cwd: &Path, json: bool) {
        let (retry_account, retry_folder) = (account.to_owned(), cwd.to_owned());
        let key = Some(crate::launch_profiles::LaunchKey::NewSession(retry_account.clone(), retry_folder.clone()));
        if app == App::Cli
            && self.defer_for_launch(Some(account), key, move |st, now| {
                st.new_session_now(now, app, &retry_account, &retry_folder, json)
            })
        {
            return;
        }
        let approval = (app == App::Cli).then(|| self.resume_approval("", account, None));
        let l = match self.source.new_session(&self.config, account, app, cwd) {
            Ok(l) => l,
            Err(r) => return self.refused("Not started", r),
        };
        let slug = account;
        let account = account.to_owned();
        let cwd = cwd.to_owned();
        let start = move |st: &mut Self, now| {
            let mut l = l;
            let account = account.as_str();
            let cwd = cwd.as_path();
            let json = json && app == App::Cli;
            if app == App::Cli && !st.cli_in_tabs() && !st.source.is_demo() {
                match crate::compact_open::session_id() {
                    Ok(id) => l.args.extend(["--session-id".into(), id]),
                    Err(error) => return st.error("Not started", error),
                }
            }
            let folder = cwd.file_name().map_or_else(|| cwd.display().to_string(), |n| n.to_string_lossy().into());
            let where_ = crate::folder_defaults::app_label(app);
            let name = st.account_name(account);
            let desktop = app == App::Desktop;
            let done = if desktop {
                format!("Opened Desktop as {name}")
            } else {
                format!("Started a new session in {folder} as {name} in {where_}")
            };
            // The desktop app asks for its own folder: nothing is remembered for `cwd`.
            let at = (!desktop).then_some((cwd, app, false));
            let started = if json {
                let refused = st.json_once_refused();
                let done = match refused {
                    None => format!("Started a new session in {folder} as {name} in JSON mode"),
                    Some(why) => format!("{done} (not in JSON mode: {why})"),
                };
                st.start_json_once(now, refused, |st| st.start_with_result(now, &l, approval, Some(account), done, at))
            } else {
                st.start_with_result(now, &l, approval, Some(account), done, at)
            };
            if let Ok(tab) = started
                && !desktop
            {
                let session = tab.and_then(|id| st.tabs.get(id)?.session.clone()).unwrap_or_default();
                st.save_open_folders(
                    tab,
                    account,
                    OpenFolders { session, picked: None, default: Some((cwd.to_owned(), app, false)) },
                );
            }
        };
        if app != App::Cli || !self.defer_for_profiles(Some(slug), start.clone()) {
            start(self, now);
        }
    }

    pub fn main_menu(&mut self, anchor: Rect) {
        let k = |id| self.keymap.hint(id);
        let mut items = vec![
            Item::new(SWITCHER, "Quick switcher").hint(if self.terminal_shown() { "Ctrl+Shift+P" } else { "Ctrl+P" }),
            Item::new(NEW_OPENCODE, "New OpenCode tab…"),
            Item::new(NEW_NATIVE, "New native agent tab…").text_hint("experimental"),
        ];
        items.extend([
            Item::new(ACCOUNTS, "Accounts…"),
            Item::new(SETTINGS, "Settings…"),
            Item::new(crate::import_dialog::COMMAND, crate::import_dialog::LABEL),
            Item::new(crate::housekeeping::COMMAND, crate::housekeeping::LABEL),
            Item::new(PALETTE, "Command palette").hint(k(PALETTE)).sep(),
            Item::new(WELCOME, "Welcome…"),
            Item::new(ABOUT, "About"),
        ]);
        let mut menu = Menu::new(items, 0.0, 0.0, true).around(anchor).min_width(200.0);
        menu.set_high_contrast(false);
        self.menu = Some((MenuKind::Main, menu));
    }

    pub fn open_palette(&mut self) {
        let mut session_entries = std::collections::HashMap::new();
        let missing = self.desktop_missing();
        let native_selected =
            !self.terminal_shown() && self.selected_session().is_some_and(claude_switch_core::Session::is_native);
        let mut entries: Vec<Entry> = self
            .keymap
            .entries()
            .filter(|e| {
                !(native_selected
                    && matches!(
                        e.id,
                        OPEN_CLI
                            | OPEN_DESKTOP
                            | OPEN_AS
                            | OPEN_JSON
                            | OPEN_JSON_CLI
                            | OPEN_JSON_AS
                            | crate::delete::COPY_DELETE
                    ))
            })
            .map(|e| if missing && e.id == NEW_DESKTOP { e.enabled(false).text_hint("not installed") } else { e })
            .map(|e| e.group(0))
            .collect();
        entries.push(Entry::new(NEW_NATIVE, "New native agent tab (experimental)…").group(0));
        if self.archive_count != 0 {
            entries.push(Entry::new(REPORT, "Archive summary report…").group(0));
        }
        if self.terminal_shown() {
            entries.push(Entry::new(PASTE, "Paste").group(0));
            if !self.opencode_chat_active() {
                entries.push(Entry::new(FIND_TERMINAL, "Find in terminal").hint("Ctrl+Shift+F").group(0));
            }
            if let Some(tab) = self.tabs.shown().filter(|t| t.opencode.is_some()) {
                entries.push(Entry::new(FLIP_OPENCODE, tab.flip_label()).group(0));
            }
            if let Some(label) = self.tabs.shown().and_then(crate::tabs::Tab::opencode_chat_action) {
                entries.push(Entry::new(OPEN_OPENCODE_CHAT, label).group(0));
            }
            // A native tab's session is not OpenCode's: it has no terminal to open.
            if let Some(tab) = self.tabs.shown().filter(|t| t.is_opencode_chat() && t.native.is_none()) {
                entries.push(
                    Entry::new(OPEN_OPENCODE_TERMINAL, "Open in terminal")
                        .enabled(tab.opencode_chat_session().is_some())
                        .group(0),
                );
            }
            if self.tabs.active.is_some_and(|t| self.can_split(t)) {
                entries.push(Entry::new(SPLIT_RIGHT, "Split right").group(0));
                entries.push(Entry::new(SPLIT_DOWN, "Split down").group(0));
            }
            if self.tabs.shown().is_some_and(|t| t.shows_panes()) {
                entries.push(Entry::new(CLOSE_PANE, "Close pane").group(0));
                entries.push(Entry::new(NEXT_PANE, "Next pane").group(0));
            }
        }
        if let Some(tab) = self.tabs.shown().filter(|tab| tab.native.is_some()) {
            let point_hint = match tab.auto.point {
                Some(p) => format!("tab: {}", crate::auto_handover::point_short_label(p)),
                None => format!("setting: {}", crate::auto_handover::point_short_label(self.config.compact.auto_point)),
            };
            entries.push(Entry::new(TAB_HANDOVER_POINT, "Hand over at…").text_hint(point_hint).group(0));
            let label =
                if self.native_goal(tab.id).is_some_and(|g| !g.is_empty()) { "Edit goal…" } else { "Set goal…" };
            entries.push(Entry::new(SET_GOAL, label).group(0));
        }
        if let Some(tab) = self.tabs.shown().filter(|tab| tab.pane.is_some()) {
            entries.push(Entry::new(CHAT_LAYOUT, "Switch Chat / Terminal (F6 works while this list is open)").group(0));
            let point_hint = match tab.auto.point {
                Some(p) => format!("tab: {}", crate::auto_handover::point_short_label(p)),
                None => format!("setting: {}", crate::auto_handover::point_short_label(self.config.compact.auto_point)),
            };
            entries.push(Entry::new(TAB_HANDOVER_POINT, "Hand over at…").text_hint(point_hint).group(0));
            if self.chat_active() {
                let label = if tab.goal.is_some() { "Edit goal…" } else { "Set goal…" };
                entries.push(Entry::new(SET_GOAL, label).group(0));
            }
            if !self.chat_active() {
                entries.push(Entry::new(SESSION_VIEW, "Toggle session view · Ctrl+Shift+E").group(0));
            }
        }
        for (k, a) in self.config.accounts.iter().enumerate() {
            entries.push(Entry::new(ACCOUNT_BASE + k as u32, format!("Switch to account {}", a.name)).group(1));
        }
        let mut times = Vec::new();
        for (i, s) in self.sessions.iter().enumerate() {
            if !self.listed(s) {
                continue;
            }
            let folder = s.cwd.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
            let hint = if s.is_native() { format!("Native · {folder}") } else { folder };
            let entry = SESSION_BASE + i as u32;
            session_entries.insert(entry, s.id.clone());
            entries.push(Entry::new(entry, format!("Open {}", self.title_of(s))).text_hint(hint).group(2));
            if self.config.show_opencode_sessions {
                times.push(s.last_active_ms);
            }
        }
        self.oc_history.palette.clear();
        self.oc_history.snapshot = None;
        if self.config.show_opencode_sessions {
            if self.oc_history.loading.is_some() && self.oc_history.rows.is_empty() {
                self.oc_history.snapshot = Some((entries.clone(), times.clone()));
            }
            entries = self.oc_history.merge_palette(entries, times);
        }
        let mut p = Palette::new();
        p.set_groups(vec![(0, "Commands".into()), (1, "Accounts".into()), (2, "Sessions".into())]);
        p.set_entries(entries);
        p.set_placeholder("Type a command or a session");
        p.open("");
        self.palette = Some(p);
        self.palette_sessions = session_entries;
    }

    fn palette_session(&self, entry: u32) -> Option<&str> {
        let id = self.palette_sessions.get(&entry)?;
        let s = self.sessions.get(*self.by_id.get(id)?)?;
        (s.id == *id && self.listed(s)).then_some(id.as_str())
    }

    pub fn row_menu(&mut self, entry: usize, anchor: Rect) {
        if let Some(mdshared_ui::sections::Entry::Heading(g)) = self.sections.entry(entry) {
            if let Some(key) = self.groups[g].key.strip_prefix("folder:")
                && self.groups[g].rows.iter().any(|&i| i < self.sessions.len())
            {
                self.context_folder = Some(key.to_string());
                let mut items = vec![
                    Item::new(HIDE_FOLDER, "Folder hidden"),
                    Item::new(ARCHIVE_FOLDER, "Archive folder…").enabled(!key.is_empty()),
                ];
                self.archive_view_items(&mut items);
                self.menu = Some((MenuKind::Row, Menu::new(items, 0.0, 0.0, false).around(anchor).min_width(244.0)));
            }
            return;
        }
        let Some(i) = self.session_at(entry) else { return };
        let id = self.sessions[i].id.clone();
        self.context_folder = None;
        self.select(&id);
        let s = &self.sessions[i];
        let mut items = if s.is_native() {
            vec![
                Item::new(OPEN_LAST, "Open in native tab"),
                Item::new(OPEN_COPY, "Open a copy"),
                Item::new(MOVE_FOLDER, "Continue in another folder…"),
                Item::new(crate::compact_dialog::COMMAND, crate::compact_dialog::LABEL),
                Item::new(RENAME, "Rename").hint("F2").sep(),
                Item::new(SET_TOPIC, "Set topic…"),
                Item::new(SUGGEST, "Suggest name"),
                Item::new(PIN, "Pinned").hint("Ctrl+D").enabled(!self.is_archived(s)),
                Item::new(HIDE, "Session hidden").hint("Delete"),
                Item::new(HIDE_FOLDER, "Folder hidden").enabled(!s.cwd.as_os_str().is_empty()),
                archive_row_item(self.is_archived(s), self.row_flags(s)),
                crate::delete::row_item(self.delete_block(&s.id)),
                Item::new(ARCHIVE_FOLDER, "Archive folder…").enabled(!s.cwd.as_os_str().is_empty()),
                Item::new(OPEN_FOLDER, "Open working folder").enabled(!s.cwd.as_os_str().is_empty()).sep(),
                Item::new(COPY_ID, "Copy session id"),
                Item::new(COPY_PATH, "Copy folder path").enabled(!s.cwd.as_os_str().is_empty()),
                Item::new(REVEAL, "Reveal transcript in Explorer"),
            ]
        } else {
            vec![
                Item::new(OPEN_CLI, "Open in CLI"),
                desktop_item(Item::new(OPEN_DESKTOP, "Open in Desktop"), self.desktop_missing()),
                Item::new(OPEN_AS, "Open as…"),
                Item::new(OPEN_COPY, "Open a copy"),
                crate::delete::copy_item(self.delete_block(&s.id)),
                Item::new(MOVE_FOLDER, "Continue in another folder…"),
                Item::new(crate::compact_dialog::COMMAND, crate::compact_dialog::LABEL),
                Item::new(RENAME, "Rename").hint("F2").sep(),
                Item::new(SET_TOPIC, "Set topic…"),
                Item::new(SUGGEST, "Suggest name"),
                Item::new(PIN, "Pinned").hint("Ctrl+D").enabled(!self.is_archived(s)),
                Item::new(HIDE, "Session hidden").hint("Delete"),
                Item::new(HIDE_FOLDER, "Folder hidden").enabled(!s.cwd.as_os_str().is_empty()),
                archive_row_item(self.is_archived(s), self.row_flags(s)),
                crate::delete::row_item(self.delete_block(&s.id)),
                Item::new(ARCHIVE_FOLDER, "Archive folder…").enabled(!s.cwd.as_os_str().is_empty()),
                Item::new(OPEN_FOLDER, "Open working folder").enabled(!s.cwd.as_os_str().is_empty()).sep(),
                Item::new(COPY_ID, "Copy session id"),
                Item::new(COPY_PATH, "Copy folder path").enabled(!s.cwd.as_os_str().is_empty()),
                Item::new(REVEAL, "Reveal transcript in Explorer"),
            ]
        };
        self.archive_view_items(&mut items);
        self.menu = Some((
            MenuKind::Row,
            Menu::new_marked(crate::delete::marked(items), 0.0, 0.0, false).around(anchor).min_width(244.0),
        ));
    }

    pub(crate) fn row_switches(&self) -> [(u32, bool); 3] {
        let s = self.selected_session();
        let folder =
            self.context_folder.clone().or_else(|| s.map(|s| claude_switch_core::sessions::folder_key(&s.cwd)));
        [
            (PIN, s.is_some_and(|s| self.marks.pinned(&s.id))),
            (HIDE, s.is_some_and(|s| self.marks.hidden(&s.id))),
            (HIDE_FOLDER, folder.is_some_and(|f| self.marks.folder_hidden(&f))),
        ]
    }

    fn session_file_action(&mut self, now: Instant, action: u32) {
        use mdshared_ui::platform::set_clipboard_text;
        let Some(s) = self.selected_session() else { return };
        let (id, cwd, file) = (&s.id, &s.cwd, s.file.clone());
        match action {
            COPY_ID => {
                set_clipboard_text(id);
                self.toast("Session id copied".into(), now);
            }
            COPY_PATH => {
                set_clipboard_text(&cwd.to_string_lossy());
                self.toast("Folder path copied".into(), now);
            }
            OPEN_FOLDER => {
                let folder = cwd.clone();
                self.open_working_folder(now, &folder);
            }
            REVEAL if self.source.is_demo() => self.toast("Demo: Explorer was not started".into(), now),
            REVEAL => {
                let path = file;
                if !path.is_file() {
                    self.warn("Transcript not found", path.display().to_string());
                } else if let Err(e) = crate::run::reveal(&path) {
                    self.error("Could not open Explorer", e.to_string());
                }
            }
            _ => {}
        }
    }
}

impl AppState {
    /// "Continue in another folder…": the system's folder picker, starting at the session's. With
    /// `then`, the folder is for that opening of a session whose folder is gone.
    pub(crate) fn pick_session_folder(&mut self, now: Instant, id: &str, then: Option<Pending>) {
        if self.source.is_demo() {
            self.toast("Demo: the folder picker was not opened".into(), now);
            return;
        }
        let start = self
            .by_id
            .get(id)
            .map(|&i| self.sessions[i].cwd.clone())
            .or_else(|| self.native_tab_of(id).and_then(|t| t.folder.clone()));
        let start = start.filter(|cwd| cwd.is_dir());
        let (proxy, id) = (self.proxy.clone(), id.to_owned());
        mdshared_ui::platform::pick_folder_async(start.as_deref(), move |folder| {
            if let Some(folder) = folder
                && let Some(proxy) = proxy
                && let Ok(proxy) = proxy.lock()
            {
                proxy.send(crate::state::Msg::SessionFolderPicked(id, folder, then));
            }
        });
    }

    /// A folder came back from the picker for session `id`: "Continue in another folder…"
    /// (no `then`), or the opening `then` of a session whose folder is gone, which must be of
    /// the same session (else it is dropped).
    pub(crate) fn session_folder_picked(&mut self, now: Instant, id: String, folder: PathBuf, then: Option<Pending>) {
        let Some(then) = then else { return self.continue_in_folder(now, &id, &folder) };
        if pending_session(&then) != Some(id.as_str()) {
            return;
        }
        if !folder.is_dir() {
            return self.warn("Folder not found", folder.display().to_string());
        }
        self.gone_folder_choice = Some((id, Some(folder)));
        self.run_folder_pending(now, then);
    }

    /// Asks before opening `session` when its folder is gone, rather than starting in the home
    /// folder unasked: [`Pending::FolderGone`] holding `then`, and `None`. Otherwise it may go on:
    /// `Some(Some(folder))` when the user chose `folder` for it, `Some(None)` when the folder is
    /// there, the user chose the home folder, or the demo. A choice is put in `session.cwd`.
    fn folder_gone(&mut self, session: &mut claude_switch_core::Session, then: Pending) -> Option<Option<PathBuf>> {
        if let Some((id, choice)) = self.gone_folder_choice.take()
            && id == session.id
        {
            session.cwd = choice.clone().unwrap_or_else(|| self.source.home());
            return Some(choice);
        }
        if self.source.is_demo() || session.cwd.is_dir() {
            return Some(None);
        }
        let text = if session.cwd.as_os_str().is_empty() {
            "The session does not name its folder. Choose a folder to open it in, or open it in your home folder."
                .to_owned()
        } else {
            format!(
                "{} no longer exists. Choose a folder to open it in, or open it in your home folder.",
                session.cwd.display()
            )
        };
        let then = Pending::FolderGone(Box::new(then));
        self.dialog =
            Some(Dialog::Confirm { title: "Folder not found".into(), text, ok: "Choose folder…".into(), then });
        None
    }

    /// "Choose folder…" for a session whose folder is gone. Resuming it continues it there once
    /// it started there; a copy or a branch starts there and the original keeps its folder.
    pub(crate) fn choose_folder_for(&mut self, now: Instant, then: Pending) {
        let Some(id) = pending_session(&then).map(str::to_owned) else { return };
        self.pick_session_folder(now, &id, Some(then));
    }

    /// "Open in home folder" for a session whose folder is gone.
    pub(crate) fn open_in_home_folder(&mut self, now: Instant, then: Pending) {
        let Some(id) = pending_session(&then).map(str::to_owned) else { return };
        self.gone_folder_choice = Some((id, None));
        self.run_folder_pending(now, then);
    }

    /// The opening held by [`Pending::FolderGone`], after the folder was chosen.
    pub(crate) fn run_folder_pending(&mut self, now: Instant, then: Pending) {
        let profile = match &then {
            Pending::AccountCopy(copy) => Some(Some(copy.approval.account.as_str())),
            Pending::Open { account, automatic, .. } | Pending::Copy { account, automatic, .. } => {
                Some((!*automatic).then_some(account.as_str()))
            }
            Pending::OpenJson { approval } => Some(Some(approval.account.as_str())),
            Pending::OpenFallback { account, .. } => Some(Some(account.as_str())),
            _ => None,
        };
        if let Some(account) = profile
            && let Some(id) = pending_session(&then)
        {
            let (id, choice, held) = (id.to_owned(), self.folder_choice_of(id), then.clone());
            let key = Some(crate::launch_profiles::LaunchKey::Session(id.clone()));
            if self.defer_for_launch(account, key, move |st, now| {
                st.with_folder_choice(&id, choice, |st| st.run_folder_pending(now, held));
            }) {
                self.gone_folder_choice = None;
                return;
            }
        }
        match then {
            Pending::Open { id, account, app, automatic, folder, approval } => {
                self.resume_deferred_open(
                    now,
                    OpenIntent { id, account, app, automatic, folder, approval, json: false },
                );
            }
            Pending::OpenFallback { id, account, app, folder, owner, login } => {
                let folder = folder.or_else(|| self.take_folder_choice_of(&id));
                self.open_fallback(now, &id, &account, app, folder, (owner, login))
            }
            Pending::AccountCopy(copy) => self.open_account_copy(now, *copy),
            Pending::OpenJson { approval } => self.open_json_approved(now, approval),
            then @ Pending::Copy { .. } => self.resume_deferred_copy(now, then),
            Pending::Branch { tab, item, .. } => self.branch_at(now, tab, item),
            _ => {}
        }
        self.gone_folder_choice = None;
    }

    /// Continues session `id` in `folder` as the current account: Claude Code resumes it there and
    /// writes on into the same transcript, naming the new folder in what it writes from now on
    /// (Claude Code 2.1.332). The app remembers the folder for the session, so the list, its
    /// group and the next Open follow it. Only a session that is not open anywhere: it moves when
    /// it starts again.
    pub(crate) fn continue_in_folder(&mut self, now: Instant, id: &str, folder: &std::path::Path) {
        if let Some(tab_id) = self.native_tab_of(id).map(|t| t.id) {
            self.move_open_native_tab(now, tab_id, folder);
            return;
        }
        if let Some(&i) = self.by_id.get(id)
            && self.sessions[i].is_native()
        {
            if self.ambiguous_ids.contains(&id.to_ascii_lowercase()) {
                return self.warn(
                    "Duplicate session id",
                    "Multiple native transcripts share this session id. Nothing was moved.".into(),
                );
            }
            if let crate::source::Source::Real(roots) = &self.source {
                let (ambiguous, partial) = claude_switch_core::sessions::ambiguous_native_ids(roots);
                if partial || ambiguous.contains(&id.to_ascii_lowercase()) {
                    return self.warn(
                        "Duplicate session id",
                        "Multiple native transcripts share this session id (or native folders could not be read). Nothing was moved."
                            .into(),
                    );
                }
            }
            if !folder.is_dir() {
                return self.warn("Folder not found", folder.display().to_string());
            }
            let file = self.sessions[i].file.clone();
            if !file.is_file() {
                return self.warn("Transcript not found", file.display().to_string());
            }
            let lock = match claude_switch_core::native_lock::try_lock(&file) {
                Ok(lock) => lock,
                Err(why) => return self.warn("Session in use", why),
            };
            let current = self.sessions[i].cwd.clone();
            let model = self.sessions[i].model.clone();
            // Validate endpoint/config BEFORE mutating marks or releasing the lock (B7, B17).
            if let Err(why) = self.validate_native_session_open(folder, id, model.as_deref()) {
                drop(lock);
                return self.error("The session was not moved", why);
            }
            let old_marks = self.marks.clone();
            let moved = current != folder;
            if moved {
                let origin = self.marks.native_origin(id).unwrap_or(&current).to_owned();
                if !self.edit_marks(|st| st.marks.move_native(id, &file, &origin, folder)) {
                    return;
                }
                self.sessions[i].cwd = folder.to_path_buf();
                self.all_groups = claude_switch_core::sessions::group_by_folder(&self.sessions);
                self.rebuild_view();
            }
            drop(lock);
            if let Err(why) = self.open_native_session_sync(folder, id.into(), model) {
                if moved {
                    self.marks = old_marks;
                    if !self.marks_read_only {
                        self.save_marks();
                    }
                    if let Some(&idx) = self.by_id.get(id) {
                        self.sessions[idx].cwd = current;
                        self.all_groups = claude_switch_core::sessions::group_by_folder(&self.sessions);
                        self.rebuild_view();
                    }
                }
                self.error("The session was not opened", why);
            }
            return;
        }
        let Some(&i) = self.by_id.get(id) else { return };
        if !folder.is_dir() {
            self.warn("Folder not found", folder.display().to_string());
            return;
        }
        let open_here =
            self.tabs.list.iter().any(|t| t.session.as_deref() == Some(id) || t.resume_id.as_deref() == Some(id));
        if open_here || self.running_of(id).is_some() {
            self.warn(
                "Close the session first",
                "A session continues in another folder when it starts again. Close it, then try again.".into(),
            );
            return;
        }
        if self.sessions[i].cwd != folder && !self.set_session_folder(id, folder) {
            return;
        }
        let account = self.current().slug.clone();
        self.open(now, id, account, App::Cli);
    }

    /// Takes what the shell said to openings queued earlier (`shell_open`) and shows it.
    pub(crate) fn shell_open_failures(&mut self) -> bool {
        let failures = self.shell_queue.take_failures();
        self.show_shell_failures(failures)
    }

    /// Adds `failures` to the shell notice, which has its own bar (and close) apart from `info`
    /// and so replaces and is replaced by nothing; it grows until the user closes it.
    pub(crate) fn show_shell_failures(&mut self, failures: Vec<crate::shell_open::Failure>) -> bool {
        let any = !failures.is_empty();
        self.shell_notice.failures.extend(failures);
        any
    }

    /// Opens a session's or tab's working folder in Explorer, or says why not.
    pub(crate) fn open_working_folder(&mut self, now: Instant, folder: &std::path::Path) {
        if self.source.is_demo() {
            self.toast("Demo: Explorer was not started".into(), now);
        } else if folder.as_os_str().is_empty() || !folder.is_dir() {
            self.warn("Working folder not found", folder.display().to_string());
        } else if let Err(e) = crate::run::open_folder(folder) {
            self.error("Could not open the folder", e.to_string());
        }
    }
}

/// The session an opening held by [`Pending::FolderGone`] is of.
fn pending_session(then: &Pending) -> Option<&str> {
    match then {
        Pending::Open { id, .. }
        | Pending::OpenFallback { id, .. }
        | Pending::Copy { id, .. }
        | Pending::Branch { id, .. } => Some(id),
        Pending::AccountCopy(copy) => Some(&copy.approval.session),
        Pending::OpenJson { approval } => Some(&approval.session),
        _ => None,
    }
}

/// A Desktop entry, greyed out with "not installed" when the desktop app is not.
fn desktop_item(item: Item<u32>, missing: bool) -> Item<u32> {
    if missing { item.enabled(false).text_hint("not installed") } else { item }
}

/// What a resume says once started. The desktop app gives no answer once it has its link (Claude
/// Code's hand-over or Switch's own start of it), so the status says it was asked, not that it
/// opened the session; the session stays reserved for a moment either way.
fn resume_status(app: App, title: &str, account: &str) -> String {
    match app {
        App::Cli => format!("Opened “{title}” in a terminal as {account}"),
        App::Desktop => format!("Asked the desktop app to open “{title}” as {account}"),
    }
}

/// The text of the confirmation before a session is opened: the carry warning, the desktop
/// warning, or both in one; `None` when neither applies.
pub fn open_warning(carry: Option<&str>, desktop_lists_it: bool) -> Option<String> {
    match (carry, desktop_lists_it) {
        (Some(c), true) => Some(format!("{c}\n\n{DESKTOP_WARNING}")),
        (Some(c), false) => Some(c.to_string()),
        (None, true) => Some(DESKTOP_WARNING.to_string()),
        (None, false) => None,
    }
}

fn archive_row_item(archived: bool, flags: crate::list::model::Flags) -> Item<u32> {
    if archived {
        return Item::new(UNARCHIVE_ROW, "Unarchive session");
    }
    let hint = match (flags.pinned, flags.running) {
        (false, false) => "",
        (true, false) => "Pinned",
        (false, true) => "Running",
        (true, true) => "Pinned and running",
    };
    Item::new(ARCHIVE_ROW, "Archive session…")
        .enabled(claude_switch_core::archive::eligible(flags.pinned, flags.running, archived))
        .text_hint(hint)
}

#[cfg(test)]
mod tests;

/// Failures of shell calls kept until the user closes them.
#[derive(Default)]
pub struct ShellNotice {
    pub(crate) failures: Vec<crate::shell_open::Failure>,
}

impl ShellNotice {
    /// Every failure in full, for Copy: the bar itself shows only a few.
    pub(crate) fn full_text(&self) -> String {
        self.failures.iter().map(|f| format!("{}: {}", f.title, f.detail)).collect::<Vec<_>>().join("\n")
    }

    /// At most [`SHOWN`] lines, each cut short, then "and N more": the bar cannot take the window.
    pub(crate) fn bar(&self) -> Option<mdshared_ui::infobar::InfoBar> {
        use mdshared_ui::infobar::{InfoBar, Severity};
        let clip = |s: &str| -> String {
            if s.chars().count() > LINE_MAX {
                format!("{}…", s.chars().take(LINE_MAX).collect::<String>())
            } else {
                s.to_owned()
            }
        };
        match self.failures.as_slice() {
            [] => None,
            [one] => Some(InfoBar::new(Severity::Error, one.title, clip(&one.detail)).closable(true).action(1, "Copy")),
            many => {
                let mut lines: Vec<String> =
                    many.iter().take(SHOWN).map(|f| clip(&format!("{}: {}", f.title, f.detail))).collect();
                if many.len() > SHOWN {
                    lines.push(format!("and {} more", many.len() - SHOWN));
                }
                Some(
                    InfoBar::new(Severity::Error, "Could not open several things", lines.join("\n"))
                        .closable(true)
                        .action(1, "Copy"),
                )
            }
        }
    }
}

const SHOWN: usize = 3;
const LINE_MAX: usize = 200;
