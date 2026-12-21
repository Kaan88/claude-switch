//! One new native Claude process, with a preallocated UUID for its transcript and provenance.
use crate::{
    compact_runner,
    source::Source,
    state::{AppState, Msg},
};
use claude_switch_core::marks::Marks;
use claude_switch_core::{App, Config, Launch, Roots, Session, accounts, compact, launch};
use std::io::Read as _;
use std::path::{Path, PathBuf};

pub(crate) mod names;

pub struct NewHandover {
    pub launch: Launch,
    pub id: String,
    pub account: String,
    pub from: String,
    pub parent: String,
    pub(crate) name: String,
    /// Where the new session's transcript will be: the pin moved to it names this file.
    pub(crate) pin_file: PathBuf,
    /// The kept handover note: stays marked unopened until the new transcript is confirmed.
    pub(crate) saved: Option<PathBuf>,
    pub(crate) expected_marks: Option<Marks>,
    /// The goal its document names and its first message (`goal::Handover`).
    pub handover: claude_switch_core::goal::Handover,
    /// The covered boundary of the source transcript when the summary was read; persisted with
    /// `handedOverTo` so periodic cleanup only removes originals whose coverage can be shown.
    pub coverage: Option<claude_switch_core::handed_over::Coverage>,
}

impl NewHandover {
    pub fn with_agent(mut self, agent: Option<&str>) -> Result<Self, String> {
        add_agent(&mut self.launch.args, agent)?;
        Ok(self)
    }

    pub fn expecting_marks(mut self, marks: Marks) -> Self {
        self.expected_marks = Some(marks);
        self
    }

    pub fn with_coverage(mut self, coverage: Option<claude_switch_core::handed_over::Coverage>) -> Self {
        self.coverage = coverage.map(|c| c.for_prompt(&self.handover.prompt));
        self
    }
}

fn add_name(args: &mut Vec<String>, name: &str) -> Result<String, String> {
    let name = names::validate(name)?.to_owned();
    let boundary = args.iter().position(|arg| arg == "--").ok_or("Missing first-prompt argument boundary.")?;
    // Bind the value to the option so even an option-looking title remains data.
    args.insert(boundary, format!("--name={name}"));
    Ok(name)
}

fn add_agent(args: &mut Vec<String>, agent: Option<&str>) -> Result<(), String> {
    if let Some(agent) = agent {
        let [flag, name] = launch::session_agent_args(agent).map_err(|e| e.to_string())?;
        let boundary = args.iter().position(|arg| arg == "--").ok_or("Missing first-prompt argument boundary.")?;
        args.splice(boundary..boundary, [flag.into(), name.into()]);
    }
    Ok(())
}

pub fn validate_prompt(text: &str) -> Result<(), String> {
    if text.trim().is_empty() || text.trim_start().starts_with(['/', '!']) {
        return Err("The first prompt must be nonempty text, not a slash or shell command.".into());
    }
    if text.chars().any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t')) {
        return Err("The handover contains an unsupported control character.".into());
    }
    Ok(())
}

pub fn uses_file(text: &str) -> bool {
    // Allow for Windows quoting and the rest of the command line.
    text.encode_utf16().count() > 15_000
}

/// Whether `path` is one of the session's kept handovers and holds exactly `text` (reads at most
/// one byte more than `text`).
fn holds(roots: &Roots, id: &str, path: &Path, text: &str) -> bool {
    if !compact::list(roots, id).is_ok_and(|files| files.iter().any(|f| f == path)) {
        return false;
    }
    let Ok(file) = std::fs::File::open(path) else { return false };
    let mut bytes = Vec::new();
    file.take(text.len() as u64 + 1).read_to_end(&mut bytes).is_ok() && bytes == text.as_bytes()
}

pub fn keep(roots: &Roots, id: &str, text: &str, previous: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(path) = previous.filter(|path| holds(roots, id, path, text)) {
        return Ok(path.to_owned());
    }
    compact::save(roots, id, text).map_err(|e| format!("Could not keep the handover: {e}"))
}

/// [`keep`] for a handover about to be opened by a call that can fail later (the shell's): the
/// exact text is saved marked as not yet opened, so a failure leaves it offered at the next
/// start. When replacing an earlier revision of the same review, the new mark covers every
/// earlier revision of that review and retires their marks under one lock. The caller settles it
/// on success.
pub fn keep_unopened(roots: &Roots, id: &str, text: &str, previous: Option<&Path>) -> Result<PathBuf, String> {
    match previous.filter(|path| holds(roots, id, path, text)) {
        Some(path) => {
            compact::mark_unopened(roots, path).map_err(|e| format!("Could not keep the handover: {e}"))?;
            Ok(path.to_owned())
        }
        None => match previous {
            Some(older) => compact::save_unopened_replacing(roots, id, text, older),
            None => compact::save_unopened(roots, id, text),
        }
        .map_err(|e| format!("Could not keep the handover: {e}")),
    }
}

/// A new handover process's own arguments: its session ID and its first message; when that
/// message asks Claude to read the saved file, permission to read exactly that file, which lies
/// outside the project folder (Claude Code 2.1.332 asks first otherwise, in manual mode).
pub(crate) fn first_args(id: &str, text: &str, saved: &Path) -> Result<Vec<String>, String> {
    let mut args = vec!["--session-id".into(), id.into()];
    if uses_file(text) {
        let path = std::path::absolute(saved).map_err(|_| "Could not resolve the absolute handover path.")?;
        args.extend(read_rule(&path).map(|rule| format!("--allowedTools={rule}")));
    }
    args.extend(["--".into(), first_prompt(text, saved)?]);
    Ok(args)
}

/// Claude Code's permission rule for reading exactly `path` (`Read(//c/Users/…/file.md)`, the
/// form it writes such paths in; `Read(//home/…/file.md)` on Unix), or `None` for a path the rule
/// could not name exactly: not a drive path (on Unix, not absolute), or with a character a rule
/// gives a meaning (`*`, brackets, quotes). The handover then waits for the question, which
/// Chat's card answers.
pub(crate) fn read_rule(path: &Path) -> Option<String> {
    let path = path.to_str()?;
    let special = |c: char| "*?[](){}\"'`,".contains(c) || c.is_control();
    // Elsewhere an absolute path is the rule's `//` and the path after its first `/`.
    if cfg!(not(windows)) {
        return (path.starts_with('/') && !path.chars().any(special)).then(|| format!("Read(/{path})"));
    }
    // A verbatim drive path (`\\?\C:\…`) names the same file.
    let path = path.strip_prefix(r"\\?\").filter(|rest| !rest.starts_with("UNC")).unwrap_or(path);
    let (drive, rest) = path.split_once(':')?;
    let drive = drive.chars().next().filter(|c| c.is_ascii_alphabetic() && drive.len() == 1)?;
    if !rest.starts_with(['\\', '/']) || rest.chars().any(special) {
        return None;
    }
    Some(format!("Read(//{}{})", drive.to_ascii_lowercase(), rest.replace('\\', "/")))
}

/// A handover continued in place is pasted on the running session's input, where no command-line
/// limit applies: Claude Code shows a long paste as its marker. Only a handover above this goes
/// by its file, which the running session has no rule to read (it asks first in manual mode).
const IN_PLACE_INLINE: usize = 100_000;

pub fn in_place_uses_file(text: &str) -> bool {
    text.encode_utf16().count() > IN_PLACE_INLINE
}

/// The first message of a session continued in place: the handover itself up to
/// `IN_PLACE_INLINE`, above it a request to read the saved file.
pub fn in_place_prompt(text: &str, saved: &Path) -> Result<String, String> {
    if in_place_uses_file(text) { first_prompt(text, saved) } else { validate_prompt(text).map(|()| text.into()) }
}

/// The first message: the handover itself, or above the command-line limit a request to read
/// the saved file.
pub fn first_prompt(text: &str, saved: &Path) -> Result<String, String> {
    validate_prompt(text)?;
    let prompt = if uses_file(text) {
        let path = std::path::absolute(saved).map_err(|_| "Could not resolve the absolute handover path.")?;
        let path = path
            .to_str()
            .filter(|s| !s.contains('"') && !s.chars().any(char::is_control))
            .ok_or("Could not represent the absolute handover path safely.")?;
        let prompt =
            format!("Read the handover file at \"{path}\" in full before doing anything else. Then continue from it.");
        if uses_file(&prompt) {
            return Err("The absolute handover path is too long to pass to Claude Code.".into());
        }
        prompt
    } else {
        text.into()
    };
    Ok(prompt)
}

pub(crate) fn session_id() -> Result<String, String> {
    let mut b = compact_runner::nonce()?;
    b[6] = b[6] & 0x0f | 0x40;
    b[8] = b[8] & 0x3f | 0x80;
    let mut out = String::with_capacity(36);
    for (i, b) in b.into_iter().enumerate() {
        use std::fmt::Write as _;
        if [4, 6, 8, 10].contains(&i) {
            out.push('-');
        }
        let _ = write!(out, "{b:02x}");
    }
    Ok(out)
}

fn selected_dir(config: &Config, account: &str) -> Result<PathBuf, String> {
    Ok(claude_switch_core::account(config, account).map_err(|e| e.to_string())?.cli_dir.clone())
}

#[allow(clippy::too_many_arguments)]
pub fn prepare_with_program(
    roots: &Roots,
    config: &Config,
    session: &Session,
    (from, name): (String, &str),
    account: &str,
    text: &str,
    saved: &Path,
    program: PathBuf,
) -> Result<NewHandover, String> {
    prepare_with(roots, config, session, (from, name), account, (text, saved), Ok(program))
}

/// [`prepare`] with the `claude` program found (or not) by the caller.
fn prepare_with(
    roots: &Roots,
    config: &Config,
    session: &Session,
    (from, name): (String, &str),
    account: &str,
    (text, saved): (&str, &Path),
    program: Result<PathBuf, &str>,
) -> Result<NewHandover, String> {
    prepare_checked(roots, config, session, (from, name), account, (text, saved), program, true, |selected| {
        if accounts::status(roots, selected).cli_logged_in {
            Ok(())
        } else {
            Err(format!("Sign in to Claude Code as {} first.", selected.name))
        }
    })
}

fn prepare_in_window_ready(
    st: &AppState,
    session: &Session,
    names: (String, &str),
    account: &str,
    text: &str,
    saved: &Path,
    program: PathBuf,
) -> Result<NewHandover, String> {
    let roots = st.source.roots().ok_or("There is no Claude Code profile in the demo.")?;
    prepare_checked(roots, &st.config, session, names, account, (text, saved), Ok(program), false, |selected| {
        st.check_launch_login(selected, None).map_err(|e| e.to_string())
    })
}

#[allow(clippy::too_many_arguments)] // The prepared session and its program use the caller's login check.
fn prepare_checked(
    roots: &Roots,
    config: &Config,
    session: &Session,
    (from, name): (String, &str),
    account: &str,
    (text, saved): (&str, &Path),
    program: Result<PathBuf, &str>,
    run_sync: bool,
    check_login: impl FnOnce(&claude_switch_core::Account) -> Result<(), String>,
) -> Result<NewHandover, String> {
    let id = session_id()?;
    let pin_file = crate::view::handover_transcript(&selected_dir(config, account)?, &session.cwd, &id);
    let mut args = first_args(&id, text, saved)?;
    let name = add_name(&mut args, name)?;
    if !session.cwd.is_dir() {
        return Err("The original session folder is not available.".into());
    }
    let program = program?;
    let selected = claude_switch_core::account(config, account).map_err(|e| e.to_string())?;
    check_login(selected)?;
    // The account's new session, with the handover's program and arguments. Its environment stays
    // as the core made it: the account's folder and, for a linked account, where its memory is.
    let mut launch = if run_sync {
        launch::new_session(roots, config, account, App::Cli, &session.cwd)
    } else {
        launch::new_session_without_sync(roots, config, account, App::Cli, &session.cwd)
    }
    .map_err(|e| e.to_string())?;
    launch.program = program;
    launch.args = args;
    launch.label = name.clone();
    Ok(NewHandover {
        launch,
        id,
        account: account.into(),
        from,
        parent: session.id.clone(),
        name,
        pin_file,
        saved: Some(saved.to_path_buf()),
        expected_marks: None,
        handover: claude_switch_core::goal::Handover::new(text, first_prompt(text, saved)?),
        coverage: None,
    })
}

pub(crate) struct HandoverOpen {
    pub session: Session,
    pub names: (String, String),
    pub account: String,
    pub text: String,
    pub saved: PathBuf,
    pub agent: Option<String>,
    pub percent: Option<u8>,
    pub json_once: bool,
    pub delete_original: Option<(String, Option<crate::auto_handover::Stamp>)>,
    pub expected_marks: Option<Marks>,
    /// Covered byte length and `skill_tail` flag of the source transcript, captured into
    /// `handedOverCoverage` when the handover opens (including when deferred behind verification).
    pub coverage_basis: Option<(u64, bool)>,
}

impl AppState {
    fn snapshot_handover_chain(&self, parent: &str) -> claude_switch_core::rollover::Chain {
        self.tabs
            .by_any_session(parent, |_| true)
            .map(|t| t.auto.chain.carry(parent))
            .unwrap_or_else(|| claude_switch_core::rollover::Chain::following(parent))
    }

    pub(crate) fn open_handover_when_ready(
        &mut self,
        now: std::time::Instant,
        open: HandoverOpen,
    ) -> Result<(), String> {
        self.open_handover_when_ready_with_chain(now, open, None)
    }

    fn open_handover_when_ready_with_chain(
        &mut self,
        now: std::time::Instant,
        open: HandoverOpen,
        carried_chain: Option<claude_switch_core::rollover::Chain>,
    ) -> Result<(), String> {
        if let Source::Real(roots) = &self.source {
            compact::mark_unopened(roots, &open.saved)
                .map_err(|e| format!("Could not keep {} for recovery: {e}", open.saved.display()))?;
        }
        let carried_chain = carried_chain.or_else(|| Some(self.snapshot_handover_chain(&open.session.id)));
        let account = open.account.clone();
        if !self.launch_ready(Some(&account)) {
            let parent = open.session.id.clone();
            self.defer_for_launch(Some(&account), None, move |st, now| {
                if let Err(why) = st.open_handover_when_ready_with_chain(now, open, carried_chain) {
                    st.stopped_attempt(&parent, crate::handover_progress::Phase::Fresh, now, &why);
                    st.error("Could not open handover", why);
                }
            });
            return Ok(());
        }
        let program = match crate::cc_update::own::program_for_with_wake(
            Path::new("claude"),
            Some(Box::new(self.stream_wake())),
            None,
        ) {
            Some(Ok(program)) => program,
            Some(Err(e)) => {
                if let Some(probe) = crate::cc_update::own::verification_pending(&e) {
                    let parent = open.session.id.clone();
                    self.defer_for_verification(probe, move |st, now| {
                        if let Err(why) = st.open_handover_when_ready_with_chain(now, open, carried_chain) {
                            st.stopped_attempt(&parent, crate::handover_progress::Phase::Fresh, now, &why);
                            st.error("Could not open handover", why);
                        }
                    });
                    return Ok(());
                }
                return Err(format!("Could not start Claude Code in a terminal tab ({e})."));
            }
            None => PathBuf::from("claude"),
        };
        let mut request = prepare_in_window_ready(
            self,
            &open.session,
            (open.names.0.clone(), &open.names.1),
            &open.account,
            &open.text,
            &open.saved,
            program,
        )?
        .with_agent(open.agent.as_deref())?;
        if let Some(marks) = open.expected_marks {
            request = request.expecting_marks(marks);
        }
        if let Some((covered_bytes, skill_tail)) = open.coverage_basis {
            let coverage = self
                .compact
                .prepared_coverage
                .as_ref()
                .filter(|(id, cov)| id.eq_ignore_ascii_case(&open.session.id) && cov.covered_bytes == covered_bytes)
                .map(|(_, cov)| cov.with_successor(&request.id, skill_tail))
                .or_else(|| {
                    claude_switch_core::handed_over::Coverage::capture(
                        &open.session.file,
                        covered_bytes,
                        &request.id,
                        skill_tail,
                    )
                });
            request = request.with_coverage(coverage);
        }
        let id = request.id.clone();
        let opened = if open.json_once {
            let refused = self.json_once_refused();
            let mut result = Ok(());
            self.start_json_once(now, refused, |st| {
                result = st.open_handover_tab_inner(request, open.percent, carried_chain.clone());
                result.is_ok()
            });
            if let (Ok(()), Some(why)) = (&result, refused) {
                self.toast(format!("Not in JSON mode: {why}. The handover runs through the terminal."), now);
            }
            result
        } else {
            self.open_handover_tab_inner(request, open.percent, carried_chain)
        };
        opened?;
        if let Some((from_name, stamp)) = open.delete_original {
            if let Some(stamp) = stamp
                && let Some(job) = self.compact.launched.get_mut(&id)
            {
                job.delete = Some((from_name, stamp));
            } else {
                self.warn("The original session was kept", "Its transcript could not be checked.".into());
            }
        }
        Ok(())
    }

    pub fn open_handover_tab(&mut self, request: NewHandover) -> Result<(), String> {
        self.open_handover_tab_at(request, None)
    }

    pub(crate) fn open_handover_tab_at(&mut self, request: NewHandover, percent: Option<u8>) -> Result<(), String> {
        self.open_handover_tab_inner(request, percent, None)
    }

    fn open_handover_tab_inner(
        &mut self,
        mut request: NewHandover,
        percent: Option<u8>,
        carried_chain: Option<claude_switch_core::rollover::Chain>,
    ) -> Result<(), String> {
        if !self.profiles_ready(Some(&request.account)) {
            return Err(
                "The Claude Code profile is being refreshed. Try opening the handover again once it is ready.".into()
            );
        }
        let Source::Real(roots) = &self.source else { return Ok(()) };
        let roots = roots.clone();
        let roots = &roots;
        claude_switch_core::account(&self.config, &request.account).map_err(|e| e.to_string())?;
        if self.marks_read_only {
            return Err("Repair marks.json before starting a handover session.".into());
        }
        if request.expected_marks.as_ref().is_some_and(|marks| !marks.unchanged(roots)) {
            return Err("Session names changed while opening the handover. Refresh and try again.".into());
        }
        // Keep the exact saved note marked unopened until the new session's transcript is confirmed.
        if let Some(saved) = request.saved.as_deref() {
            compact::mark_unopened(roots, saved)
                .map_err(|e| format!("Could not keep {} for recovery: {e}", saved.display()))?;
        }
        if let Some(selected) = crate::cc_update::own::program_for_with_wake(
            &request.launch.program,
            Some(Box::new(self.stream_wake())),
            None,
        ) {
            match selected {
                Ok(program) => request.launch.program = program,
                Err(e) => {
                    if let Some(probe) = crate::cc_update::own::verification_pending(&e) {
                        let carried_chain =
                            carried_chain.or_else(|| Some(self.snapshot_handover_chain(&request.parent)));
                        self.defer_for_verification(probe, move |st, _now| {
                            if let Err(why) = st.open_handover_tab_inner(request, percent, carried_chain) {
                                st.error("Could not open handover", why);
                            }
                        });
                        return Ok(());
                    }
                    return Err(format!("Could not start Claude Code in a terminal tab ({e})."));
                }
            }
        }
        // The pin is judged as saved, not as this window last saw it: another window may have
        // pinned or unpinned the session since.
        self.refresh_marks()?;
        // Persist under the exact UUID, never infer it from file creation time.
        let old = self.marks.clone();
        let earlier = self.marks.handed_over_to(&request.parent).map(str::to_owned);
        let earlier_coverage = self.marks.handed_over_coverage(&request.parent);
        if !self.marks.set_handover_from(&request.id, &request.from)
            || !self.marks.set_parent(&request.id, &request.parent)
            || !self.marks.set_handover_launch_name(&request.id, &request.name, claude_switch_core::usage::now_ms())
            || !self.marks.set_handed_over_to(&request.parent, &request.id)
            || !self.marks.await_handover_pin(&request.id, &request.pin_file)
        {
            self.marks = old;
            return Err("Could not record the new session's provenance.".into());
        }
        match &request.coverage {
            Some(cov) => {
                let _ = self.marks.set_handed_over_coverage(&request.parent, cov);
            }
            None => self.marks.clear_handed_over_coverage(&request.parent),
        }
        if let Some(percent) = percent {
            self.marks.set_launch_percent(&request.id, percent);
        }
        // Reserve the links now. The pin stays on the original until a scan sees this transcript.
        if let Err(e) = self.marks.save(roots) {
            self.marks = old;
            return Err(e.to_string());
        }
        let result = self.open_tab(&request.launch, Some(&request.id), Some(&request.account));
        if let Ok(tab) = result {
            let source = self.tabs.by_any_session(&request.parent, |t| t.id != tab).map(|t| t.id);
            let carried_point = source.and_then(|s| self.tabs.get(s)).and_then(|t| t.auto.point);
            let carried_continue_in = source.and_then(|s| self.tabs.get(s)).and_then(|t| t.auto.continue_in);
            let carried_chain = carried_chain
                .or_else(|| source.and_then(|s| self.tabs.get(s)).map(|t| t.auto.chain.carry(&request.parent)))
                .unwrap_or_else(|| claude_switch_core::rollover::Chain::following(&request.parent));
            if let Some(source) = source {
                self.tabs.place_after(tab, source);
                if let Some(t) = self.tabs.get_mut(source) {
                    t.handover_card.take_if(|c| c.source == request.parent && c.failure.is_some());
                }
            }
            if let Some(t) = self.tabs.get_mut(tab) {
                if carried_point.is_some() {
                    t.auto.point = carried_point;
                }
                if carried_continue_in.is_some() {
                    t.auto.continue_in = carried_continue_in;
                }
                t.auto.chain = carried_chain;
            }
        }
        if let Ok(tab) = result {
            let expected_prompt = (!request.handover.prompt.is_empty())
                .then(|| claude_switch_core::handed_over::prompt_digest(&request.handover.prompt));
            let original_canonical = request.coverage.as_ref().map(|c| c.file.clone()).or_else(|| {
                self.by_id.get(&request.parent).and_then(|&i| std::fs::canonicalize(&self.sessions[i].file).ok())
            });
            let carried_goal = self
                .current_session_goal(&request.parent)
                .map(|text| CarriedGoal { source_goal_at_launch: text.clone(), text });
            self.compact.launched.insert(
                request.id.clone(),
                LaunchFollow {
                    tab,
                    parent: request.parent,
                    file: request.pin_file,
                    saved: request.saved,
                    goal: request.handover,
                    carried_goal,
                    delete: None,
                    earlier,
                    earlier_coverage,
                    expected_prompt,
                    original_canonical,
                    coverage: request.coverage,
                },
            );
        } else {
            self.undo_handover_tab(&request, &old, earlier.as_deref(), earlier_coverage.as_ref());
        }
        result.map(drop).map_err(|e| format!("Could not start Claude Code in a terminal tab ({e})."))
    }

    /// The new tab did not start: only what `open_handover_tab` added is taken back, each mark by
    /// itself (the save may have brought in another window's changes, which stay). `before` is
    /// the marks before the links were set, `earlier` the session `parent` was handed over to
    /// then.
    pub(crate) fn undo_handover_tab(
        &mut self,
        request: &NewHandover,
        before: &Marks,
        earlier: Option<&str>,
        earlier_coverage: Option<&claude_switch_core::handed_over::Coverage>,
    ) {
        // Remove the reservation for the new id. No pin was moved.
        self.marks.restore_entry(&request.id, before);
        // An earlier handover of the same session keeps its mark.
        match earlier {
            Some(to) => {
                let _ = self.marks.set_handed_over_to(&request.parent, to);
                match earlier_coverage {
                    Some(cov) => {
                        let _ = self.marks.set_handed_over_coverage(&request.parent, cov);
                    }
                    None => self.marks.clear_handed_over_coverage(&request.parent),
                }
            }
            None => self.marks.clear_handed_over_to(&request.parent),
        }
        // A failed save of the rollback is tried again, including at exit.
        self.marks_retries = crate::session_marks::MARKS_RETRIES + 1;
        self.save_marks();
        if let (Source::Real(roots), Some(saved)) = (&self.source, request.saved.as_deref()) {
            let _ = compact::mark_unopened(roots, saved);
        }
    }
}

/// Source goal snapshot captured when a handover launches so goal transfer happens ONLY on
/// verified delivery and never overwrites a newer goal edited on the source meanwhile (B14, B15).
#[derive(Clone, Debug)]
pub(crate) struct CarriedGoal {
    pub(crate) text: String,
    pub(crate) source_goal_at_launch: String,
}

/// Operations belonging to this launch, never replayed as a new prompt after a restart.
pub(crate) struct LaunchFollow {
    pub(crate) tab: u64,
    pub(crate) parent: String,
    file: PathBuf,
    /// The kept handover note, settled once the new transcript appears or re-marked on failure.
    pub(crate) saved: Option<PathBuf>,
    goal: claude_switch_core::goal::Handover,
    /// Goal snapshot to transfer on verified delivery (never cleared prematurely at launch).
    carried_goal: Option<CarriedGoal>,
    pub(crate) delete: Option<(String, crate::auto_handover::Stamp)>,
    /// The session `parent` was handed over to before this launch, put back if it never starts.
    earlier: Option<String>,
    earlier_coverage: Option<claude_switch_core::handed_over::Coverage>,
    /// SHA-256 prompt digest that must be proven delivered in `file` before settling or deleting.
    pub(crate) expected_prompt: Option<String>,
    /// Canonical path of the original transcript captured when the handover was prepared.
    original_canonical: Option<PathBuf>,
    /// Cryptographic coverage boundary captured for the original transcript.
    coverage: Option<claude_switch_core::handed_over::Coverage>,
}

/// A deferred original-session deletion waiting for the source tab/lock to release, carrying full
/// successor and coverage proof so every invariant is re-verified under lock before recycling.
#[derive(Clone, Debug)]
pub(crate) struct LeftDelete {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) stamp: crate::auto_handover::Stamp,
    pub(crate) original_canonical: Option<PathBuf>,
    pub(crate) coverage: Option<claude_switch_core::handed_over::Coverage>,
    pub(crate) successor_id: String,
    pub(crate) successor_file: PathBuf,
    pub(crate) expected_prompt_digest: Option<String>,
}

impl AppState {
    /// Current non-empty goal text of session `id` across open tabs and saved marks.
    pub(crate) fn current_session_goal(&self, id: &str) -> Option<String> {
        self.native_tab_of(id)
            .and_then(|t| self.native_goal(t.id))
            .filter(|g| !g.is_empty())
            .or_else(|| {
                self.tabs.list.iter().find_map(|t| {
                    t.goal.as_ref().filter(|g| g.session.eq_ignore_ascii_case(id)).map(|g| g.text.clone())
                })
            })
            .or_else(|| self.marks.goal(id).filter(|g| !g.is_empty()).map(str::to_owned))
    }

    /// Records provenance and tracks a handover opened in a native agent tab so pin moves, goal
    /// transfer, `handedOverTo` links, and "Delete the original session afterwards" wait until the
    /// exact handover prompt is proven delivered in the new native transcript on disk. Fails closed
    /// when marks cannot be refreshed or persisted so an untracked launch is never armed (B14, B15).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn track_native_handover(
        &mut self,
        tab: u64,
        new_id: String,
        pin_file: PathBuf,
        parent: &Session,
        from: &str,
        new_name: Option<&str>,
        text: &str,
        saved: Option<PathBuf>,
        delete: Option<(String, crate::auto_handover::Stamp)>,
        carried_goal: Option<CarriedGoal>,
    ) -> Result<(), String> {
        let Source::Real(roots) = &self.source else { return Ok(()) };
        let roots = roots.clone();
        if self.marks_read_only {
            return Err("Session marks are read-only; could not record handover provenance.".into());
        }
        self.refresh_marks()?;
        let old = self.marks.clone();
        let earlier = self.marks.handed_over_to(&parent.id).map(str::to_owned);
        let earlier_coverage = self.marks.handed_over_coverage(&parent.id);
        let ok = self.marks.set_handover_from(&new_id, from)
            && self.marks.set_parent(&new_id, &parent.id)
            && self.marks.set_handed_over_to(&parent.id, &new_id)
            && self.marks.await_handover_pin(&new_id, &pin_file);
        if !ok {
            self.marks = old;
            return Err("Could not record the new session's handover provenance.".into());
        }
        if let Some(name) = new_name.filter(|n| !n.trim().is_empty()) {
            self.marks.rename(&new_id, &pin_file, name);
        }
        let expected_prompt = (!text.is_empty()).then(|| claude_switch_core::handed_over::prompt_digest(text));
        let original_canonical = std::fs::canonicalize(&parent.file).ok();
        let coverage = delete.as_ref().and_then(|(_, stamp)| {
            let covered_bytes = stamp.covered_bytes();
            self.compact
                .prepared_coverage
                .as_ref()
                .filter(|(id, cov)| id.eq_ignore_ascii_case(&parent.id) && cov.covered_bytes == covered_bytes)
                .map(|(_, cov)| cov.with_successor(&new_id, false))
                .or_else(|| {
                    claude_switch_core::handed_over::Coverage::capture(&parent.file, covered_bytes, &new_id, false)
                })
                .map(|cov| cov.for_prompt(text))
        });
        if let Some(cov) = &coverage {
            let _ = self.marks.set_handed_over_coverage(&parent.id, cov);
        }
        if let Err(e) = self.marks.save(&roots) {
            self.marks = old;
            return Err(format!("Could not save handover provenance: {e}"));
        }
        self.compact.launched.insert(
            new_id,
            LaunchFollow {
                tab,
                parent: parent.id.clone(),
                file: pin_file,
                saved,
                goal: claude_switch_core::goal::Handover::new(text, text.to_owned()),
                carried_goal,
                delete,
                earlier,
                earlier_coverage,
                expected_prompt,
                original_canonical,
                coverage,
            },
        );
        Ok(())
    }

    pub(crate) fn finish_launched_handovers(&mut self) {
        let Source::Real(roots) = &self.source else { return };
        let roots = roots.clone();
        if self.marks_read_only {
            return;
        }
        // Settle post-restart pending pins for sessions no longer tracked in `compact.launched`,
        // verifying the recorded handover prompt digest when one was stored.
        for s in &self.sessions {
            if self.compact.launched.contains_key(&s.id) {
                continue;
            }
            if !self.marks.awaits_handover_pin(&s.id, &s.file) {
                continue;
            }
            let expected = self
                .marks
                .parent(&s.id)
                .and_then(|p| self.marks.handed_over_coverage(p))
                .filter(|c| c.successor.eq_ignore_ascii_case(&s.id))
                .and_then(|c| c.prompt_digest);
            if let Some(digest) = expected
                && !claude_switch_core::handed_over::prompt_delivered(&s.file, &digest)
            {
                continue;
            }
            if let Err(e) = self.marks.finish_handover_pin(&roots, &s.id, &s.file) {
                self.error("Could not save the handover pin", e.to_string());
                return; // A later scan retries with fresh marks.
            }
        }
        let delivered = |job: &LaunchFollow| -> bool {
            match &job.expected_prompt {
                Some(digest) => claude_switch_core::handed_over::prompt_delivered(&job.file, digest),
                None => job.file.exists(),
            }
        };
        // A tab that ended without delivering the expected handover prompt (including writing only
        // metadata or an unrelated conversation) is rolled back so no ghost link/pin or deletion happens.
        let ended: Vec<_> = self
            .compact
            .launched
            .iter()
            .filter(|(id, job)| {
                let tab_alive = self.tabs.get(job.tab).is_some_and(|tab| {
                    (tab.session.as_deref() == Some(id.as_str())
                        && (tab.term.running() || tab.stream.as_ref().is_some_and(|st| st.waiting.is_some())))
                        || tab.native.as_ref().is_some_and(|n| n.session == id.as_str())
                });
                !tab_alive && !delivered(job) && (job.expected_prompt.is_some() || !self.by_id.contains_key(*id))
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in ended {
            let Some(job) = self.compact.launched.remove(&id) else { continue };
            self.drop_unwritten_launch(&id, job);
        }
        let ready: Vec<_> = self
            .compact
            .launched
            .iter()
            .filter_map(|(id, job)| {
                self.by_id.get(id).filter(|&&i| self.sessions[i].file == job.file && delivered(job)).map(|_| id.clone())
            })
            .collect();
        for id in ready {
            let Some(job) = self.compact.launched.remove(&id) else { continue };
            if !self.complete_handover_delivery(&roots, id, job) {
                return;
            }
        }
        self.delete_left_originals();
    }

    /// Unified handover completion routine for all targets (Claude CLI, Native new-tab, Native
    /// same-tab): transfers pin, settles saved handover note, transfers goal independently of
    /// destination tab visibility (only clearing source goal if unchanged since launch), and
    /// queues deferred original deletion with full proof (B14, B15).
    fn complete_handover_delivery(&mut self, roots: &Roots, id: String, job: LaunchFollow) -> bool {
        if self.marks.awaits_handover_pin(&id, &job.file)
            && let Err(e) = self.marks.finish_handover_pin(roots, &id, &job.file)
        {
            self.compact.launched.insert(id, job);
            self.error("Could not save the handover pin", e.to_string());
            return false;
        }
        if let Some(saved) = &job.saved {
            compact::mark_opened(roots, saved);
        }
        if self.marks.handed_over_to(&job.parent) != Some(&id) {
            return true;
        }
        let target_tab = self
            .tabs
            .get(job.tab)
            .filter(|tab| {
                tab.session.as_deref() == Some(id.as_str()) || tab.native.as_ref().is_some_and(|n| n.session == id)
            })
            .map(|t| t.id);
        self.transfer_handover_goal(&job.parent, &id, target_tab, Some(&job.goal), job.carried_goal.as_ref());
        if let Some((name, stamp)) = job.delete {
            self.compact.left_deletes.push(LeftDelete {
                id: job.parent.clone(),
                name,
                stamp,
                original_canonical: job.original_canonical,
                coverage: job.coverage,
                successor_id: id,
                successor_file: job.file,
                expected_prompt_digest: job.expected_prompt,
            });
        }
        true
    }

    /// The originals of new-tab handovers whose tabs have moved off them (closed or switched):
    /// to the Recycle Bin only if the exact handover prompt is still proven delivered in the
    /// exact successor, that successor still exists, and the original is unchanged since the
    /// handover (all rechecked under the writer/delete lock). While a tab still runs one it waits,
    /// silently. True when something was said.
    pub(crate) fn delete_left_originals(&mut self) -> bool {
        if self.compact.left_deletes.is_empty() {
            return false;
        }
        let mut said = false;
        for item in std::mem::take(&mut self.compact.left_deletes) {
            if !self.by_id.contains_key(&item.id) {
                continue;
            }
            if matches!(self.delete_block(&item.id), Some("Running" | "Open in a tab")) {
                self.compact.left_deletes.push(item);
                continue;
            }
            let Some(coverage) = item.coverage.clone() else {
                self.report_delete(
                    std::time::Instant::now(),
                    &item.name,
                    crate::delete::Deleted::Kept(
                        "original transcript coverage could not be verified. Nothing was deleted.".into(),
                    ),
                    Some("The handover session started."),
                );
                said = true;
                continue;
            };
            let Some(digest) = item.expected_prompt_digest.clone() else {
                self.report_delete(
                    std::time::Instant::now(),
                    &item.name,
                    crate::delete::Deleted::Kept(
                        "the handover prompt digest was not recorded. Nothing was deleted.".into(),
                    ),
                    Some("The handover session started."),
                );
                said = true;
                continue;
            };
            if item.successor_id.is_empty() || !item.successor_file.is_file() {
                self.report_delete(
                    std::time::Instant::now(),
                    &item.name,
                    crate::delete::Deleted::Kept("the handover successor transcript is no longer on disk.".into()),
                    Some("The handover session started."),
                );
                said = true;
                continue;
            }
            if !claude_switch_core::handed_over::prompt_delivered(&item.successor_file, &digest) {
                self.report_delete(
                    std::time::Instant::now(),
                    &item.name,
                    crate::delete::Deleted::Kept(
                        "the exact handover text could not be verified in the successor transcript.".into(),
                    ),
                    Some("The handover session started."),
                );
                said = true;
                continue;
            }
            if self.original_unchanged(&item.id, item.stamp) {
                let canonical = item.original_canonical.clone().or_else(|| {
                    self.by_id.get(&item.id).and_then(|&i| std::fs::canonicalize(&self.sessions[i].file).ok())
                });
                let handover_proof = Some(crate::delete::HandoverDeleteProof {
                    coverage,
                    successor_id: item.successor_id.clone(),
                    successor_file: item.successor_file.clone(),
                    expected_prompt_digest: digest,
                });
                let guard = crate::delete::DeleteGuard {
                    canonical,
                    coverage: Some(item.stamp),
                    handover_proof,
                    ..Default::default()
                };
                self.start_delete_guarded(
                    std::time::Instant::now(),
                    &item.id,
                    item.name,
                    true,
                    Some("The handover session started."),
                    guard,
                );
            } else {
                self.report_delete(
                    std::time::Instant::now(),
                    &item.name,
                    crate::delete::Deleted::Kept("the original has turns the handover does not cover.".into()),
                    Some("The handover session started."),
                );
            }
            said = true;
        }
        said
    }
}

impl AppState {
    /// The new tab ended (or was closed) without delivering the expected handover prompt: no
    /// process is left to write it, so the reservation would only stay as a "ghost": a pending
    /// pin and a link to a session that never received the handover. Its whole entry goes and the
    /// original gets back its earlier link, keeping its pin and original file.
    pub(crate) fn drop_unwritten_launch(&mut self, id: &str, job: LaunchFollow) {
        let confirmed = match &job.expected_prompt {
            Some(digest) => claude_switch_core::handed_over::prompt_delivered(&job.file, digest),
            None => job.file.exists() || self.by_id.contains_key(id),
        };
        if confirmed {
            return;
        }
        if let (Source::Real(roots), Some(saved)) = (&self.source, job.saved.as_deref()) {
            let _ = compact::mark_unopened(roots, saved);
        }
        if !self.marks.awaits_handover_pin(id, &job.file) {
            return;
        }
        if let Err(e) = self.refresh_marks() {
            self.error("Could not read session marks", e);
            return;
        }
        // Another window or a restart may have finished or taken it back meanwhile.
        if !self.marks.awaits_handover_pin(id, &job.file) || self.marks.parent(id) != Some(job.parent.as_str()) {
            return;
        }
        let report_tab = self.tabs.by_any_session(&job.parent, |_| true).map(|t| t.id).unwrap_or(job.tab);
        if let Some(tab) = self.tabs.get_mut(report_tab) {
            let mut card = crate::handover_progress::Card::new(
                &job.parent,
                crate::handover_progress::Phase::Fresh,
                std::time::Instant::now(),
            );
            card.destination = Some(id.to_owned());
            card.stop("The handover’s tab ended before Claude Code wrote the new session.");
            tab.handover_card = Some(card);
        }
        self.marks.restore_entry(id, &Marks::default());
        if self.marks.handed_over_to(&job.parent).is_some_and(|to| to.eq_ignore_ascii_case(id)) {
            match job.earlier.as_deref() {
                Some(to) => {
                    let _ = self.marks.set_handed_over_to(&job.parent, to);
                    match job.earlier_coverage.as_ref() {
                        Some(cov) => {
                            let _ = self.marks.set_handed_over_coverage(&job.parent, cov);
                        }
                        None => self.marks.clear_handed_over_coverage(&job.parent),
                    }
                }
                None => self.marks.clear_handed_over_to(&job.parent),
            }
        }
        // As for a failed start: tried again, including at exit.
        self.marks_retries = crate::session_marks::MARKS_RETRIES + 1;
        self.save_marks();
        if let Some((name, _)) = job.delete {
            let why = "the handover's tab ended before Claude Code wrote the new session.".into();
            self.report_delete(
                std::time::Instant::now(),
                &name,
                crate::delete::Deleted::Kept(why),
                Some("The handover did not start."),
            );
        }
    }

    /// Takes in what another window saved to marks.json since this window last read or wrote it
    /// (`Marks::refresh`). Nothing in the demo or while the file is read-only here.
    pub(crate) fn refresh_marks(&mut self) -> Result<(), String> {
        // After a save still under way on the writer thread, so its result is not applied later
        // over what is read here.
        self.drain_marks();
        match &self.source {
            Source::Real(roots) if !self.marks_read_only => self.marks.refresh(roots).map_err(|e| e.to_string()),
            _ => Ok(()),
        }
    }

    /// A handover of a pinned session: the pin moves to the new session (the old one is unpinned,
    /// so it may be deleted). Nothing when `old` is not pinned, or is `new` itself. True when
    /// `new` now holds the pin. Only the marks in memory change; the caller saves them with the
    /// handover's links, in one save.
    pub(crate) fn move_pin(&mut self, old: &str, new: &str, new_file: &Path) -> bool {
        if old.eq_ignore_ascii_case(new) || !self.marks.pinned(old) {
            return false;
        }
        // Pinned already (by the user, while the handover ran): that pin stays as it is.
        if !self.marks.pinned(new) && !self.marks.pin(new, new_file, true) {
            return false;
        }
        let old_file = self.by_id.get(old).map(|&i| self.sessions[i].file.clone()).unwrap_or_default();
        self.marks.pin(old, &old_file, false);
        true
    }

    /// Lets a later `claude-switch compact --open` of this user open its tab here.
    pub fn serve_handovers(&mut self) {
        if let Some(reason) = self.compact.listen_failed.take() {
            self.warn(
                "Handovers from the command line cannot reach this window",
                format!(
                    "{reason} `claude-switch compact --open` and /switch-compact will start another window instead."
                ),
            );
        }
        let (Source::Real(roots), Some(proxy)) = (&self.source, self.proxy.clone()) else { return };
        let Some(listener) = self.compact.listener.take() else { return };
        let roots = roots.clone();
        listener.serve(move |bytes| {
            use crate::compact_cli::Notice;
            use crate::handover_pipe::{Answer, Outcome, REPLY_WAIT, TAKEN_WAIT, Ticket};
            let post = |msg: Msg| -> Result<(), String> {
                proxy.lock().map_err(|_| "Claude Switch is closing.")?.send(msg);
                Ok(())
            };
            // A background handover's failure or note: shown as a notice, nothing else.
            if let Some(notice) = crate::compact_cli::decode_notice(&bytes) {
                let answer = match notice.and_then(|n| post(Msg::HandoverNotice(n))) {
                    Ok(()) => Answer::Done(Outcome::Shown),
                    Err(e) => Answer::Failed(e),
                };
                return crate::handover_pipe::reply(&answer);
            }
            // A pre-summary probe: if the session's tab compacts in place (`SameSession`), start
            // `/compact` immediately so the CLI skips the summary writer.
            if let Some(probe) = crate::compact_cli::decode_compact_probe(&bytes) {
                let answer = match probe {
                    Err(e) => Answer::Failed(e),
                    Ok(probe) => {
                        let (tx, rx) = std::sync::mpsc::channel();
                        let ticket = Ticket::default();
                        match post(Msg::HandoverCompact(Box::new(probe), tx, ticket.clone())) {
                            Ok(()) => crate::handover_pipe::await_window(&rx, &ticket, REPLY_WAIT, TAKEN_WAIT),
                            Err(e) => Answer::Failed(e),
                        }
                    }
                };
                return crate::handover_pipe::reply(&answer);
            }
            let answer =
                match crate::compact_cli::decode_request(&bytes).and_then(|a| crate::compact_cli::load(&roots, a)) {
                    // Shown here as well (the caller may run in the background, with nobody
                    // reading its output); `shown:` only once it is posted to the window.
                    Err(e) => match post(Msg::HandoverNotice(Notice::Failed(e.clone()))) {
                        Ok(()) => Answer::Shown(e),
                        Err(_) => Answer::Failed(e),
                    },
                    Ok(request) => {
                        let (tx, rx) = std::sync::mpsc::channel();
                        let ticket = Ticket::default();
                        match post(Msg::Handover(Box::new(request), tx, ticket.clone())) {
                            Ok(()) => crate::handover_pipe::await_window(&rx, &ticket, REPLY_WAIT, TAKEN_WAIT),
                            Err(e) => Answer::Failed(e),
                        }
                    }
                };
            crate::handover_pipe::reply(&answer)
        });
    }

    /// Pre-summary probe from `compact --open` or `/switch-compact`: if the tab's effective
    /// destination is "This tab, same session", starts `/compact` immediately and returns
    /// [`Outcome::Compacting`] so the CLI skips the summary writer. Otherwise returns
    /// [`Outcome::UseSummary`] without touching the tab.
    pub fn handover_compact_requested(
        &mut self,
        probe: crate::compact_cli::CompactProbe,
    ) -> Result<crate::handover_pipe::Outcome, String> {
        use crate::handover_pipe::Outcome;
        let account = probe.explicit_account.then_some(probe.account.as_str());
        let source_tab = self.handover_source_tab(&probe.id);
        let Some(tab) = self.compact_in_place_target(&probe.id, account, source_tab) else {
            return Ok(Outcome::UseSummary);
        };
        if let Some(why) = self.handover_continuing(&probe.id) {
            self.warn("Handover not started", why.clone());
            return Err(why);
        }
        self.auto_give_way(&probe.id);
        let session = self
            .by_id
            .get(&probe.id)
            .and_then(|&i| self.sessions.get(i))
            .cloned()
            .or_else(|| {
                let file = self.tabs.get(tab)?.pane.as_ref()?.verified_transcript()?;
                claude_switch_core::sessions::read_transcript(file)
            })
            .ok_or_else(|| "The session's transcript could not be read for compaction.".to_owned())?;
        let how = if probe.skill { "command, from Claude Code, compact in place" } else { "command, compact in place" };
        let result = self.start_compact_in_place(tab, &session, how, false, None).map(|()| Outcome::Compacting);
        if let Err(e) = &result {
            self.stopped_attempt(&probe.id, crate::handover_progress::Phase::Compact, std::time::Instant::now(), e);
            self.error("Could not start compaction", e.clone());
        }
        result
    }

    /// A request from another process, read by the pipe thread: in place in the tab that runs
    /// the session (as its account, when `--as` named one), else in a new tab.
    pub fn handover_requested(
        &mut self,
        request: crate::compact_cli::Loaded,
    ) -> Result<crate::handover_pipe::Outcome, String> {
        use crate::handover_pipe::Outcome;
        let source_id = request.session.id.clone();
        // A second handover of a session whose handover is still continuing in its tab (or being
        // made automatically) would give it two continuations (review C2, 2026-12-03).
        if let Some(why) = self.handover_continuing(&source_id) {
            self.warn("Handover not started", why.clone());
            return Err(why);
        }
        // An automatic one the session has moved past (this request's own skill wrote to it)
        // would be dropped anyway: this one goes on instead (review round 2, H1).
        self.auto_give_way(&source_id);
        let account = request.explicit_account.then_some(request.account.as_str());
        let source_tab = self.handover_source_tab(&source_id);
        let compact_target = self.compact_in_place_target(&request.session.id, account, source_tab);
        let target = request
            .basis
            .and_then(|basis| Some((self.in_place_target(&request.session.id, account, source_tab)?, basis)));
        let (basis_of, from_name) = (request.basis, request.from.clone());
        // Only a request from the skill itself lets its own tail through; one typed by hand
        // keeps the ordinary rule (release review 2).
        let skill = request.skill;
        let stamp_of = move |basis: u64| {
            if skill {
                crate::auto_handover::Stamp::skill_tail(basis)
            } else {
                crate::auto_handover::Stamp::covered_to(basis)
            }
        };
        let result = if compact_target.is_some() {
            // Version-4 summary requests never `/clear` a `SameSession` tab and never return the
            // new `compacting` reply that older CLIs do not understand; only `CompactProbe`
            // (`handover_compact_requested`) starts `/compact` and replies `compacting`.
            Err("This tab is set to \"This tab, same session\". Run /compact directly or retry from Claude Switch \
                 instead of opening a fresh-session handover."
                .into())
        } else if let Some((tab, basis)) = target {
            let names = (request.from.clone(), request.name.clone());
            self.continue_in_place(tab, &request.session, names, &request.text, (request.file.clone(), basis)).map(
                |()| {
                    // The session asked for it itself: the skill's own tail after the summary
                    // does not keep the original (release review, 2).
                    if let Some(job) = self.tabs.get_mut(tab).and_then(|t| t.in_place.as_mut()) {
                        job.seen.original = Some(stamp_of(basis));
                    }
                    Outcome::InPlace
                },
            )
        } else {
            let Source::Real(_) = &self.source else { return Err("Demo".into()) };
            let crate::compact_cli::Loaded { session, from, name, text, file, account, agent, marks, .. } = request;
            self.open_handover_when_ready(
                std::time::Instant::now(),
                HandoverOpen {
                    session,
                    names: (from, name),
                    account,
                    text,
                    saved: file,
                    agent,
                    percent: None,
                    json_once: false,
                    delete_original: basis_of.map(|basis| (from_name.clone(), Some(stamp_of(basis)))),
                    expected_marks: marks,
                    coverage_basis: basis_of.map(|b| (b, stamp_of(b).allows_skill_tail())),
                },
            )
            .map(|()| Outcome::NewTab)
        };
        if let Err(e) = &result {
            let phase = if compact_target.is_some() {
                crate::handover_progress::Phase::Compact
            } else {
                crate::handover_progress::Phase::Fresh
            };
            self.stopped_attempt(&source_id, phase, std::time::Instant::now(), e);
            self.error("Could not open handover", e.clone());
        }
        result
    }
}

pub fn transcript_path(config: &Config, request: &Launch, account: &str, id: &str) -> Option<PathBuf> {
    let cwd = request.cwd.as_deref()?;
    let account = claude_switch_core::account(config, account).ok()?;
    Some(crate::view::handover_transcript(&account.cli_dir, cwd, id))
}

#[cfg(test)]
mod tests {
    use super::*;

    mod fixture {
        include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../crates/opencode/tests/support/mod.rs"));
    }

    #[test]
    fn an_edited_handover_is_saved_unopened_and_a_refused_open_leaves_it_offered() {
        let scratch = crate::testing::Scratch::new("cs-handover-edited-refused");
        let roots = Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        let arrival = compact::save_unopened(&roots, "session", "arrived").unwrap();
        // Same text keeps the arrival copy; an edit is saved as its own unopened revision.
        assert_eq!(keep_unopened(&roots, "session", "arrived", Some(&arrival)).unwrap(), arrival);
        let edited = keep_unopened(&roots, "session", "edited", Some(&arrival)).unwrap();
        assert_ne!(edited, arrival);
        // Shell refused: after a restart only the edited copy is offered; arrival stays on disk.
        compact::release_owner(&roots);
        let offered: Vec<_> = compact::unopened_left(&roots).unwrap().into_iter().map(|(_, f)| f).collect();
        assert_eq!(offered, std::slice::from_ref(&edited), "only the newest revision is recovered");
        assert!(arrival.is_file());
        // Simulate a crash leaving `arrival.unopened` behind, then an unchanged retry and accept.
        std::fs::write(arrival.with_extension("unopened"), "").unwrap();
        assert_eq!(keep_unopened(&roots, "session", "edited", Some(&edited)).unwrap(), edited);
        compact::settle_opened(&roots, &edited).unwrap();
        compact::release_owner(&roots);
        assert!(compact::unopened_left(&roots).unwrap().is_empty());
    }

    #[test]
    fn a_handovers_new_session_keeps_the_accounts_environment_under_its_own_program_and_arguments() {
        use claude_switch_core::launch::MEMORY_VAR;
        let scratch = crate::testing::Scratch::new("cs-handover-env");
        let roots = Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
        std::fs::create_dir_all(roots.primary_cli_dir().join("projects")).unwrap();
        let mut config = claude_switch_core::config::load(&roots);
        let work = accounts::add(&roots, &mut config, "Work").unwrap();
        for account in &config.accounts {
            std::fs::create_dir_all(&account.cli_dir).unwrap();
            std::fs::write(account.cli_dir.join(".credentials.json"), "{}").unwrap();
            let signed_in = r#"{"oauthAccount":{"emailAddress":"someone@example.com"}}"#;
            std::fs::write(accounts::claude_json(&roots, account), signed_in).unwrap();
        }
        let folder = scratch.join("project");
        std::fs::create_dir_all(&folder).unwrap();
        let mut session = crate::demo::scan(&config).sessions[0].clone();
        session.cwd = folder.clone();
        let saved = scratch.join("handover.md");
        let program = scratch.join("claude.exe");
        let prepared = |account: &str| {
            let names = ("Source".to_owned(), "Source · continued");
            prepare_with(&roots, &config, &session, names, account, ("## Handover", &saved), Ok(program.clone()))
                .unwrap()
                .with_agent(Some("reviewer"))
                .unwrap()
        };

        // A further account whose `projects` is a link: the handover's own program and arguments,
        // and the environment of the account's new session, with where its memory is.
        let request = prepared(&work.slug);
        let launch = request.launch;
        assert_eq!(launch.program, program);
        assert_eq!(
            launch.args,
            ["--session-id", &request.id, "--name=Source · continued", "--agent", "reviewer", "--", "## Handover"]
        );
        assert_eq!(launch.label, "Source · continued");
        let core = launch::new_session(&roots, &config, &work.slug, App::Cli, &folder).unwrap();
        assert_eq!(launch.env, core.env);
        assert_eq!(launch.env_remove, core.env_remove);
        let memory = launch.env.get(MEMORY_VAR).expect("told where its memory is");
        let same = |a: &Path, b: &Path| std::fs::canonicalize(a).unwrap() == std::fs::canonicalize(b).unwrap();
        assert!(same(Path::new(memory), &roots.primary_cli_dir()), "{memory}");
        assert!(same(Path::new(&launch.env["CLAUDE_CONFIG_DIR"]), &work.cli_dir));

        // The first account's handover gets only what every new session gets.
        let first = config.accounts.iter().find(|a| a.primary).unwrap().slug.clone();
        assert_eq!(
            prepared(&first).launch.env,
            launch::new_session(&roots, &config, &first, App::Cli, &folder).unwrap().env
        );
        assert!(!prepared(&first).launch.env.contains_key(MEMORY_VAR));

        // Without a native claude.exe nothing is prepared.
        let names = ("Source".to_owned(), "Source · continued");
        let refused = prepare_with(&roots, &config, &session, names, &work.slug, ("## Handover", &saved), Err("none"));
        assert_eq!(refused.err().as_deref(), Some("none"));
    }

    #[cfg(not(windows))]
    #[test]
    fn a_handover_read_from_its_file_may_read_exactly_that_file() {
        let saved = Path::new("/home/someone/.local/share/claude-switch/handover/a-1.md");
        assert_eq!(
            read_rule(saved).as_deref(),
            Some("Read(//home/someone/.local/share/claude-switch/handover/a-1.md)")
        );
        assert_eq!(read_rule(Path::new("/home/John Smith/a-1.md")).as_deref(), Some("Read(//home/John Smith/a-1.md)"));
        let args = first_args("new-id", &"words ".repeat(3000), Path::new("/home/John Smith/a-1.md")).unwrap();
        assert_eq!(args.len(), 5, "{args:?}");
        assert_eq!(args[2], "--allowedTools=Read(//home/John Smith/a-1.md)");
        for odd in ["/x (copy)/a.md", "/x/a*.md", "relative/a.md", "/x,y/a.md", r"C:\x\a.md"] {
            assert_eq!(read_rule(Path::new(odd)), None, "{odd}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_handover_read_from_its_file_may_read_exactly_that_file() {
        let saved = Path::new(r"C:\Users\someone\AppData\Roaming\claude-switch\handover\a-1.md");
        assert_eq!(
            read_rule(saved).as_deref(),
            Some("Read(//c/Users/someone/AppData/Roaming/claude-switch/handover/a-1.md)")
        );
        // A space stays in the rule: the rule is one native argument (the terminal quotes it as
        // the C runtime reads it back), and Claude Code keeps spaces inside a rule's parentheses
        // (`Bash(git log:*)`). The ConPTY test below passes such a path through to a fake Claude.
        assert_eq!(
            read_rule(Path::new(r"C:\Users\John Smith\a-1.md")).as_deref(),
            Some("Read(//c/Users/John Smith/a-1.md)")
        );
        let args = first_args("new-id", &"words ".repeat(3000), Path::new(r"C:\Users\John Smith\a-1.md")).unwrap();
        assert_eq!(args.len(), 5, "{args:?}");
        assert_eq!(args[2], "--allowedTools=Read(//c/Users/John Smith/a-1.md)");
        assert_eq!(read_rule(Path::new(r"\\?\C:\x\a.md")).as_deref(), Some("Read(//c/x/a.md)"));
        for odd in [
            r"\\?\UNC\server\share\a.md",
            r"\\server\share\a.md",
            r"C:\x (copy)\a.md",
            r"C:\x\a*.md",
            r"relative\a.md",
            r"C:\x,y\a.md",
        ] {
            assert_eq!(read_rule(Path::new(odd)), None, "{odd}");
        }
        let long = "## Long\n\nwords\n".repeat(2000);
        let args = first_args("new-id", &long, saved).unwrap();
        assert_eq!(
            args[..3],
            [
                "--session-id",
                "new-id",
                "--allowedTools=Read(//c/Users/someone/AppData/Roaming/claude-switch/handover/a-1.md)"
            ]
        );
        assert_eq!(args[3], "--");
        assert!(args[4].starts_with("Read the handover file at"));
        // A handover given whole needs no file and no rule.
        assert_eq!(first_args("new-id", "## Short", saved).unwrap(), ["--session-id", "new-id", "--", "## Short"]);
    }

    #[test]
    fn agent_is_one_option_before_the_literal_prompt_and_default_adds_nothing() {
        let saved = Path::new("unused.md");
        let first = "Review this text with --agent embedded";
        let mut args = first_args("new-id", first, saved).unwrap();
        add_agent(&mut args, None).unwrap();
        assert_eq!(args, ["--session-id", "new-id", "--", first]);
        for invalid in ["--help", "notes:--bad", "two words", "bad\0name", "", "notes::review"] {
            assert!(add_agent(&mut args, Some(invalid)).is_err(), "{invalid:?}");
            assert_eq!(args, ["--session-id", "new-id", "--", first]);
        }
        add_agent(&mut args, Some("plugin:core:review")).unwrap();
        assert_eq!(args, ["--session-id", "new-id", "--agent", "plugin:core:review", "--", first]);
    }

    #[test]
    fn fake_claude_gets_one_literal_name_and_short_text_or_reads_the_full_saved_handover() {
        let fake = fixture::fake_program();
        let root = fake.with_file_name("test home with spaces");
        let roots = Roots { home: root.clone(), appdata: root };
        let mut previous = None;
        for (text, from_file, agent) in [
            ("## Short\n\nText with \"quotes\" and \\slashes.\n😺".to_owned(), false, None),
            ("## Long\n\nlong private marker 😺\n".repeat(1000), true, Some("workshop:nested:reviewer")),
        ] {
            let saved = keep(&roots, "source-id", &text, previous.as_deref()).unwrap();
            assert!(saved.to_str().unwrap().contains(' '), "a path with spaces: its read rule is one argument");
            assert_ne!(previous.as_ref(), Some(&saved), "edited text needs a new revision");
            assert_eq!(keep(&roots, "source-id", &text, Some(&saved)).unwrap(), saved);
            assert_eq!(std::fs::read_to_string(&saved).unwrap(), text);
            let mut spec = launch::shell(fake.parent().unwrap());
            spec.program = fake.clone();
            spec.args = first_args("fake-id", &text, &saved).unwrap();
            let name = r#"--not-an-option "Review & compare" C:\work\ 😺"#;
            assert_eq!(add_name(&mut spec.args, name).unwrap(), name);
            spec.env.insert("FAKE_CLAUDE_NAME".into(), name.into());
            add_agent(&mut spec.args, agent).unwrap();
            assert_eq!(spec.args.last().unwrap() != &text, from_file);
            spec.env_remove.push("FAKE_CLAUDE_AGENT".into());
            if let Some(agent) = agent {
                spec.env.insert("FAKE_CLAUDE_AGENT".into(), agent.into());
            }
            let received = saved.with_extension("fake-result");
            spec.env.insert("FAKE_CLAUDE_OUT".into(), received.to_str().unwrap().into());
            let mut pty = mdshared_pty::Pty::spawn(&crate::term::command(&spec), 100, 30, || {}).unwrap();
            let started = std::time::Instant::now();
            let mut output = Vec::new();
            loop {
                output.extend(pty.take_output());
                if let Some(exit) = pty.exit() {
                    assert!(exit.success(), "fake Claude failed: {exit:?}: {}", String::from_utf8_lossy(&output));
                    break;
                }
                assert!(started.elapsed() < std::time::Duration::from_secs(8), "fake Claude did not exit");
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            assert_eq!(std::fs::read_to_string(received).unwrap(), text);
            previous = Some(saved);
        }
    }

    #[test]
    fn failed_spawn_rolls_back_the_pending_name_and_only_the_new_provenance() {
        let scratch = crate::testing::Scratch::new("cs-handover-name");
        let root = scratch.to_path_buf();
        let roots = Roots { home: root.join("home"), appdata: root.join("appdata") };
        let mut st = AppState::new(Source::Real(roots.clone()), None, Default::default());
        let parent = session_id().unwrap();
        let id = session_id().unwrap();
        let earlier = session_id().unwrap();
        assert!(st.marks.rename(&parent, Path::new("unused"), "Source name"));
        assert!(st.marks.set_handed_over_to(&parent, &earlier), "handed over once before");
        st.marks.save(&roots).unwrap();
        let account = st.config.current.clone();
        let mut launch = launch::shell(&root);
        launch.program = root.join("not-a-cli.exe");
        let request = NewHandover {
            launch,
            id: id.clone(),
            parent: parent.clone(),
            from: "Source name".into(),
            name: "Source name · continued".into(),
            account,
            pin_file: root.join("new.jsonl"),
            saved: None,
            expected_marks: None,
            handover: claude_switch_core::goal::Handover::new("", String::new()),
            coverage: None,
        };
        assert!(st.open_handover_tab(request).unwrap_err().contains("Could not start"));
        let marks = Marks::load(&roots).unwrap();
        assert_eq!(marks.name(&parent), Some("Source name"));
        assert_eq!(marks.handover_from(&id), None);
        assert_eq!(marks.parent(&id), None);
        assert_eq!(marks.handover_launch_names(claude_switch_core::usage::now_ms()).count(), 0);
        assert_eq!(marks.handed_over_to(&parent), Some(earlier.as_str()), "the earlier handover's mark stays");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn first_prompt_checks_windows_length_and_control_input() {
        assert!(!uses_file(&"😺".repeat(7500)));
        assert!(uses_file(&"😺".repeat(7501)));
        assert!(validate_prompt("## Goal\n\nThe file is \"a file\".\r\n").is_ok());
        assert!(validate_prompt(" /resume something").is_err());
        assert!(validate_prompt("\0").is_err());
    }

    #[test]
    fn allocator_returns_distinct_version_four_identifiers() {
        let a = session_id().unwrap();
        assert_eq!(a.len(), 36);
        assert_eq!(&a[14..15], "4");
        assert!(matches!(&a[19..20], "8" | "9" | "a" | "b"));
        assert_ne!(a, session_id().unwrap());
    }

    #[test]
    fn new_tab_handover_carries_per_tab_override_to_successor() {
        let scratch = crate::testing::Scratch::created("cs-handover-carry-point");
        let root = scratch.to_path_buf();
        let roots = Roots { home: root.join("home"), appdata: root.join("appdata") };
        let mut st = AppState::new(Source::Real(roots), None, Default::default());
        let parent = session_id().unwrap();
        let id = session_id().unwrap();
        let account = st.config.current.clone();
        let source_tab = st.tabs.open(
            crate::tabs::NewTab {
                label: "Source".into(),
                color: [0; 3],
                session: Some(parent.clone()),
                account: Some(account.clone()),
            },
            crate::term::Term::empty((80, 24)),
        );
        st.tabs.get_mut(source_tab).unwrap().auto.set_point(Some(compact::HardPoint::Tokens(400_000)));
        st.tabs.get_mut(source_tab).unwrap().auto.set_continue_in(Some(compact::ContinueIn::NewTab));
        st.tabs.get_mut(source_tab).unwrap().auto.chain.rolled(&parent, std::time::Instant::now());
        let request = NewHandover {
            launch: launch::shell(&root),
            id: id.clone(),
            parent: parent.clone(),
            from: "Source".into(),
            name: "Source · continued".into(),
            account,
            pin_file: root.join("new.jsonl"),
            saved: None,
            expected_marks: None,
            handover: claude_switch_core::goal::Handover::new("", String::new()),
            coverage: None,
        };
        st.open_handover_tab(request).unwrap();
        let successor = st.tabs.by_session(&id, |t| t.id != source_tab).expect("successor tab opened");
        assert_eq!(successor.auto.point, Some(compact::HardPoint::Tokens(400_000)));
        assert_eq!(successor.auto.continue_in, Some(compact::ContinueIn::NewTab));
        let mut chain = successor.auto.chain.clone();
        chain.observe(&id, 150_000);
        assert!(!chain.grown(&id, 169_999), "carried chain guards successor until +20K from first sample");
        assert!(chain.grown(&id, 170_000));
    }

    #[test]
    fn json_handover_waiting_for_trust_keeps_unopened_marker_when_closed_and_clears_on_delivery() {
        let scratch = crate::testing::Scratch::created("cs-json-handover-marker");
        let root = scratch.to_path_buf();
        let roots = Roots { home: root.join("home"), appdata: root.join("appdata") };
        let mut st = AppState::new(Source::Real(roots.clone()), None, Default::default());
        st.win_file.chat_default = true;
        st.config.chat.engine = Some(claude_switch_core::config::ChatEngine::Json);
        st.streams.fake = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
        let parent = session_id().unwrap();
        let id = session_id().unwrap();
        let account = st.config.current.clone();
        let saved = compact::save_unopened(&roots, &parent, "## Goal\n\nContinue in JSON.").unwrap();
        let mut launch = launch::shell(&root);
        launch.program = PathBuf::from("claude");
        launch.args = vec!["--session-id".into(), id.clone(), "--".into(), "Continue".into()];
        let pin_file = root.join("new.jsonl");
        let request = NewHandover {
            launch,
            id: id.clone(),
            parent: parent.clone(),
            from: "Source".into(),
            name: "Source · continued".into(),
            account: account.clone(),
            pin_file: pin_file.clone(),
            saved: Some(saved.clone()),
            expected_marks: None,
            handover: claude_switch_core::goal::Handover::new("", String::new()),
            coverage: None,
        };
        st.open_handover_tab(request).unwrap();
        let tab = st.compact.launched[&id].tab;
        assert!(
            matches!(st.dialog, Some(crate::dialogs::Dialog::Confirm { then: crate::dialogs::Pending::TrustFolder(t), .. }) if t == tab),
            "untrusted folder defers start behind the trust confirmation"
        );
        // A scan while the trust dialog is open must not drop the waiting launch or clear the mark.
        st.finish_launched_handovers();
        assert!(st.compact.launched.contains_key(&id));
        assert_eq!(compact::unopened(&roots).unwrap(), [(parent.clone(), saved.clone())]);

        // Closing the tab before approving rolls back provenance and keeps the note offered.
        drop(st.tabs.close(tab));
        st.finish_launched_handovers();
        assert!(st.compact.launched.is_empty());
        assert_eq!(Marks::load(&roots).unwrap().handed_over_to(&parent), None);
        assert_eq!(compact::unopened(&roots).unwrap(), [(parent.clone(), saved.clone())]);

        // A subsequent launch whose transcript is written confirms delivery and settles the mark.
        let id2 = session_id().unwrap();
        let mut launch2 = launch::shell(&root);
        launch2.args = vec!["--session-id".into(), id2.clone(), "--".into(), "Continue".into()];
        let pin_file2 = root.join("new2.jsonl");
        let request2 = NewHandover {
            launch: launch2,
            id: id2.clone(),
            parent: parent.clone(),
            from: "Source".into(),
            name: "Source · continued".into(),
            account,
            pin_file: pin_file2.clone(),
            saved: Some(saved),
            expected_marks: None,
            handover: claude_switch_core::goal::Handover::new("", String::new()),
            coverage: None,
        };
        st.open_handover_tab(request2).unwrap();
        std::fs::write(&pin_file2, "{\"type\":\"user\"}\n").unwrap();
        let idx = st.sessions.len();
        let mut session = crate::demo::scan(&st.config).sessions[0].clone();
        session.id = id2.clone();
        session.file = pin_file2;
        session.cwd = root.clone();
        session.title = "Source · continued".into();
        st.sessions.push(session);
        st.by_id.insert(id2, idx);
        st.finish_launched_handovers();
        assert!(compact::unopened(&roots).unwrap().is_empty(), "confirmed delivery settles the unopened mark");
    }
}
