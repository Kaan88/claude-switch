//! `compact` is dispatched before the window or any window state is created.
use crate::{
    compact_open::{self, names},
    compact_runner, handover_pipe,
};
use claude_switch_core::{Roots, Session, compact, config, marks::Marks, sessions};
use std::io::{self, Write};
use std::path::Path;

mod background;
mod window;

pub use background::{Notice, clean_old_jobs, decode_notice};

const USAGE: &str = "Usage: claude-switch compact --session <id|latest> [--cwd <folder>] \
    [--model <provider/model>] [--as <account>] [--focus-file <file>] \
    [--print | --open [--agent <name>] [--name <title>] [--background]] [--save]";

#[derive(Default, Debug)]
struct Options {
    session: String,
    cwd: Option<String>,
    model: Option<String>,
    account: Option<String>,
    agent: Option<String>,
    name: Option<String>,
    focus_file: Option<String>,
    /// Focus text already read (a background job's), used instead of `focus_file`.
    focus: Option<String>,
    open: bool,
    save: bool,
    /// Make and open the handover in a detached process and return at once.
    background: bool,
    /// Read from a background job: its start was logged by the command that wrote it.
    job: bool,
    /// Who asked, as the command that started a background job saw it (the job runs without
    /// the caller's Claude Code environment); `None`: read from this process's environment.
    caller: Option<Caller>,
}

/// Who asked for a handover: from inside a Claude Code session (the skill, Chat's chip) or not,
/// and the account that session runs as, when that can be told.
#[derive(Default, Debug, Clone, PartialEq, Eq)]
struct Caller {
    skill: bool,
    runs_as: Option<String>,
}

/// [`Caller`] from this process's environment: `CLAUDECODE` and `CLAUDE_CONFIG_DIR`, as the
/// skill's command inherits them from its tab.
fn caller_from_env(roots: &Roots, config: &claude_switch_core::Config, session: &Session) -> Caller {
    let config_dir = std::env::var_os("CLAUDE_CONFIG_DIR");
    caller_with(roots, config, session, in_claude_code(), config_dir.as_deref().map(Path::new))
}

fn caller_with(
    roots: &Roots,
    config: &claude_switch_core::Config,
    session: &Session,
    skill: bool,
    config_dir: Option<&Path>,
) -> Caller {
    let first = skill.then(|| roots.primary_cli_dir());
    Caller { skill, runs_as: runs_as(config, config_dir, first.as_deref(), &session.file) }
}

/// Why a run failed, and whether the running window has shown it already.
#[derive(Debug)]
struct Failed {
    message: String,
    shown: bool,
}

impl From<String> for Failed {
    fn from(message: String) -> Self {
        Failed { message, shown: false }
    }
}

impl From<&str> for Failed {
    fn from(message: &str) -> Self {
        message.to_owned().into()
    }
}

fn parse(mut args: impl Iterator<Item = String>) -> Result<Options, String> {
    let mut options = Options::default();
    let mut session = None;
    let mut mode = None;
    while let Some(flag) = args.next() {
        if let Some(name) = flag.strip_prefix("--name=") {
            if options.name.replace(name.to_owned()).is_some() {
                return Err("Duplicate compact option.".into());
            }
            continue;
        }
        let field = match flag.as_str() {
            "--session" => &mut session,
            "--cwd" => &mut options.cwd,
            "--model" => &mut options.model,
            "--as" => &mut options.account,
            "--agent" => &mut options.agent,
            "--name" => &mut options.name,
            "--focus-file" => &mut options.focus_file,
            "--save" if !options.save => {
                options.save = true;
                continue;
            }
            "--background" if !options.background => {
                options.background = true;
                continue;
            }
            "--print" | "--open" if mode.is_none() => {
                mode = Some(flag == "--open");
                continue;
            }
            _ => return Err("Unknown, duplicate or conflicting compact option.".into()),
        };
        if field.is_some() {
            return Err("Duplicate compact option.".into());
        }
        *field = Some(
            args.next()
                .filter(|s| !s.is_empty() && !s.starts_with("--"))
                .ok_or("A compact option is missing its value.")?,
        );
    }
    options.session = session.ok_or("Specify --session <id|latest>.")?;
    options.open = mode.unwrap_or(false);
    if options.background && !options.open {
        return Err("--background makes and opens the handover in the background and requires --open.".into());
    }
    if let Some(name) = &options.agent {
        claude_switch_core::launch::session_agent_args(name).map_err(|error| error.to_string())?;
        if !options.open {
            return Err("--agent selects the new session's agent and requires --open.".into());
        }
    }
    if let Some(name) = &mut options.name {
        if !options.open {
            return Err("--name selects the new session's name and requires --open.".into());
        }
        *name = names::validate(name)?.to_owned();
    }
    Ok(options)
}

fn find<'a>(sessions: &'a [Session], id: &str, cwd: Option<&Path>) -> Option<&'a Session> {
    let cwd = cwd.map(sessions::folder_key);
    let by_folder = |s: &&Session| cwd.as_ref().is_none_or(|key| *key == sessions::folder_key(&s.cwd));
    let mut all = sessions.iter().filter(by_folder);
    if id == "latest" {
        // Preserve Claude-only selection for implicit `--session latest`; native sessions require
        // an explicit session id (B22).
        all.filter(|s| !s.is_native())
            .max_by(|a, b| a.transcript_ms.cmp(&b.transcript_ms).then_with(|| b.id.cmp(&a.id)))
    } else {
        all.find(|s| s.id == id)
    }
}

/// Applies current moved folders from `marks` so explicitly selected native sessions resolve
/// under their effective working directory (B22).
fn apply_effective_folders(sessions: &mut [Session], marks: &Marks) {
    for s in sessions {
        if let Some(moved) = marks.folder(&s.id) {
            s.cwd = std::path::PathBuf::from(moved);
        }
    }
}

fn name_of(roots: &Roots, session: &Session) -> String {
    Marks::load(roots)
        .ok()
        .and_then(|marks| marks.name(&session.id).map(str::to_owned))
        .unwrap_or_else(|| session.title.clone())
}

fn focus_from_file(path: &Path) -> Result<String, String> {
    use std::io::Read as _;
    let file = std::fs::File::open(path).map_err(|_| "Could not open the focus file.")?;
    let mut text = String::new();
    file.take(64_001).read_to_string(&mut text).map_err(|_| "The focus file is not readable UTF-8.")?;
    if text.len() > 64_000 {
        return Err("The focus file exceeds 64,000 bytes.".into());
    }
    Ok(text.trim_start_matches('\u{feff}').to_owned())
}

/// Session and account resolved without requiring a summary writer (used to probe a running
/// window for in-place compaction before running or checking the summary writer).
struct SessionReady {
    roots: Roots,
    config: claude_switch_core::Config,
    session: Session,
    account: String,
}

fn ready_session(options: &Options) -> Result<SessionReady, String> {
    let roots = Roots::from_env().ok_or(if cfg!(windows) {
        "USERPROFILE or APPDATA is not set."
    } else {
        "HOME is not set."
    })?;
    let config = config::load(&roots);
    // The handover's writer runs Switch's own checked Claude Code when the window's tabs do.
    crate::cc_update::own::follow(Some(crate::cc_update::own::Own::at(&roots)), config.updates.own_copy);
    let cwd = match &options.cwd {
        Some(cwd) => Some(std::path::absolute(cwd).map_err(|_| "Invalid working folder.")?),
        None if options.session == "latest" => {
            Some(std::env::current_dir().map_err(|_| "Could not read the working folder.")?)
        }
        None => None,
    };
    let mut sessions = sessions::scan(&roots, &config);
    if let Ok(marks) = Marks::load(&roots) {
        apply_effective_folders(&mut sessions, &marks);
    }
    let session = find(&sessions, &options.session, cwd.as_deref()).ok_or("No matching transcript was found.")?.clone();
    let account = options.account.clone().unwrap_or_else(|| config.current.clone());
    if options.open || options.account.is_some() {
        claude_switch_core::account(&config, &account).map_err(|e| e.to_string())?;
    }
    Ok(SessionReady { roots, config, session, account })
}

fn ready_writer(
    options: &Options,
    config: &claude_switch_core::Config,
) -> Result<(Option<String>, std::path::PathBuf), String> {
    // `--model` asks for OpenCode by name; otherwise the chosen writer, which is Claude unless
    // the user opted into OpenCode.
    let model = options.model.clone().or_else(|| match config.helpers.handover_writer(&config.compact) {
        claude_switch_core::helpers::Writer::OpenCode(model) => Some(model),
        claude_switch_core::helpers::Writer::Claude => None,
    });
    let program = match &model {
        Some(model) => {
            let provider = compact::provider(model).ok_or("Specify --model as provider/model.")?;
            if !config.compact.consents.contains(provider) {
                return Err(format!(
                    "No consent for {provider}. Run Hand over once from the window and approve this provider."
                ));
            }
            compact_runner::opencode()?
        }
        None => match crate::cc_update::own::program_for_worker(Path::new("claude")) {
            Some(result) => result.map_err(|e| e.to_string())?,
            None => compact_runner::claude()?,
        },
    };
    Ok((model, program))
}

/// An older Switch window that does not recognise `COMPACT_VERSION` refuses it with `NEWER_VERSION`
/// or `UNKNOWN_VERSION`. Since an older window cannot have a `SameSession` tab, fall back to the
/// normal summary path instead of failing every handover against that window.
fn older_window_probe_refusal(message: &str) -> bool {
    message == NEWER_VERSION
        || message == UNKNOWN_VERSION
        || message.starts_with("This came from a newer version of Claude Switch")
        || message.starts_with("This came from a version of Claude Switch this window does not recognise")
}

/// Only an explicit `UseSummary` reply, an older window that does not know `COMPACT_VERSION`, or
/// no running window may fall back to writing a summary; `NoAnswer` or a real error after the
/// probe must not risk starting a second handover when the window may already have started
/// `/compact`.
fn interpret_probe_reply(sent: handover_pipe::Sent) -> Result<bool, Failed> {
    match sent {
        handover_pipe::Sent::Answered(Ok(handover_pipe::Outcome::Compacting)) => Ok(true),
        handover_pipe::Sent::Answered(Ok(handover_pipe::Outcome::UseSummary)) | handover_pipe::Sent::NotRunning => {
            Ok(false)
        }
        handover_pipe::Sent::Shown(message) if older_window_probe_refusal(&message) => Ok(false),
        handover_pipe::Sent::Answered(Err(message)) if older_window_probe_refusal(&message) => Ok(false),
        handover_pipe::Sent::Shown(message) => Err(Failed { message, shown: true }),
        handover_pipe::Sent::Answered(Err(message)) | handover_pipe::Sent::NoAnswer(message) => {
            Err(Failed { message, shown: false })
        }
        handover_pipe::Sent::Answered(Ok(_)) => Err(Failed {
            message: "The running Claude Switch did not confirm whether to compact in place or write a handover."
                .into(),
            shown: false,
        }),
    }
}

/// Asks the running window whether `session` should compact in place (`SameSession`) before
/// spending time on or requiring a summary writer. Returns `Ok(true)` when compaction started.
fn try_compact_in_place(sr: &SessionReady, options: &Options, caller: &Caller) -> Result<bool, Failed> {
    if !options.open {
        return Ok(false);
    }
    let probe = CompactProbe {
        id: sr.session.id.clone(),
        account: sr.account.clone(),
        explicit_account: options.account.is_some(),
        skill: caller.skill,
    };
    let payload = encode_compact_probe(&probe)?;
    interpret_probe_reply(handover_pipe::send(&payload))
}

/// The account whose CLI folder is `config_dir` (the `CLAUDE_CONFIG_DIR` a tab of a further
/// account runs with), if any. Run from inside Claude Code without that variable (`first`: the
/// first account's folder, as Switch removes the variable there), it is the first account, when
/// the session's transcript (`file`) lies in that folder.
fn runs_as(
    config: &claude_switch_core::Config,
    config_dir: Option<&Path>,
    first: Option<&Path>,
    file: &Path,
) -> Option<String> {
    let plain = |p: &Path| p.to_string_lossy().trim_end_matches(['\\', '/']).to_ascii_lowercase();
    let dir = match config_dir {
        Some(dir) => dir,
        None => first.filter(|first| {
            let (file, first) = (plain(file), plain(first));
            file.strip_prefix(&first).is_some_and(|rest| rest.starts_with(['\\', '/']))
        })?,
    };
    config.accounts.iter().find(|a| plain(&a.cli_dir) == plain(dir)).map(|a| a.slug.clone())
}

/// The account for a handover without `--as`: the current one. While that has only paid extra usage
/// left, the one the session runs as; when that is not known either, the user has to name one.
fn unnamed_account(
    config: &claude_switch_core::Config,
    readings: &claude_switch_core::usage::Cache,
    runs_as: Option<&str>,
    now: u64,
) -> Result<String, String> {
    let current = config.current.as_str();
    if !readings.get(current).is_some_and(|r| r.only_paid(now)) {
        return Ok(current.to_owned());
    }
    runs_as.map(str::to_owned).ok_or_else(|| {
        let name = claude_switch_core::account(config, current).map_or(current, |a| a.name.as_str());
        format!("{name} has only paid extra usage left, which this handover would use. Name the account with --as.")
    })
}

/// The account asked to write before the one the handover opens as: the one the session runs as,
/// unless that has only paid extra usage left and another one was named.
fn writes_first<'a>(
    readings: &claude_switch_core::usage::Cache,
    runs_as: Option<&'a str>,
    opens_as: &str,
    now: u64,
) -> Option<&'a str> {
    runs_as.filter(|own| *own == opens_as || !readings.get(*own).is_some_and(|r| r.only_paid(now)))
}

/// This command runs inside a Claude Code session (its tools set `CLAUDECODE`): the skill or the
/// Chat chip asked for the handover, not a person at a terminal.
fn in_claude_code() -> bool {
    std::env::var_os("CLAUDECODE").is_some_and(|v| v == "1")
}

/// The note that the Settings default agent was dropped, for a new tab, is returned for the
/// background process to show; the foreground has printed it.
fn run(options: Options) -> Result<Option<String>, Failed> {
    let sr = ready_session(&options)?;
    let caller = options.caller.clone().unwrap_or_else(|| caller_from_env(&sr.roots, &sr.config, &sr.session));
    if try_compact_in_place(&sr, &options, &caller)? {
        eprintln!("Claude Switch: compacting this session in place (/compact, same session ID).");
        return Ok(None);
    }
    let (model, program) = ready_writer(&options, &sr.config)?;
    let SessionReady { roots, config, session, mut account } = sr;
    if options.account.is_none() && (options.open || model.is_none()) {
        use claude_switch_core::usage;
        let readings = usage::load_cache(&roots.config_file().with_file_name(usage::CACHE_NAME));
        account = unnamed_account(&config, &readings, caller.runs_as.as_deref(), usage::now_ms())?;
    }
    if !options.job {
        log_start(&roots, &config, &session, &account, "command");
    }
    let account = account.as_str();
    let in_claude_code = caller.skill;
    // The goal Switch keeps for the session, as the window last saved it, goes into the handover.
    let goal = Marks::load(&roots).ok().and_then(|marks| marks.goal(&session.id).map(str::to_owned));
    let data = compact::Handover::read(session.clone(), name_of(&roots, &session))
        .map_err(|e| format!("Could not read the transcript: {e}"))?
        .with_goal(goal.as_deref());
    // An empty focus file (the plugin with no focus text) means no focus of the user's own.
    let own = match options.focus.clone() {
        Some(text) => Some(text),
        None => options.focus_file.as_deref().map(Path::new).map(focus_from_file).transpose()?,
    };
    let focus = match own.filter(|text| !text.trim().is_empty()) {
        Some(text) => text,
        None => data.chosen_focus(&config.compact).1,
    };
    let text = match &model {
        Some(model) => compact_runner::make(&roots, &program, model, &data, &focus, || false)?,
        None => {
            // The account the session runs as, as the dialog uses: its tab's, which the skill's
            // process inherits as `CLAUDE_CONFIG_DIR` (a further account's); else the one it
            // opens as (`--as`, else the current one). The transcript's folder cannot say.
            use claude_switch_core::usage;
            let readings = usage::load_cache(&roots.config_file().with_file_name(usage::CACHE_NAME));
            let first = writes_first(&readings, caller.runs_as.as_deref(), account, usage::now_ms());
            let accounts: Vec<_> =
                claude_switch_core::helpers::writer_accounts(&config, first, account).into_iter().cloned().collect();
            compact_runner::make_with_claude(&program, &accounts, &data, &focus, || false)?
        }
    };
    if !options.open {
        print(&roots, &session.id, &text, options.save, io::stdout().lock())?;
        return Ok(None);
    }
    compact_open::validate_prompt(&text)?;
    let file = keep_for_window(&roots, &session.id, &text)?;
    let exe = std::env::current_exe().map_err(|_| "Could not locate Claude Switch.")?;
    let name = file.file_name().and_then(|n| n.to_str()).ok_or("Invalid saved handover path.")?;
    let (agent, dropped) = resolve_agent(&roots, &config, account, &session, options.agent.as_deref());
    let request = Handoff {
        id: session.id.clone(),
        account: account.to_owned(),
        file: name.to_owned(),
        agent: agent.clone(),
        name: options.name.clone(),
        explicit_account: options.account.is_some(),
        basis: Some(data.basis()),
        skill: in_claude_code,
    };
    match handover_pipe::send(&encode_request(&request)?) {
        handover_pipe::Sent::Shown(message) => return Err(Failed { message, shown: true }),
        handover_pipe::Sent::Answered(Err(message)) => return Err(message.into()),
        handover_pipe::Sent::Answered(Ok(handover_pipe::Outcome::NewTab)) => {
            eprintln!("Claude Switch: opened the handover tab in the running window.{}", note(dropped.as_deref()));
        }
        handover_pipe::Sent::Answered(Ok(handover_pipe::Outcome::InPlace)) => {
            eprintln!(
                "Claude Switch: continuing in this session's tab (/clear, then the handover as the first message)."
            );
            return Ok(None);
        }
        handover_pipe::Sent::Answered(Ok(
            handover_pipe::Outcome::Compacting | handover_pipe::Outcome::Shown | handover_pipe::Outcome::UseSummary,
        )) => {
            return Err("The running Claude Switch did not confirm opening a Claude tab.".into());
        }
        handover_pipe::Sent::NoAnswer(message) => return Err(message.into()),
        handover_pipe::Sent::NotRunning => {
            window::spawn(&exe, &session.id, account, name, agent.as_deref(), options.name.as_deref())?;
            eprintln!("Claude Switch: started Claude Switch with the handover tab.{}", note(dropped.as_deref()));
        }
    }
    Ok(dropped)
}

/// The command's line in `handover-starts.log`; "from Claude Code" when it runs in a Claude
/// Code shell (Claude Code sets `CLAUDECODE` there), as the plugin's skill and Chat's Handover chip do.
fn log_start(roots: &Roots, config: &claude_switch_core::Config, session: &Session, account: &str, how: &str) {
    let how = if std::env::var_os("CLAUDECODE").is_some() { format!("{how} from Claude Code") } else { how.to_owned() };
    let cli_dir = claude_switch_core::account(config, account).ok().map(|a| a.cli_dir.clone());
    crate::auto_handover::log_handover(roots, &how, session, cli_dir.as_deref(), config.compact.auto_point);
}

fn note(dropped: Option<&str>) -> String {
    dropped.map(|notice| format!(" {notice}")).unwrap_or_default()
}

/// An explicit `--agent` is passed as given; otherwise the agent the session ran as, else the
/// Settings default, each only when the target account and folder have it (otherwise none, and
/// the notice).
fn resolve_agent(
    roots: &Roots,
    config: &claude_switch_core::Config,
    account: &str,
    session: &Session,
    explicit: Option<&str>,
) -> (Option<String>, Option<String>) {
    let own = claude_switch_core::sessions::agent_setting(&session.file);
    let Ok(target) = claude_switch_core::account(config, account) else { return (explicit.map(str::to_owned), None) };
    let found = || crate::compact_dialog::agents::discover(roots, target, &session.cwd, || false);
    crate::compact_dialog::agents::pick(
        explicit,
        own.as_deref(),
        config.compact.default_agent.as_deref(),
        found,
        &target.name,
    )
}

/// Saves the handover that a window is to open, marked as not opened yet: the window that opens it
/// takes the mark over and settles it on delivery. The mark must not look like that of a window that
/// still delivers it, so this process gives up its hold at once.
fn keep_for_window(roots: &Roots, id: &str, text: &str) -> Result<std::path::PathBuf, String> {
    let file = compact::save_unopened(roots, id, text).map_err(|e| format!("Could not keep the handover: {e}"))?;
    compact::release_owner(roots);
    Ok(file)
}

fn print(roots: &Roots, id: &str, text: &str, save: bool, mut out: impl Write) -> Result<(), String> {
    if save {
        compact::save(roots, id, text).map_err(|e| format!("Could not keep the handover: {e}"))?;
    }
    out.write_all(text.as_bytes()).map_err(|e| format!("Could not write stdout: {e}"))
}

pub fn entry(args: impl Iterator<Item = String>) -> i32 {
    let mut args = args.peekable();
    if args.next_if(|word| word == background::JOB_FLAG).is_some() {
        return background::run_job(args);
    }
    match parse(args) {
        Ok(options) if options.background => match background::start(options) {
            Ok(line) => {
                eprintln!("{line}");
                0
            }
            Err(e) => {
                eprintln!("claude-switch compact: {e}");
                1
            }
        },
        Ok(options) => match run(options) {
            Ok(_) => 0,
            Err(e) => {
                eprintln!("claude-switch compact: {}", e.message);
                1
            }
        },
        Err(e) => {
            eprintln!("claude-switch compact: {e}\n{USAGE}");
            2
        }
    }
}

pub struct Handoff {
    id: String,
    account: String,
    file: String,
    agent: Option<String>,
    name: Option<String>,
    /// `--as` was given: continue only in a tab of that account, else open a new tab.
    explicit_account: bool,
    /// The transcript's length when the handover was made (`compact::Handover::basis`); without
    /// it the window never continues in place.
    basis: Option<u64>,
    /// Asked for from inside a Claude Code session (`/switch-compact`, Chat's Handover chip),
    /// not typed by hand: the skill's own records after its summary do not keep the original.
    skill: bool,
}

/// The request's first line. After an update the command line (Claude Code runs the installed
/// `claude-switch.exe`) can be a newer version than a window still open: a request is acted on
/// only when its version is this one, so raise it whenever the request, or anything the window
/// reads of what the command wrote, changes meaning (`version_refused` says why another is not).
/// Lightweight probe sent to the running window before running the summary writer, so a
/// `SameSession` tab compacts immediately without wasting a summary or failing on writer setup.
#[derive(Debug, PartialEq, Eq)]
pub struct CompactProbe {
    pub id: String,
    pub account: String,
    pub explicit_account: bool,
    pub skill: bool,
}

const REQUEST_VERSION: &str = "claude-switch-handover-4";
const COMPACT_VERSION: &str = "claude-switch-handover-compact-1";
/// What every version of the request and of the notices starts with (`background.rs`).
const PROTOCOL: &str = "claude-switch-handover-";
/// A request of a newer version: the window is the older one.
pub(crate) const NEWER_VERSION: &str = "This came from a newer version of Claude Switch: it was updated while this \
     window was open. Close and reopen Claude Switch (or choose Restart to update), then try again; a handover it \
     saved is offered when Claude Switch starts again.";
/// A request of an older version: a command, or a background handover, started before the update.
pub(crate) const OLDER_VERSION: &str = "This came from an older version of Claude Switch, such as a handover started \
     before Claude Switch was updated. Run it again; a handover it saved is offered when Claude Switch starts again.";

/// A request whose version is not a number: which way it is cannot be told.
pub(crate) const UNKNOWN_VERSION: &str = "This came from a version of Claude Switch this window does not recognise. \
     Run it again; if it is refused again, close and reopen Claude Switch. A handover it saved is offered when Claude \
     Switch starts again.";

/// Why a first line of the protocol that is not one this window reads is refused: by whether it
/// is older or newer than this window's version of the same kind (a kind it does not know is
/// newer). One whose version is not a number says neither.
fn version_refused(first: &str) -> &'static str {
    let known = [REQUEST_VERSION, COMPACT_VERSION, background::FAILED_VERSION, background::NOTE_VERSION];
    let number = |line: &str| {
        let (kind, n) = line.rsplit_once('-')?;
        let digits = !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
        Some((kind.to_owned(), if digits { n.parse::<u32>().ok()? } else { return None }))
    };
    let Some((kind, theirs)) = number(first) else { return UNKNOWN_VERSION };
    let older = known.iter().filter_map(|line| number(line)).any(|(own_kind, own)| own_kind == kind && theirs < own);
    if older { OLDER_VERSION } else { NEWER_VERSION }
}

pub fn encode_compact_probe(probe: &CompactProbe) -> Result<Vec<u8>, String> {
    window::words(&probe.id, &probe.account, "compact", None)?;
    let lines = [
        COMPACT_VERSION,
        &probe.id,
        &probe.account,
        if probe.explicit_account { "as" } else { "-" },
        if probe.skill { "skill" } else { "-" },
    ];
    let bytes = lines.join("\n").into_bytes();
    if bytes.len() > handover_pipe::MAX_REQUEST {
        return Err("The handover request is too long.".into());
    }
    Ok(bytes)
}

/// `None` when `bytes` is not a compact-in-place probe; otherwise the validated probe.
pub fn decode_compact_probe(bytes: &[u8]) -> Option<Result<CompactProbe, String>> {
    let prefix = format!("{COMPACT_VERSION}\n");
    if !bytes.starts_with(prefix.as_bytes()) {
        return None;
    }
    let invalid = "Invalid handover request.";
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(_) => return Some(Err(invalid.into())),
    };
    let lines: Vec<&str> = text.split('\n').collect();
    let [version, id, account, explicit, skill] = lines[..] else {
        return Some(Err(invalid.into()));
    };
    if version != COMPACT_VERSION || !matches!(explicit, "as" | "-") || !matches!(skill, "skill" | "-") {
        return Some(Err(invalid.into()));
    }
    if let Err(e) = window::words(id, account, "compact", None) {
        return Some(Err(e));
    }
    Some(Ok(CompactProbe {
        id: id.into(),
        account: account.into(),
        explicit_account: explicit == "as",
        skill: skill == "skill",
    }))
}

/// The running window's request: the same validated words as the window arguments, one a line.
pub fn encode_request(request: &Handoff) -> Result<Vec<u8>, String> {
    window::words(&request.id, &request.account, &request.file, request.agent.as_deref())?;
    let name = request.name.as_deref().map(names::encode).transpose()?;
    let lines = [
        REQUEST_VERSION,
        &request.id,
        &request.account,
        &request.file,
        request.agent.as_deref().unwrap_or("-"),
        name.as_deref().unwrap_or("-"),
        if request.explicit_account { "as" } else { "-" },
        &request.basis.map_or_else(|| "-".to_owned(), |n| n.to_string()),
        if request.skill { "skill" } else { "-" },
    ];
    let bytes = lines.join("\n").into_bytes();
    if bytes.len() > handover_pipe::MAX_REQUEST {
        return Err("The handover request is too long.".into());
    }
    Ok(bytes)
}

/// Revalidates everything: the sender is the same user, but not trusted to have checked.
pub fn decode_request(bytes: &[u8]) -> Result<Handoff, String> {
    let invalid = "Invalid handover request.";
    let text = std::str::from_utf8(bytes).map_err(|_| invalid)?;
    let lines: Vec<&str> = text.split('\n').collect();
    if lines[0] != REQUEST_VERSION && lines[0].starts_with(PROTOCOL) && lines[0].len() <= 64 {
        return Err(version_refused(lines[0]).into());
    }
    let [version, id, account, file, agent, name, explicit, basis, skill] = lines[..] else {
        return Err(invalid.into());
    };
    if version != REQUEST_VERSION || !matches!(explicit, "as" | "-") || !matches!(skill, "skill" | "-") {
        return Err(invalid.into());
    }
    let basis = match basis {
        "-" => None,
        n if !n.is_empty() && n.len() <= 20 && n.bytes().all(|b| b.is_ascii_digit()) => {
            Some(n.parse::<u64>().map_err(|_| invalid)?)
        }
        _ => return Err(invalid.into()),
    };
    let agent = (agent != "-").then(|| agent.to_owned());
    window::words(id, account, file, agent.as_deref())?;
    let name = (name != "-").then(|| names::decode(name)).transpose()?;
    Ok(Handoff {
        id: id.into(),
        account: account.into(),
        file: file.into(),
        agent,
        name,
        explicit_account: explicit == "as",
        basis,
        skill: skill == "skill",
    })
}

/// Only app-owned handovers are accepted by the window handoff, never a caller-selected file path.
/// A requested handover with everything read from disk (off the UI thread), before the window
/// decides whether it continues in place or in a new tab.
pub struct Loaded {
    pub session: Session,
    pub from: String,
    pub name: String,
    pub text: String,
    pub file: std::path::PathBuf,
    pub account: String,
    pub explicit_account: bool,
    pub basis: Option<u64>,
    /// See [`Handoff::skill`].
    pub skill: bool,
    pub(crate) agent: Option<String>,
    pub(crate) marks: Option<Marks>,
}

impl Loaded {
    pub fn new_tab_with_program(
        self,
        roots: &Roots,
        config: &claude_switch_core::Config,
        program: std::path::PathBuf,
    ) -> Result<compact_open::NewHandover, String> {
        let Loaded { session, from, name, text, file, account, agent, marks, .. } = self;
        let request = compact_open::prepare_with_program(
            roots,
            config,
            &session,
            (from, &name),
            &account,
            &text,
            &file,
            program,
        )?
        .with_agent(agent.as_deref())?;
        Ok(match marks {
            Some(marks) => request.expecting_marks(marks),
            None => request,
        })
    }
}

pub fn handoff(roots: &Roots, args: Handoff) -> Result<compact_open::NewHandover, String> {
    let config = config::load(roots);
    crate::cc_update::own::follow(Some(crate::cc_update::own::Own::at(roots)), config.updates.own_copy);
    let program = crate::run::native_program_worker(Path::new("claude")).map_err(|e| e.to_string())?;
    load(roots, args)?.new_tab_with_program(roots, &config, program)
}

pub fn load(roots: &Roots, args: Handoff) -> Result<Loaded, String> {
    let Handoff { id, account, file, agent, name, explicit_account, basis, skill } = args;
    let config = config::load(roots);
    let file = compact::list(roots, &id)
        .map_err(|_| "Could not list saved handovers.")?
        .into_iter()
        .find(|p| p.file_name().is_some_and(|n| n == file.as_str()))
        .ok_or("The saved handover was not found.")?;
    let sessions = sessions::scan(roots, &config);
    let mut session = sessions.iter().find(|s| s.id == id).ok_or("The original session was not found.")?.clone();
    if session.is_native() {
        let (file, folder) = crate::native_chat_tab::resolve_native_file_and_folder(roots, &id, &session.cwd)?;
        session.file = file;
        session.cwd = folder;
    }
    let marks = Marks::load(roots).map_err(|e| e.to_string())?;
    if !session.is_native()
        && let Some(moved) = marks.folder(&session.id)
    {
        session.cwd = std::path::PathBuf::from(moved);
    }
    let from = names::displayed(&marks, &session).to_owned();
    let automatic = name.is_none();
    let name = name.unwrap_or_else(|| names::suggest(&from));
    let text = std::fs::read_to_string(&file).map_err(|_| "Could not read the saved handover.")?;
    Ok(Loaded {
        session,
        from,
        name,
        text,
        file,
        account,
        explicit_account,
        basis,
        skill,
        agent,
        marks: automatic.then_some(marks),
    })
}

pub fn window_args(mut args: impl Iterator<Item = String>) -> Result<(Handoff, String), String> {
    let invalid = "Invalid handover window arguments.";
    let (id, account, file, ack) = (
        args.next().ok_or(invalid)?,
        args.next().ok_or(invalid)?,
        args.next().ok_or(invalid)?,
        args.next().ok_or(invalid)?,
    );
    let mut agent = args.next();
    let name = if agent.as_deref().is_some_and(|word| word.starts_with("name=")) { agent.take() } else { args.next() };
    if args.next().is_some() || !window::valid_ack(&ack) {
        return Err(invalid.into());
    }
    window::words(&id, &account, &file, agent.as_deref())?;
    let name = name.map(|word| names::decode(word.strip_prefix("name=").ok_or(invalid)?)).transpose()?;
    Ok((Handoff { id, account, file, agent, name, explicit_account: false, basis: None, skill: false }, ack))
}

/// The window started for a handover gives it to a Switch that started meanwhile, rather than
/// becoming a second one. True when that window answered (the answer is acknowledged).
pub fn forward_to_running(request: &Handoff, ack: &str) -> bool {
    let Ok(payload) = encode_request(request) else { return false };
    match handover_pipe::send(&payload) {
        handover_pipe::Sent::NotRunning => false,
        handover_pipe::Sent::Answered(result) => {
            if let Err(e) = &result {
                eprintln!("claude-switch compact: {e}");
            }
            acknowledge(ack, result.is_ok());
            true
        }
        handover_pipe::Sent::Shown(e) | handover_pipe::Sent::NoAnswer(e) => {
            eprintln!("claude-switch compact: {e}");
            acknowledge(ack, false);
            true
        }
    }
}

pub(crate) fn acknowledge(key: &str, opened: bool) {
    window::acknowledge(key, opened);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn a_handover_for_a_window_is_marked_unopened_until_that_window_delivers_it() {
        let scratch = crate::testing::Scratch::new("cs-cli-open-mark");
        let roots = Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        let file = keep_for_window(&roots, "session", "the handover").unwrap();
        // Offered at the next start, and free for the window to take over while this process waits.
        assert_eq!(compact::unopened_left(&roots).unwrap(), [("session".to_owned(), file.clone())]);
        compact::mark_unopened(&roots, &file).unwrap();
        compact::settle_opened(&roots, &file).unwrap();
        assert!(compact::unopened(&roots).unwrap().is_empty() && file.is_file());
        compact::release_owner(&roots);
    }

    /// Release review of 0.1.17, 3: a Claude-written summary from the skill runs on the account
    /// of the session's tab (its `CLAUDE_CONFIG_DIR`), not on Switch's current account.
    #[test]
    fn the_skill_writes_with_the_account_its_tab_runs_as() {
        let config = crate::demo::config();
        let other = config.accounts.iter().find(|a| a.slug != config.current).expect("two accounts");
        let dir = other.cli_dir.to_string_lossy().to_uppercase() + "\\";
        let file = Path::new("C:/x/projects/p/s.jsonl");
        assert_eq!(runs_as(&config, Some(Path::new(&dir)), None, file).as_deref(), Some(other.slug.as_str()));
        assert_eq!(runs_as(&config, None, None, file), None, "typed by hand, no variable: the account it opens as");
        assert_eq!(runs_as(&config, Some(Path::new("C:/elsewhere")), None, file), None);
        // Release review 2, 4: from inside Claude Code in a first-account tab (no variable), the
        // first account, when the transcript lies in its folder.
        let first = config.accounts.iter().find(|a| a.slug != other.slug).unwrap();
        let inside = first.cli_dir.join("projects").join("p").join("s.jsonl");
        assert_eq!(runs_as(&config, None, Some(&first.cli_dir), &inside).as_deref(), Some(first.slug.as_str()));
        assert_eq!(runs_as(&config, None, Some(&first.cli_dir), file), None, "a transcript elsewhere");
        let accounts = claude_switch_core::helpers::writer_accounts(
            &config,
            runs_as(&config, Some(&other.cli_dir), None, file).as_deref(),
            &config.current,
        );
        assert_eq!(accounts[0].slug, other.slug, "the tab's account first");
    }

    #[test]
    fn cli_name_is_optional_only_for_open_and_validated_before_runtime() {
        let parse = |args: &[&str]| super::parse(args.iter().map(|arg| arg.to_string()));
        assert_eq!(parse(&["--session", "latest", "--open"]).unwrap().name, None);
        let name = "Résumé & \"notes\" 😺";
        assert_eq!(parse(&["--session", "latest", "--name", name, "--open"]).unwrap().name.as_deref(), Some(name));
        assert_eq!(
            parse(&["--session", "latest", "--open", "--name=--not-a-flag"]).unwrap().name.as_deref(),
            Some("--not-a-flag")
        );
        for bad in ["", "  ", "ends\n", "a\0b", "a\u{2028}b", &"😺".repeat(101)] {
            assert!(parse(&["--session", "latest", "--open", "--name", bad]).is_err(), "{bad:?}");
        }
        assert!(parse(&["--session", "latest", "--name", "Review"]).is_err());
        assert!(parse(&["--session", "latest", "--open", "--name", "--save"]).is_err());
        assert!(parse(&["--session", "latest", "--open", "--name=one", "--name", "two"]).is_err());
    }

    #[test]
    fn running_window_request_round_trips_validated_words_only() {
        let id = "5eed3dde-1c2d-4e5f-8a9b-000000033232";
        let make = |agent: Option<&str>, name: Option<&str>| Handoff {
            id: id.into(),
            account: "work".into(),
            file: "handover-001.md".into(),
            agent: agent.map(str::to_owned),
            name: name.map(str::to_owned),
            explicit_account: agent.is_some(),
            basis: agent.map(|_| 1234),
            skill: agent.is_some(),
        };
        for (agent, name) in [(None, None), (Some("plugin:review"), Some("Dev's \"notes\" & $env:PATH 😺"))] {
            let bytes = encode_request(&make(agent, name)).unwrap();
            let back = decode_request(&bytes).unwrap();
            assert_eq!((back.id.as_str(), back.account.as_str(), back.file.as_str()), (id, "work", "handover-001.md"));
            assert_eq!(back.agent.as_deref(), agent);
            assert_eq!(back.name.as_deref(), name);
            assert_eq!(back.explicit_account, agent.is_some());
            assert_eq!(back.basis, agent.map(|_| 1234));
            assert_eq!(back.skill, agent.is_some(), "the skill's own request is told from a typed one");
        }
        assert!(encode_request(&make(Some("bad agent"), None)).is_err());
        assert!(encode_request(&make(None, Some("two\nlines"))).is_err());
        let good = String::from_utf8(encode_request(&make(None, None)).unwrap()).unwrap();
        for bad in [
            good.replace("claude-switch-handover-4", "claude-switch-handover-3"),
            format!(
                "{}
12a",
                good.strip_suffix(
                    "
-"
                )
                .unwrap()
            ),
            format!(
                "{}
",
                good.strip_suffix("-").unwrap()
            ),
            format!(
                "{}
{}",
                good.strip_suffix(
                    "
-"
                )
                .unwrap(),
                "9".repeat(21)
            ),
            good.replace("\n-\n-\n-", "\n-\n-\nyes"),
            good.replace("handover-001.md", "..\\other.md"),
            good.replace("work", "work & calc"),
            format!("{good}\nextra"),
            good.replace(id, "not-a-uuid"),
            good.replace("\n-\n-", "\n--help\n-"),
            good.replace("\n-\n-", "\n-\nzz"),
            good.replace('\n', "\r\n"),
            String::new(),
        ] {
            assert!(decode_request(bad.as_bytes()).is_err(), "{bad:?}");
        }
        assert!(decode_request(b"\xff").is_err());
        // A request or notice of another version is refused and says which way: newer (the command
        // line updated while this window stayed open) or older (started before the update); a
        // kind this window does not know is newer. Anything else that is not one is only invalid.
        for (other, why) in [
            (good.replacen(REQUEST_VERSION, "claude-switch-handover-5", 1), NEWER_VERSION),
            (good.replacen(REQUEST_VERSION, "claude-switch-handover-3", 1), OLDER_VERSION),
            (format!("{good}\nextra").replacen(REQUEST_VERSION, "claude-switch-handover-5", 1), NEWER_VERSION),
            ("claude-switch-handover-failed-2\nIt did not work.".to_owned(), NEWER_VERSION),
            ("claude-switch-handover-note-0\nOpened.".to_owned(), OLDER_VERSION),
            ("claude-switch-handover-later-1\nx".to_owned(), NEWER_VERSION),
            // A version that is not a number says neither.
            ("claude-switch-handover-x\nx".to_owned(), UNKNOWN_VERSION),
            ("claude-switch-handover-4x\nx".to_owned(), UNKNOWN_VERSION),
            ("claude-switch-handover-+4\nx".to_owned(), UNKNOWN_VERSION),
            ("claude-switch-handover-\nx".to_owned(), UNKNOWN_VERSION),
            ("claude-switch-handover-99999999999\nx".to_owned(), UNKNOWN_VERSION),
            ("claude-switch-handover-later-x\nx".to_owned(), UNKNOWN_VERSION),
        ] {
            assert_eq!(decode_request(other.as_bytes()).err().as_deref(), Some(why), "{other:?}");
        }
        assert!(OLDER_VERSION.contains("older") && NEWER_VERSION.contains("newer"));
        assert!(!UNKNOWN_VERSION.contains("older") && !UNKNOWN_VERSION.contains("newer"));
        for invalid in [good.replacen(REQUEST_VERSION, "other-protocol-3", 1), "claude-switch-handover".to_owned()] {
            assert_eq!(
                decode_request(invalid.as_bytes()).err().as_deref(),
                Some("Invalid handover request."),
                "{invalid:?}"
            );
        }
    }

    #[test]
    fn print_writes_only_stdout_unless_save_is_explicit() {
        let scratch = crate::testing::Scratch::new("cs-review3-print");
        let root = scratch.to_path_buf();
        std::fs::create_dir(&root).unwrap();
        let roots = Roots { home: root.clone(), appdata: root.clone() };
        let mut out = Vec::new();
        let options = parse("--session session-1 --print".split_whitespace().map(str::to_owned)).unwrap();
        print(&roots, &options.session, "edited output", options.save, &mut out).unwrap();
        assert_eq!(out, b"edited output");
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
        let options = parse("--session session-1 --print --save".split_whitespace().map(str::to_owned)).unwrap();
        print(&roots, &options.session, "edited output", options.save, io::sink()).unwrap();
        let files = compact::list(&roots, &options.session).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(std::fs::read_to_string(&files[0]).unwrap(), "edited output");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_ambiguous_modes_and_missing_values() {
        let parse = |values: &str| super::parse(values.split_whitespace().map(str::to_owned));
        assert!(parse("--session latest --open --print").is_err());
        assert!(parse("--session latest --focus-file --open").is_err());
        assert!(parse("--session latest --model a/b --model c/d").is_err());
        assert!(parse("--session latest --open").unwrap().open);
        assert!(!parse("--session latest").unwrap().open);
    }

    /// Owner, 2026-12-04: `compact --open` keeps the agent the session ran as, before the Settings
    /// default; a target without it starts plain Claude with the notice; `--agent` wins.
    #[test]
    fn open_keeps_the_sessions_agent_when_the_target_has_it() {
        use crate::compact_dialog::agents::Agent;
        let has = |names: &[&str]| {
            let names: Vec<Agent> =
                names.iter().map(|n| Agent { name: (*n).to_owned(), description: String::new() }).collect();
            move || names
        };
        let pick =
            |explicit, own, default, found| crate::compact_dialog::agents::pick(explicit, own, default, found, "Work");
        assert_eq!(pick(None, Some("rev"), Some("set"), has(&["rev", "set"])), (Some("rev".into()), None));
        let (agent, notice) = pick(None, Some("rev"), Some("set"), has(&["set"]));
        assert_eq!(agent, None);
        assert!(notice.unwrap().contains("ran as the agent “rev”"));
        assert_eq!(pick(None, None, Some("set"), has(&["set"])), (Some("set".into()), None));
        assert_eq!(pick(Some("x"), Some("rev"), None, has(&[])), (Some("x".into()), None));
        assert_eq!(pick(None, None, None, has(&[])), (None, None));
    }

    #[test]
    fn agent_is_only_for_open_and_validated_before_any_runtime_work() {
        let parse = |values: &[&str]| super::parse(values.iter().map(|word| word.to_string()));
        for name in ["", "--help", "plugin::agent", "agent;other", "two words", "ş", &"x".repeat(129)] {
            assert!(parse(&["--session", "latest", "--open", "--agent", name]).is_err(), "{name:?}");
        }
        assert!(parse(&["--session", "latest", "--agent"]).is_err());
        assert!(parse(&["--session", "latest", "--print", "--agent", "review"]).is_err());
        assert!(parse(&["--session", "latest", "--open", "--agent", "review", "--agent", "other"]).is_err());
        let opts = parse(&["--session", "latest", "--agent", "plugin:nested:agent_2", "--open"]).unwrap();
        let mut prefs = compact::Preferences::default();
        assert_eq!(prefs.agent_for(None), None);
        prefs.set_default_agent("review").unwrap();
        assert_eq!(prefs.agent_for(None), Some("review"));
        assert_eq!(prefs.agent_for(opts.agent.as_deref()), Some("plugin:nested:agent_2"));
    }

    #[test]
    fn latest_uses_transcript_time_not_desktop_activity_and_honors_folder() {
        let make = |id: &str, cwd: &str, transcript_ms, last_active_ms| Session {
            id: id.into(),
            kind: claude_switch_core::SessionKind::Claude,
            cwd: PathBuf::from(cwd),
            transcript_ms,
            last_active_ms,
            title: id.into(),
            named: false,
            last_prompt: String::new(),
            grouping: Default::default(),
            turn_ended: false,
            code_mode: false,
            answered: false,
            branch: None,
            bytes: 0,
            last_app: claude_switch_core::App::Cli,
            desktop_id: None,
            desktop_account: None,
            archived: false,
            worker: false,
            file: PathBuf::new(),
            owner_uuid: None,
            model: None,
            endpoint: None,
            endpoint_id: None,
        };
        let all = [make("a", "C:/Work", 3, 100), make("b", "c:/work/", 4, 4), make("c", "C:/Other", 10, 10)];
        assert_eq!(find(&all, "latest", Some(Path::new("C:\\Work"))).unwrap().id, "b");
        assert!(find(&all, "c", Some(Path::new("C:\\Work"))).is_none());

        // B22: implicit `--session latest` stays Claude-only even when a newer native session
        // exists in the same folder; explicit native ID selection works and honors moved folders.
        let mut native = make("ses_newer_native", "C:/Work", 999, 999);
        native.kind = claude_switch_core::SessionKind::Native;
        let mut mixed = vec![make("claude_old", "C:/Work", 50, 50), native];
        assert_eq!(
            find(&mixed, "latest", Some(Path::new("C:\\Work"))).unwrap().id,
            "claude_old",
            "implicit latest must never select a native session"
        );
        assert_eq!(
            find(&mixed, "ses_newer_native", Some(Path::new("C:\\Work"))).unwrap().id,
            "ses_newer_native",
            "explicit native session id is still selectable"
        );
        let mut marks = Marks::default();
        assert!(marks.move_native(
            "ses_newer_native",
            Path::new("C:/Work/ses_newer_native.jsonl"),
            Path::new("C:/Work"),
            Path::new("C:/Moved")
        ));
        apply_effective_folders(&mut mixed, &marks);
        assert!(find(&mixed, "ses_newer_native", Some(Path::new("C:\\Work"))).is_none());
        assert_eq!(
            find(&mixed, "ses_newer_native", Some(Path::new("C:\\Moved"))).unwrap().cwd,
            PathBuf::from("C:/Moved")
        );
    }

    #[test]
    fn without_as_an_account_with_only_paid_extra_usage_left_is_not_taken() {
        use claude_switch_core::usage::{Cache, Limit, Reading};
        let config = crate::demo::config();
        let own = config.accounts.iter().find(|a| a.slug != config.current).unwrap().slug.clone();
        let reading = |used, extra| Reading {
            read_at: 1000,
            limits: vec![Limit::legacy("seven_day", used, Some(100))],
            breakdown: Vec::new(),
            extra,
        };
        let pick = |used, extra, runs_as: Option<&str>| {
            unnamed_account(&config, &Cache::from([(config.current.clone(), reading(used, extra))]), runs_as, 1000)
        };
        assert_eq!(pick(100.0, true, Some(&own)), Ok(own.clone()), "the account the session is on already");
        assert!(pick(100.0, true, None).unwrap_err().contains("only paid extra usage left"));
        for (used, extra) in [(99.0, true), (100.0, false)] {
            assert_eq!(pick(used, extra, Some(&own)), Ok(config.current.clone()));
        }
        assert_eq!(unnamed_account(&config, &Cache::new(), None, 1000), Ok(config.current.clone()));
    }

    #[test]
    fn a_named_account_writes_when_the_sessions_own_has_only_paid_extra_usage_left() {
        use claude_switch_core::usage::{Cache, Limit, Reading};
        let first = |used, extra, opens_as: &str| {
            let limits = vec![Limit::legacy("seven_day", used, Some(100))];
            let reading = Reading { read_at: 1000, limits, breakdown: Vec::new(), extra };
            writes_first(&Cache::from([("main".to_owned(), reading)]), Some("main"), opens_as, 1000)
        };
        assert_eq!(first(100.0, true, "work"), None);
        assert_eq!(first(100.0, true, "main"), Some("main"), "nobody named another one");
        assert_eq!(first(99.0, true, "work"), Some("main"), "its plan still pays");
    }

    #[test]
    fn compact_probe_round_trip_and_pipe_outcomes() {
        let probe = CompactProbe {
            id: "aaaaaaaa-0000-4000-8000-000000000001".into(),
            account: "main".into(),
            explicit_account: true,
            skill: true,
        };
        let bytes = encode_compact_probe(&probe).unwrap();
        assert_eq!(decode_compact_probe(&bytes).unwrap().unwrap(), probe);
        assert!(decode_compact_probe(b"claude-switch-handover-4\nfoo").is_none());
        assert_eq!(
            handover_pipe::read_reply(&handover_pipe::reply(&handover_pipe::Answer::Done(
                handover_pipe::Outcome::Compacting
            ))),
            handover_pipe::Sent::Answered(Ok(handover_pipe::Outcome::Compacting))
        );
        assert_eq!(
            handover_pipe::read_reply(&handover_pipe::reply(&handover_pipe::Answer::Done(
                handover_pipe::Outcome::UseSummary
            ))),
            handover_pipe::Sent::Answered(Ok(handover_pipe::Outcome::UseSummary))
        );
    }

    #[test]
    fn probe_fallback_only_allows_use_summary_or_not_running() {
        use handover_pipe::{Outcome, Sent};
        assert_eq!(interpret_probe_reply(Sent::Answered(Ok(Outcome::Compacting))).ok(), Some(true));
        assert_eq!(interpret_probe_reply(Sent::Answered(Ok(Outcome::UseSummary))).ok(), Some(false));
        assert_eq!(interpret_probe_reply(Sent::NotRunning).ok(), Some(false));
        // Uncertain or failed replies must NOT fall back to writing a summary.
        let no_answer = interpret_probe_reply(Sent::NoAnswer("timed out".into())).unwrap_err();
        assert!(!no_answer.shown && no_answer.message.contains("timed out"));
        let err = interpret_probe_reply(Sent::Answered(Err("unknown outcome".into()))).unwrap_err();
        assert!(!err.shown && err.message.contains("unknown outcome"));
        let shown = interpret_probe_reply(Sent::Shown("already continuing".into())).unwrap_err();
        assert!(shown.shown && shown.message.contains("already continuing"));
        assert!(interpret_probe_reply(Sent::Answered(Ok(Outcome::InPlace))).is_err());

        // Older Switch window refusing the new compact probe falls back to the summary path.
        assert_eq!(interpret_probe_reply(Sent::Shown(NEWER_VERSION.into())).ok(), Some(false));
        assert_eq!(interpret_probe_reply(Sent::Shown(UNKNOWN_VERSION.into())).ok(), Some(false));
        assert_eq!(interpret_probe_reply(Sent::Answered(Err(NEWER_VERSION.into()))).ok(), Some(false));
    }
}
