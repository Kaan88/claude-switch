//! The window's whole state in one struct, and the work that changes it without drawing: the
//! scans on worker threads, the filtered and grouped list, the selection and its preview.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use claude_switch_core::{AccountStatus, Config, Running, Session};
use mdshared_app::job::Job;
use mdshared_ui::anim::Stack;
use mdshared_ui::appearance::Appearance;
use mdshared_ui::chrome::WinButton;
use mdshared_ui::commands::Keymap;
use mdshared_ui::dropdown::Dropdown;
use mdshared_ui::gfx::{Rect, Rgb};
use mdshared_ui::host::Proxy;
use mdshared_ui::infobar::{InfoBar, Severity};
use mdshared_ui::menu::Menu;
use mdshared_ui::palette::Palette;
use mdshared_ui::sections::{Entry, Sections};
use mdshared_ui::splitter::{Hold, Splitter};
use mdshared_ui::termview::{CellFont, Metrics, Scheme};
use mdshared_ui::textfield::TextField;
use mdshared_ui::tokens::Tokens;
use mdshared_ui::tooltip::Tooltip;

use crate::dialogs::Dialog;
use crate::list::model::Filter;
use crate::source::{Scan, Source};
use crate::tabs::Tabs;
use crate::winfile::WindowFile;

/// Coalesces updates and retries starting from a fresh snapshot after contention.
fn paste_writer(
    file: PathBuf,
    records: Arc<Mutex<claude_switch_core::pastes::Records>>,
) -> std::sync::mpsc::SyncSender<()> {
    let back_off = |saved: bool| {
        if !saved {
            std::thread::sleep(Duration::from_millis(250));
        }
    };
    paste_writer_with(file, records, back_off).0
}

/// [`paste_writer`] with its thread, telling `after` whether each save went through; after a
/// failed one, `after` is the back-off (a test steps it instead of sleeping).
fn paste_writer_with(
    file: PathBuf,
    records: Arc<Mutex<claude_switch_core::pastes::Records>>,
    mut after: impl FnMut(bool) + Send + 'static,
) -> (std::sync::mpsc::SyncSender<()>, std::thread::JoinHandle<()>) {
    use std::sync::mpsc;
    let (writer, requests) = mpsc::sync_channel(1);
    let thread = std::thread::spawn(move || {
        while requests.recv().is_ok() {
            loop {
                let snapshot = records.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
                let saved = snapshot.save(&file).is_ok();
                // Back off even during a burst of new records. The next snapshot includes them.
                after(saved);
                if saved {
                    break;
                }
                match requests.try_recv() {
                    Ok(()) | Err(mpsc::TryRecvError::Empty) => {}
                    Err(mpsc::TryRecvError::Disconnected) => {
                        let latest = records.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
                        let _ = latest.save(&file);
                        return;
                    }
                }
            }
        }
    });
    (writer, thread)
}

/// A worker woke the loop: the jobs are looked at (`Woke`), or a terminal's program wrote or
/// ended (`Term`).
pub enum Msg {
    Woke,
    Term,
    /// A stream tab's process wrote something worth reading (`stream_tab`), coalesced to one
    /// pending wake until it is read.
    Stream,
    /// A native OpenCode chat worker posted updates (`opencode_chat_tab`).
    OpenCode,
    SessionView,
    ChatClipboard,
    AttachPictures(u64, Vec<std::path::PathBuf>, bool),
    /// The folder chosen in the New session dialog's folder picker.
    FolderPicked(std::path::PathBuf),
    /// The extra writable folder chosen in Settings › Native agent › Auto mode.
    AutoWritableFolderPicked(std::path::PathBuf),
    /// The folder chosen to continue a session in: its id and the folder.
    SessionFolderPicked(String, std::path::PathBuf, Option<crate::dialogs::Pending>),
    /// The running check settled off the window's thread: try this opening again.
    OpenSettled(crate::actions::OpenIntent),
    ArchiveReportSaved(crate::archive_report::ReportResult),
    ThemeFile(Result<Option<Box<claude_switch_core::config::theme::NamedTheme>>, String>),
    Tray(crate::tray::Event),
    /// macOS: Quit (Command+Q, the Dock's Quit, logging out), Settings or About in the menu bar.
    MenuBar(mdshared_ui::menu_bar::AppCommand),
    /// Another process of this user asked to open a handover tab (`handover_pipe`).
    /// The ticket says whether the pipe thread gave up on it first (then it is not acted on).
    Handover(
        Box<crate::compact_cli::Loaded>,
        std::sync::mpsc::Sender<Result<crate::handover_pipe::Outcome, String>>,
        crate::handover_pipe::Ticket,
    ),
    /// Another process asked whether a session's tab should compact in place before running the
    /// summary writer (`compact_cli::CompactProbe`).
    HandoverCompact(
        Box<crate::compact_cli::CompactProbe>,
        std::sync::mpsc::Sender<Result<crate::handover_pipe::Outcome, String>>,
        crate::handover_pipe::Ticket,
    ),
    /// A handover from another process failed (a background `/switch-compact`'s reason, or a
    /// request the pipe thread could not load), or opened with a note. Shown as a notice only.
    HandoverNotice(crate::compact_cli::Notice),
    /// A branch's transcript copy was written (or not) off the window's thread.
    BranchWritten(Box<crate::actions::BranchJob>, Result<(), String>),
    /// Housekeeping scan finished off the window's thread (`housekeeping`).
    Housekeeping(Box<crate::housekeeping::Update>),
    HousekeepingCopied {
        generation: u64,
        result: Result<(), &'static str>,
    },
}

/// The height of a folder heading and of a session row in the list.
pub const HEAD_H: f32 = 30.0;
pub const ROW_H: f32 = 62.0;
/// How often the running sessions are read while the window is shown.
pub const POLL: Duration = Duration::from_secs(5);

/// Which part has the keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    List,
    Search,
    Account,
}

/// Something the pointer can be on, recorded while drawing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Title,
    Caption(WinButton),
    Account,
    UsageLines,
    UsagePopup,
    UsageRefresh,
    UsageOpenAs,
    Search,
    SearchClear,
    SearchConversation,
    NewSession,
    Refresh,
    MenuButton,
    /// An entry of the list (heading or row), by its index in [`AppState::sections`].
    Entry(usize),
    Pin(usize),
    ListMode(claude_switch_core::grouping::Mode),
    ListGrouping,
    OpenCodeSessions,
    ThreadToggle(usize),
    Related(usize),
    ListFilter(Filter),
    ArchiveMenu,
    ArchivePick(usize),
    ArchiveSelected,
    ArchiveHandover(usize),
    UndoHide,
    /// Undo on the note of an account copy, by its tab.
    UndoCopy(u64),
    /// The empty list's offer to look for the search inside conversations.
    SearchInConversations,
    /// A field chip under the filter chips; `None` is All.
    SearchField(Option<crate::list::search::Field>),
    ListBlank,
    Splitter,
    OpenDefault,
    FolderOpen,
    OpenAs,
    OpenCopy,
    HandoverSession,
    Handovers,
    Info(u32),
    InfoClose,
    /// The close of the shell failures' own bar.
    ShellClose,
    DuplicateLoginClose,
    /// Copy all the shell failures (the bar shows only a few).
    ShellCopy,
    /// A button of a background handover in the Sessions strip or the details pane, by its id.
    HandoverJob(u64, crate::handover_jobs::Act),
    /// A control of the open dialog, by the dialog's own number.
    Dialog(u32),
    /// A tab of the strip, by its id ([`crate::tabs::SESSIONS`] for the list), and its close button.
    Tab(u64),
    /// A job in the Workers tab's list, by its place, and the selected job's Cancel, Copy output
    /// and the texts for going on after it: in its session, in a fresh one, a full review and a
    /// check of the fixes.
    Worker(usize),
    WorkerCancel,
    WorkerCopy,
    WorkerContinue,
    WorkerFresh,
    WorkerReview,
    WorkerCheck,
    TabClose(u64),
    /// The terminal of the tab shown.
    Terminal,
    /// A control of the find bar over the terminal shown.
    Find(crate::termfind::FindControl),
    /// A divider between panes of the tab shown, by its number.
    PaneDivider(usize),
    SessionToggle,
    FlipOpenCode(u64),
    ChatMode(bool),
    Chat(crate::view::chat::Control),
    RestoreTabs,
    RestoreOpenCode {
        chat: bool,
    },
    DismissTabs,
    /// Accept or dismiss the cold-cache handover offer bar shown in an idle tab.
    IdleHandoverAccept,
    IdleHandoverDismiss,
    /// The Settings dialog's Peek button, for its tooltip (Settings hits it itself).
    SettingsPeek,
    /// A link in one of the user's own messages in Chat, for its tooltip (the address, hashed):
    /// never in the hit list, the conversation finds it (`sent_link_tip`).
    SentLink(u64),
    /// A row of the open popup menu, by its item id, for its tooltip (`menu_tips`): never in the
    /// hit list, the menu finds it (`menu_item_over`).
    MenuItem(u32),
}

impl Target {
    /// Whether the control belongs to what the tab in front shows, and not to the window: its top
    /// bar, tab strip, notes and dialogs.
    pub(crate) fn in_tab_content(self) -> bool {
        !matches!(
            self,
            Self::Title
                | Self::Caption(_)
                | Self::Account
                | Self::UsageLines
                | Self::UsagePopup
                | Self::UsageRefresh
                | Self::UsageOpenAs
                | Self::NewSession
                | Self::Refresh
                | Self::MenuButton
                | Self::Info(_)
                | Self::InfoClose
                | Self::ShellClose
                | Self::ShellCopy
                | Self::DuplicateLoginClose
                | Self::Dialog(_)
                | Self::Tab(_)
                | Self::TabClose(_)
                | Self::RestoreTabs
                | Self::RestoreOpenCode { .. }
                | Self::DismissTabs
                | Self::SettingsPeek
                | Self::MenuItem(_)
        )
    }
}

/// Which popup menu is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MenuKind {
    Main,
    OpenAs,
    Row,
    Tab(u64),
    /// Per-tab automatic handover point override menu (`tabcontrols::tab_handover_point_menu`).
    TabHandoverPoint(u64),
    Chat(u64, crate::view::chat::MenuMode),
    /// Cut, Copy, Paste, Select all on a text field.
    Field(crate::fieldmouse::FieldId),
    /// Copy, Select all, and Copy message on the conversation of a tab.
    Conversation(u64),
    /// Copy and Save as… from the Review handover dialog's “More ▾”.
    HandoverMore,
    /// Endpoint chooser when reopening native history whose endpoint is ambiguous or unavailable (B17).
    NativeEndpoint,
}

/// A folder of the list as it is shown: the rows left after the filter.
#[derive(Clone, Debug)]
pub struct ViewGroup {
    pub name: String,
    /// The folder, lower case, as the key of its collapsed state.
    pub key: String,
    /// View indices. Values below sessions.len() are Claude rows. Higher
    /// indices address OpenCode history only. Use session_at or history_at.
    pub rows: Vec<usize>,
}

pub struct AppState {
    pub source: Source,
    pub config: Config,
    pub(crate) remote: crate::remote::Service,
    config_baseline: Config,
    pub config_damaged: bool,
    /// A save of the settings under way on the writer thread (`save_config`).
    pub(crate) config_job: Option<recovery::ConfigJob>,
    /// The settings file as `follow_native_settings` last read it.
    config_seen: Option<crate::auto_handover::Stamp>,
    pub desktop_job: Option<mdshared_app::job::Job<Result<String, String>>>,
    pub(crate) desktop_approval: Option<crate::actions::DesktopApproval>,
    pub desktop_folder_open: Option<(std::path::PathBuf, String, claude_switch_core::App, bool)>,
    /// Pending handover saved note awaiting completion of a Windows Desktop launch (B11).
    pub(crate) desktop_handover: Option<crate::actions::DesktopHandoverPending>,
    /// Queue of native sessions awaiting explicit endpoint selection (Blocker 1: competing restores wait in order).
    pub(crate) pending_native_endpoints: std::collections::VecDeque<crate::native_chat_tab::PendingNativeEndpoint>,
    /// Background workers resolving and loading existing native sessions off the window thread (L11).
    pub(crate) native_open_jobs: Vec<crate::native_chat_tab::NativeOpenJob>,
    /// A launch refused because the running check could not read everything, for "Check again".
    pub(crate) check_again: Option<crate::actions::OpenIntent>,
    /// Failures of shell calls (`shell_open`), shown until dismissed, apart from `info`.
    pub(crate) shell_notice: crate::actions::ShellNotice,
    /// Where shell calls report; the app's queue, an isolated one in tests.
    pub(crate) shell_queue: std::sync::Arc<crate::shell_open::Queue>,
    /// The opening being started, and whether the running check already settled for it.
    pub(crate) opening: Option<(crate::actions::OpenIntent, bool)>,
    /// An opening to try again once the running check settled, held while something is over
    /// the window (a dialog, a menu): it goes on once nothing is (review L3).
    pub(crate) held_open: std::collections::VecDeque<crate::actions::OpenIntent>,
    /// The session whose opening is being tried again after the running check settled.
    pub(crate) settled_for: Option<String>,
    /// The folder the user chose for the next opening of this session whose folder is gone:
    /// `None` for the home folder (`actions::folder_gone`).
    pub(crate) gone_folder_choice: Option<(String, Option<std::path::PathBuf>)>,

    pub tokens: Tokens,
    pub high_contrast: bool,
    pub appearance: Appearance,
    pub term_colours: (Scheme, Rgb),
    /// `--theme light|dark`: the system's choice is not followed.
    pub forced_dark: Option<bool>,
    pub sessions: Vec<Session>,
    pub by_id: HashMap<String, usize>,
    pub running: Vec<Running>,
    pub statuses: HashMap<String, AccountStatus>,
    /// Remembered non-secret `accountUuid` → email/account mapping loaded on background scans.
    pub known_logins: claude_switch_core::accounts::KnownLogins,
    /// Signature of the duplicate-login warning bar the user closed, so it stays closed until
    /// the set of duplicate accounts changes.
    pub duplicate_login_dismissed: Option<String>,
    /// Verified `.claude.json` stamp per account from the last background scan, so live identity
    /// checks only re-read `.claude.json` when its stamp changed.
    pub(crate) launch_profiles: crate::launch_profiles::Profiles,
    pub usage: crate::usage::Usage,
    pub usage_warnings: crate::usage_warnings::Warnings,
    pub notifications: crate::attention::Notifications,
    /// The core's groups of all sessions, newest first.
    pub all_groups: Vec<claude_switch_core::sessions::Group>,
    pub groups: Vec<ViewGroup>,
    pub grouping: crate::list::grouping::Grouping,
    pub details_scroll: crate::details::Scroll,
    pub row_locations: HashMap<usize, (usize, usize)>,
    pub filter: Filter,
    pub recent_local_day: Option<(i64, i32)>,
    pub marks: claude_switch_core::marks::Marks,
    pub marks_read_only: bool,
    /// What the New session list knows about the sessions' folders.
    pub folders: crate::recent_folders::Disk,
    pub marks_flush_at: Option<Instant>,
    /// When the idle Claude tabs are looked at next (`tab_memory`).
    pub memory_look: Option<Instant>,
    /// Saves left to retry for marks no one will set again (a handover's links); see `save_marks`.
    pub marks_retries: u8,
    /// `marks.json` may still hold a key that is masked in `marks`: its save is tried again until
    /// it succeeds, however often it failed.
    pub(crate) marks_hold_key: bool,
    /// A save of the marks under way on the writer thread (`save_marks_soon`).
    pub(crate) marks_job: Option<crate::session_marks::MarksJob>,
    pub undo_hide: Option<crate::session_marks::UndoHide>,
    pub(crate) copy_undos: Vec<crate::copy_undo::CopyUndo>,
    pub(crate) copy_removals: Vec<crate::copy_undo::CopyRemoval>,
    pub archive_picks: HashSet<String>,
    pub archive_count: usize,
    /// Where deleted sessions go: the Recycle Bin (in tests, a folder of the test's own).
    pub recycle: std::sync::Arc<dyn claude_switch_core::delete::Bin>,
    /// Copies whose original is deleted once the copy's transcript is written (`delete`).
    pub copy_deletes: Vec<crate::delete::AfterCopy>,
    /// Recycle Bin deletes currently running off the window thread (`delete`).
    pub delete_jobs: Vec<crate::delete::PendingDelete>,
    /// Background scan and delete workers for "Clean up duplicates…" (`duplicates`).
    pub duplicates: crate::duplicates::State,
    /// Periodic background cleanup of handed-over sessions once their successor is done.
    pub handed_over_cleanup: crate::handed_over_cleanup::State,
    pub naming_job: Option<Job<crate::session_panel::NameResults>>,
    pub meaning: crate::meaning::Meaning,
    pub sections: Sections,
    pub collapsed: HashSet<String>,
    pub selected: Option<String>,
    pub search: TextField,
    /// The picked field chip, for the words of the list's search typed without a prefix.
    pub search_scope: Option<crate::list::search::Field>,
    pub conversation_search: crate::conversation_search::Search,
    pub session_size: crate::session_size::Size,
    pub search_hit: Option<mdshared_ui::textfield::FieldHit>,
    /// Mouse selection in whichever single-line field the pointer pressed.
    pub field_mouse: crate::fieldmouse::FieldMouse,
    pub focus: Focus,
    /// The keyboard moved the focus last: the focus ring shows.
    pub key_used: bool,
    /// What a typed key put off until after its frame (`typing`).
    pub typing: crate::typing::Typing,
    pub accounts_dd: Dropdown<String>,
    pub splitter: Splitter,
    /// The selected session's conversation in the details, read-only.
    pub details_reader: Option<crate::view::reader::Reader>,
    /// Which parts of the messages Switch sent from the message box were long pastes
    /// (`claude_switch_core::pastes`), shared with every conversation view; `sent-pastes.json`.
    pub sent_pastes: std::sync::Arc<std::sync::Mutex<claude_switch_core::pastes::Records>>,
    sent_pastes_writer: Option<std::sync::mpsc::SyncSender<()>>,
    /// When the shown details conversation and the Workers tab are read again.
    pub feed_poll: Option<Instant>,
    /// The tab the last frame showed, for the chats' "Unread since" line (`note_shown_tab`).
    pub(crate) unread_tab: Option<u64>,
    /// The workers bridge's jobs (the Workers tab).
    pub workers: crate::workers_tab::WorkersTab,
    /// Direct per-job reader (`bridge::Watch`) for verified worker launches of active Claude goals.
    pub(crate) goal_jobs: crate::view::chat::goal::GoalJobWatch,
    /// A test call to OpenCode or claude-workers before Switch relies on it (`helpers_offer`).
    pub helper_probes: Vec<crate::helpers_offer::Probe>,
    /// Settings › Workers' tests, by worker.
    pub worker_tests: crate::workers_page::Tests,
    /// Tests set what is installed (`helpers_found`).
    pub helper_found: Option<(bool, bool)>,
    pub last_account: Option<(String, String)>,
    pub scan_job: Option<Job<Scan>>,
    pub running_job: Option<Job<crate::source::ActivityScan>>,
    pub running_ids: HashSet<String>,
    /// Native session ids whose `.lock` sidecar is currently held by a writer, with the owner hint.
    pub native_locked: HashMap<String, String>,
    /// When each running record was last read (Unix ms), by process: the scan that read it.
    /// A tab's session is known named as of its own record's read, not of a later scan of
    /// another process (`identify_tabs`, `Pane::note_named`).
    pub running_seen: HashMap<u32, i64>,
    /// When the running scan in flight (`running_job`) and the full scan (`scan_job`) started.
    running_scan_ms: Option<i64>,
    full_scan_ms: Option<i64>,
    /// Lowercase session ids seen at more than one distinct physical path across accounts.
    pub ambiguous_ids: HashSet<String>,
    /// Each session's last verified account from the launch history, by lowercase id, with the
    /// history file's stamp and the accounts known when it was read (`list::row_account`).
    pub last_accounts: crate::list::LastAccounts,
    pub scanned: bool,
    /// True only when the most recent full scan completed without unreadable folders.
    pub scan_complete: bool,
    pub last_scan: Option<Instant>,
    pub next_poll: Option<Instant>,
    /// When the goals are looked at next (`view::chat::goal`): once a second, not on every tick.
    pub goal_next: Option<Instant>,
    pub toasts: Stack<String>,
    pub info: Option<InfoBar>,
    /// The `info` that says why the window did not close: it is seen over an open dialog.
    pub(crate) info_over_dialog: crate::topbar::InfoOverDialog,
    pub dialog: Option<Dialog>,
    /// Generation counter for housekeeping scans so stale results are dropped.
    pub housekeeping_gen: u64,
    /// Rows of Housekeeping on their way to the Recycle Bin.
    pub housekeeping_work: Option<crate::housekeeping::Work>,
    pub(crate) housekeeping_clipboard: Option<std::sync::mpsc::Sender<crate::housekeeping::ClipboardJob>>,
    pub settings_category: Option<&'static str>,
    /// What Settings › Claude Code › Advanced read, and its search and account.
    pub cc_page: crate::dialogs::CcPage,
    /// What Settings › Claude Code › Status read.
    pub cc_status: crate::dialogs::CcRead,
    /// Settings › Claude Code › MCP servers, as last read.
    pub mcp_servers: crate::dialogs::McpRead,
    /// Settings › Native agent: typed keys not saved yet, saved-key flags, the running read or test.
    pub native_page: crate::dialogs::NativeRead,
    /// The open native agent tabs' meters and handovers (`native_chat_tab`).
    pub(crate) native_lives: crate::native_chat_tab::Lives,
    /// Per-endpoint background model refresh timestamps and in-flight jobs.
    pub(crate) native_model_refresh: crate::native_chat_tab::model_refresh::State,
    /// Cached search provider key `(provider_name, key_env, key)` so editing URLs or unrelated
    /// settings does not repeatedly read the OS credential store on the UI thread.
    pub(crate) search_key_cache: Option<(String, Option<String>, Option<String>)>,
    /// Pane UI state (composer undo history, scroll, find, panel choice) kept across closing and
    /// reopening a native session in the same Switch run.
    pub(crate) native_ui_memory: HashMap<String, crate::view::opencode::PaneUiState>,
    #[cfg(test)]
    pub(crate) test_gather_delay: Option<std::time::Duration>,
    pub(crate) native_forks: crate::native_chat_tab::fork::Jobs,
    pub(crate) native_worktrees: crate::native_chat_tab::worktree::Jobs,
    pub confirm_scroll: f32,
    pub compact: crate::compact_dialog::Cache,
    pub opencode: crate::opencode_status::OpenCodeState,
    /// Last laid-out content area of an active OpenCode chat tab.
    pub opencode_chat_area: Rect,
    /// True once the user confirmed the server-restart warning before `opencode --session`.
    pub opencode_terminal_warned: bool,
    /// Optional pane constructor for tests or custom embeddings (`opencode_chat_tab`).
    pub(crate) opencode_pane_factory: Option<crate::opencode_chat_tab::PaneFactory>,
    pub menu: Option<(MenuKind, Menu<u32>)>,
    /// Tooltips for rows of the popup menu of this kind, by item id (disabled rows included).
    pub menu_tips: Option<(MenuKind, Vec<(u32, String)>)>,
    pub context_folder: Option<String>,
    pub palette: Option<Palette>,
    pub oc_history: crate::list::opencode::History,
    pub palette_sessions: HashMap<u32, String>,
    pub keymap: Keymap,
    pub tip: Tooltip<Target>,
    pub hits: Vec<(Rect, Target)>,
    pub(crate) animation: crate::app_draw::AnimationDamage,
    pub hover: Option<Target>,
    pub mouse_presses: Vec<(mdshared_ui::host::Button, crate::app::PressOwner)>,
    pub pressed: Option<Target>,
    pub(crate) list_press: Option<crate::list::RowPress>,
    /// A Chat press belongs to this tab and, on a card, to the painted revision and page.
    pub chat_press_subject: Option<(u64, Option<(u64, usize)>)>,
    pub mouse: (f32, f32),
    /// Where the keyboard opened the row menu (`context_key`): its follow-up menus hang there,
    /// not at the pointer.
    pub row_anchor: Option<Rect>,
    pub blink: Option<Duration>,
    /// The caret of the find bar over the conversation is lit in this frame.
    pub chat_find_caret: bool,
    pub win_file: WindowFile,
    pub proxy: Option<Arc<Mutex<Proxy<Msg>>>>,
    pub list_area: Rect,
    pub main_top: f32,
    /// The session list's scrollbar as last drawn (track, thumb), and its mouse (`list_bar`).
    pub list_scroll_track: Option<(Rect, Rect)>,
    pub list_bar: mdshared_ui::scroll::BarPointer,
    /// The terminal tabs, and what the last frame laid out for them.
    pub tabs: Tabs,
    pub restore: crate::resume_tabs::Restore,
    /// Claude Code's update at the start (`cc_update`).
    pub cc_update: crate::cc_update::CcUpdate,
    pub switch_update: crate::switch_update::SwitchUpdate,
    /// Transcript copies that have yet to return and open their new tabs.
    pub(crate) branch_jobs: usize,
    /// Codex tabs being opened off the window's thread (`codex_open`), and the sequence of the
    /// newest opening started so an older, slower one never steals focus from a newer one.
    pub(crate) codex_openings: Vec<crate::codex_open::Opening>,
    pub(crate) codex_opening_seq: u64,
    /// Stream tabs' window state (`stream_tab`, docs/JSON-MODE.md).
    pub streams: crate::stream_tab::Streams,
    /// Keeps the saved tabs and window.ini current while the window runs (crash safety).
    pub autosave: crate::resume_tabs::Autosave,
    pub session_view: crate::view::Window,
    pub cell_font: CellFont,
    pub metrics: Option<Metrics>,
    pub term_area: Rect,
    /// The whole terminal of the tab shown, all its panes and their padding.
    pub term_region: Rect,
    /// The grid that fits the terminal area, for a tab opened next.
    pub grid: (u16, u16),
    pub window_focused: bool,
    /// The window is to close (asked and confirmed).
    pub quit: bool,
    /// `--shell` and `--type`: a program to open in a tab at start, and text for it at times.
    pub debug_shell: Option<String>,
    /// `--demo-stream`: fake-claude's arguments for the demo tab's JSON-mode process.
    pub debug_stream: Option<String>,
    pub debug_type: Vec<(Instant, Vec<u8>)>,
    pub debug_tab: Option<u64>,
    pub debug_list: bool,
}

impl AppState {
    pub fn new(source: Source, forced_dark: Option<bool>, win_file: WindowFile) -> AppState {
        let (config, config_damaged) = source.load_config();
        // Changes made in one account since the app last ran (a /model there) reach the others.
        let synced_stamp = if source.settings_sync(&config).is_ok() {
            source.roots().and_then(|roots| claude_switch_core::launch::settings_sync_stamp(roots, &config))
        } else {
            None
        };
        if !source.is_demo() {
            // Once per run, off the window's thread: Desktop is greyed out when it is not installed.
            std::thread::spawn(claude_switch_core::launch::detect_desktop);
        }
        let usage = crate::usage::Usage::new(&source);
        let usage_warnings = crate::usage_warnings::Warnings::new(&source);
        let marks = match &source {
            Source::Real(roots) => claude_switch_core::marks::Marks::load(roots),
            Source::Demo => Ok(Default::default()),
        };
        let marks_error = marks.as_ref().err().map(ToString::to_string);
        let high_contrast = mdshared_ui::platform::system_high_contrast();
        let (tokens, appearance, term_colours) = appearance(&config, forced_dark, high_contrast);
        let mut splitter = Splitter::new(Hold::A(440.0)).min(300.0, 340.0);
        if !win_file.split.is_empty() {
            splitter.apply_setting(&win_file.split);
        }
        // Which parts of the messages sent from the message box were long pastes
        // (`claude_switch_core::pastes`): read once at start, kept for the run.
        let (sent_pastes, sent_pastes_file) = match &source {
            Source::Real(roots) => {
                let file = claude_switch_core::pastes::Records::path(roots);
                (claude_switch_core::pastes::Records::load(&file), Some(file))
            }
            Source::Demo => (Default::default(), None),
        };
        let sent_pastes = Arc::new(Mutex::new(sent_pastes));
        let sent_pastes_writer = sent_pastes_file.map(|file| paste_writer(file, Arc::clone(&sent_pastes)));
        let mut s = AppState {
            source,
            config_baseline: config.clone(),
            config,
            config_damaged,
            config_job: None,
            config_seen: None,
            desktop_job: None,
            desktop_approval: None,
            desktop_folder_open: None,
            desktop_handover: None,
            pending_native_endpoints: Default::default(),
            native_open_jobs: Vec::new(),
            check_again: None,
            shell_notice: Default::default(),
            // Under test every AppState has a queue of its own: one test's shell failure is
            // never shown by another test's window.
            #[cfg(test)]
            shell_queue: std::sync::Arc::new(crate::shell_open::Queue::default()),
            #[cfg(not(test))]
            shell_queue: crate::shell_open::global().clone(),
            gone_folder_choice: None,
            opening: None,
            held_open: Default::default(),
            settled_for: None,
            tokens,
            high_contrast,
            appearance,
            term_colours,
            forced_dark,
            sessions: Vec::new(),
            by_id: HashMap::new(),
            running: Vec::new(),
            statuses: HashMap::new(),
            known_logins: Default::default(),
            duplicate_login_dismissed: None,
            launch_profiles: crate::launch_profiles::Profiles::with_synced_stamp(synced_stamp),
            usage,
            usage_warnings,
            notifications: Default::default(),
            all_groups: Vec::new(),
            groups: Vec::new(),
            grouping: Default::default(),
            details_scroll: Default::default(),
            row_locations: HashMap::new(),
            filter: Filter::All,
            recent_local_day: None,
            marks: marks.unwrap_or_default(),
            marks_read_only: marks_error.is_some(),
            folders: Default::default(),
            marks_flush_at: None,
            memory_look: None,
            marks_retries: 0,
            marks_hold_key: false,
            marks_job: None,
            undo_hide: None,
            copy_undos: Vec::new(),
            copy_removals: Vec::new(),
            search_scope: None,
            archive_picks: HashSet::new(),
            archive_count: 0,
            recycle: crate::delete::default_bin(),
            copy_deletes: Vec::new(),
            delete_jobs: Vec::new(),
            duplicates: Default::default(),
            handed_over_cleanup: Default::default(),
            naming_job: None,
            meaning: Default::default(),
            sections: Sections::new(400.0, ROW_H),
            collapsed: win_file.collapsed.iter().cloned().collect(),
            selected: None,
            search: crate::fieldmouse::undoable(),
            conversation_search: Default::default(),
            session_size: Default::default(),
            search_hit: None,
            field_mouse: Default::default(),
            focus: Focus::List,
            key_used: false,
            typing: Default::default(),
            accounts_dd: Dropdown::new(Vec::<(String, String)>::new(), 0),
            splitter,
            details_reader: None,
            sent_pastes,
            sent_pastes_writer,
            feed_poll: None,
            unread_tab: None,
            workers: Default::default(),
            goal_jobs: Default::default(),
            helper_probes: Vec::new(),
            worker_tests: Default::default(),
            helper_found: None,
            last_account: None,
            scan_job: None,
            running_job: None,
            running_ids: HashSet::new(),
            native_locked: HashMap::new(),
            running_seen: HashMap::new(),
            running_scan_ms: None,
            full_scan_ms: None,
            ambiguous_ids: HashSet::new(),
            last_accounts: Default::default(),
            scanned: false,
            scan_complete: false,
            last_scan: None,
            next_poll: None,
            goal_next: None,
            toasts: Stack::new(),
            info: None,
            info_over_dialog: Default::default(),
            dialog: None,
            housekeeping_gen: 0,
            housekeeping_work: None,
            housekeeping_clipboard: None,
            settings_category: None,
            cc_page: Default::default(),
            cc_status: Default::default(),
            mcp_servers: Default::default(),
            native_page: Default::default(),
            native_lives: Default::default(),
            remote: Default::default(),
            native_model_refresh: Default::default(),
            search_key_cache: None,
            native_ui_memory: Default::default(),
            #[cfg(test)]
            test_gather_delay: None,
            native_forks: Default::default(),
            native_worktrees: Default::default(),
            confirm_scroll: 0.0,
            compact: Default::default(),
            opencode: Default::default(),
            opencode_chat_area: Rect::default(),
            opencode_terminal_warned: false,
            opencode_pane_factory: None,
            menu: None,
            menu_tips: None,
            context_folder: None,
            palette: None,
            oc_history: Default::default(),
            palette_sessions: HashMap::new(),
            keymap: Keymap::new(crate::actions::COMMANDS),
            tip: Tooltip::new(),
            hits: Vec::new(),
            animation: Default::default(),
            hover: None,
            mouse_presses: Vec::new(),
            pressed: None,
            list_press: None,
            chat_press_subject: None,
            mouse: (-1.0, -1.0),
            row_anchor: None,
            blink: mdshared_ui::platform::caret_blink_time(),
            chat_find_caret: false,
            session_view: crate::view::Window::new(&win_file),
            win_file,
            proxy: None,
            list_area: Rect::default(),
            main_top: 0.0,
            list_scroll_track: None,
            list_bar: Default::default(),
            tabs: Tabs::default(),
            restore: Default::default(),
            cc_update: Default::default(),
            switch_update: Default::default(),
            branch_jobs: 0,
            codex_openings: Vec::new(),
            codex_opening_seq: 0,
            streams: Default::default(),
            autosave: Default::default(),
            cell_font: CellFont::new(),
            metrics: None,
            term_area: Rect::default(),
            term_region: Rect::default(),
            grid: crate::term::FIRST_SIZE,
            window_focused: true,
            quit: false,
            debug_shell: None,
            debug_stream: None,
            debug_type: Vec::new(),
            debug_tab: None,
            debug_list: false,
        };
        if let Some(error) = marks_error {
            s.error("Session marks are read-only", error);
        }
        s.rebuild_accounts();
        s.load_meaning();
        s.cc_follow_own();
        s
    }

    pub fn pal(&self) -> &mdshared_ui::theme::Palette {
        &self.tokens.palette
    }

    /// The account new launches use.
    pub fn current(&self) -> &claude_switch_core::Account {
        claude_switch_core::account(&self.config, &self.config.current).unwrap_or(&self.config.accounts[0])
    }

    pub fn account_name(&self, slug: &str) -> String {
        claude_switch_core::account(&self.config, slug).map_or_else(|_| slug.to_string(), |a| a.name.clone())
    }

    /// Why a session cannot be opened: it runs elsewhere, said with the account's name.
    pub fn already_open_text(&self, r: &claude_switch_core::Running) -> String {
        let app = match r.app {
            claude_switch_core::App::Cli => "a terminal",
            claude_switch_core::App::Desktop => "the desktop app",
        };
        format!("This session is already open in {app} as {}. Close it there first.", self.account_name(&r.account))
    }

    pub fn account_color(&self, slug: &str) -> [u8; 3] {
        claude_switch_core::account(&self.config, slug).map_or(self.pal().muted, |a| a.color)
    }

    /// Groups of two or more accounts currently signed in to the same CLI `accountUuid`.
    pub fn duplicate_logins(&self) -> Vec<claude_switch_core::accounts::DuplicateLogin> {
        claude_switch_core::accounts::duplicate_logins_from_statuses(&self.config.accounts, &self.statuses)
    }

    /// Stable key of the current duplicate-login set, so closing the warning bar hides it
    /// until the set of affected accounts or login UUIDs changes.
    pub fn duplicate_login_signature(dups: &[claude_switch_core::accounts::DuplicateLogin]) -> String {
        dups.iter()
            .map(|g| {
                let slugs: Vec<&str> = g.accounts.iter().map(|a| a.slug.as_str()).collect();
                format!("{}:{}", g.uuid, slugs.join(","))
            })
            .collect::<Vec<_>>()
            .join(";")
    }

    /// Account slug the main window's duplicate-login bar offers to sign in again: the
    /// currently selected account if it is in a duplicate group, else the first duplicate.
    pub fn duplicate_login_sign_in_slug(&self) -> Option<String> {
        let dups = self.duplicate_logins();
        if dups.iter().any(|g| g.accounts.iter().any(|a| a.slug == self.config.current)) {
            return Some(self.config.current.clone());
        }
        dups.first().and_then(|g| g.accounts.first()).map(|a| a.slug.clone())
    }

    /// The dropdown's options again, from the accounts and their login states.
    pub fn rebuild_accounts(&mut self) {
        let duplicates = self.duplicate_logins();
        let options: Vec<(String, String)> = self
            .config
            .accounts
            .iter()
            .map(|a| {
                let dup = duplicates.iter().find(|g| g.accounts.iter().any(|x| x.slug == a.slug));
                let signed = self.statuses.get(&a.slug).map(|s| s.cli_logged_in);
                let label = match (dup, signed) {
                    (Some(g), _) => format!("{} \u{2013} {}", a.name, g.dropdown_note(&a.slug)),
                    (None, Some(true)) => format!("{} \u{2013} signed in", a.name),
                    (None, Some(false)) => format!("{} \u{2013} not signed in", a.name),
                    (None, None) => a.name.clone(),
                };
                (a.slug.clone(), label)
            })
            .collect();
        let at = self.config.accounts.iter().position(|a| a.slug == self.config.current).unwrap_or(0);
        let dots = self.config.accounts.iter().map(|a| Some(a.color));
        self.accounts_dd = Dropdown::new(options, at).with_dots(dots);
    }

    pub fn wake_fn(&self) -> impl Fn() + Send + Sync + 'static {
        let proxy = self.proxy.clone();
        move || {
            if let Some(p) = &proxy
                && let Ok(p) = p.lock()
            {
                p.send(Msg::Woke);
            }
        }
    }

    /// Starts a full scan on a worker, unless one runs.
    pub fn refresh(&mut self, now: Instant) {
        if self.scan_job.is_some() {
            return;
        }
        let (source, config) = (self.source.clone(), self.config.clone());
        let cache = self.grouping.scan_cache.clone();
        self.scan_job = Job::start(self.wake_fn(), move |_, _| {
            source.scan(&config, &mut cache.lock().unwrap_or_else(|e| e.into_inner()))
        })
        .ok();
        if self.scan_job.is_some() {
            self.last_scan = Some(now);
            self.full_scan_ms = Some(claude_switch_core::usage::now_ms() as i64);
            self.load_opencode_history();
        }
    }

    /// Starts the cheap scan of running sessions, unless a scan runs.
    pub fn poll_running(&mut self) {
        if self.scan_job.is_some() || self.running_job.is_some() {
            return;
        }
        let (source, config) = (self.source.clone(), self.config.clone());
        let stamps = &self.grouping.transcript_stamps;
        let tails = &self.grouping.transcript_tails;
        let files = self
            .sessions
            .iter()
            .filter_map(|s| Some((s.id.clone(), (s.file.clone(), *stamps.get(&s.id)?, tails.get(&s.id).copied()))))
            .collect();
        let watch = self
            .running
            .iter()
            .map(|r| r.session_id.clone())
            .chain(self.tabs.list.iter().filter_map(|tab| tab.session.clone()))
            .chain(self.tabs.list.iter().filter_map(|tab| tab.native_session_id().map(str::to_owned)))
            .chain(self.selected.clone())
            .collect();
        let native_files: Vec<(String, std::path::PathBuf)> =
            self.sessions.iter().filter(|s| s.is_native()).map(|s| (s.id.clone(), s.file.clone())).collect();
        let processes = self.wants_processes();
        self.running_scan_ms = Some(claude_switch_core::usage::now_ms() as i64);
        self.running_job = Job::start(self.wake_fn(), move |_, _| {
            source.activity_with_native(&config, files, watch, native_files, processes)
        })
        .ok();
    }

    /// The running records of `pids` (all of them for `None`) were read at `at` (Unix ms).
    pub(crate) fn note_running_seen(&mut self, pids: Option<&[u32]>, at: i64) {
        match pids {
            None => self.running_seen = self.running.iter().map(|r| (r.pid, at)).collect(),
            Some(pids) => {
                let present: HashSet<u32> = self.running.iter().map(|r| r.pid).collect();
                self.running_seen.retain(|pid, _| present.contains(pid));
                self.running_seen.extend(pids.iter().filter(|pid| present.contains(pid)).map(|&pid| (pid, at)));
            }
        }
    }

    /// The running poll's scan, for `apply_activity`: when it started, or now.
    pub(crate) fn take_running_scan_ms(&mut self) -> i64 {
        self.running_scan_ms.take().unwrap_or_else(|| claude_switch_core::usage::now_ms() as i64)
    }

    /// Takes what finished jobs give. True when something changed.
    pub fn take_jobs(&mut self) -> bool {
        let mut changed = false;
        if let Some(job) = &self.scan_job
            && !job.running()
        {
            let scan = job.take().unwrap_or_default();
            self.scan_job = None;
            crate::keytrace::time("apply_scan", || self.apply_scan(scan));
            changed = true;
        }
        if let Some(job) = &self.running_job
            && !job.running()
        {
            let r = job.take();
            self.running_job = None;
            if let Some(r) = r {
                changed |= crate::keytrace::time("apply_activity", || self.apply_activity(r));
            }
        }
        if let Some(reader) = &mut self.details_reader {
            changed |= crate::keytrace::time("details_collect", || reader.collect());
        }
        if let Some(crate::dialogs::Dialog::Accounts { shares, reading, .. }) = &mut self.dialog
            && let Some(result) = reading.as_ref().and_then(Job::finished)
        {
            *reading = None;
            *shares = result.unwrap_or_default();
            changed = true;
        }
        changed |= self.collect_opencode_history();
        changed |= self.take_conversation_search();
        changed |= self.take_related();
        changed |= self.take_folder_check();
        changed |= self.take_handed_over_cleanup(Instant::now());
        let selected = self.selected_session().map(|s| s.file.clone());
        self.take_naming_job() | self.take_meaning_job() | self.session_size.take(selected.as_deref()) | changed
    }

    pub fn apply_scan(&mut self, scan: Scan) {
        let partial = scan.partial;
        let search_changed = self.conversation_search.on
            && (scan.sessions.len() != self.sessions.len()
                || scan.sessions.iter().any(|s| {
                    self.by_id.get(&s.id).is_none_or(|&i| {
                        let old = &self.sessions[i];
                        (s.bytes, s.transcript_ms, &s.file) != (old.bytes, old.transcript_ms, &old.file)
                    })
                }));
        self.sessions = scan.sessions;
        // A session continued in another folder works there now (`Marks::folder`).
        for s in &mut self.sessions {
            if let Some(folder) = self.marks.folder(&s.id) {
                s.cwd = folder.into();
            }
            // A session Switch opened in a JSON-mode tab is the user's, not a worker's.
            if s.worker && self.marks.opened_in_tab(&s.id) {
                s.worker = false;
            }
        }
        self.grouping.projects = scan.projects;
        self.grouping.transcript_stamps = scan.transcript_stamps;
        self.grouping.transcript_tails = scan.transcript_tails;
        self.cancel_related();
        self.grouping.related_index = scan.related;
        self.running = scan.running;
        self.native_locked = scan.native_locked;
        let at = self.full_scan_ms.take().unwrap_or_else(|| claude_switch_core::usage::now_ms() as i64);
        self.note_running_seen(None, at);
        self.ambiguous_ids = scan.ambiguous_ids;
        self.index_running();
        self.statuses = scan.statuses.into_iter().collect();
        self.known_logins = scan.known_logins;
        self.install_launch_profiles(scan.launch_profiles);
        self.by_id = self.sessions.iter().enumerate().map(|(i, s)| (s.id.clone(), i)).collect();
        self.follow_started_owners();
        self.all_groups = claude_switch_core::sessions::group_by_folder(&self.sessions);
        if !self.scanned && self.source.is_demo() {
            crate::demo::seed_marks(&mut self.marks, &self.sessions);
        }
        if let Some(hidden) = scan.hidden_duplicates {
            self.prune_marks(&hidden);
            self.apply_hidden_duplicates(hidden);
        }
        self.finish_launched_handovers();
        self.rebuild_threads();
        self.scanned = true;
        self.scan_complete = !partial;
        // A scan that could not read a folder proves no session gone: the offer keeps its rows.
        if !partial {
            self.prune_tab_offer();
            self.start_handed_over_cleanup();
        }
        self.rebuild_accounts();
        if search_changed {
            self.restart_conversation_search(Instant::now());
        }
        self.rebuild_view();
        self.check_folders();
        self.reload_new_session();
        let keep = self.selected.clone();
        self.last_account = None;
        if self.history_cursor().is_some() {
            return;
        }
        match keep {
            Some(id)
                if self.by_id.contains_key(&id)
                    && !search_changed
                    && (self.marks.archived_at(&id).is_none() || self.entry_of(&id).is_some()) =>
            {
                self.see_shown();
                self.load_details(&id, true);
            }
            _ => {
                self.select_first();
                if self.grouping.related_id.is_none()
                    && let Some(&i) = self.selected.as_deref().and_then(|id| self.by_id.get(id))
                {
                    self.load_related(i);
                }
            }
        }
    }

    /// The session of a list entry, when it is a row.
    pub fn session_at(&self, entry: usize) -> Option<usize> {
        self.view_index(entry).filter(|&i| i < self.sessions.len())
    }
    pub fn view_index(&self, entry: usize) -> Option<usize> {
        match self.sections.entry(entry)? {
            Entry::Row { group, row } => self.groups.get(group)?.rows.get(row).copied(),
            Entry::Heading(_) => None,
        }
    }

    /// The list entry that shows a session.
    pub fn entry_of(&self, id: &str) -> Option<usize> {
        let i = *self.by_id.get(id)?;
        let &(group, row) = self.row_locations.get(&i)?;
        self.sections.index(Entry::Row { group, row })
    }

    pub fn selected_session(&self) -> Option<&Session> {
        self.selected.as_ref().and_then(|id| self.by_id.get(id)).map(|&i| &self.sessions[i])
    }

    pub fn select_first(&mut self) {
        self.oc_history.selected = None;
        // Automatic selection belongs to the transcript list. Only explicit
        // pointer or keyboard navigation can select an OpenCode row.
        let first = self.sections.nav(None, mdshared_ui::rows::Nav::Home);
        match first.and_then(|e| {
            (e..self.sections.len())
                .filter(|&entry| self.sections.is_shown(entry))
                .find_map(|entry| self.session_at(entry))
        }) {
            Some(i) => {
                let id = self.sessions[i].id.clone();
                self.select(&id);
            }
            None => {
                self.selected = None;
                self.details_reader = None;
                self.session_size.cancel();
                self.cancel_related();
            }
        }
    }

    /// Selects a session and starts reading its preview.
    pub fn select(&mut self, id: &str) {
        self.oc_history.selected = None;
        if self.selected.as_deref() == Some(id) {
            return;
        }
        self.selected = Some(id.to_string());
        self.details_scroll.offset = 0.0;
        self.load_details(id, false);
        self.see_shown();
    }

    pub(crate) fn load_details(&mut self, id: &str, again: bool) {
        if self.delete_jobs.iter().any(|job| job.id == id) {
            return;
        }
        let Some(&i) = self.by_id.get(id) else { return };
        let session = self.sessions[i].clone();
        self.load_related(i);
        self.load_handover_history(id);
        let wake = self.wake_fn();
        if again {
            let shown = self.details_shown();
            self.session_size.refresh(&session, self.source.is_demo(), wake, Instant::now(), shown);
        } else {
            self.session_size.start(&session, self.source.is_demo(), wake);
        }
        self.last_account = if session.is_native() {
            None
        } else {
            self.source.last_account(&self.config, &session).map(|account| (id.to_string(), account))
        };
        if let Some(reader) = self.details_reader.as_ref().filter(|r| r.id == id && r.file == session.file) {
            // The same session again (a rescan): the reader goes on from where it read.
            if again {
                reader.poll();
            }
            return;
        }
        let wake = self.wake_fn();
        self.details_reader = if self.source.is_demo() {
            crate::view::reader::Reader::demo(
                id,
                &session.file,
                &session.title,
                std::sync::Arc::clone(&self.sent_pastes),
                wake,
            )
            .ok()
        } else {
            Some(crate::view::reader::Reader::new(
                id,
                session.file.clone(),
                session.cwd.clone(),
                std::sync::Arc::clone(&self.sent_pastes),
                wake,
            ))
        };
    }

    /// A message sent from the message box with cards has its record in the transcript: the
    /// ranges of the prompt at `offset` of `session` that were pasted are kept, and the file is
    /// written off the window's thread.
    pub(crate) fn record_pastes(
        &mut self,
        session: Option<&str>,
        paired: Vec<(u64, Vec<std::ops::Range<usize>>)>,
    ) -> bool {
        let (Some(session), false) = (session, paired.is_empty()) else { return false };
        {
            let mut records = self.sent_pastes.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let now = crate::list::now_ms();
            for (offset, ranges) in paired {
                records.record(session, offset, &ranges, now);
            }
        }
        if let Some(writer) = &self.sent_pastes_writer {
            // A full channel already has a save scheduled for the latest records.
            let _ = writer.try_send(());
        }
        true
    }

    /// Whether the details panel (with the selected session's counts) is on screen.
    pub(crate) fn details_shown(&self) -> bool {
        !self.terminal_shown() && !self.tabs.workers_shown()
    }

    /// The selected session's counts again, when they went stale while the panel was hidden or
    /// were counted less than `session_size::RECOUNT` ago (the running poll asks every 5 s).
    pub(crate) fn recount_if_due(&mut self, now: Instant) {
        let shown = self.details_shown();
        let Some(session) = self.selected_session().cloned() else { return };
        if self.session_size.recount_due(&session.file, now, shown) {
            let wake = self.wake_fn();
            self.session_size.count(&session, self.source.is_demo(), wake);
        }
    }

    pub fn running_of(&self, id: &str) -> Option<&Running> {
        if !self.running_ids.contains(id) {
            return None;
        }
        claude_switch_core::running::find(&self.running, id)
    }

    /// The open native tab in this window running session `id`, if any.
    pub(crate) fn native_tab_of(&self, id: &str) -> Option<&crate::tabs::Tab> {
        self.tabs.list.iter().find(|t| t.native.as_ref().is_some_and(|n| n.session == id))
    }

    /// The lock owner hint when native session `id` is locked by another process (not a tab of
    /// this window).
    pub(crate) fn native_locked_elsewhere(&self, id: &str) -> Option<&str> {
        if self.native_tab_of(id).is_some() {
            return None;
        }
        self.native_locked.get(id).map(String::as_str)
    }

    /// The Claude desktop app was looked for and is not installed: Desktop is offered greyed out.
    pub(crate) fn desktop_missing(&self) -> bool {
        !self.source.is_demo() && claude_switch_core::launch::desktop_installed() == Some(false)
    }

    pub fn toast(&mut self, text: String, now: Instant) {
        self.toasts.push(text, Some(now + Duration::from_secs(4)));
    }

    pub fn error(&mut self, title: &str, text: String) {
        self.check_again = None;
        self.info = Some(InfoBar::new(Severity::Error, title, text).closable(true));
    }

    pub fn note(&mut self, title: &str, text: String) {
        self.check_again = None;
        self.info = Some(InfoBar::new(Severity::Info, title, text).closable(true));
    }

    pub fn warn(&mut self, title: &str, text: String) {
        self.check_again = None;
        self.info = Some(InfoBar::new(Severity::Warning, title, text).closable(true));
    }

    /// The look again, from the system (or the forced choice).
    pub fn retheme(&mut self) {
        self.high_contrast = mdshared_ui::platform::system_high_contrast();
        (self.tokens, self.appearance, self.term_colours) =
            appearance(&self.config, self.forced_dark, self.high_contrast);
    }
}

/// Outcome of a non-blocking poll of an [`mdshared_app::job::Job`].
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PollJob<T> {
    Pending,
    Done(T),
    Panicked,
}

/// Polls `job` without losing either wake race:
/// 1. calls [`Job::take`] before [`Job::running`], so a result stored before `running` clears is
///    collected immediately on the final wake;
/// 2. if `running()` is false after an empty `take()`, calls `take()` once more so a result stored
///    between those two checks is never discarded as a panic.
pub(crate) fn poll_job<T: Send + 'static>(job: &Job<T>) -> PollJob<T> {
    poll_job_with(|| job.take(), || job.running())
}

pub(crate) fn poll_job_with<T>(mut take: impl FnMut() -> Option<T>, running: impl FnOnce() -> bool) -> PollJob<T> {
    if let Some(value) = take() {
        return PollJob::Done(value);
    }
    if running() {
        return PollJob::Pending;
    }
    match take() {
        Some(value) => PollJob::Done(value),
        None => PollJob::Panicked,
    }
}

mod recovery;

fn appearance(config: &Config, forced_dark: Option<bool>, high_contrast: bool) -> (Tokens, Appearance, (Scheme, Rgb)) {
    use mdshared_ui::platform;
    let look = crate::termtheme::appearance(&config.appearance);
    let dark = || {
        forced_dark
            .or_else(|| crate::termtheme::window_dark(&config.window_theme))
            .unwrap_or_else(platform::system_is_dark)
    };
    let tokens = if high_contrast {
        Tokens::high_contrast_with(platform::system_contrast_colors().as_ref(), platform::system_is_dark())
    } else {
        let dark = dark();
        let a = &config.appearance;
        let base = crate::termtheme::palettes::get(dark, if dark { &a.dark_theme } else { &a.light_theme });
        let mut tokens = Tokens::new(dark);
        let system = platform::system_accent();
        tokens.palette = match crate::termtheme::named::selected(a, dark) {
            Some(t) => crate::termtheme::named::palette(t, a, system),
            None => crate::windowlook::palette(&base.palette, &look, system),
        };
        tokens
    };
    let terminal =
        crate::termtheme::terminal(&config.terminal_scheme, &tokens.palette, &config.appearance, high_contrast);
    (tokens, look, terminal)
}

#[cfg(test)]
mod tests;
