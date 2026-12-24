//! What to start to open a session, a new one, a login or the desktop app. Nothing here starts
//! anything: every function returns a [`Launch`] for the window to run.

use crate::sessions::folder_name;
use crate::util::read_json;
#[cfg(test)]
use crate::util::write_json;
#[cfg(windows)]
mod desktop;
mod history;
pub use history::{Reservation, record_verified_owner, reserve, reserve_now, with_archive_check, with_delete_check};
#[cfg(test)]
mod tests;
use crate::{Account, App, Config, Launch, Place, Refusal, Roots, Running, Session, account as find_account};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// The variable that gives the CLI another config folder.
const CONFIG_VAR: &str = "CLAUDE_CONFIG_DIR";

/// Claude Code ends the background shells of idle sessions when the machine is low on memory; with
/// this variable set to `1` it does not. Set in the environment of every session Switch starts
/// while [`Config::keep_background_shells`] is on (it is read at start, so a running tab keeps what
/// it was started with). Nothing is written to any account's `settings.json`.
pub const KEEP_BG_SHELLS: (&str, &str) = ("CLAUDE_CODE_DISABLE_BG_SHELL_PRESSURE_REAP", "1");

/// The variable that tells Claude Code which folder its memory is under, in place of its config
/// folder: a project's memory is then `<that>/projects/<project>/memory`. It is internal to Claude
/// Code (its own hosted sessions set it) and not documented, so the CLI compatibility run checks
/// that it still works (`tools/screen-recorder/scripts/memory-write.txt`; docs/DESIGN.md,
/// "Memory without asking"). Set only by [`session_launch`]. No other launch has it: the window's
/// own value, if it has one, goes with every other `CLAUDE_*` variable ([`child_removals`]).
pub const MEMORY_VAR: &str = "CLAUDE_CODE_REMOTE_MEMORY_DIR";

/// Variables that carry a Claude session's identity or login. A window started from inside such a
/// session has them, and no launch may pass them on.
const SESSION_VARS: [&str; 13] = [
    "CLAUDE_CODE_OAUTH_TOKEN",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDECODE",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_HOST_SESSION_ID",
    "CLAUDE_CODE_ACCOUNT_UUID",
    "CLAUDE_CODE_ORGANIZATION_UUID",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_EXECPATH",
];

/// Shared by every child launcher. Apply removals before the app's explicit settings.
pub fn child_removals(launch: &Launch) -> impl Iterator<Item = OsString> + '_ {
    launch
        .env_remove
        .iter()
        .map(OsString::from)
        .chain(std::env::vars_os().map(|(name, _)| name).filter(|name| scrub_name(name)))
}

/// Switch's own variables that no child should see: Claude Code's and Anthropic's, and the
/// AppImage's.
pub fn scrubbed_names() -> Vec<String> {
    std::env::vars_os().map(|(name, _)| name).filter(|n| scrub_name(n)).filter_map(|n| n.into_string().ok()).collect()
}

/// What the AppImage's runtime exports to Switch, and only to Switch. Passed on, they would
/// change what the children do: zsh runs every command with an exported `ARGV0` as its name (so
/// `unxz` compresses, multi-call coreutils refuse, Python takes the AppImage for itself), and a
/// program that looks for `APPDIR` or `APPIMAGE` would take Switch's for its own. Switch's own
/// environment keeps them (the updater reads `APPDIR`).
const APPIMAGE_VARS: [&str; 4] = ["APPIMAGE", "APPDIR", "ARGV0", "OWD"];

fn scrub_name(name: &OsStr) -> bool {
    let name = name.as_encoded_bytes();
    let starts = |prefix: &[u8]| name.get(..prefix.len()).is_some_and(|start| start.eq_ignore_ascii_case(prefix));
    starts(b"ANTHROPIC_")
        || starts(b"CLAUDE_")
        || name.eq_ignore_ascii_case(b"CLAUDECODE")
        || cfg!(target_os = "linux") && APPIMAGE_VARS.iter().any(|var| name == var.as_bytes())
}

/// How long after a launch the same session is not opened again: it may not be in `running` yet.
const JUST_LAUNCHED_MS: u64 = 20_000;

/// The verified desktop executable from a known installed layout, never a shell command or alias.
pub fn desktop_exe() -> Option<PathBuf> {
    #[cfg(windows)]
    return desktop::resolve();
    #[cfg(not(windows))]
    None
}

#[cfg(windows)]
pub use desktop::{guard_desktop_exe, local_app_data};

#[cfg(windows)]
pub fn is_desktop_request(launch: &Launch) -> bool {
    launch.place == Place::Detached && launch.program == Path::new(desktop::REQUEST)
}

/// The environment changes that make the CLI use the account's folder.
fn account_env(account: &Account) -> (BTreeMap<String, String>, Vec<String>) {
    if account.primary {
        (BTreeMap::new(), vec![CONFIG_VAR.to_string()])
    } else {
        (BTreeMap::from([(CONFIG_VAR.to_string(), account.cli_dir.to_string_lossy().into_owned())]), Vec::new())
    }
}

/// `claude` as `account`, with no word about its memory folder: a sign-in, and the tool-less
/// requests of [`crate::naming`], which write none. A session is a [`session_launch`].
pub(crate) fn cli_launch(account: &Account, args: &[&str], cwd: PathBuf, place: Place, label: String) -> Launch {
    let (env, mut env_remove) = account_env(account);
    env_remove.extend(SESSION_VARS.map(str::to_string));
    Launch {
        program: PathBuf::from("claude"),
        args: args.iter().map(|s| s.to_string()).collect(),
        cwd: Some(cwd),
        env,
        env_remove,
        place,
        label,
    }
}

/// A Claude Code session as `account`: [`cli_launch`], and [`MEMORY_VAR`] for a further account
/// whose `projects` is a link to the first account's ([`crate::share::memory_root`], read after
/// the caller made the links). Every way a session starts goes through here: new, resume, copy,
/// branch, and through those the restored tabs and the handover's new session.
fn session_launch(
    roots: &Roots,
    config: &Config,
    account: &Account,
    args: &[&str],
    cwd: PathBuf,
    place: Place,
    label: String,
) -> Launch {
    let mut launch = cli_launch(account, args, cwd, place, label);
    if config.keep_background_shells {
        launch.env.insert(KEEP_BG_SHELLS.0.to_string(), KEEP_BG_SHELLS.1.to_string());
    }
    if let Some(root) = crate::share::memory_root(roots, account)
        && let Some(root) = root.to_str()
    {
        launch.env.insert(MEMORY_VAR.to_string(), root.to_owned());
    }
    launch
}

/// Why a Code Mode session does not open in the desktop app (documented under Code Mode's limits).
const CODE_MODE_DESKTOP: &str = "This session uses Code Mode, which Claude Code offers in the terminal only. \
     Open it in the CLI.";

/// The launch that continues a Code Mode session turns Code Mode on for itself; any other is as it was.
fn with_code_mode(on: bool, mut launch: Launch) -> Launch {
    if on {
        let (name, value) = crate::code_mode::VAR;
        launch.env.insert(name.to_owned(), value.to_owned());
    }
    launch
}

/// Continues `session` as `account` in `app`. Refuses with [`Refusal::AlreadyRunning`] when `running`
/// (read just before by the caller) holds the session, [`Refusal::Invalid`] when it was launched less
/// than 20 seconds ago ([`note_starting`]), [`Refusal::NotLoggedIn`] when the account's CLI has no
/// login. CLI: `claude --resume <id>` in the session's folder (the home folder when that is
/// gone), [`crate::Place::Terminal`]; `CLAUDE_CONFIG_DIR` is set for a further account and removed
/// for the first, and a further account whose `projects` is linked is told where its memory is
/// (`session_launch`). Desktop, [`crate::Place::Detached`]: for the first account
/// `claude --desktop --resume <id>`, which opens `claude://resume?session=<id>` through Windows'
/// handler for `claude:` links, and that handler starts the desktop app's default profile, the
/// first account's. For a further account that would open the session in the first account's
/// window, so the verified desktop executable is started as "Open Desktop as this account" starts
/// it (`--user-data-dir=<desktop_dir>`) with the link as the handler passes it (`-- <link>`); the
/// app opens a `claude:` link from its command line at start and in the profile's running window.
/// Missing shared links and initial MCP settings are provisioned first without replacing existing
/// directories (the desktop app reads the transcript through the shared `projects` folder).
pub fn resume(
    roots: &Roots,
    config: &Config,
    session: &Session,
    account: &str,
    app: App,
    running: &[Running],
) -> Result<Launch, Refusal> {
    resume_for_owner(roots, config, session, account, app, running, None)
}

/// Like [`resume`], refusing when `expected_owner` is `Some(uuid)` (an automatic launch as the
/// session's owner) and the account's live login status no longer has that `accountUuid`.
pub fn resume_for_owner(
    roots: &Roots,
    config: &Config,
    session: &Session,
    account: &str,
    app: App,
    running: &[Running],
    expected_owner: Option<&str>,
) -> Result<Launch, Refusal> {
    resume_checked(roots, config, session, account, app, running, false, |account| {
        check_cli_login(roots, account, expected_owner)
    })
}

/// [`resume`] for a tab moving its session between the terminal and JSON mode
/// (docs/JSON-MODE.md, "Terminal view and Chat together"): the caller ended the session's process
/// itself and saw it gone, so the 20-second guard against a launch not yet listed is skipped. The
/// running check is not.
pub fn resume_moved(
    roots: &Roots,
    config: &Config,
    session: &Session,
    account: &str,
    running: &[Running],
) -> Result<Launch, Refusal> {
    resume_moved_for_owner(roots, config, session, account, running, None)
}

/// Like [`resume_moved`], with the login check of [`resume_for_owner`].
pub fn resume_moved_for_owner(
    roots: &Roots,
    config: &Config,
    session: &Session,
    account: &str,
    running: &[Running],
    expected_owner: Option<&str>,
) -> Result<Launch, Refusal> {
    resume_checked(roots, config, session, account, App::Cli, running, true, |account| {
        check_cli_login(roots, account, expected_owner)
    })
}

/// Prepares a resume using the caller's live CLI login check, which can use its background scan cache.
#[allow(clippy::too_many_arguments)]
pub fn resume_checked(
    roots: &Roots,
    config: &Config,
    session: &Session,
    account: &str,
    app: App,
    running: &[Running],
    ended_by_caller: bool,
    check_login: impl FnOnce(&Account) -> Result<(), Refusal>,
) -> Result<Launch, Refusal> {
    resume_checked_with_sync(roots, config, session, account, app, running, ended_by_caller, true, check_login)
}

/// As [`resume_checked`], for callers that already ran [`sync_settings_for`] off the window thread.
#[allow(clippy::too_many_arguments)]
pub fn resume_checked_without_sync(
    roots: &Roots,
    config: &Config,
    session: &Session,
    account: &str,
    app: App,
    running: &[Running],
    ended_by_caller: bool,
    check_login: impl FnOnce(&Account) -> Result<(), Refusal>,
) -> Result<Launch, Refusal> {
    resume_checked_with_sync(roots, config, session, account, app, running, ended_by_caller, false, check_login)
}

#[allow(clippy::too_many_arguments)]
fn resume_checked_with_sync(
    roots: &Roots,
    config: &Config,
    session: &Session,
    account: &str,
    app: App,
    running: &[Running],
    ended_by_caller: bool,
    run_sync: bool,
    check_login: impl FnOnce(&Account) -> Result<(), Refusal>,
) -> Result<Launch, Refusal> {
    validate_session_id(&session.id)?;
    if let Some(r) = crate::running::find(running, &session.id) {
        return Err(Refusal::AlreadyRunning(r.clone()));
    }
    if !ended_by_caller && launched_a_moment_ago(roots, &session.id) {
        return Err(Refusal::Invalid("This session was opened a moment ago. Give it a few seconds to start.".into()));
    }
    let account = find_account(config, account)?;
    // A further account's desktop app does not run its CLI (see `desktop_resume`): only its own
    // sign-in in that window counts, which Switch cannot see.
    let uses_cli = app == App::Cli || account.primary;
    if uses_cli {
        check_login(account)?;
    }
    crate::share::prepare_cli(roots, account, Some(session), config.settings_share.is_separate(&account.slug))?;
    if run_sync {
        sync_settings(roots, config, account);
    }
    let cwd = crate::config::resolve_trust_dir(&session.cwd)
        .unwrap_or_else(|| crate::config::resolve_trust_dir(&roots.home).unwrap_or_else(|| roots.home.clone()));
    let folder = folder_name(&cwd);
    let code_mode = crate::code_mode::is_on(&session.file);
    if code_mode && app == App::Desktop {
        return Err(Refusal::Invalid(CODE_MODE_DESKTOP.into()));
    }
    Ok(match app {
        App::Cli => with_code_mode(
            code_mode,
            session_launch(
                roots,
                config,
                account,
                &["--resume", &session.id],
                cwd,
                Place::Terminal,
                format!("{} · {folder} · Resume", account.name),
            ),
        ),
        App::Desktop if account.primary => session_launch(
            roots,
            config,
            account,
            &["--desktop", "--resume", &session.id],
            cwd,
            Place::Detached,
            format!("{} · {folder} · Resume in the desktop app", account.name),
        ),
        App::Desktop => desktop_resume(account, &session.id, &folder)?,
    })
}

/// A further account's desktop app opening session `id` (validated): see [`resume`].
fn desktop_resume(account: &Account, id: &str, folder: &str) -> Result<Launch, Refusal> {
    #[cfg(windows)]
    {
        let mut launch = desktop_launch(PathBuf::from(desktop::REQUEST), account);
        launch.args.extend(["--".to_owned(), format!("claude://resume?session={id}")]);
        launch.label = format!("{} · {folder} · Resume in the desktop app", account.name);
        Ok(launch)
    }
    #[cfg(not(windows))]
    {
        let _ = (account, id, folder);
        Err(Refusal::NoDesktopApp)
    }
}

/// Checks the current CLI login and, when specified, that it matches the expected owner UUID.
pub fn check_cli_login(roots: &Roots, account: &Account, expected_owner: Option<&str>) -> Result<(), Refusal> {
    let profile = crate::accounts::read_launch_profile(roots, account)
        .ok_or_else(|| Refusal::Invalid(format!("{}'s profile changed. Refresh and try again.", account.name)))?;
    check_cli_status(account, expected_owner, profile.status.cli_logged_in, &profile.login)
}

/// Validates login data collected on a worker and checked against the current profile stamp.
pub fn check_cli_status(
    account: &Account,
    expected_owner: Option<&str>,
    logged_in: bool,
    live: &crate::accounts::LiveUuid,
) -> Result<(), Refusal> {
    use crate::accounts::LiveUuid;
    if *live == LiveUuid::Unknown {
        return Err(Refusal::Invalid(format!(
            "Could not verify the login for {}. Refresh and try again.",
            account.name
        )));
    }
    if !logged_in {
        return Err(Refusal::NotLoggedIn(account.name.clone(), account.slug.clone()));
    }
    if let Some(expected) = expected_owner
        && !matches!(live, LiveUuid::Known(Some(uuid)) if uuid == expected)
    {
        return Err(Refusal::Invalid(format!(
            "\"{}\" is no longer signed in as the account that owns this session. Refresh and try again.",
            account.name
        )));
    }
    Ok(())
}

/// A copy of `session` as `account`: `claude --resume <id> --fork-session` in the session's folder
/// (the home folder when that is gone), [`crate::Place::Terminal`], with the same environment as
/// [`resume`]. The copy is a new session, so this is safe while the original runs anywhere and does
/// not refuse a running session, nor note a start of the original's id; it refuses
/// [`Refusal::NotLoggedIn`] when the account's CLI has no login.
pub fn fork(roots: &Roots, config: &Config, session: &Session, account: &str, new_id: &str) -> Result<Launch, Refusal> {
    fork_for_owner(roots, config, session, account, new_id, None)
}

/// Like [`fork`], refusing when `expected_owner` is `Some(uuid)` (an automatic copy as the
/// session's owner) and the account's live login status no longer has that `accountUuid`.
pub fn fork_for_owner(
    roots: &Roots,
    config: &Config,
    session: &Session,
    account: &str,
    new_id: &str,
    expected_owner: Option<&str>,
) -> Result<Launch, Refusal> {
    fork_checked(roots, config, session, account, new_id, |account| check_cli_login(roots, account, expected_owner))
}

/// Prepares a copy after validating the caller's stamped login, as for a resume.
pub fn fork_checked(
    roots: &Roots,
    config: &Config,
    session: &Session,
    account: &str,
    new_id: &str,
    check_login: impl FnOnce(&Account) -> Result<(), Refusal>,
) -> Result<Launch, Refusal> {
    fork_checked_with_sync(roots, config, session, account, new_id, true, check_login)
}

/// As [`fork_checked`], for callers that already ran [`sync_settings_for`] off the window thread.
pub fn fork_checked_without_sync(
    roots: &Roots,
    config: &Config,
    session: &Session,
    account: &str,
    new_id: &str,
    check_login: impl FnOnce(&Account) -> Result<(), Refusal>,
) -> Result<Launch, Refusal> {
    fork_checked_with_sync(roots, config, session, account, new_id, false, check_login)
}

fn fork_checked_with_sync(
    roots: &Roots,
    config: &Config,
    session: &Session,
    account: &str,
    new_id: &str,
    run_sync: bool,
    check_login: impl FnOnce(&Account) -> Result<(), Refusal>,
) -> Result<Launch, Refusal> {
    validate_session_id(&session.id)?;
    validate_session_id(new_id)?;
    if session.id.eq_ignore_ascii_case(new_id) {
        return Err(Refusal::Invalid("A copy requires a different session ID.".into()));
    }
    let account = find_account(config, account)?;
    check_login(account)?;
    crate::share::prepare_cli(roots, account, Some(session), config.settings_share.is_separate(&account.slug))?;
    if run_sync {
        sync_settings(roots, config, account);
    }
    let cwd = if session.cwd.is_dir() { session.cwd.clone() } else { roots.home.clone() };
    let label = format!("{} · {} · Copy", account.name, folder_name(&session.cwd));
    let args = ["--resume", &session.id, "--fork-session", "--session-id", new_id];
    let launch = session_launch(roots, config, account, &args, cwd, Place::Terminal, label);
    Ok(with_code_mode(crate::code_mode::is_on(&session.file), launch))
}

/// A branch of `session` as `account`: `claude --resume <new_id>`, where `new_id` is the copy of
/// its transcript cut at a message that [`crate::branch::write`] put beside the original. As
/// [`fork`] otherwise: the session's folder, [`crate::Place::Terminal`], safe while the original
/// runs, and [`Refusal::NotLoggedIn`] when the account's CLI has no login.
pub fn branch(
    roots: &Roots,
    config: &Config,
    session: &Session,
    account: &str,
    new_id: &str,
) -> Result<Launch, Refusal> {
    branch_checked(roots, config, session, account, new_id, |account| check_cli_login(roots, account, None))
}

/// Prepares a branch after validating the caller's stamped CLI login.
pub fn branch_checked(
    roots: &Roots,
    config: &Config,
    session: &Session,
    account: &str,
    new_id: &str,
    check_login: impl FnOnce(&Account) -> Result<(), Refusal>,
) -> Result<Launch, Refusal> {
    branch_checked_with_sync(roots, config, session, account, new_id, true, check_login)
}

/// As [`branch_checked`], for callers that already ran [`sync_settings_for`] off the window thread.
pub fn branch_checked_without_sync(
    roots: &Roots,
    config: &Config,
    session: &Session,
    account: &str,
    new_id: &str,
    check_login: impl FnOnce(&Account) -> Result<(), Refusal>,
) -> Result<Launch, Refusal> {
    branch_checked_with_sync(roots, config, session, account, new_id, false, check_login)
}

fn branch_checked_with_sync(
    roots: &Roots,
    config: &Config,
    session: &Session,
    account: &str,
    new_id: &str,
    run_sync: bool,
    check_login: impl FnOnce(&Account) -> Result<(), Refusal>,
) -> Result<Launch, Refusal> {
    validate_session_id(&session.id)?;
    validate_session_id(new_id)?;
    if session.id.eq_ignore_ascii_case(new_id) {
        return Err(Refusal::Invalid("A branch requires a different session ID.".into()));
    }
    let account = find_account(config, account)?;
    check_login(account)?;
    crate::share::prepare_cli(roots, account, Some(session), config.settings_share.is_separate(&account.slug))?;
    if run_sync {
        sync_settings(roots, config, account);
    }
    let cwd = if session.cwd.is_dir() { session.cwd.clone() } else { roots.home.clone() };
    let label = format!("{} · {} · Branch", account.name, folder_name(&session.cwd));
    let launch = session_launch(roots, config, account, &["--resume", new_id], cwd, Place::Terminal, label);
    Ok(with_code_mode(crate::code_mode::is_on(&session.file), launch))
}

/// Cheap metadata stamp of the files a launch's settings sync would read, or `None` when no sync
/// is needed.
pub fn settings_sync_stamp(roots: &Roots, config: &Config) -> Option<crate::settings_sync::SyncStamp> {
    crate::settings_sync::sync_stamp(roots, config, &config.settings_share)
}

/// Runs the pre-launch settings sync for `account` (or all sharing accounts if `None`). Returns
/// `true` when the sync completed without error. Intended for a worker thread before calling the
/// `*_without_sync` launch builders on the window thread.
pub fn sync_settings_for(roots: &Roots, config: &Config, account: Option<&str>) -> bool {
    let seed = account.and_then(|slug| find_account(config, slug).ok()).map(|a| a.slug.as_str());
    crate::settings_sync::sync_for(roots, config, &config.settings_share, seed).is_ok()
}

/// Settings shared between accounts are brought in line before Claude Code starts, as it reads
/// them at start ([`crate::settings_sync`]). A failure never stops the launch: the account then
/// starts with the settings it has.
fn sync_settings(roots: &Roots, config: &Config, account: &Account) {
    let _ = crate::settings_sync::sync_for(roots, config, &config.settings_share, Some(&account.slug));
}

pub fn validate_session_id(id: &str) -> Result<(), Refusal> {
    let valid = id.len() == 36
        && id.bytes().enumerate().all(
            |(i, b)| {
                if matches!(i, 8 | 13 | 18 | 23) { b == b'-' } else { b.is_ascii_hexdigit() }
            },
        );
    if valid { Ok(()) } else { Err(Refusal::Invalid("The transcript does not have a UUID session ID.".into())) }
}

/// Explicit agent for a new Claude Code CLI session. Each namespace segment is a name, never a flag.
pub fn session_agent_args(name: &str) -> Result<[&str; 2], Refusal> {
    let valid = name.len() <= 128
        && name.split(':').all(|part| {
            part.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
                && part.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        });
    if !valid {
        return Err(Refusal::Invalid("The selected CLI agent does not have a supported name.".into()));
    }
    Ok(["--agent", name])
}

/// A new session as `account` in `cwd`: `claude` in a terminal, or the desktop app for
/// [`App::Desktop`] (the same as [`open_desktop`]; the folder is chosen there).
pub fn new_session(roots: &Roots, config: &Config, account: &str, app: App, cwd: &Path) -> Result<Launch, Refusal> {
    new_session_with_sync(roots, config, account, app, cwd, true)
}

/// As [`new_session`], for callers that already ran [`sync_settings_for`] off the window thread.
pub fn new_session_without_sync(
    roots: &Roots,
    config: &Config,
    account: &str,
    app: App,
    cwd: &Path,
) -> Result<Launch, Refusal> {
    new_session_with_sync(roots, config, account, app, cwd, false)
}

fn new_session_with_sync(
    roots: &Roots,
    config: &Config,
    account: &str,
    app: App,
    cwd: &Path,
    run_sync: bool,
) -> Result<Launch, Refusal> {
    if app == App::Desktop {
        return open_desktop(config, account);
    }
    let account = find_account(config, account)?;
    crate::share::prepare_cli(roots, account, None, config.settings_share.is_separate(&account.slug))?;
    if run_sync {
        sync_settings(roots, config, account);
    }
    let label = format!("{} · {} · New", account.name, folder_name(cwd));
    Ok(session_launch(roots, config, account, &[], cwd.to_path_buf(), Place::Terminal, label))
}

/// The same session as `launch` (made by [`new_session`], [`resume`], [`fork`] or [`branch`]) in
/// Claude Code's JSON mode for a stream tab: [`Place::Stream`], `flags` first (the stream crate's
/// `caps::flags_for`), the rest of the arguments kept, and a new session given `new_id` with
/// `--session-id` (Switch chooses the id before the launch). The default permission mode is left
/// out (`--help` offers no `default`), and a trailing `-- <prompt>` is taken off and returned:
/// a stream tab writes its first message to stdin. The environment is the launch's own, with file
/// checkpointing on ([`FILE_CHECKPOINTING`]).
pub fn stream(mut launch: Launch, flags: &[&str], new_id: &str) -> Result<(Launch, Option<String>), Refusal> {
    if launch.place != Place::Terminal || launch.program != Path::new("claude") || is_login(&launch) {
        return Err(Refusal::Invalid("Only a Claude Code session can start in JSON mode.".into()));
    }
    let mut prompt = None;
    if let Some(at) = launch.args.iter().position(|a| a == "--") {
        let rest: Vec<String> = launch.args.drain(at..).skip(1).collect();
        prompt = Some(rest.join(" ")).filter(|p| !p.is_empty());
    }
    let mut args: Vec<String> = flags.iter().map(|f| (*f).to_owned()).collect();
    let mut kept = launch.args.iter();
    while let Some(arg) = kept.next() {
        if arg == "--permission-mode" {
            match kept.next() {
                Some(mode) if mode != "default" => args.extend([arg.clone(), mode.clone()]),
                _ => {}
            }
            continue;
        }
        args.push(arg.clone());
    }
    if !args.iter().any(|a| a == "--resume" || a == "--session-id") {
        validate_session_id(new_id)?;
        args.extend(["--session-id".to_owned(), new_id.to_owned()]);
    }
    launch.args = args;
    launch.place = Place::Stream;
    let (name, value) = FILE_CHECKPOINTING;
    launch.env.insert(name.to_owned(), value.to_owned());
    Ok((launch, prompt))
}

/// Next-prompt suggestions for a JSON-mode process (Settings › Chat, off by default): the flag,
/// and the variable that wins over the account's own `promptSuggestionEnabled` (Claude Code's
/// rule: the variable wins), so Switch's setting decides for its JSON tabs. Recorded with 2.1.333:
/// a `prompt_suggestion` line after a turn's `result`, never on the first turn nor after a turn
/// that wrote more than 10k tokens to the prompt cache. Nothing is written to the account.
pub fn prompt_suggestions(launch: &mut Launch) {
    if launch.place == Place::Stream && !launch.args.iter().any(|a| a == PROMPT_SUGGESTIONS_FLAG) {
        launch.args.push(PROMPT_SUGGESTIONS_FLAG.to_owned());
        let (name, value) = PROMPT_SUGGESTIONS_VAR;
        launch.env.insert(name.to_owned(), value.to_owned());
    }
}

/// The flag and the variable of [`prompt_suggestions`], for a launch already turned into a
/// process's arguments (a JSON tab decides them when its process starts, from the setting then).
pub const PROMPT_SUGGESTIONS_FLAG: &str = "--prompt-suggestions";
pub const PROMPT_SUGGESTIONS_VAR: (&str, &str) = ("CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION", "true");

/// File checkpointing for a JSON-mode process, as the Agent SDK's `enableFileCheckpointing` asks
/// for it: Claude Code backs files up before it changes them, so Chat's rewind can restore them
/// (`rewind_files`). The terminal does this by itself (`fileCheckpointingEnabled`, on by default);
/// under `-p` it is off without this variable (recorded with 2.1.333, docs/JSON-MODE.md, "Rewind").
pub const FILE_CHECKPOINTING: (&str, &str) = ("CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING", "true");

/// `claude auth login` for the account, in a terminal.
pub fn login(roots: &Roots, config: &Config, account: &str) -> Result<Launch, Refusal> {
    login_with_sync(roots, config, account, true)
}

/// As [`login`], for callers that already ran [`sync_settings_for`] off the window thread.
pub fn login_without_sync(roots: &Roots, config: &Config, account: &str) -> Result<Launch, Refusal> {
    login_with_sync(roots, config, account, false)
}

fn login_with_sync(roots: &Roots, config: &Config, account: &str, run_sync: bool) -> Result<Launch, Refusal> {
    let account = find_account(config, account)?;
    crate::share::prepare_cli(roots, account, None, config.settings_share.is_separate(&account.slug))?;
    if run_sync {
        sync_settings(roots, config, account);
    }
    let label = format!("{} · Sign in", account.name);
    Ok(cli_launch(account, &["auth", "login"], roots.home.clone(), Place::Terminal, label))
}

/// Distinguishes a sign-in terminal from a session or shell without looking at its title or output.
pub fn is_login(launch: &Launch) -> bool {
    launch.place == Place::Terminal && launch.program == Path::new("claude") && launch.args == ["auth", "login"]
}

/// The launch of the desktop executable `exe` as `account`.
#[cfg(windows)]
fn desktop_launch(exe: PathBuf, account: &Account) -> Launch {
    let args = if account.primary {
        Vec::new()
    } else {
        vec![format!("--user-data-dir={}", account.desktop_dir.to_string_lossy())]
    };
    Launch {
        program: exe,
        args,
        cwd: None,
        env: BTreeMap::new(),
        // The desktop app's Code tab always works in the standard CLI folder (docs/DESIGN.md).
        env_remove: without_cli_env(),
        place: Place::Detached,
        label: format!("{} · Desktop app", account.name),
    }
}

/// The desktop app as `account`: the executable alone for the first account, with
/// `--user-data-dir=<desktop_dir>` for a further one. The runner resolves and locks the
/// installed executable at the point of process creation, never as a separate preflight.
pub fn open_desktop(config: &Config, account: &str) -> Result<Launch, Refusal> {
    let account = find_account(config, account)?;
    #[cfg(windows)]
    return Ok(desktop_launch(PathBuf::from(desktop::REQUEST), account));
    #[cfg(not(windows))]
    {
        let _ = account;
        Err(Refusal::NoDesktopApp)
    }
}

static DESKTOP_FOUND: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// Whether the Claude desktop app is installed, once [`detect_desktop`] has looked; `None` before.
/// An installation found but not verified counts as installed: opening it says why it refused.
pub fn desktop_installed() -> Option<bool> {
    DESKTOP_FOUND.get().copied()
}

/// Looks for the desktop app once per run (it verifies the signature, so not on the window's
/// thread) and gives the answer.
pub fn detect_desktop() -> bool {
    *DESKTOP_FOUND.get_or_init(|| {
        #[cfg(windows)]
        return !matches!(desktop::guard_desktop_exe(), Err(Refusal::NoDesktopApp));
        #[cfg(not(windows))]
        false
    })
}

/// The first of `names` found in a folder of `path` (a `PATH`-style list).
#[cfg(any(windows, test))]
fn first_on_path(path: Option<&std::ffi::OsStr>, names: &[&'static str]) -> Option<&'static str> {
    let dirs: Vec<PathBuf> = path.map(|p| std::env::split_paths(p).collect()).unwrap_or_default();
    names.iter().copied().find(|name| dirs.iter().any(|d| d.join(name).is_file()))
}

fn without_cli_env() -> Vec<String> {
    std::iter::once(CONFIG_VAR).chain(SESSION_VARS).map(str::to_string).collect()
}

/// A plain shell (`pwsh.exe`, else `powershell.exe`, else `cmd.exe`, whichever is on the `PATH`) in `cwd`.
/// It gets no Claude session's identity or login and no `CLAUDE_CONFIG_DIR`: a `claude` typed in it
/// is the first account's, as in any new terminal.
/// Elsewhere the shell is `$SHELL` when it names an absolute path, else `bash`.
pub fn shell(cwd: &Path) -> Launch {
    #[cfg(windows)]
    let program = {
        let path = std::env::var_os("PATH");
        PathBuf::from(first_on_path(path.as_deref(), &["pwsh.exe", "powershell.exe", "cmd.exe"]).unwrap_or("cmd.exe"))
    };
    #[cfg(not(windows))]
    let program = unix_shell(std::env::var_os("SHELL"));
    Launch {
        program,
        args: Vec::new(),
        cwd: Some(cwd.to_path_buf()),
        env: BTreeMap::new(),
        env_remove: without_cli_env(),
        place: Place::Terminal,
        label: format!("Shell · {}", folder_name(cwd)),
    }
}

/// `$SHELL` when it is an absolute path, else the system's own shell: `zsh` on macOS (its
/// login shell since 10.15), `bash` elsewhere (found on the `PATH` by the runner).
#[cfg(not(windows))]
fn unix_shell(value: Option<std::ffi::OsString>) -> PathBuf {
    match value.map(PathBuf::from) {
        Some(shell) if shell.is_absolute() => shell,
        _ => PathBuf::from(if cfg!(target_os = "macos") { "zsh" } else { "bash" }),
    }
}

/// Where each session's verified launches are noted (`history.json` beside the app's settings).
pub fn history_file(roots: &Roots) -> PathBuf {
    roots.config_file().with_file_name("history.json")
}

/// The system clock, in milliseconds since 1970.
fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Whether `history.json` says the session was launched within the last [`JUST_LAUNCHED_MS`].
fn launched_a_moment_ago(roots: &Roots, session_id: &str) -> bool {
    read_json(&history_file(roots)).is_some_and(|v| {
        v.as_object().is_some_and(|entries| {
            entries
                .iter()
                .any(|(id, entry)| id.eq_ignore_ascii_case(session_id) && history::recent(entry).unwrap_or(false))
        })
    })
}

#[cfg(test)]
fn note_starting(roots: &Roots, session_id: &str, account: &str) {
    let path = history_file(roots);
    let mut map = match read_json(&path) {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    };
    map.insert(session_id.to_string(), json!({"account": account, "at": now_ms()}));
    let _ = write_json(&path, &Value::Object(map));
}

#[cfg(test)]
fn note_launch(roots: &Roots, session_id: &str, account: &str) {
    note_starting(roots, session_id, account);
}

/// The verified account in launch history or the Desktop index; otherwise ownership is unknown.
pub fn last_account(roots: &Roots, config: &Config, session: &Session) -> Option<String> {
    let known = |s: &str| config.accounts.iter().any(|a| a.slug == s);
    // An entry is `{"account": …, "at": …}`; an older one is the account's slug alone.
    let noted = read_json(&history_file(roots))
        .and_then(|v| {
            let entries = v.as_object()?;
            let entry = entries.get(&session.id).or_else(|| {
                entries.iter().find_map(|(id, entry)| id.eq_ignore_ascii_case(&session.id).then_some(entry))
            })?;
            let entry = history::previous(entry);
            entry.as_str().or_else(|| entry.get("account")?.as_str()).map(str::to_string)
        })
        .filter(|s| known(s));
    noted.or_else(|| session.desktop_account.clone().filter(|s| known(s)))
}

/// [`last_account`] for every session in the launch history at once, by lowercase session id
/// (the session list's account dots; the Desktop index is the session's own and is not here).
pub fn last_accounts(roots: &Roots, config: &Config) -> BTreeMap<String, String> {
    let known = |s: &str| config.accounts.iter().any(|a| a.slug == s);
    let Some(Value::Object(entries)) = read_json(&history_file(roots)) else { return BTreeMap::new() };
    entries
        .iter()
        .filter_map(|(id, entry)| {
            let entry = history::previous(entry);
            let account = entry.as_str().or_else(|| entry.get("account")?.as_str())?;
            known(account).then(|| (id.to_ascii_lowercase(), account.to_owned()))
        })
        .collect()
}

/// A size in plain words: `850 KB`, `12.4 MB`.
fn size_words(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    if bytes < 1024 * 1024 { format!("{} KB", bytes.div_ceil(1024)) } else { format!("{:.1} MB", bytes as f64 / MB) }
}

/// The warning to show before opening `session` as `account`, when that is another account than the
/// one it last ran as: one or two plain sentences saying that the conversation continues but the
/// other account has nothing of it cached, so the first message re-reads all of it (with the
/// transcript's size as a rough measure). `None` when the account is the same.
pub fn carry_warning(roots: &Roots, config: &Config, session: &Session, account: &str) -> Option<String> {
    let last = last_account(roots, config, session);
    if last.as_deref() == Some(account) {
        return None;
    }
    let name = |slug: &str| find_account(config, slug).map_or_else(|_| slug.to_string(), |a| a.name.clone());
    let Some(last) = last else {
        return Some(format!(
            "The previous account is unknown. If this conversation last ran under a different account, \
             {} must re-read the conversation ({}) on the first message.",
            name(account),
            size_words(session.bytes)
        ));
    };
    Some(format!(
        "This conversation last ran as {} and continues as {}. {} has none of it cached, so the first message \
         re-reads the whole conversation at full price (the transcript is {}).",
        name(&last),
        name(account),
        name(account),
        size_words(session.bytes)
    ))
}
