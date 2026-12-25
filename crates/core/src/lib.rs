//! Everything of claude-switch that is not a window: the accounts, the sessions found on disk, which
//! of them are running, what to start to open one, and the links that let two accounts share their
//! settings. Plain data and functions over folders that are passed in, so every one of them is tested
//! against a temporary folder. `docs/DESIGN.md` says what the files look like and why.
//!
//! Deliberately not here: any window or drawing, starting a terminal or the desktop app (the caller
//! runs a [`Launch`]), and networking. Only [`usage`] opens the credentials file, read-only.
//!
//! THE CONTRACT: the public items of this file are fixed. The window is written against them while
//! the bodies are filled in. Add private items and modules freely; do not change a public name, field
//! or signature without saying so.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub mod accounts;
pub mod agents_list;
pub mod archive;
pub mod branch;
pub mod bridge;
pub mod cc_config;
pub mod cc_status;
pub mod clock;
pub mod code_mode;
pub mod compact;
pub mod config;
pub mod delete;
pub mod duplicates;
pub mod folder_defaults;
pub mod fulltext;
pub mod goal;
pub mod grouping;
pub mod handed_over;
pub mod helpers;
pub mod housekeeping;
pub mod import;
pub mod keychain;
pub mod launch;
pub mod limit;
pub mod marks;
pub mod mcp_edit;
pub mod mcp_servers;
pub mod meaning;
mod merge;
pub mod naming;
pub mod native_history;
pub mod native_lock;
pub mod pastes;
pub mod pieces;
#[cfg(unix)]
pub mod procfs;
mod prompt_clean;
pub mod records;
pub mod rollover;
pub mod running;
pub mod secret;
pub mod sessions;
pub mod settings_sync;
pub mod share;
pub mod stats;
pub mod transcript;
pub mod usage;
mod util;
pub mod workers;
pub use util::Held as HeldLock;
pub use util::lock_beside as lock_app_file;
pub use util::write_atomic as write_app_file;
pub use util::write_recovery_file;
pub use util::{
    APP_FILE_LIMIT, FileId, STALE_TEMP, dir_id, hold_lock, lock_held, private_app_folder, read_bounded,
    remove_free_lock, replace_if_unchanged, sweep_app_temp, system_link,
};

/// Where the files of this computer are, so that tests can point everything at a temporary folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Roots {
    /// The user's home folder (`%USERPROFILE%`).
    pub home: PathBuf,
    /// The roaming application data folder (`%APPDATA%`).
    pub appdata: PathBuf,
}

impl Roots {
    /// The real folders of the current user, from the environment. `None` when either is unset.
    #[cfg(windows)]
    pub fn from_env() -> Option<Roots> {
        Some(Roots { home: std::env::var_os("USERPROFILE")?.into(), appdata: std::env::var_os("APPDATA")?.into() })
    }
    /// The real folders of the current user: `$HOME`, and `$XDG_CONFIG_HOME` (else `~/.config`) in
    /// the place of `%APPDATA%`. `None` when `$HOME` is unset or empty.
    #[cfg(all(unix, not(target_os = "macos")))]
    pub fn from_env() -> Option<Roots> {
        let home = PathBuf::from(std::env::var_os("HOME").filter(|h| !h.is_empty())?);
        Some(Roots::from_home(&home, std::env::var_os("XDG_CONFIG_HOME")))
    }
    /// The real folders of the current user: `$HOME`, and `~/Library/Application Support` in the
    /// place of `%APPDATA%` (where Claude Desktop keeps its `Claude` folder). `None` when `$HOME`
    /// is unset or empty.
    #[cfg(target_os = "macos")]
    pub fn from_env() -> Option<Roots> {
        let home = PathBuf::from(std::env::var_os("HOME").filter(|h| !h.is_empty())?);
        Some(Roots::from_home(&home, None))
    }
    /// The folders under the home folder `home`, with its links resolved once, here: a home
    /// that is itself a link (to another disk, say) is where the user's files are, and the
    /// app's writes refuse a link in the folders above a file (`util::check_parent`), which
    /// would refuse everything under `~/.claude`. Links below the home are still refused.
    /// `xdg` is `$XDG_CONFIG_HOME` (Linux; macOS has none).
    #[cfg(unix)]
    pub(crate) fn from_home(home: &std::path::Path, xdg: Option<std::ffi::OsString>) -> Roots {
        let home = crate::util::resolve_profile(home);
        #[cfg(target_os = "macos")]
        let appdata = {
            _ = xdg;
            home.join("Library").join("Application Support")
        };
        #[cfg(not(target_os = "macos"))]
        let appdata = xdg_config(&home, xdg);
        Roots { appdata, home }
    }
    /// The first account's CLI folder: `<home>/.claude`.
    pub fn primary_cli_dir(&self) -> PathBuf {
        self.home.join(".claude")
    }
    /// The first account's desktop data folder: `<appdata>/Claude`.
    pub fn primary_desktop_dir(&self) -> PathBuf {
        self.appdata.join("Claude")
    }
    /// Where further accounts live: `<home>/.claude-accounts`.
    pub fn accounts_dir(&self) -> PathBuf {
        self.home.join(".claude-accounts")
    }
    /// This app's own settings file: `<appdata>/claude-switch/config.json`.
    pub fn config_file(&self) -> PathBuf {
        crate::util::resolve_profile(&self.appdata).join("claude-switch").join("config.json")
    }
    /// The bridge's worker list: `<home>/.config/claude-workers/workers.json`.
    pub fn workers_file(&self) -> PathBuf {
        crate::util::resolve_profile(&self.home).join(".config").join("claude-workers").join("workers.json")
    }
}

/// `$XDG_CONFIG_HOME` when it is an absolute path (the XDG spec ignores a relative one), else
/// `<home>/.config`.
#[cfg(all(unix, not(target_os = "macos")))]
fn xdg_config(home: &std::path::Path, value: Option<std::ffi::OsString>) -> PathBuf {
    match value.map(PathBuf::from) {
        Some(dir) if dir.is_absolute() => dir,
        _ => home.join(".config"),
    }
}

/// One Claude login the owner uses, with the folders that hold it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    /// A short name of lower-case letters, digits and `-`, unique among the accounts and never
    /// changed afterwards (it names the folder). The first account's is `"main"`.
    pub slug: String,
    /// What the owner calls it. Free text, shown in the window.
    pub name: String,
    /// Its colour in the window, as red, green, blue.
    pub color: [u8; 3],
    /// True for the first account, whose folders are the standard ones and are never linked.
    pub primary: bool,
    /// The CLI's config folder for this account (`CLAUDE_CONFIG_DIR`).
    pub cli_dir: PathBuf,
    /// The desktop app's data folder for this account (`--user-data-dir`).
    pub desktop_dir: PathBuf,
}

/// What the files say about an account's login. Read by [`accounts::status`]; nothing here is a secret.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AccountStatus {
    /// The CLI has a saved login (`.credentials.json` exists in the CLI folder, or on macOS its
    /// Keychain item, and `oauthAccount` is
    /// in its `.claude.json`).
    pub cli_logged_in: bool,
    /// The desktop app has been run with this account's data folder (the folder holds a
    /// `claude-code-sessions` folder or a `Local State` file).
    pub desktop_used: bool,
    /// `oauthAccount.accountUuid`, when the CLI is logged in.
    pub account_uuid: Option<String>,
    /// `oauthAccount.emailAddress`.
    pub email: Option<String>,
    /// `oauthAccount.displayName`.
    pub display_name: Option<String>,
    /// `oauthAccount.organizationName`.
    pub organization: Option<String>,
    /// `oauthAccount.planDisplayName`.
    pub plan: Option<String>,
}

/// Which program a session was last run by.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum App {
    /// The Claude Code CLI in a terminal.
    Cli,
    /// The Code tab of the Claude desktop app.
    Desktop,
}

/// Which kind of session a [`Session`] represents.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SessionKind {
    /// A Claude Code CLI or Desktop session.
    #[default]
    Claude,
    /// A native agent session stored under `<settings>/native/`.
    Native,
}

/// One session found on disk: a transcript, joined with the desktop app's record of it when there is one.
#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    /// The transcript's id: the `.jsonl` file's stem. What `claude --resume` takes.
    pub id: String,
    /// Claude Code session or native agent session.
    pub kind: SessionKind,
    /// The best title there is: the custom title, else the generated one, else the desktop record's,
    /// else the first prompt cut to 80 characters, else the id's first eight characters.
    pub title: String,
    /// The title is the custom one: a name somebody gave the session, not one made for it.
    pub named: bool,
    /// The last recorded prompt, for display and search.
    pub last_prompt: String,
    /// Bounded transcript-head evidence for local grouping.
    pub grouping: grouping::Transcript,
    /// The last meaningful transcript record appears to end an assistant turn.
    pub turn_ended: bool,
    /// The newest Claude Code `repl-mode` record. The background scan reads it with the session.
    pub code_mode: bool,
    /// True when the transcript contains at least one effective non-error assistant answer.
    pub answered: bool,
    /// Transcript modification time, independent of Desktop activity.
    pub transcript_ms: u64,
    /// The working folder the session ran in. Empty when no line of the transcript named one.
    pub cwd: PathBuf,
    /// The git branch named by the newest line that has one.
    pub branch: Option<String>,
    /// The time of the last activity, in milliseconds since 1970: the newest of the transcript file's
    /// modification time and the desktop record's `lastActivityAt`.
    pub last_active_ms: u64,
    /// The transcript file's size in bytes: a rough measure of how much a cold cache will cost.
    pub bytes: u64,
    /// Which program ran it last, from the newest line that has an `entrypoint`.
    pub last_app: App,
    /// The desktop record's own id (`local_…`), when a desktop app knows this session.
    pub desktop_id: Option<String>,
    /// The slug of the account whose desktop data folder holds that record.
    pub desktop_account: Option<String>,
    /// The desktop record says it is archived.
    pub archived: bool,
    /// Started by a tool or a subagent, not by the owner: the newest `entrypoint` in the
    /// transcript starts with `sdk` (`sdk-cli`, `sdk-ts`).
    pub worker: bool,
    /// The transcript file.
    pub file: PathBuf,
    /// The account (`session-owner.accountUuid`) last recorded in the transcript, when found.
    pub owner_uuid: Option<String>,
    /// The newest assistant model recorded in the transcript, when found.
    pub model: Option<String>,
    /// The native endpoint name recorded in the transcript, when found.
    pub endpoint: Option<String>,
    /// The stable native endpoint identity fingerprint recorded in the transcript, when found.
    pub endpoint_id: Option<String>,
}

impl Session {
    /// True for a native agent session.
    pub fn is_native(&self) -> bool {
        self.kind == SessionKind::Native
    }
}

/// A session that is running now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Running {
    /// The transcript id it has open.
    pub session_id: String,
    /// The process, which was alive when this was read.
    pub pid: u32,
    /// Which program runs it.
    pub app: App,
    /// The slug of the account whose CLI folder holds the `sessions/<pid>.json` that says so.
    pub account: String,
    /// The folder it runs in.
    pub cwd: PathBuf,
    /// The Claude Code version named in the record (`"version"`), read together with the session id.
    pub version: Option<String>,
}

/// Something to start. The core builds it; the window decides whether it runs in a terminal tab, an
/// external terminal or as a detached process, by [`Launch::place`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launch {
    /// The program: a full path, or a name to be found on the `PATH` (`claude`).
    pub program: PathBuf,
    /// Its arguments, one per element, not quoted.
    pub args: Vec<String>,
    /// The folder to start it in. `None`: the caller's own.
    pub cwd: Option<PathBuf>,
    /// Variables to set on top of the caller's environment.
    pub env: BTreeMap<String, String>,
    /// Variables to remove from the caller's environment (`CLAUDE_CONFIG_DIR` for the first account).
    pub env_remove: Vec<String>,
    /// Where it belongs.
    pub place: Place,
    /// A line for the window's tab or toast, such as `main · kweb-mail · Resume`.
    pub label: String,
}

/// Where a [`Launch`] runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// It needs a terminal: a tab in the window, or an external terminal window.
    Terminal,
    /// It is a windowed program or exits at once: start it detached, with no console.
    Detached,
    /// Claude Code in JSON mode (`-p --input-format stream-json --output-format stream-json`):
    /// the window owns its stdin and stdout, and there is no terminal (a stream tab,
    /// docs/JSON-MODE.md). Only [`launch::stream`] makes one.
    Stream,
}

/// Why something was not done. Every variant's `Display` is one plain sentence for the window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The session is open already; starting it again would lose messages.
    AlreadyRunning(Running),
    /// No account has this slug.
    NoSuchAccount(String),
    /// No session has this id.
    NoSuchSession(String),
    /// The account's CLI is not logged in, so a CLI launch would only ask to log in.
    /// The account's name as shown, and its slug (names need not be unique).
    NotLoggedIn(String, String),
    /// The desktop app's executable was not found.
    NoDesktopApp,
    /// Installed candidate exists, but it could not be verified for launch.
    UnverifiedDesktopApp,
    /// A file or folder could not be read or written; the text names it and says why.
    Io(String),
    /// A name or value that cannot be used (an empty account name, a slug that exists).
    Invalid(String),
    /// The running check could not read everything, so the session may be open elsewhere: the
    /// text names what could not be read.
    Unverified(String),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::AlreadyRunning(r) => write!(
                f,
                "This session is already open in {}. Close it there first.",
                match r.app {
                    App::Cli => "a terminal",
                    App::Desktop => "the desktop app",
                }
            ),
            Refusal::NoSuchAccount(s) => write!(f, "There is no account \"{s}\"."),
            Refusal::NoSuchSession(s) => write!(f, "There is no session {s}."),
            Refusal::NotLoggedIn(s, _) => {
                write!(f, "\"{s}\" is not signed in to Claude Code yet. Sign in once, then open the session again.")
            }
            Refusal::NoDesktopApp => write!(f, "The Claude desktop app was not found on this computer."),
            Refusal::UnverifiedDesktopApp => {
                write!(f, "The Claude desktop app was found, but its installation could not be verified.")
            }
            Refusal::Io(s) | Refusal::Invalid(s) => f.write_str(s),
            Refusal::Unverified(gap) => {
                write!(f, "Could not verify that the session is closed in every account. {gap}")
            }
        }
    }
}

impl std::error::Error for Refusal {}

/// Which account the bridge's Claude Code workers run on (`docs/DESIGN.md`, "Workers").
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkersUse {
    /// The account of the session that started the job (the bridge's behaviour without a setting).
    Same,
    /// The next account after that session's, in order, wrapping round to the first.
    Other,
    /// Always this account (its slug).
    Account(String),
}

/// This app's own settings, kept in [`Roots::config_file`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// The accounts, the first one first. Never empty: [`config::load`] makes the first account.
    pub accounts: Vec<Account>,
    /// The account new launches use (a slug). Falls back to the first when it names none.
    pub current: String,
    /// Which account the workers use.
    pub workers: WorkersUse,
    /// Open CLI sessions in a tab of the window (true) or in an external terminal window (false).
    pub embedded_terminal: bool,
    /// Start Claude tabs with `CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN=1` (the CLI's classic
    /// renderer); the Chat view cannot send while the CLI draws its full-screen view.
    pub classic_terminal_view: bool,
    /// Start Claude Code with `CLAUDE_CODE_DISABLE_BG_SHELL_PRESSURE_REAP=1`, so it does not end
    /// the background shells of idle sessions when memory runs low. On by default.
    pub keep_background_shells: bool,
    /// What Switch does with the memory of Claude tabs that sit idle (`config::IdleTabs`).
    pub idle_tabs: config::IdleTabs,
    /// Settings › Native agent: the gateway's endpoints (`nativeAgent`); keys are in [`secret`].
    pub native_agent: config::NativeAgent,
    /// Settings › Native agent › Global instructions (`nativeInstructions`).
    pub native_instructions: config::NativeInstructions,
    /// The opt-in, read-only phone listener.
    pub remote: config::Remote,
    /// Show archived desktop sessions in the list.
    pub show_archived: bool,
    /// Show the sessions started by tools and subagents ([`Session::worker`]) in the list.
    pub show_workers: bool,
    /// Read and display subscription usage.
    pub show_usage: bool,
    pub notifications: config::Notifications,
    /// Show hidden sessions and folders.
    pub show_hidden: bool,
    /// Use the folder-grouped view instead of Recent.
    pub sessions_mode: grouping::Mode,
    pub group_by_folder: bool,
    pub show_sittings: bool,
    pub suggest_topics: bool,
    /// Which accounts share Claude Code's settings, and the master ([`settings_sync`]).
    pub settings_share: settings_sync::Share,
    /// Terminal colour scheme id; unknown ids are treated as automatic by the window.
    pub terminal_scheme: String,
    /// Explicit profile for New terminal; empty uses the platform shell.
    pub terminal_default: String,
    /// Terminal font size in logical pixels.
    pub terminal_font_size: u8,
    /// Window theme: "system", "light" or "dark".
    pub window_theme: String,
    /// Optional visual preferences beyond the theme and font size.
    pub appearance: config::AppearancePrefs,
    /// Settings › Chat: quick-command chips and whether Chat answers the CLI's menus.
    pub chat: config::ChatPrefs,
    /// Handover model and per-provider permission to send session data.
    pub compact: compact::Preferences,
    /// Opt-in search, questions and grouping by meaning (off by default).
    pub meaning: meaning::Prefs,
    /// OpenCode and claude-workers, opt-in (`helpers`); Claude Code alone by default.
    pub helpers: helpers::Helpers,
    /// This and the next are the choices for OpenCode tabs of earlier versions. Nothing reads them;
    /// they are saved as they were for a user who goes back to such a version.
    pub opencode_chat: bool,
    pub show_opencode_sessions: bool,
    /// Claude Code updates at the start, and where they are looked up (`config::UpdatePrefs`).
    pub updates: config::UpdatePrefs,
    /// The welcome screen was shown (or skipped). A config written before it existed counts as
    /// seen: only a first start shows it by itself.
    pub welcome_seen: bool,
    /// The Claude folder last imported from ("Import sessions…"); empty when none.
    pub import_folder: String,
    /// Folders that hold cargo's build output (`buildFolders`), listed by Housekeeping with each
    /// drive's free space: each one, and each folder directly in it, that cargo built into.
    pub build_folders: Vec<String>,
}

/// Convenience for callers: the account with this slug.
pub fn account<'a>(config: &'a Config, slug: &str) -> Result<&'a Account, Refusal> {
    config.accounts.iter().find(|a| a.slug == slug).ok_or_else(|| Refusal::NoSuchAccount(slug.to_string()))
}

/// Milliseconds since 1970 for a file's modification time, 0 when it cannot be read.
pub fn modified_ms(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as u64)
}
